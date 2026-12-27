# flow run 状态事件：service.flow_run_changed

## Status

Accepted（2026-12-27；实施票 [#1180](https://github.com/webxxxxx/plugin-manager/issues/1180)，已本地与真实宿主验证）。补充 [ADR-0074](0074-host-event-bus-and-plugin-subscriptions.md) 与 [ADR-0078](0078-plugin-event-publish-and-subscriptions.md)：在宿主事件总线上增加 flow run 的状态失效提示。[ADR-0080](0080-flow-run-progress-event.md) 另增进度事件，不改变本 ADR 的停止事件语义。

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

## Implementation

- 实施分支 `feat/1180`（#1180），宿主版本 0.2.17。
- `src/kernel/events.rs` 新增 `SERVICE_FLOW_RUN_CHANGED`，并加入 `plugin_topic_allowed`；插件发布 `service.*` 仍被 `plugin_topic_publishable` 拒绝；`src/daemon/events.rs` 的订阅错误信息同步列出该主题。`known_plugin_namespaces` 的宿主主题豁免从只排除 `service.config_changed` 扩为同时排除 `service.flow_run_changed`，否则桥会把它当未知插件命名空间拒绝（live 验证发现并已补测试 `host_event_subscriptions_are_validated_and_pruned_when_plugin_restarts` 同时订阅两个宿主主题）。
- `FlowRuntime` 增加可选 `events: Option<Arc<HostEventBus>>` 与 `with_host_events` 构造器；`src/daemon/mod.rs` 在 daemon 装配点注入 `host_events`；`RunSpec` 把同一总线传给每个 run worker。
- `worker.rs` 的 `RunLog::watch` 回调在投影/hub 之后调用 `publish_run_changed`：`run.succeeded` → `succeeded`，`run.failed` → `failed`（`error.detail`），`run.cancelled` → `cancelled`（`reason`），`run.paused(interrupted)` → `paused` + `pause_reason=interrupted`；`gate/wait/wait_input/manual/journal_limit` 与其他事件不发布。reason/detail 截断到 1024 字，避免超过 16 KiB 事件上限。发布失败静默忽略，不影响 run。
- `worker.rs` 单测 `run_changed_payload_covers_terminal_and_interrupted_events` 覆盖取消/失败/中断与正常 gate 暂停不发布；`flow_runtime` 测试 `a_flow_run_terminal_event_is_published_but_gate_pause_is_not` 覆盖真实 worker 回调 + HostEventBus 订阅与 payload。
- `docs/plugin-bridge.md` 同步主题契约；`docs/adr/0079` 保留 live-only / 无重放 / 权威查询语义。

## Verification

- `kernel::events` 白名单测试 `only_known_topics_are_open_to_plugin_subscriptions`：`service.flow_run_changed` 可订阅，插件发布 `service.*` 仍被拒绝。
- `worker.rs` 单测 `run_changed_payload_covers_terminal_and_interrupted_events`：取消/失败/成功 payload、`paused(interrupted)` payload、正常 `paused(gate)` 不发布、2000 个 ASCII/CJK 字符的 reason 被截断到 1025 字符以内。
- `flow_runtime` 测试 `a_flow_run_terminal_event_is_published_but_gate_pause_is_not`：真实 worker 取消发布一次事件，payload 含 run_id/flow/status/reason；gate 暂停不发布；收到事件后按 run_id 查到 `cancelled`；无订阅者时 run 仍正常结束为 `cancelled`。
- `host_event_subscriptions_are_validated_and_pruned_when_plugin_restarts`：桥订阅同时包含 `service.config_changed` 与 `service.flow_run_changed` 被接受，进程重启后订阅清理，非法宿主/插件命名空间仍拒绝。
- 宿主单元测试：`cargo test --bin svcd -- --test-threads=1` 2186 项全部通过；默认并行模式下 `supervise::ops::slot::tests::hooks::a_full_set_of_hook_calls_reports_busy` 偶发时序失败、单跑通过（本轮修改前已有）。`tests/http` 的两个既有失败（`ui::plugin_web_ui_serves_assets_with_base_and_etag` 的 Vary 头期望、`composite::a_fat_composite_package_installs_runs_configures_flows_and_uninstalls_cleanly` 的聚合工具列表）已在未修改的 `origin/main` 上复现，与本票 diff 无关。
- 真实宿主（2026-12-27）：宿主 0.2.17 部署后重启；WebXUI 0.3.168 日志确认“已订阅 agent 审批/提问/会话/中断与 flow run 事件”。外部取消 workbench run `run-1798359355701-1` 后 WebXUI 收到 `service.flow_run_changed` 并执行停止协调；flow 失败 run `run-1798359341857-0` 同样收到事件并记录 `flow.run.stopped`。
- 文档：`docs/plugin-bridge.md` 补充主题契约，ADR-0074/0078 保留原有语义。

## Out of scope

- 持久化 flow run 事件、离线重放、ack、通配符订阅。
- 为每个 flow 节点发布事件或把 run journal 直接镜像到事件总线。
- 在 host 侧自动取消 agent 会话或插件后台任务（由 WebXUI/agent 等消费方协调）。
