#![cfg(test)]
//! `svcd.call` 的宿主侧路由（#618）：查目标、走同一条调用路径、按帧回复。

use super::*;

use crate::supervise::ops::slot::BridgeCall;

fn call_as(
    plugin: &str,
    service: &str,
    capability: &str,
    arguments: Value,
) -> (BridgeCall, mpsc::Receiver<String>) {
    let (tx, rx) = mpsc::sync_channel(4);
    (
        BridgeCall {
            plugin: plugin.into(),
            request: 7,
            service: service.into(),
            capability: capability.into(),
            arguments,
            timeout_ms: None,
            reply: tx,
        },
        rx,
    )
}

fn call_with(
    service: &str,
    capability: &str,
    arguments: Value,
) -> (BridgeCall, mpsc::Receiver<String>) {
    call_as("demo", service, capability, arguments)
}

fn call(service: &str, capability: &str) -> (BridgeCall, mpsc::Receiver<String>) {
    call_with(service, capability, json!({}))
}

fn daemon() -> Daemon {
    let (_sender, receiver) = mpsc::channel();
    Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    )
}

fn flow_bridge(daemon: &mut Daemon, plugin: &str, capability: &str, arguments: Value) -> Value {
    let (request, rx) = call_as(plugin, "flow", capability, arguments);
    daemon.handle_bridge(&clock(), request);
    frame(&rx)
}

fn start_activity_run(daemon: &mut Daemon, id: &str) -> String {
    let doc = crate::flow::validate::parse(json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "act", "kind": "activity", "uses": "echo@1"}],
            "edges": []
        }
    }))
    .expect("flow doc");
    let request = crate::daemon::flow_runtime::StartRequest {
        flow: id.to_string(),
        version: None,
        input: None,
        params: None,
        bindings: json!({"echo@1": {"provider": "worker-a"}}),
        trigger: None,
    };
    let Daemon { flow, host, .. } = daemon;
    flow.start_doc(host, doc, request).expect("start activity")
}

fn wait_run_status(daemon: &mut Daemon, run: &str, want: crate::flow::run::RunStatus) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        {
            let Daemon {
                flow,
                host,
                blocking,
                jobs,
                ..
            } = daemon;
            let control = flow.pump(host, blocking, jobs);
            for call in control {
                (call.done)(Ok(crate::kernel::contract::Reply::Value(
                    json!({"ok": true}),
                )));
            }
        }
        if daemon
            .flow
            .view(run)
            .is_some_and(|view| view.status == want)
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "run {run} never reached {want:?}"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn frame(rx: &mpsc::Receiver<String>) -> Value {
    let line = rx.try_recv().expect("one reply frame");
    serde_json::from_str(&line).expect("frame json")
}

fn catalog(daemon: &mut Daemon, arguments: Value) -> Value {
    let (request, rx) = call_as("agent", "svcd", "capability_catalog", arguments);
    daemon.handle_bridge(&clock(), request);
    frame(&rx)
}

fn live_plugin(id: &str, caps: &[&str]) -> Service {
    let mut service = plugin(id, caps);
    service.exec.as_mut().expect("plugin exec").modes = crate::kernel::registry::Modes {
        service: false,
        tool: true,
        concurrent: true,
    };
    service
}

#[test]
fn a_builtin_capability_answers_the_plugin_on_the_same_id() {
    let mut daemon = daemon();
    let (request, rx) = call("svc", "version");
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["id"], 7);
    assert!(
        reply["result"]["version"].is_string(),
        "unexpected reply: {reply}"
    );
    assert!(reply.get("error").is_none());
}

#[test]
fn an_unknown_service_is_refused_and_named() {
    let mut daemon = daemon();
    let (request, rx) = call("nope", "query");
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32001);
    assert!(reply["error"]["message"]
        .as_str()
        .expect("message")
        .contains("nope"));
}

#[test]
fn an_unknown_capability_is_refused_and_named() {
    let mut daemon = daemon();
    let (request, rx) = call("svc", "nope");
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32601);
    assert!(reply["error"]["message"]
        .as_str()
        .expect("message")
        .contains("svc.nope"));
}

#[test]
fn a_plugin_cannot_call_itself() {
    let mut daemon = daemon();
    let (request, rx) = call("demo", "query");
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32602);
}

