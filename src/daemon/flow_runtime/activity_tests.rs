#![cfg(test)]
//! durable activity 的运行时接线：Worker 完成恢复、parked 不占 run 线程、
//! needs_input 保持挂起与重启恢复过滤。

use serde_json::{json, Value};

use super::tests::{human_doc, provider, Harness};
use super::*;
use crate::daemon::permissions::Principal;
use crate::flow::event::EventKind;
use crate::flow::run::NodeState;
use crate::flow::runlog::{replay_work, RunLog};
use crate::flow::work::{AttemptOutcome, RequestGroupSpec, RequestKind, RequestSpec};
use crate::platform::settings::Settings;

fn bindings() -> Value {
    json!({
        "echo@1": {"provider": "worker-a"},
        "services@0": {"provider": "svcd"}
    })
}

fn activity_doc(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "first", "kind": "task", "uses": "services@0"},
                {"id": "act", "kind": "activity", "uses": "echo@1",
                 "in": {"seed": {"$from": "/nodes/first/out/ok"}},
                 "out": {"answer": {"$from": "/reply/answer"}}},
                {"id": "last", "kind": "task", "uses": "services@0",
                 "in": {"seen": {"$from": "/nodes/act/out/answer"}},
                 "out": {"done": {"$from": "/reply/ok"}}}
            ],
            "edges": [
                {"from": "first", "to": "act"},
                {"from": "act", "to": "last"}
            ]
        }
    })
}

fn activity_only_doc(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "act", "kind": "activity", "uses": "echo@1"}],
            "edges": []
        }
    })
}

fn two_activity_doc(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "a1", "kind": "activity", "uses": "echo@1"},
                {"id": "a2", "kind": "activity", "uses": "echo@1"}
            ],
            "edges": [{"from": "a1", "to": "a2"}]
        }
    })
}

fn value_doc(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "v", "kind": "value", "out": {"ok": true}}],
            "edges": []
        }
    })
}

fn harness() -> Harness {
    let mut harness = Harness::new();
    harness
        .host
        .registry
        .insert(provider("worker-a", "echo", "1.0.0"))
        .expect("insert worker provider");
    harness
}

fn plugin() -> Principal {
    Principal::Plugin("worker-a".into())
}

fn register(runtime: &mut FlowRuntime) -> String {
    let value = runtime
        .worker_command(
            &plugin(),
            "worker.register",
            &json!({"provider": "worker-a"}),
            1_000,
        )
        .expect("register");
    value["session_id"]
        .as_str()
        .expect("session_id")
        .to_string()
}

fn claim(runtime: &mut FlowRuntime, session: &str, request_id: &str) -> Value {
    let value = runtime
        .worker_command(
            &plugin(),
            "worker.claim",
            &json!({"session_id": session, "request_id": request_id}),
            1_001,
        )
        .expect("claim");
    let grants = value["grants"].as_array().expect("grants");
    assert_eq!(grants.len(), 1, "{value}");
    grants[0].clone()
}

