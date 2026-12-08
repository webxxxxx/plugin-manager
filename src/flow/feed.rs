//! 事件重放：SSE 与断线重连需要的「快照 + Last-Event-ID 之后的事件」。
//!
//! P1-A 只做库内的读取端；HTTP 传输与实时追加归 P4——那时 daemon 持有
//! `RunLog`，`connect` 先把 replay 交给客户端，随后的 append 再推过去。

use super::event::Event;
use super::journal::{JournalRead, JournalStore};
use super::run::RunView;
use super::runlog::{replay, LogError};

/// 一次重连要发给客户端的东西。
pub struct Replay {
    /// 晚加入（没有 `Last-Event-ID`）时先给的当前状态。
    pub snapshot: Option<RunView>,
    /// `last_event_id` 之后的事件，按 seq 递增。
    pub events: Vec<Event>,
    /// 客户端下次重连应该带上的 seq。
    pub next_seq: u64,
}

/// 读取 `run_id` 在 `last_event_id` 之后的事件。
///
/// `None` 表示新订阅者：先给快照，再给 journal 里还保留的全部事件。`Some(seq)`
/// 表示续传：只给 `seq` 之后的事件；如果 `seq` 之前的段已经被 compact 删掉，
/// 返回错误而不是悄悄丢事件。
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
    if after + 1 < retained_from(&read) {
        return Err(LogError::Corrupt(format!(
            "run {run_id} 在 seq {after} 之前的段已被 compact，无法续传"
        )));
    }
    let snapshot = match last_event_id {
        None => Some(replay(store, run_id)?),
        Some(_) => None,
    };
    let events = read
        .events
        .into_iter()
        .filter(|event| event.seq > after)
        .collect();
    Ok(Replay {
        snapshot,
        events,
        next_seq: read.next_seq,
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
    use crate::flow::journal::{FsyncMode, JournalConfig, JournalLimit, OnExceed};
    use crate::flow::runlog::RunLog;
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

    fn finished_run() -> (TempDir, JournalStore) {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        let mut log = RunLog::create(
            &store,
            "r-1",
            RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input: None,
                trigger: None,
                bindings: None,
            },
            AT,
        )
        .expect("log");
        log.append(crate::flow::event::EventKind::RunStarted, AT)
            .expect("started");
        log.append(
            crate::flow::event::EventKind::NodeStarted(NodeStarted {
                node: "a".into(),
                attempt: 1,
            }),
            AT,
        )
        .expect("node started");
        log.append(
            crate::flow::event::EventKind::NodeSucceeded(NodeSucceeded {
                node: "a".into(),
                attempt: 1,
                output: Some(serde_json::json!({"ok": true})),
            }),
            AT,
        )
        .expect("node succeeded");
        log.append(
            crate::flow::event::EventKind::RunSucceeded(RunSucceeded { output: None }),
            AT,
        )
        .expect("run succeeded");
        log.commit().expect("commit");
        (dir, store)
    }

    #[test]
    fn a_new_subscriber_gets_a_snapshot_and_every_retained_event() {
        let (_dir, store) = finished_run();
        let replay = connect(&store, "r-1", None).expect("replay");
        let snapshot = replay.snapshot.expect("snapshot");
        assert_eq!(snapshot.status, crate::flow::run::RunStatus::Succeeded);
        assert_eq!(snapshot.last_seq, replay.next_seq - 1);
        assert_eq!(
            replay
                .events
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            (1..replay.next_seq).collect::<Vec<_>>()
        );
    }

    #[test]
    fn a_reconnect_only_gets_events_after_its_last_id() {
        let (_dir, store) = finished_run();
        let all = store.read("r-1").expect("read").events;
        let replay = connect(&store, "r-1", Some(all[1].seq)).expect("replay");
        assert!(replay.snapshot.is_none());
        assert_eq!(replay.events, all[2..].to_vec());
    }

    #[test]
    fn reconnecting_twice_loses_no_event() {
        let (_dir, store) = finished_run();
        let all = store.read("r-1").expect("read").events;
        let first = connect(&store, "r-1", None).expect("first");
        let seen = first.events[0].seq;
        let second = connect(&store, "r-1", Some(seen)).expect("second");
        let mut combined = first.events[..1].to_vec();
        combined.extend(second.events);
        assert_eq!(combined, all);
    }

    #[test]
    fn an_unknown_run_is_an_error() {
        let (_dir, store) = finished_run();
        assert!(connect(&store, "missing", None).is_err());
    }
}
