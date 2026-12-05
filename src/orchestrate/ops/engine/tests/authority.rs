#![cfg(test)]
//! 失败权威（#601）：`on_error` 是唯一的失败开关，入口只决定「值是哪个」。

use super::*;
use crate::kernel::failure::{Class, Failure, Retry};

fn failure(class: Class, detail: &str) -> Failure {
    Failure::new(class, Retry::Never, detail)
}

fn capability(output: &str) -> Value {
    json!({
        "capability": {"name": "run", "desc": "d", "output": output,
                       "effect": "read", "idempotent": true}
    })
}

#[test]
fn a_fail_step_fails_the_run_even_when_the_entry_succeeds() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "primary", "target": "a.get"},
            {"id": "answer", "target": "a.get"}
        ]
    });
    flow["capability"] = capability("answer")["capability"].clone();
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "both steps dispatch");

    harness
        .fake
        .fail_at(0, failure(Class::ImplementationError, "boom"));
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(
        record.error.as_ref().map(|error| error.class.as_str()),
        Some("implementation_error"),
        "the failing step's class is the run's failure, not the entry's success"
    );
    assert_eq!(record.steps[1].state, StepState::Succeeded);
    let reply = harness.reply();
    assert_eq!(
        reply.expect_err("the run failed").class,
        Class::ImplementationError
    );
}

#[test]
fn a_continue_step_keeps_the_run_succeeded_and_partial() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "optional", "target": "a.get", "on_error": "continue"},
            {"id": "answer", "target": "a.get"}
        ]
    });
    flow["capability"] = capability("answer")["capability"].clone();
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness
        .fake
        .fail_at(0, failure(Class::ImplementationError, "boom"));
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.partial, "the tolerated failure is still visible");
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(record.steps[1].state, StepState::Succeeded);
    assert!(harness.reply().is_ok());
}

#[test]
fn an_entry_skipped_by_its_when_says_so() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [{"id": "answer", "target": "a.get", "when": false}]
    });
    flow["capability"] = capability("answer")["capability"].clone();
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    let detail = record.error.as_ref().expect("error").detail.clone();
    assert!(
        detail.contains("when condition evaluated to false"),
        "{detail}"
    );
}

#[test]
fn an_entry_skipped_by_its_join_names_each_predecessor() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "a", "target": "a.get", "when": false},
            {"id": "b", "target": "a.get", "when": false},
            {"id": "answer", "target": "a.get", "needs": ["a", "b"],
             "join": {"mode": "all_success"}}
        ]
    });
    flow["capability"] = capability("answer")["capability"].clone();
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    let detail = record.error.as_ref().expect("error").detail.clone();
    assert!(detail.contains("a=skipped"), "{detail}");
    assert!(detail.contains("b=skipped"), "{detail}");
    assert_eq!(harness.fake.calls.len(), 0, "nothing was dispatched");
}

#[test]
fn an_any_success_join_waits_for_the_losing_branch() {
    // 输家不会被取消（写副作用不可撤销）：join 只在前驱全部落定后才被问一次。
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "primary", "target": "a.get", "on_error": "continue"},
            {"id": "backup", "target": "a.get"},
            {"id": "answer", "target": "a.get", "needs": ["primary", "backup"],
             "join": {"mode": "any_success"}}
        ]
    });
    flow["capability"] = capability("answer")["capability"].clone();
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "both branches dispatch");

    harness
        .fake
        .fail_at(0, failure(Class::ImplementationError, "primary boom"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(
        record.state,
        RunState::Running,
        "the join is not admitted early"
    );
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the backup branch is still running"
    );

    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the join step now dispatches");
    harness.fake.complete(json!({"picked": "backup"}));
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.partial);
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(record.steps[1].state, StepState::Succeeded);
    assert_eq!(record.steps[2].state, StepState::Succeeded);
}
