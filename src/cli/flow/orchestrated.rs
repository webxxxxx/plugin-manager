//! `svc flow` 各子命令：从 `flow.rs` 的内联模块外置。

use std::io::Read;

use serde_json::{json, Value};

use crate::cli::client::{self, EXIT_OK, EXIT_SERVICE_ERROR, EXIT_USAGE};
use crate::cli::svc::explain_unreachable;
use crate::orchestrate::model::run::Trigger;
use crate::platform::config::Config;
use crate::platform::log::{Level, MAX_TAIL_LINES};
use crate::wire::control::channel;

mod args;
mod checkpoint;
mod stats;
mod validate;

use self::args::*;
use self::stats::stats;
use self::validate::validate;

/// 读一个数值字段，缺失或类型不符按 0 处理（CLI 只做展示）。
fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// The daemon refuses a larger `flow.runs` limit; rejecting it here keeps a
/// typo a usage error instead of a control round trip.
const MAX_RUN_FILTER: usize = 1000;

#[derive(Debug, PartialEq, Eq)]
enum Command {
    List,
    Runs {
        flow: Option<String>,
        state: Option<String>,
        limit: Option<usize>,
    },
    Show {
        run: String,
    },
    Trigger {
        flow: String,
        input: Value,
    },
    Cancel {
        run: String,
    },
    Validate {
        path: String,
        estimate: bool,
        json: bool,
    },
    Targets {
        service: Option<String>,
    },
    Logs {
        lines: Option<usize>,
        level: Option<Level>,
    },
    Upsert {
        path: String,
    },
    Delete {
        id: String,
        force: bool,
    },
    Migrate {
        apply: bool,
    },
    Approve {
        run: String,
        note: Option<String>,
    },
    Resume {
        run: String,
        from: Option<String>,
        force: bool,
    },
    Checkpoints {
        flow: Option<String>,
    },
    CheckpointClean {
        flow: Option<String>,
        older_than_days: Option<u32>,
        all: bool,
    },
    Stats {
        flow: Option<String>,
        since_secs: Option<u64>,
        json: bool,
    },
}

pub fn run(args: Vec<String>) -> i32 {
    let command = match parse(&args) {
        Ok(command) => command,
        Err(()) => {
            usage();
            return EXIT_USAGE;
        }
    };
    let Some(config) = Config::inspect_or_report("flow") else {
        return EXIT_SERVICE_ERROR;
    };
    match command {
        Command::List => list(&config),
        Command::Runs { flow, state, limit } => {
            runs(&config, flow.as_deref(), state.as_deref(), limit)
        }
        Command::Show { run } => show(&config, &run),
        Command::Trigger { flow, input } => trigger(&config, &flow, input),
        Command::Cancel { run } => cancel(&config, &run),
        Command::Validate {
            path,
            estimate,
            json,
        } => validate(&config, &path, estimate, json),
        Command::Targets { service } => targets(&config, service.as_deref()),
        Command::Logs { lines, level } => logs(&config, lines, level),
        Command::Upsert { path } => upsert(&config, &path),
        Command::Delete { id, force } => delete(&config, &id, force),
        Command::Migrate { apply } => migrate(&config, apply),
        Command::Approve { run, note } => approve(&config, &run, note),
        Command::Resume { run, from, force } => {
            checkpoint::resume(&config, &run, from.as_deref(), force)
        }
        Command::Stats {
            flow,
            since_secs,
            json,
        } => stats(&config, flow.as_deref(), since_secs, json),
        Command::Checkpoints { flow } => checkpoint::checkpoints(&config, flow.as_deref()),
        Command::CheckpointClean {
            flow,
            older_than_days,
            all,
        } => checkpoint::clean_checkpoints(&config, flow.as_deref(), older_than_days, all),
    }
}

