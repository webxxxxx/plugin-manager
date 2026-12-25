//! The manifest: author fields, exec/lifecycle/interpreter and `files[]`.
//!
//! The directory is the source of truth for `files[]`; `manifest.json` only
//! supplies author fields. The result is serialized with sorted keys, then
//! parsed and validated by the package model before it is signed.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage as package;
use crate::manage::Manifest;

use super::composite;
use super::scan::{detect_exec, effective_mode, normalize_exec, SourceFile};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub dir: PathBuf,
    pub out: Option<PathBuf>,
    pub key: Option<PathBuf>,
    pub key_id: Option<String>,
    pub id: Option<String>,
    /// Display name written into `name`; defaults to the id.
    pub name: Option<String>,
    pub version: Option<String>,
    pub exec: Option<String>,
    pub desc: Option<String>,
    /// Emit schema-2 lifecycle actions from the exec script's declarations.
    pub from_core: bool,
    /// Host interpreter required by a script payload.
    pub interpreter: Option<String>,
    pub interpreter_version: Option<String>,
    pub interpreter_args: Vec<String>,
    /// Device compatibility ids (`--compat sr6110`); empty means universal.
    pub compat: Vec<String>,
    /// Target triple written into the manifest. Defaults to the host triple;
    /// cross-packaging for a device (`aarch64-unknown-linux-musl`) sets it.
    pub platform: Option<String>,
    /// Produce an unsigned package. Local development only: it installs on a
    /// host with `allow_insecure_install`, and `plugin verify` reports the
    /// signature as `missing`.
    pub unsigned: bool,
    /// 复合包模式：`false`（默认）打精简包，`true`（`--fat`）把依赖组件载荷
    /// 解包进 `payload/components/<dep>/`。单插件包不受这个开关影响。
    pub fat: bool,
    /// What the package is for: `core` is a host-managed system component
    /// (ADR-0050 revision). Defaults to a plugin; the release CI derives it
    /// from `CORE_LIST`, never from the package's own skeleton.
    pub kind: crate::kernel::registry::Kind,
}

