#![cfg(test)]
//! 应用 flow 固定 bindings（#953）：触发器起跑直接使用定义里的绑定。

use serde_json::json;

use super::tests::{provider, triggered_doc, write_flow, Harness};

#[test]
fn a_trigger_run_uses_fixed_bindings_from_the_definition() {
    let mut harness = Harness::new();
    // 两个同能力 provider：自动推导会因歧义跳过，固定绑定应直接选定义里的那个。
    harness
        .host
        .registry
        .insert(provider("fixedapp", "echo", "1.0.0"))
        .expect("insert fixed provider");
    harness
        .host
        .registry
        .insert(provider("other", "echo", "1.0.0"))
        .expect("insert other provider");
    let mut doc = triggered_doc(
        "fixed",
        json!([{"id": "call", "kind": "task", "uses": "echo@1"}]),
    );
    doc["bindings"] = json!({"echo@1": {"provider": "fixedapp"}});
    write_flow(&harness, &doc);
    let t0 = 1_700_000_000_000u64;
    harness.runtime.tick_at(&harness.host, t0);
    harness.runtime.tick_at(&harness.host, t0 + 1_000);
    let runs = harness.runtime.runs(None, 50);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(
        runs[0].requested_bindings,
        Some(json!({"echo@1": {"provider": "fixedapp"}}))
    );
    harness.runtime.shutdown();
}
