//! journal 驱动的 `flow.resume`（#693）：用记录的上游输出重跑下游，产出新 run。
//!
//! 不再依赖 v2 checkpoint：结算视图先读 compact snapshot 的 `record` /
//! `outputs` / `loops`（被删前缀的唯一记录），再用 snapshot 之后的事件覆盖；
//! `--from step#item` 时 loop step 的前缀 item 复用 item 输出（#697）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::Value;

use crate::kernel::failure::Problem;
use crate::kernel::failure::ProblemError;
use crate::orchestrate::model::run::{RunRecord, StepState, Trigger};
use crate::orchestrate::model::Flow;
use crate::orchestrate::ops::journal::{EventKind, JournalRead, PruneScope};
use crate::orchestrate::ops::log_line;
use crate::orchestrate::ops::resume::{holds_stream, rerun_steps_from};
use crate::orchestrate::ops::run::{read_blob, ItemSeed};
use crate::platform::clock::Clock;
use crate::platform::log::Level;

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
        // snapshot 是结算基线：compact 删掉的前缀输出只能从它继承（#697）。
        let settlements = settlements(&read, &self.store)?;
        let rerun = rerun_steps_from(&flow, &target_step, &settlements.succeeded);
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
        // `seed_loop_from` 在 submit 之后才校验种子；先在这里拒绝 pruned item，
        // 避免拒绝时已经留下一条入队的 new run（#697 review）。
        if let Some(target) = target_item {
            if let Some((index, _)) = item_seeds.iter().find(|(index, seed)| {
                **index < target && seed.state == StepState::Succeeded && seed.unavailable()
            }) {
                return Err(Problem::Conflict.error(format!(
                    "output_pruned: loop item {index} of step {target_step}; \
                     pass --from to re-run it"
                )));
            }
        }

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
        let result = self.finish_resumed_run(
            &new_id,
            record,
            &target_step,
            target_item,
            &inherited,
            &item_seeds,
            &attempts,
            force,
        );
        if let Err(error) = result {
            if let Err(rollback) = self.discard_resumed_run(&new_id) {
                return Err(Problem::Internal.error(format!(
                    "{}; rollback of resumed run {new_id} failed: {}",
                    error.detail, rollback.detail
                )));
            }
            return Err(error);
        }
        Ok(new_id)
    }

    /// 写回 resumed 元数据并种下继承输出。任何一步失败都由调用方撤销
    /// 刚提交的 run（#701）。
    #[allow(clippy::too_many_arguments)]
    fn finish_resumed_run(
        &mut self,
        new_id: &str,
        record: &RunRecord,
        target_step: &str,
        target_item: Option<usize>,
        inherited: &BTreeMap<String, (Value, Option<String>)>,
        item_seeds: &BTreeMap<usize, ItemSeed>,
        attempts: &BTreeMap<usize, u32>,
        force: bool,
    ) -> Result<(), ProblemError> {
        let Some(run) = self.runs.get_mut(new_id) else {
            return Err(
                Problem::Internal.error(format!("resumed run {new_id} disappeared before seeding"))
            );
        };
        run.record.resumed_from = Some(record.id.clone());
        run.record.resumed_step = Some(target_step.to_string());
        run.record.resumed_item = target_item.map(|item| item as u64);
        run.record.resumed_force = force;
        run.seed_inherited(inherited);
        if let Some(item) = target_item {
            run.seed_loop_from(target_step, item, item_seeds, attempts)
                .map_err(|detail| Problem::Invalid.error(detail))?;
        }
        if let Err(error) = self.store.save(&run.record) {
            return Err(Problem::Internal
                .error(format!("resumed run {new_id} record write failed: {error}")));
        }
        Ok(())
    }

    /// 撤销 `submit_shared` 建的 run：runs / queue / record / journal 一起清，
    /// 避免 resume 返回错误后下一次 tick 又把它跑起来（#701）。删除失败不能
    /// 静默：journal 是权威，遗留 journal 会在重启时把 run 重新入队。
    fn discard_resumed_run(&mut self, id: &str) -> Result<(), ProblemError> {
        let queued = self.queue.iter().any(|queued| queued == id);
        self.runs.remove(id);
        if queued {
            self.queue.retain(|queued| queued != id);
            self.queued
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
        // 先丢 writer，避免删完文件又被写回。
        self.journals.remove(id);
        let mut failures = Vec::new();
        if let Err(error) = self.journal.remove(id) {
            log_line(
                &mut self.log,
                0,
                Level::Warn,
                &format!("rollback run {id} journal remove failed: {error}"),
            );
            failures.push(format!("journal: {error}"));
        }
        if let Err(error) = self.store.remove(id) {
            log_line(
                &mut self.log,
                0,
                Level::Warn,
                &format!("rollback run {id} record remove failed: {error}"),
            );
            failures.push(format!("record: {error}"));
        }
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Problem::Internal.error(format!(
                "resumed run {id} rollback incomplete ({})",
                failures.join("; ")
            )))
        }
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
        // 记录里的 loop 汇总带总项数：先于 prune 预检拒绝越界，避免
        // `#len` 在默认 retention 下被误报成 output_pruned（#701）。
        let recorded_total = record
            .steps
            .iter()
            .find(|record_step| record_step.id == step)
            .and_then(|record_step| record_step.loop_.as_ref())
            .map(|loop_| loop_.total as usize);
        if let (Some(item), Some(total)) = (item, recorded_total) {
            if item >= total {
                return Err(Problem::Invalid.error(format!(
                    "step {step}: item {item} is outside the loop ({total} items)"
                )));
            }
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
) -> Result<Settlements, ProblemError> {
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
    // compact 删掉的前缀只剩 snapshot 这一份记录：先铺成基线，保留段事件随后
    // 覆盖它（#697）。snapshot 损坏时 fail closed，不能当成「没有前缀」。
    if let Some(snapshot) = read.snapshot.as_ref() {
        snapshot_settlements(
            &mut settlements,
            &snapshot.state,
            store,
            &pruned_steps,
            &pruned_items,
            pruned_run,
        )?;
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
        for items in settlements.items.values_mut() {
            for seed in items.values_mut() {
                seed.pruned = true;
            }
        }
    }
    Ok(settlements)
}

