//! Per-plugin desktop shortcuts.
//!
//! The daemon installs plugins as root/System; it must not write into a
//! particular user's desktop. The desktop client creates shortcuts on demand
//! (`svc ui shortcut add`, or the button in the list) and records what it
//! created in a per-user index so it can update or remove exactly its own
//! files.
//!
//! Each shortcut launches the *same* installed binary:
//!
//! ```text
//! svc ui --plugin <id>
//! ```
//!
//! A running client receives that through [`super::instance`] and focuses or
//! opens the plugin window instead of starting a second tray.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::args::ShortcutAction;
use super::base;
use super::http;
use super::paths::ClientPaths;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) id: String,
    pub(crate) name: String,
}

impl Target {
    /// The one place that turns a plugin id + optional display name into the
    /// pair used by a window title and a shortcut name.
    pub(crate) fn new(id: impl Into<String>, name: Option<&str>) -> Target {
        let id = id.into();
        let name = name.unwrap_or(&id).chars().take(128).collect::<String>();
        Target { id, name }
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
    file: String,
    name: String,
}

/// What the path a record names turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// Nothing at the recorded path.
    Missing,
    /// The file carries a marker naming this plugin.
    Ours,
    /// The file carries a marker naming something else: never delete it.
    SomeoneElses,
    /// No readable marker (`.lnk`) or none in the format; the record is the
    /// evidence that this client created the file.
    Unmarked,
}

/// Why a stale record was dropped without deleting a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForgetReason {
    Missing,
    NotOurs,
}

/// One reconciliation step: built by [`plan_prune`], executed by [`apply_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum PruneAction {
    Delete {
        id: String,
        file: String,
    },
    Forget {
        id: String,
        file: String,
        reason: ForgetReason,
    },
}

#[derive(Debug, Default, PartialEq, Eq)]
struct PrunePlan {
    actions: Vec<PruneAction>,
}

/// What [`apply_plan`] did, so the caller can save the index and report.
#[derive(Debug, Default, PartialEq, Eq)]
struct Applied {
    removed: usize,
    forgotten: usize,
    notes: Vec<String>,
    failed: Vec<String>,
    changed: bool,
}

