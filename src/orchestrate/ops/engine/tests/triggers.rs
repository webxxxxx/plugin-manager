#![cfg(test)]
//! 触发器的测试。

use super::*;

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
fn a_skipped_branch_is_not_partial_but_still_notifies_on_complete() {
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
    assert_eq!(
        harness.fake.calls[0].arguments["partial"],
        json!(false),
        "a condition skip is not a tolerated failure (#625)"
    );
    harness.fake.complete(json!({}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(!record.partial);
}

#[test]
fn a_tolerated_failure_still_notifies_on_complete() {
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
            {"id": "optional", "target": "b.get", "on_error": "continue"}
        ],
        "on_complete": {"target": "mailer.send", "input": {
            "state": {"$from": "/run/state"},
            "partial": {"$from": "/run/partial"}
        }}
    });
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "both roots dispatch");

    harness.fake.complete_at(0, json!({"ok": 1}));
    harness.fake.fail_at(
        0,
        Failure::new(
            crate::kernel::failure::Class::ImplementationError,
            crate::kernel::failure::Retry::Never,
            "optional boom",
        ),
    );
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

fn timer_flow(triggers: Value) -> Value {
    json!({
        "steps": [step("run", "a.get")],
        "triggers": triggers
    })
}
