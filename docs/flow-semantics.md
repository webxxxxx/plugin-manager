# 流（flow）语义：契约与决策表

> 状态：**v1/v2/v3 已实现**；v3 持久执行见 [ADR-0055](adr/0055-flow-journal-is-the-authority.md)。
> 定位与边界见 [ADR-0052](adr/0052-flow-is-a-composite-service.md)。
> 本文是契约，不是教程；示例里的 target 是示意，真实校验需要目标存在。
> 表达式见 [flow-expressions.md](flow-expressions.md)，事件流见
> [flow-streams.md](flow-streams.md)，子流见 [flow-subflows.md](flow-subflows.md)。

**读法**：本文描述**当前契约**。§10 已按 ADR-0055 改写为 journal/恢复语义，v2
checkpoint 已删除（#695）；差异以 §14 为准。`[P0]` 是 ADR-0052 的决定，
已在 #625 落地；保留标记作为来源。

---

## 0. 一句话

flow 是一份**静态数据流 DAG** + 每步的**调用策略**；它编译成一个与普通服务不可区分的
Service。

---

## 1. 四个基本问题

flow 的语义只回答这四个问题。任何新增能力必须说明它改的是哪一个；不允许给同一个问题
加第二个答案。

| 问题 | 唯一答案 | 落点 |
|---|---|---|
| **就绪** | 全部 `needs` settle → 屏障后判 `join` → 再判 `when` | §4 |
| **结果** | 一个 step 的终态只有 Succeeded / Failed / Skipped / Cancelled | §3、§5 |
| **传播** | `join` 只管准入，`on_error` 只管 run 终态，`partial` 只记录被容忍的失败 | §5 |
| **事实** | run 记录 + `admission` 决策轨迹；记录必须能独立解释 skip | §6、§11 |

扩展规则（来自 ADR-0052）：新能力必须回答“改哪个问题、是否引入第二个答案、是否改变
call policy 边界、旧定义怎么迁移”。没有答案的票按未定语义退回。

---

## 2. 术语

- **流（Flow）**：`<data>/flows/<id>.json` 里的 `flow` 段（`services.d` 里的旧 flow 仍可读，`flow migrate` 搬到新目录）；一份静态图 + 0/1 能力入口。
- **步骤（Step）**：图上的节点。有 `target` 是**调用步骤**；没有 `target` 是**值节点**。
- **目标（Target）**：`"<service>.<capability>"`，按第一个 `.` 切分。
- **依赖（Need）**：`needs` 里的一条调度边；**只有 `needs` 决定调度**。
- **汇合（Join）**：全部 `needs` settle 后，对这个 step 是否准入的判定。
- **调用（Call）**：一次目标能力调用。一次 step 可能包含多次调用：attempt、loop item、
  repeat round 都是调用单元。
- **值节点（Value node）**：没有 `target`，不派发调用，只求值 `output`。
- **运行（Run）**：一次 flow 执行；根 run 或子 run（有 `parent_run`）。
- **准入（Admission）**：就绪时的一次判定，结果是 admitted 或 skipped。
- **失败（Failure）**：带 class 与 detail 的调用/求值结果；class 决定能否重试。
- **容忍（Tolerated）**：`on_error: "continue"`，或 loop 的 `max_failures` 范围内的 item 失败。
- **闸门（Gate）**：派发前把整条 run 停进 `paused`，等一次人工批准。
- **策略（Policy）**：`timeout` / `retry` / `gate` / `cache` / `stream`。

避免用「工作流、pipeline」称呼 flow（GLOSSARY 的「流（Flow）」词条）。

### 2.1 编辑器元数据：顶层 `layout`

`definition.layout` 是编辑器写的位置/端点（#626），不是 flow 语义的一部分：

- 形状：`{schema: 1, positions: {<step-id>: {x, y}}, end?: {x, y}}`。
- engine / journal 不读它；journal 的 binding 只取 `flow` 段，所以移动节点不会让已有 run 的 journal 失效。
- `flow.validate` / `flow.upsert` 会校验它的形状；`flow.get` 原样返回。
- 编辑器保存 `PUT /api/v1/flows/{id}/definition` 时带 `If-Match: <revision>`；新建可以省略。revision 是整份文档（含 layout）的内容哈希。

### 2.2 `svcd.*` 管理工具 target

`svcd.` 是**控制面管理工具**的命名空间，不是注册表服务。flow 可以把它当 target
（[ADR-0054](adr/0054-management-tools-are-flow-targets.md)）：

- target 写成 `svcd.<tool>`（如 `svcd.services`、`svcd.flow_targets`）；capability 是
  `svcd.` 后面的短名。它不出现在 registry 里，`flow.targets` 用
  `state: "tool"` / `kind: "core"` 投影，没有作者声明的 `outputSchema`。
- 校验查管理工具表：未知工具是 `flow.target`；`cache` 只允许 `effect: read` 的工具；
  入口 `effect` / `idempotent` 的强度检查与普通能力相同；`stream` 在 `svcd.*` 上拒绝。
- 运行时由 daemon 在引擎 tick 之后把调用交给控制通道，方法与 User/Admin 端点沿用
  控制面的定义；失败按 `Problem` 投影成普通 `Failure`。默认超时取工具表里的值，
  step 的 `timeout` 仍可覆盖。
- 管理工具没有事件通道；step 取消只放弃等待，已受理的控制命令可以继续完成（例如
  install / start）。需要回滚时在 flow 里写补偿步骤。
- flow 运行在 daemon 内部，没有额外的调用方身份档位：能写 flow 定义与能调用 Admin
  工具是同一权限级。`flow.targets` 的 `tier` 是控制面事实，不是 flow 运行期的 ACL。
- 内置 `svc` 仍是合法 target，旧定义不受影响；编辑器只是不再把它列进新节点来源。

### 2.3 触发器

`flow.triggers` 是最多 8 条定时规则；`id` 在流内唯一，手动 `flow.trigger` 不写进数组。

- `interval`：`every_secs` 取 1..=604800，武装后等一个完整周期再首次触发。
- `cron`：固定 6 段 `秒 分 时 日 月 周`，秒 0..=59。5 段不再是合法输入，会得到
  `flow.trigger` 加载错误。
- 时区只接受固定 offset（`+08:00` / `-05:00`，默认 UTC），没有 IANA 时区与 DST；
  「下一次触发」按该 offset 的墙钟计算，严格晚于武装时刻，可以落在非整分秒。
- 字段支持 `*`、`a-b`、`a,b`、`*/n`、`a-b/n`、`a/n`，月份/星期名（`JAN` / `MON`）；
  `@hourly` / `@daily` / `@weekly` / `@monthly` / `@yearly` 展开为 6 段，秒段为 0。
- DOM/DOW 的 Vixie 规则不变：任一字段带 `*` 时两个字段 AND，两个都受限时 OR；
  八年窗口内一次都不匹配的表达式在加载期拒绝。

```json
{"id": "nightly", "kind": "cron", "expr": "0 0 3 * * *", "tz": "+08:00"}
```

---

## 3. 结果格

### 3.1 步骤状态

| 状态 | settle | output | 额外字段 | 含义 |
|---|---|---|---|---|
| `pending` | 否 | — | — | 尚未准入或尚未派发 |
| `running` | 否 | — | — | 至少一次调用在飞 |
| `succeeded` | 是 | 有 | — | 调用成功，或值节点求值成功 |
| `failed` | 是 | 无 | `class`、`detail` | 调用/求值最终失败 |
| `skipped` | 是 | 无 | `skip_reason` | 图决策没有准入 |
| `cancelled` | 是 | 无 | — | run 被取消，或 run 级失败时尚未 settle |

