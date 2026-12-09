#![cfg(test)]
//! #819：flow 嵌套结构矩阵（region / subflow / recursion 互嵌）的结果正确性与断点恢复。
//!
//! 每类结构至少一条精确结果断言；恢复类用例都走「暂停 → 丢 writer 重开 journal →
//! 继续 → 精确结果」的路径，并用 `node.started` 计数证明已结算节点没有重跑。
//! 帧坐标口径见 ADR-0062：map/loop/recursion body 的事件 id 带前缀，sequence/parallel
//! body 不新增前缀；跨 flow 递归组内的暂停在加载期拒绝，不在本文件里恢复。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{json, Value};

use crate::flow::compile::{self, Plan};
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{drive, signal, submit, Drive, FlowCatalog};
use crate::flow::event::{EventKind, RunQueued};
use crate::flow::journal::{FsyncMode, JournalConfig, JournalLimit, JournalStore, OnExceed};
use crate::flow::policy::{CallCache, Clock};
use crate::flow::run::{NodeState, PauseReason, RunStatus, RunView};
use crate::flow::runlog::RunLog;
use crate::flow::validate;
use crate::platform::test_support::TempDir;

use crate::flow::provider::ProviderSet;

const AT: u64 = 1_700_000_000_000;

struct FakeClock {
    now: Rc<Cell<u64>>,
}

impl FakeClock {
    fn new(now: u64) -> FakeClock {
        FakeClock {
            now: Rc::new(Cell::new(now)),
        }
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }

    fn sleep(&self, ms: u64) {
        self.now.set(self.now.get().saturating_add(ms));
    }
}

fn config() -> JournalConfig {
    JournalConfig {
        fsync: FsyncMode::Tick,
        limit: JournalLimit {
            max_events: 0,
            max_bytes: 0,
            on_exceed: OnExceed::Pause,
        },
        ..JournalConfig::default()
    }
}

fn flow_doc(id: &str, contract: Value, nodes: Value, edges: Value) -> (FlowDoc, Plan) {
    let value = json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": contract,
        "interface": {},
        "graph": {"nodes": nodes, "edges": edges}
    });
    let doc = validate::parse(value).expect("doc");
    let plan = compile::compile(&doc).expect("plan");
    (doc, plan)
}

fn doc(nodes: Value, edges: Value) -> (FlowDoc, Plan) {
    flow_doc("demo", json!({}), nodes, edges)
}

/// 最小 human：表单一律要一个布尔 `ok`；`out` 可选。
fn human(id: &str, out: Option<Value>) -> Value {
    let mut node = json!({
        "id": id,
        "kind": "human",
        "form": {"schema": {
            "type": "object",
            "required": ["ok"],
            "additionalProperties": false,
            "properties": {"ok": {"type": "boolean"}}
        }}
    });
    if let Some(out) = out {
        node["out"] = out;
    }
    node
}

fn child(id: &str, nodes: Value, edges: Value) -> FlowDoc {
    flow_doc(id, json!({}), nodes, edges).0
}

#[derive(Default)]
struct Catalog {
    flows: BTreeMap<String, FlowDoc>,
}

impl Catalog {
    fn with(flows: Vec<(&str, FlowDoc)>) -> Catalog {
        let mut catalog = Catalog::default();
        for (name, doc) in flows {
            catalog.flows.insert(name.into(), doc);
        }
        catalog
    }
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

impl Fixture {
    fn new() -> Fixture {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, config());
        Fixture { _dir: dir, store }
    }

    fn start(&self, input: Value) -> RunLog {
        let input = if input.is_null() { None } else { Some(input) };
        RunLog::create(
            &self.store,
            "r-1",
            RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input,
                params: None,
                trigger: None,
                bindings: None,
                parent: None,
            },
            AT,
        )
        .expect("run log")
    }

    /// 模拟 kill -9：丢掉 writer，重新打开 journal；已结算的节点从 journal 播种。
    fn reopen(&self) -> RunLog {
        RunLog::open(&self.store, "r-1").expect("reopen")
    }
}

struct Harness {
    clock: FakeClock,
    cache: CallCache,
    set: ProviderSet,
}

impl Harness {
    fn new() -> Harness {
        Harness {
            clock: FakeClock::new(AT),
            cache: CallCache::new(),
            set: ProviderSet::new(),
        }
    }

    fn drive(
        &mut self,
        log: &mut RunLog,
        doc: &FlowDoc,
        plan: &Plan,
        catalog: Option<&dyn FlowCatalog>,
    ) -> RunView {
        let mut env = Drive::new(&mut self.clock, &mut self.cache);
        env.catalog = catalog;
        drive(log, doc, plan, &mut self.set, &mut env).expect("drive")
    }

