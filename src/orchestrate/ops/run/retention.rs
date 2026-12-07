//! 输出保留与 prune（ADR-0055 §8，#694）。
//!
//! 两个结算点：
//!
//! - **loop 边界**：成功 loop 把所有 item 结算完之后，按 `loop_items` 释放
//!   item output（`all` 全留、`failed` 只留失败项、`none` 一项不留）；失败
//!   loop 不 prune，恢复要它。
//! - **run 终态**：engine 把 entry reply 与通知都排完之后，按 `step_output`
//!   释放 step output（`keep` / `drop`）。
//!
//! `output.pruned` 只做逻辑删除：journal 与事件都留着，blob 由 store 的 GC
//! 按「是否还有非 prune 的引用」回收。所以这里只清内存引用、不碰磁盘。

use crate::orchestrate::ops::journal::{EventKind, PruneScope};
use crate::platform::settings::{LoopItems, StepOutput};

use super::*;

impl ActiveRun {
    /// loop 边界策略：step 覆盖流，流覆盖全局默认。
    fn loop_items_policy(&self, id: &str) -> LoopItems {
        self.flow
            .step(id)
            .and_then(|step| step.retention.loop_items)
            .or(self.flow.retention.loop_items)
            .unwrap_or(self.retention.loop_items)
    }

    /// 终态策略：step 覆盖流，流覆盖全局默认。
    fn step_output_policy(&self, id: &str) -> StepOutput {
        self.flow
            .step(id)
            .and_then(|step| step.retention.step_output)
            .or(self.flow.retention.step_output)
            .unwrap_or(self.retention.step_output)
    }

    /// 成功 loop 到边界：按策略写 `output.pruned` 并清掉 item blob 引用。
    ///
    /// 只清 `loop_state.blobs`，不清 `outputs`：step 的输出数组仍然是所有
    /// item 的 mapped output（失败位是 null），下游拿到的值不变。
    pub(super) fn prune_loop_boundary(&mut self, id: &str, now_ms: u64, env: &mut RunEnv) {
        if !self.retention.prune {
            return;
        }
        let policy = self.loop_items_policy(id);
        if policy == LoopItems::All {
            return;
        }
        let Some(state) = self.steps.get(id).and_then(|step| step.loop_state.as_ref()) else {
            return;
        };
        // 只处理 Done：失败 item 不写 mapped output（输出位是 null），它的
        // 结算事件留在 journal 里，blob 层面 `failed` 与 `none` 因此相同。
        let targets: Vec<(usize, String)> = state
            .status
            .iter()
            .enumerate()
            .filter(|(_, status)| **status == LoopItemStatus::Done)
            .filter_map(|(index, _)| state.blobs[index].clone().map(|blob| (index, blob)))
            .collect();
        for (index, blob) in targets {
            if self.record_output_pruned(
                PruneScope::Item,
                id,
                Some(index as u64),
                Some(&blob),
                "loop_items",
                now_ms,
                env,
            ) {
                self.apply_output_pruned(PruneScope::Item, id, Some(index as u64));
            }
        }
    }

    /// 把一条逻辑 prune 落到内存状态：清掉对应 blob 引用，避免下一次 snapshot
    /// 又把它写回去。journal 里的 settled 事件保持原样（审计/重放要）。
    pub(crate) fn apply_output_pruned(&mut self, scope: PruneScope, step: &str, item: Option<u64>) {
        match scope {
            PruneScope::Item => {
                if let (Some(index), Some(state)) = (item, self.steps.get_mut(step)) {
                    if let Some(loop_state) = state.loop_state.as_mut() {
                        if let Some(slot) = loop_state.blobs.get_mut(index as usize) {
                            *slot = None;
                        }
                    }
                }
            }
            PruneScope::Step => {
                if let Some(state) = self.steps.get_mut(step) {
                    state.journal_output = None;
                }
            }
            PruneScope::Run => {
                for state in self.steps.values_mut() {
                    state.journal_output = None;
                    if let Some(loop_state) = state.loop_state.as_mut() {
                        loop_state.blobs.fill(None);
                    }
                }
            }
        }
    }

    /// run 终态、entry reply 与通知之后：按 `step_output` 写 `output.pruned`。
    ///
    /// 这里不走 fail-closed 的 journal 助手：run 已经终态，写失败只能留着
    /// blob（GC 会因为引用尚在而不删），不能把终态改回去。
    pub(crate) fn prune_terminal_outputs(&mut self, now_ms: u64) -> Result<usize, String> {
        if !self.retention.prune {
            return Ok(0);
        }
        let mut plans: Vec<(PruneScope, String, Option<u64>, String)> = Vec::new();
        for id in self.order.clone() {
            if self.step_output_policy(&id) != StepOutput::Drop {
                continue;
            }
            let Some(step) = self.steps.get(&id) else {
                continue;
            };
            if let Some(loop_state) = step.loop_state.as_ref() {
                for (index, blob) in loop_state.blobs.iter().enumerate() {
                    if let Some(blob) = blob {
                        plans.push((
                            PruneScope::Item,
                            id.clone(),
                            Some(index as u64),
                            blob.clone(),
                        ));
                    }
                }
            }
            if let Some(blob) = step.journal_output.as_ref() {
                plans.push((PruneScope::Step, id.clone(), None, blob.clone()));
            }
        }
        if plans.is_empty() || self.journal_mut().is_none() {
            return Ok(0);
        }
        for (scope, step, item, blob) in &plans {
            let Some(journal) = self.journal_mut() else {
                break;
            };
            journal
                .append(
                    EventKind::OutputPruned {
                        scope: *scope,
                        step: step.clone(),
                        item: *item,
                        output: Some(blob.clone()),
                        reason: "step_output".into(),
                    },
                    now_ms,
                )
                .map_err(|error| format!("output.pruned append failed: {error}"))?;
        }
        if let Some(journal) = self.journal_mut() {
            journal
                .commit()
                .map_err(|error| format!("output.pruned commit failed: {error}"))?;
        }
        for (scope, step, item, _) in &plans {
            self.apply_output_pruned(*scope, step, *item);
        }
        Ok(plans.len())
    }
}
