use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use crate::kernel::registry::valid_id;
use crate::kernel::registry::{
    Exec, Hook, Kind, Lifecycle, Ready, Registry, Restart, Service, State, RESERVED_ID,
};

mod flow;
mod origin;
mod scripts;

pub use origin::{DefinitionDir, DefinitionOrigin};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadIssue {
    /// File name inside its root; `None` means the directory itself failed.
    pub file: Option<String>,
    /// The root the file was read from; `Services` is the historical wording.
    pub directory: DefinitionDir,
    /// Best-effort service id, used to explain a rejected `svc status <id>`.
    pub id: String,
    pub reason: String,
}

impl fmt::Display for LoadIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let root = self.directory.as_str();
        match &self.file {
            Some(file) => write!(f, "{}/{}: {}", root, file, self.reason),
            None => write!(f, "{}: {}", root, self.reason),
        }
    }
}

pub struct Loaded {
    pub registry: Registry,
    pub issues: Vec<LoadIssue>,
    /// The file that declared each id and the root it came from. The flow
    /// resolver runs after plugins are merged and still needs the source for
    /// its `LoadIssue`; the supervisor also projects the root as `flow.list`'s
    /// `source` field.
    pub sources: BTreeMap<String, DefinitionOrigin>,
    /// Loadable flows still living in `services.d` (the legacy layout). The
    /// callers log these on every reload so the migration is visible.
    pub notices: Vec<String>,
}

/// Load the built-in `svc`, `services.d/*.json` and `<data>/flows/*.json`. A
/// rejected definition is skipped with a readable reason; one bad file does not
/// hide the others.
///
/// `services.d` is still scanned for legacy flows (ADR-0050), but `flows` is the
/// only writable location for one. A flow id that appears in both roots resolves
/// to the `flows` copy; the legacy file is reported as an issue so the
/// migration stays visible. A core definition keeps its id: a flow in
/// `data/flows` never shadows a process service.
///
/// The root-owned, 0640 layout is a deployment invariant enforced by the OS
/// package manager; this loader assumes the configuration directory is trusted.
pub fn load_services(
    services_dir: &Path,
    flows_dir: &Path,
    limits: &crate::platform::limits::Limits,
) -> Loaded {
    let mut registry = Registry::with_builtin(limits);
    let mut issues = Vec::new();
    let mut sources: BTreeMap<String, DefinitionOrigin> = BTreeMap::new();

    load_definition_dir(
        services_dir,
        DefinitionDir::Services,
        &mut registry,
        &mut issues,
        &mut sources,
        limits,
    );
    scripts::load_scripts(services_dir, &mut registry, &mut issues, &sources, limits);
    // Flows load last: a flow never takes an id a core definition or a drop-in
    // script already owns, and between two flow files the new root wins.
    load_definition_dir(
        flows_dir,
        DefinitionDir::Flows,
        &mut registry,
        &mut issues,
        &mut sources,
        limits,
    );

    // A cycle is rejected at load, as the spec requires, but only the services
    // that participate in it are dropped. Removing each cycle terminates.
    while let Some(cycle) = registry.find_cycle() {
        if cycle.iter().any(|id| id == RESERVED_ID) {
            break;
        }
        let path = format!("{} -> {}", cycle.join(" -> "), cycle[0]);
        for id in cycle {
            let is_flow = registry.get(&id).is_some_and(is_flow_service);
            let origin = sources.get(&id);
            registry.remove(&id);
            issues.push(LoadIssue {
                file: origin.map(|origin| origin.file.clone()),
                directory: origin
                    .map(|origin| origin.directory)
                    .unwrap_or(DefinitionDir::Services),
                id,
                // A flow cycle is reported with the stable flow code; a plain
                // service cycle keeps the historical wording.
                reason: if is_flow {
                    format!("flow.edge: flow dependency cycle: {}", path)
                } else {
                    format!("dependency cycle: {}", path)
                },
            });
        }
    }

    let notices = legacy_flow_notices(&registry, &sources);
    Loaded {
        registry,
        issues,
        sources,
        notices,
    }
}