    fn submit(
        &mut self,
        log: &mut RunLog,
        doc: &FlowDoc,
        plan: &Plan,
        catalog: Option<&dyn FlowCatalog>,
        wait_id: &str,
        values: Value,
    ) -> RunView {
        let mut env = Drive::new(&mut self.clock, &mut self.cache);
        env.catalog = catalog;
        submit(log, doc, plan, &mut self.set, &mut env, wait_id, values).expect("submit")
    }

    fn signal(
        &mut self,
        log: &mut RunLog,
        doc: &FlowDoc,
        plan: &Plan,
        catalog: Option<&dyn FlowCatalog>,
        wait_id: &str,
        payload: Option<Value>,
    ) -> RunView {
        let mut env = Drive::new(&mut self.clock, &mut self.cache);
        env.catalog = catalog;
        signal(log, doc, plan, &mut self.set, &mut env, wait_id, payload).expect("signal")
    }
}

/// 一条 run 的 `node.started` 次数表；用来证明恢复没有重派已结算节点。
pub(super) fn started_counts(store: &JournalStore, run: &str) -> BTreeMap<String, u32> {
    let read = store.read(run).expect("journal");
    let mut counts = BTreeMap::new();
    for event in &read.events {
        if let EventKind::NodeStarted(started) = &event.kind {
            *counts.entry(started.node.clone()).or_insert(0) += 1;
        }
    }
    counts
}

fn assert_started_once(store: &JournalStore, run: &str, nodes: &[&str]) {
    let counts = started_counts(store, run);
    for node in nodes {
        assert_eq!(
            counts.get(*node).copied().unwrap_or(0),
            1,
            "{node} 的 node.started 次数应为 1：{counts:?}"
        );
    }
}

fn replay(store: &JournalStore, run: &str) -> RunView {
    crate::flow::runlog::replay(store, run).expect("child replay")
}

#[test]
fn n1_nested_sequence_regions_return_the_inner_value() {
    let (doc, plan) = doc(
        json!([{
            "id": "outer",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [
                    {"id": "pre", "kind": "value", "out": {"n": 2}},
                    {
                        "id": "inner",
                        "kind": "region",
                        "mode": "sequence",
                        "body": {
                            "nodes": [{"id": "mid", "kind": "value",
                                       "out": {"m": {"$add": [{"$from": "/nodes/pre/out/n"}, 1]}}}],
                            "edges": []
                        },
                        "out": {"v": {"$mul": [{"$from": "/nodes/mid/out/m"}, 2]}}
                    }
                ],
                "edges": [{"from": "pre", "to": "inner"}]
            },
            "out": {
                "n": {"$from": "/nodes/pre/out/n"},
                "v": {"$from": "/nodes/inner/out/v"}
            }
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);
    let view = h.drive(&mut log, &doc, &plan, None);

    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"n": 2, "v": 6})));
    for node in ["outer", "inner", "pre", "mid"] {
        assert_eq!(view.nodes[node].attempts, 1, "{node}");
    }
    assert_started_once(&fixture.store, "r-1", &["outer", "inner", "pre", "mid"]);
}

#[test]
fn n1_a_human_inside_two_sequence_regions_resumes_without_rerunning_outer_nodes() {
    let (doc, plan) = doc(
        json!([{
            "id": "outer",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [
                    {"id": "pre", "kind": "value", "out": {"n": 1}},
                    {
                        "id": "inner",
                        "kind": "region",
                        "mode": "sequence",
                        "body": {
                            "nodes": [
                                {"id": "mark", "kind": "value", "out": {"m": 2}},
                                human("ask", None),
                                {"id": "done", "kind": "value", "out": {
                                    "ok": {"$from": "/nodes/ask/out/ok"},
                                    "n": {"$from": "/nodes/pre/out/n"},
                                    "m": {"$from": "/nodes/mark/out/m"}
                                }}
                            ],
                            "edges": [
                                {"from": "mark", "to": "ask"},
                                {"from": "ask", "to": "done"}
                            ]
                        },
                        "out": {"$from": "/nodes/done/out"}
                    }
                ],
                "edges": [{"from": "pre", "to": "inner"}]
            },
            "out": {"$from": "/nodes/inner/out"}
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);

    let paused = h.drive(&mut log, &doc, &plan, None);
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("ask"));
    assert_eq!(paused.wait_id.as_deref(), Some("ask#1"));
    assert_started_once(&fixture.store, "r-1", &["pre", "mark", "ask"]);
    let wait_id = paused.wait_id.clone().expect("wait_id");

    // kill -9：重开 journal 后仍在同一暂停点，外层已完成节点不重派。
    drop(log);
    let mut log = fixture.reopen();
    let again = h.drive(&mut log, &doc, &plan, None);
    assert_eq!(again.status, RunStatus::Paused);
    assert_eq!(again.wait_id.as_deref(), Some(wait_id.as_str()));
    assert_eq!(again.nodes["pre"].attempts, 1);
    assert_eq!(again.nodes["mark"].attempts, 1);

    let done = h.submit(&mut log, &doc, &plan, None, &wait_id, json!({"ok": true}));
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"ok": true, "n": 1, "m": 2})));
    assert_started_once(&fixture.store, "r-1", &["pre", "mark", "ask", "done"]);
    assert_eq!(done.nodes["ask"].state, NodeState::Succeeded);
}

