#![cfg(test)]
//! 求值预算（#604）：单个 run 的表达式求值必须有确定的 CPU 上界。

use super::*;

/// 外层 3 行 × 内层 1000 项 × 每项约 2030 个节点 ≈ 600 万节点，输出只有
/// 3000 个数字——没有预算时它会安静地跑完，有预算时必须以
/// `implementation_error` 终止，而不是把引擎线程一直占着。
fn heavy_value_flow() -> Value {
    let zeros: Vec<Value> = (0..2030).map(|_| json!(0)).collect();
    json!({
        "steps": [{
            "id": "v",
            "output": {"counts": {"$map": [
                {"$from": "/input/rows"},
                {"$map": [
                    {"$from": "/input/inner"},
                    {"$len": [zeros]}
                ]}
            ]}}
        }],
        "capability": {"name": "run", "desc": "d", "output": "v",
                       "effect": "read", "idempotent": true}
    })
}

fn heavy_input() -> Value {
    json!({
        "rows": [0, 0, 0],
        "inner": (0..1000).map(|_| json!(0)).collect::<Vec<_>>(),
    })
}

#[test]
fn a_heavy_value_node_stops_at_the_evaluation_budget() {
    let mut harness = Harness::new(settings());
    let flow = heavy_value_flow();
    harness.submit("f", flow, json!({}), heavy_input());
    harness.tick();

    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(
        record.state,
        RunState::Failed,
        "unbounded evaluation must not succeed silently"
    );
    let error = record.error.as_ref().expect("error");
    assert!(
        error.detail.contains("evaluation budget"),
        "the failure names the budget, not a random limit: {}",
        error.detail
    );
    assert_eq!(error.class.as_str(), "implementation_error");
}

/// 一个真正重的 `$reduce`：1000 轮、累加器长到 15 万字节，尺寸检查累计走过
/// 约 7500 万字节——超过 64 MiB 的 walked 预算，必须中止。
fn heavy_reduce_flow() -> Value {
    let items: Vec<Value> = (0..1000).map(|_| json!("x".repeat(150))).collect();
    json!({
        "steps": [{
            "id": "v",
            "output": {"text": {"$reduce": [
                items,
                "",
                {"$concat": [{"$from": "/acc"}, {"$from": "/item"}]}
            ]}}
        }],
        "capability": {"name": "run", "desc": "d", "output": "v",
                       "effect": "read", "idempotent": true}
    })
}

#[test]
fn a_heavy_reduce_stops_at_the_walk_budget() {
    let mut harness = Harness::new(settings());
    harness.submit("f", heavy_reduce_flow(), json!({}), Value::Null);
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
