//! The `flow` entry: every orchestration operation over the control surface.
//!
//! One subcommand maps to one control method (ADR-0038): the CLI parses
//! arguments and renders the reply, while the daemon owns every rule about
//! flows. `svc flow` is gone; the verbs live here, beside `svc` / `plugin` /
//! `mcp`.

#[cfg(feature = "flow")]
pub use orchestrated::run;

#[cfg(not(feature = "flow"))]
pub fn run(_args: Vec<String>) -> i32 {
    eprintln!("flow: this build has no orchestration; rebuild with the `orchestrate` feature");
    crate::cli::client::EXIT_USAGE
}

#[cfg(feature = "flow")]
mod orchestrated {
    use std::io::Read;

    use serde_json::{json, Value};

    use crate::cli::client::{self, EXIT_OK, EXIT_SERVICE_ERROR, EXIT_USAGE};
    use crate::cli::svc::explain_unreachable;
    use crate::orchestrate::model::run::Trigger;
    use crate::platform::config::Config;
    use crate::platform::log::{Level, MAX_TAIL_LINES};
    use crate::wire::control::channel;

    mod checkpoint;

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

    /// `flow approve <run> [--note <text>]`（#591）。
    fn parse_approve(args: &[String]) -> Result<Command, ()> {
        let mut run = None;
        let mut note = None;
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--note" {
                note = Some(non_empty(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--note=") {
                note = Some(non_empty(value)?);
            } else if arg.starts_with('-') || run.is_some() {
                return Err(());
            } else {
                run = Some(arg.clone());
            }
            index += 1;
        }
        Ok(Command::Approve {
            run: run.ok_or(())?,
            note,
        })
    }

    fn parse(args: &[String]) -> Result<Command, ()> {
        match args.first().map(String::as_str) {
            Some("list") if args.len() == 1 => Ok(Command::List),
            Some("runs") => parse_runs(&args[1..]),
            Some("show") => one_id(&args[1..]).map(|run| Command::Show { run }),
            Some("trigger") => parse_trigger(&args[1..]),
            Some("cancel") => one_id(&args[1..]).map(|run| Command::Cancel { run }),
            Some("validate") => parse_validate(&args[1..]),
            Some("targets") => parse_targets(&args[1..]),
            Some("logs") => parse_logs(&args[1..]),
            Some("upsert") => one_file(&args[1..]).map(|path| Command::Upsert { path }),
            Some("delete") => parse_delete(&args[1..]),
            Some("approve") => parse_approve(&args[1..]),
            Some("resume") => checkpoint::parse_resume(&args[1..]),
            Some("stats") => parse_stats(&args[1..]),
            Some("checkpoints") => checkpoint::parse_checkpoints(&args[1..]),
            Some("checkpoint") => checkpoint::parse_checkpoint(&args[1..]),
            _ => Err(()),
        }
    }

    fn one_id(args: &[String]) -> Result<String, ()> {
        match args {
            [value] if !value.is_empty() && !value.starts_with('-') => Ok(value.clone()),
            _ => Err(()),
        }
    }

    /// `flow validate <file|-> [--estimate] [--json]`（#581）。
    fn parse_validate(args: &[String]) -> Result<Command, ()> {
        let mut path = None;
        let mut estimate = false;
        let mut json = false;
        for arg in args {
            if arg == "--estimate" {
                estimate = true;
            } else if arg == "--json" {
                json = true;
            } else if path.is_none() && !arg.is_empty() && !arg.starts_with('-') {
                path = Some(arg.clone());
            } else if path.is_none() && arg == "-" {
                path = Some(arg.clone());
            } else {
                return Err(());
            }
        }
        Ok(Command::Validate {
            path: path.ok_or(())?,
            estimate,
            json,
        })
    }

    fn one_file(args: &[String]) -> Result<String, ()> {
        match args {
            [value] if value == "-" || (!value.is_empty() && !value.starts_with('-')) => {
                Ok(value.clone())
            }
            _ => Err(()),
        }
    }

    fn non_empty(value: &str) -> Result<String, ()> {
        if value.is_empty() {
            Err(())
        } else {
            Ok(value.to_string())
        }
    }