#[test]
fn n2_nested_parallel_regions_keep_each_branch_result() {
    let (doc, plan) = doc(
        json!([{
            "id": "p",
            "kind": "region",
            "mode": "parallel",
            "body": {
                "nodes": [
                    {"id": "a", "kind": "value", "out": {"x": 1}},
                    {
                        "id": "q",
                        "kind": "region",
                        "mode": "parallel",
                        "body": {
                            "nodes": [
                                {"id": "c", "kind": "value", "out": {"y": 2}},
                                {"id": "d", "kind": "value", "out": {"z": 3}}
                            ],
                            "edges": []
                        }
                    }
                ],
                "edges": []
            }
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);
    let view = h.drive(&mut log, &doc, &plan, None);

    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(
        view.output,
        Some(json!({"a": {"x": 1}, "q": {"c": {"y": 2}, "d": {"z": 3}}}))
    );
    for node in ["p", "q", "a", "c", "d"] {
        assert_eq!(view.nodes[node].attempts, 1, "{node}");
    }
}

#[test]
fn n2_a_human_in_an_inner_parallel_branch_resumes_alone() {
    let (doc, plan) = doc(
        json!([{
            "id": "p",
            "kind": "region",
            "mode": "parallel",
            "body": {
                "nodes": [
                    {"id": "a_done", "kind": "value", "out": {"x": 1}},
                    {
                        "id": "z_inner",
                        "kind": "region",
                        "mode": "parallel",
                        "body": {"nodes": [human("ask", None)], "edges": []}
                    }
                ],
                "edges": []
            }
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);

    let paused = h.drive(&mut log, &doc, &plan, None);
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("ask"));
    // parallel body 不新增帧前缀，所以暂停坐标就是逻辑节点 id。
    assert_eq!(paused.wait_id.as_deref(), Some("ask#1"));
    assert_eq!(paused.nodes["a_done"].state, NodeState::Succeeded);
    let wait_id = paused.wait_id.clone().expect("wait_id");

    drop(log);
    let mut log = fixture.reopen();
    let again = h.drive(&mut log, &doc, &plan, None);
    assert_eq!(again.wait_id.as_deref(), Some(wait_id.as_str()));

    let done = h.submit(&mut log, &doc, &plan, None, &wait_id, json!({"ok": true}));
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(
        done.output,
        Some(json!({"a_done": {"x": 1}, "z_inner": {"ok": true}}))
    );
    assert_started_once(&fixture.store, "r-1", &["a_done", "ask"]);
}

#[test]
fn n3_a_map_of_loops_projects_each_item() {
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {
                "nodes": [{
                    "id": "loop",
                    "kind": "region",
                    "mode": "loop",
                    "state": {"v": 0},
                    "until": {"$ge": [{"$from": "/state/v"}, 5]},
                    "max": 10,
                    "body": {
                        "nodes": [{"id": "step", "kind": "value",
                                   "out": {"v": {"$add": [
                                       {"$from": "/state/v"},
                                       {"$from": "/item"}
                                   ]}}}],
                        "edges": []
                    },
                    "next": {"v": {"$from": "/nodes/step/out/v"}},
                    "out": {"v": {"$from": "/state/v"}}
                }],
                "edges": []
            },
            "out": {"$from": "/nodes/loop/out/v"}
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(json!({"items": [1, 2, 3]}));
    let view = h.drive(&mut log, &doc, &plan, None);

    assert_eq!(view.status, RunStatus::Succeeded, "{:?}", view.error);
    assert_eq!(view.output, Some(json!([5, 6, 6])));
    // 帧前缀叠加：map 项 → loop 轮次 → body 节点。
    assert_eq!(view.nodes["m#1/loop#1/step"].output, Some(json!({"v": 1})));
    assert_eq!(view.nodes["m#2/loop#3/step"].output, Some(json!({"v": 6})));
    assert_eq!(view.nodes["m#3/loop#3/step"].output, Some(json!({"v": 9})));
    for event in [
        "m#1/loop#1/step",
        "m#1/loop#6/step",
        "m#2/loop#1/step",
        "m#3/loop#3/step",
    ] {
        assert_eq!(view.nodes[event].attempts, 1, "{event}");
    }
}

#[test]
fn n3_a_loop_of_maps_resumes_from_the_paused_round() {
    let (doc, plan) = doc(
        json!([{
            "id": "rounds",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 2]},
            "max": 3,
            "body": {
                "nodes": [
                    {"id": "capture", "kind": "value", "out": {"n": {"$from": "/state/n"}}},
                    {
                        "id": "m",
                        "kind": "region",
                        "mode": "map",
                        "over": {"$from": "/input/tags"},
                        "body": {
                            "nodes": [
                                {"id": "bump", "kind": "value", "out": {"v": {"$add": [
                                    {"$mul": [{"$from": "/index"}, 10]},
                                    {"$from": "/nodes/capture/out/n"}
                                ]}}},
                                human("ask", None)
                            ],
                            "edges": [{"from": "bump", "to": "ask",
                                       "when": {"$and": [
                                           {"$eq": [{"$from": "/item"}, "b"]},
                                           {"$eq": [{"$from": "/nodes/capture/out/n"}, 1]}
                                       ]}}]
                        },
                        "out": {"$from": "/nodes/bump/out/v"}
                    }
                ],
                "edges": [{"from": "capture", "to": "m"}]
            },
            "next": {"n": {"$add": [{"$from": "/state/n"}, 1]}},
            "out": {"n": {"$from": "/state/n"}}
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(json!({"tags": ["a", "b"]}));

    let paused = h.drive(&mut log, &doc, &plan, None);
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_node.as_deref(), Some("rounds#2/m#2/ask"));
    assert_eq!(paused.wait_id.as_deref(), Some("rounds#2/m#2/ask#1"));
    let wait_id = paused.wait_id.clone().expect("wait_id");
    assert_eq!(
        paused.nodes["rounds#2/m#1/bump"].output,
        Some(json!({"v": 1}))
    );
    assert_eq!(
        paused.nodes["rounds#2/m#2/bump"].output,
        Some(json!({"v": 11}))
    );

    drop(log);
    let mut log = fixture.reopen();
    let again = h.drive(&mut log, &doc, &plan, None);
    assert_eq!(again.wait_id.as_deref(), Some(wait_id.as_str()));
    assert_eq!(again.nodes["rounds#1/m#1/bump"].attempts, 1);
    assert_eq!(again.nodes["rounds#1/m#2/bump"].attempts, 1);

    let done = h.submit(&mut log, &doc, &plan, None, &wait_id, json!({"ok": true}));
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"n": 2})));
    assert_started_once(
        &fixture.store,
        "r-1",
        &[
            "rounds#1/m#1/bump",
            "rounds#1/m#2/bump",
            "rounds#2/m#1/bump",
            "rounds#2/m#2/bump",
            "rounds#2/m#2/ask",
        ],
    );
}

#[test]
fn n4_a_sequence_region_around_a_subflow_returns_its_reply() {
    let leaf = child(
        "leaf",
        json!([{"id": "bump", "kind": "value", "out": {"v": 7}}]),
        json!([]),
    );
    let catalog = Catalog::with(vec![("leaf", leaf)]);
    let (doc, plan) = doc(
        json!([{
            "id": "box",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [{
                    "id": "s",
                    "kind": "subflow",
                    "flow": "leaf",
                    "out": {"r": {"$from": "/reply/v"}}
                }],
                "edges": []
            },
            "out": {"$from": "/nodes/s/out/r"}
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);
    let view = h.drive(&mut log, &doc, &plan, Some(&catalog));

    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!(7)));
    assert_eq!(view.nodes["box"].attempts, 1);
    assert_eq!(view.nodes["s"].attempts, 1);
    let leaf_view = replay(&fixture.store, "r-1.s.1.leaf");
    assert_eq!(leaf_view.status, RunStatus::Succeeded);
    assert_eq!(leaf_view.output, Some(json!({"v": 7})));
    assert_eq!(leaf_view.nodes["bump"].attempts, 1);
}

#[test]
fn n5_a_subflow_region_human_pauses_only_its_parallel_branch() {
    let inside = child(
        "inside",
        json!([{
            "id": "box",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [
                    human("ask", None),
                    {"id": "done", "kind": "value",
                     "out": {"ok": {"$from": "/nodes/ask/out/ok"}}}
                ],
                "edges": [{"from": "ask", "to": "done"}]
            },
            "out": {"$from": "/nodes/done/out"}
        }]),
        json!([]),
    );
    let catalog = Catalog::with(vec![("inside", inside)]);
    let (doc, plan) = doc(
        json!([{
            "id": "p",
            "kind": "region",
            "mode": "parallel",
            "body": {
                "nodes": [
                    {"id": "a_done", "kind": "value", "out": {"x": 1}},
                    {"id": "s", "kind": "subflow", "flow": "inside",
                     "out": {"r": {"$from": "/reply/ok"}}}
                ],
                "edges": []
            }
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);

    let paused = h.drive(&mut log, &doc, &plan, Some(&catalog));
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("s"));
    assert_eq!(paused.child_run.as_deref(), Some("r-1.s.1.inside"));
    assert_eq!(paused.child_wait_id.as_deref(), Some("ask#1"));
    assert_eq!(paused.wait_id.as_deref(), Some("r-1.s.1.inside#ask#1"));
    // 同一 parallel body 里先结算的分支不会因另一个分支的子 run 暂停而重跑。
    assert_eq!(paused.nodes["a_done"].attempts, 1);
    let wait_id = paused.wait_id.clone().expect("wait_id");

    drop(log);
    let mut log = fixture.reopen();
    let again = h.drive(&mut log, &doc, &plan, Some(&catalog));
    assert_eq!(again.status, RunStatus::Paused);
    assert_eq!(again.child_run.as_deref(), Some("r-1.s.1.inside"));
    assert_eq!(again.wait_id.as_deref(), Some(wait_id.as_str()));

    let done = h.submit(
        &mut log,
        &doc,
        &plan,
        Some(&catalog),
        &wait_id,
        json!({"ok": true}),
    );
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(
        done.output,
        Some(json!({"a_done": {"x": 1}, "s": {"r": true}}))
    );
    assert_started_once(&fixture.store, "r-1", &["a_done", "s"]);
    let child_view = replay(&fixture.store, "r-1.s.1.inside");
    assert_eq!(child_view.status, RunStatus::Succeeded);
    assert_eq!(child_view.output, Some(json!({"ok": true})));
    assert_started_once(&fixture.store, "r-1.s.1.inside", &["ask", "done"]);
    assert_eq!(child_view.nodes["box"].attempts, 2);
}

#[test]
fn n6_a_three_level_subflow_chain_resumes_at_the_deepest_human() {
    let end = child("end", json!([human("ask", None)]), json!([]));
    let mid = child(
        "mid",
        json!([{"id": "s2", "kind": "subflow", "flow": "end",
                "out": {"ok": {"$from": "/reply/ok"}}}]),
        json!([]),
    );
    let catalog = Catalog::with(vec![("mid", mid), ("end", end)]);
    let (doc, plan) = doc(
        json!([{"id": "s1", "kind": "subflow", "flow": "mid",
                "out": {"ok": {"$from": "/reply/ok"}}}]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);

    let paused = h.drive(&mut log, &doc, &plan, Some(&catalog));
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_node.as_deref(), Some("s1"));
    assert_eq!(paused.child_run.as_deref(), Some("r-1.s1.1.mid"));
    assert_eq!(
        paused.child_wait_id.as_deref(),
        Some("r-1.s1.1.mid.s2.1.end#ask#1")
    );
    let wait_id = paused.wait_id.clone().expect("wait_id");
    assert_eq!(fixture.store.list_runs().len(), 3);

    drop(log);
    let mut log = fixture.reopen();
    let again = h.drive(&mut log, &doc, &plan, Some(&catalog));
    assert_eq!(again.wait_id.as_deref(), Some(wait_id.as_str()));
    // 重开父 run 不新建子 run；三层仍是三条 journal。
    assert_eq!(fixture.store.list_runs().len(), 3);

    let done = h.submit(
        &mut log,
        &doc,
        &plan,
        Some(&catalog),
        &wait_id,
        json!({"ok": true}),
    );
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"ok": true})));
    assert_started_once(&fixture.store, "r-1", &["s1"]);
    let mid_view = replay(&fixture.store, "r-1.s1.1.mid");
    let end_view = replay(&fixture.store, "r-1.s1.1.mid.s2.1.end");
    assert_eq!(mid_view.status, RunStatus::Succeeded);
    assert_eq!(mid_view.output, Some(json!({"ok": true})));
    assert_eq!(end_view.status, RunStatus::Succeeded);
    assert_eq!(end_view.output, Some(json!({"ok": true})));
    assert_started_once(&fixture.store, "r-1.s1.1.mid", &["s2"]);
    assert_started_once(&fixture.store, "r-1.s1.1.mid.s2.1.end", &["ask"]);
}