/// What deleting a path did. `Failed` keeps the record: dropping it would
/// leave a file on the desktop that nothing points at any more.
#[derive(Debug, PartialEq, Eq)]
enum DeleteOutcome {
    Deleted,
    Missing,
    Failed(String),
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
        ShortcutAction::Remove(id) => remove(&id, client).map_err(Failure::Failed),
        ShortcutAction::Prune => prune(config, client),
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
    let base = base::Base::discover(config).map_err(Failure::Unreachable)?;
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
    let base = base::Base::discover(config).map_err(Failure::Unreachable)?;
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

fn create_in(
    dir: &Path,
    index_path: &Path,
    target: &Target,
    exe: &Path,
    icon: Option<&Path>,
) -> Result<PathBuf, String> {
    fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
    let mut index = Index::load(index_path)?;
    let file = pick_file(dir, &index, target);
    let path = dir.join(&file);
    write_shortcut(&path, target, exe, icon)?;
    if let Some(previous) = index.shortcuts.insert(
        target.id.clone(),
        Record {
            file: file.clone(),
            name: target.name.clone(),
        },
    ) {
        if previous.file != file {
            if let DeleteOutcome::Failed(error) = remove_path(&dir.join(&previous.file)) {
                // The new record already points at the new file; the old one
                // is a leftover this client can no longer find. Say so rather
                // than fail an add that otherwise worked.
                eprintln!("svc ui shortcut: cannot remove the old shortcut: {error}");
            }
        }
    }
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
    if index.shortcuts.is_empty() {
        println!("no shortcuts");
        return Ok(());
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

/// Reconcile the per-user index with the daemon's service list.
///
/// Only records this client wrote are touched; a file the index does not know
/// is never deleted. The daemon cannot do this for the same reason it cannot
/// write the shortcut: it runs as root/System, the desktop is one user's.
fn prune(config: &crate::platform::config::Config, client: &ClientPaths) -> Result<(), Failure> {
    let base = base::Base::discover(config).map_err(Failure::Unreachable)?;
    let services = fetch_services(&base, client)?;
    let dir = client.desktop_dir().map_err(Failure::Failed)?;
    let index_path = index_path(client);
    let mut index = Index::load(&index_path).map_err(Failure::Failed)?;
    refuse_empty(&services, &index)?;
    let plan = plan_prune(dir, &index, &services.services, probe);
    let applied = apply_plan(&mut index, dir, &plan, remove_path);
    if applied.changed {
        index.save(&index_path).map_err(Failure::Failed)?;
    }
    for note in &applied.notes {
        println!("{note}");
    }
    if !applied.failed.is_empty() {
        return Err(Failure::Failed(format!(
            "{} shortcut(s) could not be removed: {}",
            applied.failed.len(),
            applied.failed.join("; ")
        )));
    }
    if applied.changed {
        println!(
            "pruned {} shortcut(s), forgot {} stale record(s)",
            applied.removed, applied.forgotten
        );
    } else {
        println!("no stale shortcuts");
    }
    Ok(())
}

/// An empty list while records exist is the one shape where "every plugin was
/// removed" and "the daemon has not scanned yet" look identical. Refusing is
/// cheap; wiping every shortcut is not, even though `add --all` would rebuild
/// them.
fn refuse_empty(services: &Services, index: &Index) -> Result<(), Failure> {
    if services.services.is_empty() && !index.shortcuts.is_empty() {
        return Err(Failure::Failed(format!(
            "the daemon reports no services while {} shortcut(s) are recorded; refusing to prune \
             (check that svcd is up and has scanned its plugin roots)",
            index.shortcuts.len()
        )));
    }
    Ok(())
}

/// A record is stale when its service is gone, the service lost its UI, or the
/// file the record names is no longer there.
///
/// Pure: the filesystem probe is a parameter, so every branch is testable
/// without a desktop.
fn plan_prune(
    dir: &Path,
    index: &Index,
    services: &[ServiceSummary],
    probe: impl Fn(&Path, &str) -> Probe,
) -> PrunePlan {
    let mut plan = PrunePlan::default();
    for (id, record) in &index.shortcuts {
        let stale = services
            .iter()
            .find(|service| service.id == *id)
            .map(|service| !service.has_ui)
            .unwrap_or(true);
        if !stale {
            continue;
        }
        let path = dir.join(&record.file);
        let action = match probe(&path, id) {
            Probe::Missing => PruneAction::Forget {
                id: id.clone(),
                file: record.file.clone(),
                reason: ForgetReason::Missing,
            },
            Probe::SomeoneElses => PruneAction::Forget {
                id: id.clone(),
                file: record.file.clone(),
                reason: ForgetReason::NotOurs,
            },
            Probe::Ours | Probe::Unmarked => PruneAction::Delete {
                id: id.clone(),
                file: record.file.clone(),
            },
        };
        plan.actions.push(action);
    }
    plan
}

/// Execute a plan against the index. `remove` is a parameter so a test can make
/// one removal fail and prove the record survives it.
fn apply_plan(
    index: &mut Index,
    dir: &Path,
    plan: &PrunePlan,
    mut remove: impl FnMut(&Path) -> DeleteOutcome,
) -> Applied {
    let mut applied = Applied::default();
    for action in &plan.actions {
        match action {
            PruneAction::Delete { id, file } => {
                let path = dir.join(file);
                match remove(&path) {
                    DeleteOutcome::Deleted | DeleteOutcome::Missing => {
                        index.shortcuts.remove(id);
                        applied.removed += 1;
                        applied.changed = true;
                        applied
                            .notes
                            .push(format!("pruned {id}\t{}", path.display()));
                    }
                    DeleteOutcome::Failed(error) => {
                        applied.failed.push(format!("{id}: {error}"));
                    }
                }
            }
            PruneAction::Forget { id, file, reason } => {
                index.shortcuts.remove(id);
                applied.forgotten += 1;
                applied.changed = true;
                let why = match reason {
                    ForgetReason::Missing => "already gone",
                    ForgetReason::NotOurs => "file is not ours, left in place",
                };
                applied.notes.push(format!(
                    "forgot {id}\t{}\t({why})",
                    dir.join(file).display()
                ));
            }
        }
    }
    applied
}

/// The real probe: existence plus the in-file ownership marker.
fn probe(path: &Path, id: &str) -> Probe {
    if !path.exists() {
        return Probe::Missing;
    }
    match marker(path, id) {
        Some(true) => Probe::Ours,
        Some(false) => Probe::SomeoneElses,
        None => Probe::Unmarked,
    }
}

/// Read the ownership marker the writer put inside the file.
///
/// `Some(true)`/`Some(false)` only when a marker was found and read; `None`
/// when the format carries none (Windows `.lnk`) or it cannot be read. A marker
/// that disagrees means the file is not ours any more: the record goes, the
/// file stays.
fn marker(path: &Path, id: &str) -> Option<bool> {
    match path.extension().and_then(|value| value.to_str()) {
        Some("desktop") => {
            let text = fs::read_to_string(path).ok()?;
            let value = text
                .lines()
                .find_map(|line| line.strip_prefix("X-Svcd-Plugin-Id="))?;
            Some(value.trim().trim_matches('"') == id)
        }
        Some("app") => {
            let text = fs::read_to_string(path.join("Contents").join("Info.plist")).ok()?;
            const KEY: &str = "<key>CFBundleIdentifier</key><string>";
            let line = text.lines().find(|line| line.contains(KEY))?;
            let start = line.find(KEY)? + KEY.len();
            let rest = &line[start..];
            let end = rest.find("</string>")?;
            Some(rest[..end] == format!("com.webxxxxx.svcd.plugin.{id}"))
        }
        _ => None,
    }
}

/// The file a new shortcut gets: the sanitized display name, plus `(2)`, `(3)`
/// on collisions. An old record is migrated to that name, so existing
/// shortcuts lose the ` - <id>` suffix.
fn pick_file(dir: &Path, index: &Index, target: &Target) -> String {
    let suffix = extension();
    let base = sanitized_stem(&target.name, &target.id);
    let desired = format!("{base}{suffix}");
    if let Some(record) = index.shortcuts.get(&target.id) {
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

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn parse_desktop_name(name: &str) -> String {
    name.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "")
}

/// Desktop Entry `Exec` quoting: double quotes, escaping the four characters
/// the spec reserves, and `%` because it starts a field code.
#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn quote_exec(argument: &str) -> String {
    let mut out = String::from("\"");
    for character in argument.chars() {
        match character {
            '\\' | '"' | '`' | '$' => {
                out.push('\\');
                out.push(character);
            }
            '%' => out.push_str("%%"),
            '\n' | '\r' => out.push(' '),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[cfg(windows)]
fn extension() -> &'static str {
    ".lnk"
}

#[cfg(all(unix, not(target_os = "macos")))]
fn extension() -> &'static str {
    ".desktop"
}

#[cfg(target_os = "macos")]
fn extension() -> &'static str {
    ".app"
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

#[cfg(windows)]
fn write_shortcut(
    path: &Path,
    target: &Target,
    exe: &Path,
    icon: Option<&Path>,
) -> Result<(), String> {
    let mut link = mslnk::ShellLink::new(exe)
        .map_err(|error| format!("cannot build a Windows shortcut: {error}"))?;
    link.set_arguments(Some(format!("ui --plugin {}", target.id)));
    link.set_working_dir(
        exe.parent()
            .map(|parent| parent.to_string_lossy().into_owned()),
    );
    link.set_name(Some(target.name.clone()));
    let icon = icon.unwrap_or(exe);
    link.set_icon_location(Some(icon.to_string_lossy().into_owned()));
    // A shortcut launch owns its console. Start it minimized so Explorer does
    // not paint a black box before `main` can call FreeConsole.
    link.header_mut()
        .set_show_command(mslnk::ShowCommand::ShowMinNoActive);
    link.create_lnk(path)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    notify_shell(path);
    notify_shell(icon);
    Ok(())
}

#[cfg(windows)]
fn notify_shell(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_UPDATEITEM, SHCNF_PATHW};

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // Explorer caches shortcut icons by path; without this it can keep the old
    // mark after the .lnk or its .ico was rewritten.
    // SAFETY: the buffer is NUL-terminated and outlives the synchronous call;
    // SHChangeNotify only reads the path.
    unsafe {
        SHChangeNotify(
            SHCNE_UPDATEITEM as i32,
            SHCNF_PATHW,
            wide.as_ptr() as *const std::ffi::c_void,
            std::ptr::null(),
        );
    }
}

#[cfg(windows)]
fn notify_deleted(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SHChangeNotify, SHCNE_DELETE, SHCNF_PATHW};

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // A deleted item is not an update: the Shell documents SHCNE_DELETE for
    // exactly this, and SHCNE_UPDATEITEM only for an item that still exists.
    // SAFETY: the buffer is NUL-terminated and outlives the synchronous call;
    // SHChangeNotify only reads the path.
    unsafe {
        SHChangeNotify(
            SHCNE_DELETE as i32,
            SHCNF_PATHW,
            wide.as_ptr() as *const std::ffi::c_void,
            std::ptr::null(),
        );
    }
}

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn desktop_entry(target: &Target, exe: &Path, icon: Option<&Path>) -> String {
    let icon = icon
        .map(|path| format!("Icon={}\\n", parse_desktop_name(&path.to_string_lossy())))
        .unwrap_or_default();
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name={name}\n\
         Comment=Open {name} in svcd\n\
         Exec={exe} ui --plugin {id}\n\
         {icon}Terminal=false\n\
         Categories=Utility;\n\
         StartupNotify=false\n\
         X-Svcd-Plugin-Id={id}\n",
        name = parse_desktop_name(&target.name),
        exe = quote_exec(&exe.to_string_lossy()),
        id = quote_exec(&target.id),
    )
}

#[cfg(all(unix, not(target_os = "macos")))]
fn write_shortcut(
    path: &Path,
    target: &Target,
    exe: &Path,
    icon: Option<&Path>,
) -> Result<(), String> {
    let content = desktop_entry(target, exe, icon);
    fs::write(path, content)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
    set_executable(path)
}

#[cfg(any(target_os = "macos", test))]
fn macos_plist(target: &Target, icon: Option<&str>) -> String {
    let icon = icon
        .map(|name| {
            format!(
                "  <key>CFBundleIconFile</key><string>{}</string>\\n",
                xml_escape(name)
            )
        })
        .unwrap_or_default();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleExecutable</key><string>launch</string>
  <key>CFBundleIdentifier</key><string>com.webxxxxx.svcd.plugin.{}</string>
  <key>CFBundleName</key><string>{}</string>
  <key>CFBundleDisplayName</key><string>{}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>15.0</string>
{}</dict>
</plist>
"#,
        xml_escape(&target.id),
        xml_escape(&target.name),
        xml_escape(&target.name),
        icon
    )
}

