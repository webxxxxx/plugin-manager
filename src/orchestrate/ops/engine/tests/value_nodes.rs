#![cfg(test)]
//! 值节点（#601）：没有 target 的步骤只求值 `output`，不派发调用。

use super::*;
use crate::kernel::failure::{Class, Failure, Retry};

#[test]
fn a_value_node_is_evaluated_without_a_call() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "a", "target": "a.get"},
            {"id": "v", "needs": ["a"],
             "output": {"sum": {"$add": [{"$from": "/steps/a/output/n"}, 1]}}}
        ]
    });
    flow["capability"] = entrance("v");
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only the call step dispatches");
    harness.fake.complete(json!({"n": 1}));
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[1].state, StepState::Succeeded);
    assert_eq!(record.steps[1].target, None, "a value node has no target");
    assert_eq!(record.steps[1].attempts, 0, "it never dispatches a call");
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"sum": 2})),
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn an_any_success_value_node_picks_the_winning_branch() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "primary", "target": "a.get", "on_error": "continue"},
            {"id": "backup", "target": "a.get"},
            {"id": "answer", "needs": ["primary", "backup"],
             "join": {"mode": "any_success"},
             "output": {"via": {"$if": [
                 {"$exists": "/steps/primary/output"}, "primary", "backup"]}}}
        ]
    });
    flow["capability"] = entrance("answer");
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2);

    harness.fake.fail_at(
        0,
        Failure::new(Class::ImplementationError, Retry::Never, "primary boom"),
    );
    harness.fake.complete_at(0, json!("backup ok"));
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.partial);
    assert_eq!(
        harness.fake.calls.len(),
        0,
        "the value node is the entrance but never calls"
    );
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"via": "backup"})),
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn a_value_node_eval_error_fails_the_run() {
    let mut harness = Harness::new(settings());
    let mut flow = json!({
        "steps": [{"id": "v", "output": {"v": {"$from": "/input/missing"}}}]
    });
    flow["capability"] = entrance("v");
    harness.submit("f", flow, json!({}), json!({}));
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(
        record.error.as_ref().map(|error| error.class.as_str()),
        Some("implementation_error")
    );
    let reply = harness.reply();
    assert_eq!(
        reply.expect_err("the value could not be evaluated").class,
        Class::ImplementationError
    );
}

#[test]
fn a_value_node_settles_while_every_call_slot_is_busy() {
    let mut settings = settings();
    settings.flow_parallel_steps = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "a", "target": "a.get"},
            {"id": "v", "output": {"ready": true}}
        ]
    });
    flow["capability"] = entrance("v");
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the call takes the only slot");
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(
        record.steps[1].state,
        StepState::Succeeded,
        "the value node is not blocked by a busy call slot"
    );

    harness.fake.complete(json!("ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
}