pub(super) fn assemble_manifest(
    dir: &Path,
    sources: &mut Vec<SourceFile>,
    mut manifest: Map<String, Value>,
    options: &Options,
) -> Result<(Vec<u8>, Manifest), ProblemError> {
    let directory_name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string);
    let id = match &options.id {
        Some(id) => id.clone(),
        None => manifest
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| directory_name.clone())
            .ok_or_else(|| {
                Problem::Invalid
                    .error("cannot derive the plugin id from the directory name; pass --id")
            })?,
    };
    if !crate::kernel::registry::valid_id(&id) {
        return Err(Problem::Invalid.error(format!(
            "invalid plugin id: {} (expected [a-z0-9][a-z0-9_-]{{0,63}}; pass --id)",
            id
        )));
    }
    // `name` is the display name from here on: any UTF-8, defaults to the id.
    let name = match &options.name {
        Some(name) => name.clone(),
        None => manifest
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| id.clone()),
    };
    if !package::valid_display_name(&name) {
        return Err(Problem::Invalid.error(
            "invalid display name: it must be non-empty, at most 128 characters and free of \
             control characters (pass --name)",
        ));
    }
    let version = match &options.version {
        Some(version) => version.clone(),
        None => manifest
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| "0.1.0".to_string()),
    };
    if !package::valid_version(&version) {
        return Err(Problem::Invalid.error(format!(
            "version is not semver: {} (pass --version)",
            version
        )));
    }
    let desc = match &options.desc {
        Some(desc) => desc.clone(),
        None => manifest
            .get("desc")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| directory_name.clone())
            .unwrap_or_else(|| id.clone()),
    };
    if desc.is_empty() {
        return Err(Problem::Invalid.error("desc must not be empty (pass --desc)"));
    }

    let platform = options
        .platform
        .clone()
        .unwrap_or_else(|| crate::platform::target().to_string());
    let is_composite = composite::detect(&manifest, sources);
    let exec_path: Option<String> = if is_composite {
        if options.from_core
            || options.interpreter.is_some()
            || options.interpreter_version.is_some()
            || !options.interpreter_args.is_empty()
        {
            return Err(Problem::Invalid.error(
                "--from-core and --interpreter options apply only to single-plugin bundles",
            ));
        }
        let parts = composite::prepare(&id, &platform, &manifest, sources, options.fat)?;
        manifest.insert("components".into(), Value::Array(parts.components));
        manifest.insert("capabilities".into(), Value::Array(parts.capabilities));
        manifest.insert("flows".into(), Value::Array(parts.flows));
        manifest.insert("configTabs".into(), Value::Array(parts.config_tabs));
        // 复合包不要求单一 exec，也不自动探测；骨架显式声明或 --exec 指定时保留，
        // 但不会替它注入 supervisor。
        let declared_exec = manifest
            .get("exec")
            .and_then(Value::as_object)
            .and_then(|exec| exec.get("path"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let composite_exec = match &options.exec {
            Some(value) => Some(normalize_exec(value)?),
            None => declared_exec,
        };
        if let Some(exec_path) = &composite_exec {
            if !sources.iter().any(|source| source.path == *exec_path) {
                return Err(
                    Problem::Invalid.error(format!("exec.path is not in files[]: {}", exec_path))
                );
            }
            crate::kernel::layout::check_path(exec_path)?;
        }
        composite_exec
    } else {
        if options.fat {
            return Err(Problem::Invalid.error(
                "--fat requires a composite bundle (components/*.spk or flows/*.json inputs)",
            ));
        }
        let declared_exec = manifest
            .get("exec")
            .and_then(Value::as_object)
            .and_then(|exec| exec.get("path"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let exec_path = match &options.exec {
            Some(value) => normalize_exec(value)?,
            None => match declared_exec {
                Some(path) => path,
                None => detect_exec(sources, options.from_core || options.interpreter.is_some())?,
            },
        };
        if !sources.iter().any(|source| source.path == exec_path) {
            return Err(
                Problem::Invalid.error(format!("exec.path is not in files[]: {}", exec_path))
            );
        }
        crate::kernel::layout::check_path(&exec_path)?;
        Some(exec_path)
    };
    if sources.len() > package::MAX_FILES {
        return Err(Problem::Invalid.error(format!(
            "too many files to bundle (limit {})",
            package::MAX_FILES
        )));
    }
    let total: u64 = sources.iter().map(|source| source.data.len() as u64).sum();
    if total > package::MAX_PACKAGE_BYTES {
        return Err(Problem::TooLarge.error(format!(
            "package exceeds {} MiB",
            package::MAX_PACKAGE_BYTES / (1024 * 1024)
        )));
    }

    if options.from_core {
        let exec_path = exec_path
            .as_deref()
            .expect("composite --from-core was rejected above");
        let source = sources
            .iter()
            .find(|source| source.path == exec_path)
            .expect("exec membership checked above");
        if package::is_native_binary(&source.data) {
            return Err(Problem::Invalid
                .error("--from-core needs a script payload, but exec is a native binary"));
        }
        if manifest.contains_key("capabilities") {
            return Err(Problem::Invalid.error("--from-core packages cannot declare capabilities"));
        }
        let extension = std::path::Path::new(exec_path)
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let actions = crate::kernel::script::declared_actions(
            &String::from_utf8_lossy(&source.data),
            &extension,
        );
        // The script's start action runs the script itself; it is the process,
        // not a preparation step (#323).
        let mut lifecycle = Map::new();
        if actions.stop {
            lifecycle.insert(
                "stop".into(),
                serde_json::json!({"path": exec_path, "args": ["stop"]}),
            );
        }
        if actions.status {
            lifecycle.insert(
                "status".into(),
                serde_json::json!({"path": exec_path, "args": ["status"]}),
            );
        }
        if lifecycle.is_empty() {
            manifest.remove("lifecycle");
        } else {
            manifest.insert("lifecycle".into(), Value::Object(lifecycle));
        }
        let mut exec = manifest
            .get("exec")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        if actions.start {
            exec.insert("args".into(), serde_json::json!(["start"]));
        }
        exec.insert("ready".into(), Value::String("exec".into()));
        manifest.insert("exec".into(), Value::Object(exec));
    }

    if options.interpreter_version.is_some() && options.interpreter.is_none() {
        return Err(Problem::Invalid.error("--interpreter-version requires --interpreter"));
    }
    if !options.interpreter_args.is_empty() && options.interpreter.is_none() {
        return Err(Problem::Invalid.error("--interpreter-arg requires --interpreter"));
    }
    if let Some(name) = &options.interpreter {
        let mut interpreter = manifest
            .get("interpreter")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        interpreter.insert("name".into(), Value::String(name.clone()));
        if let Some(version) = &options.interpreter_version {
            interpreter.insert("version".into(), Value::String(version.clone()));
        }
        if !options.interpreter_args.is_empty() {
            interpreter.insert(
                "args".into(),
                Value::Array(
                    options
                        .interpreter_args
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }
        manifest.insert("interpreter".into(), Value::Object(interpreter));
    }
    if options.from_core && !manifest.contains_key("interpreter") {
        return Err(Problem::Invalid
            .error("--from-core with a script payload requires --interpreter <name>"));
    }

    if !manifest.contains_key("hooks") {
        let mut hooks = Map::new();
        if sources
            .iter()
            .any(|source| source.path == "hooks/post-install")
        {
            hooks.insert(
                "postInstall".into(),
                Value::String("hooks/post-install".into()),
            );
        }
        if sources
            .iter()
            .any(|source| source.path == "hooks/pre-remove")
        {
            hooks.insert("preRemove".into(), Value::String("hooks/pre-remove".into()));
        }
        if !hooks.is_empty() {
            manifest.insert("hooks".into(), Value::Object(hooks));
        }
    }
    let hook_paths: BTreeSet<String> = manifest
        .get("hooks")
        .and_then(Value::as_object)
        .map(|hooks| {
            let mut paths = BTreeSet::new();
            for (key, value) in hooks {
                if key == "postInstall" {
                    match value {
                        Value::String(path) => {
                            paths.insert(path.clone());
                        }
                        Value::Array(actions) => {
                            for action in actions {
                                if let Some(path) =
                                    action.get("script").and_then(Value::as_str)
                                {
                                    paths.insert(path.to_string());
                                }
                            }
                        }
                        _ => {}
                    }
                } else if let Some(path) = value.as_str() {
                    paths.insert(path.to_string());
                }
            }
            paths
        })
        .unwrap_or_default();
    #[cfg(unix)]
    for path in &hook_paths {
        if let Some(source) = sources.iter().find(|source| &source.path == path) {
            if !source.data.starts_with(b"#!") {
                return Err(
                    Problem::Invalid.error(format!("hook must start with a shebang: {}", path))
                );
            }
            if source.data.contains(&b'\r') {
                return Err(
                    Problem::Invalid.error(format!("hook must use LF line endings: {}", path))
                );
            }
        }
    }
    let interpreter_runs_exec = manifest.contains_key("interpreter");
    for source in sources.iter_mut() {
        source.mode = effective_mode(
            &source.path,
            source.mode,
            exec_path.as_deref().unwrap_or(""),
            &hook_paths,
            interpreter_runs_exec,
        )?;
    }

    let mut files = Vec::with_capacity(sources.len());
    for source in sources.iter() {
        files.push(serde_json::json!({
            "path": source.path,
            "size": source.data.len(),
            "sha256": package::hex_sha256(&source.data),
            "mode": source.mode,
        }));
    }

    // Device compatibility: CLI wins; an authored manifest may still provide it.
    if !options.compat.is_empty() {
        let mut seen = BTreeSet::new();
        let mut devices = Vec::new();
        for device in &options.compat {
            crate::platform::compat::validate_device_id(device).map_err(|error| {
                Problem::Invalid.error(format!("--compat {}: {}", device, error))
            })?;
            if seen.insert(device.clone()) {
                devices.push(device.clone());
            }
        }
        manifest.insert("compat".into(), serde_json::json!({ "devices": devices }));
    }
    let has_kernel_module = sources
        .iter()
        .any(|source| source.path.to_ascii_lowercase().ends_with(".ko"));
    let declared_compat = manifest
        .get("compat")
        .and_then(|value| value.get("devices"))
        .and_then(Value::as_array)
        .map(|items| !items.is_empty())
        .unwrap_or(false);
    if has_kernel_module && !declared_compat {
        return Err(Problem::Invalid.error(
            "the payload contains a kernel module (.ko); pass --compat <device> so it is only \
             installed on the matching firmware generation",
        ));
    }

    // One manifest format: the bundler always writes schema 1, whatever the
    // authored skeleton says. Anything else is not a package this daemon reads.
    manifest.insert(
        "schema".into(),
        Value::from(crate::kernel::schema::MAX_SCHEMA),
    );
    manifest.entry("protocol").or_insert_with(|| Value::from(1));
    // The kind is decided by the packaging invocation, not by the authored
    // skeleton: one release CI variable (`CORE_LIST`) is the switch, so a
    // package cannot declare itself a system component. A plugin package keeps
    // no field at all — absent means plugin (ADR-0050 revision).
    match options.kind {
        crate::kernel::registry::Kind::Core => {
            manifest.insert("kind".into(), Value::String("core".into()));
        }
        crate::kernel::registry::Kind::Plugin => {
            manifest.remove("kind");
        }
    }
    manifest.insert("id".into(), Value::String(id));
    manifest.insert("name".into(), Value::String(name));
    manifest.insert("version".into(), Value::String(version));
    manifest.insert("desc".into(), Value::String(desc));
    manifest.insert("platform".into(), Value::String(platform));
    if let Some(exec_path) = &exec_path {
        let mut exec = manifest
            .get("exec")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        exec.insert("path".into(), Value::String(exec_path.clone()));
        manifest.insert("exec".into(), Value::Object(exec));
    }
    manifest.insert("files".into(), Value::Array(files));

    if !manifest.contains_key("config")
        && sources.iter().any(|source| source.path == "config/config")
    {
        manifest.insert("config".into(), Value::String("config/config".into()));
    }
    if !manifest.contains_key("ui")
        && sources
            .iter()
            .any(|source| source.path.starts_with("payload/web/"))
    {
        manifest.insert("ui".into(), serde_json::json!({"type": "web"}));
    }
    let manifest_bytes = serde_json::to_vec(&Value::Object(manifest))
        .map_err(|error| Problem::Invalid.error(format!("serialize manifest: {}", error)))?;
    let parsed = package::parse_manifest(&manifest_bytes)?;
    package::validate_manifest(&parsed)?;
    package::check_declared_capability_effects(&parsed)?;
    let borrowed: Vec<(&str, &[u8])> = sources
        .iter()
        .map(|source| (source.path.as_str(), source.data.as_slice()))
        .collect();
    package::validate_script_payload(&parsed, &borrowed)?;
    package::check_icon_magic(&parsed, &borrowed)?;
    let file_data: Vec<crate::manage::model::manifest::FileData> = sources
        .iter()
        .map(|source| crate::manage::model::manifest::FileData {
            path: source.path.clone(),
            data: source.data.clone(),
            mode: source.mode,
        })
        .collect();
    crate::manage::model::config_schema::validate_packaged(&parsed, &file_data)?;
    crate::manage::model::agent_extensions::validate_files(&parsed, &borrowed)?;
    Ok((manifest_bytes, parsed))
}

pub(super) fn read_skeleton(dir: &Path) -> Result<Option<Map<String, Value>>, ProblemError> {
    let path = dir.join("manifest.json");
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(Problem::Internal.error(format!("stat {}: {}", path.display(), error)))
        }
    };
    if metadata.file_type().is_symlink() {
        return Err(Problem::Invalid.error("symbolic links are not allowed: manifest.json"));
    }
    if !metadata.is_file() {
        return Err(Problem::Invalid.error("manifest.json must be a regular file"));
    }
    let bytes = fs::read(&path)
        .map_err(|error| Problem::Internal.error(format!("read {}: {}", path.display(), error)))?;
    let value: Value = serde_json::from_slice(&bytes)
        .map_err(|error| Problem::Invalid.error(format!("{}: {}", path.display(), error)))?;
    match value {
        Value::Object(map) => Ok(Some(map)),
        _ => Err(Problem::Invalid.error("manifest.json must contain a JSON object")),
    }
}
