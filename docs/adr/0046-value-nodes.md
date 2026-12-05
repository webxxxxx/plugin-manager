# 值节点：没有 target 的步骤

## Decision

- `steps[]` 允许省略 `target`。没有 target 的步骤是**值节点**：不求值 `input`、不派发调用，只求值 `output`；`output` 的结果就是这一步的值。
- 值节点的 `output` 可见的根与普通步骤相同（`/input`、`/const`、祖先 `/steps/<id>`），只是没有 `/reply`——它本来就没有 reply。
- 值节点保留 `id`、`needs`、`join`、`when`、`on_error`：它们是图上的属性，与「这一步怎么产生值」无关。
- 加载期拒绝调用才有的字段：`input`、`timeout`、`stream`、`retry`、`gate`、`repeat`、`loop`、`cache`；`output` 必填。
- 值节点不占 `flow_parallel_steps`、不占每 target 名额、不计 `flow_max_steps_per_run`（那个预算数的是**调用**）；步骤总数仍受 `MAX_STEPS = 128` 约束。
- 值节点唯一的失败是表达式错，即 `implementation_error` 且不可重试；它不会产生 `timeout`、`busy`、`not_running`。
- run 记录里值节点的 `steps[].target` 省略；`flow.targets` 统计不把它算进任何服务。

## Consequences

- 汇合/收口不再需要借 `svc.health` 之类的真实调用：没有伪调用，也就没有与数据无关的失败类别、并发名额、事件与超时。
- 不变量从「一个 step 是一次调用」改为「一个 step 要么调用，要么求值」。分叉只在调度器入口发生一次：`dispatch` 只多一处不可达的防御性返回，`StepCalls`、checkpoint、事件与预算结构都不变。
- 值节点既不被在飞调用占满的 `flow_parallel_steps` 挡住，也不会挡住别人：它求值即结算。
- 入口可以是值节点，于是复合的 `effect` / `idempotent` 必须由成员推导而不是从入口调用继承；这条校验落在加载期（ADR-0014 的修正案）。
- 写副作用只能来自有 target 的步骤；值节点不会让缓存或重跑语义变复杂。
- 值节点的 CPU 成本由 run 级求值预算承担（[ADR-0047](0047-evaluation-budget.md)）：它们不计调用预算，但不是免费。
- 汇合节点的职责回到本质：它表达的是**放行策略**（等谁、按什么 join 判），不是一次调用。
