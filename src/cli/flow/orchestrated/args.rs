//! `svc flow` 的参数解析与用法文本。

use super::*;
/// `flow approve <run> [--note <text>]`（#591）。
pub(super) fn parse_approve(args: &[String]) -> Result<Command, ()> {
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

pub(super) fn parse(args: &[String]) -> Result<Command, ()> {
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
        Some("migrate") => parse_migrate(&args[1..]),
        Some("approve") => parse_approve(&args[1..]),
        Some("resume") => checkpoint::parse_resume(&args[1..]),
        Some("stats") => parse_stats(&args[1..]),
        Some("checkpoints") => checkpoint::parse_checkpoints(&args[1..]),
        Some("checkpoint") => checkpoint::parse_checkpoint(&args[1..]),
        _ => Err(()),
    }
}

pub(super) fn one_id(args: &[String]) -> Result<String, ()> {
    match args {
        [value] if !value.is_empty() && !value.starts_with('-') => Ok(value.clone()),
        _ => Err(()),
    }
}

/// `flow validate <file|-> [--estimate] [--json]`（#581）。
pub(super) fn parse_validate(args: &[String]) -> Result<Command, ()> {
    let mut path = None;
    let mut estimate = false;
    let mut json = false;
    for arg in args {
        if arg == "--estimate" {
            estimate = true;
        } else if arg == "--json" {
            json = true;
        } else if path.is_none() && (arg == "-" || (!arg.is_empty() && !arg.starts_with('-'))) {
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

pub(super) fn one_file(args: &[String]) -> Result<String, ()> {
    match args {
        [value] if value == "-" || (!value.is_empty() && !value.starts_with('-')) => {
            Ok(value.clone())
        }
        _ => Err(()),
    }
}

pub(super) fn non_empty(value: &str) -> Result<String, ()> {
    if value.is_empty() {
        Err(())
    } else {
        Ok(value.to_string())
    }
}

pub(super) fn next_value<'a>(args: &'a [String], index: &mut usize) -> Result<&'a str, ()> {
    *index += 1;
    args.get(*index).map(String::as_str).ok_or(())
}

pub(super) fn parse_runs(args: &[String]) -> Result<Command, ()> {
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
pub(super) fn parse_stats(args: &[String]) -> Result<Command, ()> {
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
pub(super) fn duration_secs(value: &str) -> Result<u64, ()> {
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

pub(super) fn limit_arg(value: &str) -> Result<usize, ()> {
    let limit = value.parse::<usize>().map_err(|_| ())?;
    if !(1..=MAX_RUN_FILTER).contains(&limit) {
        return Err(());
    }
    Ok(limit)
}

pub(super) fn parse_trigger(args: &[String]) -> Result<Command, ()> {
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

pub(super) fn input_arg(value: &str) -> Result<Value, ()> {
    let parsed: Value = serde_json::from_str(value).map_err(|_| ())?;
    if parsed.is_object() {
        Ok(parsed)
    } else {
        Err(())
    }
}

pub(super) fn parse_targets(args: &[String]) -> Result<Command, ()> {
    match args {
        [] => Ok(Command::Targets { service: None }),
        [service] if !service.is_empty() && !service.starts_with('-') => Ok(Command::Targets {
            service: Some(service.clone()),
        }),
        _ => Err(()),
    }
}

pub(super) fn parse_logs(args: &[String]) -> Result<Command, ()> {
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

pub(super) fn lines_arg(value: &str) -> Result<usize, ()> {
    let lines = value.parse::<usize>().map_err(|_| ())?;
    if lines > MAX_TAIL_LINES {
        return Err(());
    }
    Ok(lines)
}

pub(super) fn level_arg(value: &str) -> Result<Level, ()> {
    Level::parse(value).ok_or(())
}

pub(super) fn parse_delete(args: &[String]) -> Result<Command, ()> {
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

/// `flow migrate [--apply]`（#619）：默认 dry-run，只有 `--apply` 才动文件。
pub(super) fn parse_migrate(args: &[String]) -> Result<Command, ()> {
    let mut apply = false;
    for arg in args {
        match arg.as_str() {
            "--apply" => apply = true,
            "--dry-run" => apply = false,
            _ => return Err(()),
        }
    }
    Ok(Command::Migrate { apply })
}

pub(super) fn usage() {
    eprintln!("usage: flow <command>");
    eprintln!("       flow list");
    eprintln!(
        "       flow runs [--flow <id>] [--state queued|running|paused|succeeded|failed|cancelled] [--limit N]"
    );
    eprintln!("       flow show <run>");
    eprintln!("       flow trigger <flow> [--input <json>]");
    eprintln!("       flow cancel <run>");
    eprintln!("       flow validate <file|-> [--estimate] [--json]   (--estimate = dry-run 预检)");
    eprintln!("       flow targets [service]");
    eprintln!("       flow logs [--lines N] [--level L]");
    eprintln!("       flow upsert <file|->");
    eprintln!("       flow delete <id> [--force]");
    eprintln!("       flow migrate [--apply]   (default dry-run; moves legacy services.d flows to data/flows)");
    eprintln!("       flow approve <run> [--note <text>]");
    eprintln!("       flow resume <run> [--from <step>[#<item>]] [--force]   (finished runs; --from reruns from a recorded step/item)");
    eprintln!(
        "       flow stats [--flow <id>] [--since <dur>] [--json]   (dur: 30m/12h/7d; bare = days)"
    );
    eprintln!("       flow checkpoints [--flow <id>]");
    eprintln!("       flow checkpoint clean [--flow <id>] [--older-than N] [--all]");
}
