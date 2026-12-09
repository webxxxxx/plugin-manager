#![cfg(test)]
//! 所有迭代构造（#816）的 prune：`region.mode = map` 每项、`recursion` 的
//! `iterate` 每轮 / `recurse` 每帧都按 `flow_retention_loop_items` 释放输出。
//!
//! 共享夹具与断言工具在 [`super::blob_tests`]；这里只放 #816 新增的 map /
//! recursion 用例，避免单文件超过 size-lint 预算。

use serde_json::json;

use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::engine::cancel;
use crate::flow::event::{OutputPruned, PruneScope};
use crate::flow::journal::JournalStore;
use crate::flow::run::{NodeState, PauseReason, RunStatus, RunView};
use crate::flow::runlog::resolved_node_output;
use crate::platform::settings::{LoopItems, RetentionSettings, StepOutput};
use crate::platform::test_support::TempDir;

use super::blob_tests::{
    blob_files, doc, drive_with, policy, prune_events, retention_config, run_log, BIG_CHARS,
};

/// map 两项：`big` 在每项输出同一份大文本；`bad` 只在 `/item == 1` 时求值
/// 失败。`on_error_continue` 决定它被容忍（item 有失败节点）还是让整项失败。
fn map_with_big(text: &str, on_error_continue: bool) -> (FlowDoc, Plan) {
    let mut bad = json!({
        "id": "bad",
        "kind": "value",
        "out": {"$if": [
            {"$eq": [{"$from": "/item"}, 1]},
            {"$add": ["不是数字", 1]},
            0
        ]}
    });
    if on_error_continue {
        bad["on_error"] = json!("continue");
    }
    doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": [0, 1],
            "out": {"item": {"$from": "/item"}},
            "body": {
                "nodes": [
                    {"id": "big", "kind": "value", "out": {"text": text}},
                    bad
                ],
                "edges": [{"from": "big", "to": "bad"}]
            }
        }]),
        json!([]),
    )
}

/// recursion `iterate` 两轮：`big` 每轮输出同一份大文本；`bad` 只在第 2 轮
/// （`/frame/input/n == 1`）失败。第二个参数含义同 [`map_with_big`]。
fn recursion_iterate_with_big(text: &str, on_error_continue: bool) -> (FlowDoc, Plan) {
    let mut bad = json!({
        "id": "bad",
        "kind": "value",
        "out": {"$if": [
            {"$eq": [{"$from": "/frame/input/n"}, 1]},
            {"$add": ["不是数字", 1]},
            0
        ]}
    });
    if on_error_continue {
        bad["on_error"] = json!("continue");
    }
    doc(
        json!([{
            "id": "rec",
            "kind": "recursion",
            "mode": "iterate",
            "in": {"n": 0},
            "max": 3,
            "until": {"$ge": [{"$from": "/frame/input/n"}, 1]},
            "next": {"n": {"$add": [{"$from": "/frame/input/n"}, 1]}},
            "out": {"ok": true},
            "body": {
                "nodes": [
                    {"id": "big", "kind": "value", "out": {"text": text}},
                    bad
                ],
                "edges": [{"from": "big", "to": "bad"}]
            }
        }]),
        json!([{"from": "rec", "to": "rec"}]),
    )
}

/// recursion `recurse`：n=2 → 0 递归，depth 0/1 的 body 各输出一份同 digest
/// 的大文本，depth 2 命中 base 不跑 body。
fn recursion_recurse_with_big(text: &str) -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "rec",
            "kind": "recursion",
            "mode": "recurse",
            "in": {"n": 2},
            "base": {"$le": [{"$from": "/frame/input/n"}, 0]},
            "base_out": {"$from": "/frame/input/n"},
            "next": {"n": {"$sub": [{"$from": "/frame/input/n"}, 1]}},
            "combine": {"$add": [{"$from": "/frame/input/n"}, {"$from": "/child/out"}]},
            "measure": {"$from": "/frame/input/n"},
            "max_depth": 8,
            "max_calls": 10,
            "body": {
                "nodes": [{"id": "big", "kind": "value", "out": {"text": text}}],
                "edges": []
            },
            "out": {"ok": true}
        }]),
        json!([{"from": "rec", "to": "rec"}]),
    )
}

fn drive_retention(
    store: &JournalStore,
    doc: &FlowDoc,
    plan: &Plan,
) -> (RunView, Vec<OutputPruned>) {
    let mut log = run_log(store);
    let view = drive_with(&mut log, doc, plan, None);
    let events = prune_events(store, "r-1");
    (view, events)
}

