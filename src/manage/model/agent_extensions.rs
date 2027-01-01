//! SPK 的 Agent 扩展声明：校验、索引与接口投影。
//!
//! SPK 只在 manifest 里声明 `agentExtensions` 指针（固定指向
//! `payload/web/agent-extensions.json` 且登记在 `files[]`），真正的扩展描述放在
//! 被指向的 JSON 文件。宿主在安装校验和启动扫描时解析一次，把摘要挂在
//! `Service` 上；插件列表从这份索引投影，清单详情由 API 从 `svc.status` 索引
//! 取扩展摘要，不在请求路径上重新解析插件包。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::layout::check_path;
use crate::manage::model::manifest::Manifest;

/// 当前宿主能读的扩展声明协议版本。
pub const PROTOCOL: u32 = 1;
/// 声明文件的字节上限：它只是索引，不应该成为第二个 payload。
pub const MAX_BYTES: usize = 256 * 1024;
/// 单个 SPK 最多声明的扩展数量。
pub const MAX_EXTENSIONS: usize = 64;
/// 单个扩展最多声明的权限数量。
pub const MAX_PERMISSIONS: usize = 32;

const MAX_ID_CHARS: usize = 64;
const MAX_TYPE_CHARS: usize = 32;
const MAX_TITLE_CHARS: usize = 128;
const MAX_DESCRIPTION_CHARS: usize = 1024;
const MAX_PERMISSION_CHARS: usize = 64;
const MAX_ENTRY_CHARS: usize = 512;
const MAX_MODEL_BYTES: usize = 32 * 1024;

/// 声明文件里的原始扩展项。未知字段保留在 `extra`，由 Agent 的协议层解释，
/// 宿主不在这里把扩展类型闭集合化。
#[derive(Debug, Clone, Deserialize)]
struct DeclarationEntry {
    id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(rename = "type")]
    kind: String,
    entry: String,
    #[serde(default)]
    permissions: Vec<String>,
    #[serde(default)]
    icon: Option<String>,
    #[serde(default)]
    model: Option<Value>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Deserialize)]
struct DeclarationFile {
    protocol: Option<u32>,
    extensions: Vec<DeclarationEntry>,
}

/// 一个通过宿主校验的扩展，连同它解析后的 web 相对路径。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AgentExtensionView {
    pub id: String,
    #[serde(rename = "qualifiedId")]
    pub qualified_id: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    pub entry: String,
    pub permissions: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<Value>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// 宿主侧索引：数量/类型/权限摘要是插件列表的稳定部分，`extensions` 是完整
/// 声明（Agent 的清单接口会读取其中的入口与结构化模型贡献）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentExtensionsSummary {
    pub protocol: u32,
    pub count: usize,
    pub types: Vec<String>,
    pub permissions: Vec<String>,
    pub extensions: Vec<AgentExtensionView>,
}

/// 声明文件在包内的路径；未声明时返回 `None`。
pub fn pointer(manifest: &Manifest) -> Option<&str> {
    manifest.agent_extensions.as_deref()
}

/// 校验声明指针本身的形态。内容校验需要文件字节，见 [`validate_manifest`] /
/// [`validate_staged`]。
pub fn check_pointer(manifest: &Manifest) -> Result<(), ProblemError> {
    let Some(pointer) = pointer(manifest) else {
        return Ok(());
    };
    check_path(pointer)?;
    if pointer != "payload/web/agent-extensions.json" {
        return Err(Problem::Invalid.error(
            "agentExtensions must point to payload/web/agent-extensions.json so the Agent can load extension entries",
        ));
    }
    if !manifest.files.iter().any(|file| file.path == pointer) {
        return Err(Problem::Invalid.error(format!("agentExtensions is not in files[]: {pointer}")));
    }
    Ok(())
}

fn valid_slug(value: &str, max: usize) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    value.len() <= max
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || character == '_'
                || character == '-'
        })
}

fn valid_permission(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_PERMISSION_CHARS
        && value.chars().all(|character| {
            character.is_ascii_lowercase()
                || character.is_ascii_digit()
                || matches!(character, '.' | '_' | '-' | ':')
        })
}

fn check_label(value: &str, field: &str, max: usize) -> Result<(), ProblemError> {
    if value.is_empty()
        || value.chars().count() > max
        || value.chars().any(|character| character.is_control())
    {
        return Err(Problem::Invalid.error(format!(
            "{field} must be 1..={max} characters without control characters"
        )));
    }
    Ok(())
}

