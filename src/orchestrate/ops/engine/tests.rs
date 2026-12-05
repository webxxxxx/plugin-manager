//! Engine tests with a scripted `StepCalls`: no daemon, no real service.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::kernel::contract::{CancelToken, Effect, Reply, ReplySink};
use crate::kernel::failure::Rejection;
use crate::orchestrate::model::run::{
    NotificationKind, NotificationState, RunState, SkipReason, StepState, Trigger,
};
use crate::orchestrate::ops::calls::{CallError, TargetFacts};
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::platform::settings::Settings;
use crate::platform::test_support::TempDir;

struct Call {
    flow: String,
    capability: String,
    arguments: Value,
    events: Option<crate::kernel::contract::EventSink>,
    done: ReplySink,
    token: CancelToken,
}

#[derive(Default)]
struct Fake {
    calls: Vec<Call>,
    last_parent: Option<crate::kernel::contract::ParentRef>,
    version: Option<String>,
    effects: BTreeMap<String, TargetFacts>,
    binding: Option<Value>,
    fail_next: Option<Failure>,
    reject_next: Option<Rejection>,
}

impl Fake {
    fn with_target(mut self, target: &str, effect: Effect, idempotent: bool) -> Fake {
        self.effects.insert(
            target.to_string(),
            TargetFacts {
                effect,
                idempotent,
                default_timeout: Duration::from_secs(30),
            },
        );
        self
    }

    fn complete(&mut self, value: Value) {
        self.complete_at(0, value);
    }

    fn complete_at(&mut self, slot: usize, value: Value) {
        let call = self.calls.remove(slot);
        (call.done)(Ok(Reply::Value(value)));
    }

    fn fail(&mut self, failure: Failure) {
        self.fail_at(0, failure);
    }

    fn fail_at(&mut self, slot: usize, failure: Failure) {
        let call = self.calls.remove(slot);
        (call.done)(Err(failure));
    }
}

impl StepCalls for Fake {
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts> {
        self.effects
            .get(&format!("{service}.{capability}"))
            .copied()
    }

    fn binding(&self, _service: &str) -> Option<Value> {
        self.binding.clone()
    }

    fn version(&self, _service: &str) -> Option<String> {
        self.version.clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke(
        &mut self,
        flow: &str,
        service: &str,
        capability: &str,
        arguments: Value,
        _timeout: Duration,
        events: Option<crate::kernel::contract::EventSink>,
        parent: Option<crate::kernel::contract::ParentRef>,
        done: ReplySink,
    ) -> Result<CancelToken, CallError> {
        self.last_parent = parent;
        if let Some(rejection) = self.reject_next.take() {
            return Err(CallError::Rejected(rejection));
        }
        if let Some(failure) = self.fail_next.take() {
            return Err(CallError::Failure(failure));
        }
        let _ = service;
        let token = CancelToken::default();
        self.calls.push(Call {
            flow: flow.to_string(),
            capability: capability.to_string(),
            arguments,
            events,
            done,
            token: token.clone(),
        });
        Ok(token)
    }
}

struct Harness {
    engine: Engine,
    clock: crate::platform::clock::Clock,
    fake: Fake,
    now: Now,
    reply: Arc<Mutex<Option<Result<Reply, Failure>>>>,
    _dir: TempDir,
}

impl Harness {
    fn new(settings: Settings) -> Harness {
        let _dir = TempDir::new();
        let config = Config::with_paths(settings, None, Paths::under(&_dir.0));
        let boot = 1_700_000_000_000u64;
        let engine = Engine::new(&config, boot);
        let now = Now::at(0, boot / 1000);
        Harness {
            engine,
            clock: crate::platform::clock::Clock::fixed(boot),
            fake: Fake::default(),
            now,
            reply: Arc::new(Mutex::new(None)),
            _dir,
        }
    }

    fn submit(&mut self, service: &str, flow: Value, binding: Value, input: Value) -> String {
        let parsed = crate::orchestrate::parse(&flow, &crate::platform::limits::test_default())
            .expect("valid flow");
        let slot = self.reply.clone();
        let done: ReplySink = Box::new(move |outcome| {
            *slot.lock().expect("reply slot") = Some(outcome);
        });
        self.fake.binding = Some(binding.clone());
        self.engine
            .submit(
                service.to_string(),
                parsed,
                binding,
                input,
                Trigger::Manual {
                    source: "test".into(),
                },
                Some(done),
                &self.clock,
            )
            .expect("admitted")
    }

    fn tick(&mut self) {
        self.engine.tick(self.now, &self.clock, &mut self.fake);
    }

    fn reply(&self) -> Result<Reply, Failure> {
        self.reply
            .lock()
            .expect("reply")
            .take()
            .expect("run produced a reply")
    }
}

fn step(id: &str, target: &str) -> Value {
    json!({"id": id, "target": target})
}

fn settings() -> Settings {
    Settings::default()
}

#[test]
fn the_run_record_keeps_a_short_input_verbatim() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), json!({"city": "shanghai"}));
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(
        record.input_preview.as_deref(),
        Some("{\"city\":\"shanghai\"}")
    );
    assert!(!record.input_truncated);
    assert_eq!(record.input_blob, None);
    assert_eq!(
        harness.engine.read_run_input(&id),
        Ok(json!({"city": "shanghai"}))
    );
}

#[test]
fn an_oversized_input_is_truncated_and_kept_as_a_blob() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let input = json!({"text": "x".repeat(9 * 1024)});
    let id = harness.submit("digest", flow, json!({}), input.clone());
    let record = harness.engine.get(&id).expect("record");
    assert!(record.input_truncated);
    let preview = record.input_preview.as_deref().expect("preview");
    assert!(preview.len() <= 8 * 1024, "preview stays within 8 KiB");
    let full = serde_json::to_string(&input).expect("serialize");
    assert!(
        full.starts_with(preview),
        "preview is a prefix of the input"
    );
    let blob = record.input_blob.as_deref().expect("blob id");
    assert_eq!(
        harness.engine.read_input_blob(blob),
        Some(full.into_bytes()),
        "the full input is readable through the blob id"
    );
    assert_eq!(
        harness.engine.read_run_input(&id),
        Ok(input.clone()),
        "the run input is read back through its blob"
    );
}

#[test]
fn a_multibyte_input_preview_cuts_on_a_char_boundary() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let input = json!({"text": "汉".repeat(4000)});
    let id = harness.submit("digest", flow, json!({}), input.clone());
    let record = harness.engine.get(&id).expect("record");
    assert!(record.input_truncated);
    let preview = record.input_preview.as_deref().expect("preview");
    assert!(preview.len() <= 8 * 1024);
    let full = serde_json::to_string(&input).expect("serialize");
    assert!(full.starts_with(preview), "preview ends on a char boundary");
    assert!(
        preview.chars().all(|c| c != '\u{FFFD}'),
        "no replacement characters from a mid-char cut"
    );
    assert_eq!(harness.engine.read_run_input(&id), Ok(input));
}

#[test]
fn one_step_flow_dispatches_and_replies_with_the_entry_output() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version", "input": {"x": 1},
                   "output": {"text": {"$from": "/reply/text"}}}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), json!({"in": true}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(harness.fake.calls[0].flow, "digest");
    assert_eq!(harness.fake.calls[0].capability, "version");
    assert_eq!(harness.fake.calls[0].arguments, json!({"x": 1}));
    harness.fake.complete(json!({"text": "hello", "other": 1}));
    harness.tick();
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"text": "hello"})),
        other => panic!("unexpected reply: {other:?}"),
    }
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].state, StepState::Succeeded);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("{\"text\":\"hello\"}")
    );
}

#[test]
fn a_configured_bytes_budget_ends_the_run() {
    let mut settings = settings();
    settings.flow_max_bytes_per_run = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    harness.fake.complete(json!("too big"));
    harness.tick();
    match harness.reply() {
        Err(failure) => assert_eq!(
            failure.class,
            crate::kernel::failure::Class::ImplementationError
        ),
        other => panic!("bytes budget must fail the run: {other:?}"),
    }
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
}

#[test]
fn a_zero_wall_clock_budget_never_cancels() {
    let mut settings = settings();
    settings.flow_max_run_secs = Some(0);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let id = harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    harness.advance(3_600);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Running,
        "0 means no wall-clock limit"
    );
    assert_eq!(harness.fake.calls.len(), 1, "the step is still in flight");
}

#[test]
fn a_configured_step_budget_ends_the_run() {
    let mut settings = settings();
    settings.flow_max_steps_per_run = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "a.get", "needs": ["one"]}
        ]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    match harness.reply() {
        Err(failure) => {
            assert_eq!(
                failure.class,
                crate::kernel::failure::Class::ImplementationError
            );
        }
        other => panic!("budget failure must reply: {other:?}"),
    }
    assert!(
        harness.fake.calls.is_empty(),
        "the step past the budget must never be dispatched"
    );
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
}

