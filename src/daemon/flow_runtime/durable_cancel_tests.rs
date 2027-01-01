//! durable activity 的取消与 clear 端到端测试。

#![cfg(test)]

use serde_json::json;

use super::durable_recovery_tests::{
    claim_at, claim_one, finish_ok, finish_try, harness, plugin, question_group, register,
    start_parked, unit_id,
};
use super::*;
use crate::flow::run::RunStatus;
use crate::flow::runlog::replay_work;
use crate::flow::work::{AttemptState, RequestGroupState, RequestState, WorkUnitState};

#[test]
fn cancelling_a_parked_run_with_a_queued_attempt_is_idempotent() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "cancel-queued", "worker-a", None);
    let unit = unit_id(&harness, &run);
    harness
        .runtime
        .cancel(&run, Some("stop".into()))
        .expect("cancel");
    let view = harness.runtime.raw_view(&run).expect("view");
    assert_eq!(view.status, RunStatus::Cancelled);
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Cancelled);
    let attempt = work.attempts.values().next().expect("attempt");
    assert_eq!(attempt.state, AttemptState::Cancelled);
    let events = harness
        .runtime
        .journal
        .read(&run)
        .expect("journal")
        .events
        .len();
    harness
        .runtime
        .cancel(&run, Some("again".into()))
        .expect("idempotent cancel");
    assert_eq!(
        harness
            .runtime
            .journal
            .read(&run)
            .expect("journal")
            .events
            .len(),
        events,
        "重复取消不写新事件"
    );
    let session = register(&mut harness.runtime, "worker-a");
    assert!(claim_at(
        &mut harness.runtime,
        "worker-a",
        &session,
        "claim-late",
        1_100
    )["grants"]
        .as_array()
        .expect("grants")
        .is_empty());
    let late = finish_try(
        &mut harness.runtime,
        "worker-a",
        &session,
        &json!({"attempt_id": attempt.id, "lease_id": "late", "fence": 1}),
        "completed",
        Some(json!({"ok": true})),
        None,
        None,
        1_101,
    )
    .expect_err("late finish");
    assert_eq!(late.code.as_deref(), Some("stale_lease"));
    assert_eq!(
        replay_work(&harness.runtime.journal, &run)
            .expect("work")
            .work_units[&unit]
            .state,
        WorkUnitState::Cancelled
    );
}

#[test]
fn cancelling_a_parked_run_marks_the_active_attempt_cancel_requested() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "cancel-active", "worker-a", None);
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    let grant = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    harness
        .runtime
        .cancel(&run, Some("stop".into()))
        .expect("cancel");
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    let attempt = work.latest_attempt(&unit).expect("attempt");
    assert_eq!(attempt.state, AttemptState::Leased);
    assert!(attempt.cancel_requested);
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Running);
    let heartbeat = harness
        .runtime
        .worker_command(
            &plugin("worker-a"),
            "worker.heartbeat",
            &json!({
                "session_id": session,
                "leases": [{
                    "attempt_id": grant["attempt_id"],
                    "lease_id": grant["lease_id"],
                    "fence": grant["fence"],
                }],
            }),
            1_100,
        )
        .expect("heartbeat");
    assert_eq!(heartbeat["leases"][0]["cancel_requested"], true);
    let late = finish_try(
        &mut harness.runtime,
        "worker-a",
        &session,
        &grant,
        "completed",
        Some(json!({"ok": true})),
        None,
        None,
        1_101,
    )
    .expect_err("late completed");
    assert_eq!(late.code.as_deref(), Some("run_finished"));
    assert_eq!(
        replay_work(&harness.runtime.journal, &run)
            .expect("work")
            .latest_attempt(&unit)
            .unwrap()
            .state,
        AttemptState::Leased,
        "迟到结果不改变活跃 Attempt"
    );
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &grant,
        "cancelled",
        None,
        None,
        None,
        1_102,
    );
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(
        work.latest_attempt(&unit).unwrap().state,
        AttemptState::Cancelled
    );
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Cancelled);
    assert!(harness
        .runtime
        .worker_command(
            &plugin("worker-a"),
            "worker.heartbeat",
            &json!({
                "session_id": session,
                "leases": [{
                    "attempt_id": grant["attempt_id"],
                    "lease_id": grant["lease_id"],
                    "fence": grant["fence"],
                }],
            }),
            1_103,
        )
        .is_err());
}

#[test]
fn a_late_answer_after_run_cancellation_is_rejected_without_revival() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "cancel-question", "worker-a", None);
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    let grant = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &grant,
        "needs_input",
        None,
        None,
        Some(question_group(None)),
        1_002,
    );
    harness
        .runtime
        .cancel(&run, Some("stop".into()))
        .expect("cancel");
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.request_groups["g-1"].state, RequestGroupState::Closed);
    assert_eq!(work.requests["q-1"].state, RequestState::Cancelled);
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Cancelled);
    let before = harness
        .runtime
        .journal
        .read(&run)
        .expect("journal")
        .events
        .len();
    let late = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "g-1",
                "submission_id": "late",
                "answers": {"q-1": "yes"},
            }),
            1_200,
        )
        .expect_err("late answer");
    assert_eq!(late.code.as_deref(), Some("request_closed"));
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
    assert_eq!(
        replay_work(&harness.runtime.journal, &run)
            .expect("work")
            .attempts
            .len(),
        1,
        "迟到答案不创建新 Attempt"
    );
    assert_eq!(
        harness.runtime.raw_view(&run).expect("view").status,
        RunStatus::Cancelled
    );
}

#[test]
fn answer_then_cancel_cancels_the_queued_answer_attempt() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "cancel-race", "worker-a", None);
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    let grant = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &grant,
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
    harness
        .runtime
        .cancel(&run, Some("stop".into()))
        .expect("cancel");
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.work_units[&unit].state, WorkUnitState::Cancelled);
    let answer_attempt = work
        .attempts
        .values()
        .find(|attempt| Some(attempt.id.as_str()) == answered["attempt_id"].as_str())
        .expect("answer attempt");
    assert_eq!(answer_attempt.state, AttemptState::Cancelled);
    assert!(
        claim_at(&mut harness.runtime, "worker-a", &session, "claim-2", 1_020)["grants"]
            .as_array()
            .expect("grants")
            .is_empty()
    );
}

#[test]
fn clear_include_active_cancels_and_drops_parked_work() {
    let mut harness = harness();
    let run = start_parked(&mut harness, "clear-parked", "worker-a", None);
    let session = register(&mut harness.runtime, "worker-a");
    let grant = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    let skipped = harness.runtime.clear_runs(None, false);
    assert!(skipped.skipped.contains(&run));
    assert!(harness.runtime.view(&run).is_some());
    let cleared = harness.runtime.clear_runs(None, true);
    assert!(cleared.deleted.contains(&run));
    assert!(harness.runtime.view(&run).is_none());
    assert!(harness.runtime.journal.read(&run).is_err());
    assert!(harness
        .runtime
        .worker_command(
            &plugin("worker-a"),
            "worker.heartbeat",
            &json!({
                "session_id": session,
                "leases": [{
                    "attempt_id": grant["attempt_id"],
                    "lease_id": grant["lease_id"],
                    "fence": grant["fence"],
                }],
            }),
            1_100,
        )
        .is_err());
}
