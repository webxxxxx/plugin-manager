//! Step event channel tests (#523): ordering, caps, retries and termination.

use super::*;
use crate::kernel::contract::{Event, EventKind};

/// Emit one event on the in-flight call, as a carrier would.
fn emit(fake: &Fake, kind: EventKind, data: Value) {
    if let Some(events) = fake.calls.first().and_then(|call| call.events.as_ref()) {
        events(Event { kind, data });
    }
}

fn emit_many(fake: &Fake, kind: EventKind, count: usize) {
    for index in 0..count {
        emit(fake, kind, json!({ "n": index }));
    }
}

#[test]
fn events_are_recorded_in_order_and_do_not_change_the_output() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version",
                   "output": {"text": {"$from": "/reply/text"}}}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    emit(&harness.fake, EventKind::Data, json!({"delta": "a"}));
    emit(&harness.fake, EventKind::Data, json!({"delta": "b"}));
    harness.now = Now::at(250, 1_700_000_000);
    harness.tick();
    harness.fake.complete(json!({"text": "hello"}));
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    let step = &record.steps[0];
    assert_eq!(step.state, StepState::Succeeded);
    assert_eq!(step.output_preview.as_deref(), Some("{\"text\":\"hello\"}"));
    assert_eq!(step.events.len(), 2);
    assert_eq!(step.events[0].seq, 0);
    assert_eq!(step.events[0].attempt, 1);
    assert_eq!(step.events[0].at_ms, 250);
    assert_eq!(step.events[0].kind, "data");
    assert_eq!(step.events[0].data, "{\"delta\":\"a\"}");
    assert_eq!(step.events[0].bytes, "{\"delta\":\"a\"}".len());
    assert_eq!(step.events[1].seq, 1);
    assert!(!step.events_truncated);
    assert_eq!(step.events_dropped, 0);
}

#[test]
fn event_payloads_are_previewed_at_eight_kib() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    let big = "x".repeat(10 * 1024);
    emit(&harness.fake, EventKind::Data, json!({"big": big}));
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    let event = &record.steps[0].events[0];
    assert_eq!(event.data.len(), 8 * 1024, "the preview is 8 KiB");
    assert!(event.bytes > 8 * 1024);
}

#[test]
fn events_over_the_step_count_are_truncated_not_failed() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    emit_many(&harness.fake, EventKind::Data, 300);
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(
        record.state,
        RunState::Succeeded,
        "events never fail a step"
    );
    let step = &record.steps[0];
    assert_eq!(step.state, StepState::Succeeded);
    assert_eq!(step.events.len(), 256);
    assert_eq!(step.events.last().expect("event").seq, 255);
    assert!(step.events_truncated);
    assert_eq!(step.events_dropped, 44);
    assert_eq!(
        step.output_bytes,
        Some(serde_json::to_vec(&json!({"ok": 1})).expect("bytes").len()),
        "the event budget is not the output budget"
    );
}

#[test]
fn a_burst_of_events_never_blocks_a_synchronous_carrier() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    // The sink uses try_send: if it blocked, this test would hang with nothing
    // draining the queue. The elapsed assertion is the explicit timeout.
    let started = std::time::Instant::now();
    emit_many(&harness.fake, EventKind::Data, 5000);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "the event sink must not block the carrier"
    );
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(
        record.state,
        RunState::Succeeded,
        "the burst must not fail the step"
    );
    assert_eq!(record.steps[0].events.len(), 256);
    assert!(record.steps[0].events_truncated);
    assert_eq!(record.steps[0].events_dropped, 5000 - 256);
}

#[test]
fn a_single_event_over_the_payload_cap_is_dropped_and_counted() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    emit(
        &harness.fake,
        EventKind::Progress,
        json!({"big": "x".repeat(70 * 1024)}),
    );
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    let step = &record.steps[0];
    assert!(step.events.is_empty());
    assert!(step.events_truncated);
    assert_eq!(step.events_dropped, 1);
}

#[test]
fn a_retry_keeps_both_attempts_events() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    emit(&harness.fake, EventKind::Data, json!({"try": 1}));
    harness.fake.fail(Failure::new(
        Class::NotRunning,
        Retry::After(Duration::from_secs(1)),
        "try again",
    ));
    harness.tick();
    harness.now = Now::at(1_001, 1_700_000_000);
    harness.tick();
    emit(&harness.fake, EventKind::Data, json!({"try": 2}));
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.steps[0].attempts, 2);
    let events = &record.steps[0].events;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].attempt, 1);
    assert_eq!(events[1].attempt, 2);
    assert_eq!(events[0].seq, 0);
    assert_eq!(events[1].seq, 1);
}

#[test]
fn a_failed_step_keeps_the_events_it_already_sent() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    emit(
        &harness.fake,
        EventKind::Progress,
        json!({"progress": 1, "total": 3}),
    );
    harness.fake.fail(Failure::new(
        Class::ImplementationError,
        Retry::Never,
        "boom",
    ));
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(record.steps[0].events.len(), 1);
    assert_eq!(record.steps[0].events[0].kind, "progress");
}

#[test]
fn a_timed_out_step_keeps_the_events_it_already_sent() {
    let mut harness = Harness::new(settings());
    // Write + not idempotent: a timeout is not retried, so the step settles.
    harness.fake = Fake::default().with_target("a.put", Effect::Write, false);
    let flow = json!({
        "steps": [{"id": "run", "target": "a.put"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "write", "idempotent": false}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    emit(&harness.fake, EventKind::Data, json!({"half": true}));
    harness.now = Now::at(31_000, 1_700_000_000);
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(record.steps[0].class.as_deref(), Some("timeout"));
    assert_eq!(record.steps[0].events.len(), 1);
}

#[test]
fn the_step_event_cap_counts_across_retries() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    emit_many(&harness.fake, EventKind::Data, 200);
    harness.fake.fail(Failure::new(
        Class::NotRunning,
        Retry::After(Duration::from_secs(1)),
        "try again",
    ));
    harness.tick();
    harness.now = Now::at(1_001, 1_700_000_000);
    harness.tick();
    emit_many(&harness.fake, EventKind::Data, 100);
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.steps[0].attempts, 2);
    let events = &record.steps[0].events;
    assert_eq!(events.len(), 256, "the cap is per step, not per attempt");
    assert_eq!(events[255].attempt, 2);
    assert_eq!(record.steps[0].events_dropped, 44);
}

#[test]
fn a_cancelled_run_keeps_the_events_it_already_recorded() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    emit(&harness.fake, EventKind::Data, json!({"seen": 1}));
    harness.tick();
    assert!(harness.engine.cancel(&id, &harness.clock));

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Cancelled);
    assert_eq!(record.steps[0].state, StepState::Cancelled);
    assert_eq!(record.steps[0].events.len(), 1);
}
