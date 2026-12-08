//! `output.pruned` 的视图投影（#801，从 `flow/run.rs` 拆出，文件预算见 #239）。
//!
//! 保留策略只做逻辑删除：`node.succeeded` 事件原样留在 journal 里，这里把
//! 视图节点的 `blob` 清掉、保留 `preview`，并标 `pruned = true`。旧 v4 journal
//! 里没有 prune 事件，节点按未 prune 处理。

use crate::flow::event::OutputPruned;
use crate::flow::run::{ProjectionError, RunView};

/// 把一条 `output.pruned` 落到视图：节点必须已经出现；重复事件幂等。
pub(super) fn apply(view: &mut RunView, pruned: &OutputPruned) -> Result<(), ProjectionError> {
    let Some(node) = view.nodes.get_mut(&pruned.node) else {
        return Err(ProjectionError::Node {
            node: pruned.node.clone(),
            event: "output.pruned",
            detail: "节点没有出现在视图里".into(),
        });
    };
    if node.pruned {
        return Ok(());
    }
    // 审计事件带的 blob 必须就是节点当前的引用；对不上说明 journal 被改过，
    // fail closed，不能把一条不相干的输出当成已删除。
    if let (Some(expected), Some(actual)) = (&pruned.blob, &node.blob) {
        if expected.id != actual.id {
            return Err(ProjectionError::Node {
                node: pruned.node.clone(),
                event: "output.pruned",
                detail: format!("blob 引用不一致：{} / {}", expected.id, actual.id),
            });
        }
    }
    node.blob = None;
    node.pruned = true;
    view.pruned = true;
    Ok(())
}
