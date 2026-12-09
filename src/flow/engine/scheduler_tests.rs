//! P1-B 调度器的端到端测试：边准入、join、失败边、region、subflow。
//!
//! P1-C 的线性执行测试在 `tests.rs`；这里只覆盖「整张图」的行为，router 用
//! 一个最小的 fake，绑定解析固定成功（绑定本身由 `tests.rs` 覆盖）。

use std::{cell::Cell, collections::BTreeMap, rc::Rc};

use serde_json::{json, Value};

use crate::flow::binding::{Bindings, ResolvedBinding};
use crate::flow::compile::{self, Plan};
use crate::flow::doc::{Effect, FlowDoc};
use crate::flow::engine::{run, run_with_catalog, EngineError, FlowCatalog};
use crate::flow::event::{EventKind, NodeStarted, RunBound, RunQueued};
use crate::flow::journal::{JournalConfig, JournalStore};
use crate::flow::policy::{CallCache, Clock, SystemClock};
use crate::flow::provider::{CallContext, CallError, Retry};
use crate::flow::run::{NodeState, PauseReason, RunError, RunStatus, RunView};
use crate::flow::runlog::{replay, RunLog};
use crate::flow::validate;
use crate::platform::test_support::TempDir;

const AT: u64 = 1_700_000_000_000;

fn config() -> JournalConfig {
    let mut config = JournalConfig::default();
    config.limit.max_events = 0;
    config.limit.max_bytes = 0;
    config
}

fn doc(nodes: Value, edges: Value) -> (FlowDoc, Plan) {
    let value = json!({
        "ir": "flow/2.0",
        "id": "demo",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": nodes, "edges": edges}
    });
    let doc = validate::parse(value).expect("doc");
    let plan = compile::compile(&doc).expect("plan");
    (doc, plan)
}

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

struct TestClock {
    now: Rc<Cell<u64>>,
}

impl TestClock {
    fn new(now: u64) -> TestClock {
        TestClock {
            now: Rc::new(Cell::new(now)),
        }
    }

    fn handle(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.now)
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }

    fn sleep(&self, ms: u64) {
        self.now.set(self.now.get().saturating_add(ms));
    }
}

fn queued(input: Value) -> RunQueued {
    RunQueued {
        flow: "demo".into(),
        version: "1.0.0".into(),
        input: if input.is_null() { None } else { Some(input) },
        params: None,
        trigger: None,
        bindings: None,
        parent: None,
    }
}

type ReplyHandler = Box<dyn FnMut(&Value) -> Result<Value, CallError>>;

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
struct FakeRouter {
    calls: Vec<(String, Value)>,
    handler: ReplyHandler,
}

impl FakeRouter {
    fn ok(value: Value) -> FakeRouter {
        FakeRouter {
            calls: Vec::new(),
            handler: Box::new(move |_| Ok(value.clone())),
        }
    }

    fn fail(class: &'static str) -> FakeRouter {
        FakeRouter {
            calls: Vec::new(),
            handler: Box::new(move |_| {
                Err(CallError {
                    error: RunError {
                        class: class.into(),
                        detail: "the capability failed".into(),
                    },
                    retry: Retry::Never,
                })
            }),
        }
    }

    fn custom(handler: impl FnMut(&Value) -> Result<Value, CallError> + 'static) -> FakeRouter {
        FakeRouter {
            calls: Vec::new(),
            handler: Box::new(handler),
        }
    }
}

impl super::CapabilityRouter for FakeRouter {
    fn resolve(&mut self, _uses: &str, _bindings: &Bindings) -> Result<ResolvedBinding, RunError> {
        Ok(ResolvedBinding {
            provider: "fake".into(),
            version: "1.0.0".into(),
            effect: Effect::Read,
            idempotent: true,
            stream: false,
        })
    }

    fn call(
        &mut self,
        _uses: &str,
        binding: &ResolvedBinding,
        input: &Value,
        _ctx: &mut CallContext<'_>,
    ) -> Result<Value, CallError> {
        self.calls.push((binding.provider.clone(), input.clone()));
        (self.handler)(input)
    }
}

#[derive(Default)]
struct Catalog {
    flows: BTreeMap<String, FlowDoc>,
}

impl FlowCatalog for Catalog {
    fn resolve(&self, flow: &str, _version: Option<&str>) -> Option<FlowDoc> {
        self.flows.get(flow).cloned()
    }
}

struct Fixture {
    _dir: TempDir,
    store: JournalStore,
}

