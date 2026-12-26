#![cfg(test)]
//! 票 06：`on_pause` 回调、`/run_id`、per-run 事件信箱与 signal 等待超时。

use serde_json::{json, Value};

use super::pause_tests::{bindings, config, doc as make_doc, run_log, FakeClock, AT};
use crate::flow::compile::{self, Plan};
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{drive, signal_event, Drive, EngineError};
use crate::flow::journal::JournalStore;
use crate::flow::policy::CallCache;
use crate::flow::provider::stub::{decl, ScriptedProvider};
use crate::flow::provider::{CallError, ProviderDecl, ProviderSet};
use crate::flow::run::{NodeState, PauseReason, RunStatus};
use crate::flow::runlog::RunLog;
use crate::flow::validate;
use crate::platform::test_support::TempDir;

fn hook_decl() -> ProviderDecl {
    decl("test:hook", "hook@1", crate::flow::doc::Effect::Write, true, false)
}

fn flow_with_bindings(nodes: Value, edges: Value, hook: bool) -> (FlowDoc, Plan) {
    let mut value = json!({
        "ir": "flow/2.0",
        "id": "demo",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": nodes, "edges": edges}
    });
    if hook {
        value["bindings"] = json!({"hook@1": {"provider": "test:hook"}});
    }
    let doc = validate::parse(value).expect("doc");
    let plan = compile::compile(&doc).expect("plan");
    (doc, plan)
}

fn run_log_with(store: &JournalStore, hook: bool) -> RunLog {
    let bindings = hook.then(|| bindings(&[("hook@1", "test:hook")]));
    run_log(store, bindings)
}

/// 每次新建独立 journal 目录（run_id 固定 r-1，避免同目录重复创建）。
fn fresh_log(hook: bool) -> (TempDir, RunLog) {
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let log = run_log_with(&store, hook);
    (dir, log)
}

#[test]
fn on_pause_is_invoked_once_after_pause_commit_and_failure_is_swallowed() {
    let (doc, plan) = flow_with_bindings(
        json!([
            {
                "id": "ask",
                "kind": "human",
                "form": {"schema": {"type": "object", "properties": {}}},
                "display": {"r": {"$from": "/run_id"}},
                "on_pause": {"uses": "hook@1", "in": {"stage": "req"}}
            }
        ]),
        json!([]),
        true,
    );
    let (_dir, mut log) = fresh_log(true);
    let provider = ScriptedProvider::replying(hook_decl(), json!({"ok": true}));
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::WaitInput));
    let recorded = calls.borrow().clone();
    assert_eq!(recorded.len(), 1, "on_pause 只调用一次");
    let payload = &recorded[0];
    assert_eq!(payload["run_id"], json!("r-1"));
    assert_eq!(payload["wait_id"], json!("ask#1"));
    assert_eq!(payload["node"], json!("ask"));
    assert_eq!(payload["attempt"], json!(1));
    assert_eq!(payload["resume_action"], json!("submit"));
    assert_eq!(payload["display"], json!({"r": "r-1"}));
    assert_eq!(payload["stage"], json!("req"));

    // 回调失败只记日志，不重试、不影响暂停。
    let (doc2, plan2) = flow_with_bindings(
        json!([{
            "id": "ask",
            "kind": "human",
            "form": {"schema": {"type": "object", "properties": {}}},
            "on_pause": {"uses": "hook@1", "in": {}}
        }]),
        json!([]),
        true,
    );
    let (_dir2, mut log2) = fresh_log(true);
    let failing = ScriptedProvider::new(
        hook_decl(),
        vec![Err(CallError::never("boom", "hook 失败"))],
    );
    let failed_calls = failing.calls();
    let mut set2 = ProviderSet::new();
    set2.insert(failing);
    let mut env2 = Drive::new(&mut clock, &mut cache);
    let view2 = drive(&mut log2, &doc2, &plan2, &mut set2, &mut env2).expect("pause");
    assert_eq!(view2.status, RunStatus::Paused);
    assert_eq!(failed_calls.borrow().len(), 1, "失败不重试");
}

#[test]
fn wait_signal_on_pause_carries_signal_context_and_skips_callback_when_event_is_early() {
    let node = json!({
        "id": "w",
        "kind": "wait",
        "for": {"signal": "go"},
        "on_pause": {"uses": "hook@1", "in": {"stage": "proto"}}
    });
    let (doc, plan) = flow_with_bindings(json!([node]), json!([]), true);
    let (_dir, mut log) = fresh_log(true);
    let provider = ScriptedProvider::replying(hook_decl(), json!({"ok": true}));
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.pause_reason, Some(PauseReason::Wait));
    let recorded = calls.borrow().clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["resume_action"], json!("signal"));
    assert_eq!(recorded[0]["node"], json!("w"));
    assert_eq!(recorded[0]["stage"], json!("proto"));

    // 早到事件：不暂停、不调用 on_pause。
    let (_dir2, mut early) = fresh_log(true);
    let provider2 = ScriptedProvider::replying(hook_decl(), json!({"ok": true}));
    let early_calls = provider2.calls();
    let mut set2 = ProviderSet::new();
    set2.insert(provider2);
    let mut env2 = Drive::new(&mut clock, &mut cache);
    let queued = signal_event(
        &mut early,
        &doc,
        &plan,
        &mut set2,
        &mut env2,
        "go",
        Some("k1"),
        Some(json!({"ok": true})),
    )
    .expect("queue");
    assert_eq!(queued.mailbox.len(), 1);
    let view = drive(&mut early, &doc, &plan, &mut set2, &mut env2).expect("terminal");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["w"].state, NodeState::Succeeded);
    assert_eq!(view.nodes["w"].output, Some(json!({"ok": true})));
    assert_eq!(view.mailbox.len(), 0);
    assert_eq!(early_calls.borrow().len(), 0);
}

