#![cfg(test)]
//! 递归与 subflow 的调度测试（#833 从 `scheduler_tests` 拆出）：递归帧
//! （iterate / recurse / 跨 flow 递归组）、subflow 递归、档位深度上限，以及
//! subflow 的重试与超时。整张图的边准入 / join / region / 单次 subflow 仍在
//! `scheduler_tests.rs`；公用脚手架由那边 `pub(super)` 提供。

use std::{cell::Cell, collections::BTreeMap};

use serde_json::{json, Value};

use crate::flow::binding::ResolvedBinding;
use crate::flow::compile::{self, Plan};
use crate::flow::doc::{Effect, FlowDoc};
use crate::flow::engine::{run, run_with_catalog, EngineError};
use crate::flow::event::{EventKind, NodeStarted, RunBound};
use crate::flow::policy::{CallCache, SystemClock};
use crate::flow::provider::{CallError, Retry};
use crate::flow::run::{NodeState, RunError, RunStatus};
use crate::flow::runlog::{replay, RunLog};
use crate::flow::validate;

use super::scheduler_tests::{doc, drive, fixture, start, Catalog, FakeRouter, TestClock, AT};

fn flow(value: Value) -> (FlowDoc, Plan) {
    let doc = validate::parse(value).expect("doc");
    let plan = compile::compile(&doc).expect("plan");
    (doc, plan)
}

/// 父文档：一个被跳过的 task 提供 `echo@1` 绑定，子流节点挂 policy。
fn subflow_parent(child: &str, policy: Value) -> (FlowDoc, Plan) {
    doc(
        json!([
            {"id": "start", "kind": "value", "out": {}},
            {"id": "warm", "kind": "task", "uses": "echo@1"},
            {"id": "s", "kind": "subflow", "flow": child, "policy": policy}
        ]),
        json!([
            {"from": "start", "to": "warm", "when": false},
            {"from": "start", "to": "s"}
        ]),
    )
}

fn child_flow() -> FlowDoc {
    flow(json!({
        "ir": "flow/2.0",
        "id": "child",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "call", "kind": "task", "uses": "echo@1"}],
            "edges": []
        }
    }))
    .0
}

fn child_two_tasks() -> FlowDoc {
    flow(json!({
        "ir": "flow/2.0",
        "id": "child2",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "a", "kind": "task", "uses": "echo@1"},
                {"id": "b", "kind": "task", "uses": "echo@1"}
            ],
            "edges": [{"from": "a", "to": "b"}]
        }
    }))
    .0
}

/// 自环 `recurse`：sum(1..n)；`step` 为 +1 时用来验证 measure 不递减。
fn recurse_doc(max_depth: u32, max_calls: u32, base_at: i64, step: i64) -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "sum",
            "kind": "recursion",
            "mode": "recurse",
            "in": {"n": {"$from": "/input/n"}},
            "base": {"$le": [{"$from": "/frame/input/n"}, base_at]},
            "base_out": {"$from": "/frame/input/n"},
            "next": {"n": {"$add": [{"$from": "/frame/input/n"}, step]}},
            "combine": {"$add": [{"$from": "/frame/input/n"}, {"$from": "/child/out"}]},
            "measure": {"$from": "/frame/input/n"},
            "max_depth": max_depth,
            "max_calls": max_calls,
            "body": {
                "nodes": [{"id": "hold", "kind": "value", "out": {"n": {"$from": "/frame/input/n"}}}],
                "edges": []
            }
        }]),
        json!([{"from": "sum", "to": "sum"}]),
    )
}

/// 跨 flow 递归组：`count` 调自己，n 递减到 0 时走基例。
fn count_flow(max_depth: u32, max_calls: u32) -> (FlowDoc, Plan) {
    let value = json!({
        "ir": "flow/2.0",
        "id": "count",
        "version": "1.0.0",
        "contract": {
            "recursion": {
                "group": "count",
                "measure": {"$from": "/input/n"},
                "max_depth": max_depth,
                "max_calls": max_calls
            }
        },
        "interface": {"capability": {"name": "count", "entry": "dec", "output": "result"}},
        "graph": {
            "nodes": [
                {"id": "dec", "kind": "value", "out": {"n": {"$sub": [{"$from": "/input/n"}, 1]}}},
                {"id": "again", "kind": "subflow", "flow": "count",
                 "in": {"n": {"$from": "/nodes/dec/out/n"}}},
                {"id": "result", "kind": "value", "join": {"mode": "any"},
                 "out": {"v": {"$if": [
                     {"$gt": [{"$from": "/input/n"}, 0]},
                     {"$from": "/nodes/again/out/v"},
                     {"$from": "/input/n"}
                 ]}}}
            ],
            "edges": [
                {"from": "dec", "to": "again", "when": {"$gt": [{"$from": "/input/n"}, 0]}},
                {"from": "dec", "to": "result"},
                {"from": "again", "to": "result", "on": "settled"}
            ]
        }
    });
    let doc = validate::parse(value).expect("count doc");
    let plan = compile::compile(&doc).expect("count plan");
    (doc, plan)
}

