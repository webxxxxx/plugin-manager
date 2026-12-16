use super::*;
use crate::flow::event::{
    BlobRef, NodeAttemptFailed, NodeFailed, NodeSkipped, NodeStarted, NodeSucceeded, OutputPruned,
    PruneScope, RecoveryAction, RunBound, RunCancelled, RunFailed, RunPaused, RunQueued,
    RunRetried, RunSucceeded,
};
use serde_json::json;

fn queued() -> Event {
    Event::new(
        1,
        "2026-12-08T00:00:00Z".into(),
        "r-1".into(),
        EventKind::RunQueued(RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: Some(json!({"x": 1})),
            params: None,
            trigger: None,
            bindings: None,
            parent: None,
        }),
    )
}

fn event(seq: u64, kind: EventKind) -> Event {
    Event::new(seq, format!("2026-12-08T00:00:0{seq}Z"), "r-1".into(), kind)
}

#[test]
fn node_started_without_input_still_deserializes() {
    // #897 之前的 journal 没有 input/input_blob/input_preview 字段；旧事件
    // 必须按“没有记录输入”重放，而不是反序列化失败。
    let value = serde_json::json!({
        "node": "n0",
        "attempt": 1,
        "admission": null
    });
    let started: NodeStarted = serde_json::from_value(value).expect("旧 node.started");
    assert_eq!(started.input, None);
    assert_eq!(started.input_blob, None);
    assert_eq!(started.input_preview, None);
}

fn started(node: &str, attempt: u32) -> EventKind {
    EventKind::NodeStarted(NodeStarted {
        node: node.into(),
        attempt,
        admission: None,
        input: None,
        input_blob: None,
        input_preview: None,
        frame: None,
        frame_blob: None,
        frame_preview: None,
    })
}

#[test]
fn a_run_goes_queued_running_succeeded() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("fetch", 1)),
        event(
            4,
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "fetch".into(),
                attempt: 1,
                output: Some(json!({"ok": true})),
                blob: None,
                preview: None,
                cached: false,
            }),
        ),
        event(
            5,
            EventKind::RunSucceeded(RunSucceeded {
                output: Some(json!({"done": true})),
                blob: None,
                preview: None,
                partial: false,
            }),
        ),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"done": true})));
    assert_eq!(view.nodes["fetch"].state, NodeState::Succeeded);
    assert_eq!(
        view.nodes["fetch"].started_at.as_deref(),
        Some("2026-12-08T00:00:03Z")
    );
    assert_eq!(
        view.nodes["fetch"].finished_at.as_deref(),
        Some("2026-12-08T00:00:04Z")
    );
    assert_eq!(view.last_seq, 5);
}

#[test]
fn a_run_can_fail_before_it_starts() {
    // run 起点的绑定解析失败：没有 run.started，只有一条明确的 run.failed。
    let events = vec![
        queued(),
        event(
            2,
            EventKind::RunFailed(RunFailed {
                error: RunError {
                    class: "binding_missing".into(),
                    detail: "bindings 里没有 echo@1".into(),
                },
            }),
        ),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.error.as_ref().map(|error| error.class.as_str()),
        Some("binding_missing")
    );
}

#[test]
fn run_retried_reopens_a_failed_run_from_the_failed_node() {
    let error = RunError {
        class: "boom".into(),
        detail: "节点 b 失败".into(),
    };
    let mut view = project(&[
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("a", 1)),
        event(
            4,
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "a".into(),
                attempt: 1,
                output: Some(json!(1)),
                blob: None,
                preview: None,
                cached: false,
            }),
        ),
        event(5, started("b", 1)),
        event(
            6,
            EventKind::NodeFailed(NodeFailed {
                node: "b".into(),
                attempt: 1,
                error: error.clone(),
            }),
        ),
        event(7, EventKind::RunFailed(RunFailed { error })),
    ])
    .expect("view");
    assert_eq!(view.status, RunStatus::Failed);

    apply(
        &mut view,
        &event(
            8,
            EventKind::RunRetried(RunRetried {
                node: "b".into(),
                nodes: vec!["b".into()],
            }),
        ),
    )
    .expect("retry");
    assert_eq!(view.status, RunStatus::Running);
    assert!(view.error.is_none());
    assert!(view.finished_at.is_none());
    assert_eq!(view.nodes["a"].state, NodeState::Succeeded);
    assert_eq!(view.nodes["b"].state, NodeState::Pending);
    assert_eq!(view.nodes["b"].attempts, 1);
    assert!(view.nodes["b"].error.is_none());
    assert!(view.nodes["b"].started_at.is_none());
    assert!(view.nodes["b"].finished_at.is_none());
    assert_eq!(
        view.nodes["a"].finished_at.as_deref(),
        Some("2026-12-08T00:00:04Z")
    );
}

