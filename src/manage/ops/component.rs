//! 复合应用包的组件装载：共享安装载荷解析、组件目录与 app 服务投影。
//!
//! 这里只读盘、只构造纯值；进程与实例由 `supervise` 的组件运行时监督。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::kernel::contract::ImplRef;
use crate::kernel::contract::{CapabilityName, Effect};
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::{Carrier, Interpreter, Service, State};
use crate::manage as package;
use crate::manage::check::interpreter;
use crate::manage::model::component::{short_hash, ComponentIdentity, ComponentRef};
use crate::manage::model::layout::current_version_at;
use crate::manage::ops::scan::{read_manifest, resolve_interpreter, service_from_manifest};
use crate::platform::paths::Paths;

/// 一份已解析的共享安装载荷。
#[derive(Debug, Clone)]
pub struct ComponentInstall {
    pub identity: ComponentIdentity,
    pub dir: PathBuf,
    pub manifest: package::Manifest,
    pub interpreter: Option<Interpreter>,
}

/// 一个主插件对某个子插件的依赖边（安装身份 + 载荷）。
#[derive(Debug, Clone)]
pub struct ComponentBinding {
    pub dep_id: String,
    pub install: ComponentInstall,
    /// 以组件 manifest 构建的单插件模板；运行时把 id/config/目录改成实例值。
    pub template: Service,
}

/// 一个复合应用包的运行时定义。
#[derive(Debug, Clone)]
pub struct ComponentApp {
    pub id: String,
    pub bindings: Vec<ComponentBinding>,
    /// 未解析的依赖：dep id + 原因。应用状态要能看到失败。
    pub errors: Vec<(String, String)>,
}

/// 一次扫描得到的组件目录；Supervisor 拥有它并在指纹变化时重建。
#[derive(Debug, Clone, Default)]
pub struct ComponentCatalog {
    pub apps: BTreeMap<String, ComponentApp>,
}

/// 共享安装目录里存的身份标记；独立安装写入同一标记后，依赖可以直接
/// 复用那份载荷目录而不重复安装。
pub const IDENTITY_MARKER: &str = "component-identity.json";

/// 读取一个目录里的身份标记，并校验它与给定身份一致。
pub fn marker_matches(directory: &Path, identity: &ComponentIdentity) -> bool {
    let Ok(bytes) = std::fs::read(directory.join(IDENTITY_MARKER)) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value.get("id").and_then(serde_json::Value::as_str) == Some(identity.id.as_str())
        && value.get("version").and_then(serde_json::Value::as_str)
            == Some(identity.version.as_str())
        && value.get("platform").and_then(serde_json::Value::as_str)
            == Some(identity.platform.as_str())
        && value.get("sha256").and_then(serde_json::Value::as_str) == Some(identity.sha256.as_str())
}

/// 在已安装目录写身份标记，供独立安装与依赖引用共享同一份载荷识别。
pub fn write_install_marker(
    version_dir: &Path,
    manifest: &package::Manifest,
    archive_sha256: &str,
) -> Result<(), ProblemError> {
    let identity = ComponentIdentity {
        id: manifest.id().to_string(),
        version: manifest.version.clone(),
        platform: manifest.platform.clone(),
        sha256: archive_sha256.to_string(),
    };
    identity.validate()?;
    let value = json!({
        "id": identity.id,
        "version": identity.version,
        "platform": identity.platform,
        "sha256": identity.sha256,
    });
    let path = version_dir.join(IDENTITY_MARKER);
    std::fs::write(&path, serde_json::to_vec(&value).unwrap_or_default())
        .map_err(|error| Problem::Internal.error(format!("write {}: {}", path.display(), error)))
}

