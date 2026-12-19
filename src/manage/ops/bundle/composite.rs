//! 复合应用包（#954）的打包输入：组件 `.spk`、应用 flow 与配置 tabs。
#![allow(clippy::result_large_err)] // 统一用 ProblemError；它承载分类/定位字段，不在错误路径上再装箱。
//!
//! 工程布局约定（`plugin bundle <dir>`）：
//!
//! - `components/*.spk`：依赖组件的标准 `.spk`。完整包把每个组件的
//!   `manifest.json`、`signature.json`（有签名时）与 `files[]` 解包到
//!   `payload/components/<dep>/`；精简包只保留依赖锁，不带这些文件。
//! - `flows/*.json`：应用自带 `flow/2.0` 定义，`id` 会加 `<app>.` 前缀后
//!   写进外层 manifest 的 `flows[]`；定义必须自带固定 `bindings`。
//! - `manifest.json` 骨架：应用元数据；可用 `components` 条目给组件补充
//!   `source` 元数据或提供待核对的锁字段，能力与配置 tab 始终从组件包聚合。
//!   依赖组件和 flow 都是可选的：单 flow 或单插件应用同样可以打成复合包。
//!
//! 两种模式的 `files[]` 会重算；不会注入 supervisor 二进制。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage as package;
use crate::manage::model::component::{
    canonical_component_archive, component_payload_dir, schema_value, valid_flow_id, ConfigTab,
    COMPONENT_PAYLOAD_PREFIX,
};
use crate::manage::model::manifest::FileData;

use super::scan::SourceFile;

pub(super) struct CompositeParts {
    pub(super) components: Vec<Value>,
    pub(super) capabilities: Vec<Value>,
    pub(super) flows: Vec<Value>,
    pub(super) config_tabs: Vec<Value>,
}

pub(super) fn detect(skeleton: &Map<String, Value>, sources: &[SourceFile]) -> bool {
    skeleton.contains_key("components")
        || skeleton.contains_key("flows")
        || skeleton.contains_key("configTabs")
        || sources.iter().any(|source| is_input_path(&source.path))
}

fn is_input_path(path: &str) -> bool {
    path.starts_with("components/")
        || path.starts_with("flows/")
        || path.starts_with(COMPONENT_PAYLOAD_PREFIX)
}

fn is_direct_child(path: &str, dir: &str, suffix: &str) -> bool {
    let Some(name) = path.strip_prefix(dir) else {
        return false;
    };
    !name.is_empty() && !name.contains('/') && name.ends_with(suffix)
}

