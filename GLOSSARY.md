# 核心层技术选型

跨平台服务管理与插件系统的核心层上下文：一个 svcd 守护进程、一个 .spk 插件格式、一套 OSAL。这里只收本上下文特有的词，不收通用编程概念。

## Language

**服务（Service）**:
受 svcd 监督、可被启停与调用的单元；有 id、kind（core/plugin）、状态、依赖与能力面。
_Avoid_: 进程（进程只是它的运行载体）、插件（插件是服务的一种）

**受管服务（Managed service）**:
受 svcd 监督、由它启停与重启的 core 或 plugin；svcd 自身（内置 `svc`）不在其列。
_Avoid_: 内置服务、系统服务

**Core 服务（Core service）**:
不经 .spk、不走安装流程的服务；管理员用启动脚本或可执行文件在 `services.d/*.json` 声明，由 svcd 监督。信任来自 root 所有的定义文件与本机管理员。与「Core 包」是两个事实：后者是宿主托管的 .spk，走安装事务。
_Avoid_: 内置插件、系统插件、core plugin

**插件（Plugin）**:
从 .spk 安装、`kind=plugin` 的服务；身份是 manifest 的 `id`，`name` 只是显示名（可中文）；能力与生命周期动作都由 manifest 声明。
_Avoid_: PluginManager、PM（已退役）

**安装域（Install domain）**:
一个 .spk 落到哪里，以及随之而来的规则：`data/plugins` 是插件域，`data/cores` 是宿主托管的 core 域。域由调用方声明，但 manifest 的 `kind: core` 会把它从任何入口路由到 core 域（只有 core 包写这个字段，缺省是插件；插件声明进 core 域仍拒装，包不能声明 `trust`）；签名要求（安装先严格验签并查 `trust.d`，发布包在 CI 另验一次；`allow_insecure_install` 开启时插件与 core 的未签名/未信任 key 包都可降级安装并标记未验签）、版本方向（core 只升不降）、是否写根索引都从域推导。core 不进插件列表，版本与升级在「设置 → 系统组件」。见 [ADR-0050](docs/adr/0050-core-capabilities-are-host-managed-packages.md)。
_Avoid_: 包类型（core 不是第二种包格式）、内置插件

**作者（Author）**:
manifest 的 `author` 字段声明的归属（名字，可选网址），只用于商店展示。它不是验证过的身份，也不参与安装或验签；与「发布者」是两个事实。
_Avoid_: 发布者、维护者（除非确实指发布 key）

**发布者（Publisher）**:
包 `signature.json` 里 `keyId` 对应的供应商。目录展示的发布者由发布 CI 按签名 key 归属；设备安装时仍由 `trust.d` 验签，两者不互相替代。目前只有官方一家。
_Avoid_: 作者、厂商（「厂商」在 ADR-0032 里指设备厂商）

**详情地址（detailUrl）**:
manifest 里的 https 地址，网页商店抓取该 Markdown 后在详情页渲染；正文不写进清单，所以改文档不需要重打包。
_Avoid_: 描述（`desc` 是一句话简介）

**分类（category）**:
插件清单与服务/flow 定义顶层的可选字段：一个作者声明的小写 slug（`a-z` 开头，其后 `a-z0-9-`，≤32 字符），只用于商城与编辑器的分组/筛选，不参与调用判定。宿主只校验形态、不闭集合；`builtin` 保留给内置能力，未声明投影为 `other`。三个出口（`flow.targets`、`/api/v1/services`、插件详情）同一口径；旧宿主忽略该字段，旧包在新宿主缺省 `other`。见 [ADR-0048](docs/adr/0048-category-is-author-declared.md)。
_Avoid_: 类型（`kind` 是载体）、标签（tags 未定）、分组（那是界面概念）

**插件商店（Plugin store）**:
两个包（`webxxxxx/plugins`）：`store-ui` 的清单声明依赖 `store`（缺 `store` 时宿主拒绝启动）；`store` 是 **kind=core** 的宿主托管后端，提供资源检索与下载——`search({kind})` / `detail` / `changelog` / `refresh` / `download({kind})`（`kind=plugin` 查 CI 插件目录，`kind=release` + `name=svcd` 查发布资产，`kind=core` 查宿主 core 包目录）；`store-ui` 是 kind=plugin 的商店页面，带上一个很薄的代理，把同名能力经 `svcd.call` 转给 `store`。资源事实属于 `store`；它不拥有已装生命周期，也不拥有安装状态，安装/更新由宿主 install job 做。控制台经宿主 `POST /api/v1/call` 调 `store`，页面调自己的 `/rpc`。见 [ADR-0037](docs/adr/0037-console-store-seam.md)。
_Avoid_: 应用商城（暗示它是核心功能）、插件管理器（那是控制台）、安装器（它只下载，不安装）

**系统组件（System component）**:
`data/cores` 里的宿主托管包（kind=core）：随发布包 `core/` 释放，或经 core install job 安装；只升级、不启停/不卸载，不出现在插件列表。设置页的「系统组件」就是它的版本/升级入口。`store`（商店后端）是其中之一。见 [ADR-0050](docs/adr/0050-core-capabilities-are-host-managed-packages.md)。

**资源事实（Resource fact）**:
远端有哪些插件包/核心发布、哪个平台/设备能装、版本、详情与下载地址；由 `store` core 从 CI 目录、GitHub Releases / 镜像读取并过滤。它和本机事实（`/api/v1/services`）是两个事实，不能互相替代。见 [ADR-0037](docs/adr/0037-console-store-seam.md)。
_Avoid_: 插件列表（那是渲染结果）、目录事实（旧称，已统一为资源事实）

**资源检索（Resource search）**:
`store` core 的 `search({kind:"plugin"|"release"|"core", ...})`：plugin 返回目录行，release 返回某条发布流的清单（`name=svcd`，含版本/资产/SHA256SUMS 名）。只返回清单，不安装、不判空间。见 [ADR-0037](docs/adr/0037-console-store-seam.md)。
_Avoid_: 安装查询（检索不拥有安装状态）

**资源下载（Resource download）**:
`store` core 的 `download({kind, ...})`：把目录里的 `.spk` 或发布资产（`kind=release, name=svcd`）写到 host temp，交给宿主 install job / selfinstall。浏览器不取字节。见 [ADR-0037](docs/adr/0037-console-store-seam.md)。
_Avoid_: package_blob（旧的浏览器交接，已删除）、安装（下载不是安装）

**未签名安装（Insecure install）**:
只由 `svcd.conf` 的 `allow_insecure_install` 控制的安装模式，默认关闭。开启后普通安装（插件与 core 域）先严格验签，验签失败才降级接受未签名或未信任 key 的包；CLI/HTTP/Web 都没有逐次 `--insecure` 开关或勾选项。`files[]` 哈希与平台/hooks 校验不放宽；日志标注未验签，这样装的版本不能导出为签名 `.spk`。
_Avoid_: 信任安装、跳过校验（默认路径不跳过）

**脚本插件（Script plugin）**:
payload 是脚本、由 manifest 的 `interpreter` 声明宿主解释器、并可用 `lifecycle` 声明前置准备（start）、就绪之后的一次动作（started）、进程退出后的收尾（stop）与按需探测（status）的插件；被监督进程始终是 `exec`，执行路径与 core 脚本共用，来源与信任仍是 .spk。
_Avoid_: core plugin、系统插件

**解释器（Interpreter）**:
脚本插件依赖的宿主程序；manifest 只写 PATH 上的裸名、可选参数与可选版本约束。安装时解析为绝对路径并校验版本；守护进程重启扫描时只重新解析路径、不重复探测版本，运行时用解析出的绝对路径。
_Avoid_: runtime、引擎

**svcd**:
唯一的守护进程与进程监督者；也是 multicall 二进制的守护进程入口名。
_Avoid_: 服务管理器进程、supervisor daemon

**svc**:
与服务管理器交互的 CLI；`svc.*` 同时是内置 `svc` 服务的能力命名空间（`svc.version`、`svc.health`），不是 daemon 管理工具的命名空间——后者用 `svcd.*`（ADR-0038）。
_Avoid_: svcd CLI、管理客户端

**管理工具（Management tool）**:
MCP 面暴露的 `svcd.*` 工具（`svcd.services`、`svcd.describe`、`svcd.start`、`svcd.logs`，以及插件的 `svcd.where` / `svcd.config` / `svcd.export` / `svcd.verify` / `svcd.bundle` 等），每条对应一个控制通道方法，参数与返回体原样透传；调用权限沿用控制端点的 User / Admin 分档。flow step 也可以以 `svcd.<tool>` 为 target，由 daemon 在引擎 tick 后转交控制通道（[ADR-0054](docs/adr/0054-management-tools-are-flow-targets.md)）。见 [ADR-0038](docs/adr/0038-management-tools-are-the-control-surface.md) 与 [ADR-0039](docs/adr/0039-plugin-verbs-on-the-control-surface.md)。
_Avoid_: 管理能力（那是服务契约的词）、svc 工具

**桌面客户端（Desktop client）**:
`svc ui` 启动的**每用户 GUI 客户端**（`gui` feature，ADR-0036）：主窗口就是网页控制台，在独立窗口打开插件 UI，提供系统托盘与按需桌面快捷方式；daemon 未运行时可以发起 `svcd start`，但不拥有其生命周期，关窗/退出只影响客户端，不停止 svcd。
_Avoid_: 桌面端 svcd、GUI daemon、第二个守护进程

**控制台（Web console）**:
daemon 自托管的单页 `/`（可读源码 `src/assets/console/`，构建期嵌入 `src/assets/static/`）：管本机插件的已装清单、启停、自启、配置、日志、导入/导出、删除、信任与设置；并原生渲染「已安装 / 可用」两视图（「待更新」是已安装的过滤器，上传安装是动作）。它只读 `/api/v1/services` 作为本机事实，通过宿主 `POST /api/v1/call` 调 store 的 `search(kind:"plugin")` / `detail` 取资源事实，不嵌商店页。见 [ADR-0037](docs/adr/0037-console-store-seam.md)。
_Avoid_: 管理后台、商店页（商店是插件页，不是控制台）

**本机事实（Local fact）**:
这台机器上已安装的插件及其运行状态；唯一来源是 `GET /api/v1/services`，由控制台呈现。商店行上的「已安装 / 可升级」是它的派生显示，不是第二份 inventory。见 [ADR-0037](docs/adr/0037-console-store-seam.md)。
_Avoid_: 插件列表（列表是渲染结果）、本地缓存（缓存不是事实源）

**minSvcd**:
清单声明的宿主最低版本（`x.y.z`）。用到新版 svcd 才有的清单特征（如 `tray.items`）时必须把它提到引入该特征的版本；宿主在解析清单前检查，版本不够会报 “upgrade svcd first”，而不是裸的 `unknown field`。见 [ADR-0042](docs/adr/0042-plugin-declares-a-minimum-host.md)。
_Avoid_: 兼容版本、requires

**托盘菜单（Tray menu）**:
桌面客户端的托盘图标：svcd 自己的右键菜单固定「打开」「退出」；每个配置 manifest `tray` 的插件有自己的托盘图标，菜单是一组**一级菜单项**。每项恰好一种投递：`call`（能力调用，经控制通道以 `tools/call` 送进运行中的插件进程；服务没跑时默认先 `tools/call "<id>.start"`）、`action`（客户端内置的 `open` / `stop`）、`command`（旧的 shell 行，逃生口）。同 `group` 的项是单选组，客户端记住每组最后一次**成功**的选择，重开菜单保持选中；`checked` 只是初始提示。声明 `tray.state` 时，客户端还会读插件回报的 `{"checked": {"<group>": "<item>"}}`（启动、动作成功后、每 30 秒）覆盖本地记忆，读不到就保持原样；插件页改完状态可以发一条 `{"type":"tray.state"}` IPC 让宿主立刻刷新，不必等轮询。`default` 指定双击执行的项；没有 `default` 时，有 `ui` 的插件双击打开主界面，没有 `ui` 则执行第一项；没有 `items` 的旧条目仍是单条 `command` + `default` shell 行。客户端启动时只建自己那条快捷方式对应的托盘：`svc ui` 无插件托盘，`--plugin <id>` 只建该插件；其它插件窗口打开时按需补建。见 [ADR-0040](docs/adr/0040-tray-items-are-capability-calls.md)。
_Avoid_: 插件自建托盘、系统通知区 API

