//! 发布包里的 core 包在**宿主安装/升级时**释放到 `data/cores`（ADR-0050）。
//!
//! 发布包把 `.spk` 放在可执行文件同级的 `core/` 目录里；`svcd --install` 与
//! `svcd upgrade` 在拷完二进制、启动服务之前调用这里，把一个包解开成
//! `<data>/cores/<id>/<version>/`。daemon 启动不再落盘：安装件只在安装时写一次，
//! 启动只做扫描。
//!
//! 这里的信任边界是发布包本身（和二进制同一条投递链）：CI 在打包前下载并验签
//! 清单里的资产，运行期不再查 `trust.d`。因此这一步只做结构校验（manifest、
//! 声明文件、路径、平台），一个坏包只跳过自己，不拖垮宿主安装。

use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage::check::plugin::compare_versions;
use crate::manage::check::verify::{
    check_platform, parse_manifest, validate_declared_files, validate_manifest,
};
use crate::manage::model::manifest::{FileEntry, Manifest};
use crate::manage::ops::install_plugin::land_config_template;
use crate::manage::ops::spk_read::{self, Entry};
use crate::platform::paths::Paths;

/// 发布包里放 core 包的目录名：和可执行文件同级（`<install>/core/*.spk`）。
pub(crate) const PAYLOAD_DIR: &str = "core";

/// What one release pass did. `installed` and `kept` name packages as
/// `id@version`; `skipped` carries the file and the reason.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Released {
    pub(crate) installed: Vec<String>,
    pub(crate) kept: Vec<String>,
    pub(crate) skipped: Vec<String>,
}

impl Released {
    /// One line per fact, unprefixed: the CLI installers indent them, the
    /// upgrade path prints them on stderr so `--json` output stays parseable.
    pub(crate) fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for id in &self.installed {
            lines.push(format!("core: released {}", id));
        }
        for id in &self.kept {
            lines.push(format!("core: kept {}", id));
        }
        for skipped in &self.skipped {
            lines.push(format!("core: skipped {}", skipped));
        }
        lines
    }
}

/// `<executable 所在目录>/core`.
pub(crate) fn payload_dir(executable: &Path) -> PathBuf {
    executable
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(PAYLOAD_DIR)
}

/// Release the packages shipped next to `executable`.
pub(crate) fn release_all(executable: &Path, paths: &Paths) -> Released {
    release_from(&payload_dir(executable), paths)
}

/// Release every `.spk` found in `payload` into `<data>/cores`.
///
/// A missing directory is the normal lean build and a normal reinstall from an
/// already-installed tree: no files, no report.
pub(crate) fn release_from(payload: &Path, paths: &Paths) -> Released {
    let mut report = Released::default();
    let mut files = match fs::read_dir(payload) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_spk(path))
            .collect::<Vec<_>>(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return report,
        Err(error) => {
            report
                .skipped
                .push(format!("{}: {error}", payload.display()));
            return report;
        }
    };
    files.sort();

    let mut newest: BTreeMap<String, Payload> = BTreeMap::new();
    for file in files {
        match read_payload(&file) {
            Ok(payload) => {
                let replace = newest.get(payload.manifest.id()).is_none_or(|current| {
                    compare_versions(&payload.manifest.version, &current.manifest.version)
                        == Ordering::Greater
                });
                if replace {
                    newest.insert(payload.manifest.id().to_string(), payload);
                }
            }
            Err(error) => report
                .skipped
                .push(format!("{}: {}", file_name(&file), error)),
        }
    }
    for (id, payload) in newest {
        match release_one(paths, &payload) {
            Ok(true) => report
                .installed
                .push(format!("{}@{}", id, payload.manifest.version)),
            Ok(false) => report
                .kept
                .push(format!("{}@{}", id, payload.manifest.version)),
            Err(error) => {
                report
                    .skipped
                    .push(format!("{}: {}", file_name(&payload.file), error.detail()))
            }
        }
    }
    report
}

fn is_spk(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("spk"))
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

struct Payload {
    file: PathBuf,
    manifest_bytes: Vec<u8>,
    manifest: Manifest,
    signature: Option<Vec<u8>>,
    files: Vec<(FileEntry, Vec<u8>)>,
}