#[test]
fn a_configured_wall_clock_budget_cancels_the_run() {
    let mut settings = settings();
    settings.flow_max_run_secs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let id = harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the step is in flight");
    harness.advance(2);
    harness.tick();
    match harness.reply() {
        Err(failure) => assert_eq!(failure.class, crate::kernel::failure::Class::Cancelled),
        other => panic!("the wall-clock budget must cancel: {other:?}"),
    }
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Cancelled
    );
}

#[test]
fn a_finished_run_can_be_deleted_but_an_active_one_cannot() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "svc.version"}]});
    let id = harness.submit("digest", flow, json!({}), Value::Null);

    assert!(
        harness.engine.delete_run(&id).is_err(),
        "a queued run is still owned by the engine"
    );
    harness.tick();
    harness.fake.complete(json!({"text": "ok"}));
    harness.tick();

    harness.engine.delete_run(&id).expect("delete finished run");
    assert!(harness.engine.get(&id).is_none());
    assert!(harness.engine.delete_run(&id).is_err(), "already gone");
}

#[test]
fn clear_runs_deletes_only_finished_records_of_that_flow() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "svc.version"}]});
    let mut run = |service: &str| {
        let id = harness.submit(service, flow.clone(), json!({}), Value::Null);
        harness.tick();
        harness.fake.complete(json!({"text": "ok"}));
        harness.tick();
        id
    };
    let first = run("digest");
    let second = run("digest");
    let other = run("other");

    assert_eq!(harness.engine.clear_runs("digest").expect("clear"), 2);
    assert!(harness.engine.get(&first).is_none());
    assert!(harness.engine.get(&second).is_none());
    assert!(harness.engine.get(&other).is_some(), "another flow stays");
    assert_eq!(
        harness.engine.clear_runs("digest").expect("second clear"),
        0
    );

    let active = harness.submit("digest", flow.clone(), json!({}), Value::Null);
    assert_eq!(
        harness.engine.clear_runs("digest").expect("active clear"),
        0,
        "a queued record is still owned by the engine"
    );
    assert!(harness.engine.get(&active).is_some());
}

#[test]
fn two_independent_steps_run_before_their_join() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("b.get", Effect::Read, true)
        .with_target("c.get", Effect::Read, true);
    let flow = json!({"steps": [
        step("left", "a.get"),
        step("right", "b.get"),
        {"id": "join", "needs": ["left", "right"], "target": "c.get",
         "input": {"l": {"$from": "/steps/left/output"}, "r": {"$from": "/steps/right/output"}}}
    ]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "both leaves dispatch together");
    harness.fake.complete(json!(1));
    harness.fake.complete(json!(2));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the join runs after both");
    assert_eq!(harness.fake.calls[0].capability, "get");
    assert_eq!(harness.fake.calls[0].arguments, json!({"l": 1, "r": 2}));
    harness.fake.complete(json!(3));
    harness.tick();
    assert_eq!(harness.engine.list()[0].state, RunState::Succeeded);
}

#[test]
fn a_when_false_skips_the_step_and_its_dependants() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "maybe", "target": "a.get", "when": false},
        {"id": "after", "needs": ["maybe"], "target": "a.get"}
    ]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness.fake.calls.is_empty());
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].state, StepState::Skipped);
    assert_eq!(record.steps[0].skip_reason, Some(SkipReason::When));
    assert_eq!(record.steps[1].state, StepState::Skipped);
    assert_eq!(record.steps[1].skip_reason, Some(SkipReason::Join));
}

#[test]
fn a_loop_runs_serially_and_collects_the_outputs() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [10, 20, 30]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 5},
            "input": {"item": {"$from": "/item"}, "index": {"$from": "/index"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    for (index, expected) in [10, 20, 30].into_iter().enumerate() {
        harness.tick();
        assert_eq!(harness.fake.calls.len(), 1, "one item in flight");
        assert_eq!(
            harness.fake.calls[0].arguments,
            json!({"item": expected, "index": index})
        );
        harness.fake.complete(json!({"got": expected}));
    }
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    let loop_record = record.steps[0].loop_.as_ref().expect("loop record");
    assert_eq!(loop_record.total, 3);
    assert_eq!(loop_record.succeeded, 3);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("[{\"got\":10},{\"got\":20},{\"got\":30}]")
    );
}

#[test]
fn a_parallel_loop_keeps_the_configured_items_in_flight_and_orders_outputs() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [10, 20, 30]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 5, "parallel": 3},
            "input": {"item": {"$from": "/item"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 3, "all three items are in flight");
    assert_eq!(harness.fake.calls[0].arguments, json!({"item": 10}));
    assert_eq!(harness.fake.calls[1].arguments, json!({"item": 20}));
    assert_eq!(harness.fake.calls[2].arguments, json!({"item": 30}));
    // Out-of-order completion still yields item-ordered outputs.
    harness.fake.complete_at(2, json!({"got": 30}));
    harness.tick();
    harness.fake.complete_at(0, json!({"got": 10}));
    harness.tick();
    harness.fake.complete_at(0, json!({"got": 20}));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("[{\"got\":10},{\"got\":20},{\"got\":30}]")
    );
    let loop_record = record.steps[0].loop_.as_ref().expect("loop record");
    assert_eq!(loop_record.parallel, 3);
    assert_eq!(loop_record.succeeded, 3);
}

#[test]
fn a_parallel_loop_is_capped_by_the_run_parallel_slots() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3, 4, 5, 6, 7, 8, 9, 10]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 10, "parallel": 64}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        8,
        "items count against flow_parallel_steps (default 8)"
    );
}

#[test]
fn a_parallel_loop_fails_fast_and_cancels_siblings() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [10, 20, 30]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 5, "parallel": 3}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 3);
    harness.fake.fail_at(
        1,
        Failure::new(
            crate::kernel::failure::Class::ImplementationError,
            crate::kernel::failure::Retry::Never,
            "item broke",
        ),
    );
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert!(
        record.steps[0]
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("item 1")),
        "the failure names the item: {:?}",
        record.steps[0].detail
    );
    assert_eq!(
        harness.fake.calls.len(),
        2,
        "the two cancelled siblings remain in the fake"
    );
    assert!(
        harness
            .fake
            .calls
            .iter()
            .all(|call| call.token.is_cancelled()),
        "every sibling's cancel token fired"
    );
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        2,
        "a cancelled sibling is never re-dispatched"
    );
    // A late completion from a cancelled sibling is dropped as stale.
    harness.fake.complete_at(0, json!({"got": 20}));
    harness.fake.complete_at(0, json!({"got": 30}));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].loop_.as_ref().expect("loop").failed, 1);
}

#[test]
fn a_parallel_loop_retries_one_item_without_stopping_its_siblings() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [10, 20]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 5, "parallel": 2},
            "input": {"item": {"$from": "/item"}}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2);
    assert_eq!(harness.fake.calls[1].arguments, json!({"item": 20}));
    harness.fake.fail_at(
        0,
        Failure::new(
            crate::kernel::failure::Class::Timeout,
            crate::kernel::failure::Retry::After(Duration::from_millis(10)),
            "timed out",
        ),
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the sibling stays in flight");
    harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "the failed item retried");
    assert_eq!(harness.fake.calls[1].arguments, json!({"item": 10}));
    harness.fake.complete_at(0, json!({"got": 20}));
    harness.tick();
    harness.fake.complete_at(0, json!({"got": 10}));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].loop_.as_ref().expect("loop").succeeded, 2);
}

#[test]
fn an_explicit_retry_attempts_overrides_the_global_default() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "retry": {"attempts": 5}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    for attempt in 1..=5 {
        harness.tick();
        assert_eq!(harness.fake.calls.len(), 1, "attempt {attempt}");
        harness.fake.fail(Failure::new(
            crate::kernel::failure::Class::Timeout,
            crate::kernel::failure::Retry::After(Duration::from_millis(10)),
            "timed out",
        ));
        harness.tick();
        harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    }
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 5);
}

#[test]
fn retry_attempts_one_disables_retries() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "retry": {"attempts": 1}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Timeout,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "timed out",
    ));
    harness.tick();
    harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    harness.tick();
    assert!(harness.fake.calls.is_empty(), "attempts = 1 never retries");
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 1);
}

#[test]
fn a_stream_step_ignores_the_global_retry_attempts() {
    let mut harness = Harness::new(Settings {
        flow_retry_attempts: Some(5),
        ..Default::default()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "stream": {"mode": "collect"}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Timeout,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "timed out",
    ));
    harness.tick();
    harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    harness.tick();
    assert!(
        harness.fake.calls.is_empty(),
        "a stream step defaults to one attempt"
    );
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 1);
}

