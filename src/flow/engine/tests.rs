use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use serde_json::{json, Value};

use crate::flow::binding::{self, ResolvedBinding};
use crate::flow::compile::{self, Plan};
use crate::flow::doc::{Effect, FlowDoc};
use crate::flow::engine::{run_with, EngineError};
use crate::flow::event::{EventKind, NodeStarted, RunBound, RunQueued};
use crate::flow::journal::{FsyncMode, JournalConfig, JournalLimit, JournalStore, OnExceed};
use crate::flow::policy::{self, CallCache, Clock};
use crate::flow::provider::stub::{decl, permanent, transient, ScriptedProvider};
use crate::flow::provider::{CallContext, CallError, Provider, ProviderDecl, ProviderSet};
use crate::flow::run::{PauseReason, RunError, RunStatus, RunView};
use crate::flow::runlog::{replay, RunLog};
use crate::flow::stream;
use crate::flow::validate;
use crate::platform::test_support::TempDir;

pub(super) const AT: u64 = 1_700_000_000_000;

pub(super) struct FakeClock {
    now: Rc<Cell<u64>>,
    slept: Rc<RefCell<Vec<u64>>>,
}

impl FakeClock {
    pub(super) fn new(now: u64) -> FakeClock {
        FakeClock {
            now: Rc::new(Cell::new(now)),
            slept: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn now_handle(&self) -> Rc<Cell<u64>> {
        Rc::clone(&self.now)
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.now.get()
    }

    fn sleep(&self, ms: u64) {
        self.slept.borrow_mut().push(ms);
        self.now.set(self.now.get().saturating_add(ms));
    }
}

pub(super) fn config() -> JournalConfig {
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

pub(super) fn doc(nodes: Value, edges: Value) -> (FlowDoc, Plan) {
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

#[test]
fn signal_schema_reads_the_fields_downstream_dereferences() {
    let (document, _plan) = doc(
        json!([
            {"id": "pause", "kind": "wait", "for": {"signal": "go"}},
            {"id": "total", "kind": "value", "out": {
                "amount": {"$from": "/nodes/pause/out/amount"},
                "nested": {"$from": "/nodes/pause/out/detail/value"}
            }}
        ]),
        json!([]),
    );
    let schema = crate::flow::engine::signal_schema(&document, "pause").expect("schema");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["amount"], json!({}));
    assert_eq!(schema["properties"]["detail"]["type"], "object");
    assert_eq!(
        schema["properties"]["detail"]["properties"]["value"],
        json!({})
    );
}

#[test]
fn signal_schema_is_absent_without_downstream_dereferences() {
    let (document, _plan) = doc(
        json!([{"id": "pause", "kind": "wait", "for": {"signal": "go"}}]),
        json!([]),
    );
    assert!(crate::flow::engine::signal_schema(&document, "pause").is_none());
}

pub(super) fn bindings(entries: &[(&str, &str)]) -> Value {
    let mut map = serde_json::Map::new();
    for (uses, provider) in entries {
        map.insert(uses.to_string(), json!({"provider": provider}));
    }
    Value::Object(map)
}

pub(super) fn run_log(store: &JournalStore, input: Value, bindings: Option<Value>) -> RunLog {
    RunLog::create(
        store,
        "r-1",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: if input.is_null() { None } else { Some(input) },
            params: None,
            trigger: None,
            bindings,
            parent: None,
        },
        AT,
    )
    .expect("run log")
}

pub(super) fn drive(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    set: &mut ProviderSet,
    clock: &mut FakeClock,
) -> Result<RunView, EngineError> {
    let mut cache = CallCache::new();
    run_with(log, doc, plan, set, clock, &mut cache)
}

pub(super) fn echo() -> ProviderDecl {
    decl("test:echo", "echo@1", Effect::Read, true, false)
}

struct SlowProvider {
    decl: ProviderDecl,
    now: Rc<Cell<u64>>,
    advance_ms: u64,
    calls: Rc<RefCell<Vec<Value>>>,
}

impl SlowProvider {
    fn new(decl: ProviderDecl, now: Rc<Cell<u64>>, advance_ms: u64) -> SlowProvider {
        SlowProvider {
            decl,
            now,
            advance_ms,
            calls: Rc::new(RefCell::new(Vec::new())),
        }
    }

    fn calls(&self) -> Rc<RefCell<Vec<Value>>> {
        Rc::clone(&self.calls)
    }
}

impl Provider for SlowProvider {
    fn decl(&self) -> &ProviderDecl {
        &self.decl
    }

    fn call(&mut self, input: &Value, _ctx: &mut CallContext<'_>) -> Result<Value, CallError> {
        self.calls.borrow_mut().push(input.clone());
        self.now.set(self.now.get().saturating_add(self.advance_ms));
        Ok(json!({"late": true}))
    }
}

#[test]
fn run_start_resolves_bindings_and_persists_them() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({"ok": true})));
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    let bound = view.bindings.as_ref().expect("resolved bindings");
    assert_eq!(bound["echo@1"].provider, "test:echo");
    assert_eq!(bound["echo@1"].effect, Effect::Read);
    assert_eq!(
        view.requested_bindings,
        Some(bindings(&[("echo@1", "test:echo")]))
    );

    let events = store.read("r-1").expect("read").events;
    assert!(matches!(&events[1].kind, EventKind::RunBound(_)));
    assert!(matches!(&events[2].kind, EventKind::RunStarted));
    assert_eq!(replay(&store, "r-1").expect("replay"), view);
}

