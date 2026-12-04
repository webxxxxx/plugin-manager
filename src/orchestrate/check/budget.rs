//! Static bounds. They guard a definition, not a run: the executor (#490) adds
//! its own step/byte budget on top, and the stricter of the two wins.

/// Steps per flow.
pub(crate) const MAX_STEPS: usize = 128;
/// Incoming edges per step.
pub(crate) const MAX_NEEDS: usize = 64;
/// Value nodes per mapping.
pub(crate) const MAX_MAPPING_NODES: usize = 2048;
/// Nesting depth per mapping.
pub(crate) const MAX_MAPPING_DEPTH: usize = 32;
/// Nodes per condition/loop expression.
pub(crate) const MAX_EXPR_NODES: usize = 2048;
/// Nesting depth per condition/loop expression.
pub(crate) const MAX_EXPR_DEPTH: usize = 32;
/// Items one loop may iterate.
pub(crate) const MAX_LOOP_ITEMS: u32 = 1000;
/// Items one loop may have in flight at once (#582).
pub(crate) const MAX_LOOP_PARALLEL: u32 = 64;
/// Hard ceiling for a stream step's `max_events` (the default is 4096).
pub(crate) const MAX_STREAM_EVENTS: u32 = 65_536;
/// Items one $map/$filter may walk in one expression.
pub(crate) const MAX_MAP_ITEMS: usize = 1000;
/// 子流调用链的静态深度上限（根 = 0 条边，#590）。
pub(crate) const MAX_FLOW_DEPTH: usize = 8;
/// `$reduce` 每轮 acc 的序列化上限（#588，镜像 stream.fold 的 1 MiB）。
pub(crate) const MAX_REDUCE_ACC_BYTES: usize = 1024 * 1024;
/// Upper bound for `flow.limits.max_runs`.
pub(crate) const MAX_RUNS_PER_FLOW: u32 = 16;
/// Upper bound for `flow.limits.max_parallel_steps`.
pub(crate) const MAX_PARALLEL_STEPS: u32 = 64;
/// Triggers per flow.
pub(crate) const MAX_TRIGGERS: usize = 8;
/// Longest interval trigger, in seconds (one week).
pub(crate) const MAX_INTERVAL_SECS: u64 = 604_800;

use super::error::{Code, Error};

/// Counts nodes and depth while one value tree is parsed.
pub(crate) struct Budget {
    nodes: usize,
    depth: usize,
    max_nodes: usize,
    max_depth: usize,
    what: &'static str,
}

impl Budget {
    pub(crate) fn mapping() -> Budget {
        Budget::new(MAX_MAPPING_NODES, MAX_MAPPING_DEPTH, "mapping")
    }

    pub(crate) fn expression() -> Budget {
        Budget::new(MAX_EXPR_NODES, MAX_EXPR_DEPTH, "expression")
    }

    fn new(max_nodes: usize, max_depth: usize, what: &'static str) -> Budget {
        Budget {
            nodes: 0,
            depth: 0,
            max_nodes,
            max_depth,
            what,
        }
    }

    /// Count one node and enter its children. The caller must call `leave`.
    pub(crate) fn enter(&mut self) -> Result<(), Error> {
        self.nodes += 1;
        self.depth += 1;
        if self.nodes > self.max_nodes {
            return Err(Error::new(
                Code::Limit,
                format!("{} exceeds {} nodes", self.what, self.max_nodes),
            ));
        }
        if self.depth > self.max_depth {
            return Err(Error::new(
                Code::Limit,
                format!("{} nests deeper than {}", self.what, self.max_depth),
            ));
        }
        Ok(())
    }

    pub(crate) fn leave(&mut self) {
        self.depth -= 1;
    }
}
