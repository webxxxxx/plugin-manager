//! Per-user locations and credentials for the desktop client.
//!
//! The daemon's [`crate::platform::paths`] are machine-wide when it runs as a
//! service. The client must use the logged-in user's directories instead:
//! shortcuts belong on that user's desktop, and the single-instance state must
//! not be shared between users.
//!
//! All environment reads happen once in [`ClientPaths::resolve`], at the same
//! boundary as the daemon's bootstrap. `SVCD_UI_STATE_DIR` and
//! `SVCD_UI_DESKTOP_DIR` are absolute-path overrides for portable installs and
//! tests; `SVCD_UI_PASSWORD` is the LAN password for the CLI shortcut commands.
//! An empty value means "not set".

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(crate) struct ClientPaths {
    pub(crate) state_dir: PathBuf,
    desktop_dir: Result<PathBuf, String>,
    /// Bearer password for the CLI shortcut commands in LAN mode.
    pub(crate) password: Option<String>,
}

impl ClientPaths {
    pub(crate) fn resolve() -> ClientPaths {
        Self::from_env(|name| std::env::var_os(name))
    }

    /// The environment lookup is a parameter so the rules are testable without
    /// mutating process state.
    fn from_env(env: impl Fn(&str) -> Option<OsString>) -> ClientPaths {
        let state_dir = override_dir(&env, "SVCD_UI_STATE_DIR").unwrap_or_else(|| {
            dirs::data_local_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("svcd")
                .join("ui")
        });
        let desktop_dir = override_dir(&env, "SVCD_UI_DESKTOP_DIR")
            .map(Ok)
            .unwrap_or_else(|| {
                dirs::desktop_dir().ok_or_else(|| {
                    "cannot find the desktop directory; set XDG_DESKTOP_DIR or SVCD_UI_DESKTOP_DIR"
                        .to_string()
                })
            });
        let password = env("SVCD_UI_PASSWORD").and_then(|value| {
            let value = value.to_string_lossy().into_owned();
            (!value.is_empty()).then_some(value)
        });
        ClientPaths {
            state_dir,
            desktop_dir,
            password,
        }
    }

    pub(crate) fn desktop_dir(&self) -> Result<&Path, String> {
        self.desktop_dir.as_deref().map_err(|error| error.clone())
    }
}

fn override_dir(env: impl Fn(&str) -> Option<OsString>, variable: &str) -> Option<PathBuf> {
    env(variable)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub(crate) fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Write a JSON/state file through a sibling temporary file and a rename.
///
/// Windows refuses to rename over an existing file, so the target is removed
/// first; the tiny gap is harmless because every reader treats a missing file
/// as "no previous value".
pub(crate) fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temporary = path.with_extension("tmp");
    write_private(&temporary, bytes)?;
    let _ = fs::remove_file(path);
    fs::rename(&temporary, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env(values: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let values: HashMap<String, OsString> = values
            .iter()
            .map(|(key, value)| (key.to_string(), OsString::from(value)))
            .collect();
        move |key| values.get(key).cloned()
    }

    #[test]
    fn explicit_overrides_are_used_verbatim() {
        let paths = ClientPaths::from_env(env(&[
            ("SVCD_UI_STATE_DIR", "D:/state"),
            ("SVCD_UI_DESKTOP_DIR", "D:/desk"),
            ("SVCD_UI_PASSWORD", "secret"),
        ]));
        assert_eq!(paths.state_dir, PathBuf::from("D:/state"));
        assert_eq!(paths.desktop_dir().expect("desktop"), Path::new("D:/desk"));
        assert_eq!(paths.password.as_deref(), Some("secret"));
    }

    #[test]
    fn empty_overrides_are_ignored() {
        let paths = ClientPaths::from_env(env(&[
            ("SVCD_UI_STATE_DIR", ""),
            ("SVCD_UI_DESKTOP_DIR", ""),
            ("SVCD_UI_PASSWORD", ""),
        ]));
        assert!(paths.state_dir.to_string_lossy().contains("svcd"));
        assert_eq!(paths.password, None);
    }

    #[test]
    fn state_writes_are_private_and_replace_atomically() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp")
            .join(format!("svcd-paths-{}", std::process::id()));
        create_private_dir(&root).expect("dir");
        let path = root.join("state.json");
        replace_file(&path, b"first").expect("first");
        replace_file(&path, b"second").expect("second");
        assert_eq!(fs::read(&path).expect("read"), b"second");
        let _ = fs::remove_dir_all(&root);
    }
}
