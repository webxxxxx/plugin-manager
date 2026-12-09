//! 输出 blob 投影与保留策略（#798 / #801 / #816）：阈值边界、恢复时读回
//! 完整值、缺失 blob 的 fail closed，以及 loop 边界 / run 终态的 prune 与
//! blob 回收。map / recursion 帧的 prune 用例在
//! [`super::iteration_retention_tests`]（共享这里的夹具）。
//!
//! 这些用例直接走引擎 API（不经过 daemon），阈值来自 `JournalConfig`，
//! 与生产同一条 `RunLog::append` 投影路径。

#![cfg(test)]

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::rc::Rc;

use serde_json::{json, Value};

use crate::flow::compile::{self, Plan};
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{drive, recover, submit, Drive, EngineError, FlowCatalog};
use crate::flow::event::{BlobRef, EventKind, PruneScope, RecoveryAction, RunQueued};
use crate::flow::journal::{JournalConfig, JournalStore};
use crate::flow::policy::{CallCache, Clock};
use crate::flow::provider::ProviderSet;
use crate::flow::run::{NodeState, PauseReason, RunStatus, RunView};
use crate::flow::runlog::{resolved_node_output, resolved_run_output, RunLog};
use crate::flow::validate;
use crate::platform::settings::{LoopItems, RetentionSettings, StepOutput};
use crate::platform::test_support::TempDir;

const AT: u64 = 1_700_000_000_000;
/// 比默认内联上限（8 KiB）大得多的一段文本。
pub(super) const BIG_CHARS: usize = 16 * 1024;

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

fn config(output_inline_bytes: usize) -> JournalConfig {
    config_with(crate::flow::event::MAX_EVENT_BYTES, output_inline_bytes)
}

/// 单独指定单事件上限的配置（#798：两个上限互相独立）。
fn config_with(max_event_bytes: usize, output_inline_bytes: usize) -> JournalConfig {
    JournalConfig {
        max_event_bytes,
        limit: crate::flow::journal::JournalLimit {
            max_events: 0,
            max_bytes: 0,
            on_exceed: crate::flow::journal::OnExceed::Pause,
        },
        output_inline_bytes,
        ..JournalConfig::default()
    }
}

pub(super) fn doc(nodes: Value, edges: Value) -> (FlowDoc, Plan) {
    doc_named("demo", nodes, edges)
}

fn doc_named(id: &str, nodes: Value, edges: Value) -> (FlowDoc, Plan) {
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

pub(super) fn run_log(store: &JournalStore) -> RunLog {
    log_for(store, "r-1", "demo", None)
}

/// 任意 run id / flow / 输入开一条日志：子流用例要按引擎生成的 child id 建 run。
fn log_for(store: &JournalStore, run_id: &str, flow: &str, input: Option<Value>) -> RunLog {
    RunLog::create(
        store,
        run_id,
        RunQueued {
            flow: flow.into(),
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

/// `big` 产出大文本 → `ask` 人工闸门 → `echo` 在恢复后读回 `big` 的完整输出。
fn big_then_human(text: &str) -> (FlowDoc, Plan) {
    doc(
        json!([
            {"id": "big", "kind": "value", "out": {"text": text}},
            {
                "id": "ask",
                "kind": "human",
                "form": {"schema": {"type": "object", "properties": {}}}
            },
            {"id": "echo", "kind": "value", "out": {"text": {"$from": "/nodes/big/out/text"}}}
        ]),
        json!([{"from": "big", "to": "ask"}, {"from": "ask", "to": "echo"}]),
    )
}

fn drive_to_gate(log: &mut RunLog, doc: &FlowDoc, plan: &Plan) -> RunView {
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    let view = drive(log, doc, plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::WaitInput));
    view
}

/// 大输出在事件/视图里只有引用 + preview；重启后 submit 必须用完整值继续，
/// 下游 `echo` 拿到的不是 8 KiB preview。
#[test]
fn a_restart_seeds_the_full_blob_value_not_the_preview() {
    let text = "x".repeat(BIG_CHARS);
    let (doc, plan) = big_then_human(&text);
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config(8 * 1024));

    let mut log = run_log(&store);
    let paused = drive_to_gate(&mut log, &doc, &plan);
    let big = &paused.nodes["big"];
    assert_eq!(big.state, NodeState::Succeeded);
    assert!(big.output.is_none(), "超限输出不能内联进视图");
    let blob = big.blob.clone().expect("blob ref");
    assert!(blob.id.starts_with("sha256:"));
    assert!(blob.bytes > 8 * 1024);
    let preview = big.preview.as_deref().expect("preview");
    assert_eq!(preview.len(), 8 * 1024, "preview 只保留前 8 KiB");
    assert_eq!(
        resolved_node_output(&store, "r-1", big).expect("read back"),
        json!({"text": text})
    );

    // 重启恢复：视图从 journal 重放，blob 目录还在。
    let wait_id = paused.wait_id.clone().expect("wait id");
    drop(log);
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        &wait_id,
        json!({}),
    )
    .expect("submit");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["echo"].state, NodeState::Succeeded);
    assert_eq!(
        resolved_run_output(&store, &view).expect("run output"),
        json!({"text": text}),
        "恢复后的下游拿到完整值，不是 preview"
    );
}

