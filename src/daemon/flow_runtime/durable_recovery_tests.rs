//! durable activity 的重试、recovery、取消、租约丢失与重启恢复端到端测试。

#![cfg(test)]

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::tests::{provider, Harness};
use super::*;
use crate::daemon::permissions::Principal;
use crate::flow::event::{AttemptFinished, AttemptLeased, EventKind};
use crate::flow::feed::Hub;
use crate::flow::run::RunStatus;
use crate::flow::runlog::{replay_work, RunLog};
use crate::flow::work::{
    AttemptCause, AttemptOutcome, AttemptState, RequestGroup, RequestGroupSpec, RequestGroupState,
    RequestKind, RequestSpec, WorkUnitState,
};
use crate::flow::worker::{release, wake, Standalone};
use crate::kernel::contract::{Capability, CapabilityName, Effect};
use crate::kernel::failure::ProblemError;
use crate::kernel::registry::{contract_for, Carrier, Service};
use crate::platform::host::wake::Wake;
use crate::platform::settings::Settings;

fn write_provider(id: &str, capability: &str, version: &str) -> Service {
    let limits = crate::platform::limits::test_default();
    let contract = contract_for(
        id,
        version,
        vec![Capability {
            name: CapabilityName::new(capability),
            desc: "write test".to_string(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Write,
            idempotent: false,
            stream: false,
        }],
        Carrier::Slot,
        &limits,
    );
    let mut service = Service::builtin_svc(&limits);
    service.id = id.to_string();
    service.version = version.to_string();
    service.contract = contract;
    service.impl_ref = None;
    service
}

pub(super) fn harness() -> Harness {
    let mut harness = Harness::with_settings(Settings::default());
    harness
        .host
        .registry
        .insert(provider("worker-a", "echo", "1.0.0"))
        .expect("read provider");
    harness
        .host
        .registry
        .insert(write_provider("worker-w", "echo", "1.0.0"))
        .expect("write provider");
    harness
}

fn bindings(provider: &str) -> Value {
    json!({"echo@1": {"provider": provider}})
}

fn activity_doc(id: &str, policy: Option<Value>) -> Value {
    let mut node = json!({"id": "act", "kind": "activity", "uses": "echo@1"});
    if let Some(policy) = policy {
        node["policy"] = policy;
    }
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": [node], "edges": []}
    })
}

pub(super) fn plugin(provider: &str) -> Principal {
    Principal::Plugin(provider.into())
}

pub(super) fn register(runtime: &mut FlowRuntime, provider: &str) -> String {
    runtime
        .worker_command(
            &plugin(provider),
            "worker.register",
            &json!({"provider": provider, "capacity": 4}),
            1_000,
        )
        .expect("register")["session_id"]
        .as_str()
        .expect("session")
        .to_string()
}

pub(super) fn claim_at(
    runtime: &mut FlowRuntime,
    provider: &str,
    session: &str,
    request_id: &str,
    now_ms: u64,
) -> Value {
    runtime
        .worker_command(
            &plugin(provider),
            "worker.claim",
            &json!({"session_id": session, "request_id": request_id, "max": 16}),
            now_ms,
        )
        .expect("claim")
}

