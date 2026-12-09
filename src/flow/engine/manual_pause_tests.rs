#![cfg(test)]
//! 操作员暂停的暂停节点（#882）：第一次派发前就暂停时记入口节点。
//!
//! 独立成文件是因为 `pause_tests.rs` 到了 1200 行预算；这里的夹具直接复用
//! `pause_tests` 的 `pub(super)` 辅助函数。

use serde_json::json;

use crate::flow::engine::{drive, Drive, Pause};
use crate::flow::journal::JournalStore;
use crate::flow::policy::CallCache;
use crate::flow::provider::stub::ScriptedProvider;
use crate::flow::provider::ProviderSet;
use crate::flow::run::{PauseReason, RunStatus};
use crate::platform::test_support::TempDir;

use super::pause_tests::{
    bindings, config, echo, run_log, two_task_doc, FakeClock, PauseOnFirstCall, AT,
};

#[test]
fn an_operator_pause_before_the_first_dispatch_names_the_entry_node() {
    let (doc, plan) = two_task_doc();
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = run_log(&store, Some(bindings(&[("echo@1", "test:echo")])));
    let mut set = ProviderSet::new();
    set.insert(ScriptedProvider::new(echo(), vec![Ok(json!({"n": 1}))]));
    let mut router = PauseOnFirstCall {
        set,
        pause: Pause::new(),
        calls: 0,
    };
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    // 令牌在第一次 drive 之前就压上：一个节点都还没派发。
    router.pause.pause();
    env.pause = Some(router.pause.clone());

    let paused = drive(&mut log, &doc, &plan, &mut router, &mut env).expect("pause");
    assert_eq!(paused.status, RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::Manual));
    // 记入口节点（没声明 capability 时是编译出的根节点），界面才能显示停在哪。
    assert_eq!(paused.pause_node.as_deref(), Some("first"));
    assert!(paused.nodes.is_empty(), "一个节点都没派发");
    assert_eq!(router.calls, 0);
}