#[test]
fn the_global_retry_attempts_applies_to_plain_steps() {
    let mut harness = Harness::new(Settings {
        flow_retry_attempts: Some(5),
        ..Default::default()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [step("run", "a.get")]});
    harness.submit("f", flow, json!({}), Value::Null);
    for attempt in 1..=5 {
        harness.tick();
        assert_eq!(harness.fake.calls.len(), 1, "attempt {attempt}");
        harness.fake.fail(Failure::new(
            crate::kernel::failure::Class::Timeout,
            crate::kernel::failure::Retry::After(Duration::from_millis(10)),
            "timed out",
        ));
        harness.tick();
        harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    }
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 5);
}

#[test]
fn an_explicit_retry_cannot_bypass_the_safety_gate() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Write, false);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "retry": {"attempts": 5}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Busy,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "busy",
    ));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(
        record.steps[0].attempts, 1,
        "a non-idempotent write never retries"
    );
}

#[test]
fn an_explicit_retry_cannot_make_a_never_class_retryable() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "retry": {"attempts": 5}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "bad input",
    ));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 1);
}

#[test]
fn an_explicit_backoff_is_capped_by_the_global_cap() {
    let mut harness = Harness::new(Settings {
        flow_retry_backoff_max_ms: Some(500),
        ..Default::default()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "retry": {"backoff_ms": 3000}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Timeout,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "timed out",
    ));
    harness.tick();
    harness.now = Now::at(harness.now.mono_ms + 400, harness.now.epoch_secs);
    harness.tick();
    assert!(
        harness.fake.calls.is_empty(),
        "the 3000ms backoff is capped to 500ms"
    );
    harness.now = Now::at(harness.now.mono_ms + 101, harness.now.epoch_secs);
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the retry became due after the cap"
    );
}

#[test]
fn an_explicit_backoff_overrides_the_class_hint() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "a.get",
                                 "retry": {"attempts": 2, "backoff_ms": 0}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::MissingDependency,
        crate::kernel::failure::Retry::After(Duration::from_secs(5)),
        "missing",
    ));
    harness.tick();
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "backoff_ms = 0 retries on the next pass instead of waiting 5s"
    );
}

#[test]
fn a_retry_consumes_the_run_step_budget() {
    let mut settings = settings();
    settings.flow_max_steps_per_run = Some(2);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "retry": {"attempts": 5}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    for attempt in 1..=2 {
        harness.tick();
        assert_eq!(harness.fake.calls.len(), 1, "attempt {attempt}");
        harness.fake.fail(Failure::new(
            crate::kernel::failure::Class::Timeout,
            crate::kernel::failure::Retry::After(Duration::from_millis(10)),
            "timed out",
        ));
        harness.tick();
        harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    }
    harness.tick();
    match harness.reply() {
        Err(failure) => {
            assert_eq!(
                failure.class,
                crate::kernel::failure::Class::ImplementationError
            );
            assert!(
                failure.detail.contains("flow_max_steps_per_run"),
                "the budget failure names the key: {}",
                failure.detail
            );
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn a_continue_step_failure_does_not_fail_the_run() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "opt", "target": "a.get", "on_error": "continue"}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "nope",
    ));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        record.partial,
        "a tolerated failure still marks the run partial"
    );
    assert_eq!(record.steps[0].state, StepState::Failed);
}

#[test]
fn a_loop_tolerates_max_failures_and_keeps_null_slots() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3, "parallel": 3,
                     "max_failures": 2}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 3);
    harness.fake.fail_at(
        1,
        Failure::new(
            crate::kernel::failure::Class::ImplementationError,
            crate::kernel::failure::Retry::Never,
            "bad item",
        ),
    );
    harness.tick();
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        record.partial,
        "a tolerated loop failure marks the run partial"
    );
    let loop_record = record.steps[0].loop_.as_ref().expect("loop record");
    assert_eq!(loop_record.failed, 1);
    assert_eq!(loop_record.succeeded, 2);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("[\"ok\",null,\"ok\"]")
    );
}

#[test]
fn a_loop_fails_when_max_failures_is_exceeded() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3, "parallel": 3,
                     "max_failures": 1}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 3);
    let failure = Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "bad item",
    );
    harness.fake.fail_at(0, failure.clone());
    harness.tick();
    harness.fake.fail_at(0, failure);
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(
        record.steps[0].loop_.as_ref().expect("loop record").failed,
        2
    );
    assert_eq!(harness.fake.calls.len(), 1, "the last sibling is cancelled");
}

#[test]
fn a_loop_item_deadline_retries_that_item_only() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2]},
        "steps": [{
            "id": "each", "target": "a.get", "timeout": 1,
            "loop": {"over": {"$from": "/const/items"}, "max": 2, "parallel": 2}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2);
    harness.now = Now::at(harness.now.mono_ms + 1_500, harness.now.epoch_secs);
    harness.tick();
    assert!(
        harness
            .fake
            .calls
            .iter()
            .all(|call| call.token.is_cancelled()),
        "both items hit their own deadline"
    );
    harness.now = Now::at(harness.now.mono_ms + 1_000, harness.now.epoch_secs);
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        4,
        "each timed-out item is retried once its backoff passes"
    );
}

#[test]
fn a_loop_filter_omits_items_and_keeps_the_rest_in_order() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3, 4]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 4, "parallel": 4,
                     "filter": {"$gt": [{"$from": "/item"}, 2]}}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "only 3 and 4 pass the filter");
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("[\"ok\",\"ok\"]")
    );
    assert_eq!(record.steps[0].loop_.as_ref().expect("loop").filtered, 2);
}

#[test]
fn a_run_cancel_cancels_in_flight_loop_items() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3, "parallel": 3}
        }]
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 3);
    assert!(harness.engine.cancel(&id, &harness.clock));
    assert!(
        harness
            .fake
            .calls
            .iter()
            .all(|call| call.token.is_cancelled()),
        "run cancel fires every in-flight item token"
    );
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Cancelled);
}

#[test]
fn a_target_limit_blocks_dispatch_and_releases_on_completion() {
    let mut settings = settings();
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "one", "target": "a.get"},
        {"id": "two", "target": "a.get"},
        {"id": "three", "target": "a.get"}
    ]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only one slot is available");
    assert_eq!(harness.engine.target_in_flight().get("a"), Some(&1));
    harness.fake.complete(json!("ok"));
    harness.now = Now::at(harness.now.mono_ms + 5, harness.now.epoch_secs);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the next step takes the slot");
    assert_eq!(harness.engine.target_in_flight().get("a"), Some(&1));
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.steps[0].queue_ms, Some(0), "unblocked at t=0");
    assert_eq!(record.steps[1].queue_ms, Some(5), "waited for the slot");
}

#[test]
fn a_limited_step_does_not_consume_a_parallel_slot() {
    let mut settings = settings();
    settings.flow_parallel_steps = Some(2);
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("b.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "one", "target": "a.get"},
        {"id": "two", "target": "a.get"},
        {"id": "other", "target": "b.get"}
    ]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    let targets: Vec<&str> = harness
        .fake
        .calls
        .iter()
        .map(|call| call.capability.as_str())
        .collect();
    assert_eq!(
        targets,
        vec!["get", "get"],
        "the limited step waits, so another target's step gets the second slot"
    );
    assert_eq!(harness.fake.calls.len(), 2, "both parallel slots are used");
}

#[test]
fn a_loop_item_passes_the_target_gate() {
    let mut settings = settings();
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3, "parallel": 3}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "one item holds the only slot");
    harness.fake.complete(json!("ok"));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the next item takes the slot");
}

#[test]
fn cancelling_a_run_releases_target_slots() {
    let mut settings = settings();
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.engine.target_in_flight().get("a"), Some(&1));
    assert!(harness.engine.cancel(&id, &harness.clock));
    assert!(
        harness.engine.target_in_flight().is_empty(),
        "cancel releases the target slot"
    );
}

#[test]
fn a_gate_pauses_the_run_until_approved() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness.fake.calls.is_empty(), "the gate stops the dispatch");
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.gate_step.as_deref(), Some("one"));
    assert!(harness
        .engine
        .approve(&id, Some("ok".into()), harness.now, &harness.clock)
        .is_some());
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "approval resumes the dispatch");
    harness.fake.complete(json!("done"));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.approve_note.as_deref(), Some("ok"));
    assert!(record.approved_at.is_some());
}

