//! v4 控制面的行入口（P4，#726）：flows 目录、run 起点、控制动作与事件流。
//!
//! 模块由 `tests/http.rs` 以 `cfg(feature = "flow")` 挂载：http-only 构建没有
//! 编排，这些路由合法地回 404，测试会测到门而不是行为。
#![cfg(feature = "flow")]

use super::*;

fn task_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "call", "kind": "task", "uses": "services@0"}],
            "edges": []
        }
    })
}

fn human_flow(id: &str) -> Value {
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

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json body")
}

fn put_definition(address: &str, id: &str, flow: &Value, revision: Option<&str>) -> Response {
    let path = format!("/api/v1/flows/{id}/definition");
    match revision {
        Some(revision) => request_with(
            address,
            "PUT",
            &path,
            "application/json",
            &body(flow),
            &[("If-Match", revision)],
        ),
        None => request(address, "PUT", &path, "application/json", &body(flow)),
    }
}

fn definition(address: &str, id: &str) -> Response {
    request(
        address,
        "GET",
        &format!("/api/v1/flows/{id}/definition"),
        "",
        b"",
    )
}

fn start_run(address: &str, flow: &str, bindings: Value) -> Response {
    request(
        address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({ "flow": flow, "bindings": bindings })),
    )
}

fn svcd(uses: &str) -> Value {
    json!({ uses: {"provider": "svcd"} })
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

#[test]
fn a_v1_definition_file_is_listed_invalid_and_can_be_replaced() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let flows = sandbox.data.join("flows");
    fs::create_dir_all(&flows).expect("flows dir");
    fs::write(
        flows.join("legacy.json"),
        serde_json::to_vec(&json!({
            "schema": 1,
            "id": "legacy",
            "version": "1.0.0",
            "flow": {"steps": [{"id": "ping", "target": "svc.version"}]}
        }))
        .expect("v1 definition"),
    )
    .expect("write legacy");

    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    assert_eq!(roster.status, 200);
    let legacy = roster
        .body
        .as_array()
        .expect("roster")
        .iter()
        .find(|flow| flow["id"] == "legacy")
        .expect("legacy row")
        .clone();
    assert_eq!(legacy["valid"], json!(false));
    assert!(
        legacy["issues"]
            .as_array()
            .expect("issues")
            .iter()
            .any(|issue| issue["code"] == "flow.ir"),
        "{legacy}"
    );

    // 无效定义也要能打开（编辑器要修它）。
    let opened = definition(&address, "legacy");
    assert_eq!(opened.status, 200);
    assert_eq!(opened.body["valid"], json!(false));
    assert!(opened.body["definition"]["flow"]["steps"].is_array());

    // 换成 flow/2.0 后 roster 转绿；替换已有文件要带读到的 revision。
    let revision = opened.body["revision"]
        .as_str()
        .expect("legacy revision")
        .to_string();
    let saved = put_definition(&address, "legacy", &task_flow("legacy"), Some(&revision));
    assert_eq!(saved.status, 200, "{}", saved.body);
    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    let legacy = roster
        .body
        .as_array()
        .expect("roster")
        .iter()
        .find(|flow| flow["id"] == "legacy")
        .expect("legacy row")
        .clone();
    assert_eq!(legacy["valid"], json!(true), "{legacy}");
}

#[test]
fn a_definition_round_trips_with_an_if_match_revision() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let created = put_definition(&address, "hello", &task_flow("hello"), None);
    assert_eq!(created.status, 200, "{}", created.body);
    let revision = created.body["revision"]
        .as_str()
        .expect("revision")
        .to_string();
    assert_eq!(revision.len(), 64);

    let opened = definition(&address, "hello");
    assert_eq!(opened.status, 200);
    assert_eq!(opened.body["revision"], json!(revision));
    assert_eq!(opened.body["valid"], json!(true));
    assert_eq!(opened.body["definition"]["ir"], json!("flow/2.0"));

    let stale = put_definition(&address, "hello", &task_flow("hello"), Some("deadbeef"));
    assert_eq!(stale.status, 409, "{}", stale.body);

    let replaced = put_definition(&address, "hello", &task_flow("hello"), Some(&revision));
    assert_eq!(replaced.status, 200, "{}", replaced.body);
}

