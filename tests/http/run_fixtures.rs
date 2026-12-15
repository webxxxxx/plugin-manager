//! 共享 run 事件序列夹具（#953）。
//!
//! 夹具固定在 `tests/fixtures/runs/*.json`；本模块用真实 daemon 重放每个场景，
//! 断言事件序列与视图和夹具逐字段一致。夹具里的时间与 run id 已归一化：
//! `at`/`*_at` 固定为 `2026-12-16T00:00:00.000Z`，根 run id 为 `run-1`，
//! 子 run id 由根 id 派生。

#![cfg(feature = "flow")]

use std::collections::{BTreeMap, BTreeSet};

use super::*;

const FIXTURES: &[(&str, &str)] = &[
    (
        "normal-pause",
        include_str!("../fixtures/runs/normal-pause.json"),
    ),
    (
        "invalid-submit",
        include_str!("../fixtures/runs/invalid-submit.json"),
    ),
    (
        "duplicate-wait-id",
        include_str!("../fixtures/runs/duplicate-wait-id.json"),
    ),
    (
        "manual-pause-continue",
        include_str!("../fixtures/runs/manual-pause-continue.json"),
    ),
    ("cancel", include_str!("../fixtures/runs/cancel.json")),
    (
        "subflow-pause",
        include_str!("../fixtures/runs/subflow-pause.json"),
    ),
    (
        "subflow-cancel",
        include_str!("../fixtures/runs/subflow-cancel.json"),
    ),
    (
        "disconnect-replay",
        include_str!("../fixtures/runs/disconnect-replay.json"),
    ),
];

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json body")
}

fn is_timestamp(text: &str) -> bool {
    text.len() >= 20 && text.contains('T') && text.ends_with('Z') && text.starts_with("20")
}

/// 递归归一化 run id 与时间戳（事件与视图共用）。
fn normalize(value: &mut Value, root_run: &str) {
    match value {
        Value::String(text) => {
            if text.contains(root_run) {
                *text = text.replace(root_run, "run-1");
            } else if is_timestamp(text) {
                *text = "2026-12-16T00:00:00.000Z".to_string();
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize(item, root_run);
            }
        }
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if matches!(
                    key.as_str(),
                    "at" | "queued_at" | "started_at" | "finished_at"
                ) {
                    if item.as_str().is_some_and(is_timestamp) {
                        *item = json!("2026-12-16T00:00:00.000Z");
                        continue;
                    }
                }
                normalize(item, root_run);
            }
        }
        _ => {}
    }
}

fn normalized(mut value: Value, root_run: &str) -> Value {
    normalize(&mut value, root_run);
    value
}

fn run_view(address: &str, run: &str) -> Value {
    request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body
}

fn put_flow(address: &str, flow: &Value) -> Response {
    let id = flow["id"].as_str().expect("flow id");
    request(
        address,
        "PUT",
        &format!("/api/v1/flows/{id}/definition"),
        "application/json",
        &body(flow),
    )
}

fn read_events(sandbox: &Sandbox, run: &str) -> Vec<Value> {
    let dir = sandbox.data.join("run").join("flow");
    let prefix = format!("{run}.journal.");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .expect("flow journals dir")
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix) && name.ends_with(".jsonl"))
        })
        .collect();
    files.sort();
    let mut events = Vec::new();
    for file in files {
        let text = fs::read_to_string(&file).expect("journal segment");
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            events.push(serde_json::from_str(line).expect("journal event"));
        }
    }
    events
}

struct Captured {
    child: Option<String>,
    children: BTreeSet<String>,
    views: BTreeMap<String, BTreeMap<String, Value>>,
}

struct ScenarioResult {
    root_run: String,
    runs: BTreeMap<String, Value>,
}

