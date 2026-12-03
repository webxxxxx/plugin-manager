//! Desktop shortcuts: one per plugin plus one for the client itself.
//!
//! The daemon installs plugins as root/System; it must not write into a
//! particular user's desktop. The desktop client creates shortcuts on demand
//! (`svc ui shortcut add`, or the button in the list) and records what it
//! created in a per-user index so it can update or remove exactly its own
//! files.
//!
//! Each plugin shortcut launches the *same* installed binary:
//!
//! ```text
//! svc ui --plugin <id>
//! ```
//!
//! The client's own shortcut (`svc ui shortcut add` without an id) runs
//! `svc ui` with no plugin. Both forms go through [`super::instance`]: a
//! running client focuses or opens the window instead of starting a second
//! tray.

mod format;
mod prune;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::args::ShortcutAction;
use super::base;
use super::http;
use super::paths::ClientPaths;
use format::{extension, remove_path, write_shortcut, DeleteOutcome};

/// The client shortcut's name, matching the main window and tray tooltip.
const APP_NAME: &str = "svcd 服务";
/// Listing label for the client shortcut; never a valid plugin id.
const APP_ID: &str = "svc ui";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) id: String,
    pub(crate) name: String,
    /// `true` for the client itself: the shortcut runs `svc ui`, not
    /// `svc ui --plugin <id>`.
    pub(crate) app: bool,
}

impl Target {
    /// The one place that turns a plugin id + optional display name into the
    /// pair used by a window title and a shortcut name.
    pub(crate) fn new(id: impl Into<String>, name: Option<&str>) -> Target {
        let id = id.into();
        let name = name.unwrap_or(&id).chars().take(128).collect::<String>();
        Target {
            id,
            name,
            app: false,
        }
    }

    fn app() -> Target {
        Target {
            id: APP_ID.into(),
            name: APP_NAME.into(),
            app: true,
        }
    }
}

#[derive(Debug, Deserialize)]
struct Services {
    #[serde(default)]
    services: Vec<ServiceSummary>,
}

#[derive(Debug, Deserialize)]
struct ServiceSummary {
    id: String,
    #[serde(rename = "displayName", default)]
    display_name: Option<String>,
    #[serde(rename = "hasUI", default)]
    has_ui: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    shortcuts: BTreeMap<String, Record>,
    /// The client's own shortcut, kept out of `shortcuts` so reconciling the
    /// plugin list (`prune`) can never delete it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    app: Option<Record>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    file: String,
    name: String,
}

enum Failure {
    /// The daemon is not reachable: the CLI convention is exit 2.
    Unreachable(String),
    /// Any other failure: exit 1.
    Failed(String),
}

impl Failure {
    fn message(&self) -> &str {
        match self {
            Failure::Unreachable(message) | Failure::Failed(message) => message,
        }
    }

    fn exit_code(&self) -> i32 {
        match self {
            Failure::Unreachable(_) => super::EXIT_DAEMON_UNREACHABLE,
            Failure::Failed(_) => super::EXIT_FAILURE,
        }
    }
}

pub(crate) fn run(
    config: &crate::platform::config::Config,
    action: ShortcutAction,
    client: &ClientPaths,
) -> i32 {
    let result = match action {
        ShortcutAction::List => list(client).map_err(Failure::Failed),
        ShortcutAction::AddApp => add_app(client),
        ShortcutAction::RemoveApp => remove_app(client).map_err(Failure::Failed),
        ShortcutAction::Remove(id) => remove(&id, client).map_err(Failure::Failed),
        ShortcutAction::Prune => prune::prune(config, client),
        ShortcutAction::Add(id) => add_one(config, &id, client),
        ShortcutAction::AddAll => add_all(config, client),
    };
    match result {
        Ok(()) => super::EXIT_OK,
        Err(error) => {
            eprintln!("svc ui shortcut: {}", error.message());
            error.exit_code()
        }
    }
}

fn add_one(
    config: &crate::platform::config::Config,
    id: &str,
    client: &ClientPaths,
) -> Result<(), Failure> {
    let base =
        base::Base::discover(config).map_err(|error| Failure::Unreachable(error.to_string()))?;
    let services = fetch_services(&base, client)?;
    let service = services
        .services
        .into_iter()
        .find(|service| service.id == id)
        .ok_or_else(|| Failure::Failed(format!("no service with id {id:?}")))?;
    if !service.has_ui {
        return Err(Failure::Failed(format!(
            "{id} has no web/gui UI; there is no page to open"
        )));
    }
    let icon = icon_for(config, id, &client.state_dir);
    let path = create(&to_target(service), client, icon.as_deref()).map_err(Failure::Failed)?;
    println!("created {}", path.display());
    Ok(())
}

