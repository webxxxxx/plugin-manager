#![cfg(test)]
//! #819：嵌套结构下的 prune / blob 生命周期（N12–N16）。
//!
//! 复用 [`super::super::blob_tests`] 的 retention 配置与 blob 断言工具；这些用例只关心
//! 「嵌套构造 + 保留策略 + 恢复/删除」的组合，不重复单层 map/loop/recursion
//! 的帧前缀用例（在 `nesting_tests.rs` / `iteration_retention_tests.rs`）。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{json, Value};

use crate::flow::compile::{self, Plan};
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{drive, recover, submit, Drive, FlowCatalog};
use crate::flow::event::{EventKind, RunQueued};
use crate::flow::journal::JournalStore;
use crate::flow::policy::{CallCache, Clock};
use crate::flow::provider::ProviderSet;
use crate::flow::run::{PauseReason, RunStatus, RunView};
use crate::flow::runlog::{resolved_node_output, resolved_run_output, RunLog};
use crate::flow::validate;
use crate::platform::settings::{LoopItems, StepOutput};
use crate::platform::test_support::TempDir;

use super::super::blob_tests::{blob_files, retention_config, BIG_CHARS};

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

fn doc(id: &str, nodes: Value, edges: Value) -> (FlowDoc, Plan) {
    let value = json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": nodes, "edges": edges}
    });
    let doc = validate::parse(value).expect("doc");
    let plan = compile::compile(&doc).expect("plan");
    (doc, plan)
}

fn human(id: &str) -> Value {
    json!({
        "id": id,
        "kind": "human",
        "form": {"schema": {"type": "object", "properties": {}}}
    })
}

#[derive(Default)]
struct Catalog {
    flows: BTreeMap<String, FlowDoc>,
}

impl Catalog {
    fn with(name: &str, flow: FlowDoc) -> Catalog {
        let mut catalog = Catalog::default();
        catalog.flows.insert(name.into(), flow);
        catalog
    }
}

impl FlowCatalog for Catalog {
    fn resolve(&self, flow: &str, _version: Option<&str>) -> Option<FlowDoc> {
        self.flows.get(flow).cloned()
    }
}

fn run_log(store: &JournalStore, input: Value) -> RunLog {
    RunLog::create(
        store,
        "r-1",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: if input.is_null() { None } else { Some(input) },
            params: None,
            trigger: None,
            bindings: None,
            parent: None,
        },
        AT,
    )
    .expect("run log")
}

/// 一次引擎入口；provider/clock/cache 现造，等价 `drive`/`submit`/`recover` 的调用方。
fn drive_with(log: &mut RunLog, doc: &FlowDoc, plan: &Plan, catalog: Option<&Catalog>) -> RunView {
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = catalog.map(|catalog| catalog as &dyn FlowCatalog);
    drive(log, doc, plan, &mut set, &mut env).expect("drive")
}

fn submit_with(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    catalog: Option<&Catalog>,
    wait_id: &str,
    values: Value,
) -> RunView {
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = catalog.map(|catalog| catalog as &dyn FlowCatalog);
    submit(log, doc, plan, &mut set, &mut env, wait_id, values).expect("submit")
}

fn recover_with(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    catalog: Option<&Catalog>,
    node: &str,
    action: crate::flow::event::RecoveryAction,
    output: Option<Value>,
) -> RunView {
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = catalog.map(|catalog| catalog as &dyn FlowCatalog);
    recover(
        log, doc, plan, &mut set, &mut env, node, action, output, None,
    )
    .expect("recover")
}