fn load_definition_dir(
    dir: &Path,
    directory: DefinitionDir,
    registry: &mut Registry,
    issues: &mut Vec<LoadIssue>,
    sources: &mut BTreeMap<String, DefinitionOrigin>,
    limits: &crate::platform::limits::Limits,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            issues.push(LoadIssue {
                file: None,
                directory,
                id: String::new(),
                reason: format!("cannot read {}: {}", directory.as_str(), error),
            });
            return;
        }
    };

    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json")
        })
        .collect();
    files.sort();

    for path in files {
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string);
        let mut service = match load_one(&path, directory, limits) {
            Ok(service) => service,
            Err(issue) => {
                issues.push(issue);
                continue;
            }
        };
        if directory == DefinitionDir::Flows && !is_flow_service(&service) {
            issues.push(LoadIssue {
                file,
                directory,
                id: service.id,
                reason:
                    "data/flows only holds flow definitions; define core services in services.d"
                        .into(),
            });
            continue;
        }
        if dir.join(format!("{}.disabled", service.id)).exists() {
            service.enabled = false;
        }
        let id = service.id.clone();
        let origin = DefinitionOrigin {
            directory,
            file: file.clone().unwrap_or_default(),
        };
        if directory == DefinitionDir::Flows {
            if let Some(existing) = registry.get(&id) {
                if !is_flow_service(existing) {
                    issues.push(LoadIssue {
                        file,
                        directory,
                        id,
                        reason: format!(
                            "id already belongs to a {} service; a flow in data/flows cannot replace it",
                            existing.kind.as_str()
                        ),
                    });
                    continue;
                }
                let previous = sources.get(&id).cloned();
                if previous
                    .as_ref()
                    .is_some_and(|previous| previous.directory == DefinitionDir::Flows)
                {
                    let loaded_from = previous.expect("checked above");
                    issues.push(LoadIssue {
                        file,
                        directory,
                        id,
                        reason: format!(
                            "duplicate flow id; the first file from {loaded_from} already declared it"
                        ),
                    });
                    continue;
                }
                // The new root wins over a legacy flow file. The legacy file is
                // reported against its own name so a reader sees both paths.
                if let Err(reason) = registry.replace(service) {
                    issues.push(LoadIssue {
                        file,
                        directory,
                        id,
                        reason,
                    });
                    continue;
                }
                sources.insert(id.clone(), origin.clone());
                if let Some(previous) = previous {
                    issues.push(LoadIssue {
                        file: Some(previous.file.clone()),
                        directory: previous.directory,
                        id,
                        reason: format!(
                            "{origin} wins; run `flow migrate --apply` to move or remove this copy"
                        ),
                    });
                }
                continue;
            }
        }
        match registry.insert(service) {
            Ok(()) => {
                sources.insert(id, origin);
            }
            Err(reason) => issues.push(LoadIssue {
                file,
                directory,
                id,
                reason,
            }),
        }
    }
}

/// Loadable flows that still live in the legacy root. Reported once per reload
/// so an operator sees the transition without reading `flow.list` first.
fn legacy_flow_notices(
    registry: &Registry,
    sources: &BTreeMap<String, DefinitionOrigin>,
) -> Vec<String> {
    sources
        .iter()
        .filter(|(_, origin)| origin.directory == DefinitionDir::Services)
        .filter(|(id, _)| registry.get(id).is_some_and(is_flow_service))
        .map(|(id, origin)| {
            format!(
                "flow \"{id}\" is still defined in {origin}; run `flow migrate --apply` to move it to data/flows"
            )
        })
        .collect()
}

pub(crate) fn is_flow_service(service: &Service) -> bool {
    service
        .impl_ref
        .as_ref()
        .is_some_and(|reference| reference.tag == crate::kernel::registry::COMPOSITE_TAG)
}