fn read_payload(path: &Path) -> Result<Payload, String> {
    let entries = spk_read::read_spk(path)?;
    let manifest_bytes = entry(&entries, "manifest.json")
        .ok_or("manifest.json is missing")?
        .data
        .clone();
    let manifest = parse_manifest(&manifest_bytes).map_err(|error| error.detail().to_string())?;
    validate_manifest(&manifest).map_err(|error| error.detail().to_string())?;
    check_platform(&manifest).map_err(|error| error.detail().to_string())?;
    let declared =
        validate_declared_files(&manifest).map_err(|error| error.detail().to_string())?;

    let signature = entry(&entries, "signature.json").map(|entry| entry.data.clone());
    let mut payload_files = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for entry in &entries {
        if entry.dir || entry.name == "manifest.json" || entry.name == "signature.json" {
            continue;
        }
        if !spk_read::safe_entry(&entry.name) {
            return Err(format!("unsafe path in archive: {}", entry.name));
        }
        if !seen.insert(entry.name.clone()) {
            return Err(format!("duplicate archive entry: {}", entry.name));
        }
        let Some(declared) = declared.get(&entry.name) else {
            return Err(format!("{} is not in files[]", entry.name));
        };
        if declared.size != entry.data.len() as u64 {
            return Err(format!(
                "{} is {} bytes but files[] declares {}",
                entry.name,
                entry.data.len(),
                declared.size
            ));
        }
        payload_files.push((declared.clone(), entry.data.clone()));
    }
    let missing: Vec<&String> = declared
        .keys()
        .filter(|name| !seen.contains(*name))
        .collect();
    if let Some(name) = missing.first() {
        return Err(format!("{} is declared but missing from the archive", name));
    }
    Ok(Payload {
        file: path.to_path_buf(),
        manifest_bytes,
        manifest,
        signature,
        files: payload_files,
    })
}

fn entry<'a>(entries: &'a [Entry], name: &str) -> Option<&'a Entry> {
    entries
        .iter()
        .find(|entry| !entry.dir && entry.name == name)
}

/// `Ok(true)` installed, `Ok(false)` a same-or-newer version is already there.
fn release_one(paths: &Paths, payload: &Payload) -> Result<bool, ProblemError> {
    let id = payload.manifest.id();
    let version = payload.manifest.version.as_str();
    let plugin_dir = paths.cores_dir.join(id);
    if let Some(current) = current_version(&plugin_dir) {
        if compare_versions(&current, version) != Ordering::Less {
            return Ok(false);
        }
    }
    let was_installed = plugin_dir.join("current").is_file();
    let version_dir = plugin_dir.join(version);
    for (declared, data) in &payload.files {
        write_file(&version_dir.join(&declared.path), data, declared.mode)?;
    }
    write_file(
        &version_dir.join("manifest.json"),
        &payload.manifest_bytes,
        0o644,
    )?;
    if let Some(signature) = &payload.signature {
        write_file(&version_dir.join("signature.json"), signature, 0o644)?;
    }
    write(&plugin_dir.join("current"), version.as_bytes())?;
    if !was_installed {
        // A system component has no start/stop surface: a fresh install lands
        // enabled so the next daemon start runs it (ADR-0050).
        write(&plugin_dir.join("enabled"), &[])?;
    }
    land_config_template(&payload.manifest, &plugin_dir, &version_dir)?;
    Ok(true)
}

fn current_version(plugin_dir: &Path) -> Option<String> {
    fs::read_to_string(plugin_dir.join("current"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<(), ProblemError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            Problem::Internal.error(format!("create {}: {error}", parent.display()))
        })?;
    }
    fs::write(path, data)
        .map_err(|error| Problem::Internal.error(format!("write {}: {error}", path.display())))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o777)).map_err(|error| {
            Problem::Internal.error(format!("chmod {}: {error}", path.display()))
        })?;
    }
    #[cfg(not(unix))]
    let _ = mode;
    Ok(())
}

