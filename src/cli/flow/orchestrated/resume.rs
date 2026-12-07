//! flow resume：从已终态 run 的 journal 重跑下游（#518/#693）。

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