#[test]
fn a_missing_binding_fails_before_any_event() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, Value::Null, None);
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let error = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect_err("missing");
    match error {
        EngineError::Rejected(error) => {
            assert_eq!(error.class, binding::CLASS_MISSING)
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(log.view().status, RunStatus::Queued);
    assert_eq!(store.read("r-1").expect("read").events.len(), 1);
}

#[test]
fn an_unregistered_provider_does_not_fall_back_to_a_default() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:ghost")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let error = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect_err("unknown");
    match error {
        EngineError::Rejected(error) => {
            assert_eq!(error.class, binding::CLASS_PROVIDER_UNKNOWN)
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(store.read("r-1").expect("read").events.len(), 1);
}

#[test]
fn the_same_ir_runs_against_a_different_provider_unchanged() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let hash = compile::content_hash(&doc).expect("hash");

    let first_dir = TempDir::new();
    let first_store = JournalStore::new(&first_dir.0, config());
    let mut first_log = run_log(
        &first_store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:one")])),
    );
    let mut first_set = ProviderSet::new();
    first_set.insert(ScriptedProvider::replying(
        decl("test:one", "echo@1", Effect::Read, true, false),
        json!({"gen": "one"}),
    ));
    let mut clock = FakeClock::new(AT);
    let first = drive(&mut first_log, &doc, &plan, &mut first_set, &mut clock).expect("one");

    let second_dir = TempDir::new();
    let second_store = JournalStore::new(&second_dir.0, config());
    let mut second_log = run_log(
        &second_store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:two")])),
    );
    let mut second_set = ProviderSet::new();
    second_set.insert(ScriptedProvider::replying(
        decl("test:two", "echo@1", Effect::Read, true, false),
        json!({"gen": "two"}),
    ));
    let second = drive(&mut second_log, &doc, &plan, &mut second_set, &mut clock).expect("two");

    assert_eq!(first.nodes["t"].output, Some(json!({"gen": "one"})));
    assert_eq!(second.nodes["t"].output, Some(json!({"gen": "two"})));
    assert_eq!(
        first.bindings.as_ref().expect("first")["echo@1"].provider,
        "test:one"
    );
    assert_eq!(
        second.bindings.as_ref().expect("second")["echo@1"].provider,
        "test:two"
    );
    assert_eq!(compile::content_hash(&doc).expect("hash"), hash);
}

#[test]
fn node_started_carries_the_task_input_the_provider_receives() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "in": {"order": {"$from": "/input/order"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let input = json!({"order": "ord-9"});
    let mut log = run_log(&store, input, Some(bindings(&[("echo@1", "test:echo")])));
    let provider = ScriptedProvider::replying(
        decl("test:echo", "echo@1", Effect::Read, true, false),
        json!({"ok": true}),
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");

    let expected = json!({"order": "ord-9"});
    assert_eq!(view.nodes["t"].input, Some(expected.clone()));
    assert_eq!(calls.borrow().as_slice(), std::slice::from_ref(&expected));

    // journal 里的 node.started 也带同一份输入，重放结果一致。
    let events = store.read("r-1").expect("read").events;
    let started = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::NodeStarted(started) if started.node == "t" => Some(started),
            _ => None,
        })
        .expect("node.started");
    assert_eq!(started.input, Some(expected));
}

#[test]
fn a_transient_failure_is_retried_until_success() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"retry": {"attempts": 2}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider = ScriptedProvider::new(
        echo(),
        vec![Err(transient("try again")), Ok(json!({"ok": true}))],
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(calls.borrow().len(), 2);
    assert_eq!(view.nodes["t"].attempts, 2);
    let failed_attempts: Vec<u32> = store
        .read("r-1")
        .expect("read")
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::NodeAttemptFailed(failed) => Some(failed.attempt),
            _ => None,
        })
        .collect();
    assert_eq!(failed_attempts, [1]);
}

