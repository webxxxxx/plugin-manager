#![cfg(test)]
//! journal 上限边界（#800）：节点结算点 pause/fail，以及操作员 compact 后继续。
//!
//! 计数与判定在 store（`JournalWriter`）；这些用例只验证引擎把
//! `Boundary` 落成了什么事件、run 停在哪个状态，以及 compact 后能否接着跑。

use std::cell::Cell;
use std::rc::Rc;

use serde_json::json;

use crate::flow::catalog::Catalog;
use crate::flow::compile::{self, Plan};
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{compact_journal, drive, Drive};
use crate::flow::event::{EventKind, RunQueued};
use crate::flow::journal::{JournalConfig, JournalLimit, JournalStore, LimitCause, OnExceed};
use crate::flow::policy::{CallCache, Clock};
use crate::flow::provider::ProviderSet;
use crate::flow::run::{NodeState, PauseReason, RunStatus};
use crate::flow::runlog::RunLog;
use crate::flow::validate;
use crate::platform::test_support::TempDir;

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

/// 事件数上限 5 正好落在第一个 value 节点结算之后：queued / bound /
/// started / node.started / node.succeeded 五条。
fn config(on_exceed: OnExceed) -> JournalConfig {
    config_with_events(5, on_exceed)
}

/// 指定事件数上限；默认用例用 5，region 用例按多出来的包装事件调大。
fn config_with_events(max_events: u64, on_exceed: OnExceed) -> JournalConfig {
    JournalConfig {
        limit: JournalLimit {
            max_events,
            max_bytes: 0,
            on_exceed,
        },
        ..JournalConfig::default()
    }
}

fn doc(nodes: serde_json::Value, edges: serde_json::Value) -> (FlowDoc, Plan) {
    doc_with_id("demo", nodes, edges)
}

/// 指定 flow id 的文档；subflow 用例按 id 放进 catalog。
fn doc_with_id(id: &str, nodes: serde_json::Value, edges: serde_json::Value) -> (FlowDoc, Plan) {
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

/// 两个串行 value 节点：第一个结算后触发上限，compact 后第二个还能跑。
fn two_values() -> (FlowDoc, Plan) {
    doc(
        json!([
            {"id": "a", "kind": "value", "out": {"step": "a"}},
            {"id": "b", "kind": "value", "out": {"step": "b"}}
        ]),
        json!([{"from": "a", "to": "b"}]),
    )
}

/// 求值失败走 `Executor::fail` 的节点；用来验证失败结算点也过安全边界。
fn failing_value() -> (FlowDoc, Plan) {
    doc(
        json!([{"id": "v", "kind": "value", "out": {"$add": ["不是数字", 1]}}]),
        json!([]),
    )
}

/// region 里的 value 节点：上限 fail 时 region 包装节点还在 in-flight，
/// 终态必须等展开后才写，否则投影会拒绝 `run.failed`。
fn region_value() -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "r",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [{"id": "inner", "kind": "value", "out": {"v": 1}}],
                "edges": []
            },
            "out": {"$from": "/nodes/inner/out/v"}
        }]),
        json!([]),
    )
}

/// region body 里的 value 求值失败：包装节点走 `fail_node` 结算。
fn failing_region() -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "r",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [{"id": "inner", "kind": "value", "out": {"$add": ["不是数字", 1]}}],
                "edges": []
            }
        }]),
        json!([]),
    )
}

fn run_log(store: &JournalStore) -> RunLog {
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

fn setup(
    on_exceed: OnExceed,
    flow: (FlowDoc, Plan),
) -> (TempDir, JournalStore, RunLog, FakeClock, FlowDoc, Plan) {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config(on_exceed));
    let log = run_log(&store);
    let clock = FakeClock::new(AT);
    let (doc, plan) = flow;
    (dir, store, log, clock, doc, plan)
}