fn approve(config: &Config, run: &str, note: Option<String>) -> i32 {
    let mut params = json!({ "id": run });
    if let Some(note) = note {
        params["note"] = json!(note);
    }
    let result = match request(config, "flow.approve", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    println!("{} {}", text(&result, "run"), text(&result, "state"));
    EXIT_OK
}

fn request(config: &Config, method: &str, params: Value) -> Result<Value, i32> {
    let response =
        channel::request(config.paths.control_dir(), method, params).map_err(|error| {
            explain_unreachable(config, "flow");
            client::unreachable(&error, "flow")
        })?;
    if let Some(error) = response.error {
        client::report_error("flow", &error);
        return Err(EXIT_SERVICE_ERROR);
    }
    Ok(response.result.unwrap_or(Value::Null))
}

fn list(config: &Config) -> i32 {
    let result = match request(config, "flow.list", json!({})) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let Some(flows) = result.get("flows").and_then(Value::as_array) else {
        eprintln!("flow: the daemon returned no flow list");
        return EXIT_SERVICE_ERROR;
    };
    if flows.is_empty() {
        println!("no flows");
        return EXIT_OK;
    }
    println!("ID\tSTATE\tENTRY\tTRIGGERS\tNEXT");
    for flow in flows {
        let entry = flow
            .pointer("/entry/name")
            .and_then(Value::as_str)
            .unwrap_or("-");
        let triggers = flow
            .get("triggers")
            .and_then(Value::as_array)
            .map(|items| items.iter().map(trigger_view).collect::<Vec<_>>())
            .unwrap_or_default();
        let triggers = if triggers.is_empty() {
            "-".to_string()
        } else {
            triggers.join(",")
        };
        let next = flow
            .get("next_at")
            .and_then(Value::as_u64)
            .map(|next| next.to_string())
            .unwrap_or_else(|| "-".into());
        println!(
            "{}\t{}\t{}\t{}\t{}",
            text(flow, "id"),
            text(flow, "state"),
            entry,
            triggers,
            next
        );
    }
    EXIT_OK
}

fn trigger_view(value: &Value) -> String {
    let id = value.get("id").and_then(Value::as_str).unwrap_or("-");
    let kind = value.get("kind").and_then(Value::as_str).unwrap_or("-");
    format!("{id}:{kind}")
}

fn runs(config: &Config, flow: Option<&str>, state: Option<&str>, limit: Option<usize>) -> i32 {
    let mut params = json!({});
    if let Some(flow) = flow {
        params["flow"] = json!(flow);
    }
    if let Some(state) = state {
        params["state"] = json!(state);
    }
    if let Some(limit) = limit {
        params["limit"] = json!(limit);
    }
    let result = match request(config, "flow.runs", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let Some(runs) = result.get("runs").and_then(Value::as_array) else {
        eprintln!("flow: the daemon returned no run list");
        return EXIT_SERVICE_ERROR;
    };
    if runs.is_empty() {
        println!("no flow runs");
        return EXIT_OK;
    }
    println!("RUN\tFLOW\tSTATE\tTRIGGER\tQUEUED");
    for run in runs {
        println!(
            "{}\t{}\t{}\t{}\t{}",
            text(run, "id"),
            text(run, "flow"),
            text(run, "state"),
            trigger_label(run),
            text(run, "queued_at")
        );
    }
    EXIT_OK
}

fn trigger_label(run: &Value) -> String {
    let Some(value) = run.get("trigger") else {
        return "-".into();
    };
    let Ok(trigger) = serde_json::from_value::<Trigger>(value.clone()) else {
        return "-".into();
    };
    match trigger {
        Trigger::Timer { schedule } => format!("timer:{schedule}"),
        Trigger::Manual { source } => format!("manual:{source}"),
        Trigger::Capability { call } => call
            .map(|call| format!("capability:{call}"))
            .unwrap_or_else(|| "capability".into()),
    }
}

fn show(config: &Config, run: &str) -> i32 {
    let result = match request(config, "flow.run", json!({ "id": run })) {
        Ok(result) => result,
        Err(code) => return code,
    };
    match serde_json::to_string_pretty(&result) {
        Ok(rendered) => {
            println!("{rendered}");
            EXIT_OK
        }
        Err(error) => {
            eprintln!("flow: cannot encode the run record: {error}");
            EXIT_SERVICE_ERROR
        }
    }
}

fn trigger(config: &Config, flow: &str, input: Value) -> i32 {
    let result = match request(
        config,
        "flow.trigger",
        json!({ "flow": flow, "input": input }),
    ) {
        Ok(result) => result,
        Err(code) => return code,
    };
    println!("{} {}", text(&result, "run_id"), text(&result, "state"));
    EXIT_OK
}

fn cancel(config: &Config, run: &str) -> i32 {
    let result = match request(config, "flow.cancel", json!({ "id": run })) {
        Ok(result) => result,
        Err(code) => return code,
    };
    if result.get("cancelled").and_then(Value::as_bool) == Some(true) {
        println!("cancelled");
        EXIT_OK
    } else {
        eprintln!("flow: the daemon did not cancel the run");
        EXIT_SERVICE_ERROR
    }
}

fn upsert(config: &Config, path: &str) -> i32 {
    let definition = match read_definition(path) {
        Ok(definition) => definition,
        Err(code) => return code,
    };
    let result = match request(config, "flow.upsert", json!({ "definition": definition })) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let replaced = result
        .get("replaced")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    println!(
        "{} {} {}",
        text(&result, "id"),
        if replaced { "replaced" } else { "added" },
        text(&result, "path")
    );
    EXIT_OK
}

fn delete(config: &Config, id: &str, force: bool) -> i32 {
    let result = match request(config, "flow.delete", json!({ "id": id, "force": force })) {
        Ok(result) => result,
        Err(code) => return code,
    };
    println!("deleted {}", text(&result, "id"));
    EXIT_OK
}

fn migrate(config: &Config, apply: bool) -> i32 {
    let result = match request(config, "flow.migrate", json!({ "apply": apply })) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let dry_run = result
        .get("dry_run")
        .and_then(Value::as_bool)
        .unwrap_or(!apply);
    let mut failures = 0usize;
    let mut conflicts = 0usize;
    for (key, verb) in [
        ("migrated", if dry_run { "would move" } else { "moved" }),
        (
            "deduplicated",
            if dry_run {
                "would remove duplicate"
            } else {
                "removed duplicate"
            },
        ),
        ("conflicts", "conflict"),
        ("failed", "failed"),
    ] {
        let Some(entries) = result.get(key).and_then(Value::as_array) else {
            continue;
        };
        if key == "failed" {
            failures = entries.len();
        }
        if key == "conflicts" {
            conflicts = entries.len();
        }
        for entry in entries {
            let id = text(entry, "id");
            let from = text(entry, "from");
            let to = text(entry, "to");
            let reason = entry.get("reason").and_then(Value::as_str);
            if key == "deduplicated" {
                println!("{verb}\t{id}\t{from}");
            } else if to == "-" {
                println!("{verb}\t{id}\t{from}\t{}", reason.unwrap_or("-"));
            } else {
                println!("{verb}\t{id}\t{from} -> {to}");
                if let Some(reason) = reason {
                    println!("\t{reason}");
                }
            }
        }
    }
    let moved = result
        .get("migrated")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    if dry_run {
        if moved == 0 {
            println!("nothing to migrate: every flow is already in data/flows");
        } else {
            println!("dry run: {moved} flow(s) would move; rerun with --apply");
        }
    } else {
        println!("migrated {moved} flow(s)");
    }
    if failures > 0 || (apply && conflicts > 0) {
        EXIT_SERVICE_ERROR
    } else {
        EXIT_OK
    }
}

fn targets(config: &Config, service: Option<&str>) -> i32 {
    let params = match service {
        Some(service) => json!({ "service": service }),
        None => json!({}),
    };
    let result = match request(config, "flow.targets", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let Some(targets) = result.get("targets").and_then(Value::as_array) else {
        eprintln!("flow: the daemon returned no target list");
        return EXIT_SERVICE_ERROR;
    };
    if targets.is_empty() {
        println!("no targets");
        return EXIT_OK;
    }
    println!("SERVICE\tCAPABILITY\tKIND\tEFFECT\tIDEMPOTENT\tSTATE\tDESC");
    for target in targets {
        let idempotent = target
            .get("idempotent")
            .and_then(Value::as_bool)
            .map(|value| value.to_string())
            .unwrap_or_else(|| "-".into());
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            text(target, "service"),
            text(target, "capability"),
            text(target, "kind"),
            text(target, "effect"),
            idempotent,
            text(target, "state"),
            text(target, "desc")
        );
    }
    EXIT_OK
}

fn logs(config: &Config, lines: Option<usize>, level: Option<Level>) -> i32 {
    let mut params = json!({});
    if let Some(lines) = lines {
        params["lines"] = json!(lines);
    }
    if let Some(level) = level {
        params["level"] = json!(level_name(level));
    }
    let result = match request(config, "flow.logs", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let text = result.get("text").and_then(Value::as_str).unwrap_or("");
    print!("{text}");
    if !text.is_empty() && !text.ends_with('\n') {
        println!();
    }
    EXIT_OK
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Error => "error",
        Level::Warn => "warn",
        Level::Info => "info",
        Level::Debug => "debug",
        Level::Trace => "trace",
    }
}

fn read_definition(path: &str) -> Result<Value, i32> {
    let text = if path == "-" {
        let mut text = String::new();
        if let Err(error) = std::io::stdin().read_to_string(&mut text) {
            eprintln!("flow: read stdin: {error}");
            return Err(EXIT_USAGE);
        }
        text
    } else {
        match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) => {
                eprintln!("flow: read {path}: {error}");
                return Err(EXIT_USAGE);
            }
        }
    };
    let value: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("flow: {path}: {error}");
            return Err(EXIT_USAGE);
        }
    };
    if !value.is_object() {
        eprintln!("flow: the definition must be a JSON object");
        return Err(EXIT_USAGE);
    }
    Ok(value)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("-")
}