fn web_relative(
    manifest: &Manifest,
    pointer: &str,
    value: &str,
    field: &str,
) -> Result<String, ProblemError> {
    if value.is_empty() || value.chars().count() > MAX_ENTRY_CHARS {
        return Err(
            Problem::Invalid.error(format!("{field} must be 1..={MAX_ENTRY_CHARS} characters"))
        );
    }
    if value.starts_with('/') {
        return Err(Problem::Invalid.error(format!(
            "{field} must be relative to the declaration directory"
        )));
    }
    let resolved = format!("payload/web/{value}");
    check_path(&resolved)
        .map_err(|_| Problem::Invalid.error(format!("{field} escapes the web root: {value}")))?;
    if !manifest.files.iter().any(|file| file.path == resolved) {
        return Err(Problem::Invalid.error(format!("{field} is not in files[]: {resolved}")));
    }
    // 声明指针固定为 `payload/web/agent-extensions.json`，因此入口相对 web 根解析。
    debug_assert_eq!(pointer, "payload/web/agent-extensions.json");
    Ok(value.to_string())
}

/// 解析并校验一份声明字节，返回宿主索引。`manifest` 用来核对入口路径确实
/// 在包内声明过。
pub fn parse_declaration(
    manifest: &Manifest,
    bytes: &[u8],
) -> Result<AgentExtensionsSummary, ProblemError> {
    if bytes.len() > MAX_BYTES {
        return Err(Problem::TooLarge.error(format!(
            "agentExtensions declaration is {} bytes; the ceiling is {MAX_BYTES}",
            bytes.len()
        )));
    }
    let pointer = pointer(manifest).ok_or_else(|| {
        Problem::Invalid.error("agentExtensions declaration exists without a manifest pointer")
    })?;
    check_pointer(manifest)?;
    let file: DeclarationFile = serde_json::from_slice(bytes).map_err(|error| {
        Problem::Invalid.error(format!(
            "agentExtensions declaration is invalid JSON: {error}"
        ))
    })?;
    let protocol = file
        .protocol
        .ok_or_else(|| Problem::Invalid.error("agentExtensions.protocol is required"))?;
    if protocol != PROTOCOL {
        return Err(Problem::Invalid.error(format!(
            "unsupported agentExtensions protocol {protocol}; this host reads {PROTOCOL}"
        )));
    }
    if file.extensions.len() > MAX_EXTENSIONS {
        return Err(Problem::TooLarge.error(format!(
            "agentExtensions declares {} extensions; the ceiling is {MAX_EXTENSIONS}",
            file.extensions.len()
        )));
    }
    let plugin_id = manifest.id();
    let mut seen = BTreeSet::new();
    let mut types = BTreeSet::new();
    let mut permissions = BTreeSet::new();
    let mut extensions = Vec::with_capacity(file.extensions.len());
    for (index, entry) in file.extensions.into_iter().enumerate() {
        let field = format!("agentExtensions.extensions[{index}]");
        if !valid_slug(&entry.id, MAX_ID_CHARS) {
            return Err(Problem::Invalid.error(format!(
                "{field}.id must match [a-z0-9][a-z0-9_-]{{0,63}}: {}",
                entry.id
            )));
        }
        if !seen.insert(entry.id.clone()) {
            return Err(Problem::Invalid.error(format!(
                "duplicate extension id in agentExtensions: {}",
                entry.id
            )));
        }
        if !valid_slug(&entry.kind, MAX_TYPE_CHARS) {
            return Err(Problem::Invalid.error(format!(
                "{field}.type must match [a-z0-9][a-z0-9_-]{{0,31}}: {}",
                entry.kind
            )));
        }
        let title = match entry.title {
            Some(title) => {
                check_label(&title, &format!("{field}.title"), MAX_TITLE_CHARS)?;
                title
            }
            None => entry.id.clone(),
        };
        if let Some(description) = &entry.description {
            check_label(
                description,
                &format!("{field}.description"),
                MAX_DESCRIPTION_CHARS,
            )?;
        }
        if entry.permissions.len() > MAX_PERMISSIONS {
            return Err(Problem::TooLarge.error(format!(
                "{field}.permissions has {} entries; the ceiling is {MAX_PERMISSIONS}",
                entry.permissions.len()
            )));
        }
        let mut declared_permissions = Vec::with_capacity(entry.permissions.len());
        for permission in entry.permissions {
            if !valid_permission(&permission) {
                return Err(Problem::Invalid.error(format!(
                    "{field}.permissions contains an invalid permission: {permission}"
                )));
            }
            if !declared_permissions.contains(&permission) {
                permissions.insert(permission.clone());
                declared_permissions.push(permission);
            }
        }
        types.insert(entry.kind.clone());
        let extension = AgentExtensionView {
            id: entry.id.clone(),
            qualified_id: format!("{plugin_id}/{}", entry.id),
            title,
            description: entry.description,
            kind: entry.kind,
            entry: web_relative(manifest, pointer, &entry.entry, &format!("{field}.entry"))?,
            permissions: declared_permissions,
            icon: entry
                .icon
                .as_deref()
                .map(|icon| web_relative(manifest, pointer, icon, &format!("{field}.icon")))
                .transpose()?,
            model: entry.model,
            extra: entry.extra,
        };
        if let Some(model) = &extension.model {
            if !model.is_object() {
                return Err(Problem::Invalid.error(format!("{field}.model must be an object")));
            }
            let size = serde_json::to_vec(model)
                .map(|bytes| bytes.len())
                .unwrap_or(usize::MAX);
            if size > MAX_MODEL_BYTES {
                return Err(Problem::TooLarge.error(format!(
                    "{field}.model is {size} bytes; the ceiling is {MAX_MODEL_BYTES}"
                )));
            }
        }
        extensions.push(extension);
    }
    Ok(AgentExtensionsSummary {
        protocol,
        count: extensions.len(),
        types: types.into_iter().collect(),
        permissions: permissions.into_iter().collect(),
        extensions,
    })
}