#[test]
fn a_small_event_limit_pauses_at_the_node_settle_and_compact_finishes_the_run() {
    let (_dir, _store, mut log, mut clock, doc, plan) = setup(OnExceed::Pause, two_values());
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    // 边界在 run 级，不属于某个节点；节点 a 已经结算，b 还没派发。
    assert_eq!(paused.pause_node, None);
    assert_eq!(paused.nodes["a"].state, NodeState::Succeeded);
    assert!(!paused.nodes.contains_key("b"), "上限后不能再派发");
    let hit = paused.journal_limit.expect("上限现场");
    assert_eq!(hit.events, 5);
    assert_eq!(hit.cause, LimitCause::Events);
    assert!(hit.bytes > 0);

    // 普通 drive（重启恢复也走它）不会自动放行 journal_limit。
    let again = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("still paused");
    assert_eq!(again.status, RunStatus::Paused);
    assert_eq!(again.last_seq, paused.last_seq, "drive 不应写新事件");

    // 操作员 compact 后由同一个控制方法继续到终态。
    let finished = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.nodes["a"].state, NodeState::Succeeded);
    assert_eq!(finished.nodes["b"].state, NodeState::Succeeded);
    assert_eq!(finished.journal_limit, None);
    assert_eq!(finished.output, Some(json!({"step": "b"})));
}

#[test]
fn on_exceed_fail_writes_a_limit_terminal_and_keeps_the_journal() {
    let (_dir, _store, mut log, mut clock, doc, plan) = setup(OnExceed::Fail, two_values());
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let finished = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("terminal");
    assert_eq!(finished.status, RunStatus::Failed);
    let error = finished.error.expect("run.failed");
    assert_eq!(error.class, "limit");
    assert!(error.detail.contains("events=5"), "{error:?}");
    assert!(error.detail.contains("cause=events"), "{error:?}");
    // 终态是 run 级 limit，不是节点失败；b 没有被派发。
    assert_eq!(finished.nodes["a"].state, NodeState::Succeeded);
    assert!(!finished.nodes.contains_key("b"));
    // journal 现场保留：run.failed 之后还能重放。
    let store = log.store().clone();
    let replayed = crate::flow::runlog::replay(&store, "r-1").expect("replay");
    assert_eq!(replayed.status, RunStatus::Failed);
}

#[test]
fn the_fail_settle_path_also_hits_the_boundary_and_compacts_back_to_the_run_failure() {
    let (_dir, _store, mut log, mut clock, doc, plan) = setup(OnExceed::Pause, failing_value());
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    // 节点失败后同样过边界：先停 journal_limit，而不是直接落 run.failed。
    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(paused.nodes["v"].state, NodeState::Failed);

    // compact 后继续：原来的求值失败照常落 run.failed(eval_failed)。
    let finished = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Failed);
    assert_eq!(finished.error.as_ref().expect("error").class, "eval_failed");
}

#[test]
fn on_exceed_fail_inside_a_region_settles_the_wrapper_before_the_terminal() {
    // queued / bound / started / r.started / inner.started / inner.succeeded = 6
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_events(6, OnExceed::Fail));
    let mut log = run_log(&store);
    let mut clock = FakeClock::new(AT);
    let (doc, plan) = region_value();
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let finished = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("terminal");
    assert_eq!(finished.status, RunStatus::Failed);
    assert_eq!(finished.error.as_ref().expect("error").class, "limit");
    // 展开时把 region 包装节点也结算掉：终态写下去时没有 in-flight。
    assert_eq!(finished.nodes["inner"].state, NodeState::Succeeded);
    assert_eq!(finished.nodes["r"].state, NodeState::Failed);
    assert_eq!(finished.output, None);
}