fn finish(
    runtime: &mut FlowRuntime,
    session: &str,
    grant: &Value,
    status: &str,
    output: Option<Value>,
    error: Option<Value>,
    request_group: Option<RequestGroupSpec>,
) -> Value {
    let mut arguments = json!({
        "session_id": session,
        "attempt_id": grant["attempt_id"],
        "lease_id": grant["lease_id"],
        "fence": grant["fence"],
        "status": status,
    });
    if let Some(output) = output {
        arguments["output"] = output;
    }
    if let Some(error) = error {
        arguments["error"] = error;
    }
    if let Some(group) = request_group {
        arguments["request_group"] = serde_json::to_value(group).expect("group json");
    }
    runtime
        .worker_command(&plugin(), "worker.finish", &arguments, 1_002)
        .expect("finish")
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
fn a_worker_drives_task_activity_task_and_duplicate_finish_is_ignored() {
    let mut harness = harness();
    let run = harness.start(activity_doc("with-activity"), bindings());
    let parked = harness.serve(&run, |view| view.status == RunStatus::Parked);
    assert_eq!(parked.parked_node.as_deref(), Some("act"));
    let session = register(&mut harness.runtime);
    let grant = claim(&mut harness.runtime, &session, "claim-1");
    assert_eq!(grant["node"], "act");
    assert_eq!(grant["provider"], "worker-a");
    assert_eq!(grant["uses"], "echo@1");
    assert_eq!(grant["input"], json!({"seed": true}));

    let finished = finish(
        &mut harness.runtime,
        &session,
        &grant,
        "completed",
        Some(json!({"answer": 42})),
        None,
        None,
    );
    assert_eq!(finished["accepted"], true);
    assert_eq!(finished["run_id"], run);
    assert_eq!(finished["work_unit_id"], grant["work_unit_id"]);
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.nodes["act"].output, Some(json!({"answer": 42})));
    assert_eq!(done.nodes["last"].input, Some(json!({"seen": 42})));
    assert_eq!(done.output, Some(json!({"done": true})));

    let before = harness
        .runtime
        .journal
        .read(&run)
        .expect("journal")
        .events
        .len();
    let duplicate = finish(
        &mut harness.runtime,
        &session,
        &grant,
        "completed",
        Some(json!({"answer": 42})),
        None,
        None,
    );
    assert_eq!(duplicate, finished, "相同 finish 幂等返回");
    let after = harness.runtime.journal.read(&run).expect("journal");
    assert_eq!(after.events.len(), before, "重复 finish 不再写事件");
    assert_eq!(
        after
            .events
            .iter()
            .filter(|event| matches!(
                &event.kind,
                EventKind::NodeSucceeded(node) if node.node == "act"
            ))
            .count(),
        1
    );
}

#[test]
fn a_parked_run_does_not_consume_flow_max_runs() {
    let mut harness = Harness::with_settings(Settings {
        flow_max_runs: Some(1),
        ..Settings::default()
    });
    harness
        .host
        .registry
        .insert(provider("worker-a", "echo", "1.0.0"))
        .expect("insert worker provider");
    let run = harness.start(activity_only_doc("parked"), bindings());
    let parked = harness.serve(&run, |view| view.status == RunStatus::Parked);
    assert_eq!(parked.status, RunStatus::Parked);
    let second = harness.start(value_doc("second"), json!({}));
    let done = harness.terminal(&second);
    assert_eq!(done.status, RunStatus::Succeeded);
    harness.runtime.tick(&harness.host);
    assert_eq!(
        harness.runtime.raw_view(&run).expect("parked view").status,
        RunStatus::Parked
    );
}

#[test]
fn a_worker_drives_two_sequential_activities() {
    let mut harness = harness();
    let run = harness.start(two_activity_doc("two-activities"), bindings());
    harness.serve(&run, |view| {
        view.status == RunStatus::Parked && view.parked_node.as_deref() == Some("a1")
    });
    let session = register(&mut harness.runtime);
    let first = claim(&mut harness.runtime, &session, "claim-a1");
    assert_eq!(first["node"], "a1");
    finish(
        &mut harness.runtime,
        &session,
        &first,
        "completed",
        Some(json!({"x": 1})),
        None,
        None,
    );
    let second_parked = harness.serve(&run, |view| {
        view.status == RunStatus::Parked && view.parked_node.as_deref() == Some("a2")
    });
    assert_eq!(second_parked.nodes["a1"].output, Some(json!({"x": 1})));
    let second = claim(&mut harness.runtime, &session, "claim-a2");
    assert_eq!(second["node"], "a2");
    finish(
        &mut harness.runtime,
        &session,
        &second,
        "completed",
        Some(json!({"x": 2})),
        None,
        None,
    );
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.nodes["a2"].output, Some(json!({"x": 2})));
    assert_eq!(done.output, Some(json!({"x": 2})));
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.work_units.len(), 2);
}