#[test]
fn n16_a_deleted_child_journal_blocks_retry_and_allows_a_decision() {
    let (child, child_plan) = doc(
        "child",
        json!([{
            "id": "ask",
            "kind": "human",
            "form": {"schema": {"type": "object", "properties": {}}},
            "out": {"ok": true}
        }]),
        json!([]),
    );
    let catalog = Catalog::with("child", child.clone());
    let (parent, plan) = doc(
        "demo",
        json!([{
            "id": "s",
            "kind": "subflow",
            "flow": "child",
            "out": {"ok": {"$from": "/reply/ok"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, crate::flow::journal::JournalConfig::default());
    let mut log = run_log(&store, Value::Null);
    let paused = drive_with(&mut log, &parent, &plan, Some(&catalog));
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    let child_id = paused.child_run.clone().expect("child run");

    // 直接推进子 run 到终态（等价操作员在子 run 上提交），父 run 仍停在
    // `wait_input` 上；随后 `flow.runs.clear` 会删掉这条终态子 run。
    let mut child_log = RunLog::open(&store, &child_id).expect("child log");
    let child_wait = child_log.view().wait_id.clone().expect("child wait");
    let child_view = submit_with(
        &mut child_log,
        &child,
        &child_plan,
        None,
        &child_wait,
        json!({}),
    );
    assert_eq!(child_view.status, RunStatus::Succeeded);
    drop(child_log);
    assert!(store.remove(&child_id).expect("remove child"));

    // 读不回 child：父 run 落 paused(interrupted)，不是基础设施错误；child 绑定
    // 由 `run.resumed` 记进 children，供 recover 拒绝 retry。
    let view = drive_with(&mut log, &parent, &plan, Some(&catalog));
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Interrupted));
    assert_eq!(view.pause_node.as_deref(), Some("s"));
    assert!(view.child_run.is_none());
    assert!(view.children.contains_key("s"));
    assert_eq!(view.nodes["s"].state, crate::flow::run::NodeState::Started);

    // ADR-0055 §6：已有 child 绑定的 step 不允许 retry（会重复派发）。
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut set = ProviderSet::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&catalog);
    let error = recover(
        &mut log,
        &parent,
        &plan,
        &mut set,
        &mut env,
        "s",
        crate::flow::event::RecoveryAction::Retry,
        None,
        None,
    )
    .expect_err("retry conflict");
    match error {
        crate::flow::engine::EngineError::Rejected(rejected) => {
            assert_eq!(rejected.class, "conflict");
            assert!(
                rejected.detail.contains("只允许 fail/success"),
                "{rejected:?}"
            );
        }
        other => panic!("unexpected: {other:?}"),
    }

    // 只允许 fail / success；这里用 success 给出父节点输出，run 正常收口。
    let done = recover_with(
        &mut log,
        &parent,
        &plan,
        Some(&catalog),
        "s",
        crate::flow::event::RecoveryAction::Success,
        Some(json!({"ok": true})),
    );
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"ok": true})));
    assert_eq!(done.nodes["s"].attempts, 1);
    assert_eq!(store.list_runs(), vec!["r-1"]);
}

