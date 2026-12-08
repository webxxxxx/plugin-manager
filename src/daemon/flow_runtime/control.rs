//! `svcd.*` 步骤调用与 daemon 控制面之间的桥（P4，#726）。
//!
//! v4 的每个 run 在自己的线程上推进；跑到 `svcd.*` 管理工具时把调用压进
//! [`ControlCall`] 队列，由事件循环交给唯一一条控制面路径
//! （`Daemon::dispatch_control`）。控制通道的 tier 检查、参数解析与异步安装/
//! 启动机全部复用 CLI/MCP 那一份实现，回复经 [`ControlWaiter`] 的 channel
//! 回到 worker。
//!
//! 这两个类型原本在 v1 的 `daemon/flow.rs`；v1 删除后只留这一处，供
//! `flow_runtime/host.rs` 与 `daemon/driver/dispatch.rs` 共用。

use serde_json::Value;

use crate::kernel::contract::{CancelToken, ReplySink};

/// 一次等待控制队列的 `svcd.*` 步骤调用。
pub(in crate::daemon) struct ControlCall {
    pub(in crate::daemon) method: &'static str,
    pub(in crate::daemon) params: Value,
    pub(in crate::daemon) done: ReplySink,
    pub(in crate::daemon) cancel: CancelToken,
}

/// 已交给 `Daemon::handle`、等待 JSON-RPC 回复行的控制调用。事件循环轮询
/// 接收端，不占 worker 线程。
pub(in crate::daemon) struct ControlWaiter {
    pub(in crate::daemon) rx: std::sync::mpsc::Receiver<String>,
    pub(in crate::daemon) done: Option<ReplySink>,
    pub(in crate::daemon) cancel: CancelToken,
}
