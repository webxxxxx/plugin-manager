//! RequestGroup 回答、全局查询、权限隔离与重启恢复。

#![cfg(test)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::super::tests::{provider, Harness};
use super::*;
use crate::daemon::permissions::Principal;
use crate::flow::feed::Hub;
use crate::flow::runlog::replay_work;
use crate::flow::work::{
    AttemptCause, AttemptState, RequestGroupSpec, RequestKind, RequestSpec, WorkUnitState,
};
use crate::platform::host::wake::Wake;
use crate::platform::settings::Settings;

fn bindings() -> Value {
    json!({ "echo@1": { "provider": "worker-a" } })
}

fn activity_doc(id: &str) -> Value {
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

fn request(id: &str, kind: RequestKind) -> RequestSpec {
    RequestSpec {
        id: id.into(),
        kind,
        title: format!("问题 {id}"),
        description: None,
        schema: json!({"type": "string"}),
        owner: None,
        role: None,
    }
}

fn group(id: &str, requests: Vec<RequestSpec>, deadline_ms: Option<u64>) -> RequestGroupSpec {
    RequestGroupSpec {
        id: id.into(),
        kind: RequestKind::Question,
        requests,
        deadline_ms,
    }
}

fn harness(with_slot_limit: bool) -> Harness {
    let settings = if with_slot_limit {
        Settings {
            flow_worker_slots: Some(BTreeMap::from([("worker-a".to_string(), 1)])),
            ..Settings::default()
        }
    } else {
        Settings::default()
    };
    let mut harness = Harness::with_settings(settings);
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
        .flow_service_command(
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

fn claim(runtime: &mut FlowRuntime, session: &str, request_id: &str) -> Vec<Value> {
    let value = runtime
        .flow_service_command(
            &plugin(),
            "worker.claim",
            &json!({"session_id": session, "request_id": request_id, "max": 16}),
            1_001,
        )
        .expect("claim");
    value["grants"].as_array().expect("grants").clone()
}

fn finish(
    runtime: &mut FlowRuntime,
    session: &str,
    grant: &Value,
    status: &str,
    output: Option<Value>,
    request_group: Option<&RequestGroupSpec>,
    worker_context: Option<Value>,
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
    if let Some(request_group) = request_group {
        arguments["request_group"] = serde_json::to_value(request_group).expect("group json");
    }
    if let Some(worker_context) = worker_context {
        arguments["worker_context"] = worker_context;
    }
    runtime
        .flow_service_command(&plugin(), "worker.finish", &arguments, 1_002)
        .expect("finish")
}

fn operator_list(runtime: &mut FlowRuntime, arguments: Value) -> Value {
    runtime
        .request_command(&Principal::Operator, "requests.list", &arguments, 1_000)
        .expect("list")
}

fn ids(response: &Value) -> Vec<String> {
    response["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .map(|row| row["id"].as_str().expect("request id").to_string())
        .collect()
}

fn finish_wait(
    runtime: &mut FlowRuntime,
    session: &str,
    group_id: &str,
    request_id: &str,
    kind: RequestKind,
    deadline_ms: Option<u64>,
) {
    let grants = claim(runtime, session, &format!("claim-{request_id}"));
    assert_eq!(grants.len(), 1, "{grants:?}");
    finish(
        runtime,
        session,
        &grants[0],
        "needs_input",
        None,
        Some(&RequestGroupSpec {
            id: group_id.to_string(),
            kind,
            requests: vec![request(request_id, kind)],
            deadline_ms,
        }),
        None,
    );
}

fn finish_question(
    runtime: &mut FlowRuntime,
    session: &str,
    group_id: &str,
    request_id: &str,
    deadline_ms: Option<u64>,
) {
    finish_wait(
        runtime,
        session,
        group_id,
        request_id,
        RequestKind::Question,
        deadline_ms,
    );
}

#[test]
fn answer_is_atomic_idempotent_and_creates_exactly_one_next_attempt() {
    let mut harness = harness(false);
    let run = harness.start(activity_doc("with-questions"), bindings());
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    let session = register(&mut harness.runtime);
    let grants = claim(&mut harness.runtime, &session, "claim-1");
    assert_eq!(grants.len(), 1);
    let group = RequestGroupSpec {
        id: "group-1".into(),
        kind: RequestKind::Question,
        requests: vec![
            request("q1", RequestKind::Question),
            request("q2", RequestKind::Question),
        ],
        deadline_ms: None,
    };
    finish(
        &mut harness.runtime,
        &session,
        &grants[0],
        "needs_input",
        None,
        Some(&group),
        Some(json!({"session": "s-1"})),
    );

    let listed = operator_list(&mut harness.runtime, json!({"run": run}));
    assert_eq!(ids(&listed), ["q1", "q2"]);
    assert_eq!(listed["requests"][0]["status"], "pending");
    assert_eq!(listed["requests"][0]["provider"], "worker-a");
    assert_eq!(listed["requests"][0]["group_id"], "group-1");

    let own = harness
        .runtime
        .flow_service_command(&plugin(), "requests.list", &json!({"run": run}), 1_000)
        .expect("worker list");
    assert_eq!(ids(&own), ["q1", "q2"]);
    let other = harness
        .runtime
        .flow_service_command(
            &Principal::Plugin("worker-b".into()),
            "requests.list",
            &json!({"run": run}),
            1_000,
        )
        .expect("other list");
    assert!(ids(&other).is_empty());
    let forbidden = harness
        .runtime
        .flow_service_command(
            &Principal::Plugin("worker-b".into()),
            "requests.get",
            &json!({"id": "q1", "run": run}),
            1_000,
        )
        .expect_err("other plugin cannot read");
    assert_eq!(forbidden.code.as_deref(), Some("request_forbidden"));

    let got = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.get",
            &json!({"id": "q1", "run": run}),
            1_000,
        )
        .expect("get");
    assert_eq!(got["id"], "q1");
    assert_eq!(got["title"], "问题 q1");

    let before = harness
        .runtime
        .journal
        .read(&run)
        .expect("journal")
        .events
        .len();
    let missing = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "group-1",
                "submission_id": "sub-bad",
                "answers": {"q1": "yes"}
            }),
            1_000,
        )
        .expect_err("missing answer");
    assert_eq!(missing.code.as_deref(), Some("invalid_input"));
    let wrong_type = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "group-1",
                "submission_id": "sub-bad",
                "answers": {"q1": "yes", "q2": 7}
            }),
            1_000,
        )
        .expect_err("wrong type");
    assert_eq!(wrong_type.code.as_deref(), Some("invalid_input"));
    assert_eq!(
        harness
            .runtime
            .journal
            .read(&run)
            .expect("journal")
            .events
            .len(),
        before,
        "非法回答整组不写"
    );
    let still = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(
        still.request_groups["group-1"].state,
        crate::flow::work::RequestGroupState::Open
    );
    assert_eq!(
        still.work_units.values().next().expect("work unit").state,
        WorkUnitState::Waiting
    );

    let answer_args = json!({
        "run": run,
        "group_id": "group-1",
        "submission_id": "sub-1",
        "answers": {"q1": "yes", "q2": "ok"}
    });
    let foreign_answer = harness
        .runtime
        .flow_service_command(
            &Principal::Plugin("worker-b".into()),
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "group-1",
                "submission_id": "sub-foreign",
                "answers": {"q1": "no", "q2": "no"}
            }),
            1_000,
        )
        .expect_err("foreign plugin cannot answer");
    assert_eq!(foreign_answer.code.as_deref(), Some("request_forbidden"));
    assert_eq!(
        harness
            .runtime
            .journal
            .read(&run)
            .expect("journal")
            .events
            .len(),
        before
    );
    let answered = harness
        .runtime
        .flow_service_command(&plugin(), "requests.answer", &answer_args, 1_000)
        .expect("answer");
    assert_eq!(answered["accepted"], true);
    assert_eq!(answered["submission_id"], "sub-1");
    let attempt_id = answered["attempt_id"]
        .as_str()
        .expect("attempt id")
        .to_string();
    let after = harness
        .runtime
        .journal
        .read(&run)
        .expect("journal")
        .events
        .len();
    assert!(after > before);
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(
        work.request_groups["group-1"].state,
        crate::flow::work::RequestGroupState::Resolved
    );
    assert_eq!(work.requests["q1"].answer, Some(json!("yes")));
    assert_eq!(work.requests["q2"].answer, Some(json!("ok")));
    assert_eq!(work.attempts.len(), 2, "只创建一个新 Attempt");
    let attempt = &work.attempts[&attempt_id];
    assert_eq!(attempt.state, AttemptState::Queued);
    assert_eq!(attempt.cause, AttemptCause::Answer);
    assert_eq!(
        attempt.input,
        Some(json!({"answers": {"q1": "yes", "q2": "ok"}}))
    );
    assert_eq!(attempt.worker_context, Some(json!({"session": "s-1"})));
    assert_eq!(
        work.work_units.values().next().expect("work unit").state,
        WorkUnitState::Queued
    );

    let duplicate = harness
        .runtime
        .flow_service_command(&plugin(), "requests.answer", &answer_args, 1_000)
        .expect("duplicate answer");
    assert_eq!(duplicate, answered);
    assert_eq!(
        harness
            .runtime
            .journal
            .read(&run)
            .expect("journal")
            .events
            .len(),
        after,
        "重复 submission 不再写事件"
    );
    let different_answers = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "group-1",
                "submission_id": "sub-1",
                "answers": {"q1": "no", "q2": "ok"}
            }),
            1_000,
        )
        .expect_err("different answers");
    assert_eq!(
        different_answers.code.as_deref(),
        Some("submission_conflict")
    );
    let late = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "group-1",
                "submission_id": "sub-2",
                "answers": {"q1": "yes", "q2": "ok"}
            }),
            1_000,
        )
        .expect_err("late answer");
    assert_eq!(late.code.as_deref(), Some("stale_request"));
    assert_eq!(
        harness
            .runtime
            .journal
            .read(&run)
            .expect("journal")
            .events
            .len(),
        after,
        "重复/迟到/不一致答案都不再写事件"
    );
    assert_eq!(
        replay_work(&harness.runtime.journal, &run)
            .expect("work")
            .attempts
            .len(),
        2,
        "迟到答案不创建 turn/Attempt"
    );

    let follow_up = claim(&mut harness.runtime, &session, "claim-2");
    assert_eq!(follow_up.len(), 1);
    assert_eq!(follow_up[0]["attempt_id"], attempt_id);
    assert_eq!(
        follow_up[0]["input"],
        json!({"answers": {"q1": "yes", "q2": "ok"}})
    );
    finish(
        &mut harness.runtime,
        &session,
        &follow_up[0],
        "completed",
        Some(json!({"done": true})),
        None,
        None,
    );
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"done": true})));
}

