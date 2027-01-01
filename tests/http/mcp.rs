//! mcp http tests.

use super::*;

#[test]
fn http_mcp_streams_progress_for_tools_call() {
    // One JSON body is the default; an SSE progress stream is the opt-in, so
    // this test states it in the document instead of inferring it from Accept.
    let (sandbox, address) = daemon_with_web_event_plugin_conf(61, "mcp_streaming = on\n");
    set_password(&sandbox, TEST_PASSWORD);

    let body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {
            "name": "demo.status",
            "arguments": {},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
                "progressToken": "t1"
            }
        }
    }))
    .expect("body");

    let mut stream = TcpStream::connect(&address).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nAccept: application/json, text/event-stream\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: demo.status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        address,
        TEST_PASSWORD,
        body.len()
    );
    stream.write_all(request.as_bytes()).expect("write head");
    stream.write_all(&body).expect("write body");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("read response");

    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("headers");
    let head = String::from_utf8_lossy(&response[..split]);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: text/event-stream"),
        "{head}"
    );
    let text = String::from_utf8_lossy(&decode_chunked(&response[split + 4..])).to_string();
    let progress = text
        .find("notifications/progress")
        .expect("a progress event before the result");
    let final_at = text.find("\"id\":7").expect("the final response");
    assert!(
        progress < final_at,
        "progress must arrive before the final result: {text}"
    );
    assert!(text.contains("\"progressToken\":\"t1\""), "{text}");
    assert!(text.contains("pong"), "{text}");
}

/// A streaming MCP call is a long-lived stream: it draws from the same
/// `max_streams` budget as downloads, and a full budget refuses it with the
/// stable 503 before the plugin call starts.
#[test]
fn http_mcp_stream_consumes_the_long_lived_max_streams_budget() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("max_streams = 1\n");
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    set_password(&sandbox, TEST_PASSWORD);

    // Hold the only long-lived slot with a stalled download.
    let content = large_download_body();
    let put = raw_request(
        &address,
        "POST",
        "/api/v1/blobs",
        "application/octet-stream",
        &content,
    );
    assert_eq!(put.status, 200, "{:?}", put.body);
    let id = json_body(&put)["id"].as_str().expect("blob id").to_string();
    let mut stalled = TcpStream::connect(&address).expect("stalled connect");
    stalled
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    stalled
        .write_all(
            format!(
                "GET /api/v1/blobs/{} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                id, address
            )
            .as_bytes(),
        )
        .expect("stalled request");
    assert_eq!(read_response_head(&mut stalled).0, 200);

    let mut busy = mcp_stream_request(&address, 8, "demo.status");
    let (status, headers) = read_response_head(&mut busy);
    assert_eq!(status, 503, "a full stream budget refuses MCP SSE");
    assert_eq!(
        headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
            .map(|(_, value)| value.as_str()),
        Some("1"),
        "the busy response keeps the stable Retry-After contract"
    );
    drop(busy);

    // Releasing the stalled reader releases the slot for the same call.
    drop(stalled);
    let mut accepted = None;
    for _ in 0..200 {
        let mut candidate = mcp_stream_request(&address, 9, "demo.status");
        let (status, headers) = read_response_head(&mut candidate);
        if status == 200 {
            accepted = Some((candidate, headers));
            break;
        }
        assert_eq!(status, 503, "only the busy status is retried");
        drop(candidate);
        std::thread::sleep(Duration::from_millis(10));
    }
    let (mut stream, headers) = accepted.expect("the MCP stream fits after the release");
    assert!(
        headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("content-type") && value.contains("text/event-stream")
        }),
        "{headers:?}"
    );
    let mut body = Vec::new();
    stream.read_to_end(&mut body).expect("read the SSE body");
    let text = String::from_utf8_lossy(&decode_chunked(&body)).to_string();
    assert!(
        text.contains("\"id\":9"),
        "the stream ends with a result: {text}"
    );
}

