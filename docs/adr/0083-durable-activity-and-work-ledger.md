# flow 增量：平铺 durable activity 与 WorkUnit/Attempt/Request 契约

## Status

Accepted（2027-01-01）。本文是 plugins 仓 [ADR-0186](https://github.com/webxxxxx/plugins/blob/main/docs/adr/0186-flow-task-source-and-webxui-agent-decoupling.md) 的 flow 引擎侧 companion ADR，锁定首期 **平铺顺序图中的 durable activity**。现有 flow/2.0、run/node/wait/human、journal、子流、SSE、控制面和调用作业语义不变。

## Context

- 当前 IR 固定为 `flow/2.0`。`Node` 的 `kind` 只有 `task`、`value`、`region`、`subflow`、`recursion`、`human`、`wait`、`opaque`（[doc.rs](../../src/flow/doc.rs)）。其中 `kind: task` 的 `TaskNode` 是 `uses`、`in`、`out`、`policy` 组成的**同步能力调用节点**。
- 每个根 run 由一个 `flow-<run>` 线程推进；`FlowRuntime::spawn` 起线程，provider 调用与重试退避都发生在 run 线程上。`flow_max_runs` 限制的是这类根 run 的并行数；`region.parallel` 目前被拒绝，run 内没有并行分支执行。
- journal 是 run 的唯一权威（`<data>/run/flow`）；`RunLog` 在 run 线程存活时是唯一写者，`RunView`/`NodeView` 是投影。`RunView` 的节点尝试次数 `NodeView.attempts` 与等待令牌 `wait_id` 属于这套同步执行模型。
- `wait_id` 是一次性暂停令牌：`human` / `wait` / gate 每次暂停产生一个，提交/批准/信号按它幂等；跨 run 的待办查询、原子回答一组问题和动态问题都不存在。
- 调用作业（Call job）有自己的 owner、等待/执行预算和 TTL，但没有 worker 身份、lease、heartbeat、claim、fence 或 WorkUnit 引用；flow step 使用 `persist: false` 的同步调用，daemon 重启把运行中的 job 标为 `interrupted`，不恢复。它不能作为持久工作的状态源。
- `flow::worker` 与 `WorkerHost` 是**部署层释放/唤起 run 进程**的 seam，不是领取 Attempt 的执行者协议。
- 现有 DAEMON 把 `svcd.*` 管理工具纳入 flow target 目录；新的 worker/Request 控制面不能注册成 flow target。

本 ADR 只解决一个切片：**根 run 的平铺图新增一种 durable activity 节点，由 flow 持久化 WorkUnit/Attempt/Request，由 Worker 通过租约领取执行；不改变旧节点的执行路径**。

## Decision

### 1. 新节点类型与首期边界

1. 在 `Node` 枚举中新增 `Activity(ActivityNode)`，序列化 tag 为 `kind: "activity"`。旧八种 kind 的字段、校验、编译与运行行为不变。
2. `ActivityNode` 使用 `NodeCommon`（`id` / `desc` / `join` / `on_error` / `extensions`），并声明：
   - `uses`：与 `task` 相同的能力引用 `<capability>@<major>`；
   - `in` / `out`：复用现有表达式映射；
   - `policy`：首期只支持 `timeout_secs` 与 `retry`（`attempts` / `backoff_ms`）；`cache`、`gate`、`stream` 在加载期明确拒绝。
3. `uses` 在 run 起点仍通过现有 `bindings` 解析为 `ResolvedBinding`。WorkUnit 创建时固定 `provider`、provider 版本、`effect`、`idempotent`；绑定为 `stream: true` 的 provider 拒绝作为 activity。worker 类型由解析后的 provider 决定；不另行让 flow 作者声明安全分类。
4. **首期只允许根 run 顶层的平铺图使用 activity**：
   - activity 节点出现在 `region` 的嵌套 body 中，加载期拒绝；
   - activity 节点处于 subflow/recursion 产生的子 run 中，运行期以明确的 `activity_nested_unsupported` 失败，不创建 WorkUnit/Attempt；
   - 同一个 flow revision 可以在不同节点混用 `task`、`value`、`human`、`wait` 与 `activity`；一个顺序 run 同一时刻最多只有一个活跃的 durable activity；
   - 不支持 run 内并行、`region.parallel`、activity 嵌套在子图/子流程/递归内。

### 2. 持久工作模型与存储

1. **根 WorkUnit 就是 run 本身**：`workunit_id = run_id`，公开状态直接沿用 run 状态，不另写 `workunit.opened` 或重复一份 run 状态。`WorkView` 把 run 表示为根节点，把 activity 节点实例表示为子 WorkUnit。
2. **子 WorkUnit**（activity 节点实例）由 flow 持久化：稳定 `id`、`parent_id`（根 run id）、`creation_key`、`node`（首期为节点 id）、固定的 `revision`、解析后的 activity 规格、输入 blob/内联引用、可选的 `worker_context`、重试预算、状态和当前 Attempt 引用。`creation_key` 由 run、节点和该节点的派发代次决定；同一代次的重复恢复不得创建第二个 WorkUnit；外层图重试失败节点时生成新代次、新 WorkUnit，旧 WorkUnit 保持不可变。
3. **Attempt** 是 Worker 对子 WorkUnit 的一次有界执行：稳定 `id`、`work_unit_id`、递增 `ordinal`、输入/上下文快照、租约身份（`session_id` / `lease_id` / `fence`）、状态、输出或错误。重试或回答 Request 都创建新 Attempt；终态 Attempt 不可重开。
4. **RequestGroup / Request** 是 flow 持久化的等待项。RequestGroup 记录 `work_unit_id`、来源 Attempt、kind（`question` / `approval` / `gate` / `recovery`）、Request 列表、状态和可选 deadline；每个 Request 有稳定 id、kind、schema 和答案。pending Request 是流程待办的唯一事实源。
5. **存储仍只有 run journal 一个权威来源**：在 `EventKind` 中新增 work 事件（`workunit.opened`、`workunit.changed`、`attempt.queued`、`attempt.leased`、`attempt.cancel_requested`、`attempt.finished`、`attempt.lease_lost`、`request_group.opened`、`request_group.resolved`、`request_group.closed`），由同一 `JournalStore` 追加和 commit。不得新增 SQLite 或第二套工作状态存储。
6. 新增 `WorkView` 投影，与 `RunView` 并列，由同一 run 的 journal 事件重建；有 activity 的 run 的快照必须包含 work 状态，否则 compaction 会丢掉未终态 WorkUnit/Attempt/Request。`RunView`/控制帧只保留引用与有界摘要，不把完整 `WorkView` 塞进 1 MiB 列表帧。大输入/输出继续使用现有 blob 引用。
7. 终态 Attempt 保留为审计记录；Compaction/保留必须至少保住未终态 WorkUnit、活跃 Attempt、pending RequestGroup 及其引用的 blob。终态历史的保留策略作为实现票的验收项明确写出。
8. **单写者**：run 图线程执行时只由它写 journal；activity 节点挂起后 run 线程退出，work coordinator 才可写 lease/finish/request 事件；恢复图执行时必须先完成挂起交接，再让引擎继续写。心跳只在内存更新，不追加 journal。

### 3. 状态与迁移

**子 WorkUnit 状态**：

| 状态 | 含义 |
|---|---|
| `queued` | 已创建，至少有一个排队的 Attempt |
| `running` | 有一个已授予租约的 Attempt |
| `waiting` | 没有活跃 Attempt，存在打开的 RequestGroup |
| `completed` | 终态成功；输出已写入节点结果 |
| `failed` | 终态失败 |
| `cancelled` | 终态取消 |

**Attempt 状态**：

`queued → leased → completed | needs_input | failed | cancelled`。`lease_lost` 是一种 `failed` 的错误类别，不是可恢复的中间状态。`needs_input` 结束 Attempt 并原子地创建一个 RequestGroup，WorkUnit 进入 `waiting`；回答后创建新的 Attempt，WorkUnit 回到 `queued`。等待 Request 不占 Worker 槽。

重试规则：只读或 `idempotent`（`ResolvedBinding::retry_safe()`）且未超过固定重试预算的失败可自动创建新 Attempt；`needs_input` 和回答不消耗失败重试预算。非幂等/写入类副作用结果未知时不得自动重跑，必须生成 `recovery` RequestGroup。

### 4. run 挂起与恢复

1. 引擎执行到 activity 节点时，写入 WorkUnit/排队 Attempt 与节点启动事实，随后让 run 进入新的 `RunStatus::Parked`，**退出 run 图线程**。`Parked` 不是旧的 `paused`，不复用 `pause_reason`，也不得触发旧的 `paused(interrupted)` 自动恢复逻辑。
2. `Parked` 不是终态；`active_runs()`/`flow_max_runs` 只统计仍在推进图的 run，不把挂起在 durable activity 上的 run 算作占用 run 线程。Worker 槽按 provider 单独配置/计数，不使用 `flow_max_runs`。
3. Attempt 的 `completed`/终态失败结算由 work coordinator 提交；需要继续图时，协调器启动一次短促的图恢复，让**现有引擎**结算节点输出、走成功/失败边与 `on_error`，而不是由 work coordinator 重写图语义。恢复读取 journal 时，有未终态 WorkUnit 的 activity 节点按 work 状态处理，不按旧 in-flight 节点恢复规则对待。
4. activity 节点的输出与其他节点一样成为 `/nodes/<id>/out` 可引用的值；输出内联/blob/preview 预算沿用现有规则。`waiting` 时 run 保持 `Parked`；`needs_input` 的 Attempt 结束后不应保留 Worker 槽或图线程。
5. 旧 run（不含 activity 节点）永不进入 `Parked`，也不会产生 work 事件；旧 journal、恢复、SSE、控制面和 `flow::worker` 的释放/唤起判定对它们保持原行为。含 activity 的旧 run 不能被不支持该节点的旧宿主恢复，这是新增能力的 forward-only 成本。

### 5. Worker 控制面、租约与 fencing

新增独立的 worker 控制面：插件经 `svcd.call` 的保留服务 `flow` 调用能力 `worker.register/claim/heartbeat/finish`（完整方法名即 `flow.worker.*`）；它不注册为 `svcd.*` 管理工具、不进入服务表或 flow target 目录，并由宿主按插件 principal 授权：

1. `flow.worker.register { provider, capacity? }` → `{ session_id, lease_ms, heartbeat_ms }`。worker session 是启动代次内的临时会话，重启后全部失效；容量由宿主按 provider 用 `flow_worker_slots = provider=capacity,...` 配置（未配置默认 4）并夹取，不来自 flow 定义。仅 provider 所属插件可以注册；其他插件不能领取该 provider 的 Attempt。
2. `flow.worker.claim { session_id, request_id, max }` → `{ grants: [{ attempt_id, work_unit_id, lease_id, fence, lease_expires_at_ms, provider, uses, input, worker_context }] }`。非阻塞；无工作时返回空与可选 `retry_after_ms`。claim 在回复前 commit；同一 `request_id` 重试返回同一有效 grant。一个 Attempt 同时只能有一个有效 lease，每次新 grant 增加持久单调的 `fence`。
3. `flow.worker.heartbeat { session_id, leases: [...] }` → 每个 lease 的 `cancel_requested` 等控制标记。心跳只在内存延长租约，不写 journal；租约过期/会话失效后心跳和 finish 都被拒绝。
4. `flow.worker.finish { session_id, attempt_id, lease_id, fence, status, output?, error?, request_group?, worker_context? }`。只有匹配 session、lease、fence 的 finish 生效；`status` 为 `completed` / `needs_input` / `failed` / `cancelled`。`request_group` 只能与 `needs_input` 一起出现，且一次 finish 最多携带一个 RequestGroup。finish 在回复前 commit；相同 fence/payload 的重复 finish 幂等返回，不同 payload、过期 lease 或旧 fence 不改变任何状态。
5. WorkUnit 创建时固定 provider 及版本；worker 只能领取 provider id 匹配的 Attempt。升级 worker 不会让旧 WorkUnit 因精确版本变化被跳过/失效（ADR-0085）；如调用契约的能力/effect/idempotent/stream 真正不兼容，仍按 `provider_changed` 拒绝。
6. lease 过期、worker 断连或 daemon 重启时，协调器记录 `attempt.lease_lost`（一次），终止该 Attempt；恢复由重试/恢复策略决定。重启后的旧 `session_id` 一律无效；旧 job 的 `interrupted` 行为不变。

### 6. Request、回答与全局查询

1. 首期的动态等待来自 Worker 的 `needs_input`：Attempt 结束、RequestGroup 创建和 WorkUnit 进入 `waiting` 在同一次 journal commit 中完成。首期不在 Attempt 中途动态创建 Request。
2. 回答调用以 `submission_id` 为幂等键，对 RequestGroup 内**全部** Request 做一次校验；任一项非法或不完整则整组不写，仍保持打开；全部合法则一次 commit 记录答案、关闭整组，并为同一 WorkUnit 创建下一个 Attempt（携带答案与原有 `worker_context`）。相同 `submission_id` 和相同摘要返回原结果；已关闭组的迟到/不同答案拒绝，不启动新 turn/Attempt。
3. 新增全局查询/回答 API：`flow.requests.list`、`flow.requests.get`、`flow.requests.answer`（读取可选 filter：run、flow、kind、provider、状态、deadline；使用稳定游标分页）。Request 索引是从 work-bearing journal **重建的派生态**，不是权威存储；可以带可重建缓存，但不得双写。operator 可读全部，worker 插件只能看到/回答自己 WorkUnit 的 Attempt 所属的请求；WebXUI 通过 operator 作用域查询。
4. 不把新 Request 映射到 `wait_id`，也不改变旧 `flow.runs.submit/approve/signal`。旧 `human`/`wait`/gate 继续使用旧暂停路径；新 activity 等待使用 RequestGroup。首期由 Worker 问题/审批产生 RequestGroup；门禁/recovery 的专用 Request 节点在后续票实现，但 Request kind 已在模型中预留。
5. Request 默认不自动超时；activity 可配置 deadline。到期关闭 RequestGroup 并按该 WorkUnit 的恢复策略处理，不静默创建 Attempt。

### 7. 取消、恢复与资源边界

1. 取消根 run 必须持久、幂等：关闭其全部 pending RequestGroup，取消排队 Attempt，并让活跃 Attempt 在下一次 heartbeat 的响应中看到 `cancel_requested`；不再创建新 Attempt。较晚的回答、结果或 heartbeat 不得复活 WorkUnit/run。
2. 非幂等/写类 Attempt 租约丢失、worker 崩溃或结果未知时，不自动重跑，创建 `recovery` RequestGroup，提供 flow 认可的操作（`retry` / `fail` / `mark_success` / `cancel`），由操作员决定；重试时新建 Attempt。
3. 首期只有根 run 的平铺图；activity 嵌套于 subflow/recursion 需要后续的 child-run park/reattach 工作，嵌套于 region 需要按 item/round 的 WorkUnit 身份与同 run 嵌套恢复工作，均明确拒绝而非静默降级。
4. 资源租约（worktree/合并/发布串行）、prompt 目录解析与版本固定、Agent managed-turn worker、WebXUI Request/恢复 UI 是 ADR-0186 首期验收的一部分，但不在本 ADR 的基础契约里；它们在本契约之上按后续票增量实现，不改变本 ADR 的旧 flow 兼容边界。

## Verification

- WorkUnit/Attempt/RequestGroup/Request 的纯状态迁移单测；重复 creation key、重复 finish、旧 fence/lease、组内一项非法、重复答案、取消与迟到答案测试。
- journal 追加/commit/snapshot/replay：有 activity 的 run 在 compaction 后仍保留未终态 WorkUnit/Attempt/Request；旧 run 的 journal 与投影结果不变。
- 平铺 flow 端到端（测试 Worker）：`task → activity → task` 混用可运行；activity 挂起不占 run 线程/`flow_max_runs`；完成恢复只结算一次；Worker 队列/槽/租约/心跳/fence/重启失效测试。
- 加载期确认 activity 在 region body 中拒绝；子 run 中确认以 `activity_nested_unsupported` 明确失败；旧 flow/2.0 回归与调用作业重启测试不变。
- 4 个并发 run 的 Agent 型 Attempt 只验证协议层行为；真实 Agent/WebXUI 接入在后续票做宿主端到端验收。

## Consequences

- 首期 flow 引擎的可运行范围扩大为“同步节点 + 平铺持久 activity”，但旧执行核心和同步 `task` 节点不变；持久 activity 的挂起/恢复、worker 控制面和 Request 成为 flow 新的长期维护边界。
- 不能支持嵌套 activity 的情况下，迁移后的工作台流程必须把每个 durable activity 放在根 run 顶层；子流程/循环内的 activity 要在后续嵌套票完成后再开放。
- 使用新的 `RunStatus::Parked`、`WorkView` 和新 work 事件后，新宿主生成的含 activity 的 run 不能被旧宿主恢复；旧 run 不受影响。调用作业、`flow::worker` 释放 seam、旧 `wait_id` 和 `paused(interrupted)` 继续保持各自语义。