#[test]
fn request_list_filters_across_runs_and_paginates_with_an_opaque_cursor() {
    let mut harness = harness(false);
    let session = register(&mut harness.runtime);
    let mut runs = Vec::new();
    for (flow, group_id, request_id, deadline) in [
        ("flow-a", "g-1", "r-1", Some(100)),
        ("flow-a", "g-2", "r-2", Some(200)),
        ("flow-b", "g-3", "r-3", None),
    ] {
        let run = harness.start(activity_doc(flow), bindings());
        harness.serve(&run, |view| view.status == RunStatus::Parked);
        finish_question(
            &mut harness.runtime,
            &session,
            group_id,
            request_id,
            deadline,
        );
        runs.push(run);
    }

    let all = operator_list(&mut harness.runtime, json!({}));
    assert_eq!(
        ids(&all),
        ["r-1", "r-2", "r-3"],
        "按 deadline 升序，无 deadline 排后"
    );
    let own = harness
        .runtime
        .flow_service_command(
            &plugin(),
            "requests.list",
            &json!({"flow": "flow-a"}),
            1_000,
        )
        .expect("own provider list");
    assert_eq!(ids(&own), ["r-1", "r-2"]);
    let foreign = harness
        .runtime
        .flow_service_command(
            &Principal::Plugin("worker-b".into()),
            "requests.list",
            &json!({}),
            1_000,
        )
        .expect("foreign provider list");
    assert!(ids(&foreign).is_empty());

    let mut cursor: Option<String> = None;
    let mut paged = Vec::new();
    for expected in ["r-1", "r-2", "r-3"] {
        let mut args = json!({ "limit": 1 });
        if let Some(next) = &cursor {
            args["cursor"] = json!(next);
        }
        let page = operator_list(&mut harness.runtime, args);
        paged.extend(ids(&page));
        cursor = page["next"].as_str().map(str::to_string);
        if expected != "r-3" {
            assert!(cursor.is_some(), "还有下一页");
        }
    }
    assert_eq!(paged, ["r-1", "r-2", "r-3"]);
    assert!(cursor.is_none(), "最后一页不再给游标");

    let by_run = operator_list(&mut harness.runtime, json!({"run": runs[0]}));
    assert_eq!(ids(&by_run), ["r-1"]);
    let by_flow = operator_list(&mut harness.runtime, json!({"flow": "flow-a"}));
    assert_eq!(ids(&by_flow), ["r-1", "r-2"]);
    assert_eq!(
        ids(&operator_list(
            &mut harness.runtime,
            json!({"kind": "question"})
        )),
        ["r-1", "r-2", "r-3"]
    );
    assert!(ids(&operator_list(
        &mut harness.runtime,
        json!({"kind": "approval"})
    ))
    .is_empty());
    assert!(ids(&operator_list(
        &mut harness.runtime,
        json!({"status": "resolved"})
    ))
    .is_empty());
    assert_eq!(
        ids(&operator_list(
            &mut harness.runtime,
            json!({"provider": "worker-a"})
        )),
        ["r-1", "r-2", "r-3"]
    );
    assert!(ids(&operator_list(
        &mut harness.runtime,
        json!({"provider": "other"})
    ))
    .is_empty());
    assert_eq!(
        ids(&operator_list(
            &mut harness.runtime,
            json!({"deadline": 100})
        )),
        ["r-1"]
    );
    assert_eq!(
        ids(&operator_list(
            &mut harness.runtime,
            json!({"deadline": true})
        )),
        ["r-1", "r-2"]
    );
    assert_eq!(
        ids(&operator_list(
            &mut harness.runtime,
            json!({"deadline": false})
        )),
        ["r-3"]
    );
    let invalid_cursor = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.list",
            &json!({"cursor": "not-a-cursor"}),
            1_000,
        )
        .expect_err("bad cursor");
    assert_eq!(
        invalid_cursor.problem,
        crate::kernel::failure::Problem::Invalid
    );
}

