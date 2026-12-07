#![cfg(test)]
//! #700：子流派发绑定、reply 重接与 reattach。
//!
//! 崩溃用 `Harness::restart` 模拟：同一个 data 目录起一个新引擎，只靠 journal
//! 接回去。复合目标走 `HybridCalls`，叶子能力走 `Fake`。

use super::hybrid::HybridCalls;
use super::*;
use crate::orchestrate::ops::journal::RecoveryAction;

fn child_flow() -> Value {
    json!({
        "steps": [{"id": "run", "target": "a.get"}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    })
}

fn single_step_flow(step: Value) -> Value {
    json!({"steps": [step]})
}

fn hybrid(harness: &Harness) -> HybridCalls {
    let mut calls = HybridCalls::new(
        harness.engine.handle(),
        Fake::default().with_target("a.get", Effect::Read, true),
    );
    calls.composite("child", child_flow());
    calls.fake.binding = Some(json!({}));
    calls
}

fn flows_for(flow: &Value) -> Flows {
    let mut flows = Flows::new();
    flows.add("parent", flow);
    flows.add("child", &child_flow());
    flows
}

fn child_of(harness: &Harness, parent: &str) -> crate::orchestrate::model::RunRecord {
    harness
        .engine
        .list()
        .into_iter()
        .find(|run| run.parent_run.as_deref() == Some(parent))
        .expect("child run")
}

/// 跑到 parent 下出现一条 child run（child 已经准入）。
fn run_until_child(harness: &mut Harness, calls: &mut HybridCalls, parent: &str) {
    for _ in 0..6 {
        harness.advance(1);
        harness.engine.tick(harness.now, &harness.clock, calls);
        if harness
            .engine
            .list()
            .iter()
            .any(|run| run.parent_run.as_deref() == Some(parent))
        {
            return;
        }
    }
    panic!("child run was never admitted");
}

fn tick_until_finished(harness: &mut Harness, calls: &mut HybridCalls, parent: &str, reply: Value) {
    for _ in 0..12 {
        harness.advance(1);
        harness.engine.tick(harness.now, &harness.clock, calls);
        if !calls.fake.calls.is_empty() {
            calls.fake.complete(reply.clone());
        }
        if harness
            .engine
            .get(parent)
            .is_some_and(|record| record.state.is_finished())
        {
            return;
        }
    }
    let record = harness.engine.get(parent);
    panic!(
        "run {parent} did not finish: {record:?}\nruns: {:?}\njournal: {}",
        harness.engine.list(),
        journal_text(harness, parent)
    );
}

#[test]
fn a_subflow_dispatch_records_the_child_binding() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({"id": "call", "target": "child.run"}));
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);
    tick_until_finished(&mut harness, &mut calls, &parent, json!({"ok": 1}));

    let child = child_of(&harness, &parent);
    assert_eq!(child.parent_step.as_deref(), Some("call"));
    assert_eq!(child.parent_attempt, Some(1));
    assert_eq!(child.parent_item, None);
    assert_eq!(child.parent_round, None);
    assert!(child.reply_blob.is_some(), "reply blob 必须落盘");
    let journal = journal_text(&harness, &parent);
    assert!(
        journal.contains("step.dispatched") && journal.contains("\"child\":\"r-"),
        "父 journal 必须记下这次派发的 child id: {journal}"
    );
    let child_journal = journal_text(&harness, &child.id);
    assert!(
        child_journal.contains("\"parent_attempt\":1")
            && child_journal.contains("\"parent_step\":\"call\""),
        "child journal 必须记下父派发坐标: {child_journal}"
    );
    assert_eq!(
        harness.engine.get(&parent).expect("parent").state,
        RunState::Succeeded
    );
}

