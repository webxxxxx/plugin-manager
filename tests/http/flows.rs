//! Orchestration routes (#501): the console's roster, run records, manual
//! trigger and cancel.
//!
//! The module is cfg-gated by `tests/http.rs`: an http-only build has no
//! orchestration, so these routes legitimately answer 404 and the tests would
//! measure the gate instead of the behavior.
#![cfg(feature = "flow")]

use super::*;

fn flow_definition(id: &str, desc: &str, entry: Option<Value>) -> Value {
    let mut flow = json!({
        "steps": [{"id": "ping", "target": "svc.version"}],
        "triggers": [{"id": "every-hour", "kind": "interval", "every_secs": 3600}]
    });
    if let Some(entry) = entry {
        flow["capability"] = entry;
    }
    json!({
        "schema": 1,
        "id": id,
        "version": "1.0.0",
        "desc": desc,
        "flow": flow
    })
}

fn write_flow_steps(sandbox: &Sandbox, id: &str, desc: &str, steps: Value, entry: Option<Value>) {
    let mut flow = json!({"steps": steps});
    if let Some(entry) = entry {
        flow["capability"] = entry;
    }
    let path = sandbox.config.join("services.d").join(format!("{id}.json"));
    fs::write(
        path,
        serde_json::to_vec(&json!({
            "schema": 1,
            "id": id,
            "version": "1.0.0",
            "desc": desc,
            "flow": flow
        }))
        .expect("definition"),
    )
    .expect("write flow definition");
}

fn write_flow(sandbox: &Sandbox, id: &str, desc: &str, entry: Option<Value>) {
    let path = sandbox.config.join("services.d").join(format!("{id}.json"));
    fs::write(
        path,
        serde_json::to_vec(&flow_definition(id, desc, entry)).expect("definition"),
    )
    .expect("write flow definition");
}

fn digest_entry() -> Value {
    json!({
        "name": "digest",
        "desc": "汇总一周",
        "output": "ping",
        "inputSchema": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]},
        "effect": "read",
        "idempotent": true
    })
}

fn roster_has(address: &str, id: &str, state: &str) -> bool {
    let roster = request(address, "GET", "/api/v1/flows", "", b"");
    roster.status == 200
        && roster.body["flows"]
            .as_array()
            .and_then(|flows| flows.iter().find(|flow| flow["id"] == id))
            .map(|flow| flow["state"] == state)
            .unwrap_or(false)
}

/// The roster is a control-plane projection: boot starts an enabled flow, so
/// the page can show `running` without asking the flow itself.
fn wait_for_state(sandbox: &Sandbox, address: &str, id: &str, state: &str) {
    wait_until_within(
        sandbox,
        &format!("flow {id} never reached {state}"),
        Duration::from_secs(20),
        || roster_has(address, id, state),
        || {
            let roster = request(address, "GET", "/api/v1/flows", "", b"");
            format!("last roster: {}", roster.body)
        },
    );
}

#[test]
fn the_roster_lists_flows_with_their_entry_and_triggers() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    write_flow(&sandbox, "sweep", "只看触发器", None);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");

    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    assert_eq!(roster.status, 200, "{}", roster.body);
    let flows = roster.body["flows"].as_array().expect("flows");
    assert_eq!(flows.len(), 2, "{}", roster.body);
    assert_eq!(flows[0]["id"], "digest", "sorted by id");
    assert_eq!(flows[0]["desc"], "汇总一周");
    assert_eq!(flows[0]["state"], "running");
    assert_eq!(flows[0]["enabled"], true);
    assert_eq!(flows[0]["entry"]["name"], "digest");
    assert_eq!(
        flows[0]["entry"]["inputSchema"]["properties"]["city"]["type"],
        "string"
    );
    assert_eq!(flows[0]["triggers"][0]["id"], "every-hour");
    assert_eq!(flows[0]["triggers"][0]["kind"], "interval");
    assert!(
        flows[0]["triggers"][0]["next_at"].is_u64(),
        "{}",
        roster.body
    );
    assert!(flows[0]["next_at"].is_u64(), "{}", roster.body);

    assert_eq!(flows[1]["id"], "sweep");
    assert!(flows[1]["entry"].is_null(), "{}", roster.body);
    assert_eq!(flows[1]["triggers"][0]["kind"], "interval");

    // A stopped flow is still listed, with no armed trigger.
    let stopped = request(&address, "POST", "/api/v1/services/sweep/stop", "", b"");
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    let sweep = &roster.body["flows"][1];
    assert_eq!(sweep["state"], "stopped", "{}", roster.body);
    assert_eq!(sweep["triggers"], json!([]), "{}", roster.body);
    assert_eq!(
        sweep["declared_triggers"][0]["id"], "every-hour",
        "the editor still sees the declared trigger while stopped: {}",
        roster.body
    );
    assert!(sweep["next_at"].is_null(), "{}", roster.body);
}

#[test]
fn a_paused_gate_run_can_be_approved_through_the_console_route() {
    let mut sandbox = Sandbox::new();
    write_flow_steps(
        &sandbox,
        "gated",
        "gated",
        json!([{"id": "ping", "target": "svc.version", "gate": true}]),
        None,
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "gated", "running");

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/gated/trigger",
        "application/json",
        b"{}",
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");

    wait_until_within(
        &sandbox,
        &format!("run {run} never paused at the gate"),
        Duration::from_secs(20),
        || request(&address, "GET", &detail_url, "", b"").body["state"] == "paused",
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            format!("last record: {}", response.body)
        },
    );
    let paused = request(&address, "GET", &detail_url, "", b"");
    assert_eq!(paused.body["gate_step"], "ping", "{}", paused.body);
    assert!(
        paused.body["paused_at"]
            .as_str()
            .is_some_and(|at| !at.is_empty()),
        "{}",
        paused.body
    );

    let approved = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/approve"),
        "application/json",
        br#"{"note":"looks good"}"#,
    );
    assert_eq!(approved.status, 200, "{}", approved.body);
    assert_eq!(approved.body["run"], run.as_str());
    assert_eq!(approved.body["state"], "running", "{}", approved.body);

    wait_until_within(
        &sandbox,
        &format!("run {run} never left paused"),
        Duration::from_secs(20),
        || request(&address, "GET", &detail_url, "", b"").body["state"] != "paused",
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            format!("last record: {}", response.body)
        },
    );
    let done = request(&address, "GET", &detail_url, "", b"");
    assert_eq!(done.body["approve_note"], "looks good", "{}", done.body);
    assert!(done.body["approved_at"].as_str().is_some(), "{}", done.body);

    // The gate is one-shot: approving the same finished run is a conflict.
    let again = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/approve"),
        "application/json",
        b"{}",
    );
    assert_eq!(again.status, 409, "{}", again.body);

    let missing = request(
        &address,
        "POST",
        "/api/v1/runs/nope/approve",
        "application/json",
        b"{}",
    );
    assert_eq!(missing.status, 404, "{}", missing.body);

    let bad_note = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/approve"),
        "application/json",
        br#"{"note": 7}"#,
    );
    assert_eq!(bad_note.status, 400, "{}", bad_note.body);
}

