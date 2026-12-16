//! 复合应用包的安装事务、升级清理与引用计数（#955）。
//!
//! 一次安装先准备需要落盘的东西（缺失的组件载荷进共享存储、应用 flow 写进
//! flow store、默认关闭触发器），主插件落盘成功后再提交清理；任何一步失败
//! 都回滚本次新建的载荷、flow 文件与临时目录。卸载后按引用计数删除不再被
//! 任何主插件依赖且不是独立安装的组件载荷与实例目录。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage as package;
use crate::manage::model::component::{
    component_payload_dir, components_root, short_hash, ComponentIdentity, ComponentRef,
    COMPONENT_PAYLOAD_PREFIX,
};
use crate::manage::model::layout::current_version_at;
use crate::manage::model::manifest::FileData;
use crate::manage::ops::component::flows::{self, AppFlowOwner};
use crate::manage::ops::component::payload::{
    existing_component_dir, install_component_payload, read_identity_marker,
};
use crate::manage::ops::scan::read_manifest;
use crate::platform::paths::Paths;

/// 主插件安装过程中需要回滚/收尾的复合资源。
#[derive(Debug, Default)]
pub struct CompositeInstall {
    created_payloads: Vec<(ComponentIdentity, PathBuf)>,
    temp_dirs: Vec<PathBuf>,
    backups: Vec<(PathBuf, Option<Vec<u8>>)>,
    stale_flows: Vec<String>,
    stale_deps: Vec<String>,
}

impl CompositeInstall {
    /// 安装事务成功：删旧 flow 与旧依赖的私有配置，再清理无引用载荷。
    pub fn commit(self, paths: &Paths, plugin_dir: &Path) {
        for id in self.stale_flows {
            if let Err(error) = flows::remove_flow(paths, &id) {
                warn!("flow {id} stale cleanup after install: {}", error.detail());
            }
        }
        for dep in self.stale_deps {
            if !crate::kernel::registry::valid_id(&dep) {
                continue;
            }
            let dir = plugin_dir.join("components").join(&dep);
            if dir.exists() {
                if let Err(error) = fs::remove_dir_all(&dir) {
                    warn!(
                        "app {} stale component config {}: {}",
                        plugin_dir.display(),
                        dep,
                        error
                    );
                }
            }
        }
        for dir in self.temp_dirs {
            let _ = fs::remove_dir_all(dir);
        }
        prune_unreferenced_components(paths);
    }

    /// 安装失败（或准备阶段失败）：恢复被改动的 flow 文件，删掉本次新建的
    /// 共享载荷（只在没有其他引用者时）与临时目录。
    pub fn rollback(self, paths: &Paths) {
        for (path, previous) in self.backups.into_iter().rev() {
            match previous {
                Some(bytes) => {
                    if let Err(error) = fs::write(&path, bytes) {
                        warn!(
                            "component install rollback: restore {}: {}",
                            path.display(),
                            error
                        );
                    }
                }
                None => {
                    let _ = fs::remove_file(&path);
                }
            }
        }
        for dir in self.temp_dirs {
            let _ = fs::remove_dir_all(dir);
        }
        for (identity, dir) in self.created_payloads {
            if identity_referenced(paths, &identity) {
                continue;
            }
            if dir.exists() && remove_dir_retry(&dir).is_ok() {
                // 同时清掉这次新建的空 `<id>/<version>` 父目录。
                if let Some(version_dir) = dir.parent() {
                    let _ = fs::remove_dir(version_dir);
                    if let Some(id_dir) = version_dir.parent() {
                        let _ = fs::remove_dir(id_dir);
                    }
                }
            }
        }
    }
}

