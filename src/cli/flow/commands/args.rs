//! `flow` 的参数解析与用法文本（v4，P4 #726）。

use super::*;

pub(super) fn parse(args: &[String]) -> Result<Command, ()> {
    match args.first().map(String::as_str) {
        Some("list") if args.len() == 1 => Ok(Command::List),
        Some("show") => one_id(&args[1..]).map(|id| Command::ShowDef { id }),
        Some("upsert") => parse_upsert(&args[1..]),
        Some("rename") => parse_rename(&args[1..]),
        Some("delete") => one_id(&args[1..]).map(|id| Command::Delete { id }),
        Some("runs") => parse_runs(&args[1..]),
        Some("run") => parse_run(&args[1..]),
        Some("show-run") => one_id(&args[1..]).map(|run| Command::ShowRun { run }),
        Some("cancel") => parse_cancel(&args[1..]),
        Some("pause") => one_id(&args[1..]).map(|run| Command::Pause { run }),
        Some("continue") => one_id(&args[1..]).map(|run| Command::Continue { run }),
        Some("compact") => one_id(&args[1..]).map(|run| Command::Compact { run }),
        Some("submit") => parse_submit(&args[1..]),
        Some("approve") => parse_approve(&args[1..]),
        Some("signal") => parse_signal(&args[1..]),
        Some("recover") => parse_recover(&args[1..]),
        Some("requests") => parse_requests(&args[1..]),
        Some("show-request") => parse_show_request(&args[1..]),
        Some("answer") => parse_answer_request(&args[1..]),
        Some("logs") => parse_logs(&args[1..]),
        Some("clear") => parse_clear(&args[1..]),
        Some("validate") => parse_validate(&args[1..]),
        _ => Err(()),
    }
}

pub(super) fn one_id(args: &[String]) -> Result<String, ()> {
    match args {
        [value] if !value.is_empty() && !value.starts_with('-') => Ok(value.clone()),
        _ => Err(()),
    }
}

/// `--flag value` 或 `--flag=value`；没有值就是用法错误。
fn take_value<'a>(args: &'a [String], index: &mut usize) -> Result<&'a str, ()> {
    *index += 1;
    args.get(*index).map(String::as_str).ok_or(())
}

/// 一个可重复的 `--binding uses=provider`。
fn binding(value: &str) -> Result<(String, String), ()> {
    let (uses, provider) = value.split_once('=').ok_or(())?;
    if uses.is_empty() || provider.is_empty() {
        return Err(());
    }
    Ok((uses.to_string(), provider.to_string()))
}

fn json_value(value: &str) -> Result<Value, ()> {
    serde_json::from_str(value).map_err(|_| ())
}

/// 取当前参数上的 `--flag value` 或 `--flag=value`；不是 flag 时返回 `None`。
fn take_flag<'a>(
    args: &[String],
    index: &mut usize,
    arg: &'a str,
) -> Result<Option<(&'a str, String)>, ()> {
    let (flag, inline) = match arg.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
        _ => (arg, None),
    };
    if !flag.starts_with("--") {
        return Ok(None);
    }
    let value = match inline {
        Some(value) => value.to_string(),
        None => take_value(args, index)?.to_string(),
    };
    if value.is_empty() {
        return Err(());
    }
    Ok(Some((flag, value)))
}

fn deadline_arg(value: &str) -> Result<Value, ()> {
    let parsed = json_value(value)?;
    match &parsed {
        Value::Bool(_) => Ok(parsed),
        Value::Number(number) if number.as_u64().is_some() => Ok(parsed),
        _ => Err(()),
    }
}

pub(super) fn parse_upsert(args: &[String]) -> Result<Command, ()> {
    let mut path = None;
    let mut if_match = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--if-match" {
            if_match = Some(non_empty(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--if-match=") {
            if_match = Some(non_empty(value)?);
        } else if arg.starts_with('-') || path.is_some() {
            return Err(());
        } else {
            path = Some(arg.clone());
        }
        index += 1;
    }
    Ok(Command::Upsert {
        path: path.ok_or(())?,
        if_match,
    })
}

/// `rename <from> <to> [--if-match TOKEN]`：两个位置参数，顺序固定。
pub(super) fn parse_rename(args: &[String]) -> Result<Command, ()> {
    let mut ids = Vec::new();
    let mut if_match = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--if-match" {
            if_match = Some(non_empty(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--if-match=") {
            if_match = Some(non_empty(value)?);
        } else if arg.starts_with('-') || ids.len() == 2 {
            return Err(());
        } else {
            ids.push(arg.clone());
        }
        index += 1;
    }
    match ids.as_slice() {
        [from, to] if !from.is_empty() && !to.is_empty() => Ok(Command::Rename {
            from: from.clone(),
            to: to.clone(),
            if_match,
        }),
        _ => Err(()),
    }
}

