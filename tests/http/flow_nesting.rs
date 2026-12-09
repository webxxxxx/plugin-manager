//! #819：嵌套 / 恢复 / prune 的 HTTP 集成用例（真实 daemon）。
//!
//! 每个等待点都盯 journal 投影出来的可观察状态（`status` / `pause_reason` /
//! `wait_id` / 节点 `state` / attempts），不用 sleep 撞时序；硬杀 daemon 用
//! `Sandbox::daemon.kill()` 走 journal + 文档快照恢复。
#![cfg(feature = "flow")]

use super::*;

fn body(value: &Value) -> Vec<u8> {
    serde_json::to_vec(value).expect("json body")
}

fn put_definition(address: &str, id: &str, definition: &Value) -> Response {
    request(
        address,
        "PUT",
        &format!("/api/v1/flows/{id}/definition"),
        "application/json",
        &body(definition),
    )
}

fn start_run(address: &str, flow: &str, input: Value) -> Response {
    request(
        address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({"flow": flow, "bindings": {}, "input": input})),
    )
}

fn run_record(address: &str, run: &str) -> Value {
    request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body
}

fn run_ids(address: &str, flow: &str) -> Vec<String> {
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
    .map(|row| row["run_id"].as_str().expect("run id").to_string())
    .collect()
}

fn wait_for_status(sandbox: &Sandbox, address: &str, run: &str, want: &str) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never reached {want}"),
        Duration::from_secs(60),
        || {
            *last.borrow_mut() = run_record(address, run);
            last.borrow()["status"] == want
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
}

fn wait_for_pause(
    sandbox: &Sandbox,
    address: &str,
    run: &str,
    reason: &str,
    signal: Option<&str>,
) -> Value {
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("run {run} never paused with {reason}"),
        Duration::from_secs(60),
        || {
            *last.borrow_mut() = run_record(address, run);
            let record = last.borrow();
            record["status"] == "paused"
                && record["pause_reason"] == reason
                && signal.is_none_or(|signal| record["signal"] == signal)
        },
        || format!("last run: {}", last.borrow()),
    );
    last.into_inner()
}

fn wait_id_of(record: &Value) -> String {
    record["wait_id"]
        .as_str()
        .unwrap_or_else(|| panic!("paused run has no wait_id: {record}"))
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

fn signal(address: &str, run: &str, wait_id: &str, payload: Value) -> Response {
    request(
        address,
        "POST",
        &format!("/api/v1/runs/{run}/signal"),
        "application/json",
        &body(&json!({"wait_id": wait_id, "payload": payload})),
    )
}

fn blob_url(run: &str, digest: &str) -> String {
    format!("/api/v1/runs/{run}/blobs/{digest}")
}

fn kill_and_restart(sandbox: &mut Sandbox) {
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
}

/// 删除一条 flow 的定义（run 记录不动）。
fn delete_definition(address: &str, id: &str) -> Response {
    request(address, "DELETE", &format!("/api/v1/flows/{id}"), "", b"")
}

/// 编排日志全文；子 run 有没有被误判 `flow_missing` 看这里。
fn flows_log(address: &str) -> String {
    let tail = raw_request(address, "GET", "/api/v1/flows/logs?lines=500", "", b"");
    assert_eq!(tail.status, 200, "{}", String::from_utf8_lossy(&tail.body));
    String::from_utf8(tail.body).expect("utf8 flows log")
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
                {"id": "outer", "kind": "region", "mode": "sequence", "body": {
                    "nodes": [
                        {"id": "pre", "kind": "value", "out": {"n": 2}},
                        {"id": "inner", "kind": "region", "mode": "sequence", "body": {
                            "nodes": [
                                {"id": "ask", "kind": "human", "form": {"schema": {
                                    "type": "object",
                                    "required": ["ok"],
                                    "additionalProperties": false,
                                    "properties": {"ok": {"type": "boolean"}}
                                }}},
                                {"id": "done", "kind": "value", "out": {
                                    "ok": {"$from": "/nodes/ask/out/ok"},
                                    "n": {"$from": "/nodes/pre/out/n"}
                                }}
                            ],
                            "edges": [{"from": "ask", "to": "done"}]
                        }, "out": {"$from": "/nodes/done/out"}}
                    ],
                    "edges": [{"from": "pre", "to": "inner"}]
                }, "out": {"$from": "/nodes/inner/out"}}
            ],
            "edges": []
        }
    })
}

