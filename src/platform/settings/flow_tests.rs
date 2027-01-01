//! v4 运行时配置测试（P4，#726）。

use super::{
    parse, EvalSettings, JournalFsync, JournalOnExceed, JournalSettings, LoopItems, Settings,
    StepOutput,
};
use std::path::Path;

#[test]
fn an_empty_document_derives_the_same_defaults_as_the_settings_values() {
    // `flow()` 与各 Settings 结构的默认值必须是同一份常量：解析没写任何键时，
    // 两边不能分叉。
    let flow = parse("", Path::new(".")).expect("parse").flow();
    assert_eq!(flow.eval, EvalSettings::default());
    assert_eq!(flow.journal, JournalSettings::default());
}

#[test]
fn eval_limits_default_and_read_from_the_document() {
    let defaults = Settings::default().flow().eval;
    assert_eq!(
        defaults,
        EvalSettings {
            max_ops: 100_000,
            max_collection_items: 1_000,
            max_reduce_bytes: 1024 * 1024,
        }
    );

    let text = concat!(
        "flow_eval_max_ops = 5000000\n",
        "flow_eval_max_collection_items = 200000\n",
        "flow_eval_max_reduce_bytes = 2097152\n",
    );
    let flow = parse(text, Path::new(".")).expect("parse").flow();
    assert_eq!(flow.eval.max_ops, 5_000_000);
    assert_eq!(flow.eval.max_collection_items, 200_000);
    assert_eq!(flow.eval.max_reduce_bytes, 2_097_152);

    // 只写一个键时，其余两个保持默认值。
    let partial = parse("flow_eval_max_ops = 250000\n", Path::new("."))
        .expect("parse")
        .flow();
    assert_eq!(partial.eval.max_ops, 250_000);
    assert_eq!(partial.eval.max_collection_items, 1_000);
    assert_eq!(partial.eval.max_reduce_bytes, 1024 * 1024);
}

#[test]
fn eval_limits_reject_only_below_minimum() {
    for line in [
        "flow_eval_max_ops = 0",
        "flow_eval_max_ops = -1",
        "flow_eval_max_collection_items = 0",
        "flow_eval_max_reduce_bytes = 0",
        "flow_eval_max_reduce_bytes = 1.5",
    ] {
        assert!(
            parse(&format!("{line}\n"), Path::new(".")).is_err(),
            "{line}"
        );
    }
    // 大值不再拒绝（#845）。
    for line in [
        "flow_eval_max_ops = 10000001",
        "flow_eval_max_collection_items = 2000000",
        "flow_eval_max_reduce_bytes = 1073741825",
    ] {
        assert!(
            parse(&format!("{line}\n"), Path::new(".")).is_ok(),
            "{line}"
        );
    }
}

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
    assert_eq!(flow.journal.max_event_bytes, 64 * 1024);
    assert_eq!(flow.output_inline_bytes, 8 * 1024);

    // #798：输出内联上限 0 合法（一律 blob），1 MiB 是上限，越界拒绝。
    for (text, expected) in [
        ("flow_output_inline_bytes = 0\n", 0),
        ("flow_output_inline_bytes = 8193\n", 8_193),
        ("flow_output_inline_bytes = 1048576\n", 1_048_576),
    ] {
        let parsed = parse(text, Path::new(".")).expect(text);
        assert_eq!(parsed.flow().output_inline_bytes, expected, "{text}");
    }
    for text in [
        "flow_output_inline_bytes = 1048577\n",
        "flow_output_inline_bytes = -1\n",
        "flow_output_inline_bytes = wide\n",
    ] {
        assert!(parse(text, Path::new(".")).is_err(), "{text}");
    }

    let larger_events =
        parse("flow_journal_max_event_bytes = 2097152\n", Path::new(".")).expect("parse");
    assert_eq!(larger_events.flow().journal.max_event_bytes, 2_097_152);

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
    assert_eq!(defaults.output_inline_bytes, 8 * 1024);
}

#[test]
fn retention_keys_use_their_documented_values_and_defaults() {
    // #801：三个策略键恢复 v1 的取值；默认 failed（与 v1 一致）/ keep。
    let defaults = Settings::default().flow().retention;
    assert!(defaults.enabled);
    assert_eq!(defaults.loop_items, LoopItems::Failed);
    assert_eq!(defaults.step_output, StepOutput::Keep);

    let text = concat!(
        "flow_retention = off\n",
        "flow_retention_loop_items = failed\n",
        "flow_retention_step_output = drop\n",
    );
    let flow = parse(text, Path::new(".")).expect("parse").flow();
    assert!(!flow.retention.enabled);
    assert_eq!(flow.retention.loop_items, LoopItems::Failed);
    assert_eq!(flow.retention.step_output, StepOutput::Drop);

    // 只写一个键时，其余两个保持默认值。
    let partial = parse("flow_retention_loop_items = none\n", Path::new("."))
        .expect("parse")
        .flow();
    assert_eq!(partial.retention.loop_items, LoopItems::None);
    assert_eq!(partial.retention.step_output, StepOutput::Keep);
    assert!(partial.retention.enabled);

    // `on/off` 之外 `parse_bool` 也接受 true/false、1/0、yes/no。
    for value in ["on", "true", "1", "yes"] {
        let flow = parse(&format!("flow_retention = {value}\n"), Path::new("."))
            .expect(value)
            .flow();
        assert!(flow.retention.enabled, "{value}");
    }
    for value in ["off", "false", "0", "no"] {
        let flow = parse(&format!("flow_retention = {value}\n"), Path::new("."))
            .expect(value)
            .flow();
        assert!(!flow.retention.enabled, "{value}");
    }

    for line in [
        "flow_retention = sometimes",
        "flow_retention = 2",
        "flow_retention_loop_items = some",
        "flow_retention_loop_items = keep",
        "flow_retention_step_output = all",
        "flow_retention_step_output = delete",
    ] {
        assert!(
            parse(&format!("{line}\n"), Path::new(".")).is_err(),
            "{line}"
        );
    }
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
fn settings_reject_below_minimum_and_unsupported() {
    for line in [
        "flow_max_runs = 0",
        "flow_journal_fsync = sometimes",
        "flow_journal_max_events = -1",
        "flow_journal_max_bytes = -1",
        "flow_journal_on_exceed = ignore",
        "flow_journal_max_event_bytes = 0",
        "flow_journal_max_event_bytes = -1",
        "flow_output_inline_bytes = 1048577",
        "flow_output_inline_bytes = -1",
    ] {
        assert!(
            parse(&format!("{line}\n"), Path::new(".")).is_err(),
            "{line}"
        );
    }
}

#[test]
fn worker_slots_read_per_provider_and_reject_bad_values() {
    let flow = parse("flow_worker_slots = agent=4, webxui=2\n", Path::new("."))
        .expect("parse")
        .flow();
    assert_eq!(flow.worker_slots.get("agent"), Some(&4));
    assert_eq!(flow.worker_slots.get("webxui"), Some(&2));
    for line in [
        "flow_worker_slots = agent=0",
        "flow_worker_slots = agent=1025",
        "flow_worker_slots = agent=4,agent=2",
        "flow_worker_slots = agent",
        "flow_worker_slots = agent=-1",
    ] {
        assert!(
            parse(&format!("{line}\n"), Path::new(".")).is_err(),
            "{line}"
        );
    }
}