/// 内外两层 loop：`loop_items = none` 先把已经结算的内层 item 释放，外层在之后
/// 才暂停；恢复后内层包装节点直接 seed，结果仍与基线一致。
#[test]
fn n12_nested_loops_prune_inner_items_and_resume_with_the_outer_result() {
    let text = "n".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        "demo",
        json!([{
            "id": "outer",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 2]},
            "max": 3,
            "body": {
                "nodes": [
                    {"id": "a_mark", "kind": "value", "out": {"n": {"$from": "/state/n"}}},
                    {
                        "id": "inner",
                        "kind": "region",
                        "mode": "loop",
                        "state": {"v": 0},
                        "until": {"$ge": [{"$from": "/state/v"}, 1]},
                        "max": 2,
                        "body": {
                            "nodes": [
                                {"id": "inner_big", "kind": "value", "out": {"text": text}},
                                {"id": "inc", "kind": "value",
                                 "out": {"v": {"$add": [{"$from": "/state/v"}, 1]}}}
                            ],
                            "edges": []
                        },
                        "next": {"v": {"$from": "/nodes/inc/out/v"}},
                        "out": {"v": {"$from": "/state/v"}}
                    },
                    human("ask")
                ],
                "edges": [
                    {"from": "a_mark", "to": "inner"},
                    {"from": "inner", "to": "ask",
                     "when": {"$eq": [{"$from": "/nodes/a_mark/out/n"}, 1]}}
                ]
            },
            "next": {"n": {"$add": [{"$from": "/state/n"}, 1]}},
            "out": {
                "n": {"$from": "/state/n"},
                "inner": {"$from": "/nodes/inner/out/v"}
            }
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(
            8 * 1024,
            super::super::blob_tests::policy(LoopItems::None, StepOutput::Keep),
        ),
    );
    let mut log = run_log(&store, Value::Null);

    let paused = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("outer#2/ask"));
    // 内层构造已经结算：两轮 item 的输出都释放，blob 文件被 GC 删掉。
    for frame in [
        "outer#1/inner#1/inner_big",
        "outer#1/inner#2/inner_big",
        "outer#2/inner#1/inner_big",
        "outer#2/inner#2/inner_big",
    ] {
        assert!(paused.nodes[frame].pruned, "{frame} 应已 prune");
        assert!(paused.nodes[frame].blob.is_none(), "{frame}");
    }
    assert!(blob_files(&store, "r-1").is_empty());
    let wait_id = paused.wait_id.clone().expect("wait_id");
    drop(log);

    // 重开 journal 后继续：内层包装节点是 succeeded，不重进；外层继续收口。
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let done = submit_with(&mut log, &doc, &plan, None, &wait_id, json!({}));
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"n": 2, "inner": 1})));
    let attempts = |node: &str| done.nodes.get(node).map(|view| view.attempts);
    assert_eq!(
        attempts("outer#1/inner#1/inner_big"),
        Some(1),
        "{:?}",
        done.nodes.keys().collect::<Vec<_>>()
    );
    assert_eq!(attempts("outer#2/ask"), Some(1));
    let counts = super::nesting_tests::started_counts(&store, "r-1");
    for frame in [
        "outer#1/inner#1/inner_big",
        "outer#1/inner#2/inner_big",
        "outer#2/inner#1/inner_big",
        "outer#2/inner#2/inner_big",
        "outer#2/ask",
    ] {
        assert_eq!(counts.get(frame).copied(), Some(1), "{frame}: {counts:?}");
    }
}

/// 父子 run 各自的 `step_output` 终态 prune 只动自己的 run 目录：父节点的
/// subflow 输出被释放，子 run 的最终输出 blob 仍可按 run 读回。
#[test]
fn n13_parent_step_output_drop_keeps_the_child_run_output_readable() {
    let text = "c".repeat(BIG_CHARS);
    let (child, _) = doc(
        "child",
        json!([{"id": "big", "kind": "value", "out": {"text": text}}]),
        json!([]),
    );
    let catalog = Catalog::with("child", child);
    let (parent, plan) = doc(
        "demo",
        json!([
            {"id": "s", "kind": "subflow", "flow": "child",
             "out": {"text": {"$from": "/reply/text"}}},
            {"id": "done", "kind": "value", "out": {"ok": true}}
        ]),
        json!([{"from": "s", "to": "done"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(
            8 * 1024,
            super::super::blob_tests::policy(LoopItems::Failed, StepOutput::Drop),
        ),
    );
    let mut log = run_log(&store, Value::Null);
    let view = drive_with(&mut log, &parent, &plan, Some(&catalog));
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"ok": true})));

    // 父 run 终态：subflow 节点的大输出被释放，preview 仍保留；父目录没有 blob。
    let parent_node = &view.nodes["s"];
    assert!(parent_node.pruned, "父 subflow 节点应被 step_output 释放");
    assert!(parent_node.blob.is_none());
    assert_eq!(parent_node.preview.as_deref().map(str::len), Some(8 * 1024));
    assert!(blob_files(&store, "r-1").is_empty());

    // 子 run 自己的 step_output 也独立生效：节点 big 被释放，但 run 最终输出
    // 永远保留，仍能从子 run 目录按 blob 读回完整值。
    let child_view = crate::flow::runlog::replay(&store, "r-1.s.1.child").expect("child");
    assert!(
        child_view.nodes["big"].pruned,
        "子 run 的节点输出按自己的终态释放"
    );
    assert_eq!(
        resolved_run_output(&store, &child_view).expect("child run output"),
        json!({"text": text})
    );
    let child_blobs = blob_files(&store, "r-1.s.1.child");
    assert_eq!(child_blobs.len(), 1, "{child_blobs:?}");
    // 父 run 的终态 prune 没有删掉子 run 目录里的 blob。
    let reply_blob = child_view.blob.clone().expect("child run blob");
    assert_eq!(
        child_blobs,
        vec![reply_blob
            .id
            .strip_prefix("sha256:")
            .expect("hex")
            .to_string()]
    );
}

