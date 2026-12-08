//! journal 移植后的行为测试（#720）：append/read、重开、compact、截断与失败路径。

use std::fs;
use std::io::Write as _;

use serde_json::json;

use super::*;
use crate::flow::event::{EventKind, NodeStarted, NodeSucceeded, RunQueued, RunSucceeded};
use crate::platform::test_support::TempDir;

const AT: u64 = 1_700_000_000_000;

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

fn queued() -> EventKind {
    EventKind::RunQueued(RunQueued {
        flow: "demo".into(),
        version: "1.0.0".into(),
        input: Some(json!({"x": 1})),
        params: None,
        trigger: None,
        bindings: None,
    })
}

fn started() -> EventKind {
    EventKind::RunStarted
}

fn node_started(node: &str) -> EventKind {
    EventKind::NodeStarted(NodeStarted {
        node: node.into(),
        attempt: 1,
        admission: None,
    })
}

fn node_succeeded(node: &str) -> EventKind {
    EventKind::NodeSucceeded(NodeSucceeded {
        node: node.into(),
        attempt: 1,
        output: Some(json!({"ok": true})),
        cached: false,
    })
}

fn succeeded() -> EventKind {
    EventKind::RunSucceeded(RunSucceeded {
        output: Some(json!({"done": true})),
        partial: false,
    })
}

#[test]
fn events_round_trip_and_survive_a_reopen() {
    let dir = TempDir::new();
    {
        let store = JournalStore::new(&dir.0, paused());
        let mut writer = store.writer("r-1").expect("writer");
        writer.append(queued(), AT).expect("append");
        writer.append(started(), AT).expect("append");
        writer.append(node_started("fetch"), AT).expect("append");
        writer.commit().expect("commit");
    }

    let store = JournalStore::new(&dir.0, paused());
    let read = store.read("r-1").expect("read");
    assert_eq!(read.events.len(), 3);
    assert_eq!(read.events[0].seq, 1);
    assert_eq!(read.events[0].run_id, "r-1");
    assert_eq!(read.events[2].seq, 3);
    assert!(read.gap.is_none());
    assert!(read.snapshot.is_none());
    assert_eq!(read.next_seq, 4);
}

#[test]
fn a_compacted_journal_keeps_a_snapshot_and_a_truncation_marker() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, compacting(2));
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.append(started(), AT).expect("append");
    writer.append(node_started("fetch"), AT).expect("append");

    let state = json!({"status": "running", "nodes": {"fetch": "started"}});
    let boundary = writer.boundary(Some(&state), AT).expect("boundary");
    assert!(matches!(boundary, Boundary::Compacted { .. }));

    writer.append(node_succeeded("fetch"), AT).expect("append");
    writer.append(succeeded(), AT).expect("append");
    writer.commit().expect("commit");

    let read = store.read("r-1").expect("read");
    let snapshot = read.snapshot.expect("snapshot");
    assert_eq!(snapshot.state, state);
    assert!(read
        .truncations
        .iter()
        .any(|truncation| truncation.to == snapshot.seq));
    assert!(read.events.iter().all(|event| event.seq > snapshot.seq));
    assert!(read
        .events
        .iter()
        .any(|event| event.seq == read.next_seq - 1));
    assert!(read.gap.is_none());
}

#[test]
fn append_after_reopen_continues_the_sequence() {
    let dir = TempDir::new();
    {
        let store = JournalStore::new(&dir.0, paused());
        let mut writer = store.writer("r-1").expect("writer");
        writer.append(queued(), AT).expect("append");
        writer.commit().expect("commit");
    }
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    let event = writer.append(started(), AT).expect("append");
    writer.commit().expect("commit");
    assert_eq!(event.seq, 2);
    assert_eq!(event.kind, EventKind::RunStarted);

    let read = store.read("r-1").expect("read");
    assert_eq!(read.events.len(), 2);
    assert_eq!(read.events[1].kind, EventKind::RunStarted);
}

#[test]
fn unsafe_run_ids_are_rejected() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    assert!(matches!(
        store.writer("../escape"),
        Err(Error::InvalidRunId(_))
    ));
    assert!(matches!(store.writer(""), Err(Error::InvalidRunId(_))));
}

fn segment_file(dir: &TempDir, run: &str, first_seq: u64) -> std::path::PathBuf {
    dir.0.join(format!("{run}.journal.{first_seq}.jsonl"))
}

fn big_queued() -> EventKind {
    EventKind::RunQueued(RunQueued {
        flow: "demo".into(),
        version: "1.0.0".into(),
        input: Some(json!("x".repeat(70 * 1024))),
        params: None,
        trigger: None,
        bindings: None,
    })
}

#[test]
fn an_oversized_event_is_rejected() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    let error = writer.append(big_queued(), AT).expect_err("too large");
    assert!(matches!(error, Error::EventTooLarge { .. }));
}

#[test]
fn a_corrupt_segment_line_is_reported() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.commit().expect("commit");
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(segment_file(&dir, "r-1", 1))
        .expect("open");
    file.write_all(b"{not json}\n").expect("write");
    drop(file);
    let error = store.read("r-1").expect_err("corrupt");
    assert!(matches!(error, Error::Corrupt { .. }));
}

#[test]
fn a_broken_meta_is_reported() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.commit().expect("commit");
    fs::write(dir.0.join("r-1.journal.meta"), b"not json").expect("write meta");
    let error = store.read("r-1").expect_err("meta");
    assert!(matches!(error, Error::Meta { .. }));
}

#[test]
fn an_event_of_another_run_is_reported() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.commit().expect("commit");
    let path = segment_file(&dir, "r-1", 1);
    let text = fs::read_to_string(&path).expect("read");
    fs::write(
        &path,
        text.replace("\"run_id\":\"r-1\"", "\"run_id\":\"r-2\""),
    )
    .expect("write");
    let error = store.read("r-1").expect_err("mismatch");
    assert!(matches!(error, Error::RunMismatch { .. }));
}

#[test]
fn a_sequence_gap_is_reported() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, paused());
    let mut writer = store.writer("r-1").expect("writer");
    writer.append(queued(), AT).expect("append");
    writer.append(started(), AT).expect("append");
    writer.commit().expect("commit");
    let path = segment_file(&dir, "r-1", 1);
    let text = fs::read_to_string(&path).expect("read");
    fs::write(&path, text.replacen("\"seq\":2", "\"seq\":5", 1)).expect("write");
    let read = store.read("r-1").expect("read");
    assert_eq!(read.gap.map(|gap| (gap.from, gap.to)), Some((2, 4)));
}