**关窗行为（Close action）**:
`svcd.conf` 的 `close_action`：`tray`/1 关窗保留托盘，`hide`/2 关窗移除托盘项，`quit`/3 连窗口、托盘和进程一起结束；主窗口的 quit 停 svcd，插件窗口的 quit 停插件。插件没有托盘菜单时 1/2 等效。
_Avoid_: 关窗即退出（只有 3 是）

**控制通道（Control channel）**:
CLI / MCP / plugin 与 svcd 之间的本地 NDJSON 通道：Unix 走 UDS，Windows 走命名管道；服务端 bind、客户端 connect、连接池与 token 权限由 `ControlChannel` 平台 seam 收口（#143）。两个端点都对本地用户开放（普通用户开箱可用；端点是分派，不是授权），daemon 侧仍按端点拒绝越档方法。见 [ADR-0041](docs/adr/0041-control-channel-user-endpoint-is-local-user-visible.md) 与 [ADR-0043](docs/adr/0043-local-authority-is-not-split-by-endpoint.md)。与 HTTP / MCP HTTP 面区分。
_Avoid_: IPC（那是插件 stdio 与控制通道的统称）、管理端口

**plugin**:
只管理插件的 CLI；动词与 `svc` 同源，但作用域限定在 `kind=plugin`，另加 `install / uninstall / editconfig / export / import`。
_Avoid_: 插件管理器、PluginManager（那是已退役的进程）

**配置 schema（Config schema）**:
插件包内可选的 `config.schema.json`（或 manifest `configSchema` 指路的文件），用对象/数组/标量三种节点描述配置形状，`definitions` + `ref` 复用重复结构，并声明字段显示名、类型、约束、默认值与是否可编辑；和配置模板一起签名、一起安装校验。没有 schema 的插件完全走原来的原文编辑路径。见 [ADR-0035](docs/adr/0035-config-schema-v2.md)。
_Avoid_: 配置模板（模板是初始值，schema 是字段元数据）、JSON Schema（当前是自描述的 v2 树模型，不是 JSON Schema）

**Agent 扩展（Agent extension）**:
SPK 通过 manifest 的 `agentExtensions` 指针（固定指向 `payload/web/agent-extensions.json`）声明、由 Agent 发现并管理的扩展能力。声明协议版本为 `protocol: 1`，每项用 `type` 区分 `panel` / `content` / `interactive`（不复用 SPK manifest 的 `kind`），并声明 `entry`、`permissions` 与可选的 `model` 语法贡献。宿主只在安装/启动扫描时索引，插件列表以图标右下角的 15px 拼图角标表示“声明了扩展”，启用状态由 Agent 设置 → 扩展维护；非扩展插件没有角标与字段。
_Avoid_: 插件类型（`kind`）、扩展设置（配置归来源插件/扩展自己）

**配置密钥（secret）**:
schema 里 `secret: true` 的字段；控制台用密码框并在只读时打码，避免自动把明文塞进 DOM/JSON。它**不是机密性边界**：`GET /config/{id}`、`editconfig --print`、export/backup 仍返回明文。见 [ADR-0035](docs/adr/0035-config-schema-v2.md)。
_Avoid_: 加密字段、权限字段（svcd 不在落盘层加密配置）

**配置表单（Config form）**:
控制台按 schema 渲染的字段编辑界面；`GET/PUT /api/v1/config/{id}/form` 读写，服务端校验后再跑插件自己的 `configCheck`。成功响应不返回明文 `raw`，控制台点「原文」时按需拉 `GET /config/{id}`。格式解析失败或不能安全寻址的结构（非 JSON 的嵌套数组、TOML 内联表、YAML 锚点/块标量等）返回 `available: false`，控制台切回原文编辑器。
_Avoid_: 设置页（那是 svcd 自己的 `svcd.conf` 表单）

**svcd.conf**:
`<config>` 下的运行时配置文件，由 `svcd --install --conf <file>` 写入；承载 HTTP 端口、三个目录根（`config_dir` / `data_dir` / `logs_dir`）、可选的静态站点根 `static_root`、`install_dir` 安装前缀与 `auth_passwd` 哈希。派生的 `services.d` / `flows` / `trust.d` / `plugins` / `temp` / `run` 不写进文件，只出现在注释里。每个键都可用 `SVCD_<KEY>`（键名大写）覆盖，环境变量优先于文件。
_Avoid_: settings.json、通用“配置文件”

**静态站点（Static site）**:
`static_root` 指向的本地目录，以只读方式挂在 `/static/`：只接受 `GET`/`HEAD`，`/static/` 与 `/static/<dir>/` 取 `index.html`，无尾斜杠目录 308 到带斜杠形式，缺失文件严格 404；不列目录、不服务点文件、不做 SPA fallback。它跟随 daemon 的认证与内存预算，静态文件走零拷贝、不占 `max_streams`。见 [ADR-0029](docs/adr/0029-static-site-under-static.md)。
_Avoid_: 文件服务器（它不提供写、列目录或独立端口）、插件 UI（那是 `/plugin-ui/{id}/{token}/`）

**auth_passwd**:
`svcd.conf` 里的 PBKDF2-HMAC-SHA256 口令哈希；明文只经过 `svc lan passwd <password>`，不落盘。网页登录、`/api/v1` 与 `/mcp` 的 Bearer 都用同一密码。
_Avoid_: lan-token、管理员 token

**厂商免登录（vendor handoff）**:
设备同主机的厂商后台（`:80`）已登录时，注入到厂商页面的菜单脚本用浏览器里的厂商会话调 `POST /vendor-login`，换一对与密码登录同形的 `svcd_session` / `svcd_api` cookie，`:8787` 的控制台因此不再要求密码。入口由宿主配置 `vendor_login = on` 打开（默认 off），跑在准入之前，只接受同主机（端口为空 / 80 / 443）的 `Origin` 加 `X-Vendor-OK: 1`；服务端不代查厂商 SID（厂商会话绑客户端 IP，只有浏览器里的页面能判断）。见 [ADR-0032](docs/adr/0032-vendor-console-handoff.md)。
_Avoid_: 单点登录、SSO（它只覆盖“进入控制台”，不是通用身份提供方）、免密登录（密码本身没被删除）

**config_dir**:
三个目录根之一，只放输入：`svcd.conf`、`services.d`、`trust.d`、`compat.conf`。默认 Linux `/etc/svcd`、Windows 系统模式 `%ProgramData%\svcd\config`；指定 `install_dir` 时默认 `<install_dir>/config`；`SVCD_CONFIG_DIR` 与显式 `config_dir` 优先级更高。控制 socket、`http.port`、上传暂存都不在这里。

**安装计划（Install plan）**:
一组有序的宿主操作（写文件、跑命令、改 PATH）加上由它生成的服务定义文本；`--dry-run` 打印的和实际执行的是同一份。计划是输入的纯函数：同一份布局、探测结果与请求，输出逐字节相同；读环境、探文件、发命令都在执行侧。
_Avoid_: 安装步骤脚本（计划不是脚本，由执行器逐条施加）

**安装预检（Install precheck）**:
宿主在创建 install job 前给出的 `verdict`：`fits`（现在能装）/ `needs_uninstall`（卸载旧版后能装）/ `blocked`（卸载后也装不下，或卷不可用），连同 `choices` 与 `need`/`installed`/`free`/`root`。判定在 `manage/ops/install_plugin/root.rs`，控制台与商店页只渲染，不自己比较数字。它回答目标根 + host temp；下载进度属于 install job。见 [ADR-0037](docs/adr/0037-console-store-seam.md)。
_Avoid_: 安装计划（那是 selfinstall 的 `InstallPlan`）、空间检查（预检是完整判定，不只比数字）

**安装作业（Install job）**:
宿主 `/api/v1/installs` 的异步安装事务：`queued → downloading → verifying → installing → done/failed/cancelled`。下载由 `store.download` 落到 host temp，校验/空间/选根/落盘由宿主管线做；job 在 daemon 里，关页面不中断，daemon 重启后丢失。见 [ADR-0037](docs/adr/0037-console-store-seam.md)。
_Avoid_: 安装计划（selfinstall 的 `InstallPlan`）、商店 job（store 只有下载进度，不是安装状态）

**install_dir**:
`svcd.conf` 里记录的安装前缀：`svcd --install --prefix <dir>` 会把 `<dir>` 写回这里；之后不带 `--prefix` 的重装和 `--uninstall` 都以它为准。它只在配置初始化时折算成三个根的默认值（`<dir>/config`、`<dir>/data`、`<dir>/logs`），显式根仍优先；运行期不再从它推路径。手工写在 conf 里也有效，`--prefix` 优先于它；未记录时走平台默认。
_Avoid_: 安装前缀（那是命令行 `--prefix`）、数据目录

**运行配置（Config）**:
启动时派生一次、进程内只读的配置值：解析后的 `svcd.conf`（Settings）、目录集（Paths）与由前者派生的限额（Limits）。组合根是唯一构造点；模块从构造参数拿它，不再查进程级全局。
_Avoid_: 全局配置、配置单例、settings（那是 `svcd.conf` 的解析结果，只是其中一份）

**目录集（Paths）**:
由三个根（`config_dir` / `data_dir` / `logs_dir`）派生的一组绝对目录（config / data / logs / plugins / run / temp / trust）。根可由 `SVCD_*` 或 `svcd.conf` 覆盖，派生值不可单独配置。生产在启动时解析一次；测试从一个临时根派生同一组结构，不读进程环境。
_Avoid_: 路径工具、路径常量

**日志行（Log line）**:
`<logs>` 里的一行，固定为「时间戳 级别 来源 消息」；来源只有 `svcd`、`plugin:<id>`、`hook:<id>`、`stats` 四种。`svc logs`、HTTP 与控制台都按这一行的形状过滤和显示。
_Avoid_: 日志记录、log event（会与结构化事件混淆）

**日志级别（Log level）**:
日志行的第二列，取 `ERROR`/`WARN`/`INFO`/`DEBUG`/`TRACE` 之一；默认 `INFO`，低于阈值的行在写侧就被丢弃、不落盘。
_Avoid_: 优先级、verbosity

**调用统计（Call stats）**:
按服务累计在监督槽里的调用指标：调用次数、按内核失败类别的错误数、耗时总和与最大值、最后一次调用时刻，以及按能力的调用次数（只留最多的 32 个，其余进 `other`）；在飞数在发线时现读 pending 表，不另存计数器。监督循环按 `stats_interval_secs` 把每个服务写成一行 `stats.log`（来源列 `stats`），重启或服务重建后归零；耗时从槽把 `tools/call` 帧写给服务起算，**不含**控制通道排队。读取用 `svc stats`（按服务汇总，`--json` 供脚本）或 `svc logs stats`（原始行，支持 `--follow`）。内置 `svc` 不走槽，不统计。见 [ADR-0024](docs/adr/0024-call-stats-live-in-the-slot-and-land-in-the-log.md)。
_Avoid_: 调用埋点、监控指标（那是外部采集器）、健康度

**manual 安装**:
`svcd --install --manual`：不注册 init 服务，按宿主系统生成 `svcd_daemon.sh`（Unix）或 `svcd_daemon.bat`（Windows），脚本导出 `PATH`、`SVCD_DATA_DIR`、`SVCD_LOG_DIR` 后启动 svcd；启动接入与手动运行时的环境变量由用户负责。
_Avoid_: 无服务模式（那是 `--no-service`）

**mcp**:
multicall 二进制的 MCP 桥入口名；把 MCP 客户端接到常驻 svcd。与宿主托管的 `mcp` core 包不是同一件事，后者见「MCP 出站」。
_Avoid_: MCP server、stdio server

**multicall 二进制**:
一个可执行文件，按 argv[0]/子命令分派出 `svcd`、`svc`、`plugin`、`mcp` 四个入口。
_Avoid_: 多合一程序、fat binary