/// blob 丢了不能退回 preview：恢复入口按 journal 损坏失败，run 不继续。
#[test]
fn a_missing_blob_fails_closed_instead_of_seeding_the_preview() {
    let text = "y".repeat(BIG_CHARS);
    let (doc, plan) = big_then_human(&text);
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config(8 * 1024));

    let mut log = run_log(&store);
    let paused = drive_to_gate(&mut log, &doc, &plan);
    let wait_id = paused.wait_id.clone().expect("wait id");
    let blob = paused.nodes["big"].blob.clone().expect("blob ref");
    let hex = blob.id.strip_prefix("sha256:").expect("sha256 ref");
    std::fs::remove_file(store.root().join("r-1").join("blobs").join(hex)).expect("remove blob");

    drop(log);
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    let error = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        &wait_id,
        json!({}),
    )
    .expect_err("missing blob");
    assert!(matches!(error, EngineError::Corrupt(_)), "{error:?}");
    // 失败发生在 seed：`ask` 已结算、`run.resumed` 已写，但下游 `echo` 没有派发。
    assert!(!log.view().status.is_terminal(), "run 没有被静默当作成功");
    assert!(!log.view().nodes.contains_key("echo"), "下游不应开始执行");
}

/// 阈值按「序列化后的字节数」算：刚好等于上限仍内联，超 1 字节转 blob。
#[test]
fn the_inline_limit_is_measured_on_the_serialized_value() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config(8 * 1024));
    // value 节点的 out 必须是对象映射：`{"text":"…"}` 的序列化长度是
    // 字符数 + 11（`{"text":` 8 字节 + 2 个引号 + `}`）。
    let at_limit = "a".repeat(8 * 1024 - 11);
    let over_limit = "b".repeat(8 * 1024 - 10);
    let (doc, plan) = doc(
        json!([
            {"id": "at", "kind": "value", "out": {"text": at_limit}},
            {"id": "over", "kind": "value", "out": {"text": over_limit}}
        ]),
        json!([{"from": "at", "to": "over"}]),
    );
    let mut log = run_log(&store);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);

    let at = &view.nodes["at"];
    assert!(at.blob.is_none(), "刚好到上限仍内联");
    assert_eq!(at.output, Some(json!({"text": at_limit})));
    let over = &view.nodes["over"];
    assert!(over.output.is_none(), "超 1 字节写 blob");
    let blob = over.blob.clone().expect("blob ref");
    assert_eq!(blob.bytes, 8 * 1024 + 1);
    assert_eq!(
        resolved_node_output(&store, "r-1", over).expect("read"),
        json!({"text": over_limit})
    );
}

