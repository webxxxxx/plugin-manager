//! 闸门、暂停/批准、repeat 与 cache 的测试。

use super::*;
#[test]
fn a_target_limit_blocks_dispatch_and_releases_on_completion() {
    let mut settings = settings();
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "one", "target": "a.get"},
        {"id": "two", "target": "a.get"},
        {"id": "three", "target": "a.get"}
    ]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only one slot is available");
    assert_eq!(harness.engine.target_in_flight().get("a"), Some(&1));
    harness.fake.complete(json!("ok"));
    harness.now = Now::at(harness.now.mono_ms + 5, harness.now.epoch_secs);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the next step takes the slot");
    assert_eq!(harness.engine.target_in_flight().get("a"), Some(&1));
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.steps[0].queue_ms, Some(0), "unblocked at t=0");
    assert_eq!(record.steps[1].queue_ms, Some(5), "waited for the slot");
}

#[test]
fn a_limited_step_does_not_consume_a_parallel_slot() {
    let mut settings = settings();
    settings.flow_parallel_steps = Some(2);
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("b.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "one", "target": "a.get"},
        {"id": "two", "target": "a.get"},
        {"id": "other", "target": "b.get"}
    ]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    let targets: Vec<&str> = harness
        .fake
        .calls
        .iter()
        .map(|call| call.capability.as_str())
        .collect();
    assert_eq!(
        targets,
        vec!["get", "get"],
        "the limited step waits, so another target's step gets the second slot"
    );
    assert_eq!(harness.fake.calls.len(), 2, "both parallel slots are used");
}

#[test]
fn a_loop_item_passes_the_target_gate() {
    let mut settings = settings();
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3, "parallel": 3}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "one item holds the only slot");
    harness.fake.complete(json!("ok"));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the next item takes the slot");
}

#[test]
fn cancelling_a_run_releases_target_slots() {
    let mut settings = settings();
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.engine.target_in_flight().get("a"), Some(&1));
    assert!(harness.engine.cancel(&id, &harness.clock));
    assert!(
        harness.engine.target_in_flight().is_empty(),
        "cancel releases the target slot"
    );
}

#[test]
fn a_gate_pauses_the_run_until_approved() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness.fake.calls.is_empty(), "the gate stops the dispatch");
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.gate_step.as_deref(), Some("one"));
    assert!(harness
        .engine
        .approve(&id, Some("ok".into()), harness.now, &harness.clock)
        .is_some());
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "approval resumes the dispatch");
    harness.fake.complete(json!("done"));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.approve_note.as_deref(), Some("ok"));
    assert!(record.approved_at.is_some());
}

#[test]
fn a_paused_run_does_not_hold_a_run_slot() {
    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let gated = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let plain = json!({"steps": [{"id": "other", "target": "a.get"}]});
    harness.submit("f1", gated, json!({}), Value::Null);
    harness.submit("f2", plain, json!({}), Value::Null);
    // First pass pauses f1; the next admission sees the freed slot.
    harness.tick();
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the paused run does not hold the only slot"
    );
    let states: Vec<RunState> = harness.engine.list().iter().map(|run| run.state).collect();
    assert!(states.contains(&RunState::Paused));
}

#[test]
fn a_pause_timeout_cancels_the_run() {
    let mut settings = settings();
    settings.flow_pause_timeout_secs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused
    );
    harness.now = Now::at(harness.now.mono_ms + 1_500, harness.now.epoch_secs + 1);
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Cancelled);
    assert!(record.finished_at.is_some());
}

#[test]
fn approving_a_run_that_is_not_paused_is_rejected() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness
        .engine
        .approve(&id, None, harness.now, &harness.clock)
        .is_none());
    assert!(harness
        .engine
        .approve("missing", None, harness.now, &harness.clock)
        .is_none());
}

#[test]
fn every_gate_pauses_once() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "one", "target": "a.get", "gate": true},
        {"id": "two", "target": "a.get", "needs": ["one"], "gate": true}
    ]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness
            .engine
            .get(&id)
            .expect("record")
            .gate_step
            .as_deref(),
        Some("one")
    );
    harness
        .engine
        .approve(&id, None, harness.now, &harness.clock);
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.gate_step.as_deref(), Some("two"));
    harness
        .engine
        .approve(&id, None, harness.now, &harness.clock);
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.approvals.len(), 2, "每条闸门各留一条批准记录");
}

#[test]
fn a_paused_run_still_enforces_in_flight_deadlines() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "slow", "target": "a.get", "timeout": 1},
        {"id": "gate", "target": "a.get", "gate": true}
    ]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "slow is in flight");
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused
    );
    harness.now = Now::at(harness.now.mono_ms + 1_500, harness.now.epoch_secs + 1);
    harness.tick();
    assert!(
        harness.fake.calls[0].token.is_cancelled(),
        "the in-flight call still hits its own deadline while paused"
    );
}

#[test]
fn approving_with_no_free_slot_is_refused() {
    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let gated = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let plain = json!({"steps": [{"id": "other", "target": "a.get"}]});
    let gated_id = harness.submit("f1", gated, json!({}), Value::Null);
    harness.submit("f2", plain, json!({}), Value::Null);
    harness.tick();
    harness.tick();
    assert!(
        harness
            .engine
            .approve(&gated_id, None, harness.now, &harness.clock)
            .is_none(),
        "no capacity: approving would exceed flow_max_runs"
    );
    harness.fake.complete(json!("ok"));
    harness.tick();
    assert!(
        harness
            .engine
            .approve(&gated_id, None, harness.now, &harness.clock)
            .is_some(),
        "the slot freed by the finished run lets the gate resume"
    );
}

