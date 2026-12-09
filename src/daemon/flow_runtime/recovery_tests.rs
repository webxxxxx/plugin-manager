#![cfg(test)]
//! 恢复策略（#820）：`FlowRuntime::recover` 只接根 run，子 run 由父 run 驱动。
//!
//! 子 run 被单独恢复会与父 run 的引擎双写同一份 journal，所以这里用
//! `run.queued.parent` 判父子；没有文档快照的子 run 也不能被 `fail_orphan`
//! 判死（它的快照由父 run 的引擎在创建时写入，恢复时由父 run 打开）。

use std::sync::Arc;

use super::{FlowRuntime, Hub, JournalStore, Wake};
use crate::flow::event::RunQueued;
use crate::flow::journal::JournalConfig;
use crate::flow::run::RunStatus;
use crate::flow::runlog::RunLog;
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::platform::settings::Settings;
use crate::platform::test_support::TempDir;

#[test]
fn recovery_skips_child_runs_and_leaves_them_to_their_parent() {
    let dir = TempDir::with_prefix("flow-recovery");
    let config = Arc::new(Config::with_paths(
        Settings::default(),
        None,
        Paths::under(dir.path()),
    ));
    let journal = JournalStore::new(
        &config.paths.flow_runs_dir(),
        JournalConfig::from_flow(&config.flow),
    );
    let queued = |parent: Option<&str>| RunQueued {
        flow: "demo".into(),
        version: "1.0.0".into(),
        input: None,
        params: None,
        trigger: None,
        bindings: None,
        parent: parent.map(str::to_string),
    };
    let child = "run-1.s.1.demo";
    RunLog::create(&journal, child, queued(Some("run-1")), 1)
        .expect("child journal")
        .commit()
        .expect("child queued");
    // 对照：根 run 没有文档快照时恢复会落 `flow_missing`。
    let root = "run-2";
    RunLog::create(&journal, root, queued(None), 2)
        .expect("root journal")
        .commit()
        .expect("root queued");

    let mut runtime = FlowRuntime::new(&config, Arc::new(Wake::new()), Arc::new(Hub::new()));
    runtime.recover();

    let child_view = runtime.view(child).expect("child view");
    assert_eq!(
        child_view.status,
        RunStatus::Queued,
        "子 run 不恢复、不判死，保持原样等父 run"
    );
    assert_eq!(
        child_view.last_seq, 1,
        "子 run 的 journal 不能被恢复追加事件"
    );
    assert!(
        !runtime.runs.contains_key(child),
        "子 run 不能起独立 worker"
    );
    let root_view = runtime.view(root).expect("root view");
    assert_eq!(root_view.status, RunStatus::Failed);
    assert_eq!(root_view.error.expect("error").class, "flow_missing");
    runtime.shutdown();
}
