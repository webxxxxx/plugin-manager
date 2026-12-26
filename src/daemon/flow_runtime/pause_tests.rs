#![cfg(test)]
//! 操作员暂停的前置校验（#875 / #886）：可暂停判定走真实运行时的 `pause()`，
//! 而不是手工构造 `RunView`。共同的 `Harness` 脚手架由 `tests.rs` 提供。

use serde_json::json;

use super::tests::{human_doc, svcd, task_doc, Harness};
use super::*;
use crate::flow::run::{PauseReason, RunStatus};

/// 一个 `wait` 节点；`for` 决定是定时等待（`duration_ms`）还是等 signal。
fn wait_doc(id: &str, wait_for: serde_json::Value) -> serde_json::Value {
    json!({
        "ir": "flow/2.0", "id": id, "version": "1.0.0", "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "w", "kind": "wait", "for": wait_for}], "edges": []}
    })
}

/// 定时等待在 journal 里是 `paused(wait)`（接口投影成 running）：无 signal 时
/// 操作员可以暂停；带 signal 的等待、gate 与终态都拒绝。
#[test]
fn pause_accepts_a_timer_wait_and_refuses_signal_wait_gate_and_finished() {
    let mut harness = Harness::new();

    // 定时等待：没有 signal，允许暂停；暂停落点是等着的那个节点（#882/#886）。
    let run = harness.start(wait_doc("timer", json!({"duration_ms": 60_000})), json!({}));
    let waiting = harness.serve(&run, |view| {
        view.status == RunStatus::Paused && view.pause_reason == Some(PauseReason::Wait)
    });
    assert!(waiting.signal.is_none(), "{waiting:?}");
    harness
        .runtime
        .pause(&run)
        .expect("a timer wait without a signal must be pausable");
    let manual = harness.serve(&run, |view| view.pause_reason == Some(PauseReason::Manual));
    assert_eq!(manual.status, RunStatus::Paused);
    assert_eq!(manual.pause_node.as_deref(), Some("w"));
    assert_eq!(
        harness.runtime.pause(&run).expect_err("already paused"),
        ControlError::NotRunning(run.clone())
    );

    // 带 signal 的等待等的是 `flow.runs.signal`，不是操作员暂停。
    let signalled = harness.start(wait_doc("signal", json!({"signal": "go"})), json!({}));
    let waiting = harness.serve(&signalled, |view| {
        view.status == RunStatus::Paused && view.pause_reason == Some(PauseReason::Wait)
    });
    assert_eq!(waiting.signal.as_deref(), Some("go"), "{waiting:?}");
    assert_eq!(
        harness.runtime.pause(&signalled).expect_err("signal wait"),
        ControlError::NotRunning(signalled.clone())
    );

    // gate 不是「运行中」。
    let gate = harness.start(human_doc("gate"), json!({}));
    harness.paused(&gate);
    assert_eq!(
        harness.runtime.pause(&gate).expect_err("gate"),
        ControlError::NotRunning(gate.clone())
    );

    // 终态：暂停只能报 finished。
    let done = harness.start(task_doc("done", "services@0"), svcd("services@0"));
    harness.terminal(&done);
    assert_eq!(
        harness.runtime.pause(&done).expect_err("finished"),
        ControlError::Finished(done.clone())
    );
}