#[test]
fn a_paused_run_does_not_hold_a_run_slot() {
    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let gated = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let plain = json!({"steps": [{"id": "other", "target": "a.get"}]});
    harness.submit("f1", gated, json!({}), Value::Null);
    harness.submit("f2", plain, json!({}), Value::Null);
    // First pass pauses f1; the next admission sees the freed slot.
    harness.tick();
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the paused run does not hold the only slot"
    );
    let states: Vec<RunState> = harness.engine.list().iter().map(|run| run.state).collect();
    assert!(states.contains(&RunState::Paused));
}

#[test]
fn a_pause_timeout_cancels_the_run() {
    let mut settings = settings();
    settings.flow_pause_timeout_secs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused
    );
    harness.now = Now::at(harness.now.mono_ms + 1_500, harness.now.epoch_secs + 1);
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Cancelled);
    assert!(record.finished_at.is_some());
}

#[test]
fn approving_a_run_that_is_not_paused_is_rejected() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness
        .engine
        .approve(&id, None, harness.now, &harness.clock)
        .is_none());
    assert!(harness
        .engine
        .approve("missing", None, harness.now, &harness.clock)
        .is_none());
}

#[test]
fn every_gate_pauses_once() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "one", "target": "a.get", "gate": true},
        {"id": "two", "target": "a.get", "needs": ["one"], "gate": true}
    ]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness
            .engine
            .get(&id)
            .expect("record")
            .gate_step
            .as_deref(),
        Some("one")
    );
    harness
        .engine
        .approve(&id, None, harness.now, &harness.clock);
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.gate_step.as_deref(), Some("two"));
    harness
        .engine
        .approve(&id, None, harness.now, &harness.clock);
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.approvals.len(), 2, "每条闸门各留一条批准记录");
}

#[test]
fn a_paused_run_still_enforces_in_flight_deadlines() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "slow", "target": "a.get", "timeout": 1},
        {"id": "gate", "target": "a.get", "gate": true}
    ]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "slow is in flight");
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused
    );
    harness.now = Now::at(harness.now.mono_ms + 1_500, harness.now.epoch_secs + 1);
    harness.tick();
    assert!(
        harness.fake.calls[0].token.is_cancelled(),
        "the in-flight call still hits its own deadline while paused"
    );
}

#[test]
fn approving_with_no_free_slot_is_refused() {
    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let gated = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let plain = json!({"steps": [{"id": "other", "target": "a.get"}]});
    let gated_id = harness.submit("f1", gated, json!({}), Value::Null);
    harness.submit("f2", plain, json!({}), Value::Null);
    harness.tick();
    harness.tick();
    assert!(
        harness
            .engine
            .approve(&gated_id, None, harness.now, &harness.clock)
            .is_none(),
        "no capacity: approving would exceed flow_max_runs"
    );
    harness.fake.complete(json!("ok"));
    harness.tick();
    assert!(
        harness
            .engine
            .approve(&gated_id, None, harness.now, &harness.clock)
            .is_some(),
        "the slot freed by the finished run lets the gate resume"
    );
}

#[test]
fn a_repeat_gets_a_fresh_retry_budget_each_round() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "poll", "target": "a.get", "repeat": repeat_until()}]});
    harness.submit("f", flow, json!({}), Value::Null);
    for _ in 0..2 {
        harness.tick();
        harness.fake.complete(json!({"done": false}));
    }
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Timeout,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "timed out",
    ));
    harness.tick();
    harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "round 3 still has its own retry budget"
    );
    harness.fake.complete(json!({"done": true}));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].repeat_.as_ref().expect("repeat").rounds, 3);
}

#[test]
fn pause_time_does_not_count_against_the_wall_clock() {
    let mut settings = settings();
    settings.flow_max_run_secs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused
    );
    harness.now = Now::at(harness.now.mono_ms + 5_000, harness.now.epoch_secs + 5);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused,
        "a paused run is never wall-clock cancelled"
    );
    harness
        .engine
        .approve(&id, None, harness.now, &harness.clock);
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn a_tolerated_loop_failure_marks_a_capability_flow_partial() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2]},
        "steps": [
            {"id": "each", "target": "a.get",
             "loop": {"over": {"$from": "/const/items"}, "max": 2, "parallel": 2,
                      "max_failures": 1}},
            {"id": "done", "target": "a.get", "needs": ["each"], "output": {"ok": true}}
        ],
        "capability": {"name": "run", "desc": "d", "output": "done",
                       "effect": "read", "idempotent": true}
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "both items in flight");
    harness.fake.fail_at(
        0,
        Failure::new(
            crate::kernel::failure::Class::ImplementationError,
            crate::kernel::failure::Retry::Never,
            "bad item",
        ),
    );
    harness.tick();
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    harness.fake.complete_at(0, json!("ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        record.partial,
        "a tolerated loop failure is visible on a capability flow too"
    );
}

#[test]
fn a_continue_step_failure_reaches_a_best_effort_join_as_failed() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [
        {"id": "bad", "target": "a.get", "on_error": "continue"},
        {"id": "after", "target": "a.get", "needs": ["bad"],
         "join": {"mode": "best_effort"},
         "input": {"seen": {"$default": [{"$from": "/steps/bad/output"}, "missing"]}}}
    ]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "nope",
    ));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "best_effort still runs");
    assert_eq!(harness.fake.calls[0].arguments, json!({"seen": "missing"}));
    harness.fake.complete(json!("ok"));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.partial);
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(record.steps[1].state, StepState::Succeeded);
}

#[test]
fn a_failed_loop_item_still_consumes_the_step_budget() {
    let mut settings = settings();
    settings.flow_max_steps_per_run = Some(2);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "const": {"items": [1, 2, 3]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3, "max_failures": 3}
        }]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "bad item",
    ));
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    harness.tick();
    match harness.reply() {
        Err(failure) => assert!(
            failure.detail.contains("flow_max_steps_per_run"),
            "the failed item consumed one step call: {}",
            failure.detail
        ),
        other => panic!("unexpected reply: {other:?}"),
    }
}

fn repeat_until() -> Value {
    json!({"max": 5, "until": {"$eq": [{"$from": "/reply/done"}, true]}})
}

#[test]
fn a_repeat_stops_on_the_first_round_when_until_holds() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "poll", "target": "a.get",
                                 "repeat": repeat_until()}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"done": true, "n": 1}));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("{\"done\":true,\"n\":1}")
    );
    assert_eq!(record.steps[0].repeat_.as_ref().expect("repeat").rounds, 1);
}

#[test]
fn a_repeat_returns_the_last_reply() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "poll", "target": "a.get",
                                 "repeat": repeat_until()}]});
    harness.submit("f", flow, json!({}), Value::Null);
    for round in 1..=3 {
        harness.tick();
        assert_eq!(harness.fake.calls.len(), 1, "round {round}");
        let done = round == 3;
        harness.fake.complete(json!({"done": done, "n": round}));
    }
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("{\"done\":true,\"n\":3}")
    );
    assert_eq!(record.steps[0].repeat_.as_ref().expect("repeat").rounds, 3);
}

#[test]
fn a_repeat_fails_when_until_never_holds() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "poll", "target": "a.get",
                                 "repeat": {"max": 2,
                                            "until": {"$eq": [{"$from": "/reply/done"}, true]}}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    for _ in 0..2 {
        harness.tick();
        harness.fake.complete(json!({"done": false}));
    }
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert!(
        record.steps[0]
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("repeat.until")),
        "detail names the exhausted condition: {:?}",
        record.steps[0].detail
    );
    assert_eq!(record.steps[0].repeat_.as_ref().expect("repeat").rounds, 2);
}

#[test]
fn a_repeat_waits_interval_ms_between_rounds() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "poll", "target": "a.get",
                                 "repeat": {"max": 5, "interval_ms": 1000,
                                            "until": {"$eq": [{"$from": "/reply/done"}, true]}}}]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"done": false}));
    harness.tick();
    assert!(
        harness.fake.calls.is_empty(),
        "the interval holds the next round"
    );
    harness.now = Now::at(harness.now.mono_ms + 1_001, harness.now.epoch_secs + 1);
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the next round starts after the interval"
    );
    harness.fake.complete(json!({"done": true}));
    harness.tick();
    assert_eq!(
        harness
            .engine
            .list()
            .into_iter()
            .next()
            .expect("record")
            .state,
        RunState::Succeeded
    );
}

#[test]
fn a_cached_step_reuses_the_first_run_output() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "cache": true,
                                 "input": {"x": {"$from": "/input/x"}},
                                 "output": {"v": {"$from": "/reply/v"}}}]});
    harness.submit("f", flow.clone(), json!({"kind": "flow"}), json!({"x": 1}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"v": 7}));
    harness.tick();
    let first = harness.engine.list().into_iter().next().expect("record");
    assert!(!first.steps[0].cached);

    let id = harness.submit("f", flow, json!({"kind": "flow"}), json!({"x": 1}));
    harness.tick();
    assert!(
        harness.fake.calls.is_empty(),
        "the second run hits the cache"
    );
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.steps[0].cached);
    assert_eq!(record.steps[0].output_preview.as_deref(), Some("{\"v\":7}"));
}