#[test]
fn a_finished_child_is_settled_after_restart_without_a_new_dispatch() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({"id": "call", "target": "child.run"}));
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);
    let child = child_of(&harness, &parent);

    // 崩溃发生在 child 已成功、父 step 还没写 step.completed 之间：只补 child 的
    // run.finished，父 journal 保持「只派发、未完成」。
    let reply = json!({"ok": 42});
    let blob = put_test_blob(&harness, &reply);
    append_journal(
        &harness,
        &child.id,
        json!({"type": "run.finished", "state": "succeeded", "output": blob}),
    );

    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    harness.advance(1);
    harness.engine.tick(harness.now, &harness.clock, &mut calls);

    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(record.state, RunState::Succeeded, "{record:?}");
    assert_eq!(
        record.steps[0].output_preview.as_deref(),
        Some("{\"ok\":42}")
    );
    let journal = journal_text(&harness, &parent);
    assert_eq!(
        journal.matches("\"type\":\"step.dispatched\"").count(),
        1,
        "reply 重接不能再派发: {journal}"
    );
    assert_eq!(
        harness
            .engine
            .list()
            .iter()
            .filter(|run| run.parent_run.as_deref() == Some(parent.as_str()))
            .count(),
        1,
        "child 必须恰 1 条"
    );
}

#[test]
fn a_live_child_is_reattached_after_restart() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({"id": "call", "target": "child.run"}));
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);

    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    harness.advance(1);
    harness.engine.tick(harness.now, &harness.clock, &mut calls);
    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(record.state, RunState::Running, "{record:?}");
    assert_eq!(record.pause_reason, None, "{record:?}");

    tick_until_finished(&mut harness, &mut calls, &parent, json!({"ok": 7}));
    assert_eq!(
        harness.engine.get(&parent).expect("parent").state,
        RunState::Succeeded
    );
    assert_eq!(
        harness
            .engine
            .list()
            .iter()
            .filter(|run| run.parent_run.as_deref() == Some(parent.as_str()))
            .count(),
        1,
        "reattach 不能再建 child"
    );
}

#[test]
fn a_failed_child_settles_the_parent_step() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({"id": "call", "target": "child.run",
                                        "retry": {"attempts": 1}}));
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);
    let child = child_of(&harness, &parent);

    append_journal(
        &harness,
        &child.id,
        json!({"type": "run.finished", "state": "failed",
               "error": {"class": "write_failed", "detail": "child boom"}}),
    );
    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    harness.advance(1);
    harness.engine.tick(harness.now, &harness.clock, &mut calls);

    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(record.state, RunState::Failed, "{record:?}");
    assert_eq!(
        record.error.as_ref().map(|error| error.class.as_str()),
        Some("write_failed")
    );
    assert_eq!(
        journal_text(&harness, &parent)
            .matches("\"type\":\"step.dispatched\"")
            .count(),
        1,
        "终态 child 不该触发重派"
    );
}

#[test]
fn a_cancelled_child_settles_the_parent_step() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({"id": "call", "target": "child.run",
                                        "retry": {"attempts": 1}}));
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);
    let child = child_of(&harness, &parent);

    append_journal(
        &harness,
        &child.id,
        json!({"type": "run.finished", "state": "cancelled"}),
    );
    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    harness.advance(1);
    harness.engine.tick(harness.now, &harness.clock, &mut calls);

    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(record.state, RunState::Failed, "{record:?}");
    assert_eq!(
        record.error.as_ref().map(|error| error.class.as_str()),
        Some("cancelled")
    );
    assert_eq!(
        journal_text(&harness, &parent)
            .matches("\"type\":\"step.dispatched\"")
            .count(),
        1,
        "终态 child 不该触发重派"
    );
}

#[test]
fn an_unreadable_child_fails_closed_and_refuses_retry() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({"id": "call", "target": "child.run"}));
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);
    let child = child_of(&harness, &parent);

    // succeeded，但 reply blob 指向不存在的内容：读不回，不能重派。
    append_journal(
        &harness,
        &child.id,
        json!({"type": "run.finished", "state": "succeeded",
               "output": format!("sha256:{}", "0".repeat(64))}),
    );
    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    harness.advance(1);
    harness.engine.tick(harness.now, &harness.clock, &mut calls);

    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(record.state, RunState::Paused, "{record:?}");
    assert_eq!(record.pause_reason.as_deref(), Some("interrupted"));
    assert!(
        harness.flow_log().contains(&child.id),
        "paused 的 detail 必须点名 child id: {}",
        harness.flow_log()
    );

    let now = harness.now;
    let clock = harness.clock;
    let retried = harness.engine.recover(
        &parent,
        None,
        None,
        RecoveryAction::Retry,
        None,
        None,
        now,
        &clock,
    );
    assert!(
        retried.is_err(),
        "已有 child 绑定（读不回）时 --retry 必须拒绝"
    );
}

