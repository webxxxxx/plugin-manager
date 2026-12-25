//! Replace install strategy: plan the space, park the previous version only
//! when the commit needs its name, and roll the layout and config back together
//! on failure.

use super::retry::{remove_locked, retry_locked};
use super::*;

/// Where the previous version went while the new one was committed.
///
/// A version change never needs the old directory moved: `ReplacePlan::Backup`
/// already requires room for both copies, and parking the old tree frees no
/// bytes (its bytes stay on the volume until the prune after the commit). So
/// the old tree stays where it is and `remove_versions` prunes it afterwards.
/// That is also what makes the upgrade survive Windows refusing to rename a
/// directory a half-stopped plugin still uses as its working directory, or still
/// has files open in (#389).
enum OldCopy {
    /// A first install: there is no previous version.
    Absent,
    /// The previous version stays put; a failure only rewrites `current`.
    InPlace(String),
    /// The previous version gave up its name and waits for the rollback.
    Aside { version: String, dir: PathBuf },
    /// No room for both copies: the previous version was deleted up front.
    Deleted,
}

impl OldCopy {
    /// Decide what the commit does with the installed version. The tree is
    /// moved aside only when the incoming version reuses its directory name.
    fn plan(
        plugin_dir: &Path,
        installed: Option<&str>,
        incoming: &str,
    ) -> Result<Self, ProblemError> {
        let Some(installed) = installed else {
            return Ok(OldCopy::Absent);
        };
        if installed != incoming {
            return Ok(OldCopy::InPlace(installed.to_string()));
        }
        let old_dir = plugin_dir.join(installed);
        let dir = plugin_dir.join(format!(".backup-{}.{}", installed, std::process::id()));
        if dir.exists() {
            remove_locked(&dir).map_err(|error| {
                Problem::Internal.error(format!("remove {}: {}", dir.display(), error))
            })?;
        }
        retry_locked(|| fs::rename(&old_dir, &dir)).map_err(|error| {
            Problem::Invalid.error(format!("backup {}: {}", old_dir.display(), error))
        })?;
        Ok(OldCopy::Aside {
            version: installed.to_string(),
            dir,
        })
    }

    /// Undo the commit's effect on the installed version, after the new one has
    /// been removed.
    fn restore(&self, plugin_dir: &Path) -> Vec<String> {
        match self {
            OldCopy::InPlace(version) => write_current(plugin_dir, version)
                .err()
                .map(|error| error.detail().to_string())
                .into_iter()
                .collect(),
            OldCopy::Aside { version, dir } => {
                let target = plugin_dir.join(version);
                if let Err(error) = retry_locked(|| fs::rename(dir, &target)) {
                    return vec![format!("restore {}: {}", target.display(), error)];
                }
                write_current(plugin_dir, version)
                    .err()
                    .map(|error| error.detail().to_string())
                    .into_iter()
                    .collect()
            }
            OldCopy::Absent | OldCopy::Deleted => {
                // Neither copy is usable now, so the plugin must not look
                // installed: without `current` the scan drops it.
                match fs::remove_file(plugin_dir.join("current")) {
                    Ok(()) => Vec::new(),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                    Err(error) => vec![format!("remove current: {}", error)],
                }
            }
        }
    }

    /// Drop the copy the commit kept for the rollback once the commit won.
    fn dispose(self, id: &str) {
        let OldCopy::Aside { dir, .. } = self else {
            return;
        };
        if let Err(error) = fs::remove_dir_all(&dir) {
            warn!(
                "plugin {}: installed, but cannot remove backup {}: {}",
                id,
                dir.display(),
                error
            );
        }
    }
}

