//! 复合应用包（完整包与精简包）的清单与载荷校验（#954）。
#![allow(clippy::result_large_err)] // 统一用 ProblemError；它承载分类/定位字段，不在错误路径上再装箱。
//!
//! 清单层校验组件锁、命名空间能力、固定 bindings 的应用 flow 与配置 tab；
//! 载荷层在完整包里核对每个组件的 `payload/components/<dep>/` 解包结果：
//! 组件自己的 manifest、`files[]` 哈希与尺寸/模式、配置 schema 与聚合元数据
//! 一致。精简包没有组件载荷，只校验清单里的引用锁与元数据形状。

use super::*;

use serde_json::Value;

use crate::kernel::registry::Kind;
use crate::manage::model::component::{
    canonical_component_archive, component_payload_dir, schema_value, valid_flow_id, ComponentRef,
    COMPONENT_PAYLOAD_PREFIX,
};
use crate::manage::model::config_schema;
use crate::manage::model::manifest::FileData;

/// 复合包 manifest 的静态校验；单插件直接返回。
pub(super) fn validate(manifest: &Manifest) -> Result<(), ProblemError> {
    if !manifest.is_composite() {
        if !manifest.flows.is_empty() || !manifest.config_tabs.is_empty() {
            return Err(Problem::Invalid
                .error("flows/configTabs require components[] (a composite app package)"));
        }
        return Ok(());
    }
    super::manifest::check_components(manifest)?;
    check_component_paths(manifest)?;
    check_flows(manifest)?;
    check_config_tabs(manifest)?;
    check_composite_capabilities(manifest)?;
    Ok(())
}

/// `components[].source` 是精简包的商店来源元数据；只接受小而有界的
/// 字符串对象，避免把任意 JSON 当成身份的一部分。
fn check_component_source(id: &str, source: &Value) -> Result<(), ProblemError> {
    let object = source.as_object().ok_or_else(|| {
        Problem::Invalid.error(format!("components[{id}].source must be a JSON object"))
    })?;
    if object.is_empty() || object.len() > 16 {
        return Err(
            Problem::Invalid.error(format!("components[{id}].source must have 1..=16 keys"))
        );
    }
    for (key, value) in object {
        if key.is_empty() || key.len() > 64 || key.chars().any(char::is_control) {
            return Err(Problem::Invalid.error(format!(
                "components[{id}].source has an invalid key: {key:?}"
            )));
        }
        let text = value.as_str().ok_or_else(|| {
            Problem::Invalid.error(format!("components[{id}].source.{key} must be a string"))
        })?;
        if text.is_empty() || text.len() > 512 || text.chars().any(char::is_control) {
            return Err(Problem::Invalid.error(format!(
                "components[{id}].source.{key} must be 1..=512 non-control characters"
            )));
        }
    }
    Ok(())
}

/// 组件锁里可选的路径与设备字段；`path` 指向完整包里的解包目录。
fn check_component_paths(manifest: &Manifest) -> Result<(), ProblemError> {
    let mut paths: Vec<&str> = Vec::new();
    for reference in &manifest.components {
        if let Some(device) = &reference.device {
            crate::platform::compat::validate_device_id(device).map_err(|reason| {
                Problem::Invalid.error(format!("components[{}].device: {}", reference.id, reason))
            })?;
        }
        if let Some(source) = &reference.source {
            check_component_source(&reference.id, source)?;
        }
        let Some(path) = reference.path.as_deref() else {
            continue;
        };
        crate::kernel::layout::check_path(path).map_err(|error| {
            Problem::Invalid.error(format!(
                "components[{}].path: {}",
                reference.id,
                error.detail()
            ))
        })?;
        if !path.starts_with(COMPONENT_PAYLOAD_PREFIX)
            || path.len() <= COMPONENT_PAYLOAD_PREFIX.len()
        {
            return Err(Problem::Invalid.error(format!(
                "components[{}].path must be under {COMPONENT_PAYLOAD_PREFIX}: {}",
                reference.id, path
            )));
        }
        for existing in &paths {
            if path == *existing
                || path.starts_with(&format!("{existing}/"))
                || existing.starts_with(&format!("{path}/"))
            {
                return Err(Problem::Invalid.error(format!(
                    "component payload paths overlap: {} and {}",
                    existing, path
                )));
            }
        }
        paths.push(path);
    }
    Ok(())
}

