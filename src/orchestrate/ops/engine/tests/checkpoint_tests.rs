//! Checkpoint and resume behavior for the engine (#518).

use std::fs;

use serde_json::{json, Value};

use crate::kernel::contract::Effect;
use crate::kernel::failure::{Class, Failure, Retry};
use crate::orchestrate::model::run::{RunState, StepState};

use super::{settings, Fake, Harness};

#[test]
fn checkpoint_on_writes_every_step_and_marks_finished() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "checkpoint": true,
        "steps": [{"id": "run", "target": "svc.version", "output": {"ok": {"$from": "/reply"}}}]
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();

    let root = harness.engine.checkpoints_root().join("digest").join(&id);
    let meta = fs::read_to_string(root.join("meta.json")).expect("meta");
    assert!(meta.contains("\"mode\": \"each\""), "{meta}");
    assert!(meta.contains("\"finished_at\""), "{meta}");
    let step = fs::read_to_string(root.join("run.json")).expect("step");
    assert!(step.contains("\"state\": \"succeeded\""), "{step}");
    assert!(step.contains("\"output\""), "{step}");
}

#[test]
fn checkpoint_on_writes_a_running_step_at_dispatch() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "checkpoint": true,
        "steps": [{"id": "run", "target": "svc.version"}]
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);

    let root = harness.engine.checkpoints_root().join("digest").join(&id);
    let step = fs::read_to_string(root.join("run.json")).expect("running step");
    assert!(step.contains("\"state\": \"running\""), "{step}");
    assert!(step.contains("\"input\""), "{step}");
}

#[test]
fn checkpoint_off_writes_the_failed_step_and_completed_outputs() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [
            {"id": "first", "target": "svc.version", "output": {"v": {"$from": "/reply/v"}}},
            {"id": "second", "target": "svc.version", "needs": ["first"],
             "input": {"v": {"$from": "/steps/first/output/v"}}}
        ]
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.fail(Failure::new(
        Class::ImplementationError,
        Retry::Never,
        "boom",
    ));
    harness.tick();

    let root = harness.engine.checkpoints_root().join("digest").join(&id);
    let meta = fs::read_to_string(root.join("meta.json")).expect("meta");
    assert!(meta.contains("\"mode\": \"failure\""), "{meta}");
    let first = fs::read_to_string(root.join("first.json")).expect("first");
    assert!(first.contains("\"state\": \"succeeded\""), "{first}");
    assert!(first.contains("\"output\""), "{first}");
    let second = fs::read_to_string(root.join("second.json")).expect("second");
    assert!(second.contains("\"state\": \"failed\""), "{second}");
    assert!(second.contains("\"input\""), "{second}");
}

#[test]
fn a_succeeded_run_can_rerun_from_a_chosen_step() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "checkpoint": true,
        "steps": [
            {"id": "first", "target": "svc.version", "output": {"v": {"$from": "/reply/v"}}},
            {"id": "second", "target": "svc.version", "needs": ["first"],
             "input": {"v": {"$from": "/steps/first/output/v"}}}
        ]
    });
    let id = harness.submit("digest", flow.clone(), json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();
    harness.fake.complete(json!({"v": 2}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );

    let checkpoint = harness
        .engine
        .load_checkpoint("digest", &id)
        .expect("checkpoint");
    let parsed =
        crate::orchestrate::parse(&flow, &crate::platform::limits::test_default()).expect("flow");
    harness.fake.binding = Some(json!({}));
    let calls_before = harness.fake.calls.len();
    let resumed = harness
        .engine
        .resume(
            "digest".into(),
            parsed,
            json!({}),
            checkpoint,
            "second",
            true,
            &harness.clock,
        )
        .expect("resume a succeeded run");
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        calls_before + 1,
        "only the rerun step calls; the upstream is reused"
    );
    assert_eq!(harness.fake.calls[calls_before].arguments, json!({"v": 1}));
    harness.fake.complete(json!({"v": 3}));
    harness.tick();
    let record = harness.engine.get(&resumed).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.resumed_step.as_deref(), Some("second"));
    assert!(record.steps[0].resumed, "the upstream step is inherited");
}

