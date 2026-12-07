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
    settings.flow_retention_loop_items = Some(policy);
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
fn a_thousand_item_loop_with_step_output_drop_frees_every_blob() {
    // 1000 项 + 每项 2 KiB（模拟视频片段）：loop 边界放掉成功项，终态 drop
    // 再放掉聚合数组，成功后盘上不应再留下这个步骤的输出。
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flow = loop_flow(LOOP_ITEMS, 0);
    flow["retention"] = json!({"step_output": "drop"});
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, flow);
    drive_loop(&mut harness, &BTreeSet::new());
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    let journal = read(&harness, &id);
    let settled = item_settlements(&journal);
    let output = step_blob(&journal);
    harness.engine.purge_blobs_for_test();
    for (index, (_, blob)) in &settled {
        assert!(
            !harness
                .engine
                .blob_exists_for_test(blob.as_ref().expect("item output")),
            "item {index} output blob must be gone"
        );
    }
    assert!(
        !harness.engine.blob_exists_for_test(&output),
        "step_output = drop frees the aggregate array at the terminal state"
    );
}

#[test]
fn large_item_outputs_are_released_at_the_boundary() {
    // 模拟视频片段：每项 256 KiB，成功边界之后 item blob 应当全部释放，
    // 只剩一步的 output 数组（下游值）与 journal 事件。
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(4, 0));
    harness.tick();
    for _ in 0..4 {
        harness
            .fake
            .complete(json!({"frames": "x".repeat(256 * 1024), "item": 0}));
        harness.tick();
    }
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    let journal = read(&harness, &id);
    let settled = item_settlements(&journal);
    assert_eq!(settled.len(), 4);
    harness.engine.purge_blobs_for_test();
    for (index, (_, blob)) in &settled {
        assert!(
            !harness
                .engine
                .blob_exists_for_test(blob.as_ref().expect("item output")),
            "large item {index} output blob must be gone"
        );
    }
    let output = step_blob(&journal);
    assert!(harness.engine.blob_exists_for_test(&output));
    assert_eq!(
        harness
            .engine
            .read_blob_for_test(&output)
            .and_then(|value| value.as_array().map(Vec::len)),
        Some(4)
    );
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
    settings.flow_retention = Some(false);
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
        "flow_retention = off writes nothing"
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
fn the_flow_retention_beats_the_global_default() {
    // 全局 all，但流里写 failed：流的显式选择生效。
    let mut harness = Harness::new(settings_with_loop_items(LoopItems::All));
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "retention": {"loop_items": "failed"},
        "steps": [{
            "id": "each", "target": "a.get",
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
fn loop_items_none_prunes_successful_items_too() {
    let mut harness = Harness::new(settings_with_loop_items(LoopItems::None));
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(3, 1));
    let failed: BTreeSet<u64> = [1].into_iter().collect();
    drive_loop(&mut harness, &failed);
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    let journal = read(&harness, &id);
    let pruned: BTreeSet<u64> = prunes(&journal)
        .iter()
        .filter(|(scope, _, _, _)| *scope == PruneScope::Item)
        .filter_map(|(_, _, item, _)| *item)
        .collect();
    assert_eq!(pruned, [0, 2].into_iter().collect::<BTreeSet<u64>>());
    // 被容忍的失败位仍然是 null。
    let output = step_blob(&journal);
    let array = harness
        .engine
        .read_blob_for_test(&output)
        .expect("step output");
    assert!(array[1].is_null(), "{array}");
}

#[test]
fn gc_does_not_delete_a_live_run_output_before_it_commits() {
    // tick fsync 下 item settled 只写进文件、还没 fsync；GC 必须能看见它，
    // 否则会在 run 继续跑的时候删掉一个仍要恢复的输出（#694）。
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(2, 0));
    harness.tick();
    harness
        .fake
        .complete(json!({"frames": "x".repeat(2048), "item": 0}));
    harness.tick();
    let journal = read(&harness, &id);
    let settled = item_settlements(&journal);
    let blob = settled[&0].1.clone().expect("first item output");
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Running
    );
    harness.engine.purge_blobs_for_test();
    assert!(
        harness.engine.blob_exists_for_test(&blob),
        "a live run's uncommitted item output must survive GC"
    );
    harness
        .fake
        .complete(json!({"frames": "x".repeat(2048), "item": 1}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn a_step_override_beats_the_flow_retention() {
    let mut harness = Harness::new(settings_with_loop_items(LoopItems::All));
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let flow = json!({
        "retention": {"loop_items": "all"},
        "steps": [{
            "id": "each", "target": "a.get",
            "retention": {"loop_items": "failed"},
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
fn a_restart_keeps_the_prune_events_and_verify_reports_them() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(3, 0));
    drive_loop(&mut harness, &BTreeSet::new());
    harness.engine.purge_blobs_for_test();
    harness.restart(&flows);

    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    let journal = read(&harness, &id);
    assert_eq!(prunes(&journal).len(), 3, "prune 事件随 journal 保留");
    let clock = harness.clock;
    let verified = harness
        .engine
        .replay(&id, true, &flows, &clock)
        .expect("verify");
    assert!(
        !verified["pruned"].as_array().expect("pruned").is_empty(),
        "重启后 verify 仍能列出被 prune 的输出: {verified}"
    );
}

#[test]
fn a_restart_keeps_a_pruned_step_output_unavailable_to_resume() {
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
    harness.restart(&flows);

    let error = resume(&mut harness, &flows, &id, Some("two"), true)
        .expect_err("restart 不能把已 prune 的上游变回来");
    assert!(
        error.to_string().contains("output_pruned"),
        "must name output_pruned: {error}"
    );
    assert!(resume(&mut harness, &flows, &id, Some("one"), true).is_ok());
}

#[test]
fn a_restart_keeps_a_pruned_loop_item_unavailable_to_resume() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(4, 0));
    drive_loop(&mut harness, &BTreeSet::new());
    harness.restart(&flows);

    let error =
        resume(&mut harness, &flows, &id, Some("each#2"), true).expect_err("item 0/1 已被 prune");
    assert!(
        error.to_string().contains("output_pruned"),
        "must name output_pruned: {error}"
    );
    assert!(resume(&mut harness, &flows, &id, Some("each#0"), true).is_ok());
}

/// compact 把 loop 的 item 结算折进 snapshot，成功边界又 prune 了 item blob：
/// `--from each#2` 需要继承 0/1 时必须报 output_pruned（#697）。
#[test]
fn a_compacted_snapshot_keeps_a_pruned_loop_item_unavailable_to_resume() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(1),
        flow_journal_on_exceed: Some(crate::platform::settings::JournalOnExceed::Compact),
        ..settings_with_loop_items(LoopItems::Failed)
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_flow(4, 0));
    drive_loop(&mut harness, &BTreeSet::new());
    assert!(
        journal_text(&harness, &id).contains("journal.truncated"),
        "the run must have compacted: {}",
        journal_text(&harness, &id)
    );

    let before = harness.engine.list().len();
    let error =
        resume(&mut harness, &flows, &id, Some("each#2"), true).expect_err("item 0/1 已被 prune");
    assert!(
        error.to_string().contains("output_pruned"),
        "must name output_pruned: {error}"
    );
    assert_eq!(
        harness.engine.list().len(),
        before,
        "a refused resume must not leave a queued run behind"
    );
    harness.fake.calls.clear();
    harness.tick();
    assert!(
        harness.fake.calls.is_empty(),
        "a refused resume must not dispatch on the next tick"
    );
    assert!(resume(&mut harness, &flows, &id, Some("each#0"), true).is_ok());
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

fn fake_targets() -> Fake {
    Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("b.after", Effect::Read, true)
}

fn loop_then_after_flow(items: usize, max_failures: u32) -> Value {
    json!({
        "const": {"items": (0..items).collect::<Vec<_>>()},
        "steps": [
            {
                "id": "each", "target": "a.get",
                "loop": {
                    "over": {"$from": "/const/items"},
                    "max": items,
                    "parallel": 1,
                    "max_failures": max_failures,
                },
                "input": {"item": {"$from": "/item"}},
                "output": {
                    "got": {"$from": "/reply/got"},
                    "item": {"$from": "/reply/item"},
                },
            },
            {
                "id": "after", "target": "b.after", "needs": ["each"],
                "input": {"items": {"$from": "/steps/each/output"}},
            }
        ]
    })
}

fn expected_items(items: usize) -> Value {
    Value::Array(
        (0..items)
            .map(|index| json!({"got": index as u64 + 1, "item": index}))
            .collect(),
    )
}

/// 完成 loop 的全部 item，返回下游 after 收到的 items 参数。
fn drive_loop_until_downstream(harness: &mut Harness, items: usize) -> Value {
    drive_loop_until_downstream_with(harness, items, &BTreeSet::new())
}

/// 同上，但命中 fail 的 item 用永久失败结算（可能被 max_failures 容忍）。
fn drive_loop_until_downstream_with(
    harness: &mut Harness,
    items: usize,
    fail: &BTreeSet<u64>,
) -> Value {
    harness.tick();
    for _ in 0..items {
        assert_eq!(
            harness.fake.calls.len(),
            1,
            "parallel = 1, one item in flight"
        );
        let call = &harness.fake.calls[0];
        assert_eq!(call.capability, "get", "loop item still dispatches a.get");
        let item = call.arguments["item"].as_u64().expect("item");
        if fail.contains(&item) {
            harness.fake.fail_at(
                0,
                Failure::new(Class::ImplementationError, Retry::Never, "bad item"),
            );
        } else {
            harness
                .fake
                .complete_at(0, json!({"got": item + 1, "item": item}));
        }
        harness.tick();
    }
    for _ in 0..8 {
        if let Some(call) = harness
            .fake
            .calls
            .iter()
            .find(|call| call.capability == "after")
        {
            return call.arguments["items"].clone();
        }
        harness.tick();
    }
    panic!("downstream after was not dispatched");
}

fn item_blobs(journal: &JournalRead) -> Vec<String> {
    item_settlements(journal)
        .values()
        .filter(|(state, _)| *state == StepState::Succeeded)
        .filter_map(|(_, blob)| blob.clone())
        .collect()
}

fn item_prunes(journal: &JournalRead) -> usize {
    prunes(journal)
        .iter()
        .filter(|(scope, step, _, _)| *scope == PruneScope::Item && step == "each")
        .count()
}

/// 崩溃后恢复：成功 loop 的 item blob 已被 prune/GC，但 loop 的 output 数组
/// 仍是下游 after 的输入，恢复必须原样把它交回去，且不能重跑已完成的 item。
#[test]
fn a_crash_after_loop_prune_keeps_the_output_recovery_needs() {
    let mut harness = Harness::new(settings());
    harness.fake = fake_targets();
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_then_after_flow(4, 0));
    let items = drive_loop_until_downstream(&mut harness, 4);
    assert_eq!(items, expected_items(4), "loop output 是下游的输入");

    let journal = read(&harness, &id);
    assert_eq!(item_prunes(&journal), 4, "成功边界释放 4 个成功项");
    let step_output = step_blob(&journal);
    let pruned_items = item_blobs(&journal);
    assert_eq!(pruned_items.len(), 4);
    harness.engine.purge_blobs_for_test();
    for blob in &pruned_items {
        assert!(
            !harness.engine.blob_exists_for_test(blob),
            "per-item blob 已被 GC"
        );
    }
    assert!(
        harness.engine.blob_exists_for_test(&step_output),
        "loop 的 output 数组必须留着，下游/恢复都要它"
    );
    assert_eq!(
        harness.engine.read_blob_for_test(&step_output),
        Some(expected_items(4))
    );

    // 崩溃：旧引擎直接 drop，新引擎只按 journal 恢复；after 的调用未知在飞。
    harness.restart(&flows);
    harness.fake = fake_targets();
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "未知 in-flight after 被重试");
    assert_eq!(harness.fake.calls[0].capability, "after");
    assert_eq!(
        harness.fake.calls[0].arguments["items"],
        expected_items(4),
        "恢复后的 after 必须拿到同一份 loop 输出"
    );
    assert!(
        harness
            .fake
            .calls
            .iter()
            .all(|call| call.capability != "get"),
        "已完成的 loop item 不能重跑"
    );

    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[1].output_preview.as_deref(),
        Some("{\"ok\":true}")
    );
    // 崩溃不复活引用：prune 事件仍在，item blob 仍不在。
    let journal = read(&harness, &id);
    assert_eq!(item_prunes(&journal), 4);
    harness.engine.purge_blobs_for_test();
    for blob in &pruned_items {
        assert!(!harness.engine.blob_exists_for_test(blob));
    }
    assert!(harness.engine.blob_exists_for_test(&step_output));
}