#[test]
fn pause_and_resume_keep_the_reason() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(
            3,
            EventKind::RunPaused(RunPaused {
                reason: PauseReason::WaitInput,
                node: Some("approve".into()),
                wait_id: Some("w-1".into()),
                form: Some(json!({"type": "object"})),
                display: None,
                deadline_ms: Some(1),
                signal: None,
                signal_schema: None,
                child_run: None,
                child_wait_id: None,
                journal_limit: None,
            }),
        ),
    ];
    let mut view = project(&events).expect("view");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(view.wait_id.as_deref(), Some("w-1"));
    apply(&mut view, &event(4, EventKind::RunResumed)).expect("resume");
    assert_eq!(view.status, RunStatus::Running);
    assert_eq!(view.pause_reason, None);
    assert!(view.closed_waits.contains("w-1"));
}

#[test]
fn cancel_settles_started_nodes_and_closes_the_wait() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("approve", 1)),
        event(
            4,
            EventKind::RunPaused(RunPaused {
                reason: PauseReason::WaitInput,
                node: Some("approve".into()),
                wait_id: Some("approve#1".into()),
                form: Some(json!({"type": "object"})),
                display: None,
                deadline_ms: None,
                signal: None,
                signal_schema: None,
                child_run: None,
                child_wait_id: None,
                journal_limit: None,
            }),
        ),
        event(
            5,
            EventKind::RunCancelled(RunCancelled {
                reason: Some("user".into()),
            }),
        ),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.status, RunStatus::Cancelled);
    assert_eq!(view.nodes["approve"].state, NodeState::Cancelled);
    assert_eq!(
        view.nodes["approve"].finished_at.as_deref(),
        Some("2026-12-08T00:00:05Z")
    );
    assert!(view.closed_waits.contains("approve#1"));
    assert_eq!(view.pause_reason, None);
}

#[test]
fn recovery_decisions_settle_an_interrupted_node() {
    fn interrupted() -> Vec<Event> {
        vec![
            queued(),
            event(2, EventKind::RunStarted),
            event(3, started("send", 1)),
            event(
                4,
                EventKind::RunPaused(RunPaused {
                    reason: PauseReason::Interrupted,
                    node: Some("send".into()),
                    wait_id: None,
                    form: None,
                    display: None,
                    deadline_ms: None,
                    signal: None,
                    signal_schema: None,
                    child_run: None,
                    child_wait_id: None,
                    journal_limit: None,
                }),
            ),
        ]
    }
    let retry = event(
        5,
        EventKind::NodeRecovered(crate::flow::event::NodeRecovered {
            node: "send".into(),
            attempt: 1,
            action: RecoveryAction::Retry,
            output: None,
            blob: None,
            preview: None,
            note: None,
        }),
    );
    let mut events = interrupted();
    events.push(retry);
    let view = project(&events).expect("retry");
    assert_eq!(view.nodes["send"].state, NodeState::Pending);
    assert_eq!(view.nodes["send"].attempts, 1);
    assert!(view.nodes["send"].started_at.is_none());
    assert!(view.nodes["send"].finished_at.is_none());

    let mut events = interrupted();
    events.push(event(
        5,
        EventKind::NodeRecovered(crate::flow::event::NodeRecovered {
            node: "send".into(),
            attempt: 1,
            action: RecoveryAction::Fail,
            output: None,
            blob: None,
            preview: None,
            note: Some("manual".into()),
        }),
    ));
    let view = project(&events).expect("fail");
    assert_eq!(view.nodes["send"].state, NodeState::Failed);
    assert_eq!(
        view.nodes["send"].finished_at.as_deref(),
        Some("2026-12-08T00:00:05Z")
    );
    assert_eq!(
        view.nodes["send"].error,
        Some(RunError {
            class: "interrupted".into(),
            detail: "interrupted, recovered by operator: manual".into(),
        })
    );

    let mut events = interrupted();
    events.push(event(
        5,
        EventKind::NodeRecovered(crate::flow::event::NodeRecovered {
            node: "send".into(),
            attempt: 1,
            action: RecoveryAction::Success,
            output: Some(json!({"ok": true})),
            blob: None,
            preview: None,
            note: None,
        }),
    ));
    let view = project(&events).expect("success");
    assert_eq!(view.nodes["send"].state, NodeState::Succeeded);
    assert_eq!(
        view.nodes["send"].finished_at.as_deref(),
        Some("2026-12-08T00:00:05Z")
    );
    assert_eq!(view.nodes["send"].output, Some(json!({"ok": true})));
}