#[test]
fn needs_input_keeps_the_run_parked_and_does_not_resume() {
    let mut harness = harness();
    let run = harness.start(activity_only_doc("waiting"), bindings());
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    let session = register(&mut harness.runtime);
    let grant = claim(&mut harness.runtime, &session, "claim-1");
    let finished = finish(
        &mut harness.runtime,
        &session,
        &grant,
        "needs_input",
        None,
        None,
        Some(question_group()),
    );
    assert_eq!(finished["accepted"], true);
    let still = harness.runtime.raw_view(&run).expect("view");
    assert_eq!(still.status, RunStatus::Parked);
    assert_eq!(still.parked_node.as_deref(), Some("act"));
    assert_eq!(still.nodes["act"].state, NodeState::Started);
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    let unit = &work.work_units[still.parked_work_unit_id.as_deref().unwrap()];
    assert_eq!(unit.state, crate::flow::work::WorkUnitState::Waiting);
    assert_eq!(
        work.request_groups["group-1"].state,
        crate::flow::work::RequestGroupState::Open
    );
    let events = harness.runtime.journal.read(&run).expect("journal").events;
    assert!(
        !events
            .iter()
            .any(|event| matches!(event.kind, EventKind::RunResumed)),
        "等待 Request 的 parked run 不应被 finish 自动恢复"
    );
    harness.runtime.tick(&harness.host);
    assert_eq!(
        harness.runtime.raw_view(&run).expect("view").status,
        RunStatus::Parked
    );
}

#[test]
fn a_failed_finish_resumes_to_a_failed_run_once() {
    let mut harness = harness();
    let run = harness.start(activity_only_doc("failing"), bindings());
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    let session = register(&mut harness.runtime);
    let grant = claim(&mut harness.runtime, &session, "claim-1");
    let finished = finish(
        &mut harness.runtime,
        &session,
        &grant,
        "failed",
        None,
        Some(json!({"class": "worker_failed", "detail": "worker said no"})),
        None,
    );
    assert_eq!(finished["accepted"], true);
    let failed = harness.terminal(&run);
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(failed.nodes["act"].state, NodeState::Failed);
    assert_eq!(
        failed.error.as_ref().map(|error| error.class.as_str()),
        Some("worker_failed")
    );
    let events = harness.runtime.journal.read(&run).expect("journal").events;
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
fn a_failed_finish_without_error_still_settles_the_activity() {
    let mut harness = harness();
    let run = harness.start(activity_only_doc("failing-without-error"), bindings());
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    let session = register(&mut harness.runtime);
    let grant = claim(&mut harness.runtime, &session, "claim-1");
    let finished = finish(
        &mut harness.runtime,
        &session,
        &grant,
        "failed",
        None,
        None,
        None,
    );
    assert_eq!(finished["accepted"], true);
    let failed = harness.terminal(&run);
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(failed.nodes["act"].state, NodeState::Failed);
    assert_eq!(
        failed.error.as_ref().map(|error| error.class.as_str()),
        Some("activity_failed")
    );
}

#[test]
fn a_resumed_parked_run_waits_for_flow_max_runs_capacity() {
    let mut harness = Harness::with_settings(Settings {
        flow_max_runs: Some(1),
        ..Settings::default()
    });
    harness
        .host
        .registry
        .insert(provider("worker-a", "echo", "1.0.0"))
        .expect("insert worker provider");
    let run = harness.start(activity_only_doc("resuming"), bindings());
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    let blocker = harness.start(human_doc("blocker"), json!({}));
    harness.paused(&blocker);
    let session = register(&mut harness.runtime);
    let grant = claim(&mut harness.runtime, &session, "claim-1");
    finish(
        &mut harness.runtime,
        &session,
        &grant,
        "completed",
        Some(json!({"answer": 42})),
        None,
        None,
    );
    harness.runtime.tick(&harness.host);
    let still = harness.runtime.raw_view(&run).expect("view");
    assert_eq!(still.status, RunStatus::Parked);
    assert_eq!(still.nodes["act"].state, NodeState::Started);
    harness
        .runtime
        .cancel(&blocker, Some("free the slot".into()))
        .expect("cancel blocker");
    let cancelled = harness.terminal(&blocker);
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"answer": 42})));
}

