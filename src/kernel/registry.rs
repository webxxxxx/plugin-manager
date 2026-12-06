use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::kernel::contract::{
    Capability as KernelCapability, Contract, ImplRef, Limits as KernelLimits, Obligations,
    ServiceId,
};
use crate::kernel::failure::{Class, Problem, ProblemError};

mod modes;
mod ready;

// The module surface stays where callers outside `registry` can name it. A
// binary crate reports two of these re-exports as unused because no path
// outside the crate reaches them; that is not the same as them being dead.
#[allow(unused_imports)]
pub use modes::{valid_capability_name, Mode, Modes};
#[allow(unused_imports)]
pub use ready::{probe_address, ready_from, Ready, ReadyError};

/// The built-in core service id; reserved against `services.d` definitions.
pub const RESERVED_ID: &str = "svc";

/// The daemon's own MCP management namespace (`svcd.*`, #420). It is reserved
/// like [`RESERVED_ID`] because the management tools and a service's tools share
/// one `tools/list`: a service named `svcd` would collide with `svcd.start`.
pub const RESERVED_DAEMON_ID: &str = "svcd";

/// The launcher tag a flow service carries (#497). The loader registers the
/// service with this tag; #498 registers the launcher that answers calls, so
/// until then a call fails with `ImplementationError` ("no launcher is
/// registered for tag \"composite\"").
pub const COMPOSITE_TAG: &str = "composite";

/// Whether `id` names something the daemon owns rather than a manageable
/// service. Reserved ids (svc, svcd, builtin file/script/url) are rejected by
/// `services.d` definitions.
pub const RESERVED_BUILTIN_IDS: &[&str] = &["file", "script", "url"];

pub fn is_reserved_id(id: &str) -> bool {
    id == RESERVED_ID
        || id == RESERVED_DAEMON_ID
        || (cfg!(feature = "flow") && RESERVED_BUILTIN_IDS.contains(&id))
}

/// The service/plugin id charset. The identity ends up in directory names,
/// file names, URL path segments and MCP tool names, so it stays ASCII and
/// lower case.
pub fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.chars()
            .next()
            .map(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            .unwrap_or(false)
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Core,
    /// 由 .spk 安装路径写入（`kind=plugin`）；core 服务来自 `services.d`。
    /// 缺省值就是它：清单不写 `kind` 的包是插件（ADR-0050 修订）。
    #[default]
    Plugin,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Core => "core",
            Kind::Plugin => "plugin",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    #[default]
    Stopped,
    Starting,
    Running,
    Stopping,
    Backoff,
    Failed,
}

/// Crash-restart policy. `enabled` only decides whether a service starts at
/// boot; this decides what happens after it exits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Restart {
    /// Restart after any exit, including a clean one.
    Always,
    /// Restart only after a failed exit (non-zero code or signal).
    #[default]
    OnFailure,
    /// Never restart; a clean or failed exit both stop the service.
    Never,
}

impl Restart {
    pub fn as_str(self) -> &'static str {
        match self {
            Restart::Always => "always",
            Restart::OnFailure => "on-failure",
            Restart::Never => "never",
        }
    }
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Stopped => "stopped",
            State::Starting => "starting",
            State::Running => "running",
            State::Stopping => "stopping",
            State::Backoff => "backoff",
            State::Failed => "failed",
        }
    }
}

/// Default and maximum budgets for a lifecycle action. The start action is
/// supervised under the state machine's start timeout; its own `timeout` is
/// kept for parity with a core definition and is not armed separately.
pub const HOOK_START_TIMEOUT_MS: u64 = 30_000;
/// The post-ready action gets a shorter default: the process is already up and
/// a stuck hook keeps `starting` visible. The start request budgets for it.
pub const HOOK_STARTED_TIMEOUT_MS: u64 = 15_000;
pub const HOOK_STOP_TIMEOUT_MS: u64 = 10_000;
pub const HOOK_STATUS_TIMEOUT_MS: u64 = 5_000;
/// A capability hook is one call: the caller waits for it, so its default is
/// the same order as a management request, not a lifecycle window.
pub const HOOK_CALL_TIMEOUT_MS: u64 = 10_000;
pub const HOOK_TIMEOUT_MAX_MS: u64 = 300_000;
pub const HOOK_STATUS_TIMEOUT_MAX_MS: u64 = 30_000;

/// A resolved host interpreter. `path` is absolute and was validated when the
/// plugin was installed, so the supervisor runs the same binary that passed the
/// version check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interpreter {
    pub path: String,
    pub args: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exec {
    pub path: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub ready: Ready,
    /// 包在清单里声明的执行模式（#624），装载期解析后只留运行时判定所需的
    /// 两个位。默认 [`Modes::SERVICE`]；工具型包由 [`Modes::is_tool_only`]
    /// 判定为不建监督槽。
    pub modes: Modes,
    /// Present when `path` is a script the daemon must run through an interpreter.
    pub interpreter: Option<Interpreter>,
}