**Blob**:
内容寻址的大对象；参数用 `$blob` 引用，结果用 `$blobPath` 交给宿主落盘，控制帧不携带内容。详见 `docs/plugin-blob.md`。
_Avoid_: 文件缓存、附件

**服务契约（Contract）**:
一个服务对外承诺的东西：它有哪些能力、别人怎么调用它（调用信封）、启动/停止/健康检查要满足什么、可能给出哪些失败类别。只要实现同一份契约，本机进程、组合、远程节点与内置实现就是同一种服务。
_Avoid_: 接口、API、插件规范

**调用（Invocation）**:
一次「请某个服务做某件事」：目标能力、参数、超时、预算，以及它带来的结果或失败类别。大内容不进调用信封，只传引用。一次调用在宿主内核里是一个调用作业（Call job）。
_Avoid_: 请求、request（那是协议层的报文）

**调用作业（Call job）**:
宿主内核跟踪的一次能力调用执行：拥有 id、owner、状态、等待预算、执行预算、取消以及结果或失败。同步调用只是「提交并等待」一个调用作业；等待窗口返回 running 后它继续存在，直到完成、执行预算到期或显式取消；结果交付后只保留元数据到 TTL。见 [ADR-0070](docs/adr/0070-call-jobs-and-wait-budget.md)。
_Avoid_: 后台任务（Agent UI / `jobs` 工具文案里的展示叫法，不是领域术语）、任务、job

**内部作业（Internal job）**:
宿主或插件为一次中间调用创建、不对模型暴露的调用作业；不跨 daemon 重启保留，结果保留到第一次 `job_wait` 或终态后 30 秒。
_Avoid_: 预取任务、后台任务

**持久化作业（Persisted job）**:
记录写入磁盘、跨 daemon 重启仍可按 id 查询结果的调用作业；与只存在于内存、交付后释放结果的临时调用作业相对。
_Avoid_: 常驻作业、后台任务

**等待预算（Wait budget）**:
调用方在一次调用上愿意等待的时间。到期时，没有 handle 的同步调用得到 Timeout 并终止工作；通过 job API 提交的调用得到 running 与 job id，工作继续执行。
_Avoid_: 超时、执行预算

**执行预算（Execution budget）**:
一次调用最多被允许执行的时间；缺省取 `default_timeout`，按服务契约的 `max_timeout` 夹取。只有执行预算到期或显式取消才终止调用作业。
_Avoid_: 超时（那是到点终止的失败，不是预算）、等待预算

**调用号（CallId）**:
svcd 收到一条管理请求时分配的进程内序号，从 1 起、重启归零。它出现在错误响应的 `error.data.call`、HTTP 失败的 `X-Request-Id` 头、MCP 失败结果的 `_meta["io.svcd/call"]`，以及这次请求写下的日志行（`call=7 ...`）里，用来把一次失败的安装或调用与日志对上。`Daemon` 每次 `tools/call` 也把它填进 `Invocation::trace`，所以槽的超时行与 hook 日志的起始行带同一个号。它不是幂等键，也不跨重启唯一：`svcd.log` 的 `starting` 行是归属边界。见 [ADR-0033](docs/adr/0033-a-call-number-names-one-request.md)。
_Avoid_: 请求 id（那是 JSON-RPC 的 `id`，由客户端决定）、trace id / span id（那是分布式追踪的词，本上下文没有采样、没有父子关系）、task id

**完成回调（ReplySink）**:
一次调用的结果交付：成功或失败都通过它一次性送出；调用入口只同步表达「没被尝试」的拒绝，不等待实现完成。
_Avoid_: 返回值、回调函数

**事件（Event）**:
一次调用期间、`done` 之前投递的进度或数据块（`EventKind` 为 `progress` / `data`）。它不替代结果：结果仍由 `Reply` 一次性交付。flow step 通过 `Wire::call` 的 `events` sink 接收，按 `(step, attempt)` 记进 run 记录（有界、可截断、记录路径永不判失败）；管理面仍用原控制通道的 progress 投影。step 声明的 `stream` 策略（collect/fold）可以把数据事件折成单值，超限或表达式错误按 step 失败处理（#524）。首批真实生产者是 `url.sse` / `url.ws`（#521）。见 [ADR-0013](docs/adr/0013-service-contract-interface.md)。
_Avoid_: 日志事件、流式回复（那是把无界流塞进 `Reply`；collect/fold 折成单值）

**宿主事件（Host event）**:
宿主状态变化或插件命名空间通知，由宿主或插件发布并通过事件总线广播给订阅者；它只作失效提示，不携带权威状态，也不替代调用期事件或 flow 事件。
_Avoid_: 事件（调用期 `EventKind`）、通知（插件 UI 通知）、消息、日志

**宿主事件总线（Host event bus）**:
宿主进程内面向宿主事件与插件事件的有界序列与订阅分发设施；不持久化、不做事件溯源，也不承载调用进度、flow 事件环或插件 UI 通知。
_Avoid_: 消息队列、事件溯源、事件环（feed ring）

**宿主事件订阅（Host event subscription）**:
插件进程向宿主登记、从此只接收匹配 topic 的宿主事件的状态；订阅随插件进程结束而失效，不跨重启持久化。
_Avoid_: 监听器、事件监听、推送通道、WebSocket 订阅

**内存预算（Memory budget）**:
svcd 每次启动从本机推导出的**进程峰值内存上限**：`auto` 取可用内存（打 25% 折扣）、容器 cgroup v2 额度、档位上限三者最小，再受 64 MiB 下限约束并向下量化到固定台阶；显式 `mem_budget_bytes` 写多少就是多少，只受档位上限约束，不做下限抬升与量化。与调用信封里的「调用预算」不是同一个词：调用预算是一次调用的时间与限流额度，内存预算属于整个进程。`MEM_LEVEL=low|middle|high` 只做 **edge 档**的天花板（128 MiB / 512 MiB / 8 GiB），pc/server 的上限换成运行时事实「可用内存 − 保留」（pc 留 25%、server 留 50%，provisional；见「容量模式」），它不再为任何单个键选默认值；`high` 是 8 GiB 而不是 2 GiB，因为 `auto` 是可用内存的 25%，2 GiB 的上限会让 ≥8 GiB 可用内存的机器上 `auto` 饱和、预算不再跟着机器走（ADR-0026 修订三）。显式尺寸也可以写成百分比：`mem_budget_percent = 1..100` 取同一个探测输入的份额，与 `mem_budget_bytes` 互斥。见 [ADR-0026](docs/adr/0026-the-memory-budget-is-the-truth.md)。
探测的每一项都可以被 `svcd.conf` 的 `probe_*` 键取代：写了的项以配置为准，且不再读 OS（`0` 表示未知）。
_Avoid_: 资源档位、MEM_LEVEL 档位、调用预算（那是另一件事）

**CPU 预算（CPU budget）**:
svcd 可占用本机 CPU 的比例，键是 `cpu_budget_percent`（0..100，默认 0 表示不设上限）。它是**活策略**，不是预留：>0 时先装内核硬限（Linux 写自己 cgroup v2 的 `cpu.max`，Windows 给自己建带 CPU 速率控制的 job object），装不上就退回准入闸门——按 250 ms 采样自己的 CPU 时间做指数平均，超过目标就拒绝**新连接**（503 + `Retry-After`），在飞的请求照常跑完，掉到线下再放开。它只统计 svcd 进程自己的 CPU；插件子进程只在硬限生效时被一并限住。注意 90% 不是「90% 的容量」：该利用率下排队延迟约为空闲时的 9 倍。
_Avoid_: CPU 配额（那是 cgroup 的量）、限速（那是调用级别的）、线程数

**容量模式（Capacity mode）**:
pc/server 档的派生口径（ADR-0066 §2）：**固定预算下并发最大**。它不按 `workload` 分预算份额，只维护一张单列表，值取 `min(协议天花板, 预算对应值)`；连接数仍由最坏内存不变量反推。每连接成本有 80 KiB 的地板（`per = max(body + stream_buffer, 80 KiB)`），所以 `max_complete_body_bytes` 取 `80 KiB − stream_buffer`（streaming 64 KiB / interactive 72 KiB）——压得更小不会多出连接，只会缩小功能上限。`stream_buffer_bytes` 固定 8 KiB（interactive）/ 16 KiB（streaming），`blocking_threads` 按核数取（夹 2..32），`http_idle_timeout_secs` 60 / 120；`max_json_body_bytes` 与 `max_body_bytes` 仍按预算缩放，不随模式变化。实测见 [HTTP 并发基线](docs/perf/2026-12-11-http-concurrency-baseline.md)。
_Avoid_: 容量档、性能模式、自动调参（那是按运行期指标闭环，本词条是启动期确定性的派生）

**部署档（Deployment profile）**:
v4 运行期的档位：`edge` / `pc` / `server`，键是 `svcd.conf` 的 `profile`，未设（`auto`）时按内存预算推导（<256 MiB edge、<2 GiB pc、否则 server）。档位给出一组硬上限（见 [flow IR 与 runtime 规格](docs/specs/2026-12-07-flow-ir-and-runtime.md) §23.3）：**journal 的三个上限（`flow_journal_max_events` / `flow_journal_max_bytes` / `flow_journal_max_event_bytes`）与三个求值上限（`flow_eval_max_*`）**写超的值被夹取并在启动报告里记 `profile-cap`；文档的 `contract.limits` 超上限、或 `contract.requirements` 要求档位不保证的能力时，加载期拒绝（错误码 `flow.limit.*` / `flow.requirement.*`）。它决定预算策略与派生表（edge 用 `MEM_LEVEL` 夹预算、走三列形状表；pc/server 用「可用内存 − 保留」、走容量模式），也负责 flow 上限，但不是本机探测结果——代码里那个叫 `resources::ResourceProfile`，本词条对应的类型是 `profile::DeploymentProfile`。数值按 #747 的实测校准（`docs/perf/2026-12-09-flow-profile-budgets.md`），求值预算在 #826 按 aggregate 样例补校（pc 档 200 000 项 / 5 000 000 步）；节点数与递归深度在加载/运行期强制（#815），journal 字节是磁盘预算。
_Avoid_: 内存预算（两回事）、资源档位

**负载形状（Workload shape）**:
`tiny | interactive | streaming`，只对 **edge 档**成立：决定内存预算怎么花（并发份额、单体份额、流与在途份额），不决定花多少。默认由量化后的预算推导（< 512 MiB → tiny、< 2 GiB → interactive、否则 streaming），`svcd.conf` 的 `workload` 可以显式覆盖；状态里标明它是「推导得到」还是「人工指定」。在 pc/server 上它不是形状而是**模式**（见「容量模式」），只有 `streaming` / `interactive` 两档，自动推导默认 `interactive`，`tiny` 按 `interactive` 派生并记一条 `workload-mode` 覆盖说明。形状在收缩之后仍保持区分：连接数不再是份额，而是按不变量剩下的余量反推，所以**单体越小、同样预算放下的连接越多**（tiny 最多，interactive 单体最大），streaming 用更小的单体换更多长连接。
_Avoid_: 资源档位、模式、profile

**派生覆盖说明（Override note）**:
一次启动中被改写的配置项，结构固定为 `{ 键, 配置值, 生效值, 原因 }`；原因是枚举：高于上界 / 低于下限 / 不变量收缩 / 被编译期上限夹住（`build-cap`）/ 被部署档上限夹住（`profile-cap`）/ 被 pc/server 的保留量夹住（`memory-limit`）/ `workload` 在 pc/server 上折成 interactive（`workload-mode`）。随派生一次产生、不可变，启动日志在日志初始化之后逐条输出，`svc status --resources` 暴露上一次启动的清单。
_Avoid_: 告警、警告（那些是运行期事件）、错误

**最坏内存不变量（Worst-case invariant）**:
`worst_case(形状, 预算) ≤ 内存预算`：常驻基线 + 线程数 × 线程栈 + 连接数 ×（单体驻留 + 流缓冲）+ 流数 × 流缓冲 + 在途字节 + 队列深度 × 帧上限，按各项可以同时发生的最坏情况叠加。不满足时按「缩单体驻留 → 缩并发（下限 8）→ 拒绝启动」处理，每一步都产生覆盖说明。
_Avoid_: 内存估算、容量模型、OOM 防护

