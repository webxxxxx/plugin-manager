//! Installed plugins whose manifest asks for a tray entry.
//!
//! The desktop client reads the installed manifests directly instead of going
//! through the daemon HTTP API: the tray must exist before the first page is
//! loaded, and the same files are already on the local machine. The daemon is
//! still the owner of install/uninstall; this is a read-only projection.

use std::path::PathBuf;

use crate::platform::config::Config;
use crate::platform::locations;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrayPlugin {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) command: String,
    pub(crate) default: Option<String>,
    pub(crate) dir: PathBuf,
}

impl TrayPlugin {
    /// Double-click action: the manifest's `default`, or `svc ui --plugin <id>`.
    pub(crate) fn default_command(&self) -> String {
        self.default
            .clone()
            .unwrap_or_else(|| format!("svc ui --plugin {}", self.id))
    }
}

pub(crate) fn tray_plugins(config: &Config) -> Vec<TrayPlugin> {
    let discovery = locations::discover(&config.paths.plugin_roots);
    let mut plugins = Vec::new();
    for found in discovery.found {
        let directory = found.root.join(&found.id);
        let Some(version) = crate::manage::current_version_at(&directory) else {
            continue;
        };
        let version_dir = directory.join(version);
        let Ok(manifest) = crate::manage::read_manifest(&version_dir) else {
            continue;
        };
        let Some(tray) = manifest.tray else {
            continue;
        };
        if tray.name.trim().is_empty() || tray.command.trim().is_empty() {
            continue;
        }
        plugins.push(TrayPlugin {
            id: found.id,
            name: tray.name,
            command: tray.command,
            default: tray.default,
            dir: version_dir,
        });
    }
    plugins.sort_by(|left, right| left.id.cmp(&right.id));
    plugins
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    fn install(root: &std::path::Path, id: &str, tray: serde_json::Value) {
        let directory = root.join("data").join("plugins").join(id);
        let version = directory.join("1.0.0");
        std::fs::create_dir_all(&version).expect("version dir");
        std::fs::write(directory.join("current"), "1.0.0").expect("current");
        let manifest = serde_json::json!({
            "schema": 1,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "desc": "test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/run"},
            "files": [],
            "tray": tray
        });
        std::fs::write(
            version.join("manifest.json"),
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");
    }

    fn config(root: &std::path::Path) -> Config {
        let paths = crate::platform::paths::Paths::under(root);
        Config::with_paths(crate::platform::settings::Settings::default(), None, paths)
    }

    #[test]
    fn a_manifest_tray_entry_becomes_a_tray_plugin() {
        let temp = TempDir::with_prefix("svcd-tray");
        install(
            temp.path(),
            "meow",
            serde_json::json!({"name": "打开 meow", "command": "svc ui --plugin meow"}),
        );
        let plugins = tray_plugins(&config(temp.path()));
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].id, "meow");
        assert_eq!(plugins[0].name, "打开 meow");
        assert_eq!(plugins[0].command, "svc ui --plugin meow");
        assert_eq!(plugins[0].default_command(), "svc ui --plugin meow");
        assert!(plugins[0].dir.ends_with("meow/1.0.0"));
    }

    #[test]
    fn a_tray_default_overrides_the_double_click_action() {
        let temp = TempDir::with_prefix("svcd-tray");
        install(
            temp.path(),
            "demo",
            serde_json::json!({
                "name": "Demo",
                "command": "svc start demo",
                "default": "svc ui --plugin demo"
            }),
        );
        let plugins = tray_plugins(&config(temp.path()));
        assert_eq!(plugins[0].default_command(), "svc ui --plugin demo");
    }

    #[test]
    fn plugins_without_a_tray_entry_are_skipped() {
        let temp = TempDir::with_prefix("svcd-tray");
        install(temp.path(), "plain", serde_json::Value::Null);
        assert!(tray_plugins(&config(temp.path())).is_empty());
    }
}