#[test]
fn validate_reports_issues_without_writing() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let mut broken = task_flow("broken");
    broken["graph"]["nodes"][0]["uses"] = json!("services");
    let response = request(
        &address,
        "POST",
        "/api/v1/flows/validate",
        "application/json",
        &body(&broken),
    );
    assert_eq!(response.status, 200);
    assert!(
        response.body["issues"]
            .as_array()
            .expect("issues")
            .iter()
            .any(|issue| issue["code"] == "flow.uses"),
        "{}",
        response.body
    );
    assert_eq!(definition(&address, "broken").status, 404);

    let ok = request(
        &address,
        "POST",
        "/api/v1/flows/validate",
        "application/json",
        &body(&task_flow("valid")),
    );
    assert_eq!(ok.status, 200);
    assert_eq!(ok.body["issues"], json!([]));
    assert_eq!(ok.body["plan"]["order"], json!(["call"]));
}

#[test]
fn a_run_needs_explicit_bindings() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "hello", &task_flow("hello"), None).status,
        200
    );

    let missing = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({ "flow": "hello" })),
    );
    assert_eq!(missing.status, 400, "{}", missing.body);

    let empty = start_run(&address, "hello", json!({}));
    assert_eq!(empty.status, 400, "{}", empty.body);

    let unbound = start_run(
        &address,
        "hello",
        json!({ "other@0": {"provider": "svcd"} }),
    );
    assert_eq!(unbound.status, 400, "{}", unbound.body);
    assert!(
        unbound.body["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("services@0"),
        "{}",
        unbound.body
    );
}

#[test]
fn a_run_calls_the_host_bridge_and_succeeds() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "hello", &task_flow("hello"), None).status,
        200
    );

    let started = start_run(&address, "hello", svcd("services@0"));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["flow"], json!("hello"));
    assert_eq!(
        finished["bindings"]["services@0"]["provider"],
        json!("svcd")
    );

    let roster = request(&address, "GET", "/api/v1/runs?limit=10", "", b"");
    assert_eq!(roster.status, 200);
    assert!(
        roster
            .body
            .as_array()
            .expect("runs")
            .iter()
            .any(|row| row["run_id"] == json!(run)),
        "{}",
        roster.body
    );

    let deleted = request(&address, "DELETE", &format!("/api/v1/runs/{run}"), "", b"");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(
        request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").status,
        404
    );
}

#[test]
fn a_human_gate_pauses_until_the_submit_arrives() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "gate", &human_flow("gate"), None).status,
        200
    );

    let started = start_run(&address, "gate", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_run(&sandbox, &address, &run, "paused");
    let wait_id = paused["wait_id"].as_str().expect("wait_id").to_string();
    assert_eq!(paused["pause_reason"], json!("wait_input"));

    let submitted = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/submit"),
        "application/json",
        &body(&json!({ "wait_id": wait_id, "values": {"ok": true} })),
    );
    assert_eq!(submitted.status, 202, "{}", submitted.body);

    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true}));
}

#[test]
fn a_stale_wait_id_is_a_conflict() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "gate", &human_flow("gate"), None).status,
        200
    );
    let started = start_run(&address, "gate", json!({}));
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_run(&sandbox, &address, &run, "paused");

    let response = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/submit"),
        "application/json",
        &body(&json!({ "wait_id": "not-the-token", "values": {"ok": true} })),
    );
    assert_eq!(response.status, 409, "{}", response.body);
    assert_eq!(run_record(&address, &run)["status"], json!("paused"));
}

#[test]
fn a_cancelled_paused_run_is_terminal() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "gate", &human_flow("gate"), None).status,
        200
    );
    let started = start_run(&address, "gate", json!({}));
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_run(&sandbox, &address, &run, "paused");

    let cancelled = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/cancel?reason=test"),
        "application/json",
        b"{}",
    );
    assert_eq!(cancelled.status, 202, "{}", cancelled.body);
    assert_eq!(
        wait_for_run(&sandbox, &address, &run, "cancelled")["status"],
        json!("cancelled")
    );
}

