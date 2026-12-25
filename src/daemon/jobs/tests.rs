//! 调用作业表的单元测试（从 `jobs.rs` 拆出，保持文件预算）。

use super::store::{index_file, index_has, legacy_file, result_file, INTERNAL_RESULT_GRACE_MS};
use super::*;
use crate::kernel::contract::Reply;
use crate::kernel::job::JobOwner;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

fn test_paths(name: &str) -> Arc<Paths> {
    let root = crate::platform::test_support::temp_dir().join(format!(
        "svcd-jobs-{}-{}-{}",
        name,
        std::process::id(),
        wall_ms()
    ));
    Arc::new(Paths::under(&root))
}

fn job_spec(owner: JobOwner, persist: bool) -> JobSpec {
    JobSpec {
        owner,
        service: "demo".into(),
        capability: "echo".into(),
        purpose: None,
        timeout: Duration::from_secs(30),
        persist,
        projector: JobProjector::Builtin,
    }
}

fn internal_job_spec(owner: JobOwner, persist: bool, purpose: &str) -> JobSpec {
    JobSpec {
        purpose: Some(purpose.into()),
        ..job_spec(owner, persist)
    }
}

#[test]
fn a_sync_job_records_completion_and_calls_the_original_sink() {
    let jobs = CallJobs::new(test_paths("sync"), Duration::from_secs(3600), 128);
    let (tx, rx) = mpsc::channel();
    let sink: ReplySink = Box::new(move |outcome| {
        let _ = tx.send(outcome);
    });
    let handle = jobs.start_sync(job_spec(JobOwner::Operator, false), sink);
    let done = jobs.track(&handle.id);
    done(Ok(Reply::Value(serde_json::json!({"ok": true}))));
    let outcome = rx.recv_timeout(Duration::from_secs(1)).expect("sync sink");
    assert!(outcome.is_ok());
    let view = jobs
        .get(&JobOwner::Operator, &handle.id)
        .expect("the job is visible");
    assert_eq!(view.state, JobState::Completed);
    assert!(view.result.is_none(), "同步结果交付后不能常驻 job 表");
    assert!(!index_file(&jobs.inner.paths).exists());
    assert!(!result_file(&jobs.inner.paths, &handle.id).exists());
}

#[test]
fn a_sync_job_delivers_its_result_to_a_waiter_before_releasing_it() {
    let jobs = CallJobs::new(test_paths("sync-wait"), Duration::from_secs(3600), 128);
    let sink: ReplySink = Box::new(|_| {});
    let handle = jobs.start_sync(job_spec(JobOwner::Operator, false), sink);
    let (tx, rx) = mpsc::channel();
    jobs.wait(
        &JobOwner::Operator,
        &handle.id,
        Some(1_000),
        None,
        Box::new(move |view| {
            let _ = tx.send(view);
        }),
    )
    .expect("wait");
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"ok": true}))));
    let waited = rx.recv_timeout(Duration::from_secs(1)).expect("waiter");
    assert_eq!(waited.result, Some(serde_json::json!({"ok": true})));
    let got = jobs.get(&JobOwner::Operator, &handle.id).expect("job");
    assert!(got.result.is_none(), "结果交付给等待者后也要释放");
}

#[test]
fn an_api_job_persists_and_loads_after_a_restart() {
    let paths = test_paths("persist");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    let handle = jobs.start_api(job_spec(JobOwner::Plugin("demo".into()), true));
    assert!(index_file(&paths).exists());
    assert!(!result_file(&paths, &handle.id).exists());
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"n": 1}))));
    assert!(result_file(&paths, &handle.id).exists());
    let done = jobs
        .get(&JobOwner::Plugin("demo".into()), &handle.id)
        .expect("completed");
    let resident = jobs
        .inner
        .table
        .lock()
        .expect("table")
        .jobs
        .get(&handle.id)
        .expect("job")
        .view
        .result
        .is_some();
    assert!(!resident, "持久化结果不能常驻内存");
    assert!(jobs
        .list(&JobOwner::Operator, None, None, 10)
        .iter()
        .all(|view| view.result.is_none()));

    let restarted = CallJobs::new(paths, Duration::from_secs(3600), 128);
    restarted.load();
    let loaded = restarted
        .get(&JobOwner::Plugin("demo".into()), &handle.id)
        .expect("loaded");
    assert_eq!(loaded.state, JobState::Completed);
    assert_eq!(loaded.result, done.result);
    let resident = restarted
        .inner
        .table
        .lock()
        .expect("table")
        .jobs
        .get(&handle.id)
        .expect("job")
        .view
        .result
        .is_some();
    assert!(!resident, "加载索引后结果仍应留在磁盘");
    assert!(restarted
        .get(&JobOwner::Plugin("other".into()), &handle.id)
        .is_err());
}

