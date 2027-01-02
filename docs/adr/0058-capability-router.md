# 能力路由：run 起点绑定，派发前过安全门

## Status

Accepted（2026-12-08），实施于 #722（P1-C）。补充
[ADR-0057](0057-flow-v4-is-a-clean-rewrite.md) 的模块与运行模型：v4 的
`task` 通过 `uses` 表达能力需求，本 ADR 定 provider 的解析时机、持久化与策略
安全门。

## Context

`flow/2.0` 的 IR 不写具体 provider（§2.4）：`task.uses` 只写
`<capability>@<major>`。引擎必须回答四个问题：

1. **什么时候解析**：run 开始后 provider 版本/契约可能变化，在飞 run 不能换；
   否则同一 run 的前后两个节点可能落在不同实现上。
2. **解析失败怎么办**：不能落默认 provider，也不能从一个免费实现静默切到付费
   实现——那会让同一份 IR 的实际成本取决于当时注册表里有什么。
3. **策略与失败分类怎么配合**：`retry` / `timeout` / `cache` / `stream` 是节点
   声明，但能不能用取决于 provider 契约（`effect` / `idempotent` / `stream`）。
   自动重试一个非幂等写会制造重复副作用。
4. **崩溃时 in-flight 调用算什么**：已经发出、结果未知的调用，恢复时重派发
   只对只读或幂等写安全。

v1 已有同一组语义（`Retry` 安全门、step cache、`stream` collect/fold），但
绑在 `target`（`<service>.<capability>`）与 step 模型上。v4 保留语义，重建在
`uses` + bindings 上。

## Decision

### 1. bindings 与其解析

- 调用方在 run 起点给：

  ```json
  {"echo@1": {"provider": "builtin:echo"}}
  ```

- 形状严格：只接受 `provider`；未识别字段（包括 `fallback`）直接拒绝。P5 之前
  不做 fallback、健康探测或自动替换；**绑定即终点**，所以「免费 provider 静默
  换付费 provider」没有可发生的路径。
- 引擎一次解析 run 里**所有** `uses`（含 nested graph 的 body），不按执行顺序
  惰性解析。
- provider 声明 `requirement` / `version` / `effect` / `idempotent` /
  `stream`。缺失绑定、provider 未注册、`requirement` 与 `uses` 不一致，都在写
  任何事件之前拒绝：run 留在 `queued`，调用方拿到明确错误；不落默认 provider。
- 「同一 IR 换 provider」只改 bindings：IR 与内容哈希不变。

### 2. 持久化：`run.bound`

- 解析结果写一条 `run.bound`（barrier），然后才是 `run.started`。
- 恢复只读 `run.bound`，不重新访问注册表；`run.queued` 里的原始 bindings 只作
  审计与首次解析输入。
- 派发前还会核对 live provider 的声明与 `run.bound` 一致（`effect` /
  `idempotent` / `stream`）；不一致就 fail closed（`provider_changed`），
  不按新实现继续，也不把它当成一次可重试失败。（#1195 / ADR-0085 移除了
  精确 `version` 比较，避免插件补丁升级让已绑定 run 失败。）
- P1-A 写下的 journal 没有 `run.bound`。这类 paused run 续跑时显式拒绝
  （`binding_missing`），不迁移、不猜默认值。

### 3. 策略

| 策略 | 口径 |
|---|---|
| `retry.attempts` | 这条节点整个生命周期内的总派发次数（含第一次）；缺省 1。每次派发写 `node.started`，中间失败写 `node.attempt_failed`；恢复时的 in-flight 重派发不重置预算，预算已用尽时只允许那一次 |
| `retry.backoff_ms` | 两次派发之间由 `Clock::sleep` 等待；测试注入假时钟 |
| `timeout_secs` | **协作式 + 事后兜底**：引擎把绝对 `deadline_ms` 交给 provider，provider 负责在调用内部中止；返回时已过点则记 `timeout` 失败并走安全门。同步调用没有抢占，provider 仍应自己早停 |
| `cache` | 只读、非 stream、单值 ≤1 MiB；key = provider + version + 规范化输入；条目只活在这次 `engine::run` 调用里（缓存是派生数据，不是事实源） |
| `stream` | 沿用 v1 形状：默认 `collect`（有界数组），`fold` 用 `/acc` + `/chunk` 两个表达式；折叠值替代 provider 的最终 reply，再走节点 `out` 映射；每次 attempt 重置 |
| `gate` | 不在 P1-C；run 起点以 `Unsupported` 拒绝，归 P3 |

### 4. 安全门

- 只有 `effect = read` 或 `idempotent = true` 的目标允许自动重试。
- `retry.attempts > 1` 落在非幂等写上：run 起点拒绝（`policy_retry_unsafe`），
  不静默降级成「只跑一次」。
- `cache` 落在写上：拒绝（`policy_cache_unsafe`）；`cache` + `stream`：加载期
  拒绝。
- `stream` 落在没有声明 stream 的 provider 上：run 起点拒绝。
- 崩溃恢复：in-flight 节点是只读或幂等写 → `run.resumed` 后重派发（attempt
  递增）；非幂等写 → 保持 `paused(interrupted)`，不自动重跑，等 P3 的人工
  retry/fail。
- 失败是否可重试由 provider 的 `CallError::retry` 给出；确定性失败（stream
  溢出、fold 表达式错）永远不重试。provider 即使忽略 sink 的错误、返回成功，
  引擎也按收集器记住的第一个确定性失败处理。

### 5. 事件

- 新增 `run.bound { bindings }`（barrier）与 `node.attempt_failed { node,
  attempt, error, retry_in_ms }`（非 barrier，节点保持 started）。
- `node.succeeded` 增 `cached` 标记；每次派发都有一条 `node.started`，重试
  不合并进第一次。

## Consequences

- journal 重放能恢复同一份已解析绑定与 attempt 历史；provider 注册表在 run
  飞行中变化不影响这条 run。
- P3（#725）在 `paused(interrupted)` 上加人工 retry/fail 与幂等键；P4（#726）
  把 daemon registry 适配成 `ProviderSet` 并接 run 启动参数（`contract.params`）；
  P5（#727）再决定 fallback / 健康替换与 worker seam。
- 跨 run 的持久缓存不在 P1-C：它需要缓存目录、容量与淘汰策略（v1 是
  `flow_cache_max` 那套），而缓存不是事实源，先只做 run 内复用。
- 破坏性变更：P1-A 期间写下的 paused run 不能继续；没有迁移脚本，直接重跑。
