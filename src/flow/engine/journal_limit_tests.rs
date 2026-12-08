#![cfg(test)]
//! journal 上限边界（#800）：节点结算点 pause/fail，以及操作员 compact 后继续。
//!
//! 计数与判定在 store（`JournalWriter`）；这些用例只验证引擎把
//! `Boundary` 落成了什么事件、run 停在哪个状态，以及 compact 后能否接着跑。

use std::cell::Cell;
use std::rc::Rc;

use serde_json::json;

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
    let mut env = Drive::new(&mut clock, &mut cache, AT);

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
    let mut env = Drive::new(&mut clock, &mut cache, AT);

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
    let mut env = Drive::new(&mut clock, &mut cache, AT);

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
    let mut env = Drive::new(&mut clock, &mut cache, AT);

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
    let mut env = Drive::new(&mut clock, &mut cache, AT);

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