#[test]
fn a_running_job_becomes_interrupted_on_restart_and_is_not_rerun() {
    let paths = test_paths("interrupted");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    let handle = jobs.start_api(job_spec(JobOwner::Operator, true));
    drop(jobs);
    let restarted = CallJobs::new(paths, Duration::from_secs(3600), 128);
    restarted.load();
    let view = restarted
        .get(&JobOwner::Operator, &handle.id)
        .expect("interrupted job");
    assert_eq!(view.state, JobState::Interrupted);
    assert!(view.result.is_none());
    assert!(view.finished_at_ms.is_some());
}

#[test]
fn waiters_are_released_by_completion_and_by_their_own_deadline() {
    let jobs = CallJobs::new(test_paths("wait"), Duration::from_secs(3600), 128);
    let handle = jobs.start_api(job_spec(JobOwner::Operator, true));
    let (tx, rx) = mpsc::channel();
    jobs.wait(
        &JobOwner::Operator,
        &handle.id,
        Some(1_000),
        None,
        Box::new(move |view| {
            let _ = tx.send(view);
        }),
    )
    .expect("wait");
    jobs.track(&handle.id)(Err(Failure::new(
        Class::Busy,
        Retry::After(Duration::from_millis(100)),
        "busy",
    )));
    let view = rx.recv_timeout(Duration::from_secs(1)).expect("wait reply");
    assert_eq!(view.state, JobState::Failed);
    assert_eq!(view.failure.expect("failure").class, "busy");

    let other = jobs.start_api(job_spec(JobOwner::Operator, true));
    let (tx, rx) = mpsc::channel();
    jobs.wait(
        &JobOwner::Operator,
        &other.id,
        Some(10),
        None,
        Box::new(move |view| {
            let _ = tx.send(view);
        }),
    )
    .expect("wait");
    std::thread::sleep(Duration::from_millis(30));
    jobs.tick();
    let view = rx
        .recv_timeout(Duration::from_secs(1))
        .expect("wait deadline");
    assert_eq!(view.state, JobState::Running);
}

#[test]
fn execution_budget_expiry_is_timeout_not_explicit_cancel() {
    let jobs = CallJobs::new(test_paths("budget"), Duration::from_secs(3600), 128);
    let mut spec = job_spec(JobOwner::Operator, false);
    spec.timeout = Duration::from_millis(10);
    let handle = jobs.start_api(spec);
    assert!(!handle.cancel.is_cancelled());
    std::thread::sleep(Duration::from_millis(30));
    jobs.tick();
    let view = jobs.get(&JobOwner::Operator, &handle.id).expect("job");
    assert_eq!(view.state, JobState::Failed);
    assert_eq!(view.failure.expect("failure").class, "timeout");
    assert!(
        !handle.cancel.is_cancelled(),
        "执行预算到期不是显式取消：载体由自己的超时路径结束并记 Timeout"
    );
    // Late result is discarded.
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"late": true}))));
    let view = jobs.get(&JobOwner::Operator, &handle.id).expect("job");
    assert_eq!(view.state, JobState::Failed);
    assert!(view.result.is_none());
}

