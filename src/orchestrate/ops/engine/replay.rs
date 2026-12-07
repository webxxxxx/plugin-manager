//! `flow.replay`：audit 时间线与 `--verify` 重算（#693，ADR-0055 §7）。
//!
//! 只读：读 journal + blob、重算表达式，不调用任何能力。verify 用记录下来的
//! reply 重算 output 映射、用恢复出来的上游输出重算 input 映射；不一致就报
//! `replay drift`。已 prune 的输出显式报 `output_pruned`，不静默 null。

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;

use crate::kernel::failure::{Problem, ProblemError};
use crate::orchestrate::ops::journal::{Event, EventKind, JournalRead};
use crate::orchestrate::ops::run::{read_blob, ActiveRun};
use crate::orchestrate::ops::store::FileStore;
use crate::platform::clock::Clock;

use super::recover::queued_fields;
use super::{Engine, FlowSource};

/// 时间线最多回多少条事件；更大的 run 只回前这么多条并置 truncated。
const MAX_TIMELINE_EVENTS: usize = 2_000;

impl Engine {
    /// `flow.replay <run> [--verify]`。只读，不改 run。
    pub fn replay(
        &self,
        id: &str,
        verify: bool,
        flows: &dyn FlowSource,
        clock: &Clock,
    ) -> Result<Value, ProblemError> {
        let read = self.journal.read(id).map_err(|error| match error {
            crate::orchestrate::ops::journal::Error::NotFound(_) => {
                Problem::UnknownService.error(format!("run {id} has no journal"))
            }
            other => Problem::Internal.error(format!("cannot read run {id} journal: {other}")),
        })?;
        let events = timeline(id, &read, &self.store);
        let total = events.len();
        let mut value = serde_json::json!({
            "run": id,
            "events": events.into_iter().take(MAX_TIMELINE_EVENTS).collect::<Vec<_>>(),
            "events_total": total,
            "truncated": total > MAX_TIMELINE_EVENTS,
            "truncations": read.truncations.iter().map(|gap| {
                serde_json::json!({"from": gap.from, "to": gap.to})
            }).collect::<Vec<_>>(),
            "gap": read.gap.map(|gap| serde_json::json!({"from": gap.from, "to": gap.to})),
        });
        if verify {
            let verified = verify_run(
                id,
                &read,
                flows,
                &self.store,
                self.budget.eval,
                self.settings.parallel_steps,
                clock,
            )?;
            value["drift"] = serde_json::json!(verified.drift);
            value["pruned"] = serde_json::json!(verified.pruned);
        }
        Ok(value)
    }
}

struct Verified {
    drift: Vec<Value>,
    pruned: Vec<Value>,
}

fn timeline(id: &str, read: &JournalRead, store: &FileStore) -> Vec<Value> {
    let mut events = Vec::new();
    if let Some(snapshot) = read.snapshot.as_ref() {
        events.push(serde_json::json!({
            "seq": snapshot.seq,
            "at": snapshot.at,
            "type": "snapshot",
            "run": id,
            "bytes": serde_json::to_vec(&snapshot.state).map(|bytes| bytes.len()).unwrap_or(0),
        }));
    }
    for event in &read.events {
        events.push(summarize(event, store));
    }
    events
}

