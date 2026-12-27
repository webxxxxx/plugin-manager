# flow run 进度事件：service.flow_run_progress

## Status

Accepted（2026-12-27；实施票 [#1181](https://github.com/webxxxxx/plugin-manager/issues/1181)，已本地与真实宿主验证）。补充 [ADR-0079](0079-flow-run-changed-event.md)：在保持停止事件契约不变的前提下，为步骤条提供事件驱动的 run 进度失效提示。

## Context

### 当前事实

1. **宿主已有 flow run 投影与停止事件，但没有进度事件。**
   - `src/flow/run.rs` 的 `RunView` 包含 `status`、`pause_reason`、`pause_node`、`wait_id`、`nodes`（节点状态 `started/succeeded/failed/skipped/pending/cancelled`）、`input` 等；`src/daemon/flow_runtime/worker.rs` 的 `RunLog::watch` 回调在每条 journal 事件应用后更新共享 `RunView` 并调用 `hub.publish`。
   - ADR-0079 的 `service.flow_run_changed` 只在终态和 `paused(interrupted)` 发布，不能驱动普通运行中、门/等待暂停、手动暂停/继续、节点推进的步骤条刷新。
   - 用户明确要求 WebXUI 的步骤条与暂停/继续/取消控制**不使用轮询**，因此不能靠页面定时查 `flow_run`。

2. **WebXUI 需要实时知道“当前跑到哪一步、状态是什么”。**
   - WebXUI 工作台已有事件订阅线程（`host_events`）和 UI 事件刷新（`workbench/event`，现有 300ms 防抖）。
   - 需求详情目前没有步骤条和 run 操作按钮；流停止/失败后需求 RETRY 也只有失败后的重启动。
   - 宿主控制面已有 `svcd.flow_pause`、`svcd.flow_continue`、`svcd.flow_cancel`（以及 `flow.runs.recover/retry/compact`）；WebXUI 的 `FlowHost` 只接了 cancel/start/list/get/signal/submit。

## Decision

1. **新增宿主事件主题 `service.flow_run_progress`。**
   - 属于 `service.*` 宿主保留命名空间；插件不能发布；加入插件订阅白名单与 `known_plugin_namespaces` 的宿主主题豁免，与 `service.config_changed`、`service.flow_run_changed` 同等处理。
   - **不改** `service.flow_run_changed` 的停止语义；停止协调订阅方继续只处理终态/`paused(interrupted)`。
   - 订阅方按 `run_id` 调用 `flow_run` 取权威 `RunView`（input/nodes/pause/error）；进度事件不承载节点输出、输入或错误详情。

2. **只在“步骤可见投影”变化时发布。**
   - 步骤可见签名：`RunView.status`、`pause_reason`、`pause_node`、`wait_id`，以及 `nodes` 的 `(node_id, state)` 集合（排序后比较）。
   - worker 在 `RunLog::watch` 应用每条 journal 事件后计算签名；与上一条签名相同则不发布，避免输出/信号等不改变步骤投影的事件产生噪声。
   - payload：
   ```json
   {
     "run_id": "run-...",
     "flow": "webxui.workbench.pipeline",
     "status": "paused",
     "pause_reason": "gate",
     "pause_node": "gate1",
     "wait_id": "gate1#1"
   }
   ```
     可选字段缺省省略；不包含 `input`、节点输出、错误 detail、密钥或大对象。发布失败/无订阅者不影响 run。
   - 事件 live-only、不持久化、无 ack/重放；订阅者落后/`Reset` 时按现有约定重新查询权威状态。同一 run 的并发连续事件由宿主事件环按订阅合并。

3. **宿主接线。**
   - `worker.rs` 继续由 `FlowRuntime` 注入可选 `HostEventBus`；新增 `publish_run_progress` 使用同一总线；`RunSpec` 无需扩字段。
   - host 版本提升到 0.2.18；`docs/plugin-bridge.md` 更新主题表与错误文案。

## Consequences

- WebXUI 收到进度事件后可立即刷新需求视图中的步骤条与状态，无需轮询；普通暂停/继续/节点推进也可见。
- 事件数量与节点状态变化相关；签名去重避免不改变步骤投影的 journal 事件刷屏；高频 loop flow 仍可能产生较多进度事件，依赖宿主每插件/topic 合并与消费方回源限流。
- 停止事件订阅方不受影响；新增主题只对显式订阅的插件可见。
- 不解决 flow 控制 UI 本身的权限/交互；WebXUI 仍需接入 pause/continue 并加确认。

## Implementation

- 实施分支 `feat/1181`（#1181），宿主版本 0.2.18。
- `src/kernel/events.rs` 新增 `SERVICE_FLOW_RUN_PROGRESS` 并加入 `plugin_topic_allowed`；`src/daemon/events.rs` 的 `known_plugin_namespaces` 豁免 host 主题列表同步加入该项，订阅错误文案列出三个宿主主题；`src/daemon/tests/bridge.rs` 的订阅测试同时订阅 config/changed/progress 三个宿主主题。
- `src/daemon/flow_runtime/worker.rs` 在 `RunLog::watch` 中 `apply` 后计算 `RunProgressKey`（status、pause_reason/pause_node/wait_id、排序的 nodes (id,state)），与上次签名比较；变化才发布 `service.flow_run_progress`，payload 为 `{run_id,flow,status,pause_reason?,pause_node?,wait_id?}`。`publish_run_changed` 停止事件路径不变；发布失败忽略。
- 测试：`kernel::events` 白名单断言；`worker::tests::progress_key_tracks_status_pause_and_node_states` 覆盖状态/暂停/节点状态签名变化与 payload 字段；`flow_runtime` 集成测试 `a_flow_run_progress_event_tracks_pause_and_terminal_projection` 用真实 worker 覆盖暂停（wait_input）与成功终态的进度事件、payload 无 input/输出字段。

## Verification

- kernel 白名单测试 `only_known_topics_are_open_to_plugin_subscriptions` 断言 `service.flow_run_progress` 可订阅；bridge 测试 `host_event_subscriptions_are_validated_and_pruned_when_plugin_restarts` 同时订阅 config/changed/progress 三个宿主主题（known namespace 豁免生效），非法命名空间仍拒绝。
- `worker::tests::progress_key_tracks_status_pause_and_node_states`：状态、pause 字段、节点状态变化改变签名；仅 output/last_seq 变化时签名不变（watch 路径据此去重、不重复发布）；payload 只含约定字段（running/paused 两例精确比较）。
- `flow_runtime` 集成测试 `a_flow_run_progress_event_tracks_pause_and_terminal_projection`：真实 worker 在 wait_input 暂停、succeeded、cancelled 时发布进度事件；payload 含 run_id/status/pause_reason/pause_node/wait_id 且无 `input`；无订阅者的旧 flow 测试继续通过（发布可选）。
- 宿主单元测试 `cargo test --bin svcd -- --test-threads=1`：**2188 passed**（新增进度测试 2 项）。已知并行负载下 `supervise::ops::slot::tests::hooks::a_full_set_of_hook_calls_reports_busy` 偶发时序失败、单跑通过（本轮修改前已有）；既有 `tests/http` 基线失败见 ADR-0079。
- 真实宿主（2026-12-27；host 0.2.18 / webxui 0.3.170）：部署后对临时需求启动 requirement run；WebXUI 日志连续收到 `service.flow_run_progress`（running 节点推进、paused/wait、cancelled），`flow.run.progress` 事件与需求视图 `flow_run.steps` 同步；临时需求随后删除，当前无活跃 run/任务。
- 文档：`docs/plugin-bridge.md` 已同步主题契约；本 ADR 记录实现与验证。
