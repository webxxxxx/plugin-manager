#![cfg(test)]
//! #819：参数/边/限制维度的表驱动补测。
//!
//! 已有单点测试按 `docs/testing/flow-nesting-matrix.md` 的矩阵引用；这里只放
//! 「成组取值」和「执行期拒绝」还缺的格子：`on=skipped/settled`、`join=best_effort`、
//! `port`、`contract.limits`、执行期不支持的 region 参数、subflow 版本/目标缺失。
//! 每个用例都断言精确结果、状态或拒绝类别，不做“能跑就算过”的检查。

use std::collections::BTreeMap;

use serde_json::{json, Value};

use crate::flow::compile::{self, Plan};
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{drive, Drive, EngineError, FlowCatalog};
use crate::flow::event::RunQueued;
use crate::flow::journal::{JournalConfig, JournalStore};
use crate::flow::policy::{CallCache, Clock};
use crate::flow::provider::ProviderSet;
use crate::flow::run::{NodeState, RunStatus, RunView};
use crate::flow::runlog::RunLog;
use crate::flow::validate;
use crate::platform::test_support::TempDir;

const AT: u64 = 1_700_000_000_000;

struct FixedClock;

impl Clock for FixedClock {
    fn now_ms(&self) -> u64 {
        AT
    }

    fn sleep(&self, _ms: u64) {}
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

fn flow(value: Value) -> FlowDoc {
    validate::parse(value).expect("flow doc")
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

fn store() -> (TempDir, JournalStore) {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, JournalConfig::default());
    (dir, store)
}

fn start(store: &JournalStore) -> RunLog {
    RunLog::create(
        store,
        "r-1",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: None,
            params: None,
            trigger: None,
            bindings: None,
            parent: None,
        },
        AT,
    )
    .expect("run log")
}

fn run_doc(store: &JournalStore, doc: &FlowDoc, plan: &Plan) -> RunView {
    let mut log = start(store);
    let mut set = ProviderSet::new();
    let mut clock = FixedClock;
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    drive(&mut log, doc, plan, &mut set, &mut env).expect("drive")
}

fn try_run(
    doc: &FlowDoc,
    plan: &Plan,
    catalog: Option<&dyn FlowCatalog>,
) -> Result<RunView, EngineError> {
    let (_dir, store) = store();
    let mut log = start(&store);
    let mut set = ProviderSet::new();
    let mut clock = FixedClock;
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = catalog;
    drive(&mut log, doc, plan, &mut set, &mut env)
}

/// 边参数：`on` 的 skipped/settled、`port`、`join` 的 best_effort — 每组给
/// 精确的目标节点状态与 run 状态。
#[test]
fn edge_on_when_port_and_join_matrix_has_exact_results() {
    struct Case {
        name: &'static str,
        nodes: Value,
        edges: Value,
        target: &'static str,
        partial: bool,
    }
    let cases = vec![
        Case {
            name: "on=skipped 的边在源节点被跳过时准入",
            nodes: json!([
                {"id": "a", "kind": "value", "out": {"ok": true}},
                {"id": "b", "kind": "value", "out": {"x": 1}},
                {"id": "c", "kind": "value", "join": {"mode": "no_failure"},
                 "out": {"done": true}}
            ]),
            edges: json!([
                {"from": "a", "to": "b", "when": false},
                {"from": "a", "to": "c"},
                {"from": "b", "to": "c", "on": "skipped"}
            ]),
            target: "c",
            partial: false,
        },
        Case {
            name: "on=settled 的边在失败源（on_error=continue）上准入",
            nodes: json!([
                {"id": "a", "kind": "value", "on_error": "continue",
                 "out": {"$add": ["不是数字", 1]}},
                {"id": "c", "kind": "value", "join": {"mode": "any"},
                 "out": {"done": true}}
            ]),
            edges: json!([{"from": "a", "to": "c", "on": "settled"}]),
            target: "c",
            partial: true,
        },
        Case {
            name: "port 标签不改变准入，join=quorum(1) 在两条边里放行",
            nodes: json!([
                {"id": "a", "kind": "value", "out": {"x": 1}},
                {"id": "b", "kind": "value", "out": {"y": 2}},
                {"id": "c", "kind": "value", "join": {"mode": "quorum", "n": 1},
                 "out": {"done": true}}
            ]),
            edges: json!([
                {"from": "a", "to": "c", "port": "left"},
                {"from": "b", "to": "c", "port": "right"}
            ]),
            target: "c",
            partial: false,
        },
        Case {
            name: "join=best_effort 在失败源（on_error=continue）上仍然准入",
            nodes: json!([
                {"id": "a", "kind": "value", "on_error": "continue",
                 "out": {"$add": ["不是数字", 1]}},
                {"id": "c", "kind": "value", "join": {"mode": "best_effort"},
                 "out": {"done": true}}
            ]),
            edges: json!([{"from": "a", "to": "c"}]),
            target: "c",
            partial: true,
        },
        Case {
            name: "port + quorum(2) + when：只数 armed 边",
            nodes: json!([
                {"id": "a", "kind": "value", "out": {"v": 1}},
                {"id": "b", "kind": "value", "out": {"v": 2}},
                {"id": "x", "kind": "value", "out": {"v": 3}},
                {"id": "c", "kind": "value", "join": {"mode": "quorum", "n": 2},
                 "out": {"ok": true}}
            ]),
            edges: json!([
                {"from": "a", "to": "c", "port": "left"},
                {"from": "b", "to": "c", "port": "right"},
                {"from": "x", "to": "c", "when": false}
            ]),
            target: "c",
            partial: false,
        },
    ];
    for case in cases {
        let (doc, plan) = doc(case.nodes, case.edges);
        let (_dir, store) = store();
        let view = run_doc(&store, &doc, &plan);
        assert_eq!(
            view.status,
            RunStatus::Succeeded,
            "{}: {:?}",
            case.name,
            view.error
        );
        assert_eq!(view.partial, case.partial, "{}", case.name);
        assert_eq!(
            view.nodes[case.target].state,
            NodeState::Succeeded,
            "{}",
            case.name
        );
        assert_eq!(view.nodes[case.target].attempts, 1, "{}", case.name);
    }
}