fn fixture() -> Fixture {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    Fixture { _dir: dir, store }
}

fn start(fixture: &Fixture, input: Value) -> RunLog {
    RunLog::create(&fixture.store, "r-1", queued(input), AT).expect("run log")
}

fn drive(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut FakeRouter,
) -> Result<RunView, EngineError> {
    run(log, doc, plan, router)
}

#[test]
fn a_value_chain_runs_to_the_sink() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "value", "out": {"y": {"$add": [{"$from": "/input/x"}, 1]}}},
            {"id": "b", "kind": "value", "out": {"z": {"$from": "/nodes/a/out/y"}}}
        ]),
        json!([{"from": "a", "to": "b"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"x": 1}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"z": 2})));
}

#[test]
fn a_task_calls_the_router_and_maps_the_reply() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "in": {"v": {"$from": "/input/x"}},
            "out": {"r": {"$from": "/reply/v"}}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"x": 42}));
    let mut router = FakeRouter::ok(json!({"v": 42}));
    let view = drive(&mut log, &doc, &plan, &mut router).expect("run");
    assert_eq!(view.nodes["t"].output, Some(json!({"r": 42})));
    assert_eq!(router.calls, vec![("fake".to_string(), json!({"v": 42}))]);
}

#[test]
fn a_join_all_waits_for_every_branch() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "value", "out": {"x": 1}},
            {"id": "b", "kind": "value", "out": {"x": 2}},
            {"id": "c", "kind": "value", "out": {"s": {"$add": [{"$from": "/nodes/a/out/x"}, {"$from": "/nodes/b/out/x"}]}}}
        ]),
        json!([{"from": "a", "to": "c"}, {"from": "b", "to": "c"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.nodes["c"].output, Some(json!({"s": 3})));
}

#[test]
fn a_false_when_skips_the_node_and_its_downstream() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "value", "out": {"ok": true}},
            {"id": "b", "kind": "value", "out": {"y": 1}},
            {"id": "c", "kind": "value", "out": {"z": 1}}
        ]),
        json!([
            {"from": "a", "to": "b", "when": {"$eq": [{"$from": "/nodes/a/out/ok"}, false]}},
            {"from": "b", "to": "c"}
        ]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.nodes["b"].state, NodeState::Skipped);
    assert_eq!(view.nodes["c"].state, NodeState::Skipped);
    assert_eq!(view.status, RunStatus::Succeeded);
}

#[test]
fn a_failure_edge_runs_cleanup_but_the_run_still_fails() {
    let (doc, plan) = doc(
        json!([
            {"id": "t", "kind": "task", "uses": "echo@1"},
            {"id": "clean", "kind": "value", "out": {"done": true}, "join": {"mode": "any"}}
        ]),
        json!([{"from": "t", "to": "clean", "on": "failure"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::fail("boom")).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.nodes["clean"].state, NodeState::Succeeded);
    assert_eq!(view.error.as_ref().expect("error").class, "boom");
}

#[test]
fn on_error_continue_tolerates_a_failure_as_partial() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1", "on_error": "continue"}]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::fail("boom")).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.partial);
}

#[test]
fn join_any_admits_when_one_branch_armed() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "task", "uses": "echo@1"},
            {"id": "b", "kind": "value", "out": {"x": 1}},
            {"id": "c", "kind": "value", "out": {"y": 1}, "join": {"mode": "any"}}
        ]),
        json!([{"from": "a", "to": "c"}, {"from": "b", "to": "c"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::fail("boom")).expect("run");
    assert_eq!(view.nodes["c"].state, NodeState::Succeeded);
    assert_eq!(view.status, RunStatus::Failed);
}

#[test]
fn quorum_needs_enough_armed_edges() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "task", "uses": "echo@1", "on_error": "continue"},
            {"id": "b", "kind": "value", "out": {"x": 1}},
            {"id": "c", "kind": "value", "out": {"x": 2}},
            {"id": "d", "kind": "value", "out": {"ok": true}, "join": {"mode": "quorum", "n": 2}}
        ]),
        json!([
            {"from": "a", "to": "d"},
            {"from": "b", "to": "d"},
            {"from": "c", "to": "d"}
        ]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::fail("boom")).expect("run");
    assert_eq!(view.nodes["d"].state, NodeState::Succeeded);
    assert!(view.partial);
}