#[test]
fn a_permanent_failure_is_not_retried_even_with_a_retry_policy() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"retry": {"attempts": 5}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider = ScriptedProvider::new(echo(), vec![Err(permanent("nope"))]);
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(view.nodes["t"].attempts, 1);
}

#[test]
fn a_non_idempotent_write_rejects_a_retry_policy_at_run_start() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "send@1",
            "policy": {"retry": {"attempts": 2}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("send@1", "test:send")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(
        decl("test:send", "send@1", Effect::Write, false, false),
        json!({}),
    ));
    let mut clock = FakeClock::new(AT);
    let error = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect_err("unsafe");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, policy::CLASS_RETRY_UNSAFE),
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(store.read("r-1").expect("read").events.len(), 1);
}

#[test]
fn an_idempotent_write_may_be_retried() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "send@1",
            "policy": {"retry": {"attempts": 2}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("send@1", "test:send")])),
    );
    let provider = ScriptedProvider::new(
        decl("test:send", "send@1", Effect::Write, true, false),
        vec![Err(transient("busy")), Ok(json!({"sent": true}))],
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(calls.borrow().len(), 2);
}

#[test]
fn a_free_provider_is_not_silently_replaced_by_a_paid_one() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:free")])),
    );
    let free = ScriptedProvider::new(
        decl("test:free", "echo@1", Effect::Read, true, false),
        vec![Err(transient("down"))],
    );
    let paid = ScriptedProvider::replying(
        decl("test:paid", "echo@1", Effect::Read, true, false),
        json!({"paid": true}),
    );
    let free_calls = free.calls();
    let paid_calls = paid.calls();
    let mut set = ProviderSet::new();
    set.insert(free);
    set.insert(paid);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(free_calls.borrow().len(), 1);
    assert_eq!(paid_calls.borrow().len(), 0);
    assert_eq!(
        view.bindings.as_ref().expect("bindings")["echo@1"].provider,
        "test:free"
    );
}

#[test]
fn a_cached_reply_skips_the_dispatched_provider() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "task", "uses": "echo@1", "in": {"v": 1}, "policy": {"cache": {}}},
            {"id": "b", "kind": "task", "uses": "echo@1", "in": {"v": 1}, "policy": {"cache": {}}}
        ]),
        json!([{"from": "a", "to": "b"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider = ScriptedProvider::replying(echo(), json!({"ok": 1}));
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(calls.borrow().len(), 1);
    let second = store
        .read("r-1")
        .expect("read")
        .events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::NodeSucceeded(succeeded) if succeeded.node == "b" => Some(succeeded.cached),
            _ => None,
        })
        .expect("b succeeded");
    assert!(second);
}