/// `loop_items = none` 对 map 同样生效：每项输出都释放，item 从 1 开始。
#[test]
fn map_items_none_releases_every_item_output() {
    let text = "m".repeat(BIG_CHARS);
    let (doc, plan) = map_with_big(&text, true);
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::None, StepOutput::Keep)),
    );
    let (view, events) = drive_retention(&store, &doc, &plan);
    assert_eq!(view.status, RunStatus::Succeeded);

    for item in 1..=2 {
        let node = &view.nodes[&format!("m#{item}/big")];
        assert!(node.pruned, "第 {item} 项 big 应被 prune");
        assert!(node.blob.is_none(), "pruned 节点不能再带 blob 引用");
        assert_eq!(node.preview.as_deref().map(str::len), Some(8 * 1024));
    }
    assert!(view.pruned, "RunView 暴露 pruned");
    assert!(!view.nodes["m"].pruned, "map 包装节点留给 step_output");
    assert!(blob_files(&store, "r-1").is_empty(), "两项目标 blob 已回收");

    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0].scope, PruneScope::LoopItem);
    assert_eq!(events[0].node, "m#1/big");
    assert_eq!(events[0].item, Some(1));
    assert_eq!(events[0].reason, "loop_items");
    assert_eq!(events[1].item, Some(2));
}

/// `loop_items = failed` 对 map 生效：有被容忍失败节点的 item 保留，另一项释放；
/// 两项内容相同（同一 digest），GC 不能误删仍被失败项引用的文件。
#[test]
fn map_items_failed_keeps_the_failed_item_and_never_deletes_a_shared_digest() {
    let text = "M".repeat(BIG_CHARS);
    let (doc, plan) = map_with_big(&text, true);
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::Failed, StepOutput::Keep)),
    );
    let (view, events) = drive_retention(&store, &doc, &plan);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["m#2/bad"].state, NodeState::Failed);

    assert!(
        view.nodes["m#1/big"].pruned && view.nodes["m#1/big"].blob.is_none(),
        "第 1 项没有失败节点，应被释放"
    );
    assert!(
        !view.nodes["m#2/big"].pruned && view.nodes["m#2/big"].blob.is_some(),
        "第 2 项有失败节点，big 的输出必须保留"
    );
    let kept = view.nodes["m#2/big"].blob.clone().expect("kept blob");
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["m#2/big"]).expect("read kept"),
        json!({"text": text})
    );
    assert_eq!(
        blob_files(&store, "r-1"),
        vec![kept.id.strip_prefix("sha256:").expect("hex").to_string()],
        "同一 digest 还被第 2 项引用，文件必须保留"
    );
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].node, "m#1/big");
    assert_eq!(events[0].item, Some(1));
}

/// `loop_items = failed` 对 recursion `iterate` 生效：第 2 轮有失败节点保留，
/// 第 1 轮释放；两轮同 digest，文件留给第 2 轮。
#[test]
fn recursion_iterate_items_failed_keeps_the_failed_round() {
    let text = "I".repeat(BIG_CHARS);
    let (doc, plan) = recursion_iterate_with_big(&text, true);
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::Failed, StepOutput::Keep)),
    );
    let (view, events) = drive_retention(&store, &doc, &plan);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["rec#2/bad"].state, NodeState::Failed);

    assert!(
        view.nodes["rec#1/big"].pruned && view.nodes["rec#1/big"].blob.is_none(),
        "第 1 轮没有失败节点，应被释放"
    );
    assert!(
        !view.nodes["rec#2/big"].pruned && view.nodes["rec#2/big"].blob.is_some(),
        "第 2 轮有失败节点，输出保留"
    );
    assert!(
        !view.nodes["rec"].pruned,
        "recursion 包装节点留给 step_output"
    );
    assert_eq!(
        resolved_node_output(&store, "r-1", &view.nodes["rec#2/big"]).expect("read kept"),
        json!({"text": text})
    );
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].node, "rec#1/big");
    assert_eq!(events[0].item, Some(1));
}

/// `loop_items = none` 对 recursion `iterate` 同样生效：轮次里有被容忍的失败
/// 也不留，两轮输出都释放。
#[test]
fn recursion_iterate_items_none_releases_every_round() {
    let text = "N".repeat(BIG_CHARS);
    let (doc, plan) = recursion_iterate_with_big(&text, true);
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::None, StepOutput::Keep)),
    );
    let (view, events) = drive_retention(&store, &doc, &plan);
    assert_eq!(view.status, RunStatus::Succeeded);
    for round in 1..=2 {
        let node = &view.nodes[&format!("rec#{round}/big")];
        assert!(node.pruned, "第 {round} 轮 big 应被 prune");
        assert!(node.blob.is_none());
    }
    assert!(
        blob_files(&store, "r-1").is_empty(),
        "两轮共享的唯一 blob 已回收"
    );
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0].item, Some(1));
    assert_eq!(events[1].item, Some(2));
}