/// 递归组成员：调用 `calls`；`decrement` 决定 measure 是否减 1。
fn group_flow(id: &str, group: &str, calls: &str, decrement: bool) -> (FlowDoc, Plan) {
    let n = if decrement {
        json!({"$sub": [{"$from": "/input/n"}, 1]})
    } else {
        json!({"$from": "/input/n"})
    };
    flow(json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {
            "recursion": {"group": group, "measure": {"$from": "/input/n"},
                          "max_depth": 4, "max_calls": 10}
        },
        "interface": {},
        "graph": {
            "nodes": [{"id": "next", "kind": "subflow", "flow": calls,
                       "in": {"n": n}}],
            "edges": []
        }
    }))
}

#[test]
fn iterate_recursion_polls_until() {
    let (doc, plan) = doc(
        json!([{
            "id": "poll",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"attempt": {"$from": "/input/attempt"}},
            "until": {"$from": "/frame/output/ready"},
            "next": {"attempt": {"$add": [{"$from": "/frame/input/attempt"}, 1]}},
            "max": 5,
            "body": {
                "nodes": [{
                    "id": "check",
                    "kind": "value",
                    "out": {
                        "ready": {"$eq": [{"$from": "/frame/input/attempt"}, 2]},
                        "attempt": {"$from": "/frame/input/attempt"}
                    }
                }],
                "edges": []
            }
        }]),
        json!([{"from": "poll", "to": "poll"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"attempt": 0}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"ready": true, "attempt": 2})));
    assert_eq!(view.nodes["poll"].input, Some(json!({"attempt": 0})));
    assert_eq!(view.nodes["poll"].attempts, 1);
    let events = fixture.store.read("r-1").expect("read").events;
    let started: Vec<String> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::NodeStarted(started) => Some(started.node.clone()),
            _ => None,
        })
        .collect();
    for round in 1..=3 {
        assert!(
            started.contains(&format!("poll#{round}/check")),
            "缺帧限定事件 poll#{round}/check：{started:?}"
        );
    }
}

#[test]
fn iterate_recursion_stops_on_self_edge_when() {
    let (doc, plan) = doc(
        json!([{
            "id": "poll",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"n": {"$from": "/input/n"}},
            "next": {"n": {"$add": [{"$from": "/frame/input/n"}, 1]}},
            "max": 10,
            "body": {
                "nodes": [{"id": "emit", "kind": "value", "out": {"n": {"$from": "/frame/input/n"}}}],
                "edges": []
            }
        }]),
        json!([{
            "from": "poll",
            "to": "poll",
            "when": {"$lt": [{"$from": "/frame/input/n"}, 2]}
        }]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 0}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"n": 2})));
}

#[test]
fn iterate_recursion_max_exhaustion_fails() {
    let (doc, plan) = doc(
        json!([{
            "id": "poll",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"n": {"$from": "/input/n"}},
            "until": {"$eq": [{"$from": "/frame/input/n"}, 99]},
            "next": {"n": {"$add": [{"$from": "/frame/input/n"}, 1]}},
            "max": 2,
            "body": {
                "nodes": [{"id": "emit", "kind": "value", "out": {"n": {"$from": "/frame/input/n"}}}],
                "edges": []
            }
        }]),
        json!([{"from": "poll", "to": "poll"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 0}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "limit");
}

#[test]
fn recursion_with_only_its_self_edge_is_still_a_sink() {
    let (doc, plan) = doc(
        json!([{
            "id": "poll",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"x": 1},
            "until": {"$eq": [1, 1]},
            "max": 2,
            "out": {"v": {"$from": "/result/x"}}
        }]),
        json!([{"from": "poll", "to": "poll"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"v": 1})));
}

