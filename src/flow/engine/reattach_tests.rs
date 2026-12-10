//! subflow reattach（#820）：父 run 在 subflow 节点 in-flight 时崩溃，重启后
//! 按 `child_run_id` 找到已存在的 child run——终态直接按 reply 结算，非终态
//! 继续驱动/保持暂停路由。作为 `nesting_tests` 的子模块复用它的 fixture。

use super::*;

use crate::flow::event::NodeStarted;

/// 父 run 的 subflow 节点 `Started`、child 已终态：恢复时 reattach，按 reply
/// 结算父节点；不落 interrupted、不重派 child、不新开 attempt。
#[test]
fn a_terminal_child_is_reattached_and_settles_the_parent() {
    let child_doc = child(
        "leaf",
        json!([{"id": "v", "kind": "value", "out": {"ok": true}}]),
        json!([]),
    );
    let catalog = Catalog::with(vec![("leaf", child_doc.clone())]);
    let (parent, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "leaf",
                "out": {"ok": {"$from": "/reply/ok"}}}]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let child_run = "r-1.s.1.leaf";
    let child_plan = compile::compile(&child_doc).expect("child plan");
    {
        let mut child_log = RunLog::create(
            &fixture.store,
            child_run,
            RunQueued {
                flow: "leaf".into(),
                version: "1.0.0".into(),
                input: None,
                params: None,
                trigger: None,
                bindings: None,
                parent: Some("r-1".into()),
            },
            AT,
        )
        .expect("child log");
        h.drive(&mut child_log, &child_doc, &child_plan, Some(&catalog));
        assert_eq!(child_log.view().status, RunStatus::Succeeded);
    }

    // 父 run 的崩溃现场：queued → started → subflow 节点 started（没有 children
    // 记录，也没有中文 paused 事件）。
    let mut parent_log = fixture.start(Value::Null);
    parent_log
        .append(EventKind::RunStarted, AT)
        .expect("parent started");
    parent_log
        .append(
            EventKind::NodeStarted(NodeStarted {
                node: "s".into(),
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
        .expect("parent in flight");
    parent_log.commit().expect("commit");
    drop(parent_log);
    let mut parent_log = fixture.reopen();

    let view = h.drive(&mut parent_log, &parent, &plan, Some(&catalog));
    assert_eq!(view.status, RunStatus::Succeeded, "{:?}", view.error);
    assert_eq!(view.output, Some(json!({"ok": true})));
    assert_eq!(view.nodes["s"].attempts, 1, "reattach 不新开 attempt");
    // child 没有重跑：value 节点只 started 一次，且没有被新开一条 child run。
    assert_started_once(&fixture.store, child_run, &["v"]);
    assert_eq!(
        replay(&fixture.store, child_run).status,
        RunStatus::Succeeded
    );
}

/// 父 run 的 subflow 节点 `Started`、child 还活着（暂停在 human）：reattach 回
/// 暂停路由——父视图带同一 `child_run`，提交按同一 child 完成，不新开 attempt。
#[test]
fn a_live_child_is_reattached_and_keeps_the_pause_routing() {
    let child_doc = child(
        "leaf",
        json!([
            human("ask", None),
            {"id": "v", "kind": "value",
             "out": {"ok": {"$from": "/nodes/ask/out/ok"}}}
        ]),
        json!([{"from": "ask", "to": "v"}]),
    );
    let catalog = Catalog::with(vec![("leaf", child_doc.clone())]);
    let (parent, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "leaf",
                "out": {"ok": {"$from": "/reply/ok"}}}]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let child_run = "r-1.s.1.leaf";
    let child_plan = compile::compile(&child_doc).expect("child plan");
    {
        let mut child_log = RunLog::create(
            &fixture.store,
            child_run,
            RunQueued {
                flow: "leaf".into(),
                version: "1.0.0".into(),
                input: None,
                params: None,
                trigger: None,
                bindings: None,
                parent: Some("r-1".into()),
            },
            AT,
        )
        .expect("child log");
        let paused = h.drive(&mut child_log, &child_doc, &child_plan, Some(&catalog));
        assert_eq!(paused.status, RunStatus::Paused);
    }

    let mut parent_log = fixture.start(Value::Null);
    parent_log
        .append(EventKind::RunStarted, AT)
        .expect("parent started");
    parent_log
        .append(
            EventKind::NodeStarted(NodeStarted {
                node: "s".into(),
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
        .expect("parent in flight");
    parent_log.commit().expect("commit");
    drop(parent_log);
    let mut parent_log = fixture.reopen();

    let paused = h.drive(&mut parent_log, &parent, &plan, Some(&catalog));
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.pause_node.as_deref(), Some("s"));
    assert_eq!(
        paused.child_run.as_deref(),
        Some(child_run),
        "reattach 必须保留同一 child 的路由"
    );
    let wait_id = paused.wait_id.clone().expect("wait_id");

    let done = h.submit(
        &mut parent_log,
        &parent,
        &plan,
        Some(&catalog),
        &wait_id,
        json!({"ok": true}),
    );
    assert_eq!(done.status, RunStatus::Succeeded, "{:?}", done.error);
    assert_eq!(done.output, Some(json!({"ok": true})));
    assert_eq!(done.nodes["s"].attempts, 1);
    assert_started_once(&fixture.store, child_run, &["ask", "v"]);
}