#[cfg(test)]
mod tests {
    use super::stats::render_stats;
    use super::validate::render_estimate;
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_every_subcommand() {
        assert_eq!(parse(&args(&["list"])).expect("list"), Command::List);
        assert_eq!(
            parse(&args(&["runs"])).expect("runs"),
            Command::Runs {
                flow: None,
                state: None,
                limit: None
            }
        );
        assert_eq!(
            parse(&args(&[
                "runs", "--flow", "digest", "--state", "failed", "--limit", "5"
            ]))
            .expect("filters"),
            Command::Runs {
                flow: Some("digest".into()),
                state: Some("failed".into()),
                limit: Some(5)
            }
        );
        assert_eq!(
            parse(&args(&["show", "r-1"])).expect("show"),
            Command::Show { run: "r-1".into() }
        );
        assert_eq!(
            parse(&args(&["trigger", "digest"])).expect("trigger"),
            Command::Trigger {
                flow: "digest".into(),
                input: json!({})
            }
        );
        assert_eq!(
            parse(&args(&["trigger", "digest", "--input={\"a\":1}"])).expect("input"),
            Command::Trigger {
                flow: "digest".into(),
                input: json!({"a": 1})
            }
        );
        assert_eq!(
            parse(&args(&["cancel", "r-1"])).expect("cancel"),
            Command::Cancel { run: "r-1".into() }
        );
        assert_eq!(
            parse(&args(&["validate", "-"])).expect("stdin"),
            Command::Validate {
                path: "-".into(),
                estimate: false,
                json: false
            }
        );
        assert_eq!(
            parse(&args(&["targets"])).expect("targets"),
            Command::Targets { service: None }
        );
        assert_eq!(
            parse(&args(&["targets", "plugin-store"])).expect("one target"),
            Command::Targets {
                service: Some("plugin-store".into())
            }
        );
        assert_eq!(
            parse(&args(&["logs", "--lines", "10", "--level", "warn"])).expect("logs"),
            Command::Logs {
                lines: Some(10),
                level: Some(Level::Warn)
            }
        );
        assert_eq!(
            parse(&args(&["upsert", "flow.json"])).expect("upsert"),
            Command::Upsert {
                path: "flow.json".into()
            }
        );
        assert_eq!(
            parse(&args(&["delete", "digest", "--force"])).expect("delete"),
            Command::Delete {
                id: "digest".into(),
                force: true
            }
        );
        assert_eq!(
            parse(&args(&["migrate"])).expect("migrate dry-run"),
            Command::Migrate { apply: false }
        );
        assert_eq!(
            parse(&args(&["migrate", "--apply"])).expect("migrate apply"),
            Command::Migrate { apply: true }
        );
        assert!(parse(&args(&["migrate", "--force"])).is_err());
        assert_eq!(
            parse(&args(&["approve", "r-1", "--note", "looks good"])).expect("approve"),
            Command::Approve {
                run: "r-1".into(),
                note: Some("looks good".into())
            }
        );
        assert_eq!(
            parse(&args(&["resume", "r-1", "--from", "second", "--force"])).expect("resume"),
            Command::Resume {
                run: "r-1".into(),
                from: Some("second".into()),
                force: true
            }
        );
        assert_eq!(
            parse(&args(&["checkpoints", "--flow", "digest"])).expect("checkpoints"),
            Command::Checkpoints {
                flow: Some("digest".into())
            }
        );
        assert_eq!(
            parse(&args(&[
                "checkpoint",
                "clean",
                "--flow",
                "digest",
                "--older-than",
                "7"
            ]))
            .expect("clean"),
            Command::CheckpointClean {
                flow: Some("digest".into()),
                older_than_days: Some(7),
                all: false
            }
        );
        assert_eq!(
            parse(&args(&["checkpoint", "clean", "--all"])).expect("clean all"),
            Command::CheckpointClean {
                flow: None,
                older_than_days: None,
                all: true
            }
        );
    }

