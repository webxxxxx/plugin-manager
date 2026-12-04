//! Flow executor settings tests (#490). Split out to keep `settings.rs` in the
//! source budget.

use super::{parse, FlowStore, Settings};
use std::path::Path;

#[test]
fn flow_executor_keys_use_their_documented_ranges() {
    let text = "flow_max_runs = 2\nflow_queue = 8\nflow_runs_per_flow = 3\n\
                    flow_parallel_steps = 4\nflow_runs_store = db\nflow_runs_max = 50\n\
                    flow_runs_keep_days = 2\nflow_checkpoint = on\n\
                    flow_checkpoint_max = 32\nflow_checkpoint_keep_days = 3\n";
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
    ] {
        assert!(
            parse(line, Path::new(".")).is_err(),
            "{line} must be rejected"
        );
    }
}

#[test]
fn file_roots_are_absolute_and_comma_separated() {
    let a = std::env::temp_dir().join("svcd-roots-a");
    let b = std::env::temp_dir().join("svcd-roots-b");
    let text = format!("flow_file_roots = {},{}\n", a.display(), b.display());
    let settings = super::parse(&text, std::path::Path::new(".")).expect("absolute roots");
    assert_eq!(settings.flow_file_roots, Some(vec![a, b]));

    let error = super::parse(
        "flow_file_roots = relative/path\n",
        std::path::Path::new("."),
    )
    .expect_err("relative roots are rejected");
    assert!(error.contains("absolute"), "{error}");
}

#[test]
fn script_allow_requires_absolute_programs() {
    let a = std::env::temp_dir().join("svcd-script-a");
    let text = format!("flow_script_allow = {}\n", a.display());
    let settings = super::parse(&text, std::path::Path::new(".")).expect("absolute program");
    assert_eq!(settings.flow_script_allow, Some(vec![a]));

    let error = super::parse("flow_script_allow = python3\n", std::path::Path::new("."))
        .expect_err("relative program is rejected");
    assert!(error.contains("absolute"), "{error}");
}

#[test]
fn url_allow_is_a_host_list() {
    let settings = super::parse(
        "flow_url_allow = api.example.com, 127.0.0.1:8080\n",
        std::path::Path::new("."),
    )
    .expect("hosts");
    assert_eq!(
        settings.flow_url_allow,
        Some(vec![
            "api.example.com".to_string(),
            "127.0.0.1:8080".to_string()
        ])
    );
    let error = super::parse(
        "flow_url_allow = https://api.example.com\n",
        std::path::Path::new("."),
    )
    .expect_err("scheme is rejected");
    assert!(error.contains("host"), "{error}");
    let error = super::parse(
        "flow_url_allow = api.example.com:99999\n",
        std::path::Path::new("."),
    )
    .expect_err("bad port");
    assert!(error.contains("port"), "{error}");
}
