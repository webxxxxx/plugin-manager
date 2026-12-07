#![cfg(test)]
//! #693：journal 驱动的 flow.resume（含 --from step#item）。

use super::*;
use crate::orchestrate::ops::engine::FlowSource;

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

/// compact 把 `one` 的结算删进 snapshot 之后，`resume --from two` 不能再
/// 假装能继承它：拒绝，而不是静默把上游重跑一遍（#696）。
#[test]
fn resume_refuses_when_the_inherited_step_was_compacted_away() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(2),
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
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(
        journal_text(&harness, &id).contains("journal.truncated"),
        "the run must have compacted: {}",
        journal_text(&harness, &id)
    );
    // snapshot 仍让重跑计划看到 one，但事件已经不在保留区间。
    assert!(harness
        .engine
        .journal_view(&id)
        .expect("view")
        .steps
        .contains_key("one"));

    let error = try_resume(&mut harness, &flows, &id, Some("two"), true)
        .expect_err("resume must refuse the compacted prefix");
    assert!(
        matches!(error.problem, crate::kernel::failure::Problem::Conflict),
        "{error:?}"
    );
    let message = error.detail;
    assert!(message.contains("compaction"), "{message}");
    assert!(message.contains("one"), "{message}");

    // 从 one 重跑就无需继承：允许。
    let resumed = try_resume(&mut harness, &flows, &id, Some("one"), true)
        .expect("resume from the compacted step");
    assert_ne!(resumed, id);
}
