//! 输出保留与 prune（#801，随 v1 #694 恢复；#816 覆盖所有迭代构造；ADR-0065 §14）。
//!
//! 两个结算点：
//!
//! - **迭代边界**：`region.mode = map | loop` 的每个 item，以及 `recursion`
//!   （`iterate` 每轮、`recurse` 每帧）成功结算之后，按 `loop_items` 释放
//!   item 的 node output blob（`all` 全留、`failed` 只留有失败节点的 item、
//!   `none` 成功结算的一个不留）；失败/中止的构造不 prune，恢复还要它。
//! - **run 终态**：终态事件落盘之后，按 `step_output` 释放 node output blob
//!   （`keep` / `drop`）；run 最终输出始终保留。
//!
//! `output.pruned` 只做逻辑删除：journal 与历史事件都留着，视图清 `blob`、
//! 保留 `preview` 并标 `pruned`；blob 文件由 [`RunLog::gc_blobs`] 按「journal
//! 里是否还有非 prune 引用」回收，所以事件必须先 commit 再动磁盘。run 终态的
//! 顺序与 v1 一致：run 终态事件先写，prune 事件紧随其后（投影允许终态后出现
//! prune）。
//!
//! 迭代边界的顺序固定为「包装节点 `node.succeeded` 落盘 → prune → 过 journal
//! 上限边界」（`exec_region` / `exec_recursion`，`Engine::record_success`）：
//!
//! - prune 在 `settle_boundary` 之前，边界暂停/compact 恢复后不会漏 prune
//!   （#801 review）；
//! - prune 在包装节点结算之后，崩溃重放会直接 seed 已结算的包装节点，不会
//!   把已释放 item 读回 Null（ADR-0055「不静默 null」）。进程若死在结算与
//!   prune 之间，最坏只是多留 blob；prune 事件已落盘、GC 按事件回收，不会
//!   留下悬空引用。
//!
//! `flow_retention = off` 时两个粒度都不 prune，也不写事件。

use std::collections::BTreeMap;

use crate::flow::doc::{RecursionNode, RegionMode, RegionNode};
use crate::flow::event::{BlobRef, EventKind, OutputPruned, PruneScope};
use crate::flow::run::NodeState;
use crate::flow::runlog::RunLog;
use crate::platform::log::{record, Level};
use crate::platform::settings::{LoopItems, StepOutput};

use super::{CapabilityRouter, Engine, EngineError, NodeError};

impl<R: CapabilityRouter> Engine<'_, R> {
    /// region 的迭代边界：`map` / `loop` 按 item 释放输出。
    ///
    /// 由 `exec_region` 在包装节点 `node.succeeded` 落盘**之后**、`settle_boundary`
    /// **之前**调用。`sequence` / `parallel` 没有帧前缀（body 只跑一次），直接返回。
    pub(super) fn prune_region_items(&mut self, region: &RegionNode) -> Result<(), NodeError> {
        if !matches!(region.mode, RegionMode::Map | RegionMode::Loop) {
            return Ok(());
        }
        self.prune_iteration_items(&region.common.id)
    }

    /// recursion 的迭代边界：`iterate` 每轮、`recurse` 每帧算一个 item。
    ///
    /// 同样在包装节点 `node.succeeded` 落盘之后、`settle_boundary` 之前调用；
    /// 失败/中止的递归不经过这里，恢复还要它的输出。
    pub(super) fn prune_recursion_items(
        &mut self,
        recursion: &RecursionNode,
    ) -> Result<(), NodeError> {
        self.prune_iteration_items(&recursion.common.id)
    }

    /// 按帧前缀 `<节点 id>#<n>/...` 分组，释放策略要删的 item 输出。
    ///
    /// 只在构造成功结算前调用。扫 view 里的全部帧，按 `#<n>` 的 n 分组：
    ///
    /// - item 内只要有一个节点是 `failed`（`on_error: continue` 容忍的失败也算）
    ///   就算失败 item，`failed` 策略保留它的全部输出；
    /// - `none` 释放所有成功结算的 item；
    /// - `all` / `flow_retention = off` 不写事件。
    ///
    /// 只处理 `node.succeeded` 且还带 blob 的输出（失败节点没有 mapped 输出，
    /// 内联小输出没有 blob）；已经 prune 过的节点跳过，恢复重放时幂等。
    fn prune_iteration_items(&mut self, id: &str) -> Result<(), NodeError> {
        let settings = self.log.store().retention();
        if !settings.enabled || settings.loop_items == LoopItems::All {
            return Ok(());
        }
        let root = self.event_id(id);
        let marker = format!("{root}#");
        let mut items: BTreeMap<u32, (bool, Vec<(String, BlobRef)>)> = BTreeMap::new();
        for (event, node) in &self.log.view().nodes {
            let Some(rest) = event.strip_prefix(&marker) else {
                continue;
            };
            let Some((item, _)) = rest.split_once('/') else {
                continue;
            };
            let Ok(item) = item.parse::<u32>() else {
                continue;
            };
            let entry = items.entry(item).or_insert_with(|| (false, Vec::new()));
            if node.state == NodeState::Failed {
                entry.0 = true;
            }
            if node.state == NodeState::Succeeded && !node.pruned {
                if let Some(blob) = &node.blob {
                    entry.1.push((event.clone(), blob.clone()));
                }
            }
        }
        let mut targets: Vec<(String, BlobRef, u32)> = Vec::new();
        for (item, (failed, nodes)) in items {
            if settings.loop_items == LoopItems::Failed && failed {
                continue;
            }
            targets.extend(nodes.into_iter().map(|(event, blob)| (event, blob, item)));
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
/// `flow_retention = off` 直接返回。已经 prune 过的节点（迭代边界删过）跳过。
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