#[test]
fn a_manual_trigger_queues_a_run_and_the_record_reports_its_steps() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/digest/trigger",
        "application/json",
        br#"{"input":{"city":"shanghai"}}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    assert_eq!(queued.body["state"], "queued");

    let listed = request(&address, "GET", "/api/v1/runs", "", b"");
    assert_eq!(listed.status, 200, "{}", listed.body);
    let records = listed.body["runs"].as_array().expect("runs");
    let record = records
        .iter()
        .find(|record| record["id"] == run.as_str())
        .unwrap_or_else(|| panic!("the queued run is missing: {}", listed.body));
    assert_eq!(record["flow"], "digest");
    assert_eq!(record["trigger"]["kind"], "manual");

    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        &sandbox,
        &format!("run {run} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            !matches!(response.body["state"].as_str(), Some("queued" | "running"))
        },
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            format!("last record: {}", response.body)
        },
    );
    let finished = request(&address, "GET", &detail_url, "", b"");
    assert_eq!(finished.status, 200, "{}", finished.body);
    let detail = finished.body;
    assert_eq!(detail["state"], "succeeded", "{detail}");
    assert_eq!(detail["steps"][0]["id"], "ping");
    assert_eq!(detail["steps"][0]["state"], "succeeded", "{detail}");
    assert!(
        detail["steps"][0].get("detail").is_none(),
        "a step that did not fail carries no failure detail: {detail}"
    );
    assert!(detail["finished_at"].is_string(), "{detail}");
    assert_eq!(
        detail["input_preview"], "{\"city\":\"shanghai\"}",
        "the run detail carries the input preview: {detail}"
    );
    assert_eq!(detail["input_truncated"], false, "{detail}");
    assert!(
        detail.get("input_blob").is_none(),
        "a short input keeps no blob: {detail}"
    );
    let input = request(
        &address,
        "GET",
        &format!("/api/v1/runs/{run}/input"),
        "",
        b"",
    );
    assert_eq!(input.status, 200, "{}", input.body);
    assert_eq!(input.body["run"], run.as_str(), "{}", input.body);
    assert_eq!(input.body["input"], json!({"city": "shanghai"}));
}

/// 慢内建步骤不能再卡住管理面（#549）：daemon 在事件循环里同步跑 `url.get`
/// 时，控制台的 `GET /api/v1/flows` 会和 step 一起挂住，运行详情框因此弹不出来。
#[test]
fn a_slow_builtin_step_does_not_stall_the_management_plane() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let port = listener.local_addr().expect("addr").port();
    let server = std::thread::spawn(move || {
        let (socket, _) = listener.accept().expect("accept");
        std::thread::sleep(Duration::from_millis(1500));
        drop(socket);
    });

    let mut sandbox = Sandbox::new();
    let path = sandbox.config.join("services.d").join("slow.json");
    let flow = json!({
        "schema": 1,
        "id": "slow",
        "version": "1.0.0",
        "desc": "慢步骤",
        "flow": {
            "steps": [{
                "id": "hang",
                "target": "url.get",
                "timeout": 5,
                "input": {
                    "url": format!("http://127.0.0.1:{port}/"),
                    "timeout_ms": 5000
                }
            }]
        }
    });
    fs::write(path, serde_json::to_vec(&flow).expect("definition")).expect("write flow definition");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "slow", "running");

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/slow/trigger",
        "application/json",
        br#"{}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");

    // 每轮都走两次管理请求：roster 与 run detail。慢步骤在途时任何一次都不能
    // 等它；等到 run 结束为止，记录最坏的一次。
    let mut worst = Duration::ZERO;
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let finished = loop {
        let started = std::time::Instant::now();
        let roster = request(&address, "GET", "/api/v1/flows", "", b"");
        worst = worst.max(started.elapsed());
        assert_eq!(roster.status, 200, "{}", roster.body);
        let started = std::time::Instant::now();
        let detail = request(&address, "GET", &detail_url, "", b"").body;
        worst = worst.max(started.elapsed());
        if !matches!(detail["state"].as_str(), Some("queued" | "running")) {
            break detail;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "run {run} never finished; worst management wait {worst:?}; last: {detail}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        worst < Duration::from_millis(1000),
        "a management request waited for the slow step: {worst:?}"
    );
    assert_eq!(finished["steps"][0]["state"], "failed", "{finished}");
    assert_eq!(
        finished["steps"][0]["class"], "implementation_error",
        "a server that closes without a response is an implementation error: {finished}"
    );
    server.join().expect("server");
}

