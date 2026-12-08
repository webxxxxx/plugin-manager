use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::flow::catalog::FlowCatalog;
use crate::flow::doc::FlowDoc;
use crate::flow::loader::validate_with_catalog;
use crate::flow::validate;

struct Catalog {
    flows: BTreeMap<String, FlowDoc>,
}

impl FlowCatalog for Catalog {
    fn resolve(&self, flow: &str, _version: Option<&str>) -> Option<FlowDoc> {
        self.flows.get(flow).cloned()
    }
}

fn parse(value: Value) -> FlowDoc {
    validate::parse(value).expect("doc")
}

fn catalog(docs: &[FlowDoc]) -> Catalog {
    Catalog {
        flows: docs
            .iter()
            .map(|doc| (doc.id.clone(), doc.clone()))
            .collect(),
    }
}

/// 组内成员：start → call(另一成员) → out，另有 start → out 基例旁路。
fn recursive_doc(id: &str, group: &str, calls: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {
            "recursion": {
                "group": group,
                "measure": {"$from": "/input/n"},
                "max_depth": 4,
                "max_calls": 10
            }
        },
        "interface": {"capability": {"name": "run", "entry": "start", "output": "out"}},
        "graph": {
            "nodes": [
                {"id": "start", "kind": "value", "out": {}},
                {"id": "call", "kind": "subflow", "flow": calls,
                 "in": {"n": {"$from": "/input/n"}}},
                {"id": "out", "kind": "value", "out": {}}
            ],
            "edges": [
                {"from": "start", "to": "call"},
                {"from": "call", "to": "out"},
                {"from": "start", "to": "out"}
            ]
        }
    })
}

fn codes(doc: &FlowDoc, catalog: &Catalog) -> Vec<String> {
    validate_with_catalog(doc, catalog)
        .into_iter()
        .map(|issue| issue.code)
        .collect()
}

#[test]
fn a_declared_recursion_pair_passes() {
    let a = parse(recursive_doc("a", "g", "b"));
    let b = parse(recursive_doc("b", "g", "a"));
    assert!(validate_with_catalog(&a, &catalog(&[a.clone(), b])).is_empty());
}

#[test]
fn a_member_without_contract_recursion_is_rejected() {
    let a = parse(recursive_doc("a", "g", "b"));
    let mut b = recursive_doc("b", "g", "a");
    b["contract"] = json!({});
    let b = parse(b);
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn a_group_mismatch_is_rejected() {
    let a = parse(recursive_doc("a", "g", "b"));
    let b = parse(recursive_doc("b", "h", "a"));
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn a_missing_base_case_path_is_rejected() {
    let a = parse(recursive_doc("a", "g", "b"));
    let mut b = recursive_doc("b", "g", "a");
    b["graph"]["edges"] = json!([
        {"from": "start", "to": "call"},
        {"from": "call", "to": "out"}
    ]);
    let b = parse(b);
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn an_unresolved_subflow_is_rejected() {
    let a = parse(recursive_doc("a", "g", "missing"));
    let found = codes(&a, &catalog(&[]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn a_version_pin_must_resolve_to_its_version() {
    let mut a = recursive_doc("a", "g", "b");
    a["graph"]["nodes"][1]["version"] = json!("1.0.0");
    let a = parse(a);
    let mut b = recursive_doc("b", "g", "a");
    b["version"] = json!("2.0.0");
    let b = parse(b);
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn a_non_recursive_subflow_is_allowed() {
    let a = parse(json!({
        "ir": "flow/2.0",
        "id": "a",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "call", "kind": "subflow", "flow": "b"}],
            "edges": []
        }
    }));
    let b = parse(json!({
        "ir": "flow/2.0",
        "id": "b",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "v", "kind": "value", "out": {}}],
            "edges": []
        }
    }));
    assert!(validate_with_catalog(&a, &catalog(&[a.clone(), b])).is_empty());
}