**settle** = 不是 `pending` / `running`。一旦 settle，本 run 内不再改变。

不变量：

- `succeeded` 一定有 output；`failed` 一定有 class/detail；`skipped` 一定有 reason；
  `cancelled` 没有 output。
- `attempts` 是这个 step 的累计派发次数；loop item 另有 per-item attempts。
- `cached` / `resumed` / `queue_ms` 是来源/等待标记，不是状态。

### 3.2 run 状态

| 状态 | 终态 | 含义 |
|---|---|---|
| `queued` | 否 | 已入队，等并发/每流名额 |
| `running` | 否 | 正在调度 |
| `paused` | 否 | `pause_reason` 为 `gate` 时等 `flow.approve`；为 `interrupted` 时等 `flow.recover`；为 `manual` 时等操作员 `flow.continue`（v4：`flow.runs.continue`） |
| `succeeded` | 是 | 没有硬失败；有入口时入口成功 |
| `failed` | 是 | 有硬失败，或入口被跳过 |
| `cancelled` | 是 | 被用户/墙钟/父 run/暂停超时取消 |

`partial` 是**记录标志**，不是状态；含义见 §5.4。

---

## 4. 就绪与汇合

### 4.1 一次准入的顺序

1. **settle 屏障**：这个 step 的全部 `needs` 都 settle，才进入判定。
2. **join**：对全部 `needs` 的终态做一次判定。不通过 → `skipped(join)`，**不求值 `when`**。
3. **when**：通过 join 后求值一次。`false` → `skipped(when)`；求值出错 →
   `failed(implementation_error)`。
4. **值节点**：直接求值 `output`，结算。
5. **gate**：`gate: true` 且未批准 → 整条 run 进入 `paused`，不派发。
6. **派发**：调用步骤交给调度器；loop/repeat 可能发起多次调用。

### 4.2 关键规则

- **屏障是全局的**：`any_success` / `quorum` 也等全部前驱 settle。输家不会被取消，
  不会有“谁先成功谁先跑”。这是有意的：副作用不可撤销，贸然取消更危险。
- **`needs` 是唯一的调度边**。`$from` 引用**不创建边**；加载期要求被引用的 step 是
  `needs` 的传递祖先，所以“只引用、不写 need”会在加载期被拒，而不是运行期偷偷等待。
- **`needs` 是集合**：重复、自身、未知、成环都在加载期拒绝；每步最多 64 条。
- **零 `needs`**：启动即就绪。此时 join 按空集判定：`all_success` / `best_effort` /
  `no_failure` 通过；`any_success` 不通过；`quorum` 不能声明。
- **`when` 是节点属性，不是边**；v1 不能表达“这条边满足才触发”。要做条件分支，用
  互补的 `when` + 合适的 join（见 §13 的金样例 2）。`when` 对 loop/repeat 只求值一次
  （进入循环前），不是每个 item/round 都判。
- **`when` 作用域**：`/input`、`/const`、祖先 `/steps`；**没有** `/reply`、`/run`、
  `/item`、`/index`。它必须求值为布尔；字面量非布尔在加载期拒绝，运行期非布尔是 step 失败。
- **skip 是 settle 的第三态**，下游看到的是“不是 succeeded”，不是“失败”。

### 4.3 join 模式

| mode | 准入条件 | `count` | skipped 算通过? | 备注 |
|---|---|---|---|---|
| `all_success` | 每个 need 都 `succeeded` | 不接受 | 否 | 默认 |
| `any_success` | ≥1 个 need `succeeded` | 不接受 | 否 | 仍然等全部 settle |
| `quorum` | ≥`count` 个 need `succeeded` | 1..=needs 数 | 否 | 全屏障后计数 |
| `best_effort` | 全部 settle 即通过 | 不接受 | — | 不看结果 |
| `no_failure` `[P0]` | 每个 need ∈ {`succeeded`,`skipped`} | 不接受 | 是 | 缺的 if/else 谓词 |

`no_failure` 的含义是“没有一个失败”，不是“全部成功”。它让“未走的分支”不毒化下游，
同时仍然拒绝真正的失败；`best_effort` 做不到后者。

### 4.4 表达式作用域总表

| 位置 | `/input` | `/const` | `/steps/<id>` | `/reply` | `/item`·`/index` | `/acc`·`/chunk` | `/run` |
|---|---|---|---|---|---|---|---|
| `steps[].input` | ✓ | ✓ | 祖先 | — | 仅 loop | — | — |
| `steps[].output` | ✓ | ✓ | 祖先 | ✓（仅调用步骤） | 仅 loop | — | — |
| `steps[].when` | ✓ | ✓ | 祖先 | — | — | — | — |
| `loop.over` | ✓ | ✓ | 祖先 | — | — | — | — |
| `loop.filter` | ✓ | ✓ | 祖先 | — | ✓ | — | — |
| `repeat.until` | ✓ | ✓ | 祖先 | ✓ | — | — | — |
| `stream.fold.acc` / `chunk` | — | — | — | — | — | ✓ | — |
| `on_complete` / `on_error` 的 `input` | ✓ | ✓ | 任意 step | — | — | — | ✓ |

说明：

- **祖先** = 当前 step 沿 `needs` 的传递闭包；通知映射可以读任意 step。
- **值节点没有 `/reply`，也不能声明 `input`**：它的 `output` 只读 `/input`、`/const`、
  祖先 `/steps`。
- `$map` / `$filter` / `$reduce.each` 是表达式内部的逐项作用域：继承外层根，额外可见
  `/item`、`/index`；`$reduce.each` 还可见 `/acc`。
- `stream.fold` 的两个表达式是特例：只读 `/acc` 与 `/chunk`，**看不到** `/input`、
  `/const`、`/steps`、`/reply`、`/run`。
- `when` 的帮助文本如果写 `/run`，那是错的；`/run` 只在完成通知里。

---

## 5. 失败与跳过传播

### 5.1 调用失败与重试

- 一次调用失败带 `Failure { class, detail, retry }`；`retry` 的形状（`Never` / `After` /
  `Now`）决定类别是否可重试。
- 只有**可重试类别 + 安全门**（`read` 或幂等写）才会自动重试；次数取
  `step.retry.attempts` > `stream` 的 1 > 全局 `flow_retry_attempts`；退避受 step 与全局帽夹取。
- 每次 attempt 都是一次调用，计入 run 的调用预算。
- 确定性的 stream 失败（溢出、fold 表达式错）以 `Never` 为准，优先于可重试的调用失败。

### 5.2 两个正交的轴

| 轴 | 管什么 | 不做什么 |
|---|---|---|
| `join` | 这个 step 准不准入 | 不决定 run 成败 |
| `on_error` | 这个 step 的失败要不要让 run 失败 | 不决定下游准不准入 |
| `partial` | 记录“有失败被容忍” | 不是状态，不参与准入 |

`on_error` 的值：

- `fail`（默认）：失败是**硬失败**；run 在全部 step settle 后判 `failed`。
- `continue`：step 仍记 `failed`，下游 join 仍按 `failed` 判，但这条失败不让 run 失败。
- 入口 step **不得**用 `continue`：入口失败被容忍会让调用方拿到 `null` 而不自知。