#[test]
fn needs_input_releases_the_worker_slot_without_a_lease() {
    let mut harness = harness(true);
    let first_run = harness.start(activity_doc("slot-a"), bindings());
    let second_run = harness.start(activity_doc("slot-b"), bindings());
    harness.serve(&first_run, |view| view.status == RunStatus::Parked);
    harness.serve(&second_run, |view| view.status == RunStatus::Parked);
    let session = register(&mut harness.runtime);
    let first = claim(&mut harness.runtime, &session, "claim-1");
    assert_eq!(first.len(), 1, "provider 只有一个槽");
    finish(
        &mut harness.runtime,
        &session,
        &first[0],
        "needs_input",
        None,
        Some(&group(
            "g-1",
            vec![request("q-1", RequestKind::Question)],
            None,
        )),
        None,
    );
    let second = claim(&mut harness.runtime, &session, "claim-2");
    assert_eq!(second.len(), 1, "finish 释放槽后另一个 Attempt 可领取");
    assert_ne!(second[0]["work_unit_id"], first[0]["work_unit_id"]);
}

#[test]
fn an_expired_request_group_closes_without_creating_another_attempt() {
    let mut harness = harness(false);
    let run = harness.start(activity_doc("deadline"), bindings());
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    let session = register(&mut harness.runtime);
    finish_question(
        &mut harness.runtime,
        &session,
        "g-deadline",
        "q-deadline",
        Some(1_000),
    );
    harness.runtime.tick_at(&harness.host, 2_000);
    let failed = harness.terminal(&run);
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(
        failed.error.as_ref().map(|error| error.class.as_str()),
        Some("request_deadline")
    );
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(
        work.request_groups["g-deadline"].state,
        crate::flow::work::RequestGroupState::Closed
    );
    assert_eq!(
        work.requests["q-deadline"].state,
        crate::flow::work::RequestState::Cancelled
    );
    assert_eq!(work.attempts.len(), 1, "到期不静默创建 Attempt");
    let late = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "g-deadline",
                "submission_id": "sub-late",
                "answers": {"q-deadline": "too late"}
            }),
            2_001,
        )
        .expect_err("expired group rejects answers");
    assert_eq!(late.code.as_deref(), Some("request_closed"));
}

