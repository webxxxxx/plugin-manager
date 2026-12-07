//! File store and ring tests. Temp dirs only; no daemon.

use super::*;
use crate::orchestrate::model::run::{
    Notification, NotificationKind, NotificationState, RunError, RunState, SkipReason, StepRecord,
    StepState, Trigger,
};
use crate::platform::test_support::TempDir;
use serde_json::json;

const DAY_MS: u64 = 86_400_000;

/// 测试里不带 skip 的 retention sweep（生产入口是 gc_except）。
fn gc(store: &FileStore, now_ms: u64) -> usize {
    store.gc_except(now_ms, &std::collections::BTreeSet::new())
}

#[test]
fn a_record_without_input_preview_loads_with_defaults() {
    let record: RunRecord = serde_json::from_value(json!({
        "schema": 1,
        "id": "r-1",
        "flow": "digest",
        "trigger": {"kind": "manual", "source": "manual"},
        "state": "succeeded",
        "queued_at": "2026-01-01T00:00:00Z"
    }))
    .expect("a record written before input previews were added");

    assert_eq!(record.input_preview, None);
    assert!(!record.input_truncated);
    assert_eq!(record.input_blob, None);
}

#[test]
fn an_old_record_file_loads_through_the_store() {
    let dir = TempDir::new();
    let store = FileStore::new(
        &dir.0,
        StoreLimits {
            runs_max: 10,
            keep_days: 7,
        },
    );
    let root = dir.0.join("flow-runs");
    std::fs::create_dir_all(&root).expect("runs dir");
    let old = json!({
        "schema": 1,
        "id": "r-old",
        "flow": "digest",
        "trigger": {"kind": "manual", "source": "manual"},
        "state": "succeeded",
        "queued_at": "2026-01-01T00:00:00Z"
    });
    std::fs::write(
        root.join("r-old.json"),
        serde_json::to_vec(&old).expect("serialize"),
    )
    .expect("write");
    let record = store.load("r-old").expect("an old record file loads");
    assert_eq!(record.input_preview, None);
    assert!(!record.input_truncated);
    assert_eq!(record.input_blob, None);
}

#[test]
fn input_blobs_round_trip_and_deduplicate() {
    let dir = TempDir::new();
    let store = FileStore::new(
        &dir.0,
        StoreLimits {
            runs_max: 10,
            keep_days: 7,
        },
    );
    let bytes = b"{\"city\":\"shanghai\"}";
    let id = store.put_blob(bytes).expect("put");
    assert!(id.starts_with("sha256:"));
    assert_eq!(store.read_blob(&id), Some(bytes.to_vec()));
    assert_eq!(store.put_blob(bytes).expect("put again"), id);
    assert_eq!(
        std::fs::read_dir(dir.0.join("flow-runs").join("blobs"))
            .expect("blobs dir")
            .count(),
        1,
        "identical content is stored once"
    );
    assert_eq!(store.read_blob("sha256:not-a-digest"), None);
    assert_eq!(store.read_blob(&format!("sha256:{}", "0".repeat(64))), None);
}

#[test]
fn gc_keeps_blobs_referenced_only_by_a_journal() {
    let dir = TempDir::new();
    let store = FileStore::new(
        &dir.0,
        StoreLimits {
            runs_max: 10,
            keep_days: 7,
        },
    );
    // #692：step 的输入/输出只存在 journal 里，记录文件看不到引用。
    let input = store.put_blob(b"journal input").expect("put");
    let output = store.put_blob(b"journal output").expect("put");
    let dispatched = serde_json::json!({
        "v": 1, "seq": 1, "at": "2026-12-07T00:00:00.000Z", "run": "r-j",
        "type": "step.dispatched", "step": "one", "attempt": 1, "input": input,
    });
    let settled = serde_json::json!({
        "v": 1, "seq": 2, "at": "2026-12-07T00:00:00.000Z", "run": "r-j",
        "type": "step.settled", "step": "one", "state": "succeeded", "output": output,
    });
    let line = format!("{dispatched}\n{settled}\n");
    std::fs::write(dir.0.join("flow-runs").join("r-j.journal.1.jsonl"), line).expect("journal");
    gc(&store, 1_800_000_000_000);
    assert_eq!(
        store.read_blob(&input),
        Some(b"journal input".to_vec()),
        "a journal-referenced input survives GC"
    );
    assert_eq!(
        store.read_blob(&output),
        Some(b"journal output".to_vec()),
        "a journal-referenced output survives GC"
    );
}

