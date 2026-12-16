//! 复合应用包的组件运行时（ADR-0067）。
//!
//! 子插件不是注册表里的顶层服务：每个「安装身份 + 配置指纹（`app_component_isolation`
//! 开启时再加主插件 id）」对应一个实例，实例的进程由现有 `Slot` 监督，槽键是
//! 内部实例 id。这里负责扫描目录、对齐实例、聚合状态、按 `<app>.<dep>.<cap>`
//! 路由，以及实例配置目录的 `SVCD_CONFIG` 注入。

mod view;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::kernel::contract::{CapabilityName, EventSink, Invocation, ReplySink};
use crate::kernel::failure::{Class, Failure, ProblemError, Rejection, Retry};
use crate::kernel::registry::{Kind, Service, State};
use crate::platform::clock::Clock;
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::supervise::check::stop_reason::StopReason;
use crate::supervise::model::runtime;
use crate::supervise::model::supervisor::{
    Event, KILL_TIMEOUT_MS, START_TIMEOUT_MS, STOP_TIMEOUT_MS,
};
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::invoke::{self, Outcome};
use crate::supervise::ops::lifecycle::{StartPlan, StopPlan};

use crate::manage as plugin;
use crate::manage::model::component as store;
use crate::manage::ops::component::{self as catalog, ComponentCatalog};

/// 一个运行实例的元数据与实例化后的模板服务。
#[derive(Debug, Clone)]
pub(crate) struct InstanceMeta {
    pub(crate) service: Service,
    pub(crate) dep_id: String,
    pub(crate) identity: store::ComponentIdentity,
    pub(crate) config_fingerprint: String,
    pub(crate) config_path: PathBuf,
}

/// 组件运行时状态，挂在 `Supervisor` 上。
#[derive(Debug, Default)]
pub(crate) struct ComponentRuntime {
    pub(crate) catalog: ComponentCatalog,
    pub(crate) fingerprint: String,
    /// 已拥有槽的实例（含正在退休、等待停止完成的）。
    pub(crate) instances: BTreeMap<String, InstanceMeta>,
    /// 当前仍被引用的实例 id。
    pub(crate) desired: BTreeSet<String>,
    /// 不再被引用、正在停止的实例 id。
    pub(crate) retiring: BTreeSet<String>,
    /// `(app, dep) -> instance id`；调用路由按它找实例。
    pub(crate) bindings: BTreeMap<(String, String), String>,
    /// `app -> [instance id]`。
    pub(crate) app_instances: BTreeMap<String, Vec<String>>,
    /// `app -> [(dep, reason)]`，未解析的依赖让应用状态变 Failed。
    pub(crate) errors: BTreeMap<String, Vec<(String, String)>>,
}

fn stat_line(path: &Path) -> String {
    match fs::metadata(path) {
        Ok(meta) => {
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|duration| format!("{}.{}", duration.as_secs(), duration.subsec_nanos()))
                .unwrap_or_default();
            format!("{modified}:{}", meta.len())
        }
        Err(_) => "missing".into(),
    }
}