fn copy_tree(src: &Path, dst: &Path) -> Result<(), ProblemError> {
    std::fs::create_dir_all(dst)
        .map_err(|error| Problem::Internal.error(format!("create {}: {}", dst.display(), error)))?;
    for entry in std::fs::read_dir(src)
        .map_err(|error| Problem::Internal.error(format!("read {}: {}", src.display(), error)))?
    {
        let entry = entry.map_err(|error| {
            Problem::Internal.error(format!("read {}: {}", src.display(), error))
        })?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_tree(&from, &to)?;
        } else {
            std::fs::copy(&from, &to).map_err(|error| {
                Problem::Internal.error(format!("copy {}: {}", from.display(), error))
            })?;
        }
    }
    Ok(())
}

/// 把一份已解包的组件载荷装进共享存储；同一身份只装一份。
pub fn install_component_payload(
    paths: &Paths,
    identity: &ComponentIdentity,
    source_dir: &Path,
) -> Result<PathBuf, ProblemError> {
    let dest = identity.install_dir(paths);
    if dest.join("manifest.json").is_file() {
        return Ok(dest);
    }
    let parent = dest.parent().ok_or_else(|| {
        Problem::Internal.error(format!("install dir has no parent: {}", dest.display()))
    })?;
    std::fs::create_dir_all(parent).map_err(|error| {
        Problem::Internal.error(format!("create {}: {}", parent.display(), error))
    })?;
    let staging = parent.join(format!(".staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    copy_tree(source_dir, &staging)?;
    let manifest = read_manifest(&staging)?;
    if manifest.id() != identity.id
        || manifest.version != identity.version
        || manifest.platform != identity.platform
    {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(Problem::Invalid.error(format!(
            "component payload {} does not match its locked identity",
            source_dir.display()
        )));
    }
    let value = json!({
        "id": identity.id,
        "version": identity.version,
        "platform": identity.platform,
        "sha256": identity.sha256,
    });
    std::fs::write(
        staging.join(IDENTITY_MARKER),
        serde_json::to_vec(&value).unwrap_or_default(),
    )
    .map_err(|error| Problem::Internal.error(format!("write identity marker: {}", error)))?;
    match std::fs::rename(&staging, &dest) {
        Ok(()) => Ok(dest),
        Err(_) if dest.join("manifest.json").is_file() => {
            let _ = std::fs::remove_dir_all(&staging);
            Ok(dest)
        }
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            Err(Problem::Internal.error(format!(
                "commit component payload {}: {}",
                dest.display(),
                error
            )))
        }
    }
}

fn load_install(
    dir: &Path,
    identity: &ComponentIdentity,
) -> Result<ComponentInstall, ProblemError> {
    let manifest = read_manifest(dir).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} {}: {}",
            identity.id,
            identity.version,
            error.detail()
        ))
    })?;
    if manifest.id() != identity.id
        || manifest.version != identity.version
        || manifest.platform != identity.platform
    {
        return Err(Problem::Invalid.error(format!(
            "component install at {} is {} {} {}, expected {} {} {}",
            dir.display(),
            manifest.id(),
            manifest.version,
            manifest.platform,
            identity.id,
            identity.version,
            identity.platform
        )));
    }
    let interpreter = resolve_interpreter(&manifest, interpreter::lookup).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} {} interpreter: {}",
            identity.id,
            identity.version,
            error.detail()
        ))
    })?;
    Ok(ComponentInstall {
        identity: identity.clone(),
        dir: dir.to_path_buf(),
        manifest,
        interpreter,
    })
}

