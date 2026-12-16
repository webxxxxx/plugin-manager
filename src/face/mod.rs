//! L5 face: URL → capability projection.
//!
//! A face never owns a connection; it receives a request value and completes
//! through the S4 completion sink. #113 starts with `/api/v1/version`; #115
//! adds the plugin UI static-asset face; #116 adds the blocking pool; #117
//! moves the remaining management JSON routes, login/logout and the console
//! page here; #119 moves uploads to a pre-body stream face; #120 moves bundle
//! export to a stream handler; #121 moves package import/install uploads to the
//! same pre-body stream face.

#[cfg(feature = "http")]
pub mod api;
#[cfg(feature = "http")]
pub mod asset;
#[cfg(feature = "http")]
pub mod blob;
#[cfg(feature = "http")]
pub mod blob_routes;
#[cfg(feature = "http")]
pub mod blob_upload;
pub mod catalog;
#[cfg(feature = "http")]
pub mod console;
pub mod console_events;
pub mod console_sse;
pub mod console_ws;
pub mod control;
#[cfg(feature = "http")]
pub mod export;
#[cfg(feature = "http")]
pub mod fallback;
#[cfg(feature = "flow")]
pub mod flow_control;
#[cfg(feature = "http")]
pub mod install;
#[cfg(feature = "http")]
pub mod install_job;
pub mod mcp;
pub mod mcp_tools;
#[cfg(feature = "http")]
pub mod plugin_streams;
#[cfg(feature = "http")]
pub mod plugin_ui;
#[cfg(feature = "http")]
pub mod prebody;
#[cfg(feature = "http")]
pub mod range;
#[cfg(feature = "http")]
pub mod reply;
#[cfg(feature = "http")]
pub mod routes;
#[cfg(all(feature = "http", feature = "flow"))]
pub mod run_sse;
#[cfg(feature = "http")]
pub mod static_site;
pub mod store;
#[cfg(feature = "http")]
pub mod support;
pub mod uichannel;
#[cfg(feature = "http")]
pub mod vendor_login;
#[cfg(feature = "http")]
pub mod webui;

/// WebSocket 帧的排队与写出，控制台与插件 UI 共用（#564）。
#[cfg(feature = "http")]
pub mod ws_frame;
