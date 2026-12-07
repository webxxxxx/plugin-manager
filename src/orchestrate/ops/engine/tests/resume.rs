#![cfg(test)]
//! #693：journal 驱动的 flow.resume（含 --from step#item）。

use super::*;
use crate::orchestrate::ops::engine::FlowSource;
use crate::platform::settings::LoopItems;

fn resume(
    harness: &mut Harness,
    flows: &Flows,
    id: &str,
    from: Option<&str>,
    force: bool,
) -> String {
    let record = harness.engine.get(id).expect("record");
    let (flow, binding) = FlowSource::plan(flows, &record.flow).expect("flow plan");
    let clock = harness.clock;
    harness
        .engine
        .resume_from_journal(&record, flow, binding, from, force, &clock)
        .expect("resume")
}

#[test]
fn resume_reuses_the_upstream_output_and_reruns_only_the_failed_step() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "db.put", "needs": ["one"],
             "input": {"from": {"$from": "/steps/one/output"}}}
        ]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.tick();
    harness.fake.complete(json!({"n": 1}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "第二步已派发");
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "boom",
    ));
    harness.tick();
    let failed = harness.engine.get(&id).expect("record");
    assert_eq!(failed.state, RunState::Failed);
    assert_eq!(failed.steps[1].state, StepState::Failed);

    let resumed = resume(&mut harness, &flows, &id, None, true);
    let record = harness.engine.get(&resumed).expect("resumed record");
    assert_eq!(record.resumed_from.as_deref(), Some(id.as_str()));
    assert_eq!(record.resumed_step.as_deref(), Some("two"));
    assert!(record.steps[0].resumed, "上游继承");
    assert_eq!(record.steps[0].state, StepState::Succeeded);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "只重跑失败的第二步");
    assert_eq!(harness.fake.calls[0].arguments, json!({"from": {"n": 1}}));
    harness.fake.complete(json!({"ok": true}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&resumed).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn resume_from_step_item_reuses_the_loop_prefix() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": [10, 20, 30, 40]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 4},
            "input": {"item": {"$from": "/item"}, "index": {"$from": "/index"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    for expected in [10, 20] {
        harness.tick();
        assert_eq!(harness.fake.calls[0].arguments["item"], json!(expected));
        harness.fake.complete(json!({"got": expected + 1}));
    }
    harness.tick();
    assert_eq!(harness.fake.calls[0].arguments["item"], json!(30));
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "boom",
    ));
    harness.tick();
    let failed = harness.engine.get(&id).expect("record");
    assert_eq!(failed.state, RunState::Failed);

    let resumed = resume(&mut harness, &flows, &id, Some("each#2"), true);
    let record = harness.engine.get(&resumed).expect("resumed record");
    assert_eq!(record.resumed_step.as_deref(), Some("each"));
    assert_eq!(record.resumed_item, Some(2));
    // 前缀 10/20 复用旧输出：恢复后第一个调用就是 item 30。
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(harness.fake.calls[0].arguments["item"], json!(30));
    harness.fake.complete(json!({"got": 31}));
    harness.tick();
    assert_eq!(harness.fake.calls[0].arguments["item"], json!(40));
    harness.fake.complete(json!({"got": 41}));
    harness.tick();
    let record = harness.engine.get(&resumed).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some(r#"[{"got":11},{"got":21},{"got":31},{"got":41}]"#),
        "前缀 item 的输出必须沿用旧 run"
    );
}