#[test]
fn a_zero_ttl_cache_expires_immediately() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "task", "uses": "echo@1", "in": {"v": 1}, "policy": {"cache": {"ttl_ms": 0}}},
            {"id": "b", "kind": "task", "uses": "echo@1", "in": {"v": 1}, "policy": {"cache": {"ttl_ms": 0}}}
        ]),
        json!([{"from": "a", "to": "b"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider = ScriptedProvider::new(echo(), vec![Ok(json!({"n": 1})), Ok(json!({"n": 2}))]);
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(calls.borrow().len(), 2);
    assert_eq!(view.nodes["b"].output, Some(json!({"n": 2})));
}

#[test]
fn stream_collect_replaces_the_reply_with_the_chunks() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "feed@1",
            "policy": {"stream": {"mode": "collect"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("feed@1", "test:feed")])),
    );
    let provider = ScriptedProvider::replying(
        decl("test:feed", "feed@1", Effect::Read, true, true),
        json!("ignored"),
    )
    .with_chunks(vec![json!(1), json!(2)]);
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["t"].output, Some(json!([1, 2])));
}

#[test]
fn stream_fold_sums_the_chunks() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "feed@1",
            "policy": {"stream": {
                "mode": "fold",
                "fold": {
                    "chunk": {"$from": "/chunk/v"},
                    "acc": {"$add": [{"$default": [{"$from": "/acc"}, 0]}, {"$from": "/chunk"}]}
                }
            }}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("feed@1", "test:feed")])),
    );
    let provider = ScriptedProvider::replying(
        decl("test:feed", "feed@1", Effect::Read, true, true),
        json!(null),
    )
    .with_chunks(vec![json!({"v": 2}), json!({"v": 3})]);
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["t"].output, Some(json!(5)));
}

#[test]
fn stream_needs_a_provider_that_declares_it() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"stream": {"mode": "collect"}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!(null)));
    let mut clock = FakeClock::new(AT);
    let error = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect_err("stream");
    match error {
        EngineError::Rejected(error) => {
            assert_eq!(error.class, policy::CLASS_STREAM_UNSUPPORTED)
        }
        other => panic!("unexpected: {other:?}"),
    }
    assert_eq!(store.read("r-1").expect("read").events.len(), 1);
}

#[test]
fn the_timeout_is_passed_to_the_provider_as_a_deadline() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"timeout_secs": 2}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider = ScriptedProvider::replying(echo(), json!({"ok": true}));
    let deadlines = provider.deadlines();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(deadlines.borrow().as_slice(), [Some(AT + 2000)]);
}

#[test]
fn retry_backoff_waits_on_the_clock() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"retry": {"attempts": 2, "backoff_ms": 500}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider = ScriptedProvider::new(
        echo(),
        vec![Err(transient("busy")), Ok(json!({"ok": true}))],
    );
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(clock.slept.borrow().as_slice(), [500]);
    assert_eq!(clock.now_ms(), AT + 500);
}

fn bound_and_in_flight(store: &JournalStore, provider: &str, effect: Effect, idempotent: bool) {
    let mut log = RunLog::create(
        store,
        "r-1",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: None,
            params: None,
            trigger: None,
            bindings: Some(bindings(&[("echo@1", provider)])),
            parent: None,
        },
        AT,
    )
    .expect("log");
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
    log.append(
        EventKind::NodeStarted(NodeStarted {
            node: "t".into(),
            attempt: 1,
            admission: None,
            input: None,
            input_blob: None,
            input_preview: None,
            frame: None,
            frame_blob: None,
            frame_preview: None,
        }),
        AT,
    )
    .expect("in flight");
    log.commit().expect("commit");
}

#[test]
fn a_non_idempotent_in_flight_crash_stays_paused() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:send", Effect::Write, false);

    let mut log = RunLog::open(&store, "r-1").expect("open");
    let provider = ScriptedProvider::replying(
        decl("test:send", "echo@1", Effect::Write, false, false),
        json!({}),
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("resume");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Interrupted));
    assert!(calls.borrow().is_empty());
}

#[test]
fn an_idempotent_in_flight_crash_is_redispatched() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:echo", Effect::Read, true);

    let mut log = RunLog::open(&store, "r-1").expect("open");
    let provider = ScriptedProvider::replying(echo(), json!({"ok": true}));
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("resume");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(view.nodes["t"].attempts, 2);
}