/// 跨 flow 递归组成员：region 里放 subflow；`n <= 0` 时走基例，否则调用对端。
fn pingpong(id: &str, target: &str, max_depth: u32) -> (FlowDoc, Plan) {
    flow_doc(
        id,
        json!({"recursion": {
            "group": "pingpong",
            "measure": {"$from": "/input/n"},
            "max_depth": max_depth,
            "max_calls": 10
        }}),
        json!([{
            "id": "box",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [
                    {"id": "dec", "kind": "value",
                     "out": {"n": {"$sub": [{"$from": "/input/n"}, 1]}}},
                    {"id": "next", "kind": "subflow", "flow": target,
                     "in": {"n": {"$from": "/nodes/dec/out/n"}},
                     "out": {"v": {"$from": "/reply/v"}}}
                ],
                "edges": [{"from": "dec", "to": "next",
                           "when": {"$gt": [{"$from": "/input/n"}, 0]}}]
            },
            "out": {"v": {"$if": [
                {"$gt": [{"$from": "/input/n"}, 0]},
                {"$from": "/nodes/next/out/v"},
                {"$from": "/input/n"}
            ]}}
        }, {
            "id": "result",
            "kind": "value",
            "out": {"v": {"$from": "/nodes/box/out/v"}}
        }]),
        json!([{"from": "box", "to": "result"}]),
    )
}