#[test]
fn gc_keeps_blobs_still_referenced_by_a_record() {
    let dir = TempDir::new();
    let store = FileStore::new(
        &dir.0,
        StoreLimits {
            runs_max: 10,
            keep_days: 7,
        },
    );
    let id = store.put_blob(b"live payload").expect("put");
    let now_ms = 1_800_000_000_000u64;
    let stamp = crate::platform::clock::iso8601(now_ms - 1_000);
    let mut record = record("r-live", RunState::Succeeded, &stamp);
    record.finished_at = Some(stamp);
    record.input_blob = Some(id.clone());
    store.save(&record).expect("save");

    gc(&store, now_ms);
    assert_eq!(
        store.read_blob(&id),
        Some(b"live payload".to_vec()),
        "a blob referenced by a record survives GC"
    );

    store.remove("r-live").expect("remove");
    gc(&store, now_ms);
    assert_eq!(
        store.read_blob(&id),
        None,
        "the blob goes with its only record"
    );
}

#[test]
fn gc_removes_expired_input_blobs() {
    let dir = TempDir::new();
    let store = FileStore::new(
        &dir.0,
        StoreLimits {
            runs_max: 10,
            keep_days: 7,
        },
    );
    let id = store.put_blob(b"payload").expect("put");
    let path = dir
        .0
        .join("flow-runs")
        .join("blobs")
        .join(id.trim_start_matches("sha256:"));
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(9 * 86_400);
    std::fs::File::options()
        .write(true)
        .open(&path)
        .expect("open blob")
        .set_times(std::fs::FileTimes::new().set_modified(old))
        .expect("set mtime");
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis() as u64;
    gc(&store, now_ms);
    assert_eq!(store.read_blob(&id), None, "the expired blob is pruned");
}

#[test]
fn a_pre_523_step_record_loads_with_empty_event_defaults() {
    let record: StepRecord = serde_json::from_value(json!({
        "id": "run",
        "target": "svc.version",
        "state": "succeeded",
        "attempts": 1,
        "truncated": false,
        "resumed": false
    }))
    .expect("a record written before events were added");

    assert!(record.events.is_empty());
    assert!(!record.events_truncated);
    assert_eq!(record.events_dropped, 0);
}

#[test]
fn a_pre_546_step_record_loads_without_a_failure_detail() {
    let record: StepRecord = serde_json::from_value(json!({
        "id": "run",
        "target": "url.get",
        "state": "failed",
        "attempts": 1,
        "class": "implementation_error",
        "truncated": false,
        "resumed": false
    }))
    .expect("a record written before step detail was added");

    assert_eq!(record.detail, None);
}

