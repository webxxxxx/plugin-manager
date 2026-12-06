已合入 main：`b13c05dc`（feat `6e39363e`），远端 main 已确认。

## 交付

- `POST /api/v1/call`：body `{name, arguments}`，经控制通道 `registry.call` 调一项能力；路由在 `src/face/api/call.rs`，`api_json_routes!` 宏表注册。
- 投影与 `/mcp` 共用 `tools_call_result`：能力值 200、工具错误 502 `capability_failed`、非信封值原样返回。
- 错误按 JSON-RPC code 分派：未知服务 -32601 → 404 `not_found`；未知能力/参数 -32602 → 400 `invalid`；其它 → 502 `call_failed`。
- 控制读走新增的 `support::rpc_response`，把请求的 `CallBudget`（deadline + 断开取消）传下去；`rpc_result` 也改用同一底层。
- 文档：ADR-0037 修订 + §6 表行；architecture 的 ADR 落点；GLOSSARY 控制台条目；core-selection-spec 路由；`tools/arch-map.json` 映射。

## 评审处置

- **去掉固定 30s 与 `|| false`**：改用 `CallBudget`，与其它 `/api/v1` 路由同一条超时/取消 seam（review 硬问题）。
- **去掉 message 分支**：未知工具在 `registry.call` 是 -32602，按 code 归 400；原票面写的「未知能力 404」改为 400，并在票面「评审修订」记录原因（V6：不按 message 猜类别）。
- `dep-lint` 从 2 条违规回到 0（V6 + arch-map 缺失）。
- 文档补齐了 §6 表行与 GLOSSARY/core-selection 路由。

## 验证

- Windows：`cargo test --test http call::` 3 passed；`cargo test --bin svcd face::api::call` 3 passed。
- WSL Debian：`node tools/check.mjs linux call::` 10 + 3 passed。
- `check.mjs quick`、`guardrail`、`dep-lint`、`check-console`（148 checks）全绿。

## 已知测试缺口

- 502 的路由级用例目前由投影单测覆盖（`a_tool_error_is_a_capability_failure`），没有装假插件走 HTTP；CSRF/401 由 `/api/v1` 的共享闸门与既有 auth 测试覆盖，本票没再写一份。集成票 #646 接假 store core 时会补 `store.search` 的往返。

下一步是 #646：控制台与宿主切到 `store` core、`store-ui` 页面，以及 ADR-0050 的商店拆包修订。