#[test]
fn recover_skips_parked_waiting_and_resumes_a_completed_work_unit() {
    let mut harness = harness();
    let run = harness.start(activity_only_doc("restart"), bindings());
    let parked = harness.serve(&run, |view| view.status == RunStatus::Parked);
    let work_unit_id = parked.parked_work_unit_id.clone().expect("work unit");
    let attempt_id = {
        let work = replay_work(&harness.runtime.journal, &run).expect("work");
        work.attempts
            .values()
            .find(|attempt| attempt.work_unit_id == work_unit_id)
            .expect("attempt")
            .id
            .clone()
    };
    // 模拟进程在 finish 已落盘、恢复线程尚未起时重启：直接写 work 事件，
    // 不走 worker_command 的即时恢复分支。
    {
        let mut log = RunLog::open(&harness.runtime.journal, &run).expect("open");
        log.append(
            EventKind::AttemptLeased(crate::flow::event::AttemptLeased {
                work_unit_id: work_unit_id.clone(),
                attempt_id: attempt_id.clone(),
                session_id: "ws-restart".into(),
                lease_id: "lease-restart".into(),
                fence: 1,
                lease_expires_at_ms: 1_000_000,
            }),
            1_000,
        )
        .expect("lease");
        log.append(
            EventKind::AttemptFinished(crate::flow::event::AttemptFinished {
                work_unit_id,
                attempt_id,
                fence: 1,
                status: AttemptOutcome::Completed,
                output: Some(json!({"answer": 7})),
                output_blob: None,
                output_preview: None,
                error: None,
                request_group: None,
                worker_context: None,
            }),
            1_001,
        )
        .expect("finish");
        log.commit().expect("commit");
    }
    harness.runtime.tick(&harness.host);
    harness.runtime.recover();
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"answer": 7})));
}

#[test]
fn recover_does_not_spawn_for_a_parked_waiting_request() {
    let mut harness = harness();
    let run = harness.start(activity_only_doc("waiting-restart"), bindings());
    let parked = harness.serve(&run, |view| view.status == RunStatus::Parked);
    let work_unit_id = parked.parked_work_unit_id.clone().expect("work unit");
    let attempt_id = {
        let work = replay_work(&harness.runtime.journal, &run).expect("work");
        work.attempts
            .values()
            .find(|attempt| attempt.work_unit_id == work_unit_id)
            .expect("attempt")
            .id
            .clone()
    };
    {
        let mut log = RunLog::open(&harness.runtime.journal, &run).expect("open");
        log.append(
            EventKind::AttemptLeased(crate::flow::event::AttemptLeased {
                work_unit_id: work_unit_id.clone(),
                attempt_id: attempt_id.clone(),
                session_id: "ws-restart".into(),
                lease_id: "lease-restart".into(),
                fence: 1,
                lease_expires_at_ms: 1_000_000,
            }),
            1_000,
        )
        .expect("lease");
        log.append(
            EventKind::AttemptFinished(crate::flow::event::AttemptFinished {
                work_unit_id,
                attempt_id,
                fence: 1,
                status: AttemptOutcome::NeedsInput,
                output: None,
                output_blob: None,
                output_preview: None,
                error: None,
                request_group: Some(question_group()),
                worker_context: None,
            }),
            1_001,
        )
        .expect("finish");
        log.commit().expect("commit");
    }
    harness.runtime.tick(&harness.host);
    harness.runtime.recover();
    assert!(
        !harness.runtime.runs.contains_key(&run),
        "needs_input 的 parked run 重启后不应起图线程"
    );
    assert_eq!(
        harness.runtime.raw_view(&run).expect("view").status,
        RunStatus::Parked
    );
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(
        work.request_groups["group-1"].state,
        crate::flow::work::RequestGroupState::Open
    );
}