/// One lifecycle hook for a core service. `timeout_ms` bounds the action's own
/// window: the start action runs before the process exists, the started action
/// runs after the process is ready, and stop/status bound themselves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hook {
    pub path: String,
    pub args: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub timeout_ms: u64,
    /// Present when `path` is a script the daemon must run through an interpreter.
    pub interpreter: Option<Interpreter>,
}

/// Optional actions around the supervised process, declared by a service
/// definition or an `.spk` manifest.
///
/// `start` is preparation: it runs before every spawn, must exit, and a failure
/// means the process is never spawned (#323). `started` is the post-ready step:
/// it runs once the instance is ready and before the service is reported
/// `running`, and a failure fails this start. `stop` runs after the process is
/// gone, on every exit path. `status` is a probe run by `svc status`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lifecycle {
    pub start: Option<Hook>,
    pub started: Option<Hook>,
    pub stop: Option<Hook>,
    pub status: Option<Hook>,
}

#[derive(Clone, Debug)]
pub struct Service {
    pub id: String,
    pub kind: Kind,
    pub version: String,
    /// Plugin protocol version: 1 = LF-delimited NDJSON, 2 = length-prefixed.
    pub protocol: u32,
    /// definition 里的描述。接进注册表是为了让定义完整；今天还没有对外面读它
    /// （`svc describe` 尚未做）。
    #[allow(dead_code)]
    pub desc: String,
    /// Human-facing name from a plugin manifest (`name`); `None` for core
    /// services and for plugins that only ship an id. Never used for lookup:
    /// every path, tool name and log file keys off [`Service::id`].
    pub display_name: Option<String>,
    /// 展示分类（#513）：作者在插件清单或服务/flow 定义里声明的单个 slug。
    /// `None` 表示没声明；投影时由 [`Service::category_label`] 补 `builtin` / `other`。
    pub category: Option<String>,
    pub deps: Vec<String>,
    /// The only description of the service's callable surface. Built at load;
    /// runtime code reads this instead of a second capability vector.
    pub contract: Contract,
    /// The runtime carrier selected by the assembly point. `None` keeps the
    /// supervised-slot path; the builtin `svc` names `tag=builtin`.
    pub impl_ref: Option<ImplRef>,
    /// Used by the supervisor when it spawns a service (core or plugin).
    pub exec: Option<Exec>,
    /// Optional lifecycle commands; core definitions and schema-2 plugins use them.
    pub lifecycle: Option<Lifecycle>,
    /// Capabilities delivered by a one-shot hook instead of the protocol
    /// channel, by capability name (#342).
    ///
    /// A plugin with `exec.ready = "exec"` or `"port"` has no channel, so a
    /// capability can only be a short-lived action: the host runs the hook once
    /// per call, `arguments` on stdin, the result JSON on stdout. A channel peer
    /// keeps this map empty unless the package also declares `tool` (#624), in
    /// which case the host may choose per call.
    pub capability_hooks: std::collections::BTreeMap<String, Hook>,
    /// Boot-start flag (`[auto]` in `svc list`); not the crash-restart policy.
    pub enabled: bool,
    /// Crash-restart policy; independent of the boot flag.
    pub restart: Restart,
    /// A one-shot service: a *successful* exit means "the work is done", so it
    /// stays `Running` with no pid (systemd's `RemainAfterExit`). `svc start`
    /// runs it again and `svc stop` only runs the stop action.
    pub remain_after_exit: bool,
    /// Device compatibility list (schema-3 plugins); `None` means universal.
    pub compat: Option<crate::platform::compat::CompatSpec>,
    pub state: State,
    pub pid: Option<u32>,
    pub since: Option<u64>,
    pub ready_since: Option<u64>,
    pub next_at: Option<u64>,
    pub failures: u32,
    pub last_exit: Option<i32>,
    pub config: Option<String>,
    /// The directory of the installed plugin (`<root>/<id>`): it holds the
    /// current version, the active `config` and the `enabled` marker. `None`
    /// for a core service, which has no install tree.
    pub install_dir: Option<String>,
}

/// The runtime carrier of a service: exactly one owner of its runtime
/// resources (ADR-0015).
///
/// A service is either slot-backed (`exec`, the supervised process) or
/// launcher-backed (`impl_ref`, a registered tag such as `builtin`). A service
/// with neither is still supervised and listed but cannot be called; that shape
/// is legal, a service with both is not. A tool-only package (`modes` = `tool`)
/// keeps its `exec` for the one-shot calls but never gets a supervised slot, so
/// it is [`Carrier::Tool`], not [`Carrier::Slot`] (#624).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Carrier {
    /// The supervised slot owns the process (`exec`).
    Slot,
    /// A launcher owns the implementation (`impl_ref.tag`).
    Launcher,
    /// A tool-only package: no slot, one short-lived process per call.
    Tool,
    /// No callable carrier; only supervision applies.
    None,
}