pub(super) fn claim_one(
    runtime: &mut FlowRuntime,
    provider: &str,
    session: &str,
    request_id: &str,
    now_ms: u64,
) -> Value {
    let response = claim_at(runtime, provider, session, request_id, now_ms);
    let grants = response["grants"].as_array().expect("grants");
    assert_eq!(grants.len(), 1, "{response}");
    grants[0].clone()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn finish_try(
    runtime: &mut FlowRuntime,
    provider: &str,
    session: &str,
    grant: &Value,
    status: &str,
    output: Option<Value>,
    error: Option<Value>,
    group: Option<RequestGroupSpec>,
    now_ms: u64,
) -> Result<Value, ProblemError> {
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
    if let Some(group) = group {
        arguments["request_group"] = serde_json::to_value(group).expect("group");
    }
    runtime.worker_command(&plugin(provider), "worker.finish", &arguments, now_ms)
}

pub(super) fn finish_ok(
    runtime: &mut FlowRuntime,
    provider: &str,
    session: &str,
    grant: &Value,
    status: &str,
    output: Option<Value>,
    error: Option<Value>,
    group: Option<RequestGroupSpec>,
    now_ms: u64,
) -> Value {
    finish_try(
        runtime, provider, session, grant, status, output, error, group, now_ms,
    )
    .expect("finish")
}

pub(super) fn question_group(deadline_ms: Option<u64>) -> RequestGroupSpec {
    RequestGroupSpec {
        id: "g-1".into(),
        kind: RequestKind::Question,
        requests: vec![RequestSpec {
            id: "q-1".into(),
            kind: RequestKind::Question,
            title: "Need input".into(),
            description: None,
            schema: json!({"type": "string"}),
            owner: None,
            role: None,
        }],
        deadline_ms,
    }
}

pub(super) fn gate_group(deadline_ms: Option<u64>) -> RequestGroupSpec {
    RequestGroupSpec {
        id: "g-1".into(),
        kind: RequestKind::Gate,
        requests: vec![RequestSpec {
            id: "gate-1".into(),
            kind: RequestKind::Gate,
            title: "人工确认".into(),
            description: None,
            schema: json!({"type": "string"}),
            owner: None,
            role: None,
        }],
        deadline_ms,
    }
}

fn answer_value(
    runtime: &mut FlowRuntime,
    run: &str,
    group_id: &str,
    request_id: &str,
    submission_id: &str,
    value: Value,
) -> Result<Value, ProblemError> {
    let mut answers = Map::new();
    answers.insert(request_id.to_string(), value);
    runtime.request_command(
        &Principal::Operator,
        "requests.answer",
        &json!({
            "run": run,
            "group_id": group_id,
            "submission_id": submission_id,
            "answers": Value::Object(answers),
        }),
        1_200,
    )
}

fn open_recovery(harness: &Harness, run: &str) -> (RequestGroup, String) {
    let work = replay_work(&harness.runtime.journal, run).expect("work");
    let group = work
        .request_groups
        .values()
        .find(|group| group.kind == RequestKind::Recovery && group.state == RequestGroupState::Open)
        .expect("open recovery group")
        .clone();
    let request_id = group.requests[0].clone();
    (group, request_id)
}

pub(super) fn unit_id(harness: &Harness, run: &str) -> String {
    replay_work(&harness.runtime.journal, run)
        .expect("work")
        .work_units
        .keys()
        .next()
        .cloned()
        .expect("work unit")
}

pub(super) fn start_parked(
    harness: &mut Harness,
    id: &str,
    provider: &str,
    policy: Option<Value>,
) -> String {
    let run = harness.start(activity_doc(id, policy), bindings(provider));
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    run
}

fn failed_attempt(
    harness: &mut Harness,
    run: &str,
    provider: &str,
    session: &str,
    request_id: &str,
) -> Value {
    let grant = claim_one(&mut harness.runtime, provider, session, request_id, 1_001);
    let response = finish_ok(
        &mut harness.runtime,
        provider,
        session,
        &grant,
        "failed",
        None,
        Some(json!({"class": "worker_failed", "detail": "result unknown"})),
        None,
        1_002,
    );
    assert_eq!(response["accepted"], true);
    let work = replay_work(&harness.runtime.journal, run).expect("work");
    assert_eq!(work.attempts.len(), 1);
    grant
}

fn restart(harness: &mut Harness) {
    let config = harness.config.clone();
    harness.runtime = FlowRuntime::new(&config, Arc::new(Wake::new()), Arc::new(Hub::new()));
    harness.runtime.recover();
}

#[test]
fn a_read_failure_auto_retries_with_a_new_fence_and_succeeds() {
    let mut harness = harness();
    let run = start_parked(
        &mut harness,
        "retry-read",
        "worker-a",
        Some(json!({"retry": {"attempts": 2}})),
    );
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    let first = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &first,
        "failed",
        None,
        Some(json!({"class": "transient", "detail": "again"})),
        None,
        1_002,
    );
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 2);
    let retry = work.latest_attempt(&unit).expect("retry");
    assert_eq!(retry.cause, AttemptCause::Retry);
    assert_eq!(retry.state, AttemptState::Queued);
    assert_eq!(
        harness.runtime.raw_view(&run).expect("view").status,
        RunStatus::Parked
    );
    let second = claim_one(&mut harness.runtime, "worker-a", &session, "claim-2", 1_003);
    assert_eq!(second["attempt_id"], work.latest_attempt(&unit).unwrap().id);
    assert!(second["fence"].as_u64().unwrap() > first["fence"].as_u64().unwrap());
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &second,
        "completed",
        Some(json!({"answer": 5})),
        None,
        None,
        1_004,
    );
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"answer": 5})));
}