#[test]
fn a_compacted_paused_parent_keeps_the_child_binding() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = json!({"steps": [
        {"id": "call", "target": "child.run"},
        {"id": "gate", "target": "a.get", "gate": true}
    ]});
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    let mut paused = false;
    for _ in 0..10 {
        harness.advance(1);
        harness.engine.tick(harness.now, &harness.clock, &mut calls);
        paused = harness
            .engine
            .get(&parent)
            .is_some_and(|record| record.state == RunState::Paused);
        if paused
            && harness
                .engine
                .list()
                .iter()
                .any(|run| run.parent_run.as_deref() == Some(parent.as_str()))
        {
            break;
        }
    }
    assert!(paused, "gate 必须把父 run 停住");
    let child = child_of(&harness, &parent);

    harness
        .engine
        .compact_journal(&parent, &harness.clock)
        .expect("compact paused parent");
    assert!(
        !journal_text(&harness, &parent).contains(&child.id),
        "compact 之后 child 绑定应该只留在 snapshot 里"
    );
    assert!(
        snapshot_text(&harness, &parent).contains(&child.id),
        "snapshot 必须留下 child 绑定: {}",
        snapshot_text(&harness, &parent)
    );

    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    let now = harness.now;
    let clock = harness.clock;
    assert!(
        harness.engine.approve(&parent, None, now, &clock).is_some(),
        "gate 必须能批准"
    );
    tick_until_finished(&mut harness, &mut calls, &parent, json!({"ok": 1}));
    assert_eq!(
        harness.engine.get(&parent).expect("parent").state,
        RunState::Succeeded
    );
    assert_eq!(
        harness
            .engine
            .list()
            .iter()
            .filter(|run| run.parent_run.as_deref() == Some(parent.as_str()))
            .count(),
        1,
        "snapshot 里的绑定必须让恢复 reattach 而不是重派"
    );
}

#[test]
fn a_loop_item_child_is_matched_by_item_after_restart() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({
        "id": "each", "target": "child.run",
        "loop": {"over": {"$from": "/input"}, "max": 2, "parallel": 1}
    }));
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!(["a", "b"]));
    run_until_child(&mut harness, &mut calls, &parent);
    let first = child_of(&harness, &parent);

    // item 0 的 child 已成功；item 1 崩在 invoke 前（只留下派发意图，child 从未
    // 创建）。恢复只重派 item 1，child 总数 = 2。
    let reply = json!({"ok": "item-0"});
    let blob = put_test_blob(&harness, &reply);
    append_journal(
        &harness,
        &first.id,
        json!({"type": "run.finished", "state": "succeeded", "output": blob}),
    );
    append_journal(
        &harness,
        &parent,
        json!({"type": "step.dispatched", "step": "each", "target": "child.run",
               "attempt": 1, "item": 1, "input": null, "call": null,
               "capability_version": null, "revision": null,
               "idempotency": null, "round": null, "child": "r-test-item-1"}),
    );

    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    tick_until_finished(&mut harness, &mut calls, &parent, json!({"ok": "item-1"}));

    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(record.state, RunState::Succeeded, "{record:?}");
    let children: Vec<_> = harness
        .engine
        .list()
        .into_iter()
        .filter(|run| run.parent_run.as_deref() == Some(parent.as_str()))
        .collect();
    assert_eq!(children.len(), 2, "child 总数必须是 2: {children:?}");
    assert!(
        children.iter().any(|run| run.id == "r-test-item-1"),
        "item 1 必须复用 journal 里的 child id: {children:?}"
    );
}

#[test]
fn a_repeat_round_child_is_matched_after_restart() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({
        "id": "poll", "target": "child.run",
        "repeat": {"max": 3, "until": {"$eq": [{"$from": "/reply/done"}, true]}}
    }));
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);

    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    tick_until_finished(&mut harness, &mut calls, &parent, json!({"done": true}));
    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(record.state, RunState::Succeeded, "{record:?}");
    assert_eq!(
        harness
            .engine
            .list()
            .iter()
            .filter(|run| run.parent_run.as_deref() == Some(parent.as_str()))
            .count(),
        1,
        "reattach 的 repeat 轮不能再建 child"
    );
}