#[test]
fn a_recursion_node_can_feed_a_downstream_node() {
    let (doc, plan) = doc(
        json!([
            {
                "id": "poll",
                "kind": "recursion",
                "mode": "iterate",
                "in": {"x": 2},
                "until": {"$eq": [1, 1]},
                "max": 2
            },
            {"id": "after", "kind": "value", "out": {"y": {"$from": "/nodes/poll/out/x"}}}
        ]),
        json!([
            {"from": "poll", "to": "poll"},
            {"from": "poll", "to": "after"}
        ]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"y": 2})));
    let events = fixture.store.read("r-1").expect("read").events;
    let started: Vec<String> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::NodeStarted(started) => Some(started.node.clone()),
            _ => None,
        })
        .collect();
    assert!(
        started.contains(&"after".to_string()),
        "前缀未恢复：{started:?}"
    );
    assert!(!started.iter().any(|id| id.ends_with("/after")));
}

#[test]
fn recurse_computes_with_base_and_combine() {
    let (doc, plan) = recurse_doc(5, 10, 0, -1);
    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 3}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!(6)));
    assert_eq!(view.nodes["sum"].input, Some(json!({"n": 3})));
    assert_eq!(view.nodes["sum"].attempts, 1);
    let events = fixture.store.read("r-1").expect("read").events;
    let started: Vec<String> = events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::NodeStarted(started) => Some(started.node.clone()),
            _ => None,
        })
        .collect();
    assert!(
        started.contains(&"sum#0/hold".to_string()),
        "缺 sum#0/hold：{started:?}"
    );
    assert!(
        started.contains(&"sum#1/hold".to_string()),
        "缺 sum#1/hold：{started:?}"
    );
    assert!(
        started.contains(&"sum#2/hold".to_string()),
        "缺 sum#2/hold：{started:?}"
    );
}

#[test]
fn recurse_depth_limit_is_a_limit_failure() {
    let (doc, plan) = recurse_doc(1, 10, 0, -1);
    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 3}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "limit");
}

#[test]
fn recurse_max_calls_is_shared_across_frames() {
    let (doc, plan) = recurse_doc(10, 2, 0, -1);
    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 5}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "limit");
}

#[test]
fn recurse_measure_must_strictly_decrease() {
    let (doc, plan) = recurse_doc(5, 10, -100, 1);
    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 0}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.error.as_ref().expect("error").class,
        "implementation_error"
    );
}

#[test]
fn subflow_recursion_runs_a_base_case() {
    let (count, plan) = count_flow(2, 10);
    let mut catalog = Catalog::default();
    catalog.flows.insert("count".into(), count.clone());

    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 2}));
    let mut router = FakeRouter::ok(Value::Null);
    let view = run_with_catalog(
        &mut log,
        &count,
        &plan,
        &mut router,
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"v": 0})));
}

#[test]
fn subflow_recursion_shares_the_depth_budget() {
    let (count, plan) = count_flow(1, 10);
    let mut catalog = Catalog::default();
    catalog.flows.insert("count".into(), count.clone());

    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 3}));
    let mut router = FakeRouter::ok(Value::Null);
    let view = run_with_catalog(
        &mut log,
        &count,
        &plan,
        &mut router,
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "limit");
}

#[test]
fn the_profile_depth_cap_clamps_a_declared_recursion() {
    use crate::flow::engine::{drive as engine_drive, Drive};

    let (sum, plan) = recurse_doc(10, 100, 0, -1);
    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 5}));
    let mut router = FakeRouter::ok(Value::Null);
    let mut cache = CallCache::new();
    let mut clock = SystemClock;
    let mut env = Drive::new(&mut clock, &mut cache);
    // 档位只给 2 层：文档声明 10 层也要按 2 停。
    env.recursion_max_depth = 2;
    let view = engine_drive(&mut log, &sum, &plan, &mut router, &mut env).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    let error = view.error.expect("error");
    assert_eq!(error.class, "limit");
    assert!(
        error.detail.contains("max_depth=2"),
        "错误里要写夹取后的上限：{}",
        error.detail
    );
}

#[test]
fn the_profile_depth_cap_applies_to_cross_flow_groups() {
    use crate::flow::engine::{drive as engine_drive, Drive};

    let (count, plan) = count_flow(10, 100);
    let mut catalog = Catalog::default();
    catalog.flows.insert("count".into(), count.clone());
    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 3}));
    let mut router = FakeRouter::ok(Value::Null);
    let mut cache = CallCache::new();
    let mut clock = SystemClock;
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&catalog);
    // 组的声明是 10 层；档位只给 1 层，进组时就要按 1 夹取。
    env.recursion_max_depth = 1;
    let view = engine_drive(&mut log, &count, &plan, &mut router, &mut env).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    let error = view.error.expect("error");
    assert_eq!(error.class, "limit");
    assert!(
        error.detail.contains("max_depth=1"),
        "错误里要写夹取后的上限：{}",
        error.detail
    );
}

