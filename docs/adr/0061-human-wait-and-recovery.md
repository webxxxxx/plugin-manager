# 人工等待与恢复：暂停是 journal 事件，提交按 wait_id 幂等

## Status

Accepted（2026-12-08），实施于 #725（P3）。在
[ADR-0055](0055-flow-journal-is-the-authority.md) 的 journal 权威与
[ADR-0058](0058-capability-router.md) 的 effect/idempotency 安全门之上，
补 `human` / `wait` / gate 暂停、幂等提交、崩溃恢复与取消。

## Context

P1-A 已定义 `run.paused` / `run.resumed` 与 `pause_reason`，`RunPaused` 也预留了
`wait_id`、`form`、`deadline`，但 P3 之前：

- 引擎没有执行 `human` / `wait`，`prepare` 直接拒绝；
- `task.policy.gate` 在 run 起点被拒（"gate 归 P3"）；
- `paused(interrupted)` 只在 run 起点检查一遍，非幂等 in-flight 留在暂停，
  没有 retry / fail / success 的裁决入口；
- 取消只落 `run.cancelled`；对 paused / 有 in-flight 的 run 没有定义；
- `runlog::recover` 把所有 `running` 无条件改成 `paused(interrupted)`，
  与 ENG-8「in-flight 只读/幂等写重派发」不一致。

P3 要闭合 ENG-7 / ENG-8：暂停、表单、幂等提交、超时、恢复、取消。P4 才接
HTTP/CLI/console；P3 只交付引擎与事件的语义 seam，transport 由注入方实现。

## Decision

### 1. 暂停只有四种 reason，暂停本身是事件

`PauseReason` 固定为 `gate` / `wait_input` / `wait` / `interrupted`，写入
`run.paused`，从 `running` 进入。`RunPaused` 扩展为：

```json
{
  "reason": "wait_input",
  "node": "approve",
  "wait_id": "approve#1",
  "form": {"type": "object", "required": ["ok"], "properties": {"ok": {"type": "boolean"}}},
  "deadline_ms": 1767225600000,
  "signal": null
}
```

- `node`：停在哪个节点；gate 也记，但 gate 不写 `node.started`（还没派发）。
  `interrupted` 时是第一个未裁决的不安全节点，只作为 UI 落点，不限制裁决顺序。
- `wait_id`：本次暂停的一次性令牌，`<node>#<attempt>`；gate 用 `<node>#gate`。
  它同时是提交的幂等键，不是可解析的复合结构。
- `deadline_ms`：绝对毫秒；human 取 `timeout_secs`，wait 取 `duration_ms`。
  不再用 ISO 字符串，避免恢复时解析。
- `signal`：`wait.for.signal` 的信号名。

`RunView` 镜像这些字段，并保留两份派生态：

- `approved: {node id}`：gate 已批准过的节点。批准一次对该节点持续有效：
  只在该节点第一次派发前停一次，后续重试不再暂停（迭代 body 里的 gate 在
  P3 直接拒绝，见 §8）。
- `closed_waits: {wait_id}`：已消费的暂停令牌。提交/批准/信号/超时/取消都会
  关闭当前令牌，用于幂等判定。

两者都能从事件重放得到，随 snapshot 持久化；不是第二份真相。

### 2. human / wait 先写 intent 再暂停

- `human`：写 `node.started`（intent）→ 写 `run.paused(wait_input)`，返回视图。
- `wait`：写 `node.started` → 写 `run.paused(wait)`（`duration_ms` 给
  `deadline_ms`，`signal` 给 `signal`），返回视图。
- gate：只写 `run.paused(gate)`，不写 `node.started`；批准后节点按正常路径
  第一次派发，attempt 从 1 开始。一次批准对该节点持续有效。

提交 / 信号 / 到时 / 超时都在暂停节点上写 `node.succeeded` 或 `node.failed`，
再让引擎驱动：`run_graph` 的 seed 把已结算节点当既有结果，未结算的 Started
节点重新执行。因此暂停节点结算后不会重跑，暂停前的节点也不会重跑。

崩溃窗口按同一规则收口：`paused` 里暂停节点已经结算（提交写了
`node.succeeded`、进程死在 `run.resumed` 之前）时，下一次 `drive` 先补
`run.resumed` 再继续；暂停节点仍未结算时保持暂停。

### 3. 提交按 wait_id 幂等

引擎入口（P4 只做 transport 映射）：

```text
submit(<run>, <wait_id>, <values>)   human 表单值
approve(<run>, <wait_id>)            gate 批准
signal(<run>, <wait_id>, <payload>)  wait 信号
```

