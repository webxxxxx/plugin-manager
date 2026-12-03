//! Engine tests with a scripted `StepCalls`: no daemon, no real service.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::kernel::contract::{CancelToken, Effect, Reply, ReplySink};
use crate::orchestrate::model::run::{RunState, SkipReason, StepState, Trigger};
use crate::orchestrate::ops::calls::TargetFacts;
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::platform::settings::Settings;
use crate::platform::test_support::TempDir;

struct Call {
    capability: String,
    arguments: Value,
    done: ReplySink,
}

#[derive(Default)]
struct Fake {
    calls: Vec<Call>,
    effects: BTreeMap<String, TargetFacts>,
    binding: Option<Value>,
    fail_next: Option<Failure>,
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
        let call = self.calls.remove(0);
        (call.done)(Ok(Reply::Value(value)));
    }

    fn fail(&mut self, failure: Failure) {
        let call = self.calls.remove(0);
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

    fn invoke(
        &mut self,
        service: &str,
        capability: &str,
        arguments: Value,
        _timeout: Duration,
        done: ReplySink,
    ) -> Result<CancelToken, Failure> {
        if let Some(failure) = self.fail_next.take() {
            return Err(failure);
        }
        let _ = service;
        self.calls.push(Call {
            capability: capability.to_string(),
            arguments,
            done,
        });
        Ok(CancelToken::default())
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