#[test]
fn compact_refuses_a_run_that_is_not_paused_at_the_journal_limit() {
    let (_dir, _store, mut log, mut clock, doc, plan) = setup(OnExceed::Pause, failing_value());
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    // 还没跑过：queued 的 run 不能 compact。
    let error = compact_journal(&mut log, &doc, &plan, &mut set, &mut env)
        .expect_err("queued 不能 compact");
    match error {
        crate::flow::engine::EngineError::Rejected(rejected) => {
            assert_eq!(rejected.class, "journal_limit")
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(log.view().status, RunStatus::Queued);
    // 也没有写过 journal 之外的事件（run.queued 是创建时写的）。
    let events: Vec<EventKind> = log
        .store()
        .read("r-1")
        .expect("journal")
        .events
        .into_iter()
        .map(|event| event.kind)
        .collect();
    assert_eq!(events.len(), 1);
}

#[test]
fn a_region_wrapper_settle_that_crosses_the_limit_pauses_before_continuing() {
    // queued / bound / started / r.started / inner.started / inner.succeeded = 6，
    // 第 7 条事件是 r.succeeded：包装节点结算正好越过上限。修复前它不过边界，
    // run 会带着超限 journal 继续并成功（#800 review）。
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_events(7, OnExceed::Pause));
    let mut log = run_log(&store);
    let mut clock = FakeClock::new(AT);
    let (doc, plan) = region_value();
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(paused.nodes["r"].state, NodeState::Succeeded);
    let hit = paused.journal_limit.expect("上限现场");
    assert_eq!(hit.events, 7);
    assert_eq!(hit.cause, LimitCause::Events);

    let finished = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.journal_limit, None);
}

#[test]
fn on_exceed_fail_at_a_region_wrapper_settle_writes_the_limit_terminal() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_events(7, OnExceed::Fail));
    let mut log = run_log(&store);
    let mut clock = FakeClock::new(AT);
    let (doc, plan) = region_value();
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let finished = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("terminal");
    assert_eq!(finished.status, RunStatus::Failed);
    assert_eq!(finished.error.as_ref().expect("error").class, "limit");
    assert_eq!(finished.nodes["r"].state, NodeState::Succeeded);
}

#[test]
fn a_region_wrapper_failure_that_crosses_the_limit_pauses_first() {
    // 第 6 条是 inner.failed，第 7 条是 r.failed：失败结算走 `fail_node`，同样
    // 要过边界；修复前 run 直接落 eval_failed，不会先停 journal_limit。
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_events(7, OnExceed::Pause));
    let mut log = run_log(&store);
    let mut clock = FakeClock::new(AT);
    let (doc, plan) = failing_region();
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(paused.nodes["r"].state, NodeState::Failed);

    let finished = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Failed);
    assert_eq!(finished.error.as_ref().expect("error").class, "eval_failed");
}

#[test]
fn compact_of_a_region_pause_resumes_without_the_crash_branch() {
    // 上限 6 落在 inner.succeeded：暂停时 region 包装节点还停在 started。
    // 修复前 compact 先写 run.resumed，drive 把 started 的包装节点当崩溃现场，
    // 补写 paused(interrupted)+resumed；多出的两条事件让 r.succeeded 又到上限，
    // run 立刻再停一次（#800 review）。
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_events(6, OnExceed::Pause));
    let mut log = run_log(&store);
    let mut clock = FakeClock::new(AT);
    let (doc, plan) = region_value();
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(paused.nodes["r"].state, NodeState::Started);

    let finished = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.nodes["r"].state, NodeState::Succeeded);
    assert_eq!(finished.journal_limit, None);
    // 没有崩溃分支的 paused(interrupted)。
    let events = log.store().read("r-1").expect("journal").events;
    assert!(
        !events.iter().any(|event| matches!(
            &event.kind,
            EventKind::RunPaused(paused) if paused.reason == PauseReason::Interrupted
        )),
        "compact 恢复不应补写 paused(interrupted)"
    );
}