#[test]
fn cancel_is_idempotent_and_reaches_the_token() {
    let jobs = CallJobs::new(test_paths("cancel"), Duration::from_secs(3600), 128);
    let handle = jobs.start_api(job_spec(JobOwner::Plugin("a".into()), true));
    let cancelled = jobs
        .cancel(&JobOwner::Plugin("a".into()), &handle.id)
        .expect("cancel");
    assert_eq!(cancelled.state, JobState::Cancelled);
    assert!(handle.cancel.is_cancelled());
    let again = jobs
        .cancel(&JobOwner::Plugin("a".into()), &handle.id)
        .expect("idempotent");
    assert_eq!(again.state, JobState::Cancelled);
    assert!(jobs
        .cancel(&JobOwner::Plugin("b".into()), &handle.id)
        .is_err());
}

#[test]
fn owner_isolation_and_operator_override() {
    let jobs = CallJobs::new(test_paths("owner"), Duration::from_secs(3600), 128);
    let plugin = jobs.start_api(job_spec(JobOwner::Plugin("a".into()), false));
    let flow = jobs.start_api(job_spec(JobOwner::Flow("run-1".into()), false));
    assert!(jobs.get(&JobOwner::Plugin("a".into()), &plugin.id).is_ok());
    assert!(jobs.get(&JobOwner::Plugin("a".into()), &flow.id).is_err());
    assert!(jobs.get(&JobOwner::Flow("run-1".into()), &flow.id).is_ok());
    assert!(jobs.get(&JobOwner::Flow("run-2".into()), &flow.id).is_err());
    assert_eq!(jobs.list(&JobOwner::Operator, None, None, 10).len(), 2);
    assert_eq!(
        jobs.list(&JobOwner::Plugin("a".into()), None, None, 10)
            .len(),
        1
    );
    assert!(jobs.cancel(&JobOwner::Operator, &flow.id).is_ok());
}

#[test]
fn ttl_and_per_owner_capacity_bound_retained_jobs() {
    let paths = test_paths("retain");
    let jobs = CallJobs::new(paths.clone(), Duration::from_millis(50), 2);
    let mut ids = Vec::new();
    for _ in 0..3 {
        let handle = jobs.start_api(job_spec(JobOwner::Plugin("a".into()), true));
        jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!(1))));
        ids.push(handle.id);
    }
    // 三条终态、上限 2：最旧的一条被清掉。
    assert!(jobs.get(&JobOwner::Plugin("a".into()), &ids[0]).is_err());
    assert!(jobs.get(&JobOwner::Plugin("a".into()), &ids[1]).is_ok());
    assert!(jobs.get(&JobOwner::Plugin("a".into()), &ids[2]).is_ok());
    assert!(!index_has(&paths, &ids[0]));
    assert!(!result_file(&paths, &ids[0]).exists());
    // TTL 到期后其余也清掉。
    std::thread::sleep(Duration::from_millis(80));
    jobs.tick();
    assert!(jobs.get(&JobOwner::Plugin("a".into()), &ids[1]).is_err());
    assert!(jobs.get(&JobOwner::Plugin("a".into()), &ids[2]).is_err());
    assert!(!index_has(&paths, &ids[1]));
    assert!(!result_file(&paths, &ids[1]).exists());
}

#[test]
fn sync_temp_jobs_never_evict_persisted_jobs() {
    let paths = test_paths("sync-retention");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 2);
    let persistent = jobs.start_api(job_spec(JobOwner::Plugin("a".into()), true));
    jobs.track(&persistent.id)(Ok(Reply::Value(serde_json::json!({"keep": true}))));

    // 远超每 owner 上限的同步临时作业；它们不占持久作业的保留额度。
    for _ in 0..10 {
        let (tx, rx) = mpsc::channel::<Result<Reply, Failure>>();
        let sink: ReplySink = Box::new(move |outcome| {
            let _ = tx.send(outcome);
        });
        let handle = jobs.start_sync(job_spec(JobOwner::Plugin("a".into()), false), sink);
        jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"temp": true}))));
        rx.recv_timeout(Duration::from_secs(1))
            .expect("sync answer")
            .expect("sync ok");
    }

    let view = jobs
        .get(&JobOwner::Plugin("a".into()), &persistent.id)
        .expect("the persisted job survives sync churn");
    assert_eq!(view.state, JobState::Completed);
    assert!(index_has(&paths, &persistent.id));
    assert!(result_file(&paths, &persistent.id).exists());
}

