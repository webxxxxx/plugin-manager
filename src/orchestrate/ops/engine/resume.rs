//! journal 驱动的 `flow.resume`（#693）：用记录的上游输出重跑下游，产出新 run。
//!
//! 不再依赖 v2 checkpoint：旧 run 的 mapped output 从 `step.settled` 读，
//! `--from step#item` 时 loop step 的前缀 item 复用 item 输出。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::Value;

use crate::kernel::failure::Problem;
use crate::kernel::failure::ProblemError;
use crate::orchestrate::model::run::{RunRecord, StepState, Trigger};
use crate::orchestrate::model::Flow;
use crate::orchestrate::ops::journal::{EventKind, JournalRead, PruneScope};
use crate::orchestrate::ops::resume::{holds_stream, rerun_steps_from};
use crate::orchestrate::ops::run::{read_blob, ItemSeed};
use crate::platform::clock::Clock;

use super::recover::queued_fields;
use super::Engine;

impl Engine {
    /// 从一个已终态 run 的 journal 恢复：继承闭包外的输出，重跑 `from` 及下游。
    #[allow(clippy::too_many_arguments)]
    pub fn resume_from_journal(
        &mut self,
        record: &RunRecord,
        flow: Flow,
        binding: Value,
        from: Option<&str>,
        force: bool,
        clock: &Clock,
    ) -> Result<String, ProblemError> {
        if !record.state.is_finished() {
            return Err(Problem::Conflict.error(format!(
                "run {} is still active; resume needs a finished run",
                record.id
            )));
        }
        let read = self.journal.read(&record.id).map_err(|error| match error {
            crate::orchestrate::ops::journal::Error::NotFound(_) => {
                Problem::Invalid.error(format!("run {} has no journal", record.id))
            }
            other => {
                Problem::Internal.error(format!("cannot read run {} journal: {other}", record.id))
            }
        })?;
        if read.gap.is_some() {
            // 没有 compact 解释的缺号：历史不完整，拒绝重跑而不是猜。
            return Err(Problem::Conflict.error(format!(
                "run {} journal has an unexplained gap; resume refused",
                record.id
            )));
        }
        let Some(queued) = queued_fields(&read) else {
            return Err(
                Problem::Invalid.error(format!("run {} journal has no run.queued", record.id))
            );
        };
        // 定义变了就拒绝：旧记录里的输出不能安全地解释到新定义上。
        let recorded_binding = queued
            .binding
            .as_deref()
            .and_then(|blob| read_blob(&self.store, blob));
        if recorded_binding.as_ref() != Some(&binding) {
            return Err(Problem::Conflict
                .error("the flow definition changed since this run; resume refused"));
        }
        let input = queued
            .input_value
            .clone()
            .or_else(|| {
                queued
                    .input
                    .as_deref()
                    .and_then(|blob| read_blob(&self.store, blob))
            })
            .unwrap_or(Value::Null);

        let (target_step, target_item) = parse_target(record, &flow, from)?;
        let settlements = settlements(&read, &self.store);
        // snapshot 里的成功结算也算「有成功记录」：否则 rerun 集合会把 compact
        // 删掉的前缀全当成没跑过，静默重跑上游。
        let compacted = compacted_prefix(&read)?;
        let mut succeeded = settlements.succeeded.clone();
        succeeded.extend(compacted.iter().cloned());
        let rerun = rerun_steps_from(&flow, &target_step, &succeeded);
        // 已 prune 的输出不能被继承：显式拒绝，不静默重跑（ADR-0055 §8）。
        if let Some(step) = settlements
            .pruned
            .iter()
            .find(|step| !rerun.contains(*step))
        {
            return Err(Problem::Conflict.error(format!(
                "output_pruned: step {step}'s recorded output is gone; pass --from to re-run it"
            )));
        }
        // compact 删掉的前缀：这些 step 只在 snapshot record 里留下结算，
        // 保留段里已经没有可继承的 journal 事件。静默丢下它们会让上游重跑，
        // 所以显式拒绝；#697 才会从 snapshot 继承 output。
        if let Some(step) = compacted.iter().find(|step| !rerun.contains(*step)) {
            return Err(Problem::Conflict.error(format!(
                "step {step} settled inside the journal interval removed by compaction; \
                 its output cannot be inherited; resume refused (use --from {step} to re-run it)"
            )));
        }
        // $stream 输入不能 resume（#592）：按记录下来的派发输入检查。
        for (step, input) in settlements.inputs.iter() {
            if rerun.contains(step) && holds_stream(input) {
                return Err(Problem::Conflict.error(format!(
                    "step {step} has a $stream input; it cannot be resumed"
                )));
            }
        }
        let inherited: BTreeMap<String, (Value, Option<String>)> = settlements
            .outputs
            .iter()
            .filter(|(id, _)| !rerun.contains(*id))
            .map(|(id, (value, blob))| (id.clone(), (value.clone(), blob.clone())))
            .collect();

        let new_id = self
            .submit_shared(
                record.flow.clone(),
                Arc::new(flow),
                Arc::new(binding),
                input,
                Trigger::Manual {
                    source: format!("resume:{}", record.id),
                },
                None,
                clock,
            )
            .map_err(|failure| Problem::Internal.error(failure.detail))?;
        let item_seeds = settlements
            .items
            .get(&target_step)
            .cloned()
            .unwrap_or_default();
        let attempts = settlements
            .attempts
            .get(&target_step)
            .cloned()
            .unwrap_or_default();
        let Some(run) = self.runs.get_mut(&new_id) else {
            return Err(
                Problem::Internal.error(format!("resumed run {new_id} disappeared before seeding"))
            );
        };
        run.record.resumed_from = Some(record.id.clone());
        run.record.resumed_step = Some(target_step.clone());
        run.record.resumed_item = target_item.map(|item| item as u64);
        run.record.resumed_force = force;
        run.seed_inherited(&inherited);
        if let Some(item) = target_item {
            run.seed_loop_from(&target_step, item, &item_seeds, &attempts)
                .map_err(|detail| Problem::Invalid.error(detail))?;
        }
        if let Err(error) = self.store.save(&run.record) {
            return Err(Problem::Internal
                .error(format!("resumed run {new_id} record write failed: {error}")));
        }
        Ok(new_id)
    }
}

