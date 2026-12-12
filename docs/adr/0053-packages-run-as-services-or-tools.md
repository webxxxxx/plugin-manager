# 包可以按“工具”执行：装了就能调，不是服务

## Status

Accepted（2026-12-06）。实现：#624 切片 1（模型与校验）、切片 2（调用选路）、切片 3（出口与文档）。
本 ADR 不取代 [ADR-0006](0006-oneshot-remain-after-exit.md)：一次性服务（`remain_after_exit`）
的语义、状态机与出口逐条保留；也不改 #342 的 hook 契约或 #618 的桥。

## Context

宿主需要调“工具型插件”（例如 plugin-store 的命令行工具）：装完即可被调，每次一个短命进程，
不需要先 `start`，也不应该占一个服务条目。今天的两层一次性都不够：

- **服务层一次性**（[ADR-0006](0006-oneshot-remain-after-exit.md) 的 `remain_after_exit`）：
  进程成功退出后服务保持 `running`，但它仍然是一个服务——要 `start` 一次、出现在服务列表里、
  占监督槽与状态机。
- **能力层一次性**（#342 的 `hook`）：每次调用起一个短命进程，但入口仍要求服务处于 `Running`
  （已停的服务在 `invoke` 里先被 `NotRunning` 拒掉）。

工具型插件是第三种形状：**没有服务生命周期，只有能力面**。它需要一条与“服务”不同的载体、
一套不同的出口，而不是把现有一次性服务再放宽一档。

## Decision

### 1. 执行模式：manifest 的 `modes`

清单顶层新增可选 `modes`，值是 `"service" | "tool"` 的数组：

- `["service"]`（省略时的默认值，也是旧包的行为）：被监督的服务。
- `["tool"]`：工具型包。宿主从不启动它的 `exec`；每次能力调用按一次短命进程作答。
- `["service", "tool"]`：仍是服务（有槽、可启停），只是能力多了一条一次性投递路径。

校验拒绝空数组、重复项与未知值。装载期把清单解析成运行时两个位
`Modes { service, tool }`，存进 `Exec.modes`；运行时只读这一份值，不再回头解析清单。
`Carrier::Tool` 只由 `is_tool_only()`（`tool && !service`）命中，`["service","tool"]`
仍然是 `Carrier::Slot`。

### 2. 默认 hook：`tool` / `remain_after_exit` 可以省略 `hook`

工具型包（`tool`）与一次性服务（`remain_after_exit`）的能力可以省略 `hook`。装载期生成

```text
{ "path": exec.path, "args": [capabilityName], "interpreter": exec 的解析结果 }
```

显式声明的 `hook` 永远优先。这是“**默认为 `exec <capabilityName>`**”的唯一实现点：安装校验与
启动扫描读同一个判定函数，两条路径不会各写一份。

其余包保持 #342 的规则不变：没有通道且未声明 `tool` / `remain_after_exit` 的能力必须自带
`hook`；有通道的包不许混用第二条投递路径。

因为能力名会原样成为一个 argv，**会省略 hook 的包**（`tool` / `remain_after_exit`）的能力名
收紧为 `[a-z0-9][a-z0-9_-]*`；其余包保持历史规则，`start` 保留给生命周期工具。

### 3. 载体与选路：槽、hook、`NotRunning`

- **载体**：`Slot`（`exec`，被监督）/ `Launcher`（`impl_ref`）/ `Tool`（tool-only，无槽）/
  `None`（只监督、不可调）。工具型包保留 `exec` 供一次性调用，但 `SlotFactory::build` 不建槽，
  boot / install / rescan 都不启动它。
- **一次调用**：运行中的槽（`Running`）用通道；否则若能力有 hook（显式或默认），就跑一次性 hook；
  **不含 `tool` 的已停服务保持 `NotRunning`**——#342 的行为原样保留，不因为存在 hook 就改道。
- 工具型包从不 `start`，所以它的调用永远落 hook。并发上限走宿主的有界阻塞池；stdin/stdout、
  超时、取消、内联上限、`$blob` 与失败类别归一都和通道 hook 共用同一实现（#618）。

### 4. 出口：什么时候算服务，什么时候算调用目标

- **服务列表**：`svc list`、`GET /api/v1/services`、控制台服务快照**不列**工具型包——它没有
  运行态可展示。三者共用 `host.statuses()` 这一条投影。`svc.status`、`plugin.where`、卸载、
  升级、配置读写**不变**：它们操作的是“已安装的包”，不是“运行中的服务”。
- **生命周期动词**：`svc.start` 与 `svc.stop` 对工具型包返回新增的
  `Problem::NotAService`（线上 `not_a_service`，HTTP 409）。不复用 `NotAPlugin`（它确实是插件），
  也不报 `UnknownService`（它确实已加载）。`svc.restart` 先停后起，因此同样得到 `NotAService`。
