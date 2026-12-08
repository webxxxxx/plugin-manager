#![cfg(test)]
//! P3（#725）：human / wait / gate 暂停、幂等提交、崩溃恢复与取消。

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{json, Value};

use crate::flow::binding::ResolvedBinding;
use crate::flow::compile::{self, Plan};
use crate::flow::doc::{Effect, FlowDoc};
use crate::flow::engine::{
    approve, cancel, drive, recover, signal, submit, Cancel, Drive, EngineError, FlowCatalog,
};
use crate::flow::event::{
    EventKind, NodeStarted, NodeSucceeded, RecoveryAction, RunBound, RunQueued,
};
use crate::flow::journal::{FsyncMode, JournalConfig, JournalLimit, JournalStore, OnExceed};
use crate::flow::policy::{CallCache, Clock};
use crate::flow::provider::stub::{decl, ScriptedProvider};
use crate::flow::provider::{CallContext, CallError, Provider, ProviderDecl, ProviderSet};
use crate::flow::run::{NodeState, PauseReason, RunStatus, RunView};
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

fn done() -> Value {
    json!({"id": "done", "kind": "value", "out": {"ask": {"$from": "/nodes/ask/out"}}})
}

#[test]
fn a_human_node_pauses_until_a_valid_submission() {
    let (doc, plan) = doc(
        json!([human(None, None, "fail"), done()]),
        json!([{"from": "ask", "to": "done"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(view.pause_node.as_deref(), Some("ask"));
    assert_eq!(view.wait_id.as_deref(), Some("ask#1"));
    assert!(view.form.is_some());
    assert_eq!(view.nodes["ask"].state, NodeState::Started);

    let error = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "ask#1",
        json!({"ok": "yes"}),
    )
    .expect_err("bad form");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, "invalid_input"),
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(log.view().status, RunStatus::Paused);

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
    assert_eq!(view.nodes["ask"].output, Some(json!({"ok": true})));
    assert_eq!(view.output, Some(json!({"ask": {"ok": true}})));
}

#[test]
fn a_duplicate_submission_does_not_execute_twice() {
    let (doc, plan) = doc(
        json!([human(None, None, "fail"), done()]),
        json!([{"from": "ask", "to": "done"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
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
    let seq = view.last_seq;

    let again = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "ask#1",
        json!({"ok": false}),
    )
    .expect("duplicate");
    assert_eq!(again.status, RunStatus::Succeeded);
    assert_eq!(again.last_seq, seq);
    assert_eq!(again.nodes["ask"].attempts, 1);
}

#[test]
fn an_unknown_wait_id_is_rejected() {
    let (doc, plan) = doc(json!([human(None, None, "fail")]), json!([]));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    let error = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "ask#9",
        json!({"ok": true}),
    )
    .expect_err("stale");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, "stale_wait"),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn human_output_mapping_reads_reply_scope() {
    let (doc, plan) = doc(
        json!([
            human(Some(json!({"who": {"$from": "/reply/name"}})), None, "fail"),
            done()
        ]),
        json!([{"from": "ask", "to": "done"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "ask#1",
        json!({"ok": true, "name": "ada"}),
    )
    .expect("submit");
    assert_eq!(view.nodes["ask"].output, Some(json!({"who": "ada"})));
}

fn timeout_doc(on_timeout: &str) -> (FlowDoc, Plan) {
    doc(json!([human(None, Some(10), on_timeout)]), json!([]))
}

#[test]
fn a_human_timeout_can_fail_the_node() {
    let (doc, plan) = timeout_doc("fail");
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let now = clock.handle();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.deadline_ms, Some(AT + 10_000));
    now.set(AT + 9_999);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("early");
    assert_eq!(view.status, RunStatus::Paused);

    now.set(AT + 10_000);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("timeout");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.nodes["ask"].state, NodeState::Failed);
    assert_eq!(
        view.nodes["ask"].error.as_ref().expect("error").class,
        "timeout"
    );
}

#[test]
fn a_human_timeout_can_cancel_the_run() {
    let (doc, plan) = timeout_doc("cancel");
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let now = clock.handle();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    now.set(AT + 10_000);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("timeout");
    assert_eq!(view.status, RunStatus::Cancelled);
    assert_eq!(view.nodes["ask"].state, NodeState::Cancelled);
    assert_eq!(view.error.expect("error").detail, "human timeout");
}

fn wait_doc(wait_for: Value) -> (FlowDoc, Plan) {
    doc(
        json!([
            {"id": "w", "kind": "wait", "for": wait_for},
            {"id": "done", "kind": "value", "out": {"wait": {"$from": "/nodes/w/out"}}}
        ]),
        json!([{"from": "w", "to": "done"}]),
    )
}

#[test]
fn a_duration_wait_resumes_after_the_deadline() {
    let (doc, plan) = wait_doc(json!({"duration_ms": 5_000}));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let now = clock.handle();
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Wait));
    assert_eq!(view.deadline_ms, Some(AT + 5_000));

    now.set(AT + 4_999);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("early");
    assert_eq!(view.status, RunStatus::Paused);

    now.set(AT + 5_000);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("wake");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["w"].output, Some(json!({"waited_ms": 5_000})));
}

#[test]
fn a_signal_wait_resumes_with_the_payload() {
    let (doc, plan) = wait_doc(json!({"signal": "go"}));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");
    assert_eq!(view.signal.as_deref(), Some("go"));
    assert_eq!(view.deadline_ms, None);
    let error = signal(&mut log, &doc, &plan, &mut set, &mut env, "w#9", None).expect_err("stale");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, "stale_wait"),
        other => panic!("unexpected: {other:?}"),
    }

    let view = signal(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "w#1",
        Some(json!({"approved": true})),
    )
    .expect("signal");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"wait": {"approved": true}})));
}

