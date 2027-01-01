use std::collections::BTreeMap;

use serde_json::json;

use super::*;
use crate::flow::binding::ResolvedBinding;
use crate::flow::doc::Effect;
use crate::flow::event::{EventKind, RunQueued};
use crate::flow::journal::JournalConfig;
use crate::flow::work::{
    AttemptCause, AttemptState, RequestGroupState, RequestKind, WorkPolicy, WorkUnitState,
};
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
    seed_with(
        store,
        run_id,
        provider,
        node,
        Effect::Write,
        false,
        WorkPolicy::default(),
    );
}

fn seed_with(
    store: &JournalStore,
    run_id: &str,
    provider: &str,
    node: &str,
    effect: Effect,
    idempotent: bool,
    policy: WorkPolicy,
) {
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
                effect,
                idempotent,
                stream: false,
            },
            policy,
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

fn finish_with(
    runtime: &mut WorkerRuntime,
    plugin: &str,
    session: &str,
    grant: &Value,
    status: &str,
    output: Option<Value>,
    error: Option<Value>,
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
    runtime.command(&principal(plugin), "worker.finish", &arguments, now_ms)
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
fn an_expired_lease_becomes_lease_lost_and_a_retried_attempt_gets_a_higher_fence() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed_with(
        &store,
        "run-1",
        "worker-a",
        "impl",
        Effect::Read,
        true,
        WorkPolicy {
            retry_attempts: 1,
            ..WorkPolicy::default()
        },
    );
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(1));
    let first = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    let first_fence = first[0]["fence"].as_u64().unwrap();
    let expired_at = 1_000 + DEFAULT_LEASE_MS + 1;
    // 下一次控制调用会先结算过期租约；读绑定在预算内自动排队并领取新 Attempt。
    let second = claim(&mut runtime, "worker-a", &session, "claim-2", expired_at);
    assert_eq!(second.len(), 1);
    let view = replay_work(&store, "run-1").expect("work view");
    assert_eq!(view.attempts["att-run-1-1"].state, AttemptState::Failed);
    assert_eq!(view.attempts.len(), 2);
    assert_eq!(
        view.latest_attempt("wu-run-1")
            .expect("retry attempt")
            .cause,
        AttemptCause::Retry
    );
    assert_eq!(
        second[0]["attempt_id"],
        view.latest_attempt("wu-run-1").unwrap().id
    );
    assert!(second[0]["fence"].as_u64().unwrap() > first_fence);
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
fn a_retry_safe_failure_retries_within_the_fixed_budget_and_then_stops() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed_with(
        &store,
        "run-1",
        "worker-a",
        "impl",
        Effect::Read,
        true,
        WorkPolicy {
            retry_attempts: 1,
            ..WorkPolicy::default()
        },
    );
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(2));
    let first = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    let failed = finish_with(
        &mut runtime,
        "worker-a",
        &session,
        &first[0],
        "failed",
        None,
        Some(json!({"class": "boom", "detail": "first"})),
        1_002,
    )
    .expect("first failed");
    assert_eq!(failed["accepted"], true);
    let view = replay_work(&store, "run-1").expect("work");
    assert_eq!(view.attempts["att-run-1-1"].state, AttemptState::Failed);
    assert_eq!(view.attempts.len(), 2);
    let retry = view.latest_attempt("wu-run-1").expect("retry");
    assert_eq!(retry.ordinal, 2);
    assert_eq!(retry.state, AttemptState::Queued);
    assert_eq!(retry.cause, AttemptCause::Retry);
    assert_eq!(view.work_units["wu-run-1"].state, WorkUnitState::Queued);

    let second = claim(&mut runtime, "worker-a", &session, "claim-2", 1_003);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0]["attempt_id"], retry.id);
    assert_eq!(second[0]["input"], json!({"run": "run-1"}));
    assert!(second[0]["fence"].as_u64().unwrap() > first[0]["fence"].as_u64().unwrap());
    finish_with(
        &mut runtime,
        "worker-a",
        &session,
        &second[0],
        "failed",
        None,
        Some(json!({"class": "boom", "detail": "second"})),
        1_004,
    )
    .expect("second failed");
    let view = replay_work(&store, "run-1").expect("work");
    assert_eq!(view.attempts.len(), 2, "预算用尽后不再创建 Attempt");
    assert_eq!(view.work_units["wu-run-1"].state, WorkUnitState::Failed);
    assert_eq!(
        view.work_units["wu-run-1"]
            .last_error
            .as_ref()
            .expect("last error")
            .class,
        "boom"
    );
    assert!(claim(&mut runtime, "worker-a", &session, "claim-3", 1_005).is_empty());
}