/// Second phase for flow definitions: run after the registry is assembled
/// (`services.d` files plus plugins) and before it is handed to the supervisor.
pub fn resolve_flow_services(
    registry: &mut Registry,
    sources: &BTreeMap<String, DefinitionOrigin>,
    limits: &crate::platform::limits::Limits,
) -> Vec<LoadIssue> {
    flow::resolve_flow_services(registry, sources, limits)
}

pub(crate) fn load_one(
    path: &Path,
    directory: DefinitionDir,
    limits: &crate::platform::limits::Limits,
) -> Result<Service, LoadIssue> {
    let file = path
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string);
    let stem = path
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_string();
    let fail = |id: &str, reason: String| LoadIssue {
        file: file.clone(),
        directory,
        id: id.to_string(),
        reason,
    };

    let bytes =
        fs::read(path).map_err(|error| fail(&stem, format!("cannot read file: {}", error)))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| fail(&stem, format!("invalid JSON: {}", error)))?;
    parse_definition(&value, &stem, limits).map_err(|error| LoadIssue {
        file,
        directory,
        id: error.id,
        reason: error.reason,
    })
}

/// One rejected definition document, before it is attached to a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinitionError {
    pub id: String,
    pub reason: String,
}

/// Turn one definition document into a `Service` without touching disk. The
/// loader and the management face's `flow.validate` / `flow.upsert` share this
/// path (#508), so a definition accepted there is exactly what `services.d`
/// would accept. `stem` is the file stem: it only fills in a missing `id`, the
/// JSON id stays authoritative.
pub fn parse_definition(
    value: &Value,
    stem: &str,
    limits: &crate::platform::limits::Limits,
) -> Result<Service, DefinitionError> {
    let object = value.as_object().ok_or_else(|| DefinitionError {
        id: stem.to_string(),
        reason: "definition must be a JSON object".into(),
    })?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or(stem)
        .to_string();
    let fail = |reason: String| DefinitionError {
        id: id.clone(),
        reason,
    };
    const SPK_ONLY: [&str; 5] = ["platform", "files", "hooks", "config", "ui"];
    let forbidden: Vec<&str> = SPK_ONLY
        .iter()
        .copied()
        .filter(|field| object.contains_key(*field))
        .collect();
    if !forbidden.is_empty() {
        return Err(fail(format!(
            ".spk-only field(s) not allowed in a core definition: {}",
            forbidden.join(", ")
        )));
    }
    if object.contains_key("capabilities") {
        return Err(fail(
            "core services do not declare capabilities; tools/call is plugin-only".into(),
        ));
    }

    let definition: CoreDefinition = serde_json::from_value(value.clone())
        .map_err(|error| fail(format!("invalid definition: {}", error)))?;
    if let Some(category) = definition.category.as_deref() {
        if let Some(reason) = crate::kernel::category::shape_problem(category) {
            return Err(fail(format!("flow.category: {reason}")));
        }
    }
    // The JSON id is authoritative; the file name is only the conventional
    // `<id>.json` location. This is what catches two files claiming one id.
    validate(definition, limits).map_err(fail)
}

#[derive(Deserialize)]
struct CoreDefinition {
    schema: u32,
    id: String,
    version: String,
    desc: String,
    /// 展示分类（#513）：与 `desc` 同级的作者声明，宿主只校验形态。
    #[serde(default)]
    category: Option<String>,
    /// Required with `exec`; a flow definition must not carry it (#497).
    #[serde(default)]
    protocol: Option<u32>,
    /// Exactly one of `exec` / `flow` (#497).
    #[serde(default)]
    exec: Option<ExecDefinition>,
    #[serde(default)]
    flow: Option<Value>,
    /// Only for `exec`; a flow derives its dependencies from step targets.
    #[serde(default)]
    dependencies: Option<Vec<String>>,
    #[serde(default)]
    lifecycle: Option<LifecycleDefinition>,
    /// Crash-restart policy; `enabled` (the `.disabled` marker) stays the boot
    /// flag. Omitted keeps the historical on-failure behaviour.
    #[serde(default)]
    restart: Option<Restart>,
    /// Keep `running` after a clean exit (one-shot service). Core JSON services
    /// must opt in; drop-in shell scripts inherit the shell convention.
    #[serde(default)]
    remain_after_exit: Option<bool>,
}

