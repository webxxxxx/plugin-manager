#![cfg(test)]
//! #694：loop 边界 prune、run 终态 sweep 与 blob GC。

use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::orchestrate::ops::engine::FlowSource;
use crate::orchestrate::ops::journal::{EventKind, JournalRead, PruneScope};
use crate::platform::settings::LoopItems;

const LOOP_ITEMS: usize = 1000;

fn settings_with_loop_items(policy: LoopItems) -> Settings {
    let mut settings = settings();
    settings.flow_loop_items = Some(policy);
    settings
}

fn loop_flow(items: usize, max_failures: u32) -> Value {
    json!({
        "const": {"items": (0..items).collect::<Vec<_>>()},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {
                "over": {"$from": "/const/items"},
                "max": items,
                "parallel": 16,
                "max_failures": max_failures,
            },
            "input": {"item": {"$from": "/item"}},
            "output": {
                "frames": {"$from": "/reply/frames"},
                "item": {"$from": "/reply/item"},
            },
        }]
    })
}

fn submit_flow(harness: &mut Harness, flows: &mut Flows, flow: Value) -> String {
    flows.add("f", &flow);
    harness.submit("f", flow.clone(), flow, Value::Null)
}

/// 一直推进到 run 终态；命中 fail 的 item 用永久失败结算，其余用大一点的回包。
fn drive_loop(harness: &mut Harness, fail: &BTreeSet<u64>) {
    for _ in 0..40_000 {
        if harness.fake.calls.is_empty() {
            harness.tick();
            if harness.fake.calls.is_empty()
                && harness
                    .engine
                    .list()
                    .iter()
                    .any(|run| run.state.is_finished())
            {
                return;
            }
            continue;
        }
        let item = harness.fake.calls[0].arguments["item"]
            .as_u64()
            .expect("item");
        if fail.contains(&item) {
            harness.fake.fail_at(
                0,
                Failure::new(Class::ImplementationError, Retry::Never, "bad item"),
            );
        } else {
            harness
                .fake
                .complete_at(0, json!({"frames": "x".repeat(2048), "item": item}));
        }
        harness.tick();
    }
    panic!("loop did not finish");
}

fn read(harness: &Harness, id: &str) -> JournalRead {
    harness.engine.journal_read_for_test(id).expect("journal")
}

fn prunes(read: &JournalRead) -> Vec<(PruneScope, String, Option<u64>, String)> {
    read.events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::OutputPruned {
                scope,
                step,
                item,
                reason,
                ..
            } => Some((*scope, step.clone(), *item, reason.clone())),
            _ => None,
        })
        .collect()
}

/// 每个 item 最后一次结算的 (状态, output blob)。
fn item_settlements(read: &JournalRead) -> BTreeMap<u64, (StepState, Option<String>)> {
    let mut out = BTreeMap::new();
    for event in &read.events {
        if let EventKind::StepSettled {
            step,
            item: Some(index),
            state,
            output,
            ..
        } = &event.kind
        {
            if step == "each" {
                out.insert(*index, (*state, output.clone()));
            }
        }
    }
    out
}

fn step_blob(read: &JournalRead) -> String {
    read.events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::StepSettled {
                item: None,
                state: StepState::Succeeded,
                output: Some(blob),
                ..
            } => Some(blob.clone()),
            _ => None,
        })
        .expect("the loop step output")
}

fn resume(
    harness: &mut Harness,
    flows: &Flows,
    id: &str,
    from: Option<&str>,
    force: bool,
) -> Result<String, crate::kernel::failure::ProblemError> {
    let record = harness.engine.get(id).expect("record");
    let (flow, binding) = FlowSource::plan(flows, &record.flow).expect("flow plan");
    let clock = harness.clock;
    harness
        .engine
        .resume_from_journal(&record, flow, binding, from, force, &clock)
}

#[test]
fn a_thousand_item_loop_keeps_only_the_failed_items_after_the_boundary() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(LOOP_ITEMS, 2));
    let failed: BTreeSet<u64> = [123, 777].into_iter().collect();
    drive_loop(&mut harness, &failed);

    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.partial, "tolerated failures make the run partial");

    let journal = read(&harness, &id);
    let prunes = prunes(&journal);
    let pruned_items: BTreeSet<u64> = prunes
        .iter()
        .filter(|(scope, step, _, _)| *scope == PruneScope::Item && step == "each")
        .filter_map(|(_, _, item, _)| *item)
        .collect();
    let expected: BTreeSet<u64> = (0..LOOP_ITEMS as u64)
        .filter(|index| !failed.contains(index))
        .collect();
    assert_eq!(pruned_items, expected, "only successful items are released");
    assert!(
        prunes
            .iter()
            .all(|(_, _, _, reason)| reason == "loop_items"),
        "{prunes:?}"
    );

    let settled = item_settlements(&journal);
    assert_eq!(settled[&123].0, StepState::Failed);
    assert_eq!(settled[&777].0, StepState::Failed);

    // 终态 sweep 与 blob GC：成功项 blob 被删，失败项没有 output blob 但状态仍在。
    harness.engine.purge_blobs_for_test();
    for (index, (state, blob)) in &settled {
        if *state == StepState::Succeeded {
            let blob = blob.as_ref().expect("successful item output");
            assert!(
                !harness.engine.blob_exists_for_test(blob),
                "item {index} output blob must be gone"
            );
        }
    }
    let output = step_blob(&journal);
    assert!(
        harness.engine.blob_exists_for_test(&output),
        "the step's output array is still the downstream value"
    );
    let array = harness
        .engine
        .read_blob_for_test(&output)
        .expect("step output blob");
    assert_eq!(array.as_array().expect("array").len(), LOOP_ITEMS);
    assert!(array[123].is_null(), "被容忍失败的位置仍是 null");
}