/// 控制台目前只能看到失败步骤的类别；真正能指导修复的是 detail。
/// 记录里两者都要有，成功步骤不得残留旧 detail。
#[test]
fn a_failed_step_reports_its_detail_in_the_run_record() {
    let mut sandbox = Sandbox::new();
    let path = sandbox.config.join("services.d").join("broken.json");
    let flow = json!({
        "schema": 1,
        "id": "broken",
        "version": "1.0.0",
        "desc": "失败步骤",
        "flow": {
            "steps": [{"id": "boom", "target": "file.read", "input": {"path": "missing.txt"}}]
        }
    });
    fs::write(path, serde_json::to_vec(&flow).expect("definition")).expect("write flow definition");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "broken", "running");

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/broken/trigger",
        "application/json",
        br#"{}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        &sandbox,
        &format!("run {run} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            !matches!(response.body["state"].as_str(), Some("queued" | "running"))
        },
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            format!("last record: {}", response.body)
        },
    );

    let detail = request(&address, "GET", &detail_url, "", b"").body;
    assert_eq!(detail["state"], "failed", "{detail}");
    assert_eq!(detail["steps"][0]["state"], "failed", "{detail}");
    // #693/#695：重跑计划只读 journal。
    let retry = &detail["retry"];
    assert_eq!(retry["eligible"], true, "{detail}");
    let planned = retry["steps"].as_array().expect("retry steps");
    assert_eq!(planned[0]["id"], "boom", "{detail}");
    let resumed = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/resume"),
        "application/json",
        br#"{"from":"boom"}"#,
    );
    assert_eq!(resumed.status, 200, "{}", resumed.body);
    assert_ne!(
        resumed.body["run_id"].as_str(),
        Some(run.as_str()),
        "resume produces a new run"
    );
    assert_eq!(detail["steps"][0]["class"], "implementation_error");
    assert!(
        detail["steps"][0]["detail"]
            .as_str()
            .is_some_and(|text| text.contains("file not found under any root: missing.txt")),
        "the run record must carry the failure detail: {detail}"
    );
}

/// #518/#693 的控制台重试入口：失败的 run 从失败步骤 resume，已完成的祖先
/// 沿用 journal 记录，失败步及其后续步骤重新执行。
#[test]
fn a_failed_run_can_resume_from_the_failed_step() {
    let mut sandbox = Sandbox::new();
    let path = sandbox.config.join("services.d").join("resume.json");
    let flow = json!({
        "schema": 1,
        "id": "resume",
        "version": "1.0.0",
        "desc": "journal 重试",
        "flow": {
            "steps": [
                {"id": "first", "target": "svc.version"},
                {
                    "id": "second",
                    "target": "file.read",
                    "needs": ["first"],
                    "input": {"path": "missing.txt"}
                }
            ]
        }
    });
    fs::write(path, serde_json::to_vec(&flow).expect("definition")).expect("write flow definition");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "resume", "running");

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/resume/trigger",
        "application/json",
        br#"{}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        &sandbox,
        &format!("run {run} never failed"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            response.body["state"] == "failed"
        },
        || {
            format!(
                "last run: {}",
                request(&address, "GET", &detail_url, "", b"").body
            )
        },
    );
    let detail = request(&address, "GET", &detail_url, "", b"").body;
    let retry = &detail["retry"];
    assert_eq!(retry["eligible"], true, "{detail}");
    let planned = retry["steps"].as_array().expect("retry steps");
    assert_eq!(planned.len(), 1, "{detail}");
    assert_eq!(planned[0]["id"], "second", "{detail}");
    assert_eq!(planned[0]["rerun"], json!(["second"]), "{detail}");
    assert_eq!(planned[0]["force"], json!([]), "{detail}");
    assert!(planned[0]["reason"].is_null(), "{detail}");

    let resumed = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/resume"),
        "application/json",
        br#"{"from":"second"}"#,
    );
    assert_eq!(resumed.status, 200, "{}", resumed.body);
    let resumed_id = resumed.body["run_id"]
        .as_str()
        .expect("resumed run id")
        .to_string();
    assert_ne!(resumed_id, run);
    assert_eq!(resumed.body["resumed_from"], run.as_str());

    let resumed_url = format!("/api/v1/runs/{resumed_id}");
    wait_until_within(
        &sandbox,
        &format!("resumed run {resumed_id} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &resumed_url, "", b"");
            !matches!(response.body["state"].as_str(), Some("queued" | "running"))
        },
        || {
            format!(
                "last resumed run: {}",
                request(&address, "GET", &resumed_url, "", b"").body
            )
        },
    );
    let resumed_detail = request(&address, "GET", &resumed_url, "", b"").body;
    assert_eq!(resumed_detail["resumed_from"], run.as_str());
    assert_eq!(
        resumed_detail["steps"][0]["id"], "first",
        "{resumed_detail}"
    );
    assert_eq!(
        resumed_detail["steps"][0]["resumed"], true,
        "the completed ancestor is inherited: {resumed_detail}"
    );
    assert_eq!(
        resumed_detail["steps"][1]["id"], "second",
        "{resumed_detail}"
    );
    assert_eq!(
        resumed_detail["steps"][1]["state"], "failed",
        "the resumed step runs again: {resumed_detail}"
    );
}

/// The console's run history: one record can be removed, and clearing a flow
/// removes the rest of its finished records without touching other flows.
#[test]
fn run_records_can_be_deleted_one_by_one_or_cleared_by_flow() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");

    let first = trigger_and_finish(&sandbox, &address, "digest");
    let second = trigger_and_finish(&sandbox, &address, "digest");

    let deleted = request(
        &address,
        "DELETE",
        &format!("/api/v1/runs/{first}"),
        "",
        b"",
    );
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(deleted.body["deleted"], true, "{}", deleted.body);
    let gone = request(&address, "GET", &format!("/api/v1/runs/{first}"), "", b"");
    assert_eq!(gone.status, 404, "{}", gone.body);
    let kept = request(&address, "GET", &format!("/api/v1/runs/{second}"), "", b"");
    assert_eq!(kept.status, 200, "{}", kept.body);

    let cleared = request(&address, "DELETE", "/api/v1/flows/digest/runs", "", b"");
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert!(
        cleared.body["removed"].as_u64().unwrap_or(0) >= 1,
        "{}",
        cleared.body
    );
    let gone = request(&address, "GET", &format!("/api/v1/runs/{second}"), "", b"");
    assert_eq!(gone.status, 404, "{}", gone.body);

    let missing = request(&address, "DELETE", "/api/v1/runs/r-nope", "", b"");
    assert_eq!(missing.status, 404, "{}", missing.body);
}

