//! 发布包里的 core 包在**宿主安装/升级时**释放（ADR-0050）。
//!
//! 这里只做「发现 + 选包 + 调用安装事务」，落盘本身完全复用 `plugin install
//! --core` 的那一条：`manage::verify`（签名/平台/文件表/hooks 策略/解释器）→
//! `manage::install_package(Strategy::Replace, Domain::Core)`（空间计划、版本
//! 目录、`current`、配置模板、hooks、新装写 `enabled`）。所以发布包释放的结果与
//! 设置页/CLI 装的 core 包逐字节一致，daemon 下次启动扫描到 `enabled` 就拉起它。
//!
//! 为什么不在释放时 commit 注册表：`svcd --install` 跑在 daemon 起来之前，
//! `svcd upgrade` 结束时会重启 daemon；两次都由启动扫描接管。

use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::registry::Service;
use crate::manage::{Domain, Strategy};
use crate::platform::config::Config;

/// 发布包里放 core 包的目录名：和可执行文件同级（`<install>/core/*.spk`）。
pub(crate) const SHIPPED_DIR: &str = "core";

/// What one release pass did. `installed` names packages as `id@version`;
/// `skipped` carries the file and the reason.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Unpacked {
    pub(crate) installed: Vec<String>,
    pub(crate) skipped: Vec<String>,
}

impl Unpacked {
    /// Facts an installer prints as normal output (`core: released …`).
    pub(crate) fn notes(&self) -> Vec<String> {
        self.installed
            .iter()
            .map(|id| format!("core: released {}", id))
            .collect()
    }

