# 子流（复合服务调用）

flow 的 step 以 `<service>.<capability>` 为 target；当那个服务是另一条 flow 时，
step 就**调用一条子流**。复合服务在注册表与调用面上和普通服务没有区别
（ADR-0011），所以子流可以再嵌套，不需要任何新语法。

## 记录

子 run 是独立的 run 记录（自己的预算、并发、checkpoint、取消）：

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
| cancelled（外部 `flow stop`） | failed(class=Cancelled)，detail 带子 run id，**不**级联取消父 run；`best_effort` 分支仍能跑 |

## 取消

- 父 run 取消（客户端、`flow stop A`、预算/墙钟）→ 父 step 的在飞 token 取消
  → 子 run 的 `parent_cancel` 触发 → 子 run 走同一条 `cancel()`，detail 为
  「parent run cancelled」；更深层级用同一路径级联。
- **queued / paused 的子 run 也会被取消**：取消检查在每轮 tick 的准入与暂停
  处理之前跑，不需要等准入或等批准。
- 父 step 超时同样取消子 run：超时取消的正是派发时交给子流的 token。
- 子 run 被取消**不**反推父 run 状态。

## 预算与并发

子 run 有自己的 `flow_max_steps_per_run` / `flow_max_bytes_per_run` /
`flow_max_run_secs` 预算，不消耗父 run 的步数预算；`flow_parallel_steps` 是
每 run 的，父子的并行槽互不占用。跨 run 的准入（`flow_max_runs` 是否数
子 run、静态深度上限）见准入票（#590）。

## 重试与 loop

每次 attempt、每个 loop item 的调用各产生**一条**子 run；旧记录保留，便于
对比。父 step 的 `retry` 重放时会新建子 run，`parent_run`/`parent_step` 相同。