#[test]
fn a_gate_pauses_before_dispatch_and_approves_once() {
    let (doc, plan) = doc(
        json!([
            {"id": "t", "kind": "task", "uses": "echo@1",
             "policy": {"gate": true, "retry": {"attempts": 2}}}
        ]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, Some(bindings(&[("echo@1", "test:echo")])));
    let provider = ScriptedProvider::new(
        echo(),
        vec![
            Err(crate::flow::provider::stub::transient("busy")),
            Ok(json!({"ok": true})),
        ],
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("gate");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Gate));
    assert_eq!(view.wait_id.as_deref(), Some("t#gate"));
    assert!(!view.nodes.contains_key("t"));
    assert!(calls.borrow().is_empty());

    let error = approve(&mut log, &doc, &plan, &mut set, &mut env, "t#9").expect_err("stale");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, "stale_wait"),
        other => panic!("unexpected: {other:?}"),
    }

    let view = approve(&mut log, &doc, &plan, &mut set, &mut env, "t#gate").expect("approve");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["t"].attempts, 2);
    assert_eq!(calls.borrow().len(), 2);
    assert!(view.approved.contains("t"));
}

fn bound_and_in_flight(
    store: &JournalStore,
    provider: &str,
    effect: Effect,
    idempotent: bool,
    nodes: &[&str],
) {
    let mut log = run_log(store, Some(bindings(&[("echo@1", provider)])));
    let mut resolved = BTreeMap::new();
    resolved.insert(
        "echo@1".to_string(),
        ResolvedBinding {
            provider: provider.into(),
            version: "1.0.0".into(),
            effect,
            idempotent,
            stream: false,
        },
    );
    log.append(EventKind::RunBound(RunBound { bindings: resolved }), AT)
        .expect("bound");
    log.append(EventKind::RunStarted, AT).expect("started");
    for node in nodes {
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: (*node).into(),
                attempt: 1,
                admission: None,
            }),
            AT,
        )
        .expect("in flight");
    }
    log.commit().expect("commit");
}

fn open(store: &JournalStore) -> RunLog {
    RunLog::open(store, "r-1").expect("open")
}

