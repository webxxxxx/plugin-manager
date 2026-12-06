#![cfg(test)]
//! #692：journal 接线、启动恢复、`flow.recover` 与通知 outbox。
//!
//! 每个「崩溃点」都用 `Harness::restart` 模拟：丢掉进程内状态，同一个 data
//! 目录起一个新引擎，只靠 journal 接回去。

use super::*;
use crate::orchestrate::ops::engine::FlowSource;
use crate::orchestrate::ops::journal::RecoveryAction;

/// 恢复时能重新解析的 flow 定义（模拟 supervisor 注册表）。
struct Flows {
    plans: BTreeMap<String, Value>,
}

impl Flows {
    fn new() -> Flows {
        Flows {
            plans: BTreeMap::new(),
        }
    }

    fn add(&mut self, service: &str, flow: &Value) {
        self.plans.insert(service.to_string(), flow.clone());
    }
}

impl FlowSource for Flows {
    fn plan(&self, service: &str) -> Option<(crate::orchestrate::model::Flow, Value)> {
        let flow = self.plans.get(service)?;
        let parsed =
            crate::orchestrate::parse(flow, &crate::platform::limits::test_default()).ok()?;
        Some((parsed, flow.clone()))
    }
}

fn submit_armed(harness: &mut Harness, flows: &mut Flows, service: &str, flow: Value) -> String {
    flows.add(service, &flow);
    harness.submit(service, flow, json!({}), Value::Null)
}

/// 往 run 的 journal 段尾追加一条事件（模拟「进程在写事件前后的某一刻死掉」）。
fn append_journal(harness: &Harness, run: &str, mut event: Value) {
    use std::io::Write as _;
    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    let mut path = None;
    let mut last_seq = 0u64;
    for entry in std::fs::read_dir(&dir).expect("journal dir").flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(&format!("{run}.journal.")) || !name.ends_with(".jsonl") {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).expect("journal");
        for line in text.lines() {
            if let Ok(event) = serde_json::from_str::<Value>(line) {
                last_seq = last_seq.max(event["seq"].as_u64().unwrap_or(0));
            }
        }
        path = Some(entry.path());
    }
    event["v"] = json!(1);
    event["seq"] = json!(last_seq + 1);
    event["at"] = json!("2026-12-07T00:00:00.000Z");
    event["run"] = json!(run);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path.expect("journal segment"))
        .expect("append");
    writeln!(file, "{event}").expect("write event");
}

fn journal_text(harness: &Harness, run: &str) -> String {
    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return String::new();
    };
    let mut text = String::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(&format!("{run}.journal.")) || !name.ends_with(".jsonl") {
            continue;
        }
        text.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
    }
    text
}

#[test]
fn a_queued_run_is_reenqueued_on_the_same_id() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    // 先不 tick：run.queued 已经落盘。
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    let record = harness.engine.get(&id).expect("same run id");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(harness.engine.list().len(), 1, "不新建 run");
}

#[test]
fn a_read_in_flight_at_kill_is_retried_on_the_same_run() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "未知只读调用自动重试");
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    let record = harness.engine.get(&id).expect("same run id");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(harness.engine.list().len(), 1, "不新建 run");
}

#[test]
fn an_unknown_non_idempotent_write_pauses_and_approve_refuses_it() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "db.put"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.pause_reason.as_deref(), Some("interrupted"));
    // 非幂等写只等 flow.recover，flow.approve 不再裁决它。
    let now = harness.now;
    let clock = harness.clock;
    assert!(harness.engine.approve(&id, None, now, &clock).is_none());
    let journal = journal_text(&harness, &id);
    assert!(journal.contains("run.queued"), "{journal}");
    assert!(journal.contains("step.dispatched"), "{journal}");
}

#[test]
fn an_idempotent_write_retry_keeps_the_same_idempotency_key() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "db.put"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    let first = harness.fake.calls[0].idempotency.clone();
    assert_eq!(first.as_deref(), Some(format!("{id}:one").as_str()));
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, true);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "幂等写自动重试");
    assert_eq!(
        harness.fake.calls[0].idempotency, first,
        "重试沿用同一个幂等键（至少一次投递靠它收敛）"
    );
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn recover_retry_redispatches_the_unknown_step() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "db.put"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    assert!(
        harness.fake.calls[0].idempotency.is_none(),
        "非幂等写不带幂等键"
    );
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    let now = harness.now;
    let clock = harness.clock;
    let value = harness
        .engine
        .recover(
            &id,
            Some("one"),
            None,
            RecoveryAction::Retry,
            None,
            None,
            now,
            &clock,
        )
        .expect("retry accepted");
    assert_eq!(value["action"], "retry");
    let before = journal_text(&harness, &id);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    let after = journal_text(&harness, &id);
    assert!(after.len() > before.len());
    assert!(after.contains("step.recovery_decided"), "{after}");
}