fn record(id: &str, state: RunState, queued_at: &str) -> RunRecord {
    RunRecord {
        schema: 1,
        id: id.to_string(),
        flow: "digest".into(),
        trigger: Trigger::Capability { call: Some(7) },
        state,
        partial: false,
        input_bytes: 12,
        input_preview: None,
        input_truncated: false,
        input_blob: None,
        queued_at: queued_at.to_string(),
        started_at: None,
        finished_at: None,
        gate_step: None,
        paused_at: None,
        approved_at: None,
        approve_note: None,
        approvals: Vec::new(),
        pause_reason: None,
        steps: vec![StepRecord {
            cached: false,
            repeat_: None,
            queue_ms: None,
            operator: false,
            id: "run".into(),
            target: Some("svc.version".into()),
            state: StepState::Succeeded,
            attempts: 1,
            started_at: None,
            finished_at: None,
            duration_ms: Some(3),
            class: None,
            detail: None,
            skip_reason: None,
            admission: None,
            output_bytes: Some(20),
            output_preview: Some("{\"ok\":true}".into()),
            input_preview: None,
            truncated: false,
            blob: None,
            events: Vec::new(),
            events_truncated: false,
            events_dropped: 0,
            loop_: None,
            resumed: false,
        }],
        error: None,
        notification: None,
        resumed_from: None,
        resumed_step: None,
        resumed_item: None,
        resumed_force: false,
        parent_run: None,
        parent_step: None,
        parent_attempt: None,
        parent_item: None,
        parent_round: None,
        reply_blob: None,
    }
}

fn finished(id: &str, finished_at: &str) -> RunRecord {
    let mut record = record(id, RunState::Succeeded, finished_at);
    record.finished_at = Some(finished_at.to_string());
    record
}

fn store(dir: &TempDir, runs_max: usize, keep_days: u32) -> FileStore {
    FileStore::new(
        &dir.0,
        StoreLimits {
            runs_max,
            keep_days,
        },
    )
}

#[test]
fn a_record_round_trips_through_the_file() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    let mut record = record("r-1-2-3", RunState::Failed, "2026-12-03T10:00:00.000Z");
    record.error = Some(RunError {
        class: "timeout".into(),
        detail: "step run timed out".into(),
    });
    record.steps[0].state = StepState::Skipped;
    record.steps[0].skip_reason = Some(SkipReason::When);
    store.save(&record).expect("save");

    let loaded = store.load("r-1-2-3").expect("load");
    assert_eq!(loaded, record);
    assert!(store.root().ends_with("flow-runs"));
}

#[test]
fn the_same_run_rewrites_its_record() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    let mut record = record("r-1-2-3", RunState::Queued, "2026-12-03T10:00:00.000Z");
    store.save(&record).expect("queued");
    record.state = RunState::Running;
    record.started_at = Some("2026-12-03T10:00:01.000Z".into());
    store.save(&record).expect("running");
    record.state = RunState::Succeeded;
    store.save(&record).expect("succeeded");
    let loaded = store.load("r-1-2-3").expect("load");
    assert_eq!(loaded.state, RunState::Succeeded);
    assert_eq!(
        loaded.started_at.as_deref(),
        Some("2026-12-03T10:00:01.000Z")
    );
}

#[test]
fn scan_lists_the_newest_queue_first() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    store
        .save(&record("r-a", RunState::Queued, "2026-12-03T10:00:00.000Z"))
        .expect("a");
    store
        .save(&record("r-b", RunState::Queued, "2026-12-03T11:00:00.000Z"))
        .expect("b");
    let scanned = store.scan();
    assert_eq!(
        scanned
            .iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        ["r-b", "r-a"]
    );
}

#[test]
fn startup_repair_fails_queued_running_and_paused_records() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    store
        .save(&record("r-q", RunState::Queued, "2026-12-03T10:00:00.000Z"))
        .expect("queued");
    store
        .save(&record(
            "r-r",
            RunState::Running,
            "2026-12-03T10:00:01.000Z",
        ))
        .expect("running");
    store
        .save(&record("r-p", RunState::Paused, "2026-12-03T10:00:01.500Z"))
        .expect("paused");
    store
        .save(&finished("r-done", "2026-12-03T10:00:02.000Z"))
        .expect("done");

    let repaired = store.mark_interrupted_except(
        "2026-12-03T12:00:00.000Z",
        &std::collections::BTreeSet::new(),
    );
    assert_eq!(repaired.len(), 3);
    for id in ["r-q", "r-r", "r-p"] {
        let record = store.load(id).expect("repaired");
        assert_eq!(record.state, RunState::Failed);
        assert_eq!(
            record.finished_at.as_deref(),
            Some("2026-12-03T12:00:00.000Z")
        );
        assert_eq!(record.error.expect("error").detail, "daemon restarted");
    }
    assert_eq!(
        store.load("r-done").expect("done").state,
        RunState::Succeeded
    );
}