/// `0` = 一律 blob：连很小的输出也不内联。
#[test]
fn a_zero_inline_limit_projects_every_output() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config(0));
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "value", "out": {"ok": true}}]),
        json!([]),
    );
    let mut log = run_log(&store);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    let blob = view.nodes["t"].blob.clone().expect("node blob");
    assert!(view.nodes["t"].output.is_none());
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["t"]).expect("node output"),
        json!({"ok": true})
    );
    let run_blob: BlobRef = view.blob.clone().expect("run blob");
    assert!(view.output.is_none());
    assert_eq!(
        resolved_run_output(&store, &view).expect("run output"),
        json!({"ok": true})
    );
    assert_eq!(run_blob.bytes, blob.bytes);
}

#[derive(Default)]
pub(super) struct Catalog {
    flows: BTreeMap<String, FlowDoc>,
}

impl FlowCatalog for Catalog {
    fn resolve(&self, flow: &str, _version: Option<&str>) -> Option<FlowDoc> {
        self.flows.get(flow).cloned()
    }
}

/// 每次调用现造一套 provider/clock/cache，等价于一次 `drive`/`submit`/`recover`
/// 入口；测试只关心 journal 与 blob 的读回。
pub(super) fn drive_with(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    catalog: Option<&Catalog>,
) -> RunView {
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
    action: RecoveryAction,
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

/// 这条 run 的 journal segment 里的每一行（不含换行），用来断言单事件上限。
fn event_lines(store: &JournalStore, run: &str) -> Vec<String> {
    let prefix = format!("{run}.journal.");
    let mut lines = Vec::new();
    for entry in fs::read_dir(store.root()).expect("journal root") {
        let path = entry.expect("dir entry").path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with(&prefix) && name.ends_with(".jsonl") {
            let text = fs::read_to_string(&path).expect("segment");
            lines.extend(text.lines().map(str::to_string));
        }
    }
    lines
}

fn remove_blob_file(store: &JournalStore, run: &str, blob: &BlobRef) {
    let hex = blob.id.strip_prefix("sha256:").expect("sha256 ref");
    fs::remove_file(store.root().join(run).join("blobs").join(hex)).expect("remove blob");
}

fn human_node() -> Value {
    json!({
        "id": "ask",
        "kind": "human",
        "form": {"schema": {"type": "object", "properties": {}}}
    })
}

/// 单事件上限 1 KiB、内联阈值 64 KiB：投影必须按真实事件大小退回 blob，
/// preview 也随事件上限收缩；每条落盘事件都不能超过 1 KiB。
#[test]
fn a_small_event_limit_forces_blob_and_shrinks_preview() {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config_with(1024, 64 * 1024));
    let text = "e".repeat(4 * 1024);
    let (doc, plan) = doc(
        json!([
            {"id": "small", "kind": "value", "out": {"ok": true}},
            {"id": "big", "kind": "value", "out": {"text": text}}
        ]),
        json!([{"from": "small", "to": "big"}]),
    );
    let mut log = run_log(&store);
    let view = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.nodes["small"].blob.is_none(), "装得下的小输出仍然内联");
    let big = &view.nodes["big"];
    assert!(big.output.is_none(), "4 KiB 输出超过 1 KiB 事件上限");
    assert!(big.blob.is_some(), "超限输出必须写 blob");
    let preview = big.preview.as_deref().expect("preview");
    assert!(
        preview.len() < 8 * 1024,
        "preview 必须按事件上限收缩，得到 {} 字节",
        preview.len()
    );
    assert_eq!(
        resolved_node_output(&store, "r-1", big).expect("read back"),
        json!({"text": text})
    );
    for line in event_lines(&store, "r-1") {
        assert!(
            line.len() <= 1024,
            "事件 {} 字节，超过 1 KiB 上限",
            line.len()
        );
    }
}