#[test]
fn a_journal_without_child_binding_fails_closed() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({"id": "call", "target": "child.run"}));
    let flows = flows_for(&flow);
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);

    strip_child_binding(&harness, &parent);
    harness.restart(&flows);
    let mut calls = hybrid(&harness);
    harness.advance(1);
    harness.engine.tick(harness.now, &harness.clock, &mut calls);

    let record = harness.engine.get(&parent).expect("parent");
    assert_eq!(record.state, RunState::Paused, "{record:?}");
    assert_eq!(record.pause_reason.as_deref(), Some("interrupted"));
    assert_eq!(
        harness
            .engine
            .list()
            .iter()
            .filter(|run| run.parent_run.as_deref() == Some(parent.as_str()))
            .count(),
        1,
        "旧 journal 不该静默重派"
    );
}

fn snapshot_text(harness: &Harness, run: &str) -> String {
    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return String::new();
    };
    let mut text = String::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with(&format!("{run}.snapshot.")) {
            text.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
        }
    }
    text
}

/// 把父 journal 里 `step.dispatched` 的 child 字段删掉，模拟 #700 之前的 journal。
fn strip_child_binding(harness: &Harness, run: &str) {
    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    for entry in std::fs::read_dir(&dir).expect("journal dir").flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(&format!("{run}.journal.")) || !name.ends_with(".jsonl") {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).expect("journal");
        let mut rewritten = String::new();
        for line in text.lines() {
            let Ok(mut event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if event["type"] == json!("step.dispatched") {
                if let Some(object) = event.as_object_mut() {
                    object.remove("child");
                }
            }
            rewritten.push_str(&event.to_string());
            rewritten.push('\n');
        }
        std::fs::write(entry.path(), rewritten).expect("rewrite journal");
    }
}

/// #705：清空父 flow 的运行历史时，子 run 的记录、journal 与 blob refs
/// 也要一起删；否则磁盘上会留下孤儿 journal/snapshot，blob 也永远不回收。
#[test]
fn clearing_parent_history_removes_child_records_and_journals() {
    let mut harness = Harness::new(settings());
    let mut calls = hybrid(&harness);
    let flow = single_step_flow(json!({"id": "call", "target": "child.run"}));
    let parent = harness.submit("parent", flow.clone(), json!({}), json!({}));
    run_until_child(&mut harness, &mut calls, &parent);
    tick_until_finished(&mut harness, &mut calls, &parent, json!({"ok": true}));
    let child = child_of(&harness, &parent).id;
    assert!(harness.engine.get(&parent).is_some(), "parent record");
    assert!(harness.engine.get(&child).is_some(), "child record");

    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    let journal_files = |run: &str| {
        std::fs::read_dir(&dir)
            .expect("journal dir")
            .flatten()
            .filter(|entry| {
                let name = entry.file_name().to_string_lossy().to_string();
                name.starts_with(&format!("{run}.")) && name.contains(".journal.")
            })
            .count()
    };
    assert!(journal_files(&parent) > 0, "parent journal exists");
    assert!(journal_files(&child) > 0, "child journal exists");
    let snapshot = dir.join(format!("{parent}.snapshot.1.json"));
    std::fs::write(&snapshot, "{}").expect("snapshot fixture");
    let blob_dir = dir.join("blobs");
    std::fs::create_dir_all(&blob_dir).expect("blob dir");
    let blob = blob_dir.join("deadbeefdeadbeefdeadbeefdeadbeef");
    std::fs::write(&blob, b"orphan").expect("blob fixture");
    assert!(snapshot.exists() && blob.exists());

    assert_eq!(harness.engine.clear_runs("parent").expect("clear"), 2);
    assert!(
        harness.engine.get(&parent).is_none(),
        "parent record removed"
    );
    assert!(harness.engine.get(&child).is_none(), "child record removed");
    assert_eq!(journal_files(&parent), 0, "parent journal removed");
    assert_eq!(journal_files(&child), 0, "child journal removed");
    assert!(!snapshot.exists(), "snapshot removed");
    assert!(!blob.exists(), "unreferenced blob removed");
}