#[test]
fn gc_keeps_the_newest_count_and_skips_active_records() {
    let dir = TempDir::new();
    let store = store(&dir, 2, 365);
    for (index, day) in [1, 2, 3, 4, 5].iter().enumerate() {
        store
            .save(&finished(
                &format!("r-{index}"),
                &format!("1970-01-{:02}T00:00:00.000Z", day),
            ))
            .expect("finished");
    }
    store
        .save(&record(
            "r-active",
            RunState::Running,
            "1970-01-01T00:00:00.000Z",
        ))
        .expect("active");

    let removed = gc(&store, 40 * DAY_MS);
    assert_eq!(removed, 3);
    let ids: Vec<String> = store.scan().into_iter().map(|record| record.id).collect();
    assert!(ids.contains(&"r-active".to_string()));
    assert!(ids.contains(&"r-4".to_string()));
    assert!(ids.contains(&"r-3".to_string()));
}

#[test]
fn gc_removes_finished_records_older_than_the_keep_window() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 3);
    store
        .save(&finished("r-old", "1970-01-01T00:00:00.000Z"))
        .expect("old");
    store
        .save(&finished("r-new", "1970-01-09T00:00:00.000Z"))
        .expect("new");
    let removed = gc(&store, 10 * DAY_MS);
    assert_eq!(removed, 1);
    assert!(store.load("r-old").is_err());
    assert!(store.load("r-new").is_ok());
}

#[test]
fn retention_removes_the_journal_with_the_record() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 3);
    store
        .save(&finished("r-old", "1970-01-01T00:00:00.000Z"))
        .expect("old");
    let root = dir.0.join("flow-runs");
    let journal = root.join("r-old.journal.1.jsonl");
    let settled = json!({
        "v": 1, "seq": 1, "at": "1970-01-01T00:00:00.000Z", "run": "r-old",
        "type": "step.settled", "step": "one", "state": "succeeded",
    });
    std::fs::write(&journal, format!("{settled}\n")).expect("journal");
    // 另一个 run 的 journal 不能被一起删掉。
    let keep = root.join("r-new.journal.1.jsonl");
    std::fs::write(&keep, format!("{settled}\n")).expect("journal");

    assert_eq!(gc(&store, 10 * DAY_MS), 1);
    assert!(store.load("r-old").is_err());
    assert!(!journal.exists(), "the record's journal goes with it");
    assert!(keep.exists(), "an unrelated journal stays");
}

#[test]
fn retention_keeps_a_run_whose_notification_is_still_pending() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 3);
    store
        .save(&finished("r-pending", "1970-01-01T00:00:00.000Z"))
        .expect("old");
    let root = dir.0.join("flow-runs");
    let journal = root.join("r-pending.journal.1.jsonl");
    std::fs::write(&journal, "{}\n").expect("journal");
    let skip: std::collections::BTreeSet<String> = ["r-pending".to_string()].into();
    assert_eq!(store.gc_except(10 * DAY_MS, &skip), 0);
    assert!(store.load("r-pending").is_ok());
    assert!(journal.exists(), "the outbox still owns this journal");
}

