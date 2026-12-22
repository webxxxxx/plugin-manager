//! v4 控制面的行入口（P4，#726）：flows 目录、run 起点、控制动作与事件流。
//!
//! 模块由 `tests/http.rs` 以 `cfg(feature = "flow")` 挂载：http-only 构建没有
//! 编排，这些路由合法地回 404，测试会测到门而不是行为。
#![cfg(feature = "flow")]

use super::*;

use super::support::view_output;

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

/// 两节点 flow：第一个调用一个慢 provider（测试插件的 `slow` 要 5 秒），
/// 第二个是值节点——暂停必须停在第一次派发之后、第二次派发之前。
fn slow_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "slow", "kind": "task", "uses": "slow@1"},
                {"id": "done", "kind": "value", "out": {"ok": {"$from": "/nodes/slow/out"}}}
            ],
            "edges": [{"from": "slow", "to": "done"}]
        }
    })
}

/// 输出文本超过默认内联上限（8 KiB）的 value flow：#798 的 blob 投影与
/// `/api/v1/runs/{id}/blobs/{digest}` 端点用它验收。
fn big_value_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "big", "kind": "value", "out": {"text": "x".repeat(BIG_CHARS)}}],
            "edges": []
        }
    })
}

/// 大输出文本长度；JSON 序列化后是 `{"text":"xxx…"}`，明显超过 8 KiB。
const BIG_CHARS: usize = 16 * 1024;

fn big_value() -> Value {
    json!({"text": "x".repeat(BIG_CHARS)})
}

fn small_value_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "small", "kind": "value", "out": {"text": "ok"}}],
            "edges": []
        }
    })
}

fn blob_digest(row: &Value) -> String {
    let id = row["blob"]["id"].as_str().expect("blob id");
    id.strip_prefix("sha256:").expect("sha256 ref").to_string()
}

fn blob_endpoint(address: &str, run: &str, digest: &str) -> Response {
    request(
        address,
        "GET",
        &format!("/api/v1/runs/{run}/blobs/{digest}"),
        "",
        b"",
    )
}

/// 原始字节的 blob 下载：`Range` 命中的校验要看精确字节，不能走 JSON 解析。
fn blob_download(address: &str, run: &str, digest: &str, range: Option<&str>) -> RawResponse {
    let path = format!("/api/v1/runs/{run}/blobs/{digest}");
    match range {
        Some(value) => raw_request_with(address, "GET", &path, "", b"", &[("Range", value)]),
        None => raw_request_with(address, "GET", &path, "", b"", &[]),
    }
}

fn raw_header<'a>(response: &'a RawResponse, name: &str) -> Option<&'a str> {
    raw_header_values(response, name).into_iter().next()
}

fn put_big_flow(address: &str) {
    assert_eq!(
        put_definition(address, "big", &big_value_flow("big"), None).status,
        200
    );
}

fn start_big(address: &str) -> String {
    let started = start_run(address, "big", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    started.body["run_id"].as_str().expect("run_id").to_string()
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

/// journal 上限很小的配置（#800）：事件数 5 在第一个 value 节点结算后到顶，
/// 超限动作保持默认 `pause`。
fn write_journal_limit_conf(sandbox: &Sandbox) -> std::path::PathBuf {
    let conf = sandbox.config.join("journal-limit.conf");
    fs::write(
        &conf,
        "bind = 127.0.0.1:0\nprofile = server\nmem_budget_bytes = 2147483648\nflow_journal_max_events = 5\n",
    )
    .expect("write journal limit conf");
    conf
}

/// 两个串行 value 节点：事件数上限 5 时 a 结算后停，compact 后 b 再跑完。
fn two_value_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "a", "kind": "value", "out": {"step": "a"}},
                {"id": "b", "kind": "value", "out": {"step": "b"}}
            ],
            "edges": [{"from": "a", "to": "b"}]
        }
    })
}

/// 每秒触发一次的值流；用来验证触发器开关真的进了调度。
fn tick_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {"triggers": [
            {"id": "tick", "kind": "schedule", "cron": "*/1 * * * * *"}
        ]},
        "graph": {"nodes": [{"id": "v", "kind": "value", "out": {}}], "edges": []}
    })
}

fn run_ids(address: &str, flow: &str) -> Vec<Value> {
    request(
        address,
        "GET",
        &format!("/api/v1/runs?flow={flow}&limit=50"),
        "",
        b"",
    )
    .body
    .as_array()
    .expect("runs")
    .iter()
    .map(|row| row["run_id"].clone())
    .collect()
}

fn run_record(address: &str, run: &str) -> Value {
    request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body
}

