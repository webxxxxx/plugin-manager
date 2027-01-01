//! `flow` 各子命令：v4 控制面的 CLI 前端（P4，#726）。
//!
//! 一个子命令对应一个 `flow.*` 控制方法：CLI 只解析参数、渲染回复，规则都在
//! daemon 里。`validate` 是唯一不依赖 daemon 的动词：它在本地按当前部署档
//! 校验 `flow/2.0` 文档并编译 Plan。

use std::io::Read;

use serde_json::{json, Value};

use crate::cli::client::{self, EXIT_OK, EXIT_SERVICE_ERROR, EXIT_USAGE};
use crate::cli::svc::explain_unreachable;
use crate::platform::config::Config;
use crate::platform::log::Level;
use crate::wire::control::channel;

mod args;
mod validate;

use self::args::*;
use self::validate::validate;

#[derive(Debug, Default, PartialEq, Eq)]
struct RequestFilter {
    run: Option<String>,
    flow: Option<String>,
    kind: Option<String>,
    provider: Option<String>,
    status: Option<String>,
    deadline: Option<Value>,
    work_unit_id: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    List,
    ShowDef {
        id: String,
    },
    Upsert {
        path: String,
        if_match: Option<String>,
    },
    /// 原地改名：内容随 id 一起搬，旧定义在新定义写成功后删除。
    Rename {
        from: String,
        to: String,
        if_match: Option<String>,
    },
    Delete {
        id: String,
    },
    Runs {
        flow: Option<String>,
        limit: Option<usize>,
    },
    Run {
        flow: String,
        version: Option<String>,
        bindings: Vec<(String, String)>,
        input: Option<Value>,
        params: Option<Value>,
    },
    ShowRun {
        run: String,
    },
    Cancel {
        run: String,
        reason: Option<String>,
    },
    Pause {
        run: String,
    },
    Continue {
        run: String,
    },
    /// 压缩 `paused(journal_limit)` 的 journal 并继续（#800）。
    Compact {
        run: String,
    },
    Submit {
        run: String,
        wait_id: String,
        values: Value,
    },
    Approve {
        run: String,
        wait_id: String,
    },
    Signal {
        run: String,
        wait_id: String,
        payload: Option<Value>,
    },
    Recover {
        run: String,
        node: String,
        action: String,
        output: Option<Value>,
        note: Option<String>,
    },
    Requests(RequestFilter),
    ShowRequest {
        id: String,
        run: Option<String>,
    },
    AnswerRequest {
        run: Option<String>,
        group_id: Option<String>,
        request_id: Option<String>,
        submission_id: String,
        answers: Value,
    },
    Logs {
        lines: Option<usize>,
        level: Option<Level>,
    },
    LogsClear,
    Clear {
        flow: Option<String>,
        include_active: bool,
    },
    Validate {
        path: String,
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
        Command::ShowDef { id } => show_def(&config, &id),
        Command::Upsert { path, if_match } => upsert(&config, &path, if_match.as_deref()),
        Command::Rename { from, to, if_match } => rename(&config, &from, &to, if_match.as_deref()),
        Command::Delete { id } => delete(&config, &id),
        Command::Runs { flow, limit } => runs(&config, flow.as_deref(), limit),
        Command::Run {
            flow,
            version,
            bindings,
            input,
            params,
        } => run_flow(&config, &flow, version, &bindings, input, params),
        Command::ShowRun { run } => show_run(&config, &run),
        Command::Cancel { run, reason } => cancel(&config, &run, reason),
        Command::Pause { run } => pause(&config, &run),
        Command::Continue { run } => continue_run(&config, &run),
        Command::Compact { run } => compact(&config, &run),
        Command::Submit {
            run,
            wait_id,
            values,
        } => submit(&config, &run, &wait_id, values),
        Command::Approve { run, wait_id } => approve(&config, &run, &wait_id),
        Command::Signal {
            run,
            wait_id,
            payload,
        } => signal(&config, &run, &wait_id, payload),
        Command::Recover {
            run,
            node,
            action,
            output,
            note,
        } => recover(&config, &run, &node, &action, output, note),
        Command::Requests(filter) => requests(&config, &filter),
        Command::ShowRequest { id, run } => show_request(&config, &id, run.as_deref()),
        Command::AnswerRequest {
            run,
            group_id,
            request_id,
            submission_id,
            answers,
        } => answer_request(
            &config,
            run.as_deref(),
            group_id.as_deref(),
            request_id.as_deref(),
            &submission_id,
            answers,
        ),
        Command::Logs { lines, level } => logs(&config, lines, level),
        Command::LogsClear => logs_clear(&config),
        Command::Clear {
            flow,
            include_active,
        } => clear(&config, flow.as_deref(), include_active),
        Command::Validate { path, json } => validate(&config, &path, json),
    }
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

/// 控制动作答复 `{run_id, accepted}`；打印一行确认。
fn accepted(config: &Config, method: &str, params: Value, verb: &str) -> i32 {
    match request(config, method, params) {
        Ok(result) => {
            println!("{verb} {}", text(&result, "run_id"));
            EXIT_OK
        }
        Err(code) => code,
    }
}

fn list(config: &Config) -> i32 {
    let result = match request(config, "flow.defs", json!({})) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let Some(flows) = result.as_array() else {
        eprintln!("flow: the daemon returned no flow list");
        return EXIT_SERVICE_ERROR;
    };
    if flows.is_empty() {
        println!("no flows");
        return EXIT_OK;
    }
    println!("ID\tVERSION\tVALID\tTRIGGERS\tARMED\tREVISION");
    for flow in flows {
        let triggers = flow
            .get("triggers")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|trigger| format!("{}:{}", text(trigger, "id"), text(trigger, "kind")))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| "-".into());
        let valid = if flow.get("valid").and_then(Value::as_bool) == Some(true) {
            "yes"
        } else {
            "no"
        };
        let armed = if flow.get("armed").and_then(Value::as_bool) == Some(true) {
            "yes"
        } else {
            "no"
        };
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}",
            text(flow, "id"),
            text(flow, "version"),
            valid,
            triggers,
            armed,
            text(flow, "revision"),
        );
    }
    EXIT_OK
}