enum PayloadSource<'a> {
    Files(&'a [FileData]),
    Dir(&'a Path),
}

/// 为内存里的 `Package` 准备复合安装事务；非复合包返回 None。
pub fn begin_package(
    paths: &Paths,
    plugin_dir: &Path,
    package: &package::Package,
) -> Result<Option<CompositeInstall>, ProblemError> {
    if !package.manifest.is_composite() {
        return Ok(None);
    }
    begin(
        paths,
        plugin_dir,
        &package.manifest,
        PayloadSource::Files(&package.files),
    )
}

/// 为已解包的 `StagedPackage` 准备复合安装事务；非复合包返回 None。
pub fn begin_staged(
    paths: &Paths,
    plugin_dir: &Path,
    staged: &package::StagedPackage,
) -> Result<Option<CompositeInstall>, ProblemError> {
    if !staged.manifest.is_composite() {
        return Ok(None);
    }
    begin(
        paths,
        plugin_dir,
        &staged.manifest,
        PayloadSource::Dir(&staged.root),
    )
}

fn begin(
    paths: &Paths,
    plugin_dir: &Path,
    manifest: &package::Manifest,
    source: PayloadSource<'_>,
) -> Result<Option<CompositeInstall>, ProblemError> {
    let mut tx = CompositeInstall::default();
    let prepared = (|| -> Result<(), ProblemError> {
        let old_manifest = read_old_manifest(plugin_dir);
        let old_flow_ids: BTreeSet<String> = old_manifest
            .as_ref()
            .map(|old| {
                flows::manifest_flows(old)
                    .map(|items| items.into_iter().map(|(id, _)| id).collect())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let owners = flows::app_flow_owners(paths);

        prepare_payloads(paths, manifest, &source, &mut tx)?;
        prepare_flows(paths, manifest, &old_flow_ids, &owners, &mut tx)?;

        let old_deps: BTreeSet<String> = old_manifest
            .as_ref()
            .map(|old| old.components.iter().map(|c| c.id.clone()).collect())
            .unwrap_or_default();
        let new_deps: BTreeSet<String> = manifest.components.iter().map(|c| c.id.clone()).collect();
        tx.stale_deps = old_deps.difference(&new_deps).cloned().collect();
        Ok(())
    })();
    match prepared {
        Ok(()) => Ok(Some(tx)),
        Err(error) => {
            tx.rollback(paths);
            Err(error)
        }
    }
}

fn read_old_manifest(plugin_dir: &Path) -> Option<package::Manifest> {
    let version = current_version_at(plugin_dir)?;
    read_manifest(&plugin_dir.join(version)).ok()
}

fn prepare_payloads(
    paths: &Paths,
    manifest: &package::Manifest,
    source: &PayloadSource<'_>,
    tx: &mut CompositeInstall,
) -> Result<(), ProblemError> {
    for reference in &manifest.components {
        let identity = ComponentIdentity::from_ref(reference);
        identity.validate()?;
        if reference.platform != crate::platform::target() {
            return Err(Problem::UnsupportedPlatform.error(format!(
                "component {} is for {}, host {}",
                reference.id,
                reference.platform,
                crate::platform::target()
            )));
        }
        if existing_component_dir(paths, &identity).is_some() {
            continue;
        }
        let relative = reference
            .path
            .clone()
            .unwrap_or_else(|| component_payload_dir(&reference.id));
        if !relative.starts_with(COMPONENT_PAYLOAD_PREFIX) {
            return Err(Problem::Invalid.error(format!(
                "component payload path must be under {COMPONENT_PAYLOAD_PREFIX}: {relative}"
            )));
        }
        crate::kernel::layout::check_path(&relative).map_err(|error| {
            Problem::Invalid.error(format!(
                "component {} payload path: {}",
                reference.id,
                error.detail()
            ))
        })?;
        let dir = match source {
            PayloadSource::Dir(root) => {
                let dir = root.join(&relative);
                if !dir.join("manifest.json").is_file() {
                    return Err(missing_payload_error(reference));
                }
                dir
            }
            PayloadSource::Files(files) => {
                let dir = materialize_payload(paths, &relative, files, tx)
                    .map_err(|error| missing_payload_error_with(reference, error.detail()))?;
                dir
            }
        };
        let (installed, created) = install_component_payload(paths, &identity, &dir)?;
        if created {
            tx.created_payloads.push((identity.clone(), installed));
        }
        if matches!(source, PayloadSource::Files(_)) {
            // 临时目录等成功后统一清，回滚时同样会清。
            tx.temp_dirs.push(dir);
        }
    }
    Ok(())
}

fn missing_payload_error(reference: &ComponentRef) -> ProblemError {
    missing_payload_error_with(reference, "the package has no embedded component payload")
}

fn missing_payload_error_with(reference: &ComponentRef, detail: &str) -> ProblemError {
    Problem::Invalid.error(format!(
        "component {} {} is not installed and its payload is missing ({detail}); install the full package or install the component first",
        reference.id, reference.version
    ))
}

fn materialize_payload(
    paths: &Paths,
    relative: &str,
    files: &[FileData],
    tx: &mut CompositeInstall,
) -> Result<PathBuf, ProblemError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let prefix = format!("{relative}/");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let root = components_root(paths).join(".tmp");
    fs::create_dir_all(&root).map_err(|error| {
        Problem::Internal.error(format!("create {}: {}", root.display(), error))
    })?;
    let dir = root.join(format!(
        "component-{}-{}-{}",
        std::process::id(),
        nanos,
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    tx.temp_dirs.push(dir.clone());
    let result = (|| -> Result<(), ProblemError> {
        for file in files {
            let Some(rest) = file.path.strip_prefix(&prefix) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let target = dir.join(rest);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|error| {
                    Problem::Internal.error(format!("create {}: {}", parent.display(), error))
                })?;
            }
            fs::write(&target, &file.data).map_err(|error| {
                Problem::Internal.error(format!("write {}: {}", target.display(), error))
            })?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&target, fs::Permissions::from_mode(file.mode & 0o777))
                    .map_err(|error| {
                        Problem::Internal.error(format!("chmod {}: {}", target.display(), error))
                    })?;
            }
        }
        if !dir.join("manifest.json").is_file() {
            return Err(Problem::Internal.error("embedded component has no manifest"));
        }
        Ok(())
    })();
    result.map(|()| dir)
}

