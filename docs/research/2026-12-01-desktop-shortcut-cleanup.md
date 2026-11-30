# 桌面快捷方式清理：删完之后要不要通知外壳、怎么认出"自己的文件"

日期：2026-12-01。针对 issue #371（`svc ui shortcut` 索引与插件卸载/改名对账）
与 ADR-0036 的承诺「只清理自己创建的文件」。

问题：程序化删掉自己写的 `.lnk` / `.desktop` / `.app` 之后，桌面与文件管理器会不会留下
幽灵图标、缓存或注册记录，需不需要显式通知？三种格式各自有什么可靠的所有权标记？
主流桌面软件在卸载时又是怎么清快捷方式的？
本文只跟一手来源：Microsoft Learn 与 Windows SDK 头文件、freedesktop.org 规范、
Apple 官方文档（含 archived 编程指南）、XDG trash 规范。

**一句话结论：删除本身在三个平台都不需要"反注册"仪式——Windows 只需要一次
`SHChangeNotify(SHCNE_DELETE, SHCNF_PATHW, …)`（现在缺）；Linux/macOS 没有可调用的刷新或反注册 API，
直接删文件就是正确做法；真正要守住的是"只删索引里记过、且文件名被校验过的那个文件"，
格式内的 X- key / CFBundleIdentifier / 描述串只能当二次校验，不能当唯一凭据。**

## 对 #371 的直接结论

1. **Windows 删除后要发 `SHCNE_DELETE`，不是 `SHCNE_UPDATEITEM`。** MS 文档在
   `SHCNE_UPDATEITEM` 词条里明写「If a nonfolder item has been created, **deleted**, or renamed,
   use `SHCNE_CREATE`, **`SHCNE_DELETE`**, or `SHCNE_RENAMEITEM`, respectively, instead」，
   即 `UPDATEITEM` 只配"仍然存在且未改名"的项。现在 `write_shortcut` 创建时发的是
   `UPDATEITEM`（`src/desktop/shortcut.rs:456-475`），而**两条删除路径都完全没发通知**：
   改名迁移（`shortcut.rs:208-218` → `:216`）与显式删除（`shortcut.rs:231-241` → `:238`）。
   来源：https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shchangenotify
   （SDK 头里 `SHCNE_DELETE = 0x00000004L`、`SHCNE_UPDATEITEM = 0x00002000L`，
   `shlobj_core.h` 10.0.22621.0 :1983 / :1994）。

2. **不要用 `SHCNE_ASSOCCHANGED` 或 `SHCNE_UPDATEDIR` 代替。** `ASSOCCHANGED` 的契约是
   「**必须** `SHCNF_IDLIST`、`dwItem1`/`dwItem2` **必须 NULL**」，语义是文件关联/处理器变化，
   Remarks 里唯一的缓存条款也只是「注册了新的 handler 时必须发它，让 Shell 作废图标与缩略图缓存」；
   它描述的不是"某个已存在文件被删了"。单文件删除配 `SHCNF_PATH`（Unicode 下就是 `SHCNF_PATHW`）。
   同上链接；（`SHCNF_PATHW = 0x0005`、`#define SHCNF_PATH SHCNF_PATHW`，`shlobj_core.h` :2038 / :2048）。

