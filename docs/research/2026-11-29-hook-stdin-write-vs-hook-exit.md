# 能力钩子：写 stdin 失败（EPIPE）与钩子退出码是两件事

日期：2026-11-29。针对 `src/supervise/ops/slot/call_hook.rs::run` 在
`ChildStdin::write_all` 失败时把整个调用判成失败（`Class::ImplementationError` + `Retry::Never`），
丢掉钩子真实的退出码与 stdout。

问题：钩子进程在宿主写 stdin 之前/期间退出（不读 stdin，例如 `echo boom >&2; exit 3`），
父进程拿到 `Broken pipe (os error …)` 之后，还能不能判定这次调用失败？退出码还在不在？
本文只跟一手来源：POSIX、Linux man-pages、Microsoft Learn、Rust 官方文档与 std 源码。

## 结论（先给答案）

1. **EPIPE 的判据是「管道读端没有任何打开者」，不是「某个进程死了」。** POSIX 就这么定义，
   Linux `pipe(7)` 用「读端所有 fd 都被关闭」表述。子进程退出时它的 fd 被内核关闭（POSIX
   明文规定进程终止会关闭全部 fd；Win32 明文规定进程终止会关闭全部管道句柄），于是读端集合变空，
   父进程此后的 `write` 得到 EPIPE。这个结果和「钩子活着但自己关了 stdin」在错误码层面完全一样。
2. **SIGPIPE 是同一个条件触发的信号，默认动作是终止进程**；只有忽略/阻塞它时 `write` 才返回 EPIPE。
   Rust std 在启动时把 SIGPIPE 设为 `SIG_IGN`，所以宿主拿到的是 `Err(BrokenPipe)` 而不是被打死——
   但这是 std 运行时的实现细节（源码可证），std 文档没有把它写成 API 承诺。
3. **错误里没有活性信息。** 单看 `write` 的返回值无法区分「钩子已退出」与「钩子活着、关了 stdin」；
   要判死活只能另外问一次内核（`wait`/`try_wait`，Windows 上是进程句柄的状态）。反过来，
   `try_wait` 返回 `None` 也不能证明「它一定还活着」——退出过程中 fd 可能先关、状态后可见，
   这个窗口没有文档化保证。
4. **退出码独立存在，且可重复读取。** POSIX：未被 wait 的已终止子进程是僵尸，状态信息保留到父进程取走；
   Rust `Child::wait` 文档承诺「调用过一次之后，再次调用返回同一个值」，`try_wait` 也保证重复返回同一状态。
   `Child::kill` 对已退出进程是 no-op，不会改写退出码。Windows 侧 `GetExitCodeProcess` 对已终止进程
   返回 `ExitProcess`/`TerminateProcess` 指定的退出值。
5. **所以「写 stdin 失败」不等于「调用失败」。** 它只说明此刻管道没有读者；调用的真实结果是
   退出码 + stdout/stderr，这两者都不依赖写成功（本仓 stdio 落文件，早退只是没去读文件，内容不受影响）。

## 1. 读端全关时 `write` 返回什么；SIGPIPE 在什么条件下发给写进程

| 断言 | 对本仓的含义 | 来源 |
| --- | --- | --- |
| `write` 的 `[EPIPE]`：「向一个没有任何进程打开读端的管道或 FIFO 写，或该管道只有一端打开」；同时「SIGPIPE 信号也应发给该线程」 | 判据是**读端有没有打开者**，不是某个进程是否存活 | https://pubs.opengroup.org/onlinepubs/9699919799/functions/write.html （POSIX.1-2017） |
| 读端所有 fd 被关闭 → 向写进程生成 SIGPIPE；若写进程忽略该信号，`write` 失败并返回 EPIPE | 信号是条件触发的副作用，EPIPE 是「忽略信号之后」才看得见的返回值 | https://man7.org/linux/man-pages/man7/pipe.7.html （man-pages 6.19） |
| `write(2)` 的 EPIPE 条目：fd 连着一个读端已关闭的管道/套接字，「写进程还会收到 SIGPIPE（因此只有捕获、阻塞或忽略它，才看得到 write 的返回值）」 | 同上；也解释了为什么「有时是信号、有时是错误码」 | https://man7.org/linux/man-pages/man2/write.2.html |
| SIGPIPE 默认动作 `Term`，描述是「Broken pipe: write to pipe with no readers」 | 不忽略就会被杀；Rust 程序能拿到 Err 是因为 std 先改了 disposition | https://man7.org/linux/man-pages/man7/signal.7.html |
| 进程终止的后果：「调用进程内所有打开的文件描述符、目录流、转换描述符、消息目录描述符一律关闭」 | 子进程退出 ⇒ 它从父进程继承来的 stdin 读端 fd 被关闭 ⇒ 管道失去读者 | https://pubs.opengroup.org/onlinepubs/9699919799/functions/_Exit.html （"Consequences of Process Termination"） |
| 匿名管道：「进程终止时所有管道句柄也会被关闭」；管道存活到读写两类句柄都关闭为止 | Windows 侧的同一条事实，写侧看到的就是「读句柄没了」 | https://learn.microsoft.com/en-us/windows/win32/ipc/anonymous-pipe-operations |

