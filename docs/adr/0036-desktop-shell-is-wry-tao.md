# 桌面壳用 wry + tao + tray-icon，放在可选 `gui` feature

## Status

Accepted（2026-11-30）。实现 #41；取代 #8 在桌面壳上选择 `webview/webview` 的决定。
#378 补充：主窗口复用网页控制台；daemon / 插件未运行时按需启动；`svc stop` 后关闭插件窗口。
#379 补充：`svc ui` 等待启动状态；托盘按 manifest 追加插件菜单；`close_action` 三档关窗；manifest 图标用于快捷方式与插件窗口。
`svc ui` 仍是唯一入口，daemon 仍是唯一 `svcd`。

## Context

- #8 选 `webview/webview`（C 头文件库）时，桌面端只需要「一个窗口 + 本地 URL」，
  结论是它的编译单元边界最干净，且不带托盘/菜单/多窗口。
- #41 的交付被补充为：服务列表窗口、每个 UI 插件的独立窗口、系统托盘、按 GUI 插件按需
  创建桌面快捷方式；关窗不停止 daemon。
- `webview/webview` 的公开 API 没有托盘/菜单，多窗口也没有统一抽象。要用它就得在
  Win32 `Shell_NotifyIcon`、macOS `NSStatusItem`、Linux `GtkStatusIcon`/AppIndicator
  各写一套，Linux 托盘仍是三套实现里最不稳定的。
- 另一条路是 Tauri 2：托盘、菜单、单实例、打包全都现成，但引入完整应用模型、配置与
  权限清单，和「单 multicall 二进制 + 30 MB 核心二进制」的约束冲突。
- 约束不变：嵌入式构建不编译 WebView；核心二进制不引入异步运行时；`svcd` 不因关窗退出。

## Decision

- 桌面壳用 **wry + tao + tray-icon**：wry 只负责把系统 WebView 挂到窗口上，tao 提供
  事件循环/多窗口，tray-icon 提供跨平台托盘与菜单。三者都是纯 Rust 依赖，和 Core 的
  技术栈一致。
- Windows 的 multicall 二进制保持 console 子系统：`cmd`/PowerShell 会等待 CLI 命令并等
  输出完成后再给提示符。`svc ui` 在 `main` 最前面检测到自己独占控制台时 `FreeConsole`；
  Windows 快捷方式同时按最小化启动，避免 Explorer 先画出黑框。daemon 启动的 supervised
  service/hook 一律加 `CREATE_NO_WINDOW`，console 子系统的插件（如 meow）不会自己新建
  可见控制台；它们的 stdio 仍走既有管道。
- 整块桌面代码放在 `#[cfg(feature = "gui")]` 下；`gui` **不在 default features**，
  桌面安装包用 `--features gui` 构建。wry/tao/tray-icon 是可选依赖，默认与嵌入式构建
  根本不解析它们，满足「嵌入式不编译 WebView」。
- 一个客户端进程拥有一个托盘和每个插件一个窗口；主窗口是唯一带 IPC 的 webview。
  主窗口直接加载 daemon 的 `/`（与浏览器控制台同一份页面），不再维护第二套列表页。
  关主窗口只隐藏；托盘「退出」只退客户端；daemon 的生命周期完全不受影响。
- `svc ui` 在 daemon 不可达时异步执行安装目录里的 `svcd start`，窗口先显示加载页；
  `--plugin` 在插件 stopped 时先启动插件并显示加载遮罩，启动与窗口创建并行。
- `svc stop <id>` 被接受后，客户端通过控制通道轮询发现该插件不再运行，关闭它的窗口。
- `svc ui` 把自己分离到后台，但等待子进程的启动状态文件后再返回（就绪 / 转发 / 错误 /
  30 秒超时）；`SVCD_UI_FOREGROUND=1` 保留前台阻塞行为用于调试。