/// 从已安装版本目录读取并解析声明。
pub fn read_from_version_dir(
    version_dir: &Path,
    manifest: &Manifest,
) -> Result<Option<AgentExtensionsSummary>, ProblemError> {
    let Some(pointer) = pointer(manifest) else {
        return Ok(None);
    };
    check_pointer(manifest)?;
    let path = version_dir.join(pointer);
    let metadata = fs::metadata(&path)
        .map_err(|error| Problem::Internal.error(format!("read agentExtensions: {error}")))?;
    if !metadata.is_file() {
        return Err(Problem::Invalid.error(format!(
            "agentExtensions is not a regular file: {}",
            path.display()
        )));
    }
    if metadata.len() > MAX_BYTES as u64 {
        return Err(Problem::TooLarge.error(format!(
            "agentExtensions declaration is {} bytes; the ceiling is {MAX_BYTES}",
            metadata.len()
        )));
    }
    let bytes = fs::read(&path)
        .map_err(|error| Problem::Internal.error(format!("read agentExtensions: {error}")))?;
    parse_declaration(manifest, &bytes).map(Some)
}

/// 校验暂存目录里的声明（安装流程使用）。
pub fn validate_staged(manifest: &Manifest, root: &Path) -> Result<(), ProblemError> {
    if pointer(manifest).is_none() {
        return Ok(());
    }
    read_from_version_dir(root, manifest)?;
    Ok(())
}

/// 校验内存/打包来源里的声明（bundle 与包校验使用）。
pub fn validate_files(manifest: &Manifest, files: &[(&str, &[u8])]) -> Result<(), ProblemError> {
    let Some(pointer) = pointer(manifest) else {
        return Ok(());
    };
    check_pointer(manifest)?;
    let Some((_, bytes)) = files.iter().find(|(path, _)| *path == pointer) else {
        return Err(Problem::Invalid.error(format!(
            "agentExtensions declaration is missing from the package: {pointer}"
        )));
    };
    parse_declaration(manifest, bytes)?;
    Ok(())
}