**硬失败不是 fail-fast**：它先被记录，其他已就绪分支继续跑到 settle，最后统一判 run。
只有 run 级失败/取消（预算、墙钟、用户取消）才会立刻取消在飞分支。

### 5.3 上游状态如何影响下游

| 上游终态 | `all_success` | `any_success` | `quorum(n)` | `best_effort` | `no_failure` `[P0]` |
|---|---|---|---|---|---|
| `succeeded` | 通过 | 计数 | 计数 | 通过 | 通过 |
| `failed` | 拒绝 | 仅当其它 need 有成功 | 仅当其它成功数够 | 通过 | 拒绝 |
| `skipped` | 拒绝 | 不计数 | 不计数 | 通过 | 通过 |
| `cancelled` | run 已取消，不再准入 | 同左 | 同左 | 同左 | 同左 |

**跳过会传播**：默认 `all_success` 会把 skipped 当成“不通过”，于是下游也 skipped，继续
向下。要让“未走的分支”不毒化下游，用 `no_failure`；`best_effort` 也能放行，但它同时
容忍真正的失败。

**跳过的步骤没有 output**。读 `/steps/<id>/output` 是 `Missing` → `implementation_error`；
用 `$default` / `$exists` / `$if` 守卫。`best_effort` 只放宽准入，不把值变成 null。

### 5.4 `partial`

`partial` 只在一个 run 终态为 `succeeded` 时有展示意义。语义（#625 已实现）：

> `partial = true`，当且仅当至少有一次失败被容忍：
> - 某 step 终态 `failed` 且 `on_error: "continue"`；或
> - 某 loop 有 item 失败但仍在 `max_failures` 内，step 最终 `succeeded`。

**条件跳过不算 partial。** 一条正常的 if/else 流只走一个分支，另一个分支 skipped，
这不是“部分成功”；#625 起 skipped 不再算 partial。

### 5.5 失败聚合

- run 的 `error.class` / `error.detail` 取**按 step id 排序的第一个** `on_error: "fail"`
  失败步骤；其他失败仍在各自的 step 记录里。
- 入口被跳过时，detail 会列出各 need 的终态（最多 8 个），例如
  `a=skipped(when), b=failed(timeout)`。
- 失败类别使用 `kernel::failure::Class`；不新增 flow 专属类别。

---

## 6. run 终态与回复

按优先级从高到低：

| 优先级 | 条件 | run 终态 | reply / error | 未 settle 的步骤 |
|---|---|---|---|---|
| 1 | 用户取消、墙钟超限、pause 超时、父 run 取消 | `cancelled` | `Err(cancelled)` | 全部 `cancelled` |
| 2 | run 级预算（调用数/输出字节）超限 | `failed` | `Err(implementation_error, 预算 detail)` | 全部 `cancelled` |
| 3 | 任一 `on_error: "fail"` 的步骤 `failed` | `failed` | `Err(第一个失败的 class/detail)` | 已全部 settle |
| 4 | 有入口，入口 `succeeded` | `succeeded` | `Ok(入口步骤的 output)` | — |
| 5 | 有入口，入口 `skipped` | `failed` | `Err(implementation_error, 入口 skip detail)` | — |
| 6 | 无入口（0 capability），没有硬失败 | `succeeded` | 无 reply | — |

规则：

- 有入口时，**硬失败优先于入口成功**。入口只决定返回值是哪个步骤，不赦免别的失败。
- 入口 `failed` 一定命中第 3 行（入口不能用 `continue`）。
- 无入口的 run 只能由触发器或手动 `flow.trigger` 启动（能力调用要求入口能力）；
  它没有 reply，但可以有 `partial` 和被容忍的失败。
- `partial` 在判定终态前计算；在 `failed` / `cancelled` 上不用于判断，以 state/error 为准。
- 通知选择：`succeeded` → `on_complete`；`failed` / `cancelled` → `on_error`；
  `partial` 不改变选择（succeeded + partial 仍走 `on_complete`）。
- `/run` 只在通知映射里可见，字段是 `id` / `flow` / `state` / `partial` / `trigger` /
  `queued_at` / `started_at` / `finished_at` / `result` / `result_bytes` /
  `result_preview` / `error` / `steps`（`id`、`state`、`class`、`attempts`、`duration_ms`）。
- 终态后先交付 entry reply / 通知，再做 retention sweep 与 blob GC（ADR-0055）；被
  prune 的输出在重放/重跑需要时显式报 `output_pruned`。

---

## 7. call policy 矩阵

策略改变“这次调用怎么执行”，不改变 §4/§5/§6。

| 策略 | 粒度 | 改变什么 | 限制 / 记录 |
|---|---|---|---|
| `timeout` | 每次调用（attempt/item/round） | 超时取消这次调用 | step 记 `failed(timeout)`；子流调用会取消子 run |
| `retry` | 每次调用 | 重新派发同一次调用 | 类别 + 安全门；次数/退避夹取；每次 attempt 计入调用预算 |
| `gate` | 每个 step | 派发前把 run 停进 `paused` | 一次批准只放行首次派发；loop/repeat 后续不再停；值节点禁止；paused 不占名额、不计墙钟 |
| `cache` | 每次调用 | 命中时用已存值代替调用 | 仅 `read` 且无 `stream`；resume 绕过；命中不占 target 名额/调用预算 |
| `stream` | 每次调用 | 把 data 事件折成同一个 reply | `collect` / `fold`；不能与 loop/repeat 同用；每次 attempt 重置 |
| `loop` | 每个 step | 对数组逐项调用 | `max` 1..1000、`parallel` 1..64、`max_failures` 0..max；每 item 计数/占名额 |
| `repeat` | 每个 step | 同一调用重复到 `until` 为真 | `max` 1..1000、`interval_ms` 0..60000；不能与 loop/stream/cache 同用 |
| `notify` | 每个终态 run | 调一次插件能力 | 只能插件；`on_complete` / `on_error` 各一个；失败不改变 run |

`checkpoint` 不再是 call policy；v3 的 journal / 恢复 / 重放见 §10 与 ADR-0055。

补充：

- **loop 输出**：按 item 顺序的数组；`filter` 掉的项**完全省略**；容忍的失败项占 `null`
  位（保持索引对齐）；`loop.total` 是过滤前项数，`filtered` 是被过滤数。
- **repeat 输出**：最后一轮的 reply，再走 step 的 `output` 映射；`until` 看到的是原始
  reply，且可见 `/input`、`/const`、祖先 `/steps`。
- **gate 的 paused**：已派发的调用继续按自己的 deadline 结算；新派发停止；暂停时长在
  批准后从墙钟预算里扣掉；`flow_pause_timeout_secs` 到期按取消处理。
- **cache 的 key**：target + 解析后的 input + 服务 binding/版本；超过 1 MiB 不缓存；
  条目按 LRU 淘汰。只有整步全部命中才在记录里记 `cached`。
- **stream 的值**：先成为 `/reply`，再走 `output` 映射；下游读
  `/steps/<id>/output`。`max_events` / `max_bytes` 只对 collect 有效；fold 的边界是
  自己的表达式与 step timeout。
- **notify 的 `/run`**：见 §6；通知调用失败只写 `notification.state=failed`，不改变
  run 状态；daemon 重启后 pending 通知会被标 failed，不重发。

---

## 8. 预算与背压