    #[test]
    fn stats_parses_window_flags_and_durations() {
        match parse(&args(&["stats"])) {
            Ok(Command::Stats {
                flow: None,
                since_secs: None,
                json: false,
            }) => {}
            other => panic!("bare stats: {other:?}"),
        }
        match parse(&args(&["stats", "--flow", "digest", "--since", "12h"])) {
            Ok(Command::Stats {
                flow: Some(flow),
                since_secs: Some(secs),
                json: false,
            }) => {
                assert_eq!(flow, "digest");
                assert_eq!(secs, 12 * 3_600);
            }
            other => panic!("stats with flags: {other:?}"),
        }
        match parse(&args(&["stats", "--since=3", "--json"])) {
            Ok(Command::Stats {
                since_secs: Some(secs),
                json: true,
                ..
            }) => assert_eq!(secs, 3 * 86_400, "a bare number means days"),
            other => panic!("stats with days: {other:?}"),
        }
        assert!(parse(&args(&["stats", "--since", "0"])).is_err());
        assert!(parse(&args(&["stats", "--since", "12x"])).is_err());
        assert!(parse(&args(&["stats", "--nope"])).is_err());
    }

    #[test]
    fn stats_text_and_json_render() {
        let empty = json!({"window": {"runs": 0}, "flows": [], "targets": []});
        assert_eq!(render_stats(&empty), "no flow runs in the window\n");

        let value = json!({
            "window": {"runs": 2},
            "flows": [{"flow": "digest", "runs": 2, "succeeded": 1, "failed": 1,
                       "cancelled": 0, "avg_ms": 1200, "p95_ms": 2000, "steps": 4}],
            "targets": [{"target": "svc.version", "calls": 4, "failed": 1,
                         "avg_ms": 300, "max_ms": 900, "retries": 2}]
        });
        let table = render_stats(&value);
        assert!(table.contains("FLOW\tRUNS\tOK\tFAIL\tCANCELLED\tAVG_MS\tP95_MS\tSTEPS"));
        assert!(table.contains("digest\t2\t1\t1\t0\t1200\t2000\t4"));
        assert!(table.contains("TARGET\tCALLS\tFAILED\tAVG_MS\tMAX_MS\tRETRIES"));
        assert!(table.contains("svc.version\t4\t1\t300\t900\t2"));
        assert!(serde_json::to_string_pretty(&value)
            .expect("json")
            .contains("\"p95_ms\": 2000"));
    }