/// 执行期不支持的 region 参数：加载能过，dispatch 前明确拒绝，不写 node.started。
#[test]
fn unsupported_region_parameters_are_rejected_before_dispatch() {
    let cases = vec![
        (
            "region.parallel 归 ENG-9，引擎拒绝执行",
            json!([{
                "id": "m", "kind": "region", "mode": "map",
                "over": [1], "parallel": 2,
                "body": {"nodes": [{"id": "v", "kind": "value", "out": {}}], "edges": []}
            }]),
            "ENG-9",
        ),
        (
            "region.interval_ms 归 ENG-9，引擎拒绝执行",
            json!([{
                "id": "l", "kind": "region", "mode": "loop",
                "state": {"n": 0},
                "until": {"$ge": [{"$from": "/state/n"}, 1]},
                "interval_ms": 1000,
                "body": {"nodes": [{"id": "v", "kind": "value", "out": {}}], "edges": []}
            }]),
            "ENG-9",
        ),
    ];
    for (name, nodes, needle) in cases {
        let (doc, plan) = doc(nodes, json!([]));
        let error = try_run(&doc, &plan, None).expect_err(name);
        match error {
            EngineError::Unsupported(detail) => {
                assert!(detail.contains(needle), "{name}: {detail}");
            }
            other => panic!("{name}: unexpected {other:?}"),
        }
    }
}

/// `contract.limits` 在加载期按展开后的图计：max_nodes 与 max_depth 都拒绝。
#[test]
fn contract_limits_count_expanded_nodes_and_depth() {
    fn parse_with(limits: Value, graph: Value) -> Vec<String> {
        let mut value = json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {"limits": limits},
            "interface": {},
            "graph": graph
        });
        if value["graph"].is_null() {
            value["graph"] = json!({"nodes": [], "edges": []});
        }
        match validate::parse(value) {
            Ok(_) => Vec::new(),
            Err(issues) => issues.into_iter().map(|issue| issue.code).collect(),
        }
    }
    let flat = json!({
        "nodes": [
            {"id": "a", "kind": "value", "out": {}},
            {"id": "b", "kind": "value", "out": {}}
        ],
        "edges": [{"from": "a", "to": "b"}]
    });
    assert!(parse_with(json!({"max_nodes": 1}), flat).contains(&"flow.limit.nodes".to_string()));

    let nested = json!({
        "nodes": [{
            "id": "outer", "kind": "region", "mode": "sequence",
            "body": {"nodes": [{
                "id": "inner", "kind": "region", "mode": "sequence",
                "body": {"nodes": [{"id": "v", "kind": "value", "out": {}}], "edges": []}
            }], "edges": []}
        }],
        "edges": []
    });
    let codes = parse_with(json!({"max_depth": 1}), nested);
    assert!(codes.contains(&"flow.limit.depth".to_string()), "{codes:?}");
}

