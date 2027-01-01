# 插件 → 共享能力：`svcd.call`（#618）

插件进程在自己的 stdio 协议通道上发一个 JSON-RPC 请求，宿主按名字调一项
已注册服务的能力（core 或其他插件均可），再把结果按同一个 `id` 写回同一条通道。默认拒绝：没有宿主发出的
服务令牌，任何 `svcd.call` 都回 `-32001 unauthorized`。

## 为什么是插件自己的 stdio

控制 socket（`svcd` / `svcd-admin`）在 ADR-0043 之后接受本机任意进程，认不出
调用者，拿它做授权没有意义。插件自己的管道不一样：**这条流属于哪个服务是连接
本身给的**，不需要调用方自报。桥因此落在那里，授权只是在已知身份上再加一张
票据。

## 谁能开、怎么开

宿主在 spawn 插件时发一张随机票据（32 字节随机数，base64），通过环境变量
`SVCD_PLUGIN_TOKEN` 交给插件进程和它的 hook。票据只活在这一次 spawn：

- 每次启动插件进程都换新票：重装 / reload 换新槽会换；槽内崩溃重启是新的
  一次 spawn，也换；上一条随即失效。
- 票据不落盘、不进 URL，旧票据随进程消失。
- 它不同于 `/plugin-ui/{id}/{token}/` 的页面 token：那张一小时过期、写在 URL
  里、数量有上限；服务票据不写进任何地址，也不参与页面票据的淘汰。
- adopt 的进程（ADR-0005，daemon 重启后接管）没有 stdio 管道，也就没有桥。

插件侧只做一件事：从环境变量读出票据，发请求时带上。没有清单声明，没有
allowlist 配置；能调什么由「你是谁」决定。

## 帧格式

请求（插件 → 宿主）：

```json
{"jsonrpc":"2.0","id":7,"method":"svcd.call",
 "params":{"token":"<SVCD_PLUGIN_TOKEN>","service":"db","capability":"query",
           "arguments":{"sql":"select 1"},"timeout_ms":30000}}
```

`timeout_ms` 可选，是这次调用的执行预算（毫秒）；缺省仍用宿主
`default_timeout`，超过目标契约 `max_timeout` 按上限夹取；`0`、负数、非整数
按 `-32602` 拒绝。旧调用不传时请求/结果形状完全不变（ADR-0070）。

成功（宿主 → 插件，同一个 `id`）：

```json
{"jsonrpc":"2.0","id":7,"result":{"rows":[]}}
```

`result` 是**能力值**，不是插件 wire 上的 MCP `tools/call` 信封。非 builtin 目标
（插件、slot、tool-only hook、复合应用）返回的信封由宿主在这里按
[ADR-0051](adr/0051-plugin-reply-projection.md) 的规则投影：`structuredContent` 优先，
单 text 解析 JSON、否则字符串，多块保留为 `{"content":[…]}`。`isError:true` 投影为
`-32000` 失败帧（`error.data.failure = implementation_error`）；builtin 目标直接回能力值。

失败：

```json
{"jsonrpc":"2.0","id":7,"error":{"code":-32001,"message":"unauthorized"}}
```

`error.data.failure` 是既有的失败类别（`timeout` / `busy` / `not_running` /
`implementation_error` 等），调用方按它决定重试，不解析 `message`。

| code | 含义 |
|---|---|
| `-32001` | 票据不对，或目标服务不存在 |
| `-32601` | 目标能力不存在 |
| `-32602` | 参数不是对象、缺少 `service` / `capability`、目录查询参数/游标非法，或插件调自己 |
| `-32603` | 本宿主没有桥，或结果过大且 blob 落盘失败 |
| `-32000` | 调用失败（`error.data.failure` 给类别），或队列已满（`failure=busy`） |

## 预算

- **执行预算**：单次调用用 `timeout_ms`（缺省宿主 `default_timeout`，按契约
  `max_timeout` 夹取）作为作业执行预算；只有执行预算到期或显式取消才终止工作，
  内核按实际终态判 `timeout` / `cancelled`，实现不得延长。
- **等待预算**：`svcd.call` 是同步调用，等待窗口与执行预算相同，到期返回原
  `Timeout` 形状并终止工作；需要等待窗口与执行预算分离时用 `svcd.job_*`。
- **并发**：不新开背压路径。调用走的是目标服务自己的有界队列，满了就是
  `busy`；桥自己的入站队列（64）满了回 `-32000 busy`，不阻塞插件的进程。
  调用作业的 `job_wait` 等待者表也有界（1024）；满了同样回 `-32000`，`error.data.failure=busy`。
- **结果大小**：先按能力值投影，序列化后超过调用帧上限（1 MiB 减信封余量）的值落进 blob
  存储，帧里换成 `{"$blob":"<id>","size":N}`。读取方式与参数里的 `$blob` 一致
  （`docs/plugin-blob.md`）。