/// 事件上限与内联阈值都是 64 KiB：序列化刚好到阈值的输出仍装不进事件信封，
/// 必须改走 blob；装得下的小输出继续内联。
#[test]
fn an_inline_candidate_that_would_overflow_the_event_limit_becomes_a_blob() {
    let dir = TempDir::new();
    let limit = 64 * 1024;
    let store = JournalStore::new(&dir.0, config_with(limit, limit));
    // value 的 out 序列化长度 = 字符数 + `{"text":` 8 + 2 个引号 + `}`。
    let text = "f".repeat(limit - 11);
    let (doc, plan) = doc(
        json!([
            {"id": "small", "kind": "value", "out": {"ok": true}},
            {"id": "big", "kind": "value", "out": {"text": text}}
        ]),
        json!([{"from": "small", "to": "big"}]),
    );
    let mut log = run_log(&store);
    let view = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(
        view.nodes["small"].output.is_some(),
        "装得下的小输出仍然内联"
    );
    let big = &view.nodes["big"];
    assert!(
        big.output.is_none(),
        "内联事件会超过单事件上限，必须退回 blob"
    );
    assert!(view.nodes["big"].blob.is_some());
    assert_eq!(
        resolved_node_output(&store, "r-1", big).expect("read back"),
        json!({"text": text})
    );
    for line in event_lines(&store, "r-1") {
        assert!(line.len() <= limit, "事件 {} 字节超过上限", line.len());
    }
}

/// human 的 `out` 映射读 `/nodes/<id>/out`：大输出在视图里只有 blob，
/// 求值前必须从 blob 读回完整值（scope.rs 的路径）。
#[test]
fn a_human_output_mapping_reads_the_full_blob_value() {
    let text = "h".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        json!([
            {"id": "big", "kind": "value", "out": {"text": text}},
            {
                "id": "ask",
                "kind": "human",
                "form": {"schema": {"type": "object", "properties": {}}},
                "out": {"text": {"$from": "/nodes/big/out/text"}}
            },
            {"id": "echo", "kind": "value", "out": {"text": {"$from": "/nodes/ask/out/text"}}}
        ]),
        json!([{"from": "big", "to": "ask"}, {"from": "ask", "to": "echo"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config(8 * 1024));
    let mut log = run_log(&store);
    let paused = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    let wait_id = paused.wait_id.clone().expect("wait id");
    drop(log);
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let view = submit_with(&mut log, &doc, &plan, None, &wait_id, json!({}));
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["ask"]).expect("ask output"),
        json!({"text": text}),
        "human 映射必须读到 big 的完整值"
    );
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["echo"]).expect("echo output"),
        json!({"text": text})
    );
}

/// region `map` 帧里的已结算节点在重启后从 blob 读回完整值。
#[test]
fn a_region_frame_restart_reads_the_full_blob_value() {
    let text = "r".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {
                "nodes": [
                    {"id": "big", "kind": "value", "out": {"text": text}},
                    human_node(),
                    {"id": "echo", "kind": "value",
                     "out": {"text": {"$from": "/nodes/big/out/text"}}}
                ],
                "edges": [
                    {"from": "big", "to": "ask"},
                    {"from": "ask", "to": "echo"}
                ]
            }
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    // 本用例只验 blob seed：#816 起 map 也会在边界按 `loop_items` 释放 item
    // 输出，这里用 `all` 让帧输出留到断言之后。
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::All, StepOutput::Keep)),
    );
    let mut log = log_for(&store, "r-1", "demo", Some(json!({"items": [0]})));
    let paused = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("m#1/ask"));
    let wait_id = paused.wait_id.clone().expect("wait id");
    drop(log);
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let view = submit_with(&mut log, &doc, &plan, None, &wait_id, json!({}));
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["m#1/echo"]).expect("frame echo"),
        json!({"text": text}),
        "帧内 seed 必须读回 big 的完整值"
    );
}