#[test]
fn no_failure_join_accepts_skipped_sources() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "value", "out": {"ok": true}},
            {"id": "b", "kind": "value", "out": {"x": 1}},
            {"id": "d", "kind": "value", "out": {"done": true}, "join": {"mode": "no_failure"}}
        ]),
        json!([
            {"from": "a", "to": "b", "when": {"$eq": [{"$from": "/nodes/a/out/ok"}, false]}},
            {"from": "a", "to": "d"},
            {"from": "b", "to": "d"}
        ]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.nodes["b"].state, NodeState::Skipped);
    assert_eq!(view.nodes["d"].state, NodeState::Succeeded);
}

#[test]
fn a_sequence_region_runs_its_body_once() {
    let (doc, plan) = doc(
        json!([{
            "id": "r",
            "kind": "region",
            "mode": "sequence",
            "body": {"nodes": [{"id": "b1", "kind": "value", "out": {"v": 2}}], "edges": []},
            "out": {"$from": "/nodes/b1/out/v"}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.output, Some(json!(2)));
}

#[test]
fn a_parallel_region_runs_every_root() {
    let (doc, plan) = doc(
        json!([{
            "id": "p",
            "kind": "region",
            "mode": "parallel",
            "body": {
                "nodes": [
                    {"id": "a", "kind": "value", "out": {"x": 1}},
                    {"id": "b", "kind": "value", "out": {"y": 2}}
                ],
                "edges": []
            }
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.output, Some(json!({"a": {"x": 1}, "b": {"y": 2}})));
}

#[test]
fn a_map_region_projects_each_item() {
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {"nodes": [{"id": "double", "kind": "value", "out": {"v": {"$add": [{"$from": "/item"}, {"$from": "/item"}]}}}], "edges": []},
            "out": {"$from": "/nodes/double/out/v"}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"items": [1, 2, 3]}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.output, Some(json!([2, 4, 6])));
}

#[test]
fn a_map_body_can_read_index() {
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {"nodes": [{"id": "idx", "kind": "value", "out": {"i": {"$from": "/index"}}}], "edges": []},
            "out": {"$from": "/nodes/idx/out/i"}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"items": ["a", "b"]}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.output, Some(json!([0, 1])));
}

#[test]
fn map_tolerates_up_to_max_failures() {
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "max_failures": 1,
            "body": {"nodes": [{"id": "call", "kind": "task", "uses": "echo@1", "in": {"v": {"$from": "/item"}}}], "edges": []},
            "out": {"$from": "/nodes/call/out/v"}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"items": [1, 2, 3]}));
    let mut router = FakeRouter::custom(|input| {
        let value = input.get("v").and_then(Value::as_i64).unwrap_or(0);
        if value == 2 {
            Err(CallError {
                error: RunError {
                    class: "boom".into(),
                    detail: "item 2".into(),
                },
                retry: Retry::Never,
            })
        } else {
            Ok(json!({"v": value}))
        }
    });
    let view = drive(&mut log, &doc, &plan, &mut router).expect("run");
    assert_eq!(view.output, Some(json!([1, Value::Null, 3])));
    assert!(view.partial);
}