fn add_all(config: &crate::platform::config::Config, client: &ClientPaths) -> Result<(), Failure> {
    let base =
        base::Base::discover(config).map_err(|error| Failure::Unreachable(error.to_string()))?;
    let services = fetch_services(&base, client)?;
    let targets: Vec<Target> = services
        .services
        .into_iter()
        .filter(|service| service.has_ui)
        .map(to_target)
        .collect();
    if targets.is_empty() {
        println!("no plugins with a UI");
        return Ok(());
    }
    let mut failures = Vec::new();
    for target in &targets {
        let icon = icon_for(config, &target.id, &client.state_dir);
        match create(target, client, icon.as_deref()) {
            Ok(path) => println!("{} -> {}", target.id, path.display()),
            Err(error) => {
                eprintln!("{}: {}", target.id, error);
                failures.push(target.id.clone());
            }
        }
    }
    if failures.is_empty() {
        println!("created {} shortcut(s)", targets.len());
        Ok(())
    } else {
        Err(Failure::Failed(format!(
            "{} of {} shortcut(s) failed: {}",
            failures.len(),
            targets.len(),
            failures.join(", ")
        )))
    }
}

fn to_target(service: ServiceSummary) -> Target {
    Target::new(service.id, service.display_name.as_deref())
}

/// Create the shortcut for the client itself: `svc ui` with no plugin.
fn add_app(client: &ClientPaths) -> Result<(), Failure> {
    let icon = super::assets::app_shortcut(&client.state_dir);
    let path = create_app(client, icon.as_deref()).map_err(Failure::Failed)?;
    println!("created {}", path.display());
    Ok(())
}

fn remove_app(client: &ClientPaths) -> Result<(), String> {
    let removed = remove_app_in(client.desktop_dir()?, &index_path(client))?;
    if removed {
        println!("removed {APP_ID}");
        Ok(())
    } else {
        Err(format!(
            "no shortcut recorded for {APP_ID}; nothing was removed"
        ))
    }
}

pub(crate) fn create(
    target: &Target,
    client: &ClientPaths,
    icon: Option<&Path>,
) -> Result<PathBuf, String> {
    let dir = client.desktop_dir()?;
    let index_path = index_path(client);
    let exe = std::env::current_exe().map_err(|error| format!("cannot locate svc: {error}"))?;
    let fallback = if icon.is_none() {
        super::icon::plugin_shortcut(&client.state_dir)
    } else {
        None
    };
    create_in(dir, &index_path, target, &exe, icon.or(fallback.as_deref()))
}

fn create_app(client: &ClientPaths, icon: Option<&Path>) -> Result<PathBuf, String> {
    let dir = client.desktop_dir()?;
    let index_path = index_path(client);
    let exe = std::env::current_exe().map_err(|error| format!("cannot locate svc: {error}"))?;
    create_app_in(dir, &index_path, &Target::app(), &exe, icon)
}

fn create_app_in(
    dir: &Path,
    index_path: &Path,
    target: &Target,
    exe: &Path,
    icon: Option<&Path>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let mut index = Index::load(index_path)?;
    let file = pick_file(dir, &index, target, index.app.as_ref());
    let path = dir.join(&file);
    write_shortcut(&path, target, exe, icon)?;
    let previous = index.app.replace(Record {
        file: file.clone(),
        name: target.name.clone(),
    });
    remove_stale_file(dir, previous, &file);
    index.save(index_path)?;
    Ok(path)
}

fn remove_app_in(dir: &Path, index_path: &Path) -> Result<bool, String> {
    let mut index = Index::load(index_path)?;
    let Some(record) = index.app.clone() else {
        return Ok(false);
    };
    match remove_path(&dir.join(&record.file)) {
        DeleteOutcome::Deleted | DeleteOutcome::Missing => {}
        DeleteOutcome::Failed(error) => return Err(error),
    }
    index.app = None;
    index.save(index_path)?;
    Ok(true)
}