- 只有当前 `paused.wait_id == 入参 wait_id` 才执行；`wait_id` 已关闭时直接返回
  当前视图（重复投递，不重复执行，不报错）；未知 `wait_id` 拒绝
  `stale_wait`；run 不在对应暂停态时拒绝 `not_paused`。
- 首次提交获胜：同一 `wait_id` 的后续投递即使带不同值也不再执行。幂等键在暂停
  时发给调用方，调用方负责重试同一个键；换值要等下一次暂停（新的 `wait_id`）。
- 崩溃窗口也按同一令牌收口：提交已经写了 `node.succeeded`、`run.resumed` 还没写
  时，下一次 `submit`/`signal` 看到暂停节点已结算，先补 `run.resumed` 再继续；
  同一条提交重复投递只返回当前视图。
- human 的 `values` 先按 `form.schema` 校验，再按节点的 `out` 映射求值：
  作用域是 run 的 `/input`、`/params`、`/const`、`/nodes/<id>/out` 加
  `/reply`（提交值）。没有 `out` 时节点输出就是 `values`。
- 校验失败不写任何节点事件，run 保持暂停，返回 `invalid_input` 与字段路径。

`form.schema` 只支持 JSON Schema 的编辑器子集：`type`（含 `["string","null"]`
这类类型数组）、`enum`、`const`、`properties`、`required`、
`additionalProperties`（布尔）、`items`、`minLength` / `maxLength` /
`minimum` / `maximum` / `minItems` / `maxItems`；`title` / `description` /
`default` / `examples` / `format` / `$comment` 当注解忽略。出现其他关键字
（尤其 `$ref` / `oneOf` / `anyOf` / `allOf` / `not` / `pattern`）在 run 起点
拒绝：宁可拒绝，也不静默放过没执行的断言。表单渲染与校验共用这个子集。

### 4. wait 的两种形态

- `for.duration_ms`：暂停到 `deadline_ms`。`drive` 用注入的 `Clock` 判断；
  到点写 `node.succeeded({"waited_ms": n})`，然后继续。重启后到点同样继续，
  没到点保持暂停。
- `for.signal`：暂停到 `signal(wait_id, payload)`。节点输出就是 `payload`
  （没有 payload 时为 `null`）；信号名必须匹配，否则拒绝。
- wait 没有 `out` 映射：输出形状由事件契约定义，编辑器按 `/nodes/<id>/out`
  选字段。

### 5. 超时

`human.timeout_secs` 到期时按 `on_timeout` 处理：

- `fail`：在暂停态直接写 `node.failed(timeout)`；下一次 `drive` 看到暂停节点
  已结算，补 `run.resumed`，run 按既有 `on_error` / 失败边继续；
- `cancel`：直接写 `run.cancelled(reason: "human timeout")`，run 落终态。

`node.failed` 允许在 `paused(wait_input | wait)` 里写，正是为了「先结算节点、
再补 resume」这个顺序：进程死在两者之间时，重启后的 `drive` 看到暂停节点已
结算仍能继续。`run.resumed` 自己不会在暂停态被写。

P0 的校验器原来只允许 `on_timeout: fail`；P3 实现 `cancel` 后两个值都合法，
Rust 与编辑器本地校验同步放开。

### 6. 崩溃恢复：先分流，再让人裁决

启动时（或任何一次 `drive` 看到 `running`）对 in-flight 节点分流：

| in-flight 节点 | 分类 | 动作 |
|---|---|---|
| `task`（只读 / 幂等写） | 安全 | 自动重派发 |
| `human` / `wait` | 安全（无副作用） | 重新进入暂停 |
| `region` / `recursion` | 安全（body 节点各自分类） | 重新执行，已结算 body 节点从 seed 复用 |
| `task`（非幂等写） | 不安全 | 保持 `paused(interrupted)` |
| `subflow` | 不安全（子 run 结果未知） | 保持 `paused(interrupted)` |

- 有安全 in-flight：写 `run.paused(interrupted)` 再写 `run.resumed`（审计上
  记录「进程死过一次」），继续执行。
- 有 unsafe in-flight：写 `run.paused(interrupted)`，返回视图等裁决。
- 子流 id 改成 `<parent>.<node>.<attempt>.<flow>`（原来是进程内自增序号），
  恢复/重试不会撞上上一轮的 child run；旧 child run 的 journal 不删，归 P4
  的 run 列表/保留策略处理。

裁决入口 `recover(<run>, <node>, <action>)`，只在 `paused(interrupted)` 与节点
仍为 `started` 时接受：

- `retry`：写 `node.recovered(retry)`，节点回到 `pending`，保留 attempts；下一次
  派发 attempt 继续递增，重试预算不被重置。
- `fail`：写 `node.recovered(fail)`，节点失败，detail =
  `interrupted, recovered by operator`；run 按失败边/`on_error` 走。
