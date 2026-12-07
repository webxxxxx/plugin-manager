//! Flow executor settings tests (#490). Split out to keep `settings.rs` in the
//! source budget.

use super::{parse, FlowStore, JournalFsync, JournalOnExceed, LoopItems, Settings, StepOutput};
use std::path::Path;

#[test]
fn flow_executor_keys_use_their_documented_ranges() {
    let text = "flow_max_runs = 2\nflow_queue = 8\nflow_runs_per_flow = 3\n\
                    flow_parallel_steps = 4\nflow_runs_store = db\nflow_runs_max = 50\n\
                    flow_runs_keep_days = 2\n\
                    flow_runs_ring = 256\nflow_runs_ring_bytes = 4194304\n\
                    flow_journal_fsync = event\nflow_journal_max_events = 40000\n\
                    flow_journal_max_bytes = 33554432\n\
                    flow_journal_on_exceed = compact\n\
                    flow_retention_loop_items = all\n\
                    flow_retention_step_output = drop\nflow_retention = off\n\
                    flow_max_steps_per_run = 2048\nflow_max_bytes_per_run = 16777216\n\
                    flow_max_run_secs = 600\nflow_max_eval_nodes = 123456\n\
                    flow_max_eval_walked_bytes = 1048576\nflow_max_eval_scans = 654321\n";
    let settings = parse(text, Path::new(".")).expect("parse");
    let flow = settings.flow();
    assert_eq!(flow.max_runs, 2);
    assert_eq!(flow.queue, 8);
    assert_eq!(flow.runs_per_flow, 3);
    assert_eq!(flow.parallel_steps, 4);
    assert_eq!(flow.store, FlowStore::Db);
    assert_eq!(flow.runs_max, 50);
    assert_eq!(flow.runs_keep_days, 2);
    assert_eq!(flow.runs_ring, 256);
    assert_eq!(flow.runs_ring_bytes, 4_194_304);
    assert_eq!(flow.journal.fsync, JournalFsync::Event);
    assert_eq!(flow.journal.max_events, 40_000);
    assert_eq!(flow.journal.max_bytes, 33_554_432);
    assert_eq!(flow.journal.on_exceed, JournalOnExceed::Compact);
    assert_eq!(flow.retention_loop_items, LoopItems::All);
    assert_eq!(flow.retention_step_output, StepOutput::Drop);
    assert!(!flow.retention);
    assert_eq!(flow.max_steps_per_run, 2048);
    assert_eq!(flow.max_bytes_per_run, 16_777_216);
    assert_eq!(flow.max_run_secs, 600);
    assert_eq!(flow.max_eval_nodes, 123_456);
    assert_eq!(flow.max_eval_walked_bytes, 1_048_576);
    assert_eq!(flow.max_eval_scans, 654_321);

    // `flow_max_run_secs = 0` 合法，表示不限墙钟。
    let unlimited = parse("flow_max_run_secs = 0\n", Path::new(".")).expect("parse");
    assert_eq!(unlimited.flow().max_run_secs, 0);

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
    assert_eq!(defaults.queue, 64);
    assert_eq!(defaults.runs_per_flow, 1);
    assert_eq!(defaults.parallel_steps, 8);
    assert_eq!(defaults.store, FlowStore::File);
    assert_eq!(defaults.runs_max, 1_000);
    assert_eq!(defaults.runs_keep_days, 7);
    assert_eq!(defaults.runs_ring, 128);
    assert_eq!(defaults.runs_ring_bytes, 2 * 1024 * 1024);
    assert_eq!(defaults.journal.fsync, JournalFsync::Tick);
    assert_eq!(defaults.journal.max_events, 50_000);
    assert_eq!(defaults.journal.max_bytes, 64 * 1024 * 1024);
    assert_eq!(defaults.journal.on_exceed, JournalOnExceed::Pause);
    assert_eq!(defaults.retention_loop_items, LoopItems::Failed);
    assert_eq!(defaults.retention_step_output, StepOutput::Keep);
    assert!(defaults.retention);
    assert_eq!(defaults.max_steps_per_run, 1024);
    assert_eq!(defaults.max_bytes_per_run, 8 * 1024 * 1024);
    assert_eq!(defaults.max_run_secs, 0);
    assert!(
        defaults.target_concurrency.is_empty(),
        "no limits by default"
    );
}