/// subflow 的 `version` pin 与目标缺失都是节点失败（class=subflow_not_found），
/// 不是基础设施错误；run 落 failed 并保留 node.failed。
#[test]
fn subflow_version_pin_and_missing_target_fail_the_node() {
    struct VersionedCatalog {
        docs: BTreeMap<(String, String), FlowDoc>,
    }
    impl FlowCatalog for VersionedCatalog {
        fn resolve(&self, flow: &str, version: Option<&str>) -> Option<FlowDoc> {
            version.and_then(|version| {
                self.docs
                    .get(&(flow.to_string(), version.to_string()))
                    .cloned()
            })
        }
    }
    let child = flow(json!({
        "ir": "flow/2.0",
        "id": "child",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": [{"id": "v", "kind": "value", "out": {}}], "edges": []}
    }));
    let mut docs = BTreeMap::new();
    docs.insert(("child".to_string(), "1.0.0".to_string()), child);
    let catalog = VersionedCatalog { docs };

    let cases = vec![
        (
            "版本 pin 找不到",
            json!([{"id": "s", "kind": "subflow", "flow": "child", "version": "2.0.0"}]),
            "subflow_not_found",
        ),
        (
            "目标 flow 不存在",
            json!([{"id": "s", "kind": "subflow", "flow": "ghost"}]),
            "subflow_not_found",
        ),
    ];
    for (name, nodes, class) in cases {
        let (doc, plan) = doc(nodes, json!([]));
        let view = try_run(&doc, &plan, Some(&catalog)).expect("run");
        assert_eq!(view.status, RunStatus::Failed, "{name}");
        assert_eq!(view.error.as_ref().expect("error").class, class, "{name}");
        assert_eq!(view.nodes["s"].state, NodeState::Failed, "{name}");
        assert_eq!(view.nodes["s"].attempts, 1, "{name}");
    }
}

#[test]
fn a_pause_inside_a_cross_flow_recursion_group_is_rejected_at_admission() {
    let paused_pong = flow(json!({
        "ir": "flow/2.0",
        "id": "pong",
        "version": "1.0.0",
        "contract": {"recursion": {
            "group": "pingpong",
            "measure": {"$from": "/input/n"},
            "max_depth": 2,
            "max_calls": 10
        }},
        "interface": {},
        "graph": {"nodes": [
            {"id": "ask", "kind": "human",
             "form": {"schema": {"type": "object", "properties": {}}}}
        ], "edges": []}
    }));
    let mut catalog = Catalog::default();
    catalog.flows.insert("pong".into(), paused_pong);
    let (doc, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "pong"}]),
        json!([]),
    );
    let (_dir, store) = store();
    let mut log = start(&store);
    let mut clock = FixedClock;
    let mut cache = CallCache::new();
    let mut set = ProviderSet::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&catalog);

    let error = drive(&mut log, &doc, &plan, &mut set, &mut env).expect_err("group pause");
    match error {
        EngineError::Unsupported(detail) => {
            assert!(detail.contains("暂停"), "{detail}");
        }
        other => panic!("unexpected: {other:?}"),
    }
    // 拒绝发生在写 run.started 之前，journal 里只有 run.queued。
    assert_eq!(log.view().status, RunStatus::Queued);
    let read = store.read("r-1").expect("journal");
    assert!(
        read.events
            .iter()
            .all(|event| !matches!(event.kind, crate::flow::event::EventKind::NodeStarted(_))),
        "{:?}",
        read.events
    );
}

/// `region.max` 是执行期护栏：over 的项数超限时 region 失败（class=implementation_error），
/// 不是静默截断；`max_failures` 的容忍额度由已有 `map_tolerates_up_to_max_failures` 覆盖。
#[test]
fn map_over_max_fails_the_region_instead_of_truncating() {
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": [1, 2, 3],
            "max": 2,
            "body": {"nodes": [{"id": "v", "kind": "value", "out": {"$from": "/item"}}],
                     "edges": []},
            "out": {"$from": "/nodes/v/out"}
        }]),
        json!([]),
    );
    let view = try_run(&doc, &plan, None).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    let error = view.error.expect("error");
    assert_eq!(error.class, "implementation_error");
    assert!(error.detail.contains("超过 max"), "{}", error.detail);
    assert_eq!(view.nodes["m"].state, NodeState::Failed);
}

