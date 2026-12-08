#![cfg(test)]
//! #731：帧坐标（map / loop / recursion body）与 subflow 子 run 的暂停传播。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{json, Value};

use crate::flow::binding::ResolvedBinding;
use crate::flow::compile::{self, Plan};
use crate::flow::doc::{Effect, FlowDoc};
use crate::flow::engine::{
    approve, cancel, drive, recover, submit, Drive, EngineError, FlowCatalog,
};
use crate::flow::event::{
    EventKind, NodeStarted, NodeSucceeded, RecoveryAction, RunBound, RunQueued,
};
use crate::flow::journal::{FsyncMode, JournalConfig, JournalLimit, JournalStore, OnExceed};
use crate::flow::policy::{CallCache, Clock};
use crate::flow::provider::stub::{decl, ScriptedProvider};
use crate::flow::provider::{ProviderDecl, ProviderSet};
use crate::flow::run::{NodeState, PauseReason, RunStatus, RunView};
use crate::flow::runlog::RunLog;
use crate::flow::validate;
use crate::platform::test_support::TempDir;

use super::pause_tests::{bound_and_in_flight, wait_doc};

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

    fn handle(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.now)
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
    }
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

fn bindings(entries: &[(&str, &str)]) -> Value {
    let mut map = serde_json::Map::new();
    for (uses, provider) in entries {
        map.insert(uses.to_string(), json!({"provider": provider}));
    }
    Value::Object(map)
}

fn run_log(store: &JournalStore, bindings: Option<Value>) -> RunLog {
    RunLog::create(
        store,
        "r-1",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: None,
            trigger: None,
            bindings,
        },
        AT,
    )
    .expect("run log")
}

fn open(store: &JournalStore) -> RunLog {
    RunLog::open(store, "r-1").expect("open")
}

fn echo() -> ProviderDecl {
    decl("test:echo", "echo@1", Effect::Read, true, false)
}

fn send() -> ProviderDecl {
    decl("test:send", "echo@1", Effect::Write, false, false)
}

fn human(out: Option<Value>, timeout_secs: Option<u64>, on_timeout: &str) -> Value {
    let mut node = json!({
        "id": "ask",
        "kind": "human",
        "form": {"schema": {
            "type": "object",
            "required": ["ok"],
            "additionalProperties": false,
            "properties": {"ok": {"type": "boolean"}, "name": {"type": "string"}}
        }}
    });
    if let Some(out) = out {
        node["out"] = out;
    }
    if let Some(secs) = timeout_secs {
        node["timeout_secs"] = json!(secs);
        node["on_timeout"] = json!(on_timeout);
    }
    node
}

#[test]
fn a_human_in_a_loop_body_resumes_from_the_same_round() {
    let (doc, plan) = doc(
        json!([{
            "id": "loop",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 2]},
            "max": 5,
            "body": {
                "nodes": [
                    {"id": "inc", "kind": "value",
                     "out": {"n": {"$add": [{"$from": "/state/n"}, 1]}}},
                    human(None, None, "fail")
                ],
                "edges": [{"from": "inc", "to": "ask",
                           "when": {"$eq": [{"$from": "/state/n"}, 1]}}]
            },
            "next": {"n": {"$from": "/nodes/inc/out/n"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.pause_node.as_deref(), Some("loop#2/ask"));
    assert_eq!(view.wait_id.as_deref(), Some("loop#2/ask#1"));
    let wait_id = view.wait_id.clone().expect("wait");
    // 模拟 kill -9：丢掉 writer，重新打开 journal 后仍在同一轮暂停。
    drop(env);
    drop(log);
    let mut log = open(&store);
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("still paused");
    assert_eq!(view.wait_id.as_deref(), Some(wait_id.as_str()));
    assert_eq!(view.nodes["loop#1/inc"].attempts, 1);

    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        &wait_id,
        json!({"ok": true}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"n": 2})));
    // 第 1 轮已经结算的 inc 不重跑；第 2 轮的 ask 已在暂停帧里结算。
    assert_eq!(view.nodes["loop#1/inc"].attempts, 1);
    assert_eq!(view.nodes["loop#2/ask"].state, NodeState::Succeeded);
}