/// `loop_items = none` 对 recursion `recurse` 生效：每帧一个 item，item 是
/// 帧深度（从 0 开始）；同 digest 的两帧都释放后文件才回收。
#[test]
fn recursion_recurse_items_none_releases_every_frame() {
    let text = "R".repeat(BIG_CHARS);
    let (doc, plan) = recursion_recurse_with_big(&text);
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::None, StepOutput::Keep)),
    );
    let (view, events) = drive_retention(&store, &doc, &plan);
    assert_eq!(view.status, RunStatus::Succeeded);

    for depth in 0..=1 {
        let node = &view.nodes[&format!("rec#{depth}/big")];
        assert!(node.pruned, "depth {depth} 的帧输出应被 prune");
        assert!(node.blob.is_none());
        assert_eq!(node.preview.as_deref().map(str::len), Some(8 * 1024));
    }
    assert!(
        !view.nodes.contains_key("rec#2/big"),
        "命中 base 的帧不跑 body，没有节点事件"
    );
    assert!(
        blob_files(&store, "r-1").is_empty(),
        "两帧的唯一 blob 已回收"
    );
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0].node, "rec#0/big");
    assert_eq!(events[0].item, Some(0), "recurse 的 item 是帧深度");
    assert_eq!(events[1].item, Some(1));
}

/// `flow_retention = off`：map 与 recursion 帧都不 prune，也不写事件。
#[test]
fn retention_off_keeps_map_and_recursion_outputs() {
    let text = "o".repeat(BIG_CHARS);
    for (doc, plan) in [
        map_with_big(&text, true),
        recursion_iterate_with_big(&text, true),
    ] {
        let dir = TempDir::new();
        let store = JournalStore::new(
            &dir.0,
            retention_config(
                8 * 1024,
                RetentionSettings {
                    enabled: false,
                    loop_items: LoopItems::None,
                    step_output: StepOutput::Drop,
                },
            ),
        );
        let (view, events) = drive_retention(&store, &doc, &plan);
        assert_eq!(view.status, RunStatus::Succeeded);
        assert!(!view.pruned);
        assert!(view.nodes.values().all(|node| !node.pruned));
        assert!(
            view.nodes
                .iter()
                .filter(|(id, _)| id.ends_with("/big"))
                .all(|(_, node)| node.blob.is_some()),
            "总开关 off 时每轮/每帧的输出都保留"
        );
        assert!(events.is_empty());
        assert_eq!(blob_files(&store, "r-1").len(), 1, "同内容只有一份文件");
    }
}

/// 失败/中止的构造不 prune：map 与 recursion 失败时 item 输出都留着，恢复
/// 还要它们。
#[test]
fn failed_iteration_constructs_keep_all_outputs() {
    let text = "f".repeat(BIG_CHARS);
    for (doc, plan) in [
        map_with_big(&text, false),
        recursion_iterate_with_big(&text, false),
    ] {
        let dir = TempDir::new();
        let store = JournalStore::new(
            &dir.0,
            retention_config(8 * 1024, policy(LoopItems::None, StepOutput::Keep)),
        );
        let (view, events) = drive_retention(&store, &doc, &plan);
        assert_eq!(view.status, RunStatus::Failed);
        assert_eq!(
            view.error.as_ref().expect("run.failed").class,
            "eval_failed"
        );
        assert!(view.nodes.values().all(|node| !node.pruned));
        assert!(
            view.nodes
                .iter()
                .filter(|(id, _)| id.contains('/') && id.ends_with("/big"))
                .all(|(_, node)| node.blob.is_some()),
            "失败构造的 item 输出必须保留"
        );
        assert!(events.is_empty(), "失败构造不写 prune 事件");
        assert_eq!(blob_files(&store, "r-1").len(), 1);
    }
}

/// map 每项：`big` 输出大文本后停进 human 闸门；用来验证中止的构造不 prune。
fn map_with_big_then_human(text: &str) -> (FlowDoc, Plan) {
    doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": [0],
            "body": {
                "nodes": [
                    {"id": "big", "kind": "value", "out": {"text": text}},
                    {
                        "id": "ask",
                        "kind": "human",
                        "form": {"schema": {"type": "object", "properties": {}}}
                    }
                ],
                "edges": [{"from": "big", "to": "ask"}]
            }
        }]),
        json!([]),
    )
}

/// 中止（cancel）的迭代构造不 prune：item 已结算成 blob，构造没走到边界，
/// 取消落终态后输出仍保留。
#[test]
fn a_cancelled_iteration_construct_keeps_its_item_outputs() {
    let text = "c".repeat(BIG_CHARS);
    let (doc, plan) = map_with_big_then_human(&text);
    let dir = TempDir::new();
    let store = JournalStore::new(
        &dir.0,
        retention_config(8 * 1024, policy(LoopItems::None, StepOutput::Keep)),
    );
    let mut log = run_log(&store);
    let paused = drive_with(&mut log, &doc, &plan, None);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("m#1/ask"));

    let cancelled = cancel(&mut log, Some("user".into()), 1_700_000_000_000).expect("cancel");
    assert_eq!(cancelled.status, RunStatus::Cancelled);
    assert!(
        cancelled.nodes["m#1/big"].blob.is_some() && !cancelled.nodes["m#1/big"].pruned,
        "中止构造的 item 输出必须保留"
    );
    assert!(prune_events(&store, "r-1").is_empty());
    assert_eq!(blob_files(&store, "r-1").len(), 1);
}
