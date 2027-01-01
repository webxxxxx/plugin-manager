//! 插件安装生命周期：暂存、校验后的提交、回滚与空间检查。
use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::hook::{HookSpec, Hooks, PostInstallCall, TIMEOUT_MS};
use crate::kernel::registry::{Interpreter, Service};
use crate::manage as package;
use crate::manage::check::interpreter;
use crate::manage::model::layout::{current_version, current_version_at};
use crate::manage::model::manifest::{Package, PostInstallActionKind};
use crate::manage::ops::config::{write_config, write_hash};
use crate::manage::ops::scan::{resolve_interpreter, service_from_manifest};
use crate::manage::{
    ensure_hooks_allowed, ensure_hooks_allowed_manifest, remove_versions, replace_plan, Domain,
    ReplacePlan, Strategy,
};
use crate::platform::paths::Paths;

mod composite;
mod keep_old;
mod replace;
mod retry;
mod root;
mod space;

pub use composite::install_package;
use composite::{installed_service, write_marker, CompositeTxn};

#[cfg(test)]
mod core_tests;

use keep_old::{install_keep_old, install_keep_old_staged};
use replace::{install_replace, install_replace_staged};
use retry::remove_locked;
use space::{directory_size, free_space, out_of_space};

/// What an installed plugin currently occupies on disk, for the install
/// dialog's arithmetic: an upgrade needs room for the new copy *while* this one
/// still exists.
pub(crate) fn installed_bytes(directory: &Path) -> Option<u64> {
    directory_size(directory).ok()
}

/// What the installed copy in `directory` occupies right now (0 when there is
/// none).
///
/// The room an upgrade asks for is the new tree alone: the old copy is still on
/// the volume until the commit, but its bytes are already outside `free`, so
/// adding them again would ask for room for two copies (#329). This number is
/// what an uninstall would return instead, which is what the 507 refusal reports
/// as `installed` (#328).
pub(crate) fn installed_version_bytes_at(directory: &Path) -> u64 {
    let Some(version) = current_version_at(directory) else {
        return 0;
    };
    installed_bytes(&directory.join(version)).unwrap_or(0)
}

pub(crate) use root::install_root;
#[cfg(feature = "http")]
pub(crate) use root::storage_package_cap;
pub(crate) use root::with_headroom;

/// Preflight a package that has already been streamed into a staging directory.
/// This mirrors [`crate::manage::verify_package_for`] but never holds the payload
/// in memory.
///
/// Both halves run it: the plugin path before it stops anything, and a package
/// that routed into the core domain before it is read back into a `Package`
/// (ADR-0050 revision). It is therefore domain-neutral; the destination is
/// decided by the caller.
pub fn prepare_staged(
    staged: &package::StagedPackage,
    opt_in_hooks: bool,
) -> Result<Option<Interpreter>, ProblemError> {
    package::validate_manifest(&staged.manifest)?;
    ensure_hooks_allowed_manifest(&staged.manifest, opt_in_hooks)?;
    package::validate_staged_payload(&staged.manifest, &staged.root)?;
    resolve_interpreter(&staged.manifest, interpreter::check)
}