/// Queue one manual run and wait for its terminal record. The caller gets the
/// id so a delete test can target one of several runs.
fn trigger_and_finish(sandbox: &Sandbox, address: &str, flow: &str) -> String {
    let queued = request(
        address,
        "POST",
        &format!("/api/v1/flows/{flow}/trigger"),
        "application/json",
        br#"{"input":{"city":"shanghai"}}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        sandbox,
        &format!("run {run} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(address, "GET", &detail_url, "", b"");
            !matches!(response.body["state"].as_str(), Some("queued" | "running"))
        },
        || {
            let response = request(address, "GET", &detail_url, "", b"");
            format!("last record: {}", response.body)
        },
    );
    run
}

#[test]
fn unknown_flows_runs_and_bad_input_are_refused() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");

    let missing_flow = request(
        &address,
        "POST",
        "/api/v1/flows/nope/trigger",
        "application/json",
        b"{}",
    );
    assert_eq!(missing_flow.status, 404, "{}", missing_flow.body);

    let missing_delete = request(&address, "DELETE", "/api/v1/flows/nope?force=1", "", b"");
    assert_eq!(missing_delete.status, 404, "{}", missing_delete.body);

    let missing_run = request(&address, "GET", "/api/v1/runs/r-nope", "", b"");
    assert_eq!(missing_run.status, 404, "{}", missing_run.body);

    let missing_input = request(&address, "GET", "/api/v1/runs/r-nope/input", "", b"");
    assert_eq!(missing_input.status, 404, "{}", missing_input.body);

    let cancel_missing = request(&address, "POST", "/api/v1/runs/r-nope/cancel", "", b"");
    assert_eq!(cancel_missing.status, 404, "{}", cancel_missing.body);

    let bad_input = request(
        &address,
        "POST",
        "/api/v1/flows/digest/trigger",
        "application/json",
        br#"{"input":3}"#,
    );
    assert_eq!(bad_input.status, 400, "{}", bad_input.body);

    let not_object = request(
        &address,
        "POST",
        "/api/v1/flows/digest/trigger",
        "application/json",
        br#"[1,2]"#,
    );
    assert_eq!(not_object.status, 400, "{}", not_object.body);
}

/// The console editor reads the whole document and writes it back through the
/// same upsert path the CLI uses (#536).
#[test]
fn a_flow_definition_can_be_read_and_replaced() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");

    let read = request(&address, "GET", "/api/v1/flows/digest/definition", "", b"");
    assert_eq!(read.status, 200, "{}", read.body);
    assert_eq!(read.body["id"], "digest");
    assert_eq!(read.body["file"], "services.d/digest.json");
    assert_eq!(read.body["definition"]["id"], "digest", "{}", read.body);
    assert_eq!(
        read.body["definition"]["flow"]["steps"][0]["target"],
        "svc.version"
    );

    let revision = read.body["revision"]
        .as_str()
        .expect("the definition carries a revision")
        .to_string();
    let mut updated = read.body["definition"].clone();
    updated["desc"] = json!("改过的描述");
    let saved = request_with(
        &address,
        "PUT",
        "/api/v1/flows/digest/definition",
        "application/json",
        &serde_json::to_vec(&updated).expect("json"),
        &[("If-Match", revision.as_str())],
    );
    assert_eq!(saved.status, 200, "{}", saved.body);

    // Replacing an existing definition without If-Match is refused; a stale
    // revision is refused the same way.
    let no_match = request(
        &address,
        "PUT",
        "/api/v1/flows/digest/definition",
        "application/json",
        &serde_json::to_vec(&updated).expect("json"),
    );
    assert_eq!(no_match.status, 409, "{}", no_match.body);
    let stale = request_with(
        &address,
        "PUT",
        "/api/v1/flows/digest/definition",
        "application/json",
        &serde_json::to_vec(&updated).expect("json"),
        &[("If-Match", revision.as_str())],
    );
    assert_eq!(stale.status, 409, "{}", stale.body);

    // #626: the top-level layout is editor metadata. Saving it must keep the
    // `flow` section byte-identical (journal binding) and only bump the
    // revision.
    let after = request(&address, "GET", "/api/v1/flows/digest/definition", "", b"");
    let revision = after.body["revision"]
        .as_str()
        .expect("revision after desc change")
        .to_string();
    let mut with_layout = after.body["definition"].clone();
    with_layout["layout"] = json!({
        "schema": 1,
        "positions": {"ping": {"x": 12, "y": 34}},
        "end": {"x": 300, "y": 34}
    });
    let saved_layout = request_with(
        &address,
        "PUT",
        "/api/v1/flows/digest/definition",
        "application/json",
        &serde_json::to_vec(&with_layout).expect("json"),
        &[("If-Match", revision.as_str())],
    );
    assert_eq!(saved_layout.status, 200, "{}", saved_layout.body);
    let reread = request(&address, "GET", "/api/v1/flows/digest/definition", "", b"");
    assert_eq!(
        reread.body["definition"]["layout"]["positions"]["ping"]["x"],
        12
    );
    assert_eq!(
        reread.body["definition"]["flow"]["steps"][0]["target"], "svc.version",
        "layout save must not rewrite the flow section"
    );
    assert_ne!(
        reread.body["revision"], after.body["revision"],
        "layout is part of the editor revision"
    );
    assert_eq!(saved.body["replaced"], true, "{}", saved.body);
    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    assert_eq!(roster.body["flows"][0]["desc"], "改过的描述");

    // Upload-a-new-flow is the same write: the id in the document selects the
    // target file, so the console can PUT a definition it has never read.
    let mut uploaded = updated.clone();
    uploaded["id"] = json!("uploaded");
    uploaded["desc"] = json!("上传的流");
    let created = request(
        &address,
        "PUT",
        "/api/v1/flows/uploaded/definition",
        "application/json",
        &serde_json::to_vec(&uploaded).expect("json"),
    );
    assert_eq!(created.status, 200, "{}", created.body);
    assert_eq!(created.body["replaced"], false, "{}", created.body);
    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    assert!(
        roster.body["flows"]
            .as_array()
            .expect("flows")
            .iter()
            .any(|flow| flow["id"] == "uploaded" && flow["desc"] == "上传的流"),
        "{}",
        roster.body
    );

    // The path is authoritative: a body naming another flow must not land.
    let mut wrong = updated.clone();
    wrong["id"] = json!("other");
    let refused = request(
        &address,
        "PUT",
        "/api/v1/flows/digest/definition",
        "application/json",
        &serde_json::to_vec(&wrong).expect("json"),
    );
    assert_eq!(refused.status, 400, "{}", refused.body);
    let missing = request(&address, "GET", "/api/v1/flows/nope/definition", "", b"");
    assert_eq!(missing.status, 404, "{}", missing.body);
}

