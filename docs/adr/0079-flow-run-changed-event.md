# flow run 状态事件：service.flow_run_changed

## Status

Proposed（2026-12-27；实施票待开）。补充 [ADR-0074](0074-host-event-bus-and-plugin-subscriptions.md) 与 [ADR-0078](0078-plugin-event-publish-and-subscriptions.md)：在宿主事件总线上增加 flow run 的状态失效提示。

## Context

### 当前事实

1. **宿主事件总线已有，但宿主只发布配置变更。**
   - `src/kernel/events.rs` 的 `HostEventBus` 提供有界环（1024 条 / 1 MiB）、单调 `seq`、实时订阅、每 topic 合并、落后 `Reset`；单个 payload 上限 16 KiB。
   - 插件订阅白名单当前为 `service.config_changed` 加已知插件命名空间（`plugin_topic_allowed`）；`service.*` 为宿主保留，插件不能发布。
   - host 0.2.16 的 `src/daemon/events.rs` 只在订阅/发布适配器层暴露这些语义；flow run 的变化没有进入该总线。

2. **flow 的取消/失败/暂停已经是事实，但插件看不到。**
   - `src/flow/engine/mod.rs` 用 `run.cancelled` / `run.failed` / `run.paused` 写入 journal；`RunView` 有 `run_id`、`flow`、`status`、`pause_reason`、`error`、`input` 等投影。
   - `src/daemon/flow_runtime/mod.rs::cancel` 置取消令牌并投递 `Command::Cancel`；worker 在 `src/daemon/flow_runtime/worker.rs` 写 `RunCancelled` 后结束。flow 事件目前只进 run journal、`feed::Hub` 的 per-run SSE 与 `RunView`，没有发到插件事件总线。
   - 结果是宿主 UI/API 可以取消 run，但订阅方（如 WebXUI）只能靠定时查询或已有 watcher 空闲判断，不能立即知道 run 已终止。

3. **插件可以按权限查询 run。**
   - 插件经 `svcd.call` 的 `flow_run` / `flow_runs_list`（权限见 ADR-0075）读取权威 `RunView`，`RunView.input` 可用于定位工作台项目和需求；事件不需要承载业务 payload。
   - 现有 flow run 读取能力是只读查询，不改变 run 状态。

## Decision

1. **新增宿主事件主题 `service.flow_run_changed`。**
   - 由宿主内部发布，属于 `service.*` 保留命名空间；插件发布该主题仍按现有规则拒绝。
   - 插件订阅白名单加入该主题；订阅仍走 `svcd.events_subscribe`，每插件一个订阅、重复调用替换 topic 集合、插件停止/重启失效。
   - v1 不支持通配符、不提供事件历史回放。

2. **只在停止相关状态变化时发布。**
   - 终态：`succeeded` / `failed` / `cancelled`。
   - 暂停：`paused` 且 `pause_reason` 为 `interrupted`（崩溃恢复留下的未决派发）；`gate` / `wait_input` / `wait` / `manual` / `journal_limit` 不发布该事件，避免把正常等待或可继续的操作员暂停误当停止。
   - 同一 run 的状态重复写入不重复发布；事件只在状态真正变化时发出。

3. **payload 只携带定位与状态字段。**
   ```json
   {
     "run_id": "run-...",
     "flow": "webxui.workbench.pipeline",
     "status": "cancelled",
     "pause_reason": "interrupted",
     "reason": "可选：取消原因或失败 detail"
   }
   ```
   - 不包含 `input`、节点输出、模型内容、密钥或大对象；字段有界，受宿主事件 16 KiB 上限约束。
   - 订阅方收到事件后必须调用权威查询（`flow_run` / `flow_runs_list`）读取 `input` 与完整状态；事件只是失效提示。
   - 发布失败、无订阅者或订阅者落后都不影响 flow 本身；丢失事件由订阅方启动/`Reset` 对账补齐。

4. **接线方式。**
   - `FlowRuntime` 持有可选的 `Arc<HostEventBus>`（由 daemon 装配点注入；测试可不注入），worker 在 run 状态变化且 journal 已接受该事件后发布。
   - `HostEventBus::publish` 负责唤醒；发布不阻塞 worker 的推进线程。
   - 现有 `RunView`、`flow_run`、SSE 与控制面语义不变；不新增持久化、ack 或 replay。

## Consequences

- WebXUI 等工作台订阅方可在 run 取消/失败/中断时立即触发本地停止协调（取消 watcher/dev_run、取消 agent 会话、标记执行记录）；不再只靠轮询发现。
- 外部调用方（host UI/API/CLI）取消或导致 flow run 失败时，插件也能被动收到失效提示；插件不需要知道是哪个订阅者。
- 事件丢失或订阅迟到时，仍需订阅方在启动、`Reset` 和低频兜底时回查 run；本事件不能替代权威查询。
- 主机增加一个 host 主题白名单条目和 worker 的轻量发布点；事件环容量与投递语义沿用 ADR-0074/0078。
- 不改变 `flow.cancel` 的语义：取消只写 run 终态并终止 flow worker；agent 会话与插件后台任务的级联停止由消费方按该事件协调。

## Verification

- `kernel::events` 白名单测试：`service.flow_run_changed` 可订阅，插件发布仍被拒绝。
- flow runtime 测试：取消/失败/成功/`paused(interrupted)` 发布一次事件，payload 含 run_id/flow/status；正常 `paused(gate/wait)` 不发布；无订阅者不影响 run；订阅者收到后能按 run_id 查到终态。
- 现有 flow 测试、bridge 事件测试、host 测试通过；启动/`Reset` 补查与其他宿主事件主题不回归。
- 文档：`docs/plugin-bridge.md` 补充主题契约，ADR-0074/0078 保留原有语义。

## Out of scope

- 持久化 flow run 事件、离线重放、ack、通配符订阅。
- 为每个 flow 节点发布事件或把 run journal 直接镜像到事件总线。
- 在 host 侧自动取消 agent 会话或插件后台任务（由 WebXUI/agent 等消费方协调）。