#[test]
fn a_failed_node_does_not_fail_the_run_by_itself() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("send", 1)),
        event(
            4,
            EventKind::NodeFailed(NodeFailed {
                node: "send".into(),
                attempt: 1,
                error: RunError {
                    class: "timeout".into(),
                    detail: "no reply".into(),
                },
            }),
        ),
        event(
            5,
            EventKind::RunFailed(RunFailed {
                error: RunError {
                    class: "node_failed".into(),
                    detail: "send".into(),
                },
            }),
        ),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(view.nodes["send"].state, NodeState::Failed);
}

#[test]
fn skipped_nodes_keep_their_reason() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(
            3,
            EventKind::NodeSkipped(NodeSkipped {
                node: "send".into(),
                reason: "edge not armed".into(),
                admission: None,
            }),
        ),
        event(
            4,
            EventKind::RunSucceeded(RunSucceeded {
                output: None,
                blob: None,
                preview: None,
                partial: false,
            }),
        ),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.nodes["send"].state, NodeState::Skipped);
}

#[test]
fn cancel_is_terminal_from_paused() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(
            3,
            EventKind::RunPaused(RunPaused {
                reason: PauseReason::Interrupted,
                node: None,
                wait_id: None,
                form: None,
                display: None,
                deadline_ms: None,
                signal: None,
                signal_schema: None,
                child_run: None,
                child_wait_id: None,
                journal_limit: None,
            }),
        ),
        event(
            4,
            EventKind::RunCancelled(RunCancelled {
                reason: Some("user".into()),
            }),
        ),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.status, RunStatus::Cancelled);
    assert!(view.is_terminal());
}

#[test]
fn events_after_the_terminal_state_are_rejected() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(
            3,
            EventKind::RunSucceeded(RunSucceeded {
                output: None,
                blob: None,
                preview: None,
                partial: false,
            }),
        ),
        event(4, EventKind::RunStarted),
    ];
    assert!(matches!(
        project(&events),
        Err(ProjectionError::Unexpected {
            status: RunStatus::Succeeded,
            ..
        })
    ));
}

#[test]
fn a_terminal_state_with_an_in_flight_node_is_rejected() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("fetch", 1)),
        event(
            4,
            EventKind::RunSucceeded(RunSucceeded {
                output: None,
                blob: None,
                preview: None,
                partial: false,
            }),
        ),
    ];
    assert!(matches!(
        project(&events),
        Err(ProjectionError::InFlight { .. })
    ));
}

#[test]
fn sequence_gaps_are_rejected() {
    let events = vec![queued(), event(3, EventKind::RunStarted)];
    assert!(matches!(
        project(&events),
        Err(ProjectionError::SeqGap {
            expected: 2,
            found: 3
        })
    ));
}

#[test]
fn attempt_numbers_must_match_the_node_history() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("fetch", 2)),
    ];
    assert!(matches!(
        project(&events),
        Err(ProjectionError::Node { .. })
    ));
}