#[allow(clippy::too_many_arguments)] // The strategy split already carries every install input.
pub(super) fn install_replace(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
    package: &Package,
    id: &str,
    plugin_dir: &Path,
    was_installed: bool,
    interpreter: Option<&Interpreter>,
    hooks: &mut dyn Hooks,
) -> Result<Service, ProblemError> {
    // The pointer is read next to the tree this install writes, not through the
    // plugin root index: a core lives in `data/cores` (ADR-0050).
    let old_version =
        current_version_at(plugin_dir).filter(|version| plugin_dir.join(version).is_dir());
    let old_size = match &old_version {
        Some(version) => Some(directory_size(&plugin_dir.join(version))?),
        None => None,
    };
    let new_size = package.unpacked_size();
    let free = free_space(plugin_dir)?;
    let plan = replace_plan(free, old_size, with_headroom(new_size));
    if plan == ReplacePlan::NoSpace {
        return Err(out_of_space(package, free, old_size));
    }

    let old = if plan == ReplacePlan::Reclaim {
        // Not even room for both copies: the old bytes have to go before the
        // new ones are written, which trades the rollback copy for space.
        if let Some(version) = &old_version {
            let dir = plugin_dir.join(version);
            remove_locked(&dir).map_err(|error| {
                Problem::Internal.error(format!("remove {}: {}", dir.display(), error))
            })?;
        }
        remove_current(plugin_dir);
        OldCopy::Deleted
    } else {
        OldCopy::plan(
            plugin_dir,
            old_version.as_deref(),
            &package.manifest.version,
        )?
    };

    let snapshot = ConfigSnapshot::capture(plugin_dir);
    let enabled_existed = plugin_dir.join("enabled").exists();
    let result =
        write_version(package, plugin_dir, was_installed).and_then(|(version_dir, enabled)| {
            copy_config(package, plugin_dir)?;
            let service = installed_service(
                paths,
                limits,
                &version_dir,
                &package.manifest,
                enabled,
                interpreter,
            )?;
            run_post_install(package, id, &version_dir, &service, hooks)?;
            write_marker(
                &version_dir,
                &package.manifest,
                package.archive_sha256.as_deref(),
            )?;
            Ok(service)
        });

    match result {
        Ok(service) => {
            old.dispose(id);
            if let Err(error) = remove_versions(
                plugin_dir,
                &[&package.manifest.version, "data", "components"],
            ) {
                warn!(
                    "plugin {}: installed, but cannot prune old versions: {}",
                    id, error
                );
            }
            Ok(service)
        }
        Err(error) => {
            let mut rollback = Vec::new();
            let new_version = plugin_dir.join(&package.manifest.version);
            if let Err(remove) = fs::remove_dir_all(&new_version) {
                if remove.kind() != std::io::ErrorKind::NotFound {
                    rollback.push(format!("remove {}: {}", new_version.display(), remove));
                }
            }
            if !enabled_existed {
                let marker = plugin_dir.join("enabled");
                if let Err(remove) = fs::remove_file(&marker) {
                    if remove.kind() != std::io::ErrorKind::NotFound {
                        rollback.push(format!("remove {}: {}", marker.display(), remove));
                    }
                }
            }
            rollback.extend(snapshot.restore(plugin_dir));
            rollback.extend(old.restore(plugin_dir));
            if rollback.is_empty() {
                Err(error)
            } else {
                Err(Problem::Internal.error(format!(
                    "{} (rollback incomplete: {})",
                    error,
                    rollback.join("; ")
                )))
            }
        }
    }
}