fn summarize(event: &Event, store: &FileStore) -> Value {
    let mut row = serde_json::json!({
        "seq": event.seq,
        "at": event.at,
        "type": event.kind.type_name(),
    });
    match &event.kind {
        EventKind::RunQueued { flow, input, .. } => {
            row["flow"] = serde_json::json!(flow);
            blob_summary(&mut row, "input", input.as_deref(), store);
        }
        EventKind::StepAdmitted {
            step, join, when, ..
        } => {
            row["step"] = serde_json::json!(step);
            row["join"] = serde_json::json!(join);
            row["when"] = serde_json::json!(when);
        }
        EventKind::StepDispatched {
            step,
            target,
            attempt,
            item,
            round,
            input,
            ..
        } => {
            row["step"] = serde_json::json!(step);
            row["target"] = serde_json::json!(target);
            row["attempt"] = serde_json::json!(attempt);
            row["item"] = serde_json::json!(item);
            row["round"] = serde_json::json!(round);
            blob_summary(&mut row, "input", input.as_deref(), store);
        }
        EventKind::StepCompleted {
            step,
            attempt,
            item,
            round,
            state,
            output,
            class,
            detail,
            operator,
        } => {
            row["step"] = serde_json::json!(step);
            row["attempt"] = serde_json::json!(attempt);
            row["item"] = serde_json::json!(item);
            row["round"] = serde_json::json!(round);
            row["state"] = serde_json::json!(state);
            row["class"] = serde_json::json!(class);
            row["detail"] = serde_json::json!(detail);
            row["operator"] = serde_json::json!(operator);
            blob_summary(&mut row, "output", output.as_deref(), store);
        }
        EventKind::StepSettled {
            step,
            state,
            item,
            round,
            output,
            cached,
            resumed,
            class,
            detail,
        } => {
            row["step"] = serde_json::json!(step);
            row["state"] = serde_json::json!(state);
            row["item"] = serde_json::json!(item);
            row["round"] = serde_json::json!(round);
            row["cached"] = serde_json::json!(cached);
            row["resumed"] = serde_json::json!(resumed);
            row["class"] = serde_json::json!(class);
            row["detail"] = serde_json::json!(detail);
            blob_summary(&mut row, "output", output.as_deref(), store);
        }
        EventKind::GatePaused { step, note } | EventKind::GateApproved { step, note } => {
            row["step"] = serde_json::json!(step);
            row["note"] = serde_json::json!(note);
        }
        EventKind::RunPaused { reason, from } => {
            row["reason"] = serde_json::json!(reason);
            row["from"] = serde_json::json!(from);
        }
        EventKind::RunResumed { reason, from } => {
            row["reason"] = serde_json::json!(reason);
            row["from"] = serde_json::json!(from);
        }
        EventKind::StepRecoveryDecided {
            step,
            item,
            round,
            action,
            output,
            note,
        } => {
            row["step"] = serde_json::json!(step);
            row["item"] = serde_json::json!(item);
            row["round"] = serde_json::json!(round);
            row["action"] = serde_json::json!(action);
            row["note"] = serde_json::json!(note);
            blob_summary(&mut row, "output", output.as_deref(), store);
        }
        EventKind::RunFinished { state, error, .. } => {
            row["state"] = serde_json::json!(state);
            row["error"] = serde_json::json!(error);
        }
        EventKind::NotificationQueued { target, kind, .. } => {
            row["target"] = serde_json::json!(target);
            row["kind"] = serde_json::json!(kind);
        }
        EventKind::NotificationSent { target, .. }
        | EventKind::NotificationFailed { target, .. } => {
            row["target"] = serde_json::json!(target);
        }
        EventKind::OutputPruned {
            scope,
            step,
            item,
            output,
            reason,
        } => {
            row["scope"] = serde_json::json!(scope);
            row["step"] = serde_json::json!(step);
            row["item"] = serde_json::json!(item);
            row["reason"] = serde_json::json!(reason);
            row["output"] = serde_json::json!(output);
        }
        EventKind::JournalTruncated { from, to } => {
            row["from"] = serde_json::json!(from);
            row["to"] = serde_json::json!(to);
        }
        EventKind::RunStarted => {}
    }
    row
}