#[test]
fn events_of_another_run_are_rejected() {
    let mut second = event(2, EventKind::RunStarted);
    second.run_id = "r-2".into();
    let events = vec![queued(), second];
    assert!(matches!(
        project(&events),
        Err(ProjectionError::RunMismatch { .. })
    ));
}

#[test]
fn a_view_round_trips_through_json() {
    let events = vec![queued(), event(2, EventKind::RunStarted)];
    let view = project(&events).expect("view");
    let text = serde_json::to_value(&view).expect("json");
    let back: RunView = serde_json::from_value(text).expect("view");
    assert_eq!(back, view);
}

#[test]
fn run_bound_records_the_resolved_bindings() {
    let mut bound = BTreeMap::new();
    bound.insert(
        "echo@1".to_string(),
        ResolvedBinding {
            provider: "test:echo".into(),
            version: "1.0.0".into(),
            effect: crate::flow::doc::Effect::Read,
            idempotent: true,
            stream: false,
        },
    );
    let mut first = queued();
    if let EventKind::RunQueued(queued) = &mut first.kind {
        queued.bindings = Some(json!({"echo@1": {"provider": "test:echo"}}));
    }
    let events = vec![
        first,
        event(
            2,
            EventKind::RunBound(RunBound {
                bindings: bound.clone(),
            }),
        ),
        event(3, EventKind::RunStarted),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.bindings, Some(bound));
    assert_eq!(
        view.requested_bindings,
        Some(json!({"echo@1": {"provider": "test:echo"}}))
    );
}

#[test]
fn run_bound_after_start_is_rejected() {
    let mut bound = BTreeMap::new();
    bound.insert(
        "echo@1".to_string(),
        ResolvedBinding {
            provider: "test:echo".into(),
            version: "1.0.0".into(),
            effect: crate::flow::doc::Effect::Read,
            idempotent: true,
            stream: false,
        },
    );
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, EventKind::RunBound(RunBound { bindings: bound })),
    ];
    assert!(matches!(
        project(&events),
        Err(ProjectionError::Unexpected { .. })
    ));
}

#[test]
fn a_retry_keeps_the_node_started_until_the_final_attempt() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("fetch", 1)),
        event(
            4,
            EventKind::NodeAttemptFailed(NodeAttemptFailed {
                node: "fetch".into(),
                attempt: 1,
                error: RunError {
                    class: "busy".into(),
                    detail: "try again".into(),
                },
                retry_in_ms: 250,
            }),
        ),
        event(5, started("fetch", 2)),
        event(
            6,
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "fetch".into(),
                attempt: 2,
                output: Some(json!({"ok": true})),
                blob: None,
                preview: None,
                cached: false,
            }),
        ),
        event(
            7,
            EventKind::RunSucceeded(RunSucceeded {
                output: Some(json!({"ok": true})),
                blob: None,
                preview: None,
                partial: false,
            }),
        ),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["fetch"].state, NodeState::Succeeded);
    assert_eq!(view.nodes["fetch"].attempts, 2);
    assert_eq!(
        view.nodes["fetch"].started_at.as_deref(),
        Some("2026-12-08T00:00:05Z")
    );
    assert_eq!(
        view.nodes["fetch"].finished_at.as_deref(),
        Some("2026-12-08T00:00:06Z")
    );
}

#[test]
fn starting_a_skipped_node_is_the_next_region_iteration() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(
            3,
            EventKind::NodeSkipped(NodeSkipped {
                node: "fetch".into(),
                reason: "condition".into(),
                admission: None,
            }),
        ),
        event(4, started("fetch", 1)),
    ];
    let view = project(&events).expect("region iteration");
    assert_eq!(view.nodes["fetch"].state, NodeState::Started);
    assert_eq!(view.nodes["fetch"].attempts, 1);
    assert_eq!(
        view.nodes["fetch"].started_at.as_deref(),
        Some("2026-12-08T00:00:04Z")
    );
}

