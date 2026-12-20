# HTTP bind 与插件 UI token

> CLI 名称后来由 [ADR-0018](0018-svc-lan-command-name.md) 恢复为 `svc lan`；本文的 `svc auth` 均指当前的 `svc lan`，`svc auth` 保留为兼容别名。

## Decision

- **`bind` 取代 `http_port` + `lan_default`**：`svcd.conf` 只写一个 `bind = <ip>:<port>`，默认 `127.0.0.1:8787`。不再保留 `lan.json`、`http_port`、`lan_default` 旧键，也不做迁移；旧配置会被当作未知键拒绝。
- **认证由 bind 推导**：loopback 不要求密码；非 loopback 必须有 `auth_passwd`。缺失密码时 daemon 降级到 `127.0.0.1:<port>` 并在日志说明，保证 `svc auth passwd` 仍可通过本地控制通道执行；设置密码后重启即可绑定 LAN。
- **删除 `svc auth enable/disable`**：没有运行时 rebind，也没有 `auth.enable` / `auth.disable` RPC。保留 `svc auth passwd` 和 `svc auth status`；`status` 显示 requested/effective bind、`authRequired`、`passwordSet`。
- **按插件签发 UI token**：`POST /api/v1/plugins/{id}/ui-token`（管理鉴权）签发一小时、绑定该 plugin id 的随机 token，返回 `/plugin-ui/{id}/{token}/`。插件页面、静态资源、`/rpc`、SSE、WS 都必须带这个路径 token；服务端校验 token 的 plugin id 与 URL 一致。
- **token 不写 cookie**：放在 URL path/`<base>` 中，相对 `fetch('rpc')`、`EventSource('events')` 和 `WebSocket` 自然继承 token；不设置 cookie，避免浏览器按 URL 自动把 B 的 cookie 带给 A。插件页面响应带 `Referrer-Policy: no-referrer`。
- **控制台“打开”先取 token**：内嵌控制台的打开动作调用 `ui-token`，再用返回的绝对/相对路径打开新窗口；不再直接打开 `/plugin-ui/{id}/`。

## Consequences

- `http_port`/`lan_default`/`lan.json` 的旧部署必须改配置；这是有意的 breaking change，不做静默迁移。
- 非 loopback 无密码时服务实际仍只监听 loopback；`auth status` 会同时显示 requested 和 effective bind。
- 插件 UI URL 带一次性会话 token；token 泄露（例如用户分享 URL）能访问该插件 UI 直到过期。token 1 小时过期，daemon 重启后全部失效。
- token 只解决“URL id 被信任”和“无 token 的跨插件调用”；它仍是同源浏览器模型，恶意同源 JS 的隔离需要独立 origin 或 sandbox iframe。

## 修订（2026-12-02, #463）

- **`/mcp` 也遵守「认证由 bind 推导」**：原文讲的是 HTTP 面整体，但 `/mcp` 的实现一直自己无条件要 Bearer（`server/mcp/transport.rs` 的 `authorize`），回环监听上也回 401。本次把 `/mcp` 接到同一个 S9 准入：`Lan::require_auth` 为假（回环监听）时不要求任何凭证，为真时保持 Bearer 校验。现在 `/api/v1` 与 `/mcp` 对「谁算本机」只有一个答案。
- **代价照旧是 loopback 信任的代价**：回环监听下，本机任意进程都能调 `/mcp` 的 23 条管理工具（system 安装即 daemon 的 SYSTEM 权限）。这不是新增面——`/api/v1` 早已如此；本次只是让 `/mcp` 与它一致，并把这个结论写下来。

## 修订（2026-12-20）

- **是否认证改由「绑定 + 对端地址」共同决定**：以上「认证由 bind 推导」在开启局域网访问（`bind = 0.0.0.0`）后把本机回环连接也推到了登录墙后，桌面壳从 `127.0.0.1` 调 `/api/v1` 取插件 UI token 会得到 401，从桌面启动插件看起来毫无反应，而本机本应免登录。
- 现在 `Lan::requires_auth_for(peer)` 只在「`require_auth` 为真且对端不是回环地址」时要求认证；回环对端（含 IPv6 回环与 IPv4-mapped 回环）一律 `AuthKind::None`。局域网对端仍按原规则要会话 cookie 或 Bearer。`Admission::admit(peer, headers)` 是唯一判断点，服务器把连接的对端 `IpAddr` 一路带到 pre-body 路由、MCP 与回退面。
- 桌面壳无需改认证流程：它本来就连回环；这次修的是服务端把回环也算成了远端。
- 代价：system 安装下，本机任何进程仍可免登录访问回环 HTTP（与 ADR-0043 的本地权限一致）；局域网暴露面仍由 `auth_passwd` 保护。
