//! Host shortcut formats: Windows `.lnk`, Linux `.desktop`, macOS `.app`.
//!
//! Every writer here is a leaf: it turns a [`Target`] plus an executable path
//! into a file (or bundle) and tells the shell about it. The index, the naming
//! and the daemon reconciliation live in the parent module.

use std::fs;
use std::path::Path;

use super::Target;

/// What deleting a path did. `Failed` keeps the record: dropping it would
/// leave a file on the desktop that nothing points at any more.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DeleteOutcome {
    Deleted,
    Missing,
    Failed(String),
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

#[cfg(any(all(unix, not(target_os = "macos")), test))]
fn desktop_entry(target: &Target, exe: &Path, icon: Option<&Path>) -> String {
    let icon = icon
        .map(|path| format!("Icon={}\n", parse_desktop_name(&path.to_string_lossy())))
        .unwrap_or_default();
    // The client's own entry runs `svc ui`; a plugin entry names its plugin.
    // The `X-` key makes "ours" checkable when a record and the file disagree.
    let (exec, marker) = if target.app {
        ("ui".to_string(), "X-Svcd-App=1".to_string())
    } else {
        (
            format!("ui --plugin {}", quote_exec(&target.id)),
            format!("X-Svcd-Plugin-Id={}", quote_exec(&target.id)),
        )
    };
    // The dock matches a window to this entry by class; the window side sets
    // WM_CLASS to the same value (see `taskbar::apply_linux`). Without it every
    // plugin window is folded into the one `svcd` group.
    #[cfg(all(unix, not(target_os = "macos")))]
    let startup = format!(
        "StartupWMClass={}\n",
        if target.app {
            crate::desktop::taskbar::LINUX_APP_CLASS.to_string()
        } else {
            crate::desktop::taskbar::linux_class(&target.id)
        }
    );
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let startup = String::new();
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Version=1.0\n\
         Name={name}\n\
         Comment=Open {name} in svcd\n\
         Exec={exe} {exec}\n\
         {icon}Terminal=false\n\
         {startup}Categories=Utility;\n\
         StartupNotify=false\n\
         {marker}\n",
        name = parse_desktop_name(&target.name),
        exe = quote_exec(&exe.to_string_lossy()),
        exec = exec,
        startup = startup,
        marker = marker,
    )
}

#[cfg(any(target_os = "macos", test))]
pub(super) fn macos_plist(target: &Target, icon: Option<&str>) -> String {
    let bundle_id = if target.app {
        "com.webxxxxx.svcd".to_string()
    } else {
        format!("com.webxxxxx.svcd.plugin.{}", xml_escape(&target.id))
    };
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
  <key>CFBundleIdentifier</key><string>{}</string>
  <key>CFBundleName</key><string>{}</string>
  <key>CFBundleDisplayName</key><string>{}</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>CFBundleVersion</key><string>1</string>
  <key>LSMinimumSystemVersion</key><string>15.0</string>
{}</dict>
</plist>
"#,
        bundle_id,
        xml_escape(&target.name),
        xml_escape(&target.name),
        icon
    )
}

#[cfg(any(target_os = "macos", test))]
fn macos_launcher(target: &Target, exe: &Path) -> String {
    if target.app {
        return format!(
            "#!/bin/sh\nexec {} ui \"$@\"\n",
            shell_quote(&exe.to_string_lossy())
        );
    }
    format!(
        "#!/bin/sh\nexec {} ui --plugin {} \"$@\"\n",
        shell_quote(&exe.to_string_lossy()),
        shell_quote(&target.id)
    )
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

#[cfg(windows)]
pub(super) fn extension() -> &'static str {
    ".lnk"
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(super) fn extension() -> &'static str {
    ".desktop"
}

#[cfg(target_os = "macos")]
pub(super) fn extension() -> &'static str {
    ".app"
}

#[cfg(not(any(windows, unix)))]
pub(super) fn extension() -> &'static str {
    ""
}

#[cfg(windows)]
pub(super) fn write_shortcut(
    path: &Path,
    target: &Target,
    exe: &Path,
    icon: Option<&Path>,
) -> Result<(), String> {
    let mut link = mslnk::ShellLink::new(exe)
        .map_err(|error| format!("cannot build a Windows shortcut: {error}"))?;
    let arguments = if target.app {
        "ui".to_string()
    } else {
        format!("ui --plugin {}", target.id)
    };
    link.set_arguments(Some(arguments));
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

#[cfg(all(unix, not(target_os = "macos")))]
pub(super) fn write_shortcut(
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

#[cfg(target_os = "macos")]
pub(super) fn write_shortcut(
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
pub(super) fn write_shortcut(
    _path: &Path,
    _target: &Target,
    _exe: &Path,
    _icon: Option<&Path>,
) -> Result<(), String> {
    Err("desktop shortcuts are not implemented on this target".into())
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

#[cfg(not(windows))]
fn notify_deleted(_path: &Path) {}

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

pub(super) fn remove_path(path: &Path) -> DeleteOutcome {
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

    fn app_target() -> Target {
        Target {
            id: "svc ui".into(),
            name: "svcd 服务".into(),
            app: true,
        }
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
        assert!(
            entry
                .lines()
                .any(|line| line == "Icon=/opt/svcd/icons/demo.svg"),
            "an Icon value must be the bare path, not a path plus an escape: {entry}"
        );
        assert!(entry.contains("Terminal=false"));
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn the_linux_entry_declares_the_window_class() {
        let plugin = desktop_entry(&target("演示", "demo"), Path::new("/opt/svcd/svc"), None);
        assert!(plugin
            .lines()
            .any(|line| line == "StartupWMClass=svcd-plugin-demo"));
        let app = desktop_entry(&app_target(), Path::new("/opt/svcd/svc"), None);
        assert!(app.lines().any(|line| line == "StartupWMClass=svcd"));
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

    #[test]
    fn xml_escaping_is_minimal_and_correct() {
        assert_eq!(
            xml_escape("A&B <C> \"D\" 'E'"),
            "A&amp;B &lt;C&gt; &quot;D&quot; &apos;E&apos;"
        );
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
    fn the_client_entry_runs_ui_without_a_plugin() {
        let entry = desktop_entry(&app_target(), Path::new("/opt/svcd/svc"), None);
        assert!(entry.contains("Exec=\"/opt/svcd/svc\" ui\n"));
        assert!(!entry.contains("--plugin"));
        assert!(entry.contains("X-Svcd-App=1"));
    }

    #[test]
    fn the_client_bundle_uses_the_brand_identifier() {
        let plist = macos_plist(&app_target(), None);
        assert!(plist.contains("<string>com.webxxxxx.svcd</string>"));
        assert!(!plist.contains(".plugin."));
        let launcher = macos_launcher(&app_target(), Path::new("/Applications/svcd/svc"));
        assert!(launcher.contains("'/Applications/svcd/svc' ui \"$@\""));
        assert!(!launcher.contains("--plugin"));
    }
}
