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
  - `data/cores/` —— 宿主托管。只接收**宿主发布者签名的包**；随发布包 `core/` 目录带出的包在宿主安装/升级时释放，清单外的包可手动安装。**2026-12-06 修订：投递改为「发布包 `core/` + 宿主安装时释放」，二进制不嵌包；见文末「修订」。**
  - manifest 里声明 `kind` / 信任级别**一律按校验失败处理**——作者不能自封特权。**2026-12-06 修订：`kind` 改为路由声明（不是信任声明），见文末「修订」。**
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

- **manifest 声明 `kind: core`**：作者可自封特权，等于给 store 开一条提权通道。**2026-12-06 修订改为「声明 + 路由」，信任仍由 `trust.d` 决定，见文末。**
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

预装不再进二进制：**发布包自己带 `core/` 目录**（与 `svcd` 可执行文件同级），
`svcd --install` / `svcd upgrade` 在**宿主安装/升级时**把 `core/*.spk` 释放到
`data/cores/`，只做一次；daemon 启动不再落盘，所以重启不会复活操作员删掉的组件。
释放**复用通用 core 安装事务**：`manage::verify`（签名、平台、文件表）+ 
`manage::install_package(Strategy::Replace, Domain::Core)`（空间计划、版本目录、
`current`、配置模板、hooks、新装写 `enabled`）——与 `plugin install --core` /
安装 job 逐字节相同，只在触发点上不同（daemon 未运行，不 commit 注册表）。

核心包清单不在本仓库：`webxxxxx/plugins` 的 `docs/core.json` 是生成目录，
`kind: "core"` 的每一行按 target 钉一个签名包（`url`、`file`、`publisher.keyId`）。
发布流水线按当前 target 取行、下载、验签后放进发布包的 `core/`；构建侧不读清单，
二进制里也不嵌包（体积门不再计入包字节）。

签名有两道：CI 打包时用仓库内的发布者公钥
（`src/assets/signing.pub`）验一次；宿主安装/升级时再由安装事务对 `trust.d` 验
一次（`--install` 会把发布者公钥种进 `trust.d`）。不在发布包里的核心包同样走
通用 core 安装：「设置 → 系统组件」显示「未安装」+「安装」，走宿主 install job
（`domain=core`，验签/回滚与升级同一条路径）；离线也可以
`plugin install --core <file.spk>`。

理由：包跟着宿主版本走、离线开箱可用，同时把「什么时候写 `data/cores`」收敛到
宿主安装这一个动作，而不是每次启动；释放与手动安装只有一条事务，不会漂移。
代价是发布流水线必须把 `core/` 打进归档（#639）。

## 修订（2026-12-06，#646）：商店拆成 core + UI

原 Decision「商店本身暂不包化」被本节取代：`plugin-store` 拆成两个包。

- **`store`（kind=core）**：原 `plugin-store` 的后端——`search` / `detail` /
  `changelog` / `refresh` / `download` / `download_status` / `download_cancel`，
  配置（目录源、镜像、token）也在这里；没有 UI，随宿主发布包 `core/` 投递，
  只升不卸。
- **`store-ui`（kind=plugin）**：原商店页面原样保留，加一个很薄的代理进程；
  页面仍调自己的 `/rpc`，代理经 `svcd.call` 把同名能力转给 `store`。它可独立
  安装/升级/卸载；清单声明 `dependencies: ["store"]`，`store` 缺失时宿主拒绝
  启动 `store-ui`（`missing dependencies: store`），控制台不再额外提示缺组件。
- **控制台**是宿主自己的面：目录/详情/更新日志走 `POST /api/v1/call`
  （`registry.call`），不再借 `plugin-store` 的 UI token；core 没有 UI 也能被
  控制台查询。
- 安装/自更新仍走宿主 install job；`store` 字段现在是 core 的 `store` id，
  下载能力是 `store.download`。
- 旧 `plugin-store` 直接退役，不保留别名（项目未上线）。

## 修订（2026-12-06，`kind` 声明与路由）

维护者的决定：清单里加 `kind`（插件包不写，core 包写 `"kind": "core"`），
打包时由 CI 变量决定哪些 id 写成 core；**宿主按它路由**——`kind: core` 的包从
任何入口（控制台插件页上传、`plugin install <file>`、设置页的系统组件安装）都装进
`data/cores`，不再以「这不是插件」拒绝。Decision 第 3 条与「备选」里「manifest
声明 `kind` 一律按校验失败处理」以本节为准。

- **打包侧**：`plugin bundle --kind core` 把字段写进签名覆盖的 manifest，缺省不写
  （缺省 = 插件）。声明来自打包调用——plugins 仓库发布 CI 的 `CORE_LIST`
  （`mcp,store,...`），不是包自己的配置，作者不能靠改自己的仓库自封。
