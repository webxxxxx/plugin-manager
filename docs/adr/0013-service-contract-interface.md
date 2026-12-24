# S1 服务契约：一个值 + 两个入口

> 槽承载的 `exec` 服务是「实现由 `ImplRef` 指定」的例外；见 [ADR-0015](0015-exec-services-default-to-slot.md)。

## Decision

- **契约是一个可序列化的值** `Contract`：id、能力面、义务（健康/生命周期/一次性/限额）、它可能给出的失败类别。**不含进程、pid、端口、重启次数。**
- **运行实现只有两个入口**：`call(target, Invocation, events: Option<EventSink>, done: ReplySink) -> Result<(), Rejection>` 与 `lifecycle(target, Ensure | Quiesce | Probe) -> Result<Settled, Failure>`。`call` 只同步表达「没被尝试」的拒绝；成功/失败通过一次性完成回调 `done` 交付，因此实现可以是异步的。健康不是第三个入口，也不是保留能力——它走 `Probe`，因为提问者、权限与时间尺度都和普通调用不同。事件（进度通知或数据块）是调用期间的旁路投递，不替代 `done`；没有消费者时 `events` 为 `None`，管理面仍用原控制通道的 progress 投影（#523）。
- **实现由 `ImplRef{tag, binding}` 指定**，装配点注册 `tag → adapter`。新增运行载体只加一个 adapter 与一个 tag，不改内核。
- **能力面显式声明、可枚举、稳定**：`Capability{name, desc, input_schema, effect: Pure|Read|Write, idempotent, stream}`。三处投影（MCP `tools/list`、插件 UI `/rpc`、CLI `svc call`）只读它，不各自维护表。
- **先验可重试是一等事实**：`effect` 与 `idempotent` 在能力上标注；`Invocation` 可带 `idempotency` 键与 `trace`。事后补不上，因为每个能力都要重标一遍。
- **失败是 `{class, retry: Now | Never | After(t), detail}`**；`detail` 只给人看，上层不得解析。类别必须落在契约声明的 `failures` 子集内，**越界归一为 `ImplementationError`**。
- **不在能力面里的能力：内核就地拒绝**，不产生调用、不产生失败类别。
- **同一 `(调用方, 能力)` 有序，跨能力无序**；取消尽力而为，迟到结果按 `idempotent` 丢弃或上报；`Cancelled` **只用于调用方主动取消**。
- **死亡与超时按判定时刻的客观状态归类**：进程已死 → `NotRunning`；进程仍活且到点 → `Timeout`。超时由**内核**计时，默认与上限来自配置（`default_timeout` / `max_timeout`），全局常量 `CALL_TIMEOUT_MS` 退役。实现异步化后，截止时刻的检查由载体/事件循环负责，结果仍通过 `done` 交付。
- **就绪前做一次 `Probe`**：超时或实现不认这个 id，记为「未就绪」，继续等到 `start_deadline` 再判启动失败；契约只暴露**服务级**健康，不暴露逐能力状态。
- **内联上限 1 MiB**，大内容只传 `$blob` 引用；三种线格式（NDJSON 行帧 / 4 字节长度帧 / raw 8 字节帧）**不进契约**。raw 是 UI↔插件直通，不属于本契约。
- **每个 adapter 必须通过它所在入口的一致性断言**：8 类失败、1 MiB 边界、取消顺序、能力面稳定属于调用面；健康三态与 `Ensure` / `Quiesce` 属于生命周期入口——自己拥有它的 adapter 直接断言，把生命周期委托出去的 adapter（槽，见 [ADR-0015](0015-exec-services-default-to-slot.md)）必须明确拒绝而不是假装做到。

## Consequences

- 今天的 `Slot::request_capability`（六个参数、绑在进程载体上、`CallError` 只有四个变体）退役；失败从「一句英文」变成可判定的类别。
- 调用入口不再需要阻塞 worker：`Instance::call` 递交后立即返回，slot 事件循环在完成/超时时调用 `done`；慢插件只占 pending 表，不占线程。
- 超时/死亡竞态消失：类别只取决于判定时刻的状态，不取决于事件处理顺序。
- 第三方脚本仍可能「声明了没实现」：`Probe` + `failures` 子集 + 越界归一挡住大部分，能力级不一致只能靠首次调用暴露——这是弱契约的已知代价，不假装能消除。
- **插件作者零负担**：manifest 与现有 `tools/call` 循环不变；变重的是我们自己的四个 adapter。
- **事件不改变结果语义**：`done` 仍只交付一次值或失败；事件按 `(step, attempt)` 进 run 记录，有界、可截断，永不把调用判失败（#523）。
- 契约必须最保守：任何「某个实现专属」的字段都不得进入，否则其余实现永远补不齐。
- 能力面的增加与改名是**破坏性变更**：三处投影与编排的映射都依赖它。
- 健康语义从「进程在不在」升级为四态（活着 / 就绪 / 降级 / 死亡），监督的重启判定要按新语义重写，而不是继续读退出码。

## 修订（2026-12-04，#523）

`call` 入口增加 `events: Option<EventSink>`：事件是调用期间的旁路投递（进度通知或数据块），
不替代 `done`；没有消费者时传 `None`，管理面仍走原控制通道的 progress 投影。能力面增加
`stream: bool`（默认 false）声明这个能力会在调用期间投递事件；v1 只有内置流能力会置真，
事件 schema 留给后续。

（#524 补充：事件通道本身永不判失败——记录有损、可截断；**step 的 `stream` 策略**
是另一回事，collect 超限或 fold 表达式出错会让该 step 以 `ImplementationError` /
`Never` 失败。事件仍不改变调用的完成语义。）

## 修订（2026-12-04，#521）

`url.sse` / `url.ws` 是 `stream: true` 的首批真实生产者。能力在调用期间通过
`events` 投递 `EventKind::Data`（SSE 每个事件、WS 每个文本消息），`done` 仍只给一个
有界摘要（事件数/字节数、结束原因；SSE 另带 `last_event_id`，WS 另带 `close_code`）。
SSE 的重连是显式的 `reconnect` 次数并用 `Last-Event-ID` 续接；WS 是一次调用内的有界会话
（连接、发送 `send` 列表、接收文本帧），不是拆成 `ws_send` / `ws_recv` 的一元半能力；
跨调用的会话句柄不在 v1 边界内。data 事件的形状：SSE 是 `{event, id, data}`，WS 文本是
`{text}`；重连进度是 `{reconnect, last_event_id}`。二进制帧不伪装成 JSON 事件：
`url.ws` 收到二进制帧直接以调用失败报告（v1 没有 blob 出口，`$blob` 仍是一元值路径）；
两者都不做重定向，也不改变「事件永不把调用判失败」的边界。

## 修订（2026-12-25，#1166）

[ADR-0070](0070-call-jobs-and-wait-budget.md) 把一次能力调用统一为宿主内核的调用作业：
同步调用是「提交并等待」，等待预算与执行预算分开；通过 job API 提交的调用在等待窗口
到期后返回 `running + job id` 而不是 `Timeout`，工作继续到执行预算到期或显式取消。
因此本 ADR 中「跨调用的会话句柄不在 v1 边界内」与「到点判 Timeout」的旧边界以
ADR-0070 为准；`done` 仍一次性交付结果、事件仍不替代 `done`、取消仍尽力而为。
