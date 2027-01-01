use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::flow::binding::ResolvedBinding;
use crate::flow::doc::Effect;
use crate::flow::event::{
    AttemptCancelRequested, AttemptFinished, AttemptLeaseLost, AttemptLeased, AttemptQueued, Event,
    EventKind, RequestGroupClosed, RequestGroupOpened, RequestGroupResolved, RunQueued,
    WorkUnitChanged, WorkUnitOpened,
};
use crate::flow::journal::{JournalConfig, JournalStore};
use crate::flow::runlog::RunLog;
use crate::platform::test_support::TempDir;

fn binding() -> ResolvedBinding {
    ResolvedBinding {
        provider: "test:worker".into(),
        version: "1.0.0".into(),
        effect: Effect::Write,
        idempotent: false,
        stream: false,
    }
}

fn opened(seq: u64) -> Event {
    Event::new(
        seq,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::WorkUnitOpened(WorkUnitOpened {
            work_unit_id: "wu-1".into(),
            parent_id: "run-1".into(),
            creation_key: "run-1/impl/1".into(),
            node: "impl".into(),
            uses: "demo@1".into(),
            revision: "sha256:rev".into(),
            binding: binding(),
            policy: WorkPolicy::default(),
            input: Some(json!({"x": 1})),
            input_blob: None,
            input_preview: None,
            worker_context: Some(json!({"session": "s-1"})),
            attempt_id: "att-1".into(),
        }),
    )
}

fn leased(seq: u64, attempt: &str, fence: u64) -> Event {
    Event::new(
        seq,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptLeased(AttemptLeased {
            work_unit_id: "wu-1".into(),
            attempt_id: attempt.into(),
            session_id: "ws-1".into(),
            lease_id: "lease-1".into(),
            fence,
            lease_expires_at_ms: 99_999,
        }),
    )
}

fn finished_needs_input(seq: u64, attempt: &str, fence: u64) -> Event {
    Event::new(
        seq,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: "wu-1".into(),
            attempt_id: attempt.into(),
            fence,
            status: AttemptOutcome::NeedsInput,
            output: None,
            output_blob: None,
            output_preview: None,
            error: None,
            request_group: Some(RequestGroupSpec {
                id: "g-1".into(),
                kind: RequestKind::Question,
                requests: vec![
                    RequestSpec {
                        id: "r-1".into(),
                        kind: RequestKind::Question,
                        title: "哪一项？".into(),
                        description: None,
                        schema: json!({"kind": "single", "options": ["A", "B"]}),
                        owner: None,
                        role: None,
                    },
                    RequestSpec {
                        id: "r-2".into(),
                        kind: RequestKind::Question,
                        title: "补充说明".into(),
                        description: None,
                        schema: json!({"kind": "text"}),
                        owner: None,
                        role: None,
                    },
                ],
                deadline_ms: None,
            }),
            worker_context: Some(json!({"session": "s-1"})),
        }),
    )
}

fn apply_all(events: &[Event]) -> WorkView {
    let mut view = WorkView::default();
    for event in events {
        view.apply(event).expect("work event");
    }
    view
}

fn run_store(dir: &TempDir, inline: usize) -> JournalStore {
    JournalStore::new(
        dir.path(),
        JournalConfig {
            output_inline_bytes: inline,
            ..JournalConfig::default()
        },
    )
}

fn queued() -> RunQueued {
    RunQueued {
        flow: "demo".into(),
        version: "1.0.0".into(),
        input: None,
        params: None,
        trigger: None,
        bindings: None,
        parent: None,
    }
}

#[test]
fn workunit_opened_creates_root_relation_and_initial_attempt() {
    let view = apply_all(&[opened(1)]);
    let unit = view.work_units.get("wu-1").expect("unit");
    assert_eq!(view.run_id, "run-1");
    assert_eq!(unit.parent_id, "run-1");
    assert_eq!(unit.state, WorkUnitState::Queued);
    assert_eq!(
        view.creation_index.get("run-1/impl/1"),
        Some(&"wu-1".to_string())
    );
    let attempt = view.attempts.get("att-1").expect("attempt");
    assert_eq!(attempt.ordinal, 1);
    assert_eq!(attempt.cause, AttemptCause::Initial);
    assert_eq!(attempt.state, AttemptState::Queued);
}

