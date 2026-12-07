# 子流回复重连：child 实例与父派发的绑定

> 调研日期：2026-12-07（Asia/Shanghai）。
> 范围：subflow 崩溃恢复的三个问题——child 如何绑定到父的某次派发、reply 丢失如何用 child 终态结算、child 活着时父侧等还是停。
> 方法：只取官方文档与规范（访问日期同上）；本仓的判断标「推断」，未取到原文的标「未确认」。不复制原文。

## 问题

1. child 实例如何绑定到父 run 的某一次派发（step + attempt / item / round），使恢复能确定性重连，而不是反查历史猜？
2. child 已成功、父的 reply 丢失时，怎样不重复副作用、直接用 child 终态结算父 step？child id 是确定性派生，还是先分配再落父日志？
3. child 还活着时，父侧是等待（reattach）还是暂停？各系统怎么选？

## 各系统做法

### Temporal

- child 是同一 Namespace 下独立的 Workflow Execution；父启动 child 时必须先等它 spawn，`StartChildWorkflowExecutionInitiated`／`ChildWorkflowExecutionStarted`／`ChildWorkflowExecutionCompleted` 都写进父的 Event History，父崩溃后靠重放这些事件回到等待点。[Child Workflows](https://docs.temporal.io/child-workflows)、[Go SDK 指南](https://docs.temporal.io/develop/go/workflows/child-workflows)
- `ExecuteChildWorkflow` 返回 `ChildWorkflowFuture`；父可以在需要结果时 `.Get()`，也可以在后台等，但父结束前必须先确认 child 已启动。[Go SDK 指南](https://docs.temporal.io/develop/go/workflows/child-workflows)
- `WorkflowID` 可选：不设置时“在 child spawn 时生成”，文档未给派生公式；ID 在 Namespace 内唯一，`WorkflowIdConflictPolicy = Use Existing` 让同 ID 再启动返回现有 run，`WorkflowIdReusePolicy` 控制已关闭 ID 能否复用。[Workflow Id and Run Id](https://docs.temporal.io/workflow-execution/workflowid-runid)
- 所以“父 run + step + attempt 拼成 child ID，重试即幂等”是官方能力，但默认 ID 的生成不属于这条路径（标「推断」）。
- child 与普通 workflow 受同一套确定性约束；父关闭时按 Parent Close Policy 处理仍在跑的 child：`Terminate`（默认）／`Request Cancel`／`Abandon`。[Child Workflows](https://docs.temporal.io/child-workflows)、[Parent Close Policy](https://docs.temporal.io/parent-close-policy)

### Cadence

- `workflow.ExecuteChildWorkflow` 返回 `ChildWorkflowFuture`；父 `.Get()` 等结果，也可并行起多个 child。`WorkflowID` 可选，省略由 Cadence 生成唯一 ID。[Child workflows](https://cadenceworkflow.io/docs/go-client/child-workflows/)
- child 的 scheduled／started／completed 是 decision task 的一部分，与父 history 一起持久化；故障迁移后按 decision 顺序 replay，顺序或种类不一致即 non-deterministic error。[Workflow Non-deterministic errors](https://cadenceworkflow.io/docs/go-client/workflow-non-deterministic-error/)
- 绑定单位是「这次 decision 里的第 N 个 child 调度」与 history 事件的顺序，不需要调用方维护 child id。
- 父关闭时同样有 `ParentClosePolicy`（默认 `Terminate`／`RequestCancel`／`Abandon`）。[Child workflows](https://cadenceworkflow.io/docs/go-client/child-workflows/)

### DBOS

- 每个 workflow 执行有 ID，ID 即幂等键：同 ID 再调用只执行一次，默认返回已有 workflow 的结果（`return-existing`），可配 `reject`。[Workflows](https://docs.dbos.dev/python/tutorials/workflow-tutorial)
- 在 workflow 内启动 child 时，若不给 ID，用的不是随机 UUID，而是**从父 workflow ID 派生的确定性 ID**。[DBOS.startWorkflow](https://docs.dbos.dev/typescript/reference/methods)
- 父恢复回到同一次 child 启动，确定性 ID 让重放命中已有 child、取回结果而不是再建一条（标「推断」，由上面两条合成）。

### Restate

- 每次调用是独立 invocation；调用方可用 idempotency key：24 小时内同 key 再调用返回同一响应、不重跑 handler。[HTTP invocation](https://docs.restate.dev/services/invocation/http)
- handler 的执行日志记录 `ctx.run` 结果，重放时已记录步骤直接取结果；随机数、时间有按 invocation ID 播种的确定性版本。[Durable Steps](https://docs.restate.dev/develop/ts/durable-steps)
- workflow 的 `run` handler 每个 workflow ID 只能调一次；外部可用 attach／output 按 key 或 invocation id 重连、窥视结果。[Service Communication](https://docs.restate.dev/develop/ts/service-communication)、[HTTP invocation](https://docs.restate.dev/services/invocation/http)
- 边界：连接断开会开新 attempt，旧 attempt 的副作用仍会发生（文档明说 “its side effects still happen”），非幂等调用仍需自带 key。

### Azure Durable Functions

- 每个 orchestration 有 instance ID；不指定则随机，文档推荐随机以分摊负载。[Manage orchestration instances](https://learn.microsoft.com/en-us/azure/durable-task/common/durable-task-instance-management)
- sub-orchestration 调用可传 instance ID；并行 fan-out 用“父 instance ID + index”派生的确定性 child ID，防止 replay 时重复建子实例。[Sub-orchestrations](https://learn.microsoft.com/en-us/azure/durable-task/common/durable-task-sub-orchestrations)
- sub-orchestration 对调用方像 activity：返回值、抛异常、自动重试；父侧等待它完成。[Sub-orchestrations](https://learn.microsoft.com/en-us/azure/durable-task/common/durable-task-sub-orchestrations)
- 等待点在父 history 中（Durable Task 的通用模型），所以父 replay 会重建等待；这一点该页未直说（标「推断」）。

### AWS Step Functions

- `.sync`／`.sync:2` 等嵌套执行完成后才走下一步；父靠 `DescribeExecution` 轮询或 EventBridge 事件得知 child 完成。[StartExecution 集成](https://docs.aws.amazon.com/step-functions/latest/dg/connect-stepfunctions.html)
- 父子追踪字段 `AWS_STEP_FUNCTIONS_STARTED_BY_EXECUTION_ID` 只用于控制台链接，不是恢复绑定。[嵌套工作流](https://docs.aws.amazon.com/step-functions/latest/dg/concepts-nested-workflows.html)
- `StartExecution` 对 STANDARD 工作流“同名同输入”幂等：返回同一响应；同名不同输入或已关闭 → `ExecutionAlreadyExists`，名字 90 天后可复用。[StartExecution API](https://docs.aws.amazon.com/step-functions/latest/apireference/API_StartExecution.html)
- 即“执行名 = 派发键”，服务端保存 child 状态；父执行本身托管，不存在“父进程崩了要重连”的问题。

## 横向对比

| 系统 | child 身份如何确定 | reply 如何重连 | child 活着时父侧 | 是否要求确定性 ID |
|---|---|---|---|---|
| Temporal | 调用方给，或 spawn 时生成（规则未确认） | 父 Event History 的 child 事件；重放重建等待 | 等待 | 不要求；幂等靠同 ID + Use Existing |
| Cadence | 可选，省略则生成唯一 ID | 父 history 按 decision 顺序重放 | 等待 | 不要求 |
| DBOS | 未指定时从父 ID 确定性派生 | 父日志重放 + 同 ID 命中已有 child | 等待（suspend 释放资源需企业扩展） | 不要求显式给，派生默认确定 |
| Restate | invocation ID（服务端分配）+ 可选 idempotency key | journal 重放取已记录结果；attach 按 key／id | 等待（服务端暂停/恢复） | 不要求，重试建议自带 key |
| Durable Functions | instance ID 可选；并行 fan-out 用父 ID + index 派生 | 父 history 的 sub-orchestration 任务 | 等待 | 不要求，并行时文档建议派生 |
| Step Functions | 执行名（可选，缺省 UUID） | 服务端保存状态；父轮询／事件 | 等待（`.sync`） | 不要求；重试幂等要固定名字 |

## 可迁移到本仓的结论与取舍

1. **事实**：六个系统都把“某次派发起了哪个 child”写进父的持久历史（父 Event History／decision history／DBOS 父日志／Restate journal／DF history／SFN 的 `.sync` 任务），恢复读它，不靠反查；反查最多当兜底。
2. **事实**：绑定有两条路线——(a) 先分配或固定 ID 再落父日志，child 起调用幂等（SFN 执行名、Restate idempotency key、Temporal `Use Existing`）；(b) 确定性派生（DBOS 默认、DF 并行 fan-out 的父 ID + index）。
3. **事实（机制各异）**：child 已成功而父 reply 丢失时，各系统都不会再新建一条 child 重跑副作用，而是按同一调用身份取回已持久化的 child 结果；前提是父侧能定位到那条 child 的终态。
4. **推断**：它们不“暂停父等人工”，是因为等待点本身是父持久状态的一部分，恢复等于重放到等待点；child 活着就继续等。暂停只在“归属不可判定”时才必要——正是本仓目前的处境。
5. **推断**：确定性 ID 的代价是派发坐标必须持久且唯一（attempt／item／round 规范化为键），child 创建要支持“已存在则复用”；否则重放会算出不同 ID 或重复建子。
6. **推断**：attempt 必须进键。只用 `(parent_run, step)` 无法区分同一 step 的多 attempt 与 loop item 的多 child——这是反查路线的根本缺陷。

## 对本仓的建议（只写选项与风险）

现状约束：`step.dispatched` 已带 `step/attempt/item/round/input/idempotency`（[events.rs](../../src/orchestrate/ops/run/journal/events.rs#L66-L88)），但 child 记录只有 `parent_run`／`parent_step`，恢复时 `live_children` 按 step 反查、每个 step 只取第一条活着的 child（[triage.rs](../../src/orchestrate/ops/engine/recover/triage.rs#L42-L61)）。

- **选项 A（先分配再落 journal）**：派发前把子 run id 写进 `step.dispatched`（新字段或 `step.child_bound` 事件），建 child 用“指定 id、已存在则返回”的幂等语义。恢复时按 journal 取 child：终态 → 用其 reply 写 `step.completed`；活着 → reattach 继续等；不存在 → 走现有 in-flight 分流。风险：事件 schema 演进；child 记录写入与 journal fsync 的先后要定（journal 先 → 可能留孤儿 child 需清理；child 先 → journal 没记，仍靠反查兜底）。
- **选项 B（确定性派生）**：child run id = hash(parent_run, step, attempt, item, round)，建子 create-or-get。风险：id 长度／碰撞／格式；retry 语义要重写（同 attempt 重试会命中旧 child，必须换 attempt）；旧 journal 坐标不全时推导不出来。
- **选项 C（只加坐标字段，保留反查）**：child 记录加 attempt／item／round，恢复按四元组精确匹配。改动最小，但仍是扫描；“child 已建、父 journal 未写”的窗口依旧只能人工。
- **选项 D（维持现状，补可观测性）**：仍 pause + `flow.recover`，但把候选 child（含 attempt／item／round／终态）列进 detail 与 `flow.run`。风险最低，操作员负担最高。
- 共同前提：自动结算要按 [flow-subflows.md](../flow-subflows.md) 的终态映射处理 failed／cancelled，而不只是 success；child 的 reply 必须能从 child 记录直接取回（现在 `--success` 要人工贴 output）。

## 未取到一手来源

- Temporal 默认 child workflow ID 的生成公式：文档只写“spawn 时生成”，未给规则（「未确认」）。
- Durable Functions 父侧对已终态 sub-orchestration 的自动结算细节：只取到“像 activity”的描述（「未确认」）。