3. **Linux 直接 `unlink`，不必进回收站、不必 `chmod -x`。** 没有跨桌面的"我删了桌面文件"通知 API；
   桌面视图靠文件管理器自己的目录监视刷新（KDE 的 `KDirWatch` 文档明说
   "The implementation uses the INOTIFY functionality on LINUX"，且"when files therein are created
   or **deleted**"即发 `dirty()`）。回收站按定义是"用户删除"的存储（`Trashing — a "delete" operation
   in which files are transferred into the Trash can`），程序清理往里塞只会写一堆 `.trashinfo` 噪声。
   来源：https://api.kde.org/kdirwatch.html 、
   https://specifications.freedesktop.org/trash/latest/ .

4. **`.desktop` 里的 `X-Svcd-Plugin-Id` 合法，保留。** Desktop Entry Spec §12 规定自用字段应以
   `X-<PRODUCT>` 前缀（例 `X-NewDesktop-Foo`）；§3 还规定实现「MUST not remove any fields from the
   file, even if they don't support them」，所以别的桌面重写文件时也不能把我们的 key 删掉。
   注意：桌面目录里的 `.desktop` **没有** desktop file ID（§2.1 只给 `$XDG_DATA_DIRS/applications`
   下的文件编号），所以不能靠 ID 反查，只能靠文件内容与索引。
   来源：https://specifications.freedesktop.org/desktop-entry/latest-single/ .

5. **所有权判据的优先级：索引 > 文件名约束 > 格式内标记。** 索引里已经有安全闸门
   （`valid_file`：非空、不以 `.` 开头、不含 `/`、路径只有一段，`shortcut.rs:329-335`），
   这让 `dir.join(file)` 的 unlink 不可能越出桌面目录——这条比任何格式内标记都硬。格式内标记
   （Windows 描述串 / `X-Svcd-Plugin-Id` / `CFBundleIdentifier`）都会被用户或别的程序改掉，
   所以建议：标记存在且匹配才删文件；标记缺失或不匹配时**只删索引条目、不删文件**。
   来源：本仓代码 + 下面三节各自的一手条款。

6. **macOS 不要调 `lsregister -u` 当契约。** Apple 文档里没有任何"反注册 Launch Services"的 API：
   注册是自动的（Finder 发现即注册、开机/登录扫描 Applications 目录），显式注册用
   `LSRegisterURL`/`LSRegisterFSRef`，而反注册连提都没提；`lsregister` 是未公开的命令行工具
   （developer.apple.com 搜不到）。删掉 bundle 目录即可，残留记录没有一手文档背书 → 列进"不确定"。
   来源：https://developer.apple.com/library/archive/documentation/Carbon/Conceptual/LaunchServicesConcepts/LSCConcepts/LSCConcepts.html .

7. **顺带的实现债：现在删文件失败是静默的。** `remove_path`（`shortcut.rs:610-616`）把
   `remove_file`/`remove_dir_all` 的错误 `let _ =` 掉，调用方随后照常 `index.save()`
   （`:238-239`）。对账/清理必须区分"文件已删/本来就不在/删失败"：删失败就保留索引项，
   否则索引丢掉记录、桌面上留下永远没人认领的孤儿文件。

## Windows

### 现状事实

| 断言 | 对本仓的含义 | 来源 |
| --- | --- | --- |
| `SHChangeNotify` 的用途：「Notifies the system of an event that an application has performed. An application **should** use this function if it performs an action that may affect the Shell」 | 程序删了桌面项就是"影响 Shell 的动作"，属于该通知的射程 | [SHChangeNotify](https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shchangenotify) |
| `SHCNE_DELETE`：「A nonfolder item has been deleted.`SHCNF_IDLIST` or `SHCNF_PATH` must be specified… `dwItem1` contains the item that was deleted. `dwItem2` is not used and should be NULL」 | 参数形态就是 `(SHCNE_DELETE, SHCNF_PATHW, wide_path, NULL)`，和现有 `notify_shell` 一模一样，只换事件 | 同上 |
| `SHCNE_UPDATEITEM`：「An **existing** item … has changed, but the item still exists and has not been renamed… If a nonfolder item has been created, deleted, or renamed, use SHCNE_CREATE, SHCNE_DELETE, or SHCNE_RENAMEITEM, respectively, instead」 | 创建时用 UPDATEITEM 没错（文件已存在）；删除时用它是错配 | 同上 |
| `SHCNE_ASSOCCHANGED`：「A file type association has changed. **SHCNF_IDLIST must be specified**… `dwItem1` and `dwItem2` are not used and **must be NULL**」；Remarks：「Applications that register new handlers of any type must call SHChangeNotify with the SHCNE_ASSOCCHANGED flag to instruct the Shell to invalidate the icon and thumbnail cache」 | 这是"处理器/缓存作废"事件，签名与单文件删除不兼容；这是 MS 文档里**唯一**关于图标/缩略图缓存的条款，它并不是在说"删文件要刷缓存" | 同上 |
| 头文件事实：`SHCNF_PATHW 0x0005`，`#ifdef UNICODE #define SHCNF_PATH SHCNF_PATHW` | 本仓用的 `SHCNF_PATHW` 与文档里的 `SHCNF_PATH` 是同一件事；没有"用错宽窄字符"的问题 | Windows SDK 10.0.22621.0 `um/shlobj_core.h` :2038 / :2048 |
| Shell link 是二进制文件，「When a link file is deleted, the corresponding object is not affected」 | 删 `.lnk` 不会连坐目标程序，这正是清理想要的 | [Shell Links](https://learn.microsoft.com/en-us/windows/win32/shell/links) |

### 删除后的刷新

- **MS 文档只给出"应用应该发通知"这一条义务，没有任何一句说 Explorer 会自己发现外部删除。**
  所以"不发通知就必留幽灵图标"与"不发通知也没事"两种说法都缺一手依据（见"不确定"）。
  但 `SHCNE_DELETE` 的存在与措辞已经把"删除该发什么"钉死了，成本又是一次同步调用，
  没有理由不发。
- **图标缓存**：文档层面能引的只有 `SHCNE_ASSOCCHANGED` 那条 Remarks（作废图标/缩略图缓存），
  它服务的是"注册了新 handler"。本仓删掉 `.lnk` 后不再需要它的图标，真正会残留的是
  **Shell 对该路径的显示缓存**——文档没有描述这种 per-item 缓存的失效条件，故不臆断，
  只按事件语义发 `SHCNE_DELETE`。
- `SHCNF_FLUSH`：文档说「The function should not return until the notification has been delivered
  to all affected components」，`SHCNF_FLUSHNOWAIT` 是"开始投递就返回"。清理是低频操作，
  若要"删完立刻截图/立刻 list 就是干净"，可以按需加 `SHCNF_FLUSH`；不加不构成错误（同上链接）。

### 所有权标记

| 载体 | 可靠性 | 一手依据 |
| --- | --- | --- |
| 我们自己的 `shortcuts.json` + `valid_file` 文件名约束 | **最高**：唯一能证明"这个文件是我写的"的账本，且路径无法越界 | 本仓 `shortcut.rs:329-345`；issue #371 的期望也是"只清理索引里记录过的" |
| `IShellLink::SetDescription`（描述串） | **高**：MS 明确说它可以放任意文本、且用户看不到——「Shortcuts have descriptions, but the user never sees them. An application can use a description to store any text information」 | [Shell Links](https://learn.microsoft.com/en-us/windows/win32/shell/links) |
| `SetArguments`（本仓写的是 `ui --plugin <id>`） | **中**：语义上是启动参数，不是标记；但内容稳定可读，能当交叉校验 | 同上（"A link file contains command-line arguments…"） |
| `SetName` / 文件名 | **低**：本仓 `set_name(target.name)` 把显示名写进 link，文件名是清洗后的显示名，改名/重名都会变 | 同上（"The shortcut's name… is actually the file name of the shortcut itself"） |

**本仓的硬限制：`mslnk 0.1.8` 没有 `set_description`。** 该 crate 的方法只有
`new / create_lnk / arguments / header / header_mut / icon_location / linktarget_mut / name /
relative_path / set_arguments / set_icon_location / set_name / set_relative_path / set_working_dir /
working_dir`，并且 `create_lnk` 的文档注明「this doesn't save any `ExtraData` entries」。
要用描述串当标记，得直接走 `IShellLink`（或换库），这是实现成本，不是可行性问题。
来源：https://docs.rs/mslnk/latest/mslnk/struct.ShellLink.html .

### 风险

- **重写会丢未知数据**：`mslnk` 的 `create_lnk` 不保存 `ExtraData`，所以"读旧文件→改→写回"这条路
  在本仓等价于重建；用它做核对时必须只读、不写回。
- **桌面目录取法**：Known Folders 文档给的 `FOLDERID_Desktop` 默认路径是 `%USERPROFILE%\Desktop`，
  且 Installation Context 页提醒「Beginning with Windows Vista, applications should use
  `SHGetKnownFolderPath`」——桌面可能被重定向（OneDrive/域策略）。本仓走 `XDG_DESKTOP_DIR` /
  `SVCD_UI_DESKTOP_DIR`（`src/desktop/paths.rs:45`），是另一套来源；`shortcuts.json` 记的是
  相对文件名，所以即使桌面被改道"清理"也只会落到当前解析出的目录里，不会误删别处。
  来源：[KNOWNFOLDERID](https://learn.microsoft.com/en-us/windows/win32/shell/knownfolderid) 、
  [Installation Context](https://learn.microsoft.com/en-us/windows/win32/msi/installation-context) .
- **失败无声**：见"直接结论 7"。凡是清理路径，都要把 `remove_path` 的返回值用起来。

## Linux（freedesktop 桌面）

### 现状事实

| 断言 | 对本仓的含义 | 来源 |
| --- | --- | --- |
| 自用 key 应以 `X-<PRODUCT>` 前缀：「If one particular party wishes to add a field for personal use, they should prefix the key with the string `X-_PRODUCT_`, e.g. `X-NewDesktop-Foo`」 | `X-Svcd-Plugin-Id` 符合约定 | [Desktop Entry Spec 1.5](https://specifications.freedesktop.org/desktop-entry/latest-single/) §12 |
| 「Compliant implementations **MUST not remove** any fields from the file, even if they don't support them… if the file is "rewritten", they will be included」 | 别的桌面重写条目时不能丢掉我们的 key；这也是选 X- key 当标记的原因 | 同上 §3 |
| desktop file ID 只对 `$XDG_DATA_DIRS` 的 `applications/` 下文件成立；「If the desktop file is not installed in an applications subdirectory… it does not have an ID」 | 桌面上的 `.desktop` 没有 ID，不能按 ID 反查，只能按文件内容 + 索引 | 同上 §2.1 |
| `Hidden`：「It means the user deleted (at their level) something that was present (at an upper level)… This can also be used to "uninstall" existing files (e.g. due to a renaming) - by letting `make install` install a file with `Hidden=true`」 | 规范给的"撤销一个系统级条目"的手段是写 `Hidden=true` 存根，而不是删别人的文件；只适用于 `applications/` 场景，与桌面文件无关 | 同上 §6 |
| `TryExec`：「Path to an executable file on disk used to determine if the program is actually installed… If the file is not present or if it is not executable, the entry may be ignored」 | 它判的是**程序装没装**，不是"某个插件还在不在"，对 #371 的对账没有帮助（别指望它替我们隐藏条目） | 同上 §6 |
| Trash 的定义：「Trashing — a "delete" operation in which files are transferred into the Trash can」；实现「MUST NOT erase the file without user confirmation」 | 回收站是用户删除的容器；程序化清理不需要它，也不该替用户决定"可恢复" | [Trash Spec 1.0](https://specifications.freedesktop.org/trash/latest/) §4 |

### 删除后的刷新

- **没有可调用的通知 API。** 桌面上的文件只是文件系统里的一个条目，视图刷新是文件管理器自己的事。
  KDE 的官方文档把机制讲明了：`KDirWatch`「The implementation uses the INOTIFY functionality on LINUX」，
  「When a watched directory is changed, i.e. when files therein are created or deleted, KDirWatch will
  emit the signal dirty()」（https://api.kde.org/kdirwatch.html ）。
- GNOME 侧对应的是 GIO 的目录监视：`g_file_monitor_directory`「Obtains a directory monitor for the
  given file. This may fail if directory monitoring is not supported」
  （https://docs.gtk.org/gio/method.File.monitor_directory.html ）。具体是 Nautilus/桌面扩展还是
  Thunar 在监听、刷新延迟多少，规范层没有任何约定（见"不确定"）。
- **为什么不必 `chmod -x`**：`chmod -x` 只影响"能不能从桌面启动"（GNOME 还把"可执行 + 受信任"
  当启动前提），文件仍然可见——它解决不了"图标还在"，只是把快捷方式变成点不动的死文件。
  删除是最小动作，且与索引语义一致。
- **为什么不必进回收站**：进回收站要给每个文件写 `.trashinfo`、要处理跨设备复制/命名冲突
  （Trash Spec §5-§6），收益是"用户能撤销一次程序清理"；对"插件已卸载"这种场景，索引本身就是
  可重建的账本（下次 `add` 会再建），所以直接 unlink 更符合语义。

### 所有权标记

- `X-Svcd-Plugin-Id=<id>`：**主力标记**，合法、可读、规范保护。
- `Exec=` 里的 `--plugin <id>`：**可当交叉校验**（与 Windows 的 arguments 同源思路）。
- `Name=` / 文件名：**不可靠**，是显示名清洗后的产物（`sanitized_stem`，`shortcut.rs:290-318`），
  插件改名就会变——这正是 issue 里"改名后要清理旧文件"的成因。
- 组合建议：文件存在 + 索引有记录 + `X-Svcd-Plugin-Id` 匹配 → 删；key 不匹配或缺失 →
  只清索引项。**不要**只凭文件名匹配就删。

### 风险

- 用户可以把 `.desktop` 拷走/改名放到别处，也可以手改 `Exec`；此时"索引里的文件名"仍指向
  桌面上的那个路径，删它是对的（我们创建过），但**标记校验会失败**——按上面的规则只清索引，
  避免删掉用户已经改造成别的东西的文件。
- 非 UTF-8 文件名/长名字在部分文件管理器里有历史坑，但本仓写的是自己清洗过的 ASCII 安全名
  （保留原名里的非 ASCII 字符），不构成新风险。

## macOS

### 现状事实

| 断言 | 对本仓的含义 | 来源 |
| --- | --- | --- |
| Launch Services 维护一个数据库，记录所有应用的信息；「Whenever a new application becomes known to the system (such as when the user drags it from an installation disk into the Applications folder), the application is registered with Launch Services」 | 桌面上的 `.app` 会被注册，我们的 launcher bundle 也在其中 | [LSCConcepts](https://developer.apple.com/library/archive/documentation/Carbon/Conceptual/LaunchServicesConcepts/LSCConcepts/LSCConcepts.html) |
| 注册是自动的：「A built-in background tool, run whenever the system is booted or a new user logs in…」；「The Finder automatically registers all applications as it becomes aware of them, such as when they are dragged onto the user's disk or when the user navigates to a folder containing them」 | 安装/拷贝后**不需要**我们注册，也就不存在"必须配对反注册"的对称义务 | 同上 |
| 显式注册才需要 API：`LSRegisterFSRef` / `LSRegisterURL`，`inUpdate` 控制"无条件重注册/只在 mtime 更新时"；「After making any significant change… you should either reregister… or update the modification time」 | 只有"改了 bundle 内容"才需要主动注册；删除没有任何对应函数 | [LSCTasks](https://developer.apple.com/library/archive/documentation/Carbon/Conceptual/LaunchServicesConcepts/LSCTasks/LSCTasks.html) |
| `CFBundleIdentifier`：「uniquely identifies the bundle. Each distinct app or bundle on the system must have a unique bundle ID… Launch Services uses the bundle identifier to locate an app capable of opening a particular file, using the first app it finds with the given identifier」；字符集限 `A-Z a-z 0-9 - .`，建议 reverse-DNS | 本仓 `com.webxxxxx.svcd.plugin.<id>`（`shortcut.rs:529`）符合形态，且能当所有权标记 | [Core Foundation Keys](https://developer.apple.com/library/archive/documentation/General/Reference/InfoPlistKeyReference/Articles/CoreFoundationKeys.html) |
| FSEvents 是目录粒度的：「the granularity of notifications is at a directory level. It tells you only that something in the directory has changed, but does not tell you what changed」；「not designed for finding out when a particular file changes」（那该用 kqueue） | 即便 Finder 用 FSEvents，也不会有人给我们"某个 .app 被删"的回调；监听不是应用该做的事 | [FSEvents 概述](https://developer.apple.com/library/archive/documentation/Darwin/Conceptual/FSEvents_ProgGuide/TechnologyOverview/TechnologyOverview.html) |

### 删除后的刷新

- **删 `.app` 就是删一个目录树**，Finder 下一次刷新目录时它就不在了；没有任何 API 需要调用，
  也没有官方"通知 Finder 某个 bundle 消失"的入口。
- Launch Services 数据库里那条记录：Apple 文档没有描述删除后的清理时机，也没有提供删除 API
  （见"不确定"）。`lsregister -u` 是社区通用的补救手段，但它是**未公开的命令行工具**
  （`/System/Library/Frameworks/CoreServices.framework/.../LaunchServices.framework/Support/lsregister`），
  Apple 文档站查不到它，不建议写进产品路径；最多作为"用户求助时可提一句"的知识。
- Dock 固定项、Spotlight 索引同理：没有一手文档说明删除后的行为，全是实现细节。

### 所有权标记

- `CFBundleIdentifier`：**主力标记**，文档规定唯一且系统用它识别 app；读 `Contents/Info.plist`
  即可核对。注意它必须保持 UTI 字符集，本仓的 `com.webxxxxx.svcd.plugin.<plugin id>`
  若 plugin id 含非法字符（下划线、空格）就不再是合法 UTI——这是 `xml_escape` 之外的独立风险。
- `Contents/MacOS/launch` 里的 `--plugin <id>`：**可当交叉校验**（与另两平台同思路）。
- `CFBundleName` / 目录名：**不可靠**，改名即变。

### 风险

- 删除是 `remove_dir_all` 语义（`remove_path`，`shortcut.rs:610-616`）：这是**删一整棵目录树**，
  比另两个平台危险得多。前提是"这个路径确实是本仓 `write_shortcut` 创建的 bundle"
  （`Contents/Info.plist` + `Contents/MacOS/launch` 存在、bundle id 匹配），
  仅凭索引里的目录名不够——用户完全可能在那里放了个同名目录。
- bundle id 里拼接 plugin id 未做字符集清洗（见上），一旦插件 id 带 `_` 或非 ASCII，
  Info.plist 里的标识就不合法，系统可能不认这个 app；这会让"按 bundle id 校验所有权"也失效。
- 桌面上放 `.app` 不是 Apple 推荐位置（推荐 `/Applications`），用户可能把 bundle 拖走；
  索引记的是"当时创建的路径"，清理时找不到文件属正常情况，按"幂等删除"处理即可。

## 卸载清理的通行做法

### Windows：安装数据库记账，组件状态驱动

| 断言 | 对本仓的启示 | 来源 |
| --- | --- | --- |
| Shortcut 表：「The installer uses the installation state of the component specified in this column to determine whether the shortcut is created or deleted」 | MSI 不扫文件系统猜"哪些快捷方式是自己的"，它记账、按组件状态增删——和 `shortcuts.json` 是同一个思路 | [Shortcut Table](https://learn.microsoft.com/en-us/windows/win32/msi/shortcut-table) |
| RemoveShortcuts：「manages the removal of an advertised shortcut whose feature is selected for uninstallation or a nonadvertised shortcut whose component is selected for uninstallation」 | 卸载时的入口是"组件消失"，不是"路径存在" | [RemoveShortcuts Action](https://learn.microsoft.com/en-us/windows/win32/msi/removeshortcuts-action) |
| RemoveFile 表用于"非 InstallFiles 装的文件"：「The RemoveFiles action can also remove author-specified files that are not installed by the InstallFiles action」；`InstallMode` 有 `msidbRemoveFileInstallModeOnRemove`(0x002) 等 | 需要清"安装器自己也没装的杂项文件"时，才用 RemoveFile；语义上与我们"清自己创建的快捷方式"对应 | [RemoveFile Table](https://learn.microsoft.com/en-us/windows/win32/msi/removefile-table) 、[RemoveFiles Action](https://learn.microsoft.com/en-us/windows/win32/msi/removefiles-action) |
| 每用户 vs 每机器：「Shortcuts are installed only to that user's profile」（`ALLUSERS=""`）vs「Shortcuts are installed to the All Users profile」；`DesktopFolder` 分别是 `FOLDERID_Desktop` 与 `FOLDERID_PublicDesktop` | 每用户快捷方式只属于一个用户的 profile：没有管理员权限的卸载者（普通用户）**只能**清自己那份，这正是本仓"每用户索引"的定位 | [Installation Context](https://learn.microsoft.com/en-us/windows/win32/msi/installation-context) |

### Linux：系统级归包管理器，用户级归应用自己

- **系统级**：`.desktop` 装在 `/usr/share/applications`（属于 `$XDG_DATA_DIRS`），由包管理器
  在卸载时删掉它自己装的文件——这类文件有 desktop file ID，规范也给了"不想显示就写
  `Hidden=true` 存根"的官方套路（Desktop Entry Spec §6）。所以系统级清理**不需要应用写代码**。
- **用户级**：桌面/家目录里的 `.desktop` 没有任何包管理器/安装数据库在管，也没有 ID；
  想清理只能由创建它的程序自己删。这正是 #371 要补的那条路。
- 顺带：规范没有"用户级安装数据库"这种东西，`~/.local/share/applications` 里应用自己装的条目
  也归应用自己删。

### macOS：`.app` 删除即卸载，`pkg` 没有官方 postremove

- 对用户而言，"卸载 app"就是把它从 Finder 里拖进废纸篓（Apple 支持页的标题即
  "Delete or uninstall apps on Mac"，正文本次抓取被 JS 截断，见"不确定"）。
- `pkg`/Installer 的机制是"记录 receipt + 执行包内脚本"，官方脚本相位（preinstall/postinstall/
  preupgrade/postupgrade 一类）里没有"卸载时执行"的相位；Apple 也没有提供"卸载包"的官方 API。
  所以走 pkg 的软件想清残留，只能：自己记录安装过什么（例如 LaunchAgent/自建账本），
  或在 `pkgutil --forget` 之后由用户手工清。**这一段的"没有 postremove"结论本次没有取到
  可引的一手页面，故只作为工程共识记录，不作结论使用**（见"不确定"）。

### 本质差别（可直接写进 #371 的 ADR 注记）

- **系统级有权威账本**：MSI 的 Component/Shortcut 表、dpkg/rpm 的文件清单——"谁装了什么"
  由安装数据库回答，清理 = 按账本删。
- **用户级没有权威账本**：操作系统不记录"这个 `.desktop` 是谁写的"，文件内容里也没有可信签名。
  因此用户级快捷方式的所有权账本**只能由应用自己维护**（本仓的 `shortcuts.json`），
  这就是为什么"绝不碰未知文件"必须靠自己的索引 + 文件名/标记校验，而不能靠扫目录猜。
- 推论：索引损坏或丢失时应"什么都不删"（宁可留孤儿文件），而不是退化成"按名字猜着删"。

## 不确定或没找到一手来源的点

1. **Windows：不发 `SHChangeNotify` 到底会不会留下幽灵图标 / 陈旧图标缓存。**
   MS 文档只说应用"should"通知，没有任何一句说 Explorer 靠什么机制感知外部删除。
   （实测需要 Windows 桌面 + Explorer 才能判定，本次未做。）因此"必须发"这条的强度是
   "文档明确规定了该发的事件 + 成本极低"，不是"文档承诺不发就坏"。
2. **Windows per-item 图标缓存（IconCache/thumbcache）对单文件删除的失效条件**：文档无描述；
   `SHChangeNotify` 的 Remarks 只覆盖 `SHCNE_ASSOCCHANGED` 与"新 handler"这一种情形。
3. **`SHCNF_FLUSH` 是否必要**：文档只描述语义（同步送达 vs 开始投递即返回），
   没说清理场景必须加。
4. **Linux：GNOME/桌面扩展、XFCE 具体用哪个监视后端、刷新延迟多少**：没有规范或官方文档承诺；
   本次只拿到 KDE 的 `KDirWatch`=inotify 与 GIO 的目录监视 API 存在性。
5. **Linux：`.desktop` 的"可执行位 + 受信任"作为从桌面启动的前提**：GNOME 侧的实际行为
   没有官方文档可引（本次未取到），文中只当作"`chmod -x` 不能让它消失"的推论使用。
6. **macOS：删除 `.app` 之后 Launch Services 记录、Dock 固定项、Spotlight 索引的实际残留与清理时机**：
   Apple 没有文档化；`lsregister` 未公开（Apple 文档站无条目，仅有大量第三方博客）。
7. **macOS：`.app` 拖进废纸篓即卸载** 这条只拿到了 Apple 支持页的标题
   （https://support.apple.com/en-us/102610 ，正文由 JS 渲染，抓取被截断）。
8. **macOS：`pkg` 没有官方"卸载/卸载后脚本"** 本次没取到可引的一手页面（Installation 相关文档
   这次也没抓到正文）；`pkgutil --forget` 只有本机 man 页可证，未作为结论使用。
9. **`mslnk 0.1.8` 之外的选择**（直接 `IShellLink` 或用别的 crate 才能写描述串）：
   属实现选型，未评估各方案成本。

## 参考链接清单

Windows / MSI（Microsoft Learn 与 SDK 头文件）

- SHChangeNotify（`SHCNE_*` / `SHCNF_*` 的权威词条）：
  https://learn.microsoft.com/en-us/windows/win32/api/shlobj_core/nf-shlobj_core-shchangenotify
- Shell Links（link 文件内容、描述串可用于存任意文本、删 link 不影响目标）：
  https://learn.microsoft.com/en-us/windows/win32/shell/links
- [MS-SHLLINK] Shell Link (.LNK) Binary File Format：
  https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-shllink/16cb4ca1-9339-4d0c-a68d-bf1d6cc0f943
- KNOWNFOLDERID（`FOLDERID_Desktop` / `FOLDERID_PublicDesktop`）：
  https://learn.microsoft.com/en-us/windows/win32/shell/knownfolderid
- Installation Context（每用户 vs 每机器、Shortcut/DesktopFolder 重定向）：
  https://learn.microsoft.com/en-us/windows/win32/msi/installation-context
- Shortcut Table：https://learn.microsoft.com/en-us/windows/win32/msi/shortcut-table
- RemoveShortcuts Action：https://learn.microsoft.com/en-us/windows/win32/msi/removeshortcuts-action
- RemoveFile Table：https://learn.microsoft.com/en-us/windows/win32/msi/removefile-table
- RemoveFiles Action：https://learn.microsoft.com/en-us/windows/win32/msi/removefiles-action
- 本机 Windows SDK 头文件 `10.0.22621.0/um/shlobj_core.h`（`SHCNE_DELETE` :1983、
  `SHCNE_UPDATEITEM` :1994、`SHCNE_ASSOCCHANGED` :2015、`SHCNF_PATHW` :2038、
  `#define SHCNF_PATH SHCNF_PATHW` :2048）——本机安装的官方头文件，非网页来源
- `mslnk` crate 文档（方法清单、`create_lnk` 不保存 ExtraData）：
  https://docs.rs/mslnk/latest/mslnk/struct.ShellLink.html

Linux / freedesktop

- Desktop Entry Specification 1.5（§2.1 文件 ID、§3 不得丢弃字段、§6 `Hidden`/`TryExec`、
  §12 `X-` 扩展）：
  https://specifications.freedesktop.org/desktop-entry/latest-single/
- Trash Specification 1.0（trash 的定义、`$XDG_DATA_HOME/Trash`、失败不得静默擦除）：
  https://specifications.freedesktop.org/trash/latest/
- KDE `KDirWatch`（「uses the INOTIFY functionality on LINUX」、目录内容增删发 `dirty()`）：
  https://api.kde.org/kdirwatch.html
- GIO `g_file_monitor_directory`：
  https://docs.gtk.org/gio/method.File.monitor_directory.html

macOS

- Launch Services Programming Guide — Concepts（LS 数据库、注册时机、Info.plist 键）：
  https://developer.apple.com/library/archive/documentation/Carbon/Conceptual/LaunchServicesConcepts/LSCConcepts/LSCConcepts.html
- Launch Services Programming Guide — Tasks（`LSRegisterFSRef`/`LSRegisterURL`、`inUpdate`）：
  https://developer.apple.com/library/archive/documentation/Carbon/Conceptual/LaunchServicesConcepts/LSCTasks/LSCTasks.html
- Information Property List Key Reference — Core Foundation Keys（`CFBundleIdentifier` 唯一性、
  字符集、reverse-DNS）：
  https://developer.apple.com/library/archive/documentation/General/Reference/InfoPlistKeyReference/Articles/CoreFoundationKeys.html
- File System Events Programming Guide — Technology Overview（目录粒度、不适合单文件）：
  https://developer.apple.com/library/archive/documentation/Darwin/Conceptual/FSEvents_ProgGuide/TechnologyOverview/TechnologyOverview.html
- Apple 支持：Delete or uninstall apps on Mac（仅取到标题，正文未取到）：
  https://support.apple.com/en-us/102610

本仓（代码事实，非外部来源）

- `src/desktop/shortcut.rs`：`create_in` :196-221、`remove_in` :231-241、`list` :243-259、
  `pick_file` :265-292、`sanitized_stem` :294-318、`valid_file` :329-335、`write_shortcut`(win) :428-454、
  `notify_shell` :456-475、`desktop_entry` :477-497、`macos_plist` :512-544、
  `remove_path` :610-616
- `src/desktop/paths.rs:45`（桌面目录来源：`XDG_DESKTOP_DIR` / `SVCD_UI_DESKTOP_DIR`）

来源抓取说明：`developer.apple.com/documentation/*` 的现代文档页由 JS 渲染，`web_fetch` 只拿到标题，
因此 Apple 侧结论一律引用 `library/archive` 的编程指南正文（同属 Apple 官方，但标注了 updated 日期：
LSCConcepts/LSCTasks 2013-12-16、Core Foundation Keys 2018-06-04、FSEvents 2012-12-13）。
`specifications.freedesktop.org` 的 `desktop-entry-spec/latest/` 会 302 到 `http://` 被拒绝跟随，
改用同一站点的 `desktop-entry/latest-single/`（内容为同一份 1.5 版规范）。
