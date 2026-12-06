//! journal store/reader 的行为测试（#691）。只用临时目录，不启动 daemon。

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::json;

use super::*;
use crate::orchestrate::model::run::{NotificationKind, RunError, RunState, StepState};
use crate::platform::test_support::TempDir;

const AT: u64 = 1_700_000_000_000;

fn make_store(dir: &TempDir, config: JournalConfig) -> JournalStore {
    JournalStore::new(&dir.0, config)
}

fn paused() -> JournalConfig {
    JournalConfig {
        fsync: FsyncMode::Tick,
        limit: JournalLimit {
            max_events: 0,
            max_bytes: 0,
            on_exceed: OnExceed::Pause,
        },
    }
}

fn compacting(max_events: u64) -> JournalConfig {
    JournalConfig {
        fsync: FsyncMode::Tick,
        limit: JournalLimit {
            max_events,
            max_bytes: 0,
            on_exceed: OnExceed::Compact,
        },
    }
}

fn started() -> EventKind {
    EventKind::RunStarted
}

fn dispatched(step: &str) -> EventKind {
    EventKind::StepDispatched {
        step: step.to_string(),
        target: Some("url.get".into()),
        attempt: 1,
        item: None,
        input: Some("sha256:aa".into()),
        call: Some("c-1".into()),
        capability_version: Some("1".into()),
    }
}

fn completed(step: &str) -> EventKind {
    EventKind::StepCompleted {
        step: step.to_string(),
        attempt: 1,
        item: None,
        state: StepState::Succeeded,
        output: Some("sha256:bb".into()),
        class: None,
        detail: None,
    }
}

fn copy_journal(source: &Path, dest: &Path) {
    fs::create_dir_all(dest).expect("dest");
    for entry in fs::read_dir(source).expect("source").flatten() {
        let name = entry.file_name();
        fs::copy(entry.path(), dest.join(name)).expect("copy");
    }
}

fn segment_files(dir: &TempDir, run: &str) -> Vec<String> {
    let root = dir.0.join("flow-runs");
    let prefix = format!("{run}.journal.");
    let mut names: Vec<String> = fs::read_dir(root)
        .expect("root")
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_string();
            let rest = name.strip_prefix(&prefix)?;
            rest.strip_suffix(".jsonl")?;
            Some(name)
        })
        .collect();
    names.sort();
    names
}

#[test]
fn events_are_stamped_with_contiguous_seq_and_read_back() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    let mut writer = store.writer("r-1").expect("open");
    assert_eq!(writer.next_seq(), 1);

    let first = writer.append(started(), AT).expect("append");
    let second = writer.append(dispatched("fetch"), AT + 1).expect("append");
    let third = writer.append(completed("fetch"), AT + 2).expect("append");
    writer.commit().expect("commit");
    assert_eq!((first, second, third), (1, 2, 3));
    assert_eq!(writer.next_seq(), 4);

    let read = store.read("r-1").expect("read");
    assert_eq!(read.run, "r-1");
    assert!(read.snapshot.is_none());
    assert!(read.gap.is_none());
    assert_eq!(read.next_seq, 4);
    assert_eq!(read.events.len(), 3);
    assert_eq!(read.last_seq(), 3);
    assert!(!writer.is_poisoned());
    assert_eq!(writer.events(), 3);
    assert!(writer.bytes() > 0);
    assert_eq!(read.events[0].seq, 1);
    assert_eq!(read.events[0].run, "r-1");
    assert_eq!(read.events[0].v, SCHEMA);
    assert!(!read.events[0].at.is_empty());
    assert_eq!(read.events[1].kind.type_name(), "step.dispatched");
    assert!(read.events[1].is_forced());
    assert_eq!(read.events[2].kind.type_name(), "step.completed");

    // 文件名与 meta 是契约的一部分，不是实现细节。
    assert_eq!(segment_files(&dir, "r-1"), vec!["r-1.journal.1.jsonl"]);
    assert!(dir.0.join("flow-runs").join("r-1.journal.meta").exists());
    assert_eq!(read.events_after_snapshot().count(), 3);
}