#[test]
fn the_event_stream_replays_journal_events_then_closes() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "hello", &task_flow("hello"), None).status,
        200
    );
    let started = start_run(&address, "hello", svcd("services@0"));
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_run(&sandbox, &address, &run, "succeeded");

    let raw = raw_request_with(
        &address,
        "GET",
        &format!("/api/v1/runs/{run}/events"),
        "",
        b"",
        &[("Last-Event-ID", "0")],
    );
    assert_eq!(raw.status, 200);
    assert!(
        raw.headers.iter().any(|(key, value)| {
            key.eq_ignore_ascii_case("content-type") && value.contains("text/event-stream")
        }),
        "{:?}",
        raw.headers
    );
    let text = String::from_utf8(decode_chunked(&raw.body)).expect("utf8 sse");
    for kind in [
        "run.queued",
        "run.bound",
        "run.started",
        "node.succeeded",
        "run.succeeded",
    ] {
        assert!(
            text.contains(&format!("event: {kind}")),
            "missing {kind}: {text}"
        );
    }
    // id 就是 journal 的 seq，客户端重连时原样带回。
    assert!(text.contains("\nid: 1\n"), "{text}");
    assert!(text.contains("id: "), "{text}");
}

#[test]
fn an_unknown_run_is_404_on_the_record_and_the_stream() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        request(&address, "GET", "/api/v1/runs/run-missing", "", b"").status,
        404
    );
    let raw = raw_request(&address, "GET", "/api/v1/runs/run-missing/events", "", b"");
    assert_eq!(raw.status, 404);
}

#[test]
fn a_killed_daemon_recovers_the_paused_run() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "gate", &human_flow("gate"), None).status,
        200
    );
    let started = start_run(&address, "gate", json!({}));
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_run(&sandbox, &address, &run, "paused");
    let wait_id = paused["wait_id"].as_str().expect("wait_id").to_string();

    // 硬杀：不留优雅退出的机会，靠 journal + 文档快照恢复。
    sandbox
        .daemon
        .as_mut()
        .expect("daemon")
        .kill()
        .expect("kill daemon");
    if let Some(mut child) = sandbox.daemon.take() {
        let _ = child.wait();
    }
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let recovered = request_when_ready(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
    assert_eq!(recovered.status, 200, "{}", recovered.body);
    assert_eq!(recovered.body["status"], json!("paused"));
    assert_eq!(recovered.body["wait_id"], json!(wait_id));

    let submitted = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/submit"),
        "application/json",
        &body(&json!({ "wait_id": wait_id, "values": {"ok": true} })),
    );
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    assert_eq!(
        wait_for_run(&sandbox, &address, &run, "succeeded")["status"],
        json!("succeeded")
    );
}

#[test]
fn a_recover_on_a_run_that_is_not_interrupted_is_a_conflict() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "gate", &human_flow("gate"), None).status,
        200
    );
    let started = start_run(&address, "gate", json!({}));
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_run(&sandbox, &address, &run, "paused");

    let refused = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/recover"),
        "application/json",
        &body(&json!({ "node": "ask", "action": "fail" })),
    );
    assert_eq!(refused.status, 409, "{}", refused.body);
    assert_eq!(run_record(&address, &run)["status"], json!("paused"));
}

#[test]
fn declared_params_are_resolved_and_reach_the_run_scope() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let flow = json!({
        "ir": "flow/2.0",
        "id": "param",
        "version": "1.0.0",
        "contract": {"params": {"city": {"schema": {"type": "string"}, "default": "Paris"}}},
        "interface": {},
        "graph": {
            "nodes": [{"id": "out", "kind": "value", "out": {"city": {"$from": "/params/city"}}}],
            "edges": []
        }
    });
    assert_eq!(put_definition(&address, "param", &flow, None).status, 200);

    let started = start_run(&address, "param", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    assert_eq!(
        wait_for_run(&sandbox, &address, &run, "succeeded")["output"],
        json!({"city": "Paris"})
    );

    let started = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({
            "flow": "param",
            "bindings": {},
            "params": {"city": "Rome"}
        })),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    assert_eq!(
        wait_for_run(&sandbox, &address, &run, "succeeded")["output"],
        json!({"city": "Rome"})
    );

    // 未声明的参数是客户端错误，不落 run。
    let refused = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({"flow": "param", "bindings": {}, "params": {"other": 1}})),
    );
    assert_eq!(refused.status, 400, "{}", refused.body);
}
