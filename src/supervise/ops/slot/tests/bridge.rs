#![cfg(test)]
//! `svcd.call` 的槽侧入口（#618）：票据、参数校验与有界队列。

use super::*;

use serde_json::json;

fn plugin_slot() -> (Slot, mpsc::Receiver<BridgeCall>) {
    let mut slot = slot();
    slot.set_plugin_dir(Some(std::path::PathBuf::from("/mnt/sd/plugins/demo")));
    slot.enable_bridge();
    // `begin_start` mints the token in production; a unit test states it so the
    // assertion can name the exact bytes.
    slot.service_token = Some("svc-token".to_string());
    let (tx, rx) = mpsc::sync_channel(BRIDGE_QUEUE);
    slot.set_bridge(tx);
    (slot, rx)
}

fn params(token: &str) -> Value {
    json!({"token": token, "service": "db", "capability": "query", "arguments": {"q": "x"}})
}

#[test]
fn a_call_with_the_issued_token_is_queued_for_the_daemon() {
    let (slot, rx) = plugin_slot();
    let token = slot
        .service_token
        .as_deref()
        .expect("a plugin slot has a token")
        .to_string();
    let call = slot
        .bridge_request(7, json!(7), Some(&params(&token)))
        .expect("admitted");
    assert_eq!(call.plugin, "demo");
    assert_eq!(call.request, 7);
    assert_eq!(call.service, "db");
    assert_eq!(call.capability, "query");
    assert_eq!(call.arguments, json!({"q": "x"}));
    // The slot does not send here; `handle_call` does. The receiver only has to
    // stay open for that path.
    drop(rx);
}

#[test]
fn handle_call_queues_the_request_for_the_daemon() {
    let (mut slot, rx) = plugin_slot();
    let token = slot.service_token.clone().expect("token");
    slot.handle_call(&json!(9), Some(&params(&token)));
    let call = rx.try_recv().expect("one queued call");
    assert_eq!(call.request, 9);
    assert_eq!(call.plugin, "demo");
    assert_eq!(call.service, "db");
}

#[test]
fn a_call_without_the_token_is_refused() {
    let (slot, _rx) = plugin_slot();
    let token = slot.service_token.clone().expect("token");
    // Same length, one different byte: the check must compare bytes, not just
    // the shape.
    let mut wrong = token.clone().into_bytes();
    wrong[0] ^= 0x01;
    let wrong = String::from_utf8(wrong).expect("ascii");
    let refusal = slot
        .bridge_request(7, json!(7), Some(&params(&wrong)))
        .expect_err("denied");
    assert!(refusal.contains("\"code\":-32001"), "{refusal}");
    assert!(refusal.contains("unauthorized"), "{refusal}");

    let missing = slot
        .bridge_request(
            8,
            json!(8),
            Some(&json!({"service": "db", "capability": "query"})),
        )
        .expect_err("denied");
    assert!(missing.contains("unauthorized"), "{missing}");
}

#[test]
fn a_core_service_cannot_use_the_bridge() {
    let mut slot = slot();
    slot.set_plugin_dir(None);
    assert!(
        slot.service_token.as_deref().is_none(),
        "a core slot has no token"
    );
    let refusal = slot
        .bridge_request(7, json!(7), Some(&params("anything")))
        .expect_err("refused");
    assert!(refusal.contains("-32601"), "{refusal}");
}

#[test]
fn timeout_ms_must_be_a_positive_integer_and_is_carried() {
    let (slot, _rx) = plugin_slot();
    let token = slot.service_token.as_deref().expect("token").to_string();
    let ok = json!({
        "token": token,
        "service": "svc",
        "capability": "version",
        "arguments": {},
        "timeout_ms": 10
    });
    let call = slot
        .bridge_request(7, json!(7), Some(&ok))
        .expect("admitted");
    assert_eq!(call.timeout_ms, Some(10));
    for bad in [json!(0), json!(-1), json!(1.5), json!("10")] {
        let params = json!({
            "token": token,
            "service": "svc",
            "capability": "version",
            "arguments": {},
            "timeout_ms": bad
        });
        let refusal = slot
            .bridge_request(8, json!(8), Some(&params))
            .expect_err("refused");
        assert!(refusal.contains("-32602"), "{bad}: {refusal}");
    }
}

#[test]
fn malformed_arguments_are_refused_before_the_queue() {
    let (slot, _rx) = plugin_slot();
    let token = slot.service_token.as_deref().expect("token").to_string();
    let bad = json!({"token": token, "service": "db", "capability": "query", "arguments": [1, 2]});
    let refusal = slot
        .bridge_request(7, json!(7), Some(&bad))
        .expect_err("refused");
    assert!(refusal.contains("-32602"), "{refusal}");

    let no_target = json!({"token": token});
    let refusal = slot
        .bridge_request(8, json!(8), Some(&no_target))
        .expect_err("refused");
    assert!(refusal.contains("-32602"), "{refusal}");
}

#[test]
fn a_full_queue_refuses_instead_of_growing() {
    let (mut slot, rx) = plugin_slot();
    let token = slot.service_token.as_deref().expect("token").to_string();
    for request in 0..BRIDGE_QUEUE as u64 {
        let call = BridgeCall {
            plugin: "demo".into(),
            request,
            service: "db".into(),
            capability: "query".into(),
            arguments: json!({}),
            timeout_ms: None,
            reply: slot.bridge_reply_tx.clone(),
        };
        slot.bridge
            .as_ref()
            .expect("bridge")
            .try_send(call)
            .expect("room");
    }
    slot.handle_call(&json!(999), Some(&params(&token)));
    // The refusal did not add a row: the queue stays exactly at its bound.
    let mut queued = 0;
    while rx.try_recv().is_ok() {
        queued += 1;
    }
    assert_eq!(queued, BRIDGE_QUEUE);
}