#[test]
fn a_crash_from_before_binding_resolution_is_rejected() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = run_log(
            &store,
            Value::Null,
            Some(bindings(&[("echo@1", "test:echo")])),
        );
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "t".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("in flight");
        log.commit().expect("commit");
    }
    let mut log = RunLog::open(&store, "r-1").expect("open");
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let error = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect_err("no bindings");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, binding::CLASS_MISSING),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn a_value_only_run_needs_no_bindings() {
    let (doc, plan) = doc(
        json!([{"id": "v", "kind": "value", "out": {"x": {"$from": "/input/x"}}}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, json!({"x": 3}), None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"x": 3})));
    assert_eq!(view.bindings, Some(BTreeMap::new()));
}

#[test]
fn an_expression_that_exceeds_the_budget_fails_as_limit() {
    let items: Vec<Value> = (0..1001).map(Value::from).collect();
    let (doc, plan) = doc(
        json!([{
            "id": "v",
            "kind": "value",
            "out": {"$map": [items, {"$from": "/item"}]}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, Value::Null, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    let error = view.error.as_ref().expect("error");
    assert_eq!(error.class, "limit", "{error:?}");
}

#[test]
fn a_task_input_eval_failure_still_records_started_then_failed() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "in": {"v": {"$add": ["不是数字", 1]}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "eval_failed");
    assert_eq!(view.nodes["t"].state, crate::flow::run::NodeState::Failed);
    assert_eq!(view.nodes["t"].input, None);
    let events = store.read("r-1").expect("read").events;
    let started = events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::NodeStarted(started) if started.node == "t" => Some(started),
            _ => None,
        })
        .expect("node.started");
    assert_eq!(started.input, None, "输入求值失败时不能伪造输入");
}

#[test]
fn a_recursion_input_eval_failure_still_records_started_then_failed() {
    let (doc, plan) = doc(
        json!([{
            "id": "r",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"v": {"$add": ["不是数字", 1]}},
            "until": true,
            "next": {},
            "max": 1,
            "body": {
                "nodes": [{"id": "hold", "kind": "value", "out": {}}],
                "edges": []
            }
        }]),
        json!([{"from": "r", "to": "r"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, Value::Null, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "eval_failed");
    assert_eq!(view.nodes["r"].state, crate::flow::run::NodeState::Failed);
    assert_eq!(view.nodes["r"].input, None);
    let events = store.read("r-1").expect("read").events;
    assert!(
        events.iter().any(|event| matches!(
            &event.kind,
            EventKind::NodeStarted(started) if started.node == "r" && started.input.is_none()
        )),
        "递归输入求值失败时仍要先落 node.started(input=None)"
    );
}

#[test]
fn other_expression_errors_stay_eval_failed() {
    let (doc, plan) = doc(
        json!([{
            "id": "v",
            "kind": "value",
            "out": {"$add": ["不是数字", 1]}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, Value::Null, None);
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.error.as_ref().expect("error").class, "eval_failed");
}

#[test]
fn a_gate_policy_pauses_the_run() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"gate": true}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("gate");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Gate));
    assert_eq!(view.wait_id.as_deref(), Some("t#gate"));
}

#[test]
fn a_call_that_returns_after_its_deadline_fails_as_timeout() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"timeout_secs": 1}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:slow")])),
    );
    let mut clock = FakeClock::new(AT);
    let provider = SlowProvider::new(
        decl("test:slow", "echo@1", Effect::Read, true, false),
        clock.now_handle(),
        5000,
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.nodes["t"].error.as_ref().expect("error").class,
        "timeout"
    );
    assert_eq!(calls.borrow().len(), 1);
}

#[test]
fn a_run_that_takes_time_records_a_non_zero_duration() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:slow")])),
    );
    let mut clock = FakeClock::new(AT);
    let provider = SlowProvider::new(
        decl("test:slow", "echo@1", Effect::Read, true, false),
        clock.now_handle(),
        250,
    );
    let mut set = ProviderSet::new();
    set.insert(provider);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_ne!(
        view.started_at, view.finished_at,
        "run timestamps must advance with the injected clock"
    );
    assert_eq!(
        view.started_at.as_deref(),
        Some("2023-11-14T22:13:20.000Z"),
        "started_at is the run.started write time"
    );
    assert_eq!(
        view.finished_at.as_deref(),
        Some("2023-11-14T22:13:20.250Z"),
        "finished_at is the clock value when the terminal event is written"
    );
}