**「读端还在，只是子进程退出后被内核关闭」语义是否相同？** 相同。规范描述的对象是**打开的 fd 集合**，
不是「谁关的」：只要读端不再有打开者，写就落进同一个 EPIPE/SIGPIPE 分支。POSIX 与 Win32 都规定
进程终止会关闭它的 fd/句柄，所以「子进程退出」只是达成「读端为空」的一种方式，和「活着的子进程自己关掉 stdin」
在规范里是同一个前置条件。

- 结论：EPIPE 是「管道此刻没有读者」的可观测结果；把它解释成「钩子拒绝调用」没有依据。
- 确定度：**高**（上述各条均为规范/手册原文；「两种关闭方式等价」是从原文直接推出的）。
- 唯一的解释性跳跃（确定度 **中**）：内核在退出路径里关 fd 与父进程在用户态写 stdin 之间没有同步，
  所以这必然是一个**竞态**，而不是「只要钩子不读 stdin 就一定失败」的确定行为。

**Rust 会忽略 SIGPIPE。** std 的 Unix 启动函数里有一段：有些平台在 EPIPE 该被交付时会改发信号，
而「本运行时没有安装 SIGPIPE handler，那会直接杀掉程序，不是我们想要的」，因此启动时把 SIGPIPE 设成
`SIG_IGN`（默认分支 `sigpipe::DEFAULT => SIG_IGN`，可用 `-Zon-broken-pipe` 改）。见
https://github.com/rust-lang/rust/blob/master/library/std/src/sys/pal/unix/mod.rs （`init` / `reset_sigpipe`）。
注意这只是**源码事实**：std 文档里没有对应的承诺，别把它当契约写进注释以外的假设。

## 2. EPIPE 会不会发生在「子进程还活着、但它主动关了 stdin」

会。子进程对自己 fd 0 做 `close`/`dup2`（或 exec 后根本不打开 stdin）之后，它仍然活着，但管道读端
已经没有任何打开者——正好命中 §1 的 EPIPE 判据。规范里没有任何条款要求「读端关闭」必须伴随进程终止。

**父进程能否区分这两种情况？不能，至少不能从写错误里区分。** `write` 的失败面只有 `errno = EPIPE`
（Windows 上是 `ERROR_BROKEN_PIPE` 109 或 `ERROR_NO_DATA` 232，Rust 都折叠成 `BrokenPipe`，见 §3），
errno/错误码里没有「对方进程状态」这个字段，POSIX 也没给别的观测口。

能区分的只有另一路观测：`wait`/`try_wait`（Windows：`GetExitCodeProcess` 或对进程句柄 `WaitForSingleObject`）。
所以严格的说法是：

- 写失败 ⇒ **只**说明「此刻管道无读者」；它既不能证明钩子已退出，也不能证明钩子还活着。
- 想判死活，必须另外问一次内核；问到的结果与写错误互相独立。

一个要留意的边界（确定度 **中/低**，未文档化）：不能把 `try_wait() == Ok(None)` 读成「它一定还活着」。
进程退出时 fd 的关闭与「退出状态对父进程可见」不是同一个原子动作，中间可能有一个窗口：读端已经关了
（写会 EPIPE），但状态还没被 reap。POSIX 只承诺「终止之后会变成僵尸、状态对父进程可用」，没有承诺
「fd 关闭」与「状态可见」的先后。

## 3. Rust 侧的错误映射：`BrokenPipe` 从哪来

| 断言 | 来源 |
| --- | --- |
| `ErrorKind::BrokenPipe` 的文档语义：「操作失败，因为管道被关闭了」（The operation failed because a pipe was closed） | https://doc.rust-lang.org/std/io/enum.ErrorKind.html |
| Unix 映射表：`libc::EPIPE => BrokenPipe` | https://github.com/rust-lang/rust/blob/master/library/std/src/sys/io/error/unix.rs |
| Windows 映射表同一分支里：`c::ERROR_BROKEN_PIPE => BrokenPipe`，以及 `c::ERROR_NO_DATA => BrokenPipe`；另外 `WSAESHUTDOWN => BrokenPipe`（注释说明：Unix 上这类情形返回 EPIPE） | https://github.com/rust-lang/rust/blob/master/library/std/src/sys/io/error/windows.rs |
| `ERROR_BROKEN_PIPE` = 109 (0x6D)：「The pipe has been ended.」 | https://learn.microsoft.com/en-us/windows/win32/debug/system-error-codes--0-499- |
| `ERROR_NO_DATA` = 232 (0xE8)：「The pipe is being closed.」（连官方描述都是「正在关闭」这个过渡态） | 同上 |