#[test]
fn a_plugin_target_reaches_capability_validation() {
    let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
    registry
        .insert(super::plugin("sibling", &["query"]))
        .expect("insert");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry, receiver, None);
    let (request, rx) = call("sibling", "missing");
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32601);
    assert!(reply["error"]["message"]
        .as_str()
        .expect("message")
        .contains("unknown capability sibling.missing"));
}

#[test]
fn a_target_without_a_runtime_is_refused() {
    let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
    let mut ghost = super::service("ghost", &[]);
    ghost.contract = crate::kernel::registry::contract_for(
        "ghost",
        "1.0.0",
        vec![super::capability("query")],
        crate::kernel::registry::Carrier::Slot,
        &crate::platform::limits::test_default(),
    );
    // No exec and no impl_ref: the registry knows the service, no carrier owns
    // it.
    ghost.exec = None;
    registry.insert(ghost).expect("insert");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry, receiver, None);
    let (request, rx) = call("ghost", "query");
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32001);
}

#[test]
fn host_event_subscriptions_are_validated_and_pruned_when_plugin_restarts() {
    let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
    registry.insert(plugin("agent", &[])).expect("insert");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry, receiver, None);

    let (request, rx) = call_as(
        "agent",
        "svcd",
        "events_subscribe",
        json!({"topics": ["service.unknown_changed"]}),
    );
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32602);
    assert!(reply["error"]["message"]
        .as_str()
        .expect("message")
        .contains("not open to plugin subscriptions"));

    {
        let slot = daemon.host.slots.get_mut("agent").expect("slot");
        slot.machine.state = State::Running;
        slot.machine.pid = Some(4242);
        slot.machine.since_ms = 9;
    }
    let (request, rx) = call_as(
        "agent",
        "svcd",
        "events_subscribe",
        json!({"topics": ["service.config_changed", "service.state_changed", "service.flow_run_changed", "service.flow_run_progress"]}),
    );
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["result"]["seq"], 0, "unexpected reply: {reply}");
    daemon
        .host_events
        .publish_service_config_changed("mcp")
        .expect("publish");
    assert!(daemon.dispatch_host_events(clock().now()));

    // pid/since 变化代表插件进程已重启：旧订阅作废，必须重新订阅。
    {
        let slot = daemon.host.slots.get_mut("agent").expect("slot");
        slot.machine.pid = Some(5252);
    }
    assert!(!daemon.dispatch_host_events(clock().now()));
    assert!(daemon.plugin_event_subs.is_empty());

    let (request, rx) = call_as("agent", "svcd", "events_unsubscribe", json!({}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["result"]["ok"], true);
}

#[test]
fn host_event_subscriptions_reject_unknown_or_non_plugin_namespaces() {
    let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
    registry.insert(plugin("agent", &[])).expect("insert agent");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry, receiver, None);
    for topic in ["ghost.approval.requested", "file.changed"] {
        let (request, rx) = call_as(
            "agent",
            "svcd",
            "events_subscribe",
            json!({"topics": [topic]}),
        );
        daemon.handle_bridge(&clock(), request);
        let reply = frame(&rx);
        assert_eq!(reply["error"]["code"], -32602, "unexpected reply: {reply}");
        assert!(reply["error"]["message"]
            .as_str()
            .expect("message")
            .contains("not under a known plugin namespace"));
    }
}

