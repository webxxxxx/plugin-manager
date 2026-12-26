# 宿主事件总线与插件订阅

## Status

Accepted（2026-12-25）。实施跟踪 #1176。2026-12-27 由 [ADR-0078](0078-plugin-event-publish-and-subscriptions.md) 扩展：插件可发布自身命名空间，订阅白名单加入已知插件命名空间。

## Context

宿主状态变化（例如系统组件 MCP 配置写入）目前只能靠插件重启或调用热路径重复读取
权威来源才能看到。Agent 曾因此在每次 MCP 工具调用前查询 `mcp.servers` 获取最新
`timeout_ms`；这会增加热路径调用，也无法让其它组件共享同一次状态变化。

代码里已经有面向不同消费者的 `face/uichannel.rs::EventBus`（插件通知到 UI）、
`ConsoleHub`（控制台快照）、flow `feed::Hub`（run 事件的进程内重放）与调用期
`EventKind`。它们分别承担 UI、快照、持久历史与单次调用流语义，不应被合并成一个
通用广播。仓库原先“不引入事件总线”的口径也需要收窄。

## Decision

1. 新增**宿主事件总线**，只承载宿主拥有的状态变化通知；不统一或迁移调用期事件、
   flow journal/事件环、ConsoleHub、插件 UI 通知。总线在 `src/kernel/events.rs`
   提供进程内订阅 API，v1 由 `src/daemon/events.rs` 的插件桥适配器消费。
2. 宿主事件是**失效提示**：不持久化、不做事件溯源、不要求 ack。总线保留有界
   环形历史（1024 条 / 1 MiB）和单调 `seq`；单条 payload 上限 16 KiB。订阅只收
   建立之后的实时事件，不提供 `since` 或历史回放；订阅者建立订阅后立即回权威
   来源刷新一次。订阅者落后于事件环或通知队列满时，宿主发 reset，订阅者回源
   刷新全部已订阅 topic。同一订阅每 topic 只保留最新事件，合并后投递，不阻塞
   发布方。
3. 桥能力与通知：
   - `svcd.events_subscribe {topics:[...]} → {seq}`，再次调用替换 topic 集合；
     每个插件进程一个订阅，topic 精确匹配，v1 支持 `service.config_changed`；
   - `svcd.events_unsubscribe {}`；
   - 宿主推送 `notifications/host_event {seq, topic, payload}` 与
     `notifications/host_event_reset {seq}`。
   订阅白名单由宿主维护；v1 插件只订阅不发布，不要求在 manifest 声明。插件停止
   或崩溃时订阅失效，重启后重新订阅。
4. 第一版只发布 `service.config_changed`，payload 为 `{service}`，不带配置正文、
   URL 或密钥。发布点收口到 daemon 的配置写入路径：HTTP/API/控制写入/配置表单
   在写入成功后按内容是否变化发布；`plugin editconfig` 在 daemon 运行且可路由时
   走宿主控制写入，daemon 不可达时才本地直写。直接手改磁盘文件不在 v1 保证范围。
5. 插件 SDK 把宿主通知放入每个 `Context` 的有界队列；协议 reader 只入队，不执行
   插件业务代码。插件通过 `Context::host_events()` 在自己的线程消费。
6. Agent 新版本要求包含事件总线的宿主（提升 `minSvcd`，不保留旧宿主 fallback）。
   启动订阅后立即刷新一次 `mcp.servers` 建立基线；收到 `service == "mcp"` 的配置
   事件或 reset 后约 200ms 防抖，后台重新读取 `mcp.servers`，就地更新
   `McpProvider` 的元数据与超时，不重建 core、不打断当前会话；当前在飞调用保持
   已捕获预算，下一次工具调用使用新预算。移除每次 MCP 调用前查询 `mcp.servers`
   的补丁，不保留周期 TTL；订阅失败退避重试。

## Consequences

- 配置写入后，订阅插件无需重启即可看到 `mcp.servers` 等权威来源的新值；Agent
  不再在每次 MCP 工具调用前打一次控制面查询。
- 事件可能合并、重复或触发 reset；订阅者必须把事件当失效提示，回源读取权威状态，
  不能依赖事件携带完整状态或逐条顺序。
- 每个插件新增一个有界的通知队列（64 条）；队列满时 daemon 记下 pending reset，
  在队列恢复后让插件全量刷新，不阻塞事件发布方。
- 旧宿主不提供 `svcd.events_subscribe`，由 Agent 的 `minSvcd` 在安装期拒绝。
- 文档：`docs/architecture.md` §13 的绝对表述收窄为“不统一现有调用/flow/UI 事件
  流；新增宿主域事件总线”；`GLOSSARY.md` 新增宿主事件、宿主事件总线、宿主事件
  订阅三个词条。

## 备选（未采纳）

- **把调用期 `EventKind`、flow journal、ConsoleHub 全部统一进总线**：各自需要
  持久化、快照合并或调用作用域语义，强行合并会破坏既有契约。
- **每个业务能力自带 broadcast 参数**：订阅是长期状态，不是一次调用的参数；
  通用桥能力才能让所有组件用同一种方式订阅。
- **插件也能任意发布宿主事件**：需要额外的防伪造、权限和广播风暴边界，v1 先只
  允许宿主发布。
- **文件监听保证手改配置也发事件**：跨平台监听与半写文件竞态复杂；经宿主工具
  的配置写入已覆盖正常路径，离线手改在下次启动重新订阅刷新。
- **订阅时补发历史/持久化游标**：订阅随进程结束失效，重启本来就必须回源刷新；
  有界环只用于发现落后并 reset。
