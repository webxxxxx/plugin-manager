use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::flow::binding::ResolvedBinding;
use crate::flow::doc::Effect;
use crate::flow::event::{EventKind, RunQueued};
use crate::flow::journal::JournalConfig;
use crate::flow::work::{AttemptState, WorkUnitState};
use crate::platform::test_support::TempDir;

fn store(dir: &TempDir) -> JournalStore {
    JournalStore::new(dir.path(), JournalConfig::default())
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

fn seed(store: &JournalStore, run_id: &str, provider: &str, node: &str) {
    let mut log = RunLog::create(store, run_id, queued(), 100).expect("create");
    log.append(EventKind::RunStarted, 100).expect("started");
    log.append(
        EventKind::WorkUnitOpened(crate::flow::event::WorkUnitOpened {
            work_unit_id: format!("wu-{run_id}"),
            parent_id: run_id.into(),
            creation_key: format!("{run_id}/{node}"),
            node: node.into(),
            uses: "demo@1".into(),
            revision: "sha256:rev".into(),
            binding: ResolvedBinding {
                provider: provider.into(),
                version: "1.0.0".into(),
                effect: Effect::Write,
                idempotent: false,
                stream: false,
            },
            policy: crate::flow::work::WorkPolicy::default(),
            input: Some(json!({"run": run_id})),
            input_blob: None,
            input_preview: None,
            worker_context: Some(json!({"session": format!("s-{run_id}")})),
            attempt_id: format!("att-{run_id}-1"),
        }),
        100,
    )
    .expect("workunit");
    log.commit().expect("commit");
}

fn principal(plugin: &str) -> Principal {
    Principal::Plugin(plugin.into())
}

fn register(runtime: &mut WorkerRuntime, plugin: &str, capacity: Option<usize>) -> String {
    let value = runtime
        .command(
            &principal(plugin),
            "worker.register",
            &json!({"provider": plugin, "capacity": capacity}),
            1_000,
        )
        .expect("register");
    value["session_id"]
        .as_str()
        .expect("session_id")
        .to_string()
}

fn claim(
    runtime: &mut WorkerRuntime,
    plugin: &str,
    session: &str,
    request_id: &str,
    now_ms: u64,
) -> Vec<Value> {
    runtime
        .command(
            &principal(plugin),
            "worker.claim",
            &json!({"session_id": session, "request_id": request_id, "max": 16}),
            now_ms,
        )
        .expect("claim")["grants"]
        .as_array()
        .expect("grants")
        .clone()
}

fn finish(
    runtime: &mut WorkerRuntime,
    plugin: &str,
    session: &str,
    grant: &Value,
    now_ms: u64,
) -> Result<Value, ProblemError> {
    runtime.command(
        &principal(plugin),
        "worker.finish",
        &json!({
            "session_id": session,
            "attempt_id": grant["attempt_id"],
            "lease_id": grant["lease_id"],
            "fence": grant["fence"],
            "status": "completed",
            "output": {"done": true},
        }),
        now_ms,
    )
}

#[test]
fn registration_rejects_another_plugins_provider_and_claims_are_isolated() {
    let dir = TempDir::new();
    let store = store(&dir);
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let bad = runtime.command(
        &principal("worker-a"),
        "worker.register",
        &json!({"provider": "worker-b"}),
        1_000,
    );
    assert!(bad.is_err());

    seed(&store, "run-b", "worker-b", "impl");
    let session_a = register(&mut runtime, "worker-a", Some(2));
    assert!(claim(&mut runtime, "worker-a", &session_a, "c-a", 1_000).is_empty());
    let session_b = register(&mut runtime, "worker-b", Some(2));
    let grants = claim(&mut runtime, "worker-b", &session_b, "c-b", 1_000);
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["provider"], "worker-b");

    let wrong_plugin = runtime.command(
        &principal("worker-a"),
        "worker.heartbeat",
        &json!({"session_id": session_b, "leases": []}),
        1_000,
    );
    assert!(wrong_plugin.is_err());
}