#[test]
fn a_group_member_cannot_call_an_undeclared_flow() {
    let (a, plan) = flow(json!({
        "ir": "flow/2.0",
        "id": "a",
        "version": "1.0.0",
        "contract": {
            "recursion": {"group": "g", "measure": {"$from": "/input/n"},
                          "max_depth": 4, "max_calls": 10}
        },
        "interface": {"capability": {"name": "a", "entry": "b", "output": "b"}},
        "graph": {
            "nodes": [{"id": "b", "kind": "subflow", "flow": "b",
                       "in": {"n": {"$from": "/input/n"}}}],
            "edges": []
        }
    }));
    let (b, _) = flow(json!({
        "ir": "flow/2.0",
        "id": "b",
        "version": "1.0.0",
        "contract": {
            "recursion": {"group": "g", "measure": {"$from": "/input/n"},
                          "max_depth": 4, "max_calls": 10}
        },
        "interface": {"capability": {"name": "b", "entry": "c", "output": "c"}},
        "graph": {
            "nodes": [{"id": "c", "kind": "subflow", "flow": "c",
                       "in": {"n": {"$from": "/input/n"}}}],
            "edges": []
        }
    }));
    let (c, _) = flow(json!({
        "ir": "flow/2.0",
        "id": "c",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "v", "kind": "value", "out": {"n": {"$from": "/input/n"}}}],
            "edges": []
        }
    }));
    let mut catalog = Catalog::default();
    catalog.flows.insert("a".into(), a.clone());
    catalog.flows.insert("b".into(), b);
    catalog.flows.insert("c".into(), c);

    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 1}));
    let mut router = FakeRouter::ok(Value::Null);
    let view = run_with_catalog(
        &mut log,
        &a,
        &plan,
        &mut router,
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    let error = view.error.as_ref().expect("error");
    assert_eq!(error.class, "implementation_error");
}

#[test]
fn subflow_recursion_rejects_a_different_group() {
    let (a, plan) = group_flow("a", "g", "b", false);
    let (b, _) = group_flow("b", "g", "c", false);
    let (c, _) = group_flow("c", "h", "c", false);
    let mut catalog = Catalog::default();
    catalog.flows.insert("a".into(), a.clone());
    catalog.flows.insert("b".into(), b);
    catalog.flows.insert("c".into(), c);

    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 1}));
    let mut router = FakeRouter::ok(Value::Null);
    let view = run_with_catalog(
        &mut log,
        &a,
        &plan,
        &mut router,
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.error.as_ref().expect("error").class,
        "implementation_error"
    );
}

#[test]
fn subflow_recursion_measure_must_decrease_across_calls() {
    let (a, plan) = group_flow("a", "g", "b", false);
    let (b, _) = group_flow("b", "g", "c", false);
    let (c, _) = group_flow("c", "g", "c", false);
    let mut catalog = Catalog::default();
    catalog.flows.insert("a".into(), a.clone());
    catalog.flows.insert("b".into(), b);
    catalog.flows.insert("c".into(), c);

    let fixture = fixture();
    let mut log = start(&fixture, json!({"n": 1}));
    let mut router = FakeRouter::ok(Value::Null);
    let view = run_with_catalog(
        &mut log,
        &a,
        &plan,
        &mut router,
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.error.as_ref().expect("error").class,
        "implementation_error"
    );
}

#[test]
fn a_subflow_retries_after_failure() {
    let (doc, plan) = subflow_parent("child", json!({"retry": {"attempts": 2, "backoff_ms": 25}}));
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child_flow());
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let calls = Cell::new(0u32);
    let mut router = FakeRouter::custom(move |_| {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            Err(CallError {
                error: RunError {
                    class: "boom".into(),
                    detail: "first attempt".into(),
                },
                retry: Retry::Never,
            })
        } else {
            Ok(json!({"ok": true}))
        }
    });
    let view = run_with_catalog(
        &mut log,
        &doc,
        &plan,
        &mut router,
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["s"].attempts, 2);
    let events = fixture.store.read("r-1").expect("read").events;
    let failed = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::NodeAttemptFailed(failed) if failed.node == "s" => Some(failed),
            _ => None,
        })
        .expect("attempt failed event");
    assert_eq!(failed.retry_in_ms, 25);
    let first = replay(&fixture.store, "r-1.s.1.child").expect("first child");
    assert_eq!(first.status, RunStatus::Failed);
    let second = replay(&fixture.store, "r-1.s.2.child").expect("second child");
    assert_eq!(second.status, RunStatus::Succeeded);
}

