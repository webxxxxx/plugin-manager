//! 复合应用包的组件装载：共享安装载荷解析、组件目录与 app 服务投影。
//!
//! 这里只读盘、只构造纯值；进程与实例由 `supervise` 的组件运行时监督。

pub(crate) mod download;
pub(crate) mod flows;
#[cfg(feature = "http")]
mod forms;
pub(crate) mod lifecycle;
mod payload;
pub(crate) mod store;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::json;

use crate::kernel::contract::CapabilityName;
use crate::kernel::contract::ImplRef;
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::{Carrier, Interpreter, Service, State};
use crate::manage as package;
use crate::manage::model::component::{short_hash, ComponentIdentity, ComponentRef};
use crate::manage::model::layout::current_version_at;
use crate::manage::ops::scan::{read_manifest, service_from_manifest};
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
    /// 外层 manifest 聚合的配置 tab（每个有 schema 的子插件一个）。
    pub config_tabs: Vec<crate::manage::model::component::ConfigTab>,
}

/// 一次扫描得到的组件目录；Supervisor 拥有它并在指纹变化时重建。
#[derive(Debug, Clone, Default)]
pub struct ComponentCatalog {
    pub apps: BTreeMap<String, ComponentApp>,
}

#[cfg(feature = "http")]
pub(crate) use download::download_thin_components;
pub(crate) use download::{ComponentDownloader, ComponentFetch};
#[cfg(feature = "flow")]
pub(crate) use flows::{app_flow_owners, manifest_flows};
#[cfg(feature = "http")]
pub(crate) use forms::{apply_component_form, read_component_form};
pub(crate) use lifecycle::{
    begin_package_with, begin_staged_with, cleanup_uninstalled, standalone_dependents,
};
use payload::resolve_component;
pub use payload::write_install_marker;