三层预算 + 背压，**不是所有超限都等于 run 失败**。

| 层 | 键 / 常量 | 数什么 | 超限结果 |
|---|---|---|---|
| 定义期 | `MAX_STEPS` 128、`MAX_NEEDS` 64、映射 2048/32、表达式 2048/32、`MAX_LOOP_ITEMS` 1000、`MAX_TRIGGERS` 8、`MAX_FLOW_DEPTH` 8 | 静态图/表达式规模 | 加载期 `flow.limit`，定义被拒 |
| run · 调用 | `flow_max_steps_per_run`（默认 1024） | 每次 attempt/item/round 的调用 | run `failed`，在飞/未跑步骤 `cancelled` |
| run · 字节 | `flow_max_bytes_per_run`（默认 8 MiB） | 成功 step 的 mapped output 序列化字节 | run `failed`，在飞/未跑步骤 `cancelled` |
| run · 墙钟 | `flow_max_run_secs`（0 = 不限） | run 从 started 起的墙钟 | `cancelled`（与 `flow.cancel` 同路径） |
| run · 求值 | `flow_max_eval_nodes` / `flow_max_eval_walked_bytes` / `flow_max_eval_scans` | 表达式节点、`$reduce` 走过的字节、数组扫描 | step `failed(implementation_error)`；`on_error` 决定 run |
| 准入（全局 + 每流） | `flow_max_runs`（根 run）、`flow_runs_per_flow`、`flow.limits.max_runs` | 并发根 run、每流 run | 排队；不失败 |
| 每 run 并行 | `flow_parallel_steps`（默认 8）、`flow.limits.max_parallel_steps` | 同时在飞调用 | 未派发的 step 留 `pending`；不失败 |
| 每 target | `flow_target_concurrency` | 该服务在飞调用 | step 留 `pending`；不失败；`queue_ms` 记等待 |
| 队列 | `flow_queue`（默认 64） | 等名额的根 run | 提交返 `busy`；触发器丢弃本次 |
| 暂停 | `flow_pause_timeout_secs`（0 = 不限） | gate 等待 | 取消 run |
| 缓存 | `flow_cache_max`（默认 10000） | 缓存条目 | LRU 淘汰；不影响正确性 |
| 事件记录 | 每 step 256 条 / 64 KiB；每 run 256 KiB；队列 1 MiB | 记录的事件 | 丢弃并标 `events_truncated` / `events_dropped`；不失败 |
| journal 上限 | `flow_journal_max_events` / `flow_journal_max_bytes` | 活跃 journal segments | 默认 `pause`；`compact` 切段；`fail` 终态 |

规则：

- **调用预算只数调用**：值节点、cache 命中不计；每次重试/item/round 都算。
- **字节预算只数成功 step 的 output**：不数输入、不数事件、不数失败步骤的中间值。
- **墙钟在 tick 边界检查**；求值内部不读时钟。暂停中的 run 不计自己的暂停时长；
  子 run 暂停时父 step 的 deadline 冻结，但父 run 的墙钟不冻结（已知边角，P2）。
- **背压不是失败**：target 名额满、每流名额满、队列满都是“等”或 `busy`，不是 step 的
  失败类别；`busy` 按可重试类别处理。
- **求值预算是 step 失败**，不是 run 级失败；只有 `on_error: "fail"` 才把 run 判失败。

### 8.1 部署档（#727）

上表的**硬上限**由部署档给出（`svcd.conf` 的 `profile`，默认 `auto` 按内存预算推导；
档位表见 [flow IR 与 runtime 规格](specs/2026-12-07-flow-ir-and-runtime.md) §23.3）；
默认值仍是文档里的默认，只是被档位上限压低。关系是：

- **默认值**取 `min(文档默认, 档位上限)`，不产生覆盖说明；写进 `svcd.conf` 的值只能
  收窄，超出的被夹取，启动报告里的原因记 `profile-cap`（`svc status --resources` 可看）。
  夹取面：`flow_parallel_steps`、`flow_max_steps_per_run`、`flow_journal_max_events`、
  `flow_journal_max_bytes`、`flow_cache_max`。
- **加载期**：文档 `contract.limits` 超过档位上限 → `flow.limit.nodes` / `flow.limit.depth`；
  `contract.requirements` 要求档位不保证的能力时也拒绝（`flow.requirement.*`）：
  `ui: required` 在 edge、`event_ingress: required` 在 edge/pc、`network: inbound` 在 edge、
  `storage: shared` 一律（平台存储只在 hosted 形态）。`memory` 是自述档位，不拒绝。
- **数值是 provisional**：档位表按 §23.3 接线，真实标定由实测票收敛；调大内存预算不会
  让 edge 变成 server，档位上限是部署承诺。

---

## 9. 取消、暂停与子流

### 9.1 取消路径

| 触发 | run 终态 | 步骤 | 子 run | reply |
|---|---|---|---|---|
| `flow.cancel` | `cancelled` | 未 settle → `cancelled` | 级联取消 | `Err(cancelled)` |
| `flow_max_run_secs` | `cancelled` | 同上 | 级联取消 | `Err(cancelled)` |
| `flow_pause_timeout_secs` | `cancelled` | 同上 | 级联取消 | `Err(cancelled)` |
| 父 run 取消 | 父/子都 `cancelled` | 父未 settle → `cancelled` | 级联取消 | `Err(cancelled)` |
| 父 step 超时 | 父 run 按 `on_error` | 父 step `failed(timeout)` | 子 run `cancelled` | 父 run 的 `on_error` 决定 |
| 子 run 被外部 `flow.cancel` | 子 `cancelled` | 父 step `failed(cancelled)` | — | 父 run 继续，按 `on_error` 收口 |

run 级预算失败（调用/字节）走“立即取消”路径：未 settle 的步骤记 `cancelled`，run
记 `failed`，不是逐级等待。

### 9.2 暂停（gate / interrupted / manual）

- `paused` 有三种 reason：
  - `gate`：派发前停下，等 `flow.approve`；
  - `interrupted`：`step.dispatched` 已落盘、result 未知的非幂等调用，等 `flow.recover`；
  - `manual`：操作员从控制台暂停，等 `flow.continue`；只停后续调度，已派发 step 照常收尾。
- 派发前把整条 run 停进 `paused`，记 `gate_step` / `paused_at`；不派发新调用，已派发的
  按自己的 deadline 结算。
- `flow.approve` 批准：回 `running`，`approvals` 追加一条，暂停时长从墙钟预算扣掉。
- `flow.continue` 继续手动暂停：回 `running`，不取消、不重跑；暂停时长同样从墙钟预算扣掉。
  重启后 manual paused run 保持 `paused`，仍可 `flow.continue`。
- 一次批准只放行当前 step 的**第一次**派发；loop/repeat 后续的 item/round 不再停。
- paused 不占 `flow_max_runs` / 每流名额；批准/继续时重新竞争名额，竞争失败返回 `None`。
- 值节点不能声明 `gate`（加载期拒绝）；`cache` 命中也要先过闸。
- `flow_pause_timeout_secs` 到期按取消处理；`manual` 暂停不受它影响，gate / interrupted / journal_limit 仍按各自路径计时。
- `interrupted` 的 `flow.recover` 动作见 §10.3；`gate` 仍只走 `flow.approve`。
- **v4 实现**：`flow.runs.pause` / `flow.runs.continue`（HTTP `POST /api/v1/runs/{id}/pause|continue`，
  202 `{run_id, accepted: true}`）按上面的 `manual` 语义落地——每条 run 一份共享暂停令牌，
  引擎在派发边界（节点派发前、重试/子流的下一次 attempt 之前）检查并只写一次
  `run.paused(manual)`；继续写 `run.resumed` 并跳过已完成节点，不重跑；子 run 共享父 run 的令牌。