#[test]
fn a_deep_human_inside_nested_regions_resumes_over_http() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    assert_eq!(
        put_definition(&address, "deep", &human_flow("deep")).status,
        200
    );
    let started = start_run(&address, "deep", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    assert_eq!(paused["pause_node"], "ask");
    assert_eq!(paused["wait_id"], "ask#1");
    let wait_id = wait_id_of(&paused);
    let submitted = submit(&address, &run, &wait_id, json!({"ok": true}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);

    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true, "n": 2}));
    // 已完成节点只跑一次；外层/内层 region 包装节点在暂停前还没结算，
    // 恢复后会重新进入（ADR-0062 的暂停落点），这不是重跑已完成节点。
    for node in ["pre", "ask", "done"] {
        assert_eq!(finished["nodes"][node]["attempts"], 1, "{node}");
    }
    assert_eq!(finished["nodes"]["outer"]["attempts"], 2);
    assert_eq!(finished["nodes"]["inner"]["attempts"], 2);
}

#[test]
fn a_killed_daemon_resumes_a_three_level_subflow_at_the_deepest_human() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let end = json!({
        "ir": "flow/2.0", "id": "end", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "ask", "kind": "human", "form": {"schema": {
            "type": "object", "required": ["ok"],
            "additionalProperties": false,
            "properties": {"ok": {"type": "boolean"}}
        }}}], "edges": []}
    });
    let mid = json!({
        "ir": "flow/2.0", "id": "mid", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "s2", "kind": "subflow", "flow": "end",
                             "out": {"ok": {"$from": "/reply/ok"}}}], "edges": []}
    });
    let root = json!({
        "ir": "flow/2.0", "id": "root", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "s1", "kind": "subflow", "flow": "mid",
                             "out": {"ok": {"$from": "/reply/ok"}}}], "edges": []}
    });
    for (id, definition) in [("end", end), ("mid", mid), ("root", root)] {
        assert_eq!(
            put_definition(&address, id, &definition).status,
            200,
            "{id}"
        );
    }
    let started = start_run(&address, "root", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    let wait_id = wait_id_of(&paused);
    let mid_run = paused["child_run"].as_str().expect("mid run").to_string();
    assert_eq!(mid_run, format!("{run}.s1.1.mid"));
    let mid_record = run_record(&address, &mid_run);
    let end_run = mid_record["child_run"]
        .as_str()
        .expect("end run")
        .to_string();
    assert_eq!(end_run, format!("{mid_run}.s2.1.end"));

    kill_and_restart(&mut sandbox);
    let address = sandbox.wait_for_http();
    let recovered = request_when_ready(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
    assert_eq!(recovered.status, 200, "{}", recovered.body);
    assert_eq!(recovered.body["status"], "paused");
    assert_eq!(recovered.body["wait_id"], json!(wait_id));
    assert_eq!(recovered.body["child_run"], json!(mid_run));

    let submitted = submit(&address, &run, &wait_id, json!({"ok": true}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true}));
    assert_eq!(finished["nodes"]["s1"]["attempts"], 1);
    // 逐层恢复：每层 only one attempt，没有重复派发/新开 child run。
    assert_eq!(run_ids(&address, "root"), vec![run.clone()]);
    assert_eq!(run_ids(&address, "mid"), vec![mid_run.clone()]);
    assert_eq!(run_ids(&address, "end"), vec![end_run.clone()]);
    assert_eq!(run_record(&address, &mid_run)["nodes"]["s2"]["attempts"], 1);
    assert_eq!(
        run_record(&address, &end_run)["nodes"]["ask"]["attempts"],
        1
    );
}

#[test]
fn a_parallel_region_of_subflows_joins_each_reply() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let fan = json!({
        "ir": "flow/2.0", "id": "fan", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{
            "id": "q", "kind": "region", "mode": "parallel",
            "body": {
                "nodes": [
                    {"id": "x", "kind": "value", "out": {"v": {"$from": "/input/base"}}},
                    {"id": "y", "kind": "value",
                     "out": {"v": {"$add": [{"$from": "/input/base"}, 1]}}}
                ],
                "edges": []
            }
        }], "edges": []}
    });
    let root = json!({
        "ir": "flow/2.0", "id": "fanroot", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{
            "id": "p", "kind": "region", "mode": "parallel",
            "body": {
                "nodes": [
                    {"id": "left", "kind": "subflow", "flow": "fan",
                     "in": {"base": 10}, "out": {"pair": {"$from": "/reply"}}},
                    {"id": "right", "kind": "subflow", "flow": "fan",
                     "in": {"base": 20}, "out": {"pair": {"$from": "/reply"}}}
                ],
                "edges": []
            }
        }], "edges": []}
    });
    assert_eq!(put_definition(&address, "fan", &fan).status, 200);
    assert_eq!(put_definition(&address, "fanroot", &root).status, 200);
    let started = start_run(&address, "fanroot", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        finished["output"],
        json!({
            "left": {"pair": {"x": {"v": 10}, "y": {"v": 11}}},
            "right": {"pair": {"x": {"v": 20}, "y": {"v": 21}}}
        })
    );
    assert_eq!(finished["nodes"]["p"]["attempts"], 1);
    assert_eq!(finished["nodes"]["left"]["attempts"], 1);
    assert_eq!(finished["nodes"]["right"]["attempts"], 1);
    assert_eq!(run_ids(&address, "fan").len(), 2);
}