#[test]
fn a_human_in_a_map_body_resumes_and_reads_outer_scope() {
    let (doc, plan) = doc(
        json!([
            {"id": "seed", "kind": "value", "out": {"v": 7}},
            {
                "id": "m",
                "kind": "region",
                "mode": "map",
                "over": {"$from": "/input/items"},
                "body": {
                    "nodes": [
                        {"id": "pass", "kind": "value", "out": {}},
                        human(Some(json!({"seed": {"$from": "/nodes/seed/out"}})), None, "fail")
                    ],
                    "edges": [{"from": "pass", "to": "ask",
                               "when": {"$eq": [{"$from": "/item"}, 2]}}]
                }
            }
        ]),
        json!([{"from": "seed", "to": "m"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = RunLog::create(
        &store,
        "r-2",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: Some(json!({"items": [1, 2, 3]})),
            trigger: None,
            bindings: None,
        },
        AT,
    )
    .expect("run log");
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.pause_node.as_deref(), Some("m#2/ask"));
    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "m#2/ask#1",
        json!({"ok": true}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(
        view.nodes["m#2/ask"].output,
        Some(json!({"seed": {"v": 7}}))
    );
    assert_eq!(view.nodes["m#1/pass"].attempts, 1);
    assert_eq!(view.nodes["m#3/pass"].attempts, 1);
}

#[test]
fn an_iterate_body_resumes_from_the_paused_round() {
    let (doc, plan) = doc(
        json!([{
            "id": "poll",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"n": 0},
            "until": {"$ge": [{"$from": "/nodes/inc/out/n"}, 2]},
            "next": {"n": {"$from": "/nodes/inc/out/n"}},
            "max": 4,
            "body": {
                "nodes": [
                    {"id": "inc", "kind": "value",
                     "out": {"n": {"$add": [{"$from": "/frame/input/n"}, 1]}}},
                    human(None, None, "fail")
                ],
                "edges": [{"from": "inc", "to": "ask",
                           "when": {"$eq": [{"$from": "/frame/input/n"}, 1]}}]
            }
        }]),
        json!([{"from": "poll", "to": "poll"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.pause_node.as_deref(), Some("poll#2/ask"));
    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "poll#2/ask#1",
        json!({"ok": true}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["poll#1/inc"].attempts, 1);
    assert_eq!(view.nodes["poll#2/inc"].attempts, 1);
}

#[test]
fn a_recurse_body_resumes_from_the_paused_frame() {
    let (doc, plan) = doc(
        json!([{
            "id": "sum",
            "kind": "recursion",
            "mode": "recurse",
            "in": {"n": {"$from": "/input/n"}},
            "base": {"$le": [{"$from": "/frame/input/n"}, 0]},
            "base_out": {"$from": "/frame/input/n"},
            "next": {"n": {"$sub": [{"$from": "/frame/input/n"}, 1]}},
            "combine": {"$add": [{"$from": "/frame/input/n"}, {"$from": "/child/out"}]},
            "measure": {"$from": "/frame/input/n"},
            "max_depth": 4,
            "max_calls": 10,
            "body": {
                "nodes": [
                    {"id": "hold", "kind": "value",
                     "out": {"n": {"$from": "/frame/input/n"}}},
                    human(None, None, "fail")
                ],
                "edges": [{"from": "hold", "to": "ask",
                           "when": {"$eq": [{"$from": "/frame/input/n"}, 1]}}]
            }
        }]),
        json!([{"from": "sum", "to": "sum"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = RunLog::create(
        &store,
        "r-3",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: Some(json!({"n": 2})),
            trigger: None,
            bindings: None,
        },
        AT,
    )
    .expect("run log");
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.pause_node.as_deref(), Some("sum#1/ask"));
    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "sum#1/ask#1",
        json!({"ok": true}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!(3)));
    assert_eq!(view.nodes["sum#0/hold"].attempts, 1);
}

#[test]
fn an_unsupported_form_schema_is_rejected_at_the_start() {
    let (doc, plan) = doc(
        json!([{
            "id": "ask",
            "kind": "human",
            "form": {"schema": {"type": "object", "oneOf": [{"type": "string"}]}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let error = drive(&mut log, &doc, &plan, &mut set, &mut env).expect_err("rejected");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, "invalid_schema"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn a_human_paused_run_survives_a_reopen() {
    let (doc, plan) = doc(json!([human(None, None, "fail")]), json!([]));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = run_log(&store, None);
        let mut set = ProviderSet::new();
        let mut clock = FakeClock::new(AT);
        let mut cache = CallCache::new();
        let mut env = Drive::new(&mut clock, &mut cache, AT);
        let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
        assert_eq!(view.status, RunStatus::Paused);
    }
    let mut log = open(&store);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("still paused");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.wait_id.as_deref(), Some("ask#1"));
    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "ask#1",
        json!({"ok": true}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
}

#[test]
fn a_crash_before_the_pause_event_repauses_the_human_node() {
    let (doc, plan) = doc(json!([human(None, None, "fail")]), json!([]));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = run_log(&store, None);
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "ask".into(),
                attempt: 1,
                admission: None,
            }),
            AT,
        )
        .expect("in flight");
        log.commit().expect("commit");
    }
    let mut log = open(&store);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("triage");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(view.wait_id.as_deref(), Some("ask#2"));
}

#[test]
fn a_malformed_binding_view_cannot_resume_a_paused_run() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = run_log(&store, None);
        log.append(EventKind::RunStarted, AT).expect("started");
    }
    let mut log = open(&store);
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let error = drive(&mut log, &doc, &plan, &mut set, &mut env).expect_err("no bindings");
    match error {
        EngineError::Rejected(error) => {
            assert_eq!(error.class, crate::flow::binding::CLASS_MISSING)
        }
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn a_view_projection_keeps_the_pause_ledger() {
    let (doc, plan) = doc(json!([human(None, None, "fail")]), json!([]));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "ask#1",
        json!({"ok": true}),
    )
    .expect("submit");

    let view: RunView = crate::flow::runlog::replay(&store, "r-1").expect("replay");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.closed_waits.contains("ask#1"));
    assert!(view.approved.is_empty());
}

#[test]
fn wait_and_gate_in_a_loop_body_use_frame_qualified_ids() {
    // wait：loop 第 1 轮按帧 id 暂停，到点由 drive 续上。
    let (wait_doc, wait_plan) = doc(
        json!([{
            "id": "loop",
            "kind": "region",
            "mode": "loop",
            "state": {"done": false},
            "until": {"$eq": [{"$from": "/state/done"}, false]},
            "max": 2,
            "body": {
                "nodes": [{"id": "w", "kind": "wait", "for": {"duration_ms": 1_000}}],
                "edges": []
            },
            "next": {"done": true}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let now = clock.handle();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let view = drive(&mut log, &wait_doc, &wait_plan, &mut set, &mut env).expect("wait pause");
    assert_eq!(view.pause_node.as_deref(), Some("loop#1/w"));
    now.set(AT + 1_000);
    let view = drive(&mut log, &wait_doc, &wait_plan, &mut set, &mut env).expect("wake");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["loop#1/w"].state, NodeState::Succeeded);

    // gate：loop 第 1 轮在派发前暂停，批准后按帧 id 派发。
    let (gate_doc, gate_plan) = doc(
        json!([{
            "id": "loop",
            "kind": "region",
            "mode": "loop",
            "state": {"done": false},
            "until": {"$eq": [{"$from": "/state/done"}, true]},
            "max": 2,
            "body": {
                "nodes": [{"id": "g", "kind": "task", "uses": "echo@1",
                           "policy": {"gate": true}}],
                "edges": []
            },
            "next": {"done": true}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, Some(bindings(&[("echo@1", "test:echo")])));
    let provider = ScriptedProvider::new(
        echo(),
        vec![Ok(json!({"ok": true})), Ok(json!({"ok": true}))],
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let view = drive(&mut log, &gate_doc, &gate_plan, &mut set, &mut env).expect("gate pause");
    assert_eq!(view.pause_node.as_deref(), Some("g"));
    assert_eq!(view.wait_id.as_deref(), Some("g#gate"));
    assert!(calls.borrow().is_empty());
    let view = approve(
        &mut log, &gate_doc, &gate_plan, &mut set, &mut env, "g#gate",
    )
    .expect("approve");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["loop#1/g"].attempts, 1);
    // 批准一次覆盖后续轮次：第 2 轮不再暂停，直接派发。
    assert_eq!(view.nodes["loop#2/g"].attempts, 1);
    assert_eq!(calls.borrow().len(), 2);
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

fn catalog_with(name: &str, doc: FlowDoc) -> Catalog {
    let mut catalog = Catalog::default();
    catalog.flows.insert(name.into(), doc);
    catalog
}

#[test]
fn a_subflow_pause_propagates_to_the_parent() {
    let (child, _) = doc(json!([human(None, None, "fail")]), json!([]));
    let catalog = catalog_with("child", child);
    let (parent, plan) = doc(
        json!([{
            "id": "s",
            "kind": "subflow",
            "flow": "child",
            "out": {"r": {"$from": "/reply/ok"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    env.catalog = Some(&catalog);

    let view = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(view.pause_node.as_deref(), Some("s"));
    assert_eq!(view.child_run.as_deref(), Some("r-1.s.1.demo"));
    assert_eq!(view.child_wait_id.as_deref(), Some("ask#1"));
    let wait_id = view.wait_id.clone().expect("parent wait id");

    let view = submit(
        &mut log,
        &parent,
        &plan,
        &mut set,
        &mut env,
        &wait_id,
        json!({"ok": true}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"r": true})));
    let child_view = crate::flow::runlog::replay(&store, "r-1.s.1.demo").expect("child");
    assert_eq!(child_view.status, RunStatus::Succeeded);
}

#[test]
fn a_subflow_pause_survives_a_parent_reopen() {
    let (child, _) = doc(json!([human(None, None, "fail")]), json!([]));
    let catalog = catalog_with("child", child);
    let (parent, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "child"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let wait_id;
    {
        let mut log = run_log(&store, None);
        let mut set = ProviderSet::new();
        let mut clock = FakeClock::new(AT);
        let mut cache = CallCache::new();
        let mut env = Drive::new(&mut clock, &mut cache, AT);
        env.catalog = Some(&catalog);
        let view = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("pause");
        wait_id = view.wait_id.clone().expect("wait");
    }
    let mut log = open(&store);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    env.catalog = Some(&catalog);
    let view = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("still paused");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.child_run.as_deref(), Some("r-1.s.1.demo"));
    let view = submit(
        &mut log,
        &parent,
        &plan,
        &mut set,
        &mut env,
        &wait_id,
        json!({"ok": true}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
}

#[test]
fn a_nested_subflow_pause_routes_through_each_run() {
    let (grand, _) = doc(json!([human(None, None, "fail")]), json!([]));
    let (child, _) = doc(
        json!([{
            "id": "g",
            "kind": "subflow",
            "flow": "grand",
            "out": {"r": {"$from": "/reply/ok"}}
        }]),
        json!([]),
    );
    let mut catalog = Catalog::default();
    catalog.flows.insert("grand".into(), grand);
    catalog.flows.insert("child".into(), child);
    let (parent, plan) = doc(
        json!([{
            "id": "s",
            "kind": "subflow",
            "flow": "child",
            "out": {"r": {"$from": "/reply/r"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    env.catalog = Some(&catalog);

    let view = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.child_run.as_deref(), Some("r-1.s.1.demo"));
    let wait_id = view.wait_id.clone().expect("wait");
    let view = submit(
        &mut log,
        &parent,
        &plan,
        &mut set,
        &mut env,
        &wait_id,
        json!({"ok": true}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"r": true})));
    let child = crate::flow::runlog::replay(&store, "r-1.s.1.demo").expect("child");
    assert_eq!(child.status, RunStatus::Succeeded);
    let grand = crate::flow::runlog::replay(&store, "r-1.s.1.demo.g.1.demo").expect("grand");
    assert_eq!(grand.status, RunStatus::Succeeded);
}

#[test]
fn a_child_timeout_fails_the_parent_subflow_node() {
    let (child, _) = doc(json!([human(None, Some(5), "fail")]), json!([]));
    let catalog = catalog_with("child", child);
    let (parent, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "child"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let now = clock.handle();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    env.catalog = Some(&catalog);
    let view = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.deadline_ms, Some(AT + 5_000));
    now.set(AT + 5_000);
    let view = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("timeout");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.nodes["s"].state, NodeState::Failed);
    let child_view = crate::flow::runlog::replay(&store, "r-1.s.1.demo").expect("child");
    assert_eq!(child_view.status, RunStatus::Failed);
}

#[test]
fn a_cancelled_parent_cancels_the_paused_child() {
    let (child, _) = doc(json!([human(None, None, "fail")]), json!([]));
    let catalog = catalog_with("child", child);
    let (parent, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "child"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    env.catalog = Some(&catalog);
    drive(&mut log, &parent, &plan, &mut set, &mut env).expect("pause");
    let view = cancel(&mut log, Some("user".into()), AT).expect("cancel");
    assert_eq!(view.status, RunStatus::Cancelled);
    let child_view = crate::flow::runlog::replay(&store, "r-1.s.1.demo").expect("child");
    assert_eq!(child_view.status, RunStatus::Cancelled);
}

#[test]
fn a_child_interrupted_crash_is_decided_through_the_parent() {
    let (child, _) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let catalog = catalog_with("child", child);
    let (parent, plan) = doc(
        json!([
            {"id": "s", "kind": "subflow", "flow": "child",
             "out": {"r": {"$from": "/reply/ok"}}},
            {"id": "after", "kind": "task", "uses": "echo@1"}
        ]),
        json!([{"from": "s", "to": "after"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let running = ResolvedBinding {
        provider: "test:send".into(),
        version: "1.0.0".into(),
        effect: Effect::Write,
        idempotent: false,
        stream: false,
    };
    {
        let mut child_log = RunLog::create(
            &store,
            "r-1.s.1.demo",
            RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input: Some(Value::Null),
                trigger: None,
                bindings: None,
            },
            AT,
        )
        .expect("child log");
        let mut bound = BTreeMap::new();
        bound.insert("echo@1".to_string(), running);
        child_log
            .append(EventKind::RunBound(RunBound { bindings: bound }), AT)
            .expect("bound");
        child_log
            .append(EventKind::RunStarted, AT)
            .expect("started");
        child_log
            .append(
                EventKind::NodeStarted(NodeStarted {
                    node: "t".into(),
                    attempt: 1,
                    admission: None,
                }),
                AT,
            )
            .expect("in flight");
        child_log.commit().expect("commit");
    }
    let mut log = run_log(&store, Some(bindings(&[("echo@1", "test:send")])));
    let provider = ScriptedProvider::new(
        send(),
        vec![Ok(json!({"ok": true})), Ok(json!({"after": true}))],
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    env.catalog = Some(&catalog);

    let view = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Interrupted));
    assert_eq!(view.child_run.as_deref(), Some("r-1.s.1.demo"));

    let view = recover(
        &mut log,
        &parent,
        &plan,
        &mut set,
        &mut env,
        "s",
        RecoveryAction::Retry,
        None,
        None,
    )
    .expect("recover");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(calls.borrow().len(), 2);
    let child_view = crate::flow::runlog::replay(&store, "r-1.s.1.demo").expect("child");
    assert_eq!(child_view.nodes["t"].attempts, 2);
    assert_eq!(child_view.status, RunStatus::Succeeded);
}

#[test]
fn a_crashed_subflow_is_unsafe_and_waits_for_a_decision() {
    let (child, _) = doc(json!([{"id": "c", "kind": "value", "out": {}}]), json!([]));
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child);
    let (doc, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "child"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = run_log(&store, None);
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "s".into(),
                attempt: 1,
                admission: None,
            }),
            AT,
        )
        .expect("in flight");
        log.commit().expect("commit");
    }
    let mut log = open(&store);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    env.catalog = Some(&catalog);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("triage");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Interrupted));
    assert_eq!(view.pause_node.as_deref(), Some("s"));

    let view = recover(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "s",
        RecoveryAction::Fail,
        None,
        None,
    )
    .expect("fail");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.nodes["s"].state, NodeState::Failed);
}

#[test]
fn a_paused_wait_survives_a_reopen() {
    let (doc, plan) = wait_doc(json!({"duration_ms": 5_000}));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = run_log(&store, None);
        let mut set = ProviderSet::new();
        let mut clock = FakeClock::new(AT);
        let mut cache = CallCache::new();
        let mut env = Drive::new(&mut clock, &mut cache, AT);
        drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    }
    let mut log = open(&store);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let now = clock.handle();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("still paused");
    assert_eq!(view.status, RunStatus::Paused);
    now.set(AT + 5_000);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("wake");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["w"].output, Some(json!({"waited_ms": 5_000})));
}

#[test]
fn a_submission_that_crashed_before_resume_is_idempotent() {
    let (doc, plan) = doc(json!([human(None, None, "fail")]), json!([]));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = run_log(&store, None);
        let mut set = ProviderSet::new();
        let mut clock = FakeClock::new(AT);
        let mut cache = CallCache::new();
        let mut env = Drive::new(&mut clock, &mut cache, AT);
        drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
        // 模拟进程死在 node.succeeded 与 run.resumed 之间。
        log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "ask".into(),
                attempt: 1,
                output: Some(json!({"ok": true})),
                cached: false,
            }),
            AT,
        )
        .expect("submitted");
        log.commit().expect("commit");
    }
    let mut log = open(&store);
    assert_eq!(log.view().status, RunStatus::Paused);
    assert!(log.view().closed_waits.is_empty());
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "ask#1",
        json!({"ok": false}),
    )
    .expect("duplicate after crash");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["ask"].output, Some(json!({"ok": true})));
    let submissions = log
        .view()
        .nodes
        .values()
        .filter(|node| node.state == NodeState::Succeeded)
        .count();
    assert_eq!(submissions, 1);
}

#[test]
fn recover_success_accepts_an_explicit_null_output() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:send", Effect::Write, false, &["t"]);
    let mut log = open(&store);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    drive(&mut log, &doc, &plan, &mut set, &mut env).expect("triage");
    let view = recover(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "t",
        RecoveryAction::Success,
        Some(Value::Null),
        None,
    )
    .expect("success");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["t"].output, Some(Value::Null));
}

#[test]
fn a_sequence_region_crashed_mid_body_is_redispatched() {
    let (doc, plan) = doc(
        json!([{
            "id": "reg",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [{"id": "t", "kind": "task", "uses": "echo@1"}],
                "edges": []
            }
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:echo", Effect::Read, true, &["reg", "t"]);
    let mut log = open(&store);
    let provider = ScriptedProvider::replying(echo(), json!({"ok": true}));
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("resume");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(view.nodes["t"].attempts, 2);
}