**失败类别（Failure class）**:
一次调用失败的种类，至少区分「暂不可用（可重试）」「永久失败」「依赖缺失」「预算或限流」「被取消」。编排据此决定重试、跳过还是中止；各个对外面据此投影成状态码或退出码。
_Avoid_: 错误码、错误信息、异常

**人工闸门（Human gate）**:
`task` 节点的 `policy.gate: true`：派发该节点之前整条 run 进入 `paused(gate)`，控制面 `flow.runs.approve <run> <wait_id>` 批准后对该节点持续有效。暂停不占 `flow_max_runs` 名额；daemon 重启时暂停中的 run 保持暂停。暂停只停新派发，已派发的调用让其结算完。见 [ADR-0061](docs/adr/0061-human-wait-and-recovery.md)。
_Avoid_: 审批流、审批节点、断点

**暂停（Paused）**:
run 的一种状态，`pause_reason` 区分 `gate` / `wait_input` / `wait` / `interrupted` / `manual` / `journal_limit`。不同原因走不同入口恢复：gate 用 `flow.runs.approve`，human/wait 用 `flow.runs.submit` / `flow.runs.signal`，interrupted 用 `flow.runs.recover`，manual 用 `flow.runs.continue`，journal_limit 用 `flow.runs.compact`（`flow.runs.continue` 等价于 compact+continue）。`wait` 暂停的 `run.paused.signal_schema` 由引擎从文档里对 `/nodes/<wait 节点>/out/...` 的引用推导（#828），控制台据此渲染 payload 表单。见 [ADR-0061](docs/adr/0061-human-wait-and-recovery.md) 与 [ADR-0065](docs/adr/0065-flow-control-plane-runtime.md)。
_Avoid_: 挂起、阻塞、等待队列

**失败节点重试（Retry from failed node）**:
`failed` run 的操作员恢复入口 `flow.runs.retry`（#829）：从选中的**顶层**失败节点继续同一条 run，沿顶层图出边可达的下游节点重置为 `pending` 后重新派发，已成功节点保持 seed 不重跑；投影把 `run.retried` 写成 `failed → running` 并清掉 error/finished_at。嵌套 loop/region 内的节点暂不支持（事件 id 带前缀，明确拒绝）。
_Avoid_: 重启 run（那是新 run）、recover（那是 interrupted 裁决）

**操作员暂停（Manual pause，v4）**:
操作员经控制方法 `flow.runs.pause`（HTTP `POST /api/v1/runs/{id}/pause`）把一条 `running` 的 run 停成 `paused(manual)`：只停新派发，已派发的调用继续收尾，暂停在下一个派发边界生效且只写一次 `run.paused`。只有 `paused(manual)` 的 run 能被 `flow.runs.continue`（HTTP `POST /api/v1/runs/{id}/continue`）继续；其它暂停原因走各自入口，其它状态 409。继续写 `run.resumed` 并从暂停处恢复派发，已完成节点不重跑。暂停/继续都是异步接受（202），以 run 投影为准；daemon 重启后 manual 暂停保持 `paused`，仍可继续。子 run 共享同一个暂停令牌。
_Avoid_: 挂起、冻结、强杀

**等待令牌（wait_id，v4）**:
`human` / `wait` / gate 每次暂停发的一次性令牌：`<node>#<attempt>`，gate 是 `<node>#gate`。提交/批准/信号按它幂等：首次获胜，已关闭的令牌返回当前视图，未知令牌拒绝 `stale_wait`。
_Avoid_: 任务 id、审批码

**恢复裁决（Recovery decision，v4）**:
`paused(interrupted)` 里操作员对未知 in-flight 节点的 `retry` / `fail` / `success`：retry 保留 attempts 重新派发，fail 结算为失败，success 必须带显式 output。还有不安全节点没裁决时 run 保持暂停，全部裁决完自动继续（[ADR-0061](docs/adr/0061-human-wait-and-recovery.md)）。
_Avoid_: 重试按钮、强制成功

**帧坐标（Frame，v4）**:
`map` 的 item、`loop` 的 round、`recursion` 的 round/depth 写进事件 id 前缀（`loop#2/ask`）；恢复时每个帧只播种自己的已结算节点，`loop`/`recursion` 的 state/measure 从帧输出重新推导，不重跑已完成的轮次（[ADR-0062](docs/adr/0062-frame-coordinates-and-child-pause.md)）。
_Avoid_: 轮次号、上下文快照

**子 run 暂停（Child pause，v4）**:
子 run 停进 `paused` 时父 run 的 `run.paused` 带 `child_run` 与 `child_wait_id`：提交/批准/信号/裁决路由到子 run，子 run 终态后父 run 用同一个 child run 继续；父取消级联取消子 run。父 run 恢复时 `children` 映射记住父节点 attempt 与 child run，避免重开一条新的。
_Avoid_: 父暂停复制、子 run 代理

**worker 释放（Worker release）**:
部署层可以杀掉执行 run 的进程、按需再唤起一个新的。释放判定在 `flow::worker::release`：终态与暂停（含 `interrupted`）安全，`parked` 也安全（图线程已退出，WorkUnit/Attempt/pending Request 都在 journal；活跃 Attempt 的 lease 在进程重启后按 `attempt.lease_lost` + 重试/recovery 策略处理，不会静默丢失或重跑非幂等写），`running` / `queued` 不安全——在飞调用的裁决属于恢复策略（ADR-0061 的 effect/idempotent 分流），释放不替它裁决，也不静默丢。唤起不新增状态机：打开 journal、从暂停或未决处继续，就是 daemon 重启的同一条恢复路径。平台侧只通过 `WorkerHost` 注入；单机部署用 `flow::worker::Standalone`，断网、无账号也能释放与唤起，本仓库不含平台代理与空闲计时器。单实现 seam 的例外说明见 [ADR-0064](docs/adr/0064-worker-release-wake-seam.md)。
_Avoid_: 关闭、重启（那是进程生命周期）、空闲调度（seam 不做调度）

**根 run（Root run）**:
没有父 run 的 run：手动起跑或触发器起跑。只有根 run 计入 `flow_max_runs`；`subflow` 节点产生的子 run 不占这条名额。
_Avoid_: 顶层 run、主 run

**子流（Subflow）**:
`subflow` 节点用同一份 `uses`/绑定机制起另一条 flow：它不是注册表里的服务，子 run 有独立的 journal 与暂停令牌，记录里用 `parent_run`/`parent_step`/`parent_attempt` 等坐标指回父；父取消或父节点超时会级联取消子 run。详见 [docs/flow-subflows.md](docs/flow-subflows.md)。
_Avoid_: 子图、内联子流程、嵌套 flow 语法

**子运行（Child run）**:
被父 run 的 `subflow` 节点调起来的 run。终态与父节点的关系见 [docs/flow-subflows.md](docs/flow-subflows.md) 的失败表；子 run 被取消不反推父 run 状态。子 run 不计入 `flow_max_runs`；调用链静态深度上限 8 见 [ADR-0044](docs/adr/0044-subflow-admission-and-depth.md)。
_Avoid_: 子任务、子作业

**节点缓存（Node cache）**:
`task` 节点的 `policy.cache.ttl_ms`：只读、无 stream 的调用按 (uses, 解析后的输入, 绑定) 复用输出；写能力在加载期拒绝，`region` / `stream` 不能与 cache 同用。进程内缓存，条目随 run 结束释放。
_Avoid_: 记忆化、结果缓存、预计算

**journal（运行日志）**:
每条 run 一个或多个 append-only 事件段 `<data>/run/flow/<id>.journal.<first_seq>.jsonl`，加 `<id>.journal.meta` 与 `<id>.snapshot.<seq>.json`；节点/run 输出超过内联上限时走 blob，journal 只存 `sha256:` 引用与 preview。它是 run 的权威状态：启动时从 journal 恢复，控制面与控制台只是投影（ADR-0055 / ADR-0065）。删除/清空运行数据时 journal、起跑文档快照与 `<run>/blobs/` 一起删；blob 归属 run 目录，不做跨 run GC（run 内的输出保留/prune 见「输出保留 / prune」）。
_Avoid_: 日志（`flows.log` 是审计线）、checkpoint

**blob 投影（Blob projection）**:
`node.succeeded` / `run.succeeded` 的输出序列化后超过 `flow_output_inline_bytes`（默认 8 KiB，0 = 一律 blob）时，完整值写 `<data>/run/flow/<run>/blobs/<sha256 hex>`，事件与 `RunView` 只留 `blob: {id, bytes}` + 前 8 KiB `preview`；未超限仍内联成 `output`。完整值按需从 `GET /api/v1/runs/{id}/blobs/{digest}` 读取；恢复/子流续跑从 blob 读回完整值，读不到按 `journal_corrupt` 失败（不拿 preview 顶替）。见 [ADR-0065](docs/adr/0065-flow-control-plane-runtime.md) §12。
_Avoid_: 截断输出、把 preview 当完整值

**输出保留 / prune（Output retention / prune）**:
按 `flow_retention*` 三个全局策略释放已结算输出 blob 的机制（#801 / #816）：成功迭代构造到边界按 `flow_retention_loop_items`（`failed` 默认，与 v1 一致 / `all` / `none`）处理每个 item 的 node 输出——map 每项、loop 每轮、recursion 的 iterate 每轮与 recurse 每帧都算一个 item（`item` 记帧序号，recurse 从 0 开始）；run 终态按 `flow_retention_step_output`（`keep` 默认 / `drop`）处理 node 输出；run 最终输出永远保留，失败/中止的构造不 prune；迭代边界的顺序是「包装节点结算 → prune → 上限判定」，journal 上限暂停后 compact 恢复不漏 prune，崩溃重放也不会把已释放 item seed 成 Null。只做**逻辑删除**：写一条 `output.pruned{scope, node, item, blob, reason}` 审计事件，历史事件与 journal 原样保留；视图清 `blob`、保留 `preview` 并标 `pruned`，被删的 blob 端点返回 404；控制台只画保留下来的 preview（可展开「查看保留的输出」），没有 preview 时才显示「输出已按保留策略删除」。blob 文件由按 run 的引用扫描回收：同一 digest 还被别的节点或 run 输出引用时不删。`flow_retention = off` 时完全不 prune。见 [ADR-0065](docs/adr/0065-flow-control-plane-runtime.md) §14。
_Avoid_: 物理删除历史事件、按 digest 出现与否判活、跨 run GC

**恢复（Recovery）**:
重启后**同一条 run 继续**：run id 不变，journal 续写；`queued` 重新入队、`paused` 恢复等待、`running` 的未知节点写成 `paused(interrupted)` 等操作员裁决（`flow.runs.recover`）。重启不把带 journal 的 run 标 failed。
_Avoid_: resume、重连、重启

**失败策略（Failure policy）**:
节点公共字段 `on_error`：`fail`（默认）让失败沿边与 run 终态传播；`continue` 仍把节点记为 Failed、输出缺席，但**不再让 run 因此失败**（`partial` 为 true）。`region` 的 `max_failures` 是同一策略在 item 级的形态：容忍的失败在输出里占 null 位，超过上限才让 region 失败（[ADR-0045](docs/adr/0045-failure-authority-is-on-error.md)）。
_Avoid_: 忽略错误、吞异常、可选节点

**重试（Retry）**:
对可重试失败类别的有限重放。资格由类别决定（`Retry::Never` 不重放），安全门强制（只有 `Read` 或幂等写才自动重试）；次数与退避来自节点的 `policy.retry`（`attempts` / `backoff_ms`），stream 调用默认 1 次。每次重试都算一次 `attempts`。
_Avoid_: 自动恢复、补偿、重排

**健康（Health）**:
一个服务可被使用的程度：活着（进程在）、就绪（能接受调用）、降级（能接受调用，但实现层已经报过失败）、死亡。健康是**服务级**的，不逐能力统计。
_Avoid_: 状态（那指状态机核的六态）、存活（那只说明进程在）