#[test]
fn a_wait_inside_a_subflow_region_survives_a_restart() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let end = json!({
        "ir": "flow/2.0", "id": "wait-end", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{
            "id": "box", "kind": "region", "mode": "sequence",
            "body": {
                "nodes": [
                    {"id": "w", "kind": "wait", "for": {"signal": "go"}},
                    {"id": "done", "kind": "value",
                     "out": {"payload": {"$from": "/nodes/w/out"}, "box": true}}
                ],
                "edges": [{"from": "w", "to": "done"}]
            },
            "out": {"$from": "/nodes/done/out"}
        }], "edges": []}
    });
    let root = json!({
        "ir": "flow/2.0", "id": "wait-root", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "s", "kind": "subflow", "flow": "wait-end",
                             "out": {"r": {"$from": "/reply"}}}], "edges": []}
    });
    assert_eq!(put_definition(&address, "wait-end", &end).status, 200);
    assert_eq!(put_definition(&address, "wait-root", &root).status, 200);
    let started = start_run(&address, "wait-root", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_pause(&sandbox, &address, &run, "wait", Some("go"));
    let wait_id = wait_id_of(&paused);
    let child_run = paused["child_run"].as_str().expect("child").to_string();
    assert_eq!(paused["pause_node"], "s");

    kill_and_restart(&mut sandbox);
    let address = sandbox.wait_for_http();
    let recovered = request_when_ready(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
    assert_eq!(recovered.status, 200, "{}", recovered.body);
    assert_eq!(recovered.body["status"], "paused");
    assert_eq!(recovered.body["pause_reason"], "wait");
    assert_eq!(recovered.body["signal"], "go");
    assert_eq!(recovered.body["wait_id"], json!(wait_id));
    assert_eq!(recovered.body["child_run"], json!(child_run));

    let signalled = signal(&address, &run, &wait_id, json!({"amount": 7}));
    assert_eq!(signalled.status, 202, "{}", signalled.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        finished["output"],
        json!({"r": {"payload": {"amount": 7}, "box": true}})
    );
    let child = run_record(&address, &child_run);
    assert_eq!(child["nodes"]["w"]["attempts"], 1);
    assert_eq!(child["nodes"]["done"]["attempts"], 1);
}

/// 节点/边参数端到端：parallel region 内两条边带 port、join=quorum(1)、
/// 汇合后再走 human；断言精确聚合值与每节点 attempt。
#[test]
fn a_port_join_and_human_flow_runs_end_to_end() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let flow = json!({
        "ir": "flow/2.0", "id": "params", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [
            {"id": "p", "kind": "region", "mode": "parallel", "body": {
                "nodes": [
                    {"id": "left", "kind": "value", "out": {"v": 1}},
                    {"id": "right", "kind": "value", "out": {"v": 2}},
                    {"id": "joined", "kind": "value",
                     "join": {"mode": "quorum", "n": 1},
                     "out": {"sum": {"$add": [
                         {"$from": "/nodes/left/out/v"},
                         {"$from": "/nodes/right/out/v"}
                     ]}}}
                ],
                "edges": [
                    {"from": "left", "to": "joined", "port": "a"},
                    {"from": "right", "to": "joined", "port": "b"}
                ]
            }},
            {"id": "ask", "kind": "human", "form": {"schema": {
                "type": "object", "required": ["ok"],
                "additionalProperties": false,
                "properties": {"ok": {"type": "boolean"}}
            }}},
            {"id": "done", "kind": "value", "out": {
                "ok": {"$from": "/nodes/ask/out/ok"},
                "sum": {"$from": "/nodes/p/out/sum"}
            }}
        ], "edges": [
            {"from": "p", "to": "ask"},
            {"from": "ask", "to": "done"}
        ]}
    });
    assert_eq!(put_definition(&address, "params", &flow).status, 200);
    let started = start_run(&address, "params", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    let wait_id = wait_id_of(&paused);
    // parallel body 的默认输出是 root → 输出 的对象；joined 是 body sink。
    let submitted = submit(&address, &run, &wait_id, json!({"ok": true}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true, "sum": 3}));
    assert_eq!(finished["nodes"]["joined"]["attempts"], 1);
    assert_eq!(finished["nodes"]["ask"]["attempts"], 1);
}