### 9.3 子流

子流就是“step 的 target 是另一条 flow 的入口能力”，细节见
[flow-subflows.md](flow-subflows.md)。语义要点：

- 子 run 是独立 run：自己的预算、并发、journal、retention、取消与记录；父记录不维护 children。
- `flow_max_runs` 只数根 run；子 run 仍受 `flow_queue` 与每流上限约束。
- 父取消 / 父 step 超时会取消子 run；子 run 取消**不**反推父 run 状态。
- 子 run 停在闸门时，父 step 的超时冻结；恢复后继续算。
- 静态深度上限 8；每次 attempt / loop item / repeat round 调用各产生一条子 run 记录。
- 父只保留 child run 的 output；child run 的 per-item 输出由 child 自己的 retention 处理，
  不做跨 run 级联 prune（ADR-0055）。

---

## 10. journal、恢复与重放

> 状态：**[ADR-0055](adr/0055-flow-journal-is-the-authority.md) v3 契约，已接线**。
> journal 是 run 的权威：同一 run 跨重启恢复、`flow.recover`、通知 outbox、
> `flow.journal.compact`（#692）、loop item 级重放与 `flow.replay`（#693）、
> retention/prune（#694）与删除 v2 checkpoint/resume（#695）都已落地；
> 实现状态见 §14。

### 10.1 一个权威

- 每条 run 一个或多个 append-only segment：`<data>/flow-runs/<run-id>.journal.<first_seq>.jsonl`
  + `journal.meta`；step 的输入/输出写内容寻址 blob，journal 只存 `sha256:` 引用。
- `<run-id>.json` 是从 journal 重建的**只读快照**（列表/UI/审计），不是第二份真相。
- 不再读写 `<data>/flow-checkpoints/`；旧目录不迁移、不自动删，由用户自行归档。
- `flow_checkpoint` / `flow_checkpoint_max` / `flow_checkpoint_keep_days` 与
  `flow.checkpoints` / `flow.checkpoint.clean` 已删除，不做历史兼容。

### 10.2 启动恢复

重启后**同一 run 继续**，run id 不变：

| 恢复前 | 动作 |
|---|---|
| `queued` | 重新入队 |
| `paused(gate)` | 恢复暂停，等 `flow.approve` |
| `paused(interrupted)` | 等 `flow.recover` |
| `running` | 按 §10.3 处理未完成 step |

`flow.resume` 只用于**已终态 run 的重跑**，产出新 run（`resumed_from`）；同一 run 的
继续叫「恢复」，不叫 resume。

### 10.3 未完成 step 与未知副作用

一次调用的生命周期是 `intent → send → accept → execute → completion`。只有
`step.dispatched`、没有 `step.completed` 的 step 是**未知**：

| 契约 | 动作 |
|---|---|
| `effect: Read` | 自动重试 |
| `effect: Write` + `idempotent: true` | 带 idempotency key 自动重试 |
| `effect: Write` + `idempotent: false` | 暂停同一 run（`paused` + `pause_reason: interrupted`） |
| 契约缺失 / 目标消失 | 暂停同一 run |

每流可有 `recovery: auto | pause | fail` 覆盖默认；默认 pause。

操作员动作：

```
flow.recover <run> [--step <id>] [--item <n>] --retry | --fail | --success
             [--output <json>] [--note <text>]
```

- `--retry`：重新派发未知 step/item（至少一次）；派发前写 `step.recovery_decided{retry}`。
- `--fail`：step 结算为 failed（detail = `interrupted, recovered by operator`）；
  run 按既有 `on_error` / join 走。
- `--success`：必须带 `--output`（显式 `null` 可），值是这一步的 **mapped output**，
  不再跑 `output` 映射；记 `operator: true`；不允许无 output 的假成功。
- `flow.approve` 只用于 gate；`flow.resume` 只用于重跑。
- `flow_pause_timeout_secs` 继续管超时；默认 0 = 一直等。

loop/repeat 的恢复粒度是 item/round（#693）：

- loop 每项写 `step.dispatched{item}` / `step.completed{item}` /
  `step.settled{item}`；repeat 每轮带 `round`。已成功项的 mapped
  output 存在 blob 里，恢复时直接复用。
- 重启后从第一个未完成 item/round 继续；已完成未结算的项按记录的 reply 重算
  output 映射后结算，未知在飞项按 §10.3 的表格分流。
- `flow.recover --step <id> --item <n>` 逐项裁决：还有未裁决的项时同一
  run 保持 `paused(interrupted)`，全部裁决完才继续。
- snapshot 只存紧凑 item 状态（状态位 + output 引用），不复制 outputs；
  journal 上限可以在 item 边界触发 compact。

### 10.4 重放

- **audit replay**：`flow.replay <run>` 只读返回时间线（事件、输入/输出摘要、
  attempt/item/round/class/detail），不调用能力（#693）。
- **result replay**：`flow.resume <run> [--from <step|step#item>] [--force]` 用 journal
  与 compact snapshot 里的上游输出重跑下游；产出新 run（`resumed_from` / `resumed_step` /
  `resumed_item`）。不再依赖 v2 checkpoint（#693）；compact 删掉的前缀从 snapshot 继承（#697）。
- **失败不留 run**：resume 的 loop 种子校验（`loop.over` 非数组、item 越界）或最终
  record 写入失败时，刚提交的 run 从 `runs` / queue / record / journal 撤销，后续 tick
  不再派发（#701）；撤销失败返回 `Internal` 并记日志，不静默。已 prune 的前缀 item
  仍在 submit 前报 `output_pruned`。`--from step#item` 的 item 必须小于 loop 元素数，
  `#len` 也算越界。
- **verify replay**：`flow.replay <run> --verify` 用记录的输入重算 `input` /
  `output` 映射并与摘要比较；不一致报 `replay drift`。
- **不做 deterministic replay**：表达式封闭确定性，插件副作用不可重放；记录结果即可。
- 已 prune 的输出，重放/重跑需要时显式报 `output_pruned`（verify 的 `pruned`
  列），不静默 null。
- 带 `$stream` 输入的步骤仍不能作为 resume 的起点。

### 10.5 保留与 prune

- **配置**：全局默认在 `svcd.conf`——`flow_retention_loop_items = all | failed | none`
  （默认 `failed`）、`flow_retention_step_output = keep | drop`（默认 `keep`）、
  `flow_retention = on | off`（调试总开关，默认 on）。流级写
  `flow.retention { loop_items, step_output }`，step 级写
  `steps[].retention { loop_items, step_output }`；step 覆盖流、流覆盖全局。
- **执行中**：每个 loop item 的 mapped output 写 blob + journal；snapshot 只存状态位
  与 blob 引用，不复制 per-item outputs。
- **loop 边界**：只有成功的 loop 才 prune。`all` 全留；`failed`（默认）释放成功项、
  留下失败/被容忍失败项的结算事件；`none` 同样释放成功项。失败 item 本来就没有
  mapped output（输出位是 null），所以 `failed` 与 `none` 在 blob 层面相同；`none`
  是显式的「不要任何 item 结果」声明。
