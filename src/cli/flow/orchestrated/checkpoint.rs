//! flow resume / checkpoints / checkpoint clean (#518).

use super::args::{next_value, non_empty};
use super::*;

pub(super) fn resume(config: &Config, run: &str, from: Option<&str>, force: bool) -> i32 {
    let mut params = json!({ "id": run, "force": force });
    if let Some(from) = from {
        params["from"] = json!(from);
    }
    let result = match request(config, "flow.resume", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    println!(
        "{} {}",
        text(&result, "run_id"),
        text(&result, "resumed_from")
    );
    EXIT_OK
}

pub(super) fn checkpoints(config: &Config, flow: Option<&str>) -> i32 {
    let params = match flow {
        Some(flow) => json!({ "flow": flow }),
        None => json!({}),
    };
    let result = match request(config, "flow.checkpoints", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let Some(rows) = result.get("checkpoints").and_then(Value::as_array) else {
        eprintln!("flow: the daemon returned no checkpoint list");
        return EXIT_SERVICE_ERROR;
    };
    if rows.is_empty() {
        println!("no checkpoints");
        return EXIT_OK;
    }
    println!("RUN\tFLOW\tMODE\tQUEUED\tFINISHED\tRESUME");
    for row in rows {
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            text(row, "run"),
            text(row, "flow"),
            text(row, "mode"),
            text(row, "queued_at"),
            text(row, "finished_at"),
            text(row, "resumed_from")
        );
    }
    EXIT_OK
}

pub(super) fn clean_checkpoints(
    config: &Config,
    flow: Option<&str>,
    older_than_days: Option<u32>,
    all: bool,
) -> i32 {
    let mut params = json!({ "all": all });
    if let Some(flow) = flow {
        params["flow"] = json!(flow);
    }
    if let Some(days) = older_than_days {
        params["older_than_days"] = json!(days);
    }
    let result = match request(config, "flow.checkpoint.clean", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    println!(
        "removed {}",
        result.get("removed").and_then(Value::as_u64).unwrap_or(0)
    );
    EXIT_OK
}

pub(super) fn parse_resume(args: &[String]) -> Result<Command, ()> {
    let mut run = None;
    let mut from = None;
    let mut force = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--from" {
            from = Some(non_empty(next_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--from=") {
            from = Some(non_empty(value)?);
        } else if arg == "--force" {
            force = true;
        } else if arg.starts_with('-') || run.is_some() {
            return Err(());
        } else {
            run = Some(arg.clone());
        }
        index += 1;
    }
    Ok(Command::Resume {
        run: run.ok_or(())?,
        from,
        force,
    })
}

pub(super) fn parse_checkpoints(args: &[String]) -> Result<Command, ()> {
    let mut flow = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--flow" {
            flow = Some(non_empty(next_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--flow=") {
            flow = Some(non_empty(value)?);
        } else {
            return Err(());
        }
        index += 1;
    }
    Ok(Command::Checkpoints { flow })
}

pub(super) fn parse_checkpoint(args: &[String]) -> Result<Command, ()> {
    match args.first().map(String::as_str) {
        Some("clean") => parse_clean(&args[1..]),
        _ => Err(()),
    }
}

fn parse_clean(args: &[String]) -> Result<Command, ()> {
    let mut flow = None;
    let mut older = None;
    let mut all = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--flow" {
            flow = Some(non_empty(next_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--flow=") {
            flow = Some(non_empty(value)?);
        } else if arg == "--older-than" {
            older = Some(days_arg(next_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--older-than=") {
            older = Some(days_arg(value)?);
        } else if arg == "--all" {
            all = true;
        } else {
            return Err(());
        }
        index += 1;
    }
    if !all && older.is_none() {
        return Err(());
    }
    Ok(Command::CheckpointClean {
        flow,
        older_than_days: older,
        all,
    })
}

fn days_arg(value: &str) -> Result<u32, ()> {
    let days = value.parse::<u32>().map_err(|_| ())?;
    if !(1..=365).contains(&days) {
        return Err(());
    }
    Ok(days)
}