#[test]
fn a_subflow_retry_exhaustion_fails_the_node() {
    let (doc, plan) = subflow_parent("child", json!({"retry": {"attempts": 2}}));
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child_flow());
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = run_with_catalog(
        &mut log,
        &doc,
        &plan,
        &mut FakeRouter::fail("boom"),
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "boom");
    assert_eq!(view.nodes["s"].attempts, 2);
    assert_eq!(
        replay(&fixture.store, "r-1.s.1.child").expect("one").status,
        RunStatus::Failed
    );
    assert_eq!(
        replay(&fixture.store, "r-1.s.2.child").expect("two").status,
        RunStatus::Failed
    );
}

#[test]
fn a_prefixed_retry_safe_in_flight_can_resume() {
    let (doc, plan) = doc(
        json!([{
            "id": "poll",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"x": 1},
            "until": {"$eq": [1, 1]},
            "max": 2,
            "body": {
                "nodes": [{
                    "id": "call",
                    "kind": "task",
                    "uses": "read@1",
                    "in": {"x": {"$from": "/frame/input/x"}}
                }],
                "edges": []
            }
        }]),
        json!([{"from": "poll", "to": "poll"}]),
    );
    let fixture = fixture();
    let binding = ResolvedBinding {
        provider: "fake".into(),
        version: "1.0.0".into(),
        effect: Effect::Read,
        idempotent: true,
        stream: false,
    };
    {
        let mut log = start(&fixture, Value::Null);
        log.append(
            EventKind::RunBound(RunBound {
                bindings: BTreeMap::from([("read@1".to_string(), binding)]),
            }),
            AT,
        )
        .expect("bound");
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "poll#1/call".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("in flight");
        log.commit().expect("commit");
    }

    let mut log = RunLog::open(&fixture.store, "r-1").expect("open");
    let view = run(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    // 只读 in-flight 可以自动重派发；旧实现把带前缀的 id 当未知节点，会误停在 paused。
    assert_ne!(view.status, RunStatus::Paused);
    let events = fixture.store.read("r-1").expect("read").events;
    assert!(events
        .iter()
        .any(|event| matches!(event.kind, EventKind::RunResumed)));
}

#[test]
fn a_subflow_timeout_cancels_the_child() {
    let (doc, plan) = subflow_parent("child2", json!({"timeout_secs": 1}));
    let mut catalog = Catalog::default();
    catalog.flows.insert("child2".into(), child_two_tasks());
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let clock = TestClock::new(AT);
    let handle = clock.handle();
    let mut router = FakeRouter::custom(move |_| {
        // 第一个 task 返回时已经超过父 subflow 的 1s deadline。
        handle.set(handle.get().saturating_add(2_000));
        Ok(Value::Null)
    });
    let mut clock = clock;
    let view = run_with_catalog(
        &mut log,
        &doc,
        &plan,
        &mut router,
        &mut clock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "timeout");
    assert_eq!(view.nodes["s"].state, NodeState::Failed);
    let child = replay(&fixture.store, "r-1.s.1.child2").expect("child");
    assert_eq!(child.status, RunStatus::Cancelled);
    let events = fixture
        .store
        .read("r-1.s.1.child2")
        .expect("child events")
        .events;
    assert!(events.iter().any(|event| matches!(
        &event.kind,
        EventKind::RunCancelled(cancelled) if cancelled.reason.as_deref() == Some("timeout")
    )));
}

#[test]
fn a_non_idempotent_write_subflow_cannot_retry() {
    let (doc, plan) = subflow_parent("child", json!({"retry": {"attempts": 2}}));
    let child = flow(json!({
        "ir": "flow/2.0",
        "id": "child",
        "version": "1.0.0",
        "contract": {"effect": "write", "idempotent": false},
        "interface": {},
        "graph": {
            "nodes": [{"id": "v", "kind": "value", "out": {}}],
            "edges": []
        }
    }))
    .0;
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child);
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let error = run_with_catalog(
        &mut log,
        &doc,
        &plan,
        &mut FakeRouter::ok(Value::Null),
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect_err("unsafe retry");
    assert!(matches!(error, EngineError::Rejected(_)));
    assert_eq!(fixture.store.read("r-1").expect("read").events.len(), 1);
}

#[test]
fn a_deterministic_child_failure_is_not_retried() {
    let (doc, plan) = subflow_parent("child", json!({"retry": {"attempts": 2}}));
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child_flow());
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = run_with_catalog(
        &mut log,
        &doc,
        &plan,
        &mut FakeRouter::fail("implementation_error"),
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.nodes["s"].attempts, 1);
    assert!(replay(&fixture.store, "r-1.s.2.child").is_err());
}