#[test]
fn a_full_waiter_table_refuses_with_busy() {
    let jobs = CallJobs::new(test_paths("bounded"), Duration::from_secs(3600), 128);
    let handle = jobs.start_api(job_spec(JobOwner::Operator, false));
    for _ in 0..MAX_JOB_WAITERS {
        jobs.wait(
            &JobOwner::Operator,
            &handle.id,
            Some(60_000),
            None,
            Box::new(|_| {}),
        )
        .expect("room");
    }
    assert_eq!(jobs.wait_count(), MAX_JOB_WAITERS);
    let error = jobs
        .wait(
            &JobOwner::Operator,
            &handle.id,
            Some(60_000),
            None,
            Box::new(|_| {}),
        )
        .expect_err("full");
    assert!(matches!(error, WaitError::Busy));
}

#[test]
fn a_sync_job_expires_with_timeout_without_cancelling_the_carrier() {
    let jobs = CallJobs::new(test_paths("sync-expire"), Duration::from_secs(3600), 128);
    let (tx, rx) = mpsc::channel::<Result<Reply, Failure>>();
    let sink: ReplySink = Box::new(move |outcome| {
        let _ = tx.send(outcome);
    });
    let mut spec = job_spec(JobOwner::Operator, false);
    spec.timeout = Duration::from_millis(10);
    let handle = jobs.start_sync(spec, sink);
    std::thread::sleep(Duration::from_millis(30));
    jobs.tick();
    let outcome = rx.recv_timeout(Duration::from_secs(1)).expect("timeout");
    let failure = outcome.expect_err("timeout failure");
    assert_eq!(failure.class, Class::Timeout);
    assert!(
        !handle.cancel.is_cancelled(),
        "同步等待窗口到期走 Timeout，不是显式取消令牌"
    );
    let view = jobs.get(&JobOwner::Operator, &handle.id).expect("job");
    assert_eq!(view.state, JobState::Failed);
}

#[test]
fn shutdown_marks_running_jobs_interrupted_and_notifies_waiters() {
    let jobs = CallJobs::new(test_paths("shutdown"), Duration::from_secs(3600), 128);
    let handle = jobs.start_api(job_spec(JobOwner::Operator, true));
    let (tx, rx) = mpsc::channel();
    jobs.wait(
        &JobOwner::Operator,
        &handle.id,
        Some(5_000),
        None,
        Box::new(move |view| {
            let _ = tx.send(view);
        }),
    )
    .expect("wait");
    jobs.shutdown();
    let view = rx.recv_timeout(Duration::from_secs(1)).expect("waiter");
    assert_eq!(view.state, JobState::Interrupted);
    assert!(handle.cancel.is_cancelled());
}

#[test]
fn a_result_over_the_frame_limit_becomes_a_blob() {
    let paths = test_paths("blob");
    let jobs = CallJobs::new(paths, Duration::from_secs(3600), 128);
    let handle = jobs.start_api(job_spec(JobOwner::Operator, true));
    let big = "x".repeat(crate::wire::message::ipc::CALL_FRAME_MAX);
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({ "data": big }))));
    let view = jobs.get(&JobOwner::Operator, &handle.id).expect("job");
    assert_eq!(view.state, JobState::Completed);
    let result = view.result.expect("result");
    assert!(result.get("$blob").is_some(), "{result}");
    assert!(result.get("size").is_some(), "{result}");
}

