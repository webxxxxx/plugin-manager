# 插件启停事件：service.state_changed

## Status

Accepted（2026-12-29；实施票 [#1183](https://github.com/webxxxxx/plugin-manager/issues/1183)）。在既有宿主事件总线上新增插件启用状态变化通知。

## Context

### 当前事实

- 宿主事件总线 `src/kernel/events.rs` 当前允许插件订阅的宿主主题只有 `service.config_changed`、`service.flow_run_changed`、`service.flow_run_progress`；`service.state_changed` 不在白名单，且桥测试明确将其作为未开放主题断言拒绝。
- `src/daemon/driver/dispatch.rs` 的 `Enable` / `Disable` 控制命令只调用 `set_enabled` 修改插件 `enabled` 标记与状态；`src/supervise/ops/lifecycle.rs:set_enabled` 不发布宿主事件。
- `service.config_changed` 只在配置写入成功时发布（`src/face/api/config.rs`、`src/daemon/blocking.rs`），不能代表插件启停状态变化。
- Agent 加载宿主工具目录时从 `svcd.capability_catalog` 读取已安装插件的全部能力，不按插件 `enabled` 过滤；禁用插件（如 anydoc、pdf-edit、turso、photocraft、ocr）的工具因此仍会出现在目录中并导致调用报插件未启用。
- 工具型插件常见 `enabled=true, state=stopped`（按需调用），过滤必须依据 `enabled=false`，不能依据 `state`。

## Decision

1. 新增宿主主题 `service.state_changed`（`src/kernel/events.rs` 常量 `SERVICE_STATE_CHANGED`），加入插件订阅白名单，插件不可发布（`service.*` 宿主保留）。
2. 新增 `HostEventBus::publish_service_state_changed(service, enabled)`，payload 为 `{ "service": "<id>", "enabled": <bool> }`。
3. `Enable` / `Disable` 控制命令在 `set_enabled` 成功（Ok）后发布该事件；失败不发布。事件只作失效提示，不作为权威状态来源，订阅方收到后回读 `svcd.services` / 能力目录。
4. 桥订阅校验、错误文案与 `docs/plugin-bridge.md` 同步列出新主题；测试覆盖白名单、发布 payload 与 bridge 订阅，Enable/Disable 发布路径由控制命令成功后调用。

## Consequences

- Agent 等订阅方可在插件 enable/disable 后实时刷新宿主工具目录，无需轮询或反复重建核心目录。
- 事件不持久化、无 ack，订阅者落后时按既有事件总线约定收到 `Reset` 并回源刷新。
- 不改变 `service.config_changed` 与 flow 事件的既有语义；不发布 start/stop 状态，避免与 `enabled` 语义混淆。
- 需要插件端更新订阅主题并在旧宿主上降级；宿主与 Agent 的兼容策略由插件端负责。

## Implementation

- `src/kernel/events.rs`：新增 `SERVICE_STATE_CHANGED`、白名单项与 `publish_service_state_changed`；补发布与白名单测试。
- `src/daemon/driver/dispatch.rs`：`Enable`/`Disable` 成功后发布 `service.state_changed`，失败路径不发布。
- `src/daemon/events.rs`：订阅错误文案与 `known_plugin_namespaces` 豁免列表加入新主题。
- `src/daemon/tests/bridge.rs`：同时订阅 config/state/flow 宿主主题的 bridge 测试，保留非法主题拒绝断言。
- `docs/plugin-bridge.md`：更新允许订阅的主题与 payload 说明。

## Verification

- `cargo test --bin svcd -- --test-threads=1` 中 kernel events、daemon bridge / driver 相关测试通过。
- 测试覆盖：`service.state_changed` 可订阅且不可由插件发布；`publish_service_state_changed` payload 含 `service`/`enabled`；bridge 接受新宿主主题；Enable/Disable 控制命令成功后才调用发布方法。