- **宿主侧**：文件入口（`plugin install <file>`、install job、发布包 `core/`）在读清单
  之后、验签之前就按声明选域，`kind: core` 直接得到 core 域的策略（签名规则与插件一致：先严格验签，
  `allow_insecure_install` 开启时降级接受未签名/未信任 key 的包并标记未验签）。
  流式上传入口先在插件策略下把包暂存到磁盘，提交前再按 core 域重验
  （重算 `files[]` 哈希、重新验签；2026-12-19 修订后与直接安装共用
  `allow_insecure_install` 规则），通过才由 `install_package(Domain::Core)` 落盘。
  插件声明落在 core 域仍拒绝——那是打包错误（发布包的 `core/` 里混进普通插件），
  不是另一个入口。插件声明落在 core 域仍拒绝——那是打包错误
  （发布包的 `core/` 里混进普通插件），不是另一个入口。
- **扫描侧**：`data/cores` 里的清单声明 `kind: core` 是正常口径——发布流水线写的就是它，
  宿主启动扫描时照常注册成 `Kind::Core`（#658 修掉了扫描把 `kind` 一律当自封拒绝的旧规则）。
  声明 `trust` 仍然拒绝（信任只由安装域推导）；声明成别的域按打包错误拒绝。
  **老包**（没有 `kind`）已经住在 `data/cores` 里时继续可用：域由目录推导，
  升级宿主不会把它们变成孤儿；要*新装*进 core 域仍必须先重打包带上声明。
- **跨域 id 冲突不变**：一个 id 只能属于一个域。`kind: core` 的包撞上已安装的
  同名插件时，安装事务仍报冲突；先卸载插件（`plugin uninstall <id>`）再装。
- **代价（必须知道）**：声明决定「去哪」，不决定「信不信」。一个第三方包可以把
  自己声明成 core，只要它的签名在 `trust.d` 里——于是它会落进 `data/cores`、不再
  出现在插件列表、并且对 `svcd.call` 可见（桥只服务 core 域）。门槛仍是操作员
  亲手加进 `trust.d` 的那把钥匙；官方包由 plugins 仓库的 `CORE_LIST` 决定声明，
  发布流水线再断言一次（本仓库 `tools/core_packages.py` 拒绝没有声明 core 的
  `core/` 包），所以两个仓库不会各自漂移。
- **旧包**：没有 `kind` 的包按插件处理，所以 0.1.2 之前发布的 core 包（
  `mcp-0.1.1` / `0.1.2`）从此进不了 `data/cores`（已经住在里面的老包不受影响，
  见「扫描侧」），必须重发一次；发布流水线的
  断言会把这类包拦在构建期，而不是让它装到一半失败。

## 修订（2026-12-18，插件互调）

维护者决定撤掉本 ADR 中「用户插件互不调用」的限制：`svcd.call` 的目标可为任意
已注册服务（core 或 plugin），不再按服务名/能力名写死例外，也不加 allowlist。
spawn 票据、自调用拒绝、超时/队列/帧大小限制保持不变；目标仍能通过
`Caller::Plugin(plugin)` 辨认调用者。Decision 及 2026-12-05 修订里「目标只能是
core 域」以本节为准。代价：插件间不再有信任隔离，一个已安装插件可以调用其他
插件的任意能力（包括有副作用的能力），依赖插件互不调用的部署需自行审阅来源。


## 修订（2026-12-19，insecure 安装覆盖 core）

维护者决定：`allow_insecure_install` 不再只覆盖插件域。开启后，插件与 core 包
都先走严格验签，验签失败才降级接受未签名或未信任 key 的包，并在安装日志标记
“signature was NOT verified”；关闭时两个域都拒绝未签名/未验签包并提示签名或打开
开关。core 的其它限制不变：`kind` 路由与跨域 id 冲突、只升不降、`files[]` 哈希、
平台/hooks 校验仍照常执行；未验签的 core 版本同样不能导出为签名 `.spk`。
流式上传路由到 core 的提交路径不再使用专用 `RequiredCore` 拒绝文案，统一读取
暂存阶段的 `signature_verified` 与宿主开关。此前「core 绝不因 insecure 开关
安装」的表述以本节为准。

## 修订（2026-12-25，#1166）

[ADR-0070](0070-call-jobs-and-wait-budget.md) 在 `svcd.call` 帧新增可选的 `timeout_ms`
执行预算（不传仍用宿主 `default_timeout`，按契约 `max_timeout` 夹取），并在宿主内置
`svcd` 增加 `job_start` / `job_wait` / `job_get` / `job_cancel` / `job_list` 能力；
服务令牌、自调用拒绝与其余桥边界不变。job 的 owner 隔离与只对 job API 调用持久化的
规则见 ADR-0070。

## 修订（2026-12-25，#1169）

回环判定只针对 svcd 自己的 HTTP 管理/UI 面：路径前缀为 `/api/v1` 或 `/plugin-ui`；
**`/mcp` 面明确不计入回环**（维护者决定），保留 server 名仍为 `svc`/`svcd`/`mcp`。
Agent 的 `host_tools` 对 mcp `local` 自调用桥的依赖已按 [ADR-0071](0071-agent-tool-catalog-and-host-capabilities.md)
移除，`local` 不再是保留名。`mcp.servers` / `mcp.tools` 为 `read` effect，`mcp.call` 为
`write`/非幂等；`mcp` 配置的 `servers` 只接受数组，legacy map 不再兼容。
