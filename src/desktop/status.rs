//! The startup status a detached `svc ui` reports back to its launcher.
//!
//! The CLI must not stay attached to a GUI for its lifetime, but it also must
//! not return "ok" before the window exists. The parent creates a one-shot file
//! and passes its path to the child; the child writes exactly one report once
//! the requested UI is ready (or failed), and the parent waits for it with a
//! deadline. A file avoids a pipe that the daemon or WebView could inherit.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub(crate) const ENV: &str = "SVCD_UI_STATUS";

const WAIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub(crate) enum Report {
    /// The requested window is open and the page has loaded.
    Ready,
    /// Another client owns the single instance and received the request.
    Forwarded,
    /// The client started but the UI could not be opened.
    Error { message: String },
}

impl Report {
    pub(crate) fn exit_code(&self) -> i32 {
        match self {
            Report::Ready | Report::Forwarded => super::EXIT_OK,
            Report::Error { .. } => super::EXIT_FAILURE,
        }
    }

    pub(crate) fn message(&self) -> String {
        match self {
            Report::Ready => "ready".into(),
            Report::Forwarded => "forwarded to the running client".into(),
            Report::Error { message } => message.clone(),
        }
    }
}

pub(crate) struct Channel {
    path: PathBuf,
}

impl Channel {
    /// The channel a detached child was started with, if any.
    pub(crate) fn from_env() -> Option<Channel> {
        std::env::var_os(ENV)
            .filter(|path| !path.is_empty())
            .map(|path| Channel {
                path: PathBuf::from(path),
            })
    }

    /// A fresh one-shot path in the per-user client state directory. The
    /// random component keeps two `svc ui` launches from reading each other's
    /// report; the private directory keeps it away from world-writable temp.
    pub(crate) fn create(dir: &Path) -> Result<Channel, String> {
        super::paths::create_private_dir(dir)
            .map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let path = dir.join(format!("status-{}-{stamp}.json", std::process::id()));
        Ok(Channel { path })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn send(&self, report: &Report) {
        let bytes = match serde_json::to_vec(report) {
            Ok(bytes) => bytes,
            Err(error) => {
                eprintln!("svc ui: cannot encode startup status: {error}");
                return;
            }
        };
        if let Err(error) = super::paths::replace_file(&self.path, &bytes) {
            eprintln!("svc ui: cannot write startup status: {error}");
        }
    }

    /// Wait for the child's report. A missing report after [`WAIT`] is a
    /// timeout, not a success: the window may still appear later, but the
    /// command line has to return.
    pub(crate) fn wait(&self, timeout: Duration) -> Result<Report, String> {
        let deadline = Instant::now() + timeout;
        loop {
            match fs::read(&self.path) {
                Ok(bytes) => {
                    let _ = fs::remove_file(&self.path);
                    return serde_json::from_slice(&bytes)
                        .map_err(|error| format!("invalid startup status: {error}"));
                }
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!(
                        "cannot read startup status {}: {error}",
                        self.path.display()
                    ))
                }
            }
            if Instant::now() >= deadline {
                let _ = fs::remove_file(&self.path);
                return Err(format!(
                    "timed out after {}s waiting for the UI",
                    timeout.as_secs()
                ));
            }
            std::thread::sleep(POLL);
        }
    }
}

pub(crate) fn wait_timeout() -> Duration {
    WAIT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_round_trips_and_names_its_exit() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-status");
        for report in [
            Report::Ready,
            Report::Forwarded,
            Report::Error {
                message: "boom".into(),
            },
        ] {
            let channel = Channel {
                path: temp.path().join("status.json"),
            };
            channel.send(&report);
            assert_eq!(
                channel.wait(Duration::from_secs(1)).expect("report"),
                report
            );
            assert!(!channel.path().exists(), "the one-shot file is consumed");
        }
        assert_eq!(Report::Ready.exit_code(), 0);
        assert_eq!(Report::Forwarded.exit_code(), 0);
        assert_eq!(
            Report::Error {
                message: "x".into()
            }
            .exit_code(),
            1
        );
    }

    #[test]
    fn a_missing_report_times_out() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-status");
        let channel = Channel {
            path: temp.path().join("missing.json"),
        };
        let error = channel
            .wait(Duration::from_millis(10))
            .expect_err("timeout");
        assert!(error.contains("timed out"), "{error}");
    }
}