#[test]
fn four_attempts_are_leased_then_a_fifth_waits_for_capacity() {
    let dir = TempDir::new();
    let store = store(&dir);
    for index in 1..=5 {
        seed(&store, &format!("run-{index}"), "worker-a", "impl");
    }
    let slots = BTreeMap::from([("worker-a".to_string(), 4)]);
    let mut runtime = WorkerRuntime::new(store.clone(), slots);
    let session = register(&mut runtime, "worker-a", Some(4));

    let first = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    assert_eq!(first.len(), 4);
    assert_eq!(
        stock_leases(&runtime, "worker-a"),
        4,
        "4 个并发 Attempt 应占用 4 个 provider 槽"
    );
    assert!(claim(&mut runtime, "worker-a", &session, "claim-2", 1_000).is_empty());

    finish(&mut runtime, "worker-a", &session, &first[0], 1_000).expect("finish");
    let second = claim(&mut runtime, "worker-a", &session, "claim-3", 1_000);
    assert_eq!(second.len(), 1, "释放一个槽后第五个 Attempt 才能被领取");
}

#[test]
fn two_worker_sessions_share_the_provider_slot_limit() {
    let dir = TempDir::new();
    let store = store(&dir);
    for index in 1..=3 {
        seed(&store, &format!("run-{index}"), "worker-a", "impl");
    }
    let slots = BTreeMap::from([("worker-a".to_string(), 2)]);
    let mut runtime = WorkerRuntime::new(store.clone(), slots);
    let session_a = register(&mut runtime, "worker-a", Some(2));
    let session_b = register(&mut runtime, "worker-a", Some(2));
    let first = claim(&mut runtime, "worker-a", &session_a, "claim-a", 1_000);
    assert_eq!(first.len(), 2);
    assert!(claim(&mut runtime, "worker-a", &session_b, "claim-b", 1_000).is_empty());
    finish(&mut runtime, "worker-a", &session_a, &first[0], 1_000).expect("finish");
    let second = claim(&mut runtime, "worker-a", &session_b, "claim-b2", 1_000);
    assert_eq!(second.len(), 1, "两个 session 共享同一个 provider 槽上限");
}

fn stock_leases(runtime: &WorkerRuntime, provider: &str) -> usize {
    runtime
        .leases
        .values()
        .filter(|lease| lease.provider == provider)
        .count()
}

#[test]
fn duplicate_claim_returns_same_grants_and_duplicate_finish_is_idempotent() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-1", "worker-a", "impl");
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(2));

    let first = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    assert_eq!(first.len(), 1);
    let again = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    assert_eq!(again, first, "重复 claim 不产生第二个 lease/fence");
    assert_eq!(stock_leases(&runtime, "worker-a"), 1);

    let bad_fence = runtime.command(
        &principal("worker-a"),
        "worker.finish",
        &json!({
            "session_id": session,
            "attempt_id": first[0]["attempt_id"],
            "lease_id": first[0]["lease_id"],
            "fence": first[0]["fence"].as_u64().unwrap() + 1,
            "status": "completed",
        }),
        1_000,
    );
    assert!(bad_fence.is_err());

    let done = finish(&mut runtime, "worker-a", &session, &first[0], 1_000).expect("finish");
    assert_eq!(done["accepted"], true);
    let duplicate =
        finish(&mut runtime, "worker-a", &session, &first[0], 1_001).expect("duplicate");
    assert_eq!(duplicate, done);
    assert_eq!(stock_leases(&runtime, "worker-a"), 0);

    let different = runtime.command(
        &principal("worker-a"),
        "worker.finish",
        &json!({
            "session_id": session,
            "attempt_id": first[0]["attempt_id"],
            "lease_id": first[0]["lease_id"],
            "fence": first[0]["fence"],
            "status": "completed",
            "output": {"different": true},
        }),
        1_002,
    );
    assert!(different.is_err());
    let view = replay_work(&store, "run-1").expect("work view");
    assert_eq!(view.work_units["wu-run-1"].state, WorkUnitState::Completed);
    assert_eq!(view.attempts["att-run-1-1"].state, AttemptState::Completed);
}