/// 内外两层 loop 的基线：没有暂停，只用来数「内层构造结算 + prune」的事件位置。
fn nested_loops_baseline(text: &str) -> (FlowDoc, Plan) {
    doc(
        "demo",
        json!([{
            "id": "outer",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 1]},
            "max": 2,
            "body": {
                "nodes": [{
                    "id": "inner",
                    "kind": "region",
                    "mode": "loop",
                    "state": {"v": 0},
                    "until": {"$ge": [{"$from": "/state/v"}, 1]},
                    "max": 2,
                    "body": {
                        "nodes": [
                            {"id": "inner_big", "kind": "value", "out": {"text": text}},
                            {"id": "inc", "kind": "value",
                             "out": {"v": {"$add": [{"$from": "/state/v"}, 1]}}}
                        ],
                        "edges": []
                    },
                    "next": {"v": {"$from": "/nodes/inc/out/v"}},
                    "out": {"v": {"$from": "/state/v"}}
                }],
                "edges": []
            },
            "next": {"n": {"$add": [{"$from": "/state/n"}, 1]}},
            "out": {"n": {"$from": "/state/n"}, "inner": {"$from": "/nodes/inner/out/v"}}
        }]),
        json!([]),
    )
}

/// prune 已提交、外层包装节点还没结算时暂停：重开 journal 后 compact，内层
/// 不重进、不把已释放 item seed 成 Null，只有「多留 blob」的安全方向。
#[test]
fn n14_prune_committed_before_the_parent_settles_recovers_without_null() {
    let text = "p".repeat(BIG_CHARS);
    let (doc, plan) = nested_loops_baseline(&text);
    // 基线跑一遍数事件：最后一条 output.pruned 的 seq 就是「prune 已提交」的边界。
    let base_dir = TempDir::new();
    let base_store = JournalStore::new(
        &base_dir.0,
        retention_config(
            8 * 1024,
            super::super::blob_tests::policy(LoopItems::None, StepOutput::Keep),
        ),
    );
    let mut base_log = run_log(&base_store, Value::Null);
    let baseline = drive_with(&mut base_log, &doc, &plan, None);
    assert_eq!(baseline.output, Some(json!({"n": 1, "inner": 1})));
    let base_events = base_store.read("r-1").expect("journal").events;
    let last_prune_seq = base_events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::OutputPruned(_)))
        .map(|event| event.seq)
        .max()
        .expect("prune event");

    // 上限正好落在最后一条 prune 上：包装节点已结算、prune 已提交，边界暂停。
    let dir = TempDir::new();
    let mut config = retention_config(
        8 * 1024,
        super::super::blob_tests::policy(LoopItems::None, StepOutput::Keep),
    );
    config.limit.max_events = last_prune_seq;
    let store = JournalStore::new(&dir.0, config);
    let mut log = run_log(&store, Value::Null);
    let paused = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(
        paused.nodes["outer"].state,
        crate::flow::run::NodeState::Started
    );
    assert!(paused.nodes["outer#1/inner#1/inner_big"].pruned);
    assert!(blob_files(&store, "r-1").is_empty());

    drop(log);
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    let finished = crate::flow::engine::compact_journal(&mut log, &doc, &plan, &mut set, &mut env)
        .expect("compact");
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(
        finished.output,
        Some(json!({"n": 1, "inner": 1})),
        "恢复不能产生 Null"
    );
    assert!(finished.nodes["outer#1/inner#1/inner_big"].pruned);
    assert_eq!(finished.nodes["outer#1/inner#1/inner_big"].attempts, 1);
}