    /// Facts a caller must surface as warnings (`core: skipped …`).
    pub(crate) fn problems(&self) -> Vec<String> {
        self.skipped
            .iter()
            .map(|skipped| format!("core: skipped {}", skipped))
            .collect()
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
pub(crate) fn unpack_shipped(executable: &Path, config: &Config) -> Unpacked {
    unpack_from(&shipped_dir(executable), config)
}

/// Install every `.spk` found in `shipped` through the core install transaction.
///
/// A missing directory is the normal lean build and a normal reinstall from an
/// already-installed tree: no files, no report.
pub(crate) fn unpack_from(shipped: &Path, config: &Config) -> Unpacked {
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
    for file in files {
        match install_one(config, &file) {
            Ok(service) => report
                .installed
                .push(format!("{}@{}", service.id, service.version)),
            Err(error) => report
                .skipped
                .push(format!("{}: {}", file_name(&file), error.detail())),
        }
    }
    report
}

/// One package through `verify` + `install_package(Replace)` — the same two
/// halves the daemon's install job runs, without the registry commit.
fn install_one(
    config: &Config,
    file: &Path,
) -> Result<Service, crate::kernel::failure::ProblemError> {
    let verified = crate::manage::verify(
        &config.paths,
        file,
        Domain::Core,
        config.settings.allow_insecure_install,
        false,
    )?;
    let mut poll = || {};
    let mut hooks =
        crate::supervise::ops::hook::Runner::new(&config.paths, &config.limits, &mut poll);
    crate::manage::install_package(
        &config.paths,
        &config.limits,
        &verified.package,
        Strategy::Replace,
        false,
        verified.interpreter,
        None,
        Domain::Core,
        &mut hooks,
    )
    .map_err(crate::manage::InstallFailure::into_problem)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::test_support::{
        core_manifest, install_test_trust, package_from, test_signing_key,
    };
    use crate::platform::paths::Paths;
    use crate::platform::settings::Settings;
    use crate::platform::test_support::TempDir;

    fn config(root: &TempDir) -> Config {
        Config::with_paths(Settings::default(), None, Paths::under(&root.0))
    }

    fn write_shipped(root: &TempDir, packages: &[(&str, Vec<u8>)]) -> PathBuf {
        let dir = root.0.join("core");
        std::fs::create_dir_all(&dir).expect("shipped dir");
        for (name, bytes) in packages {
            std::fs::write(dir.join(name), bytes).expect("write spk");
        }
        dir
    }

    /// A signed core package with a payload and a config template.
    fn signed_core(id: &str, version: &str) -> Vec<u8> {
        let payload = b"#!/bin/sh\n".to_vec();
        let config = b"model = \"x\"\n".to_vec();
        let manifest = core_manifest(
            id,
            version,
            crate::platform::target(),
            &[
                ("payload/bin/demo", payload.clone(), 0o755),
                ("config/config", config.clone(), 0o644),
            ],
        );
        package_from(
            &test_signing_key(),
            "test",
            &manifest,
            &[
                ("payload/bin/demo", payload, 0o755),
                ("config/config", config, 0o644),
            ],
        )
    }

    #[test]
    fn a_fresh_release_goes_through_the_install_transaction() {
        let root = TempDir::new();
        let config = config(&root);
        install_test_trust(&config.paths.trust_dir);
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", signed_core("demo", "1.0.0"))]);

        let unpacked = unpack_from(&dir, &config);

        assert_eq!(unpacked.installed, vec!["demo@1.0.0"], "{unpacked:?}");
        assert!(unpacked.skipped.is_empty());
        let plugin = config.paths.cores_dir.join("demo");
        assert_eq!(
            std::fs::read_to_string(plugin.join("current")).expect("current"),
            "1.0.0"
        );
        // Fresh core install: `install_package` writes the marker, so the next
        // daemon start runs it.
        assert!(plugin.join("enabled").is_file());
        assert!(plugin.join("1.0.0").join("manifest.json").is_file());
        assert!(plugin.join("1.0.0").join("payload/bin/demo").is_file());
        assert!(plugin.join("1.0.0").join("signature.json").is_file());
        assert_eq!(
            std::fs::read(plugin.join("config")).expect("config"),
            b"model = \"x\"\n"
        );
        assert!(plugin.join("config.template.sha256").is_file());
    }

    #[test]
    fn a_newer_package_upgrades_and_keeps_enabled() {
        let root = TempDir::new();
        let config = config(&root);
        install_test_trust(&config.paths.trust_dir);
        let first = write_shipped(&root, &[("demo-1.0.0.spk", signed_core("demo", "1.0.0"))]);
        unpack_from(&first, &config);

        let second = root.0.join("core-next");
        std::fs::create_dir_all(&second).expect("dir");
        std::fs::write(second.join("demo-2.0.0.spk"), signed_core("demo", "2.0.0")).expect("spk");
        let unpacked = unpack_from(&second, &config);

        assert_eq!(unpacked.installed, vec!["demo@2.0.0"], "{unpacked:?}");
        let plugin = config.paths.cores_dir.join("demo");
        assert_eq!(
            std::fs::read_to_string(plugin.join("current")).expect("current"),
            "2.0.0"
        );
        assert!(plugin.join("enabled").is_file(), "an upgrade keeps enabled");
    }

    #[test]
    fn a_downgrade_is_refused_and_the_newer_version_stays() {
        let root = TempDir::new();
        let config = config(&root);
        install_test_trust(&config.paths.trust_dir);
        let newer = write_shipped(&root, &[("demo-2.0.0.spk", signed_core("demo", "2.0.0"))]);
        unpack_from(&newer, &config);

        let older = root.0.join("core-older");
        std::fs::create_dir_all(&older).expect("dir");
        std::fs::write(older.join("demo-1.0.0.spk"), signed_core("demo", "1.0.0")).expect("spk");
        let unpacked = unpack_from(&older, &config);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert_eq!(unpacked.skipped.len(), 1);
        assert!(
            unpacked.skipped[0].contains("cannot replace"),
            "{unpacked:?}"
        );
        assert_eq!(
            std::fs::read_to_string(config.paths.cores_dir.join("demo").join("current"))
                .expect("current"),
            "2.0.0"
        );
    }

    #[test]
    fn an_unsigned_package_is_refused_like_any_core_install() {
        let root = TempDir::new();
        let config = config(&root);
        install_test_trust(&config.paths.trust_dir);
        let payload = b"#!/bin/sh\n".to_vec();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[("payload/bin/demo", payload.clone(), 0o755)],
        );
        let unsigned = crate::manage::test_support::unsigned_package_from(
            &manifest,
            &[("payload/bin/demo", payload, 0o755)],
        );
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", unsigned)]);

        let unpacked = unpack_from(&dir, &config);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert!(unpacked.skipped[0].contains("not signed"), "{unpacked:?}");
        assert!(!config.paths.cores_dir.join("demo").exists());
    }

    #[test]
    fn an_unsigned_core_package_installs_when_allow_insecure_install_is_on() {
        let root = TempDir::new();
        let mut settings = crate::platform::settings::Settings::default();
        settings.allow_insecure_install = true;
        let config = Config::with_paths(
            settings,
            None,
            crate::platform::paths::Paths::under(&root.0),
        );
        install_test_trust(&config.paths.trust_dir);
        let payload = b"#!/bin/sh\n".to_vec();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[("payload/bin/demo", payload.clone(), 0o755)],
        );
        let unsigned = crate::manage::test_support::unsigned_package_from(
            &manifest,
            &[("payload/bin/demo", payload, 0o755)],
        );
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", unsigned)]);

        let unpacked = unpack_from(&dir, &config);

        assert_eq!(unpacked.installed.len(), 1, "{unpacked:?}");
        assert!(unpacked.skipped.is_empty(), "{unpacked:?}");
        assert!(config.paths.cores_dir.join("demo").join("1.0.0").is_dir());
        assert!(!config
            .paths
            .cores_dir
            .join("demo")
            .join("1.0.0")
            .join("signature.json")
            .exists());
    }

