//! `flow` 入口：v4 控制面的每个操作（P4，#726）。
//!
//! 一个子命令对应一个控制方法（ADR-0038）：CLI 只解析参数、渲染回复，
//! 规则都在 daemon 里。`validate` 是例外——它在本地校验 `flow/2.0` 文档。

#[cfg(feature = "flow")]
pub use commands::run;

#[cfg(not(feature = "flow"))]
pub fn run(_args: Vec<String>) -> i32 {
    eprintln!("flow: this build has no orchestration; rebuild with the `flow` feature");
    crate::cli::client::EXIT_USAGE
}

#[cfg(feature = "flow")]
mod commands;
