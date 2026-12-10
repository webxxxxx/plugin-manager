# svcd

**单机服务运行时**：把一份定义或一个签名的 `.spk` 包变成服务，让它在后台活着、能崩溃重启、能被调用，并把这些服务通过命令行、网页和 MCP 暴露出来。

- 一个二进制，四个入口：`svcd`（守护进程）· `svc`（服务管理）· `plugin`（包管理）· `mcp`（stdio 桥）
- Linux / macOS / Windows；非 root 进程自动进入 **user mode**，所有状态落在自己的目录
- 核心资产是**服务契约**：只要实现契约就是服务，载体（进程 / 内置 / 未来的复合、远程）由装配点注册
- 内存有**不变式**：`worst_case ≤ 预算`，连接数、流数、订阅数都由预算反推，不是拍脑袋的上限

![svcd 控制台：已安装 / 可安装 / 待更新三个视图，插件列表与运行状态、开机自启开关，以及配置 / 更新 / 日志 / 删除图标操作](docs/images/console.png)

控制台是 daemon 自己托管的单页（`http://127.0.0.1:8787/`），不依赖 Node，也没有外部前端构建。可读源码在 `src/assets/console/`：`index.html` 只是薄壳（head、构建标记、首屏 desktop marker），各页面的 HTML / CSS / JS 按模块放在 `modules/base|plugins|catalog|flows|settings/`，拼装顺序写在 `console.manifest.json`。`node tools/assemble-console.mjs` 打印拼装后的可读整页；改完运行 `node tools/minify-static.mjs`，它先拼装再压缩，把结果写进 `src/assets/static/`，`build.rs` 嵌入的就是后者；`node tools/check-console.mjs --self-test` 跑页面契约检查。列表工具栏把「已安装 / 可安装」分成互斥视图，「待更新」是已安装的过滤器；「可安装」来自插件商店的 `search(kind="plugin")`，安装走宿主的 `/api/v1/installs`，浏览器不取安装包字节。顶层的「编排」页与「插件」并列：定义列表给出 id、版本、触发器、armed 与校验状态；「新建」把 flow/2.0 文档交给 v4 编辑器（画布、检查器与参数映射）；「上传」先校验 JSON，通过后直接写入控制面并刷新列表，校验失败才进编辑器修；点流名称打开同一编辑器；运行列表按时间倒序，可起一条 run（按 `bindings` 选 provider）、暂停 / 继续 / 取消，运行详情走 run 级 SSE 并显示节点状态；表头「日志」打开 `flows.log` 的 tail，「清空」删掉已结束 run 的运行数据；删除定义会连同该流的终态 run（journal / 快照 / blob）一起删，有未结束 run 时拒绝。这一页只在 `/api/v1/flows` 有应答时出现——不带 `flow` 的构建答 404，入口就隐藏。

控制台每个标签页只有一条实时通道 `GET /api/v1/ws`（#567 起不再有 SSE 回退）：协议是 JSON 信封 `{"type":"snapshot","snapshot":…}`，连接后先拿 `services` / `flows` / `runs` 的全量快照，之后每次列表状态变化推一份最新快照（`version` 递增）。`runs` 只含每个流最新一条和当前活跃 run 的摘要，历史由运行记录弹框按需拉取。页面首次进入仍走一次 `/api/v1/services` 查询；之后的启动、停止、安装、卸载不再回查，直接等同一份快照推回来，只有通道断开时才退回查询。控制台每个标签页只开一条连接，不需要逐页轮询。它走独立预算（复用 `max_subscriptions`），不占 `max_streams`，所以下载和插件 UI 的流不会把控制台挤掉。WebSocket 不受同源策略约束，所以跨站 `Origin` 一律 403。

![控制台「编排」页：左边流列表（状态 / 触发器 / 运行状态），点流名称打开节点编辑器，操作列「编辑」打开定义弹框；运行记录里眼睛开运行详情、图图标开只读运行图](docs/images/orchestration-console.png)

## 能力

| 能力 | 做什么 | 入口 |
| --- | --- | --- |
| 监督 | 启停、崩溃重启与退避、开机自启、daemon 重启后接管、依赖先启动 | `svc start/stop/enable/disable/status` |
| 编排 | `flow/2.0` 定义在 `<data>/flows/<id>.json`：节点图、`uses` 绑定、输入输出映射与触发器；加载期校验 + 编译 Plan，每条 run 一条线程推进，journal 是恢复的权威；操作员暂停 / 继续、人工节点提交 / 批准 / 信号、未知在飞节点恢复、`flows.log` 与控制台编排页（#726） | `<data>/flows/*.json`、`flow.def*` / `flow.runs.*`、`svcd.flow_*` |
| 包管理 | 签名 `.spk` 的安装、校验、导出、卸载；信任根管理；包内配置与 hooks | `plugin install/verify/export/uninstall`、`svc trust` |
| 控制面 | JSON HTTP API、内嵌网页控制台、MCP（Streamable HTTP + stdio）、命令行 | `http://127.0.0.1:8787`、`/mcp`、`mcp` |
| 插件 UI | `/plugin-ui/{id}/{token}/` 托管插件的静态页面，并把 SSE / WebSocket 桥到插件进程 | 控制台「打开」按钮 |
| 静态站点 | 把一个本地目录只读地托管在 `/static/`；HTML / JS / CSS / 图片 / 图标按扩展名给 MIME，带 ETag/304 | `svcd.conf` 的 `static_root` |
| 大对象 | `$blob` 引用：大参数/结果不进帧，上传、下载、断点续传 | `POST /api/v1/blobs`、blob 下载 |
| 资源 | 内存预算（字节、百分比、自动）、CPU 预算（软闸 + 内核硬限）、workload 形状 | `svcd.conf`、`svc config tune` |

> **持久执行（已落地）**：journal 是 flow run 的权威状态，支持同一 run 恢复、
> `flow.runs.recover`、事件重放与 retention/prune（#691–#695 / ADR-0065）。v2 checkpoint 的代码、配置、管理工具与控制台展示已删除；
> 旧 `flow-checkpoints/` 不读不写、不迁移。journal 上限默认 `pause`（停在
> 安全边界等 `flow.runs.compact`，`fail` 终态失败并保留现场），
> `compact` 才切段丢旧前缀。见
> [ADR-0055](docs/adr/0055-flow-journal-is-the-authority.md)。

## 体积与小内存设备

目标是路由器这类小内存设备：rootfs 常见 16/32 MB，体积直接决定能不能装。

### 实测（stripped，十进制字节）

| 构建 | 目标 | 体积 |
| --- | --- | ---: |
| 全功能（默认 features） | `x86_64-unknown-linux-musl` | **2,073,568 B ≈ 2.0 MiB** |
| 全功能 + 桌面壳（`--features gui`，桌面归档） | `x86_64-pc-windows-msvc` | 4,327,424 B ≈ 4.1 MiB（桌面预算 30 MB；基线见 [ci/size-baseline.json](ci/size-baseline.json)） |
| 小内存设备 lean（如路由器，`--no-default-features`） | `x86_64-unknown-linux-musl` | **1,616,928 B ≈ 1.5 MiB** |

小内存设备（如路由器）的取舍说清楚：lean 构建没有 HTTP 面（也就没有网页控制台、插件 UI、MCP HTTP），也没有编排（读到 `flow` 定义会给出明确的拒绝原因），只保留 CLI + 监督 + 契约线；要远程管理就装全功能版，2.0 MiB 对 16 MB 的 rootfs 也只占 12%。

默认 features 是 `http` + `flow`；桌面壳 `gui` 是独立 opt-in，不隐含编排。三种组合分别可编译：

```sh
cargo build --release --no-default-features --features http         # 只带 HTTP 面
cargo build --release --no-default-features --features flow  # 只带编排（控制通道可用）
node tools/check.mjs features                                       # 一次编译默认/lean/http/flow（Windows 另加 gui）
```

构建产物里的特性用 `tools/check_features.py --expect gui|no-gui|flow|no-flow` 断言，入口标记由单元测试钉住。

`svcd version` 把构建带上的特性打在构建行里（如 `svcd 0.1.91 (x86_64-unknown-linux-musl, protocol 3, features flow,http)`；lean 构建是 `features none`），`GET /api/v1/version` 以 `features` 数组返回同一份列表。控制台设置页按它隐藏未编译特性的分组：`编排` 跟 `flow`，`桌面` 跟 `gui`，所以 http-only 构建不会再显示改了也不生效的 tab。

子流（step 调另一条 flow）是独立 run，父子关系与失败/取消语义见 [docs/flow-subflows.md](docs/flow-subflows.md)。v4 为每条 run 起一条推进线程，run 的持久状态是 append-only journal（`<data>/run/flow/`）：恢复以 journal 为权威，崩溃中的在飞节点写成 paused，由操作员用 `flow.runs.recover` 裁决；`flows.log` 记录起点、暂停/继续/取消/恢复被接受与触发器开火。控制方法见上一节的 `svcd.flow_*` 表，语义见 [ADR-0065](docs/adr/0065-flow-control-plane-runtime.md)。

## 快速开始

### 构建

```sh
cargo build --release

# 桌面壳（Windows/macOS 归档用的构建；默认与嵌入式构建不编译它）
cargo build --release --features gui

# 测试与守卫
node tools/check.mjs quick      # cargo check
node tools/check.mjs lint       # clippy
node tools/check.mjs linux      # 在 WSL 里真跑 Linux 测试
```

