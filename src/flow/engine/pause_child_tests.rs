//! 父 run 暂停时子 run 的派发边界用例（从 `pause_tests.rs` 拆出，#900）。

use serde_json::json;

use crate::flow::engine::{drive, Drive, Pause};
use crate::flow::provider::ProviderSet;
use crate::platform::test_support::TempDir;

use crate::flow::journal::JournalStore;
use crate::flow::policy::CallCache;
use crate::flow::provider::stub::ScriptedProvider;
use crate::flow::run::{NodeState, PauseReason, RunStatus};

use super::pause_tests::{
    bindings, child_two_task_doc, config, doc, echo, run_log, FakeClock, PauseOnFirstCall, AT,
};
#[test]
fn a_parent_pause_stops_the_shared_child_at_its_dispatch_boundary() {
    let mut catalog = crate::flow::catalog::Catalog::new();
    catalog.insert(child_two_task_doc());
    let (parent, plan) = doc(
        json!([
            {"id": "start", "kind": "value", "out": {}},
            // 被跳过的 task 只为声明 echo@1 绑定；子 run 继承父 run 的解析结果。
            {"id": "warm", "kind": "task", "uses": "echo@1"},
            {"id": "s", "kind": "subflow", "flow": "child"}
        ]),
        json!([
            {"from": "start", "to": "warm", "when": false},
            {"from": "start", "to": "s"}
        ]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, Some(bindings(&[("echo@1", "test:echo")])));
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::new(
        echo(),
        vec![Ok(json!({"n": 1})), Ok(json!({"n": 2}))],
    ));
    let mut router = PauseOnFirstCall {
        set,
        pause: Pause::new(),
        calls: 0,
    };
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&catalog);
    env.pause = Some(router.pause.clone());

    // 父 run 在 subflow 节点里跑子 run；第一次子调用返回后令牌置位。
    let paused = drive(&mut log, &parent, &plan, &mut router, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused, "{paused:?}");
    assert_eq!(paused.pause_reason, Some(PauseReason::Manual));
    assert_eq!(paused.child_run.as_deref(), Some("r-1.s.1.child"));
    assert_eq!(router.calls, 1);
    let child_run = paused.child_run.clone().expect("child run");
    // 子 run 与父共享令牌：停在 c2 的派发边界，c2 连 node.started 都没有。
    let child = crate::flow::runlog::replay(&store, &child_run).expect("child journal");
    assert_eq!(child.status, RunStatus::Paused);
    assert_eq!(child.pause_reason, Some(PauseReason::Manual));
    assert_eq!(child.nodes["c1"].state, NodeState::Succeeded);
    assert!(!child.nodes.contains_key("c2"));
    // 令牌还在：父子都不推进（calls 不涨）。
    let again = drive(&mut log, &parent, &plan, &mut router, &mut env).expect("still paused");
    assert_eq!(again.status, RunStatus::Paused);
    assert_eq!(router.calls, 1);

    // 继续：同一个令牌被清掉，子 run 先续跑到终态，父再收口到成功。
    router.pause.resume();
    let resumed = drive(&mut log, &parent, &plan, &mut router, &mut env).expect("resume");
    assert_eq!(resumed.status, RunStatus::Succeeded, "{resumed:?}");
    assert_eq!(router.calls, 2);
    let child = crate::flow::runlog::replay(&store, &child_run).expect("child journal");
    assert_eq!(child.status, RunStatus::Succeeded);
    assert_eq!(child.nodes["c2"].attempts, 1);
}