#[test]
fn n7_mutual_recursion_through_regions_returns_the_base_value() {
    let (ping, plan) = pingpong("ping", "pong", 2);
    let (pong, _) = pingpong("pong", "ping", 2);
    let catalog = Catalog::with(vec![("ping", ping.clone()), ("pong", pong)]);
    // 根图直接跑 ping 文档，避免额外包一层；catalog 同时提供对端。
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(json!({"n": 3}));
    let view = h.drive(&mut log, &ping, &plan, Some(&catalog));

    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"v": 0})));
    // 深度：根 depth 0 → 对端 depth 1 → 对端 depth 2 → 基例；共 4 条 run。
    let runs = fixture.store.list_runs();
    assert_eq!(runs.len(), 4, "{runs:?}");
    for run in &runs {
        assert_eq!(
            replay(&fixture.store, run).status,
            RunStatus::Succeeded,
            "{run}"
        );
    }
    assert_started_once(&fixture.store, "r-1", &["box", "result"]);
}

#[test]
fn n7_mutual_recursion_over_the_depth_budget_fails() {
    let (ping, plan) = pingpong("ping", "pong", 2);
    let (pong, _) = pingpong("pong", "ping", 2);
    let catalog = Catalog::with(vec![("ping", ping.clone()), ("pong", pong)]);
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(json!({"n": 4}));
    let view = h.drive(&mut log, &ping, &plan, Some(&catalog));

    assert_eq!(view.status, RunStatus::Failed);
    let error = view.error.expect("error");
    assert_eq!(error.class, "limit");
    assert!(
        error.detail.contains("max_depth=2"),
        "深度上限应来自声明值：{}",
        error.detail
    );
    // 组内失败只沿父链收口：父 run 没有输出、child 绑定已清空，所有已创建的
    // 组内 run 都是 failed，没有留下 succeeded 的半截 run。
    assert!(view.output.is_none());
    assert!(view.children.is_empty(), "{:?}", view.children);
    let runs = fixture.store.list_runs();
    assert_eq!(runs.len(), 4, "{runs:?}");
    for run in &runs {
        let run_view = replay(&fixture.store, run);
        assert_eq!(run_view.status, RunStatus::Failed, "{run}");
        assert!(run_view.output.is_none(), "{run} 不应有输出");
    }
}