fn create_in(
    dir: &Path,
    index_path: &Path,
    target: &Target,
    exe: &Path,
    icon: Option<&Path>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let mut index = Index::load(index_path)?;
    let file = pick_file(dir, &index, target, index.shortcuts.get(&target.id));
    let path = dir.join(&file);
    write_shortcut(&path, target, exe, icon)?;
    let previous = index.shortcuts.insert(
        target.id.clone(),
        Record {
            file: file.clone(),
            name: target.name.clone(),
        },
    );
    remove_stale_file(dir, previous, &file);
    index.save(index_path)?;
    Ok(path)
}

fn remove(id: &str, client: &ClientPaths) -> Result<(), String> {
    if remove_record(client, id)? {
        println!("removed {id}");
        Ok(())
    } else {
        Err(format!(
            "no shortcut recorded for {id}; nothing was removed"
        ))
    }
}

/// Drop one recorded shortcut; `Ok(false)` when nothing was recorded.
///
/// The console calls this after it deletes a plugin: there may be no shortcut,
/// and that is not a failure.
pub(crate) fn remove_record(client: &ClientPaths, id: &str) -> Result<bool, String> {
    let dir = client.desktop_dir()?;
    remove_record_in(dir, &index_path(client), id)
}

fn remove_record_in(dir: &Path, index_path: &Path, id: &str) -> Result<bool, String> {
    let mut index = Index::load(index_path)?;
    let Some(record) = index.shortcuts.get(id).cloned() else {
        return Ok(false);
    };
    match remove_path(&dir.join(&record.file)) {
        DeleteOutcome::Deleted | DeleteOutcome::Missing => {}
        // Keep the record: the file is still on the desktop, and a record is
        // the only way to find it again.
        DeleteOutcome::Failed(error) => return Err(error),
    }
    index.shortcuts.remove(id);
    index.save(index_path)?;
    Ok(true)
}

fn list(client: &ClientPaths) -> Result<(), String> {
    let index = Index::load(&index_path(client))?;
    let dir = client.desktop_dir()?;
    if index.shortcuts.is_empty() && index.app.is_none() {
        println!("no shortcuts");
        return Ok(());
    }
    if let Some(record) = &index.app {
        let path = dir.join(&record.file);
        println!(
            "{APP_ID}\t{}\t{}{}",
            record.name,
            path.display(),
            if path.exists() { "" } else { " (missing)" }
        );
    }
    for (id, record) in &index.shortcuts {
        let path = dir.join(&record.file);
        println!(
            "{id}\t{}\t{}{}",
            record.name,
            path.display(),
            if path.exists() { "" } else { " (missing)" }
        );
    }
    Ok(())
}

/// The service list every shortcut action reads.
fn fetch_services(base: &base::Base, client: &ClientPaths) -> Result<Services, Failure> {
    http::get_json(base, "/api/v1/services", client.password.as_deref()).map_err(Failure::Failed)
}

/// The file a new shortcut gets: the sanitized display name, plus `(2)`, `(3)`
/// on collisions. An old record is migrated to that name, so existing
/// shortcuts lose the ` - <id>` suffix.
fn pick_file(dir: &Path, index: &Index, target: &Target, current: Option<&Record>) -> String {
    let suffix = extension();
    let base = sanitized_stem(&target.name, &target.id);
    let desired = format!("{base}{suffix}");
    if let Some(record) = current {
        if record.file == desired {
            return desired;
        }
    }
    if !is_taken(dir, index, &desired) {
        return desired;
    }
    let mut counter = 2;
    let mut candidate = format!("{base} ({counter}){suffix}");
    while is_taken(dir, index, &candidate) {
        counter += 1;
        candidate = format!("{base} ({counter}){suffix}");
    }
    candidate
}

fn is_taken(dir: &Path, index: &Index, candidate: &str) -> bool {
    dir.join(candidate).exists()
        || index
            .shortcuts
            .values()
            .any(|record| record.file == candidate)
        || index
            .app
            .as_ref()
            .is_some_and(|record| record.file == candidate)
}

/// Delete the file a replaced record pointed at, when the name changed.
fn remove_stale_file(dir: &Path, previous: Option<Record>, file: &str) {
    let Some(previous) = previous else {
        return;
    };
    if previous.file == file {
        return;
    }
    if let DeleteOutcome::Failed(error) = remove_path(&dir.join(&previous.file)) {
        // The new record already points at the new file; the old one is a
        // leftover this client can no longer find. Say so rather than fail an
        // add that otherwise worked.
        eprintln!("svc ui shortcut: cannot remove the old shortcut: {error}");
    }
}