/// 把 `--from` 解析成 (step, item)；缺省从记录里找失败/未完成的那个 step。
fn parse_target(
    record: &RunRecord,
    flow: &Flow,
    from: Option<&str>,
) -> Result<(String, Option<usize>), ProblemError> {
    let (step, item) = match from {
        Some(text) => match text.split_once('#') {
            Some((step, item)) => {
                let index = item.parse::<usize>().map_err(|_| {
                    Problem::Invalid
                        .error(format!("resume --from item must be a number, got {item:?}"))
                })?;
                (step.to_string(), Some(index))
            }
            None => (text.to_string(), None),
        },
        None => {
            let step = record
                .steps
                .iter()
                .find(|step| step.state == StepState::Failed)
                .or_else(|| record.steps.iter().find(|step| !step.state.is_settled()))
                .map(|step| step.id.clone())
                .ok_or_else(|| {
                    Problem::Conflict.error(format!(
                        "run {} has no failed or interrupted step; pass --from",
                        record.id
                    ))
                })?;
            (step, None)
        }
    };
    let Some(definition) = flow.step(&step) else {
        return Err(Problem::Invalid.error(format!("step {step} is not in this flow")));
    };
    if item.is_some() {
        if definition.loop_.is_none() {
            return Err(Problem::Invalid.error(format!(
                "step {step} is not a loop step; --from step#item needs one"
            )));
        }
        if definition.repeat.is_some() {
            return Err(Problem::Invalid.error(format!(
                "step {step} is a repeat step; item resume is not supported"
            )));
        }
    }
    Ok((step, item))
}

#[derive(Default)]
struct Settlements {
    /// step 的最终 mapped output（settled{item: None, state: Succeeded}）。
    outputs: BTreeMap<String, (Value, Option<String>)>,
    /// 记录里成功结算过的 step（含输出已 prune 的）：它们不该因为「输出没在
    /// outputs 里」被误算进重跑集（#694）。
    succeeded: BTreeSet<String>,
    /// loop step 的逐项结算。
    items: BTreeMap<String, BTreeMap<usize, ItemSeed>>,
    /// loop step 的逐项 attempt（派发次数）。
    attempts: BTreeMap<String, BTreeMap<usize, u32>>,
    /// 每个 step 最后一次派发的 mapped input（$stream 检查用）。
    inputs: BTreeMap<String, Value>,
    /// 记录里成功但 blob 已不在的 step（prune）。
    pruned: BTreeSet<String>,
}

