//! L5 对外面·命令行：`svc` / `plugin` 动词与 `status` 文本投影。
//!
//! 只做「命令 → 能力」的翻译，不写流程（§9）。

pub(crate) mod client;
pub mod flow;
pub mod plugin;
pub mod status;
pub mod svc;
pub(crate) mod svcd;
pub mod tune;
pub(crate) mod upgrade;
