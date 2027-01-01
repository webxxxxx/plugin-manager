//! 真实 daemon 上的 durable activity 验收：新旧流程并存、parked 投影与 parked 取消。

#![cfg(feature = "flow")]

use super::support::view_output;
use super::*;
use std::path::Path;
use std::process::Command;

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json body")
}

fn put_definition(address: &str, id: &str, flow: &Value) -> Response {
    request(
        address,
        "PUT",
        &format!("/api/v1/flows/{id}/definition"),
        "application/json",
        &body(flow),
    )
}

fn start_run(address: &str, flow: &str, bindings: Value) -> String {
    let started = request(
        address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({"flow": flow, "bindings": bindings})),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    started.body["run_id"].as_str().expect("run id").to_string()
}

fn run_record(address: &str, run: &str) -> Value {
    request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body
}

fn wait_for_run(sandbox: &Sandbox, address: &str, run: &str, want: &str) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never reached {want}"),
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = run_record(address, run);
            last.borrow()["status"] == want
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
}

fn old_human_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "ask", "kind": "human", "form": {"schema": {
                    "type": "object",
                    "required": ["ok"],
                    "additionalProperties": false,
                    "properties": {"ok": {"type": "boolean"}}
                }}},
                {"id": "done", "kind": "value", "out": {"ok": {"$from": "/nodes/ask/out/ok"}}}
            ],
            "edges": [{"from": "ask", "to": "done"}]
        }
    })
}

fn activity_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "act", "kind": "activity", "uses": "services@0"}],
            "edges": []
        }
    })
}

fn request_ids(body: &Value) -> Vec<&str> {
    body["requests"]
        .as_array()
        .expect("requests array")
        .iter()
        .map(|row| row["id"].as_str().expect("request id"))
        .collect()
}

#[test]
fn old_and_durable_activity_flows_coexist_on_a_real_daemon() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon_with_env("127.0.0.1:0", &[("SVCD_FLOW_MAX_RUNS", "1")]);
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "old-human", &old_human_flow("old-human")).status,
        200
    );
    assert_eq!(
        put_definition(&address, "new-activity", &activity_flow("new-activity")).status,
        200
    );
    let activity = start_run(
        &address,
        "new-activity",
        json!({"services@0": {"provider": "svcd"}}),
    );
    let parked = wait_for_run(&sandbox, &address, &activity, "parked");
    assert_eq!(parked["nodes"]["act"]["state"], json!("started"));
    assert!(parked["pause_reason"].as_str().is_none());
    assert!(parked["wait_id"].as_str().is_none());
    let definition = request(
        &address,
        "GET",
        &format!("/api/v1/runs/{activity}/definition"),
        "",
        b"",
    );
    assert_eq!(definition.status, 200, "{}", definition.body);
    assert_eq!(
        definition.body["definition"]["graph"]["nodes"][0]["kind"],
        json!("activity")
    );

    // flow_max_runs=1：parked 不占名额，所以旧 human flow 仍能起跑并完成。
    let old = start_run(&address, "old-human", json!({}));
    let old_paused = wait_for_run(&sandbox, &address, &old, "paused");
    let wait_id = old_paused["wait_id"].as_str().expect("wait_id").to_string();
    let submitted = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{old}/submit"),
        "application/json",
        &body(&json!({"wait_id": wait_id, "values": {"ok": true}})),
    );
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    let old_done = wait_for_run(&sandbox, &address, &old, "succeeded");
    assert_eq!(view_output(&old_done), json!({"ok": true}));
    assert_eq!(run_record(&address, &activity)["status"], json!("parked"));

    let cancelled = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{activity}/cancel?reason=acceptance"),
        "",
        b"",
    );
    assert_eq!(cancelled.status, 202, "{}", cancelled.body);
    let done = wait_for_run(&sandbox, &address, &activity, "cancelled");
    assert_eq!(done["nodes"]["act"]["state"], json!("cancelled"));
    let again = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{activity}/cancel?reason=again"),
        "",
        b"",
    );
    assert_eq!(again.status, 202, "{}", again.body);
    assert_eq!(
        run_record(&address, &activity)["status"],
        json!("cancelled")
    );
    assert_eq!(run_record(&address, &old)["status"], json!("succeeded"));
}

