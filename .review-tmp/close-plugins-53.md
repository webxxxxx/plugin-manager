拆分与退役都已完成：

- 拆包：`24e1f00`（feat `9a5ccdf`）——`plugins/store`（kind=core）+ `plugins/store-ui`（kind=plugin，原页面 + `svcd.call` 代理）。
- 退役：`df2e99b`——删除 `plugins/plugin-store`，并从 `docs/index.json` / `docs/plugins.md` 去掉旧行；release 文档的命令改到 `store` / `store-ui`。
- 远端 main 已确认 `df2e99b`。

验证：store 核心 113 tests（Windows + WSL）、store-ui 7 tests（含 capability/manifest 与 core↔UI schema 一致）、14 个 UI DOM 测试、两个 `.spk` 用 `plugin-tools build --platform x86_64-pc-windows-msvc` 打出并通过 `plugin-tools check`。

发布 tag（`store-v0.2.0` / `store-ui-v0.1.0`）与 `docs/core.json` / `index.json` 的完整重生成留给 release 流水线；本次没有触发 GitHub Actions。宿主 #646 已切到 core，发版顺序是 plugins 先出包、plugin-manager 再带 `store` core。