#[test]
fn plugin_events_publish_is_namespaced_and_reaches_subscribers() {
    let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
    registry.insert(plugin("agent", &[])).expect("insert agent");
    registry
        .insert(plugin("webxui", &[]))
        .expect("insert webxui");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry, receiver, None);
    for id in ["agent", "webxui"] {
        let slot = daemon.host.slots.get_mut(id).expect("slot");
        slot.machine.state = State::Running;
        slot.machine.pid = Some(4242);
        slot.machine.since_ms = 9;
    }
    let (request, rx) = call_as(
        "webxui",
        "svcd",
        "events_subscribe",
        json!({"topics": ["agent.approval.requested"]}),
    );
    daemon.handle_bridge(&clock(), request);
    assert_eq!(frame(&rx)["result"]["seq"], 0);

    let (request, rx) = call_as(
        "webxui",
        "svcd",
        "events_publish",
        json!({"topic": "agent.approval.requested", "payload": {}}),
    );
    daemon.handle_bridge(&clock(), request);
    let denied = frame(&rx);
    assert_eq!(denied["error"]["code"], -32602);
    assert!(denied["error"]["message"]
        .as_str()
        .unwrap()
        .contains("may only publish topics under webxui.*"));

    let payload = json!({"session_id": "s1", "tool_call_id": "c1"});
    let (request, rx) = call_as(
        "agent",
        "svcd",
        "events_publish",
        json!({"topic": "agent.approval.requested", "payload": payload.clone()}),
    );
    daemon.handle_bridge(&clock(), request);
    let published = frame(&rx);
    assert_eq!(
        published["result"]["seq"], 1,
        "unexpected reply: {published}"
    );
    assert!(daemon.dispatch_host_events(clock().now()));
    let notifications = daemon
        .host
        .slots
        .get_mut("webxui")
        .expect("webxui slot")
        .take_test_notifications();
    assert_eq!(notifications.len(), 1);
    assert_eq!(notifications[0].method, "notifications/host_event");
    assert_eq!(
        notifications[0].params,
        json!({
            "seq": 1,
            "topic": "agent.approval.requested",
            "payload": payload,
        })
    );
}

#[test]
fn plugin_events_publish_succeeds_without_subscribers_and_rejects_oversized_payload() {
    let mut registry = Registry::with_builtin(&crate::platform::limits::test_default());
    registry.insert(plugin("agent", &[])).expect("insert agent");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry, receiver, None);
    let slot = daemon.host.slots.get_mut("agent").expect("agent slot");
    slot.machine.state = State::Running;
    slot.machine.pid = Some(4242);
    slot.machine.since_ms = 9;

    let (request, rx) = call_as(
        "agent",
        "svcd",
        "events_publish",
        json!({"topic": "agent.status.changed", "payload": {"ok": true}}),
    );
    daemon.handle_bridge(&clock(), request);
    let published = frame(&rx);
    assert_eq!(
        published["result"]["seq"], 1,
        "unexpected reply: {published}"
    );

    let (request, rx) = call_as(
        "agent",
        "svcd",
        "events_publish",
        json!({
            "topic": "agent.status.changed",
            "payload": {"text": "x".repeat(16 * 1024)}
        }),
    );
    daemon.handle_bridge(&clock(), request);
    let rejected = frame(&rx);
    assert_eq!(rejected["error"]["code"], -32602);
    assert!(rejected["error"]["message"]
        .as_str()
        .expect("message")
        .contains("at most 16 KiB"));
}

#[test]
fn a_full_reply_queue_drops_the_answer_without_blocking() {
    let mut daemon = daemon();
    let (tx, rx) = mpsc::sync_channel(1);
    tx.try_send("first".to_string()).expect("fill the queue");
    let request = BridgeCall {
        plugin: "demo".into(),
        request: 7,
        service: "svc".into(),
        capability: "version".into(),
        arguments: json!({}),
        timeout_ms: None,
        reply: tx,
    };
    daemon.handle_bridge(&clock(), request);
    assert_eq!(rx.try_recv().expect("the pre-filled frame"), "first");
    assert!(
        rx.try_recv().is_err(),
        "the answer was dropped, not queued behind a full channel"
    );
}