**能力（Capability）**:
服务拥有的一项可调用操作；在 MCP 工具面上以 `<serviceId>.<capability>` 暴露。
_Avoid_: 工具、方法、action

**能力面（Capability surface）**:
一个服务在 MCP 工具面上的可见能力集合；死的只有 start，活的加上 manifest 能力。
_Avoid_: 工具列表、API

**钩子能力（Hook capability）**:
一个能力由**一次短命动作**作答，而不是协议通道：宿主每次收到 `tools/call` 就起一个进程，参数写 stdin，stdout 就是这次调用的文本结果（与通道那侧 handler 的 stdout 同形）。没有通道的包（`exec.ready` = `exec` / `port`）必须为每个能力声明它；`tool` 包可以在有通道的同时为**部分**能力声明它（#624），其余有通道的包仍不许混用。它补的是与 `lifecycle.started` 同一类的位置：`started` 是「有一个窗口要跑一次性动作」，钩子能力是「有一次调用要跑一次性动作」。
_Avoid_: 无通道能力、一次性能力（那指 oneshot 服务）、RPC 钩子

**Era（协议代）**:
MCP 客户端与服务器使用的协议形态：modern 用 `2026-07-28` 的每请求 `_meta`，legacy 用 `initialize` 握手（`2025-11-25` 及以前），dual-era 两者都支持。
_Avoid_: 版本（具体版本号是日期；Era 是协议形态）

**Streamable HTTP**:
MCP 的 HTTP 传输：单个 `POST /mcp` 端点，每个请求独立、无 session；普通请求返回一个 JSON，带 progress token 的 `tools/call` 用 SSE 逐条返回进度，最终结果仍是同一流里的最后一条 message。
_Avoid_: HTTP MCP server、SSE 传输（SSE 只属于流式 `tools/call`，不是整个传输）

**启动（Start）**:
让一个死服务进入 ready 的准入动作；死服务在可调用面上唯一暴露的能力。
_Avoid_: 拉起、boot、run

**注册表（Registry）**:
svcd 持有的唯一服务清单；`svc list` 与 MCP 工具面里的服务部分都从它投影（`svcd.*` 管理工具来自控制方法表，不是注册表）。
_Avoid_: 服务表、清单、catalog

**状态机核（Machine）**:
6 态纯核；只接收带 pid 的事件、产出动作，不碰进程、时钟或 IO。由监督槽执行动作，并把它的运行事实投影成运行面（跨层不传时钟）。
_Avoid_: supervisor、状态机（不带「核」）

**运行面（Live）**:
一个服务此刻由监督决定的运行事实：六态、进程、失败与重启相关的读数。它是状态投影的运行期输入。**运行中/已停止只描述服务载体**；工具没有生命周期，一次工具调用只有在飞 / 完成 / 失败，不能说它「运行中」或「已停止」。
_Avoid_: 运行状态、运行态（那会与「运行态记录」的磁盘快照混起来）

**监督（Supervision）**:
daemon 里「一个服务从定义到运行到回收」的那一层：注册表、状态机核、监督槽、运行态记录与接管、对账、生命周期动作。它包含监督槽，但不等于监督槽；也不是「核心层」——那指的是整个上下文，也不是「Core 服务」——那是一种服务类型。
_Avoid_: core、核心模块、核心层（那指整个上下文）

**运行载体（Carrier）**:
一个服务运行资源的唯一所有者：监督槽（`exec`）或 launcher（`impl_ref`）。工具型包是例外：它保留 `exec` 供一次性调用，但没有运行资源。两者皆无的服务仍被监督与展示，但不可调用。
_Avoid_: 实现、后端、调用载体

**调用载体（Call carrier）**:
一次能力调用由谁作答：服务通道（slot）/ 一次性 hook / launcher / 无。按一次调用定义，不是按包定义；双模式包的同一个能力可能有两条路径，选哪条由调用入口和运行面共同决定。
_Avoid_: 运行载体（那描述服务的资源所有者）、模式（`modes` 是清单声明）

**监督槽（Slot）**:
一个被监督服务的运行时载体：状态机核 + 子进程 + stdio 管线 + 定时器。
_Avoid_: 实例、worker

**时刻（Now）**:
一个瞬间的两个表示：监督进程启动以来的单调毫秒，和与之对应的 epoch 时间（整秒 `epoch_secs` 加亚秒余量 `epoch_frac_ms`）。它们总是由同一次读取产生，此后只做纯换算；换算成 epoch 秒时只在最后取整一次。
_Avoid_: 时间戳（只说了其中一半）、timestamp、SystemTime

**时钟（Clock）**:
监督进程里「现在」的唯一来源；启动时建一次，之后只有一个动作：给出当前时刻。
_Avoid_: 时间源、系统时钟、timer

**定时器（Timer）**:
监督循环里按截止时刻触发的事：目录重扫、临时文件清理、重启退避、启动/停止/关机的预算、接管宽限。它只决定「到点做什么」，自己不看表。
_Avoid_: 心跳、轮询、ticker、cron

**接线（Wire）**:
把字节变成消息、把消息变成字节的那一层：帧、消息信封、插件 stdio、raw 与通道。只做编解码与连接，不做路由、不认识领域概念；因为它被多个对外面共用，所以不归任何一个面。
_Avoid_: 协议栈、通信层、protoc

**线格式（Wire format）**:
一条接线上字节的布局约定（行帧、长度帧、二进制帧）；一条接线只有一种线格式。它和「协议代（Era）」不是一回事：Era 说的是消息形态，线格式说的是字节布局。
_Avoid_: 协议（半个词已被 Era 占用）、格式

**服务器（Server）**:
一个协议的会话层：监听、握手、连接生命周期与传输契约（分帧、流式、协议代、进度事件）。它把连接上的每个请求交给对应的对外面，自己不认识任何领域概念；新增一个协议就是新增一个服务器加一组对外面，不改别的服务器。
_Avoid_: 引擎、监听器、endpoint

**对外面（Face）**:
一个协议面对外暴露的端点与投影：它把领域概念与能力面映射成该协议的请求/响应，自己不持有资源、不拥有连接。服务器（server）建立连接，对外面解释连接上的每个请求。
_Avoid_: UI、界面层、接口层

**值投影（Value projection）**:
把一个领域值变成面中立值形状的纯函数，归内核；`Status` 是现成的例子。
_Avoid_: 视图模型、DTO

**协议投影（Protocol projection）**:
把面中立值变成某个协议报文的函数，归该对外面；各面的 envelope 与协议字段属于它。
_Avoid_: 编码、格式化

**请求交接（Request handover）**:
服务器把「已解析的请求 + 恰好一次完成槽」交给对外面，自己保留连接、缓冲、deadline 与背压；对外面用内存响应或 sans-IO stream handler 作答，不接触 socket。见 [ADR-0016](docs/adr/0016-s4-request-handover.md)。
_Avoid_: 接管、takeover、handler 调用

**服务器循环（Server loop）**:
拥有 HTTP listener、所有连接、pending 表、blocking 完成与 stream driver 的那个单线程循环（`server/http/engine.rs` + `server.rs`）。Unix 用 `poll(2)`、Windows 用 `WSAPoll`（ADR-0027）；连接是 wait set 条目而不是线程，唤醒走 `platform::host::wake_pipe`。控制通道在 Unix 并进同一个 wait set，在 Windows 留在自己的命名管道线程；MCP SSE 在 Windows 交接给一条受 `max_streams` 约束的线程。
_Avoid_: 用 reactor 指这个循环（reactor 专指插件 stdio 反应器）、HTTP 线程池

**插件 stdio 反应器（Plugin stdio reactor）**:
拥有插件管道的那个 wait 集：通知型插件的 stdout/stderr、exec 型插件的日志、协议 3 插件的 stdin/stdout/stderr 都由它读写，所以每个插件不自带线程。Unix 用 `poll(2)`，Windows 用 IOCP + overlapped 命名管道（ADR-0028）。它没有自己的线程——supervisor loop 在自己的循环里驱动它（`Reactor::poll_once`），注册与唤醒走命令通道加中断（Unix self-pipe、Windows 完成包）。超时/背压由每条管道自己的队列决定，不是线程阻塞。反应器启动失败时才退回「每插件读写线程」的降级路径。
_Avoid_: IO 线程池、epoll 管理器、反应器线程

**raw 传输（Raw transport）**:
协议 3 插件与 UI 之间的二进制通道：插件 stdin/stdout 上是 `u32 长度 + u32 stream_id + payload` 帧，UI 侧是 `/plugin-ui/{id}/{token}/raw` 上的 binary WebSocket。stream 0 是 JSON-RPC、`0xFFFF_FFFF` 是控制流（`{"op":"close","stream":N}`，双向；订阅者断开与插件主动结束一条流都靠它通知对端），其余 stream 是数据流。daemon 只做 stream 映射、全局在途预算与失败分类，不解析 payload。两端都提供这条 WebSocket 桥，插件管道由插件 stdio 反应器驱动（Unix `poll(2)`、Windows IOCP，ADR-0028）。插件没声明协议 3 时 `/raw` 回 `503 raw_unavailable`；协议 3 插件本身仍能启动，只是没人能订阅。
_Avoid_: 二进制插件、直通 WebSocket

**重启策略（restart）**:
服务退出后怎么办的声明：`always`（任何退出都重启）、`on-failure`（仅失败退出重启，默认）、`never`（不重启，退出即 stopped）。它和 `enabled`（开机是否启动）是两个独立维度。
_Avoid_: 自启、enabled、看护策略

**started 钩子（Started hook）**:
spawn 达到 Ready 之后、服务报 `Running` 之前跑一次的生命周期动作（`lifecycle.started`）：必须退出，非零或超时即本次启动失败；每次 spawn（`svc start`、`svc restart`、崩溃重试）都重跑，所以必须幂等。它补的是 `start`（spawn 之前）与 `stop`（进程消失之后）之间的空窗口——网关类插件用它「等端口 → 装 nat 规则」，因此不再需要看护 shell。
_Avoid_: 启动后脚本、ready 钩子、ExecStartPost

**安装后动作（Post-install action）**:
安装或升级事务内、目标服务与组件实例可用之后按顺序执行的动作；`hooks.postInstall` 可以是单个脚本字符串或有序动作数组，元素只能是脚本动作或声明式能力调用。遇到第一个失败即停止并触发安装事务回滚；能力产生的数据副作用不回滚，动作必须幂等。见 [ADR-0073](docs/adr/0073-install-time-post-install-actions.md)。
_Avoid_: 安装脚本（那是整个安装计划）、生命周期 afterInstall、启动钩子（那是 started 钩子）

**安装后脚本（Post-install script）**:
`hooks.postInstall` 的脚本动作（原字符串形式等价于一个脚本动作），是包内可执行文件，受 `allow_hooks` 约束；在安装事务中与服务临时可用的同一时机执行，而不是页面加载时。见 [ADR-0073](docs/adr/0073-install-time-post-install-actions.md)。
_Avoid_: 应用初始化脚本（页面注入的旧兼容路径）、postInstall 钩子（会与能力调用混淆）

**安装后调用（Post-install call）**:
`hooks.postInstall` 的声明式动作 `{call, arguments}`：调用本次安装服务自己声明的能力（复合应用写 `<dep>.<cap>`），不需要 `allow_hooks`，不能调用其他插件或 `svcd.*`；宿主在调用前按服务契约校验。见 [ADR-0073](docs/adr/0073-install-time-post-install-actions.md)。
_Avoid_: 能力 hook（那是单次能力调用的进程载体）、跨插件调用、安装后脚本

**停止原因（Stop reason）**:
`stop` 动作拿到的 `SVCD_STOP_REASON`：`stop`（显式停 / restart 的停止半程）、`shutdown`（daemon 整体退出）、`crash`（进程非正常结束，含启动期崩溃）、`exit`（正常结束且不重启）、`start-failed`（start/started 动作失败或 spawn 失败）。原因由触发事件决定，不靠推断状态；`SVCD_LAST_EXIT` 只在 `crash` / `exit` 时是退出码，其余为 `none`。一个钩子按原因分支，替代「每个状态一个回调」。
_Avoid_: 退出原因、失败原因

