#![cfg(test)]
//! 求值预算（#604）：单个 run 的表达式求值有确定上界，上限来自 `flow_max_eval_*`。

use super::*;

fn settings_with(nodes: usize, walked: usize, scans: usize) -> Settings {
    let mut settings = settings();
    settings.flow_max_eval_nodes = Some(nodes);
    settings.flow_max_eval_walked_bytes = Some(walked);
    settings.flow_max_eval_scans = Some(scans);
    settings
}

fn value_flow(output: Value) -> Value {
    json!({
        "steps": [{"id": "v", "output": output}],
        "capability": {"name": "run", "desc": "d", "output": "v",
                       "effect": "read", "idempotent": true}
    })
}

#[test]
fn a_heavy_value_node_stops_at_the_node_budget() {
    // 100 行 × 100 项 × 每项约 13 个节点 ≈ 13 万，超过下面设的 5 万节点。
    let zeros: Vec<Value> = (0..10).map(|_| json!(0)).collect();
    let flow = value_flow(json!({"counts": {"$map": [
        {"$from": "/input/rows"},
        {"$map": [{"$from": "/input/inner"}, {"$len": [zeros]}]}
    ]}}));
    let input = json!({
        "rows": (0..100).map(|_| json!(0)).collect::<Vec<_>>(),
        "inner": (0..100).map(|_| json!(0)).collect::<Vec<_>>(),
    });
    let mut harness = Harness::new(settings_with(50_000, 10_000_000, 10_000_000));
    harness.submit("f", flow, json!({}), input);
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    let error = record.error.as_ref().expect("error");
    assert!(
        error.detail.contains("expression nodes"),
        "the failure names the node budget: {}",
        error.detail
    );
    assert_eq!(error.class.as_str(), "implementation_error");
}

#[test]
fn a_heavy_reduce_stops_at_the_walk_budget() {
    // 20 轮、每轮 acc 长 100 字节，累计遍历约 2 KB；下面把预算设成 500 字节。
    let items: Vec<Value> = (0..20).map(|_| json!("x".repeat(100))).collect();
    let flow = value_flow(json!({"text": {"$reduce": [
        items,
        "",
        {"$concat": [{"$from": "/acc"}, {"$from": "/item"}]}
    ]}}));
    let mut harness = Harness::new(settings_with(10_000_000, 500, 10_000_000));
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    let error = record.error.as_ref().expect("error");
    assert!(
        error.detail.contains("$reduce size checks"),
        "the failure names the walk budget: {}",
        error.detail
    );
    assert_eq!(error.class.as_str(), "implementation_error");
}

#[test]
fn a_scan_heavy_flow_stops_at_the_scan_budget() {
    let flow = value_flow(json!({"found": {"$in": [
        1,
        {"$from": "/input/list"}
    ]}}));
    let input = json!({"list": (0..100).map(|_| json!(1)).collect::<Vec<_>>()});
    let mut harness = Harness::new(settings_with(10_000_000, 10_000_000, 10));
    harness.submit("f", flow, json!({}), input);
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    let error = record.error.as_ref().expect("error");
    assert!(
        error.detail.contains("array items scanned"),
        "the failure names the scan budget: {}",
        error.detail
    );
    assert_eq!(error.class.as_str(), "implementation_error");
}

#[test]
fn the_defaults_from_settings_leave_an_ordinary_flow_alone() {
    let zeros: Vec<Value> = (0..5).map(|_| json!(0)).collect();
    let flow = value_flow(json!({"counts": {"$map": [
        {"$from": "/input/rows"},
        {"$len": [zeros]}
    ]}}));
    let input = json!({"rows": (0..5).map(|_| json!(0)).collect::<Vec<_>>()});
    let mut harness = Harness::new(settings());
    harness.submit("f", flow, json!({}), input);
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
}