/// Commit a streamed package. The caller must run [`prepare_staged`] first and
/// must stop the running version before calling this for `Replace`.
#[allow(clippy::too_many_arguments)]
pub fn install_staged_with(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
    staged: package::StagedPackage,
    strategy: Strategy,
    opt_in_hooks: bool,
    host_interpreter: Option<Interpreter>,
    hooks: &mut dyn Hooks,
    downloader: Option<&mut dyn crate::manage::ops::component::ComponentDownloader>,
    allow_insecure: bool,
) -> Result<Service, ProblemError> {
    // The id, its charset and the reserved `svc` name were already rejected by
    // `parse_manifest`; a clash with a core service is refused by the registry
    // when the service is committed, so both paths report the same verdict.
    let id = staged.manifest.id().to_string();
    ensure_hooks_allowed_manifest(&staged.manifest, opt_in_hooks)?;
    // The writer's own invariant: this function renames the tree into a plugin
    // root, so it must never be handed a package that declares itself a system
    // component. The daemon routes those into the core transaction before they
    // get here, which is why the guard is a backstop, not the routing decision.
    crate::manage::check::verify::ensure_kind_matches(Domain::Plugin, &staged.manifest)?;

    // The staged tree already sits in the root it will be renamed into: the
    // uploader chose that root before writing the first payload byte, so the
    // one decision is made in one place and the commit only reads it back.
    let Some(root) = staged.root.parent() else {
        return Err(Problem::Internal.error(format!(
            "staged tree {} has no parent directory",
            staged.root.display()
        )));
    };
    let plugin_dir = root.join(&id);
    // The streamed path only installs plugins: a core package arrives through
    // the store install job or the CLI, so this domain is fixed.
    ensure_domain_available(paths, Domain::Plugin, &id)?;
    let was_installed = current_version_at(&plugin_dir).is_some();
    let fetch = downloader.map(|downloader| crate::manage::ops::component::ComponentFetch {
        downloader,
        allow_insecure,
        opt_in_hooks,
    });
    let composite = CompositeTxn::prepare_staged(paths, &plugin_dir, &staged, fetch)?;

    let _ = fs::remove_file(
        staged
            .root
            .join(crate::manage::model::manifest::STAGED_ARCHIVE_SHA256),
    );
    let result = match strategy {
        Strategy::KeepOld => install_keep_old_staged(
            paths,
            limits,
            staged,
            &id,
            &plugin_dir,
            was_installed,
            host_interpreter.as_ref(),
            hooks,
        ),
        Strategy::Replace => install_replace_staged(
            paths,
            limits,
            staged,
            &id,
            &plugin_dir,
            was_installed,
            host_interpreter.as_ref(),
            hooks,
        ),
    };
    let result = composite.settle(result, paths, &plugin_dir);
    record_location(paths, Domain::Plugin, &id, &plugin_dir, result.is_ok());
    result
}

fn commit_staged(
    staged: package::StagedPackage,
    plugin_dir: &Path,
    was_installed: bool,
) -> Result<(PathBuf, bool), ProblemError> {
    let staging_root = plugin_dir.parent().unwrap_or(plugin_dir);
    if !staged.root.starts_with(staging_root)
        && !fs::canonicalize(staging_root)
            .map(|path| staged.root.starts_with(path))
            .unwrap_or(false)
    {
        // The rename that commits a package cannot cross filesystems. Staging
        // is created in the root the uploader chose, and `install_staged`
        // derives that same root from this tree, so reaching here means a
        // caller handed over a tree from somewhere else: refuse it rather than
        // copy a package across volumes.
        return Err(Problem::Invalid.error(format!(
            "staged tree {} is not inside the plugin root {}",
            staged.root.display(),
            staging_root.display()
        )));
    }
    let version_dir = plugin_dir.join(&staged.manifest.version);
    remove_locked(&version_dir).map_err(|error| {
        Problem::Internal.error(format!("remove {}: {}", version_dir.display(), error))
    })?;
    fs::rename(&staged.root, &version_dir).map_err(|error| {
        Problem::Internal.error(format!(
            "rename {} -> {}: {}",
            staged.root.display(),
            version_dir.display(),
            error
        ))
    })?;
    write_current(plugin_dir, &staged.manifest.version)?;
    let enabled_marker = plugin_dir.join("enabled");
    let enabled = if was_installed {
        enabled_marker.exists()
    } else {
        false
    };
    Ok((version_dir, enabled))
}

