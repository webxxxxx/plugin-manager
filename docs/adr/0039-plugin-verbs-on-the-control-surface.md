# plugin 管理动词：进控制面，不进工件工具

## Status

Accepted（2026-12-01）。落地 #425，是 [ADR-0038](0038-management-tools-are-the-control-surface.md) 的扩展。

## Context

- #420 把 `svc` 的管理能力投影成 `svcd.*` 工具。`plugin` 命名空间还有一组只属于插件的动词：`verify` / `where` / `editconfig` / `export` / `import` / `bundle`，今天只有 CLI 与（部分）HTTP 面能到。
- `plugin` CLI 是离线客户端：`where` 、`editconfig`、`export`、`verify` 都在进程内直接调 manage / platform 函数，只有 `install` / `uninstall` 走控制通道。
- MCP 的两个宿主不同：stdio 桥是独立进程；HTTP `/mcp` 跑在 daemon 的 server-loop 线程上。后者调用 `channel::request` 是可以的（已经这么调 `registry.call`），但**在 daemon 事件循环里**再发一次控制请求就会自锁。

## Decision

- **5 条新控制方法**，各自复用既有实现，不另写流程：
  - `plugin.where` → `platform::locations::{root_of,available}` + `manage::current_version`
  - `plugin.config` → `manage::active_config`
  - `plugin.config.write` → `config_lock` + `lock_config` + `replace_config`（`reset` 用 `config_template`），语义与 HTTP `PUT /api/v1/config/{id}` 相同
  - `plugin.export` → `export_config` / `export_spkb` + 共享的 `write_private`（0600）
  - `plugin.verify` → `inspect_bytes_with` + `verify_host` + `verify_json`
- **`verify` 的报文下沉**到 `manage/check/report.rs`：`plugin verify --json` 与 `svcd.verify` 是同一份投影，CLI 的 renderer 只保留人读输出。
- **工具**：`svcd.where` / `svcd.config` / `svcd.config_write` / `svcd.export` / `svcd.verify`，进同一张 `ADMIN_TOOLS` 表。
- **分档**：`where` 与 `config`（读）在 User 档；`config_write`、`export`、`verify` 在 Admin 档。daemon 以服务身份读文件，不能让只读档借 `verify` 当任意文件的探测口。
- **不暴露 `plugin.import`**：`manage::ops::transfer::import` 是客户端组合——它自己会发 `plugin.install` 控制请求。放进 daemon 事件循环会自锁；放进 MCP 面又要区分两种宿主。它的两个原语（`svcd.install` + `svcd.config_write`）都已经在表里，agent 可以组合，不需要这条糖。
- **不暴露 `plugin.bundle`**：要私钥、读源码树，是作者工具而不是运行时管理动作（与 `plugin.install_staged` 同类）。

## Considered options

- **在 MCP 面里直接实现这些动词**：stdio 桥可以照抄 CLI，但 HTTP `/mcp` 跑在 daemon 里，`import` 之外虽然不依赖控制通道，却把业务放进了 face；而且两条宿主会各有一份实现。
- **顺手把 `transfer::import` 改成接收一个 installer 回调，让 daemon 也能调**：可行（只需把 `install_bytes` 换成注入的回调），但它的 `.spkb` 路径还要写配置、跑 hook，语义上是「安装 + 配置」的组合；本票不值得为一条糖开这个 seam。
- **给 `verify` 单独复制一份 JSON**：CLI 与 MCP 两份投影迟早漂移；下沉到 manage 是一次性的。

## Consequences

- 工具表从 17 条变成 22 条；`tools/list` 仍是「固定表 + 插件动态能力」。
- `svcd.config` 只接受 UTF-8 配置文本（MCP 结果是 JSON 字符串）；非 UTF-8 配置报错而不是 base64。
- `svcd.export` 的 `out` 必须是绝对路径：daemon 的工作目录不是调用方的目录。
- `svcd.verify` 以 daemon 权限读文件，所以在 Admin 档；`svcd.where` / `svcd.config` 是只读，留在 User 档。
- `plugin import` 与 `plugin bundle` 仍只有 CLI（import 另有 HTTP）能到；ADR-0038 的「不暴露内部管线」名单扩到这两条。

## 修订（2026-12-01, #426）

`plugin.bundle` 在下一票也暴露了。原文「不暴露 `plugin.bundle`」的判断被这条修订取代，原文保留在上面的 Decision / Consequences 里作为历史。

- 新控制方法 `plugin.bundle`，参数是 `manage::ops::bundle::Options` 的 JSON 投影；直接调既有的 `bundle()`（目录收集、manifest 组装、签名、默认文件名都在里面）。
- 工具 `svcd.bundle` 在 Admin 档：daemon 以服务身份读私钥。
- 边界：`dir` / `out` / `key` 必须绝对路径（daemon 的工作目录不是调用方的目录）；私钥不得在 bundle 目录内、`unsigned` 不得与 `key` / `keyId` 同时出现——后两条由 `bundle()` 自己拒绝。
- 作者工具不等于不能暴露：原排除理由只支持「Admin 档 + 绝对路径」，不支持「留在 CLI」。
- 工具表从 22 条变成 23 条；`plugin.import` 的排除保持不变。