#[test]
fn a_cached_step_misses_when_the_service_version_changes() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.fake.version = Some("1.0.0".into());
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "cache": true}]});
    harness.submit("f", flow.clone(), json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();

    harness.fake.version = Some("1.1.0".into());
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "an upgraded service must not reuse the old output"
    );
    harness.fake.complete(json!({"v": 2}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(!record.steps[0].cached);
}

#[test]
fn a_cache_hit_does_not_release_a_live_target_slot() {
    let mut settings = settings();
    let mut limits = std::collections::BTreeMap::new();
    limits.insert("a".to_string(), 1);
    settings.flow_target_concurrency = Some(limits);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    // 第一次只跑 b，把它的缓存条目建好。
    let warm = json!({"steps": [{"id": "b", "target": "a.get", "cache": true}]});
    harness.submit("f", warm, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();
    assert!(harness.engine.target_in_flight().is_empty());

    // 第二次 a 真调用占住唯一名额，b 命中：命中不能把 a 的名额释放掉。
    let flow = json!({"steps": [
        {"id": "a", "target": "a.get"},
        {"id": "b", "target": "a.get", "cache": true}
    ]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.target_in_flight().get("a"),
        Some(&1),
        "the hit must not release the live call's slot"
    );
    harness.fake.complete(json!({"v": 2}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.steps[1].cached);
    assert!(harness.engine.target_in_flight().is_empty());
}

#[test]
fn a_cached_loop_reuses_each_item() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"const": {"items": [1, 2]}, "steps": [{
        "id": "each", "target": "a.get", "cache": true,
        "loop": {"over": {"$from": "/const/items"}, "max": 2, "parallel": 2},
        "input": {"item": {"$from": "/item"}}
    }]});
    harness.submit("f", flow.clone(), json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2);
    harness.fake.complete_at(0, json!({"v": 1}));
    harness.tick();
    harness.fake.complete_at(0, json!({"v": 2}));
    harness.tick();

    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        0,
        "both loop items hit their own cache entry"
    );
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("[{\"v\":1},{\"v\":2}]")
    );
}

#[test]
fn a_reduce_over_limit_fails_the_step_as_implementation_error() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let numbers: Vec<Value> = (0..1001).map(|n| json!(n)).collect();
    let flow = json!({
        "const": {"numbers": numbers},
        "steps": [{"id": "one", "target": "a.get",
                   "input": {"sum": {"$reduce": [{"$from": "/const/numbers"}, 0,
                                                 {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}]}}}]
    });
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness.fake.calls.is_empty(), "the step never dispatches");
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(
        record.steps[0].class.as_deref(),
        Some("implementation_error")
    );
    assert_eq!(
        record.steps[0].attempts, 0,
        "an input error is never retried"
    );
}

#[test]
fn an_unsafe_retryable_failure_is_not_retried() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Write, false);
    let flow = json!({"steps": [step("run", "a.get")]});
    harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Busy,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "busy",
    ));
    harness.tick();
    assert!(
        harness.fake.calls.is_empty(),
        "a non-idempotent write is not retried"
    );
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 1);
}

#[test]
fn a_safe_failure_is_retried_three_times_then_fails() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [step("run", "a.get")]});
    harness.submit("f", flow, json!({}), Value::Null);
    for attempt in 1..=3 {
        harness.tick();
        assert_eq!(harness.fake.calls.len(), 1, "attempt {attempt}");
        harness.fake.fail(Failure::new(
            crate::kernel::failure::Class::Timeout,
            crate::kernel::failure::Retry::After(Duration::from_millis(10)),
            "timed out",
        ));
        // The next tick applies the completion and schedules the backoff; time
        // must pass after that tick for the retry to become due.
        harness.tick();
        harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    }
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].attempts, 3);
}

#[test]
fn a_failed_step_keeps_its_failure_detail() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "file not found under any root: missing.txt",
    ));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(
        record.steps[0].detail.as_deref(),
        Some("file not found under any root: missing.txt"),
        "the record must carry the failure detail, not only its class"
    );
}

#[test]
fn a_retry_that_succeeds_drops_the_old_failure_detail() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::Timeout,
        crate::kernel::failure::Retry::After(Duration::from_millis(10)),
        "timed out",
    ));
    harness.tick();
    harness.now = Now::at(harness.now.mono_ms + 100, harness.now.epoch_secs);
    harness.tick();
    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].detail, None,
        "a step that succeeded on retry must not keep the earlier failure detail"
    );
}

#[test]
fn cancelling_a_queued_run_replies_cancelled() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let id = harness.submit(
        "f",
        json!({"steps": [step("run", "a.get")]}),
        json!({}),
        Value::Null,
    );
    assert!(harness.engine.cancel(&id, &harness.clock));
    assert!(
        matches!(harness.reply(), Err(failure) if failure.class == crate::kernel::failure::Class::Cancelled)
    );
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Cancelled
    );
    harness.tick();
    assert!(harness.fake.calls.is_empty());
}

#[test]
fn a_changed_definition_cancels_a_queued_run() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [step("run", "a.get")]});
    let binding = json!({"steps": [step("run", "a.get")]});
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.fake.binding = Some(json!({"steps": [step("other", "a.get")]}));
    harness.tick();
    assert!(harness.fake.calls.is_empty());
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Cancelled);
    assert!(
        matches!(harness.reply(), Err(failure) if failure.class == crate::kernel::failure::Class::Cancelled)
    );
}

fn child_wire(harness: &mut Harness) -> Box<dyn crate::kernel::contract::Wire> {
    child_wire_with(
        harness,
        json!({
            "steps": [step("run", "a.get")],
            "capability": {"name": "run", "desc": "d", "output": "run",
                           "effect": "read", "idempotent": true}
        }),
    )
}

fn child_wire_with(harness: &mut Harness, flow: Value) -> Box<dyn crate::kernel::contract::Wire> {
    use crate::kernel::contract::{Capability, CapabilityName, ImplRef};
    use crate::kernel::registry::Carrier;

    let contract = crate::kernel::registry::contract_for(
        "child",
        "1.0.0",
        vec![Capability {
            name: CapabilityName::new("run"),
            stream: false,
            desc: "d".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
        }],
        Carrier::Launcher,
        &crate::platform::limits::test_default(),
    );
    let launcher = harness.engine.handle().launcher();
    let wire = launcher
        .launch(
            &contract,
            &ImplRef {
                tag: crate::kernel::registry::COMPOSITE_TAG.into(),
                binding: flow.clone(),
            },
        )
        .expect("launch");
    harness.fake.binding = Some(flow);
    wire
}

#[test]
fn dispatch_passes_the_parent_run_and_step_to_the_carrier() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    let parent = harness.fake.last_parent.clone().expect("parent ref");
    assert_eq!(parent.run, id);
    assert_eq!(parent.step, "one");
}

#[test]
fn a_child_run_records_its_parent_run_and_step() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire(&mut harness);
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent-1".into(),
            step: "call-child".into(),
        });
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.parent_run.as_deref(), Some("parent-1"));
    assert_eq!(child.parent_step.as_deref(), Some("call-child"));
    assert_eq!(child.state, RunState::Succeeded);
}

#[test]
fn a_cancelled_parent_token_cancels_the_child_run() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire(&mut harness);
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent-1".into(),
            step: "call-child".into(),
        });
    let cancel = invocation.cancel.clone();
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    cancel.cancel();
    harness.tick();
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.state, RunState::Cancelled);
    match harness.reply() {
        Err(failure) => {
            assert_eq!(failure.class, crate::kernel::failure::Class::Cancelled);
            assert!(
                failure.detail.contains("parent run cancelled"),
                "{}",
                failure.detail
            );
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn a_child_run_starts_while_the_root_limit_is_full() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let root = harness.submit(
        "root",
        json!({"steps": [{"id": "one", "target": "a.get"}]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the root holds the only slot");

    let mut wire = child_wire(&mut harness);
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: root,
            step: "one".into(),
        });
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        2,
        "a child run is not blocked by flow_max_runs"
    );
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.state, RunState::Running);

    // 根与子都能完成：先结根，再结子。
    harness.fake.complete_at(0, json!({"ok": 1}));
    harness.tick();
    harness.fake.complete_at(0, json!({"ok": 2}));
    harness.tick();
    let runs = harness.engine.list();
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == RunState::Succeeded)
            .count(),
        2,
        "{runs:?}"
    );
}

