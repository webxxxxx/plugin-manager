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

use super::download::{combine_component_errors, verify_downloaded_component, ComponentFetch};

/// 主插件安装过程中需要回滚/收尾的复合资源。
#[derive(Debug, Default)]
pub struct CompositeInstall {
    created_payloads: Vec<(ComponentIdentity, PathBuf)>,
    temp_dirs: Vec<PathBuf>,
    temp_files: Vec<PathBuf>,
    stale_deps: Vec<String>,
    #[cfg(feature = "flow")]
    flow: Option<crate::flow::app::AppFlowInstall>,
}

impl CompositeInstall {
    /// 安装事务成功：提交应用 flow 变更、删旧依赖的私有配置，再清理无引用载荷。
    pub fn commit(self, paths: &Paths, plugin_dir: &Path) {
        #[cfg(feature = "flow")]
        if let Some(flow) = self.flow {
            flow.commit(&paths.flows_dir);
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
        for file in self.temp_files {
            let _ = fs::remove_file(file);
        }
        prune_unreferenced_components(paths);
    }

    /// 安装失败（或准备阶段失败）：恢复被改动的 flow 文件，删掉本次新建的
    /// 共享载荷（只在没有其他引用者时）与临时目录。
    pub fn rollback(self, paths: &Paths) {
        #[cfg(feature = "flow")]
        if let Some(flow) = self.flow {
            flow.rollback();
        }
        for dir in self.temp_dirs {
            let _ = fs::remove_dir_all(dir);
        }
        for file in self.temp_files {
            let _ = fs::remove_file(file);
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
pub fn begin_package_with(
    paths: &Paths,
    plugin_dir: &Path,
    package: &package::Package,
    fetch: Option<ComponentFetch<'_>>,
) -> Result<Option<CompositeInstall>, ProblemError> {
    if !package.manifest.is_composite() {
        return Ok(None);
    }
    begin(
        paths,
        plugin_dir,
        &package.manifest,
        PayloadSource::Files(&package.files),
        fetch,
    )
}

/// 为已解包的 `StagedPackage` 准备复合安装事务；非复合包返回 None。
pub fn begin_staged_with(
    paths: &Paths,
    plugin_dir: &Path,
    staged: &package::StagedPackage,
    fetch: Option<ComponentFetch<'_>>,
) -> Result<Option<CompositeInstall>, ProblemError> {
    if !staged.manifest.is_composite() {
        return Ok(None);
    }
    begin(
        paths,
        plugin_dir,
        &staged.manifest,
        PayloadSource::Dir(&staged.root),
        fetch,
    )
}

fn begin(
    paths: &Paths,
    plugin_dir: &Path,
    manifest: &package::Manifest,
    source: PayloadSource<'_>,
    fetch: Option<ComponentFetch<'_>>,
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

        prepare_payloads(paths, manifest, &source, fetch, &mut tx)?;
        let flow = prepare_flows(paths, manifest, &old_flow_ids, &owners)?;
        #[cfg(feature = "flow")]
        {
            tx.flow = flow;
        }
        #[cfg(not(feature = "flow"))]
        let _ = flow;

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
    mut fetch: Option<ComponentFetch<'_>>,
    tx: &mut CompositeInstall,
) -> Result<(), ProblemError> {
    let mut failures = Vec::new();
    for reference in &manifest.components {
        let identity = ComponentIdentity::from_ref(reference);
        if let Err(error) = identity.validate() {
            failures.push(component_failure(reference, error));
            continue;
        }
        if reference.platform != crate::platform::target() {
            failures.push(Problem::UnsupportedPlatform.error(format!(
                "component {} is for {}, host {}",
                reference.id,
                reference.platform,
                crate::platform::target()
            )));
            continue;
        }
        if existing_component_dir(paths, &identity).is_some() {
            continue;
        }
        let relative = reference
            .path
            .clone()
            .unwrap_or_else(|| component_payload_dir(&reference.id));
        if !relative.starts_with(COMPONENT_PAYLOAD_PREFIX) {
            failures.push(Problem::Invalid.error(format!(
                "component payload path must be under {COMPONENT_PAYLOAD_PREFIX}: {relative}"
            )));
            continue;
        }
        if let Err(error) = crate::kernel::layout::check_path(&relative) {
            failures.push(Problem::Invalid.error(format!(
                "component {} payload path: {}",
                reference.id,
                error.detail()
            )));
            continue;
        }
        let dir = match embedded_payload(paths, &relative, reference, source, tx) {
            Ok(Some(dir)) => dir,
            Ok(None) => {
                let Some(fetcher) = fetch.as_mut() else {
                    failures.push(missing_payload_error(reference));
                    continue;
                };
                let downloaded = match fetcher.downloader.download(reference) {
                    Ok(path) => path,
                    Err(error) => {
                        failures.push(component_failure(reference, error));
                        continue;
                    }
                };
                tx.temp_files.push(downloaded.clone());
                match install_downloaded_component(
                    paths,
                    reference,
                    &downloaded,
                    fetcher.allow_insecure,
                    fetcher.opt_in_hooks,
                    tx,
                ) {
                    Ok(dir) => dir,
                    Err(error) => {
                        failures.push(component_failure(reference, error));
                        continue;
                    }
                }
            }
            Err(error) => {
                failures.push(component_failure(reference, error));
                continue;
            }
        };
        match install_component_payload(paths, &identity, &dir) {
            Ok((installed, created)) => {
                if created {
                    tx.created_payloads.push((identity.clone(), installed));
                }
            }
            Err(error) => failures.push(component_failure(reference, error)),
        }
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(combine_component_errors(failures))
    }
}

fn component_failure(reference: &ComponentRef, error: ProblemError) -> ProblemError {
    ProblemError::new(
        error.problem,
        format!(
            "component {} {}: {}",
            reference.id,
            reference.version,
            error.detail()
        ),
    )
}

fn embedded_payload(
    paths: &Paths,
    relative: &str,
    reference: &ComponentRef,
    source: &PayloadSource<'_>,
    tx: &mut CompositeInstall,
) -> Result<Option<PathBuf>, ProblemError> {
    match source {
        PayloadSource::Dir(root) => {
            let dir = root.join(relative);
            if dir.join("manifest.json").is_file() {
                return Ok(Some(dir));
            }
            if reference.path.is_some() {
                return Err(missing_payload_error(reference));
            }
            Ok(None)
        }
        PayloadSource::Files(files) => {
            let prefix = format!("{relative}/");
            if !files.iter().any(|file| file.path.starts_with(&prefix)) {
                if reference.path.is_some() {
                    return Err(missing_payload_error(reference));
                }
                return Ok(None);
            }
            let dir = materialize_payload(paths, relative, files, tx)
                .map_err(|error| missing_payload_error_with(reference, error.detail()))?;
            Ok(Some(dir))
        }
    }
}

fn install_downloaded_component(
    paths: &Paths,
    reference: &ComponentRef,
    downloaded: &Path,
    allow_insecure: bool,
    opt_in_hooks: bool,
    tx: &mut CompositeInstall,
) -> Result<PathBuf, ProblemError> {
    let package =
        verify_downloaded_component(paths, reference, downloaded, allow_insecure, opt_in_hooks)?;
    let dir = temp_component_dir(paths, tx)?;
    package.write_to(&dir)?;
    Ok(dir)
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

fn temp_component_dir(paths: &Paths, tx: &mut CompositeInstall) -> Result<PathBuf, ProblemError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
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
    Ok(dir)
}

fn materialize_payload(
    paths: &Paths,
    relative: &str,
    files: &[FileData],
    tx: &mut CompositeInstall,
) -> Result<PathBuf, ProblemError> {
    let prefix = format!("{relative}/");
    let dir = temp_component_dir(paths, tx)?;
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

#[cfg(feature = "flow")]
fn prepare_flows(
    paths: &Paths,
    manifest: &package::Manifest,
    old_flow_ids: &BTreeSet<String>,
    owners: &BTreeMap<String, AppFlowOwner>,
) -> Result<Option<crate::flow::app::AppFlowInstall>, ProblemError> {
    let app_id = manifest.id();
    let new_flows = flows::manifest_flows(manifest)?;
    for (id, _) in &new_flows {
        if let Some(owner) = owners.get(id) {
            if owner.app != app_id {
                return Err(Problem::Conflict.error(format!(
                    "flow id {id} is already owned by app {}",
                    owner.app
                )));
            }
        }
    }
    if new_flows.is_empty() && old_flow_ids.is_empty() {
        return Ok(None);
    }
    let old: Vec<String> = old_flow_ids.iter().cloned().collect();
    crate::flow::app::AppFlowInstall::begin(&paths.flows_dir, &new_flows, &old).map(Some)
}

#[cfg(not(feature = "flow"))]
fn prepare_flows(
    _paths: &Paths,
    manifest: &package::Manifest,
    _old_flow_ids: &BTreeSet<String>,
    _owners: &BTreeMap<String, AppFlowOwner>,
) -> Result<Option<()>, ProblemError> {
    if !manifest.flows.is_empty() {
        return Err(
            Problem::Invalid.error("this build has no flow support; cannot install app flows")
        );
    }
    Ok(None)
}

/// 卸载清理：删应用自己的 flow 定义/配置，按引用计数清共享载荷与实例目录。
pub fn cleanup_uninstalled(paths: &Paths, manifest: Option<&package::Manifest>) {
    #[cfg(feature = "flow")]
    if let Some(manifest) = manifest {
        if let Ok(flows) = flows::manifest_flows(manifest) {
            let ids: Vec<String> = flows.into_iter().map(|(id, _)| id).collect();
            if let Err(error) = crate::flow::app::remove_flows(&paths.flows_dir, &ids) {
                warn!(
                    "plugin {}: uninstall could not remove app flows: {}",
                    manifest.id(),
                    error.detail()
                );
            }
        }
    }
    #[cfg(not(feature = "flow"))]
    let _ = manifest;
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
