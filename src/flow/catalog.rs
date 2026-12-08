//! flow 引用解析 seam：loader 与引擎共用。
//!
//! `subflow.flow` + 可选 `version` 解析成 `FlowDoc`；loader 用它在加载期做
//! 递归组检查，引擎用它在运行期起子 run。找不到返回 `None`，由调用方决定
//! 是加载期拒绝还是运行期失败。

use super::doc::FlowDoc;

/// `flow` + 可选 version → 文档。
pub trait FlowCatalog {
    fn resolve(&self, flow: &str, version: Option<&str>) -> Option<FlowDoc>;
}
