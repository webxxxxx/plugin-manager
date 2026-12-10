//! 事件重放与实时事件环：SSE 与断线重连需要的「快照 + Last-Event-ID 之后的事件」。
//!
//! 读取端在库内：`connect` 从 journal 重放历史；[`Hub`] 是同一批事件的进程内
//! 实时副本（worker 写、SSE 读），只保留最近 [`RING_EVENTS`] 条。实时环缺口
//! 不静默：`Feed::after` 用 `gap` 告诉读端「回到 journal 重放」。

use super::event::{Event, EventKind};
use super::journal::{JournalRead, JournalStore};
use super::run::RunView;
use super::runlog::{rebuild, LogError};

mod live;
pub use live::Hub;

/// 一次重连要发给客户端的东西。
#[derive(Debug)]
pub struct Replay {
    /// 晚加入（没有 `Last-Event-ID`）时先给的当前状态。
    pub snapshot: Option<RunView>,
    /// 要补发的事件，按 seq 递增；`journal.truncated` 这种内部事件不发给客户端。
    pub events: Vec<Event>,
    /// 已经发出去的最后一条 seq；客户端下次重连带它当 `Last-Event-ID`。
    pub last_seq: u64,
}

/// 读取 `run_id` 在 `last_event_id` 之后的事件。
///
/// `None` 表示新订阅者：先给快照，快照之后的事件才补发。`Some(seq)` 表示续传：
/// 只给 `seq` 之后的事件；如果 `seq` 之前的段已经被 compact 删掉，返回错误而
/// 不是悄悄丢事件。
pub fn connect(
    store: &JournalStore,
    run_id: &str,
    last_event_id: Option<u64>,
) -> Result<Replay, LogError> {
    let read = store.read(run_id)?;
    if read.gap.is_some() {
        return Err(LogError::Corrupt("journal 有缺口，不能保证重放完整".into()));
    }
    let after = last_event_id.unwrap_or(0);
    if last_event_id.is_some() && after.saturating_add(1) < retained_from(&read) {
        return Err(LogError::Corrupt(format!(
            "run {run_id} 在 seq {after} 之前的段已被 compact，无法续传"
        )));
    }

    let snapshot = match last_event_id {
        None => Some(rebuild(&read)?),
        Some(_) => None,
    };
    let since = snapshot.as_ref().map(|view| view.last_seq).unwrap_or(after);
    let events: Vec<Event> = read
        .events
        .into_iter()
        .filter(|event| event.seq > since)
        .filter(|event| !matches!(event.kind, EventKind::JournalTruncated(_)))
        .collect();
    let last_seq = events
        .last()
        .map(|event| event.seq)
        .or_else(|| snapshot.as_ref().map(|view| view.last_seq))
        .unwrap_or(after);
    Ok(Replay {
        snapshot,
        events,
        last_seq,
    })
}

