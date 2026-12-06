# flow 持久执行与事件溯源：业界模型与最小可行方案

> 调研日期：2026-12-06（Asia/Shanghai）。
> 范围：回答 #672 / G2 的六个问题——权威状态、崩溃窗口、恢复策略、重放、保留与压缩、
> 单机文件后端的最小可行模型；对照 Temporal / Step Functions / Airflow / Argo。
> 方法：官方文档优先；仓库侧读 `main` 的 `orchestrate` 实现。凡推断标「推断」，
> 凡未取到原文标「未确认」。本文给方案与建议，不代替 G2 的决策，也不写生产代码。

---

## 0. 结论

- **推荐 B：append-only journal + 周期 snapshot**。journal 是权威状态，snapshot（现有
  run 记录 + checkpoint）是物化视图；启动时 replay journal 尾部重建，恢复后继续。
- **不照搬 Temporal 的确定性重放**。Temporal 重放的是用户代码；我们的 step 是声明式
  调用，表达式是封闭、确定性的，真正不确定的是插件副作用。记录「意图 + 结果」就能
  恢复，不需要重放命令、也不需要用户代码可重入。
- **三个硬点决定成败**：
  1. 派发前把 `step.dispatched`（含输入摘要、attempt、item、call id）fsync 落盘；
  2. 完成后再把 `step.completed` fsync 落盘；
  3. 只落盘了 intent、没有 result 的 step 是「未知」，按 `effect` / `idempotent`
     分流：读重试，写且非幂等暂停等人工。
- **成本可接受**：事件 ~250 B；10 步 flow 约 30 条 / 8 KB；1000 项 loop 约 2000 条 /
  0.5 MB；每步 2 次 fsync，按 tick 批量。真正要小心的是 HDD 上的 fsync 延迟和磁盘满。
- **不做**：全量命令重放、分布式 worker、跨机恢复、把 run 状态搬进嵌入式数据库。

---

## 1. 仓库现状（决定方案的硬事实）

| 事实 | 出处 | 含义 |
|---|---|---|
| run 记录只在入队、开始、审批/取消、终态等少数点写盘 | `src/orchestrate/ops/engine/admit.rs:61`、`src/orchestrate/ops/run.rs:336`、`src/orchestrate/ops/run/end.rs:122/241/480` | 运行中的 step 进度不在 run 记录里；权威状态在内存 |
| checkpoint 默认关；每流可覆盖 | `src/platform/settings/flow.rs:86-89`（`checkpoint: false`） | 没有 checkpoint 的 run 崩溃后没有任何逐步状态 |
| checkpoint 在派发前写 `Running`，结算后写终态 | `src/orchestrate/ops/run/dispatch.rs:170`、`src/orchestrate/ops/run/checkpoint.rs:56-95` | 已有 intent/result 雏形，但粒度只到 step |
| checkpoint 写入先 `sync_all` 再 rename | `src/orchestrate/ops/checkpoint.rs:317-381` | 单文件耐久；但整条链路是 best-effort，写失败只记日志、不阻止派发 |
| loop 每项状态只在内存：`status`、`outputs`、`attempts`、`inflight` | `src/orchestrate/ops/run.rs` 的 `LoopState` | 中断后无法从第 N 项继续 |
| 持久化的 `LoopRecord` 只有计数和失败列表，没有每项输出/状态 | `src/orchestrate/model/run.rs:151-161` | 即便有 step checkpoint，也恢复不了 loop 中间态 |
| 启动把 `queued` / `running` / `paused` 一律标 `failed` | `src/orchestrate/ops/store.rs:159-181` | 没有自动恢复；等审批的 run 也不跨重启 |
| `resume` 只接受已结束 run + `each` 模式；loop/repeat 不是恢复点 | `src/orchestrate/ops/resume.rs:104-174` | 能人工从 step 重跑，不能精准续跑；loop/repeat 被明确拒绝 |
| pending 通知在启动时标 `failed`，不重试 | `src/orchestrate/ops/store.rs:183-203` | 完成/失败通知会丢 |
| `invoke` 只返回「已交给 carrier」的取消 token，没有插件受理 ack | `src/orchestrate/ops/calls.rs:59-74`、`src/orchestrate/ops/run/dispatch.rs:268-300` | 发出后崩溃 = 结果未知；`Ok` 不代表插件已执行 |