/// recursion `iterate` 帧里的已结算节点在重启后从 blob 读回完整值。
#[test]
fn a_recursion_frame_restart_reads_the_full_blob_value() {
    let text = "c".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        json!([{
            "id": "rec",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"n": 0},
            "until": {"$ge": [{"$from": "/frame/input/n"}, 0]},
            "max": 3,
            "body": {
                "nodes": [
                    {"id": "big", "kind": "value", "out": {"text": text}},
                    human_node(),
                    {"id": "echo", "kind": "value",
                     "out": {"text": {"$from": "/nodes/big/out/text"}}}
                ],
                "edges": [
                    {"from": "big", "to": "ask"},
                    {"from": "ask", "to": "echo"}
                ]
            }
        }]),
        json!([{"from": "rec", "to": "rec"}]),
    );
    let dir = TempDir::new();
    // 同 map 用例：`all` 让帧输出在断言时仍可读（#816 起 recursion 帧到边界
    // 也会按 `loop_items` 释放）。
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::All, StepOutput::Keep)),
    );
    let mut log = run_log(&store);
    let paused = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("rec#1/ask"));
    let wait_id = paused.wait_id.clone().expect("wait id");
    drop(log);
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let view = submit_with(&mut log, &doc, &plan, None, &wait_id, json!({}));
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["rec#1/echo"]).expect("frame echo"),
        json!({"text": text}),
        "recursion 帧 seed 必须读回完整值"
    );
}

/// recursion `recurse` 帧里的已结算节点在重启后同样从 blob 读回完整值。
#[test]
fn a_recurse_frame_restart_reads_the_full_blob_value() {
    let text = "u".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        json!([{
            "id": "rec",
            "kind": "recursion",
            "mode": "recurse",
            "in": {"n": 1},
            "base": {"$le": [{"$from": "/frame/input/n"}, 0]},
            "base_out": {"$from": "/frame/input/n"},
            "next": {"n": {"$sub": [{"$from": "/frame/input/n"}, 1]}},
            "combine": {"$add": [{"$from": "/frame/input/n"}, {"$from": "/child/out"}]},
            "measure": {"$from": "/frame/input/n"},
            "max_depth": 4,
            "max_calls": 10,
            "body": {
                "nodes": [
                    {"id": "big", "kind": "value", "out": {"text": text}},
                    human_node(),
                    {"id": "echo", "kind": "value",
                     "out": {"text": {"$from": "/nodes/big/out/text"}}}
                ],
                "edges": [
                    {"from": "big", "to": "ask"},
                    {"from": "ask", "to": "echo"}
                ]
            }
        }]),
        json!([{"from": "rec", "to": "rec"}]),
    );
    let dir = TempDir::new();
    // `all` 让帧输出在断言时仍可读（#816 起 recursion 帧到边界会按保留策略释放）。
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::All, StepOutput::Keep)),
    );
    let mut log = run_log(&store);
    let paused = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("rec#0/ask"));
    let wait_id = paused.wait_id.clone().expect("wait id");
    drop(log);
    let mut log = RunLog::open(&store, "r-1").expect("reopen");
    let view = submit_with(&mut log, &doc, &plan, None, &wait_id, json!({}));
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["rec#0/echo"]).expect("frame echo"),
        json!({"text": text}),
        "recurse 帧 seed 必须读回完整值"
    );
}

