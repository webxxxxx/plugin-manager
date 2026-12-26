# 插件事件发布与订阅

## Status

Accepted（2026-12-27）。补充 [ADR-0074](0074-host-event-bus-and-plugin-subscriptions.md)，实施跟踪 #1179。

## Context

ADR-0074 的宿主事件总线已经支持订阅、有界环、`Reset` 和宿主内部发布，但 v1 明确把发布限制在宿主，插件主题白名单只有 `service.config_changed`。

审批能力随后采用了点对点调用：agent 直接调用 `webxui.wb_agent_approval_event`。这带来两个问题：

- agent 在普通 UI 会话中也会对没有 WebXUI execution 的 session 发跨插件调用；
- agent 必须知道 WebXUI 的服务名与能力名，其他插件无法复用，question 等事件仍依赖轮询。

## Decision

1. 新增插件桥能力 `svcd.events_publish {topic, payload}`：
   - 插件只能发布自己命名空间下的主题：`topic` 形如 `<publisher_plugin_id>.<event>`；
   - `service.*`、`svcd.*` 为宿主保留，插件发布直接拒绝；
   - payload 沿用宿主事件总线约束（序列化后不超过 16 KiB）；
   - 返回 `{seq}`。没有订阅者时发布仍成功，事件只进入有界环并按既有策略淘汰；发布方不感知订阅者。
2. 订阅白名单扩展为：
   - 宿主主题 `service.config_changed`；
   - 任意已知插件命名空间下的主题（首段为插件 id），精确匹配，v1 不支持通配符；
   - 每个插件一个订阅，重新调用 `events_subscribe` 替换 topic 集合；插件停止/重启后旧订阅作废。
3. 沿用 ADR-0074 的投递语义：live-only、不持久化、无 ack、游标落后 `Reset`、同一订阅在轮询周期内按 topic 合并最新事件。事件是通知/失效提示，不是事实源；审批、question 等状态仍以 agent 的 pending/audit 查询为准，消费方在刷新或 Reset 时对账。
4. 权限边界：v1 不引入 manifest 声明；发布权限由发布者身份 + 命名空间前缀强制，订阅仅对已知插件命名空间开放。本机插件共享同一用户权限，事件内容按“可能被任意本机插件订阅”处理，不得放入密钥。
5. 插件 SDK（`plugins` 仓库）提供 `Peer::publish_event(topic, payload)`、`Peer::subscribe_events(topics)`、`Peer::unsubscribe_events()` 封装；具体 topic schema 由领域插件定义并在文档记录。

## Consequences

- agent 只发布 `agent.approval.requested/resolved` 与后续 question 事件，不知道 WebXUI；其他插件可订阅同一主题。
- 插件不再需要为每个事件接收方新增专用能力；无订阅者时不再产生跨插件 RPC，也不需要处理“未知 session”。
- 事件可能合并、重复或触发 `Reset`；消费方必须回源：WebXUI 保留审批/question 对账，启动与 `Reset` 时补查。
- 不提供离线重放、持久化事件日志或通配符订阅；这些如需支持，另开 ADR。
- 旧 `wb_agent_approval_event` 等点对点桥接能力在消费方迁移完成后删除，相关 ADR/插件桥文档同步更新。
