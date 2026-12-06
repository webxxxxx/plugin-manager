拆包已合入 main：`24e1f00`（feat `9a5ccdf`）。

## 已落地

- `plugins/store`：后端成为 **kind=core** 包（id `store`，0.2.0），无 `payload/web`，`build.json kind=core`；7 个能力、配置、`configCheck`（`payload/bin/store`）与缓存/通知身份都改成 `store`。
- `plugins/store-ui`：原商店页面原样搬入（`payload/web/` 未改），新增一个很薄的 Rust 代理（id `store-ui`，0.1.0，`minSvcd 0.1.91`）：7 个能力全部经 `Peer::call("store", …)` 转发，text/error 保持 core 的文案；core 缺失时页面收到「系统组件 store 未安装或未运行」。
- 元数据：两个包各自的 `.plugin.json`/build workflow；UI 的 14 个 DOM 测试移到 `store-ui/tests`；store 核心保留 `build-xwin.sh` 并改到新路径。
- 测试：store 核心 113 passed（Windows + WSL）；store-ui 7 passed（能力/manifest、core↔UI capability schema 一致、结果投影、页面安装契约）；14 个 UI DOM 测试全部通过；两个 `.spk` 都能用 `plugin-tools build --platform x86_64-pc-windows-msvc` 打出并通过 `plugin-tools check`（本地未签名，发布时由流水线签）。

## 还没做（留给 #646 / 收口）

- **旧 `plugin-store` 仍保留**：plugin-manager 的控制台/自更新还在用它；#646 切到 `store` core 后删掉旧包，本票再关。
- 发布 tag（`store-v0.2.0` / `store-ui-v0.1.0`）与 `docs/core.json`/`index.json` 由发布流水线生成；本地只验证了打包与 kind。
- `store/tests/build-xwin.sh` 在本机 MSYS 下会走 Windows 分支（`uname` 判定是既有行为，main 上的旧测试同样如此）；脚本本身按 Linux/Windows 两分支断言，CI 的 Linux runner 覆盖 Linux 分支。

## 依赖

- SDK outbound（plugins#52）已合入；`store-ui` 的代理直接用 `Peer`。
- 控制台 seam（plugin-manager#645）已合入；#646 把 `storeRpc` 换成 `storeCall`，并把 install job/selfinstall 指向 `store`。