#[test]
fn slot_envelopes_project_to_the_capability_value() {
    let jobs = CallJobs::new(test_paths("slot"), Duration::from_secs(3600), 128);
    let mut spec = job_spec(JobOwner::Operator, false);
    spec.projector = JobProjector::Slot;
    let handle = jobs.start_api(spec);
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({
        "content": [{"type": "text", "text": "{\"ok\": true}"}],
        "isError": false
    }))));
    let view = jobs.get(&JobOwner::Operator, &handle.id).expect("job");
    assert_eq!(view.result, Some(serde_json::json!({"ok": true})));

    let mut error_spec = job_spec(JobOwner::Operator, false);
    error_spec.projector = JobProjector::Slot;
    let error = jobs.start_api(error_spec);
    jobs.track(&error.id)(Ok(Reply::Value(serde_json::json!({
        "content": [{"type": "text", "text": "disk full"}],
        "isError": true
    }))));
    let view = jobs.get(&JobOwner::Operator, &error.id).expect("job");
    assert_eq!(view.state, JobState::Failed);
    assert_eq!(view.failure.expect("failure").class, "implementation_error");
}

#[test]
fn internal_jobs_are_hidden_from_owner_lists_but_visible_to_operator() {
    let jobs = CallJobs::new(test_paths("internal-list"), Duration::from_secs(3600), 128);
    let owner = JobOwner::Plugin("agent".into());
    let internal = jobs.start_api(internal_job_spec(owner.clone(), true, "prefetch"));
    let ordinary = jobs.start_api(job_spec(owner.clone(), true));
    jobs.track(&internal.id)(Ok(Reply::Value(serde_json::json!({"ok": true}))));
    jobs.track(&ordinary.id)(Ok(Reply::Value(serde_json::json!({"ok": true}))));

    let owner_list = jobs.list(&owner, None, None, 10);
    assert_eq!(owner_list.len(), 1);
    assert_eq!(owner_list[0].id, ordinary.id);
    assert!(owner_list[0].purpose.is_none());

    let operator_list = jobs.list(&JobOwner::Operator, None, None, 10);
    assert_eq!(operator_list.len(), 2);
    assert!(operator_list.iter().any(|view| view.id == internal.id));
    assert!(operator_list
        .iter()
        .any(|view| view.purpose.as_deref() == Some("prefetch")));

    let flow_list = jobs.list(&JobOwner::Flow("run-1".into()), None, None, 10);
    assert!(flow_list.is_empty());

    let got = jobs.get(&owner, &internal.id).expect("owner by id");
    assert!(got.is_internal());
    assert_eq!(got.purpose.as_deref(), Some("prefetch"));
    assert!(jobs
        .get(&JobOwner::Plugin("other".into()), &internal.id)
        .is_err());
}

#[test]
fn an_internal_job_owner_can_wait_get_and_cancel_by_id() {
    let jobs = CallJobs::new(test_paths("internal-id"), Duration::from_secs(3600), 128);
    let owner = JobOwner::Plugin("agent".into());
    let handle = jobs.start_api(internal_job_spec(owner.clone(), true, "prefetch"));
    let (tx, rx) = mpsc::channel();
    jobs.wait(
        &owner,
        &handle.id,
        Some(0),
        None,
        Box::new(move |view| {
            let _ = tx.send(view);
        }),
    )
    .expect("wait by owner");
    let waited = rx.recv_timeout(Duration::from_secs(1)).expect("view");
    assert_eq!(waited.id, handle.id);
    assert_eq!(waited.purpose.as_deref(), Some("prefetch"));

    let cancelled = jobs.cancel(&owner, &handle.id).expect("cancel by owner");
    assert_eq!(cancelled.state, JobState::Cancelled);
    assert_eq!(cancelled.purpose.as_deref(), Some("prefetch"));
    let after = jobs.get(&owner, &handle.id).expect("get by owner");
    assert_eq!(after.state, JobState::Cancelled);
}