#[test]
fn needs_input_waits_then_answer_resumes_in_a_new_attempt() {
    let mut view = apply_all(&[
        opened(1),
        leased(2, "att-1", 1),
        finished_needs_input(3, "att-1", 1),
    ]);
    let unit = view.work_units.get("wu-1").expect("unit");
    assert_eq!(unit.state, WorkUnitState::Waiting);
    assert_eq!(unit.active_attempt, None);
    assert_eq!(
        view.attempts.get("att-1").expect("attempt").state,
        AttemptState::NeedsInput
    );
    let group = view.request_groups.get("g-1").expect("group");
    assert_eq!(group.state, RequestGroupState::Open);
    assert_eq!(group.requests, vec!["r-1".to_string(), "r-2".to_string()]);
    assert_eq!(view.requests.len(), 2);

    // 一项非法/缺失时整组不写，仍保持打开。
    let bad = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::RequestGroupResolved(RequestGroupResolved {
            group_id: "g-1".into(),
            submission_id: "sub-1".into(),
            answers: BTreeMap::from([("r-1".to_string(), json!("A"))]),
        }),
    );
    assert!(view.apply(&bad).is_err());
    assert_eq!(view.request_groups["g-1"].state, RequestGroupState::Open);
    assert_eq!(view.requests["r-1"].state, RequestState::Pending);

    let good = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::RequestGroupResolved(RequestGroupResolved {
            group_id: "g-1".into(),
            submission_id: "sub-1".into(),
            answers: BTreeMap::from([
                ("r-1".to_string(), json!("A")),
                ("r-2".to_string(), json!("补充")),
            ]),
        }),
    );
    view.apply(&good).expect("resolve");
    assert_eq!(
        view.request_groups["g-1"].state,
        RequestGroupState::Resolved
    );
    assert_eq!(
        view.request_groups["g-1"].submission_id.as_deref(),
        Some("sub-1")
    );
    assert_eq!(view.requests["r-1"].state, RequestState::Resolved);
    assert_eq!(view.requests["r-1"].answer, Some(json!("A")));

    let queued = Event::new(
        5,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptQueued(AttemptQueued {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-2".into(),
            ordinal: 2,
            cause: AttemptCause::Answer,
            input: Some(json!({"answers": {"r-1": "A", "r-2": "补充"}})),
            input_blob: None,
            input_preview: None,
            worker_context: Some(json!({"session": "s-1"})),
            not_before_ms: None,
        }),
    );
    view.apply(&queued).expect("queue attempt");
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Queued);
    assert_eq!(view.attempts["att-2"].cause, AttemptCause::Answer);

    view.apply(&leased(6, "att-2", 2)).expect("lease");
    let completed = Event::new(
        7,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-2".into(),
            fence: 2,
            status: AttemptOutcome::Completed,
            output: Some(json!({"ok": true})),
            output_blob: None,
            output_preview: None,
            error: None,
            request_group: None,
            worker_context: Some(json!({"session": "s-1"})),
        }),
    );
    view.apply(&completed).expect("complete");
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Completed);
    assert_eq!(view.attempts["att-2"].state, AttemptState::Completed);
    assert_eq!(view.attempts["att-2"].output, Some(json!({"ok": true})));
}

#[test]
fn lease_and_finish_reject_stale_or_duplicate_events() {
    let mut view = apply_all(&[opened(1), leased(2, "att-1", 1)]);
    // 同一 Attempt 不能再次 lease。
    assert!(view.apply(&leased(3, "att-1", 2)).is_err());

    let bad_fence = Event::new(
        3,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-1".into(),
            fence: 9,
            status: AttemptOutcome::Completed,
            output: None,
            output_blob: None,
            output_preview: None,
            error: None,
            request_group: None,
            worker_context: None,
        }),
    );
    assert!(view.apply(&bad_fence).is_err());

    let ok = Event::new(
        3,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-1".into(),
            fence: 1,
            status: AttemptOutcome::Completed,
            output: None,
            output_blob: None,
            output_preview: None,
            error: None,
            request_group: None,
            worker_context: None,
        }),
    );
    view.apply(&ok).expect("finish");
    assert!(view.apply(&ok).is_err(), "终态 Attempt 不可重开");
}

