#![cfg(test)]
//! #693：loop/repeat 的 per-item/per-round 恢复与 flow.recover --item。

use super::*;
use crate::orchestrate::model::RunRecord;
use crate::orchestrate::ops::journal::RecoveryAction;

const LOOP_ITEMS: usize = 1000;

fn loop_flow() -> Value {
    json!({
        "const": {"items": (0..LOOP_ITEMS).collect::<Vec<_>>()},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 1000},
            "input": {"item": {"$from": "/item"}, "index": {"$from": "/index"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    })
}

/// 一直推进到 run 终态；每个 in-flight 调用用 `got = item + 1` 完成。
fn drive(harness: &mut Harness) {
    for _ in 0..(LOOP_ITEMS * 4 + 20) {
        if harness.fake.calls.is_empty() {
            if harness
                .engine
                .list()
                .iter()
                .any(|run| run.state.is_finished())
            {
                return;
            }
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
        let arguments = harness.fake.calls[0].arguments.clone();
        let item = arguments["item"].as_u64().unwrap_or(0);
        harness.fake.complete(json!({"got": item + 1}));
        harness.tick();
    }
}

fn submit_loop(harness: &mut Harness, flows: &mut Flows) -> String {
    flows.add("f", &loop_flow());
    harness.submit("f", loop_flow(), json!({}), Value::Null)
}

/// 跑一条 1000 项 loop：\`kill_after\` 是在完成多少项之后崩溃（\`None\` = 不崩）。
fn run_loop(kill_after: Option<usize>, flows: &mut Flows) -> RunRecord {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let id = submit_loop(&mut harness, flows);
    harness.tick();
    let completed = kill_after.unwrap_or(LOOP_ITEMS);
    for _ in 0..completed {
        let item = harness.fake.calls[0].arguments["item"]
            .as_u64()
            .expect("item");
        harness.fake.complete(json!({"got": item + 1}));
        harness.tick();
    }
    if kill_after.is_some() {
        harness.restart(flows);
        harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    }
    drive(&mut harness);
    harness.engine.get(&id).expect("record")
}

/// 崩溃恢复后的投影必须与不崩溃跑完一致（记录里只留 8 KiB 预览与字节数）。
fn assert_same_output(crashed: &RunRecord, baseline: &RunRecord) {
    assert_eq!(crashed.state, baseline.state);
    assert_eq!(
        crashed.steps[0].output_preview, baseline.steps[0].output_preview,
        "输出数组（顺序与内容）必须一致"
    );
    assert_eq!(
        crashed.steps[0].output_bytes, baseline.steps[0].output_bytes,
        "输出字节数必须一致"
    );
    assert_eq!(
        crashed.steps[0].loop_.as_ref().map(|record| record.total),
        baseline.steps[0].loop_.as_ref().map(|record| record.total)
    );
}

#[test]
fn a_thousand_item_loop_killed_at_item_zero_resumes_with_the_same_output() {
    let mut flows = Flows::new();
    let crashed = run_loop(Some(0), &mut flows);
    let baseline = run_loop(None, &mut flows);
    assert_same_output(&crashed, &baseline);
    assert_eq!(crashed.state, RunState::Succeeded);
    let loop_record = crashed.steps[0].loop_.as_ref().expect("loop");
    assert_eq!(loop_record.total, 1000);
    assert_eq!(loop_record.succeeded, 1000);
}

#[test]
fn a_thousand_item_loop_killed_at_item_500_resumes_from_that_item() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let id = submit_loop(&mut harness, &mut flows);
    harness.tick();
    // 完成前 500 项（0..500），第 500 项在飞时崩溃。
    for _ in 0..500 {
        let arguments = harness.fake.calls[0].arguments.clone();
        let item = arguments["item"].as_u64().expect("item");
        harness.fake.complete(json!({"got": item + 1}));
        harness.tick();
    }
    assert_eq!(harness.fake.calls.len(), 1);
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    // 恢复后第一件事是从第 500 项继续，而不是从头再跑。
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1);
    assert_eq!(harness.fake.calls[0].arguments["item"], json!(500));
    drive(&mut harness);
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    let loop_record = record.steps[0].loop_.as_ref().expect("loop");
    assert_eq!(loop_record.total, 1000);
    assert_eq!(loop_record.succeeded, 1000);
    assert_eq!(loop_record.failed, 0);
    // 与不崩溃跑完的输出一致。
    let mut baseline_flows = Flows::new();
    let baseline = run_loop(None, &mut baseline_flows);
    assert_same_output(&record, &baseline);
}