#[test]
fn internal_jobs_never_persist_and_results_are_taken_once() {
    let paths = test_paths("internal-no-persist");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    let owner = JobOwner::Plugin("agent".into());
    let handle = jobs.start_api(internal_job_spec(owner.clone(), true, "prefetch"));
    assert!(!index_file(&paths).exists());
    assert!(!result_file(&paths, &handle.id).exists());
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"ok": true}))));
    assert!(!index_file(&paths).exists());
    assert!(!result_file(&paths, &handle.id).exists());

    let (tx, rx) = mpsc::channel();
    jobs.wait(
        &owner,
        &handle.id,
        Some(0),
        None,
        Box::new(move |view| {
            let _ = tx.send(view);
        }),
    )
    .expect("wait");
    let waited = rx.recv_timeout(Duration::from_secs(1)).expect("view");
    assert_eq!(waited.result, Some(serde_json::json!({"ok": true})));
    assert!(jobs.get(&owner, &handle.id).expect("get").result.is_none());
    let operator = jobs.list(&JobOwner::Operator, None, None, 10);
    let listed = operator
        .iter()
        .find(|view| view.id == handle.id)
        .expect("operator sees internal metadata");
    assert!(listed.result.is_none());

    let restarted = CallJobs::new(paths, Duration::from_secs(3600), 128);
    restarted.load();
    assert!(restarted.get(&owner, &handle.id).is_err());
}

#[test]
fn an_unread_internal_result_expires_after_the_grace_window() {
    let jobs = CallJobs::new(test_paths("internal-grace"), Duration::from_secs(3600), 128);
    let owner = JobOwner::Plugin("agent".into());
    let handle = jobs.start_api(internal_job_spec(owner.clone(), true, "prefetch"));
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"ok": true}))));
    assert!(jobs.get(&owner, &handle.id).expect("job").result.is_some());
    {
        let mut table = jobs.inner.table.lock().expect("table");
        table
            .jobs
            .get_mut(&handle.id)
            .expect("record")
            .view
            .finished_at_ms = Some(super::wall_ms().saturating_sub(INTERNAL_RESULT_GRACE_MS + 1));
    }
    jobs.tick();
    let after = jobs.get(&owner, &handle.id).expect("metadata remains");
    assert!(after.result.is_none());
}

#[test]
fn a_missing_persisted_result_is_an_error_and_wait_reports_unavailable() {
    let paths = test_paths("missing-result");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    let owner = JobOwner::Plugin("agent".into());
    let handle = jobs.start_api(job_spec(owner.clone(), true));
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"ok": true}))));
    std::fs::remove_file(result_file(&paths, &handle.id)).expect("remove result");
    assert!(jobs.get(&owner, &handle.id).is_err());
    let error = jobs
        .wait(&owner, &handle.id, Some(0), None, Box::new(|_| {}))
        .expect_err("wait must report the missing result");
    assert!(matches!(error, WaitError::Unavailable(_)));
    assert_eq!(jobs.list(&JobOwner::Operator, None, None, 10).len(), 1);
}

#[test]
fn result_bytes_cap_evicts_the_oldest_completed_persisted_job() {
    let paths = test_paths("result-bytes");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128)
        .with_result_bytes_per_owner(13);
    let owner = JobOwner::Plugin("a".into());
    let first = jobs.start_api(job_spec(owner.clone(), true));
    jobs.track(&first.id)(Ok(Reply::Value(serde_json::json!("1234567890"))));
    std::thread::sleep(Duration::from_millis(2));
    let second = jobs.start_api(job_spec(owner.clone(), true));
    jobs.track(&second.id)(Ok(Reply::Value(serde_json::json!("1234567890"))));
    assert!(jobs.get(&owner, &first.id).is_err());
    assert!(jobs.get(&owner, &second.id).is_ok());
    assert!(!index_has(&paths, &first.id));
    assert!(!result_file(&paths, &first.id).exists());
    assert!(index_has(&paths, &second.id));
}

#[test]
fn startup_drops_legacy_inline_records_and_orphan_results() {
    let paths = test_paths("legacy");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    drop(jobs);
    let legacy_id = "job-legacy";
    let legacy = legacy_file(&paths, legacy_id);
    std::fs::write(
        &legacy,
        br#"{"id":"job-legacy","state":"completed","service":"mcp","capability":"tools","owner":"plugin:agent","timeout_ms":1,"created_at_ms":1,"finished_at_ms":2,"result":{"tools":[]}}"#,
    )
    .expect("legacy record");
    let orphan_id = "job-orphan";
    std::fs::write(result_file(&paths, orphan_id), b"{}").expect("orphan result");

    let restarted = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    restarted.load();
    assert!(!legacy.exists());
    assert!(!result_file(&paths, orphan_id).exists());
    assert!(restarted.get(&JobOwner::Operator, legacy_id).is_err());
    assert!(restarted
        .list(&JobOwner::Operator, None, None, 10)
        .is_empty());
}