#[test]
fn the_host_capability_catalog_exposes_sources_and_stays_out_of_tool_projections() {
    let mut demo = live_plugin("demo", &["echo"]);
    demo.display_name = Some("演示插件".into());
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        registry(vec![
            demo,
            plugin("stopped", &["echo"]),
            live_plugin("agent", &["status"]),
            live_plugin("mcp", &["tools"]),
        ]),
        receiver,
        None,
    );
    let before = daemon
        .tools_page(None, None, now())
        .expect("registry.tools before the query");

    let reply = catalog(&mut daemon, json!({}));
    assert!(reply.get("error").is_none(), "unexpected reply: {reply}");
    let result = &reply["result"];
    assert_eq!(result["version"], daemon.catalog.version());
    let tools = result["tools"].as_array().expect("tools");
    let echo = tools
        .iter()
        .find(|tool| tool["name"] == "demo.echo")
        .expect("demo.echo");
    assert_eq!(echo["plugin"], "demo");
    assert_eq!(echo["pluginName"], "演示插件");
    assert_eq!(echo["annotations"]["readOnlyHint"], false);
    let management = tools
        .iter()
        .find(|tool| tool["name"] == "svcd.services")
        .expect("svcd.services");
    assert_eq!(management["plugin"], "svcd");
    assert_eq!(management["pluginName"], "svcd");
    for hidden in [
        "stopped.start",
        "agent.status",
        "mcp.tools",
        "svcd.start",
        "svcd.shutdown",
        "svcd.capability_catalog",
    ] {
        assert!(
            tools.iter().all(|tool| tool["name"] != hidden),
            "host catalog must not contain {hidden}"
        );
    }

    let page = daemon
        .tools_page(None, None, now())
        .expect("registry.tools page");
    assert_eq!(
        before, page,
        "the internal query must not change tools/list"
    );
    assert!(page["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .all(|tool| tool["name"] != "svcd.capability_catalog"));
    assert!(crate::face::mcp_tools::management_tool("svcd.capability_catalog").is_none());

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "svcd.capability_catalog"}),
    );
    let response = wait(&mut daemon, &call);
    assert_eq!(response.error.expect("error").code, -32602);
}

#[test]
fn the_host_capability_catalog_advances_with_registry_changes() {
    let mut daemon = Daemon::new(
        registry(vec![live_plugin("demo", &["echo"])]),
        mpsc::channel().1,
        None,
    );
    let first = catalog(&mut daemon, json!({"limit": 1}));
    let first_version = first["result"]["version"].as_u64().expect("version");
    let stale_cursor = first["result"]["next"]
        .as_str()
        .expect("the registry has more than one tool")
        .to_string();

    let mut extra = live_plugin("extra", &["ping"]);
    extra.display_name = Some("额外插件".into());
    daemon
        .finish_install(
            crate::kernel::call::CallId::FIRST,
            "extra",
            "1.0.0",
            false,
            extra,
            false,
            false,
            false,
            false,
            &clock(),
        )
        .expect("the install path commits the plugin and bumps the catalog");

    let stale = catalog(&mut daemon, json!({"cursor": stale_cursor}));
    assert_eq!(stale["error"]["code"], -32602, "unexpected reply: {stale}");

    let mut names = Vec::new();
    let mut cursor: Option<String> = None;
    let mut version = None;
    loop {
        let mut arguments = json!({"limit": 2});
        if let Some(cursor) = cursor.take() {
            arguments["cursor"] = json!(cursor);
        }
        let reply = catalog(&mut daemon, arguments);
        assert!(reply.get("error").is_none(), "unexpected reply: {reply}");
        let result = &reply["result"];
        version = result["version"].as_u64();
        for tool in result["tools"].as_array().expect("tools") {
            names.push(tool["name"].as_str().expect("name").to_string());
        }
        cursor = result["next"].as_str().map(str::to_string);
        if cursor.is_none() {
            break;
        }
    }
    let refreshed = version.expect("version");
    assert!(
        refreshed > first_version,
        "{refreshed} must exceed {first_version}"
    );
    assert!(names.contains(&"extra.ping".to_string()), "{names:?}");
    assert!(!names.contains(&"svcd.capability_catalog".to_string()));
}

#[test]
fn a_plugin_reaches_the_reserved_flow_worker_and_request_services_through_the_bridge() {
    let mut daemon = daemon();
    daemon
        .host
        .registry
        .insert(live_plugin("worker-a", &["echo"]))
        .expect("worker provider");
    let (request, rx) = call_as(
        "worker-a",
        "flow",
        "worker.register",
        json!({"provider": "worker-a", "capacity": 2}),
    );
    daemon.handle_bridge(&clock(), request);
    let registered = frame(&rx);
    assert!(
        registered["result"]["session_id"].is_string(),
        "{registered}"
    );
    assert_eq!(registered["result"]["capacity"], 2);

    let (request, rx) = call_as(
        "worker-b",
        "flow",
        "worker.register",
        json!({"provider": "worker-a"}),
    );
    daemon.handle_bridge(&clock(), request);
    let denied = frame(&rx);
    assert!(denied.get("error").is_some(), "{denied}");
    assert_eq!(denied["error"]["code"], -32000);

    let (request, rx) = call_as("worker-a", "flow", "requests.list", json!({}));
    daemon.handle_bridge(&clock(), request);
    let listed = frame(&rx);
    assert_eq!(listed["result"]["requests"], json!([]), "{listed}");

    let (request, rx) = call_as("worker-a", "flow", "no_such_capability", json!({}));
    daemon.handle_bridge(&clock(), request);
    let unknown = frame(&rx);
    assert_eq!(unknown["error"]["code"], -32601, "{unknown}");
}

