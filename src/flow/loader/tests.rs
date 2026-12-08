use std::cell::RefCell;
use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::flow::catalog::FlowCatalog;
use crate::flow::doc::FlowDoc;
use crate::flow::loader::validate_with_catalog;
use crate::flow::validate;
use crate::platform::profile::DeploymentCaps;

struct Catalog {
    flows: BTreeMap<String, FlowDoc>,
    /// 记录 (flow, version)，用来断言 loader 把 pin 传给了 catalog。
    seen: RefCell<Vec<(String, Option<String>)>>,
}

impl FlowCatalog for Catalog {
    fn resolve(&self, flow: &str, version: Option<&str>) -> Option<FlowDoc> {
        self.seen
            .borrow_mut()
            .push((flow.to_string(), version.map(str::to_string)));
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
        seen: RefCell::new(Vec::new()),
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
    validate_with_catalog(doc, catalog, &DeploymentCaps::unbounded())
        .into_iter()
        .map(|issue| issue.code)
        .collect()
}

#[test]
fn an_edge_deployment_rejects_a_document_above_its_caps() {
    use crate::platform::profile::{Caps, DeploymentProfile};

    let doc = parse(json!({
        "ir": "flow/2.0",
        "id": "big",
        "version": "1.0.0",
        "contract": {"limits": {"max_nodes": 100}},
        "interface": {},
        "graph": {"nodes": [{"id": "a", "kind": "task", "uses": "a@1"}], "edges": []}
    }));
    let flows = catalog(std::slice::from_ref(&doc));
    let edge = DeploymentCaps::new(
        DeploymentProfile::Edge,
        Caps::table(DeploymentProfile::Edge),
    );
    let issues = validate_with_catalog(&doc, &flows, &edge);
    assert!(
        issues.iter().any(|issue| issue.code == "flow.limit.nodes"),
        "{issues:?}"
    );
    assert!(validate_with_catalog(&doc, &flows, &DeploymentCaps::unbounded()).is_empty());
}

#[test]
fn a_declared_recursion_pair_passes() {
    let a = parse(recursive_doc("a", "g", "b"));
    let b = parse(recursive_doc("b", "g", "a"));
    assert!(
        validate_with_catalog(&a, &catalog(&[a.clone(), b]), &DeploymentCaps::unbounded())
            .is_empty()
    );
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
    let catalog = catalog(&[a.clone(), b]);
    let found = codes(&a, &catalog);
    assert!(found.iter().any(|code| code == "flow.recursion"));
    assert!(catalog
        .seen
        .borrow()
        .iter()
        .any(|(flow, version)| flow == "b" && version.as_deref() == Some("1.0.0")));
}

#[test]
fn a_single_element_self_recursion_passes() {
    let a = parse(recursive_doc("a", "g", "a"));
    assert!(validate_with_catalog(
        &a,
        &catalog(std::slice::from_ref(&a)),
        &DeploymentCaps::unbounded()
    )
    .is_empty());
}

#[test]
fn a_member_without_measure_or_max_depth_is_rejected() {
    let a = parse(recursive_doc("a", "g", "b"));
    let mut b = parse(recursive_doc("b", "g", "a"));
    b.contract.recursion.as_mut().expect("decl").measure = None;
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));

    let mut b = parse(recursive_doc("b", "g", "a"));
    b.contract.recursion.as_mut().expect("decl").max_depth = None;
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn a_member_without_output_cannot_prove_a_base_case() {
    let a = parse(recursive_doc("a", "g", "b"));
    let mut b = recursive_doc("b", "g", "a");
    b["interface"] = json!({});
    let b = parse(b);
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn a_group_call_inside_a_region_also_removes_the_container() {
    let a = parse(recursive_doc("a", "g", "b"));
    let mut b = recursive_doc("b", "g", "a");
    b["graph"] = json!({
        "nodes": [
            {"id": "start", "kind": "value", "out": {}},
            {"id": "wrap", "kind": "region", "mode": "sequence",
             "body": {"nodes": [{"id": "call", "kind": "subflow", "flow": "a"}], "edges": []}},
            {"id": "out", "kind": "value", "out": {}}
        ],
        "edges": [
            {"from": "start", "to": "wrap"},
            {"from": "wrap", "to": "out"}
        ]
    });
    let b = parse(b);
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn one_group_cannot_cover_two_sccs() {
    let mut a_value = recursive_doc("a", "g", "a");
    a_value["graph"]["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "to_b", "kind": "subflow", "flow": "b"
        }));
    a_value["graph"]["edges"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "from": "start", "to": "to_b"
        }));
    let a = parse(a_value);
    let b = parse(recursive_doc("b", "g", "b"));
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
    assert!(
        validate_with_catalog(&a, &catalog(&[a.clone(), b]), &DeploymentCaps::unbounded())
            .is_empty()
    );
}

#[test]
fn a_write_target_needs_idempotency_or_retry_zero() {
    let mut a = recursive_doc("a", "g", "b");
    a["graph"]["nodes"][1]["policy"] = json!({"retry": {"attempts": 2}});
    let a = parse(a);
    let mut b = recursive_doc("b", "g", "a");
    b["contract"]["effect"] = json!("write");
    b["contract"]["idempotent"] = json!(false);
    let b = parse(b);
    let found = codes(&a, &catalog(&[a.clone(), b]));
    assert!(found.iter().any(|code| code == "flow.recursion"));
}

#[test]
fn subflow_retry_is_allowed_on_idempotent_targets() {
    let mut a = recursive_doc("a", "g", "b");
    a["graph"]["nodes"][1]["policy"] = json!({"retry": {"attempts": 2}});
    let a = parse(a);
    let mut b = recursive_doc("b", "g", "a");
    b["contract"]["effect"] = json!("write");
    b["contract"]["idempotent"] = json!(true);
    let b = parse(b);
    assert!(
        validate_with_catalog(&a, &catalog(&[a.clone(), b]), &DeploymentCaps::unbounded())
            .is_empty()
    );
}