#[test]
fn an_idempotent_write_failure_is_retry_safe() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed_with(
        &store,
        "run-1",
        "worker-a",
        "impl",
        Effect::Write,
        true,
        WorkPolicy {
            retry_attempts: 1,
            ..WorkPolicy::default()
        },
    );
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(1));
    let first = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    finish_with(
        &mut runtime,
        "worker-a",
        &session,
        &first[0],
        "failed",
        None,
        Some(json!({"class": "transient", "detail": "idempotent"})),
        1_002,
    )
    .expect("failed");
    let view = replay_work(&store, "run-1").expect("work");
    assert_eq!(view.attempts.len(), 2);
    assert_eq!(
        view.latest_attempt("wu-run-1").unwrap().cause,
        AttemptCause::Retry
    );
    let second = claim(&mut runtime, "worker-a", &session, "claim-2", 1_003);
    assert_eq!(second.len(), 1);
    assert_eq!(
        second[0]["attempt_id"],
        view.latest_attempt("wu-run-1").unwrap().id
    );
}

#[test]
fn a_retry_backoff_delays_claim_without_dropping_the_attempt() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed_with(
        &store,
        "run-1",
        "worker-a",
        "impl",
        Effect::Read,
        true,
        WorkPolicy {
            retry_attempts: 1,
            retry_backoff_ms: 5_000,
            ..WorkPolicy::default()
        },
    );
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(1));
    let first = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    finish_with(
        &mut runtime,
        "worker-a",
        &session,
        &first[0],
        "failed",
        None,
        Some(json!({"class": "boom", "detail": "wait"})),
        1_002,
    )
    .expect("failed");
    let view = replay_work(&store, "run-1").expect("work");
    assert_eq!(
        view.latest_attempt("wu-run-1")
            .expect("retry")
            .not_before_ms,
        Some(6_002)
    );
    let early = runtime
        .command(
            &principal("worker-a"),
            "worker.claim",
            &json!({"session_id": session, "request_id": "claim-2", "max": 16}),
            1_100,
        )
        .expect("claim early");
    assert!(early["grants"].as_array().expect("grants").is_empty());
    assert_eq!(early["retry_after_ms"], 4_902);
    let due = claim(&mut runtime, "worker-a", &session, "claim-3", 6_002);
    assert_eq!(due.len(), 1);
    assert_eq!(
        due[0]["attempt_id"],
        view.latest_attempt("wu-run-1").unwrap().id
    );
}

#[test]
fn a_non_idempotent_failure_opens_recovery_instead_of_retrying() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-1", "worker-a", "impl");
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(1));
    let first = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    let failed = finish_with(
        &mut runtime,
        "worker-a",
        &session,
        &first[0],
        "failed",
        None,
        Some(json!({"class": "worker_failed", "detail": "unknown result"})),
        1_002,
    )
    .expect("failed");
    assert_eq!(failed["accepted"], true);
    let view = replay_work(&store, "run-1").expect("work");
    assert_eq!(view.attempts.len(), 1, "非幂等写不自动重跑");
    assert_eq!(view.work_units["wu-run-1"].state, WorkUnitState::Waiting);
    let group = view.request_groups.values().next().expect("recovery group");
    assert_eq!(group.kind, RequestKind::Recovery);
    assert_eq!(group.state, RequestGroupState::Open);
    assert_eq!(group.requests.len(), 1);
    let request = &view.requests[&group.requests[0]];
    assert_eq!(request.kind, RequestKind::Recovery);
    assert_eq!(
        request.schema["properties"]["command"]["enum"],
        json!(["retry", "fail", "mark_success", "cancel"])
    );
    assert!(claim(&mut runtime, "worker-a", &session, "claim-2", 1_003).is_empty());
}