fn show_def(config: &Config, id: &str) -> i32 {
    let result = match request(config, "flow.def", json!({ "id": id })) {
        Ok(result) => result,
        Err(code) => return code,
    };
    print_json(&result, "definition")
}

fn upsert(config: &Config, path: &str, if_match: Option<&str>) -> i32 {
    let definition = match read_definition(path) {
        Ok(definition) => definition,
        Err(code) => return code,
    };
    let Some(id) = definition.get("id").and_then(Value::as_str) else {
        eprintln!("flow: the definition must carry a string id");
        return EXIT_USAGE;
    };
    let mut params = json!({ "id": id, "definition": definition });
    if let Some(if_match) = if_match {
        params["revision"] = json!(if_match);
    }
    match request(config, "flow.def.put", params) {
        Ok(result) => {
            println!("{} {}", text(&result, "id"), text(&result, "revision"));
            EXIT_OK
        }
        Err(code) => code,
    }
}

fn rename(config: &Config, from: &str, to: &str, if_match: Option<&str>) -> i32 {
    let mut params = json!({ "from": from, "to": to });
    if let Some(if_match) = if_match {
        params["revision"] = json!(if_match);
    }
    match request(config, "flow.def.rename", params) {
        Ok(result) => {
            println!(
                "renamed {} -> {} {}",
                from,
                text(&result, "id"),
                text(&result, "revision")
            );
            EXIT_OK
        }
        Err(code) => code,
    }
}

fn delete(config: &Config, id: &str) -> i32 {
    match request(config, "flow.def.delete", json!({ "id": id })) {
        Ok(_) => {
            println!("deleted {id}");
            EXIT_OK
        }
        Err(code) => code,
    }
}

