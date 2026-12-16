//! 从 `FlowDoc` 生成静态 Plan。
//!
//! Plan 只做拓扑：节点顺序、根、内容哈希。边/join 的准入由运行时按文档
//! 解释；编辑器也可以用同一份 order 做布局。

use std::collections::BTreeSet;

use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::doc::{FlowDoc, Graph, Node, RecursionMode};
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
    let issues = validate::validate(doc, &super::catalog::NoCapabilities);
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

/// 内容哈希：去掉 `layout`（编辑器坐标）、`meta`（展示信息）、`extensions`
/// （注释型扩展）与节点 `desc`（展示信息）后算。
pub fn content_hash(doc: &FlowDoc) -> Result<String, Issue> {
    let mut canonical = doc.clone();
    canonical.layout = None;
    canonical.meta = None;
    canonical.extensions.clear();
    clear_node_descs(&mut canonical.graph);
    canonicalize(&mut canonical);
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

/// canonical 形式：iterate 的 `until` 归一化成 self-edge 的 `when`，保证两种
/// 等价写法得到同一个内容哈希（§7.4.10 加载期 5）。
fn clear_node_descs(graph: &mut Graph) {
    for node in &mut graph.nodes {
        node.common_mut().desc.clear();
        match node {
            Node::Region(region) => clear_node_descs(&mut region.body),
            Node::Recursion(recursion) => clear_node_descs(&mut recursion.body),
            _ => {}
        }
    }
}

fn canonicalize(doc: &mut FlowDoc) {
    canonicalize_graph(&mut doc.graph);
}

fn canonicalize_graph(graph: &mut Graph) {
    let self_edges: BTreeSet<String> = graph
        .edges
        .iter()
        .filter(|edge| edge.from == edge.to)
        .map(|edge| edge.from.clone())
        .collect();
    let mut normalize = Vec::new();
    for node in &mut graph.nodes {
        match node {
            Node::Recursion(recursion) => {
                // 只有存在 self-edge 时才把 until 收进 when；没有 self-edge 的
                // 文档本身不合法，保留 until 让 validate 报错，不在哈希里静默丢弃。
                if recursion.effective_mode() == RecursionMode::Iterate
                    && self_edges.contains(&recursion.common.id)
                {
                    if let Some(until) = recursion.until.take() {
                        normalize.push((recursion.common.id.clone(), until));
                    }
                }
                canonicalize_graph(&mut recursion.body);
            }
            Node::Region(region) => canonicalize_graph(&mut region.body),
            _ => {}
        }
    }
    for (id, until) in normalize {
        if let Some(edge) = graph
            .edges
            .iter_mut()
            .find(|edge| edge.from == id && edge.to == id)
        {
            edge.when = Some(json!({"$not": [until]}));
        }
    }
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
        first.graph.nodes[0].common_mut().desc = "first node".into();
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

    #[test]
    fn until_and_when_forms_have_the_same_hash() {
        let until_form = json!({
            "ir": "flow/2.0",
            "id": "poll",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{
                    "id": "poll", "kind": "recursion", "mode": "iterate",
                    "max": 3, "until": {"$eq": [1, 1]},
                    "body": {"nodes": [], "edges": []}
                }],
                "edges": [{"from": "poll", "to": "poll"}]
            }
        });
        let when_form = json!({
            "ir": "flow/2.0",
            "id": "poll",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{
                    "id": "poll", "kind": "recursion", "mode": "iterate",
                    "max": 3,
                    "body": {"nodes": [], "edges": []}
                }],
                "edges": [{
                    "from": "poll", "to": "poll",
                    "when": {"$not": [{"$eq": [1, 1]}]}
                }]
            }
        });
        let until_doc = parse(until_form).expect("until");
        let when_doc = parse(when_form).expect("when");
        assert_eq!(
            content_hash(&until_doc).expect("hash"),
            content_hash(&when_doc).expect("hash")
        );
    }
}