fn settlements(
    read: &JournalRead,
    store: &crate::orchestrate::ops::store::FileStore,
) -> Settlements {
    let mut settlements = Settlements::default();
    // 先收逻辑 prune：`output.pruned` 写在 settled 之后，blob 可能还在盘上
    // （GC 尚未跑），所以不能只看「blob 是否读得回」（#694）。
    let mut pruned_steps: BTreeSet<String> = BTreeSet::new();
    let mut pruned_items: BTreeMap<String, BTreeSet<usize>> = BTreeMap::new();
    let mut pruned_run = false;
    for event in read.events_after_snapshot() {
        let EventKind::OutputPruned {
            scope, step, item, ..
        } = &event.kind
        else {
            continue;
        };
        match scope {
            PruneScope::Item => {
                if let Some(index) = item {
                    pruned_items
                        .entry(step.clone())
                        .or_default()
                        .insert(*index as usize);
                }
            }
            PruneScope::Step => {
                pruned_steps.insert(step.clone());
            }
            PruneScope::Run => pruned_run = true,
        }
    }
    // snapshot 里的派发输入（#695）：compact 删掉了旧 segment，$stream 门
    // 不能因为输入事件不在了就失效。
    if let Some(inputs) = read
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.state.get("inputs"))
        .and_then(Value::as_object)
    {
        for (step, blob) in inputs {
            if let Some(value) = blob.as_str().and_then(|blob| read_blob(store, blob)) {
                settlements.inputs.insert(step.clone(), value);
            }
        }
    }
    for event in read.events_after_snapshot() {
        match &event.kind {
            EventKind::StepDispatched {
                step,
                item,
                input,
                attempt,
                ..
            } => {
                if let Some(value) = input.as_deref().and_then(|blob| read_blob(store, blob)) {
                    settlements.inputs.insert(step.clone(), value);
                }
                if let Some(index) = item {
                    let attempts = settlements
                        .attempts
                        .entry(step.clone())
                        .or_default()
                        .entry(*index as usize)
                        .or_insert(0);
                    *attempts = (*attempts).max(*attempt);
                }
            }
            EventKind::StepSettled {
                step,
                state,
                item,
                output,
                class,
                detail,
                ..
            } => {
                let value = output.as_deref().and_then(|blob| read_blob(store, blob));
                match item {
                    Some(index) => {
                        let logical = pruned_items
                            .get(step)
                            .is_some_and(|indices| indices.contains(&(*index as usize)));
                        settlements.items.entry(step.clone()).or_default().insert(
                            *index as usize,
                            ItemSeed {
                                state: *state,
                                value,
                                blob: output.clone(),
                                class: class.clone(),
                                detail: detail.clone(),
                                pruned: logical,
                            },
                        );
                    }
                    None => {
                        if *state != StepState::Succeeded {
                            continue;
                        }
                        settlements.succeeded.insert(step.clone());
                        if pruned_steps.contains(step) {
                            settlements.pruned.insert(step.clone());
                            continue;
                        }
                        match value {
                            Some(value) => {
                                settlements
                                    .outputs
                                    .insert(step.clone(), (value, output.clone()));
                            }
                            None => {
                                // 没有 prune 事件、blob 却已不在：也可能是 GC 之后
                                // 的旧 journal；同样报 output_pruned。
                                if output.is_some() {
                                    settlements.pruned.insert(step.clone());
                                }
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if pruned_run {
        settlements
            .pruned
            .extend(settlements.succeeded.iter().cloned());
        settlements.outputs.clear();
    }
    settlements
}

/// compact snapshot 里已经结算、但保留段里没有事件记录的 step：它们的输出
/// 只剩 snapshot 的 blob 引用，resume 目前不能继承（#697）。
///
/// snapshot 损坏时 fail closed：解析失败若当成「没有前缀」，rerun 集合会把
/// 上游当没跑过，正好退回本函数要防的静默重跑。
fn compacted_prefix(read: &JournalRead) -> Result<Vec<String>, ProblemError> {
    let Some(snapshot) = read.snapshot.as_ref() else {
        return Ok(Vec::new());
    };
    let Some(record) = snapshot.state.get("record") else {
        return Err(Problem::Conflict.error("journal snapshot has no run record; resume refused"));
    };
    let record = serde_json::from_value::<RunRecord>(record.clone()).map_err(|error| {
        Problem::Internal.error(format!("journal snapshot record is corrupt: {error}"))
    })?;
    Ok(record
        .steps
        .iter()
        .filter(|step| step.state == StepState::Succeeded)
        .map(|step| step.id.clone())
        .collect())
}