#[derive(Deserialize)]
struct LifecycleDefinition {
    start: Option<HookDefinition>,
    started: Option<HookDefinition>,
    stop: Option<HookDefinition>,
    status: Option<HookDefinition>,
}

#[derive(Deserialize)]
struct HookDefinition {
    path: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    /// Timeout in seconds; omitted uses the action default.
    #[serde(default)]
    timeout: Option<u64>,
}

#[derive(Deserialize)]
struct ExecDefinition {
    path: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    ready: Option<String>,
    /// Only with `ready: "port"`: the port the instance must accept on.
    #[serde(default)]
    port: Option<u16>,
    /// Only with `ready: "port"`: the address to probe (default 127.0.0.1).
    #[serde(default)]
    probe_addr: Option<String>,
}

fn validate(
    mut definition: CoreDefinition,
    limits: &crate::platform::limits::Limits,
) -> Result<Service, String> {
    if definition.schema != 1 {
        return Err(format!(
            "unsupported schema {} (expected 1)",
            definition.schema
        ));
    }
    if crate::kernel::registry::is_reserved_id(&definition.id) {
        return Err(format!(
            "id \"{}\" is reserved for the daemon",
            definition.id
        ));
    }
    if !valid_id(&definition.id) {
        return Err(format!(
            "id \"{}\" is invalid; expected [a-z0-9][a-z0-9_-]{{0,63}}",
            definition.id
        ));
    }
    if definition.version.is_empty() {
        return Err("version must not be empty".into());
    }
    if definition.desc.is_empty() {
        return Err("desc must not be empty".into());
    }

    match (definition.exec.take(), definition.flow.take()) {
        (Some(exec), None) => validate_exec(definition, exec, limits),
        (None, Some(flow)) => flow::validate_flow(definition, flow, limits),
        _ => Err(format!(
            "{}a definition declares exactly one of exec or flow",
            FLOW_FORBIDDEN
        )),
    }
}