要点：

- 原始码 → `ErrorKind` 的转换发生在 `io::Error::from_raw_os_error` / `last_os_error` 内部（`decode_error_kind`），
  所以本仓看到的是 `error.kind() == ErrorKind::BrokenPipe`，而 `Display` 打出来的是
  `Broken pipe (os error 32)`（Unix）/ `(os error 109)`（Windows）——原始码保留在 `raw_os_error()` 里。
- `ErrorKind` 是 `#[non_exhaustive]`，映射表是实现细节。`Child::kill` 的文档甚至明说它的 `ErrorKind`
  映射「不属于该函数的兼容承诺」；io 错误没有这句，但把 `EPIPE/109/232 → BrokenPipe` 当「长期稳定的实现行为」
  比当「文档契约」更准确。确定度：映射事实 **高**（源码），作为长期契约 **中**。
- `write_all` 只对 `ErrorKind::Interrupted` 重试：文档写明它「连续调用 write 直到写完，或遇到非 Interrupted
  错误」，并「返回第一个非 Interrupted 错误」。因此一次 EPIPE 就直接冒出，不会自我重试、也不会转成 `WriteZero`。
  见 https://doc.rust-lang.org/std/io/trait.Write.html 。
- 补充（确定度 **高**）：`Stdio::piped()` 的语义就是「在父子进程之间安排一个管道」
  （https://doc.rust-lang.org/std/process/struct.Stdio.html ），所以本仓的 `ChildStdin` 写的就是这条管道。

## 4. 子进程退出后还能不能拿到真实退出码（僵尸语义）

| 断言 | 来源 |
| --- | --- |
| 未 wait 的已终止子进程变成僵尸；状态信息对父进程可用，直到父进程用 `wait`/`waitid`/`waitpid` 取走 | https://pubs.opengroup.org/onlinepubs/9699919799/functions/_Exit.html |
| 「终止的子进程若不 wait 就留在僵尸状态；wait 之后系统才释放其资源」；且「若子进程已改变状态，这些调用立即返回」 | https://man7.org/linux/man-pages/man2/wait.2.html |
| Rust：`wait`「等待子进程完全退出并返回其退出状态；调用过一次之后，再次调用将返回同一个值」；并且「等待前会先关闭子进程的 stdin」，以免双方互等 | https://doc.rust-lang.org/std/process/struct.Child.html |
| Rust：`try_wait` 不阻塞，子进程已退出则 `Ok(Some(status))`；「只要子进程已经退出，就保证重复返回同一个成功状态」 | 同上 |
| Rust：`kill`「强制子进程退出；如果它已经退出，返回 `Ok(())`」 | 同上 |
| Rust `Child` 文档的 Warning：已终止但未 wait 的进程仍是僵尸，std 不会自动 wait（连 Drop 也不会） | 同上 |
| Windows：`GetExitCodeProcess` 立即返回；进程已终止时返回 `ExitProcess`/`TerminateProcess` 指定的退出值或未处理异常的异常值 | https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodeprocess |

**与「写 stdin 失败」是否互相独立？是。** 两条理由都是一手的：

1. **对象不同**：写管道作用于管道对象（§1），退出码属于进程对象/僵尸状态（本节）。规范与文档里
   没有任何一处说「写失败会丢弃或覆盖退出状态」，也没有「stdin 未送达 ⇒ 结果无效」这类条款。
2. **API 层面就是分开的两步**：`Child::wait` 自己都会先把 stdin 关掉再去等，然后照样返回退出状态——
   也就是「stdin 关闭」和「取状态」在 std 里是先后执行、互不依赖的两件事。

因此本仓在 EPIPE 分支里做的 `kill_now(&mut child)` 不会把 3 改写成别的值：对已退出的进程，
`kill` 按文档是 no-op（返回 `Ok(())`）。Windows 上 `TerminateProcess` 对**已终止**进程的具体返回码
Microsoft 没有逐条写明，所以「不改写退出码」在这里标 **中**；Rust 的 `kill` 文档给了行为层面的保证。

## 5. 与本仓的关联