#[test]
fn a_loop_region_stops_at_until_with_state() {
    let (doc, plan) = doc(
        json!([{
            "id": "poll",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 2]},
            "max": 5,
            "body": {"nodes": [{"id": "step", "kind": "value", "out": {"n": {"$add": [{"$from": "/state/n"}, 1]}}}], "edges": []},
            "next": {"n": {"$from": "/nodes/step/out/n"}}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.output, Some(json!({"n": 2})));
    // loop 的每一轮是独立帧：step 每轮一个新事件 id，不再共用一个 attempts。
    for round in 1..=3 {
        assert_eq!(view.nodes[&format!("poll#{round}/step")].attempts, 1);
    }
}

#[test]
fn a_loop_that_never_stops_fails_the_region() {
    let (doc, plan) = doc(
        json!([{
            "id": "poll",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 5]},
            "max": 2,
            "body": {"nodes": [{"id": "step", "kind": "value", "out": {"n": {"$add": [{"$from": "/state/n"}, 1]}}}], "edges": []},
            "next": {"n": {"$from": "/nodes/step/out/n"}}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.error.as_ref().expect("error").class,
        "implementation_error"
    );
}

#[test]
fn nested_regions_see_their_own_body_scope() {
    let (doc, plan) = doc(
        json!([{
            "id": "outer",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [{
                    "id": "inner",
                    "kind": "region",
                    "mode": "sequence",
                    "body": {"nodes": [{"id": "deep", "kind": "value", "out": {"v": 9}}], "edges": []},
                    "out": {"$from": "/nodes/deep/out/v"}
                }],
                "edges": []
            },
            "out": {"$from": "/nodes/inner/out"}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.output, Some(json!(9)));
}

#[test]
fn a_subflow_runs_a_child_run_from_the_catalog() {
    let (child, _) = doc(
        json!([{"id": "c", "kind": "value", "out": {"y": 7}}]),
        json!([]),
    );
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child);

    let (parent, plan) = doc(
        json!([{
            "id": "s",
            "kind": "subflow",
            "flow": "child",
            "out": {"r": {"$from": "/reply/y"}}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let mut router = FakeRouter::ok(Value::Null);
    let view = run_with_catalog(
        &mut log,
        &parent,
        &plan,
        &mut router,
        &mut SystemClock,
        &mut CallCache::new(),
        Some(&catalog),
    )
    .expect("run");
    assert_eq!(view.nodes["s"].output, Some(json!({"r": 7})));

    let child_view = replay(&fixture.store, "r-1.s.1.child").expect("child journal");
    assert_eq!(child_view.status, RunStatus::Succeeded);
    assert_eq!(child_view.output, Some(json!({"y": 7})));
}

#[test]
fn admission_is_recorded_on_the_started_event() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "value", "out": {"x": 1}},
            {"id": "b", "kind": "value", "out": {"y": {"$from": "/nodes/a/out/x"}}}
        ]),
        json!([{"from": "a", "to": "b"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");

    let events = fixture.store.read("r-1").expect("read").events;
    let admission = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::NodeStarted(NodeStarted {
                node, admission, ..
            }) if node == "b" => admission.clone(),
            _ => None,
        })
        .expect("admission");
    assert_eq!(admission["mode"], "all");
    assert_eq!(admission["admitted"], true);
    assert_eq!(admission["edges"]["a->b"]["armed"], true);
}

#[test]
fn a_failure_error_is_readable_from_when() {
    let (doc, plan) = doc(
        json!([
            {"id": "t", "kind": "task", "uses": "echo@1"},
            {"id": "clean", "kind": "value", "out": {"done": true}, "join": {"mode": "any"}}
        ]),
        json!([{
            "from": "t",
            "to": "clean",
            "on": "failure",
            "when": {"$eq": [{"$from": "/nodes/t/error/class"}, "boom"]}
        }]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::fail("boom")).expect("run");
    assert_eq!(view.nodes["clean"].state, NodeState::Succeeded);
}

#[test]
fn a_map_item_that_skips_a_previously_run_node_stays_consistent() {
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {
                "nodes": [
                    {"id": "a", "kind": "value", "out": {"ok": true}},
                    {"id": "b", "kind": "value", "out": {"y": 1}}
                ],
                "edges": [{"from": "a", "to": "b", "when": {"$eq": [{"$from": "/item"}, 1]}}]
            }
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, json!({"items": [1, 2]}));
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!([{"y": 1}, Value::Null])));
    assert_eq!(view.nodes["m#1/b"].attempts, 1);
}

#[test]
fn opaque_nodes_are_rejected_before_any_event() {
    let (doc, plan) = doc(
        json!([{
            "id": "x",
            "kind": "opaque",
            "origin": {"format": "n8n", "type": "http"}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let error =
        drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect_err("unsupported");
    assert!(matches!(error, EngineError::Unsupported(_)));
    assert_eq!(fixture.store.read("r-1").expect("read").events.len(), 1);
}

#[test]
fn a_gate_policy_pauses_before_any_dispatch() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"gate": true}
        }]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("gate");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Gate));
    assert_eq!(view.nodes.len(), 0);
}

#[test]
fn a_root_with_join_any_is_skipped() {
    let (doc, plan) = doc(
        json!([{"id": "a", "kind": "value", "out": {"x": 1}, "join": {"mode": "any"}}]),
        json!([]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.nodes["a"].state, NodeState::Skipped);
    assert_eq!(view.status, RunStatus::Succeeded);
}

#[test]
fn a_port_label_does_not_change_admission() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "value", "out": {"x": 1}},
            {"id": "b", "kind": "value", "out": {"y": {"$from": "/nodes/a/out/x"}}}
        ]),
        json!([{"from": "a", "to": "b", "port": "body"}]),
    );
    let fixture = fixture();
    let mut log = start(&fixture, Value::Null);
    let view = drive(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null)).expect("run");
    assert_eq!(view.nodes["b"].state, NodeState::Succeeded);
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