pub(super) fn parse_runs(args: &[String]) -> Result<Command, ()> {
    let mut flow = None;
    let mut limit = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--flow" {
            flow = Some(non_empty(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--flow=") {
            flow = Some(non_empty(value)?);
        } else if arg == "--limit" {
            limit = Some(limit_arg(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--limit=") {
            limit = Some(limit_arg(value)?);
        } else {
            return Err(());
        }
        index += 1;
    }
    Ok(Command::Runs { flow, limit })
}

pub(super) fn parse_run(args: &[String]) -> Result<Command, ()> {
    let mut flow = None;
    let mut version = None;
    let mut bindings = Vec::new();
    let mut input = None;
    let mut params = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--binding" {
            bindings.push(binding(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--binding=") {
            bindings.push(binding(value)?);
        } else if arg == "--version" {
            version = Some(non_empty(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--version=") {
            version = Some(non_empty(value)?);
        } else if arg == "--input" {
            input = Some(json_value(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--input=") {
            input = Some(json_value(value)?);
        } else if arg == "--params" {
            params = Some(json_value(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--params=") {
            params = Some(json_value(value)?);
        } else if arg.starts_with('-') || flow.is_some() {
            return Err(());
        } else {
            flow = Some(arg.clone());
        }
        index += 1;
    }
    // bindings 可以为零：文档没有任何外部调用时（纯 human 流程），ADR-0065
    // §6 允许空 bindings，起 run 时发 `{}`。
    Ok(Command::Run {
        flow: flow.ok_or(())?,
        version,
        bindings,
        input,
        params,
    })
}

pub(super) fn parse_cancel(args: &[String]) -> Result<Command, ()> {
    let mut run = None;
    let mut reason = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--reason" {
            reason = Some(non_empty(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--reason=") {
            reason = Some(non_empty(value)?);
        } else if arg.starts_with('-') || run.is_some() {
            return Err(());
        } else {
            run = Some(arg.clone());
        }
        index += 1;
    }
    Ok(Command::Cancel {
        run: run.ok_or(())?,
        reason,
    })
}

/// 两个位置参数 `<run> <wait_id>`，可带一个可选的 JSON 标志。
fn two_ids(args: &[String], flag: &str) -> Result<(String, String, Option<Value>), ()> {
    let mut ids = Vec::new();
    let mut value = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == flag {
            value = Some(json_value(take_value(args, &mut index)?)?);
        } else if let Some(raw) = arg.strip_prefix(&format!("{flag}=")) {
            value = Some(json_value(raw)?);
        } else if arg.starts_with('-') || ids.len() >= 2 {
            return Err(());
        } else {
            ids.push(arg.clone());
        }
        index += 1;
    }
    if ids.len() != 2 {
        return Err(());
    }
    let wait_id = ids.pop().expect("two ids");
    let run = ids.pop().expect("two ids");
    Ok((run, wait_id, value))
}

pub(super) fn parse_submit(args: &[String]) -> Result<Command, ()> {
    let (run, wait_id, values) = two_ids(args, "--values")?;
    Ok(Command::Submit {
        run,
        wait_id,
        values: values.ok_or(())?,
    })
}

pub(super) fn parse_approve(args: &[String]) -> Result<Command, ()> {
    let (run, wait_id, extra) = two_ids(args, "--payload")?;
    if extra.is_some() {
        return Err(());
    }
    Ok(Command::Approve { run, wait_id })
}

pub(super) fn parse_signal(args: &[String]) -> Result<Command, ()> {
    let (run, wait_id, payload) = two_ids(args, "--payload")?;
    Ok(Command::Signal {
        run,
        wait_id,
        payload,
    })
}

pub(super) fn parse_recover(args: &[String]) -> Result<Command, ()> {
    let mut ids = Vec::new();
    let mut action = None;
    let mut output = None;
    let mut note = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--action" {
            action = Some(take_action(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--action=") {
            action = Some(take_action(value)?);
        } else if arg == "--output" {
            output = Some(json_value(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--output=") {
            output = Some(json_value(value)?);
        } else if arg == "--note" {
            note = Some(non_empty(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--note=") {
            note = Some(non_empty(value)?);
        } else if arg.starts_with('-') || ids.len() >= 2 {
            return Err(());
        } else {
            ids.push(arg.clone());
        }
        index += 1;
    }
    if ids.len() != 2 {
        return Err(());
    }
    let node = ids.pop().expect("two ids");
    let run = ids.pop().expect("two ids");
    Ok(Command::Recover {
        run,
        node,
        action: action.ok_or(())?,
        output,
        note,
    })
}

pub(super) fn parse_requests(args: &[String]) -> Result<Command, ()> {
    let mut filter = RequestFilter::default();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let Some((flag, value)) = take_flag(args, &mut index, arg)? else {
            return Err(());
        };
        match flag {
            "--run" => filter.run = Some(value),
            "--flow" => filter.flow = Some(value),
            "--kind" => filter.kind = Some(value),
            "--provider" => filter.provider = Some(value),
            "--status" => filter.status = Some(value),
            "--work-unit-id" => filter.work_unit_id = Some(value),
            "--cursor" => filter.cursor = Some(value),
            "--deadline" => filter.deadline = Some(deadline_arg(&value)?),
            "--limit" => filter.limit = Some(limit_arg(&value)?),
            _ => return Err(()),
        }
        index += 1;
    }
    Ok(Command::Requests(filter))
}

pub(super) fn parse_show_request(args: &[String]) -> Result<Command, ()> {
    let mut id = None;
    let mut run = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if let Some((flag, value)) = take_flag(args, &mut index, arg)? {
            if flag == "--run" {
                run = Some(value);
            } else {
                return Err(());
            }
        } else if arg.starts_with('-') || id.is_some() {
            return Err(());
        } else {
            id = Some(arg.clone());
        }
        index += 1;
    }
    Ok(Command::ShowRequest {
        id: id.ok_or(())?,
        run,
    })
}

pub(super) fn parse_answer_request(args: &[String]) -> Result<Command, ()> {
    let mut run = None;
    let mut group_id = None;
    let mut request_id = None;
    let mut submission_id = None;
    let mut answers = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let Some((flag, value)) = take_flag(args, &mut index, arg)? else {
            return Err(());
        };
        match flag {
            "--run" => run = Some(value),
            "--group-id" => group_id = Some(value),
            "--request-id" => request_id = Some(value),
            "--submission-id" => submission_id = Some(value),
            "--answers" => answers = Some(json_value(&value)?),
            _ => return Err(()),
        }
        index += 1;
    }
    let answers = answers.ok_or(())?;
    if !answers.is_object() || group_id.is_some() == request_id.is_some() {
        return Err(());
    }
    Ok(Command::AnswerRequest {
        run,
        group_id,
        request_id,
        submission_id: submission_id.ok_or(())?,
        answers,
    })
}

fn take_action(value: &str) -> Result<String, ()> {
    match value {
        "retry" | "fail" | "success" => Ok(value.to_string()),
        _ => Err(()),
    }
}

pub(super) fn parse_logs(args: &[String]) -> Result<Command, ()> {
    if args == ["clear"] {
        return Ok(Command::LogsClear);
    }
    let mut lines = None;
    let mut level = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--lines" {
            lines = Some(lines_arg(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--lines=") {
            lines = Some(lines_arg(value)?);
        } else if arg == "--level" {
            level = Some(level_arg(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--level=") {
            level = Some(level_arg(value)?);
        } else {
            return Err(());
        }
        index += 1;
    }
    Ok(Command::Logs { lines, level })
}

pub(super) fn parse_clear(args: &[String]) -> Result<Command, ()> {
    let mut flow = None;
    let mut include_active = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--flow" {
            flow = Some(non_empty(take_value(args, &mut index)?)?);
        } else if let Some(value) = arg.strip_prefix("--flow=") {
            flow = Some(non_empty(value)?);
        } else if arg == "--include-active" {
            include_active = true;
        } else {
            return Err(());
        }
        index += 1;
    }
    Ok(Command::Clear {
        flow,
        include_active,
    })
}

pub(super) fn parse_validate(args: &[String]) -> Result<Command, ()> {
    let mut path = None;
    let mut json = false;
    for arg in args {
        if arg == "--json" {
            json = true;
        } else if path.is_none() && (arg == "-" || (!arg.is_empty() && !arg.starts_with('-'))) {
            path = Some(arg.clone());
        } else {
            return Err(());
        }
    }
    Ok(Command::Validate {
        path: path.ok_or(())?,
        json,
    })
}

fn non_empty(value: &str) -> Result<String, ()> {
    if value.is_empty() {
        Err(())
    } else {
        Ok(value.to_string())
    }
}

fn limit_arg(value: &str) -> Result<usize, ()> {
    value
        .parse::<usize>()
        .ok()
        .filter(|limit| (1..=1000).contains(limit))
        .ok_or(())
}

fn lines_arg(value: &str) -> Result<usize, ()> {
    value
        .parse::<usize>()
        .ok()
        .filter(|lines| *lines <= 2000)
        .ok_or(())
}

fn level_arg(value: &str) -> Result<Level, ()> {
    match value {
        "error" => Ok(Level::Error),
        "warn" => Ok(Level::Warn),
        "info" => Ok(Level::Info),
        "debug" => Ok(Level::Debug),
        "trace" => Ok(Level::Trace),
        _ => Err(()),
    }
}
