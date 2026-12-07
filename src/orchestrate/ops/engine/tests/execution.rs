#![cfg(test)]
//! 执行模型测试：run 记录、预算、join 与 when 跳过。

use super::*;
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
fn a_partially_cached_loop_is_not_marked_cached() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let loop_flow = |items: Value| {
        json!({"const": {"items": items}, "steps": [{
            "id": "each", "target": "a.get", "cache": true,
            "loop": {"over": {"$from": "/const/items"}, "max": 2},
            "input": {"item": {"$from": "/item"}}
        }]})
    };
    // 预热 item 1。
    harness.submit("warm", loop_flow(json!([1])), json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 0}));
    harness.tick();

    // [1, 2]：item 1 命中，item 2 未命中 → 这一步不算「全命中」。
    let mixed = harness.submit("mixed", loop_flow(json!([1, 2])), json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only item 2 calls");
    harness.fake.complete(json!({"v": 2}));
    harness.tick();
    let record = harness.engine.get(&mixed).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        !record.steps[0].cached,
        "a mixed hit/miss loop is not a cached step"
    );

    // 纯命中再次跑 [1] → 全命中，记录 cached。
    let cached = harness.submit("cached", loop_flow(json!([1])), json!({}), Value::Null);
    harness.tick();
    assert!(harness.fake.calls.is_empty(), "the warm entry is reused");
    let record = harness.engine.get(&cached).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.steps[0].cached);
}

#[test]
fn a_repeat_consumes_the_step_budget_like_any_other_dispatch() {
    let mut settings = settings();
    settings.flow_max_steps_per_run = Some(3);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "wait", "target": "svc.version",
                   "repeat": {"max": 10, "until": {"$eq": [1, 2]}}}]
    });
    harness.submit("digest", flow, json!({}), Value::Null);
    for _ in 0..3 {
        harness.tick();
        assert_eq!(harness.fake.calls.len(), 1, "one round is dispatched");
        harness.fake.complete(json!({"v": 1}));
    }
    harness.tick();
    let record = harness.engine.list().into_iter().next().expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert!(
        record
            .error
            .as_ref()
            .is_some_and(|error| error.detail.contains("flow_max_steps_per_run")),
        "{:?}",
        record.error
    );
}

#[test]
fn history_merges_ring_and_disk_without_duplicates() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({
        "steps": [{"id": "run", "target": "svc.version"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    });
    let id = harness.submit("digest", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"v": 1}));
    harness.tick();
    let history = harness.engine.history();
    assert_eq!(
        history.iter().filter(|record| record.id == id).count(),
        1,
        "a finished run is in the ring and on disk but counts once"
    );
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
fn clear_all_runs_deletes_every_finished_record() {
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
    let second = run("other");

    assert_eq!(harness.engine.clear_all_runs().expect("clear all"), 2);
    assert!(harness.engine.get(&first).is_none());
    assert!(harness.engine.get(&second).is_none());
    assert_eq!(harness.engine.clear_all_runs().expect("second clear"), 0);

    let active = harness.submit("digest", flow.clone(), json!({}), Value::Null);
    assert_eq!(
        harness.engine.clear_all_runs().expect("active clear"),
        0,
        "a queued record is still owned by the engine"
    );
    assert!(harness.engine.get(&active).is_some());
}

#[test]
fn a_run_can_be_paused_and_continued_by_an_operator() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("b.get", Effect::Read, true);
    let flow = json!({"steps": [
        step("first", "a.get"),
        {"id": "second", "needs": ["first"], "target": "b.get"}
    ]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "first step dispatched");

    assert!(harness.engine.pause_run(&id, harness.now, &harness.clock));
    let paused = harness.engine.get(&id).expect("run");
    assert_eq!(paused.state, RunState::Paused);
    assert_eq!(
        paused.pause_reason.as_deref(),
        Some(crate::orchestrate::model::run::PAUSE_MANUAL)
    );

    // 已派发的 first 仍收尾，但 second 在暂停期间不得派发。
    harness.fake.complete(json!(1));
    harness.tick();
    assert!(
        harness.fake.calls.is_empty(),
        "no step may start while paused"
    );
    assert_eq!(
        harness.engine.get(&id).expect("run").state,
        RunState::Paused
    );

    assert!(harness
        .engine
        .continue_run(&id, harness.now, &harness.clock));
    harness.tick();
    assert_eq!(
        harness.fake.calls.len(),
        1,
        "second dispatches after continue"
    );
    harness.fake.complete(json!(2));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("run").state,
        RunState::Succeeded
    );
}

#[test]
fn the_ring_size_is_configurable() {
    let mut settings = settings();
    settings.flow_runs_ring = Some(2);
    settings.flow_runs_ring_bytes = Some(64 * 1024 * 1024);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("svc.version", Effect::Read, true);
    let flow = json!({"steps": [{"id": "run", "target": "svc.version"}]});
    for _ in 0..3 {
        harness.submit("digest", flow.clone(), json!({}), Value::Null);
        harness.tick();
        harness.fake.complete(json!({"ok": true}));
        harness.tick();
    }
    let listed = harness.engine.list();
    assert_eq!(
        listed.len(),
        2,
        "ring keeps only the configured two records"
    );
    assert!(
        listed[0].queued_at >= listed[1].queued_at,
        "the newest record is first"
    );
}

#[test]
fn a_manual_pause_is_not_cancelled_by_the_pause_timeout() {
    let mut settings = settings();
    settings.flow_pause_timeout_secs = Some(1);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({"steps": [step("first", "a.get")]});
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert!(harness.engine.pause_run(&id, harness.now, &harness.clock));
    harness.advance(5);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("run").state,
        RunState::Paused,
        "manual pauses wait for the operator, not flow_pause_timeout_secs"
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
    let first = record.steps[0]
        .admission
        .as_ref()
        .expect("when admission is recorded");
    assert!(first.admitted);
    assert_eq!(first.when, Some(false));
    let after = record.steps[1]
        .admission
        .as_ref()
        .expect("join admission is recorded");
    assert_eq!(after.join, "all_success");
    assert!(!after.admitted);
    assert_eq!(
        after.needs.get("maybe").map(String::as_str),
        Some("skipped")
    );
    assert_eq!(after.when, None, "a denied join never evaluates when");
    assert!(
        !record.partial,
        "a condition skip is not a tolerated failure (#625)"
    );
}