fn blob_summary(row: &mut Value, field: &str, blob: Option<&str>, store: &FileStore) {
    let Some(blob) = blob else {
        return;
    };
    match read_blob(store, blob) {
        Some(value) => {
            let bytes = crate::orchestrate::ops::json_bytes(&value);
            let (preview, truncated, _) = super::super::run::preview(&value);
            row[field] = serde_json::json!({
                "blob": blob,
                "bytes": bytes,
                "preview": preview,
                "preview_truncated": truncated,
            });
        }
        None => {
            row[field] = serde_json::json!({"blob": blob, "missing": true});
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn verify_run(
    id: &str,
    read: &JournalRead,
    flows: &dyn FlowSource,
    store: &FileStore,
    eval_caps: super::super::eval::EvalCaps,
    parallel_steps: u32,
    clock: &Clock,
) -> Result<Verified, ProblemError> {
    let Some(queued) = queued_fields(read) else {
        return Err(Problem::Invalid.error(format!("run {id} journal has no run.queued")));
    };
    let Some((flow, binding)) = flows.plan(&queued.flow) else {
        return Err(Problem::UnknownService.error(format!(
            "flow {} is no longer defined; replay verify needs it",
            queued.flow
        )));
    };
    let input = queued
        .input_value
        .clone()
        .or_else(|| {
            queued
                .input
                .as_deref()
                .and_then(|blob| read_blob(store, blob))
        })
        .unwrap_or(Value::Null);
    let binding = queued
        .binding
        .as_deref()
        .and_then(|blob| read_blob(store, blob))
        .unwrap_or(binding);
    let now = clock.now();
    let run = ActiveRun::from_journal(
        id.to_string(),
        queued.flow.clone(),
        Arc::new(flow.clone()),
        Arc::new(binding),
        input,
        queued.trigger,
        parallel_steps,
        crate::orchestrate::ops::run::RetentionSettings::default(),
        eval_caps,
        read,
        store,
        now.epoch_secs.saturating_mul(1000),
    );
    let mut drift = Vec::new();
    let mut pruned = Vec::new();
    let mut loop_items: BTreeMap<String, Option<Vec<Value>>> = BTreeMap::new();
    type ItemKey = (String, Option<u64>, Option<u64>);
    let mut settled: BTreeMap<ItemKey, Option<Value>> = BTreeMap::new();
    let mut replies: BTreeMap<ItemKey, (Option<Value>, bool)> = BTreeMap::new();

    for event in read.events_after_snapshot() {
        match &event.kind {
            EventKind::StepCompleted {
                step,
                item,
                round,
                output,
                operator,
                ..
            } => {
                let reply = output.as_deref().and_then(|blob| read_blob(store, blob));
                if output.is_some() && reply.is_none() {
                    pruned.push(serde_json::json!({"step": step, "item": item, "round": round}));
                }
                replies.insert((step.clone(), *item, *round), (reply, *operator));
            }
            EventKind::StepSettled {
                step,
                state,
                item,
                round,
                output,
                ..
            } => {
                let value = output.as_deref().and_then(|blob| read_blob(store, blob));
                if output.is_some() && value.is_none() {
                    pruned.push(serde_json::json!({"step": step, "item": item, "round": round}));
                }
                if *state == crate::orchestrate::model::run::StepState::Succeeded {
                    settled.insert((step.clone(), *item, *round), value);
                }
            }
            EventKind::StepDispatched {
                step,
                item,
                round,
                input,
                ..
            } => {
                let Some(definition) = flow.steps.iter().find(|known| &known.id == step) else {
                    drift.push(serde_json::json!({
                        "step": step,
                        "kind": "input",
                        "detail": "step is no longer in the flow definition",
                    }));
                    continue;
                };
                let recorded = input.as_deref().and_then(|blob| read_blob(store, blob));
                if input.is_some() && recorded.is_none() {
                    pruned.push(serde_json::json!({"step": step, "item": item, "round": round}));
                    continue;
                }
                let (item_value, index) = match item {
                    Some(index) => {
                        if !loop_items.contains_key(step) {
                            let items = match definition.loop_.as_ref() {
                                Some(loop_def) => {
                                    match run.eval_value(&loop_def.over, None, None) {
                                        Ok(value) => value.as_array().cloned(),
                                        Err(error) => {
                                            drift.push(serde_json::json!({
                                                "step": step, "item": item, "round": round,
                                                "kind": "input",
                                                "detail": format!(
                                                    "loop.over no longer evaluates: {}",
                                                    error.detail
                                                ),
                                            }));
                                            None
                                        }
                                    }
                                }
                                None => None,
                            };
                            loop_items.insert(step.clone(), items);
                        }
                        let value = loop_items
                            .get(step)
                            .and_then(|items| items.as_ref())
                            .and_then(|items| items.get(*index as usize))
                            .cloned();
                        (value, Some(*index as usize))
                    }
                    None => (None, None),
                };
                let expected = match run.eval_value(&definition.input, item_value.as_ref(), index) {
                    Ok(value) => value,
                    Err(error) => {
                        drift.push(serde_json::json!({
                            "step": step, "item": item, "round": round,
                            "kind": "input", "detail": error.detail,
                        }));
                        continue;
                    }
                };
                if recorded.as_ref() != Some(&expected) {
                    drift.push(serde_json::json!({
                        "step": step, "item": item, "round": round,
                        "kind": "input",
                        "recorded": recorded.as_ref().map(preview_value),
                        "recomputed": preview_value(&expected),
                    }));
                }
            }
            EventKind::OutputPruned { output, reason, .. } => {
                pruned.push(serde_json::json!({"output": output, "reason": reason}));
            }
            _ => {}
        }
    }

    // output 映射：用记录下来的 reply 重算，与 settled 的 mapped output 比。
    for ((step, item, round), recorded) in &settled {
        let Some(definition) = flow.steps.iter().find(|known| &known.id == step) else {
            continue;
        };
        let Some((reply, operator)) = replies.get(&(step.clone(), *item, *round)) else {
            continue;
        };
        if *operator {
            // 操作员给的 mapped output：没有可重算的 reply 映射。
            continue;
        }
        let Some(reply) = reply else {
            continue;
        };
        let (item_value, index) = match item {
            Some(index) => {
                if !loop_items.contains_key(step) {
                    let items = match definition.loop_.as_ref() {
                        Some(loop_def) => match run.eval_value(&loop_def.over, None, None) {
                            Ok(value) => value.as_array().cloned(),
                            Err(error) => {
                                drift.push(serde_json::json!({
                                    "step": step, "item": item, "round": round,
                                    "kind": "output",
                                    "detail": format!(
                                        "loop.over no longer evaluates: {}",
                                        error.detail
                                    ),
                                }));
                                None
                            }
                        },
                        None => None,
                    };
                    loop_items.insert(step.clone(), items);
                }
                let value = loop_items
                    .get(step)
                    .and_then(|items| items.as_ref())
                    .and_then(|items| items.get(*index as usize))
                    .cloned();
                (value, Some(*index as usize))
            }
            None => (None, None),
        };
        let expected = match definition.output.as_ref() {
            None => reply.clone(),
            Some(mapping) => match run.eval_output(mapping, reply, item_value.as_ref(), index) {
                Ok(value) => value,
                Err(error) => {
                    drift.push(serde_json::json!({
                        "step": step, "item": item, "round": round,
                        "kind": "output", "detail": error.detail,
                    }));
                    continue;
                }
            },
        };
        if recorded.as_ref() != Some(&expected) {
            drift.push(serde_json::json!({
                "step": step, "item": item, "round": round,
                "kind": "output",
                "recorded": recorded.as_ref().map(preview_value),
                "recomputed": preview_value(&expected),
            }));
        }
    }

    Ok(Verified { drift, pruned })
}

fn preview_value(value: &Value) -> Value {
    let bytes = crate::orchestrate::ops::json_bytes(value);
    let (preview, truncated, _) = super::super::run::preview(value);
    serde_json::json!({"bytes": bytes, "preview": preview, "preview_truncated": truncated})
}