/// loop 的 item 结算也会被 compact 进 snapshot；`--from each#2` 必须复用 0/1，
/// 只派发 2/3（#697）。
#[test]
fn resume_from_item_inherits_loop_items_compacted_into_the_snapshot() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(1),
        flow_journal_on_exceed: Some(crate::platform::settings::JournalOnExceed::Compact),
        // 默认 loop_items = failed 会在 loop 成功边界释放成功项；要验收「复用
        // snapshot 里的 0/1」必须保留 item output；prune 的拒绝另有测试。
        flow_retention_loop_items: Some(crate::platform::settings::LoopItems::All),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": [10, 20, 30, 40]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 4},
            "input": {"item": {"$from": "/item"}, "index": {"$from": "/index"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    for expected in [10, 20, 30, 40] {
        harness.tick();
        assert_eq!(harness.fake.calls[0].arguments["item"], json!(expected));
        harness.fake.complete(json!({"got": expected + 1}));
    }
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        journal_text(&harness, &id).contains("journal.truncated"),
        "the run must have compacted: {}",
        journal_text(&harness, &id)
    );

    let resumed = resume(&mut harness, &flows, &id, Some("each#2"), true);
    let record = harness.engine.get(&resumed).expect("resumed record");
    assert_eq!(record.resumed_item, Some(2));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only item 2 is dispatched");
    assert_eq!(harness.fake.calls[0].arguments["item"], json!(30));
    harness.fake.complete(json!({"got": 31}));
    harness.tick();
    assert_eq!(harness.fake.calls[0].arguments["item"], json!(40));
    harness.fake.complete(json!({"got": 41}));
    harness.tick();
    let record = harness.engine.get(&resumed).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some(r#"[{"got":11},{"got":21},{"got":31},{"got":41}]"#),
        "prefix items must inherit their old outputs"
    );

    // snapshot 的 loop 状态损坏时 fail closed：不能把该 item 当 Pending 再静默派发。
    edit_snapshot(&harness, &id, |snapshot| {
        snapshot["state"]["loops"]["each"]["status"][0] = json!("bogus");
    });
    let error = try_resume(&mut harness, &flows, &id, Some("each#2"), true)
        .expect_err("unknown loop status");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Internal),
        "{error:?}"
    );
    assert!(error.detail.contains("status"), "{error:?}");
}

#[test]
fn resume_refuses_when_the_definition_changed() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    flows.add("f", &flow);
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    // 改定义：binding 与 journal 里记的不一致。
    let mut changed = json!({"steps": [{"id": "one", "target": "a.get"}]});
    changed["const"] = json!({"x": 1});
    flows.add("f", &changed);
    let record = harness.engine.get(&id).expect("record");
    let (flow, _) = FlowSource::plan(&flows, "f").expect("plan");
    let clock = harness.clock;
    let error = harness
        .engine
        .resume_from_journal(&record, flow, changed, None, true, &clock)
        .expect_err("definition changed");
    assert!(error.detail.contains("definition changed"), "{error:?}");
}

/// snapshot 里有成功记录、但没有可读的 step output 时，resume 需要继承必须
/// 报 `output_pruned`，不能当成 null 或静默重跑（#697）。
#[test]
fn resume_reports_output_pruned_when_the_snapshot_lost_the_step_output() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(1),
        flow_journal_on_exceed: Some(crate::platform::settings::JournalOnExceed::Compact),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "a.get", "needs": ["one"],
             "input": {"from": {"$from": "/steps/one/output"}}}
        ]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.tick();
    harness.fake.complete(json!({"n": 1}));
    harness.tick();
    harness.fake.complete(json!({"n": 2}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    edit_snapshot(&harness, &id, |snapshot| {
        snapshot["state"]["outputs"]
            .as_object_mut()
            .expect("snapshot outputs")
            .remove("one");
    });

    let error =
        try_resume(&mut harness, &flows, &id, Some("two"), true).expect_err("one's output is gone");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Conflict),
        "{error:?}"
    );
    assert!(error.detail.contains("output_pruned"), "{error:?}");
    assert!(error.detail.contains("one"), "{error:?}");
    // 从被 prune 的步骤本身重跑不需要继承，仍然允许。
    let resumed = try_resume(&mut harness, &flows, &id, Some("one"), true)
        .expect("re-run the pruned step itself");
    assert_ne!(resumed, id);
}

/// snapshot 损坏时必须 fail closed：不能把「读不出前缀」当成「没有前缀」而
/// 静默重跑上游（#697）。
#[test]
fn resume_refuses_a_corrupt_snapshot_record() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(1),
        flow_journal_on_exceed: Some(crate::platform::settings::JournalOnExceed::Compact),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "a.get", "needs": ["one"]}
        ]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.tick();
    harness.fake.complete(json!({"n": 1}));
    harness.tick();
    harness.fake.complete(json!({"n": 2}));
    harness.tick();
    edit_snapshot(&harness, &id, |snapshot| {
        snapshot["state"]["record"] = json!("not a run record");
    });

    let error =
        try_resume(&mut harness, &flows, &id, Some("two"), true).expect_err("corrupt snapshot");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Internal),
        "{error:?}"
    );
    assert!(error.detail.contains("snapshot"), "{error:?}");
}