- **run 终态**：step output 按 `step_output` 处理；成功、失败、取消默认都是 `keep`。
  顺序：run 终态 → entry reply / notification → retention sweep → blob GC。
  `drop` 同时释放该 step 的 step output 与 loop item blobs。
- **GC 不维护引用计数表**：每次 GC 扫 journal/snapshot，把引用归到 `(step, item)`
  或「永不 prune」（run/step 输入、通知参数、记录文件）；只有 owner 被
  `output.pruned` 标记的 output 引用才算死。同一内容被别的 scope 引用时不会误删；
  解析不了的文件按「全部引用都活着」保守处理。终态 run 的记录被
  `flow_runs_max` / `flow_runs_keep_days` 淘汰时 journal/snapshot 一起删，随后再跑
  blob GC。
- **debug no-prune**：`flow_retention = off` 时不写 `output.pruned`、也不删任何 output，
  磁盘会持续增长；只用于排查。
- 成功 run 的 output 已 prune 时，`flow.resume --from` 需要它则拒绝 `output_pruned`；
  `flow.replay --verify` 的 `pruned` 列同样列出这些 blob。失败 run 的 step output
  默认保留；但先前已成功结算的 loop 边界仍可能 prune 过 item。

### 10.6 事件与 fsync

| 事件 | 关键字段 | 写入点 |
|---|---|---|
| `run.queued` | input、trigger、revision、binding | 入队、返回 run id 前 |
| `run.started` | — | 开始调度 |
| `step.admitted` | join、needs、when | 准入判定后 |
| `step.dispatched` | target、attempt、item、input、call id、capability version | `invoke` 前 |
| `step.completed` | state、output、class、detail | 调用完成后 |
| `step.settled` | 终态、output、cached/resumed | 写回 run 记录/预算后 |
| `gate.paused` / `gate.approved` | note | gate 进入/批准 |
| `run.paused` / `run.resumed` | reason、from | 暂停/恢复 |
| `step.recovery_decided` | retry/fail/success、output、note | `flow.recover` |
| `run.finished` | state、error | 终态 |
| `notification.queued/sent/failed` | target、state | 通知 |
| `output.pruned` | scope、step、item、output、reason | 保留策略删除 |
| `journal.truncated` | from、to | compact 删旧段 |

- 强制 fsync：`run.queued`、`step.dispatched`、`step.completed`、`run.finished`、
  `notification.queued`、`gate.paused` / `gate.approved`、`step.recovery_decided`。
- `flow_journal_fsync = event | tick`；默认 `tick`；tick 的 commit 必须在 invoke / ack /
  外部可见动作之前。`event` 留给测试、排查与 tiny 档。
- journal 写失败 fail closed：不派发，run 进 `paused(reason: storage)` 或 failed。
- 单 run 的保留上限是策略（§10.7），不是硬 50,000；超限按 `on_exceed` 处理，不静默丢。
- snapshot 正常在 step 边界写；compact 允许 loop item 边界，两者都只存紧凑状态
  （状态位 + output 引用），不复制 per-item outputs。

### 10.7 上限与 compact

- 上限是策略，不是硬 50k（`svcd.conf` 用扁平键）：

  ```ini
  flow_journal_fsync = event | tick          # 默认 tick
  flow_journal_max_events = 50000            # 0 = 不限
  flow_journal_max_bytes = 67108864          # 0 = 不限；只算 journal segments，不算 blob
  flow_journal_on_exceed = compact | pause | fail   # 默认 pause
  ```

- 两个阈值先到先触发；计数在 compact / segment 切换后按保留段重算。
- **默认 `pause`**：在下一次安全边界（step 或 loop item settle 后）进入
  `paused(reason: journal_limit)`；不丢事件；允许当前 in-flight 批次少量溢出；
  操作员用 `flow.journal.compact` 或提高上限后 resume。
- **`compact`**：在安全边界写 snapshot（正常 step 边界；大 loop 允许 item 边界），
  切新 segment，删掉 snapshot 之前的 segment；写 `journal.truncated{from,to}`。
  replay 在缺口处显式提示；`flow.resume` 从 snapshot 继承被删区间里的 step/item
  output，已 prune 的输出仍拒绝 `output_pruned`；不删未 snapshot 的尾部。
- **`fail`**：终态失败，保留 journal 现场，不删。
- 分段是硬要求：单文件 append-only 不能安全删前缀；用
  `<run>.journal.<first_seq>.jsonl` + `journal.meta`。
- `max_bytes` 只算 journal，不算 blob；视频等大对象仍由 retention 管。

### 10.8 嵌套

- v3 只支持 **subflow 嵌套**：outer loop step 调 child flow，child flow 内再 loop；
  child run 有自己的 journal/retention，父只保留 child run 的 output。
- 同一 flow 内嵌套 loop 不做（G7 #689 已关）；不做跨 child run 的 per-item 级联 prune。

---

## 11. `admission` 决策轨迹 `[P0]`

`SkipReason::Join` 只说“没准入”，不说为什么。目标形状（加在 `StepRecord` 上）：

```json
{
  "admission": {
    "join": "quorum",
    "count": 2,
    "admitted": true,
    "needs": {"a": "succeeded", "b": "succeeded", "c": "failed"},
    "when": true
  }
}
```

规则：

- **只在准入被求值时出现**。从未就绪（取消/未跑到）的步骤没有这个字段。
- `join`：生效的模式字符串（含 `no_failure`）。
- `count`：只在 `quorum` 出现。
- `admitted`：join 是否放行。`false` 时步骤是 `skipped(join)`。
- `needs`：每个声明的 need 在判定时的终态；最多 `MAX_NEEDS = 64` 项。
- `when`：只在 join 放行且声明了 `when` 时出现；join 拒绝时 `when` 不求值，省略。
- 只加字段，不改旧记录的反序列化；旧记录没有它时按“未记录”处理。
- 目的：让一条 run 记录单独回答“这个 step 为什么跳过/为什么没准入”，不依赖当前定义。

---

## 12. 非目标

- 通用工作流引擎 / BPMN：人工任务队列、子流程编排语言、运行期动态图。
- 事件驱动：触发器只有 manual / interval / cron；不做 webhook / 消息触发。
- 竞速 / 对冲：`any_success` 不取消输家；要竞速另立 ADR（v2）。
- 分布式 / 多节点调度、多租户配额、计费。
- 补偿事务 / saga：失败不自动回滚副作用。
- 表达式里的任意代码、函数、循环：封闭算子 + 有界遍历。
- 任意嵌套迭代：v3 只支持 subflow 嵌套（child run 独立 journal/retention）；同一 flow
  内嵌套 loop 明确不做（G7 关闭，ADR-0055 Out of scope）。loop/repeat/stream 的组合
  矩阵由加载期约束。
- 跨边条件：`when` 是节点属性，不是边属性（v2 再考虑）。

---

## 13. 金样例

> `demo.*` 是示意 target；真实 `flow.validate` 需要目标服务存在。P0 样例已在 #625
> 落地；示例中的 target 仍是示意。

### 金样例 1：`any_success` 仍然等输家