fn write(path: &Path, data: &[u8]) -> Result<(), ProblemError> {
    fs::write(path, data)
        .map_err(|error| Problem::Internal.error(format!("write {}: {error}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage as package;
    use crate::platform::test_support::TempDir;

    const PAYLOAD: &[u8] = b"#!/bin/sh\n";
    const CONFIG: &[u8] = b"model = \"x\"\n";

    fn manifest_json(id: &str, version: &str, files: &[(&str, &[u8])]) -> String {
        let entries: Vec<serde_json::Value> = files
            .iter()
            .map(|(path, data)| {
                serde_json::json!({
                    "path": path,
                    "size": data.len(),
                    "sha256": package::hex_sha256(data),
                    "mode": if path.starts_with("payload/") { 0o755 } else { 0o644 }
                })
            })
            .collect();
        let exec = files
            .iter()
            .find(|(path, _)| path.starts_with("payload/"))
            .map(|(path, _)| *path)
            .unwrap_or(files[0].0);
        serde_json::json!({
            "schema": 1,
            "id": id,
            "name": id,
            "version": version,
            "desc": "core demo",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": exec},
            "files": entries,
            "config": "config/config"
        })
        .to_string()
    }

    /// A well-formed system component package with a payload and a template.
    fn package(id: &str, version: &str) -> Vec<u8> {
        let manifest = manifest_json(
            id,
            version,
            &[("payload/bin/demo", PAYLOAD), ("config/config", CONFIG)],
        );
        crate::manage::test_support::unsigned_package_from(
            manifest.as_bytes(),
            &[
                ("payload/bin/demo", PAYLOAD.to_vec(), 0o755),
                ("config/config", CONFIG.to_vec(), 0o644),
            ],
        )
    }

    fn write_payload(root: &TempDir, packages: &[(&str, Vec<u8>)]) -> PathBuf {
        let dir = root.0.join("core");
        std::fs::create_dir_all(&dir).expect("payload dir");
        for (name, bytes) in packages {
            std::fs::write(dir.join(name), bytes).expect("write spk");
        }
        dir
    }

    fn paths(root: &TempDir) -> Paths {
        Paths::under(&root.0)
    }

    #[test]
    fn a_fresh_release_lands_the_tree_current_enabled_and_template() {
        let root = TempDir::new();
        let dir = write_payload(&root, &[("demo-1.0.0.spk", package("demo", "1.0.0"))]);
        let paths = paths(&root);

        let released = release_from(&dir, &paths);

        assert_eq!(released.installed, vec!["demo@1.0.0"], "{released:?}");
        assert!(released.kept.is_empty() && released.skipped.is_empty());
        let plugin = paths.cores_dir.join("demo");
        assert_eq!(
            std::fs::read_to_string(plugin.join("current")).expect("current"),
            "1.0.0"
        );
        assert!(plugin.join("enabled").is_file());
        assert!(plugin.join("1.0.0").join("manifest.json").is_file());
        assert!(plugin.join("1.0.0").join("payload/bin/demo").is_file());
        assert_eq!(
            std::fs::read(plugin.join("config")).expect("config"),
            CONFIG
        );
        assert!(plugin.join("config.template.sha256").is_file());
    }

    #[test]
    fn a_second_release_is_a_no_op() {
        let root = TempDir::new();
        let dir = write_payload(&root, &[("demo-1.0.0.spk", package("demo", "1.0.0"))]);
        let paths = paths(&root);
        release_from(&dir, &paths);

        let again = release_from(&dir, &paths);

        assert_eq!(again.kept, vec!["demo@1.0.0"]);
        assert!(again.installed.is_empty() && again.skipped.is_empty());
    }

    #[test]
    fn a_release_never_downgrades_an_installed_core() {
        let root = TempDir::new();
        let dir = write_payload(&root, &[("demo-1.0.0.spk", package("demo", "1.0.0"))]);
        let paths = paths(&root);
        let plugin = paths.cores_dir.join("demo");
        std::fs::create_dir_all(&plugin).expect("plugin dir");
        std::fs::write(plugin.join("current"), "2.0.0").expect("current");

        let released = release_from(&dir, &paths);

        assert_eq!(released.kept, vec!["demo@1.0.0"], "{released:?}");
        assert_eq!(
            std::fs::read_to_string(plugin.join("current")).expect("current"),
            "2.0.0"
        );
        assert!(!plugin.join("1.0.0").exists());
    }

    #[test]
    fn the_newest_package_of_an_id_wins() {
        let root = TempDir::new();
        let dir = write_payload(
            &root,
            &[
                ("demo-1.0.0.spk", package("demo", "1.0.0")),
                ("demo-1.2.0.spk", package("demo", "1.2.0")),
            ],
        );
        let paths = paths(&root);

        let released = release_from(&dir, &paths);

        assert_eq!(released.installed, vec!["demo@1.2.0"], "{released:?}");
        assert_eq!(
            std::fs::read_to_string(paths.cores_dir.join("demo").join("current")).expect("current"),
            "1.2.0"
        );
    }

    #[test]
    fn a_broken_package_is_skipped_and_the_rest_still_lands() {
        let root = TempDir::new();
        let mut truncated = package("broken", "1.0.0");
        truncated.truncate(600);
        let dir = write_payload(
            &root,
            &[
                ("broken-1.0.0.spk", truncated),
                ("demo-1.0.0.spk", package("demo", "1.0.0")),
            ],
        );
        let paths = paths(&root);

        let released = release_from(&dir, &paths);

        assert_eq!(released.installed, vec!["demo@1.0.0"], "{released:?}");
        assert_eq!(released.skipped.len(), 1);
        assert!(released.skipped[0].starts_with("broken-1.0.0.spk: "));
        assert!(!paths.cores_dir.join("broken").exists());
        assert!(paths.cores_dir.join("demo").is_dir());
    }

    #[test]
    fn an_unsafe_entry_is_refused_before_anything_is_written() {
        let root = TempDir::new();
        let manifest = manifest_json(
            "demo",
            "1.0.0",
            &[("payload/bin/demo", PAYLOAD), ("config/config", CONFIG)],
        );
        // The package writer refuses to build this archive, which is exactly
        // why the release step must not trust a hand-made one.
        let entries: &[(&str, &[u8])] = &[
            ("manifest.json", manifest.as_bytes()),
            ("payload/bin/demo", PAYLOAD),
            ("config/config", CONFIG),
            ("../escape", b"x"),
        ];
        let mut spk = Vec::new();
        for (name, data) in entries {
            spk.extend_from_slice(&crate::manage::test_support::header(
                name,
                data.len(),
                0o644,
            ));
            spk.extend_from_slice(data);
            spk.extend(std::iter::repeat_n(0u8, (512 - data.len() % 512) % 512));
        }
        spk.extend(std::iter::repeat_n(0u8, 1024));
        let dir = write_payload(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let released = release_from(&dir, &paths);

        assert!(released.installed.is_empty(), "{released:?}");
        assert_eq!(released.skipped.len(), 1);
        assert!(
            released.skipped[0].contains("unsafe path"),
            "{:?}",
            released.skipped
        );
        assert!(!paths.cores_dir.join("demo").exists());
        assert!(!root.0.join("escape").exists());
    }

    #[test]
    fn a_missing_payload_directory_is_not_an_error() {
        let root = TempDir::new();
        let released = release_from(&root.0.join("no-core"), &paths(&root));
        assert_eq!(released, Released::default());
    }

    #[test]
    fn a_file_the_archive_does_not_declare_is_refused() {
        let root = TempDir::new();
        let manifest = manifest_json(
            "demo",
            "1.0.0",
            &[("payload/bin/demo", PAYLOAD), ("config/config", CONFIG)],
        );
        let spk = crate::manage::test_support::unsigned_package_from(
            manifest.as_bytes(),
            &[
                ("payload/bin/demo", PAYLOAD.to_vec(), 0o755),
                ("config/config", CONFIG.to_vec(), 0o644),
                ("payload/bin/extra", b"hi".to_vec(), 0o644),
            ],
        );
        let dir = write_payload(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let released = release_from(&dir, &paths);

        assert!(released.installed.is_empty(), "{released:?}");
        assert!(
            released.skipped[0].contains("payload/bin/extra is not in files[]"),
            "{:?}",
            released.skipped
        );
    }

    #[test]
    fn a_declared_file_missing_from_the_archive_is_refused() {
        let root = TempDir::new();
        let manifest = manifest_json(
            "demo",
            "1.0.0",
            &[
                ("payload/bin/demo", PAYLOAD),
                ("config/config", CONFIG),
                ("payload/bin/absent", b"hi"),
            ],
        );
        let spk = crate::manage::test_support::unsigned_package_from(
            manifest.as_bytes(),
            &[
                ("payload/bin/demo", PAYLOAD.to_vec(), 0o755),
                ("config/config", CONFIG.to_vec(), 0o644),
            ],
        );
        let dir = write_payload(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let released = release_from(&dir, &paths);

        assert!(released.installed.is_empty(), "{released:?}");
        assert!(
            released.skipped[0].contains("payload/bin/absent is declared but missing"),
            "{:?}",
            released.skipped
        );
    }

    #[test]
    fn a_non_spk_file_in_the_payload_is_ignored() {
        let root = TempDir::new();
        let dir = write_payload(&root, &[("README.txt", b"not a package".to_vec())]);
        assert_eq!(release_from(&dir, &paths(&root)), Released::default());
    }

    #[test]
    fn the_payload_directory_is_next_to_the_executable() {
        #[cfg(unix)]
        {
            let exe = Path::new("/opt/svcd/svcd");
            assert_eq!(payload_dir(exe), Path::new("/opt/svcd/core"));
        }
        #[cfg(windows)]
        {
            let exe = Path::new("C:\\svcd\\svcd.exe");
            assert_eq!(payload_dir(exe), Path::new("C:\\svcd").join("core"));
        }
    }
}
