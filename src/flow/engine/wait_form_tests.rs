#![cfg(test)]
//! wait 显式表单 schema 的引擎行为与解析期校验（#951）。

use serde_json::{json, Value};

use super::pause_tests::{config, doc, run_log, FakeClock, AT};
use crate::flow::engine::{drive, signal, Drive, EngineError};
use crate::flow::journal::JournalStore;
use crate::flow::policy::CallCache;
use crate::flow::provider::ProviderSet;
use crate::flow::run::{NodeState, RunStatus};
use crate::flow::validate;
use crate::platform::test_support::TempDir;

#[test]
fn an_explicit_wait_form_is_carried_and_checked_before_signal_succeeds() {
    let schema = json!({
        "type": "object",
        "required": ["answer"],
        "additionalProperties": false,
        "properties": {"answer": {"type": "string", "minLength": 1}}
    });
    let (doc, plan) = doc(
        json!([
            {"id": "w", "kind": "wait", "for": {"signal": "go"}, "form": {"schema": schema}},
            {"id": "done", "kind": "value", "out": {"answer": {"$from": "/nodes/w/out/answer"}}}
        ]),
        json!([{"from": "w", "to": "done"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.form, Some(schema.clone()));
    assert_eq!(view.signal_schema, None, "显式表单不再推导 signal_schema");
    assert_eq!(view.nodes["w"].state, NodeState::Started);

    let error = signal(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "w#1",
        Some(json!({})),
    )
    .expect_err("invalid signal payload");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, "invalid_input"),
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(log.view().status, RunStatus::Paused);

    let view = signal(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "w#1",
        Some(json!({"answer": "ready"})),
    )
    .expect("signal");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"answer": "ready"})));
}

#[test]
fn wait_form_schemas_are_checked_when_the_flow_is_parsed() {
    let wait_with = |id: &str, wait_for: Value, form: Option<Value>| {
        let mut node = json!({"id": "w", "kind": "wait", "for": wait_for});
        if let Some(form) = form {
            node["form"] = form;
        }
        validate::parse(json!({
            "ir": "flow/2.0",
            "id": id,
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {"nodes": [node], "edges": []}
        }))
    };
    let issues = wait_with(
        "bad-wait",
        json!({"signal": "go"}),
        Some(json!({"schema": {"type": "object", "patternProperties": {}}})),
    )
    .expect_err("unsupported keyword");
    let issue = issues
        .iter()
        .find(|issue| issue.code == "flow.wait.form")
        .expect("flow.wait.form issue");
    assert_eq!(issue.path, "/graph/nodes/w/form/schema/patternProperties");

    let issues = wait_with(
        "bad-duration",
        json!({"duration_ms": 10}),
        Some(json!({"schema": {"type": "object"}})),
    )
    .expect_err("duration wait cannot carry form");
    assert!(issues.iter().any(|issue| issue.code == "flow.wait.form"));

    let issues = validate::parse(json!({
        "ir": "flow/2.0",
        "id": "bad-human",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "h", "kind": "human", "form": {"schema": {
                "type": "object", "oneOf": [{"type": "string"}]
            }}}],
            "edges": []
        }
    }))
    .expect_err("human schema");
    let issue = issues
        .iter()
        .find(|issue| issue.code == "flow.human.form")
        .expect("flow.human.form issue");
    assert_eq!(issue.path, "/graph/nodes/h/form/schema/oneOf");
}