#[test]
fn needs_input_and_answering_do_not_consume_the_budget_but_a_failed_answer_attempt_does() {
    let mut harness = harness();
    let run = start_parked(
        &mut harness,
        "retry-budget",
        "worker-a",
        Some(json!({"retry": {"attempts": 2}})),
    );
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    let first = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &first,
        "needs_input",
        None,
        None,
        Some(question_group(None)),
        1_002,
    );
    let answered = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "g-1",
                "submission_id": "sub-1",
                "answers": {"q-1": "yes"},
            }),
            1_010,
        )
        .expect("answer");
    assert_eq!(answered["accepted"], true);
    let second = claim_one(&mut harness.runtime, "worker-a", &session, "claim-2", 1_011);
    assert_eq!(second["attempt_id"], answered["attempt_id"]);
    assert_eq!(second["input"], json!({"answers": {"q-1": "yes"}}));
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    let answer_attempt = work.latest_attempt(&unit).expect("answer attempt");
    assert_eq!(answer_attempt.cause, AttemptCause::Answer);
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &second,
        "failed",
        None,
        Some(json!({"class": "transient", "detail": "second"})),
        None,
        1_012,
    );
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 3);
    assert_eq!(
        work.latest_attempt(&unit).unwrap().cause,
        AttemptCause::Retry
    );
    let third = claim_one(&mut harness.runtime, "worker-a", &session, "claim-3", 1_013);
    assert_eq!(
        third["input"],
        json!({"answers": {"q-1": "yes"}}),
        "自动重试继承失败 Attempt 的输入快照"
    );
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &third,
        "failed",
        None,
        Some(json!({"class": "transient", "detail": "third"})),
        None,
        1_014,
    );
    let failed = harness.terminal(&run);
    assert_eq!(failed.status, RunStatus::Failed);
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(
        work.attempts.len(),
        3,
        "needs_input/回答动作本身不占预算；回答后失败的 Attempt 占一次"
    );
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Failed);
}

#[test]
fn gate_needs_input_and_answer_do_not_consume_the_retry_budget() {
    let mut harness = harness();
    let run = start_parked(
        &mut harness,
        "gate-budget",
        "worker-a",
        Some(json!({"retry": {"attempts": 2}})),
    );
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    let first = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &first,
        "needs_input",
        None,
        None,
        Some(gate_group(None)),
        1_002,
    );
    let answered = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "g-1",
                "submission_id": "sub-gate",
                "answers": {"gate-1": "approve"}
            }),
            1_010,
        )
        .expect("gate answer");
    assert_eq!(answered["accepted"], true);
    let second = claim_one(&mut harness.runtime, "worker-a", &session, "claim-2", 1_011);
    assert_eq!(second["input"], json!({"answers": {"gate-1": "approve"}}));
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 2, "gate 等待/回答不创建重试 Attempt");
    assert_eq!(
        work.latest_attempt(&unit).expect("answer attempt").cause,
        AttemptCause::Answer
    );
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &second,
        "failed",
        None,
        Some(json!({"class": "transient", "detail": "after gate"})),
        None,
        1_012,
    );
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 3);
    assert_eq!(
        work.latest_attempt(&unit).expect("retry attempt").cause,
        AttemptCause::Retry
    );
    let third = claim_one(&mut harness.runtime, "worker-a", &session, "claim-3", 1_013);
    assert_eq!(
        third["input"],
        json!({"answers": {"gate-1": "approve"}}),
        "失败重试继承 gate 回答 Attempt 的输入"
    );
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &third,
        "completed",
        Some(json!({"done": true})),
        None,
        None,
        1_014,
    );
    assert_eq!(harness.terminal(&run).status, RunStatus::Succeeded);
}