/// 三层 subflow 链：父 run → mid → leaf；leaf 只有一个 value 节点，事件数
/// 上限 5 时在它结算后停。最深层（leaf）才是超限的 journal。
#[test]
fn a_three_level_subflow_chain_compacts_the_deepest_journal_first() {
    let (leaf, _) = doc_with_id(
        "leaf",
        json!([{"id": "a", "kind": "value", "out": {"step": "a"}}]),
        json!([]),
    );
    let (mid, _) = doc_with_id(
        "mid",
        json!([{"id": "g", "kind": "subflow", "flow": "leaf"}]),
        json!([]),
    );
    let (parent, plan) = doc_with_id(
        "demo",
        json!([{"id": "s", "kind": "subflow", "flow": "mid"}]),
        json!([]),
    );
    let mut catalog = Catalog::new();
    catalog.insert(mid);
    catalog.insert(leaf);
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_events(5, OnExceed::Pause));
    let mut log = run_log(&store);
    let mut clock = FakeClock::new(AT);
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&catalog);

    let paused = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    let mid_run = paused.child_run.clone().expect("mid run");
    assert_eq!(mid_run, "r-1.s.1.mid");
    let mid_view = crate::flow::runlog::replay(&store, &mid_run).expect("mid");
    let leaf_run = mid_view.child_run.clone().expect("leaf run");
    assert_eq!(leaf_run, "r-1.s.1.mid.g.1.leaf");
    assert_eq!(mid_view.pause_reason, Some(PauseReason::JournalLimit));

    // 只 compact 父 run：worker 要递归到 leaf，逐层压完再逐层 drive。
    let finished = compact_journal(&mut log, &parent, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.journal_limit, None);
    let mid_after = crate::flow::runlog::replay(&store, &mid_run).expect("mid after");
    assert_eq!(mid_after.status, RunStatus::Succeeded);
    let leaf_after = crate::flow::runlog::replay(&store, &leaf_run).expect("leaf after");
    assert_eq!(leaf_after.status, RunStatus::Succeeded);
}

/// 子 run compact 后再次超限时计数会变：父视图必须跟着更新（#800 review）。
#[test]
fn a_child_repausing_at_a_higher_count_updates_the_parent_view() {
    let (leaf, _) = doc_with_id(
        "leaf",
        json!([
            {"id": "a", "kind": "value", "out": {"step": "a"}},
            {"id": "b", "kind": "value", "out": {"step": "b"}},
            {"id": "c", "kind": "value", "out": {"step": "c"}}
        ]),
        json!([{"from": "a", "to": "b"}, {"from": "b", "to": "c"}]),
    );
    let (root, plan) = doc_with_id(
        "demo",
        json!([{"id": "g", "kind": "subflow", "flow": "leaf"}]),
        json!([]),
    );
    let mut catalog = Catalog::new();
    catalog.insert(leaf);
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_events(5, OnExceed::Pause));
    let mut log = run_log(&store);
    let mut clock = FakeClock::new(AT);
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&catalog);

    let paused = drive(&mut log, &root, &plan, &mut set, &mut env).expect("pause");
    let child_run = paused.child_run.clone().expect("child run");
    assert_eq!(paused.journal_limit.expect("hit").events, 5);

    // leaf 的 a 结算后停（5）；compact 后 b、c 结算，c 把计数推到 6。
    let after = compact_journal(&mut log, &root, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(after.status, RunStatus::Paused);
    assert_eq!(after.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(
        after.journal_limit.expect("new hit").events,
        6,
        "父视图必须显示子 run 的新计数"
    );
    let child_after = crate::flow::runlog::replay(&store, &child_run).expect("child");
    assert_eq!(child_after.journal_limit.expect("child hit").events, 6);
}

// ---- 迭代构造内部的 journal 上限（#816） ------------------------------------

/// 比默认内联上限（8 KiB）大的输出，让 item 输出真的走 blob。
const BIG_CHARS: usize = 16 * 1024;

/// map 两项、每项一个 big 节点：第 8 条事件正好是第 2 项结算，暂停点落在
/// 迭代内部（包装节点还在 started）。
fn map_with_big(text: &str) -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": [0, 1],
            "out": {"item": {"$from": "/item"}},
            "body": {
                "nodes": [{"id": "big", "kind": "value", "out": {"text": text}}],
                "edges": []
            }
        }]),
        json!([]),
    )
}

/// loop 两轮、每轮一个 big 节点：同样第 8 条事件是第 2 轮结算。
fn loop_with_big(text: &str) -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "l",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "max": 3,
            "until": {"$ge": [{"$from": "/state/n"}, 1]},
            "next": {"n": {"$add": [{"$from": "/state/n"}, 1]}},
            "body": {
                "nodes": [{"id": "big", "kind": "value", "out": {"text": text}}],
                "edges": []
            }
        }]),
        json!([]),
    )
}