**运行态记录（Runtime record）**:
`<data>/run/<id>.json`：一个服务上一次已知的状态、pid 与 pid starttime。写入时带 boot id，用于 daemon 重启后校验并接管存活进程；不是第二份状态真相，接管后仍以监督槽为准。
_Avoid_: 状态文件、pidfile、快照

**接管（Adoption）**:
新 daemon 通过运行态记录确认「进程是上一代的、还活着、没被 pid 复用」之后直接接回监督，而不是重启它。Windows 上由 Job Object 随 daemon 终止进程树，因此只接管「完成态」（无进程）；已经跑完的一次性服务在所有平台都从记录恢复，不重跑。
_Avoid_: 恢复、重启、重连

**一次性服务（One-shot / RemainAfterExit）**:
启动动作成功退出后效果仍然存在的服务（建隧道、挂载）。成功退出后保持 `running`、`pid` 为空；`svc start` 重跑，`svc stop` 只跑停止动作。core JSON 用 `remain_after_exit` 显式声明；drop-in shell 脚本在 `restart != always` 时沿用 shell 约定；插件 manifest 用顶层同名 `remain_after_exit`（默认 `false`），但只对无通道插件开放——`exec.ready` 为 `exec`/`port` 且不是 `ready: exec` + `protocol: 3`，并且不得声明 `lifecycle.started`。
_Avoid_: 守护脚本、短命服务

**工具型插件（Tool plugin）**:
清单声明 `modes: ["tool"]`（且不声明 `service`）的插件：宿主从不启动它的 `exec`，每次能力调用起一个短命进程作答，所以它**没有监督槽、没有服务状态**，也不出现在服务列表（`svc list` / `GET /api/v1/services` / 控制台快照）；`svc.start` / `svc.stop` 回 `not_a_service`。它的能力可以省略 `hook`，默认动作就是 `exec <capabilityName>`；`tools/list` 与 `flow.targets` 都收录它（后者用 `state: "tool"` 表示无运行态）。它的 `enabled` 不是自启，而是**是否允许被调用**的开关（安装默认启用），控制台显示为「已启用 / 已禁用」。它仍然是插件：`plugin.where`、卸载、升级、配置照常工作。与「一次性服务」是两个事实：后者是被监督的服务，有启动动作、完成态与停止动作，只是进程退出后状态保持 `running`。见 [ADR-0053](docs/adr/0053-packages-run-as-services-or-tools.md)。
_Avoid_: 一次性服务（那个有启动动作与完成态）、常驻服务、无状态服务

**双模式包（Dual-mode package）**:
清单同时声明 `modes: ["service", "tool"]` 的包：有监督槽和六态，但六态只描述**服务载体**；能力是否可按需调用是另一条派生属性，不由 `state` 推导。它的每个一次性能力必须显式声明 `hook`——不会用 `exec <capabilityName>` 为所有能力自动生成（那会把 `wireguard.up` 变成第二个守护进程）。服务停止时普通名字走 hook，服务运行时普通名字走通道；严格一次性用 `<id>.tool.<capability>`，服务不处于 `Stopped` 时它拒绝执行。
_Avoid_: 工具型插件（那只有 `tool`）、混合服务、双态插件

**按需可用（Tool-ready）**:
双模式包的一个派生属性：包已启用、能力声明了 hook、且服务载体处于 `Stopped`。`Starting` / `Stopping` / `Backoff` / `Failed` 都不算。它不写进 `state`；`state` 只放六态。
_Avoid_: 已停止（那是服务状态）、可用（太泛）

**启用（Enabled）**:
包的一个标记，不是运行状态：服务型包表示 daemon 启动时是否自动拉起（手动仍可启动）；工具型包表示是否允许被调用。两者都不能用「运行中 / 已停止」描述。
_Avoid_: 运行中、已停止、开启

**Hook 并发（Concurrent）**:
manifest 的 `concurrent`（默认 `true`）：同一包的两个 hook 进程能否同时存在。`false` 只表示共享文件或配置不安全，宿主对同一包串行并排队（排队计入调用预算）；它**不是**“不支持多进程”——每次调用仍然是一个短命进程。默认并行并不意味着无限：宿主的 hook 通道有自己的上限，`concurrent` 描述的是安全约束，不是吞吐承诺。
_Avoid_: 并发模式、线程数、worker 数

**通道对端（Channel peer）**:
一种服务形态：就绪后，调用方的话要说进它的 stdio 通道——通知型插件的 JSON-RPC，或 raw 传输的二进制帧。通道跟着进程走，进程退出通道就没了，所以对调用方来说它的「干净退出」不是完成，而是不可用。
_Avoid_: 长驻服务、后台服务、守护进程（daemon 专指 svcd）、有状态服务

**端口就绪（Port readiness）**:
第三种就绪语义（`exec.ready: "port"` + `exec.port`）：宿主在 `exec.probe_addr`（默认 `127.0.0.1`）上连一次，能建连才算 Ready。它比 `exec`（spawn 即就绪）强、比 `notify`（能答协议）弱：证明进程在 accept，不证明业务可用；只对 TCP 有效，UDP/QUIC 探不到。spawn 前宿主先试绑一次同一个地址，端口被别人占着就直接启动失败——否则探测会把别人的监听当成自己的。这是**探测不是保证**：预检与 connect 之间仍有 TOCTOU 窗口，别人的监听者恰好在这之间起来仍会被当成 Ready。
_Avoid_: 端口探活、健康检查（那是 status/probe 的事）

**能力值（Capability value）**:
一次调用在宿主内部携带的单个 JSON 值；插件清单的 `outputSchema` 描述它，而不是 wire 上的 MCP `result` 信封。MCP `tools/list` 投影它时，那一面描述的是 `structuredContent`。见 [ADR-0051](docs/adr/0051-plugin-reply-projection.md)。
_Avoid_: 把能力值叫成回复信封 / payload

**流（Flow）**:
`flow/2.0` 定义，存储在 `<data>/flows/<id>.json`：节点图、`uses` 绑定、契约与触发器。加载期校验并编译出 Plan；运行期每条 run 一条线程推进，journal 是权威。flow 不是注册表里的服务（ADR-0057 / ADR-0065）。
_Avoid_: 工作流、pipeline（英文可用 workflow）；复合服务（v1 的模型，已删除）

**节点（Node）**:
flow 图里的一项，`kind` 有 `task`（`uses` 调用）、`value`（只求值 `out`）、`region`（对数组/区域跑子图，含 loop）、`subflow`（跑另一条 flow）、`recursion`（受 `contract.recursion` 约束的自调用）、`human`（人工表单/闸门）、`wait`（等信号/超时）、`opaque`（编辑器保留未知节点）与 `activity`（durable activity，首期只允许根 run 顶层平铺图；见 ADR-0083）。节点公共字段是 `id` / `join` / `on_error` / `extensions`；`task` 另有 `in`/`out`/`policy`（timeout/retry/cache/gate/stream），`activity` 同样有 `uses`/`in`/`out`/`policy`（首期只支持 `timeout_secs` 与 `retry`）。
_Avoid_: 步骤、step（v1 的名字）、任务（`task` 只是其中一种 kind）

**WorkUnit（工作单元）**:
flow 中持久化的逻辑工作单元，构成 WorkUnit 树：一次 flow run 是根 WorkUnit，run 的节点或子流程对应子 WorkUnit；首期 durable activity 的节点实例是子 WorkUnit。WorkUnit 创建时固定 Revision、provider 版本、effect/idempotent、输入与 worker_context、retry/timeout 预算，状态只由 flow 修改：`queued` / `running` / `waiting` / `completed` / `failed` / `cancelled`。work 事件与 WorkView 和 run 共用同一份 journal。
_Avoid_: execution、job、把 `kind: task` 节点直接当成本词条所指的 WorkUnit

**Attempt（尝试）**:
Worker 对 WorkUnit 的一次有界执行，状态 `queued → leased → completed / needs_input / failed / cancelled`，cause 有 `initial` / `retry` / `answer` / `recovery`；每次租约带 session/lease/fence，`lease_lost` 是 failed 的错误类别。等待 Request 时 Attempt 已结束并释放 Worker；用户回答后、自动重试或恢复重试都创建新的 Attempt（新的 fence）继续同一 WorkUnit。Agent 的一次 turn 是一次 Attempt。
_Avoid_: 重试次数、执行记录、把 Agent session 当 Attempt

**Request（等待请求）**:
flow 中持久化的单个等待项；WorkUnit 等待人工输入时创建 RequestGroup，组内包含一个或多个 Request，kind 包括 `question`、`approval`、`gate`、`recovery`。Request 带稳定 id、schema、状态与回答；pending Request 是流程待办的唯一事实源。`recovery` 由 flow 在非幂等失败、租约丢失或活动超时时创建，只能由 operator 通过 `flow.requests.answer` 裁决 `retry` / `fail` / `mark_success`（显式 output）/ `cancel`。
_Avoid_: wait_id、WebXUI Decision、Agent pending interaction、待办记录

**RequestGroup（请求组）**:
一次原子提交对应的一组 Request；组内一次校验、一次提交、一起解决。WorkUnit 等待整组完成，提交后 flow 恢复其执行。
_Avoid_: 待办列表、表单副本

**WorkView（工作视图）**:
与 `RunView` 并列、由同一 run journal 投影的工作台账：WorkUnit、Attempt、RequestGroup、Request 与 creation_index。含 work 事件的 run snapshot 写 `{run, work}`（否则 compaction 会丢未终态工作）；`RunView`/控制帧只保留引用与有界摘要，不把完整 WorkView 塞进 1 MiB 列表帧。它是派生态，不是第二套权威存储；重启、Request 查询/回答与恢复都从 journal 重建。
_Avoid_: 第二份工作数据库、把 WorkView 当控制帧载荷

**Worker（执行 worker）**:
从 flow 领取 Attempt、执行 WorkUnit 的工作、上报结构化结果的执行者；Agent worker 执行 Agent turn，WebXUI 提供领域动作 worker。Worker 不拥有 WorkUnit 状态。
_Avoid_: worker 释放、后台任务、进程释放/唤起钩子

**Worker 控制面（`flow.worker.*`）**:
Worker 经 `svcd.call` 的保留服务 `flow` 调用 `worker.register/claim/heartbeat/finish`（完整方法名 `flow.worker.*`）；它不注册为服务表、管理工具或 flow target 目录，按插件 principal 授权且 provider 必须等于插件 id。session 是启动代次内的临时会话，daemon 重启全部失效；`claim` 按 provider 槽（`flow_worker_slots`，默认 4）授予 lease/fence，不再比较 provider 精确版本（ADR-0085）；`heartbeat` 本身只延长内存租约并返回 `cancel_requested`，不写 journal，但调用前会先结算已过期租约/超时（结算才写 `attempt.lease_lost` / `attempt.finished` 与重试/恢复事件）；`finish` 只有 session/lease/fence 匹配才在回复前原子写 `attempt.finished`（`needs_input` 可带 question/approval/gate RequestGroup），相同 fence/payload 重复 finish 幂等。Worker 只上报结果，不拥有 WorkUnit 状态。
_Avoid_: 把 Worker 控制面注册成 `svcd.*` 工具、把进程释放/唤起 seam 当作 Worker 协议

**Request API（`flow.requests.*`）**:
`flow.requests.list` / `get` / `answer` 是全局查询与回答入口：operator 走控制通道（HTTP/CLI/MCP/WebXUI 入口留后续票），Worker 插件经保留服务 `flow` 只能查询/回答自己 provider 的 WorkUnit；`recovery` 组只能由 operator 裁决。索引由 work-bearing journal 重建，不落第二套持久状态；`answer` 以 `submission_id` 幂等、整组一次校验/一次 commit，迟到与不一致答案拒绝。
_Avoid_: 用 `wait_id` 表达新 Request、把 Request 查询做成独立数据库

**托管 Agent 会话（Managed Agent session）**:
由某个 Agent WorkUnit 独占、只用于该 WorkUnit 的后台 Agent 会话；跨该 WorkUnit 的多个 Attempt 复用，从不切换用户的 active 会话，终态后保留 transcript。
_Avoid_: 当前会话、用户聊天会话

