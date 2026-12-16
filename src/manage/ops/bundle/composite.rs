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
//! - `manifest.json` 骨架：应用元数据；也可预先带 `components` 锁（只用于
//!   精简包的引用锁输入，或给组件补充 `source` 元数据）。
//!
//! 两种模式的 `files[]` 会重算；不会注入 supervisor 二进制。

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Map, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage as package;
use crate::manage::model::component::ConfigTab;
use crate::manage::model::manifest::FileData;

use super::scan::SourceFile;

pub(super) struct CompositeParts {
    pub(super) components: Vec<Value>,
    /// 有 `.spk` 组件时由组件 manifest 聚合生成；无组件输入时保留骨架。
    pub(super) capabilities: Option<Vec<Value>>,
    pub(super) flows: Vec<Value>,
    /// 有 `.spk` 组件时由组件配置 schema 聚合生成；无组件输入时保留骨架。
    pub(super) config_tabs: Option<Vec<Value>>,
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
        || path.starts_with("payload/components/")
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
        } else if source.path.starts_with("payload/components/") {
            return Err(Problem::Invalid.error(format!(
                "payload/components/ is managed by plugin bundle; move component packages to components/: {}",
                source.path
            )));
        } else {
            outer.push(source);
        }
    }

    let skeleton_components = parse_skeleton_components(skeleton)?;
    let (components, capabilities, config_tabs) = if component_inputs.is_empty() {
        if fat {
            return Err(
                Problem::Invalid.error("--fat requires component .spk files under components/")
            );
        }
        if !skeleton_components.is_empty() {
            let mut refs = Vec::with_capacity(skeleton_components.len());
            let mut seen = BTreeSet::new();
            for entry in skeleton_components {
                let value = Value::Object(entry);
                let id = value
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| Problem::Invalid.error("components[] entries need a string id"))?
                    .to_string();
                if !seen.insert(id.clone()) {
                    return Err(Problem::Invalid.error(format!("duplicate component id: {}", id)));
                }
                let mut object = value.as_object().cloned().unwrap_or_default();
                // 精简包只带引用锁；输入骨架若带 path，输出也不保留载荷路径。
                object.remove("path");
                refs.push(Value::Object(object));
            }
            (refs, None, None)
        } else {
            (Vec::new(), None, None)
        }
    } else {
        let metadata = skeleton_component_metadata(&skeleton_components)?;
        let mut components = Vec::with_capacity(component_inputs.len());
        let mut capabilities = Vec::new();
        let mut config_tabs = Vec::new();
        let mut seen_ids = BTreeSet::new();
        let mut extracted = Vec::new();
        for source in &component_inputs {
            let label = &source.path;
            let inspected = package::inspect_bytes_with(&source.data, None, Path::new(""))
                .map_err(|error| {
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
            let device = manifest
                .compat
                .as_ref()
                .and_then(|compat| compat.devices.first())
                .cloned();
            if let Some(expected) = metadata.get(manifest.id()) {
                check_skeleton_lock(expected, manifest, device.as_deref(), &sha256, label)?;
            }
            let dir = format!("payload/components/{}", manifest.id());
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
                let mut value = Map::new();
                value.insert(
                    "name".into(),
                    Value::String(format!("{}.{}", manifest.id(), capability.name)),
                );
                value.insert("desc".into(), Value::String(capability.desc.clone()));
                value.insert("inputSchema".into(), capability.input_schema.clone());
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
                let nested_manifest = format!("payload/components/{}/manifest.json", manifest.id());
                extracted.push(SourceFile {
                    path: nested_manifest,
                    data: inspected.package.manifest_bytes.clone(),
                    mode: 0o644,
                });
                if !inspected.package.signature_bytes.is_empty() {
                    extracted.push(SourceFile {
                        path: format!("payload/components/{}/signature.json", manifest.id()),
                        data: inspected.package.signature_bytes.clone(),
                        mode: 0o644,
                    });
                }
                for file in &inspected.package.files {
                    extracted.push(SourceFile {
                        path: format!("payload/components/{}/{}", manifest.id(), file.path),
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
        (components, Some(capabilities), Some(config_tabs))
    };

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

fn schema_value(bytes: &[u8]) -> Result<Value, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "config schema is not UTF-8".to_string())?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    serde_json::from_str::<Value>(text)
        .map_err(|error| format!("config schema is not JSON: {error}"))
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

#[cfg(feature = "flow")]
fn valid_flow_id(id: &str) -> bool {
    crate::flow::store::valid_id(id)
}

#[cfg(not(feature = "flow"))]
fn valid_flow_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && !id.starts_with('.')
        && !id.ends_with(".config")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// 复合包至少要有一个组件引用或一条应用 flow；否则它既不是单插件包，
/// 也没有可装载的复合内容。
pub(super) fn require_content(parts: &CompositeParts) -> Result<(), ProblemError> {
    if parts.components.is_empty() && parts.flows.is_empty() {
        return Err(
            Problem::Invalid.error("composite bundle needs components/*.spk or flows/*.json")
        );
    }
    Ok(())
}
