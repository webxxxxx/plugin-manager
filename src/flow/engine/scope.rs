//! run 视图里的作用域辅助：human 输出映射与当前帧/祖先帧的节点可见性。

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::expr::Limits;
use super::{
    eval, event_prefix_of, logical_node_id, EngineError, FlowDoc, Frame, HumanNode, NodeState,
    RunView,
};

/// human 的 `values` → `/reply` 作用域 → 节点 `out` 映射。
///
/// 暂停可能发生在帧里（`map#2/ask`）；映射里的 `/nodes/<id>/out` 仍用逻辑
/// id，作用域取当前帧 + 祖先帧，同 id 以最近的帧为准。
pub(super) fn human_output(
    doc: &FlowDoc,
    human: &HumanNode,
    view: &RunView,
    frame_prefix: Option<&str>,
    values: &Value,
    limits: &Limits,
) -> Result<Value, EngineError> {
    let Some(mapping) = &human.output else {
        return Ok(values.clone());
    };
    let frame = Frame {
        input: view.input.clone().unwrap_or(Value::Null),
        params: json!({}),
        consts: doc.constants.clone(),
        item: None,
        index: None,
        state: None,
        frame: None,
        result: None,
        child: None,
    };
    let nodes = node_scope(view, frame_prefix);
    eval(mapping, &frame, &nodes, Some(values), limits).map_err(EngineError::Rejected)
}

/// 当前帧 + 祖先帧的已结算节点包络；越近的帧覆盖越远的，键是逻辑 id。
fn node_scope(view: &RunView, frame: Option<&str>) -> BTreeMap<String, Value> {
    let mut rows: Vec<(usize, String, Value)> = view
        .nodes
        .iter()
        .filter_map(|(id, node)| {
            let prefix = event_prefix_of(id);
            if !prefix_visible(frame, prefix) {
                return None;
            }
            let outcome = match node.state {
                NodeState::Succeeded => json!({"out": node.output.clone()}),
                NodeState::Failed => json!({"error": node.error.clone()}),
                _ => return None,
            };
            let depth = prefix
                .map(|prefix| prefix.matches('/').count() + 1)
                .unwrap_or(0);
            Some((depth, logical_node_id(id).to_string(), outcome))
        })
        .collect();
    // 祖先先写、当前帧后写：同 id 以更近的帧为准。
    rows.sort_by_key(|(depth, _, _)| *depth);
    rows.into_iter().map(|(_, id, value)| (id, value)).collect()
}

fn prefix_visible(frame: Option<&str>, prefix: Option<&str>) -> bool {
    match (frame, prefix) {
        (None, None) => true,
        (None, Some(_)) => false,
        (Some(_), None) => true,
        (Some(frame), Some(prefix)) => frame == prefix || frame.starts_with(&format!("{prefix}/")),
    }
}