/// 等终态的 prune 投影出现：`run.succeeded` 先提交，`output.pruned` 与 blob
/// GC 之后才落盘；并行/慢盘下直接断言 `pruned` 会撞这个短窗口。
fn wait_for_pruned(sandbox: &Sandbox, address: &str, run: &str, node: &str) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never reported pruned {node}"),
        Duration::from_secs(10),
        || {
            *last.borrow_mut() = run_record(address, run);
            let view = last.borrow();
            view["pruned"] == json!(true)
                && view["nodes"][node]["pruned"] == json!(true)
                && view["nodes"][node]["blob"].is_null()
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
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
    assert_eq!(view_output(&finished), json!({"ok": true}));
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

/// 操作员暂停/继续的 HTTP 往返：慢调用在飞时 pause 回 202，run 在下一个
/// 派发边界停成 `paused(manual)`；continue 回 202 并跑到 succeeded。
#[test]
fn an_operator_pause_and_continue_round_trip_over_http() {
    // 这条流程用测试插件的 `slow` 能力（一次调用睡 5 秒）把 run 钉在
    // running 上，暂停请求一定能落在第一次派发之后。
    let (sandbox, address) = daemon_with_web_event_plugin(0x51);
    assert_eq!(
        put_definition(&address, "manual", &slow_flow("manual"), None).status,
        200
    );

    let started = start_run(&address, "manual", json!({"slow@1": {"provider": "demo"}}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    // 等慢调用真正派发出去（`node.started` 落盘）再暂停：暂停只停在下一个
    // 派发边界，所以第一次调用一定已经收尾。
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        &format!("run {run} never dispatched the slow call"),
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = run_record(&address, &run);
            last.borrow()["nodes"]["slow"]["state"] == "started"
        },
        || format!("last run: {}", last.borrow()),
    );

    let paused = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/pause"),
        "application/json",
        b"{}",
    );
    assert_eq!(paused.status, 202, "{}", paused.body);
    assert_eq!(paused.body["run_id"], json!(run));
    assert_eq!(paused.body["accepted"], json!(true));

    let record = wait_for_run(&sandbox, &address, &run, "paused");
    assert_eq!(record["pause_reason"], json!("manual"), "{record}");
    // #882：暂停记在派发边界的下一个节点上（done 还没派发），不再是 null。
    assert_eq!(record["pause_node"], json!("done"), "{record}");
    assert_eq!(record["nodes"]["slow"]["state"], json!("succeeded"));
    assert!(
        record["nodes"]["done"].is_null(),
        "暂停后不能再派发第二个节点：{record}"
    );

    // 只有 running 的 run 可暂停：已经暂停的 run 再 pause 是 409。
    let again = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/pause"),
        "application/json",
        b"{}",
    );
    assert_eq!(again.status, 409, "{}", again.body);

    let continued = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/continue"),
        "application/json",
        b"{}",
    );
    assert_eq!(continued.status, 202, "{}", continued.body);
    assert_eq!(continued.body["accepted"], json!(true));

    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["status"], json!("succeeded"));
    assert_eq!(finished["nodes"]["slow"]["attempts"], json!(1));
    assert_eq!(finished["nodes"]["done"]["attempts"], json!(1));
}

/// journal 上限暂停的 HTTP 往返（#800）：视图带 pause_reason=journal_limit 与
/// 上限现场；POST /runs/{id}/compact 回 202，compact 后 run 跑到 succeeded。
#[test]
fn a_journal_limit_pause_compacts_over_http_and_finishes() {
    let mut sandbox = Sandbox::new();
    let conf = write_journal_limit_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "limit", &two_value_flow("limit"), None).status,
        200
    );

    let started = start_run(&address, "limit", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_run(&sandbox, &address, &run, "paused");
    assert_eq!(paused["pause_reason"], json!("journal_limit"), "{paused}");
    // 边界在 run 级，没有暂停节点；a 已结算，b 还没派发。
    assert_eq!(paused["pause_node"], Value::Null, "{paused}");
    assert_eq!(paused["nodes"]["a"]["state"], json!("succeeded"));
    assert!(paused["nodes"]["b"].is_null(), "上限后不能再派发：{paused}");
    let hit = &paused["journal_limit"];
    assert_eq!(hit["events"], json!(5), "{paused}");
    assert_eq!(hit["cause"], json!("events"), "{paused}");
    assert!(
        hit["bytes"].as_u64().unwrap_or_default() > 0,
        "上限现场要带字节数：{paused}"
    );

    let compacted = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/compact"),
        "application/json",
        b"{}",
    );
    assert_eq!(compacted.status, 202, "{}", compacted.body);
    assert_eq!(compacted.body["run_id"], json!(run));
    assert_eq!(compacted.body["accepted"], json!(true));

    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        finished["nodes"]["b"]["state"],
        json!("succeeded"),
        "{finished}"
    );
    assert!(finished["journal_limit"].is_null(), "{finished}");

    // 终态再 compact 是 409；不知道的 run 是 404。
    let again = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/compact"),
        "application/json",
        b"{}",
    );
    assert_eq!(again.status, 409, "{}", again.body);
    let unknown = request(
        &address,
        "POST",
        "/api/v1/runs/no-such-run/compact",
        "application/json",
        b"{}",
    );
    assert_eq!(unknown.status, 404, "{}", unknown.body);
}

/// `flow.runs.continue` 对 journal_limit 的 run 先 compact 再继续（#800）。
#[test]
fn continue_on_a_journal_limit_pause_compacts_first_over_http() {
    let mut sandbox = Sandbox::new();
    let conf = write_journal_limit_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "limit", &two_value_flow("limit"), None).status,
        200
    );
    let started = start_run(&address, "limit", json!({}));
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_run(&sandbox, &address, &run, "paused");
    assert_eq!(paused["pause_reason"], json!("journal_limit"), "{paused}");

    let continued = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/continue"),
        "application/json",
        b"{}",
    );
    assert_eq!(continued.status, 202, "{}", continued.body);
    assert_eq!(continued.body["accepted"], json!(true));

    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        finished["nodes"]["a"]["state"],
        json!("succeeded"),
        "{finished}"
    );
    assert_eq!(
        finished["nodes"]["b"]["state"],
        json!("succeeded"),
        "{finished}"
    );
}

