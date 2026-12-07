//! 仅 debug 构建的确定性崩溃注入，供 #696 的真进程 kill 测试使用。
//!
//! 生产路径只在环境变量命中时触发；release 构建里函数直接返回。测试 daemon 用
//! `SVCD_TEST_CRASH_AFTER=<event>`（可再加 `SVCD_TEST_CRASH_STEP=<step>`）在
//! 指定事件落盘后立刻 `SIGKILL` 自己，避免用 sleep 去赌时序。

/// 事件/阶段名命中时立刻杀死当前进程。
pub(crate) fn crash_if(point: &str, step: Option<&str>) {
    if !cfg!(debug_assertions) {
        return;
    }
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