/// The console's row delete removes the definition through the same
/// `flow.delete` control method the CLI uses; `force=1` is the confirm the
/// console already collected, so a running flow is stopped and its runs are
/// cancelled instead of leaving a file behind (#542).
#[test]
fn a_flow_definition_can_be_deleted_through_the_console() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");

    let deleted = request(&address, "DELETE", "/api/v1/flows/digest?force=1", "", b"");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(deleted.body["deleted"], true, "{}", deleted.body);
    assert!(
        !sandbox
            .config
            .join("services.d")
            .join("digest.json")
            .exists(),
        "the definition file is removed"
    );
    let roster = request(&address, "GET", "/api/v1/flows", "", b"");
    assert!(
        roster.body["flows"]
            .as_array()
            .expect("flows")
            .iter()
            .all(|flow| flow["id"] != "digest"),
        "{}",
        roster.body
    );
}

/// `flows.log` is served as plain text for the console's log viewer, sharing
/// the `lines` / `level` query with the daemon and plugin log endpoints (#536).
#[test]
fn the_engine_log_is_served_to_the_console() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");
    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/digest/trigger",
        "application/json",
        br#"{"input":{"city":"shanghai"}}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        &sandbox,
        &format!("run {run} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            !matches!(response.body["state"].as_str(), Some("queued" | "running"))
        },
        || {
            format!(
                "last run: {}",
                request(&address, "GET", &detail_url, "", b"").body
            )
        },
    );
    let logs = raw_request(&address, "GET", "/api/v1/flows/logs?lines=50", "", b"");
    assert_eq!(logs.status, 200, "{:?}", logs.headers);
    assert_eq!(
        raw_header_values(&logs, "content-type"),
        vec!["text/plain; charset=utf-8"]
    );
    let text = String::from_utf8(logs.body).expect("utf-8 log");
    assert!(
        text.contains("run "),
        "the engine log should hold the run: {text}"
    );
    // #559: every flows.log line carries the shared level column, so the
    // console's level filter narrows the tail instead of passing everything.
    assert!(
        text.contains(" INFO  flows run "),
        "the engine log must use ADR-0022's line shape: {text}"
    );
    let info = raw_request(&address, "GET", "/api/v1/flows/logs?level=info", "", b"");
    assert_eq!(info.status, 200, "{:?}", info.headers);
    let info = String::from_utf8_lossy(&info.body).into_owned();
    assert!(
        info.contains(&format!("run {run} started")),
        "INFO keeps the run start: {info}"
    );
    let errors = raw_request(&address, "GET", "/api/v1/flows/logs?level=error", "", b"");
    assert_eq!(errors.status, 200, "{:?}", errors.headers);
    let errors = String::from_utf8_lossy(&errors.body).into_owned();
    assert!(
        !errors.contains(&format!("run {run}")),
        "ERROR must drop the INFO run lines: {errors}"
    );
    let bad_level = raw_request(&address, "GET", "/api/v1/flows/logs?level=loud", "", b"");
    assert_eq!(bad_level.status, 400, "{:?}", bad_level.headers);
}

/// The console's clear button sends DELETE to the same URL it tails. The clear
/// goes through the engine's own sink, so the reopened file is the one the
/// engine keeps writing into (#553); deleting the path instead would leave the
/// writer on a file no longer in the namespace (Windows: delete-pending).
#[test]
fn the_engine_log_can_be_cleared() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");
    // One manual run gives the engine something to log before the clear.
    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/digest/trigger",
        "application/json",
        br#"{"input":{"city":"shanghai"}}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        &sandbox,
        &format!("run {run} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            !matches!(response.body["state"].as_str(), Some("queued" | "running"))
        },
        || {
            format!(
                "last run: {}",
                request(&address, "GET", &detail_url, "", b"").body
            )
        },
    );
    let before = raw_request(&address, "GET", "/api/v1/flows/logs?lines=50", "", b"");
    assert_eq!(before.status, 200);
    let before = String::from_utf8_lossy(&before.body).into_owned();
    assert!(
        before.contains(&format!("run {run}")),
        "the engine log should hold the run: {before}"
    );

    let cleared = request(&address, "DELETE", "/api/v1/flows/logs", "", b"");
    assert_eq!(cleared.status, 200, "{:?}", cleared.body);
    assert_eq!(cleared.body["cleared"], "flows");
    assert!(
        cleared.body["files"].as_u64().unwrap_or(0) >= 1,
        "{:?}",
        cleared.body
    );

    // The clear writes its audit line through the sink it just reopened; no
    // pre-clear line survives.
    let after = raw_request(&address, "GET", "/api/v1/flows/logs?lines=50", "", b"");
    assert_eq!(after.status, 200);
    let after = String::from_utf8_lossy(&after.body).into_owned();
    assert!(after.contains("logs cleared: flows"), "{after}");
    assert!(!after.contains(&format!("run {run}")), "{after}");

    // A second clear proves the engine still holds a visible file, not a
    // deleted inode: it removes exactly the audit file and reopens once more.
    let again = request(&address, "DELETE", "/api/v1/flows/logs", "", b"");
    assert_eq!(again.status, 200, "{:?}", again.body);
    assert_eq!(again.body["files"], 1, "{:?}", again.body);
    let text =
        String::from_utf8_lossy(&raw_request(&address, "GET", "/api/v1/flows/logs", "", b"").body)
            .into_owned();
    assert_eq!(
        text.matches("logs cleared: flows").count(),
        1,
        "a second clear must drop the first audit line: {text}"
    );
}

