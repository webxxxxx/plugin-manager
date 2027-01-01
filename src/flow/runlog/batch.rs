use crate::flow::event::{Event, EventKind, RecoveryAction};
use crate::flow::run::{apply, RunView, VIEW_INLINE_BUDGET_BYTES};
use crate::flow::work::is_work_event;
use crate::platform::clock::iso8601;

use super::{inline_payload_bytes, project, serialized_len, Envelope, LogError, RunLog};

impl RunLog {
    /// 一次投影校验并写入多条事件；任何一条投影/尺寸失败都不会先写前一条。
    pub fn append_many(
        &mut self,
        kinds: Vec<EventKind>,
        epoch_ms: u64,
    ) -> Result<Vec<Event>, LogError> {
        if kinds.is_empty() {
            return Ok(Vec::new());
        }
        let at = iso8601(epoch_ms);
        let mut view = self.view.clone();
        let mut work = self.work.clone();
        let mut inline_bytes = self.inline_bytes;
        let mut seq = self.writer.next_seq();
        let base_seq = seq;
        let mut projected = Vec::with_capacity(kinds.len());
        for kind in kinds {
            let envelope = Envelope {
                seq,
                at: at.clone(),
                run_id: &self.run_id,
                max_event_bytes: self.writer.max_event_bytes(),
            };
            let previous = previous_inline_bytes(&view, &kind);
            let remaining =
                VIEW_INLINE_BUDGET_BYTES.saturating_sub(inline_bytes.saturating_sub(previous));
            let kind = project(
                kind,
                &self.store,
                &self.run_id,
                self.store.output_inline_bytes(),
                remaining,
                &envelope,
            )?;
            let candidate = Event::new(seq, at.clone(), self.run_id.clone(), kind.clone());
            apply(&mut view, &candidate)?;
            if is_work_event(&candidate.kind) {
                work.apply(&candidate)?;
            }
            inline_bytes =
                inline_bytes.saturating_sub(previous) + inline_payload_bytes(&candidate.kind);
            projected.push(kind);
            seq += 1;
        }
        let events = self.writer.append_batch(projected, epoch_ms)?;
        debug_assert_eq!(events.len() as u64, seq - base_seq);
        for (index, event) in events.iter().enumerate() {
            debug_assert_eq!(event.seq, base_seq + index as u64);
        }
        self.view = view;
        self.work = work;
        self.inline_bytes = inline_bytes;
        for event in &events {
            self.notify(event);
        }
        Ok(events)
    }
}

fn previous_inline_bytes(view: &RunView, kind: &EventKind) -> usize {
    let node = match kind {
        EventKind::NodeStarted(started) => {
            return view.nodes.get(&started.node).map_or(0, |node| {
                node.input.as_ref().map_or(0, serialized_len)
                    + node.output.as_ref().map_or(0, serialized_len)
            });
        }
        EventKind::NodeSucceeded(succeeded) => Some(&succeeded.node),
        EventKind::NodeRecovered(recovered) if recovered.action == RecoveryAction::Success => {
            Some(&recovered.node)
        }
        _ => None,
    };
    match node {
        Some(node) => view
            .nodes
            .get(node)
            .and_then(|node| node.output.as_ref())
            .map_or(0, serialized_len),
        None => match kind {
            EventKind::RunSucceeded(_) => view.output.as_ref().map_or(0, serialized_len),
            _ => 0,
        },
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::flow::event::{RunQueued, SignalQueued};
    use crate::flow::journal::{JournalConfig, JournalStore};
    use crate::platform::test_support::TempDir;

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

    fn signal(name: &str, payload: Value) -> EventKind {
        EventKind::SignalQueued(SignalQueued {
            name: name.into(),
            key: None,
            payload,
        })
    }

    #[test]
    fn append_many_writes_one_batch_with_consecutive_sequences() {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.path(), JournalConfig::default());
        let mut log = RunLog::create(&store, "r-1", queued(), 1).expect("create");
        let events = log
            .append_many(
                vec![signal("a", Value::Null), signal("b", json!({"x": 1}))],
                2,
            )
            .expect("batch");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].seq + 1, events[1].seq);
        assert_eq!(log.view().last_seq, events[1].seq);
        assert_eq!(log.view().mailbox.len(), 2);
        assert_eq!(store.read("r-1").expect("read").events.len(), 3);
    }

    #[test]
    fn a_too_large_later_event_prevents_the_whole_batch_from_writing() {
        let dir = TempDir::new();
        let store = JournalStore::new(
            &dir.path(),
            JournalConfig {
                max_event_bytes: 512,
                ..JournalConfig::default()
            },
        );
        let mut log = RunLog::create(&store, "r-1", queued(), 1).expect("create");
        let before = log.view().last_seq;
        let result = log.append_many(
            vec![
                signal("small", Value::Null),
                signal("big", json!("x".repeat(1024))),
            ],
            2,
        );
        assert!(result.is_err());
        assert_eq!(log.view().last_seq, before);
        assert!(log.view().mailbox.is_empty());
        assert_eq!(store.read("r-1").expect("read").events.len(), 1);
        // EventTooLarge 不毒化 writer：没有留下半批事件，仍可继续写一条小事件。
        log.append(signal("after", Value::Null), 3)
            .expect("writer still usable");
        assert_eq!(store.read("r-1").expect("read").events.len(), 2);
    }
}