#[test]
fn lease_expiry_and_timeout_route_non_idempotent_work_to_recovery() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-expired", "worker-a", "impl");
    seed_with(
        &store,
        "run-timeout",
        "worker-a",
        "impl",
        Effect::Write,
        false,
        WorkPolicy {
            timeout_secs: Some(1),
            ..WorkPolicy::default()
        },
    );
    let mut runtime = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut runtime, "worker-a", Some(2));
    let grants = claim(&mut runtime, "worker-a", &session, "claim-1", 1_000);
    assert_eq!(grants.len(), 2);
    runtime
        .expire_leases(1_000 + DEFAULT_LEASE_MS + 1)
        .expect("expire");
    let expired = replay_work(&store, "run-expired").expect("work");
    assert_eq!(expired.attempts.len(), 1);
    assert_eq!(
        expired.attempts["att-run-expired-1"]
            .error
            .as_ref()
            .expect("lease lost")
            .class,
        "lease_lost"
    );
    assert!(expired
        .request_groups
        .values()
        .any(|group| group.kind == RequestKind::Recovery));
    let timed_out = replay_work(&store, "run-timeout").expect("work");
    let attempt = timed_out.latest_attempt("wu-run-timeout").expect("attempt");
    assert_eq!(attempt.state, AttemptState::Failed);
    assert_eq!(attempt.error.as_ref().expect("timeout").class, "timeout");
    assert!(timed_out
        .request_groups
        .values()
        .any(|group| group.kind == RequestKind::Recovery));
    assert!(claim(&mut runtime, "worker-a", &session, "claim-2", 200_000).is_empty());
}

#[test]
fn restart_records_lease_lost_once_and_retries_read_work() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed_with(
        &store,
        "run-1",
        "worker-a",
        "impl",
        Effect::Read,
        true,
        WorkPolicy {
            retry_attempts: 1,
            ..WorkPolicy::default()
        },
    );
    let mut before = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut before, "worker-a", Some(1));
    let grants = claim(&mut before, "worker-a", &session, "claim-1", 1_000);
    drop(before);

    let mut after = WorkerRuntime::new(store.clone(), BTreeMap::new());
    assert_eq!(after.recover_leases(2_000).expect("recover"), 1);
    assert_eq!(
        after.recover_leases(3_000).expect("recover again"),
        0,
        "lease_lost 只记录一次"
    );
    let view = replay_work(&store, "run-1").expect("work");
    assert_eq!(view.attempts["att-run-1-1"].state, AttemptState::Failed);
    assert_eq!(view.attempts.len(), 2);
    assert_eq!(
        view.latest_attempt("wu-run-1").unwrap().cause,
        AttemptCause::Retry
    );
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
            2_100,
        )
        .is_err());
    let new_session = register(&mut after, "worker-a", Some(1));
    let retried = claim(&mut after, "worker-a", &new_session, "claim-2", 2_200);
    assert_eq!(retried.len(), 1);
    assert_eq!(
        retried[0]["attempt_id"],
        view.latest_attempt("wu-run-1").unwrap().id
    );
    assert!(retried[0]["fence"].as_u64().unwrap() > grants[0]["fence"].as_u64().unwrap());
}