#[test]
fn a_write_failure_creates_recovery_and_mark_success_requires_output() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "write-recovery", "worker-w", None);
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-w");
    let _ = failed_attempt(&mut harness, &run, "worker-w", &session, "claim-1");
    assert_eq!(
        harness.runtime.raw_view(&run).expect("view").status,
        RunStatus::Parked
    );
    let (group, request_id) = open_recovery(&harness, &run);
    let listed = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.list",
            &json!({"run": run, "kind": "recovery"}),
            1_100,
        )
        .expect("list");
    assert_eq!(listed["requests"].as_array().expect("requests").len(), 1);
    assert_eq!(listed["requests"][0]["kind"], "recovery");
    assert_eq!(listed["requests"][0]["status"], "pending");
    assert_eq!(
        listed["requests"][0]["schema"]["properties"]["command"]["enum"],
        json!(["retry", "fail", "mark_success", "cancel"])
    );
    let before = harness
        .runtime
        .journal
        .read(&run)
        .expect("journal")
        .events
        .len();
    let mut plugin_answers = Map::new();
    plugin_answers.insert(
        request_id.clone(),
        json!({"command": "mark_success", "output": {"answer": 7}}),
    );
    let forbidden = harness
        .runtime
        .flow_service_command(
            &plugin("worker-w"),
            "requests.answer",
            &json!({
                "run": run,
                "group_id": group.id,
                "submission_id": "plugin",
                "answers": Value::Object(plugin_answers),
            }),
            1_150,
        )
        .expect_err("worker cannot decide recovery");
    assert_eq!(forbidden.code.as_deref(), Some("request_forbidden"));
    assert_eq!(
        harness
            .runtime
            .journal
            .read(&run)
            .expect("journal")
            .events
            .len(),
        before,
        "worker 不能自答 recovery"
    );
    let missing = answer_value(
        &mut harness.runtime,
        &run,
        &group.id,
        &request_id,
        "bad",
        json!({"command": "mark_success"}),
    )
    .expect_err("missing output");
    assert_eq!(missing.code.as_deref(), Some("invalid_input"));
    assert_eq!(
        missing.path.as_deref(),
        Some(format!("/{request_id}/output").as_str())
    );
    let events = harness.runtime.journal.read(&run).expect("journal").events;
    assert_eq!(events.len(), before, "非法 recovery 答案不写事件");
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(
        work.request_groups[&group.id].state,
        RequestGroupState::Open
    );
    assert_eq!(work.attempts.len(), 1);

    let answered = answer_value(
        &mut harness.runtime,
        &run,
        &group.id,
        &request_id,
        "ok",
        json!({"command": "mark_success", "output": {"answer": 7}}),
    )
    .expect("mark_success");
    assert_eq!(answered["accepted"], true);
    assert!(answered["attempt_id"].is_null());
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"answer": 7})));
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Completed);
    assert_eq!(
        work.work_units[&unit].output.as_ref().unwrap().value,
        json!({"answer": 7})
    );
    assert_eq!(
        work.request_groups[&group.id].state,
        RequestGroupState::Resolved
    );
    let repeat = answer_value(
        &mut harness.runtime,
        &run,
        &group.id,
        &request_id,
        "ok",
        json!({"command": "mark_success", "output": {"answer": 7}}),
    )
    .expect("idempotent");
    assert_eq!(repeat["accepted"], true);
    let conflict = answer_value(
        &mut harness.runtime,
        &run,
        &group.id,
        &request_id,
        "ok",
        json!({"command": "mark_success", "output": {"answer": 8}}),
    )
    .expect_err("conflict");
    assert_eq!(conflict.code.as_deref(), Some("submission_conflict"));
    let stale = answer_value(
        &mut harness.runtime,
        &run,
        &group.id,
        &request_id,
        "other",
        json!({"command": "mark_success", "output": {"answer": 7}}),
    )
    .expect_err("stale");
    assert_eq!(stale.code.as_deref(), Some("stale_request"));
}