#[test]
fn a_completion_recorded_before_a_kill_is_settled_without_replaying_the_call() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    // 崩溃点：step.completed 已落盘、step.settled 还没写。
    append_journal(
        &harness,
        &id,
        json!({"type": "step.completed", "step": "one", "attempt": 1, "state": "succeeded"}),
    );
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 0, "已完成的调用不再重放");
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn recover_fail_settles_the_step_and_fails_the_run() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "db.put"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    let now = harness.now;
    let clock = harness.clock;
    harness
        .engine
        .recover(
            &id,
            None,
            None,
            RecoveryAction::Fail,
            None,
            None,
            now,
            &clock,
        )
        .expect("fail accepted");
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(record.steps[0].state, StepState::Failed);
    assert_eq!(
        record.steps[0].detail.as_deref(),
        Some("interrupted, recovered by operator")
    );
}

#[test]
fn recover_success_needs_an_output_and_marks_the_step_operator_settled() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "db.put"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    let now = harness.now;
    let clock = harness.clock;
    // 无 output 的假成功被拒绝。
    assert!(harness
        .engine
        .recover(
            &id,
            None,
            None,
            RecoveryAction::Success,
            None,
            None,
            now,
            &clock
        )
        .is_err());
    harness
        .engine
        .recover(
            &id,
            None,
            None,
            RecoveryAction::Success,
            Some(json!({"written": true})),
            Some("checked by hand".into()),
            now,
            &clock,
        )
        .expect("success accepted");
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert!(record.steps[0].operator, "operator: true");
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("{\"written\":true}")
    );
}

#[test]
fn deleting_a_finished_run_does_not_resurrect_it_on_restart() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
    harness.engine.delete_run(&id).expect("delete");
    harness.restart(&flows);
    assert!(
        harness.engine.get(&id).is_none(),
        "journal 跟着记录一起删，重启不会重建"
    );
    assert!(harness.engine.list().is_empty());
}

#[test]
fn flow_recovery_auto_retries_an_unknown_non_idempotent_write() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({
        "recovery": "auto",
        "steps": [{"id": "one", "target": "db.put"}]
    });
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "auto：写不幂等也自动重试");
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn flow_recovery_fail_fails_the_run_without_operator_input() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({
        "recovery": "fail",
        "steps": [{"id": "one", "target": "db.put"}]
    });
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Failed);
    assert_eq!(
        record.error.as_ref().map(|error| error.class.as_str()),
        Some("implementation_error")
    );
    assert_eq!(harness.fake.calls.len(), 0);
}

#[test]
fn deciding_one_unknown_step_keeps_the_run_paused_until_the_rest_are_decided() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({"steps": [
        {"id": "one", "target": "db.put"},
        {"id": "two", "target": "db.put"}
    ]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "两个未知调用同时在飞");
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    assert_eq!(
        harness
            .engine
            .get(&id)
            .expect("record")
            .pause_reason
            .as_deref(),
        Some("interrupted")
    );
    let now = harness.now;
    let clock = harness.clock;
    harness
        .engine
        .recover(
            &id,
            Some("one"),
            None,
            RecoveryAction::Retry,
            None,
            None,
            now,
            &clock,
        )
        .expect("first step decided");
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(
        record.state,
        RunState::Paused,
        "另一个未知 step 还没裁决：run 不能先跑"
    );
    harness
        .engine
        .recover(
            &id,
            Some("two"),
            None,
            RecoveryAction::Retry,
            None,
            None,
            now,
            &clock,
        )
        .expect("second step decided");
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Running
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "两个 step 重新派发");
    while !harness.fake.calls.is_empty() {
        harness.fake.complete(json!({"ok": 1}));
        harness.tick();
    }
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn recover_success_rejects_an_output_over_the_run_byte_budget() {
    let mut harness = Harness::new(Settings {
        flow_max_bytes_per_run: Some(16),
        ..settings()
    });
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "db.put"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    let now = harness.now;
    let clock = harness.clock;
    let too_big = json!({"payload": "x".repeat(128)});
    let error = harness
        .engine
        .recover(
            &id,
            None,
            None,
            RecoveryAction::Success,
            Some(too_big),
            None,
            now,
            &clock,
        )
        .expect_err("oversized output is rejected");
    assert!(error.detail.contains("flow_max_bytes_per_run"), "{error:?}");
    // 拒绝之后现场不动：仍然暂停等裁决。
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.pause_reason.as_deref(), Some("interrupted"));
}