/// 用 compact snapshot 铺结算基线（#697）：`record` 给出成功 step，`outputs`
/// 给出 step 输出的 blob 引用，`loops` 给出逐项状态与 blob 引用。snapshot 之后
/// 的事件由调用方覆盖。
fn snapshot_settlements(
    settlements: &mut Settlements,
    snapshot_state: &Value,
    store: &crate::orchestrate::ops::store::FileStore,
    pruned_steps: &BTreeSet<String>,
    pruned_items: &BTreeMap<String, BTreeSet<usize>>,
    pruned_run: bool,
) -> Result<(), ProblemError> {
    let Some(record) = snapshot_state.get("record") else {
        return Err(Problem::Conflict.error("journal snapshot has no run record; resume refused"));
    };
    let record = serde_json::from_value::<RunRecord>(record.clone()).map_err(|error| {
        Problem::Internal.error(format!("journal snapshot record is corrupt: {error}"))
    })?;
    let outputs = snapshot_state.get("outputs").and_then(Value::as_object);
    for step in record
        .steps
        .iter()
        .filter(|step| step.state == StepState::Succeeded)
    {
        settlements.succeeded.insert(step.id.clone());
        let blob = outputs
            .and_then(|outputs| outputs.get(&step.id))
            .and_then(Value::as_str);
        let value = blob.and_then(|blob| read_blob(store, blob));
        if pruned_run || pruned_steps.contains(&step.id) {
            settlements.pruned.insert(step.id.clone());
            continue;
        }
        match (blob, value) {
            (Some(blob), Some(value)) => {
                settlements
                    .outputs
                    .insert(step.id.clone(), (value, Some(blob.to_string())));
            }
            // 成功记录还在、输出却读不回：只能是 prune 或 blob 丢失；两种都不能继承。
            _ => {
                settlements.pruned.insert(step.id.clone());
            }
        }
    }
    if let Some(loops) = snapshot_state.get("loops").and_then(Value::as_object) {
        for (id, loop_state) in loops {
            let Some(status) = loop_state.get("status").and_then(Value::as_array) else {
                continue;
            };
            let blobs = loop_state.get("blobs").and_then(Value::as_object);
            let failures = loop_state.get("failures").and_then(Value::as_array);
            let pruned = pruned_items.get(id);
            for (index, status) in status.iter().enumerate() {
                let Some(label) = status.as_str() else {
                    return Err(Problem::Internal.error(format!(
                        "journal snapshot loop {id} item {index} has a non-string status: {status}"
                    )));
                };
                let seed = match label {
                    "done" => {
                        let blob = blobs
                            .and_then(|blobs| blobs.get(&index.to_string()))
                            .and_then(Value::as_str);
                        let value = blob.and_then(|blob| read_blob(store, blob));
                        let lost = value.is_none();
                        ItemSeed {
                            state: StepState::Succeeded,
                            value,
                            blob: blob.map(str::to_string),
                            class: None,
                            detail: None,
                            // done 却没有可读 blob：只能是 prune（null 输出也会写 blob）。
                            pruned: pruned_run
                                || pruned.is_some_and(|items| items.contains(&index))
                                || lost,
                        }
                    }
                    "failed" => {
                        let failure = failures.and_then(|failures| {
                            failures.iter().find(|failure| {
                                failure.get("index").and_then(Value::as_u64) == Some(index as u64)
                            })
                        });
                        ItemSeed {
                            state: StepState::Failed,
                            value: None,
                            blob: None,
                            class: failure
                                .and_then(|failure| failure.get("class"))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            detail: failure
                                .and_then(|failure| failure.get("detail"))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            pruned: pruned_run
                                || pruned.is_some_and(|items| items.contains(&index)),
                        }
                    }
                    "filtered" => ItemSeed {
                        state: StepState::Skipped,
                        value: None,
                        blob: None,
                        class: None,
                        detail: None,
                        pruned: pruned_run || pruned.is_some_and(|items| items.contains(&index)),
                    },
                    // pending / inflight 还没结算，不能造种子；留给新 run 重新派发。
                    "pending" | "inflight" => continue,
                    other => {
                        return Err(Problem::Internal.error(format!(
                            "journal snapshot loop {id} item {index} has an unknown status {other:?}"
                        )));
                    }
                };
                settlements
                    .items
                    .entry(id.clone())
                    .or_default()
                    .insert(index, seed);
            }
            if let Some(attempts) = loop_state.get("attempts").and_then(Value::as_array) {
                for (index, attempt) in attempts.iter().enumerate() {
                    if let Some(attempt) = attempt
                        .as_u64()
                        .and_then(|attempt| u32::try_from(attempt).ok())
                    {
                        settlements
                            .attempts
                            .entry(id.clone())
                            .or_default()
                            .insert(index, attempt);
                    }
                }
            }
        }
    }
    Ok(())
}