fn copy_config_staged(
    manifest: &package::Manifest,
    plugin_dir: &Path,
    version_dir: &Path,
) -> Result<(), ProblemError> {
    let template_path = manifest.config.as_deref().unwrap_or("config/config");
    let template_path = version_dir.join(template_path);
    let template = match fs::read(&template_path) {
        Ok(data) => data,
        Err(_) => return Ok(()),
    };
    let target = plugin_dir.join("config");
    let hash_path = plugin_dir.join("config.template.sha256");
    let hash = package::hex_sha256(&template);
    if !target.exists() {
        write_config(&target, &template)?;
        write_hash(&hash_path, &hash)?;
        return Ok(());
    }
    let stored = fs::read_to_string(&hash_path)
        .ok()
        .map(|value| value.trim().to_string());
    match stored {
        None => write_hash(&hash_path, &hash)?,
        Some(stored) if stored != hash => {
            write_config(&plugin_dir.join("config.new"), &template)?;
            write_hash(&hash_path, &hash)?;
            info!(
                "plugin {}: template changed; wrote config.new",
                manifest.id()
            );
        }
        Some(_) => {}
    }
    Ok(())
}

fn run_post_install_manifest(
    manifest: &package::Manifest,
    id: &str,
    version_dir: &Path,
    service: &Service,
    hooks: &mut dyn Hooks,
) -> Result<(), ProblemError> {
    run_post_install_actions(manifest, id, version_dir, service, hooks)
}

fn run_post_install(
    package: &Package,
    id: &str,
    version_dir: &Path,
    service: &Service,
    hooks: &mut dyn Hooks,
) -> Result<(), ProblemError> {
    run_post_install_actions(&package.manifest, id, version_dir, service, hooks)
}

