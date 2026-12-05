#![cfg(test)]
//! 失败权威（#601）：`on_error` 是唯一的失败开关，入口只决定「值是哪个」。

use super::*;
use crate::kernel::failure::{Class, Failure, Retry};

fn failure(class: Class, detail: &str) -> Failure {
    Failure::new(class, Retry::Never, detail)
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
    flow["capability"] = entrance("answer");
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
    flow["capability"] = entrance("answer");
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
    flow["capability"] = entrance("answer");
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
    flow["capability"] = entrance("answer");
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
    flow["capability"] = entrance("answer");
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

#[test]
fn an_any_success_join_keeps_waiting_after_the_winner_settles() {
    // 反向覆盖：赢家先落定、输家仍在飞，run 不能提前结束（输家不会被取消）。
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "primary", "target": "a.get"},
            {"id": "backup", "target": "a.get", "on_error": "continue"},
            {"id": "answer", "target": "a.get", "needs": ["primary", "backup"],
             "join": {"mode": "any_success"}}
        ]
    });
    flow["capability"] = entrance("answer");
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2);

    harness.fake.complete_at(0, json!("primary ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(
        record.state,
        RunState::Running,
        "the backup branch still runs"
    );
    assert_eq!(harness.fake.calls.len(), 1, "the join is not admitted yet");

    harness
        .fake
        .fail_at(0, failure(Class::ImplementationError, "backup boom"));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the join step now dispatches");
    harness.fake.complete(json!("answer ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.partial);
}

#[test]
fn a_no_failure_join_admits_a_skipped_branch() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "yes", "target": "a.get", "when": true},
            {"id": "no", "target": "a.get", "when": false},
            {"id": "done", "target": "a.get", "needs": ["yes", "no"],
             "join": {"mode": "no_failure"}}
        ]
    });
    flow["capability"] = entrance("done");
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the skipped branch never calls"
    );

    harness.fake.complete(json!("yes"));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "done is dispatched after yes");
    harness.fake.complete(json!("done"));
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].state, StepState::Succeeded);
    assert_eq!(record.steps[1].state, StepState::Skipped);
    assert_eq!(record.steps[1].skip_reason, Some(SkipReason::When));
    assert_eq!(record.steps[2].state, StepState::Succeeded);
    let admission = record.steps[2]
        .admission
        .as_ref()
        .expect("no_failure admission is recorded");
    assert_eq!(admission.join, "no_failure");
    assert!(admission.admitted);
    assert_eq!(
        admission.needs.get("yes").map(String::as_str),
        Some("succeeded")
    );
    assert_eq!(
        admission.needs.get("no").map(String::as_str),
        Some("skipped")
    );
    assert!(
        !record.partial,
        "a skipped branch is not a tolerated failure (#625)"
    );
}

#[test]
fn an_entry_skipped_by_its_join_names_a_failed_predecessor_class() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = json!({
        "steps": [
            {"id": "a", "target": "a.get", "when": false},
            {"id": "b", "target": "a.get", "on_error": "continue"},
            {"id": "answer", "target": "a.get", "needs": ["a", "b"],
             "join": {"mode": "all_success"}}
        ]
    });
    flow["capability"] = entrance("answer");
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only b dispatches");
    harness
        .fake
        .fail_at(0, failure(Class::ImplementationError, "b boom"));
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    let detail = record.error.as_ref().expect("error").detail.clone();
    assert!(detail.contains("a=skipped(when)"), "{detail}");
    assert!(
        detail.contains("b=failed(implementation_error)"),
        "{detail}"
    );
}

#[test]
fn a_wide_join_detail_names_eight_predecessors_and_counts_the_rest() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut steps = Vec::new();
    let mut needs = Vec::new();
    for index in 0..9 {
        let id = format!("p{index}");
        needs.push(id.clone());
        steps.push(json!({"id": id, "target": "a.get", "when": false}));
    }
    steps.push(json!({
        "id": "answer", "target": "a.get", "needs": needs,
        "join": {"mode": "all_success"}
    }));
    let mut flow = json!({"steps": steps});
    flow["capability"] = entrance("answer");
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    let detail = record.error.as_ref().expect("error").detail.clone();
    assert!(detail.contains("and 1 more"), "{detail}");
    assert!(!detail.contains("p8="), "the truncated name is not printed");
}