#[test]
fn event_mode_fsyncs_forced_events_before_append_returns() {
    let dir = TempDir::new();
    let config = JournalConfig {
        fsync: FsyncMode::Event,
        limit: JournalLimit::default(),
    };
    let store = make_store(&dir, config);
    let mut writer = store.writer("r-1").expect("open");

    writer.append(dispatched("fetch"), AT).expect("append");
    assert!(
        !writer.is_dirty(),
        "event 模式：强制事件 append 返回前已经 fsync"
    );

    // 崩溃点取「append 返回、commit 之前」：event 模式的强制事件已经落盘。
    let root = store.root();
    let crash_base = dir.0.join("crash-event");
    let crash_root = crash_base.join("flow-runs");
    copy_journal(root, &crash_root);
    let crashed = JournalStore::new(&crash_base, config);
    let read = crashed.read("r-1").expect("read");
    assert_eq!(read.events.len(), 1);
    assert_eq!(read.events[0].kind.type_name(), "step.dispatched");

    writer.append(started(), AT).expect("append");
    assert!(writer.is_dirty(), "event 模式：非强制事件等 commit");
    writer.commit().expect("commit");
    assert_eq!(store.read("r-1").expect("read").events.len(), 2);
}

#[test]
fn tick_mode_only_commits_at_the_commit_point() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    let mut writer = store.writer("r-1").expect("open");
    writer.append(dispatched("fetch"), AT).expect("append");
    assert!(
        writer.is_dirty(),
        "tick 模式：强制事件先 append，等 commit 才 fsync"
    );

    // commit 前崩溃：段文件存在但尾部没有落盘，等价于丢掉未提交事件。
    let root = store.root();
    let crash_base = dir.0.join("crash-tick");
    let crash_root = crash_base.join("flow-runs");
    fs::create_dir_all(&crash_root).expect("crash");
    fs::copy(
        root.join("r-1.journal.meta"),
        crash_root.join("r-1.journal.meta"),
    )
    .expect("meta");
    let crashed = JournalStore::new(&crash_base, paused());
    let read = crashed.read("r-1").expect("read");
    assert!(read.events.is_empty(), "未 commit 的事件不进入恢复前缀");

    writer.commit().expect("commit");
    assert!(!writer.is_dirty());
    let read = store.read("r-1").expect("read");
    assert_eq!(read.events.len(), 1);
    assert_eq!(read.events[0].kind.type_name(), "step.dispatched");
}

#[test]
fn half_line_at_the_tail_is_ignored_then_repaired_on_reopen() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    let mut writer = store.writer("r-1").expect("open");
    writer.append(started(), AT).expect("append");
    writer.append(completed("fetch"), AT + 1).expect("append");
    writer.commit().expect("commit");
    drop(writer);

    let segment = dir.0.join("flow-runs").join("r-1.journal.1.jsonl");
    let mut bytes = fs::read(&segment).expect("read");
    bytes.extend_from_slice(br#"{"v":1,"seq":3,"at":"#);
    fs::write(&segment, &bytes).expect("write half line");

    let read = store.read("r-1").expect("half line is not corruption");
    assert_eq!(read.events.len(), 2);
    assert_eq!(read.next_seq, 3);
    assert!(read.tail_dropped_bytes > 0);

    // 重新打开会截掉半行，再追加从 seq 3 开始。
    let mut writer = store.writer("r-1").expect("reopen");
    assert_eq!(writer.next_seq(), 3);
    writer
        .append(started(), AT + 2)
        .expect("append after repair");
    writer.commit().expect("commit");
    let read = store.read("r-1").expect("read");
    assert_eq!(read.events.len(), 3);
    assert_eq!(read.events[2].seq, 3);
    assert_eq!(read.tail_dropped_bytes, 0);
    assert!(fs::read(&segment).expect("bytes").ends_with(b"\n"));
}

#[test]
fn a_corrupt_line_in_the_middle_fails_closed() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    let mut writer = store.writer("r-1").expect("open");
    writer.append(started(), AT).expect("append");
    writer.append(started(), AT + 1).expect("append");
    writer.commit().expect("commit");
    drop(writer);

    let segment = dir.0.join("flow-runs").join("r-1.journal.1.jsonl");
    let text = fs::read_to_string(&segment).expect("read");
    let mut lines: Vec<&str> = text.lines().collect();
    lines[1] = "not json";
    fs::write(&segment, format!("{}\n", lines.join("\n"))).expect("write");

    match store.read("r-1") {
        Err(Error::Corrupt { line, .. }) => assert_eq!(line, 2),
        other => panic!("expected a corrupt-line error, got {other:?}"),
    }
}

