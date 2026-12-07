//! 从 journal 重建重跑视图（#695）。
//!
//! 控制台的 retry 投影只读 journal：snapshot 里的 record 给出 compact 之前的
//! step 状态，之后的事件补派发输入与结算状态。没有 v2 checkpoint 文件参与。

use std::collections::BTreeMap;

use serde_json::Value;

use crate::orchestrate::model::run::{RunRecord, StepState};
use crate::orchestrate::ops::journal::EventKind;
use crate::orchestrate::ops::resume::{JournalStep, JournalView};
use crate::orchestrate::ops::run::read_blob;

use super::Engine;

impl Engine {
    /// 一条 run 的 journal 视图；journal 缺失/读不了时 `None`。
    pub fn journal_view(&self, run: &str) -> Option<JournalView> {
        let read = self.journal.read(run).ok()?;
        let queued = super::recover::queued_fields(&read)?;
        let binding = queued
            .binding
            .as_deref()
            .and_then(|blob| read_blob(&self.store, blob))
            .unwrap_or(Value::Null);
        let mut steps: BTreeMap<String, JournalStep> = BTreeMap::new();
        // snapshot 里的 record 是 compact 之前的状态；事件只有 snapshot 之后的。
        if let Some(snapshot) = read.snapshot.as_ref() {
            let inputs = snapshot.state.get("inputs").and_then(Value::as_object);
            if let Some(record) = snapshot.state.get("record") {
                if let Ok(record) = serde_json::from_value::<RunRecord>(record.clone()) {
                    for step in record.steps {
                        // Pending 只表示没跑过：它不该成为控制台的重跑点。
                        if step.state == StepState::Pending {
                            continue;
                        }
                        let input = inputs
                            .and_then(|inputs| inputs.get(&step.id))
                            .and_then(Value::as_str)
                            .and_then(|blob| read_blob(&self.store, blob))
                            .unwrap_or(Value::Null);
                        steps.insert(
                            step.id,
                            JournalStep {
                                state: step.state,
                                input,
                            },
                        );
                    }
                }
            }
        }
        for event in read.events_after_snapshot() {
            match &event.kind {
                EventKind::StepDispatched {
                    step,
                    item: None,
                    input,
                    ..
                } => {
                    let entry = steps.entry(step.clone()).or_insert_with(|| JournalStep {
                        state: StepState::Running,
                        input: Value::Null,
                    });
                    if let Some(value) = input
                        .as_deref()
                        .and_then(|blob| read_blob(&self.store, blob))
                    {
                        entry.input = value;
                    }
                }
                EventKind::StepSettled {
                    step,
                    state,
                    item: None,
                    ..
                } => {
                    let entry = steps.entry(step.clone()).or_insert_with(|| JournalStep {
                        state: *state,
                        input: Value::Null,
                    });
                    entry.state = *state;
                }
                _ => {}
            }
        }
        Some(JournalView { binding, steps })
    }
}