/// 解析一个组件引用：先找共享存储；再找主插件包内的完整包载荷；最后找
/// 带同一身份标记的独立安装版本目录（共用安装载荷）。
pub fn resolve_component(
    paths: &Paths,
    reference: &ComponentRef,
    app_version_dir: Option<&Path>,
) -> Result<ComponentInstall, ProblemError> {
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
    let mut tried = Vec::new();
    let store = identity.install_dir(paths);
    if store.join("manifest.json").is_file() {
        return load_install(&store, &identity);
    }
    tried.push(store.display().to_string());
    if let Some(app_version_dir) = app_version_dir {
        let relative = reference
            .path
            .clone()
            .unwrap_or_else(|| format!("payload/components/{}", reference.id));
        if crate::kernel::layout::check_path(&relative).is_ok() {
            let local = app_version_dir.join(&relative);
            if local.join("manifest.json").is_file() {
                load_install(&local, &identity)?;
                let stored = install_component_payload(paths, &identity, &local)?;
                return load_install(&stored, &identity);
            }
            tried.push(local.display().to_string());
        }
    }
    for root in &paths.plugin_roots {
        let standalone = root.join(&reference.id).join(&reference.version);
        if standalone.join("manifest.json").is_file() && marker_matches(&standalone, &identity) {
            return load_install(&standalone, &identity);
        }
    }
    Err(Problem::Invalid.error(format!(
        "component {} {} is not installed (looked in {})",
        reference.id,
        reference.version,
        tried.join(", ")
    )))
}

fn build_binding(
    paths: &Paths,
    reference: &ComponentRef,
    app_version_dir: &Path,
    limits: &crate::platform::limits::Limits,
) -> Result<ComponentBinding, ProblemError> {
    let install = resolve_component(paths, reference, Some(app_version_dir))?;
    let template = service_from_manifest(
        limits,
        &install.dir,
        &install.manifest,
        true,
        install.interpreter.as_ref(),
    )?;
    Ok(ComponentBinding {
        dep_id: reference.id.clone(),
        install,
        template,
    })
}

/// 扫描所有已安装的复合应用包。失败只进 warnings/errors，不拖垮其它应用。
pub fn scan_catalog(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
) -> (ComponentCatalog, Vec<String>) {
    let mut catalog = ComponentCatalog::default();
    let mut warnings = Vec::new();
    let discovery = crate::platform::locations::discover(&paths.plugin_roots);
    warnings.extend(discovery.warnings.iter().cloned());
    for entry in &discovery.found {
        let id = entry.id.as_str();
        let directory = entry.root.join(id);
        let Some(version) = current_version_at(&directory) else {
            continue;
        };
        let version_dir = directory.join(&version);
        let manifest = match read_manifest(&version_dir) {
            Ok(manifest) => manifest,
            Err(_) => continue,
        };
        if !manifest.is_composite() {
            continue;
        }
        let mut bindings = Vec::new();
        let mut errors = Vec::new();
        for reference in &manifest.components {
            match build_binding(paths, reference, &version_dir, limits) {
                Ok(binding) => bindings.push(binding),
                Err(error) => {
                    let reason = error.detail().to_string();
                    warnings.push(format!("app {} component {}: {}", id, reference.id, reason));
                    errors.push((reference.id.clone(), reason));
                }
            }
        }
        catalog.apps.insert(
            id.to_string(),
            ComponentApp {
                id: id.to_string(),
                bindings,
                errors,
            },
        );
    }
    (catalog, warnings)
}

