#![cfg(test)]
//! 清空 run 的运行数据（#1168）：默认只删终态；`include_active` 时未结束的
//! run 先取消再删。公共 `Harness` 脚手架由 `tests.rs` 提供。

use serde_json::json;

use super::tests::{human_doc, svcd, task_doc, Harness};
use crate::flow::run::RunStatus;

/// 默认清空只删终态 run；running/queued/paused 保留并在 `skipped` 里报出来。
#[test]
fn clear_runs_deletes_terminal_runs_and_keeps_active_ones() {
    let mut harness = Harness::new();
    let done = harness.start(task_doc("hello", "services@0"), svcd("services@0"));
    harness.terminal(&done);
    let parked = harness.start(human_doc("gate"), json!({}));
    harness.paused(&parked);

    let report = harness.runtime.clear_runs(None, false);
    assert_eq!(report.deleted, vec![done.clone()], "{report:?}");
    assert_eq!(report.skipped, vec![parked.clone()], "{report:?}");
    assert!(harness.runtime.view(&done).is_none());
    assert_eq!(
        harness.runtime.view(&parked).expect("parked").status,
        RunStatus::Paused
    );
    assert!(
        !harness
            .config
            .paths
            .flow_runs_dir()
            .join(format!("{done}.flow.json"))
            .exists(),
        "终态 run 的文档快照也要删掉"
    );

    // flow 过滤只动目标流：别的流的 run 既不删也不报。
    let report = harness.runtime.clear_runs(Some("hello"), false);
    assert!(
        report.deleted.is_empty() && report.skipped.is_empty(),
        "{report:?}"
    );
    assert_eq!(
        harness.runtime.view(&parked).expect("parked").status,
        RunStatus::Paused
    );
    harness.runtime.shutdown();
}

/// `include_active = true`：本流未结束的 run 全部先取消再删；别的流不动。
#[test]
fn clear_runs_with_active_removes_paused_runs_too() {
    let mut harness = Harness::new();
    let parked = harness.start(human_doc("gate"), json!({}));
    harness.paused(&parked);
    let second = harness.start(human_doc("gate"), json!({}));
    harness.paused(&second);
    let other = harness.start(human_doc("other"), json!({}));
    harness.paused(&other);

    let report = harness.runtime.clear_runs(Some("gate"), true);
    assert_eq!(report.skipped, Vec::<String>::new(), "{report:?}");
    assert_eq!(report.deleted.len(), 2, "{report:?}");
    for run in [&parked, &second] {
        assert!(report.deleted.contains(run), "{report:?}");
        assert!(harness.runtime.view(run).is_none());
        assert!(
            !harness
                .config
                .paths
                .flow_runs_dir()
                .join(format!("{run}.journal.meta"))
                .exists(),
            "未结束 run 的 journal 也要删掉"
        );
    }
    assert_eq!(
        harness.runtime.view(&other).expect("other").status,
        RunStatus::Paused,
        "别的 flow 的 run 不受影响"
    );
    harness.runtime.shutdown();
}