pub(super) fn prepare(
    app_id: &str,
    platform: &str,
    skeleton: &Map<String, Value>,
    sources: &mut Vec<SourceFile>,
    fat: bool,
) -> Result<CompositeParts, ProblemError> {
    let mut outer = Vec::new();
    let mut component_inputs = Vec::new();
    let mut flow_inputs = Vec::new();
    for source in sources.drain(..) {
        if source.path.starts_with("components/") {
            if !is_direct_child(&source.path, "components/", ".spk") {
                return Err(Problem::Invalid.error(format!(
                    "component input must be a .spk directly under components/: {}",
                    source.path
                )));
            }
            component_inputs.push(source);
        } else if source.path.starts_with("flows/") {
            if !is_direct_child(&source.path, "flows/", ".json") {
                return Err(Problem::Invalid.error(format!(
                    "flow input must be a .json directly under flows/: {}",
                    source.path
                )));
            }
            flow_inputs.push(source);
        } else if source.path.starts_with(COMPONENT_PAYLOAD_PREFIX) {
            return Err(Problem::Invalid.error(format!(
                "{COMPONENT_PAYLOAD_PREFIX} is managed by plugin bundle; move component packages to components/: {}",
                source.path
            )));
        } else {
            outer.push(source);
        }
    }

    let skeleton_components = parse_skeleton_components(skeleton)?;
    let metadata = skeleton_component_metadata(&skeleton_components)?;
    let mut components = Vec::with_capacity(component_inputs.len());
    let mut capabilities = Vec::new();
    let mut config_tabs = Vec::new();
    let mut seen_ids = BTreeSet::new();
    let mut extracted = Vec::new();
    for source in &component_inputs {
        let label = &source.path;
        let inspected =
            package::inspect_bytes_with(&source.data, None, Path::new("")).map_err(|error| {
                ProblemError::new(
                    error.problem,
                    format!("component {label}: {}", error.detail()),
                )
            })?;
        let component = &inspected.package;
        let manifest = &component.manifest;
        if manifest.platform != platform {
            return Err(Problem::UnsupportedPlatform.error(format!(
                "component {} is for {}, bundle target is {}",
                manifest.id(),
                manifest.platform,
                platform
            )));
        }
        if manifest.kind != crate::kernel::registry::Kind::Plugin {
            return Err(Problem::Invalid.error(format!(
                "component {} must be a plugin package, not {:?}",
                manifest.id(),
                manifest.kind
            )));
        }
        if manifest.is_composite() {
            return Err(Problem::Invalid.error(format!(
                "component {} is a composite package; nested composite components are not supported",
                manifest.id()
            )));
        }
        if manifest.id() == app_id {
            return Err(Problem::Invalid.error(format!(
                "component {} cannot have the same id as the app",
                manifest.id()
            )));
        }
        if !seen_ids.insert(manifest.id().to_string()) {
            return Err(Problem::Invalid.error(format!(
                "duplicate component id in {}: {}",
                label,
                manifest.id()
            )));
        }
        let sha256 = component
            .archive_sha256
            .clone()
            .unwrap_or_else(|| package::hex_sha256(&source.data));
        let entries: Vec<(&str, &[u8], u32)> = component
            .files
            .iter()
            .map(|file| (file.path.as_str(), file.data.as_slice(), file.mode))
            .collect();
        let signature =
            (!component.signature_bytes.is_empty()).then_some(component.signature_bytes.as_slice());
        let canonical = canonical_component_archive(&component.manifest_bytes, signature, &entries)
            .map_err(|error| {
                Problem::Invalid.error(format!(
                    "component {} ({label}) canonical archive: {}",
                    manifest.id(),
                    error.detail()
                ))
            })?;
        let canonical_sha = package::hex_sha256(&canonical);
        if canonical_sha != sha256 {
            return Err(Problem::Invalid.error(format!(
                "component {} ({label}) is not a canonical .spk archive (sha256 {sha256}, canonical {canonical_sha}); rebuild it with plugin bundle",
                manifest.id()
            )));
        }
        let device = manifest
            .compat
            .as_ref()
            .and_then(|compat| compat.devices.first())
            .cloned();
        if let Some(expected) = metadata.get(manifest.id()) {
            check_skeleton_lock(expected, manifest, device.as_deref(), &sha256, label)?;
        }
        let dir = component_payload_dir(manifest.id());
        let mut reference = Map::new();
        reference.insert("id".into(), Value::String(manifest.id().to_string()));
        reference.insert("version".into(), Value::String(manifest.version.clone()));
        reference.insert("platform".into(), Value::String(manifest.platform.clone()));
        if let Some(device) = &device {
            reference.insert("device".into(), Value::String(device.clone()));
        }
        reference.insert("sha256".into(), Value::String(sha256.clone()));
        if fat {
            reference.insert("path".into(), Value::String(dir.clone()));
        }
        if let Some(source_meta) = metadata
            .get(manifest.id())
            .and_then(|entry| entry.get("source"))
        {
            reference.insert("source".into(), source_meta.clone());
        }
        components.push(Value::Object(reference));

        for capability in &manifest.capabilities {
            let Some(effect) = capability.effect else {
                return Err(Problem::Invalid.error(format!(
                    "component {} capability {} must declare effect (\"read\" or \"write\")",
                    manifest.id(),
                    capability.name
                )));
            };
            let mut value = Map::new();
            value.insert(
                "name".into(),
                Value::String(format!("{}.{}", manifest.id(), capability.name)),
            );
            value.insert("desc".into(), Value::String(capability.desc.clone()));
            value.insert("inputSchema".into(), capability.input_schema.clone());
            value.insert("effect".into(), Value::String(effect.as_str().into()));
            if let Some(output) = &capability.output_schema {
                value.insert("outputSchema".into(), output.clone());
            }
            capabilities.push(Value::Object(value));
        }
        if let Some(tab) = config_tab(manifest, &component.files)? {
            config_tabs.push(serde_json::to_value(tab).map_err(|error| {
                Problem::Invalid.error(format!("serialize config tab: {error}"))
            })?);
        }
        if fat {
            extracted.push(SourceFile {
                path: format!("{dir}/manifest.json"),
                data: inspected.package.manifest_bytes.clone(),
                mode: 0o644,
            });
            if !inspected.package.signature_bytes.is_empty() {
                extracted.push(SourceFile {
                    path: format!("{dir}/signature.json"),
                    data: inspected.package.signature_bytes.clone(),
                    mode: 0o644,
                });
            }
            for file in &inspected.package.files {
                extracted.push(SourceFile {
                    path: format!("{dir}/{}", file.path),
                    data: file.data.clone(),
                    mode: file.mode,
                });
            }
        }
    }
    for id in metadata.keys() {
        if !seen_ids.contains(id) {
            return Err(Problem::Invalid.error(format!(
                "components[] entry {id} has no matching components/*.spk"
            )));
        }
    }
    outer.extend(extracted);

    let mut flows = Vec::new();
    let mut flow_ids = BTreeSet::new();
    let flow_values: Vec<(String, Value)> = if !flow_inputs.is_empty() {
        flow_inputs
            .iter()
            .map(|source| {
                let value: Value = serde_json::from_slice(&source.data).map_err(|error| {
                    Problem::Invalid.error(format!("flow {}: {error}", source.path))
                })?;
                Ok((source.path.clone(), value))
            })
            .collect::<Result<_, ProblemError>>()?
    } else {
        skeleton
            .get("flows")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .enumerate()
                    .map(|(index, value)| (format!("manifest.flows[{index}]"), value.clone()))
                    .collect()
            })
            .unwrap_or_default()
    };
    for (source, value) in flow_values {
        let flow = normalize_flow(app_id, &source, value)?;
        let id = flow
            .get("id")
            .and_then(Value::as_str)
            .expect("normalized flow id")
            .to_string();
        if !flow_ids.insert(id.clone()) {
            return Err(Problem::Invalid.error(format!("duplicate flow id: {id}")));
        }
        flows.push(flow);
    }

    outer.sort_by(|left, right| left.path.cmp(&right.path));
    *sources = outer;
    Ok(CompositeParts {
        components,
        capabilities,
        flows,
        config_tabs,
    })
}

