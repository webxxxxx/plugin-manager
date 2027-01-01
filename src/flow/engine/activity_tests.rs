#![cfg(test)]

use std::collections::BTreeMap;

use serde_json::json;

use super::tests::{bindings, config, doc, drive, echo, run_log, FakeClock, AT};
use crate::flow::compile;
use crate::flow::doc::Effect;
use crate::flow::engine::run_with_catalog;
use crate::flow::event::{AttemptFinished, AttemptLeased, EventKind};
use crate::flow::journal::JournalStore;
use crate::flow::policy::CallCache;
use crate::flow::provider::stub::{decl, ScriptedProvider};
use crate::flow::provider::ProviderSet;
use crate::flow::run::{NodeState, RunError, RunStatus, RunView};
use crate::flow::runlog::RunLog;
use crate::flow::validate;
use crate::flow::work::{
    activity_attempt_id, activity_work_unit_id, AttemptOutcome, AttemptState, RequestGroupSpec,
    RequestKind, RequestSpec, WorkUnitState,
};
use crate::platform::test_support::TempDir;

use super::scheduler_tests::Catalog;

fn activity_doc(
    nodes: serde_json::Value,
    edges: serde_json::Value,
) -> (crate::flow::doc::FlowDoc, crate::flow::compile::Plan) {
    doc(nodes, edges)
}

fn finish_activity(
    log: &mut RunLog,
    view: &RunView,
    status: AttemptOutcome,
    output: Option<serde_json::Value>,
    error: Option<RunError>,
    request_group: Option<RequestGroupSpec>,
) {
    let work_unit_id = view.parked_work_unit_id.clone().expect("parked work unit");
    let attempt_id = log
        .work()
        .attempts
        .values()
        .find(|attempt| {
            attempt.work_unit_id == work_unit_id && attempt.state == AttemptState::Queued
        })
        .expect("queued attempt")
        .id
        .clone();
    log.append(
        EventKind::AttemptLeased(AttemptLeased {
            work_unit_id: work_unit_id.clone(),
            attempt_id: attempt_id.clone(),
            session_id: "ws-test".into(),
            lease_id: "lease-test".into(),
            fence: 1,
            lease_expires_at_ms: AT + 60_000,
        }),
        AT + 10,
    )
    .expect("lease");
    log.append(
        EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: work_unit_id.clone(),
            attempt_id,
            fence: 1,
            status,
            output,
            output_blob: None,
            output_preview: None,
            error,
            request_group,
            worker_context: None,
        }),
        AT + 11,
    )
    .expect("finish");
    log.commit().expect("commit");
}

fn question_group() -> RequestGroupSpec {
    RequestGroupSpec {
        id: "group-1".into(),
        kind: RequestKind::Question,
        requests: vec![RequestSpec {
            id: "q1".into(),
            kind: RequestKind::Question,
            title: "Need input".into(),
            description: None,
            schema: json!({"type": "string"}),
            owner: None,
            role: None,
        }],
        deadline_ms: None,
    }
}

#[test]
fn task_activity_task_parks_runs_and_exposes_activity_output() {
    let (document, plan) = activity_doc(
        json!([
            {"id": "first", "kind": "task", "uses": "echo@1",
             "out": {"v": {"$from": "/reply/v"}}},
            {"id": "act", "kind": "activity", "uses": "echo@1",
             "in": {"seed": {"$from": "/nodes/first/out/v"}},
             "out": {"answer": {"$from": "/reply/answer"}}},
            {"id": "last", "kind": "task", "uses": "echo@1",
             "in": {"seen": {"$from": "/nodes/act/out/answer"}},
             "out": {"done": {"$from": "/reply/done"}}}
        ]),
        json!([
            {"from": "first", "to": "act"},
            {"from": "act", "to": "last"}
        ]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider =
        ScriptedProvider::new(echo(), vec![Ok(json!({"v": 7})), Ok(json!({"done": true}))]);
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);

    let parked = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("parked");
    assert_eq!(parked.status, RunStatus::Parked);
    assert_eq!(parked.parked_node.as_deref(), Some("act"));
    let expected_unit = activity_work_unit_id("r-1", "act", 1);
    assert_eq!(
        parked.parked_work_unit_id.as_deref(),
        Some(expected_unit.as_str())
    );
    assert_eq!(parked.nodes["act"].state, NodeState::Started);
    assert_eq!(parked.nodes["act"].attempts, 1);
    assert_eq!(calls.borrow().len(), 1, "activity 不直接调用 provider");
    assert_eq!(calls.borrow()[0], json!({}));

    let events = store.read("r-1").expect("read").events;
    let started = events
        .iter()
        .position(|event| {
            matches!(
                &event.kind,
                EventKind::NodeStarted(node) if node.node == "act"
            )
        })
        .expect("node.started");
    let opened = events
        .iter()
        .position(|event| matches!(&event.kind, EventKind::WorkUnitOpened(_)))
        .expect("workunit.opened");
    let parked_event = events
        .iter()
        .position(|event| matches!(&event.kind, EventKind::RunParked(_)))
        .expect("run.parked");
    assert!(started < opened && opened < parked_event);
    let work_unit = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::WorkUnitOpened(opened) => Some(opened),
            _ => None,
        })
        .expect("opened");
    assert_eq!(work_unit.revision, plan.hash);
    assert_eq!(work_unit.binding.provider, "test:echo");
    assert_eq!(work_unit.input, Some(json!({"seed": 7})));
    assert_eq!(
        work_unit.attempt_id,
        activity_attempt_id(&work_unit.work_unit_id, 1)
    );

    finish_activity(
        &mut log,
        &parked,
        AttemptOutcome::Completed,
        Some(json!({"answer": 42, "extra": 9})),
        None,
        None,
    );
    let done = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("done");
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.nodes["act"].state, NodeState::Succeeded);
    assert_eq!(done.nodes["act"].output, Some(json!({"answer": 42})));
    assert_eq!(done.nodes["last"].input, Some(json!({"seen": 42})));
    assert_eq!(done.output, Some(json!({"done": true})));
    assert_eq!(calls.borrow().len(), 2);
    assert_eq!(calls.borrow()[1], json!({"seen": 42}));

    let events = store.read("r-1").expect("read").events;
    let settled = events
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                EventKind::NodeSucceeded(node) if node.node == "act"
            )
        })
        .count();
    assert_eq!(settled, 1, "活动节点只结算一次");
    let before = events.len();
    let again = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("again");
    assert_eq!(again.status, RunStatus::Succeeded);
    assert_eq!(store.read("r-1").expect("read").events.len(), before);
}

