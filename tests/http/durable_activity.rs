//! 真实 daemon 上的 durable activity 验收：新旧流程并存、parked 投影与 parked 取消。

#![cfg(feature = "flow")]

use super::support::view_output;
use super::*;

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