#[test]
fn a_bridge_worker_claims_answers_and_finishes_an_activity_run() {
    let mut daemon = daemon();
    let mut provider = live_plugin("worker-a", &["echo"]);
    provider.version = "1.0.0".into();
    provider.contract.version = "1.0.0".into();
    daemon
        .host
        .registry
        .insert(provider.clone())
        .expect("worker provider");
    let run = start_activity_run(&mut daemon, "bridge-activity");
    wait_run_status(&mut daemon, &run, crate::flow::run::RunStatus::Parked);
    let registered = flow_bridge(
        &mut daemon,
        "worker-a",
        "worker.register",
        json!({"provider": "worker-a", "capacity": 1}),
    );
    let session = registered["result"]["session_id"]
        .as_str()
        .expect("session id")
        .to_string();
    let claimed = flow_bridge(
        &mut daemon,
        "worker-a",
        "worker.claim",
        json!({"session_id": session, "request_id": "claim-1"}),
    );
    let grants = claimed["result"]["grants"].as_array().expect("grants");
    assert_eq!(grants.len(), 1, "{claimed}");
    let grant = &grants[0];
    let heartbeat = flow_bridge(
        &mut daemon,
        "worker-a",
        "worker.heartbeat",
        json!({
            "session_id": session,
            "leases": [{
                "attempt_id": grant["attempt_id"],
                "lease_id": grant["lease_id"],
                "fence": grant["fence"],
            }],
        }),
    );
    assert_eq!(heartbeat["result"]["leases"][0]["cancel_requested"], false);
    let needs_input = flow_bridge(
        &mut daemon,
        "worker-a",
        "worker.finish",
        json!({
            "session_id": session,
            "attempt_id": grant["attempt_id"],
            "lease_id": grant["lease_id"],
            "fence": grant["fence"],
            "status": "needs_input",
            "request_group": {
                "id": "g-1",
                "kind": "question",
                "requests": [{
                    "id": "q-1",
                    "kind": "question",
                    "title": "continue?",
                    "schema": {"type": "string"}
                }]
            }
        }),
    );
    assert_eq!(needs_input["result"]["accepted"], true, "{needs_input}");
    let listed = flow_bridge(
        &mut daemon,
        "worker-a",
        "requests.list",
        json!({"run": run, "kind": "question"}),
    );
    assert_eq!(listed["result"]["requests"][0]["id"], "q-1");
    let answered = flow_bridge(
        &mut daemon,
        "worker-a",
        "requests.answer",
        json!({
            "run": run,
            "group_id": "g-1",
            "submission_id": "sub-1",
            "answers": {"q-1": "yes"}
        }),
    );
    assert_eq!(answered["result"]["accepted"], true, "{answered}");
    assert_eq!(
        answered["result"]["attempt_id"].as_str().is_some(),
        true,
        "{answered}"
    );
    let next = flow_bridge(
        &mut daemon,
        "worker-a",
        "worker.claim",
        json!({"session_id": session, "request_id": "claim-2"}),
    );
    let grants = next["result"]["grants"].as_array().expect("grants");
    assert_eq!(grants.len(), 1, "{next}");
    assert_eq!(grants[0]["input"], json!({"answers": {"q-1": "yes"}}));
    let finished = flow_bridge(
        &mut daemon,
        "worker-a",
        "worker.finish",
        json!({
            "session_id": session,
            "attempt_id": grants[0]["attempt_id"],
            "lease_id": grants[0]["lease_id"],
            "fence": grants[0]["fence"],
            "status": "completed",
            "output": {"ok": true}
        }),
    );
    assert_eq!(finished["result"]["accepted"], true, "{finished}");
    wait_run_status(&mut daemon, &run, crate::flow::run::RunStatus::Succeeded);

    // provider 契约版本升级后，旧 binding.version 的排队 Attempt 不能被领取。
    let stale_run = start_activity_run(&mut daemon, "bridge-stale-version");
    wait_run_status(&mut daemon, &stale_run, crate::flow::run::RunStatus::Parked);
    let mut upgraded = provider.clone();
    upgraded.version = "2.0.0".into();
    upgraded.contract.version = "2.0.0".into();
    daemon
        .host
        .registry
        .replace(upgraded)
        .expect("replace provider");
    let stale = flow_bridge(
        &mut daemon,
        "worker-a",
        "worker.claim",
        json!({"session_id": session, "request_id": "claim-stale"}),
    );
    assert!(stale["result"]["grants"]
        .as_array()
        .expect("grants")
        .is_empty());
    daemon
        .host
        .registry
        .replace(provider)
        .expect("restore provider");
    let claimed = flow_bridge(
        &mut daemon,
        "worker-a",
        "worker.claim",
        json!({"session_id": session, "request_id": "claim-restored"}),
    );
    assert_eq!(
        claimed["result"]["grants"]
            .as_array()
            .expect("grants")
            .len(),
        1
    );
}