/// 未定义/越界的参数取值在加载期拒绝，并给出稳定 issue code；这些格子没有
/// 执行语义，所以矩阵里标“不支持”而不是靠运行期失败兜底。
#[test]
fn unknown_or_invalid_parameter_values_are_rejected_at_load() {
    let cases = vec![
        (
            "region.filter 不是 v4 字段",
            json!([{
                "id": "r", "kind": "region", "mode": "sequence",
                "filter": {"$exists": "/input"},
                "body": {"nodes": [{"id": "v", "kind": "value", "out": {}}], "edges": []}
            }]),
            "flow.schema",
        ),
        (
            "human.on_timeout 只定义了 fail/cancel",
            json!([{
                "id": "h", "kind": "human", "on_timeout": "continue",
                "form": {"schema": {"type": "object"}}
            }]),
            "flow.schema",
        ),
        (
            "region.parallel 越界",
            json!([{
                "id": "p", "kind": "region", "mode": "parallel", "parallel": 0,
                "body": {"nodes": [{"id": "v", "kind": "value", "out": {}}], "edges": []}
            }]),
            "flow.region.parallel",
        ),
        (
            "subflow.policy.gate 未实现",
            json!([{"id": "s", "kind": "subflow", "flow": "ghost",
                    "policy": {"gate": true}}]),
            "flow.subflow.policy",
        ),
        (
            "subflow.policy.stream 未实现",
            json!([{"id": "s", "kind": "subflow", "flow": "ghost",
                    "policy": {"stream": {"collect": {}}}}]),
            "flow.subflow.policy",
        ),
        (
            "opaque 缺 origin",
            json!([{"id": "o", "kind": "opaque"}]),
            "flow.schema",
        ),
    ];
    for (name, nodes, code) in cases {
        let value = json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {"nodes": nodes, "edges": []}
        });
        let codes: Vec<String> = match validate::parse(value) {
            Ok(_) => Vec::new(),
            Err(issues) => issues.into_iter().map(|issue| issue.code).collect(),
        };
        assert!(codes.contains(&code.to_string()), "{name}: {codes:?}");
    }
}

/// value 节点读 `/const`：常量来自文档顶层 `const`，与 `/params` 分开。
#[test]
fn value_reads_the_const_scope() {
    let value = json!({
        "ir": "flow/2.0",
        "id": "demo",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "const": {"offset": 40},
        "graph": {
            "nodes": [{"id": "v", "kind": "value",
                       "out": {"answer": {"$add": [{"$from": "/const/offset"}, 2]}}}],
            "edges": []
        }
    });
    let doc = validate::parse(value).expect("doc");
    let plan = compile::compile(&doc).expect("plan");
    let view = try_run(&doc, &plan, None).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"answer": 42})));
    assert_eq!(view.nodes["v"].attempts, 1);
}

/// recursion 的 `out` 只读 `/result`：正向精确值；反向证明 body 节点不在
/// out 作用域里（读 `/nodes/...` 是 eval_failed，不是静默取 Null）。
#[test]
fn recursion_out_reads_result_scope_not_body_nodes() {
    fn recurse_with_out(out: Value) -> (FlowDoc, Plan) {
        doc(
            json!([{
                "id": "sum",
                "kind": "recursion",
                "mode": "recurse",
                "in": {"n": 2},
                "base": {"$le": [{"$from": "/frame/input/n"}, 0]},
                "base_out": {"$from": "/frame/input/n"},
                "next": {"n": {"$sub": [{"$from": "/frame/input/n"}, 1]}},
                "combine": {"$add": [
                    {"$from": "/frame/input/n"},
                    {"$from": "/child/out"}
                ]},
                "measure": {"$from": "/frame/input/n"},
                "max_depth": 4,
                "max_calls": 10,
                "body": {"nodes": [
                    {"id": "hold", "kind": "value",
                     "out": {"n": {"$from": "/frame/input/n"}}}
                ], "edges": []},
                "out": out
            }]),
            json!([{"from": "sum", "to": "sum"}]),
        )
    }
    let (doc, plan) = recurse_with_out(json!({"sum": {"$from": "/result"}}));
    let view = try_run(&doc, &plan, None).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"sum": 3})));

    let (doc, plan) = recurse_with_out(json!({"bad": {"$from": "/nodes/hold/out/n"}}));
    let failed = try_run(&doc, &plan, None).expect("run");
    assert_eq!(failed.status, RunStatus::Failed);
    let error = failed.error.expect("error");
    assert_eq!(error.class, "eval_failed");
    assert!(error.detail.contains("/nodes/hold"), "{}", error.detail);
}