#[test]
fn corrupt_meta_fails_closed_for_reader_and_writer() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    drop(store.writer("r-1").expect("open"));
    let meta = dir.0.join("flow-runs").join("r-1.journal.meta");
    fs::write(&meta, b"{").expect("corrupt meta");

    assert!(matches!(store.read("r-1"), Err(Error::Meta(_))));
    assert!(matches!(store.writer("r-1"), Err(Error::Meta(_))));
}

#[test]
fn an_unexplained_seq_gap_stops_at_the_last_complete_prefix() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    let mut writer = store.writer("r-1").expect("open");
    writer.append(started(), AT).expect("append");
    writer.append(started(), AT + 1).expect("append");
    writer.append(started(), AT + 2).expect("append");
    writer.commit().expect("commit");
    drop(writer);

    // 删掉第 2 行：seq 1 之后直接是 3，没有 truncated 解释。
    let segment = dir.0.join("flow-runs").join("r-1.journal.1.jsonl");
    let text = fs::read_to_string(&segment).expect("read");
    let lines: Vec<&str> = text.lines().collect();
    fs::write(&segment, format!("{}\n{}\n", lines[0], lines[2])).expect("write");

    let read = store.read("r-1").expect("read");
    assert_eq!(read.events.len(), 1);
    assert_eq!(read.next_seq, 2);
    assert_eq!(read.gap, Some(Gap { from: 2, to: 2 }));
    assert!(matches!(
        store.writer("r-1"),
        Err(Error::Gap { from: 2, to: 2 })
    ));
}

#[test]
fn pause_and_fail_are_boundary_decisions_and_keep_the_journal() {
    let dir = TempDir::new();
    let store = make_store(
        &dir,
        JournalConfig {
            fsync: FsyncMode::Tick,
            limit: JournalLimit {
                max_events: 2,
                max_bytes: 0,
                on_exceed: OnExceed::Pause,
            },
        },
    );
    let mut writer = store.writer("r-1").expect("open");
    writer.append(dispatched("fetch"), AT).expect("append");
    assert_eq!(
        writer.boundary(None, AT).expect("boundary"),
        Boundary::Continue
    );
    writer.append(completed("fetch"), AT + 1).expect("append");
    match writer.boundary(None, AT + 1).expect("boundary") {
        Boundary::Paused(hit) => {
            assert_eq!(hit.cause, LimitCause::Events);
            assert_eq!(hit.events, 2);
        }
        other => panic!("expected pause, got {other:?}"),
    }
    // pause 不丢事件：超限后的 in-flight 批次仍可记，read 能看到。
    writer
        .append(started(), AT + 2)
        .expect("append after pause");
    writer.commit().expect("commit");
    assert_eq!(store.read("r-1").expect("read").events.len(), 3);

    let fail_store = make_store(
        &dir,
        JournalConfig {
            fsync: FsyncMode::Tick,
            limit: JournalLimit {
                max_events: 1,
                max_bytes: 0,
                on_exceed: OnExceed::Fail,
            },
        },
    );
    let mut writer = fail_store.writer("r-2").expect("open");
    writer.append(started(), AT).expect("append");
    match writer.boundary(None, AT).expect("boundary") {
        Boundary::Failed(hit) => assert_eq!(hit.cause, LimitCause::Events),
        other => panic!("expected fail, got {other:?}"),
    }
    assert_eq!(fail_store.read("r-2").expect("read").events.len(), 1);
}

#[test]
fn compact_rotates_the_segment_and_explains_the_gap() {
    let dir = TempDir::new();
    let store = make_store(&dir, compacting(3));
    let mut writer = store.writer("r-1").expect("open");
    for index in 0..4 {
        writer
            .append(dispatched(&format!("s{index}")), AT + index)
            .expect("append");
    }
    let state = json!({"steps": 4});
    match writer.boundary(Some(&state), AT + 4).expect("boundary") {
        Boundary::Compacted { from, to } => {
            assert_eq!((from, to), (1, 4));
        }
        other => panic!("expected compact, got {other:?}"),
    }

    let read = store.read("r-1").expect("read");
    let snapshot = read.snapshot.as_ref().expect("snapshot");
    assert_eq!(snapshot.seq, 4);
    assert_eq!(snapshot.state, state);
    assert_eq!(writer.segment_first(), 5);
    assert_eq!(writer.snapshot_seq(), 4);
    assert_eq!(writer.events(), 1, "只留 truncated 事件");
    assert!(writer.bytes() > 0);
    assert!(writer.limit_hit().is_none(), "compact 后计数重置");
    assert_eq!(read.truncations, vec![Truncation { from: 1, to: 4 }]);
    assert!(read.gap.is_none());
    assert_eq!(read.events.len(), 1);
    assert_eq!(read.events[0].kind.type_name(), "journal.truncated");
    assert_eq!(read.events[0].seq, 5);
    assert_eq!(read.next_seq, 6);
    assert_eq!(segment_files(&dir, "r-1"), vec!["r-1.journal.5.jsonl"]);

    // compact 之后继续追加，旧段不会复活。
    writer.append(started(), AT + 5).expect("append");
    writer.commit().expect("commit");
    let read = store.read("r-1").expect("read");
    assert_eq!(read.events.len(), 2);
    assert_eq!(read.next_seq, 7);
    assert_eq!(read.events_after_snapshot().count(), 2);
}

