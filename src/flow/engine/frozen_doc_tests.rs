//! 子 run 文档冻结（#820）：恢复优先用起跑快照，定义在暂停期间被改也不影响。
//!
//! 作为 `nesting_tests` 的子模块声明，复用它的 fixture / catalog / 断言 helper。

use super::*;

/// 子 run 的文档在起跑时冻结：暂停期间定义被改成「没有默认参数、根本跑不起
/// 来」的版本，恢复仍用快照完成；子 run id / 各节点 attempt 不变，重开已有
/// 子 run 也不覆盖快照。
#[test]
fn a_resumed_subflow_uses_the_document_frozen_at_dispatch() {
    let child_doc = child(
        "frozen",
        json!([
            human("ask", None),
            {"id": "done", "kind": "value",
             "out": {"ok": {"$from": "/nodes/ask/out/ok"}}}
        ]),
        json!([{"from": "ask", "to": "done"}]),
    );
    let first = Catalog::with(vec![("frozen", child_doc)]);
    let (parent, plan) = doc(
        json!([{"id": "s", "kind": "subflow", "flow": "frozen",
                "out": {"r": {"$from": "/reply/ok"}}}]),
        json!([]),
    );
    let fixture = Fixture::new();
    let mut h = Harness::new();
    let mut log = fixture.start(Value::Null);

    let paused = h.drive(&mut log, &parent, &plan, Some(&first));
    assert_eq!(paused.status, RunStatus::Paused);
    let wait_id = paused.wait_id.clone().expect("wait_id");
    let child_run = paused.child_run.clone().expect("child run");
    assert_eq!(child_run, "r-1.s.1.frozen");
    let frozen = fixture
        .store
        .get_doc(&child_run)
        .expect("读快照")
        .expect("pinned child doc");
    assert_eq!(frozen.id, "frozen");

    // 暂停期间定义被改：新版本声明一个没有默认值的参数，派发前就会
    // `params_missing`；用快照恢复则完全不受影响。
    let (changed, _) = flow_doc(
        "frozen",
        json!({"params": {"needed": {"schema": {"type": "string"}}}}),
        json!([{"id": "other", "kind": "value", "out": {"ok": false}}]),
        json!([]),
    );
    let second = Catalog::with(vec![("frozen", changed)]);
    drop(log);
    let mut log = fixture.reopen();
    let still = h.drive(&mut log, &parent, &plan, Some(&second));
    assert_eq!(still.status, RunStatus::Paused);
    assert_eq!(still.wait_id.as_deref(), Some(wait_id.as_str()));
    assert_eq!(still.child_run.as_deref(), Some(child_run.as_str()));

    let done = h.submit(
        &mut log,
        &parent,
        &plan,
        Some(&second),
        &wait_id,
        json!({"ok": true}),
    );
    assert_eq!(done.status, RunStatus::Succeeded, "{:?}", done.error);
    assert_eq!(done.output, Some(json!({"r": true})));
    assert_eq!(done.nodes["s"].attempts, 1, "恢复不新开 child attempt");
    let child_view = replay(&fixture.store, &child_run);
    assert_eq!(child_view.status, RunStatus::Succeeded);
    assert_eq!(child_view.output, Some(json!({"ok": true})));
    assert_started_once(&fixture.store, &child_run, &["ask", "done"]);
    assert_eq!(
        fixture
            .store
            .get_doc(&child_run)
            .expect("读快照")
            .expect("frozen doc"),
        frozen,
        "恢复过程不能覆盖起跑时冻结的子文档"
    );
}