    #[test]
    fn validate_parses_the_estimate_flags() {
        match parse(&args(&["validate", "sample.json", "--estimate", "--json"])) {
            Ok(Command::Validate {
                path,
                estimate,
                json,
            }) => {
                assert_eq!(path, "sample.json");
                assert!(estimate);
                assert!(json);
            }
            other => panic!("validate --estimate: {other:?}"),
        }
        match parse(&args(&["validate", "-"])) {
            Ok(Command::Validate {
                path,
                estimate,
                json,
            }) => {
                assert_eq!(path, "-");
                assert!(!estimate);
                assert!(!json);
            }
            other => panic!("validate stdin: {other:?}"),
        }
        assert!(parse(&args(&["validate"])).is_err());
        assert!(parse(&args(&["validate", "--estimate"])).is_err());
    }

    #[test]
    fn estimate_renders_scale_targets_and_budget() {
        let value = json!({
            "ok": false,
            "issues": [{"level": "warn", "code": "flow.limit",
                        "detail": "estimated 0..10 calls exceed flow_max_steps_per_run = 8"}],
            "scale": {
                "steps": 1, "calls_min": 0, "calls_max": 10, "exact": false,
                "per_step": [{"id": "scan", "target": "svc.version",
                              "min": 0, "max": 10, "exact": false,
                              "note": "loop.over is evaluated at run time; unknown, at most 10"}]
            },
            "targets": [{"step": "scan", "target": "svc.version",
                         "exists": true, "running": true, "stream_ok": true}],
            "budget": {"inline_bytes_upper": 81920, "blob_needed": false}
        });
        let text = render_estimate(&value);
        assert!(text.contains("WARN flow.limit:"), "{text}");
        assert!(
            text.contains("scale: 1 steps, 0..10 calls (unknown, bounds)"),
            "{text}"
        );
        assert!(text.contains("unknown, at most 10"), "{text}");
        assert!(
            text.contains("target svc.version: exists=yes running=yes stream_ok=yes"),
            "{text}"
        );
        assert!(
            text.contains("budget: inline <= 81920 bytes, blob_needed=no"),
            "{text}"
        );
        assert!(!text.contains("ok\n"), "{text}");
    }