#[test]
fn a_step_boundary_snapshot_keeps_the_events_for_audit() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    let mut writer = store.writer("r-1").expect("open");
    writer.append(started(), AT).expect("append");
    writer.append(completed("fetch"), AT + 1).expect("append");
    let state = json!({"steps": 1});
    assert_eq!(writer.snapshot(&state, AT + 2).expect("snapshot"), 2);

    let read = store.read("r-1").expect("read");
    assert_eq!(read.snapshot.as_ref().expect("snapshot").seq, 2);
    assert_eq!(read.events.len(), 2, "snapshot 不删事件");
    assert!(read.truncations.is_empty());
    assert_eq!(read.events_after_snapshot().count(), 0);
    assert_eq!(segment_files(&dir, "r-1"), vec!["r-1.journal.1.jsonl"]);
}

#[test]
fn compact_at_the_same_seq_as_a_step_snapshot_keeps_the_snapshot() {
    let dir = TempDir::new();
    let store = make_store(&dir, compacting(2));
    let mut writer = store.writer("r-1").expect("open");
    writer.append(started(), AT).expect("append");
    writer.append(completed("fetch"), AT + 1).expect("append");
    let state = json!({"steps": 1});
    assert_eq!(writer.snapshot(&state, AT + 2).expect("snapshot"), 2);
    match writer.boundary(Some(&state), AT + 3).expect("boundary") {
        Boundary::Compacted { from, to } => assert_eq!((from, to), (1, 2)),
        other => panic!("expected compact, got {other:?}"),
    }
    let read = store.read("r-1").expect("read");
    assert_eq!(read.snapshot.as_ref().expect("snapshot").seq, 2);
    assert!(dir.0.join("flow-runs").join("r-1.snapshot.2.json").exists());
    assert_eq!(read.next_seq, 4);
}

#[test]
fn a_thousand_item_loop_compacts_and_continues() {
    let dir = TempDir::new();
    let store = make_store(&dir, compacting(500));
    let mut writer = store.writer("loop").expect("open");
    writer.append(started(), AT).expect("queued");

    let mut compactions = 0;
    for item in 0..1_000u64 {
        writer
            .append(
                EventKind::StepDispatched {
                    step: "fetch".into(),
                    target: Some("url.get".into()),
                    attempt: 1,
                    item: Some(item),
                    input: Some("sha256:aa".into()),
                    call: None,
                    capability_version: None,
                },
                AT + item,
            )
            .expect("dispatch");
        writer
            .append(
                EventKind::StepCompleted {
                    step: "fetch".into(),
                    attempt: 1,
                    item: Some(item),
                    state: StepState::Succeeded,
                    output: Some("sha256:bb".into()),
                    class: None,
                    detail: None,
                },
                AT + item,
            )
            .expect("complete");
        let state = json!({"items": item + 1});
        match writer.boundary(Some(&state), AT + item).expect("boundary") {
            Boundary::Compacted { .. } => compactions += 1,
            Boundary::Continue => {}
            other => panic!("unexpected boundary {other:?}"),
        }
    }
    writer
        .append(
            EventKind::RunFinished {
                state: RunState::Succeeded,
                error: None,
            },
            AT + 1_000,
        )
        .expect("finish");
    writer.commit().expect("commit");
    let total = writer.next_seq() - 1;
    assert_eq!(total, 2_002 + compactions, "每次 compact 多一条 truncated");
    drop(writer);

    let read = store.read("loop").expect("read");
    assert!(read.gap.is_none());
    assert_eq!(read.next_seq, total + 1);
    let snapshot = read.snapshot.expect("at least one compaction");
    assert_eq!(snapshot.seq + read.events.len() as u64, total);
    assert!(compactions >= 2, "1000 项 loop 需要多次切段");
    assert_eq!(
        read.events.last().map(|event| event.kind.type_name()),
        Some("run.finished")
    );
    assert!(!read.truncations.is_empty());

    // 重新打开后还能接着写，seq 不断。
    let mut writer = store.writer("loop").expect("reopen");
    assert_eq!(writer.next_seq(), total + 1);
    writer.append(started(), AT + 2_000).expect("append");
    writer.commit().expect("commit");
    assert_eq!(store.read("loop").expect("read").next_seq, total + 2);
}