#[test]
fn the_host_capability_catalog_rejects_bad_queries_and_is_not_a_management_tool() {
    let mut daemon = Daemon::new(
        registry(vec![live_plugin("demo", &["echo"])]),
        mpsc::channel().1,
        None,
    );
    for arguments in [
        json!([]),
        json!({"cursor": 1}),
        json!({"limit": -1}),
        json!({"limit": "5"}),
    ] {
        let reply = catalog(&mut daemon, arguments);
        assert_eq!(reply["error"]["code"], -32602, "unexpected reply: {reply}");
    }
    let bad_cursor = catalog(&mut daemon, json!({"cursor": "not-a-cursor"}));
    assert_eq!(bad_cursor["error"]["code"], -32602);

    let (request, rx) = call("svcd", "capability_catalog");
    daemon.handle_bridge(&clock(), request);
    assert_eq!(
        frame(&rx)["error"]["code"],
        -32601,
        "only the agent plugin may read the host catalog"
    );

    let (request, rx) = call("svcd", "start");
    daemon.handle_bridge(&clock(), request);
    assert_eq!(frame(&rx)["error"]["code"], -32601);
}

#[test]
fn the_bridge_calls_non_lifecycle_management_tools_and_still_refuses_lifecycle() {
    let mut daemon = daemon();
    let (request, rx) = call_as("agent", "svcd", "services", json!({}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert!(reply.get("error").is_none(), "unexpected reply: {reply}");
    assert!(
        reply["result"]["services"].is_array(),
        "unexpected reply: {reply}"
    );

    let (request, rx) = call_with("svcd", "services", json!({}));
    daemon.handle_bridge(&clock(), request);
    assert_eq!(
        frame(&rx)["error"]["code"],
        -32601,
        "non-agent plugins cannot call management tools through the bridge"
    );

    for capability in [
        "start",
        "stop",
        "restart",
        "install",
        "uninstall",
        "shutdown",
    ] {
        let (request, rx) = call_as("agent", "svcd", capability, json!({}));
        daemon.handle_bridge(&clock(), request);
        let reply = frame(&rx);
        assert_eq!(reply["error"]["code"], -32601, "{capability}: {reply}");
    }
}

#[test]
fn an_oversized_result_leaves_the_frame_as_a_blob() {
    let daemon = daemon();
    let paths = daemon.config.paths.clone();
    let big = json!({"text": "x".repeat(1024 * 1024 + 1)});
    let fitted = crate::daemon::bridge::fit_result(&paths, big).expect("fitted");
    assert!(fitted["$blob"].is_string(), "unexpected: {fitted}");
    assert!(fitted["size"].as_u64().expect("size") > 1024 * 1024);
}

fn svcd_as(
    plugin: &str,
    capability: &str,
    arguments: Value,
) -> (BridgeCall, mpsc::Receiver<String>) {
    call_as(plugin, "svcd", capability, arguments)
}

fn minimal_flow(id: &str) -> Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "v", "kind": "value", "out": {"ok": true}}],
            "edges": []
        }
    })
}

