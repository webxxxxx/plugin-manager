# flow `on_pause`、`/run_id` 与 per-run 事件信箱

## Status

Accepted（2026-12-26，主线票 06）。

## Context

工作台流水线要求：

- flow 在人工/等待节点暂停后，宿主轻量回调工作台能力创建 Decision；回调不得阻塞或影响暂停。
- 表达式能拿到当前 run id，供回调/票据记录关联。
- agent 的 `chat.notify` 等生产者在 flow 到达等待之前就可能发出信号；按 `wait_id` 定向投递会丢早到事件或报错，需要 per-run 持久信箱。
- 旧宿主必须明确拒绝含新字段的 flow（fail-closed），不能在加载时静默丢弃或跑半截。

## Decision

1. **`/run_id`**：表达式根（字符串，无子路径），所有根作用域映射可见；`Frame` 携带 `run_id`，校验/求值/编辑器根清单三处同源。
2. **`on_pause: {uses, in}`**（`human` 与 `wait(for.signal)`）：
   - `uses` 进入 flow 的绑定需求集合（与 task uses 相同：固定 bindings 必须逐条覆盖；run 起点一次解析）；`in` 必须是对象映射，按当前作用域求值（可引用 `/run_id` 等）。
   - `run.paused` 事件 commit 之后、引擎返回暂停视图之前调用一次。调用输入 = `in` 求值结果叠加宿主注入的 `{run_id, wait_id, node, attempt, resume_action, form, display}`（注入键覆盖同名键；`form`/`display` 缺省为 `null`）；`resume_action` 对 human 为 `submit`、对 signal wait 为 `signal`。
   - 回调是 side effect：宿主给 5s 协作式预算；**失败/超时只记日志、不重试、不影响暂停**；回调失败或进程重启丢失不补发（工作台对账用 `flow_runs_list`/`flow_run` 补建）。
   - v1 仅根 run 自身节点：子流派生的子 run 跳过 `on_pause`；`gate` 回调后置。
   - 校验：`uses` 必须是 `<capability>@<major>`；`in` 必须是对象；duration wait 不允许 `on_pause` / `timeout_secs`。
   - 旧宿主把 `on_pause` 当未知节点字段 fail-closed（`NodeCommon.extra` 校验）；不提高 IR 版本（仍 flow/2.0，向后兼容扩展）。
3. **per-run 持久事件信箱**：
   - `flow.runs.signal`（及管理工具 `svcd.flow_run_signal`）两种形态（二选一）：`wait_id` 定向当前等待（保留 S4 `chat.notify` 的旧语义）；或 `name`/`signal`/`key`（缺省从 `payload.signal`/`payload.key` 取；`chat.notify` 不需要改协议）按名字投递信箱。
   - 信箱事件写 journal 新事件 `signal.queued {name, key?, payload}` / `signal.consumed {seq}`，投影在 `RunView.mailbox`（FIFO）与 `RunView.signal_keys`（全 run 生命周期去重）；重启从 journal 恢复。
   - `wait(for.signal)` 到达时：信箱已有同名事件则直接消费并成功（payload 不满足 wait 表单则该节点以 `invalid_signal` 失败）；否则暂停。若暂停在 signal 等待上收到同名事件（含重启后 `drive` 检查），立即校验/消费并结算节点。
   - 容量 `MAILBOX_CAPACITY = 64`：满后投递返回 `mailbox_full`（不丢旧事件）；run 终态后按名字投递返回已结束错误（重复 key 仍幂等返回当前视图）。
   - `wait(for.signal)` 新增可选 `timeout_secs`：暂停带 deadline，到点节点以 `timeout` 失败（`wait_wake` 不再跳过 signal 等待）。
   - 控制面同步校验权限/形状，命令异步投给 run 线程；与 S1 权限/审计一致（按 run 所属 flow 的 owner/flow target 权限校验）。
4. **文档/编辑器/夹具**：`docs/flow-semantics.md`、`docs/flow-expressions.md`、编辑器 schema/根清单/默认校验与 `samples/flows/on-pause.flow.json` 同步更新；两端校验同源（后端 `flow::validate` 为权威，编辑器只做即时提示）。

## 兼容性

- 旧 flow 定义（无新字段）行为不变；`flow.runs.signal` 带 `wait_id` 的请求结果不变；`wait_id` 仍同步校验/幂等。
- 旧宿主读到带 `on_pause`/`timeout_secs` 的节点在加载/校验阶段报未知字段（fail-closed）。
- `RunView` 增加 `mailbox`/`signal_keys` 字段（缺省空、序列化省略空）；journal 新事件类型只在运行/恢复时出现。

## 验证

- 引擎测试（`on_pause_tests`）：on_pause 在 pause commit 后调用一次且 payload 字段/`in` 合并正确、失败不重试；早到事件不暂停且不回调；FIFO、key 去重、容量上限、重启后消费；signal 等待超时；`/run_id` 表达式与校验拒绝规则。
- 运行时测试（`daemon::flow_runtime::pause_tests`）：host 收到 on_pause 调用；按名字投递信号（暂停中/早到）完成 run，重复 key 幂等。
- 文档/编辑器检查脚本（`tools/check-flow-editor-v4.mjs`）；全量 `cargo test` / WSL check。

## 已知限制

- 子流/子 run 的 on_pause 回调、gate 回调后置。
- 回调失败不重试不补发；由工作台对账兜底。
- 信箱事件 payload 计入 journal 单事件上限（大 payload 会被日志层拒绝）；事件信箱只保证单 run 内顺序，不跨 run 广播。
- 等待超时只有 `fail` 语义，没有 `on_timeout: cancel` 配置。