#[allow(clippy::too_many_arguments)] // The strategy split already carries every install input.
pub(super) fn install_replace_staged(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
    staged: package::StagedPackage,
    id: &str,
    plugin_dir: &Path,
    was_installed: bool,
    interpreter: Option<&Interpreter>,
    hooks: &mut dyn Hooks,
) -> Result<Service, ProblemError> {
    let manifest = staged.manifest.clone();
    let archive_sha = staged.archive_sha256.clone();
    // The pointer is read next to the tree this install writes, not through the
    // plugin root index: a core lives in `data/cores` (ADR-0050).
    let old_version =
        current_version_at(plugin_dir).filter(|version| plugin_dir.join(version).is_dir());
    let old = OldCopy::plan(plugin_dir, old_version.as_deref(), &manifest.version)?;
    let enabled_existed = plugin_dir.join("enabled").exists();
    let result = (|| {
        let (version_dir, enabled) = commit_staged(staged, plugin_dir, was_installed)?;
        copy_config_staged(&manifest, plugin_dir, &version_dir)?;
        let service =
            installed_service(paths, limits, &version_dir, &manifest, enabled, interpreter)?;
        run_post_install_manifest(&manifest, id, &version_dir, &service, hooks)?;
        write_marker(&version_dir, &manifest, archive_sha.as_deref())?;
        Ok(service)
    })();
    match result {
        Ok(service) => {
            old.dispose(id);
            let _ = remove_versions(plugin_dir, &[&manifest.version, "data", "components"]);
            Ok(service)
        }
        Err(error) => {
            let new_version = plugin_dir.join(&manifest.version);
            let _ = fs::remove_dir_all(&new_version);
            if !enabled_existed {
                let _ = fs::remove_file(plugin_dir.join("enabled"));
            }
            let rollback = old.restore(plugin_dir);
            if !rollback.is_empty() {
                warn!(
                    "plugin {}: install failed, rollback incomplete: {}",
                    id,
                    rollback.join("; ")
                );
            }
            Err(error)
        }
    }
}

/// A plugin whose previous version is gone must not keep a `current` that names
/// it; the scan would read a version directory that is not there.
fn remove_current(plugin_dir: &Path) {
    let _ = fs::remove_file(plugin_dir.join("current"));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_plugin_dir(name: &str) -> PathBuf {
        let root = crate::platform::test_support::temp_dir().join(format!(
            "svcd-old-copy-{}-{}",
            name,
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("1.0.0")).expect("version dir");
        root
    }

    #[test]
    fn a_version_change_leaves_the_installed_tree_alone() {
        let plugin_dir = temp_plugin_dir("in-place");
        let old = OldCopy::plan(&plugin_dir, Some("1.0.0"), "1.1.0").expect("plan");
        assert!(matches!(&old, OldCopy::InPlace(version) if version == "1.0.0"));
        assert!(
            plugin_dir.join("1.0.0").is_dir(),
            "the old tree must keep its name"
        );
        assert!(
            !fs::read_dir(&plugin_dir)
                .expect("plugin dir")
                .flatten()
                .any(|entry| entry.file_name().to_string_lossy().starts_with(".backup-")),
            "a version change parks nothing"
        );

        // Rolling back a version change only rewrites the marker.
        fs::write(plugin_dir.join("current"), "1.1.0").expect("current");
        assert!(old.restore(&plugin_dir).is_empty());
        assert_eq!(
            fs::read_to_string(plugin_dir.join("current")).expect("current"),
            "1.0.0"
        );
    }

    #[test]
    fn a_reinstall_parks_the_installed_tree_under_its_own_name() {
        let plugin_dir = temp_plugin_dir("same-version");
        let old = OldCopy::plan(&plugin_dir, Some("1.0.0"), "1.0.0").expect("plan");
        let OldCopy::Aside { version, dir } = &old else {
            panic!("a reused version name needs the tree parked");
        };
        assert_eq!(version, "1.0.0");
        assert!(!plugin_dir.join("1.0.0").exists());
        assert!(dir.is_dir(), "the parked tree stays on disk");

        fs::write(plugin_dir.join("current"), "1.0.0").expect("current");
        assert!(old.restore(&plugin_dir).is_empty());
        assert!(
            plugin_dir.join("1.0.0").is_dir(),
            "the rollback moved it back"
        );
        assert!(!dir.exists(), "the parked tree is gone after the rollback");
    }

    #[test]
    fn a_first_install_has_nothing_to_restore() {
        let plugin_dir = temp_plugin_dir("fresh");
        let old = OldCopy::plan(&plugin_dir, None, "1.1.0").expect("plan");
        assert!(matches!(old, OldCopy::Absent));
        fs::write(plugin_dir.join("current"), "1.1.0").expect("current");
        assert!(old.restore(&plugin_dir).is_empty());
        assert!(
            !plugin_dir.join("current").exists(),
            "a failed first install leaves no current"
        );
        let _ = fs::remove_dir_all(&plugin_dir);
    }
}
