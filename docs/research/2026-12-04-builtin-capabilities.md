# 内置 flow 能力 file / script / url：一手核对

调研日期：2026-12-04（Asia/Shanghai）。范围：只回答「在现有 `orchestrate` feature 下新增内置能力 file / script / url」时，一手来源说了什么；**不含产品决定**。
方法：Linux man-pages、Rust std 文档、Microsoft Learn、rustls / crate 文档；仓库侧读 ADR 与 architecture。每条断言后给来源与「访问 2026-12-04」。凡推断标「推断」，凡未取到原文标「未确认」。

---

## 0. 先钉正一处与简报不符的事实

- **ADR-0037 不是「核心不做出站网络」的 ADR**：它是 [`docs/adr/0037-console-store-seam.md`](../adr/0037-console-store-seam.md)，标题「控制台、商店与安装/更新事务的 seam」。它确实写了网络，但原话是「daemon 没有 TLS/HTTP 客户端（`selfinstall::upgrade` 的注释写明下载在 store）；「目录/网络」不能搬进核心」（同文件 :14）。**这是对商店/目录 seam 的边界陈述，不是一条独立的「核心永不出网」决定**；把它当成后者会把一个具体 seam 的结论放大成全局禁令。仓库里没有单独一条 ADR 标题含「出站/网络」。
- **C16 的真实原文**在 [`docs/core-selection-spec.md`](../core-selection-spec.md) :23 / :97 / :581：「**能力面只归 plugin**：core 是生命周期单元，不参与 `tools/call`」，core 定义里出现 `capabilities` 即拒绝加载。**它约束的是 core（`services.d`），不是 flow**——flow 自己的能力面由 [ADR-0014](../adr/0014-composite-service-v1-boundary.md) 定义为「0 或 1 个能力，显式映射到流入口」。把 C16 直接套到 flow 上是错位。

## 1. 仓库既有约束（决定形状的事实）

| 事实 | 出处 | 一句话结论 |
|---|---|---|
| 内核只有定义与判定，**不许出现进程、socket、文件** | `docs/architecture.md`:325、:334、:77 | file/script/url 的实现不能进 `kernel/`；内核只留「声明与判定」 |
| `platform` 可持有技术资源及其回收，但不许出现领域概念 | `docs/architecture.md`:334 | 真正的 fd/进程/TCP 只能在 `platform` 或 `orchestrate/ops` |
| `orchestrate` 是独立 feature，**依赖列表为空**（`orchestrate = []`） | `Cargo.toml`:15、:23；`docs/architecture.md`:304 | 现在开这个 feature 不引入任何第三方 crate；加 HTTPS 会第一次给它挂依赖 |
| lean 构建既无 HTTP 面也无编排，读到 `flow` 给出明确拒绝原因而不是静默接受 | `docs/architecture.md`:304 | 新能力必须能被 feature 关掉，且关掉时的失败是显式拒绝 |
| 新文件预算 **生产行 ≤ 700 / 总行 ≤ 1,200**，超预算的新文件直接红；存量白名单**只降不升** | `docs/agents/wide-refactor.md`:104；`tools/size-budget.json` | 一个能力一个模块；超了就拆，不能登记新白名单 |
| 单个 flow run 记录已经是「临时文件 → 0640 → rename」原子写；Windows 上先删再 rename | `src/orchestrate/ops/store.rs`:59-88（`save`） | 原子替换的写法在本仓已有先例，不是新问题 |
| 已有先例用 **canonicalize + 根目录越界检查** 挡 `.`/`..`/反斜杠/NUL | `docs/core-selection-spec.md`:266（plugin-ui 静态资源） | 这是「字符串级」检查；它挡不住 §2.2 的 TOCTOU，新能力若照抄会继承同一个窗口 |
| `$blob` 已定义「大字节不进帧」：帧上限 1 MiB，单 blob 上限 512 MiB，`SVCD_TEMP_DIR/incoming/` 交结果 | `GLOSSARY.md`:182；`docs/plugin-blob.md` | file 能力的**字节**走 blob，能力参数只带引用；这是既有词汇，不需要新机制 |
| 进程树设施已存在：Unix `process_group(0)`、停止前快照子孙；Windows `CreateJobObjectW` + `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` | `src/platform/host/process/{unix,windows}.rs`；[ADR-0031](../adr/0031-stop-tree-is-not-just-the-process-group.md) | script 能力的取消不该新写一套杀进程逻辑 |
| 能力必须声明 `effect` 与 `idempotent` | `src/kernel/contract.rs`:43-72 | 写文件/跑程序是 `Write` 且非幂等，直接影响编排的重试决策 |