/// N15：父 run 暂停在下游 human、子 run 已终态时 clear 只删子 run 的
/// journal + blob；父 run 自己的输出副本仍可读，继续后结果正确。
#[test]
fn clearing_a_terminal_child_removes_its_blobs_but_not_the_parent() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let child = json!({
        "ir": "flow/2.0", "id": "big-child", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "big", "kind": "value",
                             "out": {"text": "x".repeat(16 * 1024)}}], "edges": []}
    });
    let parent = json!({
        "ir": "flow/2.0", "id": "big-parent", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [
            {"id": "s", "kind": "subflow", "flow": "big-child",
             "out": {"text": {"$from": "/reply/text"}}},
            {"id": "ask", "kind": "human", "form": {"schema": {
                "type": "object", "required": ["ok"],
                "additionalProperties": false,
                "properties": {"ok": {"type": "boolean"}}
            }}},
            {"id": "done", "kind": "value", "out": {
                "ok": {"$from": "/nodes/ask/out/ok"},
                "len": {"$len": {"$from": "/nodes/s/out/text"}}
            }}
        ], "edges": [
            {"from": "s", "to": "ask"},
            {"from": "ask", "to": "done"}
        ]}
    });
    assert_eq!(put_definition(&address, "big-child", &child).status, 200);
    assert_eq!(put_definition(&address, "big-parent", &parent).status, 200);
    let started = start_run(&address, "big-parent", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    let wait_id = wait_id_of(&paused);
    let child_run = run_ids(&address, "big-child");
    assert_eq!(child_run.len(), 1);
    let child_run = child_run[0].clone();
    let child_record = run_record(&address, &child_run);
    let digest = child_record["blob"]["id"]
        .as_str()
        .expect("child blob")
        .strip_prefix("sha256:")
        .expect("hex")
        .to_string();
    assert_eq!(
        request(&address, "GET", &blob_url(&child_run, &digest), "", b"").status,
        200
    );

    // clear 只删终态 run：子 run 被删，暂停的父 run 留在 skipped。
    let cleared = request(&address, "DELETE", "/api/v1/runs", "", b"");
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert_eq!(
        cleared.body["deleted"],
        json!([child_run]),
        "{}",
        cleared.body
    );
    assert_eq!(cleared.body["skipped"], json!([run]), "{}", cleared.body);
    assert_eq!(
        request(
            &address,
            "GET",
            &format!("/api/v1/runs/{child_run}"),
            "",
            b""
        )
        .status,
        404
    );
    assert_eq!(
        request(&address, "GET", &blob_url(&child_run, &digest), "", b"").status,
        404
    );
    let still = run_record(&address, &run);
    assert_eq!(still["status"], "paused");

    let submitted = submit(&address, &run, &wait_id, json!({"ok": true}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true, "len": 16384}));
}

