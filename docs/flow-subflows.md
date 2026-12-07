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

父记录**不**维护 children 列表：从子记录顺着 `parent_run` 反查即可，父记录
保持不可变。`Trigger` 仍是 `Capability{call}`，不新增变体（旧 daemon 读新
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

每次 attempt、每个 loop item 的调用各产生**一条**子 run；旧记录保留，便于
对比。父 step 的 `retry` 重放时会新建子 run，`parent_run`/`parent_step` 相同。

## 崩溃恢复

父 step 已 `step.dispatched`、reply 还没回来时 daemon 崩溃：恢复不能直接重试
subflow step，否则会再建一条 child run（重复副作用）。引擎在恢复分流时先查
`parent_run`/`parent_step` 反查已有的子 run：

- 子 run 还活着、父 step 又没有记录 completion：父 run 停在
  `paused(interrupted)`；daemon 日志的 detail 点名 child run（`flow.run` 只看
  得到 `pause_reason: interrupted`）。操作员用 `flow.recover` 裁决：
  `--success` 填入 child 的 output，或先取消 child 再 `--retry`。
- 子 run 不存在（崩溃发生在 `invoke` 之前）：按普通未知 in-flight 分流，
  只读/幂等写自动重试，此时才会新建 child run。
- 上次 attempt 留下的终态 child 不算「这次派发过」：当前 attempt 崩在 `invoke`
  之前时照常重试。child 已终态而父 step 没有 completion 的窗口（reply 丢失）
  不在自动保护内，`--retry` 会再建一条 child，需要操作员自行判断。

真进程用例：`tests/http/durability.rs` 的 `real_sigkill_subflow_inflight_*`
（child 自己的 compact 崩溃）与 `real_sigkill_subflow_intent_*`（invoke 前崩溃）。
