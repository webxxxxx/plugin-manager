//! 外部 run 契约（#953）：同步校验错误、wait_id 幂等、起跑文档快照与固定
//! bindings 的 HTTP 集成测试。

#![cfg(feature = "flow")]

use super::*;

use super::support::view_output;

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

fn flow_definition(address: &str, id: &str) -> Response {
    request(
        address,
        "GET",
        &format!("/api/v1/flows/{id}/definition"),
        "",
        b"",
    )
}

fn run_definition(address: &str, run: &str) -> Response {
    request(
        address,
        "GET",
        &format!("/api/v1/runs/{run}/definition"),
        "",
        b"",
    )
}

fn start_run(address: &str, flow: &str, bindings: Option<Value>) -> Response {
    let mut payload = json!({"flow": flow});
    if let Some(bindings) = bindings {
        payload["bindings"] = bindings;
    }
    request(
        address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&payload),
    )
}

fn run_view(address: &str, run: &str) -> Value {
    request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body
}

fn wait_for_status(sandbox: &Sandbox, address: &str, run: &str, want: &str) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never reached {want}"),
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = run_view(address, run);
            last.borrow()["status"] == want
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
}

fn wait_for_pause(sandbox: &Sandbox, address: &str, run: &str, reason: &str) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never paused with {reason}"),
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = run_view(address, run);
            let view = last.borrow();
            view["status"] == "paused" && view["pause_reason"] == reason
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
}

fn wait_id_of(view: &Value) -> String {
    view["wait_id"]
        .as_str()
        .unwrap_or_else(|| panic!("paused run has no wait_id: {view}"))
        .to_string()
}

fn submit(address: &str, run: &str, wait_id: &str, values: Value) -> Response {
    request(
        address,
        "POST",
        &format!("/api/v1/runs/{run}/submit"),
        "application/json",
        &body(&json!({"wait_id": wait_id, "values": values})),
    )
}

fn approve(address: &str, run: &str, wait_id: &str) -> Response {
    request(
        address,
        "POST",
        &format!("/api/v1/runs/{run}/approve"),
        "application/json",
        &body(&json!({"wait_id": wait_id})),
    )
}

fn signal(address: &str, run: &str, wait_id: &str, payload: Value) -> Response {
    request(
        address,
        "POST",
        &format!("/api/v1/runs/{run}/signal"),
        "application/json",
        &body(&json!({"wait_id": wait_id, "payload": payload})),
    )
}

fn assert_structured_error(response: &Response, status: u16, code: &str, path: &str) {
    assert_eq!(response.status, status, "{}", response.body);
    assert_eq!(
        response.body["error"]["code"],
        json!(code),
        "{}",
        response.body
    );
    assert_eq!(
        response.body["error"]["path"],
        json!(path),
        "{}",
        response.body
    );
    assert!(
        response.body["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "{}",
        response.body
    );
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
                    "properties": {
                        "ok": {"type": "boolean"},
                        "count": {"type": "integer", "minimum": 1}
                    }
                }}},
                {"id": "done", "kind": "value", "out": {
                    "ok": {"$from": "/nodes/ask/out/ok"},
                    "count": {"$from": "/nodes/ask/out/count"}
                }}
            ],
            "edges": [{"from": "ask", "to": "done"}]
        }
    })
}

fn wait_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{
                "id": "w",
                "kind": "wait",
                "for": {"signal": "go"},
                "form": {"schema": {
                    "type": "object",
                    "required": ["answer"],
                    "additionalProperties": false,
                    "properties": {"answer": {"type": "string", "minLength": 1}}
                }}
            }],
            "edges": []
        }
    })
}

fn gate_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{
                "id": "call",
                "kind": "task",
                "uses": "services@0",
                "policy": {"gate": true}
            }],
            "edges": []
        }
    })
}

