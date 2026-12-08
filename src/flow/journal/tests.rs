//! journal 移植后的行为测试（#720）：append/read、重开、compact 与截断标记。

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
    })
}

fn node_succeeded(node: &str) -> EventKind {
    EventKind::NodeSucceeded(NodeSucceeded {
        node: node.into(),
        attempt: 1,
        output: Some(json!({"ok": true})),
    })
}

fn succeeded() -> EventKind {
    EventKind::RunSucceeded(RunSucceeded {
        output: Some(json!({"done": true})),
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
