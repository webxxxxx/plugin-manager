use super::*;
use crate::flow::event::{
    NodeAttemptFailed, NodeFailed, NodeSkipped, NodeStarted, NodeSucceeded, RunBound, RunCancelled,
    RunFailed, RunPaused, RunQueued, RunSucceeded,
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
        }),
    )
}

fn event(seq: u64, kind: EventKind) -> Event {
    Event::new(seq, format!("2026-12-08T00:00:0{seq}Z"), "r-1".into(), kind)
}

fn started(node: &str, attempt: u32) -> EventKind {
    EventKind::NodeStarted(NodeStarted {
        node: node.into(),
        attempt,
        admission: None,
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
                deadline_ms: Some(1),
                signal: None,
                child_run: None,
                child_wait_id: None,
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
                deadline_ms: None,
                signal: None,
                child_run: None,
                child_wait_id: None,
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
                    deadline_ms: None,
                    signal: None,
                    child_run: None,
                    child_wait_id: None,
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
            note: None,
        }),
    );
    let mut events = interrupted();
    events.push(retry);
    let view = project(&events).expect("retry");
    assert_eq!(view.nodes["send"].state, NodeState::Pending);
    assert_eq!(view.nodes["send"].attempts, 1);

    let mut events = interrupted();
    events.push(event(
        5,
        EventKind::NodeRecovered(crate::flow::event::NodeRecovered {
            node: "send".into(),
            attempt: 1,
            action: RecoveryAction::Fail,
            output: None,
            note: Some("manual".into()),
        }),
    ));
    let view = project(&events).expect("fail");
    assert_eq!(view.nodes["send"].state, NodeState::Failed);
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
            note: None,
        }),
    ));
    let view = project(&events).expect("success");
    assert_eq!(view.nodes["send"].state, NodeState::Succeeded);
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
                deadline_ms: None,
                signal: None,
                child_run: None,
                child_wait_id: None,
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