/// #537: a flow folds the same plugin UI streams a browser uses. The steps
/// target `/plugin-ui/stream-panel/{token}/events` and `/ws`; the SSE step
/// replays one published notification, and the WS step records the
/// notification and the reply to its `tools/call`.
#[test]
fn a_flow_folds_the_plugin_ui_sse_and_ws_streams() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install();
    let key = SigningKey::from_bytes(&[0x5d; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let package = web_event_plugin_bundle(&key, "stream-panel");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    let started = request(
        &address,
        "POST",
        "/api/v1/services/stream-panel/start",
        "",
        b"",
    );
    assert_eq!(started.status, 200, "{}", started.body);

    // A browser gets this token from the console; the flow test mints the same
    // one and embeds the resulting URLs in the definition.
    let minted = request(
        &address,
        "POST",
        "/api/v1/plugins/stream-panel/ui-token",
        "",
        b"",
    );
    assert_eq!(minted.status, 200, "{}", minted.body);
    let token = minted.body["token"].as_str().expect("ui token");
    let base = format!("http://{address}/plugin-ui/stream-panel/{token}");
    assert!(minted.body["url"]
        .as_str()
        .unwrap_or("")
        .starts_with("/plugin-ui/"));
    let definition = json!({
        "schema": 1,
        "id": "stream-probe",
        "version": "1.0.0",
        "desc": "fold the plugin UI streams",
        "flow": {
            "const": {
                "sse_url": format!("{base}/events"),
                "ws_url": format!("{}/ws", base.replacen("http://", "ws://", 1))
            },
            "steps": [
                {"id": "emit", "target": "stream-panel.status", "timeout": 10, "input": {}},
                {
                    "id": "sse",
                    "target": "url.sse",
                    "needs": ["emit"],
                    "timeout": 10,
                    "input": {
                        "url": {"$from": "/const/sse_url"},
                        "last_event_id": "0",
                        "max_events": 1,
                        "timeout_ms": 5000
                    }
                },
                {
                    "id": "ws",
                    "target": "url.ws",
                    "needs": ["emit"],
                    "timeout": 10,
                    "input": {
                        "url": {"$from": "/const/ws_url"},
                        "max_messages": 2,
                        "timeout_ms": 5000,
                        "send": [r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"status","arguments":{}}}"#]
                    }
                }
            ],
            "capability": {
                "name": "run",
                "desc": "read both plugin UI streams",
                "output": "ws",
                "inputSchema": {"type": "object", "properties": {}},
                "effect": "write",
                "idempotent": false
            }
        }
    });
    let written = request(
        &address,
        "PUT",
        "/api/v1/flows/stream-probe/definition",
        "application/json",
        &serde_json::to_vec(&definition).expect("json"),
    );
    assert_eq!(written.status, 200, "{}", written.body);
    wait_until_within(
        &sandbox,
        "the uploaded flow never appeared in the roster",
        Duration::from_secs(10),
        || {
            let roster = request(&address, "GET", "/api/v1/flows", "", b"");
            roster.body["flows"]
                .as_array()
                .is_some_and(|flows| flows.iter().any(|flow| flow["id"] == "stream-probe"))
        },
        || {
            request(&address, "GET", "/api/v1/flows", "", b"")
                .body
                .to_string()
        },
    );

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/stream-probe/trigger",
        "application/json",
        b"{}",
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        &sandbox,
        &format!("run {run} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            !matches!(response.body["state"].as_str(), Some("queued" | "running"))
        },
        || {
            format!(
                "last run: {}",
                request(&address, "GET", &detail_url, "", b"").body
            )
        },
    );
    let finished = request(&address, "GET", &detail_url, "", b"");
    assert_eq!(finished.status, 200, "{}", finished.body);
    let detail = finished.body;
    assert_eq!(detail["state"], "succeeded", "{detail}");
    let steps = detail["steps"].as_array().expect("steps");
    let sse = steps
        .iter()
        .find(|step| step["id"] == "sse")
        .unwrap_or_else(|| panic!("the SSE step is missing: {detail}"));
    assert_eq!(sse["state"], "succeeded", "{sse}");
    let events = sse["events"].as_array().expect("sse events");
    assert!(
        !events.is_empty(),
        "the SSE step recorded no data event: {sse}"
    );
    assert!(
        events.iter().any(|event| event["kind"] == "data"
            && event["data"]
                .as_str()
                .is_some_and(|data| data.contains("pong-event"))),
        "the SSE event never reached the run record: {sse}"
    );
    let ws = steps
        .iter()
        .find(|step| step["id"] == "ws")
        .unwrap_or_else(|| panic!("the WS step is missing: {detail}"));
    assert_eq!(ws["state"], "succeeded", "{ws}");
    let messages = ws["events"].as_array().expect("ws events");
    assert!(
        messages.iter().any(|event| event["data"]
            .as_str()
            .is_some_and(|data| data.contains("notifications/message"))),
        "the plugin notification never reached the WS step: {ws}"
    );
    assert!(
        messages.iter().any(|event| event["data"]
            .as_str()
            .is_some_and(|data| data.contains("pong"))),
        "the tools/call reply never reached the WS step: {ws}"
    );
}