#[test]
fn heartbeat_extends_the_lease_without_writing_the_journal() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-1", "worker-a", "impl");
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(1));
    let grants = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    let before_seq = store.read("run-1").expect("journal").next_seq;

    let extended = runtime
        .command(
            &principal("worker-a"),
            "worker.heartbeat",
            &json!({
                "session_id": session,
                "leases": [{
                    "attempt_id": grants[0]["attempt_id"],
                    "lease_id": grants[0]["lease_id"],
                    "fence": grants[0]["fence"],
                }],
            }),
            5_000,
        )
        .expect("heartbeat");
    assert_eq!(extended["leases"][0]["cancel_requested"], false);
    assert!(
        extended["leases"][0]["lease_expires_at_ms"]
            .as_u64()
            .unwrap()
            > grants[0]["lease_expires_at_ms"].as_u64().unwrap()
    );
    let after_seq = store.read("run-1").expect("journal").next_seq;
    assert_eq!(before_seq, after_seq, "heartbeat 不写 journal");

    let stale = runtime.command(
        &principal("worker-a"),
        "worker.heartbeat",
        &json!({
            "session_id": session,
            "leases": [{
                "attempt_id": grants[0]["attempt_id"],
                "lease_id": grants[0]["lease_id"],
                "fence": 999,
            }],
        }),
        5_000,
    );
    assert!(stale.is_err());
}

#[test]
fn an_expired_lease_becomes_lease_lost_and_a_new_attempt_gets_a_higher_fence() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-1", "worker-a", "impl");
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(1));
    let first = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    let first_fence = first[0]["fence"].as_u64().unwrap();
    let expired_at = 1_000 + DEFAULT_LEASE_MS + 1;
    // 下一次控制调用会先结算过期租约；此时还没有新 Attempt。
    assert!(claim(&mut runtime, "worker-a", &session, "claim-2", expired_at).is_empty());
    let view = replay_work(&store, "run-1").expect("work view");
    assert_eq!(view.attempts["att-run-1-1"].state, AttemptState::Failed);
    assert_eq!(view.work_units["wu-run-1"].state, WorkUnitState::Waiting);

    let mut log = RunLog::open(&store, "run-1").expect("open");
    log.append(
        EventKind::AttemptQueued(crate::flow::event::AttemptQueued {
            work_unit_id: "wu-run-1".into(),
            attempt_id: "att-run-1-2".into(),
            ordinal: 2,
            cause: crate::flow::work::AttemptCause::Retry,
            input: None,
            input_blob: None,
            input_preview: None,
            worker_context: None,
        }),
        expired_at,
    )
    .expect("retry queued");
    log.commit().expect("commit");

    let second = claim(&mut runtime, "worker-a", &session, "claim-3", expired_at);
    assert_eq!(second.len(), 1);
    assert!(second[0]["fence"].as_u64().unwrap() > first_fence);
    assert_eq!(second[0]["attempt_id"], "att-run-1-2");
    assert!(runtime
        .command(
            &principal("worker-a"),
            "worker.finish",
            &json!({
                "session_id": session,
                "attempt_id": first[0]["attempt_id"],
                "lease_id": first[0]["lease_id"],
                "fence": first[0]["fence"],
                "status": "completed",
            }),
            expired_at,
        )
        .is_err());
}