/// recursion `iterate` 两轮、每轮一个 big 节点：第 8 条事件是第 2 轮结算。
fn recursion_iterate_with_big(text: &str) -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "rec",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"n": 0},
            "max": 3,
            "until": {"$ge": [{"$from": "/frame/input/n"}, 1]},
            "next": {"n": {"$add": [{"$from": "/frame/input/n"}, 1]}},
            "out": {"ok": true},
            "body": {
                "nodes": [{"id": "big", "kind": "value", "out": {"text": text}}],
                "edges": []
            }
        }]),
        json!([{"from": "rec", "to": "rec"}]),
    )
}

/// 指定字节上限；`max_events` 关掉，验证 `max_bytes` 边界。
fn config_with_bytes(max_bytes: u64, on_exceed: OnExceed) -> JournalConfig {
    JournalConfig {
        limit: JournalLimit {
            max_events: 0,
            max_bytes,
            on_exceed,
        },
        ..JournalConfig::default()
    }
}

/// 当前 journal 里由 prune 路径写的 `output.pruned` 条数（compact 后的段）。
fn prune_count(log: &RunLog) -> usize {
    log.store()
        .read("r-1")
        .expect("journal")
        .events
        .iter()
        .filter(|event| matches!(event.kind, EventKind::OutputPruned(_)))
        .count()
}

fn iteration_setup(
    max_events: u64,
    on_exceed: OnExceed,
    flow: (FlowDoc, Plan),
) -> (TempDir, JournalStore, RunLog, FakeClock, FlowDoc, Plan) {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_events(max_events, on_exceed));
    let log = run_log(&store);
    let clock = FakeClock::new(AT);
    let (doc, plan) = flow;
    (dir, store, log, clock, doc, plan)
}

/// 迭代内部触发 max_events → paused(journal_limit)；compact 一次后跑完，并按
/// `loop_items = failed`（默认）释放成功 item 的输出。
fn assert_iteration_pause_compacts_and_prunes(
    flow: (FlowDoc, Plan),
    wrapper: &str,
    second_frame: &str,
) {
    let (_dir, _store, mut log, mut clock, doc, plan) = iteration_setup(8, OnExceed::Pause, flow);
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    // 第 8 条事件是第 2 个 item/frame 的 big 结算：暂停点在迭代内部。
    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    let hit = paused.journal_limit.expect("上限现场");
    assert_eq!(hit.events, 8);
    assert_eq!(hit.cause, LimitCause::Events);
    assert_eq!(
        paused.nodes[&format!("{second_frame}/big")].state,
        NodeState::Succeeded
    );
    assert_eq!(
        paused.nodes[wrapper].state,
        NodeState::Started,
        "暂停点必须在迭代内部，包装节点还没结算"
    );
    assert!(!paused.pruned, "构造还没到边界，不 prune");

    let finished = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.journal_limit, None);
    // 恢复后构造照常到边界：两个 item 都没有失败节点，默认 failed 策略全释放。
    assert!(
        finished.nodes[&format!("{second_frame}/big")].pruned,
        "{second_frame}/big 应在迭代边界被释放"
    );
    assert!(
        finished.nodes[&format!("{wrapper}#1/big")].pruned,
        "第 1 个 item/frame 也应在恢复后释放"
    );
}

#[test]
fn a_map_journal_limit_pause_inside_the_iteration_compacts_and_prunes() {
    assert_iteration_pause_compacts_and_prunes(map_with_big(&"m".repeat(BIG_CHARS)), "m", "m#2");
}

#[test]
fn a_loop_journal_limit_pause_inside_the_iteration_compacts_and_prunes() {
    assert_iteration_pause_compacts_and_prunes(loop_with_big(&"l".repeat(BIG_CHARS)), "l", "l#2");
}

#[test]
fn a_recursion_journal_limit_pause_inside_the_iteration_compacts_and_prunes() {
    assert_iteration_pause_compacts_and_prunes(
        recursion_iterate_with_big(&"r".repeat(BIG_CHARS)),
        "rec",
        "rec#2",
    );
}