/// compact 只服务 paused(journal_limit)：running 与其它暂停原因都回 409（#800）。
#[test]
fn compact_is_a_conflict_outside_a_journal_limit_pause() {
    let (sandbox, address) = daemon_with_web_event_plugin(0x53);
    assert_eq!(
        put_definition(&address, "manual", &slow_flow("manual"), None).status,
        200
    );
    let started = start_run(&address, "manual", json!({"slow@1": {"provider": "demo"}}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    // 慢调用在飞：run 是 running，compact 没有对象。
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        &format!("run {run} never dispatched the slow call"),
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = run_record(&address, &run);
            last.borrow()["nodes"]["slow"]["state"] == "started"
        },
        || format!("last run: {}", last.borrow()),
    );
    let running = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/compact"),
        "application/json",
        b"{}",
    );
    assert_eq!(running.status, 409, "{}", running.body);
    let cancelled = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/cancel?reason=test"),
        "application/json",
        b"{}",
    );
    assert_eq!(cancelled.status, 202, "{}", cancelled.body);
    wait_for_run(&sandbox, &address, &run, "cancelled");

    // 其它暂停原因（wait_input）也不是 journal_limit。
    assert_eq!(
        put_definition(&address, "gate", &human_flow("gate"), None).status,
        200
    );
    let started = start_run(&address, "gate", json!({}));
    let gate = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_run(&sandbox, &address, &gate, "paused");
    assert_eq!(paused["pause_reason"], json!("wait_input"), "{paused}");
    let conflicted = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{gate}/compact"),
        "application/json",
        b"{}",
    );
    assert_eq!(conflicted.status, 409, "{}", conflicted.body);

    // 它自己的恢复入口仍然可用。
    let wait_id = paused["wait_id"].as_str().expect("wait_id").to_string();
    let submitted = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{gate}/submit"),
        "application/json",
        &body(&json!({"wait_id": wait_id, "values": {"ok": true}})),
    );
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    wait_for_run(&sandbox, &address, &gate, "succeeded");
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
        view_output(&wait_for_run(&sandbox, &address, &run, "succeeded")),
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
        view_output(&wait_for_run(&sandbox, &address, &run, "succeeded")),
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

/// 编排日志端点读的是 v4 运行时写的 `flows.log`：起一条 run 后能 tail 到 run id，
/// 清空后文件为空（sink 已换新文件），级别列能按 `?level=` 过滤。
#[test]
fn the_flow_log_endpoint_tails_and_clears_the_v4_log() {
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
    wait_for_run(&sandbox, &address, &run, "succeeded");

    let tail = raw_request(&address, "GET", "/api/v1/flows/logs?lines=50", "", b"");
    assert_eq!(tail.status, 200, "{}", String::from_utf8_lossy(&tail.body));
    let text = String::from_utf8(tail.body).expect("utf8 log");
    assert!(text.contains(&run), "flows.log 里没有 run id：{text}");
    assert!(text.contains(" INFO  flows "), "行格式不合约：{text}");

    let errors = raw_request(
        &address,
        "GET",
        "/api/v1/flows/logs?lines=50&level=error",
        "",
        b"",
    );
    assert_eq!(errors.status, 200);
    let errors = String::from_utf8(errors.body).expect("utf8 log");
    assert!(
        errors.lines().all(|line| line.contains(" ERROR ")),
        "{errors}"
    );

    let cleared = request(&address, "DELETE", "/api/v1/flows/logs", "", b"");
    assert_eq!(cleared.status, 200, "{:?}", cleared.body);
    assert_eq!(cleared.body["cleared"], json!("flows"));
    assert!(
        cleared.body["files"].as_u64().unwrap_or(0) >= 1,
        "{:?}",
        cleared.body
    );
    // 清空走 sink.reset：文件被重新打开，读到的是一条空日志（或没有文件）。
    let after = raw_request(&address, "GET", "/api/v1/flows/logs?lines=50", "", b"");
    assert!(
        after.status == 404 || after.body.is_empty(),
        "清空后仍在：{}",
        String::from_utf8_lossy(&after.body)
    );
}

/// 清空运行数据：两个端点都返回 `{deleted, skipped}`；终态 run 的 journal 被删，
/// 运行中的 run 保留在 `skipped`。按流清空只动那条流。
#[test]
fn clearing_runs_deletes_terminal_ones_and_skips_active_ones() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "hello", &task_flow("hello"), None).status,
        200
    );
    assert_eq!(
        put_definition(&address, "gate", &human_flow("gate"), None).status,
        200
    );

    let mut finished = Vec::new();
    for _ in 0..2 {
        let started = start_run(&address, "hello", svcd("services@0"));
        assert_eq!(started.status, 202, "{}", started.body);
        let run = started.body["run_id"].as_str().expect("run_id").to_string();
        wait_for_run(&sandbox, &address, &run, "succeeded");
        finished.push(run);
    }
    let started = start_run(&address, "gate", json!({}));
    let parked = started.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_run(&sandbox, &address, &parked, "paused");

    // 按流清空：只删 hello 的终态 run，gate 的暂停 run 不在这次的范围里。
    let per_flow = request(&address, "DELETE", "/api/v1/flows/hello/runs", "", b"");
    assert_eq!(per_flow.status, 200, "{:?}", per_flow.body);
    let deleted = per_flow.body["deleted"].as_array().expect("deleted");
    for run in &finished {
        assert!(deleted.contains(&json!(run)), "{:?}", per_flow.body);
        assert_eq!(
            request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").status,
            404
        );
    }
    assert_eq!(per_flow.body["skipped"], json!([]), "{:?}", per_flow.body);
    assert_eq!(
        request(&address, "GET", &format!("/api/v1/runs/{parked}"), "", b"").status,
        200
    );

    // 再起一条 hello，然后清空全部：只有它就是 deleted，paused 的在 skipped。
    let started = start_run(&address, "hello", svcd("services@0"));
    let last = started.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_run(&sandbox, &address, &last, "succeeded");

    let cleared = request(&address, "DELETE", "/api/v1/runs", "", b"");
    assert_eq!(cleared.status, 200, "{:?}", cleared.body);
    assert_eq!(cleared.body["deleted"], json!([last]), "{:?}", cleared.body);
    assert_eq!(
        cleared.body["skipped"],
        json!([parked]),
        "{:?}",
        cleared.body
    );
    assert_eq!(
        request(&address, "GET", &format!("/api/v1/runs/{parked}"), "", b"").status,
        200
    );
}

