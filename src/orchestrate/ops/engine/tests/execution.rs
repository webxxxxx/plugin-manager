#![cfg(test)]
//! 执行模型测试：join 与 loop 执行。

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
