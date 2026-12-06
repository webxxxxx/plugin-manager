全部代码已落地：

| 仓库 | 票 | 结果 |
|---|---|---|
| webxxxxx/plugins | #52 | SDK outbound `svcd.call`，`bbfd498` / merge `8dfde37` |
| webxxxxx/plugins | #53 | `store` core + `store-ui` 代理，`9a5ccdf` / merge `24e1f00`；旧 `plugin-store` 退役 `df2e99b` |
| plugin-manager | #645 | `POST /api/v1/call`，`6e39363e` / merge `b13c05dc` |
| plugin-manager | #646 | 控制台/宿主切到 `store` core，`b73aaa35` / merge `e5c4e58a` |

两仓库 main 的验证：SDK 41 tests、store 113、store-ui 7 + 14 DOM、plugin-manager 的 `check-console` 150/150、call/installs/upgrade HTTP 测试（Windows + WSL）、quick/guardrail/dep-lint 全绿。

剩下的只是发布动作（未触发 GitHub Actions）：plugins 先打 `store-v0.2.0` / `store-ui-v0.1.0` 生成 `docs/core.json`，plugin-manager 再发版让 `core/` 带出 `store`。之后可关本跟踪票。