#[test]
fn redispatching_a_settled_node_is_the_next_region_iteration() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("fetch", 1)),
        event(
            4,
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "fetch".into(),
                attempt: 1,
                output: None,
                blob: None,
                preview: None,
                cached: false,
            }),
        ),
        event(5, started("fetch", 2)),
    ];
    let view = project(&events).expect("region iteration");
    assert_eq!(view.nodes["fetch"].attempts, 2);
    assert_eq!(view.nodes["fetch"].state, NodeState::Started);
}

/// #798：单节点 8 KiB preview × 128 节点会超过 1 MiB 本机管理帧。视图构造
/// 必须按总预算裁剪，超出的节点只留 blob/bytes。
#[test]
fn previews_are_trimmed_to_the_view_frame_budget() {
    let preview = "x".repeat(8 * 1024);
    let blob = BlobRef {
        id: format!("sha256:{}", "a".repeat(64)),
        bytes: 16 * 1024,
    };
    let mut events = vec![queued(), event(2, EventKind::RunStarted)];
    let mut seq = 3;
    for index in 0..128 {
        let node = format!("n{index}");
        events.push(event(seq, started(&node, 1)));
        seq += 1;
        events.push(event(
            seq,
            EventKind::NodeSucceeded(NodeSucceeded {
                node,
                attempt: 1,
                output: None,
                blob: Some(blob.clone()),
                preview: Some(preview.clone()),
                cached: false,
            }),
        ));
        seq += 1;
    }
    events.push(event(
        seq,
        EventKind::RunSucceeded(RunSucceeded {
            output: None,
            blob: Some(blob),
            preview: Some(preview),
            partial: false,
        }),
    ));
    let mut view = project(&events).expect("view");
    let before = serde_json::to_vec(&view).expect("json").len();
    assert!(before > 1024 * 1024, "构造的视图应超过本机帧上限：{before}");
    view.trim_previews(VIEW_PREVIEW_BUDGET_BYTES);
    let after = serde_json::to_vec(&view).expect("json").len();
    assert!(after < 1024 * 1024, "裁剪后必须装进帧：{after}");
    let kept = view
        .nodes
        .values()
        .filter(|node| node.preview.is_some())
        .count();
    assert!(kept > 0 && kept < 128, "只保留预算内的 preview：{kept}");
    assert!(view.preview.is_some(), "run 级 preview 不受节点预算影响");
}

/// 输入 preview 与输出 preview 共用视图预算：128 个 8 KiB 输入 preview
/// 会超过本机帧；裁剪只丢 preview，`input_blob` 仍可读回完整值。
#[test]
fn input_previews_share_the_view_frame_budget() {
    let preview = "x".repeat(8 * 1024);
    let blob = BlobRef {
        id: format!("sha256:{}", "c".repeat(64)),
        bytes: 16 * 1024,
    };
    let mut events = vec![queued(), event(2, EventKind::RunStarted)];
    for (index, seq) in (0..128).zip(3..) {
        events.push(event(
            seq,
            EventKind::NodeStarted(NodeStarted {
                node: format!("n{index}"),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: Some(blob.clone()),
                input_preview: Some(preview.clone()),
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
        ));
    }
    let mut view = project(&events).expect("view");
    let before = serde_json::to_vec(&view).expect("json").len();
    assert!(before > 1024 * 1024, "构造的视图应超过本机帧上限：{before}");
    view.trim_previews(VIEW_PREVIEW_BUDGET_BYTES);
    let after = serde_json::to_vec(&view).expect("json").len();
    assert!(after < 1024 * 1024, "裁剪后必须装进帧：{after}");
    let kept = view
        .nodes
        .values()
        .filter(|node| node.input_preview.is_some())
        .count();
    assert!(kept > 0 && kept < 128, "只保留预算内的输入 preview：{kept}");
    assert!(
        view.nodes.values().all(|node| node.input_blob.is_some()),
        "preview 被裁掉后 blob 引用必须还在"
    );
}

/// #801：`output.pruned` 可以在终态之后出现（run 终态先落盘、prune 紧随），
/// 视图清掉 blob、保留 preview，并把 run 标成 pruned。
#[test]
fn output_pruned_after_the_terminal_state_clears_blob_and_keeps_preview() {
    let blob = BlobRef {
        id: format!("sha256:{}", "b".repeat(64)),
        bytes: 12_000,
    };
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("big", 1)),
        event(
            4,
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "big".into(),
                attempt: 1,
                output: None,
                blob: Some(blob.clone()),
                preview: Some("{\"text\":".into()),
                cached: false,
            }),
        ),
        event(
            5,
            EventKind::RunSucceeded(RunSucceeded {
                output: Some(json!({"done": true})),
                blob: None,
                preview: None,
                partial: false,
            }),
        ),
        event(
            6,
            EventKind::OutputPruned(OutputPruned {
                scope: PruneScope::Step,
                node: "big".into(),
                item: None,
                blob: Some(blob),
                reason: "step_output".into(),
            }),
        ),
    ];
    let view = project(&events).expect("view");
    assert_eq!(view.status, RunStatus::Succeeded);
    let node = &view.nodes["big"];
    assert!(node.pruned, "节点标 pruned");
    assert!(node.blob.is_none(), "blob 引用清掉");
    assert_eq!(node.preview.as_deref(), Some("{\"text\":"), "preview 保留");
    assert!(view.pruned, "run 级 pruned 提示");
    assert_eq!(view.output, Some(json!({"done": true})), "run 输出不受影响");
}