fn execute_scenario(sandbox: &mut Sandbox, address: &str, fixture: &Value) -> ScenarioResult {
    for flow in fixture["flows"].as_array().expect("flows") {
        let put = put_flow(address, flow);
        assert_eq!(put.status, 200, "flow {}: {}", flow["id"], put.body);
    }
    let start = &fixture["start"];
    let flow = start["flow"].as_str().expect("start.flow");
    let mut start_body = json!({ "flow": flow });
    if let Some(bindings) = start.get("bindings") {
        start_body["bindings"] = bindings.clone();
    }
    let started = request(
        address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&start_body),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let root = started.body["run_id"].as_str().expect("run_id").to_string();

    let mut captured = Captured {
        child: None,
        children: BTreeSet::new(),
        views: BTreeMap::new(),
    };
    captured.views.insert("run-1".to_string(), BTreeMap::new());
    let mut latest = run_view(address, &root);

    for step in fixture["steps"].as_array().expect("steps") {
        match step["kind"].as_str().expect("step kind") {
            "wait" => {
                let want = step["status"].as_str().expect("wait status");
                let reason = step["reason"].as_str();
                let view_name = step["view"].as_str();
                let last = std::cell::RefCell::new(Value::Null);
                wait_until_within(
                    sandbox,
                    &format!("run {root} -> {want}"),
                    Duration::from_secs(30),
                    || {
                        *last.borrow_mut() = run_view(address, &root);
                        let view = last.borrow();
                        if let Some(child) = view["child_run"].as_str() {
                            captured.child = Some(child.to_string());
                            captured.children.insert(child.to_string());
                        }
                        view["status"] == want
                            && reason.is_none_or(|reason| view["pause_reason"] == reason)
                    },
                    || format!("last view: {}", last.borrow()),
                );
                latest = last.into_inner();
                if let Some(name) = view_name {
                    let view = normalized(latest.clone(), &root);
                    captured
                        .views
                        .entry("run-1".to_string())
                        .or_default()
                        .insert(name.to_string(), view);
                }
            }
            "wait_node" => {
                let node = step["node"].as_str().expect("wait_node.node");
                let state = step["state"].as_str().expect("wait_node.state");
                let last = std::cell::RefCell::new(Value::Null);
                wait_until_within(
                    sandbox,
                    &format!("node {node} -> {state}"),
                    Duration::from_secs(30),
                    || {
                        *last.borrow_mut() = run_view(address, &root);
                        last.borrow()["nodes"][node]["state"] == state
                    },
                    || format!("last view: {}", last.borrow()),
                );
                latest = last.into_inner();
            }
            "fetch_child" => {
                let child = captured
                    .child
                    .clone()
                    .or_else(|| latest["child_run"].as_str().map(str::to_string))
                    .expect("child_run in parent view");
                captured.child = Some(child.clone());
                captured.children.insert(child.clone());
                let view = normalized(run_view(address, &child), &root);
                let key = child.replace(&root, "run-1");
                let view_name = step["view"].as_str().expect("fetch_child.view");
                captured
                    .views
                    .entry(key)
                    .or_default()
                    .insert(view_name.to_string(), view);
            }
            "expect_view" => {
                let name = step["view"].as_str().expect("expect_view.view");
                let expected = captured
                    .views
                    .get("run-1")
                    .and_then(|views| views.get(name))
                    .unwrap_or_else(|| panic!("view {name} was not captured"));
                let actual = normalized(run_view(address, &root), &root);
                assert_eq!(&actual, expected, "view {name} changed");
            }
            "post" => {
                let path = step["path"]
                    .as_str()
                    .expect("post.path")
                    .replace("{run}", &root);
                let payload = step.get("body").cloned().unwrap_or_else(|| json!({}));
                let response = request(address, "POST", &path, "application/json", &body(&payload));
                let expect = &step["expect"];
                assert_eq!(
                    response.status,
                    expect["status"].as_u64().expect("expect.status") as u16,
                    "POST {path}: {}",
                    response.body
                );
                if let Some(error) = expect.get("error") {
                    assert_eq!(
                        response.body["error"], *error,
                        "POST {path} error: {}",
                        response.body
                    );
                }
                if let Some(expected_body) = expect.get("body") {
                    assert_eq!(
                        normalized(response.body.clone(), &root),
                        *expected_body,
                        "POST {path} body"
                    );
                }
                if let Some(view_name) = expect["view"].as_str() {
                    let expected = captured
                        .views
                        .get("run-1")
                        .and_then(|views| views.get(view_name))
                        .unwrap_or_else(|| panic!("view {view_name} was not captured"));
                    assert_eq!(
                        &normalized(response.body.clone(), &root),
                        expected,
                        "POST {path} returned the current view"
                    );
                }
            }
            other => panic!("unknown fixture step {other}"),
        }
    }

    let mut runs = BTreeMap::new();
    let parent_flow = start["flow"].as_str().expect("flow");
    let parent_events: Vec<Value> = read_events(sandbox, &root)
        .into_iter()
        .map(|event| normalized(event, &root))
        .collect();
    runs.insert(
        "run-1".to_string(),
        json!({
            "flow": parent_flow,
            "events": parent_events,
            "views": captured.views.get("run-1").cloned().unwrap_or_default(),
        }),
    );
    for child in &captured.children {
        let key = child.replace(&root, "run-1");
        let events: Vec<Value> = read_events(sandbox, child)
            .into_iter()
            .map(|event| normalized(event, &root))
            .collect();
        let child_flow = events
            .first()
            .and_then(|event| event.pointer("/payload/flow"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        runs.insert(
            key.clone(),
            json!({
                "flow": child_flow,
                "events": events,
                "views": captured.views.get(&key).cloned().unwrap_or_default(),
            }),
        );
    }
    ScenarioResult {
        root_run: root,
        runs,
    }
}

fn sse_frames(raw: &RawResponse) -> Vec<(String, Value)> {
    assert_eq!(raw.status, 200);
    let text = String::from_utf8(decode_chunked(&raw.body)).expect("utf8 sse");
    let mut frames = Vec::new();
    let mut event = String::new();
    let mut data = String::new();
    for line in text.lines() {
        if let Some(name) = line.strip_prefix("event:") {
            event = name.trim().to_string();
        } else if let Some(payload) = line.strip_prefix("data:") {
            data.push_str(payload.strip_prefix(' ').unwrap_or(payload));
        } else if line.is_empty() && !event.is_empty() {
            let value: Value = serde_json::from_str(&data).expect("sse json");
            frames.push((std::mem::take(&mut event), value));
            data.clear();
        }
    }
    frames
}

#[test]
fn shared_run_fixtures_match_runtime_and_contract_views() {
    for (name, source) in FIXTURES {
        let fixture: Value = serde_json::from_str(source).expect("fixture json");
        assert_eq!(fixture["name"], json!(name), "fixture name");
        let (mut sandbox, address) = if fixture["sandbox"] == "web-event-plugin" {
            daemon_with_web_event_plugin(0x72)
        } else {
            let mut sandbox = Sandbox::new();
            sandbox.start_daemon();
            let address = sandbox.wait_for_http();
            (sandbox, address)
        };
        let result = execute_scenario(&mut sandbox, &address, &fixture);
        let actual_runs = serde_json::to_value(&result.runs).expect("runs json");
        assert_eq!(
            actual_runs, fixture["runs"],
            "{name}: runtime events/views differ from the shared fixture"
        );

        let root = &fixture["runs"]["run-1"];
        match *name {
            "normal-pause" | "duplicate-wait-id" | "disconnect-replay" => {
                assert_eq!(root["views"]["paused"]["status"], json!("paused"));
                assert_eq!(root["views"]["paused"]["pause_reason"], json!("wait_input"));
                assert_eq!(root["views"]["paused"]["wait_id"], json!("ask#1"));
                assert_eq!(root["views"]["final"]["status"], json!("succeeded"));
                assert_eq!(
                    root["views"]["final"]["last_seq"],
                    root["events"]
                        .as_array()
                        .expect("events")
                        .last()
                        .expect("last event")["seq"]
                );
            }
            "invalid-submit" => {
                assert_eq!(root["views"]["human_paused"]["status"], json!("paused"));
                assert_eq!(root["views"]["wait_paused"]["pause_reason"], json!("wait"));
                assert_eq!(root["views"]["wait_paused"]["wait_id"], json!("confirm#1"));
                let last = root["events"].as_array().expect("events").last().unwrap();
                assert_eq!(last["type"], json!("run.paused"));
            }
            "manual-pause-continue" => {
                let paused = &root["views"]["paused"];
                assert_eq!(paused["status"], json!("paused"));
                assert_eq!(paused["pause_reason"], json!("manual"));
                assert_eq!(paused["pause_node"], json!("done"));
                assert_eq!(paused["nodes"]["slow"]["state"], json!("succeeded"));
                assert!(paused["nodes"]["done"].is_null());
                let finished = &root["views"]["final"];
                assert_eq!(finished["status"], json!("succeeded"));
                assert_eq!(finished["nodes"]["slow"]["attempts"], json!(1));
                assert_eq!(finished["nodes"]["done"]["attempts"], json!(1));
            }
            "cancel" => {
                let cancelled = &root["views"]["cancelled"];
                assert_eq!(cancelled["status"], json!("cancelled"));
                assert_eq!(cancelled["nodes"]["ask"]["state"], json!("cancelled"));
                assert_eq!(cancelled["closed_waits"], json!(["ask#1"]));
                assert_eq!(cancelled["error"]["class"], json!("cancelled"));
            }
            "subflow-pause" => {
                let parent = &root["views"]["paused"];
                assert_eq!(parent["child_run"], json!("run-1.s.1.child"));
                assert_eq!(parent["child_wait_id"], json!("ask#1"));
                assert_eq!(parent["wait_id"], json!("run-1.s.1.child#ask#1"));
                assert_eq!(
                    parent["form"],
                    fixture["runs"]["run-1.s.1.child"]["views"]["paused"]["form"]
                );
                assert_eq!(
                    fixture["runs"]["run-1.s.1.child"]["views"]["paused"]["status"],
                    json!("paused")
                );
            }
            "subflow-cancel" => {
                let parent = &fixture["runs"]["run-1"]["views"]["cancelled"];
                assert_eq!(parent["status"], json!("cancelled"));
                assert_eq!(parent["closed_waits"], json!(["run-1.s.1.child#ask#1"]));
                let child = &fixture["runs"]["run-1.s.1.child"]["views"]["cancelled"];
                assert_eq!(child["status"], json!("cancelled"));
                assert_eq!(child["closed_waits"], json!(["ask#1"]));
            }
            other => panic!("untested fixture {other}"),
        }

        if let Some(replay) = fixture.get("replay") {
            let run = &result.root_run;
            let last_id = replay["last_event_id"].as_u64().expect("last_event_id");
            let replay_raw = raw_request_with(
                &address,
                "GET",
                &format!("/api/v1/runs/{run}/events"),
                "",
                b"",
                &[("Last-Event-ID", &last_id.to_string())],
            );
            let frames = sse_frames(&replay_raw);
            assert!(
                frames.iter().all(|(event, _)| event != "snapshot"),
                "Last-Event-ID must resume without a snapshot: {frames:?}"
            );
            let events: Vec<Value> = frames
                .into_iter()
                .map(|(event, data)| {
                    assert_ne!(event, "snapshot");
                    normalized(data, run)
                })
                .collect();
            assert_eq!(Value::Array(events), replay["events"]);

            let fresh_raw = raw_request_with(
                &address,
                "GET",
                &format!("/api/v1/runs/{run}/events"),
                "",
                b"",
                &[],
            );
            let frames = sse_frames(&fresh_raw);
            assert_eq!(
                frames.len(),
                1,
                "terminal run fresh subscriber gets one snapshot: {frames:?}"
            );
            assert_eq!(frames[0].0, "snapshot");
            assert_eq!(normalized(frames[0].1.clone(), run), replay["snapshot"]);
        }
    }
}