#[cfg(any(target_os = "macos", test))]
fn macos_launcher(target: &Target, exe: &Path) -> String {
    format!(
        "#!/bin/sh\nexec {} ui --plugin {} \"$@\"\n",
        shell_quote(&exe.to_string_lossy()),
        shell_quote(&target.id)
    )
}

#[cfg(target_os = "macos")]
fn write_shortcut(
    path: &Path,
    target: &Target,
    exe: &Path,
    icon: Option<&Path>,
) -> Result<(), String> {
    let contents = path.join("Contents");
    let macos = contents.join("MacOS");
    fs::create_dir_all(&macos)
        .map_err(|error| format!("cannot create {}: {error}", macos.display()))?;
    let icon_name = if let Some(icon) = icon {
        let resources = contents.join("Resources");
        fs::create_dir_all(&resources)
            .map_err(|error| format!("cannot create {}: {error}", resources.display()))?;
        fs::copy(icon, resources.join("plugin.icns"))
            .map_err(|error| format!("cannot copy {}: {error}", icon.display()))?;
        Some("plugin.icns")
    } else {
        None
    };
    fs::write(contents.join("Info.plist"), macos_plist(target, icon_name))
        .map_err(|error| format!("cannot write Info.plist: {error}"))?;
    let launcher = macos.join("launch");
    fs::write(&launcher, macos_launcher(target, exe))
        .map_err(|error| format!("cannot write launcher: {error}"))?;
    set_executable(&launcher)
}

