#![cfg(test)]
//! 子 run 与复合 wire 的测试。

use super::*;
#[test]
fn dispatch_passes_the_parent_run_and_step_to_the_carrier() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    let parent = harness.fake.last_parent.clone().expect("parent ref");
    assert_eq!(parent.run, id);
    assert_eq!(parent.step, "one");
}

#[test]
fn a_child_run_records_its_parent_run_and_step() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire(&mut harness);
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent-1".into(),
            step: "call-child".into(),
            ..Default::default()
        });
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.parent_run.as_deref(), Some("parent-1"));
    assert_eq!(child.parent_step.as_deref(), Some("call-child"));
    assert_eq!(child.state, RunState::Succeeded);
}

#[test]
fn a_cancelled_parent_token_cancels_the_child_run() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire(&mut harness);
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent-1".into(),
            step: "call-child".into(),
            ..Default::default()
        });
    let cancel = invocation.cancel.clone();
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    cancel.cancel();
    harness.tick();
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.state, RunState::Cancelled);
    match harness.reply() {
        Err(failure) => {
            assert_eq!(failure.class, crate::kernel::failure::Class::Cancelled);
            assert!(
                failure.detail.contains("parent run cancelled"),
                "{}",
                failure.detail
            );
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn a_child_run_starts_while_the_root_limit_is_full() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let root = harness.submit(
        "root",
        json!({"steps": [{"id": "one", "target": "a.get"}]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the root holds the only slot");

    let mut wire = child_wire(&mut harness);
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: root,
            step: "one".into(),
            ..Default::default()
        });
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        2,
        "a child run is not blocked by flow_max_runs"
    );
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.state, RunState::Running);

    // 根与子都能完成：先结根，再结子。
    harness.fake.complete_at(0, json!({"ok": 1}));
    harness.tick();
    harness.fake.complete_at(0, json!({"ok": 2}));
    harness.tick();
    let runs = harness.engine.list();
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == RunState::Succeeded)
            .count(),
        2,
        "{runs:?}"
    );
}

#[test]
fn approving_a_paused_run_respects_the_root_limit_only_for_roots() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let gated = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let paused_root = harness.submit("f", gated.clone(), json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.get(&paused_root).expect("record").state,
        RunState::Paused
    );
    // 占住唯一的根名额。
    harness.submit(
        "g",
        json!({"steps": [{"id": "one", "target": "a.get"}]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    // 暂停不占名额，但批准要重新占——根名额已满，拒绝。
    assert!(harness
        .engine
        .approve(&paused_root, None, harness.now, &harness.clock)
        .is_none());
    assert_eq!(
        harness.engine.get(&paused_root).expect("record").state,
        RunState::Paused
    );

    // 子 run 的批准不看根名额。
    let mut wire = child_wire_with(&mut harness, gated);
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent".into(),
            step: "one".into(),
            ..Default::default()
        });
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    let child_id = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record")
        .id;
    assert_eq!(
        harness.engine.get(&child_id).expect("record").state,
        RunState::Paused
    );
    assert!(
        harness
            .engine
            .approve(&child_id, None, harness.now, &harness.clock)
            .is_some(),
        "a child run is not gated by flow_max_runs"
    );
}

#[test]
fn a_second_root_run_waits_for_the_root_limit() {
    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    harness.submit("f", flow.clone(), json!({}), Value::Null);
    harness.submit("g", flow, json!({}), Value::Null);
    harness.tick();
    let runs = harness.engine.list();
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == RunState::Running)
            .count(),
        1,
        "{runs:?}"
    );
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == RunState::Queued)
            .count(),
        1,
        "{runs:?}"
    );
    assert_eq!(harness.fake.calls.len(), 1);
}

