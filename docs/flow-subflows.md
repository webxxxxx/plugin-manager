# 子流（复合服务调用）

flow 的 step 以 `<service>.<capability>` 为 target；当那个服务是另一条 flow 时，
step 就**调用一条子流**。复合服务在注册表与调用面上和普通服务没有区别
（ADR-0011），所以子流可以再嵌套，不需要任何新语法。

## 记录

子 run 是独立的 run 记录（自己的预算、并发、journal、retention、取消）：

| 字段 | 含义 |
|---|---|
| `parent_run` | 调用它的父 run id |
| `parent_step` | 父 run 里发起调用的 step id |
| `parent_attempt` | 父 step 这一次派发的 attempt（1 起） |
| `parent_item` | loop item 下标（非 loop 为 None） |
| `parent_round` | repeat 轮次（非 repeat 为 None） |

父 step 在派发前先定下子 run id，并把它连同 `(step, attempt, item|round)` 写进
父 journal 的 `step.dispatched`（`child` 字段）；子 run 记录同时带上同组坐标。
「同一次派发」以这两边对得上为准，恢复不靠按 step 反查历史 child 猜。

父记录**不**维护 children 列表：子记录顺着 `parent_run`/`parent_step` 指回父，
父记录保持不可变。`Trigger` 仍是 `Capability{call}`，不新增变体（旧 daemon 读新
记录时不会因为未知枚举整条反序列化失败）。表达式面不新增 root：子 run id
只进记录、不进值。

## 失败

| 子 run 终态 | 父 step |
|---|---|
| succeeded | succeeded，output = 子 run 的 reply |
| succeeded + `partial` | succeeded（partial 不向上传播） |
| failed | failed，class/detail 继承子 run 的失败 |
| cancelled（父 run 取消） | cancelled 沿父的取消路径，父 run 也 cancelled |
| cancelled（父 step 超时） | 子 run cancelled；父 step 记 Timeout，父 run 按失败处理（不因超时被取消） |
| cancelled（外部 `flow cancel`） | failed(class=Cancelled)，detail 带子 run id，**不**级联取消父 run；`best_effort` 分支仍能跑 |

## 取消

- 父 run 取消（客户端、`flow cancel A`、预算/墙钟）→ 父 step 的在飞 token 取消
  → 子 run 的 `parent_cancel` 触发 → 子 run 走同一条 `cancel()`，detail 为
  「parent run cancelled」；更深层级用同一路径级联。
- **queued / paused 的子 run 也会被取消**：取消检查在每轮 tick 的准入与暂停
  处理之前跑，不需要等准入或等批准。
- 父 step 超时同样取消子 run：超时取消的正是派发时交给子流的 token。
- 子 run 被取消**不**反推父 run 状态。
- **子 run 停在人工闸门（Paused）期间，父 step 的超时冻结**：父 step 的剩余
  时间在子 run 恢复后接着算，所以 `gate` 不会因为父 step 的默认 30s 超时被误杀。

## 预算、准入与深度

子 run 有自己的 `flow_max_steps_per_run` / `flow_max_bytes_per_run` /
`flow_max_run_secs` 预算，不消耗父 run 的步数预算；`flow_parallel_steps` 是
每 run 的，父子的并行槽互不占用。

准入：

| 约束 | 根 run | 子 run |
|---|---|---|
| `flow_max_runs` | 计入 | **不**计入 |
| `flow_queue` | 排队 | 排队（满队列回 `busy`，可重试） |
| `flow_runs_per_flow` / `flow.limits.max_runs` | 计入 | 计入（同一子流被多个父并发调用会串行） |

静态深度：加载期沿「step.target 是另一条 flow」的边算最长链（根 = 0 条边），
超过 `MAX_FLOW_DEPTH = 8` 的 flow 以 `flow.limit` 拒绝，detail 带链。决策与
取舍见 [ADR-0044](adr/0044-subflow-admission-and-depth.md)。

## 重试与 loop

每次 attempt、每个 loop item、每个 repeat round 的调用各产生**一条**子 run；
旧记录保留，便于对比。父 step 的 `retry` 重放时新建子 run：`parent_run`/
`parent_step` 相同，`parent_attempt`（或 item/round）区分是哪一次派发。

## 崩溃恢复

父 step 派发前就把这次派发的 child id 写进 `step.dispatched`；恢复时按这个 id
认「同一次派发」，不再按 step 反查历史 child：

- **child 已终态**（succeeded / failed / cancelled）：把它当已经到达的 reply
  结算父 step——成功走该 step 的 `output` 映射写 `step.completed`；失败按失败表
  继承 class/detail 并走既有 `retry` / `on_error`。不重派，`step.dispatched` 不增加。
- **child 还活着**：父 run 保持 Running，记住 child id（reattach），child 终态后
  同一 tick 结算；child 自己停在闸门时沿用父链超时冻结。不会新建 child，也不会
  因为「child 在跑」把父 run 暂停。
- **child 从未创建**（journal 有 id，但没有对应的 run）：崩在 `invoke` 前后，
  用同一个 child id 重派，不新增 attempt。
- **读不回 child**（reply blob 已 prune / 记录不可读）：fail closed，父 run 停在
  `paused(interrupted)` 并在 detail 里点名 child id；`flow.recover --retry` 对已有
  child 绑定的 step 会拒绝，避免再建一条 child。
- **旧 journal**（`step.dispatched` 没有 `child` 字段）：同样 fail closed 暂停，
  由操作员用 `flow.recover` 裁决；不静默重派。

loop 与 repeat 按 item / round 逐项对齐：同一 step 的多个 child 各自绑定自己的
item/round，恢复只重派确实没有 child 的那一项，不再整步暂停。

真进程用例：`tests/http/durability.rs` 的 `real_sigkill_subflow_inflight_*`
（child 自己的 compact 崩溃后 reattach）与 `real_sigkill_subflow_intent_*`
（invoke 前崩溃）。
