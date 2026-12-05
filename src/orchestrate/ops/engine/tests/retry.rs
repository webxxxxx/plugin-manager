#![cfg(test)]
//! 重试与退避测试：从 `execution.rs` 再拆一块，保持 700 行上限。

use super::*;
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