/// operator 的 HTTP/CLI 投影在真实 daemon 上到达同一组 Request 控制方法：
/// 带过滤的空列表、400/404 错误与 CLI 参数接线。成功路径由夹具测试覆盖。
#[test]
fn operator_request_http_and_cli_entry_points_are_live() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let listing = request(
        &address,
        "GET",
        "/api/v1/flow/requests?run=r-1&flow=demo&kind=question&provider=agent&status=pending&deadline=false&work_unit_id=w-1&limit=5",
        "",
        b"",
    );
    assert_eq!(listing.status, 200, "{}", listing.body);
    assert_eq!(listing.body["requests"], json!([]));
    assert!(listing.body.get("next").is_none(), "{}", listing.body);

    let bad_deadline = request(
        &address,
        "GET",
        "/api/v1/flow/requests?deadline=tomorrow",
        "",
        b"",
    );
    assert_eq!(bad_deadline.status, 400, "{}", bad_deadline.body);
    assert!(
        bad_deadline.body.to_string().contains("deadline"),
        "{}",
        bad_deadline.body
    );
    let missing = request(
        &address,
        "GET",
        "/api/v1/flow/requests/q-1?run=r-1",
        "",
        b"",
    );
    assert_eq!(missing.status, 404, "{}", missing.body);
    let bad_answer = request(
        &address,
        "POST",
        "/api/v1/flow/requests/answer",
        "application/json",
        &body(&json!({"group_id": "g-1", "submission_id": "sub-1"})),
    );
    assert_eq!(bad_answer.status, 400, "{}", bad_answer.body);
    assert!(
        bad_answer.body.to_string().contains("answers"),
        "{}",
        bad_answer.body
    );
    let absent = request(
        &address,
        "POST",
        "/api/v1/flow/requests/answer",
        "application/json",
        &body(&json!({
            "group_id": "g-1",
            "submission_id": "sub-1",
            "answers": {}
        })),
    );
    assert_eq!(absent.status, 404, "{}", absent.body);

    let flow = sandbox
        .root
        .join(if cfg!(windows) { "flow.exe" } else { "flow" });
    super::support::install_multicall(Path::new(env!("CARGO_BIN_EXE_svcd")), &[&flow]);
    let run_flow = |args: &[&str]| {
        let mut command = Command::new(&flow);
        command.args(args);
        sandbox.env(&mut command);
        command.output().expect("run flow cli")
    };
    let output = run_flow(&["requests"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "no flow requests\n"
    );
    let filtered = run_flow(&[
        "requests",
        "--run",
        "r-1",
        "--flow",
        "demo",
        "--kind",
        "question",
        "--provider",
        "agent",
        "--status",
        "pending",
        "--deadline",
        "false",
        "--work-unit-id",
        "w-1",
        "--limit",
        "5",
    ]);
    assert_eq!(
        filtered.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&filtered.stderr)
    );
    let bad_cursor = run_flow(&["requests", "--cursor", "not-a-cursor"]);
    assert_eq!(bad_cursor.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&bad_cursor.stderr).contains("invalid request cursor"),
        "{}",
        String::from_utf8_lossy(&bad_cursor.stderr)
    );
    let missing = run_flow(&["show-request", "q-1", "--run", "r-1"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("没有 request q-1"),
        "{}",
        String::from_utf8_lossy(&missing.stderr)
    );
    let absent = run_flow(&[
        "answer",
        "--group-id",
        "g-1",
        "--submission-id",
        "sub-1",
        "--answers",
        "{}",
    ]);
    assert_eq!(absent.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&absent.stderr).contains("没有匹配的 RequestGroup"),
        "{}",
        String::from_utf8_lossy(&absent.stderr)
    );
    let usage = run_flow(&[
        "answer",
        "--group-id",
        "g-1",
        "--request-id",
        "q-1",
        "--submission-id",
        "sub-1",
        "--answers",
        "{}",
    ]);
    assert_eq!(usage.status.code(), Some(64));
}

