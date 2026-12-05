#![cfg(test)]
//! 复合 wire 与队列的测试：从 `triggers.rs` 再拆一块，保持 700 行上限。

use super::*;
#[test]
fn the_composite_wire_queues_and_replies_through_the_engine() {
    use crate::kernel::contract::{Capability, CapabilityName, ImplRef, Invocation};
    use crate::kernel::registry::Carrier;

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let contract = crate::kernel::registry::contract_for(
        "f",
        "1.0.0",
        vec![Capability {
            name: CapabilityName::new("run"),
            stream: false,
            desc: "d".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
        }],
        Carrier::Launcher,
        &crate::platform::limits::test_default(),
    );
    let launcher = harness.engine.handle().launcher();
    let mut wire = launcher
        .launch(
            &contract,
            &ImplRef {
                tag: crate::kernel::registry::COMPOSITE_TAG.into(),
                binding: flow.clone(),
            },
        )
        .expect("launch");
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    harness.fake.binding = Some(flow);
    wire.call(
        Invocation::new("run", json!({"in": 1}), Duration::from_secs(5)),
        None,
        done,
    )
    .expect("queued");
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"ok": 1})),
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn a_full_queue_answers_busy() {
    let mut harness = Harness::new(Settings {
        flow_queue: Some(1),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [step("run", "a.get")]});
    let binding = json!({"steps": [step("run", "a.get")]});
    let parsed =
        crate::orchestrate::parse(&flow, &crate::platform::limits::test_default()).expect("flow");
    let first = harness.engine.submit(
        "f".into(),
        parsed.clone(),
        binding.clone(),
        Value::Null,
        Trigger::Manual { source: "t".into() },
        None,
        &harness.clock,
    );
    assert!(first.is_ok());
    let second = harness.engine.submit(
        "f".into(),
        parsed,
        binding,
        Value::Null,
        Trigger::Manual { source: "t".into() },
        None,
        &harness.clock,
    );
    assert!(matches!(second, Err(failure) if failure.class == crate::kernel::failure::Class::Busy));
}

#[test]
fn an_output_budget_failure_ends_the_run_and_replies() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    harness.submit(
        "f",
        flow,
        json!({"steps": [step("run", "a.get")]}),
        Value::Null,
    );
    harness.tick();
    harness.fake.complete(json!("x".repeat(9 * 1024 * 1024)));
    harness.tick();
    match harness.reply() {
        Err(failure) => assert_eq!(
            failure.class,
            crate::kernel::failure::Class::ImplementationError
        ),
        other => panic!("budget failure must reply: {other:?}"),
    }
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert!(record.error.is_some());
}

#[test]
fn a_step_deadline_fails_the_step_with_timeout() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Write, false);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "timeout": 1}]});
    harness.submit(
        "f",
        flow,
        json!({"steps": [step("run", "a.get")]}),
        Value::Null,
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    // Let the deadline pass; the carrier never completes.
    harness.now = Now::at(harness.now.mono_ms + 2_000, harness.now.epoch_secs);
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].class.as_deref(), Some("timeout"));
}

#[test]
fn a_changed_binding_reparses_instead_of_reusing_the_cached_flow() {
    use crate::kernel::contract::{Capability, CapabilityName, ImplRef, Invocation};
    use crate::kernel::registry::Carrier;

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("b.get", Effect::Read, true);
    let contract = crate::kernel::registry::contract_for(
        "f",
        "1.0.0",
        vec![Capability {
            name: CapabilityName::new("run"),
            stream: false,
            desc: "d".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
        }],
        Carrier::Launcher,
        &crate::platform::limits::test_default(),
    );
    let first = json!({
        "steps": [{"id": "run", "target": "a.get", "output": {"which": "first"}}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let second = json!({
        "steps": [{"id": "run", "target": "b.get", "output": {"which": "second"}}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let launcher = harness.engine.handle().launcher();

    let mut wire = launcher
        .launch(
            &contract,
            &ImplRef {
                tag: crate::kernel::registry::COMPOSITE_TAG.into(),
                binding: first.clone(),
            },
        )
        .expect("launch");
    harness.fake.binding = Some(first);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(
        Invocation::new("run", json!({}), Duration::from_secs(5)),
        None,
        done,
    )
    .expect("queued");
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"which": "first"})),
        other => panic!("unexpected reply: {other:?}"),
    }

    // Same launcher (same cache), new definition: the second call must run the
    // new flow instead of the cached one.
    let mut wire = launcher
        .launch(
            &contract,
            &ImplRef {
                tag: crate::kernel::registry::COMPOSITE_TAG.into(),
                binding: second.clone(),
            },
        )
        .expect("launch");
    harness.fake.binding = Some(second);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(
        Invocation::new("run", json!({}), Duration::from_secs(5)),
        None,
        done,
    )
    .expect("queued");
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"which": "second"})),
        other => panic!("unexpected reply: {other:?}"),
    }
}