/// 运行输入：`flow.runs.input` 投影出起跑时的 input/params/绑定/trigger。
#[test]
fn a_run_input_is_projected_by_the_input_endpoint() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "hello", &task_flow("hello"), None).status,
        200
    );
    let started = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({
            "flow": "hello",
            "bindings": svcd("services@0"),
            "input": {"q": "hi"}
        })),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_run(&sandbox, &address, &run, "succeeded");

    let input = request(
        &address,
        "GET",
        &format!("/api/v1/runs/{run}/input"),
        "",
        b"",
    );
    assert_eq!(input.status, 200, "{}", input.body);
    assert_eq!(input.body["run_id"], json!(run));
    assert_eq!(input.body["flow"], json!("hello"));
    assert_eq!(input.body["version"], json!("1.0.0"));
    assert_eq!(input.body["input"], json!({"q": "hi"}));
    assert_eq!(input.body["params"], json!({}));
    assert_eq!(
        input.body["requested_bindings"],
        json!({"services@0": {"provider": "svcd"}})
    );
    assert_eq!(
        input.body["bindings"]["services@0"]["provider"],
        json!("svcd")
    );
    assert_eq!(input.body["trigger"], Value::Null);

    assert_eq!(
        request(&address, "GET", "/api/v1/runs/run-missing/input", "", b"").status,
        404
    );
}

/// 触发器开关：roster 的 `armed` 跟着配置文件走；停用的 flow 不开火，重新启用
/// 后下一拍恢复。手动起 run 不读这个开关（`POST /runs` 一直可用）。
#[test]
fn the_armed_switch_toggles_the_roster_and_stops_triggers() {
    let mut sandbox = Sandbox::new();
    // daemon 启动前就把定义与开关写好：第一轮扫描就跳过它，测试不用等 30 秒重扫。
    let flows = sandbox.data.join("flows");
    fs::create_dir_all(&flows).expect("flows dir");
    fs::write(
        flows.join("tick.json"),
        serde_json::to_vec(&tick_flow("tick")).expect("json"),
    )
    .expect("write definition");
    fs::write(
        flows.join("tick.config.json"),
        serde_json::to_vec(&json!({"triggers_armed": false})).expect("json"),
    )
    .expect("write config");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    assert_eq!(roster.status, 200, "{}", roster.body);
    let row = roster
        .body
        .as_array()
        .expect("roster")
        .iter()
        .find(|row| row["id"] == "tick")
        .cloned()
        .expect("tick row");
    assert_eq!(row["armed"], json!(false), "{row}");

    // 一个完整的触发周期里没有 run：开关停用了调度。
    std::thread::sleep(Duration::from_secs(2));
    assert!(run_ids(&address, "tick").is_empty());

    // 手动起 run 不受开关影响。
    let manual = start_run(&address, "tick", json!({}));
    assert_eq!(manual.status, 202, "{}", manual.body);
    let run = manual.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_run(&sandbox, &address, &run, "succeeded");

    let armed = request(
        &address,
        "PUT",
        "/api/v1/flows/tick/armed",
        "application/json",
        &body(&json!({"armed": true})),
    );
    assert_eq!(armed.status, 200, "{}", armed.body);
    assert_eq!(armed.body, json!({"id": "tick", "armed": true}));

    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    let row = roster
        .body
        .as_array()
        .expect("roster")
        .iter()
        .find(|row| row["id"] == "tick")
        .cloned()
        .expect("tick row");
    assert_eq!(row["armed"], json!(true), "{row}");

    // 重新武装后调度器下一拍开火：手动那条之外再多出一条 run。
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "armed flow never fired its trigger",
        Duration::from_secs(10),
        || {
            let runs = run_ids(&address, "tick");
            let fired = runs.len() >= 2;
            *last.borrow_mut() = json!(runs);
            fired
        },
        || format!("last runs: {}", last.borrow()),
    );
}

/// #798：超限输出只以 blob + preview 进 run 视图；完整值由 face 直接读盘，
/// 不走控制帧。
#[test]
fn a_big_output_is_projected_and_the_blob_endpoint_reads_it_back() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    put_big_flow(&address);
    let run = start_big(&address);
    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");

    let node = &finished["nodes"]["big"];
    assert!(
        node.get("output").is_none() || node["output"].is_null(),
        "超限输出不能内联进 run 视图：{node}"
    );
    let blob = &node["blob"];
    let id = blob["id"].as_str().expect("blob id");
    assert!(id.starts_with("sha256:") && id.len() == 7 + 64, "{id}");
    assert!(
        blob["bytes"].as_u64().expect("blob bytes") > 8 * 1024,
        "{blob}"
    );
    let preview = node["preview"].as_str().expect("preview");
    assert!(preview.starts_with("{\"text\":\"xxx"), "{preview}");
    assert!(preview.len() <= 8 * 1024, "{}", preview.len());
    assert!(
        serde_json::to_vec(&finished).expect("run view").len() < 1024 * 1024,
        "run 视图必须装得下 1 MiB 本机管理帧"
    );

    // 完整值：64 位 hex 与带 `sha256:` 前缀的引用都可读。
    let digest = blob_digest(node);
    for requested in [digest.clone(), id.to_string()] {
        let read = blob_endpoint(&address, &run, &requested);
        assert_eq!(read.status, 200, "{}", read.body);
        assert_eq!(read.body, big_value(), "读回的必须是完整输出");
    }

    // 形状不对是 400；合法 hex 但文件不存在是 404；路径穿越按 400/404 拒绝。
    assert_eq!(blob_endpoint(&address, &run, "not-a-digest").status, 400);
    assert_eq!(blob_endpoint(&address, &run, &"0".repeat(64)).status, 404);
    let traversal = blob_endpoint(&address, &run, "..%2F..%2Fescape").status;
    assert!(
        traversal == 400 || traversal == 404,
        "路径穿越应被拒绝，得到 {traversal}"
    );
    assert_eq!(
        blob_endpoint(&address, "run-does-not-exist", &digest).status,
        404
    );
}

