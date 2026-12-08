//! flow 引用解析 seam：loader 与引擎共用。
//!
//! `subflow.flow` + 可选 `version` 解析成 `FlowDoc`；loader 用它在加载期做
//! 递归组检查，引擎用它在运行期起子 run。找不到返回 `None`，由调用方决定
//! 是加载期拒绝还是运行期失败。

use std::collections::BTreeMap;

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

    pub fn get(&self, flow: &str) -> Option<&FlowDoc> {
        self.docs.get(flow)
    }

    pub fn len(&self) -> usize {
        self.docs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.docs.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &FlowDoc)> {
        self.docs.iter()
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