#[test]
fn a_repeat_gets_a_fresh_retry_budget_each_round() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "poll", "target": "a.get", "repeat": repeat_until()}]});
    harness.submit("f", flow, json!({}), Value::Null);
    for _ in 0..2 {
        harness.tick();
        harness.fake.complete(json!({"done": false}));
    }
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Timeout,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "timed out",
    ));
    harness.tick();
    harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "round 3 still has its own retry budget"
    );
    harness.fake.complete(json!({"done": true}));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].repeat_.as_ref().expect("repeat").rounds, 3);
}

#[test]
fn pause_time_does_not_count_against_the_wall_clock() {
    let mut settings = settings();
    settings.flow_max_run_secs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused
    );
    harness.now = Now::at(harness.now.mono_ms + 5_000, harness.now.epoch_secs + 5);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused,
        "a paused run is never wall-clock cancelled"
    );
    harness
        .engine
        .approve(&id, None, harness.now, &harness.clock);
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn a_tolerated_loop_failure_marks_a_capability_flow_partial() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2]},
        "steps": [
            {"id": "each", "target": "a.get",
             "loop": {"over": {"$from": "/const/items"}, "max": 2, "parallel": 2,
                      "max_failures": 1}},
            {"id": "done", "target": "a.get", "needs": ["each"], "output": {"ok": true}}
        ],
        "capability": {"name": "run", "desc": "d", "output": "done",
                       "effect": "read", "idempotent": true}
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "both items in flight");
    harness.fake.fail_at(
        0,
        Failure::new(
            crate::kernel::failure::Class::ImplementationError,
            crate::kernel::failure::Retry::Never,
            "bad item",
        ),
    );
    harness.tick();
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        record.partial,
        "a tolerated loop failure is visible on a capability flow too"
    );
}

#[test]
fn a_continue_step_failure_reaches_a_best_effort_join_as_failed() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "bad", "target": "a.get", "on_error": "continue"},
        {"id": "after", "target": "a.get", "needs": ["bad"],
         "join": {"mode": "best_effort"},
         "input": {"seen": {"$default": [{"$from": "/steps/bad/output"}, "missing"]}}}
    ]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "nope",
    ));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "best_effort still runs");
    assert_eq!(harness.fake.calls[0].arguments, json!({"seen": "missing"}));
    harness.fake.complete(json!("ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.partial);
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(record.steps[1].state, StepState::Succeeded);
}

#[test]
fn a_failed_loop_item_still_consumes_the_step_budget() {
    let mut settings = settings();
    settings.flow_max_steps_per_run = Some(2);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3, "max_failures": 3}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "bad item",
    ));
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    harness.tick();
    match harness.reply() {
        Err(failure) => assert!(
            failure.detail.contains("flow_max_steps_per_run"),
            "the failed item consumed one step call: {}",
            failure.detail
        ),
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn a_reduce_over_limit_fails_the_step_as_implementation_error() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let numbers: Vec<Value> = (0..1001).map(|n| json!(n)).collect();
    let flow = json!({
        "const": {"numbers": numbers},
        "steps": [{"id": "one", "target": "a.get",
                   "input": {"sum": {"$reduce": [{"$from": "/const/numbers"}, 0,
                                                 {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}]}}}]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness.fake.calls.is_empty(), "the step never dispatches");
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(
        record.steps[0].class.as_deref(),
        Some("implementation_error")
    );
    assert_eq!(
        record.steps[0].attempts, 0,
        "an input error is never retried"
    );
}

#[test]
fn an_unsafe_retryable_failure_is_not_retried() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Write, false);
    let flow = json!({"steps": [step("run", "a.get")]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Busy,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "busy",
    ));
    harness.tick();
    assert!(
        harness.fake.calls.is_empty(),
        "a non-idempotent write is not retried"
    );
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 1);
}

#[test]
fn a_safe_failure_is_retried_three_times_then_fails() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [step("run", "a.get")]});
    harness.submit("f", flow, json!({}), Value::Null);
    for attempt in 1..=3 {
        harness.tick();
        assert_eq!(harness.fake.calls.len(), 1, "attempt {attempt}");
        harness.fake.fail(Failure::new(
            crate::kernel::failure::Class::Timeout,
            crate::kernel::failure::Retry::After(Duration::from_millis(10)),
            "timed out",
        ));
        // The next tick applies the completion and schedules the backoff; time
        // must pass after that tick for the retry to become due.
        harness.tick();
        harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    }
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 3);
}

#[test]
fn a_failed_step_keeps_its_failure_detail() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "file not found under any root: missing.txt",
    ));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(
        record.steps[0].detail.as_deref(),
        Some("file not found under any root: missing.txt"),
        "the record must carry the failure detail, not only its class"
    );
}

#[test]
fn a_retry_that_succeeds_drops_the_old_failure_detail() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Timeout,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "timed out",
    ));
    harness.tick();
    harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    harness.tick();
    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].detail, None,
        "a step that succeeded on retry must not keep the earlier failure detail"
    );
}

#[test]
fn cancelling_a_queued_run_replies_cancelled() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let id = harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    assert!(harness.engine.cancel(&id, &harness.clock));
    assert!(
        matches!(harness.reply(), Err(failure) if failure.class == crate::kernel::failure::Class::Cancelled)
    );
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Cancelled
    );
    harness.tick();
    assert!(harness.fake.calls.is_empty());
}

#[test]
fn a_changed_definition_cancels_a_queued_run() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [step("run", "a.get")]});
    let binding = json!({"steps": [step("run", "a.get")]});
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.fake.binding = Some(json!({"steps": [step("other", "a.get")]}));
    harness.tick();
    assert!(harness.fake.calls.is_empty());
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Cancelled);
    assert!(
        matches!(harness.reply(), Err(failure) if failure.class == crate::kernel::failure::Class::Cancelled)
    );
}