#[test]
fn n8_a_loop_inside_a_loop_resumes_at_the_inner_round() {
    let (doc, plan) = doc(
        json!([{
            "id": "outer",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 2]},
            "max": 3,
            "body": {
                "nodes": [
                    {"id": "mark", "kind": "value", "out": {"n": {"$from": "/state/n"}}},
                    {
                        "id": "inner",
                        "kind": "region",
                        "mode": "loop",
                        "state": {"v": 0},
                        "until": {"$ge": [{"$from": "/state/v"}, 20]},
                        "max": 4,
                        "body": {
                            "nodes": [
                                {"id": "bump", "kind": "value",
                                 "out": {"v": {"$add": [{"$from": "/state/v"}, 10]}}},
                                human("ask", None)
                            ],
                            "edges": [{"from": "bump", "to": "ask",
                                       "when": {"$and": [
                                           {"$eq": [{"$from": "/state/v"}, 10]},
                                           {"$eq": [{"$from": "/nodes/mark/out/n"}, 1]}
                                       ]}}]
                        },
                        "next": {"v": {"$from": "/nodes/bump/out/v"}},
                        "out": {"v": {"$from": "/nodes/bump/out/v"}}
                    }
                ],
                "edges": [{"from": "mark", "to": "inner"}]
            },
            "next": {"n": {"$add": [{"$from": "/state/n"}, 1]}},
            "out": {
                "n": {"$from": "/state/n"},
                "inner": {"$from": "/nodes/inner/out/v"}
            }
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);

    let paused = h.drive(&mut log, &doc, &plan, None);
    assert_eq!(paused.status, RunStatus::Paused, "{:?}", paused.error);
    assert_eq!(paused.pause_node.as_deref(), Some("outer#2/inner#2/ask"));
    assert_eq!(paused.wait_id.as_deref(), Some("outer#2/inner#2/ask#1"));
    let wait_id = paused.wait_id.clone().expect("wait_id");
    assert_eq!(
        paused.nodes["outer#1/inner#2/bump"].output,
        Some(json!({"v": 20}))
    );

    drop(log);
    let mut log = fixture.reopen();
    let again = h.drive(&mut log, &doc, &plan, None);
    assert_eq!(again.wait_id.as_deref(), Some(wait_id.as_str()));
    assert_eq!(again.nodes["outer#1/inner#1/bump"].attempts, 1);
    assert_eq!(again.nodes["outer#1/inner#2/bump"].attempts, 1);

    let done = h.submit(&mut log, &doc, &plan, None, &wait_id, json!({"ok": true}));
    assert_eq!(done.status, RunStatus::Succeeded);
    // 内层帧（20/30）不污染外层 state；外层只按自己的 n 收口。
    assert_eq!(done.output, Some(json!({"n": 2, "inner": 30})));
    assert_started_once(
        &fixture.store,
        "r-1",
        &[
            "outer#1/inner#1/bump",
            "outer#1/inner#2/bump",
            "outer#2/inner#1/bump",
            "outer#2/inner#2/bump",
            "outer#2/inner#2/ask",
        ],
    );
}

#[test]
fn n8_a_map_item_can_run_an_iterate_recursion() {
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {
                "nodes": [{
                    "id": "rec",
                    "kind": "recursion",
                    "mode": "iterate",
                    "in": {"n": 0},
                    "until": {"$ge": [
                        {"$from": "/nodes/inc/out/n"},
                        {"$from": "/item"}
                    ]},
                    "next": {"n": {"$from": "/nodes/inc/out/n"}},
                    "max": 5,
                    "body": {
                        "nodes": [{"id": "inc", "kind": "value",
                                   "out": {"n": {"$add": [{"$from": "/frame/input/n"}, 1]}}}],
                        "edges": []
                    }
                }],
                "edges": [{"from": "rec", "to": "rec"}]
            },
            "out": {"$from": "/nodes/rec/out/n"}
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(json!({"items": [1, 2, 3]}));
    let view = h.drive(&mut log, &doc, &plan, None);

    assert_eq!(view.status, RunStatus::Succeeded, "{:?}", view.error);
    assert_eq!(view.output, Some(json!([1, 2, 3])));
    for (frame, value) in [
        ("m#1/rec#1/inc", 1),
        ("m#2/rec#1/inc", 1),
        ("m#2/rec#2/inc", 2),
        ("m#3/rec#3/inc", 3),
    ] {
        assert_eq!(
            view.nodes[frame].output,
            Some(json!({"n": value})),
            "{frame}"
        );
        assert_eq!(view.nodes[frame].attempts, 1, "{frame}");
    }
}

#[test]
fn n9_a_map_starts_one_subflow_per_item() {
    let leaf = child(
        "leaf",
        json!([{"id": "bump", "kind": "value",
                "out": {"v": {"$add": [{"$from": "/input/n"}, 10]}}}]),
        json!([]),
    );
    let catalog = Catalog::with(vec![("leaf", leaf)]);
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {
                "nodes": [{"id": "s", "kind": "subflow", "flow": "leaf",
                           "in": {"n": {"$from": "/item"}},
                           "out": {"v": {"$from": "/reply/v"}}}],
                "edges": []
            },
            "out": {"$from": "/nodes/s/out/v"}
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(json!({"items": [1, 2, 3]}));
    let view = h.drive(&mut log, &doc, &plan, Some(&catalog));

    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!([11, 12, 13])));
    assert_eq!(
        fixture.store.list_runs(),
        vec![
            "r-1".to_string(),
            "r-1.m#1%2Fs.1.leaf".to_string(),
            "r-1.m#2%2Fs.1.leaf".to_string(),
            "r-1.m#3%2Fs.1.leaf".to_string(),
        ]
    );
    for (run, value) in [
        ("r-1.m#1%2Fs.1.leaf", 11),
        ("r-1.m#2%2Fs.1.leaf", 12),
        ("r-1.m#3%2Fs.1.leaf", 13),
    ] {
        let child = replay(&fixture.store, run);
        assert_eq!(child.status, RunStatus::Succeeded, "{run}");
        assert_eq!(child.output, Some(json!({"v": value})), "{run}");
        assert_started_once(&fixture.store, run, &["bump"]);
    }
}