/// 失败恢复：loop 成功边界 prune 之后，下游失败、run 失败、进程崩溃；重启后
/// flow.resume --from after 必须继承 loop 的输出并拿到同一份数据。
#[test]
fn a_failed_run_after_loop_prune_resumes_with_intact_data() {
    let mut harness = Harness::new(settings());
    harness.fake = fake_targets();
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_then_after_flow(4, 0));
    let items = drive_loop_until_downstream(&mut harness, 4);
    assert_eq!(items, expected_items(4));

    let journal = read(&harness, &id);
    assert_eq!(item_prunes(&journal), 4);
    let step_output = step_blob(&journal);
    harness.engine.purge_blobs_for_test();

    harness.fake.fail_at(
        0,
        Failure::new(
            Class::ImplementationError,
            Retry::Never,
            "downstream failed",
        ),
    );
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Failed
    );

    harness.restart(&flows);
    harness.fake = fake_targets();
    let after_restart = read(&harness, &id);
    assert_eq!(item_prunes(&after_restart), 4, "prune 事件随 journal 保留");
    assert!(harness.engine.blob_exists_for_test(&step_output));
    for blob in &item_blobs(&after_restart) {
        assert!(
            !harness.engine.blob_exists_for_test(blob),
            "失败 run 的 prune 也不能在重启后复活 item blob"
        );
    }
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Failed,
        "崩溃恢复不能把失败 run 改回 running"
    );

    let resumed = resume(&mut harness, &flows, &id, Some("after"), true).expect("resume");
    let record = harness.engine.get(&resumed).expect("resumed record");
    assert!(record.steps[0].resumed, "loop 步骤继承，不重跑");
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(harness.fake.calls[0].capability, "after");
    assert_eq!(
        harness.fake.calls[0].arguments["items"],
        expected_items(4),
        "resume 后下游仍拿到完整 loop 输出"
    );
    assert!(harness
        .fake
        .calls
        .iter()
        .all(|call| call.capability != "get"));
    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    let resumed_record = harness.engine.get(&resumed).expect("record");
    assert_eq!(resumed_record.state, RunState::Succeeded);
    let resumed_journal = read(&harness, &resumed);
    let after_output = step_blob(&resumed_journal);
    assert_eq!(
        harness.engine.read_blob_for_test(&after_output),
        Some(json!({"ok": true})),
        "恢复后下游输出可读且是完整值"
    );
}