#[test]
fn recovery_retry_creates_a_new_attempt_and_higher_fence() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "recovery-retry", "worker-w", None);
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-w");
    let first = failed_attempt(&mut harness, &run, "worker-w", &session, "claim-1");
    let (group, request_id) = open_recovery(&harness, &run);
    let answered = answer_value(
        &mut harness.runtime,
        &run,
        &group.id,
        &request_id,
        "retry-1",
        json!({"command": "retry"}),
    )
    .expect("retry");
    assert_eq!(answered["accepted"], true);
    let attempt_id = answered["attempt_id"].as_str().expect("attempt id");
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 2);
    let recovery = work.latest_attempt(&unit).expect("recovery attempt");
    assert_eq!(recovery.id, attempt_id);
    assert_eq!(recovery.cause, AttemptCause::Recovery);
    assert_eq!(recovery.state, AttemptState::Queued);
    assert_eq!(
        work.request_groups[&group.id].state,
        RequestGroupState::Resolved
    );
    let second = claim_one(&mut harness.runtime, "worker-w", &session, "claim-2", 1_011);
    assert_eq!(second["attempt_id"], attempt_id);
    assert!(second["fence"].as_u64().unwrap() > first["fence"].as_u64().unwrap());
    finish_ok(
        &mut harness.runtime,
        "worker-w",
        &session,
        &second,
        "completed",
        Some(json!({"ok": true})),
        None,
        None,
        1_012,
    );
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"ok": true})));
}

#[test]
fn recovery_fail_and_cancel_terminalize_the_work_unit() {
    let mut harness = harness();
    for (id, command, expected_class, expected_state) in [
        (
            "recovery-fail",
            "fail",
            "recovery_failed",
            WorkUnitState::Failed,
        ),
        (
            "recovery-cancel",
            "cancel",
            "activity_cancelled",
            WorkUnitState::Cancelled,
        ),
    ] {
        let run = start_parked(&mut harness, id, "worker-w", None);
        let unit = unit_id(&harness, &run);
        let session = register(&mut harness.runtime, "worker-w");
        let _ = failed_attempt(
            &mut harness,
            &run,
            "worker-w",
            &session,
            &format!("claim-{id}"),
        );
        let (group, request_id) = open_recovery(&harness, &run);
        answer_value(
            &mut harness.runtime,
            &run,
            &group.id,
            &request_id,
            &format!("sub-{id}"),
            json!({"command": command}),
        )
        .expect("recovery command");
        let failed = harness.terminal(&run);
        assert_eq!(failed.status, RunStatus::Failed);
        assert_eq!(
            failed.error.as_ref().map(|error| error.class.as_str()),
            Some(expected_class)
        );
        let work = replay_work(&harness.runtime.journal, &run).expect("work");
        assert_eq!(work.work_units[&unit].state, expected_state);
        assert_eq!(work.attempts.len(), 1, "fail/cancel 不创建新 Attempt");
        assert_eq!(
            work.request_groups[&group.id].state,
            RequestGroupState::Resolved
        );
    }
}

#[test]
fn recovery_mark_success_accepts_an_explicit_null_output() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "recovery-null", "worker-w", None);
    let session = register(&mut harness.runtime, "worker-w");
    let _ = failed_attempt(&mut harness, &run, "worker-w", &session, "claim-1");
    let (group, request_id) = open_recovery(&harness, &run);
    answer_value(
        &mut harness.runtime,
        &run,
        &group.id,
        &request_id,
        "null-success",
        json!({"command": "mark_success", "output": null}),
    )
    .expect("mark_success null");
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.nodes["act"].output, Some(Value::Null));
}