fn check_flows(manifest: &Manifest) -> Result<(), ProblemError> {
    let app = manifest.id();
    let prefix = format!("{app}.");
    let mut seen = BTreeSet::new();
    for (index, value) in manifest.flows.iter().enumerate() {
        let object = value.as_object().ok_or_else(|| {
            Problem::Invalid.error(format!("flows[{index}] must be a JSON object"))
        })?;
        let id = object
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| Problem::Invalid.error(format!("flows[{index}].id must be a string")))?;
        if id.strip_prefix(&prefix).is_none_or(str::is_empty) {
            return Err(
                Problem::Invalid.error(format!("flows[{index}].id must be <app>.<flow>: {id}"))
            );
        }
        if !valid_flow_id(id) {
            return Err(Problem::Invalid.error(format!(
                "flows[{index}].id is not a valid flow id: {id} (allowed: ASCII letters, digits, -, _, .; 1..=64; not starting with . or ending with .config)"
            )));
        }
        if !seen.insert(id) {
            return Err(Problem::Invalid.error(format!("duplicate flow id: {id}")));
        }
        #[cfg(feature = "flow")]
        {
            let doc = crate::flow::validate::parse(value.clone()).map_err(|issues| {
                Problem::Invalid.error(format!(
                    "flows[{index}] ({id}): {}",
                    crate::flow::validate::describe_issues(&issues)
                ))
            })?;
            if doc.id != id {
                return Err(Problem::Invalid.error(format!(
                    "flows[{index}].id changed during validation: {id} != {}",
                    doc.id
                )));
            }
            if doc.bindings.is_none() {
                return Err(Problem::Invalid
                    .error(format!("flows[{index}] ({id}) must declare fixed bindings")));
            }
        }
        #[cfg(not(feature = "flow"))]
        {
            let fixed = object.get("bindings").and_then(Value::as_object).is_some();
            if !fixed {
                return Err(Problem::Invalid
                    .error(format!("flows[{index}] ({id}) must declare fixed bindings")));
            }
        }
    }
    Ok(())
}

fn check_config_tabs(manifest: &Manifest) -> Result<(), ProblemError> {
    let components: BTreeSet<&str> = manifest
        .components
        .iter()
        .map(|reference| reference.id.as_str())
        .collect();
    let mut seen = BTreeSet::new();
    for (index, tab) in manifest.config_tabs.iter().enumerate() {
        if !components.contains(tab.dep.as_str()) {
            return Err(Problem::Invalid.error(format!(
                "configTabs[{index}].dep does not name a component: {}",
                tab.dep
            )));
        }
        if !seen.insert(tab.dep.as_str()) {
            return Err(
                Problem::Invalid.error(format!("duplicate config tab for component: {}", tab.dep))
            );
        }
        if !super::valid_display_name(&tab.title) {
            return Err(Problem::Invalid.error(format!(
                "configTabs[{index}].title must be non-empty, at most 128 characters and free of control characters"
            )));
        }
        let bytes = serde_json::to_vec(&tab.schema).map_err(|error| {
            Problem::Invalid.error(format!("configTabs[{index}].schema: {error}"))
        })?;
        config_schema::parse_schema(&bytes).map_err(|reason| {
            Problem::Invalid.error(format!("configTabs[{index}] ({}): {reason}", tab.dep))
        })?;
    }
    Ok(())
}

fn check_composite_capabilities(manifest: &Manifest) -> Result<(), ProblemError> {
    let components: BTreeSet<&str> = manifest
        .components
        .iter()
        .map(|reference| reference.id.as_str())
        .collect();
    for (index, capability) in manifest.capabilities.iter().enumerate() {
        if capability.hook.is_some() {
            return Err(Problem::Invalid.error(format!(
                "capabilities[{index}] ({}): composite capabilities are aggregate metadata and must not declare a hook",
                capability.name
            )));
        }
        let Some((dep, rest)) = capability.name.split_once('.') else {
            return Err(Problem::Invalid.error(format!(
                "capabilities[{index}].name must be <dep>.<cap>: {}",
                capability.name
            )));
        };
        if rest.is_empty() || !components.contains(dep) {
            return Err(Problem::Invalid.error(format!(
                "capabilities[{index}].name must be <dep>.<cap> with a declared component: {}",
                capability.name
            )));
        }
    }
    Ok(())
}