/// 子流正常终态：child 的 run 输出是 blob，父节点仍拿到完整 reply。
#[test]
fn a_subflow_reply_is_read_back_from_the_child_blob() {
    let text = "b".repeat(BIG_CHARS);
    let (child, _) = doc_named(
        "child",
        json!([{"id": "big", "kind": "value", "out": {"text": text}}]),
        json!([]),
    );
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child);
    let (parent, plan) = doc(
        json!([{
            "id": "s",
            "kind": "subflow",
            "flow": "child",
            "out": {"text": {"$from": "/reply/text"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config(8 * 1024));
    let mut log = run_log(&store);
    let view = drive_with(&mut log, &parent, &plan, Some(&catalog));
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["s"]).expect("parent node output"),
        json!({"text": text}),
        "父节点拿到完整 reply，不是 preview"
    );
    let child_view = crate::flow::runlog::replay(&store, "r-1.s.1.child").expect("child journal");
    assert!(child_view.blob.is_some(), "子 run 输出应投影成 blob");
    assert_eq!(
        resolved_run_output(&store, &child_view).expect("child reply"),
        json!({"text": text}),
        "blob 里应为完整 reply，不是 preview"
    );
}

/// 子 run 已终态但 reply blob 被删：父 run 落 `paused(interrupted)` 等
/// `flow.recover`（ADR-0055 §5），而不是 `journal_corrupt` 直接失败。
#[test]
fn a_missing_subflow_reply_pauses_the_parent_for_recovery() {
    let text = "g".repeat(BIG_CHARS);
    let (child, child_plan) = doc_named(
        "child",
        json!([
            human_node(),
            {"id": "big", "kind": "value", "out": {"text": text}},
            {"id": "echo", "kind": "value",
             "out": {"text": {"$from": "/nodes/big/out/text"}}}
        ]),
        json!([
            {"from": "ask", "to": "big"},
            {"from": "big", "to": "echo"}
        ]),
    );
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child.clone());
    let (parent, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "child"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config(8 * 1024));
    let mut log = run_log(&store);
    let paused = drive_with(&mut log, &parent, &plan, Some(&catalog));
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    let child_id = "r-1.s.1.child".to_string();
    assert_eq!(paused.child_run.as_deref(), Some(child_id.as_str()));
    drop(log);

    // 绕开父 run 直接把 child 推进到终态；child 的 run 输出写成了 blob。
    let child_wait = {
        let child_log = RunLog::open(&store, &child_id).expect("child log");
        child_log.view().wait_id.clone().expect("child wait id")
    };
    let mut child_log = RunLog::open(&store, &child_id).expect("child log");
    let child_view = submit_with(
        &mut child_log,
        &child,
        &child_plan,
        None,
        &child_wait,
        json!({}),
    );
    assert_eq!(child_view.status, RunStatus::Succeeded);
    let reply = child_view.blob.clone().expect("child run output blob");
    drop(child_log);
    remove_blob_file(&store, &child_id, &reply);

    // 重启父 run：child 已终态，reply 读不回 → 父暂停等裁决。
    let mut log = RunLog::open(&store, "r-1").expect("reopen parent");
    let paused = drive_with(&mut log, &parent, &plan, Some(&catalog));
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::Interrupted));
    assert_eq!(paused.pause_node.as_deref(), Some("s"));
    assert!(
        paused.child_run.is_none(),
        "暂停原因是 reply 读不回，不是停在子 run 里，不应设置 child_run"
    );

    // ADR-0055 §6：父 step 已经绑定过 child，retry 返回 conflict，不能再开
    // 一条新 child；只允许 fail / success 裁决。
    assert!(paused.children.contains_key("s"), "{:?}", paused.children);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&catalog);
    let error = recover(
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
    .expect_err("retry conflict");
    match error {
        EngineError::Rejected(rejected) => assert_eq!(rejected.class, "conflict"),
        other => panic!("unexpected: {other:?}"),
    }

    // success 用操作员输出直接结算父节点；旧 child 保持原终态。
    let view = recover_with(
        &mut log,
        &parent,
        &plan,
        Some(&catalog),
        "s",
        RecoveryAction::Success,
        Some(json!({"text": text})),
    );
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.output.is_none(), "大输出按 blob 投影");
    assert_eq!(
        resolved_run_output(&store, &view).expect("run output"),
        json!({"text": text})
    );
    assert_eq!(view.nodes["s"].attempts, 1);
    let old_child = crate::flow::runlog::replay(&store, &child_id).expect("old child");
    assert_eq!(
        old_child.status,
        RunStatus::Succeeded,
        "旧 child 不会被改写"
    );
}

// ---- 输出保留与 prune（#801） ---------------------------------------------

pub(super) fn retention_config(
    output_inline_bytes: usize,
    retention: RetentionSettings,
) -> JournalConfig {
    let mut config = config(output_inline_bytes);
    config.retention = retention;
    config
}

pub(super) fn policy(loop_items: LoopItems, step_output: StepOutput) -> RetentionSettings {
    RetentionSettings {
        enabled: true,
        loop_items,
        step_output,
    }
}

/// journal 里全部 prune 事件，按写入顺序。
pub(super) fn prune_events(
    store: &JournalStore,
    run: &str,
) -> Vec<crate::flow::event::OutputPruned> {
    store
        .read(run)
        .expect("read journal")
        .events
        .into_iter()
        .filter_map(|event| match event.kind {
            EventKind::OutputPruned(pruned) => Some(pruned),
            _ => None,
        })
        .collect()
}