/// 把一个复合应用包 manifest 投影成顶层应用服务条目。能力面聚合为
/// `<dep>.<cap>`（外层 manifest 显式声明的同名能力优先）。
pub fn app_service(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
    version_dir: &Path,
    manifest: &package::Manifest,
    enabled: bool,
    warnings: &mut Vec<String>,
) -> Result<Service, ProblemError> {
    let id = manifest.id();
    if manifest.platform != crate::platform::target() {
        return Err(Problem::UnsupportedPlatform.error(format!(
            "platform mismatch: package {}, host {}",
            manifest.platform,
            crate::platform::target()
        )));
    }
    let mut caps: BTreeMap<String, crate::kernel::contract::Capability> = BTreeMap::new();
    let mut routable = std::collections::BTreeSet::new();
    let mut bindings = Vec::new();
    for reference in &manifest.components {
        match build_binding(paths, reference, version_dir, limits) {
            Ok(binding) => {
                for capability in binding.template.contract.surface() {
                    let name = format!("{}.{}", binding.dep_id, capability.name.as_str());
                    routable.insert(name.clone());
                    caps.entry(name.clone()).or_insert_with(|| {
                        crate::kernel::contract::Capability {
                            name: CapabilityName::new(name),
                            desc: capability.desc.clone(),
                            input_schema: capability.input_schema.clone(),
                            output_schema: capability.output_schema.clone(),
                            effect: Effect::Write,
                            idempotent: false,
                            stream: false,
                        }
                    });
                }
                bindings.push(binding);
            }
            Err(error) => warnings.push(format!(
                "app {} component {}: {}",
                id,
                reference.id,
                error.detail()
            )),
        }
    }
    for capability in &manifest.capabilities {
        if !routable.contains(&capability.name) {
            warnings.push(format!(
                "app {} capability {} is not provided by a component; skipped",
                id, capability.name
            ));
            continue;
        }
        caps.insert(
            capability.name.clone(),
            crate::kernel::contract::Capability {
                name: CapabilityName::new(capability.name.clone()),
                desc: capability.desc.clone(),
                input_schema: Some(capability.input_schema.clone()),
                output_schema: capability.output_schema.clone(),
                effect: Effect::Write,
                idempotent: false,
                stream: false,
            },
        );
    }
    let contract = crate::kernel::registry::contract_for(
        id,
        &manifest.version,
        caps.into_values().collect(),
        Carrier::Launcher,
        limits,
    );
    let app_dir = version_dir.parent().unwrap_or(version_dir);
    Ok(Service {
        id: id.to_string(),
        kind: crate::kernel::registry::Kind::Plugin,
        version: manifest.version.clone(),
        protocol: manifest.protocol,
        desc: manifest.desc.clone(),
        display_name: Some(manifest.name.clone()),
        category: manifest.category.clone(),
        deps: manifest.dependencies.clone(),
        contract,
        impl_ref: Some(ImplRef {
            tag: "component".into(),
            binding: json!({ "app": id }),
        }),
        exec: None,
        lifecycle: None,
        capability_hooks: Default::default(),
        enabled,
        restart: crate::kernel::registry::Restart::OnFailure,
        remain_after_exit: false,
        compat: manifest.compat.clone(),
        state: State::Stopped,
        pid: None,
        since: None,
        ready_since: None,
        next_at: None,
        failures: 0,
        last_exit: None,
        config: None,
        install_dir: Some(app_dir.to_string_lossy().to_string()),
    })
}

/// 主插件对某个子插件的私有配置路径：`<app_dir>/components/<dep>/config`。
pub fn app_component_config_path(paths: &Paths, app_id: &str, dep_id: &str) -> Option<PathBuf> {
    let app_dir = crate::manage::model::layout::package_dir(paths, app_id)?;
    Some(app_dir.join("components").join(dep_id).join("config"))
}

/// 主插件对子插件的有效配置：保存过的配置优先，否则用组件自带模板。
pub fn effective_app_component_config(
    paths: &Paths,
    app_id: &str,
    dep_id: &str,
    component_install_dir: &Path,
    manifest: &package::Manifest,
) -> Vec<u8> {
    if let Some(path) = app_component_config_path(paths, app_id, dep_id) {
        if let Ok(data) = std::fs::read(&path) {
            return data;
        }
    }
    let template = manifest.config.as_deref().unwrap_or("config/config");
    std::fs::read(component_install_dir.join(template)).unwrap_or_default()
}

