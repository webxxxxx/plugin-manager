//! 编辑器拖入描述符与共享表单 schema 的 HTTP/契约测试（#951）。

#![cfg(feature = "flow")]

use super::support::{target, view_output};
use super::*;

const FORM_SCHEMA: &str = include_str!("../fixtures/editor/form-schema.json");
const PLUGIN: &str = include_str!("../fixtures/editor/plugin.json");
const FLOW: &str = include_str!("../fixtures/editor/flow.json");
const DESCRIPTORS: &str = include_str!("../fixtures/editor/descriptors.json");

fn json_body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json body")
}

fn replace_platform(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::String(text) if text == from => *text = to.to_string(),
        Value::Array(items) => {
            for item in items {
                replace_platform(item, from, to);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                replace_platform(item, from, to);
            }
        }
        _ => {}
    }
}

fn fixture_plugin_package(key: &SigningKey) -> Vec<u8> {
    let fixture: Value = serde_json::from_str(PLUGIN).expect("plugin fixture");
    let id = fixture["id"].as_str().expect("id");
    let version = fixture["version"].as_str().expect("version");
    let (mut manifest, files) = plugin_parts(id, version, None, false);
    manifest["name"] = fixture["name"].clone();
    manifest["desc"] = fixture["desc"].clone();
    manifest["category"] = fixture["category"].clone();
    manifest["capabilities"] = fixture["capabilities"].clone();
    signed_package(key, manifest, &files)
}

/// 装好夹具插件、写入夹具 flow，返回 HTTP 地址。
fn sandbox_with_fixture_flow() -> (Sandbox, String) {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[0x73; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fixture_plugin_package(&key),
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    let flow: Value = serde_json::from_str(FLOW).expect("flow fixture");
    let put = request(
        &address,
        "PUT",
        "/api/v1/flows/fixture-flow/definition",
        "application/json",
        &json_body(&flow),
    );
    assert_eq!(put.status, 200, "{}", put.body);
    (sandbox, address)
}

#[test]
fn descriptors_match_the_shared_fixture_contract() {
    let (sandbox, address) = sandbox_with_fixture_flow();
    // 结构能解析、但 loader 校验失败的 flow 不能进入描述符。
    fs::write(
        sandbox.data.join("flows").join("broken.json"),
        json_body(&json!({
            "ir": "flow/2.0",
            "id": "broken",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{"id": "sub", "kind": "subflow", "flow": "ghost"}],
                "edges": []
            }
        })),
    )
    .expect("write broken flow");
    let response = request(&address, "GET", "/api/v1/editor/descriptors", "", b"");
    assert_eq!(response.status, 200, "{}", response.body);

    let mut expected: Value = serde_json::from_str(DESCRIPTORS).expect("descriptors fixture");
    let sample = expected["platform"]
        .as_str()
        .expect("sample platform")
        .to_string();
    replace_platform(&mut expected, &sample, target());
    assert_eq!(
        response.body, expected,
        "描述符响应必须与共享夹具逐字段一致（仅平台取当前宿主）"
    );
}

