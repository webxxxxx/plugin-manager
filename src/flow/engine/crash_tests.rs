//! in-flight 崩溃、恢复重派与重试预算的用例（从 `tests.rs` 拆出，#900）。

use std::collections::BTreeMap;

use serde_json::json;

use crate::flow::doc::Effect;
use crate::flow::event::{EventKind, NodeStarted, RunBound, RunQueued};
use crate::flow::journal::JournalStore;
use crate::flow::provider::ProviderSet;
use crate::flow::run::{PauseReason, RunStatus};
use crate::flow::runlog::RunLog;

use serde_json::Value;

use super::tests::{bindings, config, doc, drive, echo, run_log, FakeClock, AT};
use crate::flow::binding;
use crate::flow::binding::ResolvedBinding;
use crate::flow::engine::EngineError;
use crate::flow::provider::stub::transient;
use crate::flow::provider::stub::{decl, ScriptedProvider};
use crate::flow::run::RunError;
use crate::platform::test_support::TempDir;
pub(super) fn bound_and_in_flight(
    store: &JournalStore,
    provider: &str,
    effect: Effect,
    idempotent: bool,
) {
    let mut log = RunLog::create(
        store,
        "r-1",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: None,
            params: None,
            trigger: None,
            bindings: Some(bindings(&[("echo@1", provider)])),
            parent: None,
        },
        AT,
    )
    .expect("log");
    let mut resolved = BTreeMap::new();
    resolved.insert(
        "echo@1".to_string(),
        ResolvedBinding {
            provider: provider.into(),
            version: "1.0.0".into(),
            effect,
            idempotent,
            stream: false,
        },
    );
    log.append(EventKind::RunBound(RunBound { bindings: resolved }), AT)
        .expect("bound");
    log.append(EventKind::RunStarted, AT).expect("started");
    log.append(
        EventKind::NodeStarted(NodeStarted {
            node: "t".into(),
            attempt: 1,
            admission: None,
            input: None,
            input_blob: None,
            input_preview: None,
            frame: None,
            frame_blob: None,
            frame_preview: None,
        }),
        AT,
    )
    .expect("in flight");
    log.commit().expect("commit");
}

#[test]
fn a_non_idempotent_in_flight_crash_stays_paused() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:send", Effect::Write, false);

    let mut log = RunLog::open(&store, "r-1").expect("open");
    let provider = ScriptedProvider::replying(
        decl("test:send", "echo@1", Effect::Write, false, false),
        json!({}),
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("resume");
    assert_eq!(view.status, RunStatus::Paused);
    assert_eq!(view.pause_reason, Some(PauseReason::Interrupted));
    assert!(calls.borrow().is_empty());
}

#[test]
fn an_idempotent_in_flight_crash_is_redispatched() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    bound_and_in_flight(&store, "test:echo", Effect::Read, true);

    let mut log = RunLog::open(&store, "r-1").expect("open");
    let provider = ScriptedProvider::replying(echo(), json!({"ok": true}));
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("resume");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(view.nodes["t"].attempts, 2);
}

#[test]
fn a_crash_from_before_binding_resolution_is_rejected() {
    let (doc, plan) = doc(
        json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = run_log(
            &store,
            Value::Null,
            Some(bindings(&[("echo@1", "test:echo")])),
        );
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "t".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("in flight");
        log.commit().expect("commit");
    }
    let mut log = RunLog::open(&store, "r-1").expect("open");
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::replying(echo(), json!({})));
    let mut clock = FakeClock::new(AT);
    let error = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect_err("no bindings");
    match error {
        EngineError::Rejected(error) => assert_eq!(error.class, binding::CLASS_MISSING),
        other => panic!("unexpected: {other:?}"),
    }
}

#[test]
fn a_recovery_redispatch_does_not_reset_the_retry_budget() {
    let (doc, plan) = doc(
        json!([{
            "id": "t",
            "kind": "task",
            "uses": "echo@1",
            "policy": {"retry": {"attempts": 2}}
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    {
        let mut log = RunLog::create(
            &store,
            "r-1",
            RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input: None,
                params: None,
                trigger: None,
                bindings: Some(bindings(&[("echo@1", "test:echo")])),
                parent: None,
            },
            AT,
        )
        .expect("log");
        let mut resolved = BTreeMap::new();
        resolved.insert(
            "echo@1".to_string(),
            ResolvedBinding {
                provider: "test:echo".into(),
                version: "1.0.0".into(),
                effect: Effect::Read,
                idempotent: true,
                stream: false,
            },
        );
        log.append(EventKind::RunBound(RunBound { bindings: resolved }), AT)
            .expect("bound");
        log.append(EventKind::RunStarted, AT).expect("started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "t".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("attempt 1");
        log.append(
            EventKind::NodeAttemptFailed(crate::flow::event::NodeAttemptFailed {
                node: "t".into(),
                attempt: 1,
                error: RunError {
                    class: "busy".into(),
                    detail: "try again".into(),
                },
                retry_in_ms: 0,
            }),
            AT,
        )
        .expect("attempt failed");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "t".into(),
                attempt: 2,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("attempt 2");
        log.commit().expect("commit");
    }
    let mut log = RunLog::open(&store, "r-1").expect("open");
    let provider = ScriptedProvider::new(echo(), vec![Err(transient("still busy"))]);
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let view = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("resume");
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(calls.borrow().len(), 1);
    assert_eq!(view.nodes["t"].attempts, 3);
    let retried_after_recovery = store.read("r-1").expect("read").events.iter().any(
        |event| matches!(&event.kind, EventKind::NodeAttemptFailed(failed) if failed.attempt == 3),
    );
    assert!(!retried_after_recovery);
}