/// 真实 journal 夹具上的 operator HTTP 入口：过滤、游标、get、整组原子
/// 回答、幂等重放、冲突/迟到拒绝。
#[test]
fn operator_request_http_lists_paginates_and_answers_a_real_journal() {
    let mut sandbox = Sandbox::new();
    install_request_fixture(&sandbox);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "Request 夹具一直没有出现",
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = request(&address, "GET", "/api/v1/flow/requests", "", b"").body;
            let body = last.borrow();
            request_ids(&body).len() == 4
        },
        || format!("last: {}", last.borrow()),
    );

    let first = request(&address, "GET", "/api/v1/flow/requests?limit=2", "", b"");
    assert_eq!(first.status, 200, "{}", first.body);
    assert_eq!(request_ids(&first.body), ["q-b1", "q-b2"]);
    let cursor = first.body["next"]
        .as_str()
        .expect("next cursor")
        .to_string();
    let second = request(
        &address,
        "GET",
        &format!("/api/v1/flow/requests?limit=2&cursor={cursor}"),
        "",
        b"",
    );
    assert_eq!(second.status, 200, "{}", second.body);
    assert_eq!(request_ids(&second.body), ["q-a1", "q-a2"]);
    assert!(second.body.get("next").is_none(), "{}", second.body);

    for (query, expected) in [
        ("flow=fixture-a", vec!["q-a1", "q-a2"]),
        ("flow=fixture-b", vec!["q-b1", "q-b2"]),
        ("deadline=true", vec!["q-b1", "q-b2"]),
        ("deadline=false", vec!["q-a1", "q-a2"]),
        ("kind=question", vec!["q-b1", "q-b2", "q-a1", "q-a2"]),
        ("status=pending", vec!["q-b1", "q-b2", "q-a1", "q-a2"]),
        ("status=resolved", vec![]),
        ("provider=worker-a", vec!["q-b1", "q-b2", "q-a1", "q-a2"]),
        ("provider=other", vec![]),
    ] {
        let filtered = request(
            &address,
            "GET",
            &format!("/api/v1/flow/requests?{query}"),
            "",
            b"",
        );
        assert_eq!(filtered.status, 200, "{query}: {}", filtered.body);
        assert_eq!(request_ids(&filtered.body), expected, "{query}");
    }
    let work_unit = second.body["requests"][0]["work_unit_id"]
        .as_str()
        .expect("work unit")
        .to_string();
    let by_unit = request(
        &address,
        "GET",
        &format!("/api/v1/flow/requests?work_unit_id={work_unit}"),
        "",
        b"",
    );
    assert_eq!(by_unit.status, 200, "{}", by_unit.body);
    assert_eq!(request_ids(&by_unit.body), ["q-a1", "q-a2"]);

    let run_a = second.body["requests"][0]["run_id"]
        .as_str()
        .expect("run id")
        .to_string();
    let got = request(
        &address,
        "GET",
        &format!("/api/v1/flow/requests/q-a1?run={run_a}"),
        "",
        b"",
    );
    assert_eq!(got.status, 200, "{}", got.body);
    assert_eq!(got.body["id"], "q-a1");
    assert_eq!(got.body["group_id"], "group-a");
    assert_eq!(got.body["status"], "pending");

    let incomplete = request(
        &address,
        "POST",
        "/api/v1/flow/requests/answer",
        "application/json",
        &body(&json!({
            "run": run_a,
            "group_id": "group-a",
            "submission_id": "sub-http-1",
            "answers": {"q-a1": "yes"}
        })),
    );
    assert_eq!(incomplete.status, 400, "{}", incomplete.body);
    assert!(
        incomplete.body.to_string().contains("invalid_input"),
        "{}",
        incomplete.body
    );
    let still = request(&address, "GET", "/api/v1/flow/requests/q-a1", "", b"");
    assert_eq!(still.body["status"], "pending");

    let answer = json!({
        "run": run_a,
        "group_id": "group-a",
        "submission_id": "sub-http-1",
        "answers": {"q-a1": "yes", "q-a2": "no"}
    });
    let answered = request(
        &address,
        "POST",
        "/api/v1/flow/requests/answer",
        "application/json",
        &body(&answer),
    );
    assert_eq!(answered.status, 202, "{}", answered.body);
    assert_eq!(answered.body["accepted"], true);
    assert_eq!(answered.body["group_id"], "group-a");
    assert_eq!(answered.body["submission_id"], "sub-http-1");
    assert!(answered.body["attempt_id"].as_str().is_some());
    let replay = request(
        &address,
        "POST",
        "/api/v1/flow/requests/answer",
        "application/json",
        &body(&answer),
    );
    assert_eq!(replay.status, 202, "{}", replay.body);
    assert_eq!(replay.body, answered.body, "相同 submission 幂等");

    let mut different = answer.clone();
    different["answers"] = json!({"q-a1": "no", "q-a2": "no"});
    let different = request(
        &address,
        "POST",
        "/api/v1/flow/requests/answer",
        "application/json",
        &body(&different),
    );
    assert_eq!(different.status, 409, "{}", different.body);
    assert!(
        different
            .body
            .to_string()
            .contains("submission_id 已用于不同的答案"),
        "{}",
        different.body
    );
    let mut late = answer.clone();
    late["submission_id"] = json!("sub-http-2");
    let late = request(
        &address,
        "POST",
        "/api/v1/flow/requests/answer",
        "application/json",
        &body(&late),
    );
    assert_eq!(late.status, 409, "{}", late.body);
    assert!(
        late.body
            .to_string()
            .contains("已由另一个 submission_id 解决"),
        "{}",
        late.body
    );

    let resolved = request(&address, "GET", "/api/v1/flow/requests/q-a1", "", b"");
    assert_eq!(resolved.status, 200, "{}", resolved.body);
    assert_eq!(resolved.body["status"], "resolved");
    assert_eq!(resolved.body["answer"], "yes");
    assert_eq!(resolved.body["group_state"], "resolved");
    let resolved_list = request(
        &address,
        "GET",
        "/api/v1/flow/requests?status=resolved",
        "",
        b"",
    );
    assert_eq!(request_ids(&resolved_list.body), ["q-a1", "q-a2"]);
    let pending_list = request(
        &address,
        "GET",
        "/api/v1/flow/requests?status=pending",
        "",
        b"",
    );
    assert_eq!(request_ids(&pending_list.body), ["q-b1", "q-b2"]);
}