/// compact 之后 journal 还保留的最早 seq；没有截断记录时是 1。
fn retained_from(read: &JournalRead) -> u64 {
    read.truncations
        .last()
        .map(|truncation| truncation.to + 1)
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::event::{NodeStarted, NodeSucceeded, RunQueued, RunSucceeded};
    use crate::flow::journal::{Boundary, FsyncMode, JournalConfig, JournalLimit, OnExceed};
    use crate::flow::runlog::RunLog;
    use crate::platform::test_support::TempDir;
    use serde_json::json;

    const AT: u64 = 1_700_000_000_000;

    fn paused() -> JournalConfig {
        JournalConfig {
            fsync: FsyncMode::Tick,
            limit: JournalLimit {
                max_events: 0,
                max_bytes: 0,
                on_exceed: OnExceed::Pause,
            },
            ..JournalConfig::default()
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
            ..JournalConfig::default()
        }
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

    fn started_run() -> (TempDir, JournalStore, RunLog) {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        let mut log = RunLog::create(&store, "r-1", queued(), AT).expect("log");
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "a".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("node started");
        log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "a".into(),
                attempt: 1,
                output: None,
                blob: None,
                preview: None,
                cached: false,
            }),
            AT,
        )
        .expect("node succeeded");
        (dir, store, log)
    }

    #[test]
    fn a_new_subscriber_gets_a_snapshot_and_later_events_only() {
        let (_dir, store, mut log) = started_run();
        log.append(
            EventKind::RunSucceeded(RunSucceeded {
                output: None,
                blob: None,
                preview: None,
                partial: false,
            }),
            AT,
        )
        .expect("done");
        log.commit().expect("commit");

        let replay = connect(&store, "r-1", None).expect("replay");
        let snapshot = replay.snapshot.expect("snapshot");
        assert_eq!(snapshot.last_seq, replay.last_seq);
        assert!(replay.events.is_empty());
        assert_eq!(replay.last_seq, 5);
    }

    #[test]
    fn a_reconnect_only_gets_events_after_its_last_id() {
        let (_dir, store, mut log) = started_run();
        log.append(
            EventKind::RunSucceeded(RunSucceeded {
                output: None,
                blob: None,
                preview: None,
                partial: false,
            }),
            AT,
        )
        .expect("done");
        log.commit().expect("commit");

        let replay = connect(&store, "r-1", Some(3)).expect("replay");
        assert!(replay.snapshot.is_none());
        assert_eq!(
            replay
                .events
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            vec![4, 5]
        );
        assert_eq!(replay.last_seq, 5);
    }

    #[test]
    fn reconnecting_after_a_snapshot_loses_no_event() {
        let (_dir, store, mut log) = started_run();
        let first = connect(&store, "r-1", None).expect("first");
        assert_eq!(first.last_seq, 4);

        log.append(
            EventKind::RunSucceeded(RunSucceeded {
                output: None,
                blob: None,
                preview: None,
                partial: false,
            }),
            AT,
        )
        .expect("done");
        log.commit().expect("commit");

        let second = connect(&store, "r-1", Some(first.last_seq)).expect("second");
        assert_eq!(
            second
                .events
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            vec![5]
        );
    }

    #[test]
    fn an_unknown_run_is_an_error() {
        let (_dir, store, _log) = started_run();
        assert!(connect(&store, "missing", None).is_err());
    }

    #[test]
    fn a_client_ahead_of_the_journal_does_not_overflow() {
        let (_dir, store, _log) = started_run();
        let replay = connect(&store, "r-1", Some(u64::MAX)).expect("replay");
        assert!(replay.events.is_empty());
        assert_eq!(replay.last_seq, u64::MAX);
    }

    #[test]
    fn reconnecting_into_a_compacted_range_is_rejected() {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, compacting(2));
        let mut log = RunLog::create(&store, "r-1", queued(), AT).expect("log");
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "a".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("node started");
        let boundary = log.boundary(AT).expect("boundary");
        assert!(matches!(boundary, Boundary::Compacted { .. }));
        log.commit().expect("commit");

        let error = connect(&store, "r-1", Some(0)).expect_err("compacted");
        assert!(matches!(error, LogError::Corrupt(_)));
        // 新订阅者仍能从 compact 后的 snapshot 起读。
        assert!(connect(&store, "r-1", None).is_ok());
    }

    #[test]
    fn truncated_events_are_not_sent_to_clients() {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, compacting(2));
        let mut log = RunLog::create(&store, "r-1", queued(), AT).expect("log");
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "a".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("node started");
        log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "a".into(),
                attempt: 1,
                output: None,
                blob: None,
                preview: None,
                cached: false,
            }),
            AT,
        )
        .expect("node succeeded");
        log.boundary(AT).expect("boundary");
        log.append(
            EventKind::RunSucceeded(RunSucceeded {
                output: Some(json!({"ok": true})),
                blob: None,
                preview: None,
                partial: false,
            }),
            AT,
        )
        .expect("done");
        log.commit().expect("commit");

        let replay = connect(&store, "r-1", Some(log.view().last_seq - 1)).expect("replay");
        assert!(replay
            .events
            .iter()
            .all(|event| !matches!(event.kind, EventKind::JournalTruncated(_))));
    }
}