### 安装并启动（user mode）

```sh
svcd --install --no-service          # 装到当前用户目录，不注册系统服务
export PATH="$HOME/.local/share/svcd/bin:$PATH"   # Windows 新开终端即可

svcd start
svcd status
```

前台调试用 `svcd run --foreground`。默认只监听 `127.0.0.1:8787`；要对局域网开放，先在 `svcd.conf` 里改 `bind`，再执行 `svc lan passwd <密码>`，否则 daemon 会退回回环地址。

> 手工替换二进制时（例如把 `target/release/svcd.exe` 覆盖到 `d:\svcd\`），`svc` / `plugin` / `mcp` 是安装时建的硬链接或副本，**要重跑 `svcd --install` 或一起替换**，否则新子命令在旧别名里不存在。

### 装第一个插件

`svcd --install` 会把插件商店的发布公钥写到 `<config>/trust.d/signing.pub`；装商店里的包不需要再手动 `svc trust add`。自己签的包仍然要加自己的公钥：

```sh
svc trust add my-key.pub        # 信任自己的签名公钥（一次）
plugin install demo-1.0.0.spk
svc start demo
svc list
```

> 还没有官方目录服务、审核和更新协议：今天只有发布钥这一把默认信任根，加上一个读静态发布表的初版商店（见下）。
> 要装**未签名**的 `.spk`（自己用 `plugin bundle --unsigned` 打的、或从源码构建的样例包），
> 先在本机配置里打开开关，再重启 daemon：
>
> ```ini
> # ~/.config/svcd/svcd.conf（Windows: %APPDATA%\svcd\svcd.conf）
> allow_insecure_install = true
> ```
>
> 它只影响「验签」这一步：有签名的包照常验签，未签名的包才走回退接受；结构校验（manifest、平台三元组、
> 路径、大小）不因此放松。开关关着时装未签名包会被直接拒绝（报 `signature.json must be the second entry`）。
> 没有单次安装的命令行开关，控制台也不给这个选项——开关必须留在配置里，事后可查。装完记得改回 `false`；
> 正式分发仍然应该签名；商店发布钥已经由安装器写入 `trust.d`。

然后在浏览器打开 `http://127.0.0.1:8787/`，用控制台点「打开」——控制台会现签一个 1 小时有效的插件 UI token，地址形如 `/plugin-ui/demo/<token>/`。

### 静态文件服务器

把一个目录写进 `svcd.conf`，重启 daemon，它就会以只读方式托管在 `/static/` 下：

```ini
# ~/.config/svcd/svcd.conf（路径相对 svcd.conf 所在目录）
static_root = ./public
```

```sh
# public/index.html、public/assets/app.js、public/icon.png
curl http://127.0.0.1:8787/static/
curl http://127.0.0.1:8787/static/assets/app.js
```

`/static/` 与 `/static/<目录>/` 返回该目录的 `index.html`；`/static/<目录>`（无尾斜杠）会 308 到带斜杠形式，保证相对链接能正确解析。缺失文件严格 404，不做 SPA fallback；只接受 `GET` / `HEAD`，不提供目录列表，点文件与越界路径一律 404。静态资源跟着 daemon 的认证走：默认只监听回环地址时无需登录；绑定 LAN 且设了口令时，HTML 导航会先跳登录，拿到会话后即可访问。

### 插件配置表单（可选 schema）

插件配置默认仍是原文编辑器。想要字段级表单，就在包里放一份 `config.schema.json`（也可以在 manifest 用 `configSchema` 指路），和配置模板一起签名：

```json
{
  "schema": 2,
  "title": "动态 DNS",
  "format": "toml",
  "definitions": {
    "Provider": {
      "type": "object",
      "fields": [
        {"key": "zone", "label": "根域名", "type": "string", "required": true},
        {"key": "token", "label": "Token", "type": "string", "secret": true}
      ]
    }
  },
  "fields": [
    {"key": "provider", "label": "服务商", "type": "array",
     "minItems": 1, "titleKey": "zone", "items": {"ref": "Provider"}}
  ]
}
```

表单响应不再返回明文 `raw`，控制台点「原文」时才拉全文；`secret` 只是 UI 防误看，`GET /config/{id}` 与 `editconfig --print` 仍是明文。控制台按 schema 递归渲染：标量出文本框 / 下拉框 / 复选框组 / 开关 / 多行框，`object` 成节，`array` 出卡片列表并支持增删；每个 `group`、每个对象和对象数组各自成卡，字段一行一项，点路径、类型、默认值和约束收在字段旁的 `?` 提示里，不占正文。服务端校验必填、类型、范围、`minItems` 和只读字段，再跑既有的 `configCheck`。`definitions` + `ref` 复用重复对象，`titleKey`/`itemLabel` 控制数组卡片标题。`format` 支持 `json`、`ini`、`yaml`、`toml`、`text`：JSON/TOML/YAML 支持对象和数组（YAML 用 `- ` 序列）；INI 只有一层 `[section]`；text 只有标量。遇到非 JSON 的嵌套数组、TOML 内联表、YAML 锚点/块标量或任何解析失败，控制台会自动切回原文编辑器并说明原因，不会猜着改。v1 的扁平字段清单仍能解析，新插件请直接写 `schema: 2`。没有 schema 的插件行为完全不变。

### 插件商店

初版商店已经开源，它就是一个普通插件：读发布表、只列本机 `platform` 能装的包，下载后经 `$blob` 与 `POST /api/v1/plugins` 交给宿主安装——签名与平台校验仍由 svcd 做。