```json
{
  "schema": 1,
  "id": "ex-any-success",
  "version": "1.0.0",
  "desc": "any_success 仍然等输家",
  "flow": {
    "steps": [
      {"id": "a", "target": "demo.a", "on_error": "continue"},
      {"id": "b", "target": "demo.b"},
      {"id": "pick", "target": "demo.pick", "needs": ["a", "b"],
       "join": {"mode": "any_success"}}
    ],
    "capability": {
      "name": "pick",
      "desc": "选一个成功结果",
      "output": "pick",
      "effect": "read",
      "idempotent": true
    }
  }
}
```

假设 `a` 以不可重试失败结束，`b` 仍在飞：

| step | 终态 | admission |
|---|---|---|
| `a` | `failed`（continue） | 无 needs，join 通过 |
| `b` | `running` → `succeeded` | 无 needs，join 通过 |
| `pick` | 等 `b` settle 后 `succeeded` | `any_success`，`needs: {a: failed, b: succeeded}`，`admitted: true` |

run：`succeeded`，`partial: true`（`a` 的失败被容忍）。

要点：`pick` 不会在 `b` 还在跑时提前开始；输家 `a` 不会被取消。若 `a`、`b` 都失败，
`pick` 是 `skipped(join)`，入口被跳过 → run `failed`。

### 金样例 2：if/else 用 `no_failure` `[P0]`

```json
{
  "schema": 1,
  "id": "ex-if-else",
  "version": "1.0.0",
  "desc": "用 no_failure 收口 if/else",
  "flow": {
    "steps": [
      {"id": "check", "target": "demo.check",
       "output": {"ok": {"$from": "/reply/ok"}}},
      {"id": "yes", "target": "demo.yes", "needs": ["check"],
       "when": {"$from": "/steps/check/output/ok"}},
      {"id": "no", "target": "demo.no", "needs": ["check"],
       "when": {"$eq": [{"$from": "/steps/check/output/ok"}, false]}},
      {"id": "done", "target": "demo.done", "needs": ["yes", "no"],
       "join": {"mode": "no_failure"},
       "input": {"from": {"$if": [
         {"$eq": [{"$from": "/steps/yes/status"}, "succeeded"]},
         {"$from": "/steps/yes/output"},
         {"$from": "/steps/no/output"}
       ]}}}
    ],
    "capability": {
      "name": "run",
      "desc": "if/else 收口",
      "output": "done",
      "effect": "read",
      "idempotent": true
    }
  }
}
```

`check.output.ok = true` 时：

| step | 终态 | 说明 |
|---|---|---|
| `check` | `succeeded` | output 是 `{ok:true}` |
| `yes` | `succeeded` | `when` 为 true |
| `no` | `skipped(when)` | 互补条件 |
| `done` | `succeeded` | `no_failure`：`yes` 成功、`no` 跳过，放行 |

`ok = false` 时角色互换，`done` 仍 `succeeded`。如果 `done` 用默认 `all_success`：
`no` 的 skip 会让 `done` 也 `skipped(join)`；入口被跳过 → run `failed`。这就是 if/else
在 v1 里必须用 `best_effort`（会牺牲失败检测）或 `no_failure` 的原因。

### 金样例 3：`best_effort` 只保证跑，不保证 run 成功

```json
{
  "schema": 1,
  "id": "ex-report-on-failure",
  "version": "1.0.0",
  "desc": "best_effort 只保证跑，不保证 run 成功",
  "flow": {
    "steps": [
      {"id": "probe", "target": "demo.probe", "timeout": 5},
      {"id": "report", "target": "demo.report", "needs": ["probe"],
       "join": {"mode": "best_effort"},
       "input": {"status": {"$from": "/steps/probe/status"}}}
    ],
    "capability": {
      "name": "report",
      "desc": "失败也出报告",
      "output": "report",
      "effect": "read",
      "idempotent": true
    }
  }
}
```

| 变体 | `probe` | `report` | run | 调用方拿到 |
|---|---|---|---|---|
| A：`probe` 默认 `on_error: fail` | `failed` | `succeeded`（best_effort） | `failed` | `Err(probe 的失败)` |
| B：`probe` 加 `on_error: continue` | `failed` | `succeeded` | `succeeded + partial` | `Ok(report.output)` |

（假设 `probe` 的失败不可重试；可重试类别会先耗尽 retry 次数。）

要点：`best_effort` 只改变“下游准不准入”，不改变 run 的失败权威；要让报告真的返回给
调用方，失败分支必须被 `on_error: continue` 容忍。`sample-url-fetch` 的 desc 写
“请求失败也能给出摘要”，但它没有给失败分支 `continue`，按当前规则调用方拿到的是
`Err`，摘要只留在 run 记录里——这正是这条规则的典型误解。

### 金样例 4：loop 的 `max_failures`

```json
{
  "schema": 1,
  "id": "ex-loop-tolerance",
  "version": "1.0.0",
  "desc": "loop.max_failures 容忍部分 item",
  "flow": {
    "steps": [
      {"id": "items", "target": "demo.item",
       "loop": {"over": {"$from": "/input/items"}, "max": 3,
                "parallel": 2, "max_failures": 1}}
    ],
    "capability": {
      "name": "items",
      "desc": "逐项处理",
      "output": "items",
      "effect": "write",
      "idempotent": false
    }
  }
}
```

输入 `{"items": ["a", "b", "c"]}`，`b` 以不可重试失败结束：

| 字段 | 值 |
|---|---|
| step 终态 | `succeeded` |
| output | `["a", null, "c"]` |
| `loop.total` / `filtered` / `succeeded` / `failed` | 3 / 0 / 2 / 1 |
| run | `succeeded + partial` |

若两个 item 永久失败（超过 `max_failures=1`）：step `failed`，run `failed`（默认
`on_error: fail`），`loop.failures` 保留前 32 条。

要点：跳过的 item 完全省略，容忍失败的 item 占 `null` 位；item 顺序永远保留；每个
item 各算一次调用预算与并行名额。

### 金样例 5：gate 暂停与批准

```json
{
  "schema": 1,
  "id": "ex-gate",
  "version": "1.0.0",
  "desc": "写操作前人工闸门",
  "flow": {
    "steps": [
      {"id": "write", "target": "demo.write", "gate": true},
      {"id": "after", "target": "demo.after", "needs": ["write"]}
    ],
    "capability": {
      "name": "run",
      "desc": "人工确认后写",
      "output": "after",
      "effect": "write",
      "idempotent": false
    }
  }
}
```

| 时刻 | 记录 |
|---|---|
| 首次 tick | run `paused`，`gate_step: "write"`，`paused_at` 有值，`write` 未派发 |
| `flow.approve` | run `running`，`approvals` 追加 `{step:"write", approved_at, note?}`，`write` 派发 |
| `write` 成功后 | `after` 派发，run 按 §6 收口 |
| 暂停超时 | run `cancelled`（`flow_pause_timeout_secs`） |

要点：gate 停的是整条 run，不是一次调用；paused 不占并发名额、不计墙钟；一次批准只放行
该 step 的首次派发，loop/repeat 的后续 item/round 不再停。

### 金样例 6：repeat 到 `until`

```json
{
  "schema": 1,
  "id": "ex-repeat",
  "version": "1.0.0",
  "desc": "轮询到 done",
  "flow": {
    "steps": [
      {"id": "poll", "target": "demo.poll",
       "repeat": {"max": 3, "until": {"$from": "/reply/done"}, "interval_ms": 0},
       "output": {"done": {"$from": "/reply/done"},
                  "value": {"$from": "/reply/value"}}}
    ],
    "capability": {
      "name": "poll",
      "desc": "轮询",
      "output": "poll",
      "effect": "read",
      "idempotent": true
    }
  }
}
```