#[test]
fn pending_requests_survive_a_restart_and_can_be_answered() {
    let mut harness = harness(false);
    let run = harness.start(activity_doc("restart-requests"), bindings());
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    let session = register(&mut harness.runtime);
    finish_question(
        &mut harness.runtime,
        &session,
        "group-restart",
        "q-restart",
        None,
    );
    harness.runtime.tick(&harness.host);

    let mut restarted =
        FlowRuntime::new(&harness.config, Arc::new(Wake::new()), Arc::new(Hub::new()));
    let listed = restarted
        .request_command(
            &Principal::Operator,
            "requests.list",
            &json!({"run": run}),
            9_000,
        )
        .expect("list after restart");
    assert_eq!(ids(&listed), ["q-restart"]);
    let answered = restarted
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "group-restart",
                "submission_id": "sub-restart",
                "answers": {"q-restart": "yes"}
            }),
            9_001,
        )
        .expect("answer after restart");
    let attempt_id = answered["attempt_id"].as_str().expect("attempt id");
    let restarted_session = register(&mut restarted);
    let grants = claim(&mut restarted, &restarted_session, "claim-restart");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["attempt_id"], attempt_id);
    finish(
        &mut restarted,
        &restarted_session,
        &grants[0],
        "completed",
        Some(json!({"done": "restart"})),
        None,
        None,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        restarted.tick(&harness.host);
        if restarted
            .raw_view(&run)
            .is_some_and(|view| view.status.is_terminal())
        {
            break;
        }
        assert!(Instant::now() < deadline, "重启后的 run 没有完成");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        restarted.raw_view(&run).expect("view").status,
        RunStatus::Succeeded
    );
}