**Prompt 资源（Prompt asset）**:
插件 SPK 内的只读 prompt 文件，位于 `payload/prompts/<name>.md`（源码位于插件 `package/payload/prompts/<name>.md`），按插件 id + prompt 文件名解析；内容随插件版本发布，WorkUnit 创建时固定插件版本与 prompt hash。
_Avoid_: flow 内联提示词、prompt 管理服务

**能力绑定（Capability binding）**:
`flow/2.0` 里把 `task.uses`（`<capability>@<major>`）解析到具体 provider 的清单：`{"<capability>@<major>": {"provider": "<provider id>"}}`。run 起点一次解析、写进 `run.bound`，飞行中不替换；缺失绑定或 provider 未注册就明确失败，不落默认 provider。P5 之前不做 fallback，免费实现不会静默换成付费。见 [ADR-0058](docs/adr/0058-capability-router.md)。
_Avoid_: target、服务 id（v1 的 `<service>.<capability>` 是另一套）

**`uses`（能力引用）**:
`task.uses` 的字符串 `<capability>@<major>`，例如 `file.read@0`。内置能力在契约里是裸能力名（`read`）；编辑器按 `<service>.<capability>` 生成（`file.read`），运行时两种写法都接受，宿主按 provider id 把 `<service>.` 前缀归一掉（`file.read` → `read`），前缀与 provider 不符时原样保留、由契约检查报错。版本段是主版本，在 run 起点/绑定解析时必须与 provider 契约版本的主版本匹配；已绑定 run 不会因 provider 后续版本变化重新按精确版本拒绝（ADR-0085）。
_Avoid_: 把 `<service>.<capability>` 当成唯一写法、把裸能力名当成另一个字段

**能力路由（Capability router）**:
v4 执行引擎里「`uses` → provider 调用」的那层：run 起点解析绑定，派发时按节点策略执行 timeout/retry/cache/stream，并在派发前过 effect/idempotency 安全门（只有只读或幂等写自动重试）。策略口径见 [ADR-0058](docs/adr/0058-capability-router.md)。
_Avoid_: 调度器（边/join 是 scheduler 的事）

**编辑器布局（Layout）**:
flow 定义顶层的可选 `layout`，保存节点位置与端点；只用于编辑器展示，不是 `flow` 段的一部分。engine 与 journal 的 binding 都不读它，所以移动节点不会让已有 run 的持久状态失效。
_Avoid_: 把 layout 放进 `flow` 段、把布局当语义

**定义版本（Revision）**:
`GET /api/v1/flows/{id}/definition` 返回的整份文档内容哈希（`sha256:...`），用于 `If-Match`。替换已有流时必须带当前 revision；新建可以省略。见 #626。
_Avoid_: ETag、版本号（`version` 是定义里的作者版本，不是这个）

**定义改名（Rename）**:
改 flow 的 id 是原地改名，不是新建：`flow.def.rename` / `POST /api/v1/flows/{id}/rename` 先把新 id 的定义写成功、再删旧文件（删除失败回滚新文件），`<id>.config.json` 与触发器开关跟着搬过去；目标 id 已存在时 409，改名不替代删除。已有 run 的 journal 记的是起跑时的 id，不随改名搬。编辑器在文档上记住打开时的 id（`loadedId`），保存时与当前 id 不同就走改名。
_Avoid_: 把改 id 当新建、改完再删旧的（中间态里会出现两条 flow）

**调用方数据目录（Caller data directory）**:
builtin `file` / `script` 在没有配置时的默认根：流调用是 `<data>/flows/<flowId>/data`，插件调用是 `<data>/plugins/<pluginId>/data`（插件→builtin 反向调用尚未开放）。首次调用时创建，删除流或卸载插件不清理。外部调用（MCP / CLI / API）没有这个目录，只有 `<data>/temp` 与 `file_roots` / `script_allow` 的追加项。`script.run` 的 stdout/stderr 捕获文件固定写 `<data>/temp/script/.svcd-script-<pid>-<seq>.<out|err>`，调用结束即删；`temp_retention_secs` 的回收跳过这个子目录（在途捕获不能被删），宿主被外部终止留下的由下次启动清扫（只删其它 pid 的文件）。
_Avoid_: 工作目录（那是 `script.run` 的 cwd）、沙箱根

**编辑器模型（Editor model）**:
v4 编辑器的唯一数据模型：直接持有磁盘上的 `flow/2.0` 文档（`graph.nodes/edges`、`uses`、`layout`），没有 v1 的步骤文档或第二套内部结构。`toJSON()` 可保存，`contentJSON()` 去掉 `layout`/`meta`/`extensions`（与内容哈希一致）。见 [ADR-0059](docs/adr/0059-editor-model-and-mapping-layer.md)。
_Avoid_: 编辑器状态、第二套 schema

**参数映射数据层（Mapping layer）**:
v4 编辑器里处理 `in`/`out`/`when` 值的纯数据层：构造字段选择、常量、表达式、默认值，并按目标 schema 做类型/必填校验；映射值就是 IR 里的 JSON，不引入第二种序列化。见 [ADR-0059](docs/adr/0059-editor-model-and-mapping-layer.md)。
_Avoid_: 绑定（binding 是 `uses` → provider 的解析）、模板

**映射（Mapping）**:
用值文法构造的输入/输出对象；引用写作 `{"$from": "<RFC 6901 JSON Pointer>"}`，根是 `/input`、`/params`、`/const`、`/nodes/<id>/out`，输出映射另有 `/reply`，见「参数映射数据层」。`$map` / `$filter` 在数组上逐项求值；`/item` 与 `/index` 只在逐项表达式里可见（`$map`、`$filter`、`$reduce.each`、region 的 filter/input），`/acc` 只在 `$reduce.each` 与 `stream.fold` 里可见。`$flatten` 把「数组的数组」拍平一层（元素必须是数组，不是就失败）；`$concat` 拼接字符串，`$join` 用分隔符连接字符串数组，`$reduce` 对数组折叠（`/acc` 可见，每轮 acc ≤1 MiB）；三者与全部算子的形状/失败码见 [docs/flow-expressions.md](docs/flow-expressions.md)。
_Avoid_: 模板、绑定

**运行（Run）**:
一条 flow 的一次执行，身份是 `run_id`；状态 queued → running → paused（gate / wait_input / wait / interrupted / manual / journal_limit）→ succeeded / failed / cancelled，含 durable activity 的 run 还会进入非终态 `parked`（图线程已退出，等 Worker/Request，不占 `flow_max_runs`，没有 `pause_reason`/`wait_id`）。暂停原因决定恢复入口：gate 用 `flow.runs.approve`，interrupted 用 `flow.runs.recover`，manual 用 `flow.runs.continue`，journal_limit 用 `flow.runs.compact`。run 的权威状态在 journal 里，控制面投影出 `RunView`；durable work 由同一 journal 的 `WorkView` 投影，`flow.worker.*`/`flow.requests.*` 驱动其状态迁移。
_Avoid_: 任务、job、实例

**运行记录（Run record）**:
控制面从 journal 投影出的 `RunView`：run 状态、暂停原因/节点、`bindings`、节点状态与输出、错误与时间。`GET /api/v1/runs` 返回列表，`GET /api/v1/runs/{id}` 返回单条；删除/清空运行数据删的是 journal、起跑文档快照与 blob，不是另一份记录文件。
_Avoid_: 日志（`flows.log` 是审计线）、checkpoint

**停泊（Parked）**:
`RunStatus::Parked`：含 activity 节点的根 run 在等待 Worker 或 pending Request 时的非终态。引擎写 `run.parked` 后图线程退出，run 不占 `flow_max_runs` 并发名额；它没有 `pause_reason` / `wait_id`，不与旧 `paused(interrupted)` 恢复路径混用。自动重试/超时/租约丢失/recovery、取消与重启语义见 [docs/flow-semantics.md](docs/flow-semantics.md) §4.2 与 ADR-0083。
_Avoid_: 把 parked 当 paused、旧 `wait_id` 等待或终态

**触发器（Trigger）**:
`interface.triggers` 里一条调度规则，两种 `kind`：`schedule`（`cron` 是 6 段「秒 分 时 日 月 周」，`tz` 只接受固定偏移 `+HH:MM` / `-HH:MM`，缺省 UTC）与 `interval`（`every_secs` 取 1..=604800，不声明 `tz` / `cron`，按触发时刻起算一个完整周期）。daemon 每 30 秒或定义变更后重扫，到点起 run；触发没有调用方，所以每条 `uses` 必须恰好有一个 provider 声明该能力且契约主版本匹配，否则拒绝本次触发；停机期间错过的不补跑。cron 解析器是系统级能力（`platform::cron`）。见 [ADR-0065](docs/adr/0065-flow-control-plane-runtime.md)。
_Avoid_: 定时任务；把 `cron` 当 kind（v4 里 `cron` 只是 `schedule` 的表达式字段）；调度（调度是执行动作）

**触发器开关（armed）**:
每条 flow 的旁路配置 `<data>/flows/<id>.config.json` 里的 `triggers_armed`：文件不存在 = 启用。停用只影响触发器（调度器重扫时跳过这条 flow，已武装的触发被移除），手动 `POST /api/v1/runs` 不受影响；重新启用后按当前时刻重新武装，停机期间错过的不补跑。`GET /api/v1/flows` 的 roster 行上的 `armed` 就是它；`flow.def.arm` / `PUT /api/v1/flows/{id}/armed` 写配置文件。定义与配置分文件保存，保存定义不会把开关冲回默认值。见 [ADR-0065](docs/adr/0065-flow-control-plane-runtime.md) §11。
_Avoid_: enabled（那是服务启停）、暂停（那是 run 的状态）

**编排日志（flows.log）**:
v4 运行时独占写入的审计线文件 `<logs>/flows.log`：每行 `<stamp> <LEVEL> <source> <message>`（ADR-0022），source 固定 `flows`，记录 run 起点（flow/run/trigger）、暂停/继续/取消/恢复被接受、触发开火与跳过、恢复跳过与 worker 起不来。`GET /api/v1/flows/logs?lines=&level=` 复用平台日志的 tail 与级别过滤；`DELETE /api/v1/flows/logs` 走 v4 sink 的清空（先关句柄再删，Windows 上不会写进已删除的 inode）。打开失败是 fail-open，只记平台 warn。见 [ADR-0065](docs/adr/0065-flow-control-plane-runtime.md) §9。
_Avoid_: 运行记录（journal 的投影）、svcd.log

**放置（Placement）**:
决定一个服务实例在哪个节点上运行。
_Avoid_: 调度（「调度」同时会被触发器占用，两个意思一律不用这个词）

**兼容标识（device / compat）**:
设备侧 `<config>/compat.conf` 里的单一 `device = <id>`（如 `sr6110`、`sr6110-v2`）；id 标识「内核/固件兼容代」，不是型号。插件在 manifest 用 `compat.devices` 列出支持的 id：不写即通用，写了必须精确命中。含 `.ko` 的包必须声明。
_Avoid_: 设备型号、arch、ABI 版本号、白名单

**reload（`svc reload`）**:
重新扫描 `services.d` 与插件目录并对账：新增的定义按 `enabled` 启动，删除的定义停掉并遗忘，修改的定义在下次 start 生效。daemon 也会按固定节奏（默认 5s，可配置）比对目录指纹自动做同一件事；`svc reload` 是手动立即触发。flow 定义由 `FlowRuntime` 自己重扫，不经过这条路径。它不是 restart，不碰运行中的进程。
_Avoid_: refresh、rescan（作为用户命令时）

**MCP 出站（outbound MCP）**:
svcd 作为**客户端**调用外部 MCP server 的能力：`mcp.servers` 列配置、`mcp.tools` 取工具清单、`mcp.call` 调用工具。工具不注册成能力；MCP 工具清单在编辑期发现，加载期与校验期不联网（ADR-0050 取代 ADR-0049）。见 [ADR-0050](docs/adr/0050-core-capabilities-are-host-managed-packages.md)。
_Avoid_: MCP 客户端插件、MCP 代理、聚合器