/// `max_bytes` 与 `max_events` 走同一个安全边界：字节上限在 map 轮次内触发时
/// 同样 paused(journal_limit)，compact 之后继续并完成。字节计数按切段重置，
/// 每次 compact 只能推进一个结算点，这里循环压到终态。
#[test]
fn a_map_journal_limit_by_bytes_pauses_inside_the_iteration_and_compacts_to_success() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with_bytes(600, OnExceed::Pause));
    let mut log = run_log(&store);
    let mut clock = FakeClock::new(AT);
    let (doc, plan) = map_with_big(&"b".repeat(BIG_CHARS));
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    let hit = paused.journal_limit.expect("上限现场");
    assert_eq!(hit.cause, LimitCause::Bytes);
    assert_eq!(
        paused.nodes["m"].state,
        NodeState::Started,
        "暂停点在 map 轮次内"
    );

    let mut view = paused;
    for _ in 0..8 {
        view = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
        if view.status.is_terminal() {
            break;
        }
        assert_eq!(view.pause_reason, Some(PauseReason::JournalLimit));
    }
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.nodes["m#1/big"].pruned && view.nodes["m#2/big"].pruned);
}

/// `on_exceed = fail` 在迭代内部同样落 run.failed(class=limit)：region 包装
/// 节点先结算，失败构造不 prune、现场保留。
#[test]
fn on_exceed_fail_inside_a_map_iteration_lands_a_limit_terminal() {
    let (_dir, _store, mut log, mut clock, doc, plan) =
        iteration_setup(8, OnExceed::Fail, map_with_big(&"f".repeat(BIG_CHARS)));
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let finished = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("terminal");
    assert_eq!(finished.status, RunStatus::Failed);
    let error = finished.error.expect("run.failed");
    assert_eq!(error.class, "limit");
    assert!(error.detail.contains("events="), "{error:?}");
    assert!(error.detail.contains("cause=events"), "{error:?}");
    assert_eq!(finished.nodes["m"].state, NodeState::Failed);
    assert_eq!(finished.nodes["m#2/big"].state, NodeState::Succeeded);
    assert!(
        finished.nodes.values().all(|node| !node.pruned),
        "失败构造不 prune"
    );
    assert_eq!(prune_count(&log), 0);
}

/// 边界顺序是「包装节点结算 → prune → 过边界」：边界在第 11 条事件判暂停时，
/// prune 已经写完；compact 恢复后不会再进这个构造，也不会重复写 prune。
#[test]
fn a_settled_iteration_prunes_before_the_boundary_pauses() {
    // 1 queued / 2 bound / 3 started / 4 m.started / 5–6 第 1 项 /
    // 7–8 第 2 项 / 9 m.succeeded / 10–11 两条 output.pruned，边界在第 11 条判暂停。
    let (_dir, _store, mut log, mut clock, doc, plan) =
        iteration_setup(11, OnExceed::Pause, map_with_big(&"p".repeat(BIG_CHARS)));
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(
        paused.nodes["m"].state,
        NodeState::Succeeded,
        "暂停发生在包装节点结算之后"
    );
    assert!(
        paused.nodes["m#1/big"].pruned && paused.nodes["m#2/big"].pruned,
        "边界判定在 prune 之后，暂停时 prune 已经生效"
    );
    assert_eq!(prune_count(&log), 2);
    // journal 里的顺序必须是「包装节点结算 → output.pruned」：反过来会让崩溃
    // 重放 seed 到已释放的 item（Null，违反 ADR-0055）。
    let events = log.store().read("r-1").expect("journal").events;
    let settled_at = events
        .iter()
        .position(|event| matches!(&event.kind, EventKind::NodeSucceeded(node) if node.node == "m"))
        .expect("m.succeeded");
    let pruned_at = events
        .iter()
        .position(|event| matches!(event.kind, EventKind::OutputPruned(_)))
        .expect("output.pruned");
    assert!(settled_at < pruned_at, "先结算包装节点，再 prune");

    let finished = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert!(finished.nodes["m#1/big"].pruned);
    assert_eq!(
        prune_count(&log),
        0,
        "compact 已截断旧段；恢复不应再写重复的 prune 事件"
    );
}

