//! 监督真正干活的部分：起进程、写文件、重启与探针。

pub mod builtin_adapter;
pub mod builtin_file;
pub mod builtin_script;
#[cfg(feature = "flow")]
pub mod builtin_stream;
#[cfg(feature = "flow")]
pub mod builtin_url;
pub mod factory;
#[cfg(feature = "flow")]
pub mod flow;
#[cfg(feature = "flow")]
pub mod flow_admin;
#[cfg(feature = "flow")]
pub mod flow_definition;
pub mod flow_estimate;
pub mod flow_stats;
pub mod hook;
pub mod hook_proc;
pub mod host;
pub mod invoke;
pub mod lifecycle;
pub mod probe;
pub mod rescan;
pub mod restart;
pub mod slot;