#[test]
fn webxui_can_use_flow_controls_but_not_admin_tools() {
    let mut daemon = daemon();
    // flow_defs 是它的最小权限集，放行并返回数组。
    let (request, rx) = svcd_as("webxui", "flow_defs", json!({}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert!(reply["result"].is_array(), "unexpected reply: {reply}");

    // 本地未签名安装：路径不存在/不在允许根内，仍按 -32601 拒绝并落审计。
    let (request, rx) = svcd_as("webxui", "install", json!({"path": "/tmp/no-such.spk"}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32601, "unexpected reply: {reply}");

    // 审计落点可查。
    let entries = crate::daemon::permissions::audit_entries(&daemon.config.paths);
    assert!(entries.iter().any(|entry| {
        entry["tool"] == "svcd.install"
            && entry["allowed"] == json!(false)
            && entry["tier"] == "admin"
            && entry["reason"] == "bridge_install_denied"
            && entry["principal"] == "plugin:webxui"
    }));
}

#[test]
fn a_job_bridge_call_is_audited_before_dispatch() {
    let mut daemon = daemon();
    let (request, rx) = svcd_as("alpha", "job_list", json!({}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert!(reply.get("error").is_none(), "unexpected reply: {reply}");
    assert!(
        reply["result"]["jobs"].is_array(),
        "unexpected reply: {reply}"
    );

    let entries = crate::daemon::permissions::audit_entries(&daemon.config.paths);
    assert!(
        entries.iter().any(|entry| {
            entry["tool"] == "svcd.job_list"
                && entry["allowed"] == json!(true)
                && entry["tier"] == "user"
                && entry["reason"] == "bridge_job_allowed"
                && entry["principal"] == "plugin:alpha"
        }),
        "job bridge call must be audited: {entries:?}"
    );
}

#[test]
fn a_plugin_without_grant_cannot_use_svcd_tools() {
    let mut daemon = daemon();
    let (request, rx) = svcd_as("other", "flow_defs", json!({}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32601, "unexpected reply: {reply}");
}

#[test]
fn agent_keeps_its_existing_host_tool_access() {
    let mut daemon = daemon();
    let (request, rx) = svcd_as("agent", "flow_defs", json!({}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert!(reply["result"].is_array(), "unexpected reply: {reply}");
    let (request, rx) = svcd_as("agent", "install", json!({"path": "/tmp/no-such.spk"}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert_eq!(reply["error"]["code"], -32601, "unexpected reply: {reply}");
}

#[test]
fn a_plugin_owns_the_flows_it_writes_and_cannot_touch_user_flows() {
    use crate::daemon::permissions::{flow_owner, Principal};
    use crate::face::flow_control::FlowCommand;

    let mut daemon = daemon();
    let def = minimal_flow("webxui.flow1");
    let (request, rx) = svcd_as(
        "webxui",
        "flow_def_put",
        json!({"id": "webxui.flow1", "definition": def}),
    );
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert!(reply.get("error").is_none(), "unexpected reply: {reply}");
    assert_eq!(
        flow_owner(&daemon.config.paths, "webxui.flow1").as_deref(),
        Some("webxui")
    );

    // 用户自建 flow：webxui 覆盖被拒，且列表里看不到别人的 flow。
    let user_def = minimal_flow("user.flow");
    let saved = daemon
        .flow_command(
            FlowCommand::DefSave {
                id: "user.flow".into(),
                definition: user_def,
                revision: None,
            },
            &Principal::Operator,
        )
        .expect("user flow saved");
    assert!(saved.get("revision").is_some());
    let (request, rx) = svcd_as(
        "webxui",
        "flow_def_put",
        json!({"id": "user.flow", "definition": minimal_flow("user.flow")}),
    );
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert!(reply.get("error").is_some(), "unexpected reply: {reply}");
    let (request, rx) = svcd_as("webxui", "flow_defs", json!({}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    let rows = reply["result"].as_array().expect("array");
    assert!(rows.iter().any(|row| row["id"] == "webxui.flow1"));
    assert!(!rows.iter().any(|row| row["id"] == "user.flow"));

    // 删除自己的 flow 后归属被清理。
    let (request, rx) = svcd_as("webxui", "flow_def_delete", json!({"id": "webxui.flow1"}));
    daemon.handle_bridge(&clock(), request);
    let reply = frame(&rx);
    assert!(reply.get("error").is_none(), "unexpected reply: {reply}");
    assert_eq!(flow_owner(&daemon.config.paths, "webxui.flow1"), None);
}

#[test]
fn an_oversized_management_reply_is_fitted_like_capability_results() {
    let daemon = daemon();
    let paths = daemon.config.paths.clone();
    let big = json!({"text": "x".repeat(1024 * 1024 + 1)});
    let line =
        crate::wire::message::rpc::to_line(&crate::wire::message::rpc::ok(Some(json!(7)), big));
    let fitted_line = crate::daemon::bridge::fit_bridge_reply_line(&paths, line);
    assert!(
        fitted_line.len() < 1024 * 1024,
        "fitted reply must fit the frame budget, got {} bytes",
        fitted_line.len()
    );
    let frame: Value = serde_json::from_str(&fitted_line).expect("fitted frame");
    assert_eq!(frame["id"], json!(7));
    assert!(frame["result"]["$blob"].is_string(), "unexpected: {frame}");
    assert!(frame["result"]["size"].as_u64().expect("size") > 1024 * 1024);

    // 小结果原样通过，不重复序列化/改写。
    let small = crate::wire::message::rpc::to_line(&crate::wire::message::rpc::ok(
        Some(json!(8)),
        json!({"ok": true}),
    ));
    assert_eq!(
        crate::daemon::bridge::fit_bridge_reply_line(&paths, small.clone()),
        small
    );
}

#[test]
fn bridge_sync_replies_project_slot_envelopes_to_capability_values() {
    use crate::daemon::jobs::JobProjector;
    use crate::kernel::contract::Reply;

    fn encoded(
        projector: JobProjector,
        paths: &crate::platform::paths::Paths,
        outcome: Result<Reply, crate::kernel::failure::Failure>,
    ) -> Value {
        let line = crate::daemon::bridge::bridge_reply_frame(projector, paths, json!(7), outcome);
        serde_json::from_str(&line).expect("bridge reply frame")
    }

    let daemon = daemon();
    let paths = daemon.config.paths.as_ref();

    // 非 builtin 载体：MCP tools/call 信封 → 能力值。
    let projected = encoded(
        JobProjector::Slot,
        paths,
        Ok(Reply::Value(json!({
            "content": [{"type": "text", "text": "{\"ok\":true}"}],
            "isError": false
        }))),
    );
    assert_eq!(projected["result"], json!({"ok": true}), "{projected}");

    // structuredContent 优先于 content 文本。
    let structured = encoded(
        JobProjector::Slot,
        paths,
        Ok(Reply::Value(json!({
            "content": [{"type": "text", "text": "ignored"}],
            "structuredContent": {"ok": 2},
            "isError": false
        }))),
    );
    assert_eq!(structured["result"], json!({"ok": 2}), "{structured}");

    // isError 是工具失败，不是成功结果；插件侧 Peer 应收到 JSON-RPC 错误。
    let failed = encoded(
        JobProjector::Slot,
        paths,
        Ok(Reply::Value(json!({
            "content": [{"type": "text", "text": "disk full"}],
            "isError": true
        }))),
    );
    assert_eq!(failed["error"]["code"], -32000, "{failed}");
    assert_eq!(failed["error"]["data"]["failure"], "implementation_error");
    assert_eq!(failed["error"]["message"], "disk full");

    // builtin 目标本来就是能力值，不能重复按信封投影。
    let builtin = encoded(
        JobProjector::Builtin,
        paths,
        Ok(Reply::Value(json!({"version": "1"}))),
    );
    assert_eq!(builtin["result"], json!({"version": "1"}), "{builtin}");

    // 投影之后才判断帧预算：大的能力值落 blob，而不是把信封塞回帧里。
    let big = json!({"data": "x".repeat(crate::wire::message::ipc::CALL_FRAME_MAX)}).to_string();
    let oversized = encoded(
        JobProjector::Slot,
        paths,
        Ok(Reply::Value(json!({
            "content": [{"type": "text", "text": big}],
            "isError": false
        }))),
    );
    assert!(
        oversized["result"]["$blob"].is_string(),
        "expected blob after projection: {oversized}"
    );
}