#[test]
fn target_concurrency_parses_a_service_list() {
    let settings =
        parse("flow_target_concurrency = svc:4, other:8\n", Path::new(".")).expect("parse");
    let flow = settings.flow();
    assert_eq!(flow.target_concurrency.get("svc"), Some(&4));
    assert_eq!(flow.target_concurrency.get("other"), Some(&8));

    // 未设置 = 不限；显式空值或只有分隔符都是配置错误。
    assert!(Settings::default().flow().target_concurrency.is_empty());
    for line in [
        "flow_target_concurrency =\n",
        "flow_target_concurrency = ,\n",
    ] {
        assert!(parse(line, Path::new(".")).is_err(), "{line:?}");
    }

    // Unknown services are allowed: a config can land before the install.
    let settings = parse(
        "flow_target_concurrency = not-installed:2\n",
        Path::new("."),
    )
    .expect("unknown service ids are accepted");
    assert_eq!(
        settings.flow().target_concurrency.get("not-installed"),
        Some(&2)
    );

    for line in [
        "flow_target_concurrency = svc:0",
        "flow_target_concurrency = svc",
        "flow_target_concurrency = svc:4,svc:8",
        "flow_target_concurrency = a.b:4",
    ] {
        assert!(
            parse(line, Path::new(".")).is_err(),
            "{line} must be rejected"
        );
    }
}

#[test]
fn target_concurrency_rejects_more_than_64_entries() {
    let entries: Vec<String> = (0..65).map(|index| format!("s{index}:1")).collect();
    let line = format!("flow_target_concurrency = {}\n", entries.join(","));
    assert!(parse(&line, Path::new(".")).is_err());
}

#[test]
fn removed_checkpoint_keys_are_unknown_now() {
    // #698：不做历史迁移，旧 checkpoint 配置不再被静默忽略。
    for key in [
        "flow_checkpoint",
        "flow_checkpoint_max",
        "flow_checkpoint_keep_days",
    ] {
        assert!(
            parse(&format!("{key} = 1\n"), Path::new(".")).is_err(),
            "{key} must be rejected now"
        );
    }
}

#[test]
fn flow_executor_keys_reject_values_outside_their_ranges() {
    for line in [
        "flow_max_runs = 0",
        "flow_max_runs = 65",
        "flow_queue = 1025",
        "flow_runs_per_flow = 17",
        "flow_parallel_steps = 0",
        "flow_runs_max = 10001",
        "flow_runs_keep_days = 366",
        "flow_runs_ring = 0",
        "flow_runs_ring = 100001",
        "flow_runs_ring_bytes = 1048575",
        "flow_runs_ring_bytes = 1073741825",
        "flow_runs_store = sqlite",
        "flow_journal_fsync = always",
        "flow_journal_max_events = 10000001",
        "flow_journal_max_bytes = 1073741825",
        "flow_journal_on_exceed = drop",
        "flow_retention_loop_items = some",
        "flow_retention_step_output = prune",
        "flow_retention = maybe",
        "flow_max_steps_per_run = 0",
        "flow_max_steps_per_run = 100001",
        "flow_max_bytes_per_run = 0",
        "flow_max_bytes_per_run = 1073741825",
        "flow_max_run_secs = 86401",
        "flow_max_eval_nodes = 0",
        "flow_max_eval_nodes = 100000001",
        "flow_max_eval_walked_bytes = 0",
        "flow_max_eval_walked_bytes = 1073741825",
        "flow_max_eval_scans = 0",
        "flow_max_eval_scans = 100000001",
    ] {
        assert!(
            parse(line, Path::new(".")).is_err(),
            "{line} must be rejected"
        );
    }
}

#[test]
fn eval_budget_defaults_match_the_documented_values() {
    let defaults = Settings::default().flow();
    assert_eq!(defaults.max_eval_nodes, 8_000_000);
    assert_eq!(defaults.max_eval_walked_bytes, 128 * 1024 * 1024);
    assert_eq!(defaults.max_eval_scans, 8_000_000);
}

#[test]
fn eval_budget_keys_accept_their_boundaries() {
    let min = parse(
        "flow_max_eval_nodes = 1\nflow_max_eval_walked_bytes = 1\nflow_max_eval_scans = 1\n",
        Path::new("."),
    )
    .expect("min bounds");
    let flow = min.flow();
    assert_eq!(flow.max_eval_nodes, 1);
    assert_eq!(flow.max_eval_walked_bytes, 1);
    assert_eq!(flow.max_eval_scans, 1);

    let max = parse(
        "flow_max_eval_nodes = 100000000\nflow_max_eval_walked_bytes = 1073741824\n\
         flow_max_eval_scans = 100000000\n",
        Path::new("."),
    )
    .expect("max bounds");
    let flow = max.flow();
    assert_eq!(flow.max_eval_nodes, 100_000_000);
    assert_eq!(flow.max_eval_walked_bytes, 1_073_741_824);
    assert_eq!(flow.max_eval_scans, 100_000_000);
}