/// #864：run blob 下载支持单段 `Range`。不带 Range 仍 200 全量；命中回 206
/// 且只发请求区间；越界、反序与多段回 416，并在 `Content-Range` 里给出总长。
#[test]
fn a_run_blob_download_honours_a_single_byte_range() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    put_big_flow(&address);
    let run = start_big(&address);
    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    let digest = blob_digest(&finished["nodes"]["big"]);
    let expected = serde_json::to_vec(&big_value()).expect("blob bytes");
    let total = expected.len() as u64;

    // 不带 Range：200 全量，两个方向都声明支持 Range。
    let full = blob_download(&address, &run, &digest, None);
    assert_eq!(full.status, 200);
    assert_eq!(raw_header(&full, "accept-ranges"), Some("bytes"));
    assert_eq!(
        raw_header(&full, "content-length").and_then(|value| value.parse::<u64>().ok()),
        Some(total)
    );
    assert!(raw_header(&full, "content-range").is_none());
    assert_eq!(full.body, expected);

    // 命中中段：206 + Content-Range，只发请求的 100 个字节。
    let hit = blob_download(&address, &run, &digest, Some("bytes=100-199"));
    assert_eq!(hit.status, 206, "{}", String::from_utf8_lossy(&hit.body));
    assert_eq!(
        raw_header(&hit, "content-range"),
        Some(format!("bytes 100-199/{total}").as_str())
    );
    assert_eq!(raw_header(&hit, "accept-ranges"), Some("bytes"));
    assert_eq!(
        raw_header(&hit, "content-length").and_then(|value| value.parse::<u64>().ok()),
        Some(100)
    );
    assert_eq!(hit.body, &expected[100..200]);
    // Range 响应不得再套一层压缩/分块，否则字节数会对不上。
    assert!(raw_header(&hit, "content-encoding").is_none());
    assert!(raw_header(&hit, "transfer-encoding").is_none());

    // `start-` 一直发到文件尾。
    let open_ended = blob_download(&address, &run, &digest, Some("bytes=100-"));
    assert_eq!(open_ended.status, 206);
    assert_eq!(
        raw_header(&open_ended, "content-range"),
        Some(format!("bytes 100-{}/{total}", total - 1).as_str())
    );
    assert_eq!(open_ended.body, &expected[100..]);

    // `-suffix` 取末尾 N 字节。
    let suffix = blob_download(&address, &run, &digest, Some("bytes=-64"));
    assert_eq!(suffix.status, 206);
    assert_eq!(
        raw_header(&suffix, "content-range"),
        Some(format!("bytes {}-{}/{total}", total - 64, total - 1).as_str())
    );
    assert_eq!(suffix.body, &expected[expected.len() - 64..]);

    // end 越界按 416 拒绝，而不是截到 total - 1（#886）：这里与静态下载的
    // 截断取舍不同，见 `src/face/asset.rs` 的 `parse_range` 注释。
    // 越界：start 等于总长、end 大于等于总长、start > end、多段与语法错误都回
    // 416 + `bytes */total`。
    for value in [
        format!("bytes={total}-"),
        format!("bytes={}-{}", total + 10, total + 20),
        format!("bytes=0-{}", total + 1024),
        "bytes=200-100".to_string(),
        "bytes=0-1,4-5".to_string(),
        "bytes=not-a-range".to_string(),
    ] {
        let refused = blob_download(&address, &run, &digest, Some(&value));
        assert_eq!(refused.status, 416, "Range {value}: {}", refused.status);
        assert_eq!(
            raw_header(&refused, "content-range"),
            Some(format!("bytes */{total}").as_str()),
            "Range {value}"
        );
        // 416 也是响应，不要给客户端发文件字节。
        assert!(
            refused.body.len() < expected.len(),
            "Range {value} 不能回整份 blob"
        );
        assert_eq!(
            json_body(&refused)["error"]["code"],
            json!("range_not_satisfiable"),
            "Range {value}"
        );
    }

    // 不认识的 range-unit 按 RFC 9110 §14.2 忽略，回 200 全量。
    let other_unit = blob_download(&address, &run, &digest, Some("items=0-1"));
    assert_eq!(other_unit.status, 200);
    assert_eq!(other_unit.body, expected);
}