#[test]
fn daemon_restart_invalidates_sessions_and_records_lease_lost() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-1", "worker-a", "impl");
    let mut before = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut before, "worker-a", Some(1));
    let grants = claim(&mut before, "worker-a", &session, "claim-1", 1_000);
    assert_eq!(grants.len(), 1);
    drop(before);

    let mut after = WorkerRuntime::new(store.clone(), BTreeMap::new());
    assert_eq!(after.recover_leases(2_000).expect("recover"), 1);
    assert!(after
        .command(
            &principal("worker-a"),
            "worker.heartbeat",
            &json!({
                "session_id": session,
                "leases": [{
                    "attempt_id": grants[0]["attempt_id"],
                    "lease_id": grants[0]["lease_id"],
                    "fence": grants[0]["fence"],
                }],
            }),
            2_000,
        )
        .is_err());
    let view = replay_work(&store, "run-1").expect("work view");
    assert_eq!(view.attempts["att-run-1-1"].state, AttemptState::Failed);
    assert_eq!(
        view.attempts["att-run-1-1"].error.as_ref().unwrap().class,
        "lease_lost"
    );
    assert_eq!(view.work_units["wu-run-1"].state, WorkUnitState::Waiting);
}

#[test]
fn needs_input_finish_persists_a_pending_request_group() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-1", "worker-a", "impl");
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(1));
    let grants = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    runtime
        .command(
            &principal("worker-a"),
            "worker.finish",
            &json!({
                "session_id": session,
                "attempt_id": grants[0]["attempt_id"],
                "lease_id": grants[0]["lease_id"],
                "fence": grants[0]["fence"],
                "status": "needs_input",
                "request_group": {
                    "id": "group-1",
                    "kind": "question",
                    "requests": [{
                        "id": "req-1",
                        "kind": "question",
                        "title": "继续吗？",
                        "schema": {"kind": "single", "options": ["yes", "no"]}
                    }]
                }
            }),
            1_000,
        )
        .expect("needs_input");
    let view = replay_work(&store, "run-1").expect("work view");
    assert_eq!(view.work_units["wu-run-1"].state, WorkUnitState::Waiting);
    assert_eq!(view.attempts["att-run-1-1"].state, AttemptState::NeedsInput);
    assert_eq!(
        view.request_groups["group-1"].state,
        crate::flow::work::RequestGroupState::Open
    );
    assert_eq!(
        view.requests["req-1"].state,
        crate::flow::work::RequestState::Pending
    );
}

#[test]
fn worker_finish_only_accepts_question_or_approval_groups_with_needs_input() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-1", "worker-a", "impl");
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(1));
    let grants = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    let base = json!({
        "session_id": session,
        "attempt_id": grants[0]["attempt_id"],
        "lease_id": grants[0]["lease_id"],
        "fence": grants[0]["fence"],
    });
    let mut completed_with_group = base.clone();
    completed_with_group["status"] = json!("completed");
    completed_with_group["request_group"] = json!({
        "id": "g-1",
        "kind": "question",
        "requests": [{"id": "q-1", "kind": "question", "title": "?"}]
    });
    assert!(runtime
        .command(
            &principal("worker-a"),
            "worker.finish",
            &completed_with_group,
            1_000,
        )
        .is_err());
    let mut missing_group = base.clone();
    missing_group["status"] = json!("needs_input");
    assert!(runtime
        .command(
            &principal("worker-a"),
            "worker.finish",
            &missing_group,
            1_000,
        )
        .is_err());
    let mut recovery_group = base;
    recovery_group["status"] = json!("needs_input");
    recovery_group["request_group"] = json!({
        "id": "g-2",
        "kind": "recovery",
        "requests": [{"id": "r-1", "kind": "recovery", "title": "retry?"}]
    });
    assert!(runtime
        .command(
            &principal("worker-a"),
            "worker.finish",
            &recovery_group,
            1_000,
        )
        .is_err());
    let work = replay_work(&store, "run-1").expect("work");
    assert_eq!(work.request_groups.len(), 0);
    assert_eq!(work.attempts["att-run-1-1"].state, AttemptState::Leased);
}

#[test]
fn worker_control_is_not_registered_as_a_management_tool() {
    assert!(crate::wire::control::management::all().all(|tool| !tool.name.contains("worker")));
    assert!(crate::wire::control::management::named("svcd.flow_worker_register").is_none());
}
