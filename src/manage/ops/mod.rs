//! 真正干活：打包/解包与导入。

pub mod bundle;
pub mod config;
#[cfg(feature = "http")]
pub mod config_form;
pub mod config_report;
pub mod export;
pub mod export_plugin;
pub mod install;
pub mod install_plugin;
pub mod mcp_guard;
pub mod preinstall;
pub mod scan;
#[cfg(test)]
mod spk_read;
pub mod transfer;
pub mod uninstall;