/// #555：并行分支里另一个失败步也会被 resume 重跑，effect 门必须覆盖它。
/// `left` 是幂等读（失败），`right` 是非幂等写（失败）；从 `left` resume
/// 不带 force 应 409（`right` 也会重跑），带 force 才创建新 run。
#[test]
fn a_parallel_failed_branch_is_effect_gated_by_the_resume() {
    let mut sandbox = Sandbox::new();
    let path = sandbox.config.join("services.d").join("parallel.json");
    let flow = json!({
        "schema": 1,
        "id": "parallel",
        "version": "1.0.0",
        "desc": "并行重试门",
        "flow": {
            "steps": [
                {"id": "first", "target": "svc.version"},
                {"id": "left", "target": "file.read", "needs": ["first"],
                 "input": {"path": "missing.txt"}},
                {"id": "right", "target": "file.write", "needs": ["first"],
                 "input": {"path": "escape/right.txt", "text": "right"}}
            ]
        }
    });
    fs::write(path, serde_json::to_vec(&flow).expect("definition")).expect("write flow definition");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "parallel", "running");

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/parallel/trigger",
        "application/json",
        br#"{}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        &sandbox,
        &format!("run {run} never failed"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            response.body["state"] == "failed"
        },
        || {
            format!(
                "last run: {}",
                request(&address, "GET", &detail_url, "", b"").body
            )
        },
    );
    let detail = request(&address, "GET", &detail_url, "", b"").body;
    let failed: Vec<&str> = detail["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter(|step| step["state"] == "failed")
        .filter_map(|step| step["id"].as_str())
        .collect();
    assert!(
        failed.contains(&"left") && failed.contains(&"right"),
        "both branches failed: {detail}"
    );
    let retry = &detail["retry"];
    assert_eq!(retry["eligible"], true, "{detail}");
    let planned: Vec<&str> = retry["steps"]
        .as_array()
        .expect("retry steps")
        .iter()
        .filter_map(|step| step["id"].as_str())
        .collect();
    assert_eq!(planned, vec!["left", "right"], "{detail}");
    assert_eq!(
        retry["steps"][0]["rerun"],
        json!(["left", "right"]),
        "{detail}"
    );
    assert_eq!(retry["steps"][0]["force"], json!(["right"]), "{detail}");
    assert_eq!(retry["steps"][1]["force"], json!(["right"]), "{detail}");

    let refused = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/resume"),
        "application/json",
        br#"{"from":"left"}"#,
    );
    assert_eq!(refused.status, 409, "{}", refused.body);
    let message = refused.body.to_string();
    assert!(message.contains("non-idempotent write"), "{message}");
    assert!(
        message.contains("right"),
        "the re-run sibling is named: {message}"
    );

    let resumed = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/resume"),
        "application/json",
        br#"{"from":"left","force":true}"#,
    );
    assert_eq!(resumed.status, 200, "{}", resumed.body);
}

/// #564：控制台的全局 WebSocket 通道。首帧是完整快照，状态变化再推一帧；
/// 客户端发的 ping 由服务端用 pong 回答。
#[test]
fn the_console_websocket_pushes_a_snapshot_and_an_update() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "digest", "running");

    let (mut socket, status, head) =
        ws_handshake_admitted(&mut sandbox, &address, "/api/v1/ws", &[]);
    assert_eq!(status, 101, "{head}");

    let first = read_snapshot_frame(&mut socket, "digest");
    assert_eq!(first["type"], "snapshot");
    assert!(first["snapshot"]["services"].is_array(), "{first}");
    assert!(first["snapshot"]["flows"].is_array(), "{first}");

    ws_send(&mut socket, 0x1, br#"{"type":"ping"}"#);
    let (opcode, payload) = ws_read(&mut socket);
    assert_eq!(opcode, 0x1);
    assert_eq!(
        String::from_utf8_lossy(&payload),
        "{\"type\":\"pong\"}",
        "the console channel answers ping"
    );

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/digest/trigger",
        "application/json",
        br#"{}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let update = read_snapshot_frame(&mut socket, &run);
    assert!(update["snapshot"]["runs"].is_array(), "{update}");
}

/// 读到第一帧 `snapshot` 且包含 `needle` 为止；跳过心跳 ping/pong。
fn read_snapshot_frame(socket: &mut std::net::TcpStream, needle: &str) -> Value {
    for _ in 0..16 {
        let (opcode, payload) = ws_read(socket);
        if opcode != 0x1 {
            continue;
        }
        let value: Value = serde_json::from_slice(&payload).expect("ws json");
        if value["type"] == "snapshot" && String::from_utf8_lossy(&payload).contains(needle) {
            return value;
        }
    }
    panic!("no snapshot containing {needle}");
}

/// 读到满足 `predicate` 的 `snapshot` 帧；跳过心跳 ping/pong。
fn read_snapshot_until(
    socket: &mut std::net::TcpStream,
    predicate: impl Fn(&Value) -> bool,
) -> Value {
    for _ in 0..32 {
        let (opcode, payload) = ws_read(socket);
        if opcode != 0x1 {
            continue;
        }
        let value: Value = serde_json::from_slice(&payload).expect("ws json");
        if value["type"] == "snapshot" && predicate(&value) {
            return value;
        }
    }
    panic!("no matching snapshot");
}

fn service_state(snapshot: &Value, id: &str) -> String {
    snapshot["snapshot"]["services"]
        .as_array()
        .and_then(|services| services.iter().find(|service| service["id"] == id))
        .and_then(|service| service["state"].as_str())
        .unwrap_or("missing")
        .to_string()
}

/// #566：插件列表第一次用查询，之后状态变化只靠同一条通道推。这里证明
/// “启动一个停止的服务”会在 WS 上推出一帧 state=running 的新快照。
#[test]
fn the_console_websocket_pushes_a_service_state_change() {
    let (mut sandbox, address) = web_ui_sandbox(64);
    let (mut socket, status, head) =
        ws_handshake_admitted(&mut sandbox, &address, "/api/v1/ws", &[]);
    assert_eq!(status, 101, "{head}");
    read_snapshot_until(&mut socket, |snapshot| {
        service_state(snapshot, "demo") == "stopped"
    });

    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);

    let update = read_snapshot_until(&mut socket, |snapshot| {
        service_state(snapshot, "demo") == "running"
    });
    assert_eq!(service_state(&update, "demo"), "running");
}