#[test]
fn descriptors_include_subflow_and_plugin_dependency_closure() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[0x74; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fixture_plugin_package(&key),
    );
    assert_eq!(installed.status, 200, "{}", installed.body);

    let (mut app_manifest, app_files) = plugin_parts("app", "1.0.0", None, false);
    app_manifest["capabilities"] = json!([{
        "name": "echo",
        "desc": "另一个 echo provider",
        "inputSchema": {"type": "object"},
        "outputSchema": {"type": "object"}
    }]);
    app_manifest["dependencies"] = json!(["fixture"]);
    let app_package = signed_package(&key, app_manifest, &app_files);
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &app_package,
    );
    assert_eq!(installed.status, 200, "{}", installed.body);

    let child = json!({
        "ir": "flow/2.0",
        "id": "child-flow",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": [{"id": "v", "kind": "value", "out": {"ok": true}}], "edges": []}
    });
    let parent = json!({
        "ir": "flow/2.0",
        "id": "parent-flow",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "call", "kind": "task", "uses": "echo@1"},
                {"id": "sub", "kind": "subflow", "flow": "child-flow", "version": "1.0.0"}
            ],
            "edges": [{"from": "call", "to": "sub"}]
        }
    });
    for (id, flow) in [("child-flow", &child), ("parent-flow", &parent)] {
        let put = request(
            &address,
            "PUT",
            &format!("/api/v1/flows/{id}/definition"),
            "application/json",
            &json_body(flow),
        );
        assert_eq!(put.status, 200, "{}", put.body);
    }

    let response = request(&address, "GET", "/api/v1/editor/descriptors", "", b"");
    assert_eq!(response.status, 200, "{}", response.body);
    let parent = response.body["flows"]
        .as_array()
        .expect("flows")
        .iter()
        .find(|flow| flow["id"] == "parent-flow")
        .expect("parent-flow descriptor");

    assert_eq!(
        parent["bindings"],
        json!([{
            "uses": "echo@1",
            "providers": ["app", "fixture"],
            "default": Value::Null
        }]),
        "{parent}"
    );
    let deps = parent["dependencies"].as_array().expect("dependencies");
    let has_dep = |kind: &str, field: &str, expected: &str| {
        deps.iter().any(|dep| {
            dep["kind"] == kind && dep[field] == expected && dep["platforms"] == json!([target()])
        })
    };
    assert!(has_dep("capability", "service", "fixture"), "{deps:?}");
    assert!(has_dep("capability", "service", "app"), "{deps:?}");
    assert!(has_dep("plugin", "id", "fixture"), "{deps:?}");
    assert!(has_dep("flow", "id", "child-flow"), "{deps:?}");
    assert_eq!(parent["platforms"], json!([target()]), "{parent}");
}

#[test]
fn shared_fixtures_agree_with_each_other() {
    let form: Value = serde_json::from_str(FORM_SCHEMA).expect("form fixture");
    let plugin: Value = serde_json::from_str(PLUGIN).expect("plugin fixture");
    let flow: Value = serde_json::from_str(FLOW).expect("flow fixture");
    let descriptors: Value = serde_json::from_str(DESCRIPTORS).expect("descriptors fixture");

    assert_eq!(plugin["capabilities"][0]["inputSchema"], form);
    assert_eq!(
        descriptors["capabilities"][0]["inputSchema"], form,
        "描述符样例的能力 inputSchema 必须就是共享表单 schema 夹具"
    );
    assert_eq!(
        descriptors["capabilities"][0]["outputSchema"],
        plugin["capabilities"][0]["outputSchema"]
    );
    assert_eq!(flow["graph"]["nodes"][1]["form"]["schema"], form);
    assert_eq!(descriptors["flows"][0]["forms"]["human"][0]["schema"], form);
    assert_eq!(
        descriptors["flows"][0]["entry"]["input"],
        flow["contract"]["input"]
    );
    assert_eq!(
        descriptors["flows"][0]["forms"]["wait"][0]["schema"],
        flow["graph"]["nodes"][2]["form"]["schema"]
    );
}

fn validate_flow(address: &str, flow: &Value) -> Value {
    let response = request(
        address,
        "POST",
        "/api/v1/flows/validate",
        "application/json",
        &json_body(flow),
    );
    assert_eq!(response.status, 200, "{}", response.body);
    response.body
}

fn issue_at<'a>(body: &'a Value, code: &str, needle: &str) -> &'a Value {
    body["issues"]
        .as_array()
        .expect("issues")
        .iter()
        .find(|issue| {
            issue["code"] == code
                && issue["path"]
                    .as_str()
                    .is_some_and(|path| path.contains(needle))
        })
        .unwrap_or_else(|| panic!("missing {code} at {needle}: {body}"))
}

#[test]
fn unsupported_form_schema_keywords_fail_closed_with_paths() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let mut human = json!({
        "ir": "flow/2.0",
        "id": "bad-human",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "ask", "kind": "human", "form": {"schema": {
                    "type": "object",
                    "properties": {"ok": {"type": "boolean", "oneOf": [{"const": true}]}}
                }}},
                {"id": "done", "kind": "value", "out": {"ok": {"$from": "/nodes/ask/out/ok"}}}
            ],
            "edges": [{"from": "ask", "to": "done"}]
        }
    });
    let body = validate_flow(&address, &human);
    let issue = issue_at(&body, "flow.human.form", "/form/schema/properties/ok/oneOf");
    assert!(
        issue["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("子集"),
        "{issue}"
    );
    let put = request(
        &address,
        "PUT",
        "/api/v1/flows/bad-human/definition",
        "application/json",
        &json_body(&human),
    );
    assert_eq!(put.status, 400, "{}", put.body);

    human["id"] = json!("bad-wait");
    human["graph"]["nodes"][0] = json!({
        "id": "pause",
        "kind": "wait",
        "for": {"signal": "go"},
        "form": {"schema": {
            "type": "object",
            "properties": {"code": {"type": "string", "pattern": "^[a-z]+$"}}
        }}
    });
    let body = validate_flow(&address, &human);
    issue_at(
        &body,
        "flow.wait.form",
        "/form/schema/properties/code/pattern",
    );

    human["id"] = json!("bad-duration");
    human["graph"]["nodes"][0] = json!({
        "id": "pause",
        "kind": "wait",
        "for": {"duration_ms": 10},
        "form": {"schema": {"type": "object"}}
    });
    let body = validate_flow(&address, &human);
    issue_at(&body, "flow.wait.form", "/graph/nodes/pause/form");
}