- **MCP `tools/list`**：只收录工具型包的能力。它们可调用；“从不 live”是实现事实，不是隐藏理由。
  工具型包不生成 `<id>.start`——它没有可启动的生命周期，这条工具只能回答 `NotAService`；
  其余插件（包括停着的）保持既有形状。
- **`flow.targets`**：收录工具型包的能力行，与调用路径一致（engine 的 step 调用和 MCP 的
  `tools/call` 走同一条 Tool 分支）。该行的 `state` 是 **`"tool"`**——一个无运行态标记，而不是
  凭空写的 `stopped` / `running`；其余字段（`kind: "plugin"`、`effect`、`idempotent`、schema、
  `category`、`hostManaged`）与普通插件同形。消费方（CLI 表格、编辑器）把 `state` 当展示值，
  不参与调度判定。

### 5. 兼容与非目标

- 不写 `modes` 的旧包：行为逐字不变（默认 `["service"]`）。
- 不改 [ADR-0006](0006-oneshot-remain-after-exit.md)、#342 的 hook 契约、#618 的桥、
  `remain_after_exit` 的状态机与投影。
- 工具型包不做依赖启动：flow 的依赖层会跳过没有槽的 id，所以“step 调工具”不会退化成
  “先启动一个不存在的服务”。
- plugin-store 的包改造（`modes: ["tool"]`）是后续票。

## Consequences

- 一个“命令型”工具不必再伪装成常驻服务：不占槽、不进服务列表、不需要 `start`。
- 调用面（MCP / `registry.call` / `/plugin-ui/{id}/rpc`）多了一种合法目标；出口必须逐处判断
  “这是服务还是包”，不能继续用“在注册表里”当“是服务”。
- `Problem` 从十三类变成十四类：新增 `not_a_service`，旧类别与线上名字都不变。
- 服务列表的投影点从“每个注册表条目”收窄为“每个有槽/有状态的条目”；`statuses()` 是唯一入口。
- `flow.targets` 的 `state` 值域多了一个非状态机值 `"tool"`；新增消费方不得假设它一定是
  `State::as_str()` 的成员。

## Considered options

- **复用 `remain_after_exit` 当工具型**：它要求先 `start`、占服务条目、有完成态；与“装完即调”
  冲突。拒绝。
- **只放宽 #342 的 Running 门**：那会让所有停着的 hook 服务都变成可静默调用的一次性目标，
  改变既有失败语义。拒绝；宁可新增一条只对 `tool` 生效的 Tool 分支。
- **新建顶层 `runtime` 字段**：与 `modes` 数组表达能力相同；最终按维护者决定用 `modes`，
  保留未来增加其他模式的位置。
- **把 `NotAService` 做成 `NotAPlugin` 的一个 detail**：调用方无法按类别区分“这是插件”与
  “这是插件但不是服务”；失败类别必须自解释。拒绝。

## 修订 2026-12-12：双模式包、严格前缀与 hook 并发

实现对 `["service","tool"]` 的调用路径做了三点收口，已发布的行为以本节为准：

1. **默认 hook 只给工具型包。** `["tool"]` 与 `remain_after_exit` 可以省略 `hook`，装载期生成
   `exec <capabilityName>`；双模式包必须逐个声明 `hook`。为双模式包自动生成默认 hook 等于给
   `wireguard.up` 之类的能力再造一个守护进程，已拒绝。
2. **停着的双模式包照常列能力。** `tools/list` 在服务 `Stopped` 时只列**有 hook 的能力**（它们
   真的可调），跑着时列全部。`<id>.start` 照旧存在。严格别名 `<id>.tool.<capability>` 不进
   `tools/list`：服务停着时普通名字已经走 hook，别名的作用只是“我要求一次性”。
3. **严格别名的语义是“不要碰服务”。** 服务不处于 `Stopped`（含 `Starting`/`Stopping`/`Backoff`/
   `Failed`）时它拒绝执行，并提示停服务或改用普通名字；它不会起第二个进程与运行中的服务抢数据。
4. **工具型包的 `enabled` 是调用开关。** 它没有自启可 arm，所以 `enabled` 表示“是否允许被调用”，
   安装默认启用；控制台用 `packages` 清单显示“已启用 / 已禁用”，不把 `"tool"` 或 `"enabled"` 塞进
   `state`。
5. **`concurrent` 是安全约束，不是吞吐承诺。** manifest 的 `concurrent`（默认 `true`）为 `false`
   时，宿主对同一包串行并排队；队列深度由 `svcd.conf` 的 `hook_queue` 给出（默认 16，夹
   1..1024），每次调用仍然是一个短命进程。默认并行也不无限：上限是 `svcd.conf` 的
   `hook_parallel`（默认 4，夹 1..32），对每个包单独生效；两者改完都要重启。工具型包的进程走
   宿主阻塞池，所以 `host_blocking_threads` 仍是它们的全局上限。排队计入调用预算（见
   `supervise::ops::hook_lane`）。
