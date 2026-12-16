//! 应用自带 flow 的归属查询与 manifest 形状读取（#955）。
//!
//! flow store 的写入/删除/旁路配置由 flow 域持有（`flow::app`）；这里只读取
//! 已安装应用的 manifest 与 flow 文件名，供编排页分组、只读判定与升级/卸载
//! 清理提供输入。

use std::collections::BTreeMap;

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