fn runs(config: &Config, flow: Option<&str>, limit: Option<usize>) -> i32 {
    let mut params = json!({});
    if let Some(flow) = flow {
        params["flow"] = json!(flow);
    }
    if let Some(limit) = limit {
        params["limit"] = json!(limit);
    }
    let result = match request(config, "flow.runs.list", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let Some(runs) = result.as_array() else {
        eprintln!("flow: the daemon returned no run list");
        return EXIT_SERVICE_ERROR;
    };
    if runs.is_empty() {
        println!("no flow runs");
        return EXIT_OK;
    }
    println!("RUN\tFLOW\tSTATUS\tPAUSE\tQUEUED");
    for run in runs {
        let pause = run
            .get("pause_reason")
            .and_then(Value::as_str)
            .unwrap_or("-");
        println!(
            "{}\t{}\t{}\t{}\t{}",
            text(run, "run_id"),
            text(run, "flow"),
            text(run, "status"),
            pause,
            text(run, "queued_at"),
        );
    }
    EXIT_OK
}

fn run_flow(
    config: &Config,
    flow: &str,
    version: Option<String>,
    bindings: &[(String, String)],
    input: Option<Value>,
    params: Option<Value>,
) -> i32 {
    let mut bound = serde_json::Map::new();
    for (uses, provider) in bindings {
        bound.insert(uses.clone(), json!({ "provider": provider }));
    }
    let mut request_params = json!({ "flow": flow, "bindings": Value::Object(bound) });
    if let Some(version) = version {
        request_params["version"] = json!(version);
    }
    if let Some(input) = input {
        request_params["input"] = input;
    }
    if let Some(params) = params {
        request_params["params"] = params;
    }
    match request(config, "flow.runs.start", request_params) {
        Ok(result) => {
            println!("{}", text(&result, "run_id"));
            EXIT_OK
        }
        Err(code) => code,
    }
}

fn show_run(config: &Config, run: &str) -> i32 {
    let result = match request(config, "flow.runs.get", json!({ "id": run })) {
        Ok(result) => result,
        Err(code) => return code,
    };
    print_json(&result, "run record")
}

fn cancel(config: &Config, run: &str, reason: Option<String>) -> i32 {
    let mut params = json!({ "id": run });
    if let Some(reason) = reason {
        params["reason"] = json!(reason);
    }
    accepted(config, "flow.runs.cancel", params, "cancelled")
}

fn pause(config: &Config, run: &str) -> i32 {
    accepted(config, "flow.runs.pause", json!({ "id": run }), "paused")
}

fn continue_run(config: &Config, run: &str) -> i32 {
    accepted(
        config,
        "flow.runs.continue",
        json!({ "id": run }),
        "continued",
    )
}

/// `paused(journal_limit)` 的恢复入口：压缩 journal 后由 worker 继续。
fn compact(config: &Config, run: &str) -> i32 {
    accepted(
        config,
        "flow.runs.compact",
        json!({ "id": run }),
        "compacted",
    )
}

fn submit(config: &Config, run: &str, wait_id: &str, values: Value) -> i32 {
    accepted(
        config,
        "flow.runs.submit",
        json!({ "id": run, "wait_id": wait_id, "values": values }),
        "submitted",
    )
}

fn approve(config: &Config, run: &str, wait_id: &str) -> i32 {
    accepted(
        config,
        "flow.runs.approve",
        json!({ "id": run, "wait_id": wait_id }),
        "approved",
    )
}

fn signal(config: &Config, run: &str, wait_id: &str, payload: Option<Value>) -> i32 {
    let mut params = json!({ "id": run, "wait_id": wait_id });
    if let Some(payload) = payload {
        params["payload"] = payload;
    }
    accepted(config, "flow.runs.signal", params, "signalled")
}

fn recover(
    config: &Config,
    run: &str,
    node: &str,
    action: &str,
    output: Option<Value>,
    note: Option<String>,
) -> i32 {
    let mut params = json!({ "id": run, "node": node, "action": action });
    if let Some(output) = output {
        params["output"] = output;
    }
    if let Some(note) = note {
        params["note"] = json!(note);
    }
    accepted(config, "flow.runs.recover", params, "recovered")
}

fn requests(config: &Config, filter: &RequestFilter) -> i32 {
    let mut params = serde_json::Map::new();
    for (key, value) in [
        ("run", &filter.run),
        ("flow", &filter.flow),
        ("kind", &filter.kind),
        ("provider", &filter.provider),
        ("status", &filter.status),
        ("work_unit_id", &filter.work_unit_id),
        ("cursor", &filter.cursor),
    ] {
        if let Some(value) = value {
            params.insert(key.to_string(), json!(value));
        }
    }
    if let Some(deadline) = &filter.deadline {
        params.insert("deadline".to_string(), deadline.clone());
    }
    if let Some(limit) = filter.limit {
        params.insert("limit".to_string(), json!(limit));
    }
    let result = match request(config, "flow.requests.list", Value::Object(params)) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let Some(requests) = result.get("requests").and_then(Value::as_array) else {
        eprintln!("flow: the daemon returned no request list");
        return EXIT_SERVICE_ERROR;
    };
    if requests.is_empty() {
        println!("no flow requests");
    } else {
        println!("ID\tGROUP\tRUN\tFLOW\tKIND\tSTATUS\tPROVIDER\tWORK_UNIT\tDEADLINE");
        for item in requests {
            let deadline = item
                .get("deadline_ms")
                .and_then(Value::as_u64)
                .map(|value| value.to_string())
                .unwrap_or_else(|| "-".to_string());
            println!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                text(item, "id"),
                text(item, "group_id"),
                text(item, "run_id"),
                text(item, "flow"),
                text(item, "kind"),
                text(item, "status"),
                text(item, "provider"),
                text(item, "work_unit_id"),
                deadline,
            );
        }
    }
    if let Some(next) = result.get("next").and_then(Value::as_str) {
        println!("next\t{next}");
    }
    EXIT_OK
}