fn prepare_flows(
    paths: &Paths,
    manifest: &package::Manifest,
    old_flow_ids: &BTreeSet<String>,
    owners: &BTreeMap<String, AppFlowOwner>,
    tx: &mut CompositeInstall,
) -> Result<(), ProblemError> {
    let app_id = manifest.id();
    let new_flows = flows::manifest_flows(manifest)?;
    let new_ids: BTreeSet<String> = new_flows.iter().map(|(id, _)| id.clone()).collect();
    for (id, _) in &new_flows {
        if let Some(owner) = owners.get(id) {
            if owner.app != app_id {
                return Err(Problem::Conflict.error(format!(
                    "flow id {id} is already owned by app {}",
                    owner.app
                )));
            }
        }
        if flows::flow_path(paths, id).exists() && !old_flow_ids.contains(id) {
            if !owners.contains_key(id) {
                return Err(Problem::Conflict.error(format!(
                    "flow id {id} already exists; choose another flow name in the app"
                )));
            }
        }
    }
    for (id, value) in &new_flows {
        let definition = flows::flow_path(paths, id);
        let config = flows::config_path(paths, id);
        backup_file(&mut tx.backups, &definition)?;
        backup_file(&mut tx.backups, &config)?;
        flows::write_flow(paths, id, value)?;
        if !config.exists() {
            flows::write_default_config(paths, id)?;
        }
    }
    tx.stale_flows = old_flow_ids
        .difference(&new_ids)
        .cloned()
        .collect::<Vec<_>>();
    Ok(())
}

fn backup_file(
    backups: &mut Vec<(PathBuf, Option<Vec<u8>>)>,
    path: &Path,
) -> Result<(), ProblemError> {
    if backups.iter().any(|(existing, _)| existing == path) {
        return Ok(());
    }
    let previous = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(Problem::Internal.error(format!(
                "read {} before install: {}",
                path.display(),
                error
            )))
        }
    };
    backups.push((path.to_path_buf(), previous));
    Ok(())
}

/// 卸载清理：删应用自己的 flow 定义/配置，按引用计数清共享载荷与实例目录。
pub fn cleanup_uninstalled(paths: &Paths, manifest: Option<&package::Manifest>) {
    if let Some(manifest) = manifest {
        if let Ok(flows) = flows::manifest_flows(manifest) {
            for (id, _) in flows {
                if let Err(error) = flows::remove_flow(paths, &id) {
                    warn!(
                        "plugin {}: uninstall could not remove flow {}: {}",
                        manifest.id(),
                        id,
                        error.detail()
                    );
                }
            }
        }
    }
    prune_unreferenced_components(paths);
}

/// 独立安装的插件仍被哪些复合应用依赖（同安装身份；没有身份标记时按 id）。
pub fn standalone_dependents(paths: &Paths, plugin_id: &str) -> Vec<String> {
    let Some(directory) = crate::manage::model::layout::package_dir(paths, plugin_id) else {
        return Vec::new();
    };
    let Some(version) = current_version_at(&directory) else {
        return Vec::new();
    };
    let version_dir = directory.join(version);
    if read_manifest(&version_dir)
        .map(|manifest| manifest.is_composite())
        .unwrap_or(false)
    {
        return Vec::new();
    }
    let marker = read_identity_marker(&version_dir);
    let mut dependents = BTreeSet::new();
    for (app_id, manifest) in installed_apps(paths) {
        let matched = manifest.components.iter().any(|reference| match &marker {
            Some(identity) => ComponentIdentity::from_ref(reference) == *identity,
            None => reference.id == plugin_id,
        });
        if matched {
            dependents.insert(app_id);
        }
    }
    dependents.into_iter().collect()
}

/// 已安装的复合应用包（当前版本 manifest）。
fn installed_apps(paths: &Paths) -> Vec<(String, package::Manifest)> {
    let mut apps = Vec::new();
    let discovery = crate::platform::locations::discover(&paths.plugin_roots);
    for entry in &discovery.found {
        let directory = entry.root.join(&entry.id);
        let Some(version) = current_version_at(&directory) else {
            continue;
        };
        let Ok(manifest) = read_manifest(&directory.join(version)) else {
            continue;
        };
        if manifest.is_composite() {
            apps.push((entry.id.clone(), manifest));
        }
    }
    apps
}

