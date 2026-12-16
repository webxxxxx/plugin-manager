//! 应用自带 flow 的落盘与归属（#955）。
//!
//! 包内 flow 以 `<app>.<flow>` 为内部 id 写进 flow store 目录；归属从已安装
//! 复合应用包的 manifest 现场投影，不另外维护一份会漂移的索引。这里只做
//! 文件读写与归属查询，安装事务的备份/回滚由 `lifecycle` 管。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use serde_json::Value;

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage::model::component::valid_flow_id;
use crate::manage::model::layout::current_version_at;
use crate::manage::ops::scan::read_manifest;
use crate::platform::paths::Paths;

/// 一条已安装应用 flow 的归属：组标题、组内原名与只读标记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppFlowOwner {
    pub app: String,
    pub app_name: String,
    pub flow_name: String,
}

/// 一条应用 flow 的定义文件与旁路配置路径。
pub fn flow_path(paths: &Paths, id: &str) -> PathBuf {
    paths.flows_dir.join(format!("{id}.json"))
}

pub fn config_path(paths: &Paths, id: &str) -> PathBuf {
    paths.flows_dir.join(format!("{id}.config.json"))
}

/// 从 manifest 的 `flows[]` 提取 `(内部 id, 文档)`；只做形状检查，完整校验在
/// 打包/安装校验阶段完成。
pub fn manifest_flows(
    manifest: &crate::manage::Manifest,
) -> Result<Vec<(String, Value)>, ProblemError> {
    let prefix = format!("{}.", manifest.id());
    let mut flows = Vec::new();
    for (index, value) in manifest.flows.iter().enumerate() {
        let id = value.get("id").and_then(Value::as_str).ok_or_else(|| {
            Problem::Invalid.error(format!(
                "{} flows[{index}].id must be a string",
                manifest.id()
            ))
        })?;
        if id.strip_prefix(&prefix).is_none_or(str::is_empty) || !valid_flow_id(id) {
            return Err(Problem::Invalid.error(format!(
                "{} flows[{index}] has an invalid app flow id: {id}",
                manifest.id()
            )));
        }
        flows.push((id.to_string(), value.clone()));
    }
    Ok(flows)
}

/// 安装事务写入一份 flow 定义（先写同目录临时文件再原子替换）。
pub fn write_flow(paths: &Paths, id: &str, value: &Value) -> Result<(), ProblemError> {
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| Problem::Internal.error(format!("encode flow {id}: {error}")))?;
    write_atomic(&flow_path(paths, id), &bytes)
}

/// 安装事务给新 flow 写默认旁路配置：触发器默认不启用。已有配置保留。
pub fn write_default_config(paths: &Paths, id: &str) -> Result<(), ProblemError> {
    let bytes = serde_json::to_vec_pretty(&serde_json::json!({ "triggers_armed": false }))
        .map_err(|error| Problem::Internal.error(format!("encode flow config {id}: {error}")))?;
    write_atomic(&config_path(paths, id), &bytes)
}

/// 删除一条 flow 的定义与旁路配置；不存在的文件不算错误。
pub fn remove_flow(paths: &Paths, id: &str) -> Result<(), ProblemError> {
    for path in [flow_path(paths, id), config_path(paths, id)] {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Problem::Internal.error(format!(
                    "remove {}: {}",
                    path.display(),
                    error
                )))
            }
        }
    }
    Ok(())
}

/// 已安装复合应用包声明的全部 flow 归属。按文件扫描（坏清单跳过，不让一条
/// 坏应用藏掉其它应用的 flow）。
pub fn app_flow_owners(paths: &Paths) -> BTreeMap<String, AppFlowOwner> {
    let mut owners = BTreeMap::new();
    let discovery = crate::platform::locations::discover(&paths.plugin_roots);
    for entry in &discovery.found {
        let id = entry.id.as_str();
        let directory = entry.root.join(id);
        let Some(version) = current_version_at(&directory) else {
            continue;
        };
        let manifest = match read_manifest(&directory.join(version)) {
            Ok(manifest) => manifest,
            Err(_) => continue,
        };
        if !manifest.is_composite() {
            continue;
        }
        let prefix = format!("{id}.");
        for value in &manifest.flows {
            let Some(flow_id) = value.get("id").and_then(Value::as_str) else {
                continue;
            };
            let Some(flow_name) = flow_id.strip_prefix(&prefix) else {
                continue;
            };
            if flow_name.is_empty() {
                continue;
            }
            owners
                .entry(flow_id.to_string())
                .or_insert_with(|| AppFlowOwner {
                    app: id.to_string(),
                    app_name: manifest.name.clone(),
                    flow_name: flow_name.to_string(),
                });
        }
    }
    owners
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), ProblemError> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(dir)
        .map_err(|error| Problem::Internal.error(format!("create {}: {}", dir.display(), error)))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("flow.json");
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let temporary = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let result = fs::write(&temporary, bytes)
        .and_then(|_| fs::rename(&temporary, path))
        .map_err(|error| Problem::Internal.error(format!("write {}: {}", path.display(), error)));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
