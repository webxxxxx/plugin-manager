//! flow 引用解析 seam：loader 与引擎共用。
//!
//! `subflow.flow` + 可选 `version` 解析成 `FlowDoc`；loader 用它在加载期做
//! 递归组检查，引擎用它在运行期起子 run。找不到返回 `None`，由调用方决定
//! 是加载期拒绝还是运行期失败。

use std::collections::BTreeMap;

use serde_json::Value;

use super::doc::FlowDoc;

/// `flow` + 可选 version → 文档。
pub trait FlowCatalog {
    fn resolve(&self, flow: &str, version: Option<&str>) -> Option<FlowDoc>;
}

/// 一份进程内的文档集合：控制面每次读 flows 目录得到一份快照，
/// 加载期校验与运行期子流解析共用它，不再各自读盘。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    docs: BTreeMap<String, FlowDoc>,
}

impl Catalog {
    pub fn new() -> Catalog {
        Catalog::default()
    }

    pub fn insert(&mut self, doc: FlowDoc) {
        self.docs.insert(doc.id.clone(), doc);
    }

    #[cfg(test)]
    pub fn get(&self, flow: &str) -> Option<&FlowDoc> {
        self.docs.get(flow)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.docs.len()
    }
}

impl FlowCatalog for Catalog {
    /// 版本是精确 pin：给了就必须逐字相等，没有「同 major 都算」的模糊匹配。
    fn resolve(&self, flow: &str, version: Option<&str>) -> Option<FlowDoc> {
        let doc = self.docs.get(flow)?;
        match version {
            Some(version) if version != doc.version => None,
            _ => Some(doc.clone()),
        }
    }
}

/// 一条 `uses` 在能力目录里的全部事实（#873）：映射校验只需要入参/出参 schema。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CapabilitySchema {
    pub input: Option<Value>,
    pub output: Option<Value>,
}

/// 能力目录 seam：`uses` → schema。
///
/// 编辑器用 `/api/v1/flows/targets` 的投影做同一件事；校验两端都通过这条
/// seam 取 schema，规则本身在 [`crate::flow::validate`] 里只有一份。
pub trait CapabilityCatalog {
    fn schemas(&self, uses: &str) -> Option<&CapabilitySchema>;
}

/// 没有能力目录时的空实现：只做文档自声明 schema 能覆盖的检查。
///
/// 单测、`compile` 这类不持有 registry 的路径用它；daemon 侧用
/// [`Capabilities`] 带真实 schema。
pub struct NoCapabilities;

impl CapabilityCatalog for NoCapabilities {
    fn schemas(&self, _uses: &str) -> Option<&CapabilitySchema> {
        None
    }
}

/// 一份进程内的能力 schema 快照，key 是文档里的 `uses`（`<service>.<capability>@<major>`）。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Capabilities {
    rows: BTreeMap<String, CapabilitySchema>,
}

impl Capabilities {
    pub fn insert(&mut self, uses: impl Into<String>, schema: CapabilitySchema) {
        self.rows.insert(uses.into(), schema);
    }
}

impl CapabilityCatalog for Capabilities {
    fn schemas(&self, uses: &str) -> Option<&CapabilitySchema> {
        self.rows.get(uses)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::validate;
    use serde_json::json;

    fn doc(id: &str, version: &str) -> FlowDoc {
        validate::parse(json!({
            "ir": "flow/2.0",
            "id": id,
            "version": version,
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{"id": "t", "kind": "task", "uses": "echo@1"}],
                "edges": []
            }
        }))
        .expect("doc")
    }

    #[test]
    fn a_catalog_resolves_a_flow_without_a_pin() {
        let mut catalog = Catalog::new();
        catalog.insert(doc("child", "1.0.0"));
        assert_eq!(
            FlowCatalog::resolve(&catalog, "child", None)
                .expect("resolved")
                .version,
            "1.0.0"
        );
        assert!(FlowCatalog::resolve(&catalog, "child", Some("1.0.1")).is_none());
        assert!(FlowCatalog::resolve(&catalog, "ghost", None).is_none());
    }

    #[test]
    fn inserting_the_same_id_twice_keeps_the_last_document() {
        let mut catalog = Catalog::new();
        catalog.insert(doc("same", "1.0.0"));
        catalog.insert(doc("same", "2.0.0"));
        assert_eq!(catalog.len(), 1);
        assert_eq!(catalog.get("same").expect("doc").version, "2.0.0");
    }
}