## 审计

- 票据不对：daemon 日志一行，带插件 id；插件自己的服务日志也记一行。
- 目标不存在 / 调用失败：daemon 日志带插件 id 与 `service.capability`。
- 成功调用走既有的调用统计，不额外记流水。

## 宿主事件发布与订阅（ADR-0074 / ADR-0078）

任何已安装插件都可以经桥发布自己命名空间的失效提示，并订阅宿主配置事件或已知
插件命名空间的事件。三个方法都只对持有服务票据的插件进程开放：

```json
{"jsonrpc":"2.0","id":9,"method":"svcd.call",
 "params":{"token":"<SVCD_PLUGIN_TOKEN>","service":"svcd",
           "capability":"events_publish",
           "arguments":{"topic":"agent.approval.requested",
                        "payload":{"session_id":"s1"}}}}
```

返回 `{"seq":42}`；没有订阅者时照样成功，事件只进入宿主的有界事件环。

- `svcd.events_publish {topic, payload}`：主题必须形如
  `<publisher_plugin_id>.<event>`，发布者只能发布自己 id 前缀下的主题；
  `service.*`、`svcd.*` 为宿主保留。`payload` 序列化后不得超过 16 KiB。
- `svcd.events_subscribe {topics:[...]}`：允许 `service.config_changed`、`service.state_changed`、
  `service.flow_run_changed`、`service.flow_run_progress` 与 `<plugin_id>.<event>`；命名空间首段必须是已安装的插件 id，
  不支持通配符；返回当前 `seq`，再次调用替换 topic 集合。
  `service.flow_run_changed` 只由宿主发布，payload 为
  `{run_id, flow, status, pause_reason?, reason?}`，在 flow run 进入终态
  （`succeeded`/`failed`/`cancelled`）或 `paused(interrupted)` 时发出；订阅方
  必须按 `run_id` 回查 `flow_run` 的权威状态与 input，不能把该事件当事实源。
   `service.flow_run_progress` 只由宿主发布，payload 为
  `{run_id, flow, status, pause_reason?, pause_node?, wait_id?}`，在 run 状态的
  步骤可见投影（status/pause/node 状态集合）变化时发出；不包含 input、节点输出或
  错误 detail，订阅方必须按 `run_id` 回查 `flow_run`；不保证每次节点变化都有事件
  （相同投影去重），但每个变化都会有一条实时失效提示。
  `service.state_changed` 只由宿主发布，在插件 enable/disable 成功后发出，payload 为
  `{service, enabled}`；只作失效提示，订阅方应回读 `svcd.services` / 能力目录获取权威状态。
- `svcd.events_unsubscribe {}`：移除本插件进程的订阅。插件停止或重启后旧订阅
  自动失效，新进程必须重新订阅。
- 宿主向订阅插件推送 `notifications/host_event {seq, topic, payload}`；订阅者
  落后于事件环或通知队列满时推送 `notifications/host_event_reset {seq}`。

事件是通知/失效提示，不是事实源：live-only、不持久化、不要求 ack、无离线重放；
同一订阅在一个轮询周期内同一 topic 只投递最新事件。消费方在收到事件或 reset 后
必须回源查询权威状态；payload 可能被任意本机插件订阅，不得放入密钥。

## 限制

- **目标可以是 core 或插件服务**：不写死特定服务/能力，也没有 allowlist；
  插件调自己仍回 `-32602`（会等在自己进程上）。目标收到的调用者仍是
  `Caller::Plugin(plugin)`。
- core 服务不能当调用方：它是运维写的代码，没有票据，发 `svcd.call` 回
  `-32601`。