#[test]
fn a_non_idempotent_in_flight_crash_waits_for_a_decision() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:send", Effect::Write, false, &["t"]);
    let mut log = open(&store);
    let provider = ScriptedProvider::replying(send(), json!({"ok": true}));
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("triage");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Interrupted));
    assert!(calls.borrow().is_empty());

    let view = recover(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "t",
        RecoveryAction::Retry,
        None,
        None,
    )
    .expect("retry");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["t"].attempts, 2);
    assert_eq!(calls.borrow().len(), 1);
}

#[test]
fn a_safe_in_flight_crash_is_redispatched_without_a_decision() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:echo", Effect::Read, true, &["t"]);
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
    assert_eq!(view.nodes["t"].attempts, 2);
    assert_eq!(calls.borrow().len(), 1);
}

#[test]
fn recover_fail_settles_the_interrupted_node() {
    let (doc, plan) = doc(
        json!([
            {"id": "t", "kind": "task", "uses": "echo@1"},
            {"id": "done", "kind": "value", "out": {"$from": "/nodes/t/out"}}
        ]),
        json!([{"from": "t", "to": "done"}]),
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
        RecoveryAction::Fail,
        None,
        Some("manual".into()),
    )
    .expect("fail");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.nodes["t"].state, NodeState::Failed);
    assert!(view.nodes["t"]
        .error
        .as_ref()
        .is_some_and(|error| error.detail.contains("manual")));
}

