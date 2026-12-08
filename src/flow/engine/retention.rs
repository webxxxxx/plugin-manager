//! 输出保留与 prune（#801，随 v1 #694 恢复；ADR-0065 §14）。
//!
//! 两个结算点：
//!
//! - **loop 边界**：成功 loop 把每轮 item 结算完之后，按 `loop_items` 释放
//!   item 的 node output blob（`all` 全留、`failed` 只留有失败节点的 item、
//!   `none` 成功结算的一个不留）；失败 loop 不 prune，恢复还要它。
//! - **run 终态**：终态事件落盘之后，按 `step_output` 释放 node output blob
//!   （`keep` / `drop`）；run 最终输出始终保留。
//!
//! `output.pruned` 只做逻辑删除：journal 与历史事件都留着，视图清 `blob`、
//! 保留 `preview` 并标 `pruned`；blob 文件由 [`RunLog::gc_blobs`] 按「journal
//! 里是否还有非 prune 引用」回收，所以事件必须先 commit 再动磁盘。顺序与
//! v1 一致：run 终态事件先写，prune 事件紧随其后（投影允许终态后出现 prune）。
//!
//! `flow_retention = off` 时两个粒度都不 prune，也不写事件。

use std::collections::BTreeMap;

use crate::flow::doc::{RegionMode, RegionNode};
use crate::flow::event::{BlobRef, EventKind, OutputPruned, PruneScope};
use crate::flow::run::NodeState;
use crate::flow::runlog::RunLog;
use crate::platform::log::{record, Level};
use crate::platform::settings::{LoopItems, StepOutput};

use super::{CapabilityRouter, Engine, EngineError, NodeError};

impl<R: CapabilityRouter> Engine<'_, R> {
    /// 成功 loop 结算之后的边界：按 `loop_items` 写 `output.pruned` 并释放 item
    /// 输出。只对 `region.mode = loop` 生效；其它 region 立即返回。
    ///
    /// 只在包装节点 `node.succeeded` **之后**调用：crash 落在两者之间时 loop
    /// 已经结算，恢复不需要逐轮输出；反过来先 prune 会留下「引用被删、loop
    /// 尚未结算」的空洞，重放时只能读到 preview 或空值。
    ///
    /// 节点 id 是 `<loop 事件 id>#<轮次>/<节点>`；扫 view 里的全部轮次按轮分组。
    /// 只处理 `node.succeeded` 的输出；失败 loop 根本不会走到这里。某一轮里只要
    /// 有一个节点是 `failed`（`on_error: continue` 容忍的失败也算）就算失败
    /// item，`failed` 策略保留它的全部输出。
    pub(super) fn prune_loop_items(&mut self, region: &RegionNode) -> Result<(), NodeError> {
        if region.mode != RegionMode::Loop {
            return Ok(());
        }
        let settings = self.log.store().retention();
        if !settings.enabled || settings.loop_items == LoopItems::All {
            return Ok(());
        }
        let root = self.event_id(&region.common.id);
        let marker = format!("{root}#");
        let mut rounds: BTreeMap<u32, (bool, Vec<(String, BlobRef)>)> = BTreeMap::new();
        for (id, node) in &self.log.view().nodes {
            let Some(rest) = id.strip_prefix(&marker) else {
                continue;
            };
            let Some((round, _)) = rest.split_once('/') else {
                continue;
            };
            let Ok(round) = round.parse::<u32>() else {
                continue;
            };
            let entry = rounds.entry(round).or_insert_with(|| (false, Vec::new()));
            if node.state == NodeState::Failed {
                entry.0 = true;
            }
            if node.state == NodeState::Succeeded && !node.pruned {
                if let Some(blob) = &node.blob {
                    entry.1.push((id.clone(), blob.clone()));
                }
            }
        }
        let mut targets: Vec<(String, BlobRef, u32)> = Vec::new();
        for (round, (failed, items)) in rounds {
            if settings.loop_items == LoopItems::Failed && failed {
                continue;
            }
            targets.extend(items.into_iter().map(|(id, blob)| (id, blob, round)));
        }
        if targets.is_empty() {
            return Ok(());
        }
        for (node, blob, item) in targets {
            self.log.append(
                EventKind::OutputPruned(OutputPruned {
                    scope: PruneScope::LoopItem,
                    node,
                    item: Some(item),
                    blob: Some(blob),
                    reason: "loop_items".into(),
                }),
                self.clock.now_ms(),
            )?;
        }
        self.log.commit()?;
        collect_garbage(self.log);
        Ok(())
    }
}

/// run 终态之后：按 `step_output` 释放所有 node output blob（run 输出除外）。
///
/// 由各条落终态的路径在事件 commit 之后调用；`drop` 才动，`keep` 或
/// `flow_retention = off` 直接返回。已经 prune 过的节点（loop 边界删过）跳过。
pub fn prune_terminal(log: &mut RunLog, epoch_ms: u64) -> Result<(), EngineError> {
    let settings = log.store().retention();
    if !settings.enabled || settings.step_output != StepOutput::Drop {
        return Ok(());
    }
    if !log.view().status.is_terminal() {
        return Ok(());
    }
    let targets: Vec<(String, BlobRef)> = log
        .view()
        .nodes
        .iter()
        .filter(|(_, node)| !node.pruned)
        .filter_map(|(id, node)| node.blob.clone().map(|blob| (id.clone(), blob)))
        .collect();
    if targets.is_empty() {
        return Ok(());
    }
    for (node, blob) in targets {
        log.append(
            EventKind::OutputPruned(OutputPruned {
                scope: PruneScope::Step,
                node,
                item: None,
                blob: Some(blob),
                reason: "step_output".into(),
            }),
            epoch_ms,
        )?;
    }
    log.commit()?;
    collect_garbage(log);
    Ok(())
}

/// 回收不再被引用的 blob。prune 事件已经落盘；删文件失败只记日志，不改 run
/// 状态（文件留着是安全方向，下次 prune 还会再扫）。
fn collect_garbage(log: &RunLog) {
    if let Err(error) = log.gc_blobs() {
        record(
            Level::Warn,
            &format!(
                "flow run {}: 输出 blob 回收失败：{error}",
                log.view().run_id
            ),
        );
    }
}