/// 校验载荷与清单的对应关系：完整包逐个核对组件解包结果，精简包确认没有
/// 残留组件载荷。
pub(super) fn verify_payload(manifest: &Manifest, files: &[FileData]) -> Result<(), ProblemError> {
    if !manifest.is_composite() {
        return Ok(());
    }
    let by_path: BTreeMap<&str, &FileData> = files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();
    let any_payload_file = files
        .iter()
        .any(|file| file.path.starts_with(COMPONENT_PAYLOAD_PREFIX));
    let any_declared_path = manifest
        .components
        .iter()
        .any(|reference| reference.path.is_some());
    if !any_payload_file && !any_declared_path {
        return Ok(());
    }
    if manifest.components.is_empty() {
        return Err(undeclared_component_file(
            files
                .iter()
                .find(|file| file.path.starts_with(COMPONENT_PAYLOAD_PREFIX))
                .map(|file| file.path.as_str())
                .unwrap_or(COMPONENT_PAYLOAD_PREFIX),
        ));
    }
    let mut component_dirs: Vec<(&ComponentRef, String)> = Vec::new();
    for reference in &manifest.components {
        let dir = reference
            .path
            .clone()
            .unwrap_or_else(|| component_payload_dir(&reference.id));
        component_dirs.push((reference, dir));
    }
    for (reference, dir) in &component_dirs {
        verify_component_payload(manifest, reference, dir, files, &by_path)?;
    }
    for file in files
        .iter()
        .filter(|file| file.path.starts_with(COMPONENT_PAYLOAD_PREFIX))
    {
        let owned = component_dirs
            .iter()
            .any(|(_, dir)| file.path.starts_with(&format!("{dir}/")));
        if !owned {
            return Err(undeclared_component_file(&file.path));
        }
    }
    Ok(())
}

fn undeclared_component_file(path: &str) -> ProblemError {
    Problem::Invalid.error(format!(
        "undeclared component payload file: {} (no component owns this path)",
        path
    ))
}