/// 同一 digest 被内外多个 item 引用：`loop_items = failed` 只留下有失败节点的
/// item，其余引用被 prune 后文件仍被保留；run 终态 `step_output = drop` 把最后
/// 一个节点引用也释放后才真正删文件，run 最终输出（小值）不受影响。
#[test]
fn n15_a_shared_digest_survives_until_every_nested_reference_is_pruned() {
    let text = "s".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        "demo",
        json!([
            {
                "id": "outer",
                "kind": "region",
                "mode": "loop",
                "state": {"n": 0},
                "until": {"$ge": [{"$from": "/state/n"}, 2]},
                "max": 3,
                "body": {
                    "nodes": [
                        {"id": "a_mark", "kind": "value", "out": {"n": {"$from": "/state/n"}}},
                        {
                            "id": "inner",
                            "kind": "region",
                            "mode": "loop",
                            "state": {"v": 0},
                            "until": {"$ge": [{"$from": "/state/v"}, 1]},
                            "max": 2,
                            "body": {
                                "nodes": [
                                    {"id": "big", "kind": "value", "out": {"text": text}},
                                    {
                                        "id": "bad",
                                        "kind": "value",
                                        "on_error": "continue",
                                        "out": {"$if": [
                                            {"$eq": [{"$from": "/state/v"}, 0]},
                                            {"$add": ["不是数字", 1]},
                                            0
                                        ]}
                                    }
                                ],
                                "edges": [{"from": "big", "to": "bad"}]
                            },
                            "next": {"v": {"$add": [{"$from": "/state/v"}, 1]}},
                            "out": {"v": {"$from": "/state/v"}}
                        }
                    ],
                    "edges": [{"from": "a_mark", "to": "inner"}]
                },
                "next": {"n": {"$add": [{"$from": "/state/n"}, 1]}},
                "out": {"n": {"$from": "/state/n"}, "inner": {"$from": "/nodes/inner/out/v"}}
            },
            human("ask"),
            {"id": "done", "kind": "value", "out": {"ok": true}}
        ]),
        json!([
            {"from": "outer", "to": "ask"},
            {"from": "ask", "to": "done"}
        ]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(
            8 * 1024,
            super::super::blob_tests::policy(LoopItems::Failed, StepOutput::Drop),
        ),
    );
    let mut log = run_log(&store, Value::Null);
    let paused = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));

    // 失败 item（inner#1）保住大输出；成功 item（inner#2）的引用被释放；
    // 两条引用同一 digest，文件此时还在。
    let kept = &paused.nodes["outer#1/inner#1/big"];
    assert!(
        !kept.pruned && kept.blob.is_some(),
        "失败 item 的 big 必须保留"
    );
    assert_eq!(
        resolved_node_output(&store, "r-1", kept).expect("kept output"),
        json!({"text": text})
    );
    for frame in ["outer#1/inner#2/big", "outer#2/inner#2/big"] {
        assert!(paused.nodes[frame].pruned, "{frame} 应已 prune");
        assert!(paused.nodes[frame].blob.is_none(), "{frame}");
    }
    let digest = kept.blob.as_ref().expect("blob").id.clone();
    let files = blob_files(&store, "r-1");
    assert_eq!(
        files,
        vec![digest.strip_prefix("sha256:").expect("hex").to_string()],
        "同一 digest 仍被失败 item 引用，不能提前删"
    );
    let events = super::super::blob_tests::prune_events(&store, "r-1");
    assert!(!events.is_empty());
    assert!(events.iter().all(|event| event.reason == "loop_items"));
    assert!(events
        .iter()
        .all(|event| { event.blob.as_ref().is_some_and(|blob| blob.id == digest) }));

    // 终态 drop：最后一个节点引用被 prune 后才删文件；run 最终输出是内联小值。
    let wait_id = paused.wait_id.clone().expect("wait_id");
    let done = submit_with(&mut log, &doc, &plan, None, &wait_id, json!({}));
    assert_eq!(done.status, RunStatus::Succeeded, "{:?}", done.error);
    assert_eq!(done.output, Some(json!({"ok": true})));
    assert_eq!(
        resolved_run_output(&store, &done).expect("run output"),
        json!({"ok": true})
    );
    assert!(done.nodes["outer#1/inner#1/big"].pruned);
    assert!(
        blob_files(&store, "r-1").is_empty(),
        "所有引用都释放后应删文件"
    );
    let events = super::super::blob_tests::prune_events(&store, "r-1");
    assert!(
        events
            .iter()
            .any(|event| event.reason == "step_output" && event.node == "outer#1/inner#1/big"),
        "{events:?}"
    );
}

