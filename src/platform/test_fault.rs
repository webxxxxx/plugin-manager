//! 仅 debug 构建的确定性崩溃注入，供 #696 的真进程 kill 测试使用。
//!
//! 生产路径只在环境变量命中时触发；release 构建里 `crash_if` 是空函数，调用点
//! 也由 `#[cfg(debug_assertions)]` 包住，不会把事件名/step 克隆带进 release。
//! 测试 daemon 用 `SVCD_TEST_CRASH_AFTER=<event>`（可再加
//! `SVCD_TEST_CRASH_STEP=<step>`）在指定事件落盘后立刻 `SIGKILL` 自己，避免用
//! sleep 去赌时序。

/// 事件/阶段名命中时立刻杀死当前进程。
#[cfg(debug_assertions)]
pub(crate) fn crash_if(point: &str, step: Option<&str>) {
    let Ok(target) = std::env::var("SVCD_TEST_CRASH_AFTER") else {
        return;
    };
    if target != point {
        return;
    }
    if let Ok(want) = std::env::var("SVCD_TEST_CRASH_STEP") {
        if step != Some(want.as_str()) {
            return;
        }
    }
    crash_now();
}

/// release 构建没有注入点。
#[cfg(not(debug_assertions))]
pub(crate) fn crash_if(_point: &str, _step: Option<&str>) {}

/// 每次成功 fsync 后把 segment 路径和长度追加到 `SVCD_TEST_FSYNC_LOG`，
/// 让 tick/event 测试能只保留“已落盘前缀”模拟断电。
#[cfg(debug_assertions)]
pub(crate) fn record_fsync(path: &std::path::Path) {
    use std::io::Write;

    let Ok(log) = std::env::var("SVCD_TEST_FSYNC_LOG") else {
        return;
    };
    let Ok(len) = std::fs::metadata(path).map(|meta| meta.len()) else {
        return;
    };
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
    else {
        return;
    };
    let _ = writeln!(file, "{}\t{len}", path.display());
}

#[cfg(not(debug_assertions))]
pub(crate) fn record_fsync(_path: &std::path::Path) {}

#[cfg(debug_assertions)]
fn crash_now() -> ! {
    #[cfg(unix)]
    {
        // SAFETY: 只是给当前进程发信号；失败时下面还有 abort 兜底。
        unsafe {
            libc::kill(libc::getpid(), libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        // SAFETY: 句柄是当前进程的伪句柄，TerminateProcess 只终止自己。
        unsafe {
            use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
            TerminateProcess(GetCurrentProcess(), 1);
        }
    }
    std::process::abort();
}