fn verify_component_payload(
    manifest: &Manifest,
    reference: &ComponentRef,
    dir: &str,
    files: &[FileData],
    by_path: &BTreeMap<&str, &FileData>,
) -> Result<(), ProblemError> {
    let prefix = format!("{dir}/");
    let manifest_path = format!("{prefix}manifest.json");
    let manifest_file = by_path.get(manifest_path.as_str()).ok_or_else(|| {
        Problem::Invalid.error(format!(
            "component {} payload is missing {}",
            reference.id, manifest_path
        ))
    })?;
    let nested = super::parse_manifest(&manifest_file.data).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} manifest {}: {}",
            reference.id,
            manifest_path,
            error.detail()
        ))
    })?;
    super::validate_manifest(&nested).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} manifest {}: {}",
            reference.id,
            manifest_path,
            error.detail()
        ))
    })?;
    super::tar::validate_declared_files(&nested).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} manifest {}: {}",
            reference.id,
            manifest_path,
            error.detail()
        ))
    })?;
    if nested.kind != Kind::Plugin {
        return Err(Problem::Invalid.error(format!(
            "component {} manifest must be a plugin package",
            reference.id
        )));
    }
    if nested.is_composite() {
        return Err(Problem::Invalid.error(format!(
            "component {} manifest must be a single plugin, not another composite package",
            reference.id
        )));
    }
    if nested.id() != reference.id
        || nested.version != reference.version
        || nested.platform != reference.platform
    {
        return Err(Problem::Invalid.error(format!(
            "component {} manifest {} {} {} does not match its lock {} {} {}",
            reference.id,
            nested.id(),
            nested.version,
            nested.platform,
            reference.id,
            reference.version,
            reference.platform
        )));
    }
    let expected_device = nested
        .compat
        .as_ref()
        .and_then(|compat| compat.devices.first())
        .cloned();
    if reference.device != expected_device {
        return Err(Problem::Invalid.error(format!(
            "component {} device lock {:?} does not match manifest compat device {:?}",
            reference.id, reference.device, expected_device
        )));
    }

    let mut nested_files: BTreeMap<&str, &FileData> = BTreeMap::new();
    for entry in &nested.files {
        let full = format!("{prefix}{}", entry.path);
        let file = by_path.get(full.as_str()).ok_or_else(|| {
            Problem::Invalid.error(format!(
                "component {} payload is missing {} ({})",
                reference.id, entry.path, full
            ))
        })?;
        if file.data.len() as u64 != entry.size {
            return Err(Problem::Invalid.error(format!(
                "component {} file {} size mismatch: manifest {}, payload {}",
                reference.id,
                entry.path,
                entry.size,
                file.data.len()
            )));
        }
        if hex_sha256(&file.data) != entry.sha256 {
            return Err(Problem::Invalid.error(format!(
                "component {} file {} sha256 mismatch",
                reference.id, entry.path
            )));
        }
        if file.mode & 0o777 != entry.mode & 0o777 {
            return Err(Problem::Invalid.error(format!(
                "component {} file {} mode mismatch: manifest {:o}, payload {:o}",
                reference.id, entry.path, entry.mode, file.mode
            )));
        }
        nested_files.insert(entry.path.as_str(), file);
    }
    let nested_declared: BTreeSet<&str> = nested_files.keys().copied().collect();
    for file in files.iter().filter(|file| file.path.starts_with(&prefix)) {
        let relative = &file.path[prefix.len()..];
        if matches!(relative, "manifest.json" | "signature.json") {
            continue;
        }
        if !nested_declared.contains(relative) {
            return Err(Problem::Invalid.error(format!(
                "component {} has an undeclared file: {}",
                reference.id, file.path
            )));
        }
    }
    let signature_file = by_path
        .get(format!("{prefix}signature.json").as_str())
        .copied();
    if let Some(signature) = signature_file {
        let parsed: crate::manage::model::manifest::SignatureFile =
            serde_json::from_slice(&signature.data).map_err(|error| {
                Problem::Invalid.error(format!(
                    "component {} signature.json: {}",
                    reference.id, error
                ))
            })?;
        if parsed.alg != "ed25519" {
            return Err(Problem::Invalid.error(format!(
                "component {} signature.json unsupported algorithm: {}",
                reference.id, parsed.alg
            )));
        }
        if !super::valid_key_id(&parsed.key_id) {
            return Err(Problem::Invalid.error(format!(
                "component {} signature.json invalid keyId: {}",
                reference.id, parsed.key_id
            )));
        }
    }

    // 组件的 sha256 身份是原始 .spk 的哈希；完整包只带解包后的内容，因此按
    // 规范 tar 布局重建归档来核对引用锁，防止锁与载荷脱节。
    let nested_entries: Vec<(&str, &[u8], u32)> = nested_files
        .iter()
        .map(|(path, file)| (*path, file.data.as_slice(), file.mode & 0o777))
        .collect();
    let rebuilt = canonical_component_archive(
        &manifest_file.data,
        signature_file.map(|signature| signature.data.as_slice()),
        &nested_entries,
    )
    .map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} canonical archive: {}",
            reference.id,
            error.detail()
        ))
    })?;
    let rebuilt_sha = hex_sha256(&rebuilt);
    if rebuilt_sha != reference.sha256 {
        return Err(Problem::Invalid.error(format!(
            "component {} sha256 lock {} does not match its canonical archive {}",
            reference.id, reference.sha256, rebuilt_sha
        )));
    }

    let borrowed: Vec<(&str, &[u8])> = nested_files
        .iter()
        .map(|(path, file)| (*path, file.data.as_slice()))
        .collect();
    super::validate_script_payload(&nested, &borrowed).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} manifest: {}",
            reference.id,
            error.detail()
        ))
    })?;
    super::check_icon_magic(&nested, &borrowed).map_err(|error| {
        Problem::Invalid.error(format!(
            "component {} manifest: {}",
            reference.id,
            error.detail()
        ))
    })?;
    #[cfg(unix)]
    {
        let mut hooks: Vec<FileData> = Vec::new();
        for path in [
            nested
                .hooks
                .as_ref()
                .and_then(|hooks| hooks.post_install.as_deref()),
            nested
                .hooks
                .as_ref()
                .and_then(|hooks| hooks.pre_remove.as_deref()),
        ]
        .into_iter()
        .flatten()
        {
            if let Some(file) = nested_files.get(path) {
                hooks.push(FileData {
                    path: path.to_string(),
                    data: file.data.clone(),
                    mode: file.mode,
                });
            }
        }
        super::check_hook_shebangs(&nested, &hooks).map_err(|error| {
            Problem::Invalid.error(format!(
                "component {} manifest: {}",
                reference.id,
                error.detail()
            ))
        })?;
    }
    let schema_path =
        config_schema::schema_path(&nested, |candidate| nested_files.contains_key(candidate));
    let tab = manifest
        .config_tabs
        .iter()
        .find(|tab| tab.dep == reference.id);
    match schema_path {
        Some(path) => {
            let file = nested_files.get(path.as_str()).ok_or_else(|| {
                Problem::Invalid.error(format!(
                    "component {} config schema is not in its files[]: {}",
                    reference.id, path
                ))
            })?;
            config_schema::validate_schema_bytes(&path, &file.data).map_err(|error| {
                Problem::Invalid.error(format!(
                    "component {} config schema {}: {}",
                    reference.id,
                    path,
                    error.detail()
                ))
            })?;
            let tab = tab.ok_or_else(|| {
                Problem::Invalid.error(format!(
                    "component {} has a config schema but configTabs has no tab for it",
                    reference.id
                ))
            })?;
            let raw = schema_value(&file.data).map_err(|reason| {
                Problem::Invalid.error(format!(
                    "component {} config schema {}: {}",
                    reference.id, path, reason
                ))
            })?;
            if tab.schema != raw {
                return Err(Problem::Invalid.error(format!(
                    "configTabs ({}) schema does not match component {} config schema",
                    reference.id, reference.id
                )));
            }
        }
        None => {
            if tab.is_some() {
                return Err(Problem::Invalid.error(format!(
                    "configTabs has a tab for component {} but its manifest has no config schema",
                    reference.id
                )));
            }
        }
    }
    verify_component_capabilities(&nested, reference, manifest)?;
    Ok(())
}