/// snapshot 之后的 `output.pruned` 必须覆盖 snapshot 状态（逻辑删除优先）：
/// 成功 run 的 step_output=drop 在最后一次 compact 之后写事件（#697）。
#[test]
fn resume_reports_output_pruned_when_a_step_is_pruned_after_the_snapshot() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(1),
        flow_journal_on_exceed: Some(crate::platform::settings::JournalOnExceed::Compact),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "retention": {"step_output": "drop"},
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "a.get", "needs": ["one"],
             "input": {"from": {"$from": "/steps/one/output"}}}
        ]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.tick();
    harness.fake.complete(json!({"n": 1}));
    harness.tick();
    harness.fake.complete(json!({"n": 2}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    assert!(
        journal_text(&harness, &id).contains("journal.truncated"),
        "the run must have compacted: {}",
        journal_text(&harness, &id)
    );

    let error = try_resume(&mut harness, &flows, &id, Some("two"), true)
        .expect_err("one was pruned after the snapshot");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Conflict),
        "{error:?}"
    );
    assert!(error.detail.contains("output_pruned"), "{error:?}");
    assert!(error.detail.contains("one"), "{error:?}");
}

/// snapshot 之后的 run scope 逻辑删除同样覆盖 baseline（#697）。
#[test]
fn resume_reports_output_pruned_after_a_run_scope_prune() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(1),
        flow_journal_on_exceed: Some(crate::platform::settings::JournalOnExceed::Compact),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "a.get", "needs": ["one"]}
        ]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.tick();
    harness.fake.complete(json!({"n": 1}));
    harness.tick();
    harness.fake.complete(json!({"n": 2}));
    harness.tick();
    append_journal(
        &harness,
        &id,
        json!({
            "type": "output.pruned",
            "scope": "run",
            "step": "one",
            "reason": "test",
        }),
    );

    let error =
        try_resume(&mut harness, &flows, &id, Some("two"), true).expect_err("run scope prune");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Conflict),
        "{error:?}"
    );
    assert!(error.detail.contains("output_pruned"), "{error:?}");
    assert!(error.detail.contains("one"), "{error:?}");
}

fn try_resume(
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

/// 当前 meta 指针指向的 compact snapshot。
fn snapshot_path(harness: &Harness, run: &str) -> std::path::PathBuf {
    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    let meta_path = dir.join(format!("{run}.journal.meta"));
    let meta: Value = serde_json::from_slice(&std::fs::read(&meta_path).expect("journal meta"))
        .expect("journal meta json");
    let file = meta["snapshot"].as_str().expect("snapshot pointer");
    dir.join(file)
}

fn edit_snapshot(harness: &Harness, run: &str, edit: impl FnOnce(&mut Value)) {
    let path = snapshot_path(harness, run);
    let mut snapshot: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("snapshot")).expect("snapshot json");
    edit(&mut snapshot);
    std::fs::write(
        &path,
        serde_json::to_vec(&snapshot).expect("encode snapshot"),
    )
    .expect("write snapshot");
}

