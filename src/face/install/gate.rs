//! 安装的串行化与包体积上限。
//!
//! 两道闸都落在这里：同一时刻只允许一个包在装，以及「这次允许上传多大」。
//! 空间检查在 `require_room`，这里只做请求入口和排他。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use crate::platform::config::Config;

/// 同一时刻只允许一个包在装。
///
/// 两个并发安装会各自对着同一份 free 做 90% 检查，加起来就能把卷吃穿；
/// 这个槽是「串行化」那道闸，permit 跟着流处理器走，完成、拒绝、断开都会释放。
#[derive(Default)]
pub(crate) struct InstallGate {
    busy: AtomicBool,
}

pub(crate) struct InstallPermit(Arc<InstallGate>);

impl Drop for InstallPermit {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::SeqCst);
    }
}

impl InstallGate {
    pub(crate) fn try_acquire(self: &Arc<Self>) -> Option<InstallPermit> {
        self.busy
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .ok()
            .map(|_| InstallPermit(self.clone()))
    }
}

pub(crate) fn global_gate() -> Arc<InstallGate> {
    static GATE: OnceLock<Arc<InstallGate>> = OnceLock::new();
    GATE.get_or_init(|| Arc::new(InstallGate::default()))
        .clone()
}

/// 这次安装允许的最大包字节数：策略上限与「可用存储的 90%」取小。
///
/// 存储那一半在请求时算，因为它在启动之后会变；量不到任何根时只信策略上限
/// ——「量不到」不是「没有空间」。
pub(crate) fn package_cap(config: &Config) -> u64 {
    match crate::manage::ops::install_plugin::storage_package_cap(&config.paths) {
        Some(cap) => config.limits.max_package_bytes.min(cap),
        None => config.limits.max_package_bytes,
    }
}
