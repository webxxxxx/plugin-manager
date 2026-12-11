//! 覆盖安装换映像：先停旧 daemon，再把新映像放到名字上（#899）。

use std::io;
use std::path::Path;

use super::EXIT_ERROR;

/// 被替换的 daemon 退出前，安装最多等这么久。
///
/// daemon 自己的关闭预算是 30 秒（SCM 模块里的 `STOP_WAIT_HINT_MS`），SCM 给
/// 一次 stop 请求的窗口也是 30 秒。
#[cfg(windows)]
const STOP_BUDGET: std::time::Duration = std::time::Duration::from_secs(30);

/// 一次探测的窗口：连不上会立刻知道；连上了不回话，最多等这么久再判「还活着」。
const PROBE_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

/// 两次探测之间的间隔。
#[cfg(windows)]
const WAIT_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// 把 `temporary` 放到 `target` 的位置。
///
/// 「运行中的映像不能删、但可以改名让开」这件事和自升级是同一个问题，所以
/// 走同一份 `replace_file`：先让开再落位，落位失败把旧映像放回去，让不开的
/// 槽位留给启动清扫（#440、#899）。
#[cfg(windows)]
pub(super) fn replace_executable(temporary: &Path, target: &Path) -> io::Result<()> {
    let name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| target.display().to_string());
    crate::selfinstall::upgrade::swap::replace_file(temporary, target, &name)
        .map_err(io::Error::other)
}

#[cfg(not(windows))]
pub(super) fn replace_executable(temporary: &Path, target: &Path) -> io::Result<()> {
    super::replace_file(temporary, target).map_err(io::Error::other)
}

/// 等到 `ready` 返回 `true`，最多等 `budget`。
///
/// 等 daemon 退出走这一个原语：有界，卡住的 daemon 会让安装失败，而不是把
/// 安装挂在那里。
#[cfg(windows)]
fn wait_until(
    mut ready: impl FnMut() -> bool,
    budget: std::time::Duration,
    poll: std::time::Duration,
) -> bool {
    let deadline = std::time::Instant::now() + budget;
    loop {
        if ready() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(poll);
    }
}

/// 这个控制端点上已经没有 daemon 了。
///
/// 一次探测本身有时间窗：连不上（管道/套接字不存在）或它在回话途中退出都算
/// 走了；连上却不回话（被卡住）算还活着——否则一个卡死的 daemon 会被当成
/// 已经停掉。`svcd.ping` 是 user 层探测，对 daemon 没有副作用。
fn daemon_gone(control_dir: &Path, wait: std::time::Duration) -> bool {
    use std::io::ErrorKind;
    let response = crate::wire::control::channel::request_within(
        control_dir,
        "svcd.ping",
        serde_json::json!({}),
        std::time::Instant::now() + wait,
        || false,
    );
    match response {
        Ok(_) => false,
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::NotFound
                    | ErrorKind::ConnectionRefused
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
            ) =>
        {
            true
        }
        Err(_) => false,
    }
}

/// 请这次安装即将覆盖的 daemon 停下。
///
/// init 系统的 stop 只是一次请求：`sc stop` 在进程退出之前就返回；而
/// `--no-service` 装出来的 daemon、以及注册被人手工删掉的 daemon，根本没有
/// 服务可问。这三种情况都要直接问它正在安装的那份文档指名的控制端点（#899）。
///
/// Windows 上还要等它真的退出：换映像要进程先走，`sc start` 也不能和旧进程
/// 抢端口。POSIX 的 `rename` 不要求进程退出，所以只送请求不等——那边等下去
/// 反而会被 `::respawn:` 之类的监督者拖死。
fn stop_daemon_at(control_dir: &Path) -> Result<(), String> {
    if daemon_gone(control_dir, PROBE_WAIT) {
        return Ok(());
    }
    println!("svcd: stopping the running daemon ...");
    // 回复丢了是最后收尾时的正常现象：帧已经送到一个随后就退出的 daemon。
    let _ = crate::wire::control::channel::request_within(
        control_dir,
        "svcd.shutdown",
        serde_json::json!({}),
        std::time::Instant::now() + PROBE_WAIT,
        || false,
    );
    #[cfg(windows)]
    if !wait_until(
        || daemon_gone(control_dir, PROBE_WAIT),
        STOP_BUDGET,
        WAIT_POLL,
    ) {
        return Err(format!(
            "the daemon at {} is still running after {} seconds",
            control_dir.display(),
            STOP_BUDGET.as_secs()
        ));
    }
    Ok(())
}