**MCP 会话（MCP session）**:
`mcp` core 作为客户端连接某个外部 MCP server 的长期会话状态（例如 HTTP 的 `Mcp-Session-Id` 与已打开的目标）；按 server 与鉴权指纹归属 mcp 组件。一次请求超时或取消不会丢弃它，只在传输/协议失效、组件停止或配置变更时重建。它不是 agent 的「会话（Session）」，也不是宿主作为 MCP server 的 Streamable HTTP 面。见 [ADR-0070](docs/adr/0070-call-jobs-and-wait-budget.md)。
_Avoid_: 会话（单独的「会话」只指 agent 会话）、连接、上下文

**MCP 工具清单（MCP tool list）**:
一个外部 MCP server 通过 `tools/list` 返回的原始工具元数据集合；是工具目录的外部来源，按 server 缓存，不按项目分配。
_Avoid_: 工具目录、MCP 工具目录

**工具目录（Agent tool catalog）**:
Agent 在项目范围内维护的来源无关工具集合，是模型搜索、描述与调用按需工具的入口；条目来自宿主能力目录与外部 MCP 工具清单，顶层工具也在其中。内置工具不在此目录。见 [ADR-0071](docs/adr/0071-agent-tool-catalog-and-host-capabilities.md)。
_Avoid_: 宿主工具目录、工具索引

**宿主能力目录（Host capability catalog）**:
宿主（svcd）自身服务能力面投影为工具后的元数据集合；是工具目录的宿主来源，不包含外部 MCP server 的工具清单。见 [ADR-0071](docs/adr/0071-agent-tool-catalog-and-host-capabilities.md)。
_Avoid_: local 工具目录

**顶层工具（Top-level tool）**:
直接作为普通工具定义暴露在模型请求里、无需经过工具目录搜索即可调用的工具；没有进入顶层的工具只能经工具目录按需发现后调用。见 [ADR-0071](docs/adr/0071-agent-tool-catalog-and-host-capabilities.md)。
_Avoid_: 常驻宿主工具（旧称）、直接工具

**flow 旁路配置（flow config）**:
跟着一条 flow 走、不进 flow 定义的宿主侧状态，放在与定义同目录的 `<id>.config.json`（目前只有 `triggers_armed`）。它随 flow 存在，但**不属于 bundle**、不随分发走（ADR-0049）。
_Avoid_: 全局配置、服务配置、凭据表

**回环（loop）**:
调用绕回自己。在这里特指把 svcd 自己的 MCP 面当成 MCP server 调用（本机端口 + `/api/v1`/`/plugin-ui`，或用保留 profile 名）。外部 server 恰好暴露同名 `flow.*` 工具**不是**回环。
_Avoid_: 递归、自调用

**`svcd.call` 桥（bridge）**:
插件进程在自己 stdio 通道上向宿主发的一条 JSON-RPC 请求，按名字调一项 core 能力，结果按同一个 `id` 写回。默认拒绝，唯一凭据是宿主 spawn 时发的服务令牌。控制 socket 没有身份，所以桥不落在那里。见 [docs/plugin-bridge.md](docs/plugin-bridge.md)。
_Avoid_: 网关、代理、RPC 通道（会和 UI 的 `/plugin-ui/{id}/rpc` 混）

**服务令牌（service token）**:
宿主 spawn 一个插件时发给它的一次性随机票据（`SVCD_PLUGIN_TOKEN`），把「这条 stdio 属于哪个插件」变成可出示的授权。只活在这一次 spawn，重装/reload 即换新；不是页面 token（`/plugin-ui/{id}/{token}/` 那张），也不落盘。
_Avoid_: API key、密码、会话、UI token

**宿主桥（host bridge）**:
run 线程与 daemon 事件循环之间的请求/回送通道：worker 发 `resolve` / `call`，事件循环用 `Supervisor` 派发 provider 调用，结果与数据块经 mpsc 回到 worker。`Supervisor` 只归事件循环所有，worker 从不直接持有它（ADR-0065）。
_Avoid_: 回调、代理层、RPC

**起跑文档快照（pinned doc）**:
run 起跑时冻结在 journal 目录旁的 `<run>.flow.json`：恢复用的是这份快照，不是当前 `flows/` 里同 id 的文档。定义改了、删了都不影响已起的 run（ADR-0065）。
_Avoid_: 缓存、草稿、迁移副本

**事件环（feed ring）**:
每条 run 最近 2048 条事件的进程内副本，SSE 用它做增量；journal 才是权威历史，环里缺口或 daemon 重启时回 journal 重放（ADR-0065）。
_Avoid_: 事件队列、消息总线、缓存

**复合应用包（Composite app package）**:
一个标准 `.spk`，外层 manifest 声明 UI、flow、组件、命名空间化能力表与配置 tabs；不要求单一 `exec`，子插件由 svcd 直接装载监督；控制台主列表显示一个应用服务条目，依赖子插件在主插件下以手风琴展开。见 ADR-0067。
_Avoid_: 组合插件、应用集合、大包

**子插件（Child plugin）**:
复合应用包依赖的插件组件：安装载荷按 `id + version + platform + sha256` 身份在宿主内共享、只安装一份；运行实例按安装身份 + 配置指纹区分；由 svcd 直接拉起并监督；不是独立受管服务、不占顶层条目（除非同时被独立安装——同身份是同一份安装、多一个顶层入口），在依赖它的每个主插件下以手风琴显示。见 ADR-0067。
_Avoid_: 内嵌服务、子服务（服务是宿主受管单元）、包内副本

**子插件实例（Component instance）**:
子插件的运行态实体：身份 = 安装身份 + 配置指纹。同一配置被多个主插件依赖时共用一个实例/进程，配置不同则各起一个进程；宿主配置 `app_component_isolation=true` 时即使配置相同也每个主插件各一个实例；调用按应用命名空间路由到对应实例。见 ADR-0067。
_Avoid_: 共享服务（易误解为共享配置）、包内进程

**组件隔离（app_component_isolation）**:
svcd 的布尔配置项，默认 `false`：按“安装身份 + 配置指纹”共用实例；设为 `true` 时即使配置相同，每个主插件的依赖也各自起独立实例/进程。见 ADR-0067。
_Avoid_: 强制独立进程（不是唯一模式）、隔离级别

**引用计数（Dependency refcount）**:
两层计数：安装载荷按主插件依赖与独立安装计；运行实例按引用它的主插件配置计。卸载主插件时只移除不再被任何主插件依赖、且不是独立安装的子插件载荷；停止不再被任何配置引用的实例；仍被依赖的子插件不能卸载。见 ADR-0067。
_Avoid_: 计数缓存、使用次数

**组件运行时（Component runtime）**:
svcd 里直接装载并监督复合应用包子插件的运行时部分，复用单插件的协议、配置与监督实现；子插件的对外身份归入应用服务条目，运行实例按配置指纹区分。见 ADR-0067。
_Avoid_: 包内 supervisor（已否决的旧方案）、插件管理器、第二个宿主

**完整包（Fat package）**:
复合应用包的一种：依赖插件载荷按目标平台内嵌在 `payload/components/<dep>/`，安装不需网络。见 ADR-0068。
_Avoid_: 胖包、离线包（离线只是它的结果）

**精简包（Thin package）**:
复合应用包的一种：不含依赖插件载荷，只带 id/version/platform/device/sha256 引用锁；安装时经 store 下载精确版本并校验。见 ADR-0068。
_Avoid_: 瘦包、空包

**应用自有 flow（App-owned flow）**:
随复合应用包携带、安装到 flow store 的 flow：内部 id `<app>.<flow>`，在编排页按应用分组，定义只读，bindings 固定，触发器默认不启用。
_Avoid_: 包内 flow（口语可用，正式词用本词）

**应用命名空间（App namespace）**:
复合应用包对外暴露的调用身份：能力名 `<app>.<dep>.<cap>`、自带 flow id `<app>.<flow>`；发布导出时页面动作与 flow 的 `uses` 已改写进这个命名空间，安装后只靠应用服务条目路由，不依赖宿主另装同名插件。应用 flow 的能力契约版本按绑定组件的 manifest 版本核对。
_Avoid_: 别名、前缀（口语可用，但正式语义是路由身份）

**应用 flow 分组（App flow group）**:
flow 编排页上把应用自有 flow 单独划出的一组，组标题是应用名；普通 flow 留在根级。
_Avoid_: 应用目录、命名空间（命名空间在 id 上，分组只在页面）

**配置 tab（Config tab）**:
应用配置页里对应一个有 config schema 的子插件的一页，复用该插件现有配置表单；值是该主插件对这个子插件的独立配置（不是全宿主一份）；不同主插件的配置不同会各自起一个运行实例/进程，启动实例时注入它自己的 `SVCD_CONFIG`。
_Avoid_: 配置分组（分组是界面概念）、应用级配置（应用自身不新增配置项）、共享配置

**拖入描述符（Draggable descriptor）**:
只读编辑器契约返回的可拖入项（插件能力或 flow）：表单 schema、动作地址、依赖闭包、平台支持。描述符只描述，不携带运行结果或安装状态。
_Avoid_: 插件清单（manifest 属于已安装包）、能力目录（targets 是 flow 步骤目标）

**编程 agent（Coding agent）**:
以模型主循环驱动、在 operator 指定的本地工作区里读写代码、运行命令并交付改动与验证证据的 agent；flow 只是它可调用的工具之一。
_Avoid_: 代码助手、自动编程插件、flow 执行器

**flow 工具（Flow tool）**:
编程 agent 调用既有 flow 的工具面：查询、描述、运行、观察、取消已有 flow；不创建、修改或删除 flow 定义。
_Avoid_: flow 生成、flow 编译器、flow 编排器

**编程工作区（Coding workspace）**:
operator 指定的本地目录或仓库，是编程 agent 读写文件与执行命令的边界；同一任务同一时间只有一个写入者。
_Avoid_: 沙箱（不提供 OS 隔离）、项目（太泛）

**Matt skills**:
Matt Pocock 维护的一套 Agent Skills（`SKILL.md` 加 references/assets），正文依赖 Skill 工具、子代理、slash 命令与 hooks 等 harness 语义。
_Avoid_: Matt 插件、Claude 技能包

**本地 Markdown tracker**:
以仓库内 Markdown 文件记录工作项的 issue tracker 约定；一个 feature 一个目录，spec 与工单各一个文件，不依赖远程服务。
_Avoid_: 本地 issue、文件工单（口语可用）

**agent 核心（Agent core）**:
自研的编程 agent 运行时库：提供 provider、agent 主循环、上下文、工具与 skills 等能力，可被 agent 插件或宿主在进程内调用；它不是宿主托管的 core 包。
_Avoid_: core、核心（单独用，会和 core 包混淆）、agent 插件（那是外层壳）

**Skill 工具（Skill tool）**:
agent 核心提供给模型的技能激活工具：按名字加载技能正文（含被其他技能嵌套调用）；只对未设置 `disable-model-invocation` 的技能开放，显式 `/name` 或 `/skill:name` 调用不走它。
_Avoid_: skill 命令、技能加载器、显式调用入口

**模型提供方（Model provider）**:
agent 核心调用模型 API 的边界；本轮实现 OpenAI-compatible 的 Chat Completions 直连，以后可由宿主 `openai` core 的 adapter 实现同一接口。
_Avoid_: 模型插件、OpenAI 插件（那是宿主组件）、LLM 客户端（那是提供方内部实现）

**会话（Session）**:
一个可恢复的 agent 运行上下文，拥有自己的 workspace、上下文、usage 与会话日志；一个 Core 实例可同时打开多个会话，每个会话有独立的读/写模式。
_Avoid_: 任务（产品层面的目标）、线程、进程

**工作区写锁（Workspace writer lease）**:
Core 实例内同一个 workspace 同一时间只允许一个写会话持有的租约；读会话不持有；按规范化路径判断，祖先/子目录重叠也算冲突；只存在内存，会话结束释放。
_Avoid_: 文件锁、OS 锁（不做 OS 级锁）