/// N16：子 run 已终态但父 run 还没结算 subflow 节点时 clear 删掉了子 journal。
/// 父 run 重启恢复时必须落 `paused(interrupted)` 等 recover，不能崩也不能假装
/// 子 run 还在；retry 开新 child 后可以走完。
#[test]
fn clearing_a_deleted_child_journal_blocks_retry_and_allows_recovery() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let child = json!({
        "ir": "flow/2.0", "id": "n16-child", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{
            "id": "ask", "kind": "human",
            "form": {"schema": {"type": "object", "properties": {}}},
            "out": {"ok": true}
        }], "edges": []}
    });
    let parent = json!({
        "ir": "flow/2.0", "id": "n16-parent", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "s", "kind": "subflow", "flow": "n16-child",
                             "out": {"ok": {"$from": "/reply/ok"}}}], "edges": []}
    });
    assert_eq!(put_definition(&address, "n16-child", &child).status, 200);
    assert_eq!(put_definition(&address, "n16-parent", &parent).status, 200);
    let started = start_run(&address, "n16-parent", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let paused = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    let child_run = paused["child_run"].as_str().expect("child").to_string();
    assert_eq!(child_run, format!("{run}.s.1.n16-child"));

    // clear 只删已结束 run；父 run 需要着的暂停 child 必须留在 skipped。
    let cleared = request(&address, "DELETE", "/api/v1/runs", "", b"");
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert_eq!(cleared.body["deleted"], json!([]), "{}", cleared.body);
    let skipped = cleared.body["skipped"].as_array().expect("skipped");
    assert!(skipped.contains(&json!(run)), "{}", cleared.body);
    assert!(skipped.contains(&json!(child_run)), "{}", cleared.body);
    assert_eq!(run_record(&address, &run)["status"], "paused");
    assert_eq!(run_record(&address, &child_run)["status"], "paused");

    // 模拟 child 数据被外部清掉（clear 之外的运维误删 / 旧版本行为）：停掉
    // daemon 后删 child run 文件，再重启。恢复驱动读不回 child 时父 run 必须
    // 落 paused(interrupted) 等裁决，不能崩。
    sandbox
        .daemon
        .as_mut()
        .expect("daemon")
        .kill()
        .expect("kill daemon");
    if let Some(mut child) = sandbox.daemon.take() {
        let _ = child.wait();
    }
    let runs_dir = sandbox.data.join("run").join("flow");
    assert!(
        runs_dir.join(format!("{child_run}.journal.meta")).is_file(),
        "{}",
        runs_dir.display()
    );
    let prefix = format!("{child_run}.");
    let mut removed = 0usize;
    for entry in std::fs::read_dir(&runs_dir).expect("runs dir") {
        let path = entry.expect("entry").path();
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if name == child_run || name.starts_with(&prefix) {
            if path.is_dir() {
                std::fs::remove_dir_all(&path).expect("remove child dir");
            } else {
                std::fs::remove_file(&path).expect("remove child file");
            }
            removed += 1;
        }
    }
    assert!(removed >= 2, "child journal files removed: {removed}");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let recovered = wait_for_pause(&sandbox, &address, &run, "interrupted", None);
    assert_eq!(recovered["pause_node"], "s");
    assert!(recovered.get("child_run").is_none(), "{recovered}");
    assert_eq!(
        recovered["children"]["s"]["run_id"],
        json!(child_run),
        "{recovered}"
    );

    // ADR-0055 §6：父 step 已有 child 绑定，retry 冲突；只能 fail / success。
    let retried = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/recover"),
        "application/json",
        &body(&json!({"node": "s", "action": "retry"})),
    );
    assert_eq!(retried.status, 409, "{}", retried.body);
    assert_eq!(
        retried.body["error"]["code"], "conflict",
        "{}",
        retried.body
    );

    let decided = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/recover"),
        "application/json",
        &body(&json!({"node": "s", "action": "success", "output": {"ok": true}})),
    );
    assert_eq!(decided.status, 202, "{}", decided.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true}));
    assert_eq!(finished["nodes"]["s"]["attempts"], 1);
    assert_eq!(run_ids(&address, "n16-child"), Vec::<String>::new());
}

/// N11：嵌套 region 里的慢 provider 在飞时硬杀 daemon → 重启后
/// `paused(interrupted)`；operator success 后继续，输出正确、已完成的 slow
/// 只跑一次（外层 region 包装节点按暂停落点重新进入，不算重跑已完成节点）。
#[test]
fn a_killed_daemon_reports_a_nested_in_flight_call_as_interrupted() {
    let (mut sandbox, address) = daemon_with_web_event_plugin(0x6a);
    let flow = json!({
        "ir": "flow/2.0", "id": "n11-region", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{
            "id": "outer", "kind": "region", "mode": "sequence",
            "body": {
                "nodes": [{
                    "id": "inner", "kind": "region", "mode": "sequence",
                    "body": {
                        "nodes": [
                            {"id": "slow", "kind": "task", "uses": "slow@1",
                             "out": {"ok": true}},
                            {"id": "done", "kind": "value",
                             "out": {"ok": {"$from": "/nodes/slow/out/ok"}}}
                        ],
                        "edges": [{"from": "slow", "to": "done"}]
                    },
                    "out": {"$from": "/nodes/done/out"}
                }],
                "edges": []
            },
            "out": {"$from": "/nodes/inner/out"}
        }], "edges": []}
    });
    assert_eq!(put_definition(&address, "n11-region", &flow).status, 200);
    let started = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({
            "flow": "n11-region",
            "bindings": {"slow@1": {"provider": "demo"}},
            "input": {}
        })),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    // slow 已写 node.started（窗口确定）；在 provider 睡完前硬杀。
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "nested slow call was never dispatched",
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = run_record(&address, &run);
            last.borrow()["nodes"]["slow"]["state"] == "started"
        },
        || format!("last run: {}", last.borrow()),
    );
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

    let paused = wait_for_pause(&sandbox, &address, &run, "interrupted", None);
    assert_eq!(paused["pause_node"], "slow");
    assert_eq!(paused["nodes"]["slow"]["state"], "started");
    assert_eq!(paused["nodes"]["slow"]["attempts"], 1);

    // operator success：补上慢调用的结果，region 继续跑 done。
    let decided = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/recover"),
        "application/json",
        &body(&json!({
            "node": "slow",
            "action": "success",
            "output": {"ok": true}
        })),
    );
    assert_eq!(decided.status, 202, "{}", decided.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true}));
    assert_eq!(finished["nodes"]["slow"]["attempts"], 1);
    assert_eq!(finished["nodes"]["done"]["attempts"], 1);
}

