## 目的

#618 让宿主能接住插件发来的 `svcd.call`（`SVCD_PLUGIN_TOKEN` + 同一条 stdio 通道），但 `sdk/rust` 只有接收端：插件代码没有发起入口。store 拆成 core + UI 插件（B 方案，见 plugin-manager 的跟踪票）后，`store-ui` 的后端需要把 `search` / `detail` / `changelog` / `download` 转给 `store` core，所以先把发起端补上。

## 设计

- `Context::peer() -> Peer`，可在 `serve(...)` 之前取出并克隆进 `Plugin` 的实现；`Peer` 不依赖 `serve` 的读循环也能构造（没有票据时 `call` 直接 `Unavailable`）。
- `Peer::call(service, capability, arguments) -> Result<Value, CallError>`：
  - 从 `SVCD_PLUGIN_TOKEN` 读票；发 `{"jsonrpc":"2.0","id":N,"method":"svcd.call","params":{token,service,capability,arguments}}`；
  - 在写档上等同一 `id` 的响应，带默认超时（60s，可用 `call_with_timeout` 覆盖）；
  - worker 线程可并发调用；pending 表按 id 索引；写走既有全局 Sink，不新开写线程。
- `serve` 与 `multiplex::serve` 的读循环：没有 `method` 的响应帧交给 `Peer` 的 pending 表；未知 id 忽略并记一行日志。请求帧仍走 `runtime::dispatch`。
- `CallError` 至少区分：`Unavailable`（没有票/没有桥）、`Unauthorized`（-32001）、`NotCapability`（-32601）、`Invalid`（-32602）、`Failed { failure, code, message }`（-32000，`error.data.failure` 原样带出）、`Timeout`、`Closed`。调用方按 `failure` 决定重试，不解析 message。
- 不允许 core 调用方发 `svcd.call`（core 没有票）；文档写清这条限制。
- 不新增第三方依赖（std + serde 已有）。

## 验收

- [ ] 集成测试用一个假宿主：读到 `svcd.call` 请求后回同 id 的 result，插件侧 `Peer::call` 拿到值；覆盖 -32001 / -32601 / -32603 / 超时 / 并发两个调用。
- [ ] 读循环收到响应帧不会回 `-32700` 或打断正在处理的 tools/call。
- [ ] 现有插件不取 `Peer` 也能编译（API 增量，不改 `Plugin` trait 的必需方法）。
- [ ] `cargo test`（sdk/rust）在 Windows 与 WSL 真跑；文档 `sdk/rust/src/lib.rs` + `README.md` / `skills/svcd-plugin/SKILL.md` 补「插件调 core」一节。
- [ ] 不新增依赖；不把 stdout 挪作他用。

## 关联

- 宿主侧桥：#618（`docs/plugin-bridge.md`）。
- 消费方：本仓库的 `store-ui` 代理（同批拆包票）、plugin-manager 的 `POST /api/v1/call`。
