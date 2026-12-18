#![cfg(test)]
//! `svcd.call` 的宿主侧路由（#618）：查目标、走同一条调用路径、按帧回复。

use super::*;

use crate::supervise::ops::slot::BridgeCall;

fn call(service: &str, capability: &str) -> (BridgeCall, mpsc::Receiver<String>) {
    let (tx, rx) = mpsc::sync_channel(4);
    (
        BridgeCall {
            plugin: "demo".into(),
            request: 7,
            service: service.into(),
            capability: capability.into(),
            arguments: json!({}),
            reply: tx,
        },
        rx,
    )
}

fn daemon() -> Daemon {
    let (_sender, receiver) = mpsc::channel();
    Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    )
}

fn frame(rx: &mpsc::Receiver<String>) -> Value {
    let line = rx.try_recv().expect("one reply frame");
    serde_json::from_str(&line).expect("frame json")
}

#[test]
fn a_builtin_capability_answers_the_plugin_on_the_same_id() {
    let mut daemon = daemon();
    let (request, rx) = call("svc", "version");
    daemon.handle_bridge(request);
    let reply = frame(&rx);
    assert_eq!(reply["id"], 7);
    assert!(
        reply["result"]["version"].is_string(),
        "unexpected reply: {reply}"
    );
    assert!(reply.get("error").is_none());
}

#[test]
fn an_unknown_service_is_refused_and_named() {
    let mut daemon = daemon();
    let (request, rx) = call("nope", "query");
    daemon.handle_bridge(request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32001);
    assert!(reply["error"]["message"]
        .as_str()
        .expect("message")
        .contains("nope"));
}

#[test]
fn an_unknown_capability_is_refused_and_named() {
    let mut daemon = daemon();
    let (request, rx) = call("svc", "nope");
    daemon.handle_bridge(request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32601);
    assert!(reply["error"]["message"]
        .as_str()
        .expect("message")
        .contains("svc.nope"));
}

#[test]
fn a_plugin_cannot_call_itself() {
    let mut daemon = daemon();
    let (request, rx) = call("demo", "query");
    daemon.handle_bridge(request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32602);
}

#[test]
fn a_plugin_may_not_call_another_plugin() {
    let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
    registry
        .insert(super::plugin("sibling", &["query"]))
        .expect("insert");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry, receiver, None);
    let (request, rx) = call("sibling", "query");
    daemon.handle_bridge(request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32601);
    assert!(reply["error"]["message"]
        .as_str()
        .expect("message")
        .contains("core"));
}

#[test]
fn obscura_screenshot_is_the_only_plugin_fallback() {
    assert!(super::super::bridge::plugin_fallback_allowed(
        "obscura",
        "screenshot"
    ));
    assert!(!super::super::bridge::plugin_fallback_allowed(
        "obscura",
        "crawl_start"
    ));
    assert!(!super::super::bridge::plugin_fallback_allowed(
        "sibling",
        "screenshot"
    ));
}

#[test]
fn a_target_without_a_runtime_is_refused() {
    let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
    let mut ghost = super::service("ghost", &[]);
    ghost.contract = crate::kernel::registry::contract_for(
        "ghost",
        "1.0.0",
        vec![super::capability("query")],
        crate::kernel::registry::Carrier::Slot,
        &crate::platform::limits::test_default(),
    );
    // No exec and no impl_ref: the registry knows the service, no carrier owns
    // it.
    ghost.exec = None;
    registry.insert(ghost).expect("insert");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry, receiver, None);
    let (request, rx) = call("ghost", "query");
    daemon.handle_bridge(request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32001);
}

#[test]
fn a_full_reply_queue_drops_the_answer_without_blocking() {
    let mut daemon = daemon();
    let (tx, rx) = mpsc::sync_channel(1);
    tx.try_send("first".to_string()).expect("fill the queue");
    let request = BridgeCall {
        plugin: "demo".into(),
        request: 7,
        service: "svc".into(),
        capability: "version".into(),
        arguments: json!({}),
        reply: tx,
    };
    daemon.handle_bridge(request);
    assert_eq!(rx.try_recv().expect("the pre-filled frame"), "first");
    assert!(
        rx.try_recv().is_err(),
        "the answer was dropped, not queued behind a full channel"
    );
}

#[test]
fn an_oversized_result_leaves_the_frame_as_a_blob() {
    let daemon = daemon();
    let paths = daemon.config.paths.clone();
    let big = json!({"text": "x".repeat(1024 * 1024 + 1)});
    let fitted = crate::daemon::bridge::fit_result(&paths, big).expect("fitted");
    assert!(fitted["$blob"].is_string(), "unexpected: {fitted}");
    assert!(fitted["size"].as_u64().expect("size") > 1024 * 1024);
}