#[test]
fn a_rerun_bypasses_the_step_cache() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "checkpoint": true,
        "steps": [
            {"id": "first", "target": "svc.version", "output": {"v": {"$from": "/reply/v"}}},
            {"id": "second", "target": "svc.version", "cache": true, "needs": ["first"],
             "input": {"v": {"$from": "/steps/first/output/v"}}}
        ]
    });
    let id = harness.submit("digest", flow.clone(), json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();
    harness.fake.complete(json!({"v": 2}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    // The first run cached "second" under {"v": 1}.
    assert!(harness.fake.calls.is_empty());

    let checkpoint = harness
        .engine
        .load_checkpoint("digest", &id)
        .expect("checkpoint");
    let parsed =
        crate::orchestrate::parse(&flow, &crate::platform::limits::test_default()).expect("flow");
    harness.fake.binding = Some(json!({}));
    let resumed = harness
        .engine
        .resume(
            "digest".into(),
            parsed,
            json!({}),
            checkpoint,
            "second",
            true,
            &harness.clock,
        )
        .expect("resume");
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "a rerun must really call the step, not hit its cache"
    );
    assert_eq!(harness.fake.calls[0].arguments, json!({"v": 1}));
    harness.fake.complete(json!({"v": 3}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&resumed).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn resume_seeds_completed_steps_and_pins_the_failed_input() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [
            {"id": "first", "target": "svc.version", "output": {"v": {"$from": "/reply/v"}}},
            {"id": "second", "target": "svc.version", "needs": ["first"],
             "input": {"v": {"$from": "/steps/first/output/v"}}}
        ]
    });
    let id = harness.submit("digest", flow.clone(), json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.fail(Failure::new(
        Class::ImplementationError,
        Retry::Never,
        "boom",
    ));
    harness.tick();

    let checkpoint = harness
        .engine
        .load_checkpoint("digest", &id)
        .expect("checkpoint");
    let parsed =
        crate::orchestrate::parse(&flow, &crate::platform::limits::test_default()).expect("flow");
    harness.fake.binding = Some(json!({}));
    let resumed = harness
        .engine
        .resume(
            "digest".into(),
            parsed,
            json!({}),
            checkpoint,
            "second",
            true,
            &harness.clock,
        )
        .expect("resume");
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only the resumed step runs");
    assert_eq!(harness.fake.calls[0].arguments, json!({"v": 1}));
    harness.fake.complete(json!({"v": 2}));
    harness.tick();

    let record = harness.engine.get(&resumed).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.resumed_from.as_deref(), Some(id.as_str()));
    assert_eq!(record.resumed_step.as_deref(), Some("second"));
    assert!(record.resumed_force);
    assert!(record.steps[0].resumed, "the completed step is inherited");
    assert_eq!(record.steps[1].state, StepState::Succeeded);
}

#[test]
fn resume_from_one_parallel_branch_reruns_the_failed_sibling() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "checkpoint": true,
        "steps": [
            {"id": "start", "target": "svc.version", "output": {"v": {"$from": "/reply/v"}}},
            {"id": "left", "target": "svc.version", "needs": ["start"]},
            {"id": "right", "target": "svc.version", "needs": ["start"]}
        ]
    });
    let id = harness.submit("digest", flow.clone(), json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "both branches dispatch");
    harness.fake.fail(Failure::new(
        Class::ImplementationError,
        Retry::Never,
        "left boom",
    ));
    harness.tick();
    harness.fake.fail(Failure::new(
        Class::ImplementationError,
        Retry::Never,
        "right boom",
    ));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Failed
    );

    let checkpoint = harness
        .engine
        .load_checkpoint("digest", &id)
        .expect("checkpoint");
    let parsed =
        crate::orchestrate::parse(&flow, &crate::platform::limits::test_default()).expect("flow");
    harness.fake.binding = Some(json!({}));
    let resumed = harness
        .engine
        .resume(
            "digest".into(),
            parsed,
            json!({}),
            checkpoint,
            "left",
            false,
            &harness.clock,
        )
        .expect("resume");
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        2,
        "left and the failed sibling right both run"
    );
    let record = harness.engine.get(&resumed).expect("record");
    assert!(record.steps[0].resumed, "start is inherited");
}