#[test]
fn needs_input_keeps_the_run_parked_without_resuming() {
    let (document, plan) = activity_doc(
        json!([{"id": "act", "kind": "activity", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let parked = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("parked");
    finish_activity(
        &mut log,
        &parked,
        AttemptOutcome::NeedsInput,
        None,
        None,
        Some(question_group()),
    );
    let seq = log.view().last_seq;
    let still = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("still parked");
    assert_eq!(still.status, RunStatus::Parked);
    assert_eq!(still.last_seq, seq, "needs_input 不应补写 run.resumed");
    assert_eq!(still.parked_node.as_deref(), Some("act"));
    assert_eq!(still.nodes["act"].state, NodeState::Started);
    let unit = &log.work().work_units[still.parked_work_unit_id.as_deref().unwrap()];
    assert_eq!(unit.state, WorkUnitState::Waiting);
    assert!(!log
        .work()
        .work_unit_ready(still.parked_work_unit_id.as_deref().unwrap()));
}

#[test]
fn failed_activity_uses_the_work_error_and_on_error_continue_tolerates_it() {
    let (document, plan) = activity_doc(
        json!([{"id": "act", "kind": "activity", "uses": "echo@1",
                "on_error": "continue"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let parked = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("parked");
    let failure = RunError {
        class: "worker_failed".into(),
        detail: "worker said no".into(),
    };
    finish_activity(
        &mut log,
        &parked,
        AttemptOutcome::Failed,
        None,
        Some(failure.clone()),
        None,
    );
    let view = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.partial, "on_error: continue 的失败是可容忍的 partial");
    assert_eq!(view.nodes["act"].state, NodeState::Failed);
    assert_eq!(view.nodes["act"].error, Some(failure));
}

#[test]
fn a_failed_activity_without_on_error_continue_fails_the_run_once() {
    let (document, plan) = activity_doc(
        json!([{"id": "act", "kind": "activity", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let parked = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("parked");
    let failure = RunError {
        class: "worker_failed".into(),
        detail: "worker said no".into(),
    };
    finish_activity(
        &mut log,
        &parked,
        AttemptOutcome::Failed,
        None,
        Some(failure.clone()),
        None,
    );
    let view = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error, Some(failure));
    assert_eq!(view.nodes["act"].state, NodeState::Failed);
    let events = store.read("r-1").expect("read").events;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                &event.kind,
                EventKind::NodeFailed(node) if node.node == "act"
            ))
            .count(),
        1
    );
}

#[test]
fn multiple_activities_run_in_sequence_and_downstream_reads_both_outputs() {
    let (document, plan) = activity_doc(
        json!([
            {"id": "a1", "kind": "activity", "uses": "echo@1"},
            {"id": "a2", "kind": "activity", "uses": "echo@1"},
            {"id": "total", "kind": "value", "out": {
                "sum": {"$add": [
                    {"$from": "/nodes/a1/out/x"},
                    {"$from": "/nodes/a2/out/x"}
                ]}
            }}
        ]),
        json!([
            {"from": "a1", "to": "a2"},
            {"from": "a2", "to": "total"}
        ]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let first = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("parked a1");
    assert_eq!(first.parked_node.as_deref(), Some("a1"));
    finish_activity(
        &mut log,
        &first,
        AttemptOutcome::Completed,
        Some(json!({"x": 1})),
        None,
        None,
    );
    let second = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("parked a2");
    assert_eq!(second.status, RunStatus::Parked);
    assert_eq!(second.parked_node.as_deref(), Some("a2"));
    assert_eq!(second.nodes["a1"].state, NodeState::Succeeded);
    assert_eq!(log.work().work_units.len(), 2);
    finish_activity(
        &mut log,
        &second,
        AttemptOutcome::Completed,
        Some(json!({"x": 2})),
        None,
        None,
    );
    let done = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("done");
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.nodes["total"].output, Some(json!({"sum": 3})));
    assert_eq!(done.output, Some(json!({"sum": 3})));
}

#[test]
fn a_stream_provider_is_rejected_for_activity_before_work_is_created() {
    let (document, plan) = activity_doc(
        json!([{"id": "act", "kind": "activity", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:stream")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(
        decl("test:stream", "echo@1", Effect::Read, true, true),
        json!({}),
    ));
    let mut clock = FakeClock::new(AT);
    let error = drive(&mut log, &document, &plan, &mut set, &mut clock).expect_err("stream");
    match error {
        crate::flow::engine::EngineError::Rejected(error) => {
            assert_eq!(error.class, "activity_stream_unsupported")
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(log.view().status, RunStatus::Queued);
    assert!(log.work().is_empty());
}

#[test]
fn a_non_idempotent_write_activity_cannot_declare_retry() {
    let (document, plan) = activity_doc(
        json!([{
            "id": "act",
            "kind": "activity",
            "uses": "echo@1",
            "policy": {"retry": {"attempts": 2}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:write")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(
        decl("test:write", "echo@1", Effect::Write, false, false),
        json!({}),
    ));
    let mut clock = FakeClock::new(AT);
    let error = drive(&mut log, &document, &plan, &mut set, &mut clock).expect_err("unsafe retry");
    match error {
        crate::flow::engine::EngineError::Rejected(error) => {
            assert_eq!(error.class, crate::flow::policy::CLASS_RETRY_UNSAFE)
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert!(log.work().is_empty());
}

#[test]
fn an_activity_inside_region_body_is_rejected_at_load() {
    let value = json!({
        "ir": "flow/2.0",
        "id": "demo",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{
                "id": "region",
                "kind": "region",
                "mode": "sequence",
                "body": {"nodes": [{"id": "act", "kind": "activity", "uses": "echo@1"}], "edges": []}
            }],
            "edges": []
        }
    });
    let error = validate::parse(value).expect_err("region activity");
    assert!(error
        .iter()
        .any(|issue| issue.code == "flow.activity.region"));
}

#[test]
fn activity_policy_rejects_cache_gate_and_stream_at_load() {
    for (field, policy) in [
        ("cache", json!({"cache": {}})),
        ("gate", json!({"gate": true})),
        ("stream", json!({"stream": {"mode": "collect"}})),
    ] {
        let value = json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{
                    "id": "act",
                    "kind": "activity",
                    "uses": "echo@1",
                    "policy": policy
                }],
                "edges": []
            }
        });
        let issues = validate::parse(value).expect_err("activity policy");
        assert!(
            issues
                .iter()
                .any(|issue| issue.code == "flow.activity.policy"),
            "{field}: {issues:?}"
        );
    }
}

#[test]
fn activity_in_a_subflow_child_run_fails_with_activity_nested_unsupported() {
    let child = validate::parse(json!({
        "ir": "flow/2.0",
        "id": "child",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "act", "kind": "activity", "uses": "echo@1"}],
            "edges": []
        }
    }))
    .expect("child");
    compile::compile(&child).expect("child is a valid standalone flow");
    let (parent, parent_plan) = activity_doc(
        json!([
            {"id": "pre", "kind": "task", "uses": "echo@1"},
            {"id": "sub", "kind": "subflow", "flow": "child"}
        ]),
        json!([{"from": "pre", "to": "sub"}]),
    );
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child);
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({"ok": true})));
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let view = run_with_catalog(
        &mut log,
        &parent,
        &parent_plan,
        &mut set,
        &mut clock,
        &mut cache,
        Some(&catalog),
    )
    .expect("child failure is a normal run failure");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.error.as_ref().map(|error| error.class.as_str()),
        Some("activity_nested_unsupported")
    );
    let runs: BTreeMap<String, usize> = store
        .list_runs()
        .into_iter()
        .map(|run| {
            let work = crate::flow::runlog::replay_work(&store, &run).expect("work view");
            (run, work.work_units.len())
        })
        .collect();
    assert_eq!(runs.len(), 2, "{runs:?}");
    assert!(runs.values().all(|count| *count == 0), "{runs:?}");
}

#[test]
fn activity_in_a_root_recursion_body_fails_as_nested_unsupported() {
    let (document, plan) = activity_doc(
        json!([{
            "id": "loop",
            "kind": "recursion",
            "mode": "iterate",
            "max": 1,
            "until": true,
            "body": {
                "nodes": [{"id": "act", "kind": "activity", "uses": "echo@1"}],
                "edges": []
            }
        }]),
        json!([{"from": "loop", "to": "loop"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        serde_json::Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &document, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.error.as_ref().map(|error| error.class.as_str()),
        Some("activity_nested_unsupported")
    );
    assert!(log.work().is_empty());
}