#[test]
fn approving_a_paused_run_respects_the_root_limit_only_for_roots() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let gated = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let paused_root = harness.submit("f", gated.clone(), json!({}), Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.get(&paused_root).expect("record").state,
        RunState::Paused
    );
    // 占住唯一的根名额。
    harness.submit(
        "g",
        json!({"steps": [{"id": "one", "target": "a.get"}]}),
        json!({}),
        Value::Null,
    );
    harness.tick();
    // 暂停不占名额，但批准要重新占——根名额已满，拒绝。
    assert!(harness
        .engine
        .approve(&paused_root, None, harness.now, &harness.clock)
        .is_none());
    assert_eq!(
        harness.engine.get(&paused_root).expect("record").state,
        RunState::Paused
    );

    // 子 run 的批准不看根名额。
    let mut wire = child_wire_with(&mut harness, gated);
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent".into(),
            step: "one".into(),
        });
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    let child_id = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record")
        .id;
    assert_eq!(
        harness.engine.get(&child_id).expect("record").state,
        RunState::Paused
    );
    assert!(
        harness
            .engine
            .approve(&child_id, None, harness.now, &harness.clock)
            .is_some(),
        "a child run is not gated by flow_max_runs"
    );
}

#[test]
fn a_second_root_run_waits_for_the_root_limit() {
    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    harness.submit("f", flow.clone(), json!({}), Value::Null);
    harness.submit("g", flow, json!({}), Value::Null);
    harness.tick();
    let runs = harness.engine.list();
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == RunState::Running)
            .count(),
        1,
        "{runs:?}"
    );
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == RunState::Queued)
            .count(),
        1,
        "{runs:?}"
    );
    assert_eq!(harness.fake.calls.len(), 1);
}

#[test]
fn two_parents_calling_the_same_child_flow_serialize() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut settings = settings();
    settings.flow_runs_per_flow = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut first = child_wire(&mut harness);
    let mut second = child_wire(&mut harness);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    let other_slot: Arc<Mutex<Option<Result<Reply, Failure>>>> = Arc::new(Mutex::new(None));
    let other = other_slot.clone();
    let second_done: ReplySink = Box::new(move |outcome| {
        *other.lock().expect("reply slot") = Some(outcome);
    });
    let parent = |step: &str| {
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent".into(),
            step: step.into(),
        })
    };
    first.call(parent("one"), None, done).expect("queued");
    second
        .call(parent("two"), None, second_done)
        .expect("queued");
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "runs_per_flow=1 serializes children"
    );
    let runs = harness.engine.list();
    assert_eq!(
        runs.iter()
            .filter(|run| run.state == RunState::Queued)
            .count(),
        1,
        "{runs:?}"
    );
    harness.fake.complete(json!({"ok": 1}));
    // 第一轮结算并移除，下一轮准入放行第二个子 run。
    harness.tick();
    harness.tick();
    let runs = harness.engine.list();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the second child starts after the first finishes: {runs:?}"
    );
}

#[test]
fn a_paused_child_is_cancelled_by_its_parent() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire_with(
        &mut harness,
        json!({
            "steps": [{"id": "run", "target": "a.get", "gate": true}],
            "capability": {"name": "run", "desc": "d", "output": "run",
                           "effect": "read", "idempotent": true}
        }),
    );
    let invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(ParentRef {
            run: "parent-1".into(),
            step: "call-child".into(),
        });
    let cancel = invocation.cancel.clone();
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(invocation, None, done).expect("queued");
    harness.tick();
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.state, RunState::Paused);
    cancel.cancel();
    harness.tick();
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.is_some())
        .expect("child record");
    assert_eq!(child.state, RunState::Cancelled);
}

#[test]
fn a_queued_child_is_cancelled_before_admission() {
    use crate::kernel::contract::{Invocation, ParentRef};

    let mut settings = settings();
    settings.flow_max_runs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    // 第一个子 run 占住唯一名额。
    let mut first = child_wire(&mut harness);
    let mut second = child_wire(&mut harness);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    let other_slot: Arc<Mutex<Option<Result<Reply, Failure>>>> = Arc::new(Mutex::new(None));
    let other = other_slot.clone();
    let second_done: ReplySink = Box::new(move |outcome| {
        *other.lock().expect("reply slot") = Some(outcome);
    });
    let parent = ParentRef {
        run: "parent-1".into(),
        step: "call-child".into(),
    };
    let first_invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(parent.clone());
    let second_invocation =
        Invocation::new("run", json!({}), Duration::from_secs(5)).with_parent(parent);
    let second_cancel = second_invocation.cancel.clone();
    first.call(first_invocation, None, done).expect("queued");
    second
        .call(second_invocation, None, second_done)
        .expect("queued");
    harness.tick();
    // 让第一个子 run 的调用保持 in-flight，第二个还排在队列里。
    assert_eq!(harness.fake.calls.len(), 1);
    second_cancel.cancel();
    harness.tick();
    let runs = harness.engine.list();
    assert!(
        runs.iter()
            .any(|run| run.state == RunState::Cancelled && run.parent_run.is_some()),
        "{runs:?}"
    );
}

#[test]
fn a_child_failure_reaches_the_parent_verbatim() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire(&mut harness);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(
        crate::kernel::contract::Invocation::new("run", json!({}), Duration::from_secs(5)),
        None,
        done,
    )
    .expect("queued");
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "boom",
    ));
    harness.tick();
    match harness.reply() {
        Err(failure) => {
            assert_eq!(
                failure.class,
                crate::kernel::failure::Class::ImplementationError
            );
            assert_eq!(failure.detail, "boom");
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn stopping_a_child_names_it_in_the_parent_failure() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut wire = child_wire(&mut harness);
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    wire.call(
        crate::kernel::contract::Invocation::new("run", json!({}), Duration::from_secs(5)),
        None,
        done,
    )
    .expect("queued");
    harness.tick();
    let child_id = harness
        .engine
        .list()
        .into_iter()
        .next()
        .expect("child record")
        .id;
    assert!(harness.engine.cancel(&child_id, &harness.clock));
    harness.tick();
    match harness.reply() {
        Err(failure) => {
            assert_eq!(failure.class, crate::kernel::failure::Class::Cancelled);
            assert!(
                failure.detail.contains(&child_id),
                "the parent step names the stopped child: {}",
                failure.detail
            );
        }
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn the_composite_wire_queues_and_replies_through_the_engine() {
    use crate::kernel::contract::{Capability, CapabilityName, ImplRef, Invocation};
    use crate::kernel::registry::Carrier;

    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let contract = crate::kernel::registry::contract_for(
        "f",
        "1.0.0",
        vec![Capability {
            name: CapabilityName::new("run"),
            stream: false,
            desc: "d".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
        }],
        Carrier::Launcher,
        &crate::platform::limits::test_default(),
    );
    let launcher = harness.engine.handle().launcher();
    let mut wire = launcher
        .launch(
            &contract,
            &ImplRef {
                tag: crate::kernel::registry::COMPOSITE_TAG.into(),
                binding: flow.clone(),
            },
        )
        .expect("launch");
    let slot = harness.reply.clone();
    let done: ReplySink = Box::new(move |outcome| {
        *slot.lock().expect("reply slot") = Some(outcome);
    });
    harness.fake.binding = Some(flow);
    wire.call(
        Invocation::new("run", json!({"in": 1}), Duration::from_secs(5)),
        None,
        done,
    )
    .expect("queued");
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"ok": 1})),
        other => panic!("unexpected reply: {other:?}"),
    }
}

#[test]
fn a_full_queue_answers_busy() {
    let mut harness = Harness::new(Settings {
        flow_queue: Some(1),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [step("run", "a.get")]});
    let binding = json!({"steps": [step("run", "a.get")]});
    let parsed =
        crate::orchestrate::parse(&flow, &crate::platform::limits::test_default()).expect("flow");
    let first = harness.engine.submit(
        "f".into(),
        parsed.clone(),
        binding.clone(),
        Value::Null,
        Trigger::Manual { source: "t".into() },
        None,
        &harness.clock,
    );
    assert!(first.is_ok());
    let second = harness.engine.submit(
        "f".into(),
        parsed,
        binding,
        Value::Null,
        Trigger::Manual { source: "t".into() },
        None,
        &harness.clock,
    );
    assert!(matches!(second, Err(failure) if failure.class == crate::kernel::failure::Class::Busy));
}