fn referenced_identities(paths: &Paths) -> BTreeSet<ComponentIdentity> {
    let mut referenced = BTreeSet::new();
    let discovery = crate::platform::locations::discover(&paths.plugin_roots);
    for entry in &discovery.found {
        let directory = entry.root.join(&entry.id);
        let Some(version) = current_version_at(&directory) else {
            continue;
        };
        let version_dir = directory.join(version);
        let Ok(manifest) = read_manifest(&version_dir) else {
            continue;
        };
        if manifest.is_composite() {
            for reference in &manifest.components {
                referenced.insert(ComponentIdentity::from_ref(reference));
            }
        } else if let Some(identity) = read_identity_marker(&version_dir) {
            referenced.insert(identity);
        }
    }
    referenced
}

fn identity_referenced(paths: &Paths, identity: &ComponentIdentity) -> bool {
    referenced_identities(paths).contains(identity)
}

/// 按引用计数清理共享组件载荷与实例目录：只保留仍被某个主插件依赖、或与
/// 独立安装同身份的载荷。Windows 上刚停进程时目录句柄可能晚一点释放，短暂重试。
pub fn prune_unreferenced_components(paths: &Paths) {
    // 某个插件根卷暂时不在时，装在它上面的应用 manifest 读不到；此时删除
    // 共享载荷可能误伤仍被那些应用引用的版本，宁可等卷回来再回收。
    if paths
        .plugin_roots
        .iter()
        .any(|root| !crate::platform::locations::available(root))
    {
        warn!("component payload prune skipped: a plugin root is unavailable");
        return;
    }
    let referenced = referenced_identities(paths);
    let root = components_root(paths);
    let installs = root.join("installs");
    if let Ok(entries) = fs::read_dir(&installs) {
        for id_entry in entries.flatten() {
            let versions = match fs::read_dir(id_entry.path()) {
                Ok(versions) => versions,
                Err(_) => continue,
            };
            for version_entry in versions.flatten() {
                let hashes = match fs::read_dir(version_entry.path()) {
                    Ok(hashes) => hashes,
                    Err(_) => continue,
                };
                let mut kept = false;
                for hash_entry in hashes.flatten() {
                    let dir = hash_entry.path();
                    if !dir.is_dir() {
                        continue;
                    }
                    let active = read_identity_marker(&dir)
                        .is_some_and(|identity| referenced.contains(&identity));
                    if active {
                        kept = true;
                    } else if let Err(error) = remove_dir_retry(&dir) {
                        kept = true;
                        warn!("component payload {}: {}", dir.display(), error.detail());
                    }
                }
                if !kept {
                    let _ = fs::remove_dir(version_entry.path());
                }
            }
            let _ = fs::remove_dir(id_entry.path());
        }
    }
    let instance_shorts: BTreeSet<(String, String, String)> = referenced
        .iter()
        .map(|identity| {
            (
                identity.id.clone(),
                identity.version.clone(),
                short_hash(&identity.sha256),
            )
        })
        .collect();
    prune_instances(&root.join("instances"), &instance_shorts);
}

/// 实例目录只对仍被引用的身份有意义；删掉不再有引用者的身份目录。
fn prune_instances(instances: &Path, referenced_shorts: &BTreeSet<(String, String, String)>) {
    let Ok(entries) = fs::read_dir(instances) else {
        return;
    };
    for id_entry in entries.flatten() {
        let id = id_entry.file_name().to_string_lossy().to_string();
        let Ok(versions) = fs::read_dir(id_entry.path()) else {
            continue;
        };
        let mut id_kept = false;
        for version_entry in versions.flatten() {
            let version = version_entry.file_name().to_string_lossy().to_string();
            let Ok(hashes) = fs::read_dir(version_entry.path()) else {
                continue;
            };
            let mut version_kept = false;
            for hash_entry in hashes.flatten() {
                let dir = hash_entry.path();
                if !dir.is_dir() {
                    continue;
                }
                let short = hash_entry.file_name().to_string_lossy().to_string();
                if referenced_shorts.contains(&(id.clone(), version.clone(), short)) {
                    version_kept = true;
                    id_kept = true;
                } else {
                    let _ = remove_dir_retry(&dir);
                }
            }
            if !version_kept {
                let _ = fs::remove_dir(version_entry.path());
            }
        }
        if !id_kept {
            let _ = fs::remove_dir(id_entry.path());
        }
    }
}

fn remove_dir_retry(dir: &Path) -> Result<(), ProblemError> {
    for attempt in 0..5 {
        match fs::remove_dir_all(dir) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) if attempt == 4 => {
                return Err(Problem::Internal.error(format!("remove {}: {}", dir.display(), error)))
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
    Ok(())
}