#[test]
fn n9_a_parallel_region_of_subflows_joins_each_reply() {
    let fan = child(
        "fan",
        json!([{
            "id": "q",
            "kind": "region",
            "mode": "parallel",
            "body": {
                "nodes": [
                    {"id": "x", "kind": "value", "out": {"v": {"$from": "/input/base"}}},
                    {"id": "y", "kind": "value",
                     "out": {"v": {"$add": [{"$from": "/input/base"}, 1]}}}
                ],
                "edges": []
            }
        }]),
        json!([]),
    );
    let catalog = Catalog::with(vec![("fan", fan)]);
    let (doc, plan) = doc(
        json!([{
            "id": "p",
            "kind": "region",
            "mode": "parallel",
            "body": {
                "nodes": [
                    {"id": "left", "kind": "subflow", "flow": "fan",
                     "in": {"base": 10}, "out": {"pair": {"$from": "/reply"}}},
                    {"id": "right", "kind": "subflow", "flow": "fan",
                     "in": {"base": 20}, "out": {"pair": {"$from": "/reply"}}}
                ],
                "edges": []
            }
        }]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);
    let view = h.drive(&mut log, &doc, &plan, Some(&catalog));

    assert_eq!(view.status, RunStatus::Succeeded, "{:?}", view.error);
    assert_eq!(
        view.output,
        Some(json!({
            "left": {"pair": {"x": {"v": 10}, "y": {"v": 11}}},
            "right": {"pair": {"x": {"v": 20}, "y": {"v": 21}}}
        }))
    );
    for node in ["p", "left", "right"] {
        assert_eq!(view.nodes[node].attempts, 1, "{node}");
    }
    let left = replay(&fixture.store, "r-1.left.1.fan");
    let right = replay(&fixture.store, "r-1.right.1.fan");
    assert_eq!(left.output, Some(json!({"x": {"v": 10}, "y": {"v": 11}})));
    assert_eq!(right.output, Some(json!({"x": {"v": 20}, "y": {"v": 21}})));
    assert_started_once(&fixture.store, "r-1.left.1.fan", &["q", "x", "y"]);
    assert_started_once(&fixture.store, "r-1.right.1.fan", &["q", "x", "y"]);
}

/// signal 在嵌套子 run 里投递：父暂停视图带 child 引用，signal 逐层路由。
#[test]
fn n10_a_signal_wait_inside_a_subflow_region_keeps_its_frame_id() {
    let end = child(
        "end",
        json!([{
            "id": "box",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [
                    {"id": "w", "kind": "wait", "for": {"signal": "go"}},
                    {"id": "done", "kind": "value",
                     "out": {"payload": {"$from": "/nodes/w/out"}, "box": true}}
                ],
                "edges": [{"from": "w", "to": "done"}]
            },
            "out": {"$from": "/nodes/done/out"}
        }]),
        json!([]),
    );
    let catalog = Catalog::with(vec![("end", end)]);
    let (doc, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "end",
                "out": {"r": {"$from": "/reply"}}}]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);

    let paused = h.drive(&mut log, &doc, &plan, Some(&catalog));
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::Wait));
    assert_eq!(paused.signal.as_deref(), Some("go"));
    assert_eq!(paused.pause_node.as_deref(), Some("s"));
    assert_eq!(paused.child_run.as_deref(), Some("r-1.s.1.end"));
    assert_eq!(paused.child_wait_id.as_deref(), Some("w#1"));
    let wait_id = paused.wait_id.clone().expect("wait_id");

    drop(log);
    let mut log = fixture.reopen();
    let again = h.drive(&mut log, &doc, &plan, Some(&catalog));
    assert_eq!(again.wait_id.as_deref(), Some(wait_id.as_str()));

    let done = h.signal(
        &mut log,
        &doc,
        &plan,
        Some(&catalog),
        &wait_id,
        Some(json!({"amount": 7})),
    );
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(
        done.output,
        Some(json!({"r": {"payload": {"amount": 7}, "box": true}}))
    );
    let child_view = replay(&fixture.store, "r-1.s.1.end");
    assert_eq!(child_view.status, RunStatus::Succeeded);
    assert_started_once(&fixture.store, "r-1.s.1.end", &["w", "done"]);
    // region 包装节点在暂停前尚未结算，恢复后会重新进入（不是已完成节点）；
    // 内层两个已完成节点各只派发一次。
    assert_eq!(child_view.nodes["box"].attempts, 2);
}

#[path = "frozen_doc_tests.rs"]
mod frozen_doc_tests;

#[path = "reattach_tests.rs"]
mod reattach_tests;
