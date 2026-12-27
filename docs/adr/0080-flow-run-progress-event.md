# flow run 进度事件：service.flow_run_progress

## Status

Proposed（2026-12-27；实施票待开）。补充 [ADR-0079](0079-flow-run-changed-event.md)：在保持停止事件契约不变的前提下，为步骤条提供事件驱动的 run 进度失效提示。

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

## Verification

- kernel 白名单与 bridge 测试：`service.flow_run_progress` 可订阅、插件发布 `service.*` 仍拒绝、`known_plugin_namespaces` 豁免。
- worker 单测：运行开始/节点状态变化/门暂停/继续/取消分别产生进度事件，签名不变的事件不重复发布，payload 只含约定字段。
- flow_runtime 集成测试：真实 run 节点推进/暂停时订阅者收到进度事件；按 run_id 查到权威 RunView；无订阅者不影响 run。
- 宿主单元测试通过；真实宿主部署后 WebXUI 日志确认收到进度事件。详细宿主验证记录写入 ADR 与合并前结果。
