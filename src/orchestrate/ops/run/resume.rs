//! journal 恢复种子（#693）：把旧 run 的 mapped output 继承进新 run。
//!
//! `flow.resume` 从 journal 读上游输出，不再依赖 v2 checkpoint；`--from
//! step#item` 时 loop step 的前缀 item 复用旧输出，从目标 item 继续。

use super::*;

impl ActiveRun {
    /// 继承闭包外已成功步骤的 mapped output（并行兄弟、上游）。
    pub(crate) fn seed_inherited(&mut self, inherited: &BTreeMap<String, (Value, Option<String>)>) {
        for (id, (value, blob)) in inherited {
            let Some(step) = self.steps.get_mut(id) else {
                continue;
            };
            step.state = StepState::Succeeded;
            step.output = Some(value.clone());
            step.journal_output = blob.clone();
            let record = &mut self.record.steps[step.record_index];
            record.state = StepState::Succeeded;
            record.resumed = true;
            let bytes = crate::orchestrate::ops::json_bytes(value);
            let (preview, truncated, _) = super::settle::preview(value);
            record.output_bytes = Some(bytes);
            record.output_preview = Some(preview);
            record.truncated = truncated;
        }
    }

    /// `--from step#item`：loop step 的前缀 item 复用旧输出，从 `item_index`
    /// 开始重新派发；后面的 item 保持 Pending。
    pub(crate) fn seed_loop_from(
        &mut self,
        id: &str,
        item_index: usize,
        seeds: &BTreeMap<usize, ItemSeed>,
        attempts: &BTreeMap<usize, u32>,
    ) -> Result<(), String> {
        let Some(loop_def) = self.flow.step(id).and_then(|step| step.loop_.as_ref()) else {
            return Err(format!("step {id} is not a loop step"));
        };
        let parallel = loop_def.parallel;
        let over = self
            .eval_value(&loop_def.over, None, None)
            .map_err(|error| error.detail)?;
        let Some(items) = over.as_array().cloned() else {
            return Err(format!("step {id}: loop.over did not produce an array"));
        };
        if item_index > items.len() {
            return Err(format!(
                "step {id}: item {item_index} is outside the loop ({} items)",
                items.len()
            ));
        }
        let len = items.len();
        let mut status = vec![LoopItemStatus::Pending; len];
        let mut outputs: Vec<Option<Value>> = vec![None; len];
        let mut blobs: Vec<Option<String>> = vec![None; len];
        let mut item_attempts = vec![0u32; len];
        let mut filtered = 0;
        let mut succeeded = 0;
        let mut failed = 0;
        let mut failures = Vec::new();
        for (index, seed) in seeds {
            if *index >= item_index || *index >= len {
                continue;
            }
            item_attempts[*index] = attempts.get(index).copied().unwrap_or(0);
            match seed.state {
                StepState::Succeeded => {
                    if seed.pruned || (seed.value.is_none() && seed.blob.is_some()) {
                        return Err(format!(
                            "output_pruned: loop item {index} of step {id}; pass --from to re-run it"
                        ));
                    }
                    status[*index] = LoopItemStatus::Done;
                    outputs[*index] = seed.value.clone();
                    blobs[*index] = seed.blob.clone();
                    succeeded += 1;
                }
                StepState::Failed => {
                    status[*index] = LoopItemStatus::Failed;
                    failed += 1;
                    if failures.len() < MAX_LOOP_FAILURES {
                        failures.push(LoopFailure {
                            index: *index as u32,
                            class: seed.class.clone().unwrap_or_default(),
                            detail: seed.detail.clone().unwrap_or_default(),
                        });
                    }
                }
                StepState::Skipped => {
                    status[*index] = LoopItemStatus::Filtered;
                    filtered += 1;
                }
                _ => {}
            }
        }
        for (index, attempt) in item_attempts.iter_mut().enumerate().skip(item_index) {
            *attempt = attempts.get(&index).copied().unwrap_or(0);
        }
        if let Some(step) = self.steps.get_mut(id) {
            step.loop_state = Some(LoopState {
                items,
                parallel,
                status,
                outputs,
                blobs,
                attempts: item_attempts,
                retry_at: vec![None; len],
                inflight: std::collections::BTreeSet::new(),
                deadlines: BTreeMap::new(),
                tokens: BTreeMap::new(),
                filtered,
                succeeded,
                failed,
                failures,
            });
        }
        Ok(())
    }
}
