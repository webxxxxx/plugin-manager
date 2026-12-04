//! 监督真正干活的部分：起进程、写文件、重启与探针。

pub mod builtin_adapter;
#[cfg(feature = "orchestrate")]
pub mod builtin_file;
#[cfg(feature = "orchestrate")]
pub mod builtin_script;
#[cfg(feature = "orchestrate")]
pub mod builtin_stream;
#[cfg(feature = "orchestrate")]
pub mod builtin_url;
pub mod factory;
#[cfg(feature = "orchestrate")]
pub mod flow;
#[cfg(feature = "orchestrate")]
pub mod flow_admin;
pub mod hook;
pub mod hook_proc;
pub mod host;
pub mod invoke;
pub mod lifecycle;
pub mod probe;
pub mod rescan;
pub mod restart;
pub mod slot;