#[test]
fn request_deadline_retries_read_and_opens_recovery_for_write() {
    let mut harness = harness();
    let read_run = start_parked(
        &mut harness,
        "deadline-read",
        "worker-a",
        Some(json!({"retry": {"attempts": 2}})),
    );
    let read_unit = unit_id(&harness, &read_run);
    let read_session = register(&mut harness.runtime, "worker-a");
    let read_grant = claim_one(
        &mut harness.runtime,
        "worker-a",
        &read_session,
        "claim-r",
        1_001,
    );
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &read_session,
        &read_grant,
        "needs_input",
        None,
        None,
        Some(question_group(Some(1_500))),
        1_002,
    );
    let write_run = start_parked(&mut harness, "deadline-write", "worker-w", None);
    let write_unit = unit_id(&harness, &write_run);
    let write_session = register(&mut harness.runtime, "worker-w");
    let write_grant = claim_one(
        &mut harness.runtime,
        "worker-w",
        &write_session,
        "claim-w",
        1_001,
    );
    finish_ok(
        &mut harness.runtime,
        "worker-w",
        &write_session,
        &write_grant,
        "needs_input",
        None,
        None,
        Some(question_group(Some(1_500))),
        1_002,
    );
    harness.runtime.tick_at(&harness.host, 2_000);
    let read_work = replay_work(&harness.runtime.journal, &read_run).expect("read work");
    assert_eq!(
        read_work.request_groups["g-1"].state,
        RequestGroupState::Closed
    );
    assert_eq!(read_work.attempts.len(), 2);
    assert_eq!(
        read_work.latest_attempt(&read_unit).unwrap().cause,
        AttemptCause::Retry
    );
    assert!(read_work
        .request_groups
        .values()
        .all(|group| group.kind != RequestKind::Recovery));
    let write_work = replay_work(&harness.runtime.journal, &write_run).expect("write work");
    assert_eq!(
        write_work.request_groups["g-1"].state,
        RequestGroupState::Closed
    );
    assert_eq!(write_work.attempts.len(), 1);
    let recovery = write_work
        .request_groups
        .values()
        .find(|group| group.kind == RequestKind::Recovery)
        .expect("recovery after deadline");
    assert_eq!(recovery.state, RequestGroupState::Open);
    assert!(write_work.work_units.contains_key(&write_unit));
    assert_eq!(
        harness.runtime.raw_view(&read_run).expect("view").status,
        RunStatus::Parked
    );
    assert_eq!(
        harness.runtime.raw_view(&write_run).expect("view").status,
        RunStatus::Parked
    );
    let read_retry = claim_one(
        &mut harness.runtime,
        "worker-a",
        &read_session,
        "claim-r2",
        2_001,
    );
    assert_eq!(
        read_retry["attempt_id"],
        read_work.latest_attempt(&read_unit).unwrap().id
    );
    assert!(claim_at(
        &mut harness.runtime,
        "worker-w",
        &write_session,
        "claim-w2",
        2_001
    )["grants"]
        .as_array()
        .expect("grants")
        .is_empty());
}

#[test]
fn activity_timeout_on_tick_fails_the_attempt_and_opens_recovery() {
    let mut harness = harness();
    let run = start_parked(
        &mut harness,
        "timeout-tick",
        "worker-w",
        Some(json!({"timeout_secs": 1})),
    );
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-w");
    let _ = claim_one(&mut harness.runtime, "worker-w", &session, "claim-1", 1_001);
    harness.runtime.tick_at(&harness.host, 2_001);
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    let attempt = work.latest_attempt(&unit).expect("attempt");
    assert_eq!(attempt.state, AttemptState::Failed);
    assert_eq!(attempt.error.as_ref().expect("timeout").class, "timeout");
    assert!(
        work.request_groups
            .values()
            .any(|group| group.kind == RequestKind::Recovery
                && group.state == RequestGroupState::Open)
    );
    assert!(
        claim_at(&mut harness.runtime, "worker-w", &session, "claim-2", 2_002)["grants"]
            .as_array()
            .expect("grants")
            .is_empty()
    );
}