#[test]
fn failed_attempt_waits_for_recovery_then_retries_with_next_ordinal() {
    let mut view = apply_all(&[opened(1), leased(2, "att-1", 1)]);
    let failed = Event::new(
        3,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-1".into(),
            fence: 1,
            status: AttemptOutcome::Failed,
            output: None,
            output_blob: None,
            output_preview: None,
            error: Some(crate::flow::run::RunError {
                class: "busy".into(),
                detail: "try later".into(),
            }),
            request_group: None,
            worker_context: None,
        }),
    );
    view.apply(&failed).expect("failed");
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Waiting);
    assert_eq!(view.attempts["att-1"].state, AttemptState::Failed);

    let wrong_ordinal = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptQueued(AttemptQueued {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-x".into(),
            ordinal: 3,
            cause: AttemptCause::Retry,
            input: None,
            input_blob: None,
            input_preview: None,
            worker_context: None,
            not_before_ms: None,
        }),
    );
    assert!(view.apply(&wrong_ordinal).is_err());

    let retry = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptQueued(AttemptQueued {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-2".into(),
            ordinal: 2,
            cause: AttemptCause::Retry,
            input: None,
            input_blob: None,
            input_preview: None,
            worker_context: None,
            not_before_ms: None,
        }),
    );
    view.apply(&retry).expect("retry queued");
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Queued);
    assert_eq!(view.attempts["att-2"].ordinal, 2);
}

#[test]
fn lease_loss_cancellation_and_workunit_close_are_terminal() {
    let mut view = apply_all(&[opened(1), leased(2, "att-1", 1)]);
    let lost = Event::new(
        3,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptLeaseLost(AttemptLeaseLost {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-1".into(),
            error: None,
        }),
    );
    view.apply(&lost).expect("lease lost");
    assert_eq!(view.attempts["att-1"].state, AttemptState::Failed);
    assert_eq!(
        view.attempts["att-1"].error.as_ref().expect("error").class,
        "lease_lost"
    );
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Waiting);

    let cancel = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::WorkUnitChanged(WorkUnitChanged {
            work_unit_id: "wu-1".into(),
            state: WorkUnitState::Cancelled,
            error: None,
            output: None,
        }),
    );
    view.apply(&cancel).expect("cancel unit");
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Cancelled);
    assert_eq!(view.attempts["att-1"].state, AttemptState::Failed);

    let reopen = Event::new(
        5,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptQueued(AttemptQueued {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-2".into(),
            ordinal: 2,
            cause: AttemptCause::Recovery,
            input: None,
            input_blob: None,
            input_preview: None,
            worker_context: None,
            not_before_ms: None,
        }),
    );
    assert!(view.apply(&reopen).is_err());
}

#[test]
fn cancel_requested_is_visible_on_attempt() {
    let mut view = apply_all(&[opened(1), leased(2, "att-1", 1)]);
    let cancel = Event::new(
        3,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptCancelRequested(AttemptCancelRequested {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-1".into(),
        }),
    );
    view.apply(&cancel).expect("cancel requested");
    assert!(view.attempts["att-1"].cancel_requested);
}

#[test]
fn request_group_can_be_opened_closed_and_closed_group_rejects_answers() {
    let mut view = apply_all(&[
        opened(1),
        leased(2, "att-1", 1),
        finished_needs_input(3, "att-1", 1),
    ]);
    let close = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::RequestGroupClosed(RequestGroupClosed {
            group_id: "g-1".into(),
            reason: "cancelled".into(),
        }),
    );
    view.apply(&close).expect("close");
    assert_eq!(view.request_groups["g-1"].state, RequestGroupState::Closed);
    assert_eq!(view.requests["r-1"].state, RequestState::Cancelled);
    assert_eq!(view.requests["r-2"].state, RequestState::Cancelled);
    let late = Event::new(
        5,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::RequestGroupResolved(RequestGroupResolved {
            group_id: "g-1".into(),
            submission_id: "late".into(),
            answers: BTreeMap::from([
                ("r-1".to_string(), json!("A")),
                ("r-2".to_string(), json!("迟到")),
            ]),
        }),
    );
    assert!(view.apply(&late).is_err());
}