    #[test]
    fn a_tampered_payload_is_refused() {
        let root = TempDir::new();
        let config = config(&root);
        install_test_trust(&config.paths.trust_dir);
        let mut spk = signed_core("demo", "1.0.0");
        let offset = spk
            .windows(9)
            .position(|window| window == b"#!/bin/sh")
            .expect("payload in the archive");
        spk[offset] ^= 0xff;
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", spk)]);

        let unpacked = unpack_from(&dir, &config);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert_eq!(unpacked.skipped.len(), 1);
        assert!(!config.paths.cores_dir.join("demo").exists());
    }

    #[test]
    fn a_package_for_another_platform_is_skipped() {
        let root = TempDir::new();
        let config = config(&root);
        install_test_trust(&config.paths.trust_dir);
        let payload = b"#!/bin/sh\n".to_vec();
        let manifest = core_manifest(
            "demo",
            "1.0.0",
            "not-this-host",
            &[("payload/bin/demo", payload.clone(), 0o755)],
        );
        let spk = package_from(
            &test_signing_key(),
            "test",
            &manifest,
            &[("payload/bin/demo", payload, 0o755)],
        );
        let dir = write_shipped(&root, &[("demo-1.0.0.spk", spk)]);

        let unpacked = unpack_from(&dir, &config);

        assert!(unpacked.installed.is_empty(), "{unpacked:?}");
        assert!(
            unpacked.skipped[0].contains("platform mismatch"),
            "{unpacked:?}"
        );
    }

    #[test]
    fn a_missing_shipped_directory_is_not_an_error() {
        let root = TempDir::new();
        let config = config(&root);
        assert_eq!(
            unpack_from(&root.0.join("no-core"), &config),
            Unpacked::default()
        );
    }

    #[test]
    fn a_non_spk_file_in_the_shipped_directory_is_ignored() {
        let root = TempDir::new();
        let config = config(&root);
        let dir = write_shipped(&root, &[("README.txt", b"not a package".to_vec())]);
        assert_eq!(unpack_from(&dir, &config), Unpacked::default());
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
