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
                return load_install(&local, &identity);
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
    for capability in &manifest.capabilities {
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
    let mut bindings = Vec::new();
    for reference in &manifest.components {
        match build_binding(paths, reference, version_dir, limits) {
            Ok(binding) => {
                for capability in binding.template.contract.surface() {
                    let name = format!("{}.{}", binding.dep_id, capability.name.as_str());
                    caps.entry(name)
                        .or_insert_with(|| crate::kernel::contract::Capability {
                            name: CapabilityName::new(format!(
                                "{}.{}",
                                binding.dep_id,
                                capability.name.as_str()
                            )),
                            desc: capability.desc.clone(),
                            input_schema: capability.input_schema.clone(),
                            output_schema: capability.output_schema.clone(),
                            effect: Effect::Write,
                            idempotent: false,
                            stream: false,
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