fn validate_exec(
    definition: CoreDefinition,
    exec: ExecDefinition,
    limits: &crate::platform::limits::Limits,
) -> Result<Service, String> {
    let protocol = definition
        .protocol
        .ok_or_else(|| "missing field protocol".to_string())?;
    if protocol != 1 {
        return Err(format!("unsupported protocol {} (expected 1)", protocol));
    }

    let exec_path = Path::new(&exec.path);
    if !exec_path.is_absolute() {
        return Err(format!("exec.path must be absolute: \"{}\"", exec.path));
    }
    #[cfg(windows)]
    {
        let extension = exec_path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase());
        if !matches!(extension.as_deref(), Some("exe" | "cmd" | "bat")) {
            return Err(format!(
                "exec.path must end with .exe, .cmd or .bat on Windows: \"{}\"",
                exec.path
            ));
        }
    }

    let ready = crate::kernel::registry::ready_from(
        exec.ready.as_deref(),
        exec.port,
        exec.probe_addr.as_deref(),
    )
    .map_err(|error| error.to_string())?;
    // One shared rule with the plugin manifest check: a channel peer and a
    // post-ready action both leave nothing for a one-shot's completion to mean.
    // Keeping the rule in `kernel::peer` means the two loaders cannot drift.
    let started = definition
        .lifecycle
        .as_ref()
        .is_some_and(|lifecycle| lifecycle.started.is_some());
    let remain_after_exit = definition.remain_after_exit.unwrap_or(false);
    if remain_after_exit {
        if let Some(reason) = crate::kernel::peer::one_shot_conflict(ready, protocol, started) {
            return Err(reason.into());
        }
    }

    let lifecycle = match definition.lifecycle {
        Some(lifecycle) => Some(Lifecycle {
            start: lifecycle
                .start
                .map(|hook| {
                    convert_hook(
                        hook,
                        crate::kernel::registry::HOOK_START_TIMEOUT_MS,
                        crate::kernel::registry::HOOK_TIMEOUT_MAX_MS,
                    )
                })
                .transpose()?,
            started: lifecycle
                .started
                .map(|hook| {
                    convert_hook(
                        hook,
                        crate::kernel::registry::HOOK_STARTED_TIMEOUT_MS,
                        crate::kernel::registry::HOOK_TIMEOUT_MAX_MS,
                    )
                })
                .transpose()?,
            stop: lifecycle
                .stop
                .map(|hook| {
                    convert_hook(
                        hook,
                        crate::kernel::registry::HOOK_STOP_TIMEOUT_MS,
                        crate::kernel::registry::HOOK_TIMEOUT_MAX_MS,
                    )
                })
                .transpose()?,
            status: lifecycle
                .status
                .map(|hook| {
                    convert_hook(
                        hook,
                        crate::kernel::registry::HOOK_STATUS_TIMEOUT_MS,
                        crate::kernel::registry::HOOK_STATUS_TIMEOUT_MAX_MS,
                    )
                })
                .transpose()?,
        }),
        None => None,
    };

    let dependencies = definition.dependencies.unwrap_or_default();
    for dep in &dependencies {
        if !valid_id(dep) {
            return Err(format!("dependency \"{}\" is not a valid service id", dep));
        }
    }

    let contract = crate::kernel::registry::contract_for(
        &definition.id,
        &definition.version,
        Vec::new(),
        crate::kernel::registry::Carrier::Slot,
        limits,
    );
    Ok(Service {
        id: definition.id,
        kind: Kind::Core,
        version: definition.version,
        protocol,
        desc: definition.desc,
        display_name: None,
        category: definition.category,
        deps: dependencies,
        contract,
        impl_ref: None,
        exec: Some(Exec {
            modes: Default::default(),
            path: exec.path,
            args: exec.args,
            env: exec.env,
            ready,
            interpreter: None,
        }),
        lifecycle,
        capability_hooks: Default::default(),
        // A definition declared in services.d is boot-start in v1; a marker-based
        // enable/disable override belongs to the lifecycle work (#29).
        enabled: true,
        restart: definition.restart.unwrap_or_default(),
        remain_after_exit,
        compat: None,
        state: State::Stopped,
        pid: None,
        since: None,
        ready_since: None,
        next_at: None,
        failures: 0,
        last_exit: None,
        config: None,
        install_dir: None,
    })
}

/// Prefix shared with `orchestrate::Error::forbidden`; the lean build cannot
/// name that type, and the code must stay stable either way.
const FLOW_FORBIDDEN: &str = "flow.forbidden: ";

fn convert_hook(
    definition: HookDefinition,
    default_timeout_ms: u64,
    max_timeout_ms: u64,
) -> Result<Hook, String> {
    let path = Path::new(&definition.path);
    if !path.is_absolute() {
        return Err(format!(
            "lifecycle path must be absolute: \"{}\"",
            definition.path
        ));
    }
    #[cfg(windows)]
    {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(|ext| ext.to_ascii_lowercase());
        if !matches!(extension.as_deref(), Some("exe" | "cmd" | "bat" | "ps1")) {
            return Err(format!(
                "lifecycle path must end with .exe, .cmd, .bat or .ps1 on Windows: \"{}\"",
                definition.path
            ));
        }
    }
    let timeout_ms = match definition.timeout {
        Some(seconds) if seconds >= 1 && seconds <= max_timeout_ms / 1000 => seconds * 1000,
        Some(seconds) => {
            return Err(format!(
                "lifecycle timeout must be between 1 and {} seconds, got {}",
                max_timeout_ms / 1000,
                seconds
            ))
        }
        None => default_timeout_ms,
    };
    Ok(Hook {
        path: definition.path,
        args: definition.args,
        env: definition.env,
        timeout_ms,
        interpreter: None,
    })
}
#[cfg(test)]
mod tests;