#[test]
fn invalid_human_submit_is_synchronous_and_idempotent_retries_return_the_current_view() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "human", &human_flow("human"), None).status,
        200
    );
    let started = start_run(&address, "human", Some(json!({})));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_pause(&sandbox, &address, &run, "wait_input");
    let wait_id = wait_id_of(&paused);
    let before_seq = paused["last_seq"].clone();

    let invalid = submit(&address, &run, &wait_id, json!({"ok": "yes", "count": 1}));
    assert_structured_error(&invalid, 400, "invalid_input", "/ok");
    let still = run_view(&address, &run);
    assert_eq!(still["status"], json!("paused"));
    assert_eq!(still["last_seq"], before_seq);

    let unknown = submit(&address, &run, "never-issued#1", json!({"ok": true}));
    assert_structured_error(&unknown, 409, "stale_wait", "/wait_id");

    let submitted = submit(&address, &run, &wait_id, json!({"ok": true, "count": 2}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    assert_eq!(submitted.body["accepted"], json!(true));
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(view_output(&finished), json!({"ok": true, "count": 2}));
    let finished_seq = finished["last_seq"].clone();

    // 同一 wait_id 重复投递（即使换值）幂等返回当前视图，不再写事件。
    let duplicate = submit(&address, &run, &wait_id, json!({"ok": false, "count": 9}));
    assert_eq!(duplicate.status, 200, "{}", duplicate.body);
    assert_eq!(duplicate.body, run_view(&address, &run));
    assert_eq!(duplicate.body["status"], json!("succeeded"));
    assert_eq!(duplicate.body["last_seq"], finished_seq);
}

#[test]
fn invalid_signal_is_synchronous_and_repeated_signal_is_idempotent() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "wait", &wait_flow("wait"), None).status,
        200
    );
    let started = start_run(&address, "wait", Some(json!({})));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_pause(&sandbox, &address, &run, "wait");
    let wait_id = wait_id_of(&paused);
    assert_eq!(paused["form"]["required"], json!(["answer"]));

    let invalid = signal(&address, &run, &wait_id, json!({}));
    assert_structured_error(&invalid, 400, "invalid_input", "/answer");
    assert_eq!(run_view(&address, &run)["status"], json!("paused"));

    let sent = signal(&address, &run, &wait_id, json!({"answer": "ready"}));
    assert_eq!(sent.status, 202, "{}", sent.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(view_output(&finished), json!({"answer": "ready"}));

    let duplicate = signal(&address, &run, &wait_id, json!({"answer": "changed"}));
    assert_eq!(duplicate.status, 200, "{}", duplicate.body);
    assert_eq!(duplicate.body, run_view(&address, &run));
}

#[test]
fn signal_to_a_duration_wait_is_rejected_and_does_not_touch_the_run() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let flow = json!({
        "ir": "flow/2.0",
        "id": "timer",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "w", "kind": "wait", "for": {"duration_ms": 600_000}}],
            "edges": []
        }
    });
    assert_eq!(put_definition(&address, "timer", &flow, None).status, 200);
    let started = start_run(&address, "timer", Some(json!({})));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    wait_until_within(
        &sandbox,
        "timer wait never armed",
        Duration::from_secs(20),
        || run_view(&address, &run)["deadline_ms"].is_u64(),
        || format!("last run: {}", run_view(&address, &run)),
    );
    let before = run_view(&address, &run);
    assert_eq!(before["status"], json!("running"), "{before}");

    let rejected = signal(&address, &run, "w#1", json!({}));
    assert_structured_error(&rejected, 409, "not_paused", "/wait_id");
    assert_eq!(run_view(&address, &run), before);
}

#[test]
fn approve_is_synchronous_and_repeated_approve_is_idempotent() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "gate", &gate_flow("gate"), None).status,
        200
    );
    let started = start_run(
        &address,
        "gate",
        Some(json!({"services@0": {"provider": "svcd"}})),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_pause(&sandbox, &address, &run, "gate");
    let wait_id = wait_id_of(&paused);

    let stale = approve(&address, &run, "not-the-token");
    assert_structured_error(&stale, 409, "stale_wait", "/wait_id");
    assert_eq!(run_view(&address, &run)["status"], json!("paused"));

    let approved = approve(&address, &run, &wait_id);
    assert_eq!(approved.status, 202, "{}", approved.body);
    wait_for_status(&sandbox, &address, &run, "succeeded");

    let duplicate = approve(&address, &run, &wait_id);
    assert_eq!(duplicate.status, 200, "{}", duplicate.body);
    assert_eq!(duplicate.body, run_view(&address, &run));
}