#[test]
fn repeat_resumes_mid_round_and_keeps_the_final_output() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {},
        "steps": [{
            "id": "poll", "target": "a.get",
            "repeat": {"max": 5, "until": {"$eq": [{"$from": "/reply/done"}, true]}}
        }]
    });
    flows.add("f", &flow);
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "第 1 轮在飞");
    // 崩溃在 round 1 的调用里。
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "第 1 轮重新派发");
    harness.fake.complete(json!({"done": true}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].repeat_.as_ref().expect("repeat").rounds, 1);
}

#[test]
fn repeat_completes_a_round_that_was_recorded_but_not_settled() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [{
            "id": "poll", "target": "a.get",
            "repeat": {"max": 5, "until": {"$eq": [{"$from": "/reply/done"}, true]}}
        }]
    });
    flows.add("f", &flow);
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    // 崩溃点：round 1 的 completed 已落盘、until 还没求值。
    let reply = put_test_blob(&harness, &json!({"done": false}));
    append_journal(
        &harness,
        &id,
        json!({"type": "step.completed", "step": "poll", "attempt": 1, "state": "succeeded",
               "round": 1, "output": reply}),
    );
    harness.restart(&flows);
    eprintln!(
        "REPEAT AFTER RESTART {:?}",
        harness
            .engine
            .get(&id)
            .map(|r| (r.state, r.steps[0].state, r.steps[0].repeat_.clone()))
    );
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    harness.tick();
    eprintln!(
        "REPEAT AFTER TICK {:?} calls={}",
        harness
            .engine
            .get(&id)
            .map(|r| (r.state, r.steps[0].state, r.steps[0].repeat_.clone())),
        harness.fake.calls.len()
    );
    // until(null) 为 false：继续 round 2，不重放 round 1。
    assert_eq!(harness.fake.calls.len(), 1, "进入 round 2");
    harness.fake.complete(json!({"done": true}));
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    assert_eq!(record.steps[0].repeat_.as_ref().expect("repeat").rounds, 2);
}

#[test]
fn compacting_a_paused_loop_resumes_from_the_next_item() {
    let settings = Settings {
        flow_journal_max_events: Some(30),
        ..settings()
    };
    let mut harness = Harness::new(settings);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": (0..20).collect::<Vec<_>>()},
        "steps": [{
            "id": "each", "target": "a.get",
            "loop": {"over": {"$from": "/const/items"}, "max": 20},
            "input": {"item": {"$from": "/item"}},
            "output": {"got": {"$from": "/reply/got"}}
        }]
    });
    flows.add("f", &flow);
    let id = harness.submit("f", flow, json!({}), Value::Null);
    let mut paused = false;
    let mut completed = 0usize;
    for _ in 0..100 {
        let record = harness.engine.get(&id).expect("record");
        if record.state == RunState::Paused {
            assert_eq!(record.pause_reason.as_deref(), Some("journal_limit"));
            paused = true;
            break;
        }
        if record.state.is_finished() {
            break;
        }
        if harness.fake.calls.is_empty() {
            harness.tick();
        } else {
            let item = harness.fake.calls[0].arguments["item"]
                .as_u64()
                .expect("item");
            harness.fake.complete(json!({"got": item + 1}));
            completed += 1;
            harness.tick();
        }
    }
    assert!(paused, "journal 上限应该在 item 边界停顿");
    let clock = harness.clock;
    harness
        .engine
        .compact_journal(&id, &clock)
        .expect("compact");
    // compact 之后立刻 kill -9：恢复必须从 snapshot 的 item 状态接上，
    // 只补跑剩余 item，不从头再来。
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.get", Effect::Read, true);
    let mut calls_after = 0usize;
    let mut compactions = 0;
    for _ in 0..40 {
        let record = harness.engine.get(&id).expect("record");
        if record.state.is_finished() {
            break;
        }
        if record.state == RunState::Paused {
            assert_eq!(record.pause_reason.as_deref(), Some("journal_limit"));
            harness
                .engine
                .compact_journal(&id, &clock)
                .expect("compact");
            compactions += 1;
            continue;
        }
        if harness.fake.calls.is_empty() {
            harness.tick();
        } else {
            let item = harness.fake.calls[0].arguments["item"]
                .as_u64()
                .expect("item");
            harness.fake.complete(json!({"got": item + 1}));
            calls_after += 1;
            harness.tick();
        }
    }
    let _ = compactions;
    assert_eq!(
        calls_after,
        20 - completed,
        "恢复只补跑未完成 item，不重跑 snapshot 里的前缀"
    );
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    let loop_record = record.steps[0].loop_.as_ref().expect("loop");
    assert_eq!(loop_record.total, 20);
    assert_eq!(loop_record.succeeded, 20);
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("[{\"got\":1},{\"got\":2},{\"got\":3},{\"got\":4},{\"got\":5},{\"got\":6},{\"got\":7},{\"got\":8},{\"got\":9},{\"got\":10},{\"got\":11},{\"got\":12},{\"got\":13},{\"got\":14},{\"got\":15},{\"got\":16},{\"got\":17},{\"got\":18},{\"got\":19},{\"got\":20}]")
    );
}