/// compact 把 `one` 的结算删进 snapshot 之后，`resume --from two` 必须从
/// snapshot 继承 `one`，只重跑 two/three（#697）。
#[test]
fn resume_inherits_a_step_that_compaction_moved_into_the_snapshot() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(1),
        flow_journal_on_exceed: Some(crate::platform::settings::JournalOnExceed::Compact),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "a.get", "needs": ["one"],
             "input": {"from": {"$from": "/steps/one/output"}}},
            {"id": "three", "target": "a.get", "needs": ["two"],
             "input": {"from": {"$from": "/steps/two/output"}}}
        ]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    for n in 1..=3 {
        harness.tick();
        harness.fake.complete(json!({"n": n}));
    }
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        journal_text(&harness, &id).contains("journal.truncated"),
        "the run must have compacted: {}",
        journal_text(&harness, &id)
    );

    let resumed = resume(&mut harness, &flows, &id, Some("two"), true);
    let record = harness.engine.get(&resumed).expect("resumed record");
    assert_eq!(record.resumed_from.as_deref(), Some(id.as_str()));
    assert_eq!(record.resumed_step.as_deref(), Some("two"));
    assert!(record.steps[0].resumed, "one 从 snapshot 继承");
    assert_eq!(record.steps[0].state, StepState::Succeeded);

    // 只派发 two；one 不重跑，且 two 拿到的就是旧 one 的输出。
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only two is dispatched");
    assert_eq!(harness.fake.calls[0].arguments, json!({"from": {"n": 1}}));
    harness.fake.complete(json!({"n": 2}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "three is dispatched after two");
    assert_eq!(harness.fake.calls[0].arguments, json!({"from": {"n": 2}}));
    harness.fake.complete(json!({"n": 3}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&resumed).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn resume_rejects_an_item_at_or_past_the_end_of_the_loop() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": [10, 20, 30, 40]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 4},
            "input": {"item": {"$from": "/item"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    for expected in [10, 20, 30, 40] {
        harness.tick();
        assert_eq!(harness.fake.calls[0].arguments["item"], json!(expected));
        harness.fake.complete(json!({"got": expected + 1}));
    }
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );

    let before = harness.engine.list().len();
    for target in ["each#4", "each#5"] {
        let error = try_resume(&mut harness, &flows, &id, Some(target), true)
            .expect_err("item index is outside the loop");
        assert!(
            matches!(error.problem, crate::kernel::failure::Problem::Invalid),
            "{target}: {error:?}"
        );
        assert!(
            error.detail.contains("outside the loop"),
            "must not be masked by output_pruned: {target}: {error:?}"
        );
        assert_eq!(harness.engine.list().len(), before, "{target}");
        harness.fake.calls.clear();
        harness.tick();
        assert!(harness.fake.calls.is_empty(), "{target}");
    }
}

#[test]
fn resume_accepts_the_last_loop_item_index() {
    let mut harness = Harness::new(Settings {
        flow_retention_loop_items: Some(LoopItems::All),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": [10, 20, 30, 40]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 4},
            "input": {"item": {"$from": "/item"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    for expected in [10, 20, 30, 40] {
        harness.tick();
        assert_eq!(harness.fake.calls[0].arguments["item"], json!(expected));
        harness.fake.complete(json!({"got": expected + 1}));
    }
    harness.tick();

    let resumed = try_resume(&mut harness, &flows, &id, Some("each#3"), true)
        .expect("the last item index is valid");
    let record = harness.engine.get(&resumed).expect("resumed record");
    assert_eq!(record.resumed_item, Some(3));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "only item 3 is dispatched");
    assert_eq!(harness.fake.calls[0].arguments["item"], json!(40));
    harness.fake.complete(json!({"got": 41}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&resumed).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn resume_rejects_any_item_for_an_empty_loop() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": []},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 4},
            "input": {"item": {"$from": "/item"}}
        }]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );

    let before = harness.engine.list().len();
    let error = try_resume(&mut harness, &flows, &id, Some("each#0"), true)
        .expect_err("an empty loop has no item index");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Invalid),
        "{error:?}"
    );
    assert_eq!(harness.engine.list().len(), before);
    harness.fake.calls.clear();
    harness.tick();
    assert!(harness.fake.calls.is_empty());
}

#[test]
fn resume_rejects_a_non_array_loop_over_without_leaving_a_run() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": {"not": "an array"}},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 4},
            "input": {"item": {"$from": "/item"}}
        }]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Failed
    );

    let before = harness.engine.list().len();
    let error = try_resume(&mut harness, &flows, &id, Some("each#0"), true)
        .expect_err("loop.over is not an array");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Invalid),
        "{error:?}"
    );
    assert!(error.detail.contains("loop.over"), "{error:?}");
    assert_eq!(harness.engine.list().len(), before);
    harness.fake.calls.clear();
    harness.tick();
    assert!(harness.fake.calls.is_empty());
}

#[test]
fn resume_rolls_back_when_the_final_record_write_fails() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [
            {"id": "one", "target": "a.get"},
            {"id": "two", "target": "db.put", "needs": ["one"]}
        ]
    });
    flows.add("f", &flow);
    let binding = flow.clone();
    let id = harness.submit("f", flow, binding, Value::Null);
    harness.tick();
    harness.fake.complete(json!({"n": 1}));
    harness.tick();
    harness.fake.fail(Failure::new(
        crate::kernel::failure::Class::ImplementationError,
        crate::kernel::failure::Retry::Never,
        "boom",
    ));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Failed
    );

    let before = harness.engine.list().len();
    let before_files = run_files(&harness);
    // submit_shared 的第一笔 record 写入放行，resume 的最终写回失败。
    harness.engine.store.fail_save_after_for_test(1);
    let error = try_resume(&mut harness, &flows, &id, None, true)
        .expect_err("the final record write fails");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Internal),
        "{error:?}"
    );
    assert_eq!(
        run_files(&harness),
        before_files,
        "rollback must remove the new record and journal"
    );
    assert_eq!(harness.engine.list().len(), before);
    harness.fake.calls.clear();
    harness.tick();
    assert!(harness.fake.calls.is_empty());
}

/// `<data>/flow-runs` 顶层的文件（record / journal / snapshot）；不含 blobs 子目录。
fn run_files(harness: &Harness) -> Vec<String> {
    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    files.sort();
    files
}