fn parse_skeleton_components(
    skeleton: &Map<String, Value>,
) -> Result<Vec<Map<String, Value>>, ProblemError> {
    let Some(value) = skeleton.get("components") else {
        return Ok(Vec::new());
    };
    let items = value.as_array().ok_or_else(|| {
        Problem::Invalid.error("manifest.json skeleton components must be an array")
    })?;
    items
        .iter()
        .map(|item| {
            item.as_object().cloned().ok_or_else(|| {
                Problem::Invalid
                    .error("manifest.json skeleton components[] entries must be objects")
            })
        })
        .collect()
}

fn skeleton_component_metadata(
    entries: &[Map<String, Value>],
) -> Result<BTreeMap<String, Map<String, Value>>, ProblemError> {
    let mut map = BTreeMap::new();
    for entry in entries {
        let id = entry
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Problem::Invalid.error("manifest.json skeleton components[] need a string id")
            })?
            .to_string();
        if !crate::kernel::registry::valid_id(&id) {
            return Err(Problem::Invalid.error(format!("invalid component id: {id}")));
        }
        if map.insert(id.clone(), entry.clone()).is_some() {
            return Err(Problem::Invalid.error(format!("duplicate component id: {id}")));
        }
    }
    Ok(map)
}

fn check_skeleton_lock(
    expected: &Map<String, Value>,
    manifest: &package::Manifest,
    device: Option<&str>,
    sha256: &str,
    label: &str,
) -> Result<(), ProblemError> {
    if let Some(version) = expected.get("version").and_then(Value::as_str) {
        if version != manifest.version {
            return Err(Problem::Invalid.error(format!(
                "component {} in {label} is version {}, but manifest.json skeleton locks {}",
                manifest.id(),
                manifest.version,
                version
            )));
        }
    }
    if let Some(platform) = expected.get("platform").and_then(Value::as_str) {
        if platform != manifest.platform {
            return Err(Problem::UnsupportedPlatform.error(format!(
                "component {} in {label} is for {}, but manifest.json skeleton locks {}",
                manifest.id(),
                manifest.platform,
                platform
            )));
        }
    }
    if let Some(locked) = expected.get("sha256").and_then(Value::as_str) {
        if locked != sha256 {
            return Err(Problem::Invalid.error(format!(
                "component {} in {label} sha256 {sha256} does not match manifest.json skeleton lock {locked}",
                manifest.id()
            )));
        }
    }
    if let Some(value) = expected.get("device") {
        let locked = value.as_str();
        if locked != device {
            return Err(Problem::Invalid.error(format!(
                "component {} in {label} device {:?} does not match manifest.json skeleton lock {:?}",
                manifest.id(),
                device,
                locked
            )));
        }
    }
    Ok(())
}

