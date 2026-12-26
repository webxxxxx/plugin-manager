#![cfg(test)]
//! 票 06：宿主侧 on_pause 回调与按 name 信号信箱的运行时测试（从 pause_tests 拆出）。

use serde_json::json;

use super::tests::{svcd, Harness};
use super::*;
use crate::flow::run::{PauseReason, RunStatus};

fn wait_doc(id: &str, wait_for: serde_json::Value) -> serde_json::Value {
    json!({
        "ir": "flow/2.0", "id": id, "version": "1.0.0", "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "w", "kind": "wait", "for": wait_for}], "edges": []}
    })
}

#[test]
fn on_pause_reaches_the_host_and_name_signals_use_the_mailbox() {
    let mut harness = Harness::new();
    // on_pause 回调走宿主能力调用（这里用内置 svcd.services 作为目标）。
    let doc = json!({
        "ir": "flow/2.0", "id": "onpause", "version": "1.0.0", "contract": {}, "interface": {},
        "graph": {"nodes": [{
            "id": "ask",
            "kind": "human",
            "form": {"schema": {"type": "object", "properties": {}}},
            "on_pause": {"uses": "services@0", "in": {"stage": "req"}}
        }], "edges": []}
    });
    let run = harness.start(doc, svcd("services@0"));
    let paused = harness.paused(&run);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    harness.answer_until(|harness| {
        harness.answered.iter().any(|method| method == "svc.list")
    });
    assert!(
        harness.answered.iter().any(|method| method == "svc.list"),
        "on_pause 应调用宿主能力，实际 {:?}",
        harness.answered
    );

    // 按 name 投递：正好暂停在 signal 等待时立即消费；重复 key 幂等。
    let run = harness.start(wait_doc("signal", json!({"signal": "go"})), json!({}));
    let waiting = harness.serve(&run, |view| {
        view.status == RunStatus::Paused && view.pause_reason == Some(PauseReason::Wait)
    });
    assert_eq!(waiting.signal.as_deref(), Some("go"));
    harness
        .runtime
        .signal_event(&run, "go", Some("k1"), Some(json!({"ok": true})))
        .expect("signal event");
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.nodes["w"].output, Some(json!({"ok": true})));
    let again = harness
        .runtime
        .signal_event(&run, "go", Some("k1"), Some(json!({"ok": false})))
        .expect("duplicate key is idempotent even after terminal");
    assert!(
        matches!(again, WaitOutcome::Idempotent(_)),
        "duplicate key should return current view"
    );

    // 早到事件：先入信箱，等节点到达 signal 等待时直接消费，不暂停。
    let early_doc = json!({
        "ir": "flow/2.0", "id": "early", "version": "1.0.0", "contract": {}, "interface": {},
        "graph": {
            "nodes": [
                {"id": "t", "kind": "wait", "for": {"duration_ms": 200}},
                {"id": "w", "kind": "wait", "for": {"signal": "go"}}
            ],
            "edges": [{"from": "t", "to": "w"}]
        }
    });
    let run = harness.start(early_doc, json!({}));
    let waiting = harness.serve(&run, |view| {
        view.status == RunStatus::Paused && view.pause_reason == Some(PauseReason::Wait)
    });
    assert!(waiting.signal.is_none(), "first wait is a timer");
    harness
        .runtime
        .signal_event(&run, "go", Some("early"), Some(json!({"n": 7})))
        .expect("early signal");
    let done = harness.terminal(&run);
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.nodes["w"].output, Some(json!({"n": 7})));
    assert!(done.mailbox.is_empty());
}
