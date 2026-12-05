#![cfg(test)]
//! 手动基准：flow 解析、`Flow`/binding 拷贝与表达式求值的单位成本。
//!
//! 默认不跑；数字只用于同机、同构建的前后对比：
//!
//! ```text
//! cargo test --release --bin svcd -- --ignored bench_flow --nocapture
//! ```
//!
//! release 是 `opt-level="z"` + fat LTO + `codegen-units=1`，绝对值不代表
//! 线上延迟，只能横向比较本票改动前后的同一台机器。

use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use serde_json::{json, Value};

use super::eval::{evaluate, Scope};
use crate::orchestrate::check::{budget::Budget, expr::parse as parse_expr, scope};
use crate::orchestrate::model::Expr;

/// 解析基准里一个 flow 的步数；贴近真实上限（`MAX_STEPS=128`）之外的常见规模。
const STEPS: usize = 20;

/// 1000 项是 `MAX_MAP_ITEMS` 的满额，用来打满 `$map`/`$reduce` 的逐项路径。
const ITEMS: usize = 1000;

fn flow_value() -> Value {
    let steps: Vec<Value> = (0..STEPS)
        .map(|index| {
            json!({
                "id": format!("s{index}"),
                "target": "svc.op",
                "when": {"$eq": [{"$from": "/input/flag"}, true]},
                "output": {
                    "id": {"$from": "/input/id"},
                    "name": {"$concat": [
                        {"$from": "/input/prefix"}, "-", {"$from": "/reply/name"}
                    ]},
                    "tags": {"$join": [{"$from": "/input/tags"}, ","]},
                    "count": {"$len": {"$from": "/input/items"}},
                    "total": {"$reduce": [
                        {"$from": "/input/numbers"},
                        0,
                        {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}
                    ]},
                    "level": {"$if": [{"$gt": [{"$from": "/input/n"}, 10]}, "big", "small"]}
                }
            })
        })
        .collect();
    json!({
        "steps": steps,
        "capability": {"name": "run", "desc": "d", "output": "s0",
                       "effect": "read", "idempotent": true}
    })
}

fn bench(name: &str, iterations: u64, mut once: impl FnMut()) {
    for _ in 0..3 {
        once();
    }
    let start = Instant::now();
    for _ in 0..iterations {
        once();
    }
    let elapsed = start.elapsed();
    let per = elapsed.as_secs_f64() * 1e9 / iterations as f64;
    println!(
        "{name:34} {iterations:>8} iters  total {:>9.1} ms  {per:>12.0} ns/iter",
        elapsed.as_secs_f64() * 1e3
    );
}

fn parse_value(value: Value) -> Expr {
    let consts = BTreeMap::new();
    let steps = BTreeSet::new();
    let scope = scope::Scope {
        steps: &steps,
        consts: &consts,
        reply: true,
        item: true,
        acc: true,
        chunk: false,
        run: false,
    };
    let mut budget = Budget::expression();
    parse_expr(&value, &scope, &mut budget).expect("bench expression must parse")
}

fn eval(expr: &Expr, input: &Value) -> Value {
    let consts = BTreeMap::new();
    let scope = Scope {
        input,
        consts: &consts,
        steps: &crate::orchestrate::ops::eval::empty_step_lookup,
        run: None,
        reply: None,
        item: None,
        index: None,
        acc: None,
        chunk: None,
    };
    evaluate(expr, &scope).expect("bench expression must evaluate")
}

#[test]
#[ignore = "手动基准；用 --ignored --nocapture 运行"]
fn bench_flow() {
    let limits = crate::platform::limits::test_default();
    let value = flow_value();
    let binding = value.clone();

    bench("parse flow (20 steps)", 200, || {
        if let Err(error) = crate::orchestrate::parse(&value, &limits) {
            panic!("bench flow must parse: {error}");
        }
    });

    let flow = crate::orchestrate::parse(&value, &limits).expect("bench flow must parse");
    bench("Flow::clone", 2_000, || {
        let _ = flow.clone();
    });
    bench("binding Value::clone", 2_000, || {
        let _ = binding.clone();
    });

    let single = parse_value(json!({
        "id": {"$from": "/input/id"},
        "n": {"$add": [{"$from": "/input/n"}, 1]},
        "ok": {"$eq": [{"$from": "/input/n"}, 7]}
    }));
    let single_input = json!({"id": "x", "n": 7});
    bench("evaluate single mapping", 200_000, || {
        let _ = eval(&single, &single_input);
    });

    let mapped = parse_value(json!({
        "$map": [
            {"$from": "/input/items"},
            {
                "id": {"$from": "/item/id"},
                "name": {"$from": "/item/name"},
                "index": {"$from": "/index"}
            }
        ]
    }));
    let map_input = json!({
        "items": (0..ITEMS)
            .map(|index| json!({"id": index, "name": format!("n{index}")}))
            .collect::<Vec<_>>()
    });
    bench("$map over 1000 items", 100, || {
        let _ = eval(&mapped, &map_input);
    });

    let reduced = parse_value(json!({
        "$reduce": [
            {"$from": "/input/numbers"},
            0,
            {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}
        ]
    }));
    let reduce_input = json!({"numbers": (1..=ITEMS).collect::<Vec<_>>()});
    bench("$reduce over 1000 numbers", 100, || {
        let _ = eval(&reduced, &reduce_input);
    });

    // acc 每项增长 1 KiB，量的是每轮 `to_vec` 的大小检查成本（100 KiB 上限内）。
    let big_acc = parse_value(json!({
        "$reduce": [
            {"$from": "/input/chunks"},
            "",
            {"$concat": [{"$from": "/acc"}, {"$from": "/item"}]}
        ]
    }));
    let big_input = json!({"chunks": vec!["x".repeat(1024); 100]});
    bench("$reduce growing acc (100 KiB)", 50, || {
        let _ = eval(&big_acc, &big_input);
    });
}