/// 容忍失败的 loop 在崩溃后仍要保住 partial：已结算 loop 的运行时 loop_state
/// 不再重建，失败计数必须从 journal/snapshot 的逐项状态恢复到 StepRun。
#[test]
fn a_crash_after_a_tolerated_loop_failure_keeps_partial() {
    let mut harness = Harness::new(settings());
    harness.fake = fake_targets();
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_then_after_flow(3, 1));
    let failed: BTreeSet<u64> = [1].into_iter().collect();
    let items = drive_loop_until_downstream_with(&mut harness, 3, &failed);
    assert_eq!(
        items,
        json!([
            {"got": 1, "item": 0},
            null,
            {"got": 3, "item": 2},
        ]),
        "被容忍的失败在 loop 输出里占 null 位"
    );

    harness.restart(&flows);
    harness.fake = fake_targets();
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        record.partial,
        "崩溃恢复不能丢掉被容忍的 loop 失败: {record:?}"
    );
    assert_eq!(record.steps[0].state, StepState::Succeeded);
}

/// 已结算的 repeat 崩溃后不能被当成未知轮次再恢复一次。
#[test]
fn a_crash_after_a_settled_repeat_does_not_recover_the_round_again() {
    let mut harness = Harness::new(settings());
    harness.fake = fake_targets();
    let flow = json!({
        "steps": [
            {
                "id": "poll", "target": "a.get",
                "repeat": {"max": 3, "until": {"$from": "/reply/done"}},
            },
            {
                "id": "after", "target": "b.after", "needs": ["poll"],
                "input": {"poll": {"$from": "/steps/poll/output"}},
            }
        ]
    });
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, flow);
    harness.tick();
    harness.fake.complete(json!({"done": false}));
    harness.tick();
    harness.fake.complete(json!({"done": true}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(harness.fake.calls[0].capability, "after");
    assert_eq!(
        harness.fake.calls[0].arguments["poll"],
        json!({"done": true})
    );

    harness.restart(&flows);
    harness.fake = fake_targets();
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(harness.fake.calls[0].capability, "after");
    assert!(
        harness
            .fake
            .calls
            .iter()
            .all(|call| call.capability != "get"),
        "已结算的 repeat 不能重新派发"
    );
    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

/// 同样崩溃两次，只把 prune 关掉：恢复出的下游数据必须与开启 prune 时一致，
/// 差别只能是磁盘上的 item blob 是否还在。
#[test]
fn prune_off_and_prune_on_recover_to_the_same_downstream_data() {
    let mut harness = Harness::new(settings());
    harness.fake = fake_targets();
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_then_after_flow(4, 0));
    let items = drive_loop_until_downstream(&mut harness, 4);
    assert_eq!(items, expected_items(4));
    // prune on 侧先把 item blob GC 掉，才与 off 侧的磁盘状态形成真实差异；
    // 否则去掉 after_replay 的修复这条测试也不会红（#696 review）。
    let on_journal = read(&harness, &id);
    assert_eq!(item_prunes(&on_journal), 4);
    let on_items = item_blobs(&on_journal);
    harness.engine.purge_blobs_for_test();
    for blob in &on_items {
        assert!(!harness.engine.blob_exists_for_test(blob));
    }
    harness.restart(&flows);
    harness.fake = fake_targets();
    harness.tick();
    let recovered_on = harness.fake.calls[0].arguments["items"].clone();
    assert_eq!(recovered_on, expected_items(4));
    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    let on_record = harness.engine.get(&id).expect("record");
    assert_eq!(on_record.state, RunState::Succeeded);
    let on_preview = on_record.steps[1].output_preview.clone();

    let mut settings = settings();
    settings.flow_retention = Some(false);
    let mut harness = Harness::new(settings);
    harness.fake = fake_targets();
    let mut flows = Flows::new();
    let id = submit_flow(&mut harness, &mut flows, loop_then_after_flow(4, 0));
    let items = drive_loop_until_downstream(&mut harness, 4);
    assert_eq!(items, expected_items(4));
    let journal = read(&harness, &id);
    assert_eq!(item_prunes(&journal), 0, "prune off 不写 output.pruned");
    let blobs = item_blobs(&journal);
    harness.engine.purge_blobs_for_test();
    for blob in &blobs {
        assert!(
            harness.engine.blob_exists_for_test(blob),
            "prune off 时 per-item blob 必须保留"
        );
    }
    harness.restart(&flows);
    harness.fake = fake_targets();
    harness.tick();
    assert_eq!(harness.fake.calls[0].arguments["items"], recovered_on);
    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    let off_record = harness.engine.get(&id).expect("record");
    assert_eq!(off_record.state, RunState::Succeeded);
    assert_eq!(
        off_record.steps[1].output_preview, on_preview,
        "prune 开关不能改变恢复后的下游数据"
    );
}
