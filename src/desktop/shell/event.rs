//! Events the desktop shell posts back to its event loop.
//!
//! A worker thread, the tray handlers and the single-instance channel all hand
//! work to the loop through this one value; splitting it out keeps the shell's
//! event-loop file under its size budget (#449).

use crate::desktop::base::Base;
use crate::desktop::instance::Request as InstanceRequest;
use crate::desktop::ipc::Ipc;
use crate::desktop::tray;

pub(crate) enum UserEvent {
    Menu(tray::Action),
    Ipc(Ipc),
    Instance(InstanceRequest),
    PageLoaded,
    NewWindow(String),
    /// The background daemon start finished (or failed).
    BaseReady(Result<Base, String>),
    /// Plugin ids the control channel no longer reports as running.
    InactivePlugins(Vec<String>),
    /// A background tray action finished; `selected` names the radio-group
    /// item to check when it succeeded (#449).
    TrayResult {
        plugin: String,
        selected: Option<(String, String)>,
        result: Result<(), String>,
    },
    /// One plugin's reported tray selection (#450).
    TrayState {
        plugin: String,
        checked: Vec<(String, String)>,
    },
    /// Time to refresh every tray plugin that declares `tray.state`.
    TrayTick,
}