#[test]
fn step_output_drop_prunes_the_step_output_at_the_terminal_state() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "retention": {"step_output": "drop"},
        "steps": [{"id": "one", "target": "a.get"}]
    });
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, flow);
    harness.tick();
    harness.fake.complete(json!({"big": "data"}));
    harness.tick();

    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    let journal = read(&harness, &id);
    let prunes = prunes(&journal);
    assert_eq!(prunes.len(), 1, "{prunes:?}");
    assert_eq!(prunes[0].0, PruneScope::Step);
    assert_eq!(prunes[0].1, "one");
    assert_eq!(prunes[0].3, "step_output");

    let output = step_blob(&journal);
    harness.engine.purge_blobs_for_test();
    assert!(!harness.engine.blob_exists_for_test(&output));
}

#[test]
fn the_debug_switch_keeps_every_output() {
    let mut settings = settings();
    settings.flow_prune = Some(false);
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "retention": {"step_output": "drop"},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 3},
        }],
        "const": {"items": [1, 2, 3]},
    });
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, flow);
    harness.tick();
    for _ in 0..3 {
        harness.fake.complete(json!("ok"));
        harness.tick();
    }
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    let journal = read(&harness, &id);
    assert!(
        prunes(&journal).is_empty(),
        "flow_prune = off writes nothing"
    );
    let settled = item_settlements(&journal);
    let output = step_blob(&journal);
    harness.engine.purge_blobs_for_test();
    for (_, blob) in settled.values() {
        assert!(harness
            .engine
            .blob_exists_for_test(blob.as_ref().expect("item output")));
    }
    assert!(harness.engine.blob_exists_for_test(&output));
}

#[test]
fn a_step_override_beats_the_flow_retention() {
    let mut harness = Harness::new(settings_with_loop_items(LoopItems::All));
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "retention": {"loop_items": "all"},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop_items": "failed",
            "loop": {"over": {"$from": "/const/items"}, "max": 2},
        }],
        "const": {"items": [1, 2]},
    });
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, flow);
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    harness.fake.complete(json!("ok"));
    harness.tick();
    let journal = read(&harness, &id);
    assert_eq!(
        prunes(&journal)
            .iter()
            .filter(|(scope, _, _, _)| *scope == PruneScope::Item)
            .count(),
        2
    );
}

#[test]
fn replay_audit_and_verify_show_the_pruned_items() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(3, 0));
    drive_loop(&mut harness, &BTreeSet::new());
    let clock = harness.clock;

    let audit = harness
        .engine
        .replay(&id, false, &flows, &clock)
        .expect("audit");
    let pruned: Vec<&Value> = audit["events"]
        .as_array()
        .expect("events")
        .iter()
        .filter(|event| event["type"] == "output.pruned")
        .collect();
    assert_eq!(pruned.len(), 3, "{audit}");
    assert_eq!(pruned[0]["scope"], "item");
    assert_eq!(pruned[0]["step"], "each");
    assert_eq!(pruned[0]["reason"], "loop_items");

    // blob 真删掉之后，verify 的 pruned 列仍能说明输出没了。
    harness.engine.purge_blobs_for_test();
    let verified = harness
        .engine
        .replay(&id, true, &flows, &clock)
        .expect("verify");
    assert!(
        !verified["pruned"].as_array().expect("pruned").is_empty(),
        "{verified}"
    );
}

#[test]
fn a_failed_loop_keeps_every_item_output_and_resumes() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(4, 0));
    let failed: BTreeSet<u64> = [2].into_iter().collect();
    drive_loop(&mut harness, &failed);
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Failed
    );
    let journal = read(&harness, &id);
    assert!(
        prunes(&journal).is_empty(),
        "failed loop keeps item outputs"
    );

    let settled = item_settlements(&journal);
    harness.engine.purge_blobs_for_test();
    for (index, (state, blob)) in &settled {
        if *state == StepState::Succeeded {
            assert!(
                harness
                    .engine
                    .blob_exists_for_test(blob.as_ref().expect("item output")),
                "item {index} survives on a failed run"
            );
        }
    }
    // 失败 run 默认保留，resume 仍可用。
    let resumed = resume(&mut harness, &flows, &id, None, true).expect("resume");
    assert!(harness.engine.get(&resumed).is_some());
}

#[test]
fn resume_refuses_a_pruned_upstream_step_output() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "retention": {"step_output": "drop"},
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "a.get", "needs": ["one"]}
        ]
    });
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, flow);
    harness.tick();
    harness.fake.complete(json!("first"));
    harness.tick();
    harness.fake.complete(json!("second"));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );

    let error = resume(&mut harness, &flows, &id, Some("two"), true).expect_err("pruned upstream");
    assert!(
        error.to_string().contains("output_pruned"),
        "must name output_pruned: {error}"
    );
    // 从被 prune 的步骤本身重跑是允许的：它不在继承集里。
    let resumed = resume(&mut harness, &flows, &id, Some("one"), true).expect("re-run one");
    assert!(harness.engine.get(&resumed).is_some());
}

#[test]
fn resume_refuses_a_pruned_loop_item_that_it_would_inherit() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(4, 0));
    drive_loop(&mut harness, &BTreeSet::new());
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );

    let error = resume(&mut harness, &flows, &id, Some("each#2"), true)
        .expect_err("items 0 and 1 were pruned");
    assert!(
        error.to_string().contains("output_pruned"),
        "must name output_pruned: {error}"
    );
    // 从第 0 项开始没有要继承的 item，允许。
    let resumed =
        resume(&mut harness, &flows, &id, Some("each#0"), true).expect("no inherited item");
    assert!(harness.engine.get(&resumed).is_some());
}
