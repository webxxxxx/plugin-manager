//! `flow.runs.retry` 的引擎侧续跑用例（#829/#832）：`run.retried` 把失败节点
//! 重置成 `Pending` 后，`drive` 从 `Pending` 重新派发，已成功节点保持 seed。

use serde_json::{json, Value};

use crate::flow::event::{EventKind, RunRetried};
use crate::flow::journal::JournalStore;
use crate::flow::provider::stub::{permanent, ScriptedProvider};
use crate::flow::provider::ProviderSet;
use crate::flow::run::{NodeState, RunStatus};
use crate::platform::test_support::TempDir;

use super::tests::*;

#[test]
fn a_retried_pending_node_is_dispatched_again() {
    let (doc, plan) = doc(
        json!([
            {"id": "a", "kind": "task", "uses": "echo@1"},
            {"id": "b", "kind": "task", "uses": "echo@1"}
        ]),
        json!([{"from": "a", "to": "b"}]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(
        &store,
        Value::Null,
        Some(bindings(&[("echo@1", "test:echo")])),
    );
    let provider = ScriptedProvider::new(
        echo(),
        vec![
            Ok(json!({"a": 1})),
            Err(permanent("nope")),
            Ok(json!({"b": 2})),
        ],
    );
    let calls = provider.calls();
    let mut set = ProviderSet::new();
    set.insert(provider);
    let mut clock = FakeClock::new(AT);
    let failed = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("run");
    assert_eq!(failed.status, RunStatus::Failed);
    assert_eq!(failed.nodes["b"].state, NodeState::Failed);
    assert_eq!(calls.borrow().len(), 2);

    // `flow.runs.retry` 的写入路径（#829）：run.retried 把 b 重置成 Pending，
    // 再 drive 从 Pending 继续；已成功的 a 保持 seed。
    log.append(
        EventKind::RunRetried(RunRetried {
            node: "b".into(),
            nodes: vec!["b".into()],
        }),
        AT,
    )
    .expect("retried");
    log.commit().expect("commit");
    let resumed = drive(&mut log, &doc, &plan, &mut set, &mut clock).expect("resume");
    assert_eq!(resumed.status, RunStatus::Succeeded);
    assert_eq!(resumed.nodes["a"].attempts, 1);
    assert_eq!(resumed.nodes["a"].output, Some(json!({"a": 1})));
    assert_eq!(resumed.nodes["b"].attempts, 2);
    assert_eq!(resumed.nodes["b"].output, Some(json!({"b": 2})));
    assert_eq!(calls.borrow().len(), 3);
}