    #[test]
    fn a_timer_trigger_names_its_schedule() {
        assert_eq!(
            trigger_label(&json!({"trigger": {"kind": "timer", "schedule": "nightly"}})),
            "timer:nightly"
        );
    }

    #[test]
    fn a_manual_trigger_names_its_source() {
        assert_eq!(
            trigger_label(&json!({"trigger": {"kind": "manual", "source": "manual"}})),
            "manual:manual"
        );
    }

    #[test]
    fn a_capability_trigger_names_the_call() {
        assert_eq!(
            trigger_label(&json!({"trigger": {"kind": "capability", "call": 7}})),
            "capability:7"
        );
    }

    #[test]
    fn rejects_bad_arguments() {
        for values in [
            vec![],
            vec!["nope"],
            vec!["list", "extra"],
            vec!["show"],
            vec!["show", "-x"],
            vec!["trigger"],
            vec!["trigger", "d", "--input", "[]"],
            vec!["trigger", "d", "--input", "oops"],
            vec!["runs", "--limit", "0"],
            vec!["runs", "--limit", "1001"],
            vec!["runs", "--state"],
            vec!["logs", "--lines", "2001"],
            vec!["logs", "--level", "loud"],
            vec!["delete"],
            vec!["delete", "d", "--nope"],
            vec!["validate", "a", "b"],
            vec!["approve"],
            vec!["resume"],
            vec!["checkpoint"],
            vec!["checkpoint", "clean"],
            vec!["checkpoint", "clean", "--older-than", "0"],
            vec!["checkpoint", "nope"],
        ] {
            assert!(parse(&args(&values)).is_err(), "{values:?}");
        }
    }
}