#[test]
fn pinned_document_snapshot_survives_flow_update_and_file_delete() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let flow = human_flow("pinned");
    let put = put_definition(&address, "pinned", &flow, None);
    assert_eq!(put.status, 200, "{}", put.body);
    let original = flow_definition(&address, "pinned");
    assert_eq!(original.status, 200, "{}", original.body);
    let revision = original.body["revision"]
        .as_str()
        .expect("flow revision")
        .to_string();
    assert_eq!(revision.len(), 64);

    let started = start_run(&address, "pinned", Some(json!({})));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_pause(&sandbox, &address, &run, "wait_input");

    let snapshot = run_definition(&address, &run);
    assert_eq!(snapshot.status, 200, "{}", snapshot.body);
    assert_eq!(snapshot.body["run_id"], json!(run));
    assert_eq!(snapshot.body["flow"], json!("pinned"));
    assert_eq!(snapshot.body["version"], json!("1.0.0"));
    assert_eq!(snapshot.body["revision"], json!(revision));
    assert_eq!(snapshot.body["definition"], original.body["definition"]);

    // 更新宿主当前定义：新 revision 生效，但 run 的快照与暂停表单不变。
    let mut changed = flow.clone();
    changed["graph"]["nodes"][0]["form"]["schema"] = json!({
        "type": "object",
        "required": ["other"],
        "properties": {"other": {"type": "string"}}
    });
    let put = put_definition(&address, "pinned", &changed, Some(&revision));
    assert_eq!(put.status, 200, "{}", put.body);
    assert_ne!(put.body["revision"], json!(revision));
    assert_eq!(run_definition(&address, &run).body, snapshot.body);
    assert_eq!(wait_id_of(&paused), wait_id_of(&run_view(&address, &run)));

    // 宿主定义文件被外部删除：已起 run 的快照仍可读、仍按旧 schema 提交。
    fs::remove_file(sandbox.data.join("flows").join("pinned.json")).expect("remove definition");
    assert_eq!(flow_definition(&address, "pinned").status, 404);
    assert_eq!(run_definition(&address, &run).body, snapshot.body);

    let submitted = submit(
        &address,
        &run,
        &wait_id_of(&paused),
        json!({"ok": true, "count": 3}),
    );
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(view_output(&finished), json!({"ok": true, "count": 3}));

    // 快照缺失 fail closed，不回退宿主当前定义（此时定义文件已经被删）。
    let snapshot_path = sandbox
        .data
        .join("run")
        .join("flow")
        .join(format!("{run}.flow.json"));
    assert!(snapshot_path.exists(), "{snapshot_path:?}");
    fs::remove_file(&snapshot_path).expect("remove run snapshot");
    let missing = run_definition(&address, &run);
    assert_eq!(missing.status, 500, "{}", missing.body);
    assert_eq!(run_definition(&address, "run-missing").status, 404);
}

#[test]
fn fixed_bindings_flow_starts_without_client_bindings_and_plain_flows_keep_requiring_them() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = false\n");
    let sha = "9".repeat(64);
    super::component::install_svc_component(&sandbox, "1.0.0", &sha, "model-1\n");
    super::component::write_app(
        &sandbox,
        "fixedapp",
        &[("svc-dep", "1.0.0", support::target(), &sha)],
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    super::component::wait_component_state(&address, "fixedapp", "svc-dep", "running");

    let fixed = json!({
        "ir": "flow/2.0",
        "id": "fixedapp.pipeline",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "bindings": {"svc-dep.echo@1": {"provider": "fixedapp"}},
        "graph": {
            "nodes": [{
                "id": "call",
                "kind": "task",
                "uses": "svc-dep.echo@1",
                "in": {"message": "hello"}
            }],
            "edges": []
        }
    });
    let put = put_definition(&address, "fixedapp.pipeline", &fixed, None);
    assert_eq!(put.status, 200, "{}", put.body);

    // 描述符驱动客户端也要知道绑定已固定：bindings 为空，固定值在 fixedBindings。
    let descriptors = request(&address, "GET", "/api/v1/editor/descriptors", "", b"");
    assert_eq!(descriptors.status, 200, "{}", descriptors.body);
    let row = descriptors.body["flows"]
        .as_array()
        .expect("flows")
        .iter()
        .find(|row| row["id"] == "fixedapp.pipeline")
        .unwrap_or_else(|| panic!("fixed flow missing from descriptors: {}", descriptors.body));
    assert_eq!(row["bindings"], json!([]));
    assert_eq!(
        row["fixedBindings"],
        json!({"svc-dep.echo@1": {"provider": "fixedapp"}})
    );
    assert!(
        row.get("fixedBindings").is_some(),
        "fixed flow descriptor carries fixedBindings"
    );

    let started = start_run(&address, "fixedapp.pipeline", None);
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert!(
        finished
            .to_string()
            .contains("config=model-1;message=hello"),
        "{finished}"
    );
    let snap = run_definition(&address, &run);
    assert_eq!(
        snap.body["definition"]["bindings"],
        json!({"svc-dep.echo@1": {"provider": "fixedapp"}})
    );

    // 固定 bindings 的 flow 不接受客户端再另行指定非空 bindings。
    let conflict = start_run(
        &address,
        "fixedapp.pipeline",
        Some(json!({"svc-dep.echo@1": {"provider": "svcd"}})),
    );
    assert_eq!(conflict.status, 400, "{}", conflict.body);

    // 普通 flow 维持现状：不带 bindings 是 400，带显式绑定可起跑。
    let plain = json!({
        "ir": "flow/2.0",
        "id": "plain",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "call", "kind": "task", "uses": "services@0"}],
            "edges": []
        }
    });
    assert_eq!(put_definition(&address, "plain", &plain, None).status, 200);
    let missing = start_run(&address, "plain", None);
    assert_eq!(missing.status, 400, "{}", missing.body);
    let bound = start_run(
        &address,
        "plain",
        Some(json!({"services@0": {"provider": "svcd"}})),
    );
    assert_eq!(bound.status, 202, "{}", bound.body);
    let plain_run = bound.body["run_id"].as_str().expect("run_id").to_string();
    wait_for_status(&sandbox, &address, &plain_run, "succeeded");
}
