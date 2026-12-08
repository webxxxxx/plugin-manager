//! `flow/2.0` run 的事件 schema。
//!
//! 每条事件带 `v`、`seq`、`at`、`run_id`，事件体是 `type` + `payload`。
//! `seq`/`at` 由 journal 盖章，这里只定义形状；事件是 run 的唯一事实源，
//! run 视图由 [`crate::flow::run::project`] 从事件重建。
//!
//! P1-A 进行中：执行循环接入前非 test 构建允许暂时未用；接线完成后删除豁免。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::run::{PauseReason, RunError};

/// 事件 schema 版本。读到别的版本按损坏处理（fail closed）。
pub const SCHEMA: u32 = 1;

/// 单行上限。超过它的值必须先写成 blob；宁可拒绝也不写一条放不下的审计。
pub const MAX_EVENT_BYTES: usize = 64 * 1024;

/// 一条 journal 事件。`type` + `payload` 由 [`EventKind`] 平铺在同一层。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub v: u32,
    pub seq: u64,
    pub at: String,
    pub run_id: String,
    #[serde(flatten)]
    pub kind: EventKind,
}

impl Event {
    pub fn new(seq: u64, at: String, run_id: String, kind: EventKind) -> Event {
        Event {
            v: SCHEMA,
            seq,
            at,
            run_id,
            kind,
        }
    }

    /// 必须在继续执行前落盘的事件；journal 在 `tick` 模式下据此决定是否 fsync。
    pub fn is_barrier(&self) -> bool {
        matches!(
            self.kind,
            EventKind::RunQueued(_)
                | EventKind::RunStarted
                | EventKind::RunPaused(_)
                | EventKind::RunResumed
                | EventKind::RunSucceeded(_)
                | EventKind::RunFailed(_)
                | EventKind::RunCancelled(_)
                | EventKind::NodeStarted(_)
                | EventKind::NodeSucceeded(_)
                | EventKind::NodeFailed(_)
        )
    }
}

/// 事件类型与各自的 payload。`type` 是平铺标签，payload 是它的内容。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "payload")]
pub enum EventKind {
    #[serde(rename = "run.queued")]
    RunQueued(RunQueued),
    #[serde(rename = "run.started")]
    RunStarted,
    #[serde(rename = "run.paused")]
    RunPaused(RunPaused),
    #[serde(rename = "run.resumed")]
    RunResumed,
    #[serde(rename = "run.succeeded")]
    RunSucceeded(RunSucceeded),
    #[serde(rename = "run.failed")]
    RunFailed(RunFailed),
    #[serde(rename = "run.cancelled")]
    RunCancelled(RunCancelled),
    #[serde(rename = "node.started")]
    NodeStarted(NodeStarted),
    #[serde(rename = "node.succeeded")]
    NodeSucceeded(NodeSucceeded),
    #[serde(rename = "node.failed")]
    NodeFailed(NodeFailed),
    #[serde(rename = "node.skipped")]
    NodeSkipped(NodeSkipped),
    /// journal 内部事件：compact 后旧段被折算成 snapshot，缺口由它解释。
    #[serde(rename = "journal.truncated")]
    JournalTruncated(JournalTruncated),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunQueued {
    /// 这条 run 的 flow id。
    pub flow: String,
    /// 启动时绑定的 flow 版本。
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<Value>,
    /// run 起点解析出的 bindings；飞行中不替换。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bindings: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunPaused {
    pub reason: PauseReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub form: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunSucceeded {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    /// 有被 `on_error: continue` 容忍的失败（含区域/子流内部传播上来的）。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub partial: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunFailed {
    pub error: RunError,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunCancelled {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeStarted {
    pub node: String,
    /// 第几次尝试/轮次，从 1 开始；同一节点在 loop/map 每轮再次执行都会递增。
    pub attempt: u32,
    /// 准入记录：join 模式与每条入边的 on/when/armed（IR 规格 §6）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeSucceeded {
    pub node: String,
    pub attempt: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeFailed {
    pub node: String,
    pub attempt: u32,
    pub error: RunError,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeSkipped {
    pub node: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// 跳过时的准入记录（含各边 armed 与 join 结果）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JournalTruncated {
    pub from: u64,
    pub to: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn queued() -> Event {
        Event::new(
            1,
            "2026-12-08T00:00:00Z".into(),
            "r-1".into(),
            EventKind::RunQueued(RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input: Some(json!({"x": 1})),
                trigger: None,
                bindings: None,
            }),
        )
    }

    #[test]
    fn events_round_trip_through_json() {
        let event = queued();
        let text = serde_json::to_value(&event).expect("json");
        assert_eq!(text["type"], "run.queued");
        assert_eq!(text["payload"]["flow"], "demo");
        assert_eq!(text["run_id"], "r-1");
        let back: Event = serde_json::from_value(text).expect("event");
        assert_eq!(back, event);
    }

    #[test]
    fn unit_events_carry_only_the_type() {
        let event = Event::new(
            2,
            "2026-12-08T00:00:01Z".into(),
            "r-1".into(),
            EventKind::RunStarted,
        );
        let text = serde_json::to_value(&event).expect("json");
        assert_eq!(text["type"], "run.started");
        assert!(text.get("payload").is_none());
        let back: Event = serde_json::from_value(text).expect("event");
        assert_eq!(back, event);
    }

    #[test]
    fn barrier_events_are_the_ones_written_before_progress() {
        assert!(queued().is_barrier());
        assert!(!Event::new(
            3,
            "2026-12-08T00:00:02Z".into(),
            "r-1".into(),
            EventKind::NodeSkipped(NodeSkipped {
                node: "x".into(),
                reason: String::new(),
                admission: None,
            }),
        )
        .is_barrier());
    }
}