/// #1164：完整 GET 在客户端接受 gzip 时压缩；拒绝 gzip 或带 Range 的请求
/// 保持原文，Range 的字节偏移与 Content-Range 始终按原文表示计算。
#[test]
fn a_run_blob_download_compresses_negotiated_full_responses() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    put_big_flow(&address);
    let run = start_big(&address);
    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    let digest = blob_digest(&finished["nodes"]["big"]);
    let expected = serde_json::to_vec(&big_value()).expect("blob bytes");
    let path = format!("/api/v1/runs/{run}/blobs/{digest}");

    let compressed = raw_request_with(
        &address,
        "GET",
        &path,
        "",
        b"",
        &[("Accept-Encoding", "gzip")],
    );
    assert_eq!(compressed.status, 200);
    assert_eq!(raw_header(&compressed, "content-encoding"), Some("gzip"));
    assert_eq!(
        raw_header_values(&compressed, "vary"),
        vec!["Accept-Encoding"]
    );
    assert!(raw_header(&compressed, "accept-ranges").is_none());
    assert!(raw_header(&compressed, "content-range").is_none());
    let length = raw_header(&compressed, "content-length")
        .and_then(|value| value.parse::<u64>().ok())
        .expect("compressed content-length");
    assert_eq!(length, compressed.body.len() as u64);
    assert!(
        length < expected.len() as u64,
        "压缩后应比原文小: {length} >= {}",
        expected.len()
    );
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(&compressed.body[..])
        .read_to_end(&mut decoded)
        .expect("gunzip blob");
    assert_eq!(decoded, expected);

    let declined = raw_request_with(
        &address,
        "GET",
        &path,
        "",
        b"",
        &[("Accept-Encoding", "gzip;q=0")],
    );
    assert_eq!(declined.status, 200);
    assert!(raw_header(&declined, "content-encoding").is_none());
    assert_eq!(raw_header(&declined, "accept-ranges"), Some("bytes"));
    assert_eq!(declined.body, expected);

    let ranged = raw_request_with(
        &address,
        "GET",
        &path,
        "",
        b"",
        &[("Accept-Encoding", "gzip"), ("Range", "bytes=100-199")],
    );
    assert_eq!(ranged.status, 206);
    assert!(raw_header(&ranged, "content-encoding").is_none());
    assert_eq!(
        raw_header(&ranged, "content-range"),
        Some(format!("bytes 100-199/{}", expected.len()).as_str())
    );
    assert_eq!(ranged.body, &expected[100..200]);

    let unsatisfiable = format!("bytes={}-", expected.len());
    let refused = raw_request_with(
        &address,
        "GET",
        &path,
        "",
        b"",
        &[("Accept-Encoding", "gzip"), ("Range", unsatisfiable.as_str())],
    );
    assert_eq!(refused.status, 416);
    assert!(raw_header(&refused, "content-encoding").is_none());
    assert_eq!(
        raw_header(&refused, "content-range"),
        Some(format!("bytes */{}", expected.len()).as_str())
    );
    assert_eq!(
        json_body(&refused)["error"]["code"],
        json!("range_not_satisfiable")
    );
}

/// #1164：压缩后不比原文小时回退原文；用 `flow_output_inline_bytes = 0`
/// 让一个很小的输出也走 blob，gzip 头与尾会使压缩结果反而更大。
#[test]
fn a_run_blob_download_falls_back_when_gzip_is_not_smaller() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("flow_output_inline_bytes = 0\n");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "small", &small_value_flow("small"), None).status,
        200
    );
    let started = start_run(&address, "small", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    let digest = blob_digest(&finished["nodes"]["small"]);
    let expected = serde_json::to_vec(&small_value_flow("small")["graph"]["nodes"][0]["out"])
        .expect("blob bytes");
    assert_eq!(expected, br#"{"text":"ok"}"#);
    let path = format!("/api/v1/runs/{run}/blobs/{digest}");

    let response = raw_request_with(
        &address,
        "GET",
        &path,
        "",
        b"",
        &[("Accept-Encoding", "gzip")],
    );
    assert_eq!(response.status, 200);
    assert!(raw_header(&response, "content-encoding").is_none());
    assert_eq!(raw_header(&response, "accept-ranges"), Some("bytes"));
    assert_eq!(
        raw_header_values(&response, "vary"),
        vec!["Accept-Encoding"]
    );
    assert_eq!(
        raw_header(&response, "content-length").and_then(|value| value.parse::<u64>().ok()),
        Some(expected.len() as u64)
    );
    assert_eq!(response.body, expected);
}

/// #798：删除/清空 run 时连同 `<run>/blobs/` 一起删，blob 不跨 run 回收。
#[test]
fn deleting_or_clearing_a_run_removes_its_blobs() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    put_big_flow(&address);
    // 单条删除。
    let run = start_big(&address);
    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    let digest = blob_digest(&finished["nodes"]["big"]);
    let dir = sandbox.data.join("run").join("flow").join(&run);
    assert!(dir.join("blobs").is_dir(), "{}", dir.display());
    let deleted = request(&address, "DELETE", &format!("/api/v1/runs/{run}"), "", b"");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert!(!dir.exists(), "run 目录应连同 blobs 一起删除");
    assert_eq!(blob_endpoint(&address, &run, &digest).status, 404);

    // 按流清空已结束 run。
    let run = start_big(&address);
    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    let digest = blob_digest(&finished["nodes"]["big"]);
    let dir = sandbox.data.join("run").join("flow").join(&run);
    assert!(dir.join("blobs").is_dir());
    let cleared = request(&address, "DELETE", "/api/v1/flows/big/runs", "", b"");
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert!(!dir.exists(), "清空应连同 blobs 一起删除");
    assert_eq!(blob_endpoint(&address, &run, &digest).status, 404);
}

/// #801：big 节点的输出先以 blob 出现，人工闸门之后 run 终态按
/// `flow_retention_step_output = drop` 把它删掉（写 `output.pruned`、视图
/// `pruned: true`、blob 端点 404），run 最终输出（小对象）保留。
fn big_then_human_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "big", "kind": "value", "out": {"text": "x".repeat(BIG_CHARS)}},
                {"id": "ask", "kind": "human", "form": {"schema": {
                    "type": "object", "properties": {}
                }}},
                {"id": "reply", "kind": "value", "out": {"done": true}}
            ],
            "edges": [{"from": "big", "to": "ask"}, {"from": "ask", "to": "reply"}]
        }
    })
}

fn write_retention_conf(sandbox: &Sandbox) -> std::path::PathBuf {
    let conf = sandbox.config.join("retention.conf");
    fs::write(
        &conf,
        "bind = 127.0.0.1:0\nprofile = server\nmem_budget_bytes = 2147483648\nflow_retention_step_output = drop\n",
    )
    .expect("write retention conf");
    conf
}