| 轮次 | reply | `until` | 结果 |
|---|---|---|---|
| 1 | `{done:false, value:1}` | false | step 回 `pending`，等 `interval_ms` |
| 2 | `{done:true, value:2}` | true | step `succeeded`，`repeat.rounds = 2`，output 由第 2 轮 reply 映射 |

若 3 轮都 false：step `failed(implementation_error)`，detail 带
`repeat.until still false after 3 rounds`，run 按 `on_error` 处理。

要点：`until` 看原始 reply，可见 `/reply`、`/input`、`/const`、祖先 `/steps`；`output`
只对最终 reply 求值一次；每轮有独立的重试预算与 timeout。

### 金样例 7：恢复与重跑的边界

| 场景 | 结果 |
|---|---|
| daemon 重启时 run 在 running，step `dispatched` 无 `completed` | 同一 run `paused(interrupted)`；`flow.recover --retry` 重派发，`--fail` 结算失败，`--success --output` 补 mapped output |
| r1 已 `succeeded`；`flow.resume r1 --from b` | 新 r2；a 被继承（`resumed:true`），b/c 重跑；旧 r1 只读 |
| `flow.resume` 用于同一 run 继续 | 拒绝；同一 run 用恢复，不是 resume |
| r1 成功后 b 的输出已 prune；`flow.resume r1 --from b` | 拒绝 `output_pruned`；失败 run 默认保留，不受影响 |
| flow 定义改过 | 拒绝（binding 不一致） |
| 重跑集含非幂等写 | 需要 `--force` |
| b 是 loop/repeat | v3 支持 `--from b#item`；旧 v2 拒绝 |
| b 的 input 含 `$stream` | 拒绝 resume |

---

## 14. 实现状态与当前差异

### 14.1 当前 main 已实现（v1/v2/v3）

| 规则 | 锚点 |
|---|---|
| 全前驱 settle + 屏障 join | `src/orchestrate/ops/run/schedule.rs` |
| 五种 join、`when`、skip 传播 | 同上；`src/orchestrate/ops/run/settle.rs` |
| `on_error` 失败权威、run 终态 | `src/orchestrate/ops/run/end.rs` |
| 值节点 | `src/orchestrate/check/parse.rs`、`run/schedule.rs` |
| loop / repeat / stream / cache / gate | `src/orchestrate/ops/run/{loops,retry,stream}.rs` |
| journal 恢复 / 重放 / retention | `src/orchestrate/ops/{journal,run/journal,run/resume,run/retention,engine/resume,engine/replay,engine/retry,store/gc}.rs` |
| 子流父子记录与取消 | `src/orchestrate/ops/{run.rs,engine/tick.rs}` |
| 预算与队列 | `src/orchestrate/ops/engine/{admit,tick}.rs`、`run/dispatch.rs` |
| 通知 | `src/orchestrate/ops/notify.rs` |

### 14.2 v3 实现状态（ADR-0055）

| 目标 | 说明 |
|---|---|
| journal 唯一权威 | `<run>.journal.<first_seq>.jsonl` + `journal.meta` + blob；`<run>.json` 只做派生快照（#692 接线） |
| 同一 run 恢复 | `queued` 重新入队；`paused` 恢复；`running` 按未知策略处理；loop/repeat 从第一个未完成 item/round 继续（#692/#693） |
| `flow.recover` | 未知非幂等写的 retry / fail / success（success 必带 mapped output）；`--item` 逐项裁决（#692/#693） |
| 重放 | `flow.replay` audit + `--verify`，`flow.resume --from step#item` 读 journal 重跑（#693）；不做 deterministic replay |
| 保留 | loop item 边界 `all/failed/none`（默认 `failed`）；step output run 终态 `keep/drop`；blob GC 按引用归属、不建引用计数表（#694） |
| 无历史兼容 | `flow_checkpoints` / `flow_checkpoint` 已删除；旧 checkpoint 不迁移 |

#691 已落 store/reader（分段、fsync、上限/compact、snapshot、读取器）；#692 把它们
接进引擎：启动恢复（`queued` 重新入队、`paused(gate)` 保持暂停、
`paused(interrupted)` 等 `flow.recover`、`running` 按 §10.3 分流）、`<run>.json`
投影重建、通知 outbox（`notification.queued` 重发 + 幂等键）与
`flow.journal.compact`；#693 落 loop/repeat 的 per-item 重放、`flow.replay` 与
`--item` 级恢复；#694 落 retention/prune 与 blob GC；#695 删除 v2
checkpoint/resume 及其配置、管理工具与控制台展示。

### 14.3 `[P0]` 历史决定（#625，已实现）

| 决定 | 落地 |
|---|---|
| `partial` 只算被容忍的失败 | `run/end.rs` 的 `tolerated_failure`；条件跳过不再是 partial |
| `Join::NoFailure` | `model/fanin.rs`、`check/parse`、`run/schedule.rs`；if/else 金样例可跑 |
| `StepRecord.admission` | `model/run.rs` 的 `AdmissionRecord`；`run/schedule.rs` 在准入时写入 |
| `flow.capability.outputSchema` | `model/flow.rs`、`check/parse`、`check/resolve`；`flow.targets` 自动带出 |
| loop/repeat 不作恢复点 | v2 的 `ops/resume.rs` 拒绝；v3 由 per-item journal 取代 |

### 14.4 已知偏差 / 文档债

已修于 #630：

- 编辑器帮助文本不再说 `when` 可用 `/run`；`/run` 只在通知映射里。
- `sample-url-fetch` 的 desc 与行为一致：`fetch` 带 `on_error: continue`，GET 失败/跳过
  时 `summary` 仍按 `best_effort` 汇总 HEAD 结果。
- README 路线图把 orchestrate 标为已落地；架构表把复合流改为「有（ADR-0052）」。
- `docs/flow-subflows.md` 的 `flow stop` 改为 `flow cancel`。
- GLOSSARY 补 `paused`，触发器不再写「事件触发」（只有 interval / cron / 手动）。

v2 已知偏差（v3 不再保留 v2 实现）：

- 子 run 暂停时只冻结父 step 的 deadline，不冻结父 run 的墙钟。
- resume 继承的输出不计入 `flow_max_bytes_per_run`。
- 控制台的重试计划已改读 journal，不再区分 `each` / `failure` 模式。

---

## 15. 变更记录

- 2026-12-06：首版。收口 ADR-0052；定义四个基本问题、join / 失败 / 终态 / call policy
  决策表、resume 边界与 7 个金样例。
- 2026-12-06：#625 落地五项 P0：`partial` 收紧、`no_failure`、`admission`、
  `capability.outputSchema`、loop/repeat 不作恢复点。
- 2026-12-07：ADR-0055 改写 §10 为 journal/恢复/重放；§7 移除 checkpoint call policy；
  §9 增加 interrupted/recover 与 child run retention；§12 明确同一 flow 内嵌套 loop
  不做；§14 标出 v3 目标与当前 v2 的差异。
- 2026-12-07：#691 落地 journal store（分段、fsync、上限/compact、snapshot、读取器）；
  `svcd.conf` 用扁平键 `flow_journal_fsync` / `flow_journal_max_events` /
  `flow_journal_max_bytes` / `flow_journal_on_exceed`，不再写 `flow_journal_limit`
  对象。