pub(super) fn blob_files(store: &JournalStore, run: &str) -> Vec<String> {
    let dir = store.root().join(run).join("blobs");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .collect()
}

/// 两轮 loop：`big` 每轮输出同一份大文本；第 2 轮还有一个被 `on_error:
/// continue` 容忍的失败节点（值节点求值失败）。`until` 在第 2 轮开始时成立，
/// 所以成功结算两轮后停。
fn loop_with_failure(text: &str) -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "loop",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 1]},
            "max": 3,
            "body": {
                "nodes": [
                    {"id": "start", "kind": "value", "out": {"ok": true}},
                    {"id": "big", "kind": "value", "out": {"text": text}},
                    {
                        "id": "bad",
                        "kind": "value",
                        "on_error": "continue",
                        "out": {"$add": ["不是数字", 1]}
                    }
                ],
                "edges": [{
                    "from": "start",
                    "to": "bad",
                    "when": {"$ge": [{"$from": "/state/n"}, 1]}
                }]
            },
            "next": {"n": {"$add": [{"$from": "/state/n"}, 1]}}
        }]),
        json!([]),
    )
}

/// `loop_items = none`：成功 loop 的每一轮 item 输出都释放，blob 文件被 GC 删掉；
/// 包装节点（loop 自己）仍按 step_output 处理，不在这里 prune。
#[test]
fn loop_items_none_releases_every_item_output() {
    let text = "n".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        json!([{
            "id": "loop",
            "kind": "region",
            "mode": "loop",
            "state": {"n": 0},
            "until": {"$ge": [{"$from": "/state/n"}, 1]},
            "max": 3,
            "body": {
                "nodes": [
                    {"id": "big", "kind": "value", "out": {"text": text}},
                    {"id": "inc", "kind": "value",
                     "out": {"n": {"$add": [{"$from": "/state/n"}, 1]}}}
                ],
                "edges": []
            },
            "next": {"n": {"$from": "/nodes/inc/out/n"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::None, StepOutput::Keep)),
    );
    let mut log = run_log(&store);
    let view = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(view.status, RunStatus::Succeeded);

    for round in 1..=2 {
        let node = &view.nodes[&format!("loop#{round}/big")];
        assert!(node.pruned, "第 {round} 轮 big 应被 prune");
        assert!(node.blob.is_none(), "pruned 节点不能再带 blob 引用");
        assert_eq!(
            node.preview.as_deref().map(str::len),
            Some(8 * 1024),
            "preview 保留（v1 口径）"
        );
        assert!(
            !view.nodes[&format!("loop#{round}/inc")].pruned,
            "没有 blob 的小输出不写 prune 事件"
        );
    }
    assert!(view.pruned, "RunView 暴露 pruned");
    assert!(!view.nodes["loop"].pruned, "loop 包装节点留给 step_output");
    assert!(
        blob_files(&store, "r-1").is_empty(),
        "两个 item 的唯一 blob 已回收"
    );

    let events = prune_events(&store, "r-1");
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0].scope, PruneScope::LoopItem);
    assert_eq!(events[0].item, Some(1));
    assert_eq!(events[0].node, "loop#1/big");
    assert_eq!(events[0].reason, "loop_items");
    assert!(events[0]
        .blob
        .as_ref()
        .is_some_and(|blob| blob.bytes > 8 * 1024));
    assert_eq!(events[1].item, Some(2));
}

