#![cfg(test)]
//! 执行模型测试：loop 的串行/并行、失败上限、项级超时与取消。

use super::*;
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