#[test]
fn recover_success_uses_the_operator_output() {
    let (doc, plan) = doc(
        json!([
            {"id": "t", "kind": "task", "uses": "echo@1"},
            {"id": "done", "kind": "value", "out": {"$from": "/nodes/t/out"}}
        ]),
        json!([{"from": "t", "to": "done"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:send", Effect::Write, false, &["t"]);
    let mut log = open(&store);
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(
        send(),
        json!({"should": "not run"}),
    ));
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
        Some(json!({"operator": true})),
        None,
    )
    .expect("success");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["t"].output, Some(json!({"operator": true})));
    assert_eq!(view.output, Some(json!({"operator": true})));
}

#[test]
fn recovery_waits_until_every_unsafe_node_is_decided() {
    let (doc, plan) = doc(
        json!([
            {"id": "t1", "kind": "task", "uses": "echo@1"},
            {"id": "t2", "kind": "task", "uses": "echo@1"}
        ]),
        json!([{"from": "t1", "to": "t2"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:send", Effect::Write, false, &["t1", "t2"]);
    let mut log = open(&store);
    let provider = ScriptedProvider::replying(send(), json!({"ok": true}));
    let mut set = ProviderSet::new();
    set.insert(provider);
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
        "t1",
        RecoveryAction::Retry,
        None,
        None,
    )
    .expect("retry t1");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Interrupted));

    let view = recover(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "t2",
        RecoveryAction::Fail,
        None,
        None,
    )
    .expect("fail t2");
    assert_eq!(view.status, RunStatus::Failed);
}

#[test]
fn a_cancelled_wait_does_not_resurrect_on_a_late_submission() {
    let (doc, plan) = doc(json!([human(None, None, "fail")]), json!([]));
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    drive(&mut log, &doc, &plan, &mut set, &mut env).expect("pause");

    let view = cancel(&mut log, Some("user".into()), AT).expect("cancel");
    assert_eq!(view.status, RunStatus::Cancelled);
    assert_eq!(view.nodes["ask"].state, NodeState::Cancelled);

    let view = submit(
        &mut log,
        &doc,
        &plan,
        &mut set,
        &mut env,
        "ask#1",
        json!({"ok": true}),
    )
    .expect("late submit");
    assert_eq!(view.status, RunStatus::Cancelled);
}

struct CancellingProvider {
    decl: ProviderDecl,
    cancel: Cancel,
}

impl Provider for CancellingProvider {
    fn decl(&self) -> &ProviderDecl {
        &self.decl
    }

    fn call(&mut self, _input: &Value, _ctx: &mut CallContext<'_>) -> Result<Value, CallError> {
        self.cancel.cancel();
        Ok(json!({"ok": true}))
    }
}

#[test]
fn the_cancel_token_stops_dispatch_between_nodes() {
    let (doc, plan) = doc(
        json!([
            {"id": "t1", "kind": "task", "uses": "cancel@1"},
            {"id": "t2", "kind": "task", "uses": "echo@1"}
        ]),
        json!([{"from": "t1", "to": "t2"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Some(bindings(&[
            ("cancel@1", "test:cancel"),
            ("echo@1", "test:echo"),
        ])),
    );
    let cancel = Cancel::new();
    let second = ScriptedProvider::replying(echo(), json!({"second": true}));
    let calls = second.calls();
    let mut set = ProviderSet::new();
    set.insert(CancellingProvider {
        decl: decl("test:cancel", "cancel@1", Effect::Read, true, false),
        cancel: cancel.clone(),
    });
    set.insert(second);
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache, AT);
    env.cancel = Some(cancel);

    let view = drive(&mut log, &doc, &plan, &mut set, &mut env).expect("run");
    assert_eq!(view.status, RunStatus::Cancelled);
    assert_eq!(view.nodes["t1"].state, NodeState::Succeeded);
    assert!(!view.nodes.contains_key("t2"));
    assert!(calls.borrow().is_empty());
}

#[test]
fn a_human_in_a_sequence_region_can_pause_and_resume() {
    let (doc, plan) = doc(
        json!([{
            "id": "reg",
            "kind": "region",
            "mode": "sequence",
            "body": {
                "nodes": [human(None, None, "fail")],
                "edges": []
            }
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
    assert_eq!(view.pause_node.as_deref(), Some("ask"));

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
    assert_eq!(view.nodes["ask"].state, NodeState::Succeeded);
}

#[test]
fn a_pause_inside_an_iterative_body_is_rejected_at_the_start() {
    let (doc, plan) = doc(
        json!([{
            "id": "loop",
            "kind": "region",
            "mode": "loop",
            "until": {"$from": "/state/done"},
            "body": {
                "nodes": [human(None, None, "fail")],
                "edges": []
            }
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
        EngineError::Unsupported(detail) => assert!(detail.contains("帧坐标"), "{detail}"),
        other => panic!("unexpected: {other:?}"),
    }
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
fn wait_and_gate_inside_an_iterative_body_are_rejected_too() {
    for node in [
        json!({"id": "w", "kind": "wait", "for": {"duration_ms": 1_000}}),
        json!({"id": "g", "kind": "task", "uses": "echo@1", "policy": {"gate": true}}),
    ] {
        let (doc, plan) = doc(
            json!([{
                "id": "loop",
                "kind": "region",
                "mode": "loop",
                "until": {"$from": "/state/done"},
                "body": {"nodes": [node], "edges": []}
            }]),
            json!([]),
        );
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, config());
        let mut log = run_log(&store, Some(bindings(&[("echo@1", "test:echo")])));
        let mut set = ProviderSet::new();
        set.insert(ScriptedProvider::replying(echo(), json!({})));
        let mut clock = FakeClock::new(AT);
        let mut cache = CallCache::new();
        let mut env = Drive::new(&mut clock, &mut cache, AT);
        let error = drive(&mut log, &doc, &plan, &mut set, &mut env).expect_err("rejected");
        match error {
            EngineError::Unsupported(detail) => assert!(detail.contains("帧坐标"), "{detail}"),
            other => panic!("unexpected: {other:?}"),
        }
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

#[test]
fn a_subflow_target_with_a_pause_node_is_rejected_at_the_parent_start() {
    let (child, _) = doc(json!([human(None, None, "fail")]), json!([]));
    let mut catalog = Catalog::default();
    catalog.flows.insert("child".into(), child);
    let (doc, plan) = doc(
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
    let error = drive(&mut log, &doc, &plan, &mut set, &mut env).expect_err("rejected");
    match error {
        EngineError::Unsupported(detail) => assert!(detail.contains("跨 run 暂停"), "{detail}"),
        other => panic!("unexpected: {other:?}"),
    }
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