/// pairwise 样本：`map + subflow + prune`。map 每项起一条子流；`loop_items = none`
/// 释放父 map 每项的 subflow 节点输出（父 run 目录），子 run 自己的输出与节点
/// blob 不受父保留策略影响。
#[test]
fn a_map_of_subflows_prunes_parent_items_not_child_runs() {
    let text = "m".repeat(BIG_CHARS);
    let (child, _) = doc(
        "leaf",
        json!([{"id": "big", "kind": "value", "out": {"text": text}}]),
        json!([]),
    );
    let catalog = Catalog::with("leaf", child);
    let (parent, plan) = doc(
        "demo",
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": [1, 2, 3],
            "body": {
                "nodes": [{"id": "s", "kind": "subflow", "flow": "leaf",
                           "in": {"n": {"$from": "/item"}},
                           "out": {"text": {"$from": "/reply/text"}}}],
                "edges": []
            },
            "out": {"$from": "/nodes/s/out/text"}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(
            8 * 1024,
            super::super::blob_tests::policy(LoopItems::None, StepOutput::Keep),
        ),
    );
    let mut log = run_log(&store, Value::Null);
    let view = drive_with(&mut log, &parent, &plan, Some(&catalog));
    assert_eq!(view.status, RunStatus::Succeeded);
    // 三项 × 16 KiB 超出内联上限：run 输出按 blob 投影，但读回必须是完整数组。
    assert!(view.output.is_none(), "map 输出应走 blob 投影");
    assert_eq!(
        resolved_run_output(&store, &view).expect("run output"),
        json!([text.clone(), text.clone(), text.clone()])
    );

    // 父 map 每项的 subflow 节点输出被释放；包装节点 `m` 归 step_output 管，
    // 仍保留自己的 blob。
    for item in 1..=3 {
        let node = &view.nodes[&format!("m#{item}/s")];
        assert!(node.pruned, "m#{item}/s 应被 loop_items 释放");
        assert!(node.blob.is_none());
        assert_eq!(node.preview.as_deref().map(str::len), Some(8 * 1024));
    }
    assert!(!view.nodes["m"].pruned && view.nodes["m"].blob.is_some());
    let files = blob_files(&store, "r-1");
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(
        files,
        vec![view.nodes["m"]
            .blob
            .clone()
            .expect("wrapper blob")
            .id
            .strip_prefix("sha256:")
            .expect("hex")
            .to_string()]
    );

    // 子 run 独立：run 输出与 big 节点 blob 都还在，按各自目录可读回完整值。
    let runs = store.list_runs();
    assert_eq!(
        runs,
        vec![
            "r-1".to_string(),
            "r-1.m#1%2Fs.1.leaf".to_string(),
            "r-1.m#2%2Fs.1.leaf".to_string(),
            "r-1.m#3%2Fs.1.leaf".to_string(),
        ]
    );
    for run in &runs[1..] {
        let child_view = crate::flow::runlog::replay(&store, run).expect("child");
        assert_eq!(child_view.status, RunStatus::Succeeded, "{run}");
        assert_eq!(
            resolved_run_output(&store, &child_view).expect("child output"),
            json!({"text": text}),
            "{run}"
        );
        let big = &child_view.nodes["big"];
        assert!(big.blob.is_some(), "{run} 的 big 输出应保留");
        assert_eq!(
            resolved_node_output(&store, run, big).expect("child node"),
            json!({"text": text}),
            "{run}"
        );
    }
}