## 2. file 能力

### 2.1 Linux `openat2(2)`：唯一「解析+打开返回 fd」的原语

- **`openat2` 自 Linux 5.6**，用于「让可信程序限制不可信路径的解析」——[openat2(2)](https://man7.org/linux/man-pages/man2/openat2.2.html)（访问 2026-12-04）。
- **`RESOLVE_BENEATH`**：解析结果任一组件不是 `dirfd` 的后代就失败；绝对符号链接与绝对 `path` 被拒绝，且该 flag 同时关掉 magic-link（`/proc/self/fd/*` 一类）解析。逃逸时返回 **EXDEV**（同上）。
- **`RESOLVE_IN_ROOT`**：把 `dirfd` 当根解析，效果「如同对该进程临时 `chroot`」，但**逐次 open 生效**，不像 `chroot(2)` 改整个进程的根；绝对路径按 `dirfd` 解释，`..` 顶到根就等于 `dirfd`（同上）。
- **`RESOLVE_NO_SYMLINKS`**：解析期间任何组件是符号链接即失败，**返回 ELOOP**，并隐含 `RESOLVE_NO_MAGICLINKS`（同上）。
- **这是唯一「解析与打开是同一次系统调用、返回 fd」的原语**：检查对象是 fd，不是路径字符串，所以不存在「检查完再按路径打开」的窗口（推断，直接来自 `openat2` 返回 fd 而 `canonicalize` 返回路径的签名差异）。
- 代价：`openat2` 是 Linux-only；`RESOLVE_CACHED` 之类还有 EAGAIN 语义（同页），非缓存路径要按「可能 EAGAIN」处理。

### 2.2 为什么 `std::fs` 单独不够

- **`std::fs::canonicalize` 在 Unix 就是 `realpath(3)`，在 Windows 是 `CreateFile` + `GetFinalPathNameByHandle`，返回 `PathBuf`**——[std::fs::canonicalize](https://doc.rust-lang.org/std/fs/fn.canonicalize.html)（访问 2026-12-04）。它给出的是**路径字符串**，之后每一次 `File::open` 都是新的一次解析，两者之间路径组件可被替换 → 教科书式 TOCTOU（推断，由签名与 `realpath` 语义直接得出）。
- **`open(2)` 的 `O_NOFOLLOW` 只管最后一段**：「若 `path` 的尾组件是符号链接则失败（ELOOP）；**更早组件中的符号链接仍会被跟随**」——[open(2)](https://man7.org/linux/man-pages/man2/open.2.html)（访问 2026-12-04）。它与 `RESOLVE_NO_SYMLINKS`（全组件）不是一回事，这一条最容易被当成等价物。
- Rust std 没有「相对目录 fd 打开并限制在根内」的 API：`OpenOptions` 没有跨平台的 `openat` / `O_NOFOLLOW` 接口；Unix 侧要用 `std::os::unix::fs::OpenOptionsExt::custom_flags` 自己拼 flag（未确认：未逐条核对当前 std 版本是否已加只读的 `O_NOFOLLOW` 便捷方法）。
- 结论（推断）：**`std::fs` 能给「打开一个路径」，不能给「在根内打开一个路径」**；后者在 Linux 上是 `openat2`，在其他平台要另找原语或退化为「单线程 + 独占目录」的约定。

### 2.3 原子替换与权限

- **`rename(2)` 覆盖是原子的**：「若 `newpath` 已存在，它会被原子替换，另一个进程不会在某一刻发现它不存在」，但**同一文件系统内**才成立——[rename(2)](https://man7.org/linux/man-pages/man2/rename.2.html)（访问 2026-12-04）。
- **Rust `fs::rename`** 对应 Unix `rename`、Windows `MoveFileExW`（回退 `SetFileInformationByHandle`），并且「新名字在不同挂载点则失败」；Windows 分支的具体语义与 `FileRenameInfoEx` 支持有关——[std::fs::rename](https://doc.rust-lang.org/std/fs/fn.rename.html)（访问 2026-12-04）。
- **落盘耐久性要另做**：`fsync` 把修改过的内存页刷到设备，「即使系统崩溃或重启也能取回」——[fsync(2)](https://man7.org/linux/man-pages/man2/fsync.2.html)（访问 2026-12-04）。**rename 之后是否要 `fsync` 目录本身，man page 没有正面要求**（未确认，需按具体文件系统与崩溃模型单独定）。
- **权限位受 umask 影响**：`open` 的 `mode` 实得为 `(mode & ~umask)`，且只作用于之后的访问——[open(2)](https://man7.org/linux/man-pages/man2/open.2.html)（访问 2026-12-04）。仓库既有写法是显式 `0o640`（`src/orchestrate/ops/store.rs`:66-71），与这条一致。

### 2.4 Windows 的坑（都是路径/重解析点，不是权限）

- **重解析点（reparse point）**：`CreateFile` 指定 **`FILE_FLAG_OPEN_REPARSE_POINT`** 时，「若打开的既有文件是符号链接，返回的句柄是**符号链接本身**的句柄」；不指定则按目标处理——[Symbolic Link Effects on File Systems Functions](https://learn.microsoft.com/en-us/windows/win32/fileio/symbolic-link-effects-on-file-systems-functions)（访问 2026-12-04）。**这就是 Windows 侧「打开链接本身而不是目标」的对应机制**，与 `openat2` 的语义可对齐但不等价（没有「根」的概念）。
- **路径长度**：Windows 10 1607 之前上限是 `MAX_PATH` = 260；之后要改注册表或用组策略才能解除——[Naming Files, Paths, and Namespaces](https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file)（访问 2026-12-04）。同一页：**不要以空格或句点结尾**命名；**CON、PRN、AUX、NUL、COM1-9、LPT1-9 是保留设备名**，即使在目录里也按设备解析。
- **创建符号链接通常需要特权**（`SeCreateSymbolicLinkPrivilege` 或开发者模式）——**未确认**：未在 CreateSymbolicLinkW 页取到原文。含义是「Windows 上根内出现恶意链接」的门槛更高，但不能当作不存在。
- 结论（推断）：Windows 侧没有 `openat2` 的对等物；要么用 `FILE_FLAG_OPEN_REPARSE_POINT` 逐段打开并自己判「不在根内」，要么把 file 能力的语义收缩为「只允许根下已存在、无链接的普通文件」。

## 3. script / program 能力

### 3.1 `std::process::Command` 的准确语义

- **不经 shell，参数原样交给程序**：Rust std 原话「the argument is not passed through a shell, but given literally to the program」，因此引号、转义、分词、glob、变量替换**全部无效**——[std::process::Command](https://doc.rust-lang.org/std/process/struct.Command.html)（访问 2026-12-04）。
- **同页明确警告 Windows 的批处理**：「some applications such as `cmd.exe` and `.bat` files use a non-standard way of decoding arguments. They are therefore vulnerable to malicious input. In the case of `cmd.exe` this is especially important because a malicious argument can potentially run arbitrary shell commands.」——**这是「shell 注入边界」在一手文档里最直接的表述**（同上）。
- **`.bat` / `.cmd` 不能直接 exec**：CreateProcess 文档写「要运行批处理文件，必须启动命令解释器；把 `lpApplicationName` 设为 `cmd.exe`，`lpCommandLine` 设为 `/c` 加批处理文件名」——[CreateProcessW](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessw)（访问 2026-12-04）。（推断：因此「直接 `Command::new("x.cmd")`」不是受支持路径；具体错误码未确认。）
- **stdio 默认**：`output()` 「by default, stdout and stderr are captured」，且 **stdin 不继承**，子进程一读就立即 EOF——[Command::output](https://doc.rust-lang.org/std/process/struct.Command.html#method.output)（访问 2026-12-04）。
- **std 不提供输出上限**：`output()` 的语义是「等子进程退出并收集全部输出」（同页），没有任何字节上限参数 → 无界内存风险（推断，来自 API 面无 cap 参数）。**本仓已有对照物**：控制帧 1 MiB、HTTP body cap 413、blob 512 MiB 上限，说明「必须有 cap」是既有口径。

### 3.2 取消：job object 与进程组

- **`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`**：「若 job 指定该 flag，关闭最后一个 job 句柄会终止所有关联进程，然后销毁 job 对象」；job 本身在「最后一个句柄关闭且所有关联进程终止」时销毁——[Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)（访问 2026-12-04）。
- **本仓已实现**：`src/platform/host/process/windows.rs`:24-47 建 job 并设 `KILL_ON_JOB_CLOSE`；`cpu.rs` 另有 CPU 速率 job。Unix 侧 `unix.rs`:17-27 用 `process_group(0)`。
- **进程组不是树**：[ADR-0031](../adr/0031-stop-tree-is-not-just-the-process-group.md) 记录 `setsid` 出去的子孙会逃出组，所以停止 = 组 ∪ 停止瞬间快照的子孙（Linux 读 `/proc`，macOS `libproc`，Windows job 天然是树）。**script 能力若自己 spawn，取消语义必须复用这套，否则会出现「flow 报取消、子进程还在跑」**。

## 4. url 能力（HTTPS）

### 4.1 rustls 与根证书

- **rustls 实现 TLS 1.2 与 1.3 的 client 与 server**；**默认用 aws-lc-rs** 做密码学，而 aws-lc-rs「有额外的构建期依赖，例如 cmake」；`ring` 作为可选 feature；要作为默认 provider 需显式 `install_default()`——[rustls](https://docs.rs/rustls/latest/rustls/)（访问 2026-12-04）。**构建期含义**：交叉编译到三个 musl 目标时，aws-lc-rs 需要 cmake 与 C 工具链；这直接撞上本仓 `cargo-zigbuild` 的交叉路线（见 §5）。
- **rustls 只给 TLS 状态机**，TCP 由调用方提供（`Stream` / `StreamOwned` 适配已有 socket），所以「HTTPS」= rustls + 一个 HTTP 客户端，不是单个 crate。

**根存储的三档选择（原文对比表）**——[rustls-platform-verifier](https://docs.rs/rustls-platform-verifier/latest/rustls_platform_verifier/)（访问 2026-12-04）：

| 方案 | 根从哪来 | 是否跟 OS 更新 | 系统本地根 | 吊销 / distrust |
|---|---|---|---|---|
| `rustls-platform-verifier`（非 Linux/BSD） | OS 系统存储 | 是，由 OS 更新 | 支持 | 完整（继承每个来源的 distrust） |
| `rustls-native-certs` + webpki | OS 系统存储 | 是 | 支持（有例外） | **无**：所有根一视同仁 |
| `webpki-roots` + webpki | 编译进去的 Mozilla CA | **否**，手动更新 | 不支持 | 无 |

- 同页脚注：**Linux 走的是「系统 CA bundle 或用户提供的证书」+ webpki 校验，系统本地根记为「No」**——即 Linux 上这个 crate 并不提供 macOS/Windows 那样的完整 distrust 语义（同上）。
- `webpki-roots` 自述：「适合总能重新编译并立即部署的应用；**部署到终端用户、无法重编、或需要上线前认证的，应改用平台原生验证器**」，后者「额外支持 OS 提供的 CA 约束与吊销数据」——[webpki-roots](https://docs.rs/webpki-roots/latest/webpki_roots/)（访问 2026-12-04）。
- 体积：`webpki-roots` 把 Mozilla 根证书**编进二进制**，其静态数据体积未在本轮测量（未确认）。本仓已测的是 TLS 栈本体（见 §4.3）。

### 4.2 HTTP 客户端与重定向

- **ureq**：`max_redirects` **默认 10**，`max_redirects_will_error` **默认 true**（到上限报 `TooManyRedirects`）；`timeout_global` 预算「包含重定向与读 body」——[ureq ConfigBuilder](https://docs.rs/ureq/latest/ureq/config/struct.ConfigBuilder.html)（访问 2026-12-04）。
- **minreq**：**无默认 feature**；自述「作为一个极小库，minreq 的编写假设是**服务器行为良好**，对入站数据几乎没有纠错」，并建议连不可预知服务器时改用更健壮的库——[minreq](https://docs.rs/minreq/latest/minreq/)（访问 2026-12-04）。**其文档中没有重定向处理的描述**（未确认：可能是完全不跟随，需读源码确认）。
- **重定向的 SSRF 含义（推断，非引文）**：3xx 的 `Location` 由**对端**给出，HTTP 规范不要求它与原请求同源（[RFC 9110 §15.4](https://www.rfc-editor.org/rfc/rfc9110.html) 只定义 3xx 为 redirection）。因此「只允许某 host」的白名单若不逐跳校验，第一次 302 就能把请求带到任意地址；ureq 的 `max_redirects_will_error` 只控制次数，不控制目标。
- 另有两条同源风险（推断）：DNS 解析结果与连接目标之间不绑定（DNS rebinding），以及 `Location` 可为相对引用（须按基准 URI 解析）。两者都要求「校验发生在真正 connect 的那一跳」。

### 4.3 体积的实测事实（本仓已有）

[`docs/research/2026-11-12-embedded-1mb-runtime-feasibility.md`](2026-11-12-embedded-1mb-runtime-feasibility.md)（本机实测，rustls 0.23.x / ring）：

- lean PluginManager 形状 **496.8 KiB → 1,180.7 KiB**（2.4 倍）——**一条 rustls(ring) 约 +684 KiB**。
- 仅「tokio + rustls 的 TLS accept 循环」就是 **1,284.9 KiB**（相对 364.7 KiB 基准 +920.2 KiB）。
- 该笔记给的结论是「加 TLS 后 1 MB 预算不再现实」，并把「TLS 交给前置 terminator」作为落法。

**注意口径**：上面测的是 **TLS 终结（server）**，不是 HTTPS 客户端；客户端不需要 tokio，但同样要 rustls + provider + 根存储，**量级同阶（推断，未实测客户端）**。另：该笔记测的是 ring，aws-lc-rs 的体积本轮未测（未确认）。


## 5. 未确认项

1. **Rust std 是否在 Windows 上对 `.bat` / `.cmd` 做了隐式 `cmd.exe` 包装**：本轮只取到 Command 文档的「vulnerable」警告与 CreateProcess 的「必须显式起解释器」；未读 std 源码，未确认具体错误码。
2. **`fsync` 目录是否是 rename 之后的必需步骤**：fsync(2) 只讲文件数据落盘，没有正面要求目录 fsync。
3. **Windows 创建符号链接所需特权**：CreateSymbolicLinkW 页未取到 `SeCreateSymbolicLinkPrivilege` 原文。
4. **`webpki-roots` 的静态体积**、**aws-lc-rs 相对 ring 的体积差**、**HTTPS 客户端（非 server）的实测增量**：均未测。已测数字只覆盖 rustls(ring) 的 TLS 终结形状。
5. **minreq 是否完全不跟随重定向**：文档无描述，需读源码。
6. **`openat2` 在目标内核/容器上的可用性**：man page 说 Linux 5.6 起；本仓嵌入式目标的最低内核版本未核对。

## 6. 已有笔记中可直接复用的部分

- [`docs/research/2026-11-12-embedded-1mb-runtime-feasibility.md`](2026-11-12-embedded-1mb-runtime-feasibility.md)：rustls(ring) 的实测体积矩阵（本文 §4.3 直接引用，不重测）。
- [`docs/research/2026-11-12-ci-cross-compile-and-size-measurement.md`](2026-11-12-ci-cross-compile-and-size-measurement.md)：三平台 cross 路线与「体积门禁量 strip 后可执行字节数」的口径；**未覆盖 TLS 的构建期依赖**。
- [`docs/research/2026-11-18-windows-cmd-stdin-pipe-and-job-object.md`](2026-11-18-windows-cmd-stdin-pipe-and-job-object.md)：`cmd.exe /c *.cmd` 的 stdin 预读、句柄继承与 job 句柄复用（本文 §3.2 的补充细节在此，不重述）。
- [`docs/research/2026-11-12-plugin-privilege-mechanisms.md`](2026-11-12-plugin-privilege-mechanisms.md)：Linux/Windows/macOS 的进程身份与沙箱机制（本文不涉及身份，只涉及路径与进程树）。

## 对 #515 的含义

- **`std::fs` 单独无法阻止符号链接 TOCTOU**：`canonicalize` 返回路径、`O_NOFOLLOW` 只管尾组件；真正的机制在 Linux 是 `openat2` 的 `RESOLVE_BENEATH` / `RESOLVE_IN_ROOT` / `RESOLVE_NO_SYMLINKS`（返回 fd），在 Windows 是 `FILE_FLAG_OPEN_REPARSE_POINT`（拿到链接本身的句柄）。仓库现有的 canonicalize + 越界检查（`core-selection-spec.md`:266）属于前者，不是后者的替代。
- **三个能力落在不同层，不能同处一文件**：内核不许出现进程/socket/文件（`architecture.md`:325），所以 file 的 fd 操作与 script 的 spawn、url 的 TCP 只能在 `platform` / `orchestrate/ops`；内核只留「这个能力声明的 effect / 幂等 / 预算」。700 生产行的文件预算意味着**一个能力一个模块**。
- **script 的注入面在 Windows 才真正打开**：`Command` 不过 shell 这一点是一手保证，但一手文档同时说明 `.bat` / `cmd.exe` 的参数解码是非标准的、恶意参数可执行任意命令。所以「允许跑 `.cmd` / `.bat`」等于**主动引入一条命令注入路径**，而 CreateProcess 要求显式 `cmd.exe /c`——这个开关是有名字、可被单独否掉的。
- **取消必须复用既有进程树设施**：Windows job 的 `KILL_ON_JOB_CLOSE` 与 Unix 的 `process_group(0)` + 停止前快照（ADR-0031）已经解掉「组不是树」；新能力自己 spawn 而不接这套，就会产生「flow 说取消、进程还在跑」这一类新失败类别。
- **url 是本仓第一次给 `orchestrate` 挂第三方依赖**：该 feature 现在是 `orchestrate = []`；rustls 默认 provider 是 aws-lc-rs（构建期要 cmake），与 `cargo-zigbuild` 的三 musl 目标交叉编译直接冲突，且实测一条 rustls 约 +684 KiB。根存储三档（平台验证器 / native-certs / webpki-roots）在「是否随 OS 更新」与「是否支持系统本地根与 distrust」上不同，Linux 上平台验证器本身也只到 webpki 语义。
- **字节与错误预算已有现成口径**：大参数/大结果按 `$blob`（1 MiB 帧、512 MiB 单 blob、`SVCD_TEMP_DIR/incoming/`），stdout/stderr 与响应体没有 std 侧上限，必须由能力自己给 cap；这与控制帧 / HTTP body 的既有限制是同一类决定。
