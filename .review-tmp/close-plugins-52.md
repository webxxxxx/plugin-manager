已合入 main：`a89cf8a`（feat `bbfd498`，另合并了远端的 docs 提交）。远端 main 已确认。

## 交付

- `Context::peer() -> Peer`，`Peer::call(service, capability, args)` / `call_with_timeout(...)`：在插件自己的 stdio 通道上发 `svcd.call`，按 id 等宿主回复；票据来自 `SVCD_PLUGIN_TOKEN`，无票据即 `Unavailable`。
- `serve` / `multiplex::serve` 的读循环把无 `method` 的响应帧交给 pending 表；退出时 `close()` 唤醒所有等待者。
- `CallError`：`Unavailable` / `Unauthorized`（-32001）/ `NotCapability`（-32601）/ `Invalid`（-32602）/ `Failed { code, failure }` / `Timeout` / `Closed`。
- 新增协议 1 的 `serve_on(reader, writer, ctx, plugin)`，测试与嵌入不占进程 stdio。
- 文档：README 的 Rust SDK 表 +「插件调 core」一节；`skills/svcd-plugin/SKILL.md` 速查表。

## 测试

`cargo test`（sdk/rust）：28 lib + 8 multiplex + 4 outbound + 1 doc = 41 全绿。outbound 覆盖往返、-32001 / -32601 / -32603、超时、乱序并发；`cargo check --all-targets` 通过。

一个环境注意点：在本机 `.worktrees/52` 里直接跑 `cargo test` 时，测试进程在 `%TEMP%` 建目录会被拒绝（OS error 5）；用 `CARGO_TARGET_DIR=D:/wt-plugins-52` 把测试二进制放到工作区外就正常，main 上也同样通过。这是宿主环境限制，不是代码问题。

## 下一步

#53（store core + store-ui 代理）的 `store-ui` 后端直接用 `Peer` 实现 7 个能力的转发。