/// #561：空闲时不能每秒重发快照。旧实现把 epoch 与单调时间分别取整，同一个
/// `since` 在一秒内交替成 T / T+1，hub 的去重失效；控制台于是每秒整表重建，
/// 行按钮的 click 在 mousedown 与 mouseup 之间被换掉。
#[test]
fn an_idle_console_stream_does_not_republish_the_snapshot() {
    let (mut sandbox, address) = web_ui_sandbox(61);
    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);

    let (mut socket, status, head) =
        ws_handshake_admitted(&mut sandbox, &address, "/api/v1/ws", &[]);
    assert_eq!(status, 101, "{head}");
    let first = read_snapshot_frame(&mut socket, "\"demo\"");
    assert_eq!(first["type"], "snapshot");

    // 空闲状态跨过一个整秒边界：旧实现至少会在这里再发一份。
    socket
        .set_read_timeout(Some(Duration::from_millis(1_500)))
        .expect("timeout");
    let mut extra = [0u8; 4096];
    match socket.read(&mut extra) {
        Ok(0) => panic!("the console channel closed while idle"),
        Ok(n) => panic!("an idle daemon republished the snapshot: {n} bytes"),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ) => {}
        Err(error) => panic!("read after the first snapshot: {error}"),
    }
    drop(sandbox);
}

#[test]
fn a_loop_over_a_subflow_records_one_child_run_per_item() {
    let mut sandbox = Sandbox::new();
    write_flow_steps(
        &sandbox,
        "kid",
        "子流",
        json!([{"id": "run", "target": "svc.version"}]),
        Some(json!({"name": "run", "desc": "d", "output": "run",
                    "effect": "read", "idempotent": true})),
    );
    write_flow_steps(
        &sandbox,
        "parent",
        "父流",
        json!([{"id": "each", "target": "kid.run",
                "loop": {"over": [1, 2, 3], "max": 3}}]),
        Some(json!({"name": "entry", "desc": "d", "output": "each",
                    "effect": "read", "idempotent": true})),
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "kid", "running");
    wait_for_state(&sandbox, &address, "parent", "running");

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/parent/trigger",
        "application/json",
        b"{}",
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();

    wait_until_within(
        &sandbox,
        "the parent never finished its three child runs",
        Duration::from_secs(20),
        || {
            let listed = request(&address, "GET", "/api/v1/runs", "", b"");
            let runs = listed.body["runs"].as_array().cloned().unwrap_or_default();
            let children: Vec<&Value> = runs
                .iter()
                .filter(|record| record["flow"] == "kid")
                .collect();
            children.len() == 3
                && children.iter().all(|record| record["state"] == "succeeded")
                && runs
                    .iter()
                    .any(|record| record["id"] == run.as_str() && record["state"] == "succeeded")
        },
        || {
            let listed = request(&address, "GET", "/api/v1/runs", "", b"");
            format!("last runs: {}", listed.body)
        },
    );

    let listed = request(&address, "GET", "/api/v1/runs", "", b"");
    let children: Vec<&Value> = listed.body["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter(|record| record["flow"] == "kid")
        .collect();
    assert_eq!(
        children.len(),
        3,
        "one child run per loop item: {}",
        listed.body
    );
    for child in children {
        assert_eq!(child["parent_run"], run.as_str(), "{}", listed.body);
        assert_eq!(child["parent_step"], "each", "{}", listed.body);
    }
}

/// compact 删掉上游结算之后，`flow.resume --from` 从 snapshot 继承该 step，
/// 只重跑目标及下游（#697）。
#[test]
fn a_resume_inherits_the_compacted_prefix() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with(
        "flow_journal_max_events = 2\nflow_journal_on_exceed = compact\n",
    );
    let path = sandbox
        .config
        .join("services.d")
        .join("compact-resume.json");
    let flow = json!({
        "schema": 1,
        "id": "compact-resume",
        "version": "1.0.0",
        "desc": "compacted resume",
        "flow": {
            "steps": [
                {"id": "one", "target": "svc.version"},
                {"id": "two", "target": "svc.version", "needs": ["one"]}
            ]
        }
    });
    fs::write(path, serde_json::to_vec(&flow).expect("definition")).expect("write flow definition");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&sandbox, &address, "compact-resume", "running");

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/compact-resume/trigger",
        "application/json",
        br#"{}"#,
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    let detail_url = format!("/api/v1/runs/{run}");
    wait_until_within(
        &sandbox,
        &format!("run {run} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &detail_url, "", b"");
            response.body["state"] == "succeeded"
        },
        || {
            format!(
                "last run: {}",
                request(&address, "GET", &detail_url, "", b"").body
            )
        },
    );

    let resumed = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/resume"),
        "application/json",
        br#"{"from":"two"}"#,
    );
    assert_eq!(resumed.status, 200, "{}", resumed.body);
    let resumed_id = resumed.body["run_id"]
        .as_str()
        .expect("resumed run id")
        .to_string();
    assert_ne!(resumed_id, run);
    assert_eq!(resumed.body["resumed_from"], run.as_str());

    let resumed_url = format!("/api/v1/runs/{resumed_id}");
    wait_until_within(
        &sandbox,
        &format!("resumed run {resumed_id} never finished"),
        Duration::from_secs(20),
        || {
            let response = request(&address, "GET", &resumed_url, "", b"");
            !matches!(response.body["state"].as_str(), Some("queued" | "running"))
        },
        || {
            format!(
                "last resumed run: {}",
                request(&address, "GET", &resumed_url, "", b"").body
            )
        },
    );
    let detail = request(&address, "GET", &resumed_url, "", b"").body;
    assert_eq!(detail["resumed_from"], run.as_str());
    assert_eq!(detail["steps"][0]["id"], "one", "{detail}");
    assert_eq!(
        detail["steps"][0]["resumed"], true,
        "the compacted ancestor is inherited: {detail}"
    );
    assert_eq!(detail["steps"][1]["id"], "two", "{detail}");
    assert_eq!(
        detail["steps"][1]["state"], "succeeded",
        "the resumed step runs again: {detail}"
    );
    assert_eq!(
        detail["steps"][1]["resumed"], false,
        "two must rerun, not be inherited: {detail}"
    );
}
