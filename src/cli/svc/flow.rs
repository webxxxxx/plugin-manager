//! The "svc flow" verbs (#499): create one manual run and list flow runs.
//!
//! Both are thin clients of the control methods the daemon already exposes, so
//! the CLI never parses a flow definition itself.

use serde_json::{json, Value};

use crate::cli::client::{self, EXIT_DAEMON_UNREACHABLE, EXIT_OK, EXIT_SERVICE_ERROR};
use crate::platform::config::Config;
use crate::wire::control::channel;

use super::{explain_unreachable, Command};

/// Parse the "svc flow" verbs.
pub(super) fn parse(args: &[String]) -> Result<Command, ()> {
    match args.first().map(String::as_str) {
        Some("list") if args.len() == 1 => Ok(Command::FlowList),
        Some("run") => {
            let mut flow = None;
            let mut input = None;
            let mut index = 1;
            while index < args.len() {
                let arg = &args[index];
                if arg == "--input" {
                    index += 1;
                    input = Some(input_arg(args.get(index).ok_or(())?)?);
                } else if let Some(value) = arg.strip_prefix("--input=") {
                    input = Some(input_arg(value)?);
                } else if arg.starts_with('-') || flow.is_some() {
                    return Err(());
                } else {
                    flow = Some(arg.clone());
                }
                index += 1;
            }
            let flow = flow.ok_or(())?;
            Ok(Command::FlowRun {
                flow,
                input: input.unwrap_or_else(|| json!({})),
            })
        }
        _ => Err(()),
    }
}

fn input_arg(value: &str) -> Result<Value, ()> {
    let parsed: Value = serde_json::from_str(value).map_err(|_| ())?;
    if parsed.is_object() {
        Ok(parsed)
    } else {
        Err(())
    }
}

pub(super) fn run(config: &Config, flow: &str, input: Value) -> i32 {
    let request = serde_json::json!({ "flow": flow, "input": input });
    match channel::request(config.paths.control_dir(), "flow.trigger", request) {
        Ok(response) => {
            if let Some(error) = response.error {
                client::report_error("svc flow", &error);
                return EXIT_SERVICE_ERROR;
            }
            let result = response.result.unwrap_or(Value::Null);
            let run = result.get("run_id").and_then(Value::as_str).unwrap_or("?");
            let state = result.get("state").and_then(Value::as_str).unwrap_or("?");
            println!("{run} {state}");
            EXIT_OK
        }
        Err(error) => {
            eprintln!("svc: svcd unreachable: {}", error);
            explain_unreachable(config);
            EXIT_DAEMON_UNREACHABLE
        }
    }
}

pub(super) fn list(config: &Config) -> i32 {
    match channel::request(
        config.paths.control_dir(),
        "flow.runs",
        serde_json::json!({}),
    ) {
        Ok(response) => {
            if let Some(error) = response.error {
                client::report_error("svc flow", &error);
                return EXIT_SERVICE_ERROR;
            }
            let runs = response
                .result
                .and_then(|result| result.get("runs").cloned())
                .unwrap_or(Value::Null);
            let Some(runs) = runs.as_array() else {
                eprintln!("svc flow: the daemon returned no run list");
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
                    trigger(run),
                    text(run, "queued_at")
                );
            }
            EXIT_OK
        }
        Err(error) => {
            eprintln!("svc: svcd unreachable: {}", error);
            explain_unreachable(config);
            EXIT_DAEMON_UNREACHABLE
        }
    }
}

fn text<'a>(run: &'a Value, key: &'a str) -> &'a str {
    run.get(key).and_then(Value::as_str).unwrap_or("-")
}

fn trigger(run: &Value) -> String {
    let Some(trigger) = run.get("trigger") else {
        return "-".into();
    };
    let kind = trigger.get("kind").and_then(Value::as_str).unwrap_or("-");
    match kind {
        "timer" => format!(
            "timer:{}",
            trigger
                .get("schedule")
                .and_then(Value::as_str)
                .unwrap_or("?")
        ),
        "capability" => trigger
            .get("call")
            .and_then(Value::as_u64)
            .map(|call| format!("capability:{call}"))
            .unwrap_or_else(|| "capability".into()),
        "manual" => format!(
            "manual:{}",
            trigger.get("source").and_then(Value::as_str).unwrap_or("?")
        ),
        _ => kind.into(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::trigger;

    #[test]
    fn a_timer_trigger_names_its_schedule() {
        let run = json!({"trigger": {"kind": "timer", "schedule": "nightly"}});
        assert_eq!(trigger(&run), "timer:nightly");
    }

    #[test]
    fn a_manual_trigger_names_its_source() {
        let run = json!({"trigger": {"kind": "manual", "source": "manual"}});
        assert_eq!(trigger(&run), "manual:manual");
    }

    #[test]
    fn a_capability_trigger_names_the_call() {
        let run = json!({"trigger": {"kind": "capability", "call": 7}});
        assert_eq!(trigger(&run), "capability:7");
    }
}
