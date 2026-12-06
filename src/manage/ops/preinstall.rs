//! 宿主托管的 core 包预装（ADR-0050）。
//!
//! core 包与插件是同一种包格式，区别只在安装域：`<data>/cores` 由宿主托管，
//! 只收宿主发布的包。随二进制带出去的 core 包在启动时落盘，落地是幂等的：
//! 同版本不重写，已有更高版本时不回退。

use std::cmp::Ordering;
use std::path::Path;

use crate::kernel::failure::{Problem, ProblemError};
use crate::platform::paths::Paths;

/// 一个随二进制预装的 core 包：清单与文件都是嵌入的字节。
pub(crate) struct Preinstalled {
    pub id: &'static str,
    pub version: &'static str,
    /// A preinstalled system component has no start/stop surface, so it is
    /// enabled on landing: the host starts it like any enabled service.
    pub enabled: bool,
    pub manifest: &'static [u8],
    pub files: &'static [(&'static str, &'static [u8])],
}

// 这个构建预装哪些 core 包。表由 build.rs 从发布物生成（`flow` 构建才有；
// 未指定发布物时为空表）。MCP / sqlite3 的条目由各自的票接入。
include!(concat!(env!("OUT_DIR"), "/core_packages.rs"));

/// The `PREINSTALLED` table this build carries (see the generated file above).
pub(crate) const PREINSTALLED: &[Preinstalled] = CORE_PACKAGES;

/// 把 [`PREINSTALLED`] 落进 `data/cores`；返回真正写入的 `id@version`。
pub(crate) fn preinstall_all(paths: &Paths) -> Result<Vec<String>, ProblemError> {
    preinstall(paths, PREINSTALLED)
}

pub(crate) fn preinstall(
    paths: &Paths,
    table: &[Preinstalled],
) -> Result<Vec<String>, ProblemError> {
    let mut installed = Vec::new();
    for entry in table {
        if let Some(current) = current_version(&paths.cores_dir.join(entry.id)) {
            // 同版本或更高的已装版本：预装不回退。
            if crate::manage::check::plugin::compare_versions(&current, entry.version)
                != Ordering::Less
            {
                continue;
            }
        }
        write_package(paths, entry)?;
        installed.push(format!("{}@{}", entry.id, entry.version));
    }
    Ok(installed)
}

fn current_version(directory: &Path) -> Option<String> {
    std::fs::read_to_string(directory.join("current"))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn write_package(paths: &Paths, entry: &Preinstalled) -> Result<(), ProblemError> {
    let version_dir = paths.cores_dir.join(entry.id).join(entry.version);
    for (relative, bytes) in entry.files {
        let path = version_dir.join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| Problem::Internal.error(format!("core preinstall: {error}")))?;
        }
        std::fs::write(&path, bytes)
            .map_err(|error| Problem::Internal.error(format!("core preinstall: {error}")))?;
    }
    std::fs::write(version_dir.join("manifest.json"), entry.manifest)
        .map_err(|error| Problem::Internal.error(format!("core preinstall: {error}")))?;
    std::fs::write(
        paths.cores_dir.join(entry.id).join("current"),
        entry.version,
    )
    .map_err(|error| Problem::Internal.error(format!("core preinstall: {error}")))?;
    if entry.enabled {
        std::fs::write(paths.cores_dir.join(entry.id).join("enabled"), [])
            .map_err(|error| Problem::Internal.error(format!("core preinstall: {error}")))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Vec<Preinstalled> {
        vec![Preinstalled {
            id: "core-demo",
            version: "1.0.0",
            enabled: true,
            manifest: br#"{"schema":1,"id":"core-demo","version":"1.0.0"}"#,
            files: &[("payload/bin/agent", b"#!/bin/sh\n")],
        }]
    }

    fn paths() -> Paths {
        Paths::under(&crate::platform::test_support::TempDir::new().0)
    }

    #[test]
    fn a_fresh_install_writes_the_layout_and_the_current_pointer() {
        let paths = paths();
        let installed = preinstall(&paths, &table()).expect("preinstall");
        assert_eq!(installed, vec!["core-demo@1.0.0"]);
        let version_dir = paths.cores_dir.join("core-demo").join("1.0.0");
        assert!(version_dir.join("manifest.json").is_file());
        assert!(version_dir.join("payload/bin/agent").is_file());
        assert_eq!(
            std::fs::read_to_string(paths.cores_dir.join("core-demo").join("current"))
                .expect("current"),
            "1.0.0"
        );
        // A preinstalled system component has no start/stop surface: landing it
        // enabled is how the host starts it (ADR-0050).
        assert!(paths.cores_dir.join("core-demo").join("enabled").exists());
    }

    #[test]
    fn a_second_run_is_a_no_op() {
        let paths = paths();
        preinstall(&paths, &table()).expect("first");
        assert!(preinstall(&paths, &table()).expect("second").is_empty());
    }

    #[test]
    fn preinstall_never_downgrades_an_installed_core() {
        let paths = paths();
        std::fs::create_dir_all(paths.cores_dir.join("core-demo")).expect("dir");
        std::fs::write(paths.cores_dir.join("core-demo").join("current"), "2.0.0")
            .expect("current");
        assert!(preinstall(&paths, &table()).expect("run").is_empty());
        assert_eq!(
            std::fs::read_to_string(paths.cores_dir.join("core-demo").join("current"))
                .expect("current"),
            "2.0.0"
        );
    }
}