#[test]
fn a_pruned_output_is_flagged_in_the_view_and_its_blob_is_a_404() {
    let mut sandbox = Sandbox::new();
    let conf = write_retention_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "big", &big_then_human_flow("big"), None).status,
        200
    );

    let started = start_run(&address, "big", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_run(&sandbox, &address, &run, "paused");
    assert_eq!(paused["pause_reason"], json!("wait_input"));
    // 终态之前 big 的输出还在：blob 引用可读。
    let digest = blob_digest(&paused["nodes"]["big"]);
    let before = blob_endpoint(&address, &run, &digest);
    assert_eq!(before.status, 200, "{}", before.body);
    let wait_id = paused["wait_id"].as_str().expect("wait_id").to_string();
    let submitted = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/submit"),
        "application/json",
        &body(&json!({"wait_id": wait_id, "values": {}})),
    );
    assert_eq!(submitted.status, 202, "{}", submitted.body);

    wait_for_run(&sandbox, &address, &run, "succeeded");
    let finished = wait_for_pruned(&sandbox, &address, &run, "big");
    assert_eq!(finished["pruned"], json!(true), "{finished}");
    let big = &finished["nodes"]["big"];
    assert_eq!(big["pruned"], json!(true), "{big}");
    assert!(big.get("blob").is_none() || big["blob"].is_null(), "{big}");
    assert!(
        big["preview"]
            .as_str()
            .is_some_and(|preview| !preview.is_empty()),
        "preview 保留（v1 口径）：{big}"
    );
    assert_eq!(
        view_output(&finished),
        json!({"done": true}),
        "run 输出保留"
    );
    // prune 事件先落盘、blob 文件随后回收；控制面投影可能先看到 pruned，
    // 因此有界等待端点转 404，避免把 GC 的短窗口当成失败。
    wait_until_within(
        &sandbox,
        "pruned blob was never removed",
        Duration::from_secs(5),
        || blob_endpoint(&address, &run, &digest).status == 404,
        || {
            format!(
                "last status: {}",
                blob_endpoint(&address, &run, &digest).status
            )
        },
    );
}

/// `flow_retention_loop_items = none`：迭代边界（map 每项 / recursion 每帧）
/// 释放 item 输出（#816）。
fn write_iteration_retention_conf(sandbox: &Sandbox) -> std::path::PathBuf {
    let conf = sandbox.config.join("iteration-retention.conf");
    fs::write(
        &conf,
        "bind = 127.0.0.1:0\nprofile = server\nmem_budget_bytes = 2147483648\nflow_retention_loop_items = none\n",
    )
    .expect("write iteration retention conf");
    conf
}

/// 迭代构造里一个 big 节点 → human 闸门 → 小输出：暂停时可以读 blob，
/// 提交后构造到边界按 `loop_items` 释放 item 输出。
fn iteration_blob_flow(id: &str, mode: &str) -> Value {
    let body = json!({
        "nodes": [
            {"id": "big", "kind": "value", "out": {"text": "x".repeat(BIG_CHARS)}},
            {
                "id": "ask",
                "kind": "human",
                "form": {"schema": {"type": "object", "properties": {}}}
            },
            {"id": "done", "kind": "value", "out": {"ok": true}}
        ],
        "edges": [{"from": "big", "to": "ask"}, {"from": "ask", "to": "done"}]
    });
    let (node, edges) = if mode == "map" {
        (
            json!({
                "id": "it",
                "kind": "region",
                "mode": "map",
                "over": [0],
                "out": {"ok": true},
                "body": body
            }),
            json!([]),
        )
    } else {
        (
            json!({
                "id": "it",
                "kind": "recursion",
                "mode": "iterate",
                "in": {"n": 0},
                "max": 2,
                "until": {"$ge": [{"$from": "/frame/input/n"}, 0]},
                "out": {"ok": true},
                "body": body
            }),
            json!([{"from": "it", "to": "it"}]),
        )
    };
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": [node], "edges": edges}
    })
}

#[test]
fn iteration_pruned_outputs_are_flagged_in_the_view_and_their_blobs_are_404() {
    let mut sandbox = Sandbox::new();
    let conf = write_iteration_retention_conf(&sandbox);
    sandbox.start_daemon_with_conf(&conf);
    let address = sandbox.wait_for_http();

    for (flow, mode, want_output) in [
        ("map-prune", "map", json!([{"ok": true}])),
        ("rec-prune", "recursion", json!({"ok": true})),
    ] {
        assert_eq!(
            put_definition(&address, flow, &iteration_blob_flow(flow, mode), None).status,
            200
        );
        let started = start_run(&address, flow, json!({}));
        assert_eq!(started.status, 202, "{}", started.body);
        let run = started.body["run_id"].as_str().expect("run_id").to_string();
        let paused = wait_for_run(&sandbox, &address, &run, "paused");
        assert_eq!(paused["pause_reason"], json!("wait_input"), "{paused}");
        let frame = "it#1";
        assert_eq!(
            paused["pause_node"],
            json!(format!("{frame}/ask")),
            "{paused}"
        );
        // 暂停时 item 输出还没释放：blob 引用可读，pruned 未置位（false 不序列化）。
        let big_key = format!("{frame}/big");
        let paused_big = &paused["nodes"][big_key.as_str()];
        assert!(
            paused_big["blob"].is_object(),
            "暂停时 blob 引用应还在：{paused_big}"
        );
        assert!(
            paused_big.get("pruned").is_none() || paused_big["pruned"] == json!(false),
            "{paused_big}"
        );
        let digest = blob_digest(paused_big);
        assert_eq!(blob_endpoint(&address, &run, &digest).status, 200);

        let wait_id = paused["wait_id"].as_str().expect("wait_id").to_string();
        let submitted = request(
            &address,
            "POST",
            &format!("/api/v1/runs/{run}/submit"),
            "application/json",
            &body(&json!({"wait_id": wait_id, "values": {}})),
        );
        assert_eq!(submitted.status, 202, "{}", submitted.body);

        wait_for_run(&sandbox, &address, &run, "succeeded");
        let finished = wait_for_pruned(&sandbox, &address, &run, &big_key);
        assert_eq!(finished["pruned"], json!(true), "{finished}");
        let big = &finished["nodes"][big_key.as_str()];
        assert_eq!(big["pruned"], json!(true), "{big}");
        assert!(big.get("blob").is_none() || big["blob"].is_null(), "{big}");
        assert!(
            big["preview"]
                .as_str()
                .is_some_and(|preview| !preview.is_empty()),
            "preview 保留（v1 口径）：{big}"
        );
        assert_eq!(view_output(&finished), want_output, "{finished}");
        // 文件已按迭代边界的 prune 事件回收；GC 在事件落盘之后，短窗口内有界等。
        wait_until_within(
            &sandbox,
            "iteration-pruned blob was never removed",
            Duration::from_secs(5),
            || blob_endpoint(&address, &run, &digest).status == 404,
            || {
                format!(
                    "last status: {}",
                    blob_endpoint(&address, &run, &digest).status
                )
            },
        );
    }
}