/// 把完整索引投影给插件列表：只保留徽标/详情所需的稳定摘要，不把模型贡献
/// 与入口路径塞进每秒刷新的控制台快照。
#[cfg_attr(not(feature = "http"), allow(dead_code))]
pub fn compact_summary(value: &Value) -> Option<Value> {
    let object = value.as_object()?;
    let count = object.get("count").and_then(Value::as_u64)? as usize;
    if count == 0 {
        return None;
    }
    let strings = |key: &str| -> Vec<Value> {
        object
            .get(key)
            .and_then(Value::as_array)
            .map(|items| items.clone())
            .unwrap_or_default()
    };
    let extensions = object
        .get("extensions")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    let entry = item.as_object()?;
                    let mut compact = Map::new();
                    for key in ["id", "qualifiedId", "title", "type", "permissions"] {
                        if let Some(value) = entry.get(key) {
                            compact.insert(key.to_string(), value.clone());
                        }
                    }
                    Some(Value::Object(compact))
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    Some(json!({
        "count": count,
        "types": strings("types"),
        "permissions": strings("permissions"),
        "extensions": extensions,
    }))
}

/// 把索引序列化成 `Service`/`Summary` 使用的完整 JSON 值。
pub fn summary_value(summary: &AgentExtensionsSummary) -> Value {
    serde_json::to_value(summary).unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest_with(_entries: Value, files: Value) -> Manifest {
        serde_json::from_value(json!({
            "schema": 1,
            "id": "demo",
            "name": "Demo",
            "version": "1.0.0",
            "desc": "demo",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/demo"},
            "agentExtensions": "payload/web/agent-extensions.json",
            "files": files
        }))
        .map(|mut manifest: Manifest| {
            // 声明文件本身也必须像其它 web 资源一样登记在 files[] 里。
            if !manifest
                .files
                .iter()
                .any(|file| file.path == "payload/web/agent-extensions.json")
            {
                manifest.files.push(crate::manage::FileEntry {
                    path: "payload/web/agent-extensions.json".into(),
                    size: 2,
                    sha256: "00".into(),
                    mode: 0o644,
                });
            }
            manifest
        })
        .expect("manifest")
    }

    fn files(paths: &[&str]) -> Value {
        paths
            .iter()
            .map(|path| json!({"path": path, "size": 1, "sha256": "00", "mode": 420}))
            .collect()
    }

    #[test]
    fn declaration_summary_keeps_types_permissions_and_entries() {
        let manifest = manifest_with(
            json!([]),
            files(&[
                "payload/bin/demo",
                "payload/web/agent-extensions.json",
                "payload/web/extensions/panel/index.html",
            ]),
        );
        let bytes = serde_json::to_vec(&json!({
            "protocol": 1,
            "extensions": [{
                "id": "board",
                "title": "任务板",
                "type": "panel",
                "entry": "extensions/panel/index.html",
                "permissions": ["context.read", "composer.insert", "context.read"],
                "model": {"syntax": []}
            }]
        }))
        .expect("json");
        let summary = parse_declaration(&manifest, &bytes).expect("summary");
        assert_eq!(summary.count, 1);
        assert_eq!(summary.types, vec!["panel"]);
        assert_eq!(summary.permissions, vec!["composer.insert", "context.read"]);
        assert_eq!(summary.extensions[0].qualified_id, "demo/board");
        assert_eq!(summary.extensions[0].entry, "extensions/panel/index.html");
        assert!(summary.extensions[0].model.is_some());

        let compact = compact_summary(&summary_value(&summary)).expect("compact");
        assert_eq!(compact["count"], 1);
        assert_eq!(compact["extensions"][0]["qualifiedId"], "demo/board");
        assert!(compact["extensions"][0].get("entry").is_none());
        assert!(compact["extensions"][0].get("model").is_none());
    }

    #[test]
    fn declaration_rejects_duplicate_ids_unknown_entries_and_escapes() {
        let manifest = manifest_with(
            json!([]),
            files(&[
                "payload/bin/demo",
                "payload/web/agent-extensions.json",
                "payload/web/ok.js",
            ]),
        );
        let invalid = [
            json!({"protocol": 1, "extensions": [{"id":"a","type":"content","entry":"ok.js"},{"id":"a","type":"content","entry":"ok.js"}]}),
            json!({"protocol": 1, "extensions": [{"id":"a","type":"content","entry":"missing.js"}]}),
            json!({"protocol": 1, "extensions": [{"id":"a","type":"content","entry":"../escape.js"}]}),
            json!({"protocol": 1, "extensions": [{"id":"A","type":"content","entry":"ok.js"}]}),
            json!({"protocol": 1, "extensions": [{"id":"a","type":"Content","entry":"ok.js"}]}),
            json!({"protocol": 1, "extensions": [{"id":"a","type":"content","entry":"ok.js","permissions":["bad permission"]}]}),
            json!({"protocol": 2, "extensions": []}),
        ];
        for value in invalid {
            let error = parse_declaration(&manifest, &serde_json::to_vec(&value).expect("json"))
                .expect_err("invalid declaration");
            assert!(error.to_string().contains("agentExtensions"), "{error}");
        }
    }

    #[test]
    fn declaration_enforces_size_counts_control_chars_and_model_shape() {
        let manifest = manifest_with(
            json!([]),
            files(&[
                "payload/bin/demo",
                "payload/web/agent-extensions.json",
                "payload/web/ok.js",
            ]),
        );
        let too_big = vec![b' '; MAX_BYTES + 1];
        let error = parse_declaration(&manifest, &too_big).expect_err("oversized declaration");
        assert!(error.to_string().contains("ceiling"), "{error}");

        let too_many: Vec<Value> = (0..=MAX_EXTENSIONS)
            .map(|index| {
                json!({
                    "id": format!("e{index}"),
                    "type": "content",
                    "entry": "ok.js"
                })
            })
            .collect();
        let value = json!({"protocol": 1, "extensions": too_many});
        let error = parse_declaration(&manifest, &serde_json::to_vec(&value).expect("json"))
            .expect_err("too many extensions");
        assert!(error.to_string().contains("ceiling"), "{error}");

        let too_many_permissions: Vec<Value> = (0..=MAX_PERMISSIONS)
            .map(|index| json!(format!("p{index}")))
            .collect();
        let value = json!({
            "protocol": 1,
            "extensions": [{
                "id": "x",
                "type": "content",
                "entry": "ok.js",
                "permissions": too_many_permissions
            }]
        });
        let error = parse_declaration(&manifest, &serde_json::to_vec(&value).expect("json"))
            .expect_err("too many permissions");
        assert!(error.to_string().contains("ceiling"), "{error}");

        let value = json!({
            "protocol": 1,
            "extensions": [{
                "id": "x",
                "title": "bad\u{7}",
                "type": "content",
                "entry": "ok.js"
            }]
        });
        let error = parse_declaration(&manifest, &serde_json::to_vec(&value).expect("json"))
            .expect_err("control character");
        assert!(error.to_string().contains("control characters"), "{error}");

        let value = json!({
            "protocol": 1,
            "extensions": [{
                "id": "x",
                "type": "content",
                "entry": "ok.js",
                "model": [1]
            }]
        });
        let error = parse_declaration(&manifest, &serde_json::to_vec(&value).expect("json"))
            .expect_err("non-object model");
        assert!(
            error.to_string().contains("model must be an object"),
            "{error}"
        );

        let syntax: Vec<Value> = (0..16)
            .map(|index| {
                json!({
                    "language": format!("l{index}"),
                    "description": "d".repeat(600),
                    "example": "e".repeat(2000)
                })
            })
            .collect();
        let value = json!({
            "protocol": 1,
            "extensions": [{
                "id": "x",
                "type": "content",
                "entry": "ok.js",
                "model": {"syntax": syntax}
            }]
        });
        let error = parse_declaration(&manifest, &serde_json::to_vec(&value).expect("json"))
            .expect_err("model too large");
        assert!(error.to_string().contains("ceiling"), "{error}");
    }

    #[test]
    fn a_declaration_file_round_trips_from_disk() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-agent-ext");
        let root = temp.path().join("demo");
        let version = root.join("1.0.0");
        std::fs::create_dir_all(version.join("payload/web/extensions")).expect("dir");
        let manifest = manifest_with(
            json!([]),
            files(&[
                "payload/bin/demo",
                "payload/web/agent-extensions.json",
                "payload/web/extensions/ok.js",
            ]),
        );
        let declaration = serde_json::to_vec(&json!({
            "protocol": 1,
            "extensions": [{"id":"ok","type":"content","entry":"extensions/ok.js"}]
        }))
        .expect("json");
        std::fs::write(
            version.join("payload/web/agent-extensions.json"),
            declaration,
        )
        .expect("write");
        let summary = read_from_version_dir(&version, &manifest)
            .expect("read")
            .expect("declared");
        assert_eq!(summary.count, 1);
        assert_eq!(summary.extensions[0].qualified_id, "demo/ok");
    }
}