本仓现状（`src/supervise/ops/slot/call_hook.rs:186-204`）：stdin 用 `Stdio::piped()`，stdout/stderr
用 `Stdio::from(File)`（`Capture` 产出的文件，不是管道），`write_all` 失败后 `kill_now` + `let _ = child.wait()`
直接 `return Err(implementation(...))`，`ImplementationError` + `Retry::Never`。于是：

- 早退跳过了 `out.read()` / `err.read()`，钩子已经写进文件的 stdout/stderr 没被读；
- `wait()` 拿到了真实状态却被 `let _ =` 丢掉。

**本文能支持的判断（a）EPIPE 是竞态的可观测结果。** 钩子 `echo boom >&2; exit 3` 在 spawn 后不久退出，
内核在退出路径关闭它继承的 stdin 读端，与父进程的 `write` 之间没有同步，交错即 EPIPE。
这不是钩子「拒绝参数」，也不携带任何调用结果。

**（b）退出码仍可用。** 已退出进程的状态由 `wait`/`try_wait` 取，文档保证取到且重复取同一个值（§4）；
`kill` 对已退出进程是 no-op。也就是说，走完既有的 wait 路径就能拿到 3——这正是本仓丢掉的那份信息。

**（c）写失败 ≠ 调用失败。** 写失败只说明「管道此刻没有读者」；调用的真实结果 = 退出码 + stdout/stderr，
而本仓的 stdout/stderr 是**文件**，写 stdin 失败不影响文件内容，早退只是不去读它。这条的判断由
§1（EPIPE 判据）+ §4（状态独立可取）+ 本仓的 stdio 拓扑共同支撑。

**边界（不要在实现里越过）。** EPIPE 之后**不能**假设钩子已经退出——它可能只是关了 stdin（§2）。
所以不能改成无界 `wait()`，必须复用带 `timeout` / `cancel` 的既有等待路径（`hook_proc::wait`）。
这条是设计推论，不是文档结论，确定度 **中**。

### 哪些是文档保证，哪些是本机实测

文档保证（可引用为契约）：

- EPIPE/SIGPIPE 的触发条件（读端无打开者）；进程终止关闭全部 fd（POSIX）与管道句柄（Win32）；
- `ERROR_BROKEN_PIPE`(109) / `ERROR_NO_DATA`(232) 的官方释义；Rust 把 109/232/EPIPE 都映射到 `BrokenPipe`；
- `write_all` 只对 `Interrupted` 重试；
- `wait` 重复返回同一状态、`try_wait` 同理、`kill` 对已退出进程 no-op、`wait` 会先关 stdin；
- Windows `GetExitCodeProcess` 对已终止进程返回其退出值。

本机实测（2026-11-29，Windows，诊断脚本，**不是**业务代码）：子进程 `cmd /C exit /b 3` 不读 stdin，
父进程写 1 MiB → `BrokenPipe`（`os error 109`），随后 `child.wait()` 仍得到 exit code 3；
换成读 stdin 的子进程（`more >NUL`）则写入成功。仅 Windows。

CI 观测（本仓自己的证据，不是外部资料）：ubuntu-latest 上同一句错误文本出现在
`a_hook_that_exits_non_zero_fails_the_call`（钩子就是 `echo boom >&2; exit 3`），说明同一条竞态在
Linux 上同样成立，与 fork 压力无关。

一句话：**最硬的一条是 POSIX 的 EPIPE 判据（读端集合为空，与进程死活无关）加上 Rust `wait` 的
「重复调用返回同一退出状态」——两者合起来把「写失败」与「调用结果」钉死为互不影响的两件事。**

## 未决问题

1. Linux 上「读端已关、退出状态尚未对父进程可见」的窗口没有文档描述，也没量化；若要依赖
   `try_wait() == None` 做判断，需要自己写探针确认窗口量级。
2. Windows `ERROR_NO_DATA`(232) 是否真会出现在本项目这条匿名管道写路径上，本文只见到码值定义与
   Rust 映射表，没有实测（实测拿到的是 109）。
3. Rust 默认忽略 SIGPIPE 只有源码证据（`reset_sigpipe` + `-Zon-broken-pipe`），std 文档没有承诺。
   若哪天默认值变了，写读端已关的管道会直接杀死宿主，而不是返回 `Err`——这条只适合当实现事实，不适合当契约。

来源抓取说明：`raw.githubusercontent.com` 在本机不可达，Rust 源码实际通过 jsDelivr 的 GitHub 镜像读取
（`cdn.jsdelivr.net/gh/rust-lang/rust@master/…`），与上面引用的 GitHub 路径是同一份文件；
Rust 文档版本为 1.100.1（2026-11-25），Linux man-pages 为 6.19。