#[test]
fn gate_request_survives_restart_and_answers_exactly_once() {
    let mut harness = harness(false);
    let run = harness.start(activity_doc("gate-restart"), bindings());
    harness.serve(&run, |view| view.status == RunStatus::Parked);
    let session = register(&mut harness.runtime);
    finish_wait(
        &mut harness.runtime,
        &session,
        "group-gate-restart",
        "gate-restart",
        RequestKind::Gate,
        None,
    );
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(
        work.request_groups["group-gate-restart"].state,
        crate::flow::work::RequestGroupState::Open
    );
    assert_eq!(work.requests["gate-restart"].kind, RequestKind::Gate);

    let mut restarted =
        FlowRuntime::new(&harness.config, Arc::new(Wake::new()), Arc::new(Hub::new()));
    let listed = restarted
        .request_command(
            &Principal::Operator,
            "requests.list",
            &json!({"run": run}),
            9_000,
        )
        .expect("list after restart");
    assert_eq!(ids(&listed), ["gate-restart"]);
    assert_eq!(listed["requests"][0]["kind"], "gate");
    let answer_args = json!({
        "run": run,
        "group_id": "group-gate-restart",
        "submission_id": "sub-gate",
        "answers": {"gate-restart": "approve"}
    });
    let answered = restarted
        .request_command(&Principal::Operator, "requests.answer", &answer_args, 9_001)
        .expect("answer after restart");
    assert_eq!(answered["accepted"], true);
    let attempt_id = answered["attempt_id"].as_str().expect("attempt id");
    let work = replay_work(&restarted.journal, &run).expect("work");
    assert_eq!(
        work.request_groups["group-gate-restart"].state,
        crate::flow::work::RequestGroupState::Resolved
    );
    assert_eq!(work.requests["gate-restart"].answer, Some(json!("approve")));
    assert_eq!(work.attempts.len(), 2, "gate 回答只创建一个新 Attempt");
    assert_eq!(work.attempts[attempt_id].cause, AttemptCause::Answer);
    assert_eq!(
        work.attempts[attempt_id].input,
        Some(json!({"answers": {"gate-restart": "approve"}}))
    );
    let duplicate = restarted
        .request_command(&Principal::Operator, "requests.answer", &answer_args, 9_002)
        .expect("idempotent gate answer");
    assert_eq!(duplicate, answered);
    assert_eq!(
        replay_work(&restarted.journal, &run)
            .expect("work")
            .attempts
            .len(),
        2,
        "重复 gate 回答不再创建 Attempt"
    );
    let late = restarted
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "group-gate-restart",
                "submission_id": "sub-gate-late",
                "answers": {"gate-restart": "rework"}
            }),
            9_003,
        )
        .expect_err("late gate answer");
    assert_eq!(late.code.as_deref(), Some("stale_request"));

    let restarted_session = register(&mut restarted);
    let grants = claim(&mut restarted, &restarted_session, "claim-restart-gate");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["attempt_id"], attempt_id);
    assert_eq!(
        grants[0]["input"],
        json!({"answers": {"gate-restart": "approve"}})
    );
    finish(
        &mut restarted,
        &restarted_session,
        &grants[0],
        "completed",
        Some(json!({"done": "gate"})),
        None,
        None,
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        restarted.tick(&harness.host);
        if restarted
            .raw_view(&run)
            .is_some_and(|view| view.status.is_terminal())
        {
            break;
        }
        assert!(Instant::now() < deadline, "重启后的 gate run 没有完成");
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        restarted.raw_view(&run).expect("view").status,
        RunStatus::Succeeded
    );
}