- 桥只转发能力调用与宿主能力目录中的非生命周期 `svcd.*` 管理工具；不转发
  `tools/call`、`svc.*` 或生命周期管理方法。宿主内置 `svcd` 对桥开放
  `job_start` / `job_wait` / `job_get` / `job_cancel` / `job_list` 五个调用作业
  能力（ADR-0070）、只读的 `capability_catalog` 宿主能力目录查询（ADR-0071），
  以及 `agent.*`、`mcp.*`、`*.start`、`svcd` 生命周期操作之外的管理工具；
  生命周期操作与未知 `svcd.*` 仍回 `-32601`。宿主能力目录查询与非生命周期
  `svcd.*` 管理工具只对 `agent` 插件开放，其它插件调用回 `-32601`（`job_*` 仍对所有
  插件开放）。管理调用走与控制通道相同的分发，调用方 owner 仍是
  `JobOwner::Plugin(plugin)`；经桥提交的作业 owner 也是插件，插件只能看和操作自己的作业。
   **保留服务 `flow`**：`service:"flow"` 不查目标服务或能力契约，直接进入 durable
   activity 控制面——`worker.register/claim/heartbeat/finish`（完整方法名
   `flow.worker.*`）与 `requests.list/get/answer`（`flow.requests.*`）。provider 必须等于
   调用插件 id（`register`）；Worker 插件只能查询/回答自己 provider 的 WorkUnit，
   `recovery` 组只能由 operator 经控制通道裁决。session 只在启动代次内有效，daemon 重启
   全部失效；claim 只能领取 `binding.version` 与当前注册 provider 契约版本匹配的
   Attempt（不匹配保留排队，不切换 provider），finish 只接受匹配的 session/lease/fence，
   相同 fence/payload 幂等。`flow` 不注册到服务表、管理工具或 flow target 目录，也不是
   插件页面/HTTP 可调用的服务。未编译 `flow` feature 的 lean 构建没有这个保留服务，
   `service:"flow"` 与未知服务一样以 `-32001` 拒绝。
  插件页面经 `/plugin-ui/{id}/{token}/rpc` 的显式 `jobs.*` 方法提交的作业 owner 是
  页面作用域 `JobOwner::Ui(scope)`（ADR-0072），与插件进程作业互不可见；页面桥不改变
  `tools/call` 契约。
  `job_start` 可选 `purpose`（非空字符串）标记内部作业；内部作业不出现在插件/flow 的
  `job_list` 里，operator 可见，owner 仍可按 id `job_get` / `job_wait` / `job_cancel`。
  内部作业不写 `run/jobs` 作业文件，结果保留到第一次 `job_wait` 取走或终态后 30 秒；
  超过控制帧上限的结果仍按统一规则走临时 blob。普通持久化作业的
  结果只在 `job_get` / `job_wait` 时按需从磁盘读取，`job_list` 只返回元数据摘要；
  结果文件不可读时 `job_get` / `job_wait` 返回 `-32000`。
- 消费方示例：`store-ui`（kind=plugin）把页面的 `search` / `detail` /
  `changelog` / `refresh` / `download` / `download_status` / `download_cancel`
  逐个转给 `store` core；控制台不走桥，走宿主的 `POST /api/v1/call`。
- 插件发其它带 `id` 的请求仍是协议违规，槽会杀掉进程——这条老规则没变。

## 宿主能力目录查询（ADR-0071）

Agent 的 `HostProvider` 经桥调用 `svcd.capability_catalog` 读取宿主能力目录，
不必再经 mcp core 的 `local` MCP server；该查询只对 `agent` 插件开放。
请求参数只有可选的 `cursor` / `limit`：

```json
{"jsonrpc":"2.0","id":8,"method":"svcd.call",
 "params":{"token":"<SVCD_PLUGIN_TOKEN>","service":"svcd",
           "capability":"capability_catalog",
           "arguments":{"limit":100}}}
```

结果与宿主 `registry.tools` 共用同一份目录快照、分页和版本号；每个工具条目在
`name` / `description` / `inputSchema` / `annotations` 等原有字段之外，带来源
服务 id `plugin` 与显示名 `pluginName`：

```json
{"jsonrpc":"2.0","id":8,"result":{
  "version":42,
  "tools":[{"name":"svc.version","plugin":"svc","pluginName":"svc","annotations":{"readOnlyHint":true}}],
  "next":"<cursor>"}}
```

目录按 Agent 现有口径排除 `agent.*`、`mcp.*`、`*.start` 和 `svcd` 生命周期
操作；文件/Web 能力是否被原生工具替代由 Agent 按自身配置判断。插件或能力
注册变化会使版本推进；旧游标和新版本对不上时回 `-32602`，调用方应从第一页
重新读取。该查询是插件内部接口，不进入 `tools/list`、MCP 工具投影、流程目标
目录或模型工具搜索；外部 MCP 客户端看到的宿主工具面不变。

## 宿主工具调用（ADR-0071）

Agent 的 `HostProvider` 直接经同一个 `svcd.call` 调用宿主工具：插件/core 能力
继续按 `service` / `capability` 路由；`svcd.*` 管理工具使用短名作为
`capability`（例如 `{"service":"svcd","capability":"services"}`），只有 `agent`
插件可用。桥先确认它在宿主能力目录的允许范围内，再走与控制通道相同的管理分发，
响应仍按请求的原 `id` 回写。生命周期操作不属于宿主工具目录，走桥仍回 `-32601`。

## 修订（2026-12-18，插件互调）

维护者决定撤掉「用户插件互不调用」限制：`svcd.call` 的目标可为任意已注册服务
（core 或 plugin），不再写死特定服务/能力，也不加 allowlist 配置。spawn 票据、
自调用拒绝、调用超时/队列/帧大小限制保持不变；目标仍能通过
`Caller::Plugin(plugin)` 辨认调用者。原 Decision 与 2026-12-05 修订里
「目标只能是 core 域」以本节为准。代价是插件间不再有信任隔离，第三方插件可以
调用其他插件的能力（包括有副作用的能力），部署方需自行审阅插件来源。