/// N11（subflow 版）：子流里的慢 provider 在飞时硬杀 daemon → 重启。
///
/// ADR-0055 §5：child 还活着就 reattach——父 run 恢复后重新接上同一 child（暂停
/// 路由带 `child_run`），不是落一个 `child_run=None` 的 interrupted 让子 run 永远
/// running；operator 通过父 run 裁决 child 的未知调用，最终输出精确、子 run
/// 终态可被 `clear` 收尾。
#[test]
fn a_killed_daemon_reattaches_an_in_flight_subflow_run() {
    let (mut sandbox, address) = daemon_with_web_event_plugin(0x6b);
    let child = json!({
        "ir": "flow/2.0", "id": "n11-child", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [
            {"id": "slow", "kind": "task", "uses": "slow@1", "out": {"ok": true}},
            {"id": "done", "kind": "value",
             "out": {"ok": {"$from": "/nodes/slow/out/ok"}}}
        ], "edges": [{"from": "slow", "to": "done"}]}
    });
    let root = json!({
        "ir": "flow/2.0", "id": "n11-root", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [
            {"id": "start", "kind": "value", "out": {}},
            // 只为声明 slow@1 绑定：子 run 继承父 run 的解析结果。
            {"id": "warm", "kind": "task", "uses": "slow@1"},
            {"id": "s", "kind": "subflow", "flow": "n11-child",
             "out": {"ok": {"$from": "/reply/ok"}}},
            {"id": "done", "kind": "value",
             "join": {"mode": "best_effort"},
             "out": {"ok": {"$from": "/nodes/s/out/ok"}}}
        ], "edges": [
            {"from": "start", "to": "warm", "when": false},
            {"from": "start", "to": "s"},
            {"from": "s", "to": "done"},
            // warm 跳过也算 done 的一条入边，done 是唯一 sink，输出就是它的值。
            {"from": "warm", "to": "done", "on": "settled"}
        ]}
    });
    let child_put = put_definition(&address, "n11-child", &child);
    assert_eq!(child_put.status, 200, "{}", child_put.body);
    let root_put = put_definition(&address, "n11-root", &root);
    assert_eq!(root_put.status, 200, "{}", root_put.body);
    let started = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &body(&json!({
            "flow": "n11-root",
            "bindings": {"slow@1": {"provider": "demo"}},
            "input": {}
        })),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let child_run = format!("{run}.s.1.n11-child");

    // slow 已写 node.started（窗口确定）；在 provider 睡完前硬杀。
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "subflow slow call was never dispatched",
        Duration::from_secs(20),
        || {
            *last.borrow_mut() = run_record(&address, &child_run);
            last.borrow()["nodes"]["slow"]["state"] == "started"
        },
        || format!("last child: {}", last.borrow()),
    );
    kill_and_restart(&mut sandbox);
    let address = sandbox.wait_for_http();

    // reattach：父 run 从「Running + subflow 节点 started」恢复，重新接上同一
    // child；child 的慢调用是未知副作用（非幂等写），由父 run 的暂停路由等裁决。
    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "parent never reattached the in-flight child",
        Duration::from_secs(60),
        || {
            *last.borrow_mut() = run_record(&address, &run);
            let record = last.borrow();
            record["status"] == "paused"
                && record["pause_reason"] == "interrupted"
                && record["child_run"] == json!(child_run)
        },
        || format!("last parent: {}", last.borrow()),
    );
    let reattached = last.into_inner();
    assert_eq!(reattached["pause_node"], "s");
    assert_eq!(reattached["status"], "paused");
    // 子 run 没有被 recover 误判/丢下：不是 failed、没有 flow_missing，仍是同一条
    // 且已随父 run 进入暂停（不是永远 running）。
    let child_after = run_record(&address, &child_run);
    assert_eq!(child_after["status"], "paused", "{child_after}");
    assert_eq!(child_after["pause_reason"], "interrupted", "{child_after}");
    assert!(child_after.get("error").is_none(), "{child_after}");
    assert_eq!(run_ids(&address, "n11-child"), vec![child_run.clone()]);
    assert_eq!(child_after["nodes"]["slow"]["attempts"], 1, "{child_after}");
    let log = flows_log(&address);
    assert!(
        !log.contains("flow_missing"),
        "子 run 被误判 flow_missing：{log}"
    );

    // operator success 经父 run 路由到 child 的 slow：补上这次派发的 mapped output。
    let decided = request(
        &address,
        "POST",
        &format!("/api/v1/runs/{run}/recover"),
        "application/json",
        &body(&json!({"node": "s", "action": "success", "output": {"ok": true}})),
    );
    assert_eq!(decided.status, 202, "{}", decided.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true}));
    assert_eq!(finished["nodes"]["s"]["attempts"], 1);
    // 恢复不重派子流：child run id、attempt 都不变，也没有新 child。
    let child_done = run_record(&address, &child_run);
    assert_eq!(child_done["status"], "succeeded", "{child_done}");
    assert_eq!(child_done["nodes"]["slow"]["attempts"], 1);
    assert_eq!(run_ids(&address, "n11-child"), vec![child_run.clone()]);

    // 父子都终态后 clear 能收尾，不留不可清理的 running 子 run。
    let cleared = request(&address, "DELETE", "/api/v1/runs", "", b"");
    assert_eq!(cleared.status, 200, "{}", cleared.body);
    assert!(cleared.body["deleted"]
        .as_array()
        .expect("deleted")
        .contains(&json!(child_run)));
    assert_eq!(
        request(
            &address,
            "GET",
            &format!("/api/v1/runs/{child_run}"),
            "",
            b""
        )
        .status,
        404
    );
}