#[cfg(not(any(windows, unix)))]
fn write_shortcut(
    _path: &Path,
    _target: &Target,
    _exe: &Path,
    _icon: Option<&Path>,
) -> Result<(), String> {
    Err("desktop shortcuts are not implemented on this target".into())
}

#[cfg(not(any(windows, unix)))]
fn extension() -> &'static str {
    ""
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = fs::metadata(path)
        .map_err(|error| format!("cannot stat {}: {error}", path.display()))?
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
        .map_err(|error| format!("cannot chmod {}: {error}", path.display()))
}

fn remove_path(path: &Path) -> DeleteOutcome {
    remove_path_with(path, notify_deleted)
}

/// The deletion and the shell notification are separate so a test can assert
/// exactly when the notification fires without touching a real shell.
fn remove_path_with(path: &Path, mut notify: impl FnMut(&Path)) -> DeleteOutcome {
    let result = if path.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match result {
        Ok(()) => {
            // Windows repaints the desktop from the shell's change queue;
            // Linux and macOS watch the directory themselves, so the stub
            // there is empty. See docs/research/2026-12-01-desktop-shortcut-cleanup.md.
            notify(path);
            DeleteOutcome::Deleted
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => DeleteOutcome::Missing,
        Err(error) => DeleteOutcome::Failed(format!("cannot remove {}: {error}", path.display())),
    }
}

#[cfg(not(windows))]
fn notify_deleted(_path: &Path) {}

#[cfg(any(target_os = "macos", test))]
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(any(target_os = "macos", test))]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(name: &str, id: &str) -> Target {
        Target {
            id: id.into(),
            name: name.into(),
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
        let picked = pick_file(Path::new("."), &index, &target("New Name", "demo"));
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
        let picked = pick_file(Path::new("."), &index, &target("Demo", "demo"));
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
        let picked = pick_file(Path::new("."), &index, &target("Demo", "demo"));
        assert_eq!(picked, format!("Demo{}", extension()));
    }

    #[test]
    fn a_record_with_an_unsafe_file_is_rejected() {
        let text = r#"{"shortcuts":{"demo":{"file":"../evil","name":"Demo"}}}"#;
        let parsed: Index = serde_json::from_str(text).expect("json");
        assert!(!valid_file(&parsed.shortcuts["demo"].file));
    }

    #[test]
    fn desktop_exec_quoting_handles_the_reserved_characters() {
        assert_eq!(
            quote_exec("/opt/My App/$x`y`.exe"),
            "\"/opt/My App/\\$x\\`y\\`.exe\""
        );
        assert_eq!(quote_exec("a%f"), "\"a%%f\"");
        assert_eq!(parse_desktop_name("A\\B\nC"), "A\\\\B\\nC");
    }

    #[test]
    fn the_linux_entry_carries_the_launch_command_and_identity() {
        let entry = desktop_entry(
            &target("演示", "demo"),
            Path::new("/opt/svcd/svc"),
            Some(Path::new("/opt/svcd/icons/demo.svg")),
        );
        assert!(entry.contains("Exec=\"/opt/svcd/svc\" ui --plugin \"demo\""));
        assert!(entry.contains("Name=演示"));
        assert!(entry.contains("X-Svcd-Plugin-Id=\"demo\""));
        assert!(entry.contains("Icon=/opt/svcd/icons/demo.svg"));
        assert!(entry.contains("Terminal=false"));
    }

    #[test]
    fn the_macos_bundle_has_a_launcher_and_a_stable_identifier() {
        let plist = macos_plist(&target("演示 A&B", "demo"), Some("plugin.icns"));
        assert!(plist.contains("<string>com.webxxxxx.svcd.plugin.demo</string>"));
        assert!(plist.contains("演示 A&amp;B"));
        assert!(plist.contains("<key>CFBundleIconFile</key><string>plugin.icns</string>"));
        let launcher = macos_launcher(&target("演示", "demo"), Path::new("/Applications/svcd/svc"));
        assert!(launcher.starts_with("#!/bin/sh\n"));
        assert!(launcher.contains("'/Applications/svcd/svc' ui --plugin 'demo'"));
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
    fn xml_escaping_is_minimal_and_correct() {
        assert_eq!(
            xml_escape("A&B <C> \"D\" 'E'"),
            "A&amp;B &lt;C&gt; &quot;D&quot; &apos;E&apos;"
        );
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
        let text = serde_json::to_string(&index).expect("encode");
        let back: Index = serde_json::from_str(&text).expect("decode");
        assert_eq!(back.shortcuts["demo"].name, "演示");
    }

    fn summary(id: &str, has_ui: bool) -> ServiceSummary {
        ServiceSummary {
            id: id.into(),
            display_name: None,
            has_ui,
        }
    }

    fn recorded(file: &str) -> Record {
        Record {
            file: file.into(),
            name: "Demo".into(),
        }
    }

    fn plan_for(index: &Index, services: &[ServiceSummary], probe: Probe) -> PrunePlan {
        plan_prune(Path::new("."), index, services, move |_, _| probe)
    }

    #[test]
    fn a_stale_record_takes_its_file_with_it() {
        let mut index = Index::default();
        index.shortcuts.insert("gone".into(), recorded("Gone.lnk"));
        let plan = plan_for(&index, &[], Probe::Unmarked);
        let mut removed = Vec::new();
        let applied = apply_plan(&mut index, Path::new("."), &plan, |path| {
            removed.push(path.to_path_buf());
            DeleteOutcome::Deleted
        });
        assert_eq!(applied.removed, 1);
        assert_eq!(applied.forgotten, 0);
        assert!(applied.failed.is_empty());
        assert!(index.shortcuts.is_empty());
        assert_eq!(removed.len(), 1);
        assert!(removed[0].ends_with("Gone.lnk"));
    }

    #[test]
    fn a_service_without_ui_is_stale_and_a_live_one_is_not() {
        let mut index = Index::default();
        index.shortcuts.insert("ui".into(), recorded("Ui.lnk"));
        index
            .shortcuts
            .insert("plain".into(), recorded("Plain.lnk"));
        let services = vec![summary("ui", true), summary("plain", false)];
        let plan = plan_for(&index, &services, Probe::Unmarked);
        assert_eq!(
            plan.actions,
            vec![PruneAction::Delete {
                id: "plain".into(),
                file: "Plain.lnk".into(),
            }]
        );
    }

    #[test]
    fn a_record_whose_file_is_gone_is_only_forgotten() {
        let mut index = Index::default();
        index.shortcuts.insert("gone".into(), recorded("Gone.lnk"));
        let plan = plan_for(&index, &[], Probe::Missing);
        assert_eq!(
            plan.actions,
            vec![PruneAction::Forget {
                id: "gone".into(),
                file: "Gone.lnk".into(),
                reason: ForgetReason::Missing,
            }]
        );
        let mut touched = Vec::new();
        let applied = apply_plan(&mut index, Path::new("."), &plan, |path| {
            touched.push(path.to_path_buf());
            DeleteOutcome::Deleted
        });
        assert_eq!(applied.forgotten, 1);
        assert!(touched.is_empty(), "a missing file must not be deleted");
        assert!(index.shortcuts.is_empty());
    }

    #[test]
    fn a_file_that_is_not_ours_is_left_in_place() {
        let mut index = Index::default();
        index.shortcuts.insert("demo".into(), recorded("Demo.lnk"));
        let plan = plan_for(&index, &[], Probe::SomeoneElses);
        let mut touched = Vec::new();
        let applied = apply_plan(&mut index, Path::new("."), &plan, |path| {
            touched.push(path.to_path_buf());
            DeleteOutcome::Deleted
        });
        assert_eq!(applied.forgotten, 1);
        assert!(touched.is_empty(), "someone else's file must survive");
        assert!(index.shortcuts.is_empty());
    }

    #[test]
    fn a_failed_removal_keeps_the_record() {
        let mut index = Index::default();
        index.shortcuts.insert("gone".into(), recorded("Gone.lnk"));
        let plan = plan_for(&index, &[], Probe::Unmarked);
        let applied = apply_plan(&mut index, Path::new("."), &plan, |_| {
            DeleteOutcome::Failed("busy".into())
        });
        assert_eq!(applied.removed, 0);
        assert_eq!(applied.failed.len(), 1);
        assert!(!applied.changed, "a failed removal must not save the index");
        assert!(index.shortcuts.contains_key("gone"));
    }

    #[test]
    fn an_empty_service_list_is_refused_when_records_exist() {
        let mut index = Index::default();
        let empty = Services { services: vec![] };
        assert!(refuse_empty(&empty, &index).is_ok(), "no records, no risk");
        index.shortcuts.insert("demo".into(), recorded("Demo.lnk"));
        assert!(refuse_empty(&empty, &index).is_err());
        let services = Services {
            services: vec![summary("demo", true)],
        };
        assert!(refuse_empty(&services, &index).is_ok());
    }

    #[test]
    fn a_file_the_index_never_recorded_is_never_touched() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-stray");
        let stray = scratch.path().join("Someone Elses.lnk");
        fs::write(&stray, "x").expect("write");
        let index = Index::default();
        let plan = plan_prune(scratch.path(), &index, &[], probe);
        assert!(plan.actions.is_empty());
        assert!(stray.exists(), "a file outside the index is not ours");
    }

    #[test]
    fn removal_reports_whether_a_file_was_deleted() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-remove");
        let path = scratch.path().join("Demo.txt");
        fs::write(&path, "x").expect("write");
        let mut notified = Vec::new();
        assert_eq!(
            remove_path_with(&path, |deleted| notified.push(deleted.to_path_buf())),
            DeleteOutcome::Deleted
        );
        assert_eq!(notified, vec![path.clone()]);
        assert_eq!(
            remove_path_with(&path, |deleted| notified.push(deleted.to_path_buf())),
            DeleteOutcome::Missing
        );
        assert_eq!(
            notified.len(),
            1,
            "a missing file must not notify the shell"
        );
    }

    #[test]
    fn the_desktop_marker_names_the_plugin() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-marker");
        let path = scratch.path().join("Demo.desktop");
        fs::write(&path, "[Desktop Entry]\nX-Svcd-Plugin-Id=demo\n").expect("write");
        assert_eq!(marker(&path, "demo"), Some(true));
        assert_eq!(marker(&path, "other"), Some(false));
        fs::write(&path, "[Desktop Entry]\nName=Demo\n").expect("write");
        assert_eq!(marker(&path, "demo"), None);
        assert_eq!(probe(&path, "demo"), Probe::Unmarked);
    }

    #[test]
    fn the_macos_bundle_marker_names_the_plugin() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-bundle");
        let bundle = scratch.path().join("Demo.app");
        let contents = bundle.join("Contents");
        fs::create_dir_all(&contents).expect("dirs");
        fs::write(
            contents.join("Info.plist"),
            macos_plist(&target("Demo", "demo"), None),
        )
        .expect("write");
        assert_eq!(marker(&bundle, "demo"), Some(true));
        assert_eq!(marker(&bundle, "other"), Some(false));
        assert_eq!(probe(&bundle, "demo"), Probe::Ours);
    }
}