/// A disconnected streaming MCP call must release its long-lived slot: with
/// `max_streams = 1`, a second streaming call can start as soon as the first
/// client goes away, even while the plugin call is still running. Both engines
/// own the slot: the Unix loop cancels the reactor call, and the Windows
/// fallback peeks the client socket and abandons the control read (#135).
#[test]
fn http_mcp_stream_disconnect_releases_the_budget() {
    let (_sandbox, address) = mcp_disconnect_sandbox();
    assert_mcp_disconnect_releases(&address, 11, None);
}

/// The same disconnect, but with a byte sent after the request body. The
/// Windows probe must drain bytes a `Connection: close` response can never
/// serve, or a FIN queued behind them would keep the slot until the hung call
/// ends.
#[cfg(windows)]
#[test]
fn http_mcp_stream_disconnect_with_trailing_bytes_releases_the_budget() {
    let (_sandbox, address) = mcp_disconnect_sandbox();
    assert_mcp_disconnect_releases(&address, 11, Some(b'G'));
}

/// When the management channel cannot be reached, the MCP stream still starts
/// with 200 + an SSE -32603, matching the old reactor's wire behaviour.
#[cfg(unix)]
#[test]
fn http_mcp_stream_reports_an_unreachable_channel_as_an_sse_error() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    set_password(&sandbox, TEST_PASSWORD);
    fs::remove_file(sandbox.data.join("run").join("svcd.sock")).expect("remove control socket");

    let body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 12,
        "method": "tools/call",
        "params": {
            "name": "demo.status",
            "arguments": {},
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientCapabilities": {},
                "progressToken": "t1"
            }
        }
    }))
    .expect("body");
    let mut stream = TcpStream::connect(&address).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let request = format!(
        "POST /mcp HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nContent-Type: application/json\r\nAccept: text/event-stream\r\nMCP-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: demo.status\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        address,
        TEST_PASSWORD,
        body.len()
    );
    stream.write_all(request.as_bytes()).expect("write head");
    stream.write_all(&body).expect("write body");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("read response");
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("headers");
    let head = String::from_utf8_lossy(&response[..split]);
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: text/event-stream"),
        "{head}"
    );
    let text = String::from_utf8_lossy(&decode_chunked(&response[split + 4..])).to_string();
    assert!(text.contains("\"code\":-32603"), "{text}");
    assert!(text.contains("svcd unreachable"), "{text}");

    // The control socket is gone, so stop the daemon directly; Drop would
    // otherwise wait for the unreachable shutdown RPC.
    if let Some(mut child) = sandbox.daemon.take() {
        let _ = child.kill();
        let _ = child.wait();
    }
}

/// One modern MCP request with the mirrored headers the transport requires.
fn mcp_post(address: &str, method: &str, name: Option<&str>, params: Value) -> Value {
    let mut params = params;
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientCapabilities": {}
    });
    let body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 21,
        "method": method,
        "params": params
    }))
    .expect("body");
    let mut headers = vec![
        ("Authorization", format!("Bearer {}", TEST_PASSWORD)),
        ("Accept", "application/json".to_string()),
        ("MCP-Protocol-Version", "2026-07-28".to_string()),
        ("Mcp-Method", method.to_string()),
    ];
    if let Some(name) = name {
        headers.push(("Mcp-Name", name.to_string()));
    }
    let headers: Vec<(&str, &str)> = headers
        .iter()
        .map(|(name, value)| (*name, value.as_str()))
        .collect();
    let response = raw_request_with(address, "POST", "/mcp", "application/json", &body, &headers);
    assert_eq!(
        response.status,
        200,
        "{}",
        String::from_utf8_lossy(&response.body)
    );
    json_body(&response)
}

/// `tools/call` with the name mirrored into `Mcp-Name`.
fn mcp_call(address: &str, name: &str, arguments: Value) -> Value {
    mcp_post(
        address,
        "tools/call",
        Some(name),
        json!({ "name": name, "arguments": arguments }),
    )
}

