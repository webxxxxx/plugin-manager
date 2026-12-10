//! 覆盖安装前的「停」：停掉已有的注册，但不卸载它（#899）。
//!
//! 它不是一个可执行的安装计划：没有 `Action` 可标、也没有成功/失败报告，
//! 只是一串「换映像之前先跑」的宿主操作。BusyBox 的 inittab `::respawn:` 行
//! 没有 stop 动词，所以它是空的——调用方会直接问 daemon（走控制通道），而
//! respawn 会把这行重新拉起来。

use super::*;

pub(crate) fn stop_ops(target: Target) -> Vec<Op> {
    match target {
        Target::Systemd => vec![run_allowing(
            &["systemctl", "stop", "svcd"],
            &[0, 1, 3, 4, 5],
        )],
        Target::Launchd => vec![run_allowing(
            &["launchctl", "bootout", &launchd_domain()],
            &[0, 3, 5, 37, 112, 113],
        )],
        Target::Scm => scm_stop(),
        Target::Busybox => Vec::new(),
        Target::Procd => vec![run_allowing(&[PROCD_SCRIPT, "stop"], &[0, 1])],
    }
}