fn show_request(config: &Config, id: &str, run: Option<&str>) -> i32 {
    let mut params = json!({ "id": id });
    if let Some(run) = run {
        params["run"] = json!(run);
    }
    match request(config, "flow.requests.get", params) {
        Ok(result) => print_json(&result, "request"),
        Err(code) => code,
    }
}

fn answer_request(
    config: &Config,
    run: Option<&str>,
    group_id: Option<&str>,
    request_id: Option<&str>,
    submission_id: &str,
    answers: Value,
) -> i32 {
    let mut params = json!({
        "submission_id": submission_id,
        "answers": answers,
    });
    if let Some(run) = run {
        params["run"] = json!(run);
    }
    if let Some(group_id) = group_id {
        params["group_id"] = json!(group_id);
    }
    if let Some(request_id) = request_id {
        params["request_id"] = json!(request_id);
    }
    match request(config, "flow.requests.answer", params) {
        Ok(result) => {
            println!(
                "answered {} {} {}",
                text(&result, "run_id"),
                text(&result, "group_id"),
                text(&result, "submission_id")
            );
            EXIT_OK
        }
        Err(code) => code,
    }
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

fn logs_clear(config: &Config) -> i32 {
    match request(config, "flow.logs.clear", json!({})) {
        Ok(result) => {
            println!(
                "cleared {} ({} files)",
                text(&result, "cleared"),
                number(&result, "files")
            );
            EXIT_OK
        }
        Err(code) => code,
    }
}

fn clear(config: &Config, flow: Option<&str>, include_active: bool) -> i32 {
    let mut params = json!({ "include_active": include_active });
    if let Some(flow) = flow {
        params["flow"] = json!(flow);
    }
    let result = match request(config, "flow.runs.clear", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    let deleted = result
        .get("deleted")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    let skipped = result
        .get("skipped")
        .and_then(Value::as_array)
        .map(Vec::len)
        .unwrap_or(0);
    println!("deleted {deleted} run(s), skipped {skipped}");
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

fn print_json(value: &Value, what: &str) -> i32 {
    match serde_json::to_string_pretty(value) {
        Ok(rendered) => {
            println!("{rendered}");
            EXIT_OK
        }
        Err(error) => {
            eprintln!("flow: cannot encode the {what}: {error}");
            EXIT_SERVICE_ERROR
        }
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

fn number(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn usage() {
    eprintln!(
        "usage: flow <command>\n\
         \n\
         commands:\n\
         \x20 validate <file> [--json]        本地校验 flow/2.0 文档并编译 Plan（不连 daemon）\n\
         \x20 list                             列出 flows 目录的定义\n\
         \x20 show <id>                        显示一份定义与版本令牌\n\
         \x20 upsert <file> [--if-match TOKEN] 校验后原子替换定义\n\
         \x20 rename <from> <to> [--if-match TOKEN]\n\
         \x20                                  原地改名：旧定义在新定义写成功后删除\n\
         \x20 delete <id>                      删除一份定义\n\
         \x20 runs [--flow ID] [--limit N]     列出最近的 run\n\
         \x20 run <id> [--binding uses=provider...] [--input JSON] [--params JSON] [--version V]\n\
         \x20                                  起一条 run（文档没有外部调用时 bindings 可为空）\n\
         \x20 show-run <run>                   显示一条 run 记录\n\
         \x20 cancel <run> [--reason TEXT]     取消一条 run\n\
         \x20 pause <run>                      暂停一条 running 的 run\n\
         \x20 continue <run>                   继续操作员暂停的 run\n\
         \x20 compact <run>                    压缩 journal_limit 暂停的 run 并继续\n\
         \x20 submit <run> <wait_id> --values JSON\n\
         \x20                                  向等待中的人工节点提交表单值\n\
         \x20 approve <run> <wait_id>          批准一个人工闸门\n\
         \x20 signal <run> <wait_id> [--payload JSON]\n\
         \x20                                  向等待中的节点投递信号\n\
         \x20 recover <run> <node> --action retry|fail|success [--output JSON] [--note TEXT]\n\
         \x20 requests [--run ID] [--flow ID] [--kind KIND] [--provider ID] [--status STATUS]\n\
         \x20          [--deadline N|true|false] [--work-unit-id ID] [--cursor CURSOR] [--limit N]\n\
         \x20                                  列出 durable activity 的 Request 待办（operator 全局）\n\
         \x20 show-request <id> [--run RUN]    显示一条 Request\n\
         \x20 answer (--group-id ID | --request-id ID) --submission-id ID --answers JSON [--run RUN]\n\
         \x20                                  回答一个 RequestGroup（整组原子提交）\n\
         \x20 logs [--lines N] [--level L]     查看 flows.log\n\
         \x20 logs clear                       清空 flows.log\n\
         \x20 clear [--flow ID] [--include-active]
                                             清空 run 的运行数据（默认只清已结束）\n\
         \n\
         详见 docs/flow-semantics.md"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn parses_the_v4_subcommands() {
        assert_eq!(parse(&args(&["list"])).expect("list"), Command::List);
        assert_eq!(
            parse(&args(&["show", "digest"])).expect("show"),
            Command::ShowDef {
                id: "digest".into()
            }
        );
        assert_eq!(
            parse(&args(&["rename", "old", "new", "--if-match", "sha256:abc"])).expect("rename"),
            Command::Rename {
                from: "old".into(),
                to: "new".into(),
                if_match: Some("sha256:abc".into())
            }
        );
        assert_eq!(
            parse(&args(&["rename", "old", "new"])).expect("rename without a token"),
            Command::Rename {
                from: "old".into(),
                to: "new".into(),
                if_match: None
            }
        );
        assert_eq!(parse(&args(&["rename", "only-one"])), Err(()));
        assert_eq!(
            parse(&args(&["rename", "a", "b", "c"])),
            Err(()),
            "a third id is a usage error"
        );
        assert_eq!(
            parse(&args(&["upsert", "flow.json", "--if-match", "sha256:abc"])).expect("upsert"),
            Command::Upsert {
                path: "flow.json".into(),
                if_match: Some("sha256:abc".into())
            }
        );
        assert_eq!(
            parse(&args(&["delete", "digest"])).expect("delete"),
            Command::Delete {
                id: "digest".into()
            }
        );
        assert_eq!(
            parse(&args(&["runs", "--flow", "digest", "--limit", "5"])).expect("runs"),
            Command::Runs {
                flow: Some("digest".into()),
                limit: Some(5)
            }
        );
        assert_eq!(
            parse(&args(&[
                "run",
                "digest",
                "--binding",
                "svc.version@1=svc",
                "--binding=other.echo@0=plug",
                "--input",
                "{\"a\":1}",
                "--params={\"b\":2}",
                "--version",
                "1.2.0",
            ]))
            .expect("run"),
            Command::Run {
                flow: "digest".into(),
                version: Some("1.2.0".into()),
                bindings: vec![
                    ("svc.version@1".into(), "svc".into()),
                    ("other.echo@0".into(), "plug".into()),
                ],
                input: Some(json!({"a": 1})),
                params: Some(json!({"b": 2})),
            }
        );
        // 文档没有外部调用时允许零个 `--binding`（ADR-0065 §6）。
        assert_eq!(
            parse(&args(&["run", "digest"])).expect("empty bindings"),
            Command::Run {
                flow: "digest".into(),
                version: None,
                bindings: Vec::new(),
                input: None,
                params: None,
            }
        );
        assert_eq!(
            parse(&args(&["show-run", "r-1"])).expect("show-run"),
            Command::ShowRun { run: "r-1".into() }
        );
        assert_eq!(
            parse(&args(&["cancel", "r-1", "--reason", "ops"])).expect("cancel"),
            Command::Cancel {
                run: "r-1".into(),
                reason: Some("ops".into())
            }
        );
        assert_eq!(
            parse(&args(&["pause", "r-1"])).expect("pause"),
            Command::Pause { run: "r-1".into() }
        );
        assert_eq!(
            parse(&args(&["continue", "r-1"])).expect("continue"),
            Command::Continue { run: "r-1".into() }
        );
        assert_eq!(
            parse(&args(&["compact", "r-1"])).expect("compact"),
            Command::Compact { run: "r-1".into() }
        );
        assert_eq!(
            parse(&args(&[
                "submit",
                "r-1",
                "w-1",
                "--values",
                "{\"ok\":true}"
            ]))
            .expect("submit"),
            Command::Submit {
                run: "r-1".into(),
                wait_id: "w-1".into(),
                values: json!({"ok": true})
            }
        );
        assert_eq!(
            parse(&args(&["approve", "r-1", "w-1"])).expect("approve"),
            Command::Approve {
                run: "r-1".into(),
                wait_id: "w-1".into()
            }
        );
        assert_eq!(
            parse(&args(&["signal", "r-1", "w-1", "--payload", "{\"x\":1}"])).expect("signal"),
            Command::Signal {
                run: "r-1".into(),
                wait_id: "w-1".into(),
                payload: Some(json!({"x": 1}))
            }
        );
        assert_eq!(
            parse(&args(&[
                "recover", "r-1", "call", "--action", "success", "--output", "null", "--note",
                "checked",
            ]))
            .expect("recover"),
            Command::Recover {
                run: "r-1".into(),
                node: "call".into(),
                action: "success".into(),
                output: Some(Value::Null),
                note: Some("checked".into())
            }
        );
        assert_eq!(
            parse(&args(&["requests"])).expect("requests"),
            Command::Requests(RequestFilter::default())
        );
        assert_eq!(
            parse(&args(&[
                "requests",
                "--run",
                "r-1",
                "--flow",
                "digest",
                "--kind",
                "question",
                "--provider",
                "agent",
                "--status",
                "pending",
                "--deadline",
                "true",
                "--work-unit-id",
                "w-1",
                "--cursor",
                "cur-1",
                "--limit",
                "5",
            ]))
            .expect("requests filters"),
            Command::Requests(RequestFilter {
                run: Some("r-1".into()),
                flow: Some("digest".into()),
                kind: Some("question".into()),
                provider: Some("agent".into()),
                status: Some("pending".into()),
                deadline: Some(json!(true)),
                work_unit_id: Some("w-1".into()),
                cursor: Some("cur-1".into()),
                limit: Some(5),
            })
        );
        assert_eq!(
            parse(&args(&["show-request", "q-1", "--run", "r-1"])).expect("show-request"),
            Command::ShowRequest {
                id: "q-1".into(),
                run: Some("r-1".into()),
            }
        );
        assert_eq!(
            parse(&args(&[
                "answer",
                "--group-id",
                "g-1",
                "--submission-id",
                "sub-1",
                "--answers",
                "{\"q-1\":true}",
                "--run",
                "r-1",
            ]))
            .expect("answer group"),
            Command::AnswerRequest {
                run: Some("r-1".into()),
                group_id: Some("g-1".into()),
                request_id: None,
                submission_id: "sub-1".into(),
                answers: json!({"q-1": true}),
            }
        );
        assert_eq!(
            parse(&args(&[
                "answer",
                "--request-id=q-1",
                "--submission-id=sub-1",
                "--answers={\"q-1\":true}",
            ]))
            .expect("answer request"),
            Command::AnswerRequest {
                run: None,
                group_id: None,
                request_id: Some("q-1".into()),
                submission_id: "sub-1".into(),
                answers: json!({"q-1": true}),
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
            parse(&args(&["logs", "clear"])).expect("logs clear"),
            Command::LogsClear
        );
        assert_eq!(
            parse(&args(&["clear"])).expect("clear"),
            Command::Clear {
                flow: None,
                include_active: false
            }
        );
        assert_eq!(
            parse(&args(&["clear", "--flow", "digest"])).expect("clear one flow"),
            Command::Clear {
                flow: Some("digest".into()),
                include_active: false
            }
        );
        assert_eq!(
            parse(&args(&["clear", "--include-active"])).expect("clear active"),
            Command::Clear {
                flow: None,
                include_active: true
            }
        );
        assert_eq!(
            parse(&args(&["validate", "-", "--json"])).expect("validate"),
            Command::Validate {
                path: "-".into(),
                json: true
            }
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
            vec!["upsert"],
            vec!["delete"],
            vec!["runs", "--limit", "0"],
            vec!["runs", "--limit", "1001"],
            vec!["run", "digest", "--binding", "no-uses"],
            vec!["submit", "r-1", "w-1"],
            vec!["signal", "r-1", "w-1", "--payload", "oops"],
            vec!["recover", "r-1", "call", "--action", "maybe"],
            vec![
                "recover", "r-1", "call", "--action", "retry", "--output", "oops",
            ],
            vec!["requests", "extra"],
            vec!["requests", "--limit", "0"],
            vec!["requests", "--deadline", "tomorrow"],
            vec!["show-request"],
            vec!["show-request", "q-1", "--run"],
            vec!["answer", "--submission-id", "s", "--answers", "{}"],
            vec![
                "answer",
                "--group-id",
                "g",
                "--request-id",
                "q",
                "--submission-id",
                "s",
                "--answers",
                "{}",
            ],
            vec!["answer", "--group-id", "g", "--answers", "{}"],
            vec![
                "answer",
                "--group-id",
                "g",
                "--submission-id",
                "s",
                "--answers",
                "[]",
            ],
            vec!["logs", "--lines", "2001"],
            vec!["logs", "--level", "loud"],
            vec!["validate", "a", "b"],
        ] {
            assert!(parse(&args(&values)).is_err(), "{values:?}");
        }
    }
}