/// The JSON payload inside a successful or failed tool result.
fn tool_payload(response: &Value) -> Value {
    let text = response["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_else(|| panic!("no tool result text: {response}"));
    serde_json::from_str(text).unwrap_or_else(|error| panic!("{error}: {text}"))
}

/// The daemon's management table rides in `tools/list`, and a management call
/// is translated at the MCP face to its control method — the same code path
/// the CLI uses, so the payload is identical (#420).
#[test]
fn http_mcp_lists_and_calls_the_daemon_management_tools() {
    let (sandbox, address) = daemon_with_web_event_plugin_conf(73, "");
    set_password(&sandbox, TEST_PASSWORD);

    let mcp = |method: &str, name: Option<&str>, params: Value| -> Value {
        mcp_post(&address, method, name, params)
    };
    let tool_call = |name: &str, arguments: Value| -> Value { mcp_call(&address, name, arguments) };

    let listed = mcp("tools/list", None, json!({}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    assert!(names.contains(&"svcd.services"), "{names:?}");
    assert!(names.contains(&"demo.status"), "{names:?}");
    let tool = |name: &str| {
        listed["result"]["tools"]
            .as_array()
            .expect("tools")
            .iter()
            .find(|tool| tool["name"] == name)
            .unwrap_or_else(|| panic!("missing tool {name}"))
    };
    assert_eq!(tool("svcd.services")["annotations"]["readOnlyHint"], true);
    assert_eq!(tool("svcd.stop")["annotations"]["readOnlyHint"], false);
    assert_eq!(tool("demo.status")["annotations"]["readOnlyHint"], true);
    assert_eq!(
        tool("demo.slow")["annotations"]["readOnlyHint"],
        false,
        "a capability without effect defaults to write"
    );

    let services = tool_call("svcd.services", json!({}));
    assert_eq!(services["result"]["isError"], false, "{services}");
    let payload = tool_payload(&services);
    assert!(
        payload["services"]
            .as_array()
            .expect("services")
            .iter()
            .any(|service| service["summary"]["id"] == "demo"),
        "{payload}"
    );

    let described = tool_call("svcd.describe", json!({"id": "demo"}));
    let payload = tool_payload(&described);
    assert_eq!(payload["summary"]["id"], "demo", "{payload}");

    // A management failure is a tool error the model can act on, not a
    // JSON-RPC error that kills the session.
    let missing = tool_call("svcd.describe", json!({"id": "nope"}));
    assert_eq!(missing["result"]["isError"], true, "{missing}");
    assert!(
        missing["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("unknown service"),
        "{missing}"
    );
    assert!(
        missing["result"]["_meta"]["io.svcd/call"]
            .as_u64()
            .is_some(),
        "a failed management call names the call: {missing}"
    );

    let logs = tool_call("svcd.logs", json!({"lines": 5}));
    assert_eq!(logs["result"]["isError"], false, "{logs}");
    assert!(tool_payload(&logs)["text"].is_string(), "{logs}");
}

/// Request 待办的管理入口也在 `tools/list`：operator MCP 可直接列、读、回答；
/// 过滤/游标与错误是工具错误，不会杀掉会话。
#[test]
fn http_mcp_exposes_flow_request_tools() {
    let (sandbox, address) = daemon_with_web_event_plugin_conf(77, "");
    set_password(&sandbox, TEST_PASSWORD);

    let listed = mcp_post(&address, "tools/list", None, json!({}));
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for name in [
        "svcd.flow_requests_list",
        "svcd.flow_request",
        "svcd.flow_request_answer",
    ] {
        assert!(names.contains(&name), "missing {name}: {names:?}");
    }

    let listing = mcp_call(
        &address,
        "svcd.flow_requests_list",
        json!({"kind": "question", "status": "pending", "deadline": true, "limit": 5}),
    );
    assert_eq!(listing["result"]["isError"], false, "{listing}");
    assert_eq!(tool_payload(&listing)["requests"], json!([]));

    let bad_filter = mcp_call(
        &address,
        "svcd.flow_requests_list",
        json!({"kind": "weird"}),
    );
    assert_eq!(bad_filter["result"]["isError"], true, "{bad_filter}");
    assert!(
        bad_filter["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("kind"),
        "{bad_filter}"
    );
    let missing = mcp_call(&address, "svcd.flow_request", json!({"id": "q-1"}));
    assert_eq!(missing["result"]["isError"], true, "{missing}");
    assert!(
        missing["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("没有 request q-1"),
        "{missing}"
    );
    let incomplete = mcp_call(
        &address,
        "svcd.flow_request_answer",
        json!({"group_id": "g-1", "submission_id": "sub-1"}),
    );
    assert_eq!(incomplete["result"]["isError"], true, "{incomplete}");
    assert!(
        incomplete["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("answers"),
        "{incomplete}"
    );
    let absent = mcp_call(
        &address,
        "svcd.flow_request_answer",
        json!({"group_id": "g-1", "submission_id": "sub-1", "answers": {}}),
    );
    assert_eq!(absent["result"]["isError"], true, "{absent}");
    assert!(
        absent["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("没有匹配的 RequestGroup"),
        "{absent}"
    );
}

/// 真实 Request journal 夹具经 MCP：游标分页、过滤列表、get、answer、重放与
/// 冲突/迟到答案。
#[cfg(feature = "flow")]
#[test]
fn http_mcp_lists_paginates_and_answers_a_real_request_fixture() {
    let mut sandbox = Sandbox::new();
    install_request_fixture(&sandbox);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    set_password(&sandbox, TEST_PASSWORD);

    let last = std::cell::RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "MCP Request 夹具一直没有出现",
        Duration::from_secs(20),
        || {
            let listed = mcp_call(&address, "svcd.flow_requests_list", json!({}));
            *last.borrow_mut() = listed;
            last.borrow()["result"]["isError"] == json!(false)
                && tool_payload(&last.borrow())["requests"]
                    .as_array()
                    .is_some_and(|rows| rows.len() == 4)
        },
        || format!("last: {}", last.borrow()),
    );

    let first = mcp_call(&address, "svcd.flow_requests_list", json!({"limit": 2}));
    assert_eq!(first["result"]["isError"], false, "{first}");
    let first = tool_payload(&first);
    let first_ids: Vec<&str> = first["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .map(|row| row["id"].as_str().expect("request id"))
        .collect();
    assert_eq!(first_ids, ["q-b1", "q-b2"]);
    let cursor = first["next"].as_str().expect("next cursor").to_string();
    let second = mcp_call(
        &address,
        "svcd.flow_requests_list",
        json!({"limit": 2, "cursor": cursor}),
    );
    assert_eq!(second["result"]["isError"], false, "{second}");
    let second = tool_payload(&second);
    let second_ids: Vec<&str> = second["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .map(|row| row["id"].as_str().expect("request id"))
        .collect();
    assert_eq!(second_ids, ["q-a1", "q-a2"]);
    assert!(second.get("next").is_none(), "{second}");

    let filtered = mcp_call(
        &address,
        "svcd.flow_requests_list",
        json!({"flow": "fixture-a", "status": "pending"}),
    );
    assert_eq!(filtered["result"]["isError"], false, "{filtered}");
    let filtered = tool_payload(&filtered);
    let ids: Vec<&str> = filtered["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .map(|row| row["id"].as_str().expect("request id"))
        .collect();
    assert_eq!(ids, ["q-a1", "q-a2"]);
    let got = mcp_call(&address, "svcd.flow_request", json!({"id": "q-a1"}));
    assert_eq!(got["result"]["isError"], false, "{got}");
    let got = tool_payload(&got);
    assert_eq!(got["id"], "q-a1");
    assert_eq!(got["group_id"], "group-a");

    let answer = json!({
        "group_id": "group-a",
        "submission_id": "sub-mcp",
        "answers": {"q-a1": "yes", "q-a2": "no"}
    });
    let answered = mcp_call(&address, "svcd.flow_request_answer", answer.clone());
    assert_eq!(answered["result"]["isError"], false, "{answered}");
    let answered = tool_payload(&answered);
    assert_eq!(answered["accepted"], true);
    assert_eq!(answered["group_id"], "group-a");
    assert_eq!(answered["submission_id"], "sub-mcp");
    assert!(answered["attempt_id"].as_str().is_some());
    let replay = mcp_call(&address, "svcd.flow_request_answer", answer.clone());
    assert_eq!(replay["result"]["isError"], false, "{replay}");
    assert_eq!(tool_payload(&replay), answered);

    let mut different = answer.clone();
    different["answers"] = json!({"q-a1": "no", "q-a2": "no"});
    let different = mcp_call(&address, "svcd.flow_request_answer", different);
    assert_eq!(different["result"]["isError"], true, "{different}");
    assert!(
        different["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("submission_id 已用于不同的答案"),
        "{different}"
    );
    let mut late = answer;
    late["submission_id"] = json!("sub-mcp-2");
    let late = mcp_call(&address, "svcd.flow_request_answer", late);
    assert_eq!(late["result"]["isError"], true, "{late}");
    assert!(
        late["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("已由另一个 submission_id 解决"),
        "{late}"
    );
    let resolved = mcp_call(
        &address,
        "svcd.flow_requests_list",
        json!({"status": "resolved"}),
    );
    assert_eq!(resolved["result"]["isError"], false, "{resolved}");
    let resolved = tool_payload(&resolved);
    let ids: Vec<&str> = resolved["requests"]
        .as_array()
        .expect("requests")
        .iter()
        .map(|row| row["id"].as_str().expect("request id"))
        .collect();
    assert_eq!(ids, ["q-a1", "q-a2"]);
}

/// The plugin-only management verbs are part of the same `svcd.*` table and
/// run through the manage layer, so the payload is the one the CLI prints
/// (#425).
#[test]
fn http_mcp_calls_the_plugin_management_tools() {
    let (sandbox, address) = daemon_with_web_event_plugin_conf(75, "");
    set_password(&sandbox, TEST_PASSWORD);

    let located = mcp_call(&address, "svcd.where", json!({"id": "demo"}));
    let payload = tool_payload(&located);
    assert_eq!(payload["installed"], true, "{payload}");
    assert_eq!(payload["available"], true, "{payload}");

    let written = mcp_call(
        &address,
        "svcd.config_write",
        json!({"id": "demo", "text": "x=1\n"}),
    );
    assert_eq!(written["result"]["isError"], false, "{written}");

    let config = mcp_call(&address, "svcd.config", json!({"id": "demo"}));
    assert_eq!(tool_payload(&config)["text"], "x=1\n", "{config}");

    // The `file` candidate reads a local file; the `reset` candidate is covered
    // by the manage-layer test that has a packaged template.
    let source = sandbox.config.join("new-config");
    fs::write(&source, b"y=2\n").expect("write config source");
    let written = mcp_call(
        &address,
        "svcd.config_write",
        json!({"id": "demo", "file": source.to_string_lossy().to_string()}),
    );
    assert_eq!(written["result"]["isError"], false, "{written}");
    let config = mcp_call(&address, "svcd.config", json!({"id": "demo"}));
    assert_eq!(tool_payload(&config)["text"], "y=2\n", "{config}");

    // The describe payload is the CLI's `svc status --json` payload.
    let described = mcp_call(&address, "svcd.describe", json!({"id": "demo"}));
    let payload = tool_payload(&described);
    let cli = sandbox.run_svc(&["status", "demo", "--json"]);
    assert_eq!(
        cli.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let cli_payload: Value = serde_json::from_slice(&cli.stdout).expect("cli status json");
    assert_eq!(
        payload, cli_payload,
        "MCP describe must match the CLI payload"
    );

    let missing = mcp_call(&address, "svcd.where", json!({"id": "nope"}));
    assert_eq!(missing["result"]["isError"], true, "{missing}");
    assert!(
        missing["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("unknown plugin"),
        "{missing}"
    );

    // The package the sandbox installed is reproducible from the same key, so
    // verify can run against a real signed .spk.
    let package = web_event_plugin_bundle(&SigningKey::from_bytes(&[75; 32]), "demo");
    let spk = sandbox.config.join("demo.spk");
    fs::write(&spk, &package).expect("write package");
    let verified = mcp_call(
        &address,
        "svcd.verify",
        json!({"path": spk.to_string_lossy().to_string()}),
    );
    let payload = tool_payload(&verified);
    assert_eq!(payload["ok"], true, "{payload}");
    assert_eq!(payload["id"], "demo", "{payload}");

    let out = sandbox.config.join("demo.spkb");
    let exported = mcp_call(
        &address,
        "svcd.export",
        json!({"id": "demo", "out": out.to_string_lossy().to_string()}),
    );
    assert_eq!(exported["result"]["isError"], false, "{exported}");
    assert!(out.is_file(), "the export must land on disk");

    let bogus = sandbox.config.join("not-a-package.txt");
    fs::write(&bogus, b"hello").expect("write bogus");
    let refused = mcp_call(
        &address,
        "svcd.verify",
        json!({"path": bogus.to_string_lossy().to_string()}),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    // A failed verify keeps the CLI's `{ok:false,file,error}` report shape.
    let payload = tool_payload(&refused);
    assert_eq!(payload["ok"], false, "{payload}");
    assert_eq!(payload["file"], "not-a-package.txt", "{payload}");
    assert!(payload["error"].as_str().is_some(), "{payload}");
}

/// `plugin bundle` is a manage-layer function, so the MCP tool packs the same
/// artifact the CLI does; the result verifies with `svcd.verify` (#426).
#[test]
fn http_mcp_bundles_a_directory_into_a_signed_package() {
    let (sandbox, address) = daemon_with_web_event_plugin_conf(79, "");
    set_password(&sandbox, TEST_PASSWORD);

    let key = SigningKey::from_bytes(&[79; 32]);
    let key_path = sandbox.config.join("bundle.key");
    fs::write(&key_path, pem_from_private(&key.to_bytes())).expect("key");

    let source = sandbox.config.join("bundle-src");
    let bin = source.join("payload").join("bin");
    fs::create_dir_all(&bin).expect("bin");
    fs::write(bin.join("tool"), b"#!/bin/sh\nexit 0\n").expect("payload");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(bin.join("tool"), fs::Permissions::from_mode(0o755)).expect("mode");
    }

    let out = sandbox.config.join("bundled.spk");
    let bundled = mcp_call(
        &address,
        "svcd.bundle",
        json!({
            "dir": source.to_string_lossy().to_string(),
            "out": out.to_string_lossy().to_string(),
            "key": key_path.to_string_lossy().to_string(),
            "id": "bundled",
            "name": "bundled",
            "version": "1.0.0",
            "exec": "payload/bin/tool",
            "desc": "bundle test"
        }),
    );
    assert_eq!(bundled["result"]["isError"], false, "{bundled}");
    assert!(out.is_file(), "the package must land on disk");

    let verified = mcp_call(
        &address,
        "svcd.verify",
        json!({"path": out.to_string_lossy().to_string()}),
    );
    let payload = tool_payload(&verified);
    assert_eq!(payload["id"], "bundled", "{payload}");
    assert_eq!(payload["version"], "1.0.0", "{payload}");
    assert_eq!(payload["signature"]["trusted"], false, "{payload}");

    // A relative directory is refused by the parser before anything is read.
    let relative = mcp_call(
        &address,
        "svcd.bundle",
        json!({"dir": "src", "out": out.to_string_lossy().to_string()}),
    );
    assert_eq!(relative["result"]["isError"], true, "{relative}");
}