/// 原子写配置文件（主插件的组件配置与实例配置目录共用这一份，权限一致）。
pub fn write_component_config(path: &Path, data: &[u8]) -> Result<(), ProblemError> {
    if data.len() > 1024 * 1024 {
        return Err(Problem::TooLarge.error("config exceeds 1 MiB"));
    }
    let directory = path.parent().ok_or_else(|| {
        Problem::Internal.error(format!("config path has no parent: {}", path.display()))
    })?;
    std::fs::create_dir_all(directory).map_err(|error| {
        Problem::Internal.error(format!("create {}: {}", directory.display(), error))
    })?;
    if std::fs::read(path).ok().as_deref() == Some(data) {
        return Ok(());
    }
    let temporary = directory.join(format!("config.tmp.{}", std::process::id()));
    std::fs::write(&temporary, data).map_err(|error| {
        Problem::Internal.error(format!("write {}: {}", temporary.display(), error))
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o640));
    }
    std::fs::rename(&temporary, path).map_err(|error| {
        Problem::Internal.error(format!("replace {}: {}", path.display(), error))
    })?;
    Ok(())
}

/// 写主插件对某子插件的配置。
pub fn write_app_component_config(
    paths: &Paths,
    app_id: &str,
    dep_id: &str,
    data: &[u8],
) -> Result<(), ProblemError> {
    let path = app_component_config_path(paths, app_id, dep_id)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown app plugin: {}", app_id)))?;
    write_component_config(&path, data)
}

/// 读取一个 app/dep 的有效配置（控制台接口用，校验同时完成）。
pub fn app_component_effective_config(
    paths: &Paths,
    app_id: &str,
    dep_id: &str,
) -> Result<Vec<u8>, ProblemError> {
    let app_dir = crate::manage::model::layout::package_dir(paths, app_id)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown app: {}", app_id)))?;
    let version = crate::manage::model::layout::current_version_at(&app_dir)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown app: {}", app_id)))?;
    let version_dir = app_dir.join(version);
    let manifest = read_manifest(&version_dir)?;
    let reference = manifest
        .components
        .iter()
        .find(|reference| reference.id == dep_id)
        .ok_or_else(|| {
            Problem::UnknownPlugin.error(format!(
                "{} does not depend on component {}",
                app_id, dep_id
            ))
        })?;
    let install = resolve_component(paths, reference, Some(&version_dir))?;
    Ok(effective_app_component_config(
        paths,
        app_id,
        dep_id,
        &install.dir,
        &install.manifest,
    ))
}

/// 当前磁盘配置下，一个应用各依赖对应的实例槽 id（日志合并与运行时对齐共用）。
pub fn app_instance_bases(
    config: &crate::platform::config::Config,
    app_id: &str,
) -> Vec<(String, String)> {
    let (catalog, _) = scan_catalog(&config.paths, &config.limits);
    let Some(app) = catalog.apps.get(app_id) else {
        return Vec::new();
    };
    app.bindings
        .iter()
        .map(|binding| {
            let bytes = effective_app_component_config(
                &config.paths,
                app_id,
                &binding.dep_id,
                &binding.install.dir,
                &binding.install.manifest,
            );
            let fingerprint = crate::manage::model::component::config_fingerprint(&bytes);
            let slot_id = instance_slot_id(
                &binding.install.identity,
                &fingerprint,
                app_id,
                config.settings.app_component_isolation,
            );
            (binding.dep_id.clone(), slot_id)
        })
        .collect()
}