fn run_post_install_actions(
    manifest: &package::Manifest,
    id: &str,
    version_dir: &Path,
    service: &Service,
    hooks: &mut dyn Hooks,
) -> Result<(), ProblemError> {
    let actions = manifest
        .post_install_actions()
        .map_err(|error| Problem::Invalid.error(error))?;
    if actions.is_empty() {
        return Ok(());
    }
    hooks.begin_post_install(service)?;
    let result = (|| -> Result<(), ProblemError> {
        for action in actions {
            match action {
                PostInstallActionKind::Script(path) => {
                    hooks
                        .run(&HookSpec {
                            id,
                            version: &manifest.version,
                            action: "post-install",
                            version_dir,
                            path: &path,
                            timeout_ms: TIMEOUT_MS,
                        })
                        .map_err(|error| {
                            ProblemError::new(
                                error.problem,
                                format!("post-install hook failed: {}", error),
                            )
                        })?;
                }
                PostInstallActionKind::Call { call, arguments } => {
                    hooks
                        .call(&PostInstallCall {
                            capability: &call,
                            arguments: &arguments,
                        })
                        .map_err(|error| {
                            ProblemError::new(
                                error.problem,
                                format!("post-install call {} failed: {}", call, error),
                            )
                        })?;
                }
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(abort) = hooks.abort_post_install(id) {
            warn!("plugin {}: post-install abort failed: {}", id, abort);
        }
        return Err(error);
    }
    Ok(())
}

/// Remove stale staging directories. Called once at daemon startup.
///
/// A crash can leave a `.staging-*` tree in any plugin root: staging lives in
/// the root it will be renamed into (ADR-0030), so every root is swept.
pub fn cleanup_staging(paths: &Paths) {
    for root in &paths.plugin_roots {
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            if name.to_string_lossy().starts_with(".staging-") {
                let _ = fs::remove_dir_all(entry.path());
                continue;
            }
            if !file_type.is_dir() {
                continue;
            }
            let Ok(children) = fs::read_dir(entry.path()) else {
                continue;
            };
            for child in children.flatten() {
                let name = child.file_name();
                if name.to_string_lossy().starts_with(".staging-") {
                    let _ = fs::remove_dir_all(child.path());
                }
            }
        }
    }
}

/// What an install rejection implies for its caller.
///
/// `keep-old` needs the new version next to the old one, so running out of
/// disk is recoverable: the daemon may stop the plugin and retry as `replace`.
/// The space plan decides that here, so no upper layer reads `detail` (#151).
#[derive(Debug)]
pub enum InstallFailure {
    /// There is no room for the new version beside the old one.
    OutOfSpace(ProblemError),
    /// Any other refusal.
    Refused(ProblemError),
}

impl InstallFailure {
    pub fn into_problem(self) -> ProblemError {
        match self {
            InstallFailure::OutOfSpace(error) | InstallFailure::Refused(error) => error,
        }
    }
}

impl From<ProblemError> for InstallFailure {
    fn from(error: ProblemError) -> InstallFailure {
        InstallFailure::Refused(error)
    }
}

/// 带精简组件下载器的 [`install_package`]。
#[allow(clippy::too_many_arguments)]
pub fn install_package_with(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
    package: &Package,
    strategy: Strategy,
    opt_in_hooks: bool,
    host_interpreter: Option<Interpreter>,
    requested_root: Option<&Path>,
    domain: Domain,
    hooks: &mut dyn Hooks,
    downloader: Option<&mut dyn crate::manage::ops::component::ComponentDownloader>,
    allow_insecure: bool,
) -> Result<Service, InstallFailure> {
    // The id and the reserved `svc` name are already rejected by
    // `parse_manifest`; a core service with the same id is refused by the
    // registry when the service is committed.
    let id = package.manifest.id().to_string();
    ensure_hooks_allowed(package, opt_in_hooks)?;
    // One id cannot be a plugin and a core at once (both sides checked before
    // anything is written).
    ensure_domain_available(paths, domain, &id)?;

    // Which root this lands on: an installed plugin keeps its recorded root, a
    // new one goes to the smallest volume that fits (ADR-0030), and a core goes
    // to `data/cores` (ADR-0050).
    let root = root::install_root(paths, domain, &id, requested_root, package.unpacked_size())?;
    let plugin_dir = root.join(&id);
    let installed = current_version_at(&plugin_dir);
    ensure_version_move(domain, &id, installed.as_deref(), &package.manifest.version)?;
    let was_installed = installed.is_some();
    let fetch = downloader.map(|downloader| crate::manage::ops::component::ComponentFetch {
        downloader,
        allow_insecure,
        opt_in_hooks,
    });
    let composite = CompositeTxn::prepare_package(paths, &plugin_dir, package, fetch)?;

    let result: Result<Service, InstallFailure> = match strategy {
        Strategy::KeepOld => install_keep_old(
            paths,
            limits,
            package,
            &id,
            &plugin_dir,
            was_installed,
            host_interpreter.as_ref(),
            hooks,
        ),
        Strategy::Replace => install_replace(
            paths,
            limits,
            package,
            &id,
            &plugin_dir,
            was_installed,
            host_interpreter.as_ref(),
            hooks,
        )
        .map_err(InstallFailure::from),
    };
    let result = composite.settle(result, paths, &plugin_dir);
    // The domain decides the kind, not the package: a core is host-managed, so
    // the registry must hold it as `Kind::Core` and the plugin list must never
    // show it (ADR-0050). The scan derives the same answer from the directory,
    // so a restart agrees with the install.
    let result = result.map(|mut service| {
        service.kind = if domain == Domain::Core {
            crate::kernel::registry::Kind::Core
        } else {
            crate::kernel::registry::Kind::Plugin
        };
        // A fresh system component is enabled on landing (the marker below is
        // the same fact on disk); the daemon starts it after the install.
        //
        // 全新的工具型包也要启用，原因不同：它没有自启可 arm，`enabled` 就是
        // 它的开关。落地即禁用会让“已安装”和“可调用”从第一秒起就不一致。
        if !was_installed && (domain == Domain::Core || service.is_tool_only()) {
            service.enabled = true;
        }
        service
    });
    record_location(paths, domain, &id, &plugin_dir, result.is_ok());
    // A core package has no start/stop surface (ADR-0050), so a fresh install
    // is enabled: the host must start it for flows and the console to use its
    // 能力。工具型包按同一个开关理由启用；受监督插件保留历史的
    // “安装不 arm 自启”规则。
    let enable_now = !was_installed
        && (domain == Domain::Core || result.as_ref().is_ok_and(|service| service.is_tool_only()));
    if enable_now {
        let marker = plugin_dir.join("enabled");
        if let Err(error) = fs::write(&marker, []) {
            return Err(InstallFailure::from(
                Problem::Internal.error(format!("enable system component {}: {}", id, error)),
            ));
        }
    }
    result
}

/// One id belongs to one domain: the registry has a single namespace, so a
/// package that landed in the wrong half would be loaded by the wrong scan and
/// collide on commit, after its files are already written.
///
/// The other domain is checked where it is authoritative: the plugin side
/// through the root index (`locations`, rebuilt by the scan at startup), the
/// core side by reading `<data>/cores/<id>/current` directly.
fn ensure_domain_available(paths: &Paths, domain: Domain, id: &str) -> Result<(), ProblemError> {
    match domain {
        Domain::Plugin => {
            if current_version_at(&paths.cores_dir.join(id)).is_some() {
                return Err(Problem::Conflict.error(format!(
                    "{} is a system component; a plugin cannot take its id",
                    id
                )));
            }
        }
        Domain::Core => {
            if current_version(paths, id).is_some() {
                return Err(Problem::Conflict.error(format!(
                    "{} is an installed plugin; a system component cannot take its id",
                    id
                )));
            }
        }
    }
    Ok(())
}

/// Whether this domain accepts moving from `installed` to `incoming` (#621).
///
/// A plugin may be rolled back by installing an older version; a core is
/// upgrade-only, so a stale store row cannot downgrade host code.
fn ensure_version_move(
    domain: Domain,
    id: &str,
    installed: Option<&str>,
    incoming: &str,
) -> Result<(), ProblemError> {
    if domain.allows_downgrade() {
        return Ok(());
    }
    let Some(installed) = installed else {
        return Ok(());
    };
    if crate::manage::check::plugin::compare_versions(incoming, installed)
        == std::cmp::Ordering::Less
    {
        return Err(Problem::Conflict.error(format!(
            "system component {} {} is installed; {} is older and cannot replace it",
            id, installed, incoming
        )));
    }
    Ok(())
}

/// Remember which root holds this plugin, so uninstall, export and config
/// keep finding it after a restart (ADR-0030).
///
/// A written install without a written record is still usable: the next scan
/// rebuilds the index from the roots. So a failed write is a warning, not a
/// failed install — the files are already committed at this point.
///
/// A core is deliberately not recorded: `<data>/cores` is not a plugin root, and
/// the root index is what uninstall and export read to find plugins to remove
/// or package (ADR-0050).
fn record_location(paths: &Paths, domain: Domain, id: &str, plugin_dir: &Path, installed: bool) {
    if !installed || !domain.records_location() {
        return;
    }
    let Some(root) = plugin_dir.parent() else {
        return;
    };
    if let Err(error) = crate::platform::locations::record(paths, id, root) {
        warn!(
            "plugin {}: installed, but cannot record its root {}: {}",
            id,
            root.display(),
            error
        );
    }
}

fn write_version(
    package: &Package,
    plugin_dir: &Path,
    was_installed: bool,
) -> Result<(PathBuf, bool), ProblemError> {
    let temp = plugin_dir.join(format!(
        "{}.tmp.{}",
        package.manifest.version,
        std::process::id()
    ));
    if temp.exists() {
        fs::remove_dir_all(&temp).map_err(|error| {
            Problem::Internal.error(format!("remove {}: {}", temp.display(), error))
        })?;
    }
    if let Err(error) = package.write_to(&temp) {
        let _ = fs::remove_dir_all(&temp);
        return Err(error);
    }

    let version_dir = plugin_dir.join(&package.manifest.version);
    remove_locked(&version_dir).map_err(|error| {
        Problem::Internal.error(format!("remove {}: {}", version_dir.display(), error))
    })?;
    fs::rename(&temp, &version_dir).map_err(|error| {
        Problem::Internal.error(format!("rename {}: {}", version_dir.display(), error))
    })?;

    write_current(plugin_dir, &package.manifest.version)?;

    let enabled_marker = plugin_dir.join("enabled");
    // A fresh install starts disabled: installing a package must not silently
    // arm an autostart. The operator turns it on with `svc enable <id>` (or
    // `plugin enable <id>`); an upgrade keeps whatever the marker already says.
    let enabled = if was_installed {
        enabled_marker.exists()
    } else {
        false
    };
    Ok((version_dir, enabled))
}

fn write_current(plugin_dir: &Path, version: &str) -> Result<(), ProblemError> {
    let path = plugin_dir.join("current");
    fs::write(&path, version)
        .map_err(|error| Problem::Internal.error(format!("write {}: {}", path.display(), error)))
}

fn copy_config(package: &Package, plugin_dir: &Path) -> Result<(), ProblemError> {
    let Some(template) = package.config_template() else {
        return Ok(());
    };
    let target = plugin_dir.join("config");
    let hash_path = plugin_dir.join("config.template.sha256");
    let hash = package::hex_sha256(&template.data);
    if !target.exists() {
        write_config(&target, &template.data)?;
        write_hash(&hash_path, &hash)?;
        return Ok(());
    }
    let stored = fs::read_to_string(&hash_path)
        .ok()
        .map(|value| value.trim().to_string());
    match stored {
        None => write_hash(&hash_path, &hash)?,
        Some(stored) if stored != hash => {
            write_config(&plugin_dir.join("config.new"), &template.data)?;
            write_hash(&hash_path, &hash)?;
            info!(
                "plugin {}: template changed; wrote config.new",
                package.manifest.id()
            );
        }
        Some(_) => {}
    }
    Ok(())
}

struct ConfigSnapshot {
    config: Option<Vec<u8>>,
    template_hash: Option<Vec<u8>>,
    config_new: Option<Vec<u8>>,
}

impl ConfigSnapshot {
    fn capture(plugin_dir: &Path) -> Self {
        Self {
            config: fs::read(plugin_dir.join("config")).ok(),
            template_hash: fs::read(plugin_dir.join("config.template.sha256")).ok(),
            config_new: fs::read(plugin_dir.join("config.new")).ok(),
        }
    }

    fn restore(&self, plugin_dir: &Path) -> Vec<String> {
        let mut errors = Vec::new();
        for (path, content, config) in [
            (plugin_dir.join("config"), &self.config, true),
            (
                plugin_dir.join("config.template.sha256"),
                &self.template_hash,
                false,
            ),
            (plugin_dir.join("config.new"), &self.config_new, false),
        ] {
            if let Err(error) = restore_file(&path, content, config) {
                errors.push(error.detail().to_string());
            }
        }
        errors
    }
}

fn restore_file(path: &Path, content: &Option<Vec<u8>>, config: bool) -> Result<(), ProblemError> {
    match content {
        Some(bytes) if config => write_config(path, bytes),
        Some(bytes) => fs::write(path, bytes).map_err(|error| {
            Problem::Internal.error(format!("write {}: {}", path.display(), error))
        }),
        None => match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => {
                Err(Problem::Internal.error(format!("remove {}: {}", path.display(), error)))
            }
        },
    }
}

pub fn root_required() -> Result<(), ProblemError> {
    if crate::platform::is_privileged() || crate::platform::paths::user_mode() {
        Ok(())
    } else {
        Err(Problem::Internal.error("root / Administrator is required"))
    }
}

#[cfg(test)]
mod tests {
    struct NoHooks;

    impl crate::kernel::hook::Hooks for NoHooks {
        fn run(&mut self, _spec: &crate::kernel::hook::HookSpec<'_>) -> Result<(), ProblemError> {
            Ok(())
        }
    }

    use super::*;
    use crate::manage::check::plugin::Strategy;
    use crate::manage::model::layout::current_version;
    use crate::manage::model::manifest::Package;
    use crate::platform::paths::Paths;

    /// An in-memory package with one payload file, enough for the layout
    /// strategies to run without a daemon.
    fn layout_package(name: &str, version: &str) -> Package {
        let exec = crate::manage::test_support::native_payload();
        let manifest_json = serde_json::json!({
            "schema": 1,
            "id": name,
            "name": name,
            "version": version,
            "desc": "layout test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/demo"},
            "files": [{
                "path": "payload/bin/demo",
                "size": exec.len(),
                "sha256": package::hex_sha256(&exec),
                "mode": 493
            }]
        });
        let manifest_bytes = serde_json::to_vec(&manifest_json).expect("manifest json");
        let manifest = package::parse_manifest(&manifest_bytes).expect("manifest");
        Package {
            manifest,
            manifest_bytes,
            signature_bytes: Vec::new(),
            files: vec![package::FileData {
                path: "payload/bin/demo".into(),
                data: exec,
                mode: 0o755,
            }],
            archive_sha256: None,
        }
    }

    /// The daemon's keep-old fallback reads this signal, never the detail text.
    #[test]
    fn an_install_failure_keeps_its_retry_signal_and_its_category() {
        let refused: InstallFailure = Problem::Conflict.error("reserved").into();
        assert!(matches!(refused, InstallFailure::Refused(_)));
        assert_eq!(refused.into_problem().problem, Problem::Conflict);

        let full = InstallFailure::OutOfSpace(Problem::Internal.error("not enough space"));
        assert!(matches!(full, InstallFailure::OutOfSpace(_)));
        assert_eq!(full.into_problem().problem, Problem::Internal);
    }

    #[test]
    fn install_package_writes_the_identity_marker_with_the_archive_hash() {
        let root = crate::platform::test_support::temp_dir().join(format!(
            "svcd-plugin-marker-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let paths = Paths::under(&root);
        let mut package = layout_package("marker-demo", "1.0.0");
        let sha = "ab".repeat(32);
        package.archive_sha256 = Some(sha.clone());
        install_package(
            &paths,
            &crate::platform::limits::test_default(),
            &package,
            Strategy::Replace,
            false,
            None,
            None,
            Domain::Plugin,
            &mut NoHooks,
        )
        .expect("install");
        let marker = paths
            .default_plugin_root()
            .join("marker-demo/1.0.0/component-identity.json");
        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&marker).expect("marker")).expect("marker json");
        assert_eq!(value["id"], "marker-demo");
        assert_eq!(value["sha256"], sha);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn keep_old_keeps_both_versions_and_replace_drops_the_old_one() {
        let root = crate::platform::test_support::temp_dir().join(format!(
            "svcd-plugin-layout-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let paths = Paths::under(&root);

        install_package(
            &paths,
            &crate::platform::limits::test_default(),
            &layout_package("layout-demo", "1.0.0"),
            Strategy::KeepOld,
            false,
            None,
            None,
            Domain::Plugin,
            &mut NoHooks,
        )
        .expect("first install");
        install_package(
            &paths,
            &crate::platform::limits::test_default(),
            &layout_package("layout-demo", "1.1.0"),
            Strategy::KeepOld,
            false,
            None,
            None,
            Domain::Plugin,
            &mut NoHooks,
        )
        .expect("keep-old install");

        let directory = paths.default_plugin_root().join("layout-demo");
        assert!(directory.join("1.0.0").is_dir());
        assert!(directory.join("1.1.0").is_dir());
        assert_eq!(
            current_version(&paths, "layout-demo").as_deref(),
            Some("1.1.0")
        );
        assert!(directory.join("current").is_file());

        // A plugin keeps its own state in `<plugin dir>/data` (a dropbear host key,
        // a hysteria certificate, a geo database): an upgrade must not take it away.
        std::fs::create_dir_all(directory.join("data")).expect("data dir");
        std::fs::write(directory.join("data").join("host_key"), b"key").expect("data file");

        install_package(
            &paths,
            &crate::platform::limits::test_default(),
            &layout_package("layout-demo", "1.1.0"),
            Strategy::Replace,
            false,
            None,
            None,
            Domain::Plugin,
            &mut NoHooks,
        )
        .expect("replace install");
        assert!(
            !directory.join("1.0.0").exists(),
            "replace keeps only the new version"
        );
        assert!(directory.join("1.1.0").is_dir());
        assert!(
            directory.join("data").join("host_key").is_file(),
            "replace must keep the plugin's data directory"
        );
        assert_eq!(
            current_version(&paths, "layout-demo").as_deref(),
            Some("1.1.0")
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}