fn verify_component_capabilities(
    nested: &Manifest,
    reference: &ComponentRef,
    outer: &Manifest,
) -> Result<(), ProblemError> {
    let expected: BTreeMap<String, &crate::manage::model::manifest::Capability> = nested
        .capabilities
        .iter()
        .map(|capability| (format!("{}.{}", reference.id, capability.name), capability))
        .collect();
    for (name, nested_capability) in &expected {
        let outer_capability = outer
            .capabilities
            .iter()
            .find(|capability| capability.name == *name)
            .ok_or_else(|| {
                Problem::Invalid.error(format!(
                    "component {} capability {} is missing from the outer manifest",
                    reference.id, nested_capability.name
                ))
            })?;
        if outer_capability.desc != nested_capability.desc
            || outer_capability.input_schema != nested_capability.input_schema
            || outer_capability.output_schema != nested_capability.output_schema
        {
            return Err(Problem::Invalid.error(format!(
                "outer capability {} does not match component {} manifest",
                name, reference.id
            )));
        }
    }
    let prefix = format!("{}.", reference.id);
    for capability in &outer.capabilities {
        if let Some(rest) = capability.name.strip_prefix(&prefix) {
            if !expected.contains_key(&capability.name) {
                return Err(Problem::Invalid.error(format!(
                    "outer capability {} has no matching capability {} in component {}",
                    capability.name, rest, reference.id
                )));
            }
        }
    }
    Ok(())
}