#[test]
fn an_output_budget_failure_ends_the_run_and_replies() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    harness.submit(
        "f",
        flow,
        json!({"steps": [step("run", "a.get")]}),
        Value::Null,
    );
    harness.tick();
    harness.fake.complete(json!("x".repeat(9 * 1024 * 1024)));
    harness.tick();
    match harness.reply() {
        Err(failure) => assert_eq!(
            failure.class,
            crate::kernel::failure::Class::ImplementationError
        ),
        other => panic!("budget failure must reply: {other:?}"),
    }
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert!(record.error.is_some());
}

#[test]
fn a_step_deadline_fails_the_step_with_timeout() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Write, false);
    let flow = json!({"steps": [{"id": "run", "target": "a.get", "timeout": 1}]});
    harness.submit(
        "f",
        flow,
        json!({"steps": [step("run", "a.get")]}),
        Value::Null,
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    // Let the deadline pass; the carrier never completes.
    harness.now = Now::at(harness.now.mono_ms + 2_000, harness.now.epoch_secs);
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].class.as_deref(), Some("timeout"));
}

impl Harness {
    fn arm(&mut self, id: &str, flow: Value) {
        let parsed = crate::orchestrate::parse(&flow, &crate::platform::limits::test_default())
            .expect("valid flow");
        self.fake.binding = Some(flow.clone());
        self.engine.arm(id, parsed, flow, self.now, &self.clock);
    }

    fn advance(&mut self, secs: u64) {
        self.now = Now::at(self.now.mono_ms + secs * 1000, self.now.epoch_secs + secs);
    }

    fn flow_log(&self) -> String {
        std::fs::read_to_string(self._dir.0.join("logs").join("flows.log")).unwrap_or_default()
    }
}

fn timer_flow(triggers: Value) -> Value {
    json!({
        "steps": [step("run", "a.get")],
        "triggers": triggers
    })
}

#[test]
fn an_interval_trigger_fires_one_interval_after_arming() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.arm(
        "f",
        timer_flow(json!([{"id": "t", "kind": "interval", "every_secs": 60}])),
    );
    harness.tick();
    assert!(harness.engine.list().is_empty(), "not due yet");
    harness.advance(60);
    harness.tick();
    let records = harness.engine.list();
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(
        records[0].trigger,
        Trigger::Timer {
            schedule: "t".into()
        }
    );
    assert_eq!(records[0].flow, "f");
    let view = harness
        .engine
        .trigger_views("f", harness.now)
        .expect("armed");
    assert_eq!(view[0].last_run, Some(harness.now.epoch_secs));
}

#[test]
fn a_due_trigger_skips_while_its_previous_run_is_active() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.arm(
        "f",
        timer_flow(json!([{"id": "t", "kind": "interval", "every_secs": 60}])),
    );
    harness.advance(60);
    harness.tick();
    assert_eq!(harness.engine.list().len(), 1);
    assert_eq!(harness.fake.calls.len(), 1, "the run is active");
    harness.advance(60);
    harness.tick();
    assert_eq!(
        harness.engine.list().len(),
        1,
        "the overlapping fire is skipped"
    );
    assert!(
        harness.flow_log().contains("skipped"),
        "{}",
        harness.flow_log()
    );
}

#[test]
fn different_triggers_do_not_skip_each_other() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.arm(
        "f",
        timer_flow(json!([
            {"id": "a", "kind": "interval", "every_secs": 60},
            {"id": "b", "kind": "interval", "every_secs": 60}
        ])),
    );
    harness.advance(60);
    harness.tick();
    let records = harness.engine.list();
    assert_eq!(records.len(), 2, "{records:?}");
    let mut schedules: Vec<&str> = records
        .iter()
        .filter_map(|record| match &record.trigger {
            Trigger::Timer { schedule } => Some(schedule.as_str()),
            _ => None,
        })
        .collect();
    schedules.sort_unstable();
    assert_eq!(schedules, vec!["a", "b"]);
}

#[test]
fn a_reload_rearms_to_the_new_plan_without_firing_at_the_old_deadline() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.arm(
        "f",
        timer_flow(json!([{"id": "t", "kind": "interval", "every_secs": 60}])),
    );
    harness.advance(30);
    let changed = timer_flow(json!([{"id": "t", "kind": "interval", "every_secs": 120}]));
    harness.arm("f", changed.clone());
    assert_eq!(harness.engine.armed_binding("f"), Some(&changed));
    harness.advance(30);
    harness.tick();
    assert!(
        harness.engine.list().is_empty(),
        "the old plan's deadline is gone"
    );
    harness.advance(90);
    harness.tick();
    assert_eq!(harness.engine.list().len(), 1, "the new deadline fires");
}

#[test]
fn next_trigger_wait_reports_the_nearest_deadline() {
    let mut harness = Harness::new(settings());
    harness.arm(
        "a",
        timer_flow(json!([{"id": "fast", "kind": "interval", "every_secs": 60}])),
    );
    harness.arm(
        "b",
        timer_flow(json!([{"id": "slow", "kind": "interval", "every_secs": 300}])),
    );
    assert_eq!(harness.engine.next_trigger_wait(harness.now), Some(60_000));
    harness.advance(30);
    assert_eq!(harness.engine.next_trigger_wait(harness.now), Some(30_000));
    harness.engine.disarm("a", &harness.clock);
    assert_eq!(harness.engine.next_trigger_wait(harness.now), Some(270_000));
    harness.engine.disarm("b", &harness.clock);
    assert_eq!(harness.engine.next_trigger_wait(harness.now), None);
}

#[test]
fn on_complete_receives_the_run_scope_and_rewrites_the_record() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true},
        "steps": [step("run", "a.get")],
        "on_complete": {"target": "mailer.send", "input": {
            "id": {"$from": "/run/id"},
            "state": {"$from": "/run/state"},
            "result": {"$from": "/run/result"},
            "bytes": {"$from": "/run/result_bytes"},
            "preview": {"$from": "/run/result_preview"},
            "output": {"$from": "/steps/run/output"}
        }}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"ok": 1})),
        other => panic!("unexpected reply: {other:?}"),
    }
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "the notification is dispatched after the caller's reply"
    );
    let arguments = harness.fake.calls[0].arguments.clone();
    assert_eq!(arguments["id"], json!(id));
    assert_eq!(arguments["state"], json!("succeeded"));
    assert_eq!(arguments["result"], json!({"ok": 1}));
    assert_eq!(arguments["output"], json!({"ok": 1}));
    assert_eq!(
        arguments["bytes"],
        json!(serde_json::to_vec(&json!({"ok": 1})).expect("bytes").len())
    );
    assert_eq!(arguments["preview"], json!("{\"ok\":1}"));

    harness.fake.complete(json!({"delivered": true}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    let notification = record.notification.expect("notification");
    assert_eq!(notification.kind, NotificationKind::Complete);
    assert_eq!(notification.target, "mailer.send");
    assert_eq!(notification.state, NotificationState::Succeeded);
    assert_eq!(notification.attempts, 1);
    assert!(notification.finished_at.is_some());
    assert_eq!(
        notification.output_bytes,
        Some(
            serde_json::to_vec(&json!({"delivered": true}))
                .expect("bytes")
                .len()
        )
    );
}

#[test]
fn a_run_without_a_hook_has_no_notification() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let id = harness.submit("f", timer_flow(json!([])), json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({}));
    harness.tick();
    let _ = harness.reply();
    assert!(harness
        .engine
        .get(&id)
        .expect("record")
        .notification
        .is_none());
}

#[test]
fn a_failed_run_notifies_on_error_and_keeps_the_terminal_state() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_error": {"target": "mailer.send", "input": {
            "class": {"$from": "/run/error/class"},
            "detail": {"$default": [{"$from": "/run/error/detail"}, "none"]}
        }}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.fail(Failure::new(
        Class::ImplementationError,
        Retry::Never,
        "boom",
    ));
    harness.tick();
    assert!(harness.reply().is_err());
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(harness.fake.calls[0].capability, "send");
    assert_eq!(
        harness.fake.calls[0].arguments["class"],
        json!("implementation_error")
    );
    assert_eq!(harness.fake.calls[0].arguments["detail"], json!("boom"));

    harness.fake.complete(json!({}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Failed, "the run stays failed");
    let notification = record.notification.expect("notification");
    assert_eq!(notification.kind, NotificationKind::Error);
    assert_eq!(notification.state, NotificationState::Succeeded);
}