#[test]
fn gc_keeps_a_blob_shared_with_an_unpruned_scope() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    let shared = store.put_blob(b"identical output").expect("put");
    let root = dir.0.join("flow-runs");
    let path = root.join("r-shared.journal.1.jsonl");
    let event = |seq: u64, kind: serde_json::Value| {
        let mut event = kind;
        event["v"] = json!(1);
        event["seq"] = json!(seq);
        event["at"] = json!("2026-12-07T00:00:00.000Z");
        event["run"] = json!("r-shared");
        event
    };
    let settled = |seq: u64, step: &str| {
        event(
            seq,
            json!({
                "type": "step.settled", "step": step,
                "state": "succeeded", "output": shared,
            }),
        )
    };
    let prune = |seq: u64, step: &str| {
        event(
            seq,
            json!({
                "type": "output.pruned", "scope": "step", "step": step,
                "output": shared, "reason": "step_output",
            }),
        )
    };
    std::fs::write(
        &path,
        format!(
            "{}\n{}\n{}\n",
            settled(1, "one"),
            settled(2, "two"),
            prune(3, "one")
        ),
    )
    .expect("journal");
    assert_eq!(store.purge_unreferenced_blobs(), 0);
    assert_eq!(
        store.read_blob(&shared),
        Some(b"identical output".to_vec()),
        "a blob shared with an unpruned step is alive"
    );

    std::fs::write(
        &path,
        format!(
            "{}\n{}\n{}\n{}\n",
            settled(1, "one"),
            settled(2, "two"),
            prune(3, "one"),
            prune(4, "two")
        ),
    )
    .expect("journal");
    assert_eq!(store.purge_unreferenced_blobs(), 1);
    assert_eq!(store.read_blob(&shared), None, "pruned in every scope");
}

#[test]
fn gc_prune_scope_is_per_run_not_just_step_and_item() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    let shared = store.put_blob(b"shared item output").expect("put");
    let root = dir.0.join("flow-runs");
    let event = |run: &str, seq: u64, kind: serde_json::Value| {
        let mut event = kind;
        event["v"] = json!(1);
        event["seq"] = json!(seq);
        event["at"] = json!("2026-12-07T00:00:00.000Z");
        event["run"] = json!(run);
        event
    };
    let settled = |run: &str, seq: u64| {
        event(
            run,
            seq,
            json!({
                "type": "step.settled", "step": "each", "item": 0,
                "state": "succeeded", "output": shared,
            }),
        )
    };
    let prune = |run: &str, seq: u64| {
        event(
            run,
            seq,
            json!({
                "type": "output.pruned", "scope": "item", "step": "each", "item": 0,
                "output": shared, "reason": "loop_items",
            }),
        )
    };
    std::fs::write(
        root.join("r-a.journal.1.jsonl"),
        format!("{}\n{}\n", settled("r-a", 1), prune("r-a", 2)),
    )
    .expect("journal a");
    std::fs::write(
        root.join("r-b.journal.1.jsonl"),
        format!("{}\n", settled("r-b", 1)),
    )
    .expect("journal b");
    assert_eq!(store.purge_unreferenced_blobs(), 0);
    assert_eq!(
        store.read_blob(&shared),
        Some(b"shared item output".to_vec()),
        "run A's prune must not delete run B's identical owner"
    );

    std::fs::write(
        root.join("r-b.journal.1.jsonl"),
        format!("{}\n{}\n", settled("r-b", 1), prune("r-b", 2)),
    )
    .expect("journal b");
    assert_eq!(store.purge_unreferenced_blobs(), 1);
    assert_eq!(store.read_blob(&shared), None);
}

#[test]
fn run_ids_cannot_escape_the_directory() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    for id in ["../escape", "a/b", "a\\b", "", ".."] {
        let mut record = record("x", RunState::Queued, "2026-12-03T10:00:00.000Z");
        record.id = id.to_string();
        assert!(store.save(&record).is_err(), "{id:?} must be rejected");
    }
}

#[test]
fn the_ring_bounds_count_and_bytes() {
    let mut ring = Ring::new(3, 100_000);
    for index in 0..5 {
        ring.push(record(
            &format!("r-{index}"),
            RunState::Succeeded,
            "2026-12-03T10:00:00.000Z",
        ));
    }
    assert_eq!(ring.len(), 3);
    assert_eq!(
        ring.iter()
            .map(|record| record.id.as_str())
            .collect::<Vec<_>>(),
        ["r-2", "r-3", "r-4"]
    );

    let mut tiny = Ring::new(128, 10);
    tiny.push(record(
        "r-big",
        RunState::Succeeded,
        "2026-12-03T10:00:00.000Z",
    ));
    assert_eq!(tiny.len(), 0, "a record over the byte cap stays out");
}