**一句话**：run 记录是审计，checkpoint 是可选快照，权威状态在内存。当前能回答
「这条 run 跑过哪些 step、结果是什么」，不能回答「崩溃瞬间哪个调用在飞、它到底
执行了没有」，也不能自动继续。

---

## 2. 业界怎么存「权威状态」

### 2.1 Temporal：Event History 是权威，重放是恢复手段

- **Event History 是 append-only 的持久日志**，记录 Workflow Execution 生命周期内的
  全部事件；它既用于崩溃恢复，也用作审计日志。Workflow 代码不直接执行副作用，而是
  向服务发 Command，服务把 Command 映射成 Event 持久化；Worker 崩溃后用 Event
  History 重放代码，恢复到崩溃前一刻再继续。见 [Events and Event History](https://docs.temporal.io/workflow-execution/event)、
  [Event History](https://docs.temporal.io/encyclopedia/event-history)（访问 2026-12-06）。
- **Activity 事件是「调度 / 开始 / 完成 / 失败 / 超时 / 取消」**；Activity 失败默认
  按 Retry Policy 重试，实际是至少一次执行，所以要求 Activity 幂等。见
  [Activity Execution](https://docs.temporal.io/activity-execution)、
  [Retry Policy](https://docs.temporal.io/encyclopedia/retry-policies)（访问 2026-12-06）。
- **长任务不靠 worker 一直活着**：支持异步完成（Async Completion）和 Task Token，
  外部系统拿 token 回调完成；Activity 通过 heartbeat 接收取消。见同上。
- **历史有硬上限**：51,200 事件或 50 MB 会终止执行，10,240 事件 / 10 MB 开始告警；
  用 Continue-As-New 换一条新执行，避免历史无限增长。见
  [Continue-As-New](https://docs.temporal.io/develop/ruby/workflows/continue-as-new)（访问 2026-12-06）。
- **重放要求确定性**，所以改 Workflow 代码要用 Patching 或 Worker Versioning；重放
  不匹配会报 non-determinism。见 [Patching](https://docs.temporal.io/patching)（访问 2026-12-06）。

**可借用**：append-only 事件、snapshot/continue-as-new、in-flight 未知靠 timeout 兜底、
activity 幂等要求。**不借用**：用户代码重放与版本补丁机制——我们没有用户代码。

### 2.2 Step Functions：执行历史 + 从失败 step redrive

- **Standard Workflow 保留执行历史 90 天**；单条执行历史上限 **25,000 事件**；执行
  最长 1 年；任务输入/输出 256 KiB。见
  [Service quotas](https://docs.aws.amazon.com/step-functions/latest/dg/service-quotas.html)（访问 2026-12-06）。
- **redrive 从失败的 step 继续**：保留成功 step 的结果，不重跑；使用原输入、原状态机
  定义/版本；失败后 14 天内可 redrive。见
  [Redrive executions](https://docs.aws.amazon.com/step-functions/latest/dg/redrive-executions.html)（访问 2026-12-06）。
- **错误处理是 Retry + Catch**：Retry 按错误名匹配，支持 interval、backoff、max
  attempts、max delay、jitter；Catch 跳到 fallback state。见
  [Handling errors](https://docs.aws.amazon.com/step-functions/latest/dg/concepts-error-handling.html)（访问 2026-12-06）。
- **回调任务用 Task Token**：`.waitForTaskToken` 把 token 交给外部系统，外部
  `SendTaskSuccess` / `SendTaskFailure` 后继续；心跳超时防挂死。见
  [Service integration patterns](https://docs.aws.amazon.com/step-functions/latest/dg/connect-to-resource.html)（访问 2026-12-06）。

**可借用**：redrive 的语义就是「从失败 step 继续、成功结果复用」，和现有
`flow.resume --from` 同构；Task Token/心跳是长流程的缺口。**注意**：redrive 不是
事件重放，它依赖服务端保存的执行历史；我们的对应物是 journal + checkpoint。

### 2.3 Airflow：元数据库是权威，task state store 做续跑

- **TaskInstance 表是权威**：Airflow 源码注释原话「Task instances store the state of a
  task instance. This table is the authority and single source of truth around what tasks
  have run and the state they are in.」见
  [airflow.models.taskinstance](https://airflow.apache.org/docs/apache-airflow/1.10.9/_api/airflow/models/taskinstance/index.html)（访问 2026-12-06）。
- **状态机是显式的**：`none → scheduled → queued → running → success/failed/skipped/
  up_for_retry/...`；调度器用数据库行锁把 TaskInstance 从 scheduled 推进到 queued，
  保证并发与 pool 限制。见 [Tasks](https://airflow.apache.org/docs/apache-airflow/stable/core-concepts/tasks.html)、
  [Scheduler](https://airflow.apache.org/docs/apache-airflow/stable/administration-and-deployment/scheduler.html)（访问 2026-12-06）。
- **Resumable Tasks（3.3+）**：task state store 是「唯一能在 worker 崩溃后仍被下一次
  attempt 读到的 per-task-instance 存储」；任务在丢进度前写 checkpoint，重试时从
  checkpoint 继续。对提交外部作业的任务，`ResumableJobMixin` 在轮询前持久化外部
  job id，重试时重连而不是重复提交。见
  [Resumable Tasks](https://airflow.apache.org/docs/apache-airflow/stable/core-concepts/resumable-tasks.html)（访问 2026-12-06）。
- **retry 保留 task state；clear 丢弃**：clear 表示「重跑」，checkpoint 记录的是
  「做到哪」，不是「用什么做到」；要保留 checkpoint 得显式 `keep_task_state`。见同上。
- **catchup 默认关**：错过的调度点不自动补跑；`catchup=True` 才补。见
  [Dag Runs](https://airflow.apache.org/docs/apache-airflow/stable/core-concepts/dag-run.html)（访问 2026-12-06）。

**可借用**：task state store 的「key-value checkpoint + 外部 job id」正是我们 loop
per-item 需要的形状；retry vs rerun 的区分值得写进契约。**不借用**：数据库行锁与
调度器 HA——单机不需要。

### 2.4 Argo：CRD status 是权威，controller reconcile

- Argo 的 Workflow 是 Kubernetes CRD；WorkflowStatus 里有 `nodes`（「node ID → node
  status」的映射）和 `progress`；node status 的 `phase` 是 Pending/Running/Succeeded/
  Skipped/Failed/Error/Omitted。见
  [WorkflowStatus](https://github.com/argoproj/argo-workflows/blob/c706107148b90e8dc35a76e30f0e1179df7c4583/sdks/java/client/docs/IoArgoprojWorkflowV1alpha1WorkflowStatus.md)（访问 2026-12-06）。
- controller 通过 reconcile 循环处理 Workflow 与 Pod 的 add/update，把期望状态推进到
  实际状态；架构说明见
  [Architecture](https://argo-workflows.readthedocs.io/en/release-4.1/architecture/)（访问 2026-12-06）。
- 结果/日志/artifact 不塞进 status，放对象存储或 Pod 日志；status 只放控制面事实。

**可借用**：node 级 phase + 「status 只放控制面事实、大对象外置」与我们的
`preview + blob` 同构；**不借用**：Kubernetes 的 reconcile 是「观察实际状态后收敛」，
我们没有可观察的 Pod，只有插件调用，所以仍需要 intent/result 事件来补「未知」。

### 2.5 对照表

| 系统 | 权威状态 | 恢复单位 | 重放 | in-flight 未知 | 保留 |
|---|---|---|---|---|---|
| Temporal | Event History（append-only） | Workflow / Activity | 确定性重放 | Activity timeout + 重试；要求幂等 | 51.2k 事件 / 50 MB，Continue-As-New |
| Step Functions | 执行历史 | State / Task | Redrive 从失败 step 继续 | Task Token + Heartbeat | 25k 事件 / 90 天 |
| Airflow | 元数据库 TaskInstance | Task Instance | 无事件重放；retry / resumable state store | 外部 job id + 重连 | DB 保留策略 |
| Argo | CRD `.status.nodes` | Node | controller reconcile；无事件重放 | Pod 状态可观察 | CRD / 归档 |
| **本仓现状** | **内存 + run 文件 + 可选 checkpoint** | **Step** | **无** | **无** | run / checkpoint 各自保留 |

---

## 3. 崩溃窗口与「in-flight 未知」

一次调用的完整生命周期有五个点：

```
intent(持久化) → send → accept(插件收到) → execute → completion(持久化)
```

Temporal 用 `ActivityTaskScheduled` 作为 intent，`ActivityTaskStarted/Completed` 作为
结果；Airflow 用 task state store + 外部 job id；Step Functions 用 task token。我们
目前只有：

- intent：`persist_step(Running)`（仅在 checkpoint 开启时）；
- completion：step 结算后的 `persist_step`；
- **没有 accept**：`invoke` 返回 `Ok` 只代表 carrier 接受了调用，不代表插件收到或执行。

### 3.1 崩溃矩阵

| 崩溃点 | 已持久化的事实 | 启动动作 | 副作用风险 |
|---|---|---|---|
| 入队写盘前 | 无 | 客户端没拿到 run id；无 run | 无 |
| 入队后、开始前 | run 记录 `queued` | 重新入队 | 无 |
| 开始后、admission 前 | run 记录 `running` | 重算 admission | 无 |
| admission 后、派发前 | 无 step 事件（或 `admitted`） | 重新派发 | 无 |
| 派发 intent 后、`invoke` 前 | `step.dispatched` | 未知：无法区分是否已 send | 读重试；写暂停 |
| `invoke` 返回后、插件执行前 | `step.dispatched` | 未知 | 同上 |
| 插件执行后、completion 落盘前 | `step.dispatched` | 未知 | 同上；写操作可能已发生 |
| completion 落盘后、结算前 | `step.completed` | 重放 completion，不重调 | 无 |
| 结算后、下一派发前 | `step.completed` / `step.settled` | 继续调度 | 无 |
| gate 暂停中 | `run.paused` + gate 事件 | 恢复 paused，等审批 | 无 |
| 通知入队后、发送前 | `notification.queued` | outbox 重发 | 可能重复（用 key 去重） |
| 通知发送后、标记前 | `notification.queued` | 重发 | 可能重复 |

关键结论：**只要 intent 与 result 之间没有原子边界，就必然存在「未知」窗口**。能做的
不是消灭它，而是把窗口缩到最小（intent fsync、accept ack、插件幂等键），并为窗口内
的 step 定义明确策略。若给 wire 增加「插件已受理」的 `call.accepted`，只能缩短
`invoke` 后到插件执行前的窗口；插件执行后到 completion 落盘前仍然是未知，不能替代
幂等键。

### 3.2 未知 step 的默认策略

| 契约 | 默认动作 | 理由 |
|---|---|---|
| `effect: Read` | 自动重试 | 读没有副作用；最坏是多一次调用 |
| `effect: Write` + `idempotent: true` | 带 idempotency key 自动重试 | 插件承诺去重；key 让承诺可执行 |
| `effect: Write` + `idempotent: false` | **暂停 run，等人工** | 副作用可能已发生，自动重试可能重复扣款/重复发消息 |
| 契约缺失 / 目标消失 | 暂停 run | 不能猜 |

每条 run 可以有 `recovery: auto | pause | fail` 覆盖默认；默认 `pause`，与 ADR-0052
「副作用不可撤销」的立场一致。

---

## 4. 三个可选模型

### 4.1 A：Snapshot+（在现有 checkpoint 上补）

- 保留 run 记录 + step checkpoint；
- 补：`queued` 自动重新入队、`paused` 跨重启、loop per-item checkpoint、
  `step.dispatched` 的 attempt/item 字段、通知 outbox；
- 不做 append-only journal；重放只能靠 checkpoint 的 step 结果。

优点：改动最小，复用现有 store；缺点：没有时间线，无法回答「第几次 attempt、哪个
item 在飞、为什么重试」，无法做 run diff/审计；`step` 中间事件仍然只有结算后的摘要。
适合只想要「崩溃后能继续」而不需要「重放找问题」的场景。

### 4.2 B：Journal + Snapshot（推荐）

- 每条 run 一个 append-only `journal.jsonl`；事件是权威；
- run 记录 + checkpoint 是周期性 snapshot（物化视图）；
- 启动时加载 snapshot，replay journal 尾部，重建运行态；
- 支持 audit replay、result replay、run diff；不做用户代码重放。

优点：恢复精度到 attempt/item；可解释、可重放；写入成本可控；不需要数据库。
缺点：事件 schema 与兼容、fsync 成本、压缩/保留、崩溃注入测试。

### 4.3 C：Full deterministic event sourcing

- 记录 Command，启动时重放整个流程定义与表达式，重新计算所有映射；
- 插件调用也重放（或记录结果后跳过）。

优点：理论上最接近 Temporal；缺点（推断）：我们的表达式已经确定性，重放纯计算没有
收益；插件副作用不可能重放，最终仍要记录结果；复杂度和体积最高。**不推荐**。

### 4.4 对比

| | A Snapshot+ | B Journal+Snapshot | C Full replay |
|---|---|---|---|
| 权威 | checkpoint/run 记录 | journal | command journal |
| 恢复精度 | step（loop 粗） | step/attempt/item | step/attempt/item |
| 时间线/重放 | 无 | audit + result replay | 确定性重放 |
| 写放大 | 低 | 中（2–4 事件/step） | 高 |
| 实现复杂度 | 低 | 中 | 高 |
| 生产代码量（粗估） | 0.5–1k 行 | 1.5–2.5k 行 | >4k 行 |
| 体积 | 低 | 中（~0.5 MB/千项 loop） | 高 |
| 适合 | 只求续跑 | 续跑 + 排障 + 审计 | 通用代码工作流 |

---

## 5. 推荐方案 B 的具体设计

### 5.1 存储布局

```
<data>/flow-runs/<run-id>.json           现有 run 记录（snapshot）
<data>/flow-runs/<run-id>.journal.jsonl  新增：append-only 事件
<data>/flow-runs/blobs/<sha256>          现有输入 blob；输出可复用 checkpoint/blob
<data>/flow-checkpoints/<flow>/<run>/    现有 step checkpoint（snapshot 的一部分）
```

`.jsonl` 不会被现有 `scan()` 的 `.json` 过滤误读；run 记录格式不变，旧记录仍可读。
journal 与 run 记录同目录，便于一起 GC。

### 5.2 事件

每行一个 JSON，字段固定、载荷只放摘要或 blob 引用：

```json
{"v":1,"seq":12,"at":"2026-12-06T15:00:00.000Z","type":"step.dispatched",
 "run":"r-01J...","step":"fetch","attempt":1,"item":null,
 "target":"url.get","call":"c-7","input":"sha256:...","revision":"sha256:..."}
```

| 事件 | 关键字段 | 何时写 | 是否 fsync |
|---|---|---|---|
| `run.queued` | input、trigger、flow revision、binding hash | 入队、返回 run id 前 | 是 |
| `run.started` | — | 开始调度 | 否（可与下一条合并） |
| `step.admitted` | join、needs 终态、when | 准入判定后 | 否（可重算） |
| `step.dispatched` | target、attempt、item、input 摘要、call id、capability version | `invoke` 前 | **是** |
| `step.completed` | state、output 摘要、class、detail | 调用完成后 | **是** |
| `step.settled` | 终态、output 摘要、cached/resumed | 写回 run 记录/预算后 | 否（可由 completed 重算；随 `run.finished` 落盘） |
| `step.retry_scheduled` | attempt、next_at | 决定重试 | 否 |
| `gate.paused` / `gate.approved` | note | gate 进入/批准 | 是（批准） |
| `run.paused` / `run.resumed` | reason、from | 暂停/恢复 | 是 |
| `run.finished` | state、error | 终态 | 是 |
| `notification.queued/sent/failed` | target、state | 通知 | 是（queued） |

大对象（step 输入/输出、事件流）不写进 journal，写现有 blob/checkpoint，journal 只
存 `sha256:` 引用。这样 journal 单行稳定在 200–400 B，且与 `$blob` 的既有语义一致。

### 5.3 fsync 与批量

- **必须 fsync**：`run.queued`、`step.dispatched`、`step.completed`、`run.finished`、
  `gate.approved`、`notification.queued`。前三个是恢复正确性的边界，后三个是外部可见
  动作的边界。
- **可批量**：`step.admitted`、`step.retry_scheduled`、`run.started` 与同一 tick 的
  下一条必须 fsync 的事件合并；`run.started` 可以并在第一个 dispatch 里。
- **按 tick 批量**：一个 tick 内多个 ready step 的 `step.dispatched` 先全部 append，
  一次 `sync_data`，再逐个 `invoke`；完成侧同理。这样 1000 项 loop 不必 1000 次
  fsync，而是按并行度/批量摊薄。
- append 用 `O_APPEND`，单行一次 `write_all`；崩溃留下的半行在启动时丢弃（要求每行
  以 `\n` 结尾、`seq` 严格递增，缺号即截断到最后一个完整前缀）。

### 5.4 snapshot 与 replay

- snapshot = 现有 run 记录 + checkpoint step 文件；额外写一个 `snapshot.seq`（或
  journal 最后一条已物化的 seq），避免重复 replay。
- 触发 snapshot：每 N 条事件（建议 256）、run 暂停、run 终态、daemon 空闲时。
- 启动恢复：
  1. 扫 `flow-runs/*.journal.jsonl`，读最后一条事件与 snapshot.seq；
  2. 加载 run 记录 + checkpoint；校验 `seq` 连续；
  3. 从 `snapshot.seq+1` replay 到末尾，重建 `ActiveRun`；
  4. 按状态分流：`queued` 重新入队；`paused` 恢复；`running` 处理未完成 step；
  5. 终态事件已存在 → 只补 run 记录，不重新调度；
  6. pending 通知进 outbox。
- **不要复用 `ActiveRun` 的内存结构直接反序列化**：新增 `RunSnapshot -> ActiveRun`
  的构造器，把 `LoopState`、`current_index`、`attempts`、`inflight` 显式重建；
  取消 token、deadline 等瞬时字段在恢复时按「重新派发」生成，不写入 journal。

### 5.5 loop / repeat

- loop 每项写 `step.dispatched`（带 `item`）与 `step.completed`（带 `item`），
  输出进 blob；snapshot 的 `LoopState` 保存 `status[]`、`outputs[]`、`attempts[]`。
- 恢复时：`Done` 项复用；`Pending` 项重新派发；`Inflight` 且无 completion 的项按
  §3.2 的未知策略处理；`Filtered` 项跳过。
- repeat 每轮写 `round.dispatched` / `round.completed`（或复用 `step.*` 加 `round`），
  恢复时从最后已完成的 round 继续；`until` 在恢复后重新求值一次。
- 这样可以撤掉 `resume.rs` 里「loop/repeat 不是恢复点」的拒绝，改成「loop/repeat
  从 item/round 恢复」。

### 5.6 重放

- **audit replay**：`flow.replay <run>` 只读，返回时间线（事件、step 输入/输出摘要、
  attempt、item、class、detail），不调用任何能力。
- **result replay**：`flow.resume <run> --from <step|step#item>` 用记录的上游输出
  重跑下游；现有 `seed_resume` 已做 step 级，扩展到 item/round。
- **verify replay**：用记录的输入重算 `input`/`output` 映射，与记录的摘要比较；不一致
  报 `replay drift`，用于发现定义/表达式变更或数据损坏。
- **不做**：把插件调用重放一遍。副作用不可重放，重放只用于读/审计。

### 5.7 版本绑定

- `run.queued` 记录 `flow_revision`（定义内容哈希）与 binding hash；
  `step.dispatched` 记录 target 的 capability version。
- replay 用 run 绑定的版本，不读当前定义；resume 仍要求 binding 一致（现有规则）。
- 定义改了但用户要重跑：新建 run（新 revision），不修改旧 run 的 journal。

### 5.8 保留与压缩

- journal 保留跟随 `flow_runs_keep_days`；终态 run 可以先做一次全量 snapshot，再按
  保留策略整体删除（journal + record + checkpoint）。
- 单 run 事件上限建议 50,000（Temporal 51,200；Step Functions 25,000）；超限时写
  `run.truncated` + snapshot，后续只记 step 级摘要，或让 run 失败并保留现场。
- 压缩：终态 run 的 journal 可 gzip 归档；不影响 replay（先解压）。
- 磁盘配额：journal 计入现有 run/checkpoint 预算，新增 `flow_journal_max_bytes`；
  超限时先压缩终态，不删活跃 run。

### 5.9 失败处理

- **journal 写失败必须 fail closed**：`step.dispatched` 写不进去就不调用，run 进
  `paused`（`reason: storage`）或 `failed`，不能沿用现在「best-effort、继续跑」的
  策略——那会让「恢复」变成谎言。
- run 记录/checkpoint 仍可 best-effort（它们是 snapshot，丢了可以 replay 重建）。
- 磁盘满、只读、权限错：进 `paused`，控制台显示原因；恢复后从 journal 继续。

---

## 6. 成本与风险

### 6.1 量级

| 场景 | 事件数 | journal 大小 | fsync 次数 |
|---|---:|---:|---:|
| 10 步串行 | ~25 | ~8 KB | ~20 |
| 100 步并行 8 | ~250 | ~80 KB | ~200 |
| 1000 项 loop | ~2000 | ~0.5 MB | ~2000（可按 tick 批量） |
| 10000 项 loop | ~20000 | ~5 MB | ~20000（需要批量/上限） |

事件按 250 B 估；输出/事件流不进 journal，实际增长主要来自 item 数。对比 run 记录
（含 8 KiB 预览）和 blob，journal 不是体积大头。

### 6.2 风险

- **fsync 延迟**：HDD 上 5–10 ms/次，1000 项 loop 可能 10–20 s；按 tick 批量 + 只在
  派发/完成边界 fsync，能压到并行度级别。需要基准测试（SSD/HDD、Windows/WSL）。
- **半行/损坏**：启动时只接受最后一个完整前缀；`seq` 缺号即截断；严重损坏时保留
  journal 供人工分析，run 标 `failed(interrupted)`，不自动删除。
- **Windows**：`sync_all` 与 rename 的语义与 Unix 不同；现有 `write_atomic` 已有
  Windows 先删再 rename 的分支，journal 追加要单独验证。
- **事件 schema 演进**：`v` 字段 + 向后兼容的 `#[serde(default)]`；旧 journal 不因
  新字段失效。
- **敏感数据**：journal 只放摘要/引用，不放明文输入输出；run 记录的 8 KiB 预览仍
  可能含敏感值，secret 引用落地时要一起打码。
- **重复通知**：outbox 至少一次；notify 目标需要幂等键，否则可能重复发消息。
- **测试**：崩溃注入（在 intent 后、send 后、completion 后、snapshot 后 kill -9）；
  恢复后状态与「不崩溃跑完」一致；replay 幂等。

---

## 7. 给 G2 的决策清单

1. **journal 是否常开？** 建议常开；它小、可压缩，且是「稳定」的前提。checkpoint
   仍可按流开关（它存大对象）。
2. **单 run 事件上限？** 建议 50,000；超限 snapshot + `run.truncated`，不静默丢事件。
3. **未知 in-flight 的默认？** 读重试；写且 `idempotent` 重试；写且非幂等暂停；
   每流 `recovery` 覆盖。默认 `pause`。
4. **中断 run 的状态？** 建议 `paused` + `pause_reason: interrupted`，复用 gate 的
   非终态语义；`flow.resume` 扩展为可继续 paused run，`flow.approve` 只用于 gate。
5. **启动自动恢复范围？** `queued` 自动重新入队；`paused` 恢复等待；`running` 只有
   全部未知 step 都可安全重试才自动继续，否则暂停。
6. **是否给契约加 idempotency key？** 建议加可选字段（`run/step/attempt/item` 派生）；
   没有它，`idempotent: true` 只是声明，重试仍可能重复。
7. **journal 布局？** 建议 `<run>.journal.jsonl` 与 run 记录同目录；不破坏现有 scan。
8. **fsync 批量？** 建议按 tick 批量，只对 `run.queued` / `step.dispatched` /
   `step.completed` / `run.finished` / `notification.queued` 强制。
9. **保留？** 复用 `flow_runs_keep_days`；新增 `flow_journal_max_bytes`；终态可压缩。
10. **重放 API？** 建议 `flow.replay`（audit）+ `flow.resume --from`（result）+
    `flow.replay --verify`（drift）；不做命令重放。

---

## 8. 与现有语义的关系

这次改动落在 flow-semantics §1 的**事实**一栏：run 记录 + admission 之外，增加
append-only journal 作为恢复/审计事实。它不改变「就绪」「结果」「传播」三个答案：

- `needs` / join / when / on_error 的判定规则不变；
- 恢复后的 run 仍按同一份 binding 调度；
- 未知 step 暂停只是把「不能确定」显式化，不产生第二种失败语义。

需要新 ADR（建议 ADR-0055）回答：journal 是否权威、未知策略、paused 复用、事件 schema
与保留。`flow-semantics` §10 的 resume 规则要重写为「journal + snapshot 恢复」，
§14 的「loop/repeat 不是恢复点」要删除。

---

## 9. 来源

- Temporal：[Events and Event History](https://docs.temporal.io/workflow-execution/event)、
  [Event History](https://docs.temporal.io/encyclopedia/event-history)、
  [Activity Execution](https://docs.temporal.io/activity-execution)、
  [Retry Policy](https://docs.temporal.io/encyclopedia/retry-policies)、
  [Continue-As-New](https://docs.temporal.io/develop/ruby/workflows/continue-as-new)、
  [Patching](https://docs.temporal.io/patching)（访问 2026-12-06）。
- AWS Step Functions：[Service quotas](https://docs.aws.amazon.com/step-functions/latest/dg/service-quotas.html)、
  [Handling errors](https://docs.aws.amazon.com/step-functions/latest/dg/concepts-error-handling.html)、
  [Service integration patterns](https://docs.aws.amazon.com/step-functions/latest/dg/connect-to-resource.html)、
  [Redrive executions](https://docs.aws.amazon.com/step-functions/latest/dg/redrive-executions.html)（访问 2026-12-06）。
- Apache Airflow：[Tasks](https://airflow.apache.org/docs/apache-airflow/stable/core-concepts/tasks.html)、
  [Dag Runs](https://airflow.apache.org/docs/apache-airflow/stable/core-concepts/dag-run.html)、
  [Scheduler](https://airflow.apache.org/docs/apache-airflow/stable/administration-and-deployment/scheduler.html)、
  [Resumable Tasks](https://airflow.apache.org/docs/apache-airflow/stable/core-concepts/resumable-tasks.html)、
  [TaskInstance API](https://airflow.apache.org/docs/apache-airflow/1.10.9/_api/airflow/models/taskinstance/index.html)（访问 2026-12-06）。
- Argo Workflows：[Architecture](https://argo-workflows.readthedocs.io/en/release-4.1/architecture/)、
  [WorkflowStatus](https://github.com/argoproj/argo-workflows/blob/c706107148b90e8dc35a76e30f0e1179df7c4583/sdks/java/client/docs/IoArgoprojWorkflowV1alpha1WorkflowStatus.md)（访问 2026-12-06）。
- 本仓：`src/orchestrate/ops/{checkpoint,resume,store}.rs`、
  `src/orchestrate/ops/run/{checkpoint,dispatch}.rs`、`src/platform/settings/flow.rs`
  （读于 `main` 2487680a）。