fn build_binding(
    paths: &Paths,
    reference: &ComponentRef,
    limits: &crate::platform::limits::Limits,
) -> Result<ComponentBinding, ProblemError> {
    let install = resolve_component(paths, reference)?;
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
        manifest.push_capability_effect_warnings(&mut warnings, &format!("app {}", id));
        let mut bindings = Vec::new();
        let mut errors = Vec::new();
        for reference in &manifest.components {
            match build_binding(paths, reference, limits) {
                Ok(binding) => {
                    binding.install.manifest.push_capability_effect_warnings(
                        &mut warnings,
                        &format!("app {} component {}", id, reference.id),
                    );
                    bindings.push(binding);
                }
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
                config_tabs: manifest.config_tabs.clone(),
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
    manifest.push_capability_effect_warnings(warnings, &format!("app {}", id));
    for reference in &manifest.components {
        match build_binding(paths, reference, limits) {
            Ok(binding) => {
                binding.install.manifest.push_capability_effect_warnings(
                    warnings,
                    &format!("app {} component {}", id, reference.id),
                );
                for capability in binding.template.contract.surface() {
                    let name = format!("{}.{}", binding.dep_id, capability.name.as_str());
                    routable.insert(name.clone());
                    caps.entry(name.clone()).or_insert_with(|| {
                        crate::kernel::contract::Capability {
                            name: CapabilityName::new(name),
                            desc: capability.desc.clone(),
                            input_schema: capability.input_schema.clone(),
                            output_schema: capability.output_schema.clone(),
                            effect: capability.effect,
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
                effect: capability.kernel_effect(),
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
        agent_extensions: None,
    })
}

/// 主插件对某个子插件的私有配置路径：`<app_dir>/components/<dep>/config`。
pub fn app_component_config_path(paths: &Paths, app_id: &str, dep_id: &str) -> Option<PathBuf> {
    let app_dir = crate::manage::model::layout::package_dir(paths, app_id)?;
    Some(app_dir.join("components").join(dep_id).join("config"))
}

/// 给某个应用/组件配置的跨进程锁文件；与普通插件配置写入同一套串行规则。
#[cfg(feature = "http")]
pub fn lock_app_component_config(
    paths: &Paths,
    app_id: &str,
    dep_id: &str,
) -> Result<std::fs::File, ProblemError> {
    let path = app_component_config_path(paths, app_id, dep_id)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown app plugin: {}", app_id)))?;
    let directory = path.parent().ok_or_else(|| {
        Problem::Internal.error(format!("config path has no parent: {}", path.display()))
    })?;
    std::fs::create_dir_all(directory).map_err(|error| {
        Problem::Internal.error(format!("create {}: {}", directory.display(), error))
    })?;
    crate::manage::ops::config::lock_file(&directory.join("config.lock"))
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
#[cfg(feature = "http")]
pub fn write_app_component_config(
    paths: &Paths,
    app_id: &str,
    dep_id: &str,
    data: &[u8],
) -> Result<(), ProblemError> {
    let path = app_component_config_path(paths, app_id, dep_id)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown app plugin: {}", app_id)))?;
    if data.len() > 1024 * 1024 {
        return Err(Problem::TooLarge.error("config exceeds 1 MiB"));
    }
    if let Ok(previous) = std::fs::read(&path) {
        let last_good = path.with_file_name("config.last-good");
        std::fs::write(&last_good, previous)
            .map_err(|error| Problem::Internal.error(format!("save last-good: {}", error)))?;
    }
    write_component_config(&path, data)
}

/// 读取一个 app/dep 的有效配置（控制台接口用，校验同时完成）。
#[cfg(feature = "http")]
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
    let install = resolve_component(paths, reference)?;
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

/// 当前磁盘配置下，一个应用组件条目的日志文件（含实例主日志与生命周期钩子日志）。
pub fn app_log_files(
    config: &crate::platform::config::Config,
    app_id: &str,
) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for (_, base) in app_instance_bases(config, app_id) {
        for name in [base.clone(), format!("{}-hooks", base)] {
            let path = crate::platform::log::log_file(&config.paths.logs_dir, &name);
            if path.is_file() {
                files.push(path);
            }
        }
    }
    let own = crate::platform::log::log_file(&config.paths.logs_dir, app_id);
    if own.is_file() {
        files.push(own);
    }
    files.sort();
    files.dedup();
    files
}

/// 合并应用组件实例日志；按时间排序并保持总行数上限。没有任何日志文件时返回
/// None，让调用方回退到应用自身日志的 404/错误语义。
pub fn tail_app_logs(
    config: &crate::platform::config::Config,
    app_id: &str,
    lines: usize,
    level: Option<crate::platform::log::Level>,
) -> std::io::Result<Option<String>> {
    if app_instance_bases(config, app_id).is_empty() {
        return Ok(None);
    }
    let files = app_log_files(config, app_id);
    if files.is_empty() {
        return Ok(None);
    }
    crate::platform::log::merged_tail_files(&files, lines, level).map(Some)
}

/// 组件 UI 作用域令牌绑定的实例快照：安装身份 + 当前配置指纹。
#[cfg(feature = "http")]
pub fn component_scope_binding(paths: &Paths, app_id: &str, dep_id: &str) -> Option<String> {
    let app_dir = crate::manage::model::layout::package_dir(paths, app_id)?;
    let version = current_version_at(&app_dir)?;
    let version_dir = app_dir.join(version);
    let manifest = read_manifest(&version_dir).ok()?;
    let reference = manifest
        .components
        .iter()
        .find(|reference| reference.id == dep_id)?;
    let install = resolve_component(paths, reference).ok()?;
    let bytes =
        effective_app_component_config(paths, app_id, dep_id, &install.dir, &install.manifest);
    let fingerprint = crate::manage::model::component::config_fingerprint(&bytes);
    Some(format!(
        "{}:{}:{}:{}:{}",
        install.identity.id,
        install.identity.version,
        install.identity.platform,
        install.identity.sha256,
        fingerprint
    ))
}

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
    let install = resolve_component(paths, reference).ok()?;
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
#[cfg_attr(not(feature = "http"), allow(dead_code))]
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
#[cfg_attr(not(feature = "http"), allow(dead_code))]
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
    fn app_service_aggregates_component_effects_and_warns_for_legacy_packages() {
        use crate::kernel::contract::Effect;
        use crate::manage::model::hex::hex_sha256;
        use crate::manage::ops::component::payload::install_component_payload;

        let temp = TempDir::new();
        let paths = Paths::under(temp.path());
        let identity = ComponentIdentity {
            id: "dep-a".into(),
            version: "1.0.0".into(),
            platform: crate::platform::target().into(),
            sha256: "a".repeat(64),
        };
        let payload = b"\x7fELF\x02\x01\x01\x00fixture".to_vec();
        let component = serde_json::json!({
            "schema": 1,
            "id": "dep-a",
            "name": "Dep A",
            "version": "1.0.0",
            "desc": "fixture component",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/demo"},
            "capabilities": [
                {"name": "alpha", "desc": "alpha", "inputSchema": {"type": "object"}, "effect": "read"},
                {"name": "beta", "desc": "beta", "inputSchema": {"type": "object"}, "effect": "write"},
                {"name": "gamma", "desc": "gamma", "inputSchema": {"type": "object"}, "effect": "read"},
                {"name": "legacy", "desc": "legacy", "inputSchema": {"type": "object"}}
            ],
            "files": [{
                "path": "payload/bin/demo",
                "size": payload.len(),
                "sha256": hex_sha256(&payload),
                "mode": 0o755
            }]
        });
        let source = temp.path().join("component-source");
        std::fs::create_dir_all(source.join("payload/bin")).expect("component dir");
        std::fs::write(source.join("payload/bin/demo"), &payload).expect("payload");
        std::fs::write(
            source.join("manifest.json"),
            serde_json::to_vec(&component).expect("component manifest"),
        )
        .expect("write component manifest");
        let (installed, created) =
            install_component_payload(&paths, &identity, &source).expect("install component");
        assert!(created, "{}", installed.display());

        let app = serde_json::json!({
            "schema": 1,
            "id": "demoapp",
            "name": "Demo App",
            "version": "1.0.0",
            "desc": "fixture app",
            "platform": crate::platform::target(),
            "protocol": 1,
            "components": [{
                "id": "dep-a",
                "version": "1.0.0",
                "platform": crate::platform::target(),
                "sha256": identity.sha256
            }],
            "capabilities": [
                {"name": "dep-a.alpha", "desc": "alpha", "inputSchema": {"type": "object"}, "effect": "read"},
                {"name": "dep-a.gamma", "desc": "gamma", "inputSchema": {"type": "object"}}
            ]
        });
        let manifest = package::parse_manifest(&serde_json::to_vec(&app).expect("app manifest"))
            .expect("parse");
        let mut warnings = Vec::new();
        let service = app_service(
            &paths,
            &crate::platform::limits::test_default(),
            &temp.path().join("app/1.0.0"),
            &manifest,
            true,
            &mut warnings,
        )
        .expect("app service");
        let effect = |name: &str| {
            service
                .contract
                .surface()
                .iter()
                .find(|capability| capability.name.as_str() == name)
                .unwrap_or_else(|| panic!("capability {name} is aggregated"))
                .effect
        };
        assert_eq!(effect("dep-a.alpha"), Effect::Read);
        assert_eq!(
            effect("dep-a.beta"),
            Effect::Write,
            "component effect is carried without an outer override"
        );
        assert_eq!(
            effect("dep-a.gamma"),
            Effect::Write,
            "outer capability without effect falls back to write"
        );
        assert_eq!(
            effect("dep-a.legacy"),
            Effect::Write,
            "legacy component capability falls back to write"
        );
        assert!(
            warnings.iter().any(|warning| {
                warning.contains("app demoapp: capability dep-a.gamma has no effect")
            }),
            "{warnings:?}"
        );
        assert!(
            warnings.iter().any(|warning| {
                warning.contains("app demoapp component dep-a: capability legacy has no effect")
            }),
            "{warnings:?}"
        );
    }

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