/// 构造已结算 + 已 prune 之后暂停的恢复：重放时直接 seed 包装节点，不会把
/// 已释放的 item 读成 Null（ADR-0055「不静默 null」）。
fn assert_settled_pruned_construct_recovers_without_null(
    flow: (FlowDoc, Plan),
    wrapper: &str,
    want_output: serde_json::Value,
) {
    // 第 9 条是包装节点结算，10–11 是 prune，边界在第 11 条判暂停。
    let (_dir, store, mut log, mut clock, doc, plan) = iteration_setup(11, OnExceed::Pause, flow);
    let mut set = ProviderSet::new();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(paused.nodes[wrapper].state, NodeState::Succeeded);
    assert!(paused.pruned);
    let first_frame = format!("{wrapper}#1");
    let seed = super::seed_for_prefix(&paused, Some(first_frame.as_str()), &store).expect("seed");
    assert!(
        !seed.outcomes.contains_key("big"),
        "已 pruned 的节点不能 seed 成 Null"
    );
    // 包装节点结算必须排在 output.pruned 之前。
    let events = log.store().read("r-1").expect("journal").events;
    let settled_at = events
        .iter()
        .position(
            |event| matches!(&event.kind, EventKind::NodeSucceeded(node) if node.node == wrapper),
        )
        .expect("wrapper.succeeded");
    let pruned_at = events
        .iter()
        .position(|event| matches!(event.kind, EventKind::OutputPruned(_)))
        .expect("output.pruned");
    assert!(settled_at < pruned_at, "先结算包装节点，再 prune");

    // 从 journal 重开（等价重启）后 compact 到终态。
    drop(log);
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let mut env = Drive::new(&mut clock, &mut cache);
    let finished = compact_journal(&mut log, &doc, &plan, &mut set, &mut env).expect("compact");
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.output, Some(want_output), "恢复不能产生 Null 输出");
    assert!(finished.nodes[&format!("{wrapper}#2/big")].pruned);
}

#[test]
fn a_settled_and_pruned_map_recovers_without_null_outputs() {
    assert_settled_pruned_construct_recovers_without_null(
        map_with_big(&"M".repeat(BIG_CHARS)),
        "m",
        json!([{"item": 0}, {"item": 1}]),
    );
}

#[test]
fn a_settled_and_pruned_recursion_recovers_without_null_outputs() {
    assert_settled_pruned_construct_recovers_without_null(
        recursion_iterate_with_big(&"R".repeat(BIG_CHARS)),
        "rec",
        json!({"ok": true}),
    );
}

/// `on_exceed = compact` 在迭代内部自动压缩、不暂停：每次边界 compact 后继续，
/// 直到构造完成并按 `loop_items` 释放输出。
#[test]
fn on_exceed_compact_inside_iterations_finishes_without_pausing() {
    for (flow, wrapper) in [
        (map_with_big(&"c".repeat(BIG_CHARS)), "m"),
        (recursion_iterate_with_big(&"c".repeat(BIG_CHARS)), "rec"),
    ] {
        let (_dir, _store, mut log, mut clock, doc, plan) =
            iteration_setup(5, OnExceed::Compact, flow);
        let mut set = ProviderSet::new();
        let mut cache = CallCache::new();
        let mut env = Drive::new(&mut clock, &mut cache);

        let finished = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("run");
        assert_eq!(finished.status, RunStatus::Succeeded, "{wrapper}");
        assert_eq!(finished.journal_limit, None);
        assert_eq!(finished.nodes[wrapper].state, NodeState::Succeeded);
        assert!(finished.nodes[&format!("{wrapper}#1/big")].pruned);
        assert!(finished.nodes[&format!("{wrapper}#2/big")].pruned);
        // 自动 compact 不写暂停事件。
        assert!(
            !log.store()
                .read("r-1")
                .expect("journal")
                .events
                .iter()
                .any(|event| matches!(event.kind, EventKind::RunPaused(_))),
            "{wrapper} 不应 pause"
        );
    }
}