/// Why a service has no single runtime carrier. The only illegal shape today is
/// both carriers at once; keep it typed so the rule is testable on its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CarrierError {
    /// `exec` and `impl_ref` are both set: two owners for one service.
    Conflict,
}

impl std::fmt::Display for CarrierError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CarrierError::Conflict => write!(
                formatter,
                "declares both exec and impl_ref; a service is either slot-backed or launcher-backed"
            ),
        }
    }
}

/// Build the one callable description for a service at load time. The managed
/// `Contract` is immutable for the life of the entry; runtime code never
/// constructs a second surface.
///
/// The carrier decides the failure set: a launcher-backed service is the
/// builtin today, which can report every class. A supervised slot and a
/// tool-only package cannot report `Cancelled` *as their implementation* — the
/// caller drives cancellation, and [`Failure::from_plugin_error`] rejects a
/// plugin-supplied one. The kernel still surfaces the caller-cancel class on
/// those carriers directly; [`normalize`](crate::kernel::contract::normalize)
/// leaves it alone instead of rewriting it into `ImplementationError` (#632).
/// Capability `effect`/`idempotent` stay with the caller that
/// declares the surface; the manifest has no way to express them, so the plugin
/// loader projects the conservative `Write` / non-idempotent pair.
pub(crate) fn contract_for(
    id: &str,
    version: &str,
    caps: Vec<KernelCapability>,
    carrier: Carrier,
    limits: &crate::platform::limits::Limits,
) -> Contract {
    let failures = match carrier {
        Carrier::Launcher => Class::ALL.to_vec(),
        // Cancelled stays out: a plugin may not claim it. Caller cancellation
        // is emitted by the kernel and bypasses normalization.
        Carrier::Slot | Carrier::Tool | Carrier::None => Class::ALL
            .into_iter()
            .filter(|class| *class != Class::Cancelled)
            .collect(),
    };
    let contract = Contract::new(
        ServiceId::new(id),
        version,
        caps,
        Obligations::default(),
        failures,
        KernelLimits {
            default_timeout: limits.default_timeout,
            max_timeout: limits.max_timeout,
            ..KernelLimits::default()
        },
    );
    debug_assert!(
        contract.validate().is_ok(),
        "invalid contract for service {}",
        id
    );
    contract
}

impl Service {
    /// 展示分类（#513）：声明值 → 内置 `builtin` → 未声明 `other`。
    ///
    /// 三个出口（`flow.targets`、`/api/v1/services`、插件详情）共用这一条口径，
    /// 所以投影里永远不会有 null；内置能力按载体标签判定，不靠 id 列表。
    pub fn category_label(&self) -> &str {
        if let Some(category) = self.category.as_deref() {
            return category;
        }
        if self.is_builtin() {
            crate::kernel::category::BUILTIN
        } else {
            crate::kernel::category::label(None)
        }
    }

    /// 宿主自己装进注册表的内置能力（`svc` / `file` / `script` / `url`）。
    pub fn is_builtin(&self) -> bool {
        self.impl_ref
            .as_ref()
            .is_some_and(|reference| reference.tag == "builtin")
    }

    /// ADR-0015's invariant: `exec` and `impl_ref` are mutually exclusive.
    /// Both empty is allowed (the service is supervised but not callable).
    /// A tool-only package has `exec` (for its one-shot calls) but no slot, so
    /// it reports [`Carrier::Tool`] instead of [`Carrier::Slot`] (#624).
    pub fn carrier(&self) -> Result<Carrier, CarrierError> {
        match (self.exec.as_ref(), self.impl_ref.is_some()) {
            (Some(exec), false) if exec.modes.is_tool_only() => Ok(Carrier::Tool),
            (Some(_), false) => Ok(Carrier::Slot),
            (None, true) => Ok(Carrier::Launcher),
            (None, false) => Ok(Carrier::None),
            (Some(_), true) => Err(CarrierError::Conflict),
        }
    }

    /// Whether this service is a tool-only package (`modes` = `tool`) (#624).
    pub fn is_tool_only(&self) -> bool {
        matches!(self.carrier(), Ok(Carrier::Tool))
    }
}

/// The collision message both insert paths use. The display name is what an
/// operator recognizes in the console, so it has to be named — the two
/// services may look identical by id alone (#260).
fn duplicate_id(incoming: &Service, existing: &Service) -> String {
    duplicate_message(&incoming.id, &incoming.display_name, existing)
}

fn duplicate_message(id: &str, display_name: &Option<String>, existing: &Service) -> String {
    let label = |name: &Option<String>| {
        name.as_deref()
            .map(|name| format!(" (display name {})", name))
            .unwrap_or_default()
    };
    format!(
        "duplicate service id \"{}\"{} conflicts with \"{}\"{}",
        id,
        label(display_name),
        existing.id,
        label(&existing.display_name)
    )
}

