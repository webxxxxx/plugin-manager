//! 发布包里的 core 包在**宿主安装/升级时**释放到 `data/cores`（ADR-0050）。
//!
//! 发布包把 `.spk` 放在可执行文件同级的 `core/` 目录里；`svcd --install` 与
//! `svcd upgrade` 在拷完二进制、启动服务之前调用这里，把一个包解开成
//! `<data>/cores/<id>/<version>/`。daemon 启动不再落盘：安装件只在安装时写一次，
//! 启动只做扫描。
//!
//! 这里的信任边界是发布包本身（和二进制同一条投递链）：CI 在打包前下载并验签
//! 清单里的资产，运行期不再查 `trust.d`。因此这一步只做结构校验：manifest 与
//! 平台匹配、每个字节与 `files[].sha256`/`size` 对得上、路径不越界。一个坏包
//! 只跳过自己，不拖垮宿主安装。

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage as package;
use crate::manage::check::plugin::compare_versions;
use crate::manage::check::verify::{
    check_platform, parse_manifest, validate_declared_files, validate_manifest,
};
use crate::manage::model::manifest::{FileEntry, Manifest};
use crate::manage::ops::install_plugin::land_config_template;
use crate::manage::ops::spk_read::{self, Entry};
use crate::platform::paths::Paths;

/// 发布包里放 core 包的目录名：和可执行文件同级（`<install>/core/*.spk`）。
pub(crate) const SHIPPED_DIR: &str = "core";

/// What one release pass did. `installed` and `kept` name packages as
/// `id@version`; `skipped` and `warnings` carry the file and the reason.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Unpacked {
    pub(crate) installed: Vec<String>,
    pub(crate) kept: Vec<String>,
    pub(crate) skipped: Vec<String>,
    pub(crate) warnings: Vec<String>,
}

impl Unpacked {
    /// Facts an installer prints as normal output (`core: released …`).
    pub(crate) fn notes(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for id in &self.installed {
            lines.push(format!("core: released {}", id));
        }
        for id in &self.kept {
            lines.push(format!("core: kept {}", id));
        }
        lines
    }

    /// Facts a caller must surface as warnings (`core: skipped …`).
    pub(crate) fn problems(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for skipped in &self.skipped {
            lines.push(format!("core: skipped {}", skipped));
        }
        for warning in &self.warnings {
            lines.push(format!("core: warning {}", warning));
        }
        lines
    }
}

/// `<executable 所在目录>/core`.
pub(crate) fn shipped_dir(executable: &Path) -> PathBuf {
    executable
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(SHIPPED_DIR)
}

/// Release the packages shipped next to `executable`.
pub(crate) fn unpack_shipped(executable: &Path, paths: &Paths) -> Unpacked {
    unpack_from(&shipped_dir(executable), paths)
}

