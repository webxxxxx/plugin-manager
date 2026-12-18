//! Events the desktop shell posts back to its event loop.
//!
//! A worker thread, the tray handlers and the single-instance channel all hand
//! work to the loop through this one value; splitting it out keeps the shell's
//! event-loop file under its size budget (#449).

use crate::desktop::base::Base;
use crate::desktop::instance::Request as InstanceRequest;
use std::sync::mpsc::SyncSender;

use crate::desktop::instance::CaptureRequest;
use crate::desktop::ipc::Ipc;
use crate::desktop::plugin_open::Open as PluginOpen;
use crate::desktop::plugins::Checked;
use crate::desktop::tray;

/// What a completed tray action does beyond reporting success.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrayEffect {
    None,
    /// The item stopped the plugin: hide its icon and close its window.
    Stop,
    /// The item changed state the plugin's page shows: reload that page.
    Reload,
}

pub(crate) enum UserEvent {
    Menu(tray::Action),
    Ipc(Ipc),
    Instance(InstanceRequest),
    /// A document in the main webview finished loading, with its URL: the
    /// shell's own embedded cards load too, and they are not the console (#505).
    PageLoaded(String),
    NewWindow(String),
    /// The background daemon start finished (or failed).
    BaseReady(Result<Base, String>),
    /// The direct `--plugin` resolver finished, or decided the console has to
    /// take over (#506).
    PluginReady {
        id: String,
        result: PluginOpen,
    },
    /// Plugin ids the control channel no longer reports as running.
    InactivePlugins(Vec<String>),
    /// A background tray action finished; `selected` names the radio-group
    /// item to check when it succeeded, and `effect` is what the shell does
    /// next (#449, #452).
    TrayResult {
        plugin: String,
        selected: Option<Checked>,
        effect: TrayEffect,
        result: Result<(), String>,
    },
    /// One plugin's reported tray selection (#450).
    TrayState {
        plugin: String,
        checked: Vec<Checked>,
    },
    /// A plugin page changed state the tray mirrors: refresh that plugin's
    /// `tray.state` now (#453).
    TrayRefresh(String),
    /// Time to refresh every tray plugin that declares `tray.state`.
    TrayTick,
    /// 桌面壳隐藏截图请求（#958）。
    Capture(
        CaptureRequest,
        SyncSender<Result<Option<serde_json::Value>, String>>,
    ),
    CaptureLoaded(u64),
    CaptureDone(u64, Result<(), String>),
    CaptureTimeout(u64),
}