#[test]
fn a_provider_changed_after_binding_is_rejected() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:echo", Effect::Read, true);

    let mut log = RunLog::open(&store, "r-1").expect("open");
    let mut changed = echo();
    changed.version = "2.0.0".into();
    let provider = ScriptedProvider::replying(changed, json!({"ok": true}));
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("resume");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.nodes["t"].error.as_ref().expect("error").class,
        "provider_changed"
    );
    assert!(calls.borrow().is_empty());
}

#[test]
fn an_ignored_stream_sink_error_still_fails_the_attempt() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "feed@1",
            "policy": {"stream": {"mode": "collect", "max_events": 1}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("feed@1", "test:feed")])),
    );
    let provider = ScriptedProvider::replying(
        decl("test:feed", "feed@1", Effect::Read, true, true),
        json!(null),
    )
    .with_chunks(vec![json!(1), json!(2)])
    .ignoring_sink_errors();
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.nodes["t"].error.as_ref().expect("error").class,
        stream::CLASS_OVERFLOW
    );
    assert_eq!(calls.borrow().len(), 1);
}

#[test]
fn a_recovery_redispatch_does_not_reset_the_retry_budget() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"retry": {"attempts": 2}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = RunLog::create(
            &store,
            "r-1",
            RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input: None,
                params: None,
                trigger: None,
                bindings: Some(bindings(&[("echo@1", "test:echo")])),
                parent: None,
            },
            AT,
        )
        .expect("log");
        let mut resolved = BTreeMap::new();
        resolved.insert(
            "echo@1".to_string(),
            ResolvedBinding {
                provider: "test:echo".into(),
                version: "1.0.0".into(),
                effect: Effect::Read,
                idempotent: true,
                stream: false,
            },
        );
        log.append(EventKind::RunBound(RunBound { bindings: resolved }), AT)
            .expect("bound");
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "t".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("attempt 1");
        log.append(
            EventKind::NodeAttemptFailed(crate::flow::event::NodeAttemptFailed {
                node: "t".into(),
                attempt: 1,
                error: RunError {
                    class: "busy".into(),
                    detail: "try again".into(),
                },
                retry_in_ms: 0,
            }),
            AT,
        )
        .expect("attempt failed");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "t".into(),
                attempt: 2,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("attempt 2");
        log.commit().expect("commit");
    }
    let mut log = RunLog::open(&store, "r-1").expect("open");
    let provider = ScriptedProvider::new(echo(), vec![Err(transient("still busy"))]);
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("resume");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(view.nodes["t"].attempts, 3);
    let retried_after_recovery = store.read("r-1").expect("read").events.iter().any(
        |event| matches!(&event.kind, EventKind::NodeAttemptFailed(failed) if failed.attempt == 3),
    );
    assert!(!retried_after_recovery);
}

/// pairwise 样本：一个 task 同时带 retry 与 timeout。瞬态失败重试一次后成功，
/// 两次派发都拿到同一个 timeout deadline；证明两个 policy 不是互斥字段。
#[test]
fn retry_and_timeout_policies_compose_on_one_task() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"retry": {"attempts": 2}, "timeout_secs": 5}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider = ScriptedProvider::new(
        echo(),
        vec![Err(transient("busy")), Ok(json!({"ok": true}))],
    );
    let calls = provider.calls();
    let deadlines = provider.deadlines();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["t"].attempts, 2);
    assert_eq!(view.nodes["t"].output, Some(json!({"ok": true})));
    assert_eq!(calls.borrow().len(), 2);
    assert_eq!(
        deadlines.borrow().as_slice(),
        [Some(AT + 5_000), Some(AT + 5_000)]
    );
}

#[path = "nesting_tests.rs"]
mod nesting_tests;

#[path = "nesting_retention_tests.rs"]
mod nesting_retention_tests;

#[path = "parameter_matrix_tests.rs"]
mod parameter_matrix_tests;