/// #801：prune 事件带的 blob 必须与节点当前引用一致；对不上按 journal 损坏拒绝。
#[test]
fn output_pruned_with_a_different_blob_is_rejected() {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(3, started("big", 1)),
        event(
            4,
            EventKind::NodeSucceeded(NodeSucceeded {
                node: "big".into(),
                attempt: 1,
                output: None,
                blob: Some(BlobRef {
                    id: format!("sha256:{}", "c".repeat(64)),
                    bytes: 1,
                }),
                preview: None,
                cached: false,
            }),
        ),
        event(
            5,
            EventKind::OutputPruned(OutputPruned {
                scope: PruneScope::Step,
                node: "big".into(),
                item: None,
                blob: Some(BlobRef {
                    id: format!("sha256:{}", "d".repeat(64)),
                    bytes: 2,
                }),
                reason: "step_output".into(),
            }),
        ),
    ];
    assert!(matches!(
        project(&events),
        Err(ProjectionError::Node { .. })
    ));
}

fn paused_run(reason: PauseReason, deadline: Option<u64>, signal: Option<&str>) -> RunView {
    let events = vec![
        queued(),
        event(2, EventKind::RunStarted),
        event(
            3,
            EventKind::RunPaused(RunPaused {
                reason,
                node: Some("nap".into()),
                wait_id: Some("w-1".into()),
                form: None,
                display: None,
                deadline_ms: deadline,
                signal: signal.map(str::to_string),
                signal_schema: None,
                child_run: None,
                child_wait_id: None,
                journal_limit: None,
            }),
        ),
    ];
    project(&events).expect("view")
}

#[test]
fn a_timer_wait_is_reported_as_running() {
    let view = paused_run(PauseReason::Wait, Some(5_000), None);
    assert_eq!(view.status, RunStatus::Paused, "journal 里仍是暂停");

    let wire = view.wire();
    assert_eq!(wire.status, RunStatus::Running, "定时等待不该报成暂停");
    assert_eq!(wire.pause_reason, None);
    assert_eq!(wire.pause_node, None);
    assert_eq!(wire.wait_id, None);
    assert_eq!(wire.deadline_ms, Some(5_000), "计时要留给界面");

    let mut row = view.clone();
    row.trim_for_list();
    assert_eq!(row.status, RunStatus::Running);
    assert_eq!(row.pause_reason, None);
}

#[test]
fn a_signal_wait_stays_paused_on_the_wire() {
    let view = paused_run(PauseReason::Wait, Some(5_000), Some("ready"));
    let wire = view.wire();
    assert_eq!(wire.status, RunStatus::Paused, "等信号仍要人处理");
    assert_eq!(wire.pause_reason, Some(PauseReason::Wait));
    assert_eq!(wire.signal.as_deref(), Some("ready"));
}
