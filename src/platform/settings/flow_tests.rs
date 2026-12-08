//! v4 运行时配置测试（P4，#726）。

use super::{parse, JournalFsync, JournalOnExceed, Settings};
use std::path::Path;

#[test]
fn runtime_keys_use_their_documented_ranges() {
    let text = "flow_max_runs = 2\n\
                flow_journal_fsync = event\n\
                flow_journal_max_events = 40000\n\
                flow_journal_max_bytes = 33554432\n\
                flow_journal_on_exceed = compact\n";
    let settings = parse(text, Path::new(".")).expect("parse");
    let flow = settings.flow();
    assert_eq!(flow.max_runs, 2);
    assert_eq!(flow.journal.fsync, JournalFsync::Event);
    assert_eq!(flow.journal.max_events, 40_000);
    assert_eq!(flow.journal.max_bytes, 33_554_432);
    assert_eq!(flow.journal.on_exceed, JournalOnExceed::Compact);

    // journal 的两个阈值也允许 0 = 不限。
    let unlimited = parse(
        "flow_journal_max_events = 0\nflow_journal_max_bytes = 0\n",
        Path::new("."),
    )
    .expect("parse");
    assert_eq!(unlimited.flow().journal.max_events, 0);
    assert_eq!(unlimited.flow().journal.max_bytes, 0);

    let defaults = Settings::default().flow();
    assert_eq!(defaults.max_runs, 4);
    assert_eq!(defaults.journal.fsync, JournalFsync::Tick);
    assert_eq!(defaults.journal.max_events, 50_000);
    assert_eq!(defaults.journal.max_bytes, 64 * 1024 * 1024);
    assert_eq!(defaults.journal.on_exceed, JournalOnExceed::Pause);
}

#[test]
fn removed_v1_flow_keys_get_a_named_error() {
    for line in [
        "flow_queue = 64\n",
        "flow_runs_per_flow = 1\n",
        "flow_parallel_steps = 8\n",
        "flow_runs_store = file\n",
        "flow_runs_max = 1000\n",
        "flow_runs_keep_days = 7\n",
        "flow_runs_ring = 128\n",
        "flow_runs_ring_bytes = 2097152\n",
        "flow_retention = on\n",
        "flow_retention_loop_items = all\n",
        "flow_retention_step_output = drop\n",
        "flow_max_steps_per_run = 1024\n",
        "flow_max_bytes_per_run = 8388608\n",
        "flow_max_run_secs = 0\n",
        "flow_max_eval_nodes = 8000000\n",
        "flow_max_eval_walked_bytes = 4194304\n",
        "flow_max_eval_scans = 16000000\n",
        "flow_retry_attempts = 3\n",
        "flow_retry_backoff_max_ms = 500\n",
        "flow_target_concurrency = svc:4\n",
        "flow_pause_timeout_secs = 0\n",
        "flow_cache_max = 10000\n",
    ] {
        let error = parse(line, Path::new(".")).expect_err(line);
        assert!(
            error.contains("已在 P4 删除") && error.contains("v4 只保留 flow_max_runs"),
            "{line:?}: {error}"
        );
    }
}

#[test]
fn out_of_range_values_are_rejected() {
    for line in [
        "flow_max_runs = 0",
        "flow_max_runs = 65",
        "flow_journal_fsync = sometimes",
        "flow_journal_max_events = 10000001",
        "flow_journal_max_bytes = 1073741825",
        "flow_journal_on_exceed = ignore",
    ] {
        assert!(
            parse(&format!("{line}\n"), Path::new(".")).is_err(),
            "{line}"
        );
    }
}