/// 同一个真实 journal 夹具经 CLI 列表/分页/get/回答与幂等重放。
#[test]
fn operator_request_cli_lists_pages_and_answers_a_real_journal() {
    let mut sandbox = Sandbox::new();
    install_request_fixture(&sandbox);
    sandbox.start_daemon();
    let _address = sandbox.wait_for_http();
    let flow = sandbox
        .root
        .join(if cfg!(windows) { "flow.exe" } else { "flow" });
    super::support::install_multicall(Path::new(env!("CARGO_BIN_EXE_svcd")), &[&flow]);
    let run_flow = |args: &[&str]| {
        let mut command = Command::new(&flow);
        command.args(args);
        sandbox.env(&mut command);
        command.output().expect("run flow cli")
    };

    let first = run_flow(&["requests", "--limit", "2"]);
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let first_text = String::from_utf8_lossy(&first.stdout).to_string();
    assert!(first_text.contains("q-b1"), "{first_text}");
    assert!(first_text.contains("q-b2"), "{first_text}");
    assert!(!first_text.contains("q-a1"), "{first_text}");
    let cursor = first_text
        .lines()
        .find_map(|line| line.strip_prefix("next\t"))
        .expect("CLI 打印下一页游标")
        .to_string();
    let second = run_flow(&["requests", "--limit", "2", "--cursor", &cursor]);
    assert_eq!(
        second.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    let second_text = String::from_utf8_lossy(&second.stdout).to_string();
    assert!(second_text.contains("q-a1"), "{second_text}");
    assert!(second_text.contains("q-a2"), "{second_text}");
    assert!(!second_text.contains("next\t"), "{second_text}");

    let filtered = run_flow(&["requests", "--flow", "fixture-a"]);
    assert_eq!(filtered.status.code(), Some(0));
    let filtered_text = String::from_utf8_lossy(&filtered.stdout).to_string();
    assert!(filtered_text.contains("q-a1"), "{filtered_text}");
    assert!(filtered_text.contains("q-a2"), "{filtered_text}");
    assert!(!filtered_text.contains("q-b1"), "{filtered_text}");

    let shown = run_flow(&["show-request", "q-a1"]);
    assert_eq!(
        shown.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&shown.stderr)
    );
    let shown: Value = serde_json::from_slice(&shown.stdout).expect("request json");
    assert_eq!(shown["id"], "q-a1");
    assert_eq!(shown["group_id"], "group-a");

    let answer = [
        "answer",
        "--group-id",
        "group-b",
        "--submission-id",
        "sub-cli",
        "--answers",
        "{\"q-b1\":\"yes\",\"q-b2\":\"no\"}",
    ];
    let answered = run_flow(&answer);
    assert_eq!(
        answered.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&answered.stderr)
    );
    let answered_text = String::from_utf8_lossy(&answered.stdout).to_string();
    assert!(
        answered_text.starts_with("answered ") && answered_text.contains("group-b sub-cli"),
        "{answered_text}"
    );
    let replay = run_flow(&answer);
    assert_eq!(replay.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&replay.stdout),
        answered_text,
        "相同 submission 重放相同的已接受结果"
    );
    let resolved = run_flow(&["requests", "--flow", "fixture-b", "--status", "resolved"]);
    assert_eq!(resolved.status.code(), Some(0));
    let resolved_text = String::from_utf8_lossy(&resolved.stdout).to_string();
    assert!(resolved_text.contains("q-b1"), "{resolved_text}");
    assert!(resolved_text.contains("q-b2"), "{resolved_text}");

    let different = run_flow(&[
        "answer",
        "--group-id",
        "group-b",
        "--submission-id",
        "sub-cli",
        "--answers",
        "{\"q-b1\":\"no\",\"q-b2\":\"no\"}",
    ]);
    assert_eq!(different.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&different.stderr).contains("submission_id 已用于不同的答案"),
        "{}",
        String::from_utf8_lossy(&different.stderr)
    );
    let late = run_flow(&[
        "answer",
        "--group-id",
        "group-b",
        "--submission-id",
        "sub-cli-2",
        "--answers",
        "{\"q-b1\":\"yes\",\"q-b2\":\"no\"}",
    ]);
    assert_eq!(late.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&late.stderr).contains("已由另一个 submission_id 解决"),
        "{}",
        String::from_utf8_lossy(&late.stderr)
    );
}