fn config_tab(
    manifest: &package::Manifest,
    files: &[FileData],
) -> Result<Option<ConfigTab>, ProblemError> {
    let Some(path) = package::model::config_schema::schema_path(manifest, |candidate| {
        files.iter().any(|file| file.path == candidate)
    }) else {
        return Ok(None);
    };
    let file = files.iter().find(|file| file.path == path).ok_or_else(|| {
        Problem::Invalid.error(format!(
            "component {} config schema is not in files[]: {}",
            manifest.id(),
            path
        ))
    })?;
    let parsed = package::model::config_schema::parse_schema(&file.data).map_err(|reason| {
        Problem::Invalid.error(format!(
            "component {} config schema {}: {}",
            manifest.id(),
            path,
            reason
        ))
    })?;
    let title = parsed
        .title
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| manifest.name.clone());
    let schema = schema_value(&file.data).map_err(|reason| {
        Problem::Invalid.error(format!(
            "component {} config schema {}: {}",
            manifest.id(),
            path,
            reason
        ))
    })?;
    Ok(Some(ConfigTab {
        dep: manifest.id().to_string(),
        title,
        schema,
    }))
}

fn normalize_flow(app_id: &str, source: &str, mut value: Value) -> Result<Value, ProblemError> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| Problem::Invalid.error(format!("flow {source} must be a JSON object")))?;
    let raw_id = object
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| Problem::Invalid.error(format!("flow {source}: id must be a string")))?
        .to_string();
    if raw_id.is_empty() {
        return Err(Problem::Invalid.error(format!("flow {source}: id must not be empty")));
    }
    let prefix = format!("{app_id}.");
    let internal = if raw_id.starts_with(&prefix) {
        raw_id
    } else {
        format!("{prefix}{raw_id}")
    };
    if !valid_flow_id(&internal) {
        return Err(Problem::Invalid.error(format!(
            "flow {source}: id {internal:?} is not a valid flow id (allowed: ASCII letters, digits, -, _, .; 1..=64; not starting with . or ending with .config)"
        )));
    }
    object.insert("id".into(), Value::String(internal.clone()));
    #[cfg(feature = "flow")]
    {
        let doc = crate::flow::validate::parse(value.clone()).map_err(|issues| {
            Problem::Invalid.error(format!(
                "flow {source} ({internal}): {}",
                crate::flow::validate::describe_issues(&issues)
            ))
        })?;
        if doc.id != internal {
            return Err(Problem::Invalid.error(format!(
                "flow {source}: normalized id {internal:?} != {}",
                doc.id
            )));
        }
        if doc.bindings.is_none() {
            return Err(Problem::Invalid.error(format!(
                "flow {source} ({internal}) must declare fixed bindings"
            )));
        }
    }
    #[cfg(not(feature = "flow"))]
    {
        if !object.get("bindings").is_some_and(Value::is_object) {
            return Err(Problem::Invalid.error(format!(
                "flow {source} ({internal}) must declare fixed bindings"
            )));
        }
    }
    Ok(value)
}