/// 子流定义在起跑后被删：daemon 重启后父 run 用子 run 起跑时冻结的文档恢复
/// 并完成，输出与旧定义一致。
#[test]
fn a_restarted_subflow_uses_the_pinned_document_after_the_definition_is_deleted() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let child = json!({
        "ir": "flow/2.0", "id": "pinned-child", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [
            {"id": "ask", "kind": "human", "form": {"schema": {
                "type": "object", "required": ["ok"],
                "additionalProperties": false,
                "properties": {"ok": {"type": "boolean"}}
            }}},
            {"id": "done", "kind": "value",
             "out": {"ok": {"$from": "/nodes/ask/out/ok"}}}
        ], "edges": [{"from": "ask", "to": "done"}]}
    });
    let root = json!({
        "ir": "flow/2.0", "id": "pinned-root", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "s", "kind": "subflow", "flow": "pinned-child",
                             "out": {"r": {"$from": "/reply/ok"}}}], "edges": []}
    });
    assert_eq!(put_definition(&address, "pinned-child", &child).status, 200);
    assert_eq!(put_definition(&address, "pinned-root", &root).status, 200);
    let started = start_run(&address, "pinned-root", json!({}));
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();

    let paused = wait_for_pause(&sandbox, &address, &run, "wait_input", None);
    let wait_id = wait_id_of(&paused);
    let child_run = paused["child_run"].as_str().expect("child").to_string();
    assert_eq!(child_run, format!("{run}.s.1.pinned-child"));

    // 子流定义在起跑后被删：恢复只能靠子 run 的文档快照。
    let deleted = delete_definition(&address, "pinned-child");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    assert_eq!(
        request(
            &address,
            "GET",
            "/api/v1/flows/pinned-child/definition",
            "",
            b""
        )
        .status,
        404
    );

    kill_and_restart(&mut sandbox);
    let address = sandbox.wait_for_http();
    let recovered = request_when_ready(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
    assert_eq!(recovered.status, 200, "{}", recovered.body);
    assert_eq!(recovered.body["status"], "paused");
    assert_eq!(recovered.body["wait_id"], json!(wait_id));
    assert_eq!(recovered.body["child_run"], json!(child_run));

    let submitted = submit(&address, &run, &wait_id, json!({"ok": true}));
    assert_eq!(submitted.status, 202, "{}", submitted.body);
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"r": true}));
    assert_eq!(finished["nodes"]["s"]["attempts"], 1);
    let child_record = run_record(&address, &child_run);
    assert_eq!(child_record["status"], "succeeded", "{child_record}");
    assert_eq!(child_record["output"], json!({"ok": true}));
    assert_eq!(child_record["nodes"]["done"]["attempts"], 1);
    assert_eq!(run_ids(&address, "pinned-child"), vec![child_run]);
}