- 商店源码：后端 [webxxxxx/plugins · plugins/store](https://github.com/webxxxxx/plugins/tree/main/plugins/store)，界面 [plugins/store-ui](https://github.com/webxxxxx/plugins/tree/main/plugins/store-ui)
- 插件列表：[docs/plugins.md](https://github.com/webxxxxx/plugins/blob/main/docs/plugins.md)——CI 生成，只列每个插件 / 平台的最新稳定版，预发布与历史版本在 [Releases](https://github.com/webxxxxx/plugins/releases)

商店界面是普通插件 `store-ui`，后端是宿主托管的 `store` core（随发布包 `core/` 投递）；界面从 `store-ui-v*` 的 Releases 取本机平台的包，列表里的包同样直接装，发布钥就是 `svcd --install` 写进 `trust.d` 的那把：

```sh
plugin install store-ui-0.1.0-x86_64-pc-windows-msvc.spk   # 版本与三元组按最新的换
svc start store-ui             # 首装不自启；store core 由宿主安装
plugin install meow-1.0.1-x86_64-unknown-linux-musl.spk
svc start meow
```

装好商店在控制台点「打开」：按本机 platform 过滤、每页 50 条、已装版本低于目录版本时操作列显示「升级」。这是网页商城的第一版，不是目录服务——列表仍是一份 CI 生成的静态 Markdown。

### 桌面客户端（`svc ui`）

`svc ui` 是桌面客户端，不是 daemon：主窗口直接加载网页控制台 `/`，在独立窗口里打开插件的 `/plugin-ui/` 页面，关窗/退出都不停止服务。daemon 没在运行时它会异步执行 `svcd start`，窗口先显示加载页；客户端分离到后台，但命令会等到 UI 就绪/失败/超时后打印状态再返回（不会无限卡住）。桌面壳在可选 `gui` feature 里（wry + tao），默认与嵌入式构建不编译它：

```sh
cargo build --release --features gui
svc ui                      # 网页控制台 + 托盘（必要时先启动 svcd）
svc ui --plugin meow        # 打开插件独立窗口；插件 stopped 时先启动
svc ui shortcut add         # 给客户端自己建快捷方式（启动 svc ui，不带 --plugin）
svc ui shortcut add meow    # 在该用户桌面创建快捷方式（启动上面的 --plugin）
svc ui shortcut add --all   # 为所有带 UI 的插件创建（不含客户端）
svc ui shortcut list        # 插件快捷方式与客户端快捷方式都列出
svc ui shortcut remove      # 删除客户端快捷方式
svc ui shortcut remove meow
svc ui shortcut prune       # 清掉插件已卸载/没了 UI 的快捷方式（只删自己创建的文件，不碰客户端那条）
```

- 一个用户一个客户端进程 + 一个托盘；再次运行只把 `show` / `open <id>` 转发给已有实例。
- `svc ui` 显示主窗口和 svcd 托盘；`svc ui --plugin <id>` 直接显示插件窗口，主窗口和 svcd 托盘保持隐藏。启动时只建自己那条快捷方式对应的托盘：`svc ui` 只有 svcd 托盘，`--plugin <id>` 只有该插件的托盘；其它插件窗口打开时再按需补建。svcd 托盘右键为「打开」「退出」；「退出」只收起 svcd 主窗口和托盘，不关插件窗口，只有没有插件窗口/托盘时才退出客户端。插件声明 `tray: {name, command, default?}` 后有自己的托盘图标，右键菜单项点击执行 `command`，双击执行 `default`（省略时为 `svc ui --plugin <id>`）。托盘菜单只在右击时弹出。
- `close_action` 配置关窗：`tray`/1 只关窗口保留托盘；`hide`/2 关窗口并移除托盘项；`quit`/3 连窗口、托盘和进程一起结束（插件停插件，主窗口停 svcd）。插件没有托盘菜单时 1/2 等效。
- `svc stop <id>` 停止插件后，客户端会关闭该插件已经打开的独立窗口。
- `svc ui` 默认分离并等待启动状态：成功打印 `svc ui: ready`（已有客户端时 `forwarded`）并返回 0；启动失败打印原因并返回 1；30 秒没有状态返回 3。`SVCD_UI_FOREGROUND=1` 让客户端留在前台（调试用）。
- 快捷方式和插件窗口使用 manifest `icons`（Windows `.ico`、Linux png/svg、macOS `.icns`；只有 svg 时桌面端会自动渲染成 ico/icns/窗口图标）；没配置时用 `/assets/console/default.svg` 的插件占位图。svcd 主窗口、托盘和客户端自己的快捷方式使用 `favicon.svg` 的品牌标。
- 快捷方式是**按需**创建的，由客户端写到当前用户桌面（插件的是 `svc ui --plugin <id>`，客户端自己那条是 `svc ui`），不经过 root/System 的 daemon；文件名只用显示名，重名加 `(2)`，不再附加 plugin id；索引在用户数据目录，只清理自己创建的文件。客户端那条单独记在索引的 `app` 字段里，`shortcut prune` 不会动它。
- `SVCD_UI_STATE_DIR` / `SVCD_UI_DESKTOP_DIR` 可覆盖单实例状态目录与桌面目录（便携/测试用）；LAN 模式下 `svc ui shortcut ...` 需要 `SVCD_UI_PASSWORD`（Bearer，避免把密码放进 argv）。
- 运行依赖：Windows 用系统 WebView2，macOS 用 WKWebView，Linux 需 `libwebkit2gtk-4.1-0`（构建期 `libwebkit2gtk-4.1-dev`）。Linux/macOS 的安装包与签名归 [#42](https://github.com/webxxxxx/plugin-manager/issues/42)；每个 GUI 插件自己的安装包与「未装 svcd 时自动安装」归 [store-ui](https://github.com/webxxxxx/plugins/issues/33)。

### 接入 MCP 客户端

两种接法，看客户端支持什么：

```yaml
# Streamable HTTP：多个客户端共用一个 daemon。与 /api/v1 同一套准入：
# 回环监听免登录，只有对局域网开放（bind 非回环）时才要 Bearer 密码
transport: streamable-http
url: http://127.0.0.1:8787/mcp
headers:
  Authorization: Bearer <密码>   # 仅 bind 非回环时需要
```

```json
// stdio：一次一个客户端；`mcp` 是安装时硬链出来的入口，自己不拉起 svcd
{"mcpServers": {"svcd": {"command": "mcp"}}}
```

`tools/list` 是一张表，三部分：

1. 每个插件的 `<id>.start`——只有被监督的进程才会停在「死」上，所以只有它们需要拉起工具；
2. 插件按契约声明的能力，名字是 `<id>.<capability>`（如 `mcp-echo.echo`），各自带 `inputSchema` 和可选的 `outputSchema`（`outputSchema` 描述能力值；MCP `tools/list` 上描述 `structuredContent`）；
3. svcd 自己的管理工具，固定 23 条，另加 23 条编排工具（只在 `flow` 构建里出现），见下表。

表按名字稳定排序，任何调用方看到同一张表（不按连接裁剪）。能不能执行分两条准入路，和调用方是不是管理员无关：

- **HTTP `/mcp`**：与 `/api/v1` 同一个 S9 准入，判据只有 `bind`——回环监听时本地任何进程都免登录，所以回环上的 HTTP 客户端拿到的是 daemon 权限（46 条全档，system 安装下等于 SYSTEM 权限）；`bind` 非回环时按密码校验 Bearer。
- **stdio 桥**：走控制通道端点，按方法分 User / Admin 档（[ADR-0038](docs/adr/0038-management-tools-are-the-control-surface.md)）；两个端点都对本地用户开放（[ADR-0043](docs/adr/0043-local-authority-is-not-split-by-endpoint.md)），所以 system 安装下普通用户同样是 46 条全档——端点只决定方法怎么分派，不决定谁能用。user 模式安装只有 daemon 的所有者能连，效果一样是全档。

#### 管理工具（`svcd.*`）

每条工具就是一条控制方法，参数名和返回体原样透传，MCP 面只补 envelope。

| 工具 | 控制方法 | 档位 | 参数 |
| --- | --- | --- | --- |
| `svcd.services` | `svc.list` | User | — |
| `svcd.describe` | `svc.status` | User | `id`、`probe?`（顺带探一次状态动作） |
| `svcd.start` | `svc.start` | User | `id` |
| `svcd.stop` | `svc.stop` | User | `id`（先礼后兵） |
| `svcd.restart` | `svc.restart` | User | `id` |
| `svcd.enable` | `svc.enable` | Admin | `id`（`svc list` 里的 `[auto]`） |
| `svcd.disable` | `svc.disable` | Admin | `id` |
| `svcd.reload` | `svc.reload` | User | —（重读磁盘上的服务定义并对账） |
| `svcd.logs` | `svc.logs` | User | `id?`（省略 = 按时间合并全部日志）、`lines?` 0..=2000、`level?` |
| `svcd.logs_clear` | `svc.logs.clear` | Admin | `id?`（省略 = daemon 自己的日志） |
| `svcd.install` | `plugin.install` | Admin | `path`（本地 `.spk`/`.spkb`）、`strategy?` `replace`\|`keep-old`、`allowHooks?`、`root?` |
| `svcd.uninstall` | `plugin.uninstall` | Admin | `id`、`purge?`、`force?` |
| `svcd.where` | `plugin.where` | User | `id`（未知 id 是错误，不是「没装」） |
| `svcd.config` | `plugin.config` | User | `id`（返回当前生效的配置原文） |
| `svcd.config_write` | `plugin.config.write` | Admin | `id`，加 `text` / `file` / `reset` 三选一 |
| `svcd.export` | `plugin.export` | Admin | `id`、`out`（绝对路径）、`configOnly?` |
| `svcd.verify` | `plugin.verify` | Admin | `path`、`pubkey?`（返回清单、签名状态、宿主匹配） |
| `svcd.bundle` | `plugin.bundle` | Admin | `dir`、`out`、`key?` 三个绝对路径；`keyId?`、`id?`、`name?`、`version?`、`exec?`、`desc?`、`fromCore?`、`interpreter?`、`interpreterVersion?`、`interpreterArgs?`、`compat?`、`platform?`、`unsigned?` |
| `svcd.compat` | `svcd.compat` | User | —（宿主平台 + 本 daemon 接受的 schema） |
| `svcd.auth_status` | `auth.status` | User | —（LAN 访问状态、有没有设密码） |
| `svcd.auth_password` | `auth.passwd` | Admin | `password`（空串 = 清密码并停监听） |
| `svcd.restart_daemon` | `svcd.restart` | Admin | —（user mode 真的重启；否则告诉你怎么重启） |
| `svcd.shutdown` | `svcd.shutdown` | Admin | —（连它监督的服务一起停） |
| `svcd.flow_defs` | `flow.defs` | User | —（`<data>/flows` 的 flow/2.0 清单：版本、valid/issues、触发器、revision、armed） |
| `svcd.flow_def` | `flow.def` | User | `id`（原始文档 + revision） |
| `svcd.flow_def_put` | `flow.def.put` | Admin | `id`、`definition`、`revision?`（校验后原子替换；`revision` 是乐观并发令牌） |
| `svcd.flow_def_delete` | `flow.def.delete` | Admin | `id` |
| `svcd.flow_def_validate` | `flow.def.validate` | User | `definition`（只校验不落盘；返回 issues 与编译后的 Plan） |
| `svcd.flow_def_arm` | `flow.def.arm` | Admin | `id`、`armed`（写 `<id>.config.json`，停用后触发器不进调度） |
| `svcd.flow_targets` | `flow.targets` | User | `service?`（可被 `uses` 命中的能力：`effect`、`idempotent`、`stream`、`inputSchema?`、`outputSchema?`、`state`、`kind`、`category`） |
| `svcd.flow_logs` | `flow.logs` | User | `lines?` 0..=2000、`level?`（读 `flows.log`） |
| `svcd.flow_logs_clear` | `flow.logs.clear` | Admin | —（清空 `flows.log` 与轮转：关句柄、删文件、重新打开；不写审计行） |
| `svcd.flow_runs_start` | `flow.runs.start` | User | `flow`、`bindings`（`uses -> {provider}`）、`version?`、`input?`、`params?`、`trigger?` |
| `svcd.flow_runs_list` | `flow.runs.list` | User | `flow?`、`limit?` 1..=1000 |
| `svcd.flow_run` | `flow.runs.get` | User | `id` |
| `svcd.flow_run_input` | `flow.runs.input` | User | `id`（完整输入；超过内联上限时从 blob 读回） |
| `svcd.flow_run_submit` | `flow.runs.submit` | User | `id`、`wait_id`、`values`（人工节点表单） |
| `svcd.flow_run_approve` | `flow.runs.approve` | User | `id`、`wait_id`（人工闸门） |
| `svcd.flow_run_signal` | `flow.runs.signal` | User | `id`、`wait_id`、`payload?` |
| `svcd.flow_run_recover` | `flow.runs.recover` | User | `id`、`node`、`action` `retry`\|`fail`\|`success`、`output?`、`note?` |
| `svcd.flow_run_retry` | `flow.runs.retry` | User | `id`、`node` |
| `svcd.flow_cancel` | `flow.runs.cancel` | User | `id`、`reason?` |
| `svcd.flow_pause` | `flow.runs.pause` | User | `id`（操作员暂停：已派发调用收尾，下一次派发前停下） |
| `svcd.flow_continue` | `flow.runs.continue` | User | `id`（继续 manual 暂停，不重跑已完成节点；`journal_limit` 暂停先 compact 再继续） |
| `svcd.flow_compact` | `flow.runs.compact` | User | `id`（压缩 `paused(journal_limit)` 的 journal 并继续；其它状态 409） |
| `svcd.flow_run_delete` | `flow.runs.delete` | Admin | `id`（只删已结束的 run） |
| `svcd.flow_runs_clear` | `flow.runs.clear` | Admin | `flow?`（清空已结束 run 的 journal / 快照 / blob；运行中的跳过） |

几点行为：

- **返回体不另造字段**：`svcd.services` 就是 `svc.list` 的 `{services:[…]}`，`svcd.describe` 就是 `svc.status` 的 `{summary,details}`，只是序列化成 `content[0].text`。
- **失败是工具执行失败**（`isError: true` + 文本），模型可以自纠；失败时带 `_meta["io.svcd/call"]`（控制通道的调用序号），能对应上 `svcd.log` 里的那一行。`svcd.verify` 的失败体是 `{ok:false,file,error}`，与 `plugin verify --json` 同形。
- **档位不够**时连控制端点都连不上，得到的是点名 `tool.tier` 的 PermissionDenied 工具错误，桥不退出——同一个会话里还能用它调得动的工具。
- **换接法不换档**：表里的 User/Admin 是控制通道的**分派**档位，不是权限闸门——两个端点对本地用户同样开放（[ADR-0043](docs/adr/0043-local-authority-is-not-split-by-endpoint.md)），回环 HTTP `/mcp` 也免登录。所以 stdio、回环 HTTP、`svc` 命令行在本地都是 46 条全档；远程 HTTP 仍要 Bearer 密码。
- **`svcd.bundle` 不猜路径**：`dir` / `out` / `key` 必须绝对路径，`key` 还要在被打包目录之外。
- **不暴露内部管线**：`tools/list`、`tools/call`、`registry.version`、`plugin.install_staged`、`plugin.import`、`svcd.ping` 不在表里——前几个是传输机制，`plugin.import` 是客户端侧的拼装（用 `svcd.install` + `svcd.config_write` 就能做完）（[ADR-0039](docs/adr/0039-plugin-verbs-on-the-control-surface.md)）。
- **`svc` 与 `svcd` 是保留 id**：插件不能叫这两个名字，否则会撞 `<id>.<capability>` 和 `svcd.*` 工具名；`flow` 构建里 `file` / `script` / `url` 也是保留 id。

### 资源预算

```ini
# svcd.conf
mem_budget_bytes = 536870912        # 512 MiB；或
mem_budget_percent = 90             # 可用内存的 90%
workload = interactive              # tiny / interactive / streaming
cpu_budget_percent = 90             # 软闸 + cgroup / Job Object 硬限
```

预算决定一切：`svc config tune` 打印派生结果（连接数、流数、订阅数、阻塞线程、单体上限），`svc status --resources` 看当前实际占用。

### `svcd.conf` 配置项

`svcd.conf` 的每个 live 键都在下表里。默认值写的是**派生规则**：预算是每次启动按本机算出来的，表里给的是参照预算下的期望值（tiny 128 MiB / interactive 512 MiB / streaming 2 GiB，参见 `limits/specs.rs`）；显式写的值只在允许范围内原样生效，越界会回落到本 shape 的期望值并在日志里记一条 `override:`。`svc config tune` 打印本机的派生结果，`svc status --resources` 看上次实际用的值。

改完都要重启 daemon（`svcd restart` 两种安装模式都管用：user mode 用 detached helper，服务模式交给 init 系统）；例外是 `auth_passwd`，用 `svc lan passwd <password>` 写它并立即生效。已删除的键（`plugins_dir`、`services_dir`、`temp_dir`、`boot_scan_wait_ms`）不再有任何作用，出现在旧文档里只会得到一条告警。

#### 资源与形状

| 键 | 默认 | 干什么 | 改完怎么生效 |
| --- | --- | --- | --- |
| `mem_budget_bytes` | auto（可用内存 25%，受构建上限约束） | 本进程可规划的峰值内存。`auto` 按可用内存折扣；写数字则按原样（只被构建上限压低）。 | 重启 daemon |
| `mem_budget_percent` | 未设（与 mem_budget_bytes 二选一） | 用可用内存的百分比表达同一件事，1..100，每次启动重新解析。 | 重启 daemon |
| `workload` | 由预算派生（<512 MiB tiny，<2 GiB interactive，否则 streaming） | 预算怎么花：tiny / interactive / streaming。它决定各键的派生份额，不决定预算大小。 | 重启 daemon |
| `profile` | auto（按内存预算推导：<256 MiB edge、<2 GiB pc、否则 server） | flow 运行期预算的档位上限：edge / pc / server。档位夹取 6 个 `flow_*` 键（journal 的三个上限与三个求值上限）与加载期文档上限，不改内存预算本身。 | 重启 daemon |
| `cpu_budget_percent` | 0（不设限） | 本进程可用的 CPU 份额，0..100；>0 时装平台硬限（cgroup cpu.max / Job Object）并在超限时拒绝新连接。 | 重启 daemon |
| `request_stack_bytes` | 128/192/256 KiB（tiny/interactive/streaming） | 每个请求线程的栈。不随预算变，只随 shape 变。 | 重启 daemon |
| `io_stack_bytes` | 64/96/128 KiB（tiny/interactive/streaming） | 每个 IO 线程的栈。 | 重启 daemon |
| `blocking_threads` | 4/8/16（tiny/interactive/streaming），2..32 | 阻塞池线程数（安装、上传、下载、API 等慢路由）。 | 重启 daemon |
| `host_blocking_threads` | 2（tiny 1），1..8 | daemon 自己的阻塞池 worker 数：日志 tail、配置读写、verify/bundle/export 等纯 I/O；空闲常驻，不自动销毁。 | 重启 daemon |
| `watchdog` | tiny 关闭，其余开启 | 事件循环心跳的采样线程：每 200 ms 看一次，1 s 没心跳记 warn、5 s 记 error，并写明卡在哪个阶段；关掉就不 spawn 这条线程。 | 重启 daemon |
| `blocking_queue` | 由连接数解算（min(max_connections,256)），1..1024 | 阻塞池可排队的作业数；满了回 503 busy + Retry-After。 | 重启 daemon |
| `max_body_bytes` | 8/64/512 MiB（tiny/interactive/streaming） | 请求体在内存里的上限；更大的完整请求体会走落盘。 | 重启 daemon |
| `max_json_body_bytes` | 64 KiB/256 KiB/1 MiB | JSON 请求体的上限，超出回 413。 | 重启 daemon |
| `max_complete_body_bytes` | 64 KiB/1 MiB/2 MiB | 每个连接常驻的请求体预算，是容量公式里的一项。 | 重启 daemon |
| `max_header_bytes` | 8/16/64 KiB | 请求头上限，超出回 431。 | 重启 daemon |
| `max_streams` | 24/48/96，1..4096 | 长连接与传输流的上限：SSE、WS、raw WS、MCP SSE、上传/下载、导入导出；一次性静态资源不计。 | 重启 daemon |
| `stream_buffer_bytes` | 8/32/128 KiB | 单个处理器的输出缓冲高水位；慢读者到点就停止输入而不是继续涨内存。 | 重启 daemon |
| `max_connections` | 由预算解算（下限 8，上限 4096） | 同时准入的连接数。显式值会被容量公式再压一次。 | 重启 daemon |
| `max_connections_per_ip` | 16/32/64 | 单个来源 IP 的连接上限。 | 重启 daemon |
| `max_subscriptions` | 64/128/256 | 整个 daemon 的订阅数上限（每个订阅只花一个游标）。 | 重启 daemon |
| `max_subscribers_per_plugin` | 16/32/64 | 单个插件的订阅者上限。 | 重启 daemon |
| `pending_queue` | 32/128/512（预算/4 MiB） | 服务器循环到监督循环之间排队的管理请求数。 | 重启 daemon |
| `progress_queue` | 16/64/256（预算/8 MiB） | reactor 到单个 MCP 流之间排队的进度事件数。 | 重启 daemon |
| `max_package_bytes` | 8/64/512 MiB | 可安装 .spk 的体积上限。 | 重启 daemon |
| `probe_available_memory` | 未设（读操作系统） | 声明可用内存，跳过 OS 读取；0 表示未知且不回退探测。 | 重启 daemon |
| `probe_cgroup_remaining` | 未设（读 cgroup v2） | 声明内存 cgroup 剩余额度，跳过 OS 读取。 | 重启 daemon |
| `probe_cpus` | 未设（读 OS） | 声明在线 CPU 数，跳过 OS 读取。 | 重启 daemon |
| `probe_install_free_disk` | 未设（读 OS） | 声明安装卷剩余空间，跳过 OS 读取。 | 重启 daemon |
| `probe_temp_free_disk` | 未设（读 OS） | 声明临时卷剩余空间，跳过 OS 读取。 | 重启 daemon |

#### 网络

| 键 | 默认 | 干什么 | 改完怎么生效 |
| --- | --- | --- | --- |
| `bind` | 127.0.0.1:8787 | HTTP 监听地址。绑定非回环地址时必须有 auth_passwd，否则回退到 127.0.0.1。 | 重启 daemon |
| `http_idle_timeout_secs` | 30/60/120 秒 | 空闲连接的超时。 | 重启 daemon |
| `transfer_timeout_secs` | 120 秒 | 单次传输（上传/下载/导入导出）的超时。 | 重启 daemon |
| `control_timeout_secs` | 30 秒，1..300 | 一条管理路由等控制通道回包的时限，超时回 504。 | 重启 daemon |
| `default_timeout` | 30000 毫秒 | 一次能力调用的默认预算（毫秒）。 | 重启 daemon |
| `max_timeout` | 300000 毫秒 | 调用预算的硬上限（毫秒），内核按它截断。 | 重启 daemon |
| `ws_max_message_bytes` | 1 MiB | 单条 WebSocket 消息的上限，超出以 1009 关闭。 | 重启 daemon |
| `ws_inflight_bytes` | 2/8/64 MiB | 所有插件未确认的 raw 字节总量。 | 重启 daemon |
| `ws_inflight_requests` | 4/16/128 | 所有插件未确认的 raw 帧数。 | 重启 daemon |
| `ws_buffer_shrink_bytes` | 64 KiB | WebSocket 缓冲区回缩阈值。 | 重启 daemon |
| `ws_raw_enabled` | on | 是否启用协议 3 的 raw 通道（/plugin-ui/{id}/{token}/raw）。 | 重启 daemon |
| `ws_raw_max_bytes` | 1 MiB | 单帧 raw 数据的上限。 | 重启 daemon |
| `ws_raw_queue` | 8/32/128 | 单个插件 stdin 上排队的 raw 帧数。 | 重启 daemon |
| `mcp_streaming` | off | 同时接受 JSON 与 SSE 的 MCP 客户端是否走流。off 时给一条 JSON（更省一个流槽与一次 reactor 跳转）。 | 重启 daemon |

#### 日志

| 键 | 默认 | 干什么 | 改完怎么生效 |
| --- | --- | --- | --- |
| `log_max_bytes` | 64 KiB，4 KiB..16 MiB | 单个日志文件的轮转阈值。 | 重启 daemon |
| `log_rotations` | 3（1..10） | 保留几个轮转文件。 | 重启 daemon |
| `log_to_file` | on | 是否写日志文件；off 时只留 stderr/syslog。 | 重启 daemon |
| `log_level` | info | 写入任何去处的最低级别：error / warn / info / debug / trace。 | 重启 daemon |
| `log` | on | 总开关：off 时既不写文件也不写 stderr。 | 重启 daemon |
| `temp_retention_secs` | 7200 秒（2 小时） | data/temp 下临时文件保留多久；0 关闭清理线程。 | 重启 daemon |
| `temp_cleanup_interval_secs` | 300 秒 | 清理线程的扫描间隔。 | 重启 daemon |
| `stats_interval_secs` | 300 秒（0 = 关闭） | 调用统计的落盘周期：每周期给每个服务写一行 `stats.log`（次数、失败分桶、在飞、耗时总和/最大、累计秒数；耗时从帧写给服务起算，不含控制通道排队）。0 不产生文件。读取用 `svc stats`（按服务汇总，`--json` 供脚本）或 `svc logs stats`（原始行，支持 `--follow`）。 | 重启 daemon |

#### 生命周期

| 键 | 默认 | 干什么 | 改完怎么生效 |
| --- | --- | --- | --- |
| `rescan_interval_ms` | 5000 毫秒（0 = 不周期重扫） | 监督循环比对定义根（`services.d` 与 `<data>/flows`）指纹并收敛的周期；`svc reload` 仍可手动触发。 | 重启 daemon |

#### 编排

| 键 | 默认 | 干什么 | 改完怎么生效 |
| --- | --- | --- | --- |
| `flow_max_runs` | 4（≥1） | 并发**根** run 数的硬顶（子流产生的子 run 不计入）。 | 重启 daemon |
| `flow_journal_fsync` | tick | 强制 journal 事件的落盘时机：`tick` 同一 tick 一次 commit（commit 仍在 invoke/ack 之前），`event` 每条立即 fsync。 | 重启 daemon |
| `flow_journal_max_events` | 50000（≥0，0 = 不限） | 单 run 保留段的事件上限；到上限按 `flow_journal_on_exceed` 处理。 | 重启 daemon |
| `flow_journal_max_bytes` | 67108864（≥0，0 = 不限） | 单 run 保留段的字节上限，只算 journal segments、不算 blob；与事件上限先到先触发。 | 重启 daemon |
| `flow_journal_on_exceed` | pause | 超过 journal 上限时：`pause` 停在下一个安全边界等操作员 `flow.runs.compact`（`flow.runs.continue` 会先 compact 再继续），`compact` 写 snapshot/切段/删旧段，`fail` 终态失败并保留现场。 | 重启 daemon |
| `flow_journal_max_event_bytes` | 65536（≥1） | 单条 journal 事件的序列化字节上限；大节点输出先写 blob（见 `flow_output_inline_bytes`），事件只留 preview + 引用，一般不必调高。内联投影也受它约束：按真实序列化后的事件判断，放不下就改走 blob，preview 也随之收缩。超过它 run 会停在 journal 不可写。上限在 run 创建时写进 `journal.meta`，改配置只影响新 run。 | 重启 daemon |
| `flow_output_inline_bytes` | 8192（0..1048576，0 = 一律 blob） | 节点/run 输出序列化后超过它时写内容寻址 blob（`<data>/run/flow/<run>/blobs/<sha256>`），事件与 run 视图只留 `blob` 引用 + preview（默认前 8 KiB）；未超限仍内联。与单事件上限互相独立、谁先到谁生效。恢复、human 映射从 blob 读回完整值，缺失/损坏按 `journal_corrupt` 失败；子流 reply 读不回时父 run 暂停为 `paused(interrupted)` 等 `flow.recover`（ADR-0055）。视图节点 preview 合计受 256 KiB 预算约束，保证装进 1 MiB 本机帧。部署档位会夹取（edge 4096 / pc 16384 / server 65536）。 | 重启 daemon |
| `flow_retention` | on | 输出保留与 prune 的总开关（#801）：`off` 时迭代边界与 run 终态都不删输出、不写 `output.pruned`（调试用，blob 会持续增长）。 | 重启 daemon |
| `flow_retention_loop_items` | failed（all / failed / none） | 成功迭代构造（map 每项 / loop 每轮 / recursion 的 iterate 每轮与 recurse 每帧）到边界时释放 item 的 node output blob：`all` 全留、`failed` 只留有失败节点的 item、`none` 成功结算的 item 一个不留。写 `output.pruned(scope=loop_item, item=帧序号)`；失败/中止的构造不 prune。 | 重启 daemon |
| `flow_retention_step_output` | keep（keep / drop） | run 终态之后处理 node output blob：`keep` 全留；`drop` 删除除 run 最终输出之外的所有 node blob，写 `output.pruned(scope=step)`。run 输出本身始终保留；视图清 `blob`、保留 `preview` 并标 `pruned`，被删的 blob 端点返回 404。 | 重启 daemon |
| `flow_eval_max_ops` | 100000（≥1） | 一次表达式求值的步数上限，集合算子的逐项求值也计入；`submit`/`signal` 等控制动作走同一份配置。 | 重启 daemon |
| `flow_eval_max_collection_items` | 1000（≥1） | `$split`/`$map`/`$filter`/`$reduce`/`$flatten`/`$join` 一次最多处理的项数；`$split` 的结果项数同样受它约束。 | 重启 daemon |
| `flow_eval_max_reduce_bytes` | 1048576（≥1） | `$reduce` 初始值与每轮累加值的序列化字节上限；`stream.fold` 始终用默认值。 | 重启 daemon |

v4 只认上面 13 个 flow 键。v1 执行器的 19 个键（`flow_queue`、`flow_runs_per_flow`、`flow_parallel_steps`、`flow_runs_store`、`flow_runs_max`、`flow_runs_keep_days`、`flow_runs_ring`、`flow_runs_ring_bytes`、`flow_max_steps_per_run`、`flow_max_bytes_per_run`、`flow_max_run_secs`、`flow_max_eval_nodes`、`flow_max_eval_walked_bytes`、`flow_max_eval_scans`、`flow_retry_attempts`、`flow_retry_backoff_max_ms`、`flow_target_concurrency`、`flow_pause_timeout_secs`、`flow_cache_max`）已删除，不迁移；旧配置里只要还留着其中一条，daemon 启动就会明确报「已在 P4 删除」并拒绝，不会按旧语义继续运行。`flow_retention*` 三键随 #801 恢复为全局策略，v1 的流/step 级 `retention` 覆盖**没有**恢复（v4 IR 无该字段，需要另开票）。

#### 安全

| 键 | 默认 | 干什么 | 改完怎么生效 |
| --- | --- | --- | --- |
| `file_roots` | 调用方数据目录 + `<data>/temp` + 本项追加 | 内置 file 能力的附加根目录，逗号/分号分隔的绝对路径；流默认用 `<data>/flows/<flowId>/data`，插件默认用 `<data>/plugins/<pluginId>/data`（反向调用尚未开放），全局默认 `<data>/temp`，外部调用用 `<data>/temp` 加本项。 | 重启 daemon |
| `script_allow` | 调用方数据目录 + `<data>/temp` + 本项追加 | 内置 script 能力的附加程序或目录，逗号/分号分隔的绝对路径；目录下的程序都可执行；默认根同 file。 | 重启 daemon |
| `auth_passwd` | 未设（用 `svc lan passwd` 设置） | 网页/API 的口令哈希。永远不要写明文。 | `svc lan passwd` 立即生效 |
| `allow_insecure_install` | off | 允许安装验签失败时降级接受未签名包；开启后也允许导出未签名的包。 | 重启 daemon |
| `vendor_login` | off | 同主机厂商后台（:80）已登录时，用浏览器里的厂商会话换 svcd 会话（`POST /vendor-login`），控制台不再要求密码；开着时能访问 :8787 的非浏览器客户端可伪造请求头拿到管理员会话。 | 重启 daemon |

#### 路径

| 键 | 默认 | 干什么 | 改完怎么生效 |
| --- | --- | --- | --- |
| `config_dir` | 平台默认（Linux /etc/svcd） | 输入根：svcd.conf、services.d（core 定义）、trust.d、compat.conf。 | 重启 daemon |
| `data_dir` | 平台默认（Linux /var/lib/svcd） | 运行状态根：plugins、flows（flow/2.0 定义）、temp、run。 | 重启 daemon |
| `plugins_dir` | 未设（派生 `<data_dir>/plugins`） | 插件根列表，逗号分隔、顺序即优先级：第一个是默认安装根；每个已装插件的落点记在 `<data_dir>/plugin-locations.json`。 | 重启 daemon |
| `manual_install_root` | 开 | 安装时让用户挑插件根（只在可选根多于一个时弹选择器）；关掉则宿主自己选装得下的最小根。上传安装与插件商店共用。 | 重启 daemon |
| `close_action` | tray/1 | 桌面客户端关窗行为：1 只关窗口保留托盘；2 关窗口并移除托盘项；3 连窗口、托盘和进程一起结束（插件停止插件，主窗口停止 svcd）。插件没有托盘菜单时 1 和 2 等效。 | 重启客户端 |
| `logs_dir` | 平台默认（Linux /var/log/svcd） | 日志根：svcd.log、<id>.log、<id>-hooks.log、stats.log。 | 重启 daemon |
| `static_root` | 未设（关闭） | 只读静态站点根：目录下的文件通过 `/static/` 访问；带尾部斜杠的目录取 `index.html`。 | 重启 daemon |
| `install_dir` | 未设（由 `svcd --install --prefix` 记录） | 安装前缀：初始化时补 config/data/logs 默认值，运行时不再从它推路径。 | 重启 daemon |

## 架构

### 分层

```mermaid
flowchart TB
    ext["外部入口<br/>CLI · 浏览器 · MCP 客户端"]

    subgraph L5["L5 对外面"]
        face["face<br/>HTTP / MCP / 插件 UI / SSE / WS"]
        cli["cli<br/>svc · plugin · mcp"]
    end

    subgraph L4["L4 服务器"]
        server["http server loop<br/>连接 · 协议 · 鉴权 · 流式 · 阻塞池"]
        control["control channel<br/>CLI 回环通道"]
    end

    subgraph L3["L3 领域"]
        manage["manage<br/>包 → 服务 · 配置 · 信任根"]
        supervise["supervise<br/>slot · 生命周期 · 退避 · 接管"]
    end

    subgraph L2["L2 内核"]
        kernel["服务契约 · 目录 · 调用 · 失败类别 · 预算"]
    end

    subgraph L1["L1 线格式"]
        wire["消息信封 · 契约线（stdio/raw）· 控制线 · WS 帧"]
    end

    subgraph L0["L0 平台"]
        platform["路径 · 日志 · 配置 · 进程/线程 · 内容存储"]
    end

    plugin["插件进程<br/>.spk payload"]

    ext --> face
    ext --> cli
    face --> server
    cli --> control --> server
    server --> manage
    server --> supervise
    manage --> kernel
    supervise --> kernel
    kernel --> wire
    wire --> platform
    manage --> platform
    supervise --> platform
    supervise --> plugin
    plugin -. stdio 契约线 .-> wire
```

### 六层各知道什么

| 层 | 知道 | 不知道 |
| --- | --- | --- |
| L0 平台 | 文件在哪、怎么起进程、配置文本 | 「服务」这个词 |
| L1 线格式 | 字节怎么切成消息 | 消息是什么意思 |
| L2 内核 | 契约、能力、一次调用、失败类别 | 进程、socket、HTTP、文件 |
| L3 领域 | 服务怎么活、怎么管 | HTTP 头、JSON 字节 |
| L4 服务器 | 连接、握手、鉴权、流式 | 插件是什么 |
| L5 对外面 | 哪个 URL/命令对应哪个能力 | 不拥有连接、不持有资源 |

依赖只能从上往下（`dep-lint` 会拦向上的边）。完整总图、状态机和一次调用的时序见 [docs/architecture.md](docs/architecture.md)。

### 连接驱动

同一份 sans-IO 连接状态机，一个 poll seam、两个后端（[ADR-0027](docs/adr/0027-windows-runs-the-same-poll-loop.md)）：

- **Unix**：`poll(2)`；listener、连接、控制通道共用一个等待集，阻塞工作交给固定大小的阻塞池
- **Windows**：`WSAPoll`；连接状态机、stream 背压、阻塞池、deadline 与 Unix 是同一份代码，唤醒管道换成两条连通的 loopback TCP socket
- **各自的边角**：控制通道是命名管道，进不了 Windows 的等待集，仍是每连接一条 accept/读线程；MCP SSE 在 Windows 交给一条线程跑 blocking fallback，线程数受 `max_streams` 兜底

差异只剩这些边角：同样 2 GB 预算两端都派生 797 条连接，线程只跟循环、阻塞池、控制通道和 SSE 交接走。改造前 Windows 是每连接一条线程（ADR-0016），2 GB 只派生 709 条，2 GB、c50 时实测 996 条线程。

## 性能

数据来自 [docs/perf/](docs/perf/)，测试工具是 [tools/perf/budget_scenario.py](tools/perf/budget_scenario.py)（五面同时压）与 [tools/perf/ws_plugin_capacity.py](tools/perf/ws_plugin_capacity.py)（只开 WebSocket 一面），只认 100% 成功。

### 50 MB 预算能跑几个插件（容量阶梯）

| 插件数 | ops/s | p50 / p99 ms | daemon RSS | 整树 PSS |
| ---: | ---: | ---: | ---: | ---: |
| 10 | 842.5 | 1.39 / 4.3 | 5.1 MB | 8.0 MB |
| 20 | 1379.4 | 3.61 / 12.0 | 6.0 MB | 12.0 MB |
| 40 | 1425.2 | 15.37 / 36.9 | 7.4 MB | 19.4 MB |

40 个插件只把 daemon 抬到 7.4 MB。「50 MB 能跑几个」取决于算谁：daemon 自己按预算给出 405 条连接名额（2026-11-21 标定后：基线 8 MiB + 每槽 80 KiB）；整树 RSS 按每插件 3.4 MB 算，13–14 个就到 50 MB；整树 PSS 要到 ~125 个。

### 40 个插件：三档预算的 100% 成功并发

| 预算 | 每插件并发 | 总客户端 | ops/s | p50 / p99 | 再往上 |
| ---: | ---: | ---: | ---: | ---: | --- |
| 50 MB | 12 | 480 | 1305 | 207 / 756 ms | P=13（520）：113 × 503（另一轮全过，见下） |
| 512 MB | 13 | 520 | 1246 | 218 / 831 ms | P=14（560）：3 × 503，边界抖动 |
| 2 GB | ≥26 | ≥1040 | 1199 | 215 / 913 ms | 客户端封顶（in-flight ≈ 500），未压出上限 |

回落点就在派生的 `max_connections` 附近（405 / 421 / 797），503 是准入拒绝，不是超时。

用配置档（`mem_budget_percent = 90` + `tiny` + 64 KiB 单体，见下）在 50 MB 再复测一轮：P=10…16 全部 100%，in-flight 峰值 380–460——405 是**同时连接**的上限，而这套负载每次请求约 1 ms，短时越过名额不一定撞 503，越线点随突发波动（同档 P=8 的一轮出现过 3 个 503，标定前 P=13 那轮出现过 113 个）。要稳仍按 **P=12 / 480 个客户端**规划；再往上吞吐反而掉（客户端单 GIL，p99 到 1.4 s）。

### 只开 WebSocket 的插件：三档同时能跑多少个

每个插件一条常驻 WS 连接、同一时刻一个在飞请求（单并发）：

| 预算 | max_connections | 100% 成功的插件数 | 再上一个 | daemon RSS |
| ---: | ---: | ---: | --- | ---: |
| 50 MB | 405 | 405 | 406 个起 1 条 503 | 34.3 MB |
| 512 MB | 421 | 421 | 422 个起 1 条 503 | 35.8 MB |
| 2 GB | 797 | 797 | 798 个起 1 条 503 | 64.2 MB |

一条连接就是一个名额，插件数就等于派生连接数；每插件在 daemon 里约 77 KB，插件进程自己的 3.4 MB（bash）不算在预算内。

> 2026-12-11 容量模式（ADR-0066）落地后，512 MB 档的派生连接数从 421 变成 4096（[HTTP 并发基线 §5](docs/perf/2026-12-11-http-concurrency-baseline.md)）；上表是容量模式之前的实测，重跑之前不要当现值。

配置档（`mem_budget_percent = 90` + `workload = tiny` + `max_complete_body_bytes = 65536`）下。pc/server 上容量模式已经自动这样取（body 64 KiB、stream 16 KiB、连接解到 4096），这三个键只在 edge 构建上还有意义：

| 档 | 名额 | 实测同时运行 | daemon RSS | 再往上卡什么 |
| --- | ---: | ---: | ---: | --- |
| 50 MB | 405 | **405 / 405** | 35.5 MB | 准入拒绝（64 KiB 单体在 50 MB 被上界拒绝，回落 25,600） |
| 512 MB | 3590 | **1400 / 1400** | 108.9 MB | 插件进程内存 |
| max（90% = 4.65 GB） | 4096 | **1400 / 1400** | 108.9 MB | 插件进程内存 |

512 MB 与 max 两档的名额（3590 / 4096）都远高于实测：1400 个 bash 插件已吃掉 4.7 GB 整树内存，这台 5.8 GiB 的机器上限约 1500 个——**插件数最后由插件运行时决定，不是 daemon**。50 MB 那一行的单体配置会被上界拒绝（派生报告记 `above-upper-bound`，生效值 25,600），所以与默认档一致。详见 [docs/perf/2026-11-21-ws-plugin-capacity.md](docs/perf/2026-11-21-ws-plugin-capacity.md)。

### 90% 可用内存 + interactive

| 项 | 值 |
| --- | ---: |
| 预算 | 4.7 GiB（5.2 GiB × 90%） |
| max_connections / max_streams | 431 / 431 |
| 单体上限 / 流缓冲 | 9.0 MiB / 287 KiB |

把 880 条 SSE/WS 一直开着做准入探测：**接纳 431 条（216 SSE + 215 WS），其余 449 条 503**，正好等于派生值。同样预算下默认形状（streaming）是 800 条连接、单体 4.7 MiB——**形状买的是单体大小，不是并发**。

### 平台差异：两端已经同价

同一预算、同一形状下，Windows 与 WSL 派生出同一组名额——连接是 wait set 条目而不是线程：

| 预算 | 形状 | WSL（poll） | Win11（WSAPoll） |
| ---: | --- | ---: | ---: |
| 50 MB | tiny | 405 | 405 |
| 512 MB | interactive | 421 | 421 |
| 2 GB | streaming | 797 | 797 |
| 4.67 GiB | interactive | 431 | 431 |

2026-11-22 起两端跑同一个 poll loop（[ADR-0027](docs/adr/0027-windows-runs-the-same-poll-loop.md)）：`stack_per_connection` 已删，`threads()` 只剩循环线程 + 阻塞池，Windows 不再因为「每连接一条线程」（128 KiB 栈/条）少拿名额。改造前那一列是 64 / 340 / 709 / 421，50 MB 差 6.3 倍。上表四个数是在 Windows 本机用 `svc config tune` 现跑的（0.1.5 的二进制）；WSL 一列是 2026-11-21 标定时的值——两端本来就是同一份派生。

吞吐上 Windows 反而更高（512 MB、c10：777 vs 329 ops/s，Windows 用 Python 插件、WSL 用 bash 插件），这是改造前的数据，「176 线程 / 8.9 核」也属于旧的线程模型；两端同 loop 之后的吞吐还没有重测。

> 口径提醒：压测客户端是 Python 线程（一个 GIL），高并发点的 p50/p99 含客户端排队；daemon 自己单次服务时间在 1.4 ms p50，1.4k ops/s 时只用 0.55 个核。

## 协议一致性矩阵

没有依赖三方库，协议栈也是（没有 hyper / tokio / tungstenite），每条线都要和标准逐项对。下表来自
[#106 的协议一致性审计](https://github.com/webxxxxx/plugin-manager/issues/106#issuecomment-7055759922)（2026-11-21），
图例：✅ 线格式测试通过（raw socket / 独立客户端）；🟡 已实现，但只有仓内测试或实现偏宽松；❌ 未实现或不符合规范；— 明确不在范围。
带 † 的行是审计之后 main 有变化、已按当前代码校正的。

| 面 | 项 | 状态 | 证据 / 说明 |
| --- | --- | --- | --- |
| HTTP | 请求行与 header 解析 | 🟡 | 自写 `parse`（`model.rs:454`）宽松：无冒号行被忽略、字段名不校验、版本可缺省、多空格接受 |
| HTTP | keep-alive（1.1 默认 / 1.0 显式） | ✅ | `wants_keep_alive_parts`；`tests/http/protocol.rs::http_keep_alive_serves_two_requests_on_one_connection` |
| HTTP | HEAD 无 body | ✅ | `tests/http/protocol.rs` 四条 `head_*` |
| HTTP | chunked 请求体 | ✅ | `chunked_bodies_work_for_management_json_routes`、`blob_upload_accepts_chunked_and_multipart_bodies` |
| HTTP | `Expect: 100-continue` | ✅ | `a_buffered_route_sends_100_continue_before_reading_its_body` |
| HTTP | 重复 / 冲突 Content-Length、TE+CL | ✅ | `model.rs::framing` 单测：相同值接受，冲突与 TE+CL 拒绝 |
| HTTP | 413 | ✅ | `oversized_upload_is_rejected_before_the_body` |
| HTTP | 414 | ❌ | 没有单独 URI 上限；长 URI 落在 header 上限里 |
| HTTP | 431 † | ✅ | 审计时回 400；现在拒绝路径回 431 + `headers_too_large`，`--compat` 有「800 B 通过 / 128 KiB 回 431」两条向量 |
| HTTP | Range / If-Range / ETag / 304 / 412 / 416 | ✅ | `tests/http/transfer.rs::blob_download_supports_range_etag_and_conditionals` |
| HTTP | 多段 Range | 🟡 | 按整段 200 返回（`docs/plugin-blob.md` 明说，不生成 multipart/byteranges） |
| HTTP | pipelining | ❌ | 注释明确「写完响应再读下一个」；不作承诺 |
| HTTP | HTTP/1.0 | 🟡 | 代码有分支，无专门用例 |
| HTTP | HTTP/2 / TLS | — | 没有；h2spec 不引入 |
| WS | 握手（Upgrade / Connection / 13 / Key / Accept） | ✅ | `src/wire/ws/accept.rs` 单测 + `plugin_ui_websocket_*` |
| WS | 文本 JSON-RPC / 二进制 raw | ✅ | `plugin_ui_websocket_bridges_calls_notifications_and_control_frames`、`plugin_ui_raw_round_trips_binary_frames` |
| WS | 分片 / 控制帧 / close code | ✅ | 1003 / 1009 / 1013 单测；`plugin_ui_raw_reports_protocol_errors_with_a_close_frame` |
| WS | Origin 403 | ✅ | `plugin_streams::same_origin` + `tests/http/ui.rs` |
| WS | 子协议 / 压缩 | — | 不协商（客户端拿不到扩展，不违反） |
| WS | Autobahn † | 🟡 | 审计时未接；现在 `/plugin-ui/.../ws` 的二进制子集 63 OK / 19 FAILED（全是文本用例）/ 3 INFORMATIONAL，文本全量待 #250 |
| SSE | `event` / `id` / `data` + chunked | ✅ | `src/wire/sse.rs`、`plugin_ui_sse_streams_plugin_notifications` |
| SSE | Last-Event-ID 回放 | ✅ | `plugin_ui_sse_replays_after_last_event_id`；ring 256 条 / 2 MiB，溢出发 `event: reset` |
| SSE | 心跳注释 | ✅ | `: ping` 每 15 s |
| SSE | retry | 🟡 | 不发（可选字段） |
| SSE | 多行 data | 🟡 | 只输出单个 `data:` 行；当前 payload 是压缩 JSON 不会换行，但编码器不拆分 |
| SSE | 无 id 事件不推进 last id | — | 每条事件都有 `seq` id，服务端没有这个分支 |
| MCP | modern 2026-07-28：discover / list / call | ✅ | `tests/mcp.rs::http_mcp_discover*`、`http_mcp_caps_the_request_body_at_one_mib` |
| MCP | 头/体镜像校验、版本 | ✅ | `http_mcp_validates_mirrored_headers_and_versions` |
| MCP | 401 / 403 / -32602 | ✅ | `http_mcp_requires_a_bearer_and_ignores_cookies`、`--compat` 三条 |
| MCP | progress + SSE 流式回复 | ✅ | `tools_call_forwards_plugin_progress`、`server/mcp/progress.rs` |
| MCP | 官方 SDK stdio | ✅ | `--compat` 实跑 PASS（legacy 桥） |
| MCP | 官方 SDK Streamable HTTP † | ✅ | 审计时记 ❌（SDK era 不匹配）；现用 DSH 同款 `@modelcontextprotocol/client` 2.2.0 实测协商到 `2026-07-28`、列出 14 个工具（审计时的数；管理工具扩表后是 46 条 `svcd.*`（`flow` 构建；lean / http-only 是 23 条）加动态的插件工具，见[接入 MCP 客户端](#接入-mcp-客户端)） |
| MCP | `svcd.*` 管理工具表 | ✅ | `mcp_tools.rs` 单测断言每条 `tier == Endpoint::for_method(method)`；`http_mcp_lists_and_calls_the_daemon_management_tools`、`http_mcp_calls_the_plugin_management_tools`、`http_mcp_bundles_a_directory_into_a_signed_package`；Admin 端点够不着时是工具错误而不是断会话，见 `an_unreachable_admin_endpoint_is_a_tool_error` |
| MCP | 多版本协商 | 🟡 | 只实现 2026-07-28 |

审计表里 🟡「请求行与 header 解析」的 MUST 级细节——header 名与冒号间的空白、obs-fold、缺失/重复/非法 Host、请求行多余 token、414——逐条依据见
[#251 的调研](docs/research/2026-11-21-http-request-line-and-strict-parsing.md)，实现排期在 #251。

审计表不覆盖自研的三条线（没有外部标准可比）：

| 线路 | 形状 | 约束 |
| --- | --- | --- |
| 控制线 | unix socket / 命名管道上的 JSON 行 | 方法集固定：`svcd.*` / `registry.*` / `svc.*` / `plugin.*` / `tools.*` |
| 契约线 | 子进程 stdio 上的 NDJSON JSON-RPC 子集 | 没有握手、没有批处理；单帧上限 1 MiB |
| 原始通道 | 二进制 WebSocket，帧内 `u32 len + u32 stream_id + payload` | 只给自家插件；订阅队列与在途预算都有上限 |

## 路线图

架构文档把系统对服务的四件事定为 manage / supervise / flow / cluster；今天**前三件是跑通的**（[docs/architecture.md §3](docs/architecture.md#L83-L92)），cluster 仍是方向。下面这些是方向，不是承诺。

| 方向 | 状态 | 要做成什么 | 现在的地基 |
| --- | --- | --- | --- |
| **工作流** flow | 已落地 v4（ADR-0057 / ADR-0065；v1 实现在 #726 删除） | `flow/2.0` 定义、DAG 调度、journal 恢复、触发器、人工节点与 v4 编辑器；运行记录可开只读运行图；run 不是注册表里的服务 | 见 [ADR-0065](docs/adr/0065-flow-control-plane-runtime.md) 与 [docs/flow-semantics.md](docs/flow-semantics.md) |
| **集群** cluster | 方向，无票 | 决定服务在哪台机器上跑；对编排透明——编排只认契约，不知道背后是本机还是远程 | 契约的 `ImplRef` 只差一个远程 adapter；远程节点的注册、健康、调度、跨机调用都还没有 |
| **AI agent** | 方向，无票 | 两层：① 运维 agent——查状态、启停、读日志、定位失败、按预算调整；② 按需求生成插件——产出 manifest + payload，签好名再走安装 | ① 的地基已经在了：`/mcp`（modern Streamable HTTP）暴露 `tools/list`、`tools/call`、每个服务的 `<id>.start`，以及 `svcd.*` 管理工具（查状态、启停、日志、安装卸载等，[ADR-0038](docs/adr/0038-management-tools-are-the-control-surface.md)），接一个 agent 就能用；② 的地基是 `plugin verify` + `plugin install` 的校验链 |
| **插件 GUI** | 已完成 [#41](https://github.com/webxxxxx/plugin-manager/issues/41) | 插件自带的状态面板、配置表单、能力调用界面；桌面侧用 WebView 窗口承载 | web 侧已实现：`.spk` 里的 `ui: {type: web, entry}` 由 daemon 托管在 `/plugin-ui/{id}/{token}/`，SSE / WebSocket / rpc 都通，浏览器侧 toolkit 在 [plugins/sdk/web](https://github.com/webxxxxx/plugins)；桌面 `svc ui`（`gui` feature）直接复用网页控制台、在独立窗口打开插件、带托盘与按需快捷方式，可自动拉起 svcd，关窗不退 daemon（ADR-0036） |
| **插件商城** | 网页侧初版已开源（[store-ui](https://github.com/webxxxxx/plugins/tree/main/plugins/store-ui) + [store](https://github.com/webxxxxx/plugins/tree/main/plugins/store)），无票 | 按 `platform` 三元组过滤、签名分发、更新与审核；桌面/网页都能逛 | 分发地基齐了：`.spk` 签名 + `svc trust` 信任根 + `plugin verify` / `export` / `bundle` + 全三元组平台校验；初版商店已跑通「列表 → 下载 → 安装」，还缺远端目录服务、审核与更新协议 |
| **OpenWrt ipk → spk** | 方向，无票 | 把 OpenWrt 的 opkg/apk 包转成 `.spk`：`depends` → `dependencies`、init 脚本 → `lifecycle`、架构 → `platform` 三元组，让现有插件生态能直接装 | `.spk` 就是 ustar tar + manifest，`plugin verify` 已能独立做结构校验；小内存设备发行（路由器；svcd 自己打成 ipk/apk、targets.toml、overlay 约束）在 [#43](https://github.com/webxxxxx/plugin-manager/issues/43)，与这个转换器是两件事 |

这些方向都**不在核心层规格里**（[core-selection-spec.md](docs/core-selection-spec.md#L5) 明确把商城、ipk2spk、AI 建插件流水线列为 out of scope），所以上面没有给时间表；要动哪个，先拆票。

## 插件模板与共建

想写插件，从模板仓库开始：[webxxxxx/plugins](https://github.com/webxxxxx/plugins)。

- **四种语言模板**：Rust / C / POSIX sh / PowerShell，每种都带一个协议壳 SDK（协议循环、并发、取消、MCP 返回形状、文件收发），作者只写核心逻辑；
- **浏览器侧 toolkit**：`sdk/web/` 是 ESM、无构建步骤，提供 invoke / SSE / WS / 上传下载，直接配合 `/plugin-ui/{id}/{token}/` 用；
- **一个工具链**：`plugin-tools`（单个 Rust 二进制，不需要 Node / Python）管 `template` / `build` / `dev` / `devkey` / `sync` / `check`，打包仍调宿主的 `plugin bundle`；
- **四份样例**：`samples/hello-{rust,c,shell,powershell}` 是同一套「五能力 + 配置 + 通知 + UI」的四种写法；
- **给 AI 的手册**：`skills/` 描述插件开发的语言、toolkit 与边界；
- **自带 CI**：每个插件带上自己的 `build.yml`，平台列表从 `.plugin.json` 读，构建后跑 `plugin verify` 再上传 `.spk`。

两条命令起步：

```sh
cd tools/cli && cargo build --release        # 一次性；产物 plugin-tools 放进 PATH
plugin-tools template wireguard              # 选语言（1-4）与平台（1-7）
cd plugins/wireguard && plugin-tools build   # 构建 + 打包；不带 --key 就是未签名包
```

`plugin-tools check <file.spk>` 走的就是 `plugin verify`。模板是唯一真源，样例由模板生成，别手改；`samples/hello-rust` 是手写参考实现。

欢迎提 issue / PR 共建模板、SDK 与样例——四门语言的坑和各平台的差异，一个人补不完。

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | 分层总图、监督状态机、契约与一次调用的路径 |
| [docs/testing.md](docs/testing.md) | 测试分层与 WSL 真跑方式 |
| [docs/flow-semantics.md](docs/flow-semantics.md) | flow/2.0 的运行语义：journal 权威、run 状态、暂停/恢复、触发器与控制方法 |
| [docs/user-mode.md](docs/user-mode.md) | 用户模式安装、目录、安全边界 |
| [docs/perf/](docs/perf/) | 全部性能矩阵与复现命令 |
| [webxxxxx/plugins](https://github.com/webxxxxx/plugins) | 插件模板、四语言 SDK、`plugin-tools`、四份样例 |
| [plugins/store](https://github.com/webxxxxx/plugins/tree/main/plugins/store) / [store-ui](https://github.com/webxxxxx/plugins/tree/main/plugins/store-ui) | 初版插件商店：core 后端（目录/下载）+ 界面插件（原页面 + 代理） |
| [docs/plugins.md](https://github.com/webxxxxx/plugins/blob/main/docs/plugins.md) | 插件下载列表，CI 生成，只列每平台最新稳定版 |
| [samples/spk-tests/](samples/spk-tests/README.md) | 六个 WSL 冒烟包：依赖、MCP、WS、SSE、SSE+WS 同包 |

## 测试

```sh
node tools/check.mjs quick           # 编译门
node tools/check.mjs lint            # clippy -D warnings
node tools/check.mjs linux           # WSL 内 cargo test 全量
python3 tools/spk_smoke.py --binary target/debug/svcd   # 安装真实 .spk 并跑六组检查
```

## License

[LICENSE](LICENSE)
