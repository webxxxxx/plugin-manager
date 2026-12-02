//! Installed plugins whose manifest asks for a tray entry.
//!
//! The desktop client reads the installed manifests directly instead of going
//! through the daemon HTTP API: the tray must exist before the first page is
//! loaded, and the same files are already on the local machine. The daemon is
//! still the owner of install/uninstall; this is a read-only projection.
//!
//! Two manifest shapes reach here (#449): the legacy single `command` item, and
//! a flat `items` menu whose entries call a capability, run a built-in action,
//! or keep a shell command as the escape hatch.

use std::path::PathBuf;

use crate::manage::model::manifest::{Tray, TrayAction, TrayDelivery};
use crate::platform::config::Config;
use crate::platform::locations;

/// How one menu entry reaches the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Delivery {
    /// Invoke a capability in the running plugin (`tools/call "<id>.<cap>"`),
    /// starting the service first when `start` is set and it is not running.
    Call {
        capability: String,
        args: serde_json::Value,
        start: bool,
    },
    /// Stop the plugin service; never starts it.
    Stop,
    /// Open the plugin window in this client.
    Open,
    /// Legacy escape hatch: a shell command line, run like `tray.command`.
    Command(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub id: String,
    pub label: String,
    pub delivery: Delivery,
    /// Radio group name; `None` means the item is a plain action.
    pub group: Option<String>,
    /// The manifest's initial pick for the group.
    pub checked: bool,
}

/// One group/item pair: a radio selection or a reported `tray.state` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checked {
    pub group: String,
    pub item: String,
}

/// The radio-group selection the desktop client keeps for one plugin: the last
/// successfully delivered item per group. Native menu items cannot be queried
/// portably, so this map is the truth between menu rebuilds.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Selection {
    chosen: std::collections::BTreeMap<String, String>,
}

impl Selection {
    pub(crate) fn is_checked(&self, group: &str, item: &str) -> bool {
        self.chosen.get(group).is_some_and(|chosen| chosen == item)
    }

    pub(crate) fn select(&mut self, group: &str, item: &str) {
        self.chosen.insert(group.to_string(), item.to_string());
    }

    /// Seed from the manifest's `checked` hint: one initial pick per group.
    pub(crate) fn seed(&mut self, items: &[Item]) {
        for item in items {
            if !item.checked {
                continue;
            }
            if let Some(group) = &item.group {
                self.chosen.insert(group.clone(), item.id.clone());
            }
        }
    }
}

/// What a double-click runs: the plugin's own window, one menu item, or
/// (legacy) a shell command line that need not be a menu entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum DefaultAction {
    /// No `tray.default` and the plugin has a UI: open its window.
    Open,
    Item(usize),
    Command(String),
}

#[derive(Debug, Clone)]
pub(crate) struct TrayPlugin {
    pub id: String,
    pub name: String,
    pub items: Vec<Item>,
    pub default: DefaultAction,
    /// Capability that reports the live radio selection (#450).
    pub state: Option<String>,
    pub dir: PathBuf,
}

/// Which plugin trays a freshly started client creates: none for `svc ui`
/// (the svcd icon is the only tray), and only the launched plugin for
/// `svc ui --plugin <id>`. A plugin's tray appears when its window opens
/// (`ensure_plugin_tray`), so the two shortcuts stay separate (#461).
pub(crate) fn startup_plugins(config: &Config, plugin: Option<&str>) -> Vec<TrayPlugin> {
    match plugin {
        Some(id) => tray_plugin(config, id).into_iter().collect(),
        None => Vec::new(),
    }
}

/// Re-read one installed plugin's tray entry. Used when a plugin window opens
/// after the client started: the icon must exist even though the startup scan
/// predates the install (#452).
pub(crate) fn tray_plugin(config: &Config, id: &str) -> Option<TrayPlugin> {
    let discovery = locations::discover(&config.paths.plugin_roots);
    let found = discovery.found.into_iter().find(|found| found.id == id)?;
    project(found)
}

