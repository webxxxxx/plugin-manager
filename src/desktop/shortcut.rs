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
    let services: Services = http::get_json(&base, "/api/v1/services", client.password.as_deref())
        .map_err(Failure::Failed)?;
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
    let services: Services = http::get_json(&base, "/api/v1/services", client.password.as_deref())
        .map_err(Failure::Failed)?;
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
            remove_path(&dir.join(previous.file));
        }
    }
    index.save(index_path)?;
    Ok(path)
}

fn remove(id: &str, client: &ClientPaths) -> Result<(), String> {
    let dir = client.desktop_dir()?;
    let index_path = index_path(client);
    remove_in(dir, &index_path, id)?;
    println!("removed {}", id);
    Ok(())
}

fn remove_in(dir: &Path, index_path: &Path, id: &str) -> Result<(), String> {
    let mut index = Index::load(index_path)?;
    let Some(record) = index.shortcuts.remove(id) else {
        return Err(format!(
            "no shortcut recorded for {id}; nothing was removed"
        ));
    };
    remove_path(&dir.join(record.file));
    index.save(index_path)?;
    Ok(())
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

fn remove_path(path: &Path) {
    if path.is_dir() {
        let _ = fs::remove_dir_all(path);
    } else {
        let _ = fs::remove_file(path);
    }
}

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
        remove_in(dir, &index, "demo").expect("remove");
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
}
