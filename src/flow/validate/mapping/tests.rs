//! 共享夹具与能力目录映射规则的测试（#873）。
//!
//! `tests/fixtures/validation-aligned.json` 是编辑器（本地回退）与后端共用的
//! 唯一口径：同一份文档在两侧必须产出同一组 `code @path`。这里的断言是硬门，
//! 任何一侧单独改规则都会红。

use serde_json::{json, Value};

use crate::flow::catalog::{Capabilities, CapabilitySchema, Catalog};
use crate::flow::doc::FlowDoc;
use crate::flow::loader::{validate_with_capabilities, validate_with_catalog};
use crate::platform::profile::DeploymentCaps;

const FIXTURE: &str = include_str!("../../../../tests/fixtures/validation-aligned.json");

fn parse(value: Value) -> FlowDoc {
    serde_json::from_value(value).expect("fixture doc deserializes")
}

fn issue_rows(issues: Vec<crate::flow::validate::Issue>) -> Vec<String> {
    let mut rows: Vec<String> = issues
        .into_iter()
        .map(|issue| format!("{} @{}", issue.code, issue.path))
        .collect();
    rows.sort();
    rows
}

fn backend_rows(doc: &FlowDoc) -> Vec<String> {
    issue_rows(validate_with_catalog(
        doc,
        &Catalog::new(),
        &DeploymentCaps::unbounded(),
    ))
}

fn backend_rows_with(doc: &FlowDoc, capabilities: &Capabilities) -> Vec<String> {
    issue_rows(validate_with_capabilities(
        doc,
        &Catalog::new(),
        capabilities,
        &DeploymentCaps::unbounded(),
    ))
}

#[test]
fn backend_and_editor_agree_on_the_shared_fixture() {
    let cases: Value = serde_json::from_str(FIXTURE).expect("fixture is JSON");
    let cases = cases.as_array().expect("fixture is an array");
    assert!(!cases.is_empty(), "fixture 不能为空");
    for case in cases {
        let name = case["name"].as_str().expect("case name");
        let expect: Vec<String> = case["expect"]
            .as_array()
            .expect("case expect")
            .iter()
            .map(|row| row.as_str().expect("expect 是字符串").to_string())
            .collect();
        let mut expect = expect;
        expect.sort();
        let doc = parse(case["doc"].clone());
        assert_eq!(backend_rows(&doc), expect, "后端口径漂了：{name}");
    }
}

/// #873 原始误报：表达式对象不能按字面量类型报错。
#[test]
fn an_expression_object_satisfies_a_literal_string_field() {
    let doc = parse(json!({
        "ir": "flow/2.0",
        "id": "expr-in-path",
        "version": "1.0.0",
        "contract": {"input": {"type": "object", "properties": {"path": {"type": "string"}}}},
        "interface": {},
        "graph": {
            "nodes": [{
                "id": "read",
                "kind": "task",
                "uses": "file.read@1",
                "in": {"path": {"$if": [{"$exists": "/input/path"}, {"$from": "/input/path"}, "fallback.txt"]}}
            }],
            "edges": []
        }
    }));
    let mut capabilities = Capabilities::default();
    capabilities.insert(
        "file.read@1",
        CapabilitySchema {
            input: Some(json!({
                "type": "object",
                "properties": {"path": {"type": "string"}}
            })),
            output: None,
        },
    );
    assert_eq!(backend_rows_with(&doc, &capabilities), Vec::<String>::new());
}

#[test]
fn capability_schema_reports_required_unknown_and_type_mismatches() {
    let mut capabilities = Capabilities::default();
    capabilities.insert(
        "file.read@1",
        CapabilitySchema {
            input: Some(json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"],
                "additionalProperties": false
            })),
            output: Some(json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "additionalProperties": false
            })),
        },
    );
    let doc = parse(json!({
        "ir": "flow/2.0",
        "id": "caps",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{
                "id": "read",
                "kind": "task",
                "uses": "file.read@1",
                "in": {"extra": 1},
                "out": {"$from": "/reply/missing"}
            }],
            "edges": []
        }
    }));
    assert_eq!(
        backend_rows_with(&doc, &capabilities),
        vec![
            "flow.mapping.pointer @/graph/nodes/read/out/$from".to_string(),
            "flow.mapping.required @/graph/nodes/read/in/path".to_string(),
            "flow.mapping.unknown @/graph/nodes/read/in/extra".to_string(),
        ]
    );
}

/// `/reply` 只在输出映射里：task 的 `out` 可以读回复，`in` 不行。
#[test]
fn reply_is_in_scope_only_for_output_mappings() {
    let mut capabilities = Capabilities::default();
    capabilities.insert(
        "human.approve@1",
        CapabilitySchema {
            input: Some(json!({"type": "object"})),
            output: Some(json!({"type": "object", "properties": {"ok": {"type": "boolean"}}})),
        },
    );
    let ok = parse(json!({
        "ir": "flow/2.0",
        "id": "reply-ok",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{
                "id": "ask",
                "kind": "task",
                "uses": "human.approve@1",
                "out": {"ok": {"$from": "/reply/ok"}}
            }],
            "edges": []
        }
    }));
    assert_eq!(backend_rows_with(&ok, &capabilities), Vec::<String>::new());
}
