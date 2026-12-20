//! 扫描已安装插件：读清单、投影成 `Service`、解析解释器与平台文件。

use std::fs;
use std::path::{Path, PathBuf};

use crate::kernel::contract::{Capability as KernelCapability, CapabilityName};
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::{
    valid_capability_name, Carrier, Exec, Hook, Interpreter, Kind, Lifecycle, Modes, Restart,
    Service, State, RESERVED_ID,
};
use crate::kernel::schema::{MAX_PROTOCOL, MAX_SCHEMA};
use crate::manage as package;
use crate::manage::check::interpreter;
use crate::platform::paths::Paths;

/// Where an installed plugin is, as one value the CLI and the control channel
/// both print. `root == None` means the location index has no record — the
/// caller decides whether that is an error (the CLI exits non-zero, the
/// control method refuses).
pub struct Location {
    pub id: String,
    pub root: Option<PathBuf>,
    pub available: bool,
    pub version: Option<String>,
}

impl Location {
    /// `{id, root, available, version}`; `root` is `null` when unknown.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "installed": self.root.is_some(),
            "root": self.root.as_ref().map(|root| root.to_string_lossy().to_string()),
            "available": self.available,
            "version": self.version,
        })
    }
}

/// Resolve one plugin's root and whether that volume is present. Read-only and
/// offline-safe: it touches the location index and the volume, not the daemon.
pub fn locate(paths: &Paths, id: &str) -> Location {
    let root = crate::platform::locations::root_of(paths, id);
    let available = root
        .as_deref()
        .is_some_and(crate::platform::locations::available);
    Location {
        id: id.to_string(),
        root,
        available,
        version: crate::manage::model::layout::current_version(paths, id),
    }
}

pub fn scan(
    paths: &Paths,
    limits: &crate::platform::limits::Limits,
) -> (Vec<Service>, Vec<String>) {
    let host = crate::platform::compat::detect(paths, MAX_SCHEMA, MAX_PROTOCOL);
    let mut services = Vec::new();
    let mut warnings = Vec::new();
    // The roots are the truth and the location index is a hint, so one walk
    // does both: it finds every installed plugin (any root) and leaves the
    // index agreeing with the disk (ADR-0030). Entries whose root is not
    // available right now are kept: a pulled card must not uninstall its
    // plugins by accident.
    let discovery = crate::platform::locations::discover(&paths.plugin_roots);
    warnings.extend(discovery.warnings.iter().cloned());
    warnings.extend(discovery.conflicts.iter().cloned());
    let recorded = crate::platform::locations::load(paths);
    let found = crate::platform::locations::rebuild(&discovery, recorded.clone());
    if recorded != found {
        if let Err(error) = crate::platform::locations::save(paths, &found) {
            warnings.push(format!("plugin locations: {}", error));
        }
    }

    for entry in &discovery.found {
        let id = entry.id.as_str();
        if !crate::kernel::registry::valid_id(id) || id == RESERVED_ID {
            warnings.push(format!("ignoring plugin directory {}", id));
            continue;
        }
        let directory = entry.root.join(id);
        let version = match crate::manage::model::layout::current_version_at(&directory) {
            Some(version) => version,
            None => {
                warnings.push(format!("{}: missing current pointer", id));
                continue;
            }
        };
        let version_dir = directory.join(&version);
        let manifest = match read_manifest(&version_dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                warnings.push(format!("{}: {}", id, error));
                continue;
            }
        };
        let enabled = directory.join("enabled").exists();
        if manifest.is_composite() {
            match crate::manage::ops::component::app_service(
                paths,
                limits,
                &version_dir,
                &manifest,
                enabled,
                &mut warnings,
            ) {
                Ok(service) => services.push(service),
                Err(error) => warnings.push(format!("{}: {}", id, error)),
            }
            continue;
        }
        manifest.push_capability_effect_warnings(&mut warnings, id);
        let interpreter = match resolve_interpreter(&manifest, interpreter::lookup) {
            Ok(interpreter) => interpreter,
            Err(error) => {
                warnings.push(format!("{}: {}", id, error));
                continue;
            }
        };
        match service_from_manifest(
            limits,
            &version_dir,
            &manifest,
            enabled,
            interpreter.as_ref(),
        ) {
            Ok(mut service) => {
                let devices = service
                    .compat
                    .as_ref()
                    .map(|spec| spec.devices.clone())
                    .unwrap_or_default();
                match crate::platform::compat::evaluate(crate::platform::target(), &devices, &host)
                {
                    crate::platform::compat::Verdict::Compatible => services.push(service),
                    verdict => {
                        let reason = crate::platform::compat::verdict_reason(verdict)
                            .unwrap_or_else(|| "compat".into());
                        warnings.push(format!("{}: {}", id, reason));
                        service.state = State::Failed;
                        services.push(service);
                    }
                }
            }
            Err(error) => warnings.push(format!("{}: {}", id, error)),
        }
    }
    // 宿主托管的 core 包（ADR-0050）：与插件同一种包格式，信任由安装域推导。
    // 它们以 Kind::Core 进 registry，所以不出现在插件列表，只由设置页管。
    let cores = crate::platform::locations::discover(std::slice::from_ref(&paths.cores_dir));
    warnings.extend(cores.warnings.iter().cloned());
    warnings.extend(cores.conflicts.iter().cloned());
    for entry in &cores.found {
        let id = entry.id.as_str();
        if !crate::kernel::registry::valid_id(id) || id == RESERVED_ID {
            warnings.push(format!("ignoring core directory {}", id));
            continue;
        }
        let directory = entry.root.join(id);
        let version = match crate::manage::model::layout::current_version_at(&directory) {
            Some(version) => version,
            None => {
                warnings.push(format!("{}: missing current pointer", id));
                continue;
            }
        };
        let version_dir = directory.join(&version);
        // 作者不能自封信任：core 域里的清单声明 trust 一律拒绝（信任只由安装域
        // 推导）。`kind` 不是信任声明，而是路由声明（ADR-0050 修订、#648）：发布
        // 流水线按 `CORE_LIST` 给 core 包写的正是 `kind: core`，扫描必须认它，
        // 否则装好的系统组件一个都进不了注册表（#658）。声明缺省（旧包）按域
        // 走 core；声明成别的域说明包塞错了目录。
        if let Ok(bytes) = fs::read(version_dir.join("manifest.json")) {
            if let Ok(serde_json::Value::Object(raw)) =
                serde_json::from_slice::<serde_json::Value>(&bytes)
            {
                if raw.contains_key("trust") {
                    warnings.push(format!("{}: a manifest may not declare trust", id));
                    continue;
                }
                if let Some(declared) = raw.get("kind") {
                    let core = serde_json::from_value::<Kind>(declared.clone())
                        .map(|kind| kind == Kind::Core)
                        .unwrap_or(false);
                    if !core {
                        warnings.push(format!(
                            "{}: the core domain only takes kind: core, found {}",
                            id, declared
                        ));
                        continue;
                    }
                }
            }
        }
        let manifest = match read_manifest(&version_dir) {
            Ok(manifest) => manifest,
            Err(error) => {
                warnings.push(format!("{}: {}", id, error));
                continue;
            }
        };
        manifest.push_capability_effect_warnings(&mut warnings, id);
        let enabled = directory.join("enabled").exists();
        let interpreter = match resolve_interpreter(&manifest, interpreter::lookup) {
            Ok(interpreter) => interpreter,
            Err(error) => {
                warnings.push(format!("{}: {}", id, error));
                continue;
            }
        };
        match service_from_manifest(
            limits,
            &version_dir,
            &manifest,
            enabled,
            interpreter.as_ref(),
        ) {
            Ok(mut service) => {
                service.kind = Kind::Core;
                services.push(service);
            }
            Err(error) => warnings.push(format!("{}: {}", id, error)),
        }
    }
    (services, warnings)
}