#[test]
fn mailbox_is_fifo_deduplicates_keys_and_rejects_when_full() {
    let two_waits = json!([
        {"id": "w1", "kind": "wait", "for": {"signal": "go"}},
        {"id": "w2", "kind": "wait", "for": {"signal": "go"}}
    ]);
    let (doc, plan) = make_doc(two_waits, json!([{"from": "w1", "to": "w2"}]));
    let (_dir_fifo, mut log) = fresh_log(false);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    for payload in [json!(1), json!(2)] {
        signal_event(
            &mut log,
            &doc,
            &plan,
            &mut set,
            &mut env,
            "go",
            None,
            Some(payload),
        )
        .expect("queue");
    }
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("terminal");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["w1"].output, Some(json!(1)));
    assert_eq!(view.nodes["w2"].output, Some(json!(2)));

    // key 去重：重复 key 不新增事件。
    let (doc, plan) = make_doc(
        json!([{"id": "w", "kind": "wait", "for": {"signal": "go"}}]),
        json!([]),
    );
    let (_dir_key, mut log) = fresh_log(false);
    let first = signal_event(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "go",
        Some("dup"),
        Some(json!(1)),
    )
    .expect("first");
    assert_eq!(first.mailbox.len(), 1);
    let second = signal_event(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "go",
        Some("dup"),
        Some(json!(2)),
    )
    .expect("duplicate");
    assert_eq!(second.mailbox.len(), 1);
    assert_eq!(second.nodes.len(), 0, "重复投递不改变运行图");

    // 容量上限：满后明确 mailbox_full（不丢旧事件）。
    let (_dir_cap, mut log) = fresh_log(false);
    for index in 0..crate::flow::event::MAILBOX_CAPACITY {
        signal_event(
            &mut log,
            &doc,
            &plan,
            &mut set,
            &mut env,
            "go",
            None,
            Some(json!(index)),
        )
        .expect("fill");
    }
    let error = signal_event(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "go",
        None,
        Some(json!("overflow")),
    )
    .expect_err("mailbox full");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, "mailbox_full"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn signal_wait_timeout_fails_the_node_and_run_id_expression_reads_root() {
    let (doc, plan) = make_doc(
        json!([{
            "id": "w",
            "kind": "wait",
            "for": {"signal": "never"},
            "timeout_secs": 1
        }]),
        json!([]),
    );
    let (_dir_timeout, mut log) = fresh_log(false);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    let paused = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(paused.deadline_ms, Some(AT + 1_000));
    env.clock.sleep(1_000);
    let failed = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("timeout drive");
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(failed.nodes["w"].state, NodeState::Failed);
    assert_eq!(
        failed.nodes["w"].error.as_ref().expect("error").class,
        "timeout"
    );

    // /run_id 根表达式。
    let (doc, plan) = make_doc(
        json!([{"id": "v", "kind": "value", "out": {"id": {"$from": "/run_id"}}}]),
        json!([]),
    );
    let (_dir_runid, mut log) = fresh_log(false);
    let mut env = Drive::new(&mut clock, &mut cache);
    let done = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("run");
    assert_eq!(done.status, RunStatus::Succeeded);
    assert_eq!(done.output, Some(json!({"id": "r-1"})));
}

#[test]
fn on_pause_is_rejected_on_duration_wait_and_missing_bindings_fail_validation() {
    let invalid = json!({
        "ir": "flow/2.0", "id": "bad", "version": "1.0.0", "contract": {}, "interface": {},
        "graph": {"nodes": [{
            "id": "w", "kind": "wait", "for": {"duration_ms": 10},
            "on_pause": {"uses": "hook@1", "in": {}}
        }], "edges": []}
    });
    let issues = validate::parse(invalid).expect_err("duration wait cannot on_pause");
    assert!(issues
        .iter()
        .any(|issue| issue.code == "flow.wait.on_pause"));
    let missing = json!({
        "ir": "flow/2.0", "id": "fixed", "version": "1.0.0", "contract": {}, "interface": {},
        "bindings": {},
        "graph": {"nodes": [{
            "id": "ask", "kind": "human",
            "form": {"schema": {"type": "object", "properties": {}}},
            "on_pause": {"uses": "hook@1", "in": {}}
        }], "edges": []}
    });
    let issues = validate::parse(missing).expect_err("fixed bindings must cover on_pause uses");
    assert!(issues.iter().any(|issue| issue.code == "flow.bindings"));
}

#[test]
fn queued_mailbox_event_survives_reopen_and_is_consumed_after_restart() {
    let (doc, plan) = make_doc(
        json!([{"id": "w", "kind": "wait", "for": {"signal": "go"}}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    signal_event(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "go",
        Some("restart"),
        Some(json!({"after": "restart"})),
    )
    .expect("queue");
    drop(log);

    let mut reopened = RunLog::open(&store, "r-1").expect("reopen");
    assert_eq!(reopened.view().mailbox.len(), 1);
    assert!(reopened.view().signal_keys.contains("restart"));
    let view = drive(&mut reopened, &doc, &plan, &mut set, &mut env).expect("terminal");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["w"].output, Some(json!({"after": "restart"})));
    assert!(view.mailbox.is_empty());
}

#[test]
fn sample_on_pause_flow_validates_and_keeps_fixed_bindings() {
    let value: Value =
        serde_json::from_str(include_str!("../../../samples/flows/on-pause.flow.json"))
            .expect("sample json");
    validate::parse(value).expect("sample flow validates");
}