fn sanitized_stem(name: &str, id: &str) -> String {
    let mut out = String::new();
    for character in name.chars() {
        if character.is_control()
            || matches!(
                character,
                '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
            )
        {
            out.push('_');
        } else {
            out.push(character);
        }
    }
    let out = out.trim().trim_matches('.').trim().to_string();
    let mut out = if out.is_empty() {
        id.to_string()
    } else {
        out.chars().take(80).collect()
    };
    if is_reserved_windows_name(&out) {
        out = format!("_{out}");
    }
    out
}

fn is_reserved_windows_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name);
    let upper = stem.to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.as_bytes()[3].is_ascii_digit())
}

fn valid_file(file: &str) -> bool {
    !file.is_empty()
        && !file.starts_with('.')
        && !file.contains('/')
        && !file.contains('\\')
        && Path::new(file).components().count() == 1
}

fn index_path(client: &ClientPaths) -> PathBuf {
    client.state_dir.join("shortcuts.json")
}

impl Index {
    fn load(path: &Path) -> Result<Index, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Index::default())
            }
            Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
        };
        let index: Index = serde_json::from_str(&text)
            .map_err(|error| format!("{} is corrupt: {error}", path.display()))?;
        for (id, record) in &index.shortcuts {
            if !valid_file(&record.file) {
                return Err(format!(
                    "{} records an unsafe file name for {id}: {:?}",
                    path.display(),
                    record.file
                ));
            }
        }
        if let Some(record) = &index.app {
            if !valid_file(&record.file) {
                return Err(format!(
                    "{} records an unsafe file name for {APP_ID}: {:?}",
                    path.display(),
                    record.file
                ));
            }
        }
        Ok(index)
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            super::paths::create_private_dir(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("cannot encode shortcut index: {error}"))?;
        super::paths::replace_file(path, &bytes)
            .map_err(|error| format!("cannot replace {}: {error}", path.display()))
    }
}

