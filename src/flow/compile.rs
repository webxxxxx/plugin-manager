//! 从 `FlowDoc` 生成静态 Plan。
//!
//! Plan 只做拓扑：节点顺序、根、内容哈希。边/join 的准入由运行时按文档
//! 解释；编辑器也可以用同一份 order 做布局。

use std::collections::BTreeSet;

use serde::Serialize;
use sha2::{Digest, Sha256};

use super::doc::FlowDoc;
use super::validate::{self, Issue};

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Plan {
    pub hash: String,
    /// 拓扑序；self-edge 不参与。
    pub order: Vec<String>,
    /// 没有非 self 入边的节点。
    pub roots: Vec<String>,
}

pub fn compile(doc: &FlowDoc) -> Result<Plan, Vec<Issue>> {
    let issues = validate::validate(doc);
    if !issues.is_empty() {
        return Err(issues);
    }

    let order = validate::order(&doc.graph);
    let incoming: BTreeSet<&str> = doc
        .graph
        .edges
        .iter()
        .filter(|edge| edge.from != edge.to)
        .map(|edge| edge.to.as_str())
        .collect();
    let roots = doc
        .graph
        .nodes
        .iter()
        .filter(|node| !incoming.contains(node.id()))
        .map(|node| node.id().to_string())
        .collect();
    let hash = match content_hash(doc) {
        Ok(hash) => hash,
        Err(issue) => return Err(vec![issue]),
    };

    Ok(Plan { hash, order, roots })
}

/// 内容哈希：去掉 `layout`（编辑器坐标）、`meta`（展示信息）与 `extensions`
/// （注释型扩展）后算。
pub fn content_hash(doc: &FlowDoc) -> Result<String, Issue> {
    let mut canonical = doc.clone();
    canonical.layout = None;
    canonical.meta = None;
    canonical.extensions.clear();
    let bytes = serde_json::to_vec(&canonical)
        .map_err(|error| Issue::new("/", "flow.hash", format!("文档无法序列化为 JSON：{error}")))?;
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(7 + digest.len() * 2);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    Ok(hex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::doc::Meta;
    use crate::flow::validate::parse;
    use serde_json::json;

    fn doc() -> FlowDoc {
        parse(json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [
                    {"id": "fetch", "kind": "task", "uses": "http.get@1"},
                    {"id": "build", "kind": "value", "out": {"body": {"$from": "/nodes/fetch/out"}}}
                ],
                "edges": [{"from": "fetch", "to": "build"}]
            }
        }))
        .expect("doc")
    }

    #[test]
    fn compiles_the_topological_order_and_roots() {
        let plan = compile(&doc()).expect("plan");
        assert_eq!(plan.order, ["fetch", "build"]);
        assert_eq!(plan.roots, ["fetch"]);
    }

    #[test]
    fn layout_meta_and_extensions_do_not_change_the_hash() {
        let mut first = doc();
        first.layout = Some(json!({"schema": 1}));
        first.meta = Some(Meta {
            title: "one".into(),
            ..Default::default()
        });
        first.extensions.insert("note".into(), json!("a"));
        let mut second = doc();
        second.meta = Some(Meta {
            title: "two".into(),
            ..Default::default()
        });
        assert_eq!(
            content_hash(&first).expect("hash"),
            content_hash(&second).expect("hash")
        );
    }

    #[test]
    fn different_graphs_have_different_hashes() {
        let first = content_hash(&doc()).expect("hash");
        let mut second = doc();
        second.version = "1.0.1".into();
        assert_ne!(first, content_hash(&second).expect("hash"));
    }

    #[test]
    fn the_plan_carries_only_hash_order_and_roots() {
        let plan = compile(&doc()).expect("plan");
        let json = serde_json::to_value(&plan).expect("json");
        assert!(json.get("id").is_none());
        assert!(json.get("version").is_none());
        assert!(json.get("hash").is_some());
        assert!(json.get("order").is_some());
        assert!(json.get("roots").is_some());
    }
}