#[test]
fn two_parents_calling_the_same_child_flow_serialize() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut settings = settings();
    settings.flow_runs_per_flow = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut first = child_wire(&mut harness);
    let mut second = child_wire(&mut harness);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    let other_slot: Arc<Mutex<Option<Result<Reply, Failure>>>> = Arc::new(Mutex::new(None));
    let other = other_slot.clone();
    let second_done: ReplySink = Box::new(move |outcome| {
        *other.lock().expect("reply slot") = Some(outcome);
    });
    let parent = |step: &str| {
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent".into(),
            step: step.into(),
            ..Default::default()
        })
    };
    first.call(parent("one"), None, done).expect("queued");
    second
        .call(parent("two"), None, second_done)
        .expect("queued");
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "runs_per_flow=1 serializes children"
    );
    let runs = harness.engine.list();
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == RunState::Queued)
            .count(),
        1,
        "{runs:?}"
    );
    harness.fake.complete(json!({"ok": 1}));
    // 第一轮结算并移除，下一轮准入放行第二个子 run。
    harness.tick();
    harness.tick();
    let runs = harness.engine.list();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the second child starts after the first finishes: {runs:?}"
    );
}

#[test]
fn a_grandchild_records_the_child_as_its_parent() {
    use crate::kernel::contract::{Invocation, ParentRef};
    use serde_json::Value as Json;

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let parent = harness.submit(
        "parent",
        json!({"steps": [{"id": "one", "target": "a.get"}]}),
        json!({}),
        Value::Null,
    );
    harness.tick();

    let child_flow = json!({
        "steps": [{"id": "run", "target": "a.get"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let mut child = child_wire_with(&mut harness, child_flow.clone());
    let slot: std::sync::Arc<std::sync::Mutex<Option<Result<Reply, Failure>>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    child
        .call(
            Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
                run: parent,
                step: "one".into(),
                ..Default::default()
            }),
            None,
            done,
        )
        .expect("queued");
    harness.tick();
    let child_id = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record")
        .id;

    let mut grandchild = child_wire_with(&mut harness, child_flow);
    let slot: std::sync::Arc<std::sync::Mutex<Option<Result<Reply, Failure>>>> =
        std::sync::Arc::new(std::sync::Mutex::new(None));
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    grandchild
        .call(
            Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
                run: child_id.clone(),
                step: "run".into(),
                ..Default::default()
            }),
            None,
            done,
        )
        .expect("queued");
    harness.tick();
    let grand: Json = harness
        .engine
        .list()
        .into_iter()
        .filter(|run| run.parent_run.as_deref() == Some(child_id.as_str()))
        .find(|run| run.id != child_id)
        .map(|run| json!({"parent_run": run.parent_run, "parent_step": run.parent_step}))
        .expect("grandchild record");
    assert_eq!(grand["parent_run"], child_id);
    assert_eq!(grand["parent_step"], "run");
}

#[test]
fn a_paused_child_freezes_the_parent_step_timeout() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let parent = harness.submit(
        "parent",
        json!({"steps": [{"id": "one", "target": "a.get", "timeout": 1}]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);

    let mut wire = child_wire_with(
        &mut harness,
        json!({
            "steps": [{"id": "run", "target": "a.get", "gate": true}],
            "capability": {"name": "run", "desc": "d", "output": "run",
                           "effect": "read", "idempotent": true}
        }),
    );
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(30)).with_parent(ParentRef {
            run: parent.clone(),
            step: "one".into(),
            ..Default::default()
        });
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    let child_id = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record")
        .id;
    assert_eq!(
        harness.engine.get(&child_id).expect("child").state,
        RunState::Paused
    );

    // 父 step 的超时是 1s；子 run 停在闸门上时，等 5s 也不该超时。
    harness.advance(5);
    harness.tick();
    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(
        record.state,
        RunState::Running,
        "the parent run waits for the gated child"
    );
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "a timeout would have retried and dispatched again"
    );

    assert!(harness
        .engine
        .approve(&child_id, None, harness.now, &harness.clock)
        .is_some());
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        2,
        "the child dispatches after approval"
    );
    assert_eq!(
        harness.engine.get(&parent).expect("parent").state,
        RunState::Running,
        "the restored deadline leaves the parent run in flight"
    );

    harness.fake.complete_at(1, json!({"v": 1}));
    harness.tick();
    harness.fake.complete_at(0, json!({"v": 2}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&parent).expect("parent").state,
        RunState::Succeeded
    );
}