#[test]
fn standalone_request_group_and_workunit_failure_are_projected() {
    let mut view = apply_all(&[opened(1)]);
    let opened_group = Event::new(
        2,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::RequestGroupOpened(RequestGroupOpened {
            work_unit_id: "wu-1".into(),
            attempt_id: None,
            group: RequestGroupSpec {
                id: "rec-1".into(),
                kind: RequestKind::Recovery,
                requests: vec![RequestSpec {
                    id: "r-rec".into(),
                    kind: RequestKind::Recovery,
                    title: "如何处理？".into(),
                    description: None,
                    schema: json!({"commands": ["retry", "fail"]}),
                    owner: None,
                    role: None,
                }],
                deadline_ms: None,
            },
        }),
    );
    view.apply(&opened_group).expect("recovery group");
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Waiting);
    assert_eq!(view.request_groups["rec-1"].state, RequestGroupState::Open);

    let failed = Event::new(
        3,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::WorkUnitChanged(WorkUnitChanged {
            work_unit_id: "wu-1".into(),
            state: WorkUnitState::Failed,
            error: Some(crate::flow::run::RunError {
                class: "operator_fail".into(),
                detail: "operator chose fail".into(),
            }),
            output: None,
        }),
    );
    view.apply(&failed).expect("fail unit");
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Failed);
    assert_eq!(
        view.work_units["wu-1"]
            .last_error
            .as_ref()
            .expect("error")
            .class,
        "operator_fail"
    );
}

#[test]
fn work_events_round_trip_their_json_schema() {
    for event in [
        opened(1),
        leased(2, "att-1", 1),
        finished_needs_input(3, "att-1", 1),
    ] {
        let value = serde_json::to_value(&event).expect("json");
        assert!(matches!(
            value["type"].as_str(),
            Some("workunit.opened" | "attempt.leased" | "attempt.finished")
        ));
        assert_eq!(
            serde_json::from_value::<Event>(value).expect("event"),
            event
        );
    }
}

#[test]
fn runlog_snapshot_keeps_work_view_and_continues_replay() {
    let dir = TempDir::new();
    let store = run_store(&dir, 1024 * 1024);
    let mut log = RunLog::create(&store, "run-1", queued(), 1).expect("create");
    log.append(EventKind::RunStarted, 1).expect("started");
    log.append(opened(0).kind, 1).expect("opened");
    log.append(leased(0, "att-1", 1).kind, 1).expect("leased");
    log.append(finished_needs_input(0, "att-1", 1).kind, 1)
        .expect("finished");
    let before = log.work().clone();
    assert_eq!(before.work_units["wu-1"].state, WorkUnitState::Waiting);
    let seq = log.snapshot(1).expect("snapshot");
    assert!(seq > 0);
    let read = store.read("run-1").expect("read snapshot");
    assert!(read
        .snapshot
        .as_ref()
        .expect("snapshot")
        .state
        .get("run")
        .is_some());
    assert!(read
        .snapshot
        .as_ref()
        .expect("snapshot")
        .state
        .get("work")
        .is_some());

    let mut reopened = RunLog::open(&store, "run-1").expect("reopen");
    assert_eq!(reopened.work(), &before);
    let resolved = Event::new(
        0,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::RequestGroupResolved(RequestGroupResolved {
            group_id: "g-1".into(),
            submission_id: "sub-1".into(),
            answers: BTreeMap::from([
                ("r-1".to_string(), json!("A")),
                ("r-2".to_string(), json!("补充")),
            ]),
        }),
    );
    reopened
        .append(resolved.kind, 1)
        .expect("resolve after snapshot");
    assert_eq!(
        reopened.work().request_groups["g-1"].state,
        RequestGroupState::Resolved
    );
    assert_eq!(
        crate::flow::runlog::replay_work(&store, "run-1").expect("replay work"),
        *reopened.work()
    );
}

#[test]
fn large_work_output_spills_to_blob_and_survives_snapshot() {
    let dir = TempDir::new();
    let store = run_store(&dir, 32);
    let mut log = RunLog::create(&store, "run-1", queued(), 1).expect("create");
    log.append(EventKind::RunStarted, 1).expect("started");
    log.append(opened(0).kind, 1).expect("opened");
    log.append(leased(0, "att-1", 1).kind, 1).expect("leased");
    let big = json!({"pad": "x".repeat(256)});
    log.append(
        EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-1".into(),
            fence: 1,
            status: AttemptOutcome::Completed,
            output: Some(big),
            output_blob: None,
            output_preview: None,
            error: None,
            request_group: None,
            worker_context: None,
        }),
        1,
    )
    .expect("finish");
    let blob = {
        let attempt = &log.work().attempts["att-1"];
        assert!(attempt.output.is_none());
        attempt.output_blob.clone().expect("output blob")
    };
    assert!(store.read_blob_value("run-1", &blob).is_ok());
    log.snapshot(1).expect("snapshot");
    assert_eq!(
        crate::flow::runlog::replay_work(&store, "run-1")
            .expect("replay")
            .attempts["att-1"]
            .output_blob
            .as_ref(),
        Some(&blob)
    );
    // WorkView live blob 必须计入 GC，不能被当成无引用删除。
    let _ = store.gc_run_blobs("run-1").expect("gc");
    assert!(store.read_blob_value("run-1", &blob).is_ok());
}