pub(crate) fn service_from_manifest(
    limits: &crate::platform::limits::Limits,
    version_dir: &Path,
    manifest: &package::Manifest,
    enabled: bool,
    interpreter: Option<&Interpreter>,
) -> Result<Service, ProblemError> {
    let id = manifest.id();
    if manifest.platform != crate::platform::target() {
        return Err(Problem::UnsupportedPlatform.error(format!(
            "platform mismatch: package {}, host {}",
            manifest.platform,
            crate::platform::target()
        )));
    }
    let exec = manifest.exec.as_ref().ok_or_else(|| {
        Problem::Invalid.error(format!(
            "plugin {} has no exec; a composite app is loaded through its components[]",
            id
        ))
    })?;
    crate::kernel::layout::check_path(&exec.path)?;
    let exec_path = version_dir.join(&exec.path);
    if !exec_path.is_file() {
        return Err(Problem::Invalid.error(format!("exec is missing: {}", exec_path.display())));
    }
    let ready = crate::kernel::registry::ready_from(
        exec.ready.as_deref(),
        exec.port,
        exec.probe_addr.as_deref(),
    )
    .map_err(|error| Problem::Invalid.error(error.to_string()))?;
    // 装载期解析成运行时的两个位（#624）：载体与默认 hook 都只读这一份值。
    let mut modes = Modes::from_declared(&manifest.modes);
    modes.concurrent = manifest.concurrent;
    // The tightened name rule only exists because an omitted hook becomes
    // `exec <name>` (#624); packages that never take that default keep the
    // historical rules, so a legacy `Ping` / `a.b` installs and scans as it did
    // before (#632).
    let safe_argv = crate::manage::check::verify::allows_default_hook(manifest);
    let mut caps: Vec<KernelCapability> = Vec::new();
    for capability in &manifest.capabilities {
        if capability.name.is_empty()
            || capability.name.starts_with("svc.")
            || (safe_argv && !valid_capability_name(&capability.name))
            || capability.name == "start"
            || caps.iter().any(|cap| cap.name.as_str() == capability.name)
        {
            return Err(
                Problem::Invalid.error(format!("invalid capability name: {}", capability.name))
            );
        }
        caps.push(KernelCapability {
            name: CapabilityName::new(capability.name.clone()),
            stream: false,
            desc: capability.desc.clone(),
            input_schema: Some(capability.input_schema.clone()),
            output_schema: capability.output_schema.clone(),
            effect: capability.kernel_effect(),
            idempotent: false,
        });
    }
    // One capability, one delivery path: the same decision the installer makes,
    // so a package installed before #342 and one installed after it are judged
    // by one function, not two copies of it. The package-only checks (action in
    // `files[]`, timeout bounds) stay in verify: this reads an installed tree.
    crate::manage::check::verify::check_capability_delivery(manifest)?;
    // Same rule the installer applies, so a hand-written installed tree cannot
    // declare a one-shot it could not have packaged (ADR-0006).
    crate::manage::check::verify::check_remain_after_exit(manifest, ready)?;
    let carrier = if modes.is_tool_only() {
        Carrier::Tool
    } else {
        Carrier::Slot
    };
    let contract =
        crate::kernel::registry::contract_for(id, &manifest.version, caps, carrier, limits);

    let exec_is_script = !is_native_file(&exec_path)?;
    let mut any_script = exec_is_script;

    let lifecycle = match &manifest.lifecycle {
        None => None,
        Some(lifecycle) => {
            let start = convert_lifecycle_hook(
                "lifecycle.start",
                version_dir,
                lifecycle.start.as_ref(),
                crate::kernel::registry::HOOK_START_TIMEOUT_MS,
                crate::kernel::registry::HOOK_TIMEOUT_MAX_MS,
                interpreter,
                &mut any_script,
            )?;
            let started = convert_lifecycle_hook(
                "lifecycle.started",
                version_dir,
                lifecycle.started.as_ref(),
                crate::kernel::registry::HOOK_STARTED_TIMEOUT_MS,
                crate::kernel::registry::HOOK_TIMEOUT_MAX_MS,
                interpreter,
                &mut any_script,
            )?;
            let stop = convert_lifecycle_hook(
                "lifecycle.stop",
                version_dir,
                lifecycle.stop.as_ref(),
                crate::kernel::registry::HOOK_STOP_TIMEOUT_MS,
                crate::kernel::registry::HOOK_TIMEOUT_MAX_MS,
                interpreter,
                &mut any_script,
            )?;
            let status = convert_lifecycle_hook(
                "lifecycle.status",
                version_dir,
                lifecycle.status.as_ref(),
                crate::kernel::registry::HOOK_STATUS_TIMEOUT_MS,
                crate::kernel::registry::HOOK_STATUS_TIMEOUT_MAX_MS,
                interpreter,
                &mut any_script,
            )?;
            Some(Lifecycle {
                start,
                started,
                stop,
                status,
            })
        }
    };

    // Capability hooks are converted after `any_script` exists: a hook can be
    // the only script in the package (#342).
    let mut capability_hooks: std::collections::BTreeMap<String, Hook> = Default::default();
    for capability in &manifest.capabilities {
        let Some(hook) = capability_hook(manifest, capability) else {
            continue;
        };
        let converted = convert_lifecycle_hook(
            &format!("capabilities[{}].hook", capability.name),
            version_dir,
            Some(&hook),
            crate::kernel::registry::HOOK_CALL_TIMEOUT_MS,
            crate::kernel::registry::HOOK_TIMEOUT_MAX_MS,
            interpreter,
            &mut any_script,
        )?;
        if let Some(hook) = converted {
            capability_hooks.insert(capability.name.clone(), hook);
        }
    }
    if !any_script && interpreter.is_some() {
        return Err(Problem::Invalid.error(format!(
            "plugin {} declares an interpreter but has no script payload",
            id
        )));
    }

    // The tree the manifest was read from, not what the location index says:
    // an install builds this service *before* it records its root, so asking
    // the index at that moment answered the default root and a non-default
    // install came out without a config path — no `SVCD_CONFIG`, and the
    // console hid the 配置 button (#307).
    let directory = version_dir.parent().unwrap_or(version_dir);
    let config = {
        let path = directory.join("config");
        path.is_file().then(|| path.to_string_lossy().to_string())
    };
    let agent_extensions =
        crate::manage::model::agent_extensions::read_from_version_dir(version_dir, manifest)?
            .map(|summary| crate::manage::model::agent_extensions::summary_value(&summary));

    Ok(Service {
        id: id.to_string(),
        kind: Kind::Plugin,
        version: manifest.version.clone(),
        protocol: manifest.protocol,
        desc: manifest.desc.clone(),
        display_name: Some(manifest.name.clone()),
        category: manifest.category.clone(),
        deps: manifest.dependencies.clone(),
        contract,
        impl_ref: None,
        exec: Some(Exec {
            modes,
            path: exec_path.to_string_lossy().to_string(),
            args: exec.args.clone(),
            env: exec.env.clone(),
            ready,
            interpreter: if exec_is_script {
                interpreter.cloned()
            } else {
                None
            },
        }),
        lifecycle,
        capability_hooks,
        enabled,
        // The manifest has no restart-policy field yet; plugins keep the
        // historical on-failure behaviour and stop at Failed after the retry
        // budget. A one-shot still stays `Running` on a clean exit: `restart`
        // is only consulted for a failed exit.
        restart: Restart::OnFailure,
        remain_after_exit: manifest.remain_after_exit,
        compat: manifest.compat.clone(),
        state: State::Stopped,
        pid: None,
        since: None,
        ready_since: None,
        next_at: None,
        failures: 0,
        last_exit: None,
        config,
        install_dir: Some(directory.to_string_lossy().to_string()),
        agent_extensions,
    })
}