fn project(found: locations::Found) -> Option<TrayPlugin> {
    let directory = found.root.join(&found.id);
    let version = crate::manage::current_version_at(&directory)?;
    let version_dir = directory.join(version);
    let manifest = crate::manage::read_manifest(&version_dir).ok()?;
    let has_ui = manifest.ui.is_some();
    let tray = manifest.tray?;
    let Some((items, default)) = menu(&tray, &found.id, has_ui) else {
        eprintln!("svc ui: tray for {} is not renderable; skipped", found.id);
        return None;
    };
    Some(TrayPlugin {
        id: found.id,
        name: tray.name,
        items,
        default,
        state: tray.state,
        dir: version_dir,
    })
}

/// Project one manifest tray entry into menu items. `None` means the entry is
/// malformed (install rejects it); the client skips the icon instead of
/// showing a menu half of whose entries do nothing.
fn menu(tray: &Tray, id: &str, has_ui: bool) -> Option<(Vec<Item>, DefaultAction)> {
    if tray.name.trim().is_empty() {
        return None;
    }
    if tray.items.is_empty() {
        let command = tray.command.as_ref()?;
        let default = match &tray.default {
            Some(line) => DefaultAction::Command(line.clone()),
            None => DefaultAction::Command(format!("svc ui --plugin {id}")),
        };
        return Some((
            vec![Item {
                id: "open".to_string(),
                label: tray.name.clone(),
                delivery: Delivery::Command(command.clone()),
                group: None,
                checked: false,
            }],
            default,
        ));
    }
    let mut items = Vec::with_capacity(tray.items.len());
    for item in &tray.items {
        let delivery = match item.delivery()? {
            TrayDelivery::Call {
                capability,
                args,
                start,
            } => Delivery::Call {
                capability: capability.to_string(),
                args: args.cloned().unwrap_or_else(|| serde_json::json!({})),
                start,
            },
            TrayDelivery::Action(TrayAction::Open) => Delivery::Open,
            TrayDelivery::Action(TrayAction::Stop) => Delivery::Stop,
            TrayDelivery::Command(line) => Delivery::Command(line.to_string()),
        };
        items.push(Item {
            id: item.id.clone(),
            label: item.label.clone(),
            delivery,
            group: item.group.clone(),
            checked: item.checked.unwrap_or(false),
        });
    }
    let default = match &tray.default {
        Some(default) => DefaultAction::Item(items.iter().position(|item| &item.id == default)?),
        // No default: a double-click opens the plugin's own window (web/gui
        // plugins). A plugin without a UI has nothing to open, so it falls
        // back to the first item.
        None if has_ui => DefaultAction::Open,
        None => DefaultAction::Item(0),
    };
    Some((items, default))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    fn install(root: &std::path::Path, id: &str, tray: serde_json::Value) {
        install_with_ui(root, id, tray, false);
    }

    fn install_with_ui(root: &std::path::Path, id: &str, tray: serde_json::Value, ui: bool) {
        let directory = root.join("data").join("plugins").join(id);
        let version = directory.join("1.0.0");
        std::fs::create_dir_all(&version).expect("version dir");
        std::fs::write(directory.join("current"), "1.0.0").expect("current");
        let mut manifest = serde_json::json!({
            "schema": 1,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "desc": "test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/run"},
            "files": [],
            "capabilities": [
                {"name": "mode", "desc": "选模式", "inputSchema": {}},
                {"name": "tray_state", "desc": "当前模式", "inputSchema": {}}
            ],
            "tray": tray
        });
        if ui {
            manifest["ui"] = serde_json::json!({"type": "web", "entry": "index.html"});
            manifest["files"] = serde_json::json!([
                {"path": "payload/web/index.html", "size": 3, "sha256": "00", "mode": 420}
            ]);
        }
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

    fn only_plugin(tray: serde_json::Value) -> TrayPlugin {
        only_plugin_with_ui(tray, false)
    }

    fn only_plugin_with_ui(tray: serde_json::Value, ui: bool) -> TrayPlugin {
        let temp = TempDir::with_prefix("svcd-tray");
        install_with_ui(temp.path(), "demo", tray, ui);
        tray_plugin(&config(temp.path()), "demo").expect("one tray plugin")
    }

    #[test]
    fn a_legacy_manifest_becomes_one_command_item() {
        let plugin = only_plugin(serde_json::json!({
            "name": "打开 meow",
            "command": "svc ui --plugin demo"
        }));
        assert_eq!(plugin.name, "打开 meow");
        assert_eq!(plugin.items.len(), 1);
        assert_eq!(plugin.items[0].label, "打开 meow");
        assert_eq!(
            plugin.items[0].delivery,
            Delivery::Command("svc ui --plugin demo".into())
        );
        assert_eq!(
            plugin.default,
            DefaultAction::Command("svc ui --plugin demo".into())
        );
        assert!(plugin.dir.ends_with("demo/1.0.0"));
    }

    #[test]
    fn a_legacy_default_stays_a_double_click_command() {
        let plugin = only_plugin(serde_json::json!({
            "name": "Demo",
            "command": "svc start demo",
            "default": "svc ui --plugin demo"
        }));
        assert_eq!(
            plugin.default,
            DefaultAction::Command("svc ui --plugin demo".into())
        );
    }

    #[test]
    fn a_menu_projects_each_item_delivery() {
        let plugin = only_plugin(serde_json::json!({
            "name": "WireGuard",
            "default": "tun",
            "items": [
                {"id": "off", "label": "关闭", "call": "mode", "args": {"mode": "off"}},
                {"id": "tun", "label": "TUN", "call": "mode", "args": {"mode": "tun"}},
                {"id": "panel", "label": "面板", "action": "open"},
                {"id": "quit", "label": "退出", "action": "stop"},
                {"id": "shell", "label": "Shell", "command": "svc ui --plugin demo"}
            ]
        }));
        assert_eq!(plugin.items.len(), 5);
        assert_eq!(
            plugin.items[0].delivery,
            Delivery::Call {
                capability: "mode".into(),
                args: serde_json::json!({"mode": "off"}),
                start: true,
            }
        );
        assert_eq!(plugin.items[2].delivery, Delivery::Open);
        assert_eq!(plugin.items[3].delivery, Delivery::Stop);
        assert_eq!(
            plugin.items[4].delivery,
            Delivery::Command("svc ui --plugin demo".into())
        );
        assert_eq!(plugin.default, DefaultAction::Item(1));
    }

    #[test]
    fn a_call_item_starts_by_default_and_can_opt_out() {
        let plugin = only_plugin(serde_json::json!({
            "name": "Demo",
            "items": [
                {"id": "go", "label": "Go", "call": "mode"},
                {"id": "later", "label": "Later", "call": "mode", "start": false}
            ]
        }));
        assert_eq!(
            plugin.items[0].delivery,
            Delivery::Call {
                capability: "mode".into(),
                args: serde_json::json!({}),
                start: true,
            }
        );
        assert_eq!(
            plugin.items[1].delivery,
            Delivery::Call {
                capability: "mode".into(),
                args: serde_json::json!({}),
                start: false,
            }
        );
    }

    #[test]
    fn a_group_marks_its_initial_pick_and_selection_is_exclusive() {
        let plugin = only_plugin(serde_json::json!({
            "name": "WireGuard",
            "items": [
                {"id": "off", "label": "关闭", "call": "mode", "group": "mode", "checked": true},
                {"id": "tun", "label": "TUN", "call": "mode", "group": "mode"},
                {"id": "quit", "label": "退出", "action": "stop"}
            ]
        }));
        assert_eq!(plugin.items[0].group.as_deref(), Some("mode"));
        assert!(plugin.items[0].checked);
        assert!(!plugin.items[1].checked);
        assert_eq!(plugin.items[2].group, None);

        let mut selection = Selection::default();
        selection.seed(&plugin.items);
        assert!(selection.is_checked("mode", "off"));
        assert!(!selection.is_checked("mode", "tun"));

        // One pick per group: selecting a sibling replaces the old pick.
        selection.select("mode", "tun");
        assert!(!selection.is_checked("mode", "off"));
        assert!(selection.is_checked("mode", "tun"));
    }

    #[test]
    fn a_menu_can_declare_the_capability_that_reports_its_selection() {
        let plugin = only_plugin(serde_json::json!({
            "name": "WireGuard",
            "state": "tray_state",
            "items": [
                {"id": "off", "label": "关闭", "call": "mode", "group": "mode"},
                {"id": "tun", "label": "TUN", "call": "mode", "group": "mode"}
            ]
        }));
        assert_eq!(plugin.state.as_deref(), Some("tray_state"));

        let legacy = only_plugin(serde_json::json!({
            "name": "Demo",
            "command": "svc ui --plugin demo"
        }));
        assert_eq!(legacy.state, None);
    }

    #[test]
    fn a_missing_default_opens_the_ui_and_falls_back_to_the_first_item() {
        let with_ui = only_plugin_with_ui(
            serde_json::json!({
                "name": "Demo",
                "items": [
                    {"id": "go", "label": "Go", "call": "mode"},
                    {"id": "quit", "label": "退出", "action": "stop"}
                ]
            }),
            true,
        );
        assert_eq!(with_ui.default, DefaultAction::Open);

        let explicit = only_plugin_with_ui(
            serde_json::json!({
                "name": "Demo",
                "default": "go",
                "items": [
                    {"id": "go", "label": "Go", "call": "mode"},
                    {"id": "quit", "label": "退出", "action": "stop"}
                ]
            }),
            true,
        );
        assert_eq!(explicit.default, DefaultAction::Item(0));

        let without_ui = only_plugin(serde_json::json!({
            "name": "Demo",
            "items": [
                {"id": "go", "label": "Go", "call": "mode"},
                {"id": "quit", "label": "退出", "action": "stop"}
            ]
        }));
        assert_eq!(without_ui.default, DefaultAction::Item(0));
    }

    #[test]
    fn one_plugin_can_be_reloaded_by_id_for_a_late_window() {
        let temp = TempDir::with_prefix("svcd-tray");
        install(
            temp.path(),
            "demo",
            serde_json::json!({
                "name": "Demo",
                "items": [{"id": "go", "label": "Go", "call": "mode"}]
            }),
        );
        let config = config(temp.path());
        let plugin = tray_plugin(&config, "demo").expect("demo has a tray");
        assert_eq!(plugin.id, "demo");
        assert_eq!(plugin.items.len(), 1);
        assert!(tray_plugin(&config, "missing").is_none());

        install(temp.path(), "plain", serde_json::Value::Null);
        assert!(tray_plugin(&config, "plain").is_none());
    }

    #[test]
    fn plugins_without_a_tray_entry_are_skipped() {
        let temp = TempDir::with_prefix("svcd-tray");
        install(temp.path(), "plain", serde_json::Value::Null);
        assert!(tray_plugin(&config(temp.path()), "plain").is_none());
    }

    #[test]
    fn only_the_launched_plugin_gets_a_tray_at_startup() {
        let temp = TempDir::with_prefix("svcd-tray");
        let tray = serde_json::json!({
            "name": "Demo",
            "items": [{"id": "go", "label": "Go", "call": "mode"}]
        });
        install(temp.path(), "demo", tray.clone());
        install(temp.path(), "other", tray);
        let config = config(temp.path());
        assert!(startup_plugins(&config, None).is_empty());
        let only = startup_plugins(&config, Some("demo"));
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].id, "demo");
        assert!(startup_plugins(&config, Some("missing")).is_empty());
    }

    #[test]
    fn an_unrenderable_menu_is_skipped() {
        let temp = TempDir::with_prefix("svcd-tray");
        install(
            temp.path(),
            "broken",
            serde_json::json!({
                "name": "Broken",
                "items": [
                    {"id": "both", "label": "Both", "call": "mode", "action": "stop"}
                ]
            }),
        );
        assert!(tray_plugin(&config(temp.path()), "broken").is_none());
    }
}