fn wait_flow(id: &str, explicit: bool) -> Value {
    let mut wait = json!({
        "id": "pause",
        "kind": "wait",
        "for": {"signal": "go"}
    });
    if explicit {
        wait["form"] = json!({"schema": {
            "type": "object",
            "required": ["answer"],
            "additionalProperties": false,
            "properties": {"answer": {"type": "string", "minLength": 1}}
        }});
    }
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                wait,
                {"id": "done", "kind": "value", "out": {"answer": {"$from": "/nodes/pause/out/answer"}}}
            ],
            "edges": [{"from": "pause", "to": "done"}]
        }
    })
}

fn wait_for_run(sandbox: &Sandbox, address: &str, run: &str, want: &str) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never reached {want}"),
        Duration::from_secs(20),
        || {
            *last.borrow_mut() =
                request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
            last.borrow()["status"] == want
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
}

fn post_wait_action(address: &str, run: &str, action: &str, body: &Value) -> Response {
    request(
        address,
        "POST",
        &format!("/api/v1/runs/{run}/{action}"),
        "application/json",
        &json_body(body),
    )
}

#[test]
fn explicit_wait_form_is_carried_and_validates_the_signal_payload() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let flow = wait_flow("wait-form", true);
    let put = request(
        &address,
        "PUT",
        "/api/v1/flows/wait-form/definition",
        "application/json",
        &json_body(&flow),
    );
    assert_eq!(put.status, 200, "{}", put.body);

    let started = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &json_body(&json!({"flow": "wait-form", "bindings": {}})),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_run(&sandbox, &address, &run, "paused");
    assert_eq!(paused["pause_reason"], json!("wait"));
    assert_eq!(paused["signal"], json!("go"));
    assert_eq!(paused["form"], flow["graph"]["nodes"][0]["form"]["schema"]);
    assert!(paused["signal_schema"].is_null(), "{paused}");
    let wait_id = paused["wait_id"].as_str().expect("wait_id").to_string();

    let invalid = post_wait_action(
        &address,
        &run,
        "signal",
        &json!({"wait_id": wait_id, "payload": {}}),
    );
    assert_eq!(invalid.status, 400, "{}", invalid.body);
    assert_eq!(invalid.body["error"]["code"], json!("invalid_input"));
    assert_eq!(invalid.body["error"]["path"], json!("/answer"));
    let still = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
    assert_eq!(still.body["status"], json!("paused"));
    let valid = post_wait_action(
        &address,
        &run,
        "signal",
        &json!({"wait_id": wait_id, "payload": {"answer": "ready"}}),
    );
    assert_eq!(valid.status, 202, "{}", valid.body);

    let finished = wait_for_run(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        view_output(&finished),
        json!({"answer": "ready"}),
        "{finished}"
    );
    assert_eq!(
        view_output(&finished["nodes"]["pause"]),
        json!({"answer": "ready"})
    );
}

#[test]
fn wait_without_an_explicit_form_keeps_the_derived_signal_schema() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let flow = wait_flow("wait-derived", false);
    let put = request(
        &address,
        "PUT",
        "/api/v1/flows/wait-derived/definition",
        "application/json",
        &json_body(&flow),
    );
    assert_eq!(put.status, 200, "{}", put.body);
    let started = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &json_body(&json!({"flow": "wait-derived", "bindings": {}})),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_run(&sandbox, &address, &run, "paused");
    assert!(paused["form"].is_null(), "{paused}");
    assert_eq!(
        paused["signal_schema"],
        json!({"type": "object", "properties": {"answer": {}}}),
        "{paused}"
    );
}