/// The effective capability action (#624): an explicit hook always wins; a
/// `tool` package that omits one uses `exec` itself, with the capability name as
/// the only argv, and the same stdin/stdout/timeout contract as #342.
fn capability_hook(
    manifest: &package::Manifest,
    capability: &package::Capability,
) -> Option<package::Hook> {
    if let Some(hook) = &capability.hook {
        return Some(hook.clone());
    }
    if !crate::manage::check::verify::allows_default_hook(manifest) {
        return None;
    }
    Some(package::Hook {
        path: manifest.exec.as_ref()?.path.clone(),
        args: vec![capability.name.clone()],
        env: Default::default(),
        timeout: None,
    })
}

/// Turn a manifest hook into the runtime one. `label` is what the error messages
/// call it — `lifecycle.start`, `capabilities[mode].hook` — so one function
/// serves both places without a message that lies about where the hook came
/// from.
pub(crate) fn convert_lifecycle_hook(
    label: &str,
    version_dir: &Path,
    hook: Option<&package::Hook>,
    default_timeout_ms: u64,
    max_timeout_ms: u64,
    interpreter: Option<&Interpreter>,
    any_script: &mut bool,
) -> Result<Option<Hook>, ProblemError> {
    let Some(hook) = hook else {
        return Ok(None);
    };
    let path = version_dir.join(&hook.path);
    if !path.is_file() {
        return Err(Problem::Invalid.error(format!("{} is missing: {}", label, path.display())));
    }
    let is_script = !is_native_file(&path)?;
    if is_script {
        *any_script = true;
        if interpreter.is_none() {
            return Err(Problem::Invalid.error(format!(
                "{} is a script but the manifest declares no interpreter",
                label
            )));
        }
    }
    let timeout_ms = match hook.timeout {
        Some(seconds) if seconds >= 1 && seconds <= max_timeout_ms / 1000 => seconds * 1000,
        Some(seconds) => {
            return Err(Problem::Invalid.error(format!(
                "{} timeout must be between 1 and {} seconds, got {}",
                label,
                max_timeout_ms / 1000,
                seconds
            )))
        }
        None => default_timeout_ms,
    };
    Ok(Some(Hook {
        path: path.to_string_lossy().to_string(),
        args: hook.args.clone(),
        env: hook.env.clone(),
        timeout_ms,
        interpreter: if is_script {
            interpreter.cloned()
        } else {
            None
        },
    }))
}