#[test]
fn cleanup_tmp_removes_only_temporary_files() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    drop(store.writer("r-1").expect("open"));
    let root = dir.0.join("flow-runs");
    fs::write(root.join(".r-1.journal.meta.1-1.tmp"), b"x").expect("tmp");
    fs::write(root.join("keep.txt"), b"x").expect("keep");

    assert_eq!(store.cleanup_tmp().expect("cleanup"), 1);
    assert!(!root.join(".r-1.journal.meta.1-1.tmp").exists());
    assert!(root.join("keep.txt").exists());
}

#[test]
fn invalid_run_ids_are_rejected_before_touching_disk() {
    let dir = TempDir::new();
    let store = make_store(&dir, paused());
    for id in ["", "..", "a/b", "a\\b", "a..b"] {
        assert!(matches!(store.writer(id), Err(Error::InvalidRunId(_))));
        assert!(matches!(store.read(id), Err(Error::InvalidRunId(_))));
    }
}

#[test]
fn every_event_variant_round_trips_the_schema() {
    let mut needs = BTreeMap::new();
    needs.insert("a".to_string(), "succeeded".to_string());
    let kinds = vec![
        EventKind::RunQueued {
            input: Some("sha256:aa".into()),
            trigger: json!({"kind": "manual", "source": "test"}),
            revision: Some("sha256:revision".into()),
            binding: Some("sha256:binding".into()),
        },
        EventKind::RunStarted,
        EventKind::StepAdmitted {
            step: "fetch".into(),
            join: "all_success".into(),
            count: None,
            needs,
            when: Some(true),
        },
        dispatched("fetch"),
        completed("fetch"),
        EventKind::StepSettled {
            step: "fetch".into(),
            state: StepState::Succeeded,
            item: Some(1),
            output: Some("sha256:bb".into()),
            cached: false,
            resumed: false,
        },
        EventKind::GatePaused {
            step: "approve".into(),
            note: Some("wait".into()),
        },
        EventKind::GateApproved {
            step: "approve".into(),
            note: Some("ok".into()),
        },
        EventKind::RunPaused {
            reason: "gate".into(),
            from: Some("approve".into()),
        },
        EventKind::RunResumed {
            reason: Some("gate".into()),
            from: Some("approve".into()),
        },
        EventKind::StepRecoveryDecided {
            step: "fetch".into(),
            item: Some(2),
            action: RecoveryAction::Success,
            output: Some("sha256:cc".into()),
            note: Some("operator".into()),
        },
        EventKind::RunFinished {
            state: RunState::Failed,
            error: Some(RunError {
                class: "target_error".into(),
                detail: "boom".into(),
            }),
        },
        EventKind::NotificationQueued {
            target: "url.post".into(),
            kind: NotificationKind::Complete,
            idempotency_key: Some("r-1:complete".into()),
        },
        EventKind::NotificationSent {
            target: "url.post".into(),
            kind: NotificationKind::Complete,
        },
        EventKind::NotificationFailed {
            target: "url.post".into(),
            kind: NotificationKind::Error,
            class: Some("target_error".into()),
            detail: Some("boom".into()),
        },
        EventKind::OutputPruned {
            scope: PruneScope::Item,
            output: Some("sha256:dd".into()),
            reason: "loop_items".into(),
        },
        EventKind::JournalTruncated { from: 1, to: 4 },
    ];
    for kind in kinds {
        let event = Event::new(7, "2026-12-07T00:00:00.000Z".into(), "r-1".into(), kind);
        let text = serde_json::to_string(&event).expect("serialize");
        let back: Event = serde_json::from_str(&text).expect("deserialize");
        assert_eq!(back, event);
    }
}