#[test]
fn workunit_changed_completed_requires_explicit_output_and_accepts_null() {
    let mut view = apply_all(&[
        opened(1),
        leased(2, "att-1", 1),
        Event::new(
            3,
            "2027-01-01T00:00:00Z".into(),
            "run-1".into(),
            EventKind::AttemptLeaseLost(AttemptLeaseLost {
                work_unit_id: "wu-1".into(),
                attempt_id: "att-1".into(),
                error: None,
            }),
        ),
    ]);
    let missing = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::WorkUnitChanged(WorkUnitChanged {
            work_unit_id: "wu-1".into(),
            state: WorkUnitState::Completed,
            error: None,
            output: None,
        }),
    );
    assert!(view.apply(&missing).is_err());
    let completed = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::WorkUnitChanged(WorkUnitChanged {
            work_unit_id: "wu-1".into(),
            state: WorkUnitState::Completed,
            error: None,
            output: Some(WorkOutput {
                value: serde_json::Value::Null,
                blob: None,
                preview: None,
            }),
        }),
    );
    view.apply(&completed).expect("explicit null output");
    assert_eq!(view.work_units["wu-1"].state, WorkUnitState::Completed);
    assert_eq!(
        view.work_units["wu-1"]
            .output
            .as_ref()
            .expect("output")
            .value,
        serde_json::Value::Null
    );
    assert!(view.work_units["wu-1"].last_error.is_none());
}

#[test]
fn attempt_queued_keeps_its_retry_backoff_instant() {
    let finished = Event::new(
        3,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-1".into(),
            fence: 1,
            status: AttemptOutcome::Failed,
            output: None,
            output_blob: None,
            output_preview: None,
            error: None,
            request_group: None,
            worker_context: None,
        }),
    );
    let queued = Event::new(
        4,
        "2027-01-01T00:00:00Z".into(),
        "run-1".into(),
        EventKind::AttemptQueued(AttemptQueued {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-2".into(),
            ordinal: 2,
            cause: AttemptCause::Retry,
            input: None,
            input_blob: None,
            input_preview: None,
            worker_context: None,
            not_before_ms: Some(5_000),
        }),
    );
    let view = apply_all(&[opened(1), leased(2, "att-1", 1), finished, queued]);
    assert_eq!(view.attempts["att-2"].not_before_ms, Some(5_000));
}

#[test]
fn completed_workunit_output_spills_to_blob() {
    let dir = TempDir::new();
    let store = run_store(&dir, 32);
    let mut log = RunLog::create(&store, "run-1", queued(), 1).expect("create");
    log.append(EventKind::RunStarted, 1).expect("started");
    log.append(opened(0).kind, 1).expect("opened");
    log.append(leased(0, "att-1", 1).kind, 1).expect("leased");
    log.append(
        EventKind::AttemptLeaseLost(AttemptLeaseLost {
            work_unit_id: "wu-1".into(),
            attempt_id: "att-1".into(),
            error: None,
        }),
        1,
    )
    .expect("lost");
    let big = json!({"pad": "x".repeat(256)});
    log.append(
        EventKind::WorkUnitChanged(WorkUnitChanged {
            work_unit_id: "wu-1".into(),
            state: WorkUnitState::Completed,
            error: None,
            output: Some(WorkOutput {
                value: big.clone(),
                blob: None,
                preview: None,
            }),
        }),
        1,
    )
    .expect("completed");
    let output = log.work().work_units["wu-1"]
        .output
        .clone()
        .expect("output");
    let blob = output.blob.clone().expect("output blob");
    assert!(output.value.is_null());
    assert_eq!(store.read_blob_value("run-1", &blob).expect("blob"), big);
    let _ = store.gc_run_blobs("run-1").expect("gc");
    assert!(
        store.read_blob_value("run-1", &blob).is_ok(),
        "WorkUnit 输出 blob 必须计入 GC"
    );
    log.snapshot(1).expect("snapshot");
    assert_eq!(
        crate::flow::runlog::replay_work(&store, "run-1")
            .expect("replay")
            .work_units["wu-1"]
            .output
            .as_ref()
            .and_then(|output| output.blob.clone()),
        Some(blob)
    );
}
