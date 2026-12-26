//! 表达式作用域的帧：节点值 + 区域变量，以及派发时记进 `node.started` 的上下文
//! （从 `engine/mod.rs` 拆出，#913）。

use std::collections::BTreeMap;

use serde_json::Value;

/// 表达式作用域里的节点值 + 区域变量。
#[derive(Clone)]
pub(super) struct Frame {
    /// 当前 run 的 id；`/run_id` 求值读它。
    pub(super) run_id: String,
    pub(super) input: Value,
    pub(super) params: Value,
    pub(super) consts: BTreeMap<String, Value>,
    pub(super) item: Option<Value>,
    pub(super) index: Option<usize>,
    pub(super) state: Option<Value>,
    /// recursion 帧上下文：`/frame/input`、`/frame/output`、`/frame/depth`。
    pub(super) frame: Option<Value>,
    /// recursion 的最终结果：`/result`，只在 `out` 里可见。
    pub(super) result: Option<Value>,
    /// recurse 的子帧结果：`/child/out`，只在 `combine` 里可见。
    pub(super) child: Option<Value>,
}

impl Frame {
    /// 节点派发时能读到的几个根：`/frame`（递归帧：`input`/`output`/`depth`）、
    /// `/item`、`/index`（map/loop）。根层什么都不记，返回 `None`。
    ///
    /// 运行图的输入页靠这份记录显示真实值，不必等节点输出被保留策略删掉后再猜。
    pub(super) fn context(&self) -> Option<Value> {
        if self.frame.is_none() && self.item.is_none() && self.index.is_none() {
            return None;
        }
        let mut context = serde_json::Map::new();
        if let Some(value) = &self.frame {
            context.insert("frame".into(), value.clone());
        }
        if let Some(value) = &self.item {
            context.insert("item".into(), value.clone());
        }
        if let Some(index) = self.index {
            context.insert("index".into(), Value::from(index));
        }
        Some(Value::Object(context))
    }
}
