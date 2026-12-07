#![cfg(test)]
//! #693：`flow.replay` 的 audit 时间线与 `--verify`。

use super::*;

fn loop_flow() -> Value {
    json!({
        "const": {"items": [1, 2, 3]},
        // verify 断言「没有 prune」：这里显式保住 item output（#694）。
        "retention": {"loop_items": "all"},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3},
            "input": {"item": {"$from": "/item"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    })
}

fn run_loop(harness: &mut Harness, flows: &mut Flows) -> String {
    flows.add("f", &loop_flow());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let id = harness.submit("f", loop_flow(), json!({}), Value::Null);
    for _ in 0..50 {
        if harness
            .engine
            .get(&id)
            .is_some_and(|run| run.state.is_finished())
        {
            return id;
        }
        if harness.fake.calls.is_empty() {
            harness.tick();
        } else {
            let item = harness.fake.calls[0].arguments["item"]
                .as_u64()
                .expect("item");
            harness.fake.complete(json!({"got": item + 10}));
            harness.tick();
        }
    }
    panic!("loop did not finish");
}

#[test]
fn replay_returns_the_timeline_without_calling_capabilities() {
    let mut harness = Harness::new(settings());
    let mut flows = Flows::new();
    let id = run_loop(&mut harness, &mut flows);
    let clock = harness.clock;
    // replay 是只读的：不派发任何能力调用。
    harness.fake.calls.clear();
    let value = harness
        .engine
        .replay(&id, false, &flows, &clock)
        .expect("replay");
    assert!(
        harness.fake.calls.is_empty(),
        "replay must not call capabilities"
    );
    assert_eq!(value["run"], id);
    let events = value["events"].as_array().expect("events");
    let types: Vec<&str> = events
        .iter()
        .filter_map(|event| event["type"].as_str())
        .collect();
    assert!(types.contains(&"run.queued"), "{types:?}");
    assert!(types.contains(&"step.dispatched"), "{types:?}");
    assert!(types.contains(&"step.completed"), "{types:?}");
    assert!(types.contains(&"step.settled"), "{types:?}");
    assert!(types.contains(&"run.finished"), "{types:?}");
    // 有 item 级事件。
    assert!(events
        .iter()
        .any(|event| event["type"] == "step.dispatched" && event["item"] == json!(1)));
    assert!(value["events_total"].as_u64().unwrap_or(0) > 0);
}

#[test]
fn replay_verify_accepts_an_unchanged_definition() {
    let mut harness = Harness::new(settings());
    let mut flows = Flows::new();
    let id = run_loop(&mut harness, &mut flows);
    let clock = harness.clock;
    let value = harness
        .engine
        .replay(&id, true, &flows, &clock)
        .expect("replay");
    assert_eq!(value["drift"], json!([]), "{value}");
    assert_eq!(value["pruned"], json!([]), "{value}");
}

#[test]
fn replay_verify_reports_drift_when_the_definition_changed() {
    let mut harness = Harness::new(settings());
    let mut flows = Flows::new();
    let id = run_loop(&mut harness, &mut flows);
    // 改了 output 映射：重算的 mapped output 与记录不一致。
    let mut changed = loop_flow();
    changed["steps"][0]["output"] = json!({"other": {"$from": "/reply/got"}});
    flows.add("f", &changed);
    let clock = harness.clock;
    let value = harness
        .engine
        .replay(&id, true, &flows, &clock)
        .expect("replay");
    let drift = value["drift"].as_array().expect("drift");
    assert!(!drift.is_empty(), "{value}");
    assert!(
        drift.iter().any(|entry| entry["kind"] == "output"),
        "{drift:?}"
    );
}

#[test]
fn replay_verify_reports_a_pruned_output() {
    let mut harness = Harness::new(settings());
    let mut flows = Flows::new();
    let id = run_loop(&mut harness, &mut flows);
    // 删掉一个 step.completed 的输出 blob：verify 必须显式报，不静默 null。
    let blob = {
        let read = harness
            .engine
            .journal_read_for_test(&id)
            .expect("journal read");
        read.events
            .iter()
            .find_map(|event| match &event.kind {
                crate::orchestrate::ops::journal::EventKind::StepCompleted { output, .. } => {
                    output.clone()
                }
                _ => None,
            })
            .expect("a completion output")
    };
    let hex = blob.strip_prefix("sha256:").expect("blob id");
    let path = Paths::under(&harness._dir.0)
        .data_dir
        .join("flow-runs")
        .join("blobs")
        .join(hex);
    std::fs::remove_file(path).expect("remove blob");
    let clock = harness.clock;
    let value = harness
        .engine
        .replay(&id, true, &flows, &clock)
        .expect("replay");
    let pruned = value["pruned"].as_array().expect("pruned");
    assert!(!pruned.is_empty(), "{value}");
}
