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
  - `data/cores/` —— 宿主托管。只接收**宿主发布者签名的包**，`flow` feature 预装（离线可用），没有 `flow` feature 时也可手动安装。**2026-12-06 修订：预装改为 `ci/core-packages.json` 显式清单驱动，清单外的包走通用 core 安装；见文末「修订」。**
  - manifest 里声明 `kind` / 信任级别**一律按校验失败处理**——作者不能自封特权。
- **展示与生命周期**：core 包**不进插件列表**，在「设置」里显示；**只支持升级**，没有启停与卸载。理由：它们是 flow 定义的前提，允许停会让已有 flow 静默坏掉。
- **入口是 chrome，不是包行**：浏览/安装 plugin 仍在「插件 → 可安装 / 待更新」；core 包的版本与升级在「设置 → 系统组件」。**core 不进插件列表，也不进「待更新」**——否则"core 只能升、不能停"的语义会和插件行混在一起。不新增顶层「商店」导航。
- **商店只有检索，不做安装**：目录来自 `face/catalog.rs` 的只读检索（远程目录 + 本地缓存）；安装一律走宿主自己的 install job（`/api/v1/installs`，`source=catalog` 或本地包）。商店不做安装代理——它一旦能触发安装就成了提权的中间人，而且安装事务本来就该只有一条路径。
- **商店本身暂不包化**：先作为编译进 svcd 的服务端能力。只有出现"商店要独立于 svcd 升级"的真实需求时才把它做成 core 包；那时它**只提供检索、不做安装、不做独立 UI**，未安装或版本过低的可安装视图显示"商店组件缺失/可升级"并指向设置。签名、回滚、`minSvcd`（ADR-0042）在 install job 上对 core 不降级。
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
- 入口拆分要一起做：`插件` 页只列 plugin 与它的更新；`设置` 页新增系统组件列表与升级入口。商店（目录能力）留在控制台视图里，不因为 core 包被隐藏而失去入口。
- `svcd.call` 是新的鉴权面：默认关，打开一条要同时写清"谁可以调、调到什么 effect"，否则插件能借 operator 凭据读任意文件、打任意 URL。
- flow 目录迁移是破坏性变更：`services.d` 同时装着 core 定义与 flow，拆开后 CLI、文档、控制台、测试都要跟，给一个过渡期。
- 不做的：单独 core 包格式、manifest 声明信任、只走 store 不预装、MCP 配置跟 flow 走（ADR-0049 原方案）。

## 备选（未采纳）

- **manifest 声明 `kind: core`**：作者可自封特权，等于给 store 开一条提权通道。
- **core 包单独造格式**：plugin 已支持 script/bin，再造一套 manifest 没有收益。
- **只走 store 不预装**：离线设备上 flow 用 MCP 是常态；新装的 svcd 没有能力会让已有 flow 静默坏掉。
- **保留 ADR-0049 的 flow 作用域配置**：同一 server 被多条流用时配置要抄多份，且凭据会进 flow 定义。

## 修订（2026-12-05，#618）

`svcd.call` 的鉴权方式按维护者的决定改了，上面 Decision 里那一条以本节为准：

- **不再用 `callable_by` 或全局 allowlist。** 清单不声明授权，也不新增
  `svcd_call_allow` 配置键：能力作者不参与放行判定。
- **凭据是 spawn 时发的服务令牌。** 宿主在每次启动插件进程时生成一张一次性
  随机票（`SVCD_PLUGIN_TOKEN`，hook 同享），插件在 `svcd.call` 里带上；槽比对
  失败回 `-32001`。票据只活在这一次 spawn，换槽或崩溃重启都换新。
- **目标只能是 core 域。** 21 行「用户插件互不调用」保持不变：桥拒绝以
  `Kind::Plugin` 服务为目标（`-32601`），也拒绝插件调自己（`-32602`）。

理由：控制 socket 认不出调用者（ADR-0043），而插件自己的 stdio 天生长在
「这条流属于谁」上；令牌把这件事变成可出示的凭据，且不需要清单改动。代价
是 loss of per-capability scoping——有票据的插件能调任意 core 能力，与
Decision 里「打开一条要写清谁可以调、调到什么 effect」的承诺相比是收窄了
防护面。要恢复按能力限权，需要先给插件能力面加 effect 声明，另开票。

## 修订（2026-12-06，MCP 的投递）

预装保留，但改为**显式清单**驱动：仓库内的 `ci/core-packages.json` 列出随
构建嵌入的核心包（每个条目钉一个 `id` + `version` + `platform` + `asset`）。
清单里的包由发布流水线下载并验签，构建按 `SVCD_CORE_PACKAGE_<ID>` 嵌入，
daemon 启动时幂等释放到 `data/cores/`（带 `enabled`），离线开箱可用。不在
清单里的核心包走通用 core 安装：「设置 → 系统组件」列表显示「未安装」+
「安装」，走宿主 install job（`domain=core`）；离线也可以
`plugin install --core <file.spk>`。

理由：给「随宿主发布」一个可审计、按目标可控的边界——不是把每个 core 包都
塞进二进制（体积门 #322 已经红），也不是完全依赖联网；清单本身是体积门的
输入。代价是清单里的包要为每个目标产出同平台的签名包；没有条目就用手动安装
覆盖。