/// #820：根 run 与子 run 一样**先冻结文档快照，再写 `run.queued`**。
///
/// 在 `run.queued` 落盘后立刻杀进程（注入点 `run_queued`）：重启后这条 run
/// 必须能凭快照恢复。顺序反过来会留下「有 journal 无快照」的 run，恢复只能
/// `flow_missing`——这正是这条用例要卡住的崩溃窗口。
///
/// 平台中立：注入点会把 daemon 直接杀掉，HTTP 响应可能永远到不了（Linux 上
/// 比 Windows 更早断连），所以起 run 只发不读响应，用「进程退出 + 落盘文件」
/// 做确定性断言，不依赖崩溃前还能收到 HTTP 响应。
#[test]
fn a_root_run_pins_its_document_before_writing_the_journal() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon_with_env("127.0.0.1:0", &[("SVCD_TEST_CRASH_AFTER", "run_queued")]);
    let address = sandbox.wait_for_http();
    let flow = json!({
        "ir": "flow/2.0", "id": "pin-order", "version": "1.0.0",
        "contract": {}, "interface": {},
        "graph": {"nodes": [{"id": "v", "kind": "value", "out": {"ok": true}}], "edges": []}
    });
    assert_eq!(put_definition(&address, "pin-order", &flow).status, 200);

    start_run_expect_disconnect(&address, "pin-order");
    let mut child = sandbox.daemon.take().expect("daemon");
    wait_until_within(
        &sandbox,
        "daemon did not exit at the run_queued crash point",
        Duration::from_secs(20),
        || child.try_wait().expect("wait daemon").is_some(),
        || sandbox.daemon_log(),
    );
    drop(child);

    // 进程停在「`run.queued` 已提交、线程还没起」的窗口：快照必须已经落盘。
    let runs_dir = sandbox.data.join("flow-runs-v4");
    let run = only_run_snapshot(&runs_dir);
    assert!(
        runs_dir.join(format!("{run}.journal.meta")).is_file(),
        "`run.queued` 已提交（journal.meta 存在）"
    );
    assert!(
        runs_dir.join(format!("{run}.flow.json")).is_file(),
        "journal 落盘前根 run 的起跑快照必须已经冻结"
    );

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let listed = request_when_ready(
        &address,
        "GET",
        "/api/v1/runs?flow=pin-order&limit=50",
        "",
        b"",
    );
    let rows = listed.body.as_array().expect("runs");
    assert_eq!(
        rows.len(),
        1,
        "`run.queued` 已提交，重启后这条 run 必须还在：{}",
        listed.body
    );
    assert_eq!(rows[0]["run_id"], json!(run));
    // 启动清扫不能删有 journal 的快照；凭它恢复并跑完。
    assert!(runs_dir.join(format!("{run}.flow.json")).is_file());
    let finished = wait_for_status(&sandbox, &address, &run, "succeeded");
    assert_eq!(finished["output"], json!({"ok": true}));
}

/// 发一次「起 run」请求但不读响应：`run_queued` 注入点会在响应前杀掉 daemon，
/// 连接被关闭/重置都算预期。只关心请求已送达（否则 daemon 不会退出）。
fn start_run_expect_disconnect(address: &str, flow: &str) {
    let payload = body(&json!({"flow": flow, "bindings": {}, "input": {}}));
    let Ok(mut stream) = TcpStream::connect(address) else {
        return;
    };
    let head = request_head(
        address,
        "POST",
        "/api/v1/runs",
        "application/json",
        payload.len(),
        &[],
    );
    // 连接被对端先关掉（注入点已生效/daemon 已退出）时也继续往下走。
    if stream.write_all(head.as_bytes()).is_err() || stream.write_all(&payload).is_err() {
        return;
    }
    // 只做一次有界读取，不解析也不断言：`run_queued` 注入点在写响应前杀掉
    // daemon，Linux 上这里是 reset/EOF，Windows 上可能先收到半截数据——两种
    // 都算预期。读取本身保证连接活到请求被完整处理。
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut sink = [0u8; 64];
    let _ = stream.read(&mut sink);
}

/// 从 journal 根目录取唯一一条 run 的 id（按 `<run>.flow.json` 快照名）。
fn only_run_snapshot(runs_dir: &std::path::Path) -> String {
    let names: Vec<String> = std::fs::read_dir(runs_dir)
        .expect("runs dir")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".flow.json").map(str::to_string)
        })
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    names.into_iter().next().expect("run id")
}