/// The icon a shortcut on this host can use. Windows `.lnk` needs an `.ico`;
/// macOS wants `.icns`; Linux accepts the display preference (png/svg/ico).
pub(crate) fn icon_for(
    config: &crate::platform::config::Config,
    id: &str,
    state_dir: &Path,
) -> Option<PathBuf> {
    super::assets::shortcut_icon(config, id, state_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str, id: &str) -> Target {
        Target {
            id: id.into(),
            name: name.into(),
            app: false,
        }
    }

    #[test]
    fn the_services_envelope_is_the_api_shape() {
        let parsed: Services = serde_json::from_str(
            r#"{"services":[{"id":"demo","displayName":"演示","hasUI":true,"kind":"plugin"}]}"#,
        )
        .expect("services");
        assert_eq!(parsed.services.len(), 1);
        assert_eq!(parsed.services[0].display_name.as_deref(), Some("演示"));
        assert!(parsed.services[0].has_ui);
    }

    #[test]
    fn names_are_sanitized_for_every_desktop_filesystem() {
        assert_eq!(sanitized_stem("My:Plugin/One", "demo"), "My_Plugin_One");
        assert_eq!(sanitized_stem("  ...  ", "demo"), "demo");
        assert_eq!(sanitized_stem("CON", "demo"), "_CON");
        assert_eq!(sanitized_stem("com1.txt", "demo"), "_com1.txt");
        assert_eq!(sanitized_stem("a\u{0}b", "demo"), "a_b");
    }

    #[test]
    fn reserved_names_only_match_the_stem() {
        assert!(is_reserved_windows_name("NUL"));
        assert!(is_reserved_windows_name("LPT9.log"));
        assert!(!is_reserved_windows_name("NULL"));
        assert!(!is_reserved_windows_name("COM10"));
    }

    #[test]
    fn a_record_is_migrated_to_the_display_name() {
        let mut index = Index::default();
        index.shortcuts.insert(
            "demo".into(),
            Record {
                file: format!("Old Name - demo{}", extension()),
                name: "Old Name".into(),
            },
        );
        let picked = pick_file(
            Path::new("."),
            &index,
            &target("New Name", "demo"),
            index.shortcuts.get("demo"),
        );
        assert_eq!(picked, format!("New Name{}", extension()));
    }

    #[test]
    fn a_collision_gets_a_number_not_the_plugin_id() {
        let mut index = Index::default();
        index.shortcuts.insert(
            "other".into(),
            Record {
                file: format!("Demo{}", extension()),
                name: "Demo".into(),
            },
        );
        let picked = pick_file(
            Path::new("."),
            &index,
            &target("Demo", "demo"),
            index.shortcuts.get("demo"),
        );
        assert_eq!(picked, format!("Demo (2){}", extension()));
    }

    #[test]
    fn an_existing_display_name_file_is_reused() {
        let mut index = Index::default();
        index.shortcuts.insert(
            "demo".into(),
            Record {
                file: format!("Demo{}", extension()),
                name: "Demo".into(),
            },
        );
        let picked = pick_file(
            Path::new("."),
            &index,
            &target("Demo", "demo"),
            index.shortcuts.get("demo"),
        );
        assert_eq!(picked, format!("Demo{}", extension()));
    }

    #[test]
    fn a_record_with_an_unsafe_file_is_rejected() {
        let text = r#"{"shortcuts":{"demo":{"file":"../evil","name":"Demo"}}}"#;
        let parsed: Index = serde_json::from_str(text).expect("json");
        assert!(!valid_file(&parsed.shortcuts["demo"].file));
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_shortcut_is_written_reused_and_removed() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut");
        let dir = scratch.path();
        let index = dir.join("shortcuts.json");
        let exe = std::env::current_exe().expect("test exe");
        let target = target("演示", "demo");
        let path = create_in(dir, &index, &target, &exe, None).expect("create");
        assert_eq!(
            path.extension().and_then(|value| value.to_str()),
            Some("lnk")
        );
        let bytes = std::fs::read(&path).expect("read lnk");
        assert_eq!(&bytes[..4], &[0x4c, 0x00, 0x00, 0x00], "Shell Link header");
        let again = create_in(dir, &index, &target, &exe, None).expect("idempotent");
        assert_eq!(again, path);
        let index_text = std::fs::read_to_string(&index).expect("index");
        assert!(index_text.contains("\"demo\""));
        assert!(remove_record_in(dir, &index, "demo").expect("remove"));
        assert!(!path.exists());
    }

    #[test]
    fn an_index_round_trips_through_json() {
        let mut index = Index::default();
        index.shortcuts.insert(
            "demo".into(),
            Record {
                file: format!("Demo{}", extension()),
                name: "演示".into(),
            },
        );
        let index = Index {
            app: Some(Record {
                file: format!("svcd 服务{}", extension()),
                name: "svcd 服务".into(),
            }),
            ..index
        };
        let text = serde_json::to_string(&index).expect("encode");
        let back: Index = serde_json::from_str(&text).expect("decode");
        assert_eq!(back.shortcuts["demo"].name, "演示");
        assert_eq!(
            back.app.as_ref().map(|record| record.name.as_str()),
            Some("svcd 服务")
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_client_shortcut_is_written_reused_and_removed() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-app");
        let dir = scratch.path();
        let index = dir.join("shortcuts.json");
        let exe = std::env::current_exe().expect("test exe");
        let app = Target::app();
        let path = create_app_in(dir, &index, &app, &exe, None).expect("create");
        assert_eq!(
            path.extension().and_then(|value| value.to_str()),
            Some("lnk")
        );
        let again = create_app_in(dir, &index, &app, &exe, None).expect("idempotent");
        assert_eq!(again, path);
        let saved = std::fs::read_to_string(&index).expect("index");
        assert!(saved.contains("\"app\""));
        assert!(remove_app_in(dir, &index).expect("remove"));
        assert!(!path.exists());
        assert!(!remove_app_in(dir, &index).expect("already gone"));
    }

    #[test]
    fn the_client_and_a_plugin_never_share_a_file_name() {
        let index = Index {
            app: Some(Record {
                file: format!("svcd 服务{}", extension()),
                name: "svcd 服务".into(),
            }),
            ..Default::default()
        };
        let picked = pick_file(Path::new("."), &index, &target("svcd 服务", "demo"), None);
        assert_eq!(picked, format!("svcd 服务 (2){}", extension()));
    }

    #[test]
    fn an_app_record_with_an_unsafe_file_is_rejected() {
        let scratch =
            crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-app-index");
        let path = scratch.path().join("shortcuts.json");
        fs::write(&path, r#"{"app":{"file":"../evil","name":"svcd"}}"#).expect("write");
        assert!(Index::load(&path).is_err());
    }
}