/// The loaded services, keyed by id. `Clone` exists for management methods that
/// must validate a candidate definition without mutating the live registry
/// (`flow.validate` / `flow.upsert`, #508): the clone runs the loader's own
/// resolve pass, so validation and load cannot drift.
#[derive(Clone, Default)]
pub struct Registry {
    services: BTreeMap<String, Service>,
}

impl Registry {
    pub fn new() -> Self {
        Registry::default()
    }

    pub fn with_builtin(limits: &crate::platform::limits::Limits) -> Self {
        let mut registry = Registry::new();
        registry
            .insert(Service::builtin_svc(limits))
            .expect("the built-in svc id is inserted exactly once");
        registry
            .insert(Service::builtin_file(limits))
            .expect("the built-in file id is inserted exactly once");
        registry
            .insert(Service::builtin_script(limits))
            .expect("the built-in script id is inserted exactly once");
        registry
            .insert(Service::builtin_url(limits))
            .expect("the built-in url id is inserted exactly once");
        registry
    }

    /// Bind the builtin capabilities to their runtime policy (the data dir is
    /// not part of a service definition). Called by the supervisor's reload.
    pub fn configure_builtins(&mut self, config: &crate::platform::config::Config) {
        // The binding carries the global default (`<data>/temp`) and the
        // configured extras. A flow or plugin caller adds its own data
        // directory at call time; an external caller gets temp plus extras.
        let temp = config.paths.temp_dir.clone();
        let data_dir = config.paths.data_dir.to_string_lossy().to_string();
        let mut roots = vec![temp.clone()];
        for root in config.settings.file_roots.clone().unwrap_or_default() {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        if let Some(service) = self.services.get_mut("file") {
            if let Some(spec) = service.impl_ref.as_mut() {
                spec.binding = json!({ "roots": roots, "data": data_dir });
            }
        }
        let mut script_roots = vec![temp.clone()];
        for path in config.settings.script_allow.clone().unwrap_or_default() {
            if !script_roots.contains(&path) {
                script_roots.push(path);
            }
        }
        if let Some(service) = self.services.get_mut("script") {
            if let Some(spec) = service.impl_ref.as_mut() {
                spec.binding = json!({ "roots": script_roots, "data": data_dir, "cwd": temp });
            }
        }
    }

    /// The only door for a new service. Everything that can produce a Service
    /// (definitions, drop-in scripts, plugins, the builtin) comes through here,
    /// so the carrier invariant is enforced once and cannot be bypassed by a new
    /// loader.
    pub fn insert(&mut self, service: Service) -> Result<(), String> {
        if let Some(existing) = self.services.get(&service.id) {
            return Err(duplicate_id(&service, existing));
        }
        self.check_carrier(&service)?;
        self.check_identity(&service)?;
        self.services.insert(service.id.clone(), service);
        Ok(())
    }

    /// Insert a service, or replace one this loader owns. A plugin may replace
    /// a plugin on upgrade, but it never takes over a core service (or the
    /// builtin): that collision is the registry's `duplicate service id`
    /// verdict, with display names for both sides (#260).
    /// The collision message an install shows when the id belongs to a service
    /// the daemon owns. The incoming display name comes from the package, so
    /// the check runs before the `Service` exists.
    pub fn core_conflict(&self, id: &str, display_name: Option<&str>) -> Option<String> {
        self.services
            .get(id)
            .filter(|existing| existing.kind != Kind::Plugin)
            .map(|existing| {
                let display = display_name.filter(|name| *name != id).map(str::to_string);
                duplicate_message(id, &display, existing)
            })
    }

    /// Replace one definition. An existing entry may only be replaced by its own
    /// kind: a plugin upgrades a plugin, and a core package upgrades the core it
    /// replaces. Whether that core replacement is legitimate (a host-managed
    /// package, not a `services.d` definition) is the daemon's call — see
    /// `Daemon::reject_core_service`.
    pub fn insert_or_replace(&mut self, service: Service) -> Result<(), String> {
        if let Some(existing) = self.services.get(&service.id) {
            if existing.kind != service.kind {
                return Err(duplicate_id(&service, existing));
            }
        }
        self.replace(service)
    }

    /// Replace an existing service with the same validation as insert. The
    /// registry is left untouched when the replacement is rejected, so a reload
    /// can log and skip instead of dropping a live service.
    pub fn replace(&mut self, service: Service) -> Result<(), String> {
        self.check_carrier(&service)?;
        self.check_identity(&service)?;
        self.services.insert(service.id.clone(), service);
        Ok(())
    }

    fn check_carrier(&self, service: &Service) -> Result<(), String> {
        service
            .carrier()
            .map(|_| ())
            .map_err(|error| format!("service \"{}\" {}", service.id, error))
    }

    /// The contract is the callable identity, not a parallel copy: a registry
    /// entry whose contract names another service would route calls and
    /// diagnostics to the wrong id.
    fn check_identity(&self, service: &Service) -> Result<(), String> {
        if service.contract.id.as_str() != service.id {
            return Err(format!(
                "service \"{}\": contract names \"{}\"",
                service.id,
                service.contract.id.as_str()
            ));
        }
        if service.contract.version != service.version {
            return Err(format!(
                "service \"{}\": contract version \"{}\" does not match \"{}\"",
                service.id, service.contract.version, service.version
            ));
        }
        Ok(())
    }

    pub fn remove(&mut self, id: &str) -> Option<Service> {
        self.services.remove(id)
    }

    pub fn get(&self, id: &str) -> Option<&Service> {
        self.services.get(id)
    }

    /// Mutable access for flags that are not part of the carrier invariant
    /// (`enabled`, live state). Replacing a whole service goes through
    /// `replace` so the invariant still holds.
    pub fn get_mut(&mut self, id: &str) -> Option<&mut Service> {
        self.services.get_mut(id)
    }

    pub fn values(&self) -> impl Iterator<Item = &Service> {
        self.services.values()
    }

    /// The services svcd supervises. The built-in `svc` is svcd itself, so it is
    /// not part of the list projection.
    pub fn managed_values(&self) -> impl Iterator<Item = &Service> {
        self.values().filter(|service| !service.is_builtin())
    }

    /// One cycle path (without the repeated head), used to reject definitions at
    /// load and to name the path in the diagnostic.
    pub fn find_cycle(&self) -> Option<Vec<String>> {
        const WHITE: u8 = 0;
        const GRAY: u8 = 1;
        const BLACK: u8 = 2;

        fn visit(
            id: &str,
            registry: &Registry,
            color: &mut BTreeMap<String, u8>,
            stack: &mut Vec<String>,
        ) -> Option<Vec<String>> {
            color.insert(id.to_string(), GRAY);
            stack.push(id.to_string());
            if let Some(service) = registry.services.get(id) {
                for dep in &service.deps {
                    if !registry.services.contains_key(dep) {
                        continue;
                    }
                    match color.get(dep).copied().unwrap_or(WHITE) {
                        WHITE => {
                            if let Some(cycle) = visit(dep, registry, color, stack) {
                                return Some(cycle);
                            }
                        }
                        GRAY => {
                            let start = stack.iter().position(|item| item == dep).unwrap_or(0);
                            return Some(stack[start..].to_vec());
                        }
                        _ => {}
                    }
                }
            }
            stack.pop();
            color.insert(id.to_string(), BLACK);
            None
        }

        let mut color: BTreeMap<String, u8> =
            self.services.keys().map(|id| (id.clone(), WHITE)).collect();
        let ids: Vec<String> = self.services.keys().cloned().collect();
        for id in ids {
            if color.get(&id).copied().unwrap_or(WHITE) == WHITE {
                let mut stack = Vec::new();
                if let Some(cycle) = visit(&id, self, &mut color, &mut stack) {
                    return Some(cycle);
                }
            }
        }
        None
    }

    /// The dependency closure of `ids`, cut into start layers (dependencies
    /// first, independent services in the same layer). Missing dependencies are
    /// named in one error; `find_cycle` should have rejected cycles already, but
    /// the defensive branch reports one instead of looping.
    pub fn start_layers(&self, ids: &[String]) -> Result<Vec<Vec<String>>, ProblemError> {
        let (closure, missing) = self.dependency_closure(ids);
        if !missing.is_empty() {
            return Err(ProblemError::new(
                Problem::MissingDependency,
                format!("missing dependencies: {}", missing.join(", ")),
            ));
        }

        let mut remaining = closure;
        let mut layers = Vec::new();
        while !remaining.is_empty() {
            let layer: Vec<String> = remaining
                .iter()
                .filter(|id| {
                    self.get(id)
                        .map(|service| service.deps.iter().all(|dep| !remaining.contains(dep)))
                        .unwrap_or(false)
                })
                .cloned()
                .collect();
            if layer.is_empty() {
                return Err(ProblemError::new(Problem::Internal, "dependency cycle"));
            }
            for id in &layer {
                remaining.remove(id);
            }
            layers.push(layer);
        }
        Ok(layers)
    }

    /// Every dependency of `id` that is absent from the registry, transitively.
    pub fn missing_dependencies(&self, id: &str) -> Vec<String> {
        self.dependency_closure(&[id.to_string()]).1
    }

    fn dependency_closure(&self, ids: &[String]) -> (BTreeSet<String>, Vec<String>) {
        let mut closure = BTreeSet::new();
        let mut stack = ids.to_vec();
        let mut missing = BTreeSet::new();
        while let Some(id) = stack.pop() {
            if !closure.insert(id.clone()) {
                continue;
            }
            if let Some(service) = self.get(&id) {
                for dependency in &service.deps {
                    if self.get(dependency).is_none() {
                        missing.insert(dependency.clone());
                    } else {
                        stack.push(dependency.clone());
                    }
                }
            }
        }
        (closure, missing.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::contract::{CapabilityName, Effect};
    use serde_json::json;

    #[test]
    fn configure_builtins_binds_temp_configured_roots_and_the_data_dir() {
        let dir = crate::platform::test_support::TempDir::new();
        let extra_file = dir.0.join("files");
        let extra_script = dir.0.join("python3");
        let paths = crate::platform::paths::Paths::under(&dir.0);
        let temp = paths.temp_dir.clone();
        let data = paths.data_dir.clone();
        let config = crate::platform::config::Config::with_paths(
            crate::platform::settings::Settings {
                file_roots: Some(vec![extra_file.clone()]),
                script_allow: Some(vec![extra_script.clone()]),
                ..Default::default()
            },
            None,
            paths,
        );
        let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
        registry.configure_builtins(&config);
        let spec = registry
            .get("file")
            .and_then(|service| service.impl_ref.as_ref())
            .expect("file service");
        assert_eq!(spec.binding["roots"][0].as_str(), temp.to_str());
        assert_eq!(spec.binding["roots"][1].as_str(), extra_file.to_str());
        assert_eq!(
            spec.binding["data"].as_str(),
            Some(data.to_string_lossy().as_ref())
        );
        let script = registry
            .get("script")
            .and_then(|service| service.impl_ref.as_ref())
            .expect("script service");
        assert_eq!(script.binding["roots"][0].as_str(), temp.to_str());
        assert_eq!(script.binding["roots"][1].as_str(), extra_script.to_str());
        assert_eq!(script.binding["cwd"].as_str(), temp.to_str());
        let url = registry
            .get("url")
            .and_then(|service| service.impl_ref.as_ref())
            .expect("url service");
        assert!(url.binding.get("hosts").is_none());
    }

    #[test]
    fn text_and_json_share_the_lowercase_names() {
        let states = [
            (State::Stopped, "stopped"),
            (State::Starting, "starting"),
            (State::Running, "running"),
            (State::Stopping, "stopping"),
            (State::Backoff, "backoff"),
            (State::Failed, "failed"),
        ];
        for (state, name) in states {
            assert_eq!(state.as_str(), name);
            assert_eq!(serde_json::to_value(state).expect("serialize"), json!(name));
        }
        assert_eq!(Kind::Core.as_str(), "core");
        assert_eq!(
            serde_json::to_value(Kind::Core).expect("serialize"),
            json!("core")
        );
        assert_eq!(Kind::Plugin.as_str(), "plugin");
        assert_eq!(
            serde_json::to_value(Kind::Plugin).expect("serialize"),
            json!("plugin")
        );
    }

    #[test]
    fn a_contract_carries_the_carrier_effect_and_failure_set() {
        let cap = KernelCapability {
            name: CapabilityName::new("run"),
            stream: false,
            desc: "run it".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Write,
            idempotent: false,
        };
        let slot = contract_for(
            "demo",
            "1.0.0",
            vec![cap.clone()],
            Carrier::Slot,
            &crate::platform::limits::test_default(),
        );
        let slot_cap = &slot.surface()[0];
        assert_eq!(slot_cap.effect, Effect::Write);
        assert!(!slot_cap.idempotent);
        assert!(!slot.failures.contains(&Class::Cancelled));
        assert_eq!(slot.failures.len(), Class::ALL.len() - 1);
        assert_eq!(
            slot.limits.max_in_flight,
            crate::kernel::contract::MAX_IN_FLIGHT
        );

        let read_cap = KernelCapability {
            effect: Effect::Read,
            stream: false,
            idempotent: true,
            ..cap
        };
        let builtin = contract_for(
            "svc",
            "1.0.0",
            vec![read_cap],
            Carrier::Launcher,
            &crate::platform::limits::test_default(),
        );
        let builtin_cap = &builtin.surface()[0];
        assert_eq!(builtin_cap.effect, Effect::Read);
        assert!(builtin_cap.idempotent);
        assert_eq!(builtin.failures, Class::ALL.to_vec());
    }

    #[test]
    fn the_builtin_service_declares_version_and_health() {
        let service = Service::builtin_svc(&crate::platform::limits::test_default());
        let names: Vec<&str> = service
            .contract
            .surface()
            .iter()
            .map(|cap| cap.name.as_str())
            .collect();
        assert_eq!(names, vec!["health", "version"]);
        assert!(service
            .contract
            .surface()
            .iter()
            .all(|cap| cap.effect == Effect::Read && cap.idempotent));
        assert_eq!(service.contract.failures, Class::ALL.to_vec());
    }

    #[test]
    fn find_cycle_reports_a_path() {
        let mut registry = Registry::new();
        let mut a = slot_backed("a");
        a.deps = vec!["b".into()];
        registry.insert(a).expect("insert a");
        let mut b = slot_backed("b");
        b.deps = vec!["a".into()];
        registry.insert(b).expect("insert b");

        let cycle = registry.find_cycle().expect("cycle");
        assert_eq!(cycle, vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn duplicate_insert_is_rejected() {
        let mut registry = Registry::new();
        let mut first = slot_backed("demo");
        first.display_name = Some("示例插件".into());
        registry.insert(first).expect("first insert");

        let mut second = slot_backed("demo");
        second.display_name = Some("另一个插件".into());
        let error = registry.insert(second).expect_err("duplicate id");

        assert!(error.contains("duplicate service id"));
        assert!(error.contains("示例插件"), "{error}");
        assert!(error.contains("另一个插件"), "{error}");
    }

    #[test]
    fn a_plugin_replaces_a_plugin_but_never_a_core_service() {
        let mut registry = Registry::new();
        let mut core = slot_backed("demo");
        core.kind = Kind::Core;
        registry.insert(core).expect("core");

        let mut plugin = slot_backed("demo");
        plugin.kind = Kind::Plugin;
        plugin.display_name = Some("中文名".into());
        let message = registry
            .core_conflict("demo", Some("中文名"))
            .expect("a core id is a conflict");
        assert!(
            message.starts_with("duplicate service id \"demo\""),
            "{message}"
        );
        assert!(message.contains("中文名"), "{message}");
        let error = registry
            .insert_or_replace(plugin)
            .expect_err("a plugin cannot take over a core id");
        assert!(error.contains("duplicate service id"), "{error}");
        assert_eq!(
            registry.get("demo").map(|service| service.kind),
            Some(Kind::Core)
        );

        // A core package replaces the core it upgrades; the daemon decides
        // whether that entry is a host-managed package.
        let mut newer = slot_backed("demo");
        newer.kind = Kind::Core;
        newer.desc = "core 1.1.0".into();
        registry
            .insert_or_replace(newer)
            .expect("a core upgrade replaces its own kind");
        assert_eq!(
            registry.get("demo").map(|service| service.desc.as_str()),
            Some("core 1.1.0")
        );

        let mut first = slot_backed("panel");
        first.kind = Kind::Plugin;
        registry.insert(first).expect("first plugin");
        let mut second = slot_backed("panel");
        second.kind = Kind::Plugin;
        registry
            .insert_or_replace(second)
            .expect("an upgrade replaces the plugin");
        assert_eq!(
            registry.get("panel").map(|service| service.kind),
            Some(Kind::Plugin)
        );
    }

    #[test]
    fn insert_rejects_a_contract_for_another_service() {
        let mut service = slot_backed("a");
        service.id = "b".into();

        let error = Registry::new()
            .insert(service)
            .expect_err("contract id must match the entry");

        assert!(error.contains("contract names"), "{}", error);
    }

    fn slot_backed(id: &str) -> Service {
        let mut service = Service::builtin_svc(&crate::platform::limits::test_default());
        let contract = contract_for(
            id,
            &service.version,
            service.contract.surface().to_vec(),
            Carrier::Slot,
            &crate::platform::limits::test_default(),
        );
        service.id = id.into();
        service.contract = contract;
        service.impl_ref = None;
        service.exec = Some(Exec {
            modes: Default::default(),
            path: "/bin/true".into(),
            args: Vec::new(),
            env: Default::default(),
            ready: Ready::Exec,
            interpreter: None,
        });
        service
    }

    fn launcher_backed(id: &str) -> Service {
        let mut service = Service::builtin_svc(&crate::platform::limits::test_default());
        let contract = contract_for(
            id,
            &service.version,
            service.contract.surface().to_vec(),
            Carrier::Launcher,
            &crate::platform::limits::test_default(),
        );
        service.id = id.into();
        service.contract = contract;
        service.exec = None;
        service.impl_ref = Some(crate::kernel::contract::ImplRef {
            tag: "builtin".into(),
            binding: json!({}),
        });
        service
    }

    fn two_owners(id: &str) -> Service {
        Service {
            category: None,
            exec: Some(Exec {
                modes: Default::default(),
                path: "/bin/true".into(),
                args: Vec::new(),
                env: Default::default(),
                ready: Ready::Exec,
                interpreter: None,
            }),
            ..launcher_backed(id)
        }
    }

    #[test]
    fn every_carrier_shape_is_single_except_two_owners() {
        assert_eq!(slot_backed("core").carrier(), Ok(Carrier::Slot));
        assert_eq!(launcher_backed("built").carrier(), Ok(Carrier::Launcher));

        let neither = Service {
            category: None,
            exec: None,
            impl_ref: None,
            ..Service::builtin_svc(&crate::platform::limits::test_default())
        };
        assert_eq!(
            neither.carrier(),
            Ok(Carrier::None),
            "a service with neither carrier is legal but not callable"
        );

        assert_eq!(two_owners("bad").carrier(), Err(CarrierError::Conflict));
    }

    #[test]
    fn a_tool_only_package_reports_the_tool_carrier() {
        let mut service = slot_backed("tool");
        service.exec.as_mut().expect("exec").modes = Modes {
            service: false,
            tool: true,
        };
        assert_eq!(service.carrier(), Ok(Carrier::Tool));

        // `["service", "tool"]` is still a supervised service; only a
        // tool-only package loses the slot.
        service.exec.as_mut().expect("exec").modes = Modes {
            service: true,
            tool: true,
        };
        assert_eq!(service.carrier(), Ok(Carrier::Slot));
    }

    #[test]
    fn a_tool_carrier_keeps_the_slot_failure_set() {
        let contract = contract_for(
            "tool",
            "1.0.0",
            Vec::new(),
            Carrier::Tool,
            &crate::platform::limits::test_default(),
        );
        assert!(
            !contract.failures.contains(&Class::Cancelled),
            "a plugin may not claim Cancelled; caller cancellation bypasses the contract"
        );
    }

    #[test]
    fn a_service_with_two_carriers_is_rejected_and_not_stored() {
        let mut registry = Registry::new();
        let error = registry
            .insert(two_owners("bad"))
            .expect_err("both carriers must be rejected");
        assert!(error.contains("both exec and impl_ref"), "{error}");
        assert!(registry.get("bad").is_none());
    }

    #[test]
    fn replace_rejects_a_conflict_and_keeps_the_previous_service() {
        let mut registry = Registry::new();
        registry.insert(slot_backed("demo")).expect("slot-backed");

        let error = registry
            .replace(two_owners("demo"))
            .expect_err("both carriers must be rejected");
        assert!(error.contains("both exec and impl_ref"), "{error}");
        assert_eq!(
            registry.get("demo").map(Service::carrier),
            Some(Ok(Carrier::Slot)),
            "a rejected replacement must leave the old service untouched"
        );
    }

    #[test]
    fn the_builtin_core_and_launcher_shapes_are_still_accepted() {
        let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
        registry.insert(slot_backed("core")).expect("core");
        registry.insert(launcher_backed("built")).expect("launcher");
        assert!(registry.get("svc").is_some());
        assert_eq!(
            registry.get("core").map(Service::carrier),
            Some(Ok(Carrier::Slot))
        );
    }

    fn with_deps(id: &str, deps: &[&str]) -> Service {
        let mut service = slot_backed(id);
        service.deps = deps.iter().map(|dep| dep.to_string()).collect();
        service
    }

    fn registry_of(services: Vec<Service>) -> Registry {
        let mut registry = Registry::new();
        for service in services {
            registry.insert(service).expect("insert");
        }
        registry
    }

    #[test]
    fn start_layers_puts_dependencies_in_earlier_layers() {
        let registry = registry_of(vec![
            with_deps("app", &["base"]),
            with_deps("base", &[]),
            with_deps("independent", &[]),
        ]);

        assert_eq!(
            registry.start_layers(&["app".into()]).expect("layers"),
            vec![vec!["base".to_string()], vec!["app".to_string()],]
        );
    }

    #[test]
    fn start_layers_groups_independent_services_together() {
        let registry = registry_of(vec![with_deps("a", &[]), with_deps("b", &[])]);

        assert_eq!(
            registry
                .start_layers(&["a".into(), "b".into()])
                .expect("layers"),
            vec![vec!["a".to_string(), "b".to_string()]]
        );
    }

    #[test]
    fn start_layers_names_every_missing_dependency() {
        let registry = registry_of(vec![with_deps("app", &["first", "second"])]);

        let error = registry.start_layers(&["app".into()]).expect_err("missing");

        assert_eq!(error.problem, Problem::MissingDependency);
        assert!(error.detail().contains("missing dependencies:"), "{error}");
        assert!(error.detail().contains("first"), "{error}");
        assert!(error.detail().contains("second"), "{error}");
    }

    #[test]
    fn missing_dependencies_lists_only_absent_ids() {
        let mut registry = registry_of(vec![with_deps("app", &["base", "missing"])]);
        registry.insert(with_deps("base", &[])).expect("base");

        assert_eq!(
            registry.missing_dependencies("app"),
            vec!["missing".to_string()]
        );
    }

    #[test]
    fn missing_dependencies_walks_transitively() {
        let registry = registry_of(vec![
            with_deps("app", &["middle"]),
            with_deps("middle", &["missing"]),
        ]);

        assert_eq!(
            registry.missing_dependencies("app"),
            vec!["missing".to_string()]
        );
    }
}
