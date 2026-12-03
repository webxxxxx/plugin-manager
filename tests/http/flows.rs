//! Orchestration routes (#501): the console's roster, run records, manual
//! trigger and cancel.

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

fn write_flow(sandbox: &Sandbox, id: &str, desc: &str, entry: Option<Value>) {
    let path = sandbox.config.join("services.d").join(format!("{id}.json"));
    fs::write(path, serde_json::to_vec(&flow_definition(id, desc, entry)).expect("definition"))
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

/// The roster is a control-plane projection: boot starts an enabled flow, so
/// the page can show `running` without asking the flow itself.
fn wait_for_state(address: &str, id: &str, state: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last = Value::Null;
    while Instant::now() < deadline {
        let roster = request(address, "GET", "/api/v1/flows", "", b"");
        if roster.status == 200 {
            last = roster.body.clone();
            let runner = roster.body["flows"]
                .as_array()
                .and_then(|flows| flows.iter().find(|flow| flow["id"] == id))
                .map(|flow| flow["state"] == state)
                .unwrap_or(false);
            if runner {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("flow {id} never reached {state}: {last}");
}

#[test]
fn the_roster_lists_flows_with_their_entry_and_triggers() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    write_flow(&sandbox, "sweep", "只看触发器", None);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&address, "digest", "running");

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
    assert!(flows[0]["triggers"][0]["next_at"].is_u64(), "{}", roster.body);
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
    assert!(sweep["next_at"].is_null(), "{}", roster.body);
}

#[test]
fn a_manual_trigger_queues_a_run_and_the_record_reports_its_steps() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&address, "digest", "running");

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

    let deadline = Instant::now() + Duration::from_secs(20);
    let mut detail = Value::Null;
    while Instant::now() < deadline {
        let response = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
        assert_eq!(response.status, 200, "{}", response.body);
        detail = response.body;
        let state = detail["state"].as_str().unwrap_or_default();
        if state != "queued" && state != "running" {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(detail["state"], "succeeded", "{detail}");
    assert_eq!(detail["steps"][0]["id"], "ping");
    assert_eq!(detail["steps"][0]["state"], "succeeded", "{detail}");
    assert!(detail["finished_at"].is_string(), "{detail}");
}

#[test]
fn unknown_flows_runs_and_bad_input_are_refused() {
    let mut sandbox = Sandbox::new();
    write_flow(&sandbox, "digest", "汇总一周", Some(digest_entry()));
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_for_state(&address, "digest", "running");

    let missing_flow = request(
        &address,
        "POST",
        "/api/v1/flows/nope/trigger",
        "application/json",
        b"{}",
    );
    assert_eq!(missing_flow.status, 404, "{}", missing_flow.body);

    let missing_run = request(&address, "GET", "/api/v1/runs/r-nope", "", b"");
    assert_eq!(missing_run.status, 404, "{}", missing_run.body);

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