/// 请这次安装即将覆盖的 daemon 停下；停不掉就把安装挡在这里。
///
/// 注册和文件都还没动，操作者停掉 daemon 再跑一遍即可（#899）。
pub(super) fn refuse_running_daemon(control_dir: &Path, target: &Path) -> Option<i32> {
    let error = stop_daemon_at(control_dir).err()?;
    eprintln!("svcd: {}", error);
    eprintln!(
        "svcd: refusing to replace {}; stop the daemon and rerun the install",
        target.display()
    );
    Some(EXIT_ERROR)
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::*;
    #[cfg(windows)]
    use crate::platform::test_support::TempDir;
    #[cfg(windows)]
    use std::fs;

    /// #899：换映像的等待有界，等到就立刻返回，等不到就报超时而不是挂住。
    #[cfg(windows)]
    #[test]
    fn the_reinstall_wait_bounds_a_daemon_that_never_exits() {
        let poll = std::time::Duration::from_millis(10);
        let budget = std::time::Duration::from_millis(80);

        let started = std::time::Instant::now();
        let mut attempts = 0;
        assert!(wait_until(
            || {
                attempts += 1;
                attempts >= 3
            },
            budget,
            poll
        ));
        assert!(attempts >= 3);
        assert!(started.elapsed() < budget, "a ready daemon costs no wait");

        let started = std::time::Instant::now();
        assert!(!wait_until(|| false, budget, poll));
        assert!(
            started.elapsed() >= budget,
            "a daemon that never exits is waited for exactly the budget"
        );
    }

    /// #899：映像正在被跑（没有共享删除权限的句柄）也能完成换文件。
    ///
    /// 这就是覆盖安装要的那个性质：Windows 不许删运行中的映像，但允许给它
    /// 改名，所以旧映像先让开、新映像再落位；让不开的槽位留给启动清扫。
    #[cfg(windows)]
    #[test]
    fn the_swap_lands_beside_a_running_image_instead_of_deleting_it() {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, OPEN_EXISTING,
        };

        const GENERIC_READ: u32 = 0x8000_0000;

        fn hold(
            path: &Path,
            nanos: u64,
            opened: std::sync::mpsc::Sender<()>,
        ) -> std::thread::JoinHandle<()> {
            let path = path.to_path_buf();
            std::thread::spawn(move || {
                let wide: Vec<u16> = std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str())
                    .chain(Some(0))
                    .collect();
                // SAFETY: `wide` 以 NUL 结尾且活过这次调用；句柄在每个分支上都会
                // 被关闭。
                let handle = unsafe {
                    CreateFileW(
                        wide.as_ptr(),
                        GENERIC_READ,
                        FILE_SHARE_READ,
                        std::ptr::null(),
                        OPEN_EXISTING,
                        0,
                        std::ptr::null_mut(),
                    )
                };
                // SAFETY: `GetLastError` 读的是本线程的上一个错误码。
                let error = unsafe { windows_sys::Win32::Foundation::GetLastError() };
                assert_ne!(
                    handle,
                    INVALID_HANDLE_VALUE,
                    "open {}: os error {}",
                    path.display(),
                    error
                );
                // 只有持有者先就位，换文件才开跑。
                opened.send(()).expect("the test is waiting");
                std::thread::sleep(std::time::Duration::from_nanos(nanos));
                // SAFETY: `handle` 来自上面的 `CreateFileW`，在最后一次使用之后
                // 恰好关闭一次。
                unsafe { CloseHandle(handle) };
            })
        }

        let directory = TempDir::new();
        let target = directory.0.join("svcd.exe");
        let temporary = directory.0.join("svcd.exe.tmp");
        fs::write(&target, b"old image").expect("old image");
        fs::write(&temporary, b"new image").expect("new image");

        let (opened, in_place) = std::sync::mpsc::channel();
        let held = hold(&target, 200_000_000, opened);
        in_place.recv().expect("the holder opened the image");
        replace_executable(&temporary, &target).expect("the swap lands beside a held image");
        assert_eq!(fs::read(&target).expect("target"), b"new image");
        held.join().expect("holder");

        // 第二次覆盖安装复用同一个让位槽位：旧映像让开、新映像落位。
        fs::write(&temporary, b"newer image").expect("second payload");
        replace_executable(&temporary, &target).expect("the second swap lands");
        assert_eq!(fs::read(&target).expect("target"), b"newer image");
        assert!(
            directory.0.join("svcd.exe.old").exists(),
            "the replaced image waits aside for the startup sweep"
        );
    }
}
