//! Flow executor settings tests (#490). Split out to keep `settings.rs` in the
//! source budget.

use super::{parse, FlowStore, Settings};
use std::path::Path;

#[test]
fn flow_executor_keys_use_their_documented_ranges() {
    let text = "flow_max_runs = 2\nflow_queue = 8\nflow_runs_per_flow = 3\n\
                    flow_parallel_steps = 4\nflow_runs_store = db\nflow_runs_max = 50\n\
                    flow_runs_keep_days = 2\nflow_checkpoint = on\n\
                    flow_checkpoint_max = 32\nflow_checkpoint_keep_days = 3\n\
                    flow_max_steps_per_run = 2048\nflow_max_bytes_per_run = 16777216\n\
                    flow_max_run_secs = 600\n";
    let settings = parse(text, Path::new(".")).expect("parse");
    let flow = settings.flow();
    assert_eq!(flow.max_runs, 2);
    assert_eq!(flow.queue, 8);
    assert_eq!(flow.runs_per_flow, 3);
    assert_eq!(flow.parallel_steps, 4);
    assert_eq!(flow.store, FlowStore::Db);
    assert_eq!(flow.runs_max, 50);
    assert_eq!(flow.runs_keep_days, 2);
    assert!(flow.checkpoint);
    assert_eq!(flow.checkpoint_max, 32);
    assert_eq!(flow.checkpoint_keep_days, 3);
    assert_eq!(flow.max_steps_per_run, 2048);
    assert_eq!(flow.max_bytes_per_run, 16_777_216);
    assert_eq!(flow.max_run_secs, 600);

    // `flow_max_run_secs = 0` is legal and means "no wall-clock limit".
    let unlimited = parse("flow_max_run_secs = 0\n", Path::new(".")).expect("parse");
    assert_eq!(unlimited.flow().max_run_secs, 0);

    let defaults = Settings::default().flow();
    assert_eq!(defaults.max_runs, 4);
    assert_eq!(defaults.queue, 64);
    assert_eq!(defaults.runs_per_flow, 1);
    assert_eq!(defaults.parallel_steps, 8);
    assert_eq!(defaults.store, FlowStore::File);
    assert_eq!(defaults.runs_max, 1_000);
    assert_eq!(defaults.runs_keep_days, 7);
    assert!(!defaults.checkpoint);
    assert_eq!(defaults.checkpoint_max, 64);
    assert_eq!(defaults.checkpoint_keep_days, 7);
    assert_eq!(defaults.max_steps_per_run, 1024);
    assert_eq!(defaults.max_bytes_per_run, 8 * 1024 * 1024);
    assert_eq!(defaults.max_run_secs, 0);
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
        "flow_runs_store = sqlite",
        "flow_checkpoint = maybe",
        "flow_checkpoint_max = 0",
        "flow_checkpoint_keep_days = 366",
        "flow_max_steps_per_run = 0",
        "flow_max_steps_per_run = 100001",
        "flow_max_bytes_per_run = 0",
        "flow_max_bytes_per_run = 1073741825",
        "flow_max_run_secs = 86401",
    ] {
        assert!(
            parse(line, Path::new(".")).is_err(),
            "{line} must be rejected"
        );
    }
}
