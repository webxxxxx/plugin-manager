//! The JSON messages the daemon-served page may send to the shell.
//!
//! Only the main webview gets an IPC handler; plugin pages have none. Every
//! field that names a plugin or a URL is re-validated by the shell, never
//! trusted because the page is ours.

use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(tag = "cmd", rename_all = "lowercase")]
pub(crate) enum Ipc {
    Open {
        id: String,
        url: String,
        #[serde(default)]
        title: Option<String>,
    },
    Shortcut {
        id: String,
        #[serde(default)]
        name: Option<String>,
    },
    Shortcuts {
        plugins: Vec<IpcPlugin>,
    },
    /// The page could not start or open the requested plugin. This is the
    /// failure half of `Open` for `svc ui --plugin`.
    OpenFailed {
        message: String,
    },
    Retry,
}

#[derive(Debug, Deserialize)]
pub(crate) struct IpcPlugin {
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) name: Option<String>,
}
