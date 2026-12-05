# MCP 与 sqlite3 是宿主托管的插件包

## Status

Accepted（2026-12-05）。**取代 [ADR-0049](0049-mcp-outbound-is-flow-scoped.md)**。实现见 #617（core 包基础设施）/ #618（plugin → 共享能力的桥）/ #615（MCP 客户端）/ #610（sqlite3）/ #616（编辑器与设置页）。

## Context

ADR-0049 把 MCP 做成 flow 作用域的客户端：配置跟着 flow 走、加载期不联网。落成 ADR 之后维护者指出三点让它不够用：

- MCP 能力不该只给 flow 用，**plugin 里也要能用**；
- 工具清单**可以缓存**，不必为了"加载期零网络"把清单排除在 registry 之外；
- **core 应该也能带 capabilities**，并且 core 可以是 script 和 bin。

真正要解的其实是三件事：**可共享**（谁能调）、**可分发**（怎么装/怎么升级）、**可信任**（谁有权以宿主身份运行）。"core vs plugin"只是载体线，不是答案。package 格式已经支持 script/bin（manifest 的 `exec` + `interpreter`），再造一个 core 包格式是重复。

## Decision

- **包格式只有一种**：plugin manifest + payload。不新增 core 包格式，也不给 core 单独的 manifest schema。
- **两个安装域，信任由宿主推导**：
  - `data/plugins/` —— 用户插件，可装可卸、互不调用；
  - `data/cores/` —— 宿主托管。只接收**宿主发布者签名的包**，`flow` feature 预装（离线可用），没有 `flow` feature 时也可手动安装。
  - manifest 里声明 `kind` / 信任级别**一律按校验失败处理**——作者不能自封特权。
- **展示与生命周期**：core 包**不进插件列表**，在「设置」里显示；**只支持升级**，没有启停与卸载。理由：它们是 flow 定义的前提，允许停会让已有 flow 静默坏掉。
- **store 也覆盖 core**：目录与前端按 kind 分频道（跨仓 `webxxxxx/plugins`），安装/升级事务复用现有 install job；签名、回滚、`minSvcd`（ADR-0042）在 core 频道上不降级。
- **MCP 客户端与 sqlite3 是宿主托管的 core 包**：能力进 registry，flow step 直接调；plugin 经下面的桥调。
- **配置归插件**：MCP server 的 url/headers/token 放**插件级配置**（ADR-0034/0035 的 schema 与表单），也允许调用参数做**非敏感覆盖**（如 `server`、`timeout_ms`）。**凭据永远不进 flow 定义**。
- **工具清单走缓存**：编辑期拉取并刷新，加载期只用缓存；缓存冷或过期时 `mcp.call` 的 `tool` 不做加载期校验，运行期明确报未知工具；`flow.validate` 不联网。
- **plugin → 共享能力需要显式桥**：新增 `svcd.call { service, capability, arguments }`，**默认关**；由能力/服务声明 `callable_by` 或全局 allowlist 放行，未声明一律拒绝。
- **回环判定落在目标上**：core 包不得把 svcd 自己的 MCP 面当作 server（本机端口 + `/api/v1`/`/plugin-ui`、保留 id）。外部 server 恰好暴露同名 `flow.*` 工具不判回环。
- **flow 存储统一到 `<data>/flows/`**：`services.d/` 里的 flow 继续可读并在 reload 时提示迁移，**写入只写新目录**。

## Consequences

- #607 的 schema 门禁自动覆盖 core 包（它们就是 registry 里的服务），编辑器不需要为它们写特判。
- 两个 core 能力从"编译进 svcd"变成"可独立升级的包"：契约版本会漂移，靠 `minSvcd` + schema 门禁 + store 的兼容标记兜住。
- 安装事务多一个域：签名校验、升级失败回滚、`data/cores` 的清理策略都要写；`svc list` / `flow.targets` 要能区分"用户插件"与"宿主托管"。
- `svcd.call` 是新的鉴权面：默认关，打开一条要同时写清"谁可以调、调到什么 effect"，否则插件能借 operator 凭据读任意文件、打任意 URL。
- flow 目录迁移是破坏性变更：`services.d` 同时装着 core 定义与 flow，拆开后 CLI、文档、控制台、测试都要跟，给一个过渡期。
- 不做的：单独 core 包格式、manifest 声明信任、只走 store 不预装、MCP 配置跟 flow 走（ADR-0049 原方案）。

## 备选（未采纳）

- **manifest 声明 `kind: core`**：作者可自封特权，等于给 store 开一条提权通道。
- **core 包单独造格式**：plugin 已支持 script/bin，再造一套 manifest 没有收益。
- **只走 store 不预装**：离线设备上 flow 用 MCP 是常态；新装的 svcd 没有能力会让已有 flow 静默坏掉。
- **保留 ADR-0049 的 flow 作用域配置**：同一 server 被多条流用时配置要抄多份，且凭据会进 flow 定义。