#[test]
fn restart_records_lease_lost_once_and_retries_read_work() {
    let mut harness = harness();
    let run = start_parked(
        &mut harness,
        "restart-read",
        "worker-a",
        Some(json!({"retry": {"attempts": 2}})),
    );
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    let first = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    let view = harness.runtime.view(&run).expect("view");
    let mut host = Standalone;
    let report = release(&mut host, std::slice::from_ref(&view));
    assert!(report.safe(), "{:?}", report.blocked);
    assert_eq!(report.released, [run.clone()]);
    let woken = wake(&mut host, &[view]).expect("wake");
    assert!(woken.resume.contains(&run));
    restart(&mut harness);
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 2);
    let lost = work
        .attempts
        .values()
        .find(|attempt| attempt.ordinal == 1)
        .expect("first attempt")
        .clone();
    assert_eq!(lost.state, AttemptState::Failed);
    assert_eq!(lost.error.as_ref().unwrap().class, "lease_lost");
    assert_eq!(
        work.latest_attempt(&unit).unwrap().cause,
        AttemptCause::Retry
    );
    let events = harness.runtime.journal.read(&run).expect("journal").events;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                &event.kind,
                crate::flow::event::EventKind::AttemptLeaseLost(_)
            ))
            .count(),
        1,
        "lease_lost 只记录一次"
    );
    assert!(harness
        .runtime
        .worker_command(
            &plugin("worker-a"),
            "worker.heartbeat",
            &json!({"session_id": session, "leases": []}),
            1_100,
        )
        .is_err());
    let new_session = register(&mut harness.runtime, "worker-a");
    let second = claim_one(
        &mut harness.runtime,
        "worker-a",
        &new_session,
        "claim-2",
        1_200,
    );
    assert_eq!(second["attempt_id"], work.latest_attempt(&unit).unwrap().id);
    assert!(second["fence"].as_u64().unwrap() > first["fence"].as_u64().unwrap());
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &new_session,
        &second,
        "completed",
        Some(json!({"ok": 1})),
        None,
        None,
        1_201,
    );
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"ok": 1})));
}

#[test]
fn restart_opens_recovery_for_write_and_pending_request_survives() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "restart-write", "worker-w", None);
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-w");
    let _ = failed_attempt(&mut harness, &run, "worker-w", &session, "claim-1");
    let (group, request_id) = open_recovery(&harness, &run);
    let view = harness.runtime.view(&run).expect("view");
    let mut host = Standalone;
    let report = release(&mut host, std::slice::from_ref(&view));
    assert!(report.safe(), "{:?}", report.blocked);
    let woken = wake(&mut host, &[view]).expect("wake");
    assert!(woken.resume.contains(&run));
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Waiting);
    assert_eq!(
        work.request_groups[&group.id].state,
        RequestGroupState::Open
    );
    restart(&mut harness);
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Waiting);
    assert_eq!(
        work.request_groups[&group.id].state,
        RequestGroupState::Open
    );
    let listed = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.list",
            &json!({"run": run, "kind": "recovery"}),
            1_100,
        )
        .expect("list");
    assert_eq!(listed["requests"].as_array().unwrap().len(), 1);
    answer_value(
        &mut harness.runtime,
        &run,
        &group.id,
        &request_id,
        "restart-success",
        json!({"command": "mark_success", "output": {"after": true}}),
    )
    .expect("mark_success after restart");
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"after": true})));
}

#[test]
fn restart_after_a_committed_finish_settles_the_node_once() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "restart-finish", "worker-a", None);
    let parked = harness.runtime.raw_view(&run).expect("view");
    let work_unit_id = parked.parked_work_unit_id.clone().expect("work unit");
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    let attempt_id = work.latest_attempt(&work_unit_id).unwrap().id.clone();
    {
        let mut log = RunLog::open(&harness.runtime.journal, &run).expect("open");
        log.append(
            EventKind::AttemptLeased(AttemptLeased {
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
            EventKind::AttemptFinished(AttemptFinished {
                work_unit_id: work_unit_id.clone(),
                attempt_id: attempt_id.clone(),
                fence: 1,
                status: AttemptOutcome::Completed,
                output: Some(json!({"answer": 9})),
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
    restart(&mut harness);
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"answer": 9})));
    let events = harness.runtime.journal.read(&run).expect("journal").events;
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                &event.kind,
                EventKind::NodeSucceeded(node) if node.node == "act"
            ))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(&event.kind, EventKind::RunSucceeded(_)))
            .count(),
        1
    );
}

