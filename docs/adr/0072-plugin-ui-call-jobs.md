# 插件页面的显式调用作业入口

## Status

Accepted（2026-12-25）。

## Context

插件页面（`/plugin-ui/{id}/{token}/rpc`）目前只桥 `tools/call`：页面发起的调用按
`default_timeout`（默认 30 秒）同步等待，到期返回 `Timeout` 并终止工作。WebXUI
工作台的「发布应用」（`webxui.publish_app`）需要构建、签名和写 catalog，必然超过
这个预算；它内部对 `store`/`template` 的调用也各自有更长的预算。浏览器页面拿不到
控制 socket，也没有 `svcd.call` 的插件服务令牌，现有 `svcd.job_*`（ADR-0070）的
入口（控制通道、MCP 管理面、`svcd.call` 桥）都不可用。

直接给 `/rpc` 的 `tools/call` 加默认等待窗口或自动转 job 不安全：该入口被所有插件
共用，响应形状一变成 `running + job_id`，旧页面（当前 11 个插件的 vendored
`plugin-ui.mjs`）会把长调用误读成空成功或解析失败。即使做成 opt-in 参数，也会让
`tools/call` 同时存在同步与异步两种响应契约。

## Decision

1. `/plugin-ui/{id}/{token}/rpc` 新增显式 JSON-RPC 方法 `jobs.start`、`jobs.wait`、
   `jobs.get`、`jobs.cancel`（与 `tools/call` 并列，沿用同一页面 token 与同源校验）。
   `tools/call` 的请求、响应形状与超时语义保持不变；WS 插件流共用同一桥，方法集一致。
2. 页面请求的 `params` 由桥原样转成控制通道的 `plugin_ui.job_*` 命令；`scope`
   只取页面 token 路径绑定的作用域（普通插件 id 或复合应用 `<app>:<dep>`），
   客户端自带的一律被覆盖。控制通道的用户端点可以调用这四个方法。
3. 调用作业新增 owner 变体 `JobOwner::Ui(scope)`（持久化 key `ui:<scope>`）：
   - 页面只能 `get/wait/cancel` 同一 `ui:<scope>` 的作业；operator 照旧可见全部；
     与 `plugin:<id>`、`flow:<run>` 互不可见。
   - `start` 的服务范围由 `scope` 决定：普通插件页面只能调自身服务；复合应用页面
     只能调应用服务下 `<dep>.` 前缀的聚合能力。插件进程经 `svcd.call` 的自调用拒绝
     规则（`plugin:<id>` 不能给自己起 job）不变。
   - 页面作业是独立的 `Ui` 作用域，不是插件进程自调用；其 `Invocation.caller`
     与页面同步 `tools/call` 一致为空（外部调用）。
4. 作业语义复用 ADR-0070 的调用作业内核：`jobs.start` 接受
   `service`/`capability`/`arguments` 与可选 `timeout_ms`（缺省 `default_timeout`，
   按契约 `max_timeout` 夹取，零/负/非整数拒绝），返回 `JobView`（含 `id`、`state`）；
   作业按 job API 规则落盘并存活到执行预算到期或取消，不随 HTTP 请求结束终止。
   `jobs.wait` 单次最多等 30 秒，窗口到期返回 `running` 且不终止作业；`jobs.get`
   立即返回；`jobs.cancel` 请求取消。成功结果是能力值（大结果走 `$blob`），失败保留
   `{ class, retry, detail }`。页面不能设置 `purpose`（内部作业标记）。
5. `max_timeout` 的默认值从 300000 调到 600000 毫秒（配置上限不变，仍为
   600000；`default_timeout` 仍默认 30000）。发布页显式传 `timeout_ms = 600000`，
   多平台总耗时超过 600 秒时按执行预算如实失败。

## Consequences

- 所有现有插件页面的 `tools/call` 调用保持原样，无需升级；发布页改用 `jobs.*`
  并配合宿主升级。页面刷新/关闭不会取消作业；daemon 重启仍按 ADR-0070 把运行中
  作业标为 `interrupted`，不自动续跑。
- 新增页面的 job 可见性测试、作用域拒绝测试与 `tools/call` 兼容测试；宿主
  `JobOwner` 的稳定 key 新增 `ui:<scope>`，容量/TTL 计数按 owner 正常生效。
- 运行中的 svcd 需升级到包含 `jobs.*` 桥和 `ui` owner 的构建才能被页面使用。

## 备选（未采纳）

- **`tools/call` 默认超过等待窗口自动转 job**：所有插件页面的长调用响应形状都会
  变化，旧客户端无法识别，破坏面太大。
- **复用 `tools/call` 的 `timeout_ms` 作为后台开关**：`timeout_ms` 在宿主其它入口
  是执行预算，重载成「后台模式」语义混乱；同步等待到期仍会终止工作。
- **新增 `/api/v1/jobs` 操作面**：能用但 owner 是 operator，插件页面会越过页面
  作用域看见/操作其它作业；本票让页面走自己的 token 与 scope。
- **放开 `svcd.call` 的插件自调用**：会让插件进程内的调用排在自己槽后面，保留
  原拒绝规则；页面作业走独立的 `Ui` 作用域。