#[test]
fn a_corrupt_index_is_dropped_and_orphan_results_are_cleaned() {
    let paths = test_paths("corrupt-index");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    std::fs::write(index_file(&paths), b"{not json").expect("corrupt index");
    std::fs::write(result_file(&paths, "job-orphan"), b"{}").expect("orphan result");
    drop(jobs);
    let restarted = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    restarted.load();
    assert!(!index_file(&paths).exists());
    assert!(!result_file(&paths, "job-orphan").exists());
    assert!(restarted
        .list(&JobOwner::Operator, None, None, 10)
        .is_empty());
    assert!(restarted.get(&JobOwner::Operator, "job-1").is_err());
}

#[test]
fn repeated_internal_jobs_leave_no_job_files_or_resident_results() {
    let paths = test_paths("internal-repeat");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    let owner = JobOwner::Plugin("agent".into());
    for _ in 0..4 {
        let handle = jobs.start_api(internal_job_spec(owner.clone(), true, "prefetch"));
        jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"tools": [1, 2, 3]}))));
        let (tx, rx) = mpsc::channel();
        jobs.wait(
            &owner,
            &handle.id,
            Some(0),
            None,
            Box::new(move |view| {
                let _ = tx.send(view);
            }),
        )
        .expect("wait");
        let view = rx.recv_timeout(Duration::from_secs(1)).expect("view");
        assert!(view.result.is_some());
    }
    assert!(!index_file(&paths).exists());
    let resident = jobs
        .inner
        .table
        .lock()
        .expect("table")
        .jobs
        .values()
        .any(|record| record.view.result.is_some());
    assert!(!resident, "内部作业结果被取走后不能常驻");
}

#[test]
fn an_internal_job_with_a_blobbed_result_writes_no_job_files() {
    let paths = test_paths("internal-blob");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    let owner = JobOwner::Plugin("agent".into());
    let handle = jobs.start_api(internal_job_spec(owner.clone(), true, "prefetch"));
    let big = "x".repeat(crate::wire::message::ipc::CALL_FRAME_MAX);
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"data": big}))));
    assert!(!index_file(&paths).exists());
    assert!(!result_file(&paths, &handle.id).exists());
    let view = jobs.get(&owner, &handle.id).expect("job");
    assert!(view.result.expect("result").get("$blob").is_some());
}

#[test]
fn a_result_write_failure_keeps_the_result_for_the_current_process() {
    let paths = test_paths("result-write-failure");
    let jobs = CallJobs::new(paths.clone(), Duration::from_secs(3600), 128);
    let owner = JobOwner::Plugin("agent".into());
    let handle = jobs.start_api(job_spec(owner.clone(), true));
    std::fs::create_dir_all(result_file(&paths, &handle.id)).expect("block result path");
    jobs.track(&handle.id)(Ok(Reply::Value(serde_json::json!({"ok": true}))));
    let view = jobs
        .get(&owner, &handle.id)
        .expect("current process keeps result");
    assert_eq!(view.state, JobState::Completed);
    assert_eq!(view.result, Some(serde_json::json!({"ok": true})));
    assert!(index_has(&paths, &handle.id));
    drop(jobs);

    let restarted = CallJobs::new(paths, Duration::from_secs(3600), 128);
    restarted.load();
    assert!(restarted.get(&owner, &handle.id).is_err());
}

#[test]
fn track_is_exactly_once_when_a_late_result_arrives() {
    let jobs = CallJobs::new(test_paths("once"), Duration::from_secs(3600), 128);
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let sink: ReplySink = Box::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
    });
    let handle = jobs.start_sync(job_spec(JobOwner::Operator, false), sink);
    let done = jobs.track(&handle.id);
    let late = jobs.track(&handle.id);
    done(Ok(Reply::Value(serde_json::json!(1))));
    late(Ok(Reply::Value(serde_json::json!(2))));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
