#![cfg(test)]
//! repeat 与 cache 的测试：从 `gates.rs` 再拆一块，保持 700 行上限。

use super::*;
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