#[test]
fn restart_opens_recovery_for_a_write_lease_without_auto_retry() {
    let dir = TempDir::new();
    let store = store(&dir);
    seed(&store, "run-1", "worker-a", "impl");
    let mut before = WorkerRuntime::new(store.clone(), BTreeMap::new());
    let session = register(&mut before, "worker-a", Some(1));
    let grants = claim(&mut before, "worker-a", &session, "claim-1", 1_000);
    drop(before);

    let mut after = WorkerRuntime::new(store.clone(), BTreeMap::new());
    assert_eq!(after.recover_leases(2_000).expect("recover"), 1);
    let view = replay_work(&store, "run-1").expect("work");
    assert_eq!(view.attempts.len(), 1);
    assert_eq!(
        view.attempts["att-run-1-1"]
            .error
            .as_ref()
            .expect("lease lost")
            .class,
        "lease_lost"
    );
    assert!(
        view.request_groups
            .values()
            .any(|group| group.kind == RequestKind::Recovery
                && group.state == RequestGroupState::Open)
    );
    let new_session = register(&mut after, "worker-a", Some(1));
    assert!(claim(&mut after, "worker-a", &new_session, "claim-2", 2_100).is_empty());
    assert!(after
        .command(
            &principal("worker-a"),
            "worker.finish",
            &json!({
                "session_id": session,
                "attempt_id": grants[0]["attempt_id"],
                "lease_id": grants[0]["lease_id"],
                "fence": grants[0]["fence"],
                "status": "completed",
            }),
            2_200,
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
fn worker_finish_only_accepts_question_approval_or_gate_groups_with_needs_input() {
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
    let mut gate_on_completed = base.clone();
    gate_on_completed["status"] = json!("completed");
    gate_on_completed["request_group"] = json!({
        "id": "g-gate-completed",
        "kind": "gate",
        "requests": [{"id": "gate-completed", "kind": "gate", "title": "确认？"}]
    });
    assert!(runtime
        .command(
            &principal("worker-a"),
            "worker.finish",
            &gate_on_completed,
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
    let mut recovery_group = base.clone();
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
    let mut mixed_group = base.clone();
    mixed_group["status"] = json!("needs_input");
    mixed_group["request_group"] = json!({
        "id": "g-mixed",
        "kind": "gate",
        "requests": [{"id": "r-mixed", "kind": "recovery", "title": "retry?"}]
    });
    assert!(runtime
        .command(&principal("worker-a"), "worker.finish", &mixed_group, 1_000,)
        .is_err());
    let mut wrong_group = base.clone();
    wrong_group["status"] = json!("needs_input");
    wrong_group["request_group"] = json!({
        "id": "g-wrong-group",
        "kind": "recovery",
        "requests": [{"id": "g-wrong-group-request", "kind": "gate", "title": "确认？"}]
    });
    assert!(runtime
        .command(
            &principal("worker-a"),
            "worker.finish",
            &wrong_group,
            1_000,
        )
        .is_err());
    let mut unknown_group = base;
    unknown_group["status"] = json!("needs_input");
    unknown_group["request_group"] = json!({
        "id": "g-unknown",
        "kind": "mystery",
        "requests": [{"id": "u-1", "kind": "mystery", "title": "?"}]
    });
    assert!(runtime
        .command(
            &principal("worker-a"),
            "worker.finish",
            &unknown_group,
            1_000,
        )
        .is_err());
    let work = replay_work(&store, "run-1").expect("work");
    assert_eq!(work.request_groups.len(), 0);
    assert_eq!(work.attempts["att-run-1-1"].state, AttemptState::Leased);
}

#[test]
fn needs_input_finish_persists_a_gate_request_group() {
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
                    "id": "gate-group-1",
                    "kind": "gate",
                    "requests": [{
                        "id": "gate-1",
                        "kind": "gate",
                        "title": "G1 需求与规格确认",
                        "schema": {
                            "type": "object",
                            "required": ["decision"],
                            "properties": {
                                "decision": {"type": "string", "enum": ["approve", "rework"]},
                                "feedback": {"type": "string"}
                            }
                        }
                    }]
                }
            }),
            1_000,
        )
        .expect("gate needs_input");
    let view = replay_work(&store, "run-1").expect("work view");
    assert_eq!(view.work_units["wu-run-1"].state, WorkUnitState::Waiting);
    assert_eq!(view.attempts["att-run-1-1"].state, AttemptState::NeedsInput);
    assert_eq!(
        view.request_groups["gate-group-1"].state,
        crate::flow::work::RequestGroupState::Open
    );
    assert_eq!(
        view.requests["gate-1"].kind,
        crate::flow::work::RequestKind::Gate
    );
    assert_eq!(
        view.requests["gate-1"].state,
        crate::flow::work::RequestState::Pending
    );
}

#[test]
fn worker_control_is_not_registered_as_a_management_tool() {
    assert!(crate::wire::control::management::all().all(|tool| !tool.name.contains("worker")));
    assert!(crate::wire::control::management::named("svcd.flow_worker_register").is_none());
}