#[test]
fn a_recovered_gate_pause_still_waits_for_approve() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "a.get", "gate": true}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused
    );
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.pause_reason.as_deref(), Some("gate"));
    let now = harness.now;
    let clock = harness.clock;
    assert!(harness.engine.approve(&id, None, now, &clock).is_some());
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn a_completed_step_survives_a_kill_and_is_not_run_again() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [
        {"id": "one", "target": "a.get"},
        {"id": "two", "target": "a.get", "needs": ["one"],
         "input": {"from": {"$from": "/steps/one/output"}}}
    ]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    harness.fake.complete(json!({"n": 1}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "第二步已派发");
    assert_eq!(harness.fake.calls[0].arguments, json!({"from": {"n": 1}}));
    // 崩溃：第一步的 output 只存在于 journal/blob。
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.tick();
    // 第二步是未知只读调用：重试它，不重跑第一步。
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(harness.fake.calls[0].arguments, json!({"from": {"n": 1}}));
    harness.fake.complete(json!({"n": 2}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].state, StepState::Succeeded);
    assert_eq!(record.steps[1].state, StepState::Succeeded);
}

#[test]
fn a_loop_in_flight_at_kill_resumes_from_the_same_run() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": [10, 20]},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 5},
            "input": {"item": {"$from": "/item"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    });
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "第一项在飞");
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.tick();
    // 只读 loop 的未知调用整步重跑（item 级恢复在 #693）。
    for _ in 0..2 {
        assert_eq!(harness.fake.calls.len(), 1);
        let item = harness.fake.calls[0].arguments["item"].clone();
        harness.fake.complete(json!({"got": item}));
        harness.tick();
    }
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].loop_.as_ref().expect("loop").total, 2);
    assert_eq!(harness.engine.list().len(), 1);
}

#[test]
fn a_pending_notification_is_resent_after_a_restart() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("url.post", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [{"id": "one", "target": "a.get"}],
        "on_complete": {"target": "url.post", "input": {"state": {"$from": "/run/state"}}}
    });
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "通知已发出");
    assert_eq!(
        harness
            .engine
            .get(&id)
            .expect("record")
            .notification
            .unwrap()
            .state,
        NotificationState::Pending
    );
    // 通知还在飞时崩溃：重启后 outbox 从 journal 重建并重发。
    harness.restart(&flows);
    harness.fake = Fake::default()
        .with_target("a.get", Effect::Read, true)
        .with_target("url.post", Effect::Read, true);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "通知重发");
    harness.fake.complete(json!(null));
    harness.tick();
    let notification = harness
        .engine
        .get(&id)
        .expect("record")
        .notification
        .unwrap();
    assert_eq!(notification.state, NotificationState::Succeeded);
    let journal = journal_text(&harness, &id);
    assert!(journal.contains("notification.queued"), "{journal}");
    assert!(journal.contains("notification.sent"), "{journal}");
}

#[test]
fn a_journal_limit_pause_can_be_compacted_and_resumed() {
    let mut harness = Harness::new(Settings {
        flow_journal_max_events: Some(4),
        ..settings()
    });
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({"steps": [{"id": "one", "target": "a.get"}]});
    let id = submit_armed(&mut harness, &mut flows, "f", flow);
    harness.tick();
    harness.fake.complete(json!({"ok": 1}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.pause_reason.as_deref(), Some("journal_limit"));
    let now = harness.now;
    let clock = harness.clock;
    assert!(harness.engine.approve(&id, None, now, &clock).is_none());
    let value = harness
        .engine
        .compact_journal(&id, &clock)
        .expect("compacted");
    assert_eq!(value["run"], id);
    assert_eq!(value["state"], "running");
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}