/// 影响组件实例集合的磁盘事实指纹：插件树、应用组件配置、共享安装目录。
/// 打开/关闭一个文件或改配置都会变；值不变时运行时不重扫。
pub(crate) fn component_fingerprint(paths: &Paths) -> String {
    let mut lines = Vec::new();
    for root in &paths.plugin_roots {
        lines.push(format!("root:{}:{}", root.display(), stat_line(root)));
        let Ok(entries) = fs::read_dir(root) else {
            continue;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        names.sort();
        for id in names {
            let dir = root.join(&id);
            let current = fs::read_to_string(dir.join("current")).unwrap_or_default();
            let version = current.trim().to_string();
            lines.push(format!(
                "plugin:{}:{}:{}:{}:{}",
                id,
                stat_line(&dir.join("current")),
                stat_line(&dir.join("enabled")),
                version,
                stat_line(&dir.join(&version).join("manifest.json"))
            ));
            let marker = dir.join(&version).join("component-identity.json");
            lines.push(format!(
                "marker:{}:{}:{}",
                id,
                stat_line(&marker),
                fs::read(&marker)
                    .map(|bytes| plugin::hex_sha256(&bytes))
                    .unwrap_or_default()
            ));
            let configs = dir.join("components");
            if let Ok(entries) = fs::read_dir(&configs) {
                let mut deps: Vec<String> = entries
                    .flatten()
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .collect();
                deps.sort();
                for dep in deps {
                    let config = configs.join(&dep).join("config");
                    lines.push(format!(
                        "config:{}:{}:{}",
                        dep,
                        stat_line(&config),
                        fs::read(&config)
                            .map(|bytes| plugin::hex_sha256(&bytes))
                            .unwrap_or_default()
                    ));
                }
            }
        }
    }
    let installs = store::components_root(paths).join("installs");
    lines.push(format!("installs:{}", stat_line(&installs)));
    if let Ok(entries) = fs::read_dir(&installs) {
        let mut ids: Vec<String> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect();
        ids.sort();
        for id in ids {
            let id_dir = installs.join(&id);
            lines.push(format!("install-id:{}:{}", id, stat_line(&id_dir)));
            if let Ok(entries) = fs::read_dir(&id_dir) {
                let mut versions: Vec<String> = entries
                    .flatten()
                    .filter_map(|entry| entry.file_name().into_string().ok())
                    .collect();
                versions.sort();
                for version in versions {
                    let version_dir = id_dir.join(&version);
                    lines.push(format!(
                        "install-version:{}:{}:{}",
                        id,
                        version,
                        stat_line(&version_dir)
                    ));
                }
            }
        }
    }
    plugin::hex_sha256(lines.join("\n").as_bytes())
}

fn inject_config_env(service: &mut Service, config: &Path) {
    let value = config.to_string_lossy().to_string();
    let put = |env: &mut BTreeMap<String, String>| {
        env.insert("SVCD_CONFIG".into(), value.clone());
    };
    if let Some(exec) = service.exec.as_mut() {
        put(&mut exec.env);
    }
    if let Some(lifecycle) = service.lifecycle.as_mut() {
        for hook in [
            lifecycle.start.as_mut(),
            lifecycle.started.as_mut(),
            lifecycle.stop.as_mut(),
            lifecycle.status.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            put(&mut hook.env);
        }
    }
    for hook in service.capability_hooks.values_mut() {
        put(&mut hook.env);
    }
}

struct DesiredComponents {
    catalog: ComponentCatalog,
    instances: BTreeMap<String, InstanceMeta>,
    bindings: BTreeMap<(String, String), String>,
    app_instances: BTreeMap<String, Vec<String>>,
    errors: BTreeMap<String, Vec<(String, String)>>,
    warnings: Vec<String>,
}

/// 计算当前磁盘状态下的期望实例集合（纯扫描 + 写实例配置目录）。
fn desired_instances(config: &Config) -> DesiredComponents {
    let (catalog, mut warnings) = catalog::scan_catalog(&config.paths, &config.limits);
    let isolation = config.settings.app_component_isolation;
    let paths = &config.paths;
    let mut instances = BTreeMap::new();
    let mut bindings = BTreeMap::new();
    let mut app_instances: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut errors = BTreeMap::new();
    for app in catalog.apps.values() {
        let mut ids = Vec::new();
        if !app.errors.is_empty() {
            errors.insert(app.id.clone(), app.errors.clone());
        }
        for binding in &app.bindings {
            let config_bytes = catalog::effective_app_component_config(
                paths,
                &app.id,
                &binding.dep_id,
                &binding.install.dir,
                &binding.install.manifest,
            );
            let fingerprint = store::config_fingerprint(&config_bytes);
            let isolation_app = isolation.then_some(app.id.as_str());
            let dir = store::instance_dir(
                paths,
                &binding.install.identity,
                &fingerprint,
                isolation_app,
            );
            let config_path = store::instance_config(&dir);
            if let Err(error) = catalog::write_component_config(&config_path, &config_bytes) {
                warnings.push(format!(
                    "component instance {}: {}",
                    binding.dep_id,
                    error.detail()
                ));
                continue;
            }
            let slot_id = catalog::instance_slot_id(
                &binding.install.identity,
                &fingerprint,
                &app.id,
                isolation,
            );
            let mut service = binding.template.clone();
            service.id = slot_id.clone();
            service.kind = Kind::Plugin;
            service.install_dir = Some(dir.to_string_lossy().to_string());
            service.config = Some(config_path.to_string_lossy().to_string());
            service.enabled = true;
            inject_config_env(&mut service, &config_path);
            instances.insert(
                slot_id.clone(),
                InstanceMeta {
                    service,
                    dep_id: binding.dep_id.clone(),
                    identity: binding.install.identity.clone(),
                    config_fingerprint: fingerprint,
                    config_path,
                },
            );
            bindings.insert((app.id.clone(), binding.dep_id.clone()), slot_id.clone());
            ids.push(slot_id);
        }
        app_instances.insert(app.id.clone(), ids);
    }
    DesiredComponents {
        catalog,
        instances,
        bindings,
        app_instances,
        errors,
        warnings,
    }
}

pub(crate) fn is_component_app(service: &Service) -> bool {
    service
        .impl_ref
        .as_ref()
        .is_some_and(|reference| reference.tag == "component")
}

impl Supervisor {
    /// 启动装配时装载组件目录并建好实例槽（不启动进程）；`start_enabled` 再拉起。
    pub(crate) fn load_components_initial(&mut self) {
        self.load_components(0, false);
    }

    fn component_aliases(&self, slot_id: &str) -> Vec<String> {
        self.components
            .bindings
            .iter()
            .filter(|(_, id)| id.as_str() == slot_id)
            .map(|((app, dep), _)| catalog::ui_scope(app, dep))
            .collect()
    }

    fn install_component_notifier(&mut self, slot_id: &str) {
        let aliases = self.component_aliases(slot_id);
        let base = slot_id.to_string();
        let notifier = self.notifier.clone();
        let Some(slot) = self.slots.get_mut(slot_id) else {
            return;
        };
        slot.set_notifier(Arc::new(move |method, params| {
            notifier(&base, method, params);
            for alias in &aliases {
                notifier(alias, method, params);
            }
        }));
    }

    /// 对齐组件实例：新引用启动，失去引用的实例请求停止，停止后清理。
    pub(crate) fn load_components(&mut self, now: u64, start: bool) {
        let DesiredComponents {
            catalog,
            instances: desired,
            bindings,
            app_instances,
            errors,
            warnings,
        } = desired_instances(&self.config);
        for warning in warnings {
            warn!("component: {}", warning);
        }
        let fingerprint = component_fingerprint(&self.config.paths);
        // 1. 丢掉不再被引用的实例；运行中的先请求停止，进入 retiring。
        let old_desired: Vec<String> = self.components.desired.iter().cloned().collect();
        for id in old_desired {
            if desired.contains_key(&id) {
                continue;
            }
            let active = self
                .slots
                .get(&id)
                .map(|slot| !matches!(slot.machine.state, State::Stopped | State::Failed))
                .unwrap_or(false);
            if active {
                if let Some(slot) = self.slots.get_mut(&id) {
                    slot.request_stop(now, StopReason::Stop);
                }
                self.components.retiring.insert(id);
            } else {
                self.retire_component_slot(&id);
            }
        }
        // 2. 新增缺失实例槽；之前退休又恢复引用的复用原槽。
        let new_ids: Vec<String> = desired.keys().cloned().collect();
        for id in &new_ids {
            let meta = desired.get(id).expect("new id from desired").clone();
            let existed = self.components.instances.contains_key(id);
            if !existed {
                if let Some(mut slot) = self.factory.build(&meta.service) {
                    slot.set_initial_state(State::Stopped);
                    self.slots.insert(id.clone(), slot);
                }
                self.components.instances.insert(id.clone(), meta);
            } else if let Some(existing) = self.components.instances.get_mut(id) {
                // 同一实例 id 的元数据由身份与配置指纹唯一决定；保留旧槽，只刷新模板。
                existing.service = meta.service;
            }
            let was_retiring = self.components.retiring.remove(id);
            if start || was_retiring {
                let should_start = self
                    .slots
                    .get(id)
                    .map(|slot| slot.machine.state == State::Stopped)
                    .unwrap_or(false);
                if should_start {
                    if let Some(slot) = self.slots.get_mut(id) {
                        slot.apply(Event::Start, now);
                    }
                }
            }
        }
        // 3. 更新路由/别名与目录。先更新 bindings 再装 notifier。
        self.components.catalog = catalog;
        self.components.desired = new_ids.into_iter().collect();
        self.components.bindings = bindings;
        self.components.app_instances = app_instances;
        self.components.errors = errors;
        self.components.fingerprint = fingerprint;
        let mut notifier_ids: Vec<String> = self.components.desired.iter().cloned().collect();
        notifier_ids.extend(self.components.retiring.iter().cloned());
        for id in notifier_ids {
            if self.slots.contains_key(&id) {
                self.install_component_notifier(&id);
            }
        }
        if !self.components.desired.is_empty() || !self.components.retiring.is_empty() {
            self.catalog_dirty = true;
        }
    }

    fn retire_component_slot(&mut self, id: &str) {
        let config_path = self
            .components
            .instances
            .get(id)
            .map(|meta| meta.config_path.clone());
        self.slots.remove(id);
        self.components.instances.remove(id);
        self.components.retiring.remove(id);
        self.components.desired.remove(id);
        runtime::remove(id, &self.config.paths);
        self.persisted.remove(id);
        self.drop_hook_lane(id);
        // 实例不再被任何应用引用：连同它的实例配置目录一起清掉，避免旧配置
        // 目录在磁盘上越积越多。
        if let Some(config_path) = config_path {
            if let Some(dir) = config_path.parent() {
                let _ = fs::remove_dir_all(dir);
                let mut parent = dir.parent().map(Path::to_path_buf);
                for _ in 0..3 {
                    let Some(current) = parent else { break };
                    if fs::remove_dir(&current).is_err() {
                        break;
                    }
                    parent = current.parent().map(Path::to_path_buf);
                }
            }
        }
    }

    /// 每轮 tick 检查组件指纹；变了就重扫对齐。
    pub(crate) fn maybe_refresh_components(&mut self, now: u64) {
        let current = component_fingerprint(&self.config.paths);
        if current != self.components.fingerprint {
            self.load_components(now, true);
        }
    }

    /// 清理已经停稳的退休实例槽。
    pub(crate) fn cleanup_retiring_components(&mut self) {
        let retiring: Vec<String> = self.components.retiring.iter().cloned().collect();
        for id in retiring {
            let settled = self
                .slots
                .get(&id)
                .map(|slot| matches!(slot.machine.state, State::Stopped | State::Failed))
                .unwrap_or(true);
            if settled {
                if self.components.desired.contains(&id) {
                    self.components.retiring.remove(&id);
                } else {
                    self.retire_component_slot(&id);
                }
            }
        }
    }

    /// 启动装配后拉起所有期望实例（只从 Stopped 拉起，不复活 Failed）。
    pub(crate) fn start_components(&mut self, clock: &Clock) {
        let ids: Vec<String> = self
            .components
            .desired
            .iter()
            .filter(|id| {
                self.slots
                    .get(*id)
                    .is_some_and(|slot| slot.machine.state == State::Stopped)
            })
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        let budget = self.component_action_budget(&ids);
        let deadline = clock
            .now()
            .mono_ms
            .saturating_add(START_TIMEOUT_MS)
            .saturating_add(budget)
            .saturating_add(1_000);
        if let Err(error) = self.start_layer(&ids, deadline, clock) {
            error!("components: {}", error);
        }
    }

    fn component_action_budget(&self, ids: &[String]) -> u64 {
        ids.iter()
            .filter_map(|id| self.components.instances.get(id))
            .filter_map(|meta| meta.service.lifecycle.as_ref())
            .map(|lifecycle| {
                lifecycle.start.as_ref().map(|a| a.timeout_ms).unwrap_or(0)
                    + lifecycle
                        .started
                        .as_ref()
                        .map(|a| a.timeout_ms)
                        .unwrap_or(0)
            })
            .max()
            .unwrap_or(0)
    }

    /// 某实例声明了生命周期动作时的启动预算（`lifecycle` 里给 start_deadline 用）。
    pub(crate) fn component_start_budget(&self, id: &str) -> u64 {
        self.component_action_budget(&[id.to_string()])
    }

    /// 某实例的 stop action 超时预算。
    pub(crate) fn component_stop_budget(&self, id: &str) -> u64 {
        self.components
            .instances
            .get(id)
            .and_then(|meta| meta.service.lifecycle.as_ref())
            .and_then(|lifecycle| lifecycle.stop.as_ref())
            .map(|action| action.timeout_ms)
            .unwrap_or(0)
    }

    /// 某应用当前引用的目标组件实例 id（用于 start/stop app）。
    pub(crate) fn component_app_slot_ids(&self, app_id: &str) -> Vec<String> {
        let Some(ids) = self.components.app_instances.get(app_id) else {
            return Vec::new();
        };
        ids.iter()
            .filter(|id| {
                self.components
                    .instances
                    .get(*id)
                    .map(|meta| !meta.service.is_tool_only())
                    .unwrap_or(false)
            })
            .cloned()
            .collect()
    }

    /// 一个组件应用是否整体在运行（`is_running` 的无时钟投影）。
    pub(crate) fn component_app_running(&self, app_id: &str) -> bool {
        let Some(ids) = self.components.app_instances.get(app_id) else {
            return false;
        };
        if ids.is_empty() {
            return false;
        }
        ids.iter().any(|id| {
            self.components
                .instances
                .get(id)
                .map(|meta| meta.service.is_tool_only())
                .unwrap_or(false)
                || self
                    .slots
                    .get(id)
                    .map(|slot| !matches!(slot.machine.state, State::Stopped | State::Failed))
                    .unwrap_or(false)
        })
    }

    fn is_component_app_service(&self, id: &str) -> bool {
        self.registry.get(id).is_some_and(is_component_app)
    }

    /// 复合应用条目的 start 计划：拉起它当前引用的组件实例槽。
    pub(crate) fn component_start_plan(
        &mut self,
        id: &str,
        clock: &Clock,
    ) -> Result<Option<StartPlan>, ProblemError> {
        if !self.is_component_app_service(id) {
            return Ok(None);
        }
        let ids = self.component_app_slot_ids(id);
        let layers = if ids.is_empty() {
            Vec::new()
        } else {
            vec![ids]
        };
        let mut plan = StartPlan {
            id: id.to_string(),
            layers,
            next: 0,
            deadline: 0,
            pending: Vec::new(),
        };
        self.start_plan_next(&mut plan, clock)?;
        Ok(Some(plan))
    }

    pub(crate) fn component_stop_settled(&self, ids: &[String]) -> bool {
        ids.iter().all(|slot_id| {
            self.slots
                .get(slot_id)
                .map(|slot| matches!(slot.machine.state, State::Stopped | State::Failed))
                .unwrap_or(true)
        })
    }

    /// 复合应用条目的 stop 计划：停止它当前引用的全部组件实例。
    pub(crate) fn component_stop_plan(&mut self, id: &str, clock: &Clock) -> Option<StopPlan> {
        if !self.is_component_app_service(id) {
            return None;
        }
        let shared: BTreeSet<String> = self
            .components
            .bindings
            .iter()
            .filter(|((app, _), _)| app != id)
            .map(|(_, slot_id)| slot_id.clone())
            .collect();
        let ids: Vec<String> = self
            .component_app_slot_ids(id)
            .into_iter()
            .filter(|slot_id| !shared.contains(slot_id))
            .collect();
        let now = clock.now();
        for slot_id in &ids {
            if let Some(slot) = self.slots.get_mut(slot_id) {
                slot.request_stop(now.mono_ms, StopReason::Stop);
            }
        }
        let done = ids.iter().all(|slot_id| {
            self.slots
                .get(slot_id)
                .map(|slot| matches!(slot.machine.state, State::Stopped | State::Failed))
                .unwrap_or(true)
        });
        let budget = ids
            .iter()
            .map(|slot_id| self.stop_action_budget(slot_id))
            .max()
            .unwrap_or(0);
        let deadline = if done {
            0
        } else {
            now.mono_ms
                .saturating_add(STOP_TIMEOUT_MS)
                .saturating_add(KILL_TIMEOUT_MS)
                .saturating_add(budget)
                .saturating_add(1_000)
        };
        Some(StopPlan {
            id: id.to_string(),
            deadline,
            done,
            component_ids: ids,
        })
    }

    /// 按 `<app>.<dep>.<cap>` 找到该应用当前配置对应的实例并调用。
    pub(crate) fn component_call(
        &mut self,
        app: &Service,
        mut invocation: Invocation,
        events: Option<EventSink>,
        done: ReplySink,
    ) -> Outcome {
        let name = invocation.capability.as_str().to_string();
        let Some((dep, capability)) = name.split_once('.') else {
            return Outcome::Rejected(Rejection::UnknownCapability { capability: name });
        };
        let key = (app.id.clone(), dep.to_string());
        let Some(slot_id) = self.components.bindings.get(&key).cloned() else {
            return Outcome::Rejected(Rejection::UnknownCapability { capability: name });
        };
        let Some(meta) = self.components.instances.get(&slot_id).cloned() else {
            return Outcome::SlotFailed(Failure::new(
                Class::NotRunning,
                Retry::Never,
                format!("component {} of {} is not running", dep, app.id),
            ));
        };
        invocation.capability = CapabilityName::new(capability);
        invoke::call(self, &meta.service, invocation, None, events, done)
    }
}

#[cfg(test)]
mod tests {
    use super::is_component_app;

    #[test]
    fn component_app_tag_is_recognised() {
        let mut service = crate::kernel::fixtures::test_service();
        assert!(!is_component_app(&service));
        service.impl_ref = Some(crate::kernel::contract::ImplRef {
            tag: "component".into(),
            binding: serde_json::json!({"app": "demo"}),
        });
        assert!(is_component_app(&service));
    }

    #[test]
    fn scoped_bridge_names_are_namespaced_once() {
        assert_eq!(
            crate::manage::scoped_bridge_name("app:dep", "echo").as_deref(),
            Some("app.dep.echo")
        );
        assert_eq!(
            crate::manage::scoped_bridge_name("app:dep", "dep.echo").as_deref(),
            Some("app.dep.echo")
        );
        assert_eq!(
            crate::manage::scoped_bridge_name("app:dep", "app.dep.echo").as_deref(),
            Some("app.dep.echo")
        );
        assert!(crate::manage::scoped_bridge_name("plain", "echo").is_none());
    }
}