/// 合并应用组件实例的日志；没有任何组件日志时返回 None，让调用方回退到应用自身日志。
pub fn tail_app_logs(
    config: &crate::platform::config::Config,
    app_id: &str,
    lines: usize,
    level: Option<crate::platform::log::Level>,
) -> std::io::Result<Option<String>> {
    let mut merged = String::new();
    let mut found = false;
    for (dep, base) in app_instance_bases(config, app_id) {
        match crate::platform::log::tail_log(&config.paths.logs_dir, Some(&base), lines, level) {
            Ok(text) => {
                found = true;
                merged.push_str(&format!("== {} ==\n{}\n", dep, text));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(found.then_some(merged))
}

/// 组件自带 UI 的静态资源入口（`payload/web/`）。
#[cfg(feature = "http")]
pub fn component_web_assets(
    paths: &Paths,
    app_id: &str,
    dep_id: &str,
) -> Option<crate::manage::model::layout::WebAssets> {
    let app_dir = crate::manage::model::layout::package_dir(paths, app_id)?;
    let version = current_version_at(&app_dir)?;
    let version_dir = app_dir.join(version);
    let manifest = read_manifest(&version_dir).ok()?;
    let reference = manifest.components.iter().find(|c| c.id == dep_id)?;
    let install = resolve_component(paths, reference, Some(&version_dir)).ok()?;
    let ui = install.manifest.ui.as_ref()?;
    if ui.kind != "web" && ui.kind != "gui" {
        return None;
    }
    Some(crate::manage::model::layout::WebAssets {
        root: install.dir.join("payload/web"),
        entry: ui.entry.clone().unwrap_or_else(|| "index.html".to_string()),
    })
}

/// UI 作用域字符串：`<app>:<dep>`，绑定到主插件与它的配置实例。
pub fn ui_scope(app_id: &str, dep_id: &str) -> String {
    format!("{}:{}", app_id, dep_id)
}

/// 页面桥的作用域能力名：`app:dep` + 页面发来的 `<cap>` / `<dep>.<cap>` /
/// 完整 `<app>.<dep>.<cap>` 都规范成 `<app>.<dep>.<cap>`。
pub fn scoped_bridge_name(scope: &str, requested: &str) -> Option<String> {
    let (app, dep) = parse_ui_scope(scope)?;
    let prefix = format!("{}.{}.", app, dep);
    if requested.starts_with(&prefix) {
        return Some(requested.to_string());
    }
    let dep_prefix = format!("{}.", dep);
    let capability = requested.strip_prefix(&dep_prefix).unwrap_or(requested);
    if capability.is_empty() {
        return None;
    }
    Some(format!("{}{}", prefix, capability))
}

/// 解析 `<app>:<dep>`；普通插件 id 没有冒号，返回 None。
pub fn parse_ui_scope(scope: &str) -> Option<(&str, &str)> {
    let (app, dep) = scope.split_once(':')?;
    if crate::kernel::registry::valid_id(app) && crate::kernel::registry::valid_id(dep) {
        Some((app, dep))
    } else {
        None
    }
}

/// 当前配置下，一个主插件对某依赖的运行实例目录 / 标识。
pub fn instance_slot_id(
    identity: &ComponentIdentity,
    config_fingerprint: &str,
    app_id: &str,
    isolation: bool,
) -> String {
    let mut id = format!(
        "component.{}.{}.{}.{}",
        identity.id,
        identity.version,
        short_hash(&identity.sha256),
        short_hash(config_fingerprint)
    );
    if isolation {
        id.push('.');
        id.push_str(app_id);
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::model::component::{config_fingerprint, instance_dir};
    use crate::platform::test_support::TempDir;

    #[test]
    fn instance_ids_distinguish_identity_config_and_isolation() {
        let identity = ComponentIdentity {
            id: "dep".into(),
            version: "1.0.0".into(),
            platform: crate::platform::target().into(),
            sha256: "a".repeat(64),
        };
        let one = config_fingerprint(b"one");
        let two = config_fingerprint(b"two");
        assert_ne!(
            instance_slot_id(&identity, &one, "app-a", false),
            instance_slot_id(&identity, &two, "app-a", false)
        );
        assert_eq!(
            instance_slot_id(&identity, &one, "app-a", false),
            instance_slot_id(&identity, &one, "app-b", false)
        );
        assert_ne!(
            instance_slot_id(&identity, &one, "app-a", true),
            instance_slot_id(&identity, &one, "app-b", true)
        );
        let temp = TempDir::new();
        let paths = Paths::under(temp.path());
        let shared = instance_dir(&paths, &identity, &one, None);
        let isolated = instance_dir(&paths, &identity, &one, Some("app-a"));
        assert_ne!(shared, isolated);
    }
}