#[test]
fn a_safe_notification_retries_three_times_with_backoff() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_complete": {"target": "mailer.send"}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({}));
    harness.fake.fail_next = Some(Failure::new(
        Class::Timeout,
        Retry::After(Duration::from_secs(1)),
        "mail busy",
    ));
    harness.tick();
    let _ = harness.reply();
    for attempt in 1..=2 {
        let notification = harness
            .engine
            .get(&id)
            .expect("record")
            .notification
            .expect("notification");
        assert_eq!(notification.attempts, attempt, "attempt {attempt}");
        assert_eq!(notification.state, NotificationState::Pending);
        harness.advance(1);
        harness.fake.fail_next = Some(Failure::new(
            Class::Timeout,
            Retry::After(Duration::from_secs(1)),
            "mail busy",
        ));
        harness.tick();
    }
    let notification = harness
        .engine
        .get(&id)
        .expect("record")
        .notification
        .expect("notification");
    assert_eq!(
        notification.attempts, 3,
        "three attempts including the first"
    );
    assert_eq!(notification.state, NotificationState::Failed);
    assert_eq!(notification.class.as_deref(), Some("timeout"));
}

#[test]
fn a_non_idempotent_write_notification_is_attempted_once() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Write, false);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_complete": {"target": "mailer.send"}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({}));
    harness.fake.fail_next = Some(Failure::new(
        Class::Timeout,
        Retry::After(Duration::from_secs(1)),
        "mail busy",
    ));
    harness.tick();
    let _ = harness.reply();
    harness.advance(5);
    harness.tick();
    let notification = harness
        .engine
        .get(&id)
        .expect("record")
        .notification
        .expect("notification");
    assert_eq!(notification.attempts, 1);
    assert_eq!(notification.state, NotificationState::Failed);
    assert!(
        harness.flow_log().contains("notification failed"),
        "{}",
        harness.flow_log()
    );
}

#[test]
fn a_rejected_notification_records_the_rejection_code_not_a_class() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_complete": {"target": "mailer.send"}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({}));
    harness.fake.reject_next = Some(Rejection::BadArguments {
        detail: "arguments too large".into(),
    });
    harness.tick();
    let _ = harness.reply();
    let notification = harness
        .engine
        .get(&id)
        .expect("record")
        .notification
        .expect("notification");
    assert_eq!(notification.state, NotificationState::Failed);
    assert_eq!(notification.rejection.as_deref(), Some("bad_arguments"));
    assert_eq!(notification.class, None);
    assert_eq!(notification.attempts, 0, "a rejection was never attempted");
}

#[test]
fn a_cancelled_run_notifies_on_error_with_the_cancelled_class() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_error": {"target": "mailer.send", "input": {
            "class": {"$from": "/run/error/class"},
            "state": {"$from": "/run/state"}
        }}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness.engine.cancel(&id, &harness.clock));
    // The cancelled step's call is already dead; only the notification remains.
    harness.fake.calls.clear();
    harness.advance(1);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the on_error call");
    assert_eq!(harness.fake.calls[0].capability, "send");
    assert_eq!(harness.fake.calls[0].arguments["class"], json!("cancelled"));
    assert_eq!(harness.fake.calls[0].arguments["state"], json!("cancelled"));

    harness.fake.complete(json!({}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Cancelled);
    assert_eq!(
        record.notification.expect("notification").state,
        NotificationState::Succeeded
    );
}

#[test]
fn a_notification_reads_a_step_output_beyond_the_record_preview() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_complete": {"target": "mailer.send", "input": {
            "output": {"$from": "/steps/run/output"}
        }}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    let big = "x".repeat(9 * 1024);
    harness.fake.complete(json!(big.clone()));
    harness.tick();
    let _ = harness.reply();
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(
        harness.fake.calls[0].arguments["output"],
        json!(big),
        "the hook reads the full output, not the 8 KiB record preview"
    );
    harness.fake.complete(json!({}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert!(
        record.steps[0].truncated,
        "the file record still keeps only the preview"
    );
}

#[test]
fn a_partial_success_still_notifies_on_complete() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("b.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true},
        "steps": [
            step("run", "a.get"),
            {"id": "optional", "target": "b.get", "when": false}
        ],
        "on_complete": {"target": "mailer.send", "input": {
            "state": {"$from": "/run/state"},
            "partial": {"$from": "/run/partial"}
        }}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "the skipped step never calls");
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    let _ = harness.reply();
    assert_eq!(harness.fake.calls.len(), 1, "the notification call");
    assert_eq!(harness.fake.calls[0].capability, "send");
    assert_eq!(harness.fake.calls[0].arguments["state"], json!("succeeded"));
    assert_eq!(harness.fake.calls[0].arguments["partial"], json!(true));
    harness.fake.complete(json!({}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.partial);
}

#[test]
fn a_gone_notification_target_settles_failed() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_complete": {"target": "missing.send"}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({}));
    harness.tick();
    let _ = harness.reply();
    let notification = harness
        .engine
        .get(&id)
        .expect("record")
        .notification
        .expect("notification");
    assert_eq!(notification.state, NotificationState::Failed);
    assert!(
        notification
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("is gone")),
        "{notification:?}"
    );
    assert_eq!(notification.attempts, 0);
}

#[test]
fn an_input_evaluation_failure_settles_the_notification_failed() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_complete": {"target": "mailer.send", "input": {
            "v": {"$from": "/run/does-not-exist"}
        }}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({}));
    harness.tick();
    let _ = harness.reply();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(
        record.state,
        RunState::Succeeded,
        "the run state is untouched"
    );
    let notification = record.notification.expect("notification");
    assert_eq!(notification.state, NotificationState::Failed);
    assert_eq!(notification.class.as_deref(), Some("implementation_error"));
    assert!(
        notification
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("does-not-exist")),
        "{notification:?}"
    );
    assert_eq!(notification.attempts, 0);
    assert!(harness.fake.calls.is_empty(), "no call was attempted");
}

#[test]
fn a_shutdown_marks_an_in_flight_notification_failed() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("mailer.send", Effect::Read, true);
    let flow = json!({
        "steps": [step("run", "a.get")],
        "on_complete": {"target": "mailer.send"}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({}));
    harness.tick();
    let _ = harness.reply();
    assert_eq!(harness.fake.calls.len(), 1, "the notification is in flight");

    harness.engine.shutdown(&harness.clock);
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(
        record.state,
        RunState::Succeeded,
        "the run state is untouched"
    );
    let notification = record.notification.expect("notification");
    assert_eq!(notification.state, NotificationState::Failed);
    assert_eq!(notification.detail.as_deref(), Some("daemon stopped"));
}

#[test]
fn stopping_a_flow_disarms_and_cancels_queued_and_running_runs() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.arm(
        "f",
        timer_flow(json!([{"id": "t", "kind": "interval", "every_secs": 60}])),
    );
    harness.advance(60);
    harness.tick();
    let running = harness.engine.list()[0].id.clone();
    assert!(harness.engine.disarm("f", &harness.clock));
    assert!(harness.engine.trigger_views("f", harness.now).is_none());
    let record = harness.engine.get(&running).expect("record");
    assert_eq!(record.state, RunState::Cancelled);
    // A queued manual run for the same flow is cancelled too.
    let queued = harness
        .engine
        .submit_manual(
            "f",
            crate::orchestrate::parse(
                &timer_flow(json!([{"id": "t", "kind": "interval", "every_secs": 60}])),
                &crate::platform::limits::test_default(),
            )
            .expect("flow"),
            json!({}),
            json!({}),
            &harness.clock,
        )
        .expect("queued");
    harness.engine.disarm("f", &harness.clock);
    assert_eq!(
        harness.engine.get(&queued).expect("record").state,
        RunState::Cancelled
    );
}

#[test]
fn a_full_queue_drops_a_timer_fire_instead_of_backpressuring() {
    let mut harness = Harness::new(Settings {
        flow_queue: Some(1),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = timer_flow(json!([{"id": "t", "kind": "interval", "every_secs": 60}]));
    harness.arm("f", flow);
    // Fill the single queue slot with a manual run.
    harness.submit(
        "f",
        timer_flow(json!([{"id": "t", "kind": "interval", "every_secs": 60}])),
        json!({}),
        json!({}),
    );
    harness.advance(60);
    harness.tick();
    assert!(
        harness.flow_log().contains("dropped"),
        "{}",
        harness.flow_log()
    );
}

#[test]
fn map_and_filter_shape_the_entry_output_without_extra_calls() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{
            "id": "run", "target": "svc.version",
            "output": {"rows": {"$map": [
                {"$filter": [
                    [{"name":"a","on":true},{"name":"b","on":false},{"name":"c","on":true}],
                    {"$from": "/item/on"}
                ]},
                {"$from": "/item/name"}
            ]}}
        }],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("shaper", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "one call for the whole map");
    harness.fake.complete(json!({}));
    harness.tick();
    match harness.reply() {
        Ok(Reply::Value(value)) => assert_eq!(value, json!({"rows": ["a", "c"]})),
        other => panic!("unexpected reply: {other:?}"),
    }
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
}

mod checkpoint_tests;
mod events;