/// 删除定义会连同该流的终态 run 一起删：run 视图 404、journal/快照/blob
/// 消失；再删一次是 404，不会误删别的流。
#[test]
fn deleting_a_definition_removes_its_finished_runs_and_journals() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "hello", &big_value_flow("hello"), None).status,
        200
    );

    let mut runs = Vec::new();
    let mut digests = Vec::new();
    for _ in 0..2 {
        let started = start_run(&address, "hello", json!({}));
        assert_eq!(started.status, 202, "{}", started.body);
        let run = started.body["run_id"].as_str().expect("run_id").to_string();
        let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
        digests.push(blob_digest(&finished["nodes"]["big"]));
        runs.push(run);
    }
    let runs_dir = sandbox.data.join("run").join("flow");
    for run in &runs {
        assert!(
            runs_dir.join(format!("{run}.journal.meta")).is_file(),
            "{run} journal meta"
        );
        assert!(
            runs_dir.join(format!("{run}.flow.json")).is_file(),
            "{run} 快照"
        );
        assert!(runs_dir.join(run).join("blobs").is_dir(), "{run} blob 目录");
    }

    let deleted = request(&address, "DELETE", "/api/v1/flows/hello", "", b"");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(deleted.body["deleted"], json!(true), "{}", deleted.body);
    assert_eq!(deleted.body["runs_deleted"], json!(2), "{}", deleted.body);
    for (run, digest) in runs.iter().zip(&digests) {
        assert_eq!(
            request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").status,
            404
        );
        assert!(
            !runs_dir.join(format!("{run}.journal.meta")).exists(),
            "{run} journal 应删除"
        );
        assert!(
            !runs_dir.join(format!("{run}.flow.json")).exists(),
            "{run} 快照应删除"
        );
        assert!(!runs_dir.join(run).exists(), "{run} blob 目录应删除");
        assert_eq!(
            blob_endpoint(&address, run, digest).status,
            404,
            "{run} blob 端点"
        );
    }
    assert!(run_ids(&address, "hello").is_empty());
    assert_eq!(definition(&address, "hello").status, 404);
    assert_eq!(
        request(&address, "DELETE", "/api/v1/flows/hello", "", b"").status,
        404
    );
}

/// 损坏/无法解析的定义也应该能删掉：存在性按文件 stat 判断，不解析内容。
#[test]
fn a_corrupt_definition_can_still_be_deleted() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let flows = sandbox.data.join("flows");
    fs::create_dir_all(&flows).expect("flows dir");
    fs::write(flows.join("broken.json"), b"{ not json").expect("corrupt definition");

    let deleted = request(&address, "DELETE", "/api/v1/flows/broken", "", b"");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(deleted.body["runs_deleted"], json!(0), "{}", deleted.body);
    assert!(!flows.join("broken.json").exists());
    assert_eq!(definition(&address, "broken").status, 404);
}

/// 定义文件已经不存在时 DELETE 是 404，且不能顺手清掉同 id 的孤儿 run。
#[test]
fn a_missing_definition_does_not_delete_its_orphan_runs() {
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
    wait_for_run(&sandbox, &address, &run, "succeeded");

    fs::remove_file(sandbox.data.join("flows").join("hello.json"))
        .expect("remove definition outside the API");
    let missing = request(&address, "DELETE", "/api/v1/flows/hello", "", b"");
    assert_eq!(missing.status, 404, "{}", missing.body);
    assert_eq!(
        request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").status,
        200
    );
    assert!(
        sandbox
            .data
            .join("run")
            .join("flow")
            .join(format!("{run}.journal.meta"))
            .is_file(),
        "孤儿 run 的 journal 不该被 404 顺手删掉"
    );
}

/// 有未结束的 run 时删除定义被拒绝：定义与 run 都不动；取消后再删成功。
#[test]
fn deleting_a_definition_with_an_unfinished_run_is_refused() {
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
    wait_for_run(&sandbox, &address, &run, "paused");

    let refused = request(&address, "DELETE", "/api/v1/flows/gate", "", b"");
    assert_eq!(refused.status, 409, "{}", refused.body);
    assert_eq!(
        refused.body["error"]["code"], "conflict",
        "{}",
        refused.body
    );
    let detail = refused.body["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("{}", refused.body));
    assert!(detail.contains(&run), "{detail}");
    assert_eq!(definition(&address, "gate").status, 200);
    assert_eq!(
        request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").status,
        200
    );

    let cancelled = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/cancel?reason=test"),
        "application/json",
        b"{}",
    );
    assert_eq!(cancelled.status, 202, "{}", cancelled.body);
    wait_for_run(&sandbox, &address, &run, "cancelled");

    let deleted = request(&address, "DELETE", "/api/v1/flows/gate", "", b"");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(deleted.body["runs_deleted"], json!(1), "{}", deleted.body);
    assert_eq!(
        request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").status,
        404
    );
    assert_eq!(definition(&address, "gate").status, 404);
}