#[test]
fn a_paused_child_is_cancelled_by_its_parent() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire_with(
        &mut harness,
        json!({
            "steps": [{"id": "run", "target": "a.get", "gate": true}],
            "capability": {"name": "run", "desc": "d", "output": "run",
                           "effect": "read", "idempotent": true}
        }),
    );
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent-1".into(),
            step: "call-child".into(),
            ..Default::default()
        });
    let cancel = invocation.cancel.clone();
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.state, RunState::Paused);
    cancel.cancel();
    harness.tick();
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.state, RunState::Cancelled);
}

#[test]
fn a_queued_child_is_cancelled_before_admission() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    // 第一个子 run 占住唯一名额。
    let mut first = child_wire(&mut harness);
    let mut second = child_wire(&mut harness);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    let other_slot: Arc<Mutex<Option<Result<Reply, Failure>>>> = Arc::new(Mutex::new(None));
    let other = other_slot.clone();
    let second_done: ReplySink = Box::new(move |outcome| {
        *other.lock().expect("reply slot") = Some(outcome);
    });
    let parent = ParentRef {
        run: "parent-1".into(),
        step: "call-child".into(),
        ..Default::default()
    };
    let first_invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(parent.clone());
    let second_invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(parent);
    let second_cancel = second_invocation.cancel.clone();
    first.call(first_invocation, None, done).expect("queued");
    second
        .call(second_invocation, None, second_done)
        .expect("queued");
    harness.tick();
    // 让第一个子 run 的调用保持 in-flight，第二个还排在队列里。
    assert_eq!(harness.fake.calls.len(), 1);
    second_cancel.cancel();
    harness.tick();
    let runs = harness.engine.list();
    assert!(
        runs.iter()
            .any(|run| run.state == RunState::Cancelled && run.parent_run.is_some()),
        "{runs:?}"
    );
}

#[test]
fn a_child_failure_reaches_the_parent_verbatim() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire(&mut harness);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(
        crate::kernel::contract::Invocation::new("run", json!({}), Duration::from_secs(5)),
        None,
        done,
    )
    .expect("queued");
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "boom",
    ));
    harness.tick();
    match harness.reply() {
        Err(failure) => {
            assert_eq!(
                failure.class,
                crate::kernel::failure::Class::ImplementationError
            );
            assert_eq!(failure.detail, "boom");
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn stopping_a_child_names_it_in_the_parent_failure() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire(&mut harness);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(
        crate::kernel::contract::Invocation::new("run", json!({}), Duration::from_secs(5)),
        None,
        done,
    )
    .expect("queued");
    harness.tick();
    let child_id = harness
        .engine
        .list()
        .into_iter()
        .next()
        .expect("child record")
        .id;
    assert!(harness.engine.cancel(&child_id, &harness.clock));
    harness.tick();
    match harness.reply() {
        Err(failure) => {
            assert_eq!(failure.class, crate::kernel::failure::Class::Cancelled);
            assert!(
                failure.detail.contains(&child_id),
                "the parent step names the stopped child: {}",
                failure.detail
            );
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

fn child_wire(harness: &mut Harness) -> Box<dyn crate::kernel::contract::Wire> {
    child_wire_with(
        harness,
        json!({
            "steps": [step("run", "a.get")],
            "capability": {"name": "run", "desc": "d", "output": "run",
                           "effect": "read", "idempotent": true}
        }),
    )
}

fn child_wire_with(harness: &mut Harness, flow: Value) -> Box<dyn crate::kernel::contract::Wire> {
    use crate::kernel::contract::{Capability, CapabilityName, ImplRef};
    use crate::kernel::registry::Carrier;

    let contract = crate::kernel::registry::contract_for(
        "child",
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
    let wire = launcher
        .launch(
            &contract,
            &ImplRef {
                tag: crate::kernel::registry::COMPOSITE_TAG.into(),
                binding: flow.clone(),
            },
        )
        .expect("launch");
    harness.fake.binding = Some(flow);
    wire
}