    fn next_value<'a>(args: &'a [String], index: &mut usize) -> Result<&'a str, ()> {
        *index += 1;
        args.get(*index).map(String::as_str).ok_or(())
    }

    fn parse_runs(args: &[String]) -> Result<Command, ()> {
        let mut flow = None;
        let mut state = None;
        let mut limit = None;
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--flow" {
                flow = Some(non_empty(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--flow=") {
                flow = Some(non_empty(value)?);
            } else if arg == "--state" {
                state = Some(non_empty(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--state=") {
                state = Some(non_empty(value)?);
            } else if arg == "--limit" {
                limit = Some(limit_arg(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--limit=") {
                limit = Some(limit_arg(value)?);
            } else {
                return Err(());
            }
            index += 1;
        }
        Ok(Command::Runs { flow, state, limit })
    }

    /// `flow stats [--flow <id>] [--since <dur>] [--json]`（#580）。
    /// `--since` 的单位后缀：`s` / `m` / `h` / `d`；纯数字按天。
    fn parse_stats(args: &[String]) -> Result<Command, ()> {
        let mut flow = None;
        let mut since_secs = None;
        let mut json = false;
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--flow" {
                flow = Some(non_empty(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--flow=") {
                flow = Some(non_empty(value)?);
            } else if arg == "--since" {
                since_secs = Some(duration_secs(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--since=") {
                since_secs = Some(duration_secs(value)?);
            } else if arg == "--json" {
                json = true;
            } else {
                return Err(());
            }
            index += 1;
        }
        Ok(Command::Stats {
            flow,
            since_secs,
            json,
        })
    }

    /// `30m` / `12h` / `7d` / `3600s`；纯数字按天。0 与溢出都拒绝。
    fn duration_secs(value: &str) -> Result<u64, ()> {
        let (number, factor) = match value.chars().last().ok_or(())? {
            's' => (&value[..value.len() - 1], 1u64),
            'm' => (&value[..value.len() - 1], 60),
            'h' => (&value[..value.len() - 1], 3_600),
            'd' => (&value[..value.len() - 1], 86_400),
            _ => (value, 86_400),
        };
        let number: u64 = number.parse().map_err(|_| ())?;
        number
            .checked_mul(factor)
            .filter(|secs| *secs > 0)
            .ok_or(())
    }

    fn limit_arg(value: &str) -> Result<usize, ()> {
        let limit = value.parse::<usize>().map_err(|_| ())?;
        if !(1..=MAX_RUN_FILTER).contains(&limit) {
            return Err(());
        }
        Ok(limit)
    }

    fn parse_trigger(args: &[String]) -> Result<Command, ()> {
        let mut flow = None;
        let mut input = None;
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--input" {
                input = Some(input_arg(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--input=") {
                input = Some(input_arg(value)?);
            } else if arg.starts_with('-') || flow.is_some() {
                return Err(());
            } else {
                flow = Some(arg.clone());
            }
            index += 1;
        }
        Ok(Command::Trigger {
            flow: flow.ok_or(())?,
            input: input.unwrap_or_else(|| json!({})),
        })
    }

    fn input_arg(value: &str) -> Result<Value, ()> {
        let parsed: Value = serde_json::from_str(value).map_err(|_| ())?;
        if parsed.is_object() {
            Ok(parsed)
        } else {
            Err(())
        }
    }

    fn parse_targets(args: &[String]) -> Result<Command, ()> {
        match args {
            [] => Ok(Command::Targets { service: None }),
            [service] if !service.is_empty() && !service.starts_with('-') => Ok(Command::Targets {
                service: Some(service.clone()),
            }),
            _ => Err(()),
        }
    }

    fn parse_logs(args: &[String]) -> Result<Command, ()> {
        let mut lines = None;
        let mut level = None;
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--lines" {
                lines = Some(lines_arg(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--lines=") {
                lines = Some(lines_arg(value)?);
            } else if arg == "--level" {
                level = Some(level_arg(next_value(args, &mut index)?)?);
            } else if let Some(value) = arg.strip_prefix("--level=") {
                level = Some(level_arg(value)?);
            } else {
                return Err(());
            }
            index += 1;
        }
        Ok(Command::Logs { lines, level })
    }

    fn lines_arg(value: &str) -> Result<usize, ()> {
        let lines = value.parse::<usize>().map_err(|_| ())?;
        if lines > MAX_TAIL_LINES {
            return Err(());
        }
        Ok(lines)
    }

    fn level_arg(value: &str) -> Result<Level, ()> {
        Level::parse(value).ok_or(())
    }

    fn parse_delete(args: &[String]) -> Result<Command, ()> {
        let mut id = None;
        let mut force = false;
        for arg in args {
            if arg == "--force" {
                force = true;
            } else if arg.starts_with('-') || id.is_some() {
                return Err(());
            } else {
                id = Some(arg.clone());
            }
        }
        Ok(Command::Delete {
            id: id.ok_or(())?,
            force,
        })
    }

    fn usage() {
        eprintln!("usage: flow <command>");
        eprintln!("       flow list");
        eprintln!(
            "       flow runs [--flow <id>] [--state queued|running|paused|succeeded|failed|cancelled] [--limit N]"
        );
        eprintln!("       flow show <run>");
        eprintln!("       flow trigger <flow> [--input <json>]");
        eprintln!("       flow cancel <run>");
        eprintln!(
            "       flow validate <file|-> [--estimate] [--json]   (--estimate = dry-run 预检)"
        );
        eprintln!("       flow targets [service]");
        eprintln!("       flow logs [--lines N] [--level L]");
        eprintln!("       flow upsert <file|->");
        eprintln!("       flow delete <id> [--force]");
        eprintln!("       flow approve <run> [--note <text>]");
        eprintln!("       flow resume <run> [--from <step>] [--force]   (finished runs; --from reruns from any checkpointed step)");
        eprintln!(
            "       flow stats [--flow <id>] [--since <dur>] [--json]   (dur: 30m/12h/7d; bare = days)"
        );
        eprintln!("       flow checkpoints [--flow <id>]");
        eprintln!("       flow checkpoint clean [--flow <id>] [--older-than N] [--all]");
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

    fn stats(config: &Config, flow: Option<&str>, since_secs: Option<u64>, json: bool) -> i32 {
        let mut params = json!({});
        if let Some(flow) = flow {
            params["flow"] = json!(flow);
        }
        if let Some(secs) = since_secs {
            params["since_secs"] = json!(secs);
        }
        let result = match request(config, "flow.stats", params) {
            Ok(result) => result,
            Err(code) => return code,
        };
        if json {
            match serde_json::to_string_pretty(&result) {
                Ok(text) => println!("{text}"),
                Err(error) => {
                    eprintln!("flow: cannot render stats: {error}");
                    return EXIT_SERVICE_ERROR;
                }
            }
            return EXIT_OK;
        }
        print!("{}", render_stats(&result));
        EXIT_OK
    }

    /// 文本表：每 flow 一行，再每 target 一行；空窗口给出明确提示。
    fn render_stats(result: &Value) -> String {
        let runs = result
            .pointer("/window/runs")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        if runs == 0 {
            return "no flow runs in the window\n".to_string();
        }
        let mut out = String::new();
        out.push_str("FLOW\tRUNS\tOK\tFAIL\tCANCELLED\tAVG_MS\tP95_MS\tSTEPS\n");
        if let Some(flows) = result.get("flows").and_then(Value::as_array) {
            for flow in flows {
                out.push_str(&format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                    text(flow, "flow"),
                    number(flow, "runs"),
                    number(flow, "succeeded"),
                    number(flow, "failed"),
                    number(flow, "cancelled"),
                    number(flow, "avg_ms"),
                    number(flow, "p95_ms"),
                    number(flow, "steps"),
                ));
            }
        }
        out.push_str("\nTARGET\tCALLS\tFAILED\tAVG_MS\tMAX_MS\tRETRIES\n");
        if let Some(targets) = result.get("targets").and_then(Value::as_array) {
            for target in targets {
                out.push_str(&format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\n",
                    text(target, "target"),
                    number(target, "calls"),
                    number(target, "failed"),
                    number(target, "avg_ms"),
                    number(target, "max_ms"),
                    number(target, "retries"),
                ));
            }
        }
        out
    }

    fn number(value: &Value, key: &str) -> u64 {
        value.get(key).and_then(Value::as_u64).unwrap_or(0)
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

    fn validate(config: &Config, path: &str, estimate: bool, json: bool) -> i32 {
        let definition = match read_definition(path) {
            Ok(definition) => definition,
            Err(code) => return code,
        };
        let method = if estimate {
            "flow.estimate"
        } else {
            "flow.validate"
        };
        let result = match request(config, method, json!({ "definition": definition })) {
            Ok(result) => result,
            Err(code) => return code,
        };
        if json {
            match serde_json::to_string_pretty(&result) {
                Ok(text) => println!("{text}"),
                Err(error) => {
                    eprintln!("flow: cannot render the result: {error}");
                    return EXIT_SERVICE_ERROR;
                }
            }
            return if result.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                EXIT_OK
            } else {
                EXIT_SERVICE_ERROR
            };
        }
        if estimate {
            print!("{}", render_estimate(&result));
            return if result.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                EXIT_OK
            } else {
                EXIT_SERVICE_ERROR
            };
        }
        print_validation(&result)
    }

    /// 预检文本：先列问题，再给规模、target 与预算。
    fn render_estimate(result: &Value) -> String {
        let mut out = String::new();
        if let Some(issues) = result.get("issues").and_then(Value::as_array) {
            for issue in issues {
                out.push_str(&format!(
                    "{} {}: {}\n",
                    text(issue, "level").to_uppercase(),
                    text(issue, "code"),
                    text(issue, "detail")
                ));
            }
        }
        let Some(scale) = result.get("scale").filter(|scale| !scale.is_null()) else {
            return out;
        };
        let exact = scale.get("exact").and_then(Value::as_bool).unwrap_or(false);
        let calls = if exact {
            format!("{}", number(scale, "calls_min"))
        } else {
            format!(
                "{}..{}",
                number(scale, "calls_min"),
                number(scale, "calls_max")
            )
        };
        out.push_str(&format!(
            "scale: {} steps, {} calls{}\n",
            number(scale, "steps"),
            calls,
            if exact { "" } else { " (unknown, bounds)" }
        ));
        for step in scale
            .get("per_step")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let note = step.get("note").and_then(Value::as_str);
            out.push_str(&format!(
                "  {} -> {}: {}{}\n",
                text(step, "id"),
                text(step, "target"),
                if step.get("exact").and_then(Value::as_bool).unwrap_or(false) {
                    format!("{}", number(step, "min"))
                } else {
                    format!("{}..{}", number(step, "min"), number(step, "max"))
                },
                note.map(|note| format!(" ({note})")).unwrap_or_default()
            ));
        }
        for target in result
            .get("targets")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            out.push_str(&format!(
                "  target {}: exists={} running={} stream_ok={}\n",
                text(target, "target"),
                flag(target, "exists"),
                flag(target, "running"),
                flag(target, "stream_ok")
            ));
        }
        if let Some(budget) = result.get("budget").filter(|budget| !budget.is_null()) {
            out.push_str(&format!(
                "budget: inline <= {} bytes, blob_needed={}\n",
                number(budget, "inline_bytes_upper"),
                flag(budget, "blob_needed")
            ));
        }
        if result.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            out.push_str("ok\n");
        }
        out
    }

    fn flag(value: &Value, key: &str) -> &'static str {
        if value.get(key).and_then(Value::as_bool).unwrap_or(false) {
            "yes"
        } else {
            "no"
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

    fn print_validation(result: &Value) -> i32 {
        let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
        if ok {
            println!("ok");
            return EXIT_OK;
        }
        if let Some(issues) = result.get("issues").and_then(Value::as_array) {
            for issue in issues {
                println!("{}: {}", text(issue, "code"), text(issue, "detail"));
            }
        }
        EXIT_SERVICE_ERROR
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
}