#[test]
fn claim_refuses_a_provider_contract_version_mismatch() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "version-gate", "worker-a", None);
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    harness
        .runtime
        .observe_provider_version("worker-a", Some("2.0.0".into()));
    assert!(claim_at(
        &mut harness.runtime,
        "worker-a",
        &session,
        "claim-wrong-version",
        1_001
    )["grants"]
        .as_array()
        .expect("grants")
        .is_empty());
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 1);
    assert_eq!(
        work.latest_attempt(&unit).unwrap().state,
        AttemptState::Queued,
        "版本不匹配时保留排队，不切换 provider"
    );
    harness.runtime.observe_provider_version("worker-a", None);
    assert!(claim_at(
        &mut harness.runtime,
        "worker-a",
        &session,
        "claim-missing-provider",
        1_001
    )["grants"]
        .as_array()
        .expect("grants")
        .is_empty());
    harness
        .runtime
        .observe_provider_version("worker-a", Some("1.0.0".into()));
    let grant = claim_one(
        &mut harness.runtime,
        "worker-a",
        &session,
        "claim-matching-version",
        1_001,
    );
    assert_eq!(grant["attempt_id"], work.latest_attempt(&unit).unwrap().id);
}

#[test]
fn four_concurrent_activity_runs_share_provider_slots_and_release_them() {
    let mut harness = Harness::with_settings(Settings {
        flow_worker_slots: Some(BTreeMap::from([("worker-a".to_string(), 2)])),
        ..Settings::default()
    });
    harness
        .host
        .registry
        .insert(provider("worker-a", "echo", "1.0.0"))
        .expect("read provider");
    let runs: Vec<String> = (0..4)
        .map(|index| {
            start_parked(
                &mut harness,
                &format!("concurrent-{index}"),
                "worker-a",
                None,
            )
        })
        .collect();
    let session = register(&mut harness.runtime, "worker-a");
    let first = claim_at(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    let first_grants = first["grants"].as_array().expect("grants");
    assert_eq!(first_grants.len(), 2, "provider 槽位限制为 2");
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &first_grants[0],
        "completed",
        Some(json!({"slot": 1})),
        None,
        None,
        1_002,
    );
    let second = claim_at(&mut harness.runtime, "worker-a", &session, "claim-2", 1_003);
    let second_grants = second["grants"].as_array().expect("grants");
    assert_eq!(second_grants.len(), 1, "释放一个槽后只补发一个 Attempt");
    let mut remaining: Vec<Value> = first_grants[1..].to_vec();
    remaining.extend(second_grants.iter().cloned());
    for grant in &remaining {
        finish_ok(
            &mut harness.runtime,
            "worker-a",
            &session,
            grant,
            "completed",
            Some(json!({"slot": 2})),
            None,
            None,
            1_004,
        );
    }
    let third = claim_at(&mut harness.runtime, "worker-a", &session, "claim-3", 1_005);
    let third_grants = third["grants"].as_array().expect("grants");
    assert_eq!(third_grants.len(), 1);
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &third_grants[0],
        "completed",
        Some(json!({"slot": 3})),
        None,
        None,
        1_006,
    );
    assert!(
        claim_at(&mut harness.runtime, "worker-a", &session, "claim-4", 1_007)["grants"]
            .as_array()
            .expect("grants")
            .is_empty()
    );
    for run in &runs {
        let done = harness.terminal(run);
        assert_eq!(done.status, RunStatus::Succeeded);
        let events = harness.runtime.journal.read(run).expect("journal").events;
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(
                    &event.kind,
                    EventKind::NodeSucceeded(node) if node.node == "act"
                ))
                .count(),
            1
        );
    }
}