#[test]
fn retrying_loop_items_one_by_one_resumes_when_none_are_left() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": [1, 2]},
        "steps": [{
            "id": "each", "target": "db.put",
            "loop": {"over": {"$from": "/const/items"}, "max": 2, "parallel": 2},
            "input": {"item": {"$from": "/item"}}
        }]
    });
    flows.add("f", &flow);
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2);
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    let now = harness.now;
    let clock = harness.clock;
    harness
        .engine
        .recover(
            &id,
            Some("each"),
            Some(0),
            RecoveryAction::Retry,
            None,
            None,
            now,
            &clock,
        )
        .expect("item 0 retried");
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused,
        "item 1 仍未裁决"
    );
    harness
        .engine
        .recover(
            &id,
            Some("each"),
            Some(1),
            RecoveryAction::Retry,
            None,
            None,
            now,
            &clock,
        )
        .expect("item 1 retried");
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Running,
        "全部裁决完必须恢复"
    );
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "两项重新派发");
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
fn recover_retries_an_unknown_repeat_round() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("a.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({
        "steps": [{
            "id": "poll", "target": "a.put",
            "repeat": {"max": 5, "until": {"$eq": [{"$from": "/reply/done"}, true]}}
        }]
    });
    flows.add("f", &flow);
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "第 1 轮在飞");
    harness.restart(&flows);
    harness.fake = Fake::default().with_target("a.put", Effect::Write, false);
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.pause_reason.as_deref(), Some("interrupted"));
    let now = harness.now;
    let clock = harness.clock;
    harness
        .engine
        .recover(
            &id,
            None,
            None,
            RecoveryAction::Retry,
            None,
            None,
            now,
            &clock,
        )
        .expect("repeat round decided");
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 1, "第 1 轮重新派发");
    harness.fake.complete(json!({"done": true}));
    harness.tick();
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Succeeded
    );
}

#[test]
fn recover_can_decide_one_loop_item_at_a_time() {
    let mut harness = Harness::new(settings());
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    let mut flows = Flows::new();
    let flow = json!({
        "const": {"items": [1, 2]},
        "steps": [{
            "id": "each", "target": "db.put",
            "loop": {"over": {"$from": "/const/items"}, "max": 2, "parallel": 2, "max_failures": 1},
            "input": {"item": {"$from": "/item"}}
        }]
    });
    flows.add("f", &flow);
    let id = harness.submit("f", flow, json!({}), Value::Null);
    harness.tick();
    assert_eq!(harness.fake.calls.len(), 2, "两项都在飞");
    harness.restart(&flows);
    eprintln!(
        "AFTER RESTART {:?}",
        harness
            .engine
            .get(&id)
            .map(|r| (r.state, r.pause_reason.clone(), r.steps[0].state))
    );
    harness.fake = Fake::default().with_target("db.put", Effect::Write, false);
    harness.tick();
    eprintln!(
        "AFTER TICK {:?}",
        harness
            .engine
            .get(&id)
            .map(|r| (r.state, r.pause_reason.clone(), r.steps[0].state))
    );
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Paused);
    assert_eq!(record.pause_reason.as_deref(), Some("interrupted"));
    let now = harness.now;
    let clock = harness.clock;
    // 越界的 item 被拒绝。
    assert!(harness
        .engine
        .recover(
            &id,
            Some("each"),
            Some(9),
            RecoveryAction::Retry,
            None,
            None,
            now,
            &clock
        )
        .is_err());
    // 先裁决 item 0：成功（操作员给 mapped output）。
    harness
        .engine
        .recover(
            &id,
            Some("each"),
            Some(0),
            RecoveryAction::Success,
            Some(json!({"written": 1})),
            Some("checked".into()),
            now,
            &clock,
        )
        .expect("item 0 decided");
    assert_eq!(
        harness.engine.get(&id).expect("record").state,
        RunState::Paused,
        "还有 item 1 未裁决"
    );
    // 再裁决 item 1：判失败；max_failures=1 容忍它，run 继续。
    harness
        .engine
        .recover(
            &id,
            Some("each"),
            Some(1),
            RecoveryAction::Fail,
            None,
            None,
            now,
            &clock,
        )
        .expect("item 1 decided");
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Running);
    harness.tick();
    let record = harness.engine.get(&id).expect("record");
    assert_eq!(record.state, RunState::Succeeded);
    let loop_record = record.steps[0].loop_.as_ref().expect("loop");
    assert_eq!(loop_record.succeeded, 1);
    assert_eq!(loop_record.failed, 1);
}
