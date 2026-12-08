//! 输出 blob 投影（#798）：阈值边界、恢复时读回完整值、缺失 blob 的 fail closed。
//!
//! 这些用例直接走引擎 API（不经过 daemon），阈值来自 `JournalConfig`，
//! 与生产同一条 `RunLog::append` 投影路径。

#![cfg(test)]

use std::cell::Cell;
use std::rc::Rc;

use serde_json::{json, Value};

use crate::flow::compile::{self, Plan};
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{drive, submit, Drive, EngineError};
use crate::flow::event::{BlobRef, RunQueued};
use crate::flow::journal::{JournalConfig, JournalStore};
use crate::flow::policy::{CallCache, Clock};
use crate::flow::provider::ProviderSet;
use crate::flow::run::{NodeState, PauseReason, RunStatus, RunView};
use crate::flow::runlog::{resolved_node_output, resolved_run_output, RunLog};
use crate::flow::validate;
use crate::platform::test_support::TempDir;

const AT: u64 = 1_700_000_000_000;
/// 比默认内联上限（8 KiB）大得多的一段文本。
const BIG_CHARS: usize = 16 * 1024;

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
    JournalConfig {
        limit: crate::flow::journal::JournalLimit {
            max_events: 0,
            max_bytes: 0,
            on_exceed: crate::flow::journal::OnExceed::Pause,
        },
        output_inline_bytes,
        ..JournalConfig::default()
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
    let mut env = Drive::new(&mut clock, &mut cache, AT);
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
    let mut env = Drive::new(&mut clock, &mut cache, AT);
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
    let mut env = Drive::new(&mut clock, &mut cache, AT);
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
    let mut env = Drive::new(&mut clock, &mut cache, AT);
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
    let mut env = Drive::new(&mut clock, &mut cache, AT);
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