/// Release every `.spk` found in `shipped` into `<data>/cores`.
///
/// A missing directory is the normal lean build and a normal reinstall from an
/// already-installed tree: no files, no report.
pub(crate) fn unpack_from(shipped: &Path, paths: &Paths) -> Unpacked {
    let mut report = Unpacked::default();
    let mut files = match fs::read_dir(shipped) {
        Ok(entries) => entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| is_spk(path))
            .collect::<Vec<_>>(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return report,
        Err(error) => {
            report
                .skipped
                .push(format!("{}: {error}", shipped.display()));
            return report;
        }
    };
    files.sort();

    // One package per id: a release archive is built for one target, so a
    // second version of the same id is a packaging mistake. Keep the newest and
    // say which file it superseded instead of hiding the extra file.
    let mut chosen: BTreeMap<String, Payload> = BTreeMap::new();
    for file in files {
        match read_payload(&file) {
            Ok(payload) => {
                let id = payload.manifest.id().to_string();
                match chosen.remove(&id) {
                    None => {
                        chosen.insert(id, payload);
                    }
                    Some(current) => {
                        let newer =
                            compare_versions(&payload.manifest.version, &current.manifest.version)
                                == Ordering::Greater;
                        let (winner, loser) = if newer {
                            (payload, current)
                        } else {
                            (current, payload)
                        };
                        report.skipped.push(format!(
                            "{}@{}: superseded by {}@{}",
                            id, loser.manifest.version, id, winner.manifest.version
                        ));
                        chosen.insert(id, winner);
                    }
                }
            }
            Err(error) => report
                .skipped
                .push(format!("{}: {}", file_name(&file), error)),
        }
    }
    for (id, payload) in chosen {
        match land_one(paths, &payload) {
            Ok(Landed::Installed { warnings }) => {
                report
                    .installed
                    .push(format!("{}@{}", id, payload.manifest.version));
                report.warnings.extend(warnings);
            }
            Ok(Landed::Kept) => report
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
    let mut seen = BTreeSet::new();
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
        let actual = package::hex_sha256(&entry.data);
        if !declared.sha256.eq_ignore_ascii_case(&actual) {
            return Err(format!("{} does not match files[].sha256", entry.name));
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

enum Landed {
    Installed { warnings: Vec<String> },
    Kept,
}

/// Land one package. `Ok(Kept)` means a same-or-newer version is already there.
///
/// The tree is written into a staging directory and renamed into place, so a
/// failed write never leaves `<id>/<version>/` half-written, and `current` is
/// written only after the version directory is complete.
fn land_one(paths: &Paths, payload: &Payload) -> Result<Landed, ProblemError> {
    let id = payload.manifest.id();
    let version = payload.manifest.version.as_str();
    let plugin_dir = paths.cores_dir.join(id);
    if let Some(current) = crate::manage::model::layout::current_version_at(&plugin_dir) {
        if compare_versions(&current, version) != Ordering::Less {
            return Ok(Landed::Kept);
        }
    }
    let was_installed = plugin_dir.join("current").is_file();
    let version_dir = plugin_dir.join(version);
    let staging = plugin_dir.join(format!(".staging-{}-{}", version, std::process::id()));
    if let Err(error) = stage_tree(&staging, payload) {
        let _ = fs::remove_dir_all(&staging);
        return Err(error);
    }
    if version_dir.exists() {
        // A previous attempt may have left a partial tree behind; it holds no
        // `current` pointer, so replacing it is safe.
        if let Err(error) = fs::remove_dir_all(&version_dir) {
            let _ = fs::remove_dir_all(&staging);
            return Err(
                Problem::Internal.error(format!("remove {}: {error}", version_dir.display()))
            );
        }
    }
    if let Err(error) = fs::rename(&staging, &version_dir) {
        let _ = fs::remove_dir_all(&staging);
        return Err(Problem::Internal.error(format!(
            "rename {} -> {}: {error}",
            staging.display(),
            version_dir.display()
        )));
    }
    if !was_installed {
        // A system component has no start/stop surface: a fresh install lands
        // enabled so the next daemon start runs it (ADR-0050).
        write_file(&plugin_dir.join("enabled"), &[], 0o644)?;
    }
    write_file(&plugin_dir.join("current"), version.as_bytes(), 0o644)?;
    let mut warnings = Vec::new();
    if let Err(error) = land_config_template(&payload.manifest, &plugin_dir, &version_dir) {
        // The package is installed either way; a config template that cannot be
        // copied is a warning, not a reason to drop working code.
        warnings.push(format!(
            "{}@{}: config template: {}",
            id,
            version,
            error.detail()
        ));
    }
    Ok(Landed::Installed { warnings })
}

fn stage_tree(root: &Path, payload: &Payload) -> Result<(), ProblemError> {
    if root.exists() {
        fs::remove_dir_all(root).map_err(|error| {
            Problem::Internal.error(format!("remove {}: {error}", root.display()))
        })?;
    }
    for (declared, data) in &payload.files {
        write_file(&root.join(&declared.path), data, declared.mode)?;
    }
    write_file(&root.join("manifest.json"), &payload.manifest_bytes, 0o644)?;
    if let Some(signature) = &payload.signature {
        write_file(&root.join("signature.json"), signature, 0o644)?;
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::test_support::{core_manifest, core_package, header};
    use crate::platform::test_support::TempDir;

    fn write_shipped(root: &TempDir, packages: &[(&str, Vec<u8>)]) -> PathBuf {
        let dir = root.0.join("core");
        std::fs::create_dir_all(&dir).expect("shipped dir");
        for (name, bytes) in packages {
            std::fs::write(dir.join(name), bytes).expect("write spk");
        }
        dir
    }

    fn paths(root: &TempDir) -> Paths {
        Paths::under(&root.0)
    }

    /// A hand-made archive for the cases the package writer refuses to build
    /// (unsafe entries, an arbitrary `signature.json`).
    fn raw_tar(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut tar = Vec::new();
        for (name, data) in entries {
            tar.extend_from_slice(&header(name, data.len(), 0o644));
            tar.extend_from_slice(data);
            tar.extend(std::iter::repeat_n(0u8, (512 - data.len() % 512) % 512));
        }
        tar.extend(std::iter::repeat_n(0u8, 1024));
        tar
    }

    fn package_with_platform(platform: &str) -> Vec<u8> {
        let payload = b"#!/bin/sh\n".to_vec();
        let config = b"model = \"x\"\n".to_vec();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            platform,
            &[
                ("payload/bin/demo", payload.clone(), 0o755),
                ("config/config", config.clone(), 0o644),
            ],
        );
        crate::manage::test_support::unsigned_package_from(
            &manifest,
            &[
                ("payload/bin/demo", payload, 0o755),
                ("config/config", config, 0o644),
            ],
        )
    }

    #[test]
    fn a_fresh_release_lands_the_tree_current_enabled_and_template() {
        let root = TempDir::new();
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", core_package("demo", "1.0.0"))]);
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert_eq!(unpacked.installed, vec!["demo@1.0.0"], "{unpacked:?}");
        assert!(unpacked.kept.is_empty() && unpacked.skipped.is_empty());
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
            b"model = \"x\"\n"
        );
        assert!(plugin.join("config.template.sha256").is_file());
    }

    #[test]
    fn a_second_release_is_a_no_op() {
        let root = TempDir::new();
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", core_package("demo", "1.0.0"))]);
        let paths = paths(&root);
        unpack_from(&dir, &paths);

        let again = unpack_from(&dir, &paths);

        assert_eq!(again.kept, vec!["demo@1.0.0"]);
        assert!(again.installed.is_empty() && again.skipped.is_empty());
    }

    #[test]
    fn a_release_never_downgrades_an_installed_core() {
        let root = TempDir::new();
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", core_package("demo", "1.0.0"))]);
        let paths = paths(&root);
        let plugin = paths.cores_dir.join("demo");
        std::fs::create_dir_all(&plugin).expect("plugin dir");
        std::fs::write(plugin.join("current"), "2.0.0").expect("current");

        let unpacked = unpack_from(&dir, &paths);

        assert_eq!(unpacked.kept, vec!["demo@1.0.0"], "{unpacked:?}");
        assert_eq!(
            std::fs::read_to_string(plugin.join("current")).expect("current"),
            "2.0.0"
        );
        assert!(!plugin.join("1.0.0").exists());
    }

    #[test]
    fn the_newest_package_of_an_id_wins_and_the_other_is_reported() {
        let root = TempDir::new();
        let dir = write_shipped(
            &root,
            &[
                ("demo-1.0.0.spk", core_package("demo", "1.0.0")),
                ("demo-1.2.0.spk", core_package("demo", "1.2.0")),
            ],
        );
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert_eq!(unpacked.installed, vec!["demo@1.2.0"], "{unpacked:?}");
        assert_eq!(unpacked.skipped.len(), 1, "{unpacked:?}");
        assert!(unpacked.skipped[0].contains("demo@1.0.0: superseded by demo@1.2.0"));
        assert_eq!(
            std::fs::read_to_string(paths.cores_dir.join("demo").join("current")).expect("current"),
            "1.2.0"
        );
    }

    #[test]
    fn a_broken_package_is_skipped_and_the_rest_still_lands() {
        let root = TempDir::new();
        let mut truncated = core_package("broken", "1.0.0");
        truncated.truncate(600);
        let dir = write_shipped(
            &root,
            &[
                ("broken-1.0.0.spk", truncated),
                ("demo-1.0.0.spk", core_package("demo", "1.0.0")),
            ],
        );
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert_eq!(unpacked.installed, vec!["demo@1.0.0"], "{unpacked:?}");
        assert_eq!(unpacked.skipped.len(), 1);
        assert!(unpacked.skipped[0].starts_with("broken-1.0.0.spk: "));
        assert!(!paths.cores_dir.join("broken").exists());
        assert!(paths.cores_dir.join("demo").is_dir());
    }

    #[test]
    fn an_unsafe_entry_is_refused_before_anything_is_written() {
        let root = TempDir::new();
        // The package writer refuses to build this archive, which is exactly
        // why the release step must not trust a hand-made one.
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[("payload/bin/demo", b"hi".to_vec(), 0o755)],
        );
        let spk = raw_tar(&[
            ("manifest.json", &manifest),
            ("payload/bin/demo", b"hi"),
            ("../escape", b"x"),
        ]);
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert!(unpacked.skipped[0].contains("unsafe path"), "{unpacked:?}");
        assert!(!paths.cores_dir.join("demo").exists());
        assert!(!root.0.join("escape").exists());
    }

    #[test]
    fn an_extra_file_the_manifest_does_not_declare_is_refused() {
        let root = TempDir::new();
        let payload = b"hi".to_vec();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[("payload/bin/demo", payload.clone(), 0o755)],
        );
        let spk = crate::manage::test_support::unsigned_package_from(
            &manifest,
            &[
                ("payload/bin/demo", payload, 0o755),
                ("payload/bin/extra", b"hi".to_vec(), 0o644),
            ],
        );
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert!(
            unpacked.skipped[0].contains("payload/bin/extra is not in files[]"),
            "{unpacked:?}"
        );
    }

    #[test]
    fn a_declared_file_missing_from_the_archive_is_refused() {
        let root = TempDir::new();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[
                ("payload/bin/demo", b"#!/bin/sh\n".to_vec(), 0o755),
                ("payload/bin/absent", b"hi".to_vec(), 0o644),
            ],
        );
        let spk = crate::manage::test_support::unsigned_package_from(
            &manifest,
            &[("payload/bin/demo", b"#!/bin/sh\n".to_vec(), 0o755)],
        );
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert!(
            unpacked.skipped[0].contains("payload/bin/absent is declared but missing"),
            "{unpacked:?}"
        );
    }

    #[test]
    fn a_byte_that_does_not_match_the_manifest_hash_is_refused() {
        let root = TempDir::new();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[("payload/bin/demo", b"good".to_vec(), 0o755)],
        );
        let spk = raw_tar(&[("manifest.json", &manifest), ("payload/bin/demo", b"evil")]);
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert!(
            unpacked.skipped[0].contains("does not match files[].sha256"),
            "{unpacked:?}"
        );
    }

    #[test]
    fn a_package_for_another_platform_is_skipped() {
        let root = TempDir::new();
        let dir = write_shipped(
            &root,
            &[("demo-1.0.0.spk", package_with_platform("not-this-host"))],
        );
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert!(
            unpacked.skipped[0].contains("platform mismatch"),
            "{unpacked:?}"
        );
    }

    #[test]
    fn a_signature_entry_is_kept_next_to_the_manifest() {
        let root = TempDir::new();
        let payload = b"#!/bin/sh\n".to_vec();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[("payload/bin/demo", payload.clone(), 0o755)],
        );
        let spk = raw_tar(&[
            ("manifest.json", &manifest),
            (
                "signature.json",
                br#"{"alg":"ed25519","keyId":"test","sig":""}"#,
            ),
            ("payload/bin/demo", &payload),
        ]);
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert_eq!(unpacked.installed, vec!["demo@1.0.0"], "{unpacked:?}");
        assert!(paths
            .cores_dir
            .join("demo")
            .join("1.0.0")
            .join("signature.json")
            .is_file());
    }

    #[test]
    fn a_changed_template_lands_as_config_new_and_keeps_the_config() {
        let root = TempDir::new();
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", core_package("demo", "1.0.0"))]);
        let paths = paths(&root);
        let plugin = paths.cores_dir.join("demo");
        std::fs::create_dir_all(&plugin).expect("plugin dir");
        std::fs::write(plugin.join("config"), b"operator edit\n").expect("config");
        std::fs::write(plugin.join("config.template.sha256"), "stale\n").expect("hash");

        unpack_from(&dir, &paths);

        assert_eq!(
            std::fs::read(plugin.join("config")).expect("config"),
            b"operator edit\n"
        );
        assert_eq!(
            std::fs::read(plugin.join("config.new")).expect("config.new"),
            b"model = \"x\"\n"
        );
        assert!(
            std::fs::read_to_string(plugin.join("config.template.sha256"))
                .expect("hash")
                .trim()
                .len()
                == 64
        );
    }

    #[test]
    fn a_missing_shipped_directory_is_not_an_error() {
        let root = TempDir::new();
        let unpacked = unpack_from(&root.0.join("no-core"), &paths(&root));
        assert_eq!(unpacked, Unpacked::default());
    }

    #[test]
    fn a_non_spk_file_in_the_shipped_directory_is_ignored() {
        let root = TempDir::new();
        let dir = write_shipped(&root, &[("README.txt", b"not a package".to_vec())]);
        assert_eq!(unpack_from(&dir, &paths(&root)), Unpacked::default());
    }

    #[test]
    fn a_config_template_that_cannot_land_is_a_warning_not_a_rollback() {
        let root = TempDir::new();
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", core_package("demo", "1.0.0"))]);
        let paths = paths(&root);
        let plugin = paths.cores_dir.join("demo");
        std::fs::create_dir_all(plugin.join("config.template.sha256"))
            .expect("block the hash path");

        let unpacked = unpack_from(&dir, &paths);

        assert_eq!(unpacked.installed, vec!["demo@1.0.0"], "{unpacked:?}");
        assert_eq!(unpacked.warnings.len(), 1, "{unpacked:?}");
        assert!(
            unpacked.warnings[0].contains("config template"),
            "{unpacked:?}"
        );
        assert!(plugin.join("current").is_file());
        assert_eq!(
            std::fs::read(plugin.join("config")).expect("config"),
            b"model = \"x\"\n"
        );
    }

    #[test]
    fn a_partial_version_directory_is_replaced() {
        let root = TempDir::new();
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", core_package("demo", "1.0.0"))]);
        let paths = paths(&root);
        let partial = paths.cores_dir.join("demo").join("1.0.0");
        std::fs::create_dir_all(&partial).expect("partial tree");
        std::fs::write(partial.join("junk"), b"leftover").expect("junk");

        let unpacked = unpack_from(&dir, &paths);

        assert_eq!(unpacked.installed, vec!["demo@1.0.0"], "{unpacked:?}");
        assert!(
            !partial.join("junk").exists(),
            "the partial tree was reused"
        );
        assert!(partial.join("manifest.json").is_file());
    }

    #[test]
    fn an_unsigned_package_lands_without_a_signature_file() {
        let root = TempDir::new();
        let payload = b"#!/bin/sh\n".to_vec();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[("payload/bin/demo", payload.clone(), 0o755)],
        );
        let spk = crate::manage::test_support::unsigned_package_from(
            &manifest,
            &[("payload/bin/demo", payload, 0o755)],
        );
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", spk)]);
        let paths = paths(&root);

        let unpacked = unpack_from(&dir, &paths);

        assert_eq!(unpacked.installed, vec!["demo@1.0.0"], "{unpacked:?}");
        assert!(!paths
            .cores_dir
            .join("demo")
            .join("1.0.0")
            .join("signature.json")
            .exists());
    }

    #[test]
    fn the_shipped_directory_is_next_to_the_executable() {
        #[cfg(unix)]
        {
            let exe = Path::new("/opt/svcd/svcd");
            assert_eq!(shipped_dir(exe), Path::new("/opt/svcd/core"));
        }
        #[cfg(windows)]
        {
            let exe = Path::new("C:\\svcd\\svcd.exe");
            assert_eq!(shipped_dir(exe), Path::new("C:\\svcd").join("core"));
        }
    }
}