- `success`：必须带显式 output（可为 `null`），写 `node.recovered(success)`，
  节点直接结算；不再跑 `out` 映射，记 `operator: true`。
- 还在 in-flight 的不安全节点没裁决完，run 保持暂停；全部结算后自动
  `run.resumed` 并继续。

`runlog::recover` 的无条件暂停被删：分流需要 doc/plan 与绑定安全信息，放在
引擎里，journal 层不再猜。

### 7. 取消

- `cancel(<run>, reason)` 对任何非终态 run 直接写 `run.cancelled`：`started`
  节点在投影里结算为 `cancelled`，当前暂停令牌关闭；重复取消返回当前视图。
- 取消是 journal 层的即时动作；对正在执行的调用，引擎在每次派发前检查
  `Cancel` 令牌（`Arc<AtomicBool>`），命中就写 `run.cancelled` 并退出。
  同步 provider 没有抢占，当前这一次调用会返回后再落终态；这是协作式取消，
  provider 可用自己的 deadline 提前退出。
- 暂停中的 run 不需要执行线程也能取消，这是 UI「取消等待中的 run」的主路径。

### 8. P3 边界

- 暂停只保证在根图与 `sequence` / `parallel` region body：恢复时从 `RunView`
  复用已结算节点，重新执行一次 body。`map` / `loop` / `recursion` 的 body 会在
  同一节点 id 上重复执行，`RunView` 只保留最新一轮结果，没有 item/round/frame
  坐标就会拿错轮次的输出；这类文档在 run 起点直接拒绝。
- `subflow` 的目标 flow 含暂停节点时，父 run 起点拒绝：子 run 的暂停没有传播
  到父 run 的通道（P1-B 的子 run 是同步驱动到终态的）。同一条 flow 作为根 run
  仍可正常暂停。
- 上面两条的完整恢复（帧坐标 + 跨 run 暂停传播）转给 #731
  「P3 后续：迭代 body 与跨 run 的暂停恢复（帧坐标）」；#725 只交付根图与
  sequence/parallel body 的端到端语义，并把拒绝写成明确的 run 起点错误。
- 全局 `flow_pause_timeout_secs` 这类配置、HTTP/CLI/console transport 与真实
  cancel 令牌接线归 P4。

### 9. P4 边界

P4 负责：`/api/v1/runs` 的启动/提交/批准/信号/裁决/取消投影、CLI
`flow recover` 的参数到本 ADR 入口的映射、console 运行面板的 transport、
`flow_pause_timeout_secs` 这类全局超时（P3 只有节点级 `timeout_secs`）、
真实 `Cancel` 令牌接线与多 run 调度。

## Alternatives

- **暂停写成一个单独的 run 状态而不是 reason**：run 状态已有 `paused`，
  独立状态会让状态机与事件 schema 出现第二套暂停；reason 足够。
- **提交用 payload hash 判重**：hash 相同才幂等，改一个字段就成了第二次提交，
  反而更容易重复执行；`wait_id` 令牌语义更直接。
- **表单校验忽略不认识的 JSON Schema 关键字**：`$ref` / `oneOf` 会被静默放过，
  human 表单的必填与枚举失效；P3 选择 fail closed。
- **wait 用线程 sleep**：阻塞单线程引擎、无法取消也无法重启恢复；用暂停 +
  clock 判断。
- **恢复让 `runlog::recover` 无条件暂停**：与 ENG-8 冲突，且 journal 层拿不到
  contract；分流移到引擎。

## Consequences

- `RunPaused` / `RunView` 字段与 `NodeState` 增加 `pending` / `cancelled`；
  v4 尚未对外发布，直接改 schema，不写迁移。
- `engine::run_with_catalog` 换成 `drive(Drive)` 入口，`Drive` 携带
  clock / cache / catalog / cancel / epoch；`submit` / `approve` / `signal` /
  `recover` / `cancel` 是同级入口。
- 暂停/恢复全部走 journal；测试用 `FakeClock` + 构造的 journal 状态覆盖
  kill -9 矩阵，不需要真杀进程。
- P4 之前 console 运行面板只接注入的 transport；没有 transport 时明确提示，
  不伪造 run。运行面板在 P3 扩展为消费 `run.paused`：human 渲染 schema 表单并
  调 `submit(wait_id, values)`，gate 调 `approve(wait_id)`，wait 信号调
  `signal(wait_id, payload)`，interrupted 调
  `recover(node, action, output)`，取消调 `cancel()`；transport 方法都可缺省，
  缺省时按钮给出明确提示。

## 后续

- #731：迭代 body / 子流里的暂停恢复（帧坐标、child run 暂停传播）。
- P4（#726）：上面列出的控制面与 transport 接线。