#[cfg(unix)]
#[test]
fn records_are_private_to_the_service_user() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    store
        .save(&record(
            "r-1-2-3",
            RunState::Queued,
            "2026-12-03T10:00:00.000Z",
        ))
        .expect("save");
    let mode = std::fs::metadata(store.root().join("r-1-2-3.json"))
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o640);
}

#[test]
fn startup_marks_a_pending_notification_failed_without_touching_the_run() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    let mut record = finished("r-1-2-3", "2026-12-03T10:00:00.000Z");
    record.state = RunState::Failed;
    record.notification = Some(Notification {
        kind: NotificationKind::Error,
        target: "mailer.send".into(),
        state: NotificationState::Pending,
        attempts: 1,
        class: Some("timeout".into()),
        rejection: None,
        detail: None,
        started_at: "2026-12-03T10:00:00.000Z".into(),
        finished_at: None,
        output_bytes: None,
    });
    store.save(&record).expect("save");

    let repaired = store.fail_pending_notifications_except(
        "2026-12-03T11:00:00.000Z",
        &std::collections::BTreeSet::new(),
    );
    assert_eq!(repaired, vec!["r-1-2-3".to_string()]);
    let loaded = store.load("r-1-2-3").expect("load");
    assert_eq!(loaded.state, RunState::Failed, "the run state is untouched");
    let notification = loaded.notification.expect("notification");
    assert_eq!(notification.state, NotificationState::Failed);
    assert_eq!(notification.detail.as_deref(), Some("daemon restarted"));
    assert_eq!(
        notification.finished_at.as_deref(),
        Some("2026-12-03T11:00:00.000Z")
    );
}

#[test]
fn a_finished_record_can_be_removed_from_the_file_store() {
    let dir = TempDir::new();
    let store = store(&dir, 10, 7);
    store
        .save(&finished("r-1-2-3", "2026-12-03T10:00:00.000Z"))
        .expect("save");

    assert!(store.remove("r-1-2-3").expect("remove"));
    assert!(store.load("r-1-2-3").is_err(), "the file is gone");
    assert!(
        !store.remove("r-1-2-3").expect("second remove"),
        "a missing file is not an error"
    );
}

#[test]
fn the_ring_drops_one_record_without_touching_the_others() {
    let mut ring = Ring::new(4, 1_000_000);
    ring.push(finished("a", "2026-12-03T10:00:00.000Z"));
    ring.push(finished("b", "2026-12-03T10:00:01.000Z"));

    assert!(ring.remove("a"));
    assert!(ring.get("a").is_none());
    assert!(ring.get("b").is_some(), "the other record stays");
    assert!(!ring.remove("a"));
    assert_eq!(ring.len(), 1);
}

#[test]
fn ring_replace_rewrites_one_record_in_place() {
    let mut ring = Ring::new(4, 1_000_000);
    ring.push(finished("a", "2026-12-03T10:00:00.000Z"));
    let mut second = finished("b", "2026-12-03T10:00:01.000Z");
    second.notification = Some(Notification {
        kind: NotificationKind::Complete,
        target: "mailer.send".into(),
        state: NotificationState::Pending,
        attempts: 1,
        class: None,
        rejection: None,
        detail: None,
        started_at: "2026-12-03T10:00:01.000Z".into(),
        finished_at: None,
        output_bytes: None,
    });
    ring.push(second.clone());

    let mut updated = second;
    updated.notification.as_mut().expect("notification").state = NotificationState::Succeeded;
    ring.replace(updated);

    assert_eq!(ring.len(), 2);
    let held = ring.get("b").expect("record");
    assert_eq!(
        held.notification.as_ref().expect("notification").state,
        NotificationState::Succeeded
    );
}