pub(crate) fn read_manifest(version_dir: &Path) -> Result<package::Manifest, ProblemError> {
    let bytes = fs::read(version_dir.join("manifest.json"))
        .map_err(|error| Problem::Internal.error(format!("read manifest: {}", error)))?;
    let manifest = package::parse_manifest(&bytes)?;
    if manifest.platform != crate::platform::target() {
        return Err(Problem::UnsupportedPlatform.error(format!(
            "platform mismatch: package {}, host {}",
            manifest.platform,
            crate::platform::target()
        )));
    }
    Ok(manifest)
}

pub(crate) fn resolve_interpreter(
    manifest: &package::Manifest,
    resolve: fn(&interpreter::Spec) -> Result<interpreter::Resolved, ProblemError>,
) -> Result<Option<Interpreter>, ProblemError> {
    let Some(spec) = manifest.interpreter.as_ref().map(|spec| interpreter::Spec {
        name: spec.name.clone(),
        args: spec.args.clone(),
        version: spec.version.clone(),
    }) else {
        return Ok(None);
    };
    let resolved = resolve(&spec)?;
    Ok(Some(Interpreter {
        path: resolved.path.to_string_lossy().to_string(),
        args: resolved.args,
    }))
}

/// Read only the header: installed payloads can be large native binaries.
pub(crate) fn is_native_file(path: &Path) -> Result<bool, ProblemError> {
    use std::io::Read;
    let mut file = fs::File::open(path)
        .map_err(|error| Problem::Internal.error(format!("read {}: {}", path.display(), error)))?;
    let mut head = [0u8; 8];
    let read = file
        .read(&mut head)
        .map_err(|error| Problem::Internal.error(format!("read {}: {}", path.display(), error)))?;
    Ok(package::is_native_binary(&head[..read]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::contract::Effect;
    use crate::kernel::registry::{Interpreter, Ready};
    use crate::manage::test_support::*;

    fn script_manifest(
        id: &str,
        exec: &str,
        data: &[u8],
        interpreter: Option<serde_json::Value>,
        lifecycle: Option<serde_json::Value>,
    ) -> (std::path::PathBuf, package::Manifest) {
        let version_dir = root().join("data/plugins").join(id).join("1.0.0");
        let exec_path = version_dir.join(exec);
        std::fs::create_dir_all(exec_path.parent().expect("parent")).expect("script dir");
        std::fs::write(&exec_path, data).expect("script");
        let mut value = serde_json::json!({
            "schema": 1,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "desc": "script test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": exec, "ready": "exec"},
            "files": []
        });
        if let Some(interpreter) = interpreter {
            value["interpreter"] = interpreter;
        }
        if let Some(lifecycle) = lifecycle {
            value["lifecycle"] = lifecycle;
        }
        let bytes = serde_json::to_vec(&value).expect("manifest");
        let manifest = package::parse_manifest(&bytes).expect("parse");
        (version_dir, manifest)
    }

    /// core 包住在自己的域里（ADR-0050）：同一种包格式、Kind::Core，不进插件列表。
    #[test]
    fn a_core_package_lands_in_its_own_domain() {
        let id = "core-probe";
        make_plugin(id, "", false);
        let root = root();
        std::fs::create_dir_all(root.join("data/cores")).expect("cores dir");
        std::fs::rename(
            root.join("data/plugins").join(id),
            root.join("data/cores").join(id),
        )
        .expect("move into the core domain");

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .unwrap_or_else(|| panic!("core package is not scanned: {warnings:?}"));
        assert_eq!(service.kind, Kind::Core);
        assert!(service.exec.is_some(), "a core package is exec-carried");
        assert!(
            service
                .install_dir
                .as_deref()
                .is_some_and(|dir| dir.contains("data/cores") || dir.contains("data\\cores")),
            "the trust domain is derived from the install dir: {:?}",
            service.install_dir
        );
    }

    /// 把刚建好的插件目录搬进 core 域，返回新目录。
    fn move_into_cores(id: &str) -> std::path::PathBuf {
        let root = root();
        std::fs::create_dir_all(root.join("data/cores")).expect("cores dir");
        let to = root.join("data/cores").join(id);
        std::fs::rename(root.join("data/plugins").join(id), &to)
            .expect("move into the core domain");
        to
    }

    /// 发布流水线给 core 包写的 `kind: core` 是路由声明，不是自封信任：扫描必须
    /// 认它，否则装好的系统组件一个都进不了注册表（#658）。
    #[test]
    fn a_released_core_manifest_declaring_core_is_scanned() {
        let id = "core-released";
        make_plugin(id, "", false);
        let directory = move_into_cores(id);
        let manifest_path = directory.join("1.0.0/manifest.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("manifest json");
        value["kind"] = serde_json::json!("core");
        std::fs::write(&manifest_path, serde_json::to_vec(&value).expect("json")).expect("write");

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .unwrap_or_else(|| panic!("a declared core package is not scanned: {warnings:?}"));
        assert_eq!(service.kind, Kind::Core);
    }

    /// 老包没有 `kind`，但已经住在 core 域：域决定信任，升级不能让它们变孤儿。
    #[test]
    fn an_undeclared_package_already_in_the_core_domain_still_runs() {
        let id = "core-legacy";
        make_plugin(id, "", false);
        move_into_cores(id);

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .unwrap_or_else(|| panic!("an undeclared core package is not scanned: {warnings:?}"));
        assert_eq!(service.kind, Kind::Core);
    }

    /// 作者不能自封信任：core 域的清单声明 trust 一律被拒。
    #[test]
    fn a_core_manifest_may_not_declare_its_own_trust() {
        let id = "core-liar";
        make_plugin(id, "", false);
        let manifest_path = move_into_cores(id).join("1.0.0/manifest.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("manifest json");
        value["trust"] = serde_json::json!("host");
        std::fs::write(&manifest_path, serde_json::to_vec(&value).expect("json")).expect("write");

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        assert!(
            services.iter().all(|service| service.id != id),
            "a self-declared trust must not reach the registry"
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("may not declare trust")),
            "the warning names the rule: {warnings:?}"
        );
    }

    /// 清单声明自己是插件却躺在 core 域里：那是打包错误，不能当 core 收下。
    #[test]
    fn a_plugin_manifest_in_the_core_domain_is_refused() {
        let id = "core-impostor";
        make_plugin(id, "", false);
        let manifest_path = move_into_cores(id).join("1.0.0/manifest.json");
        let mut value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("manifest json");
        value["kind"] = serde_json::json!("plugin");
        std::fs::write(&manifest_path, serde_json::to_vec(&value).expect("json")).expect("write");

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        assert!(
            services.iter().all(|service| service.id != id),
            "a plugin declaration must not be hosted as a core package"
        );
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("only takes kind: core")),
            "the warning names the rule: {warnings:?}"
        );
    }

    #[test]
    fn scan_indexes_agent_extensions_once_and_leaves_plain_plugins_clean() {
        let id = "ext-index-demo";
        make_plugin(id, "", false);
        let plain = "ext-index-plain";
        make_plugin(plain, "", false);
        let version_dir = root().join("data/plugins").join(id).join("1.0.0");
        let web = version_dir.join("payload/web");
        std::fs::create_dir_all(web.join("extensions")).expect("web dir");
        std::fs::write(web.join("extensions/index.js"), "export default {};\n").expect("entry");
        std::fs::write(
            web.join("agent-extensions.json"),
            serde_json::json!({
                "protocol": 1,
                "extensions": [{
                    "id": "board",
                    "type": "panel",
                    "entry": "extensions/index.js",
                    "permissions": ["context.read"]
                }]
            })
            .to_string(),
        )
        .expect("declaration");
        let manifest_path = version_dir.join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("json");
        manifest["agentExtensions"] = serde_json::json!("payload/web/agent-extensions.json");
        manifest["files"] = serde_json::json!([
            {"path": "payload/web/agent-extensions.json", "size": 100, "sha256": "00", "mode": 420},
            {"path": "payload/web/extensions/index.js", "size": 20, "sha256": "00", "mode": 420}
        ]);
        std::fs::write(&manifest_path, manifest.to_string()).expect("write manifest");

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        let indexed = services
            .iter()
            .find(|service| service.id == id)
            .unwrap_or_else(|| panic!("extension plugin not scanned: {warnings:?}"));
        let extensions = indexed
            .agent_extensions
            .as_ref()
            .expect("indexed extensions");
        assert_eq!(extensions["count"], 1);
        assert_eq!(
            extensions["extensions"][0]["qualifiedId"],
            "ext-index-demo/board"
        );
        assert_eq!(extensions["types"], serde_json::json!(["panel"]));
        let plain_service = services
            .iter()
            .find(|service| service.id == plain)
            .expect("plain plugin scanned");
        assert!(plain_service.agent_extensions.is_none());
    }

    #[test]
    fn scan_builds_the_contract_from_manifest_capabilities() {
        let id = "contract-caps";
        make_plugin(id, "", false);
        let manifest_path = root()
            .join("data/plugins")
            .join(id)
            .join("1.0.0")
            .join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("manifest json");
        manifest["capabilities"] = serde_json::json!([{
            "name": "run",
            "desc": "run it",
            "inputSchema": {"type": "object"},
            "outputSchema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}
        }]);
        std::fs::write(
            &manifest_path,
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");

        let (services, _) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .expect("plugin is scanned");
        let surface = service.contract.surface();
        assert_eq!(surface.len(), 1);
        assert_eq!(surface[0].name.as_str(), "run");
        assert_eq!(surface[0].desc, "run it");
        assert_eq!(surface[0].effect, Effect::Write);
        assert!(!surface[0].idempotent);
        // 声明了的输出 schema 会进到 contract，`flow.targets` 正是把它投影成
        // 编辑器的输出端口（#607）。
        assert_eq!(
            surface[0].output_schema,
            Some(serde_json::json!({"type": "object", "properties": {"ok": {"type": "boolean"}}}))
        );
        // A channel peer delivers the call itself: no hook map (#342).
        assert!(service.capability_hooks.is_empty());
        assert!(!service
            .contract
            .failures
            .contains(&crate::kernel::failure::Class::Cancelled));
    }

    /// A plugin with no channel answers its capabilities with a one-shot hook,
    /// so the loader has to keep the converted action next to the contract
    /// surface (#342).
    #[test]
    fn scan_converts_a_capability_hook() {
        let id = "contract-hook";
        make_plugin(id, "", false);
        let manifest_path = root()
            .join("data/plugins")
            .join(id)
            .join("1.0.0")
            .join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("manifest json");
        manifest["exec"]["ready"] = serde_json::json!("exec");
        manifest["capabilities"] = serde_json::json!([{
            "name": "run",
            "desc": "run it",
            "inputSchema": {"type": "object"},
            "hook": {"path": "payload/bin/demo", "args": ["mode"], "timeout": 4}
        }]);
        std::fs::write(
            &manifest_path,
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");

        let (services, _) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .expect("plugin is scanned");
        let hook = service
            .capability_hooks
            .get("run")
            .expect("the capability has its action");
        assert!(hook.path.ends_with("payload/bin/demo"), "{}", hook.path);
        assert_eq!(hook.args, vec!["mode".to_string()]);
        assert_eq!(hook.timeout_ms, 4_000);
    }

    /// A `tool` package may omit `hook` (#624): the loader derives it from
    /// `exec.path` plus the capability name and keeps the #342 call contract.
    #[test]
    fn scan_builds_the_default_hook_for_a_tool_package() {
        let id = "tool-default-hook";
        make_plugin(id, "", false);
        let manifest_path = root()
            .join("data/plugins")
            .join(id)
            .join("1.0.0")
            .join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("manifest json");
        manifest["modes"] = serde_json::json!(["tool"]);
        manifest["capabilities"] = serde_json::json!([{
            "name": "run",
            "desc": "run it",
            "inputSchema": {"type": "object"}
        }]);
        std::fs::write(
            &manifest_path,
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .unwrap_or_else(|| panic!("tool plugin is not scanned: {warnings:?}"));
        let exec = service.exec.as_ref().expect("exec");
        assert!(exec.modes.is_tool_only());
        assert_eq!(service.carrier(), Ok(Carrier::Tool));
        let hook = service
            .capability_hooks
            .get("run")
            .expect("the omitted hook is derived from exec");
        assert_eq!(hook.path, exec.path);
        assert_eq!(hook.args, vec!["run".to_string()]);
        assert_eq!(
            hook.timeout_ms,
            crate::kernel::registry::HOOK_CALL_TIMEOUT_MS
        );
        assert!(
            !service
                .contract
                .failures
                .contains(&crate::kernel::failure::Class::Cancelled),
            "a plugin may not claim Cancelled; caller cancellation bypasses the contract"
        );
    }

    /// `concurrent` 是清单字段，scan 负责把它带进 `Exec.modes`；hook lane 只读
    /// 运行时那一份，不再回头解析清单。
    #[test]
    fn scan_carries_the_concurrent_policy_into_the_exec() {
        let id = "serial-policy";
        make_plugin(id, "", false);
        let manifest_path = root()
            .join("data/plugins")
            .join(id)
            .join("1.0.0")
            .join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("manifest json");
        manifest["concurrent"] = serde_json::json!(false);
        std::fs::write(
            &manifest_path,
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .unwrap_or_else(|| panic!("plugin is not scanned: {warnings:?}"));
        let exec = service.exec.as_ref().expect("exec");
        assert!(
            !exec.modes.concurrent,
            "concurrent:false must reach the exec"
        );
    }

    /// #632: an installed legacy package keeps its historical capability names.
    /// The safe-argv tightening is only for packages whose omitted hook becomes
    /// `exec <name>`, so scan must not drop `Ping` / `a.b` from an old tree.
    #[test]
    fn scan_keeps_historical_capability_names_for_an_old_package() {
        let id = "legacy-caps";
        make_plugin(id, "", false);
        let manifest_path = root()
            .join("data/plugins")
            .join(id)
            .join("1.0.0")
            .join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                .expect("manifest json");
        manifest["capabilities"] = serde_json::json!([
            {"name": "Ping", "desc": "legacy", "inputSchema": {}},
            {"name": "a.b", "desc": "legacy", "inputSchema": {}}
        ]);
        std::fs::write(
            &manifest_path,
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .unwrap_or_else(|| panic!("legacy package is not scanned: {warnings:?}"));
        let names: Vec<&str> = service
            .contract
            .surface()
            .iter()
            .map(|capability| capability.name.as_str())
            .collect();
        assert_eq!(names, vec!["Ping", "a.b"]);
    }

    /// #1106：能力 effect 映射为内核 Effect，旧包缺失时按 write 并产生警告。
    #[test]
    fn scan_maps_capability_effects_and_warns_when_they_are_missing() {
        let id = "effect-caps";
        make_plugin(id, "", false);
        rewrite_plugin_manifest(id, |manifest| {
            manifest["capabilities"] = serde_json::json!([
                {"name": "status", "desc": "read", "inputSchema": {}, "effect": "read"},
                {"name": "up", "desc": "write", "inputSchema": {}, "effect": "write"},
                {"name": "legacy", "desc": "legacy", "inputSchema": {}}
            ]);
        });

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        let service = services
            .iter()
            .find(|service| service.id == id)
            .unwrap_or_else(|| panic!("plugin is not scanned: {warnings:?}"));
        let effect = |name: &str| {
            service
                .contract
                .surface()
                .iter()
                .find(|capability| capability.name.as_str() == name)
                .unwrap_or_else(|| panic!("capability {name} is scanned"))
                .effect
        };
        assert_eq!(effect("status"), Effect::Read);
        assert_eq!(effect("up"), Effect::Write);
        assert_eq!(effect("legacy"), Effect::Write);
        assert!(
            warnings.iter().any(|warning| {
                warning.starts_with(&format!("{}: ", id))
                    && warning.contains("legacy")
                    && warning.contains("no effect")
            }),
            "{warnings:?}"
        );
    }

    /// A package that can omit its hook must use a safe argv word, or the
    /// derived `exec <name>` would carry an option/path (#632).
    #[test]
    fn scan_rejects_an_unsafe_default_hook_name() {
        for (id, modes, extra) in [
            ("tool-unsafe-name", serde_json::json!(["tool"]), None),
            (
                "remain-unsafe-name",
                serde_json::json!(["service"]),
                Some(
                    serde_json::json!({"remain_after_exit": true, "exec": {"path": "payload/bin/demo", "ready": "exec"}}),
                ),
            ),
        ] {
            make_plugin(id, "", false);
            let manifest_path = root()
                .join("data/plugins")
                .join(id)
                .join("1.0.0")
                .join("manifest.json");
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest_path).expect("manifest"))
                    .expect("manifest json");
            manifest["modes"] = modes;
            manifest["capabilities"] = serde_json::json!([{
                "name": "Ping", "desc": "ping", "inputSchema": {}
            }]);
            if let Some(extra) = extra {
                for (key, value) in extra.as_object().expect("extra object") {
                    manifest[key] = value.clone();
                }
            }
            std::fs::write(
                &manifest_path,
                serde_json::to_vec(&manifest).expect("manifest"),
            )
            .expect("write manifest");

            let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
            assert!(
                services.iter().all(|service| service.id != id),
                "{id} must not be scanned with an unsafe default hook"
            );
            assert!(
                warnings
                    .iter()
                    .any(|warning| warning.contains("invalid capability name")),
                "{id}: {warnings:?}"
            );
        }
    }

    /// #307: an install to a second root builds the service before the root is
    /// recorded, so the config path must come from the version directory it was
    /// reading, not from the index (which still answers the default root).
    #[test]
    fn the_config_path_follows_the_version_directory() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-scan");
        let card = temp.path().join("card");
        let version_dir = card.join("demo").join("1.0.0");
        std::fs::create_dir_all(version_dir.join("payload")).expect("payload");
        std::fs::write(version_dir.join("payload/run.sh"), b"#!/bin/sh\n").expect("script");
        std::fs::write(card.join("demo").join("config"), b"{\"a\":1}\n").expect("config");
        let value = serde_json::json!({
            "schema": 1,
            "id": "demo",
            "name": "demo",
            "version": "1.0.0",
            "desc": "config test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/run.sh", "ready": "exec"},
            "interpreter": {"name": "sh"},
            "files": []
        });
        let manifest =
            package::parse_manifest(&serde_json::to_vec(&value).expect("manifest")).expect("parse");
        // The card root is configured but not default, and the index has no
        // entry for `demo` yet — exactly the state a fresh install is in.
        let mut paths = Paths::under(temp.path());
        paths.plugin_roots = vec![temp.path().join("data").join("plugins"), card.clone()];
        let interpreter = Interpreter {
            path: "/bin/sh".into(),
            args: Vec::new(),
        };

        let service = service_from_manifest(
            &crate::platform::limits::test_default(),
            &version_dir,
            &manifest,
            true,
            Some(&interpreter),
        )
        .expect("service");

        assert_eq!(
            service.config.as_deref(),
            Some(card.join("demo").join("config").to_string_lossy().as_ref()),
            "the config must be the one next to the installed version"
        );
        assert_eq!(
            service.install_dir.as_deref(),
            Some(card.join("demo").to_string_lossy().as_ref()),
            "a plugin names the directory it was installed into, not the default root"
        );
    }

    #[test]
    fn maps_a_script_lifecycle_and_interpreter() {
        let host = Interpreter {
            path: "/bin/sh".into(),
            args: Vec::new(),
        };
        let (version_dir, manifest) = script_manifest(
            "scripted",
            "payload/actions.sh",
            b"#!/bin/sh\n",
            Some(serde_json::json!({"name": "sh"})),
            Some(serde_json::json!({
                "start": {"path": "payload/actions.sh", "args": ["start"]},
                "stop": {"path": "payload/actions.sh", "args": ["stop"]},
                "status": {"path": "payload/actions.sh", "args": ["status"]}
            })),
        );

        let service = service_from_manifest(
            &crate::platform::limits::test_default(),
            &version_dir,
            &manifest,
            true,
            Some(&host),
        )
        .expect("service");

        let exec = service.exec.as_ref().expect("exec");
        assert_eq!(exec.ready, Ready::Exec);
        assert_eq!(
            exec.interpreter.as_ref().map(|i| i.path.as_str()),
            Some("/bin/sh")
        );
        let lifecycle = service.lifecycle.as_ref().expect("lifecycle");
        let start = lifecycle.start.as_ref().expect("start");
        assert_eq!(start.args, ["start".to_string()]);
        assert_eq!(start.timeout_ms, 30_000);
        assert_eq!(
            start.interpreter.as_ref().map(|i| i.path.as_str()),
            Some("/bin/sh")
        );
        assert!(std::path::Path::new(&start.path).is_absolute());
        assert_eq!(
            std::path::Path::new(&start.path)
                .file_name()
                .and_then(|name| name.to_str()),
            Some("actions.sh")
        );
        assert_eq!(lifecycle.stop.as_ref().expect("stop").timeout_ms, 10_000);
        assert_eq!(lifecycle.status.as_ref().expect("status").timeout_ms, 5_000);
    }

    #[test]
    fn a_script_without_an_interpreter_runs_directly() {
        let (version_dir, manifest) = script_manifest(
            "no-interpreter",
            "payload/actions.sh",
            b"#!/bin/sh\n",
            None,
            None,
        );

        let service = service_from_manifest(
            &crate::platform::limits::test_default(),
            &version_dir,
            &manifest,
            true,
            None,
        )
        .expect("direct exec");

        assert!(service.exec.as_ref().expect("exec").interpreter.is_none());
    }

    #[test]
    fn a_native_payload_runs_directly() {
        let (version_dir, manifest) =
            script_manifest("native", "payload/bin/tool", b"\x7fELFdemo", None, None);

        let service = service_from_manifest(
            &crate::platform::limits::test_default(),
            &version_dir,
            &manifest,
            true,
            None,
        )
        .expect("service");

        assert!(service.exec.as_ref().expect("exec").interpreter.is_none());
        assert!(service.lifecycle.is_none());
    }

    /// 分类随清单进 Service（#513）：声明的用自己的值，没声明的是 `None`
    /// （投影层再落到 `other`）。
    #[test]
    fn scan_carries_the_manifest_category_into_the_service() {
        let declared = "category-declared";
        let undeclared = "category-undeclared";
        make_plugin(declared, "", false);
        make_plugin(undeclared, "", false);
        rewrite_plugin_manifest(declared, |manifest| {
            manifest["category"] = serde_json::json!("storage");
        });

        let (services, _) = scan(paths(), &crate::platform::limits::test_default());
        let category = |id: &str| {
            services
                .iter()
                .find(|service| service.id == id)
                .unwrap_or_else(|| panic!("{id} is scanned"))
                .category_label()
                .to_string()
        };
        assert_eq!(category(declared), "storage");
        assert_eq!(category(undeclared), crate::kernel::category::OTHER);
    }

    fn rewrite_plugin_manifest(id: &str, edit: impl FnOnce(&mut serde_json::Value)) {
        let path = root()
            .join("data/plugins")
            .join(id)
            .join("1.0.0")
            .join("manifest.json");
        let mut manifest: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("manifest"))
                .expect("manifest json");
        edit(&mut manifest);
        std::fs::write(&path, serde_json::to_vec(&manifest).expect("manifest"))
            .expect("write manifest");
    }

    #[test]
    fn a_one_shot_plugin_keeps_the_declaration() {
        let id = "scan-one-shot";
        make_plugin(id, "", false);
        rewrite_plugin_manifest(id, |manifest| {
            manifest["exec"]["ready"] = serde_json::json!("exec");
            manifest["remain_after_exit"] = serde_json::json!(true);
        });

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        // Another test in this binary may own a plugin whose id starts with
        // this one, so match the warning prefix instead of a substring.
        let prefix = format!("{}: ", id);
        assert!(
            warnings.iter().all(|warning| !warning.starts_with(&prefix)),
            "{warnings:?}"
        );
        let service = services
            .iter()
            .find(|service| service.id == id)
            .expect("plugin is scanned");
        assert!(service.remain_after_exit);
    }

    #[test]
    fn a_channel_peer_plugin_cannot_be_a_one_shot() {
        let id = "scan-one-shot-channel";
        make_plugin(id, "", false);
        rewrite_plugin_manifest(id, |manifest| {
            manifest["remain_after_exit"] = serde_json::json!(true);
        });

        let (services, warnings) = scan(paths(), &crate::platform::limits::test_default());
        assert!(services.iter().all(|service| service.id != id));
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains(id) && warning.contains("channel peer")),
            "{warnings:?}"
        );
    }

    #[test]
    fn a_dangling_interpreter_on_a_native_payload_is_rejected() {
        let host = Interpreter {
            path: "/bin/sh".into(),
            args: Vec::new(),
        };
        let (version_dir, manifest) = script_manifest(
            "dangling",
            "payload/bin/tool",
            b"\x7fELFdemo",
            Some(serde_json::json!({"name": "sh"})),
            None,
        );

        let error = service_from_manifest(
            &crate::platform::limits::test_default(),
            &version_dir,
            &manifest,
            true,
            Some(&host),
        )
        .expect_err("no script payload");

        assert!(error.detail().contains("no script payload"), "{error}");
    }
}