- `svc ui` 显示主窗口和 svcd 托盘；`svc ui --plugin <id>` 直接进入插件窗口，主窗口和 svcd
  托盘保持隐藏，只显示插件窗口和插件自己的托盘图标。svcd 托盘右键固定「打开」「退出」；
  「退出」只收起 svcd 主窗口和托盘，保留插件窗口/插件托盘，只有没有这些 surface 时才退出
  客户端。每个配置了 `manifest.tray` 的插件有独立托盘图标，右键菜单项执行 `command`，
  双击执行 `default`（省略时 `svc ui --plugin <id>`）。菜单只在右击时弹出。
- `close_action`（tray/1、hide/2、quit/3，默认 1）应用到主窗口和每个插件窗口；插件没有
  托盘菜单时 1/2 等效。插件 quit 停插件进程，主窗口 quit 停 svcd，Web 不再可达。客户端
  每次关窗都重读该键，所以在控制台保存后下一次关窗就生效，不需要重启客户端。
- 快捷方式与插件窗口优先使用 manifest `icons`；只有 svg 时用 resvg 渲染成宿主格式
  （Windows ico、macOS icns、窗口 RGBA）；没有图标时用 `assets/console/default.svg`
  的插件占位图。主窗口与托盘使用 `favicon.svg` 的 svcd 品牌图（托盘为 32px RGBA）。
- 每用户单实例用私有状态文件 + loopback 转发实现；第二个 `svc ui` 只负责「show」
  或「open <id>」，不新建托盘。
- 快捷方式由客户端按需创建（列表按钮 / `svc ui shortcut add`），不交给 root/System 的
  daemon 写某个用户的桌面。Windows 用 `mslnk` 写 `.lnk`，Linux 写 `.desktop`，macOS 写
  一个调用 `svc ui --plugin <id>` 的 `.app` 包装。
- 单插件安装包、安装前引导安装 svcd、系统只允许一个 svcd：归 **plugin-store** 的发行
  流水线（webxxxxx/plugins#33），不塞进核心 #42；核心只提供 `svc ui --plugin <id>` 和
  官方三平台安装包。

## Considered options

- **坚持 `webview/webview` + 自写三平台托盘**：保持 #8，但托盘/菜单/多窗口要手写三套；
  Linux 的 AppIndicator 兼容性风险最高，且没有了 #8 最主要的收益（只依赖一个 C 头文件）。
- **Tauri 2**：功能最全，但带应用模型、配置、插件权限与自带打包器，和单二进制/体积约束
  冲突；对「一个薄客户端」过重。
- **系统浏览器 app 窗口 + 原生托盘**：最轻，但没有嵌入式 WebView，偏离 #8 与 #17 的
  「系统引擎薄壳」；托盘仍需原生代码。

## Consequences

- #8 的「webview/webview」结论被本 ADR 取代；研究笔记仍保留作为当时的证据。
- 桌面 Linux 构建从此需要 `libwebkit2gtk-4.1-dev`（运行时本来就需要 WebKitGTK）；#42
  的打包流水线负责准备 sysroot/构建依赖。
- `gui` 不是 default：`cargo build` 还是核心/嵌入式面；桌面安装包必须显式
  `--features gui`，CI 需要一条单独的桌面编译门。
- 托盘在无桌面会话/无 AppIndicator 的 Linux 上可能创建失败；失败时客户端不隐藏主窗口，
  关最后一个窗口即退出客户端，不留后台进程。
- 快捷方式的路径记录在每用户索引里；升级/改名/卸载时只清理自己创建的文件。
- 自动启动 daemon 需要 `svc` 旁边有 `svcd` 入口；缺失时窗口显示启动失败页并提示重新安装。
  自动启动只调用 `svcd start`，不在客户端内复刻 daemon 的启动逻辑。
- 托盘命令来自签名 manifest，按 shell 命令执行；插件本来就拥有同等的进程执行权，客户端
  不额外提权。`close_action` 是全局配置，不按插件单独覆盖。
- `desktop` 是 L5 的客户端入口，不服务外部请求；它只为每用户单实例持有一个 loopback 监听与私有 state，退出时释放。这条客户端例外记在 `docs/architecture.md` §7，不改「L5 不拥有连接」的服务端含义。