/// `loop_items = failed`：有失败节点的 item 保留输出；成功 item 释放。
/// 两轮 `big` 的内容相同（同一 digest），第 2 轮仍引用它，GC 不能误删。
#[test]
fn loop_items_failed_keeps_the_failed_round_and_never_deletes_a_shared_digest() {
    let text = "f".repeat(BIG_CHARS);
    let (doc, plan) = loop_with_failure(&text);
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::Failed, StepOutput::Keep)),
    );
    let mut log = run_log(&store);
    let view = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.nodes["loop#2/bad"].state == NodeState::Failed);
    assert!(
        view.nodes["loop#1/big"].pruned && view.nodes["loop#1/big"].blob.is_none(),
        "第 1 轮没有失败节点，failed 策略下它应被释放"
    );
    assert!(
        !view.nodes["loop#2/big"].pruned && view.nodes["loop#2/big"].blob.is_some(),
        "第 2 轮有失败节点，big 的输出必须保留"
    );
    let kept = view.nodes["loop#2/big"].blob.clone().expect("kept blob");
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["loop#2/big"]).expect("read kept"),
        json!({"text": text})
    );
    assert_eq!(
        blob_files(&store, "r-1"),
        vec![kept.id.strip_prefix("sha256:").expect("hex").to_string()],
        "同一 digest 还被第 2 轮引用，文件必须保留"
    );
    let events = prune_events(&store, "r-1");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].node, "loop#1/big");
    assert_eq!(events[0].item, Some(1));
}

/// `flow_retention = off`：loop 与终态策略都不生效，不写 prune、不删 blob。
#[test]
fn retention_off_keeps_every_output() {
    let text = "o".repeat(BIG_CHARS);
    let (doc, plan) = loop_with_failure(&text);
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(
            8 * 1024,
            RetentionSettings {
                enabled: false,
                loop_items: LoopItems::None,
                step_output: StepOutput::Drop,
            },
        ),
    );
    let mut log = run_log(&store);
    let view = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(!view.pruned);
    assert!(view.nodes.values().all(|node| !node.pruned));
    assert!(
        view.nodes["loop#1/big"].blob.is_some() && view.nodes["loop#2/big"].blob.is_some(),
        "总开关 off 时两个 item 的输出都保留"
    );
    assert_eq!(blob_files(&store, "r-1").len(), 1, "同内容只有一份文件");
    assert!(prune_events(&store, "r-1").is_empty());
}

/// run 终态 `step_output = drop`：node blob 删除并写 `scope = step` 的
/// `output.pruned`；run 最终输出（这里内联）不受影响。
#[test]
fn step_output_drop_releases_node_blobs_at_the_terminal_state() {
    let text = "d".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        json!([
            {"id": "big", "kind": "value", "out": {"text": text}},
            {"id": "reply", "kind": "value", "out": {"done": true}}
        ]),
        json!([{"from": "big", "to": "reply"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::All, StepOutput::Drop)),
    );
    let mut log = run_log(&store);
    let view = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(
        view.output,
        Some(json!({"done": true})),
        "run 输出仍是完整值"
    );
    let big = &view.nodes["big"];
    assert!(big.pruned && big.blob.is_none() && big.preview.is_some());
    assert!(!view.nodes["reply"].pruned, "内联输出没有 blob，无需 prune");
    assert!(view.pruned);
    assert!(blob_files(&store, "r-1").is_empty(), "node blob 应被回收");
    let events = prune_events(&store, "r-1");
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].scope, PruneScope::Step);
    assert_eq!(events[0].reason, "step_output");
    assert_eq!(events[0].node, "big");
    assert!(events[0].item.is_none());
}

/// run 最终输出与 node 输出内容相同（同一 digest）：终态 prune 只摘掉 node
/// 的引用，run 输出的 owner 还在，文件不能删。
#[test]
fn the_run_output_keeps_a_digest_that_a_pruned_node_also_referenced() {
    let text = "s".repeat(BIG_CHARS);
    let (doc, plan) = doc(
        json!([{"id": "big", "kind": "value", "out": {"text": text}}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::All, StepOutput::Drop)),
    );
    let mut log = run_log(&store);
    let view = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert!(view.nodes["big"].pruned, "node 输出引用被清掉");
    assert!(view.blob.is_some(), "run 输出仍是 blob");
    assert_eq!(
        resolved_run_output(&store, &view).expect("run output"),
        json!({"text": text})
    );
    assert_eq!(
        blob_files(&store, "r-1").len(),
        1,
        "run 输出与 node 同 digest"
    );
    assert_eq!(prune_events(&store, "r-1").len(), 1);
}
