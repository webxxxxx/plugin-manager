//! Daemon-level flow trigger and lifecycle tests (#499).

use super::*;

#[cfg(feature = "orchestrate")]
fn flow_service(id: &str, flow: serde_json::Value) -> Service {
    let limits = crate::platform::limits::test_default();
    let parsed = crate::orchestrate::parse(&flow, &limits).expect("valid flow");
    crate::orchestrate::check::service_for(
        id.to_string(),
        "1.0.0".into(),
        "test flow".into(),
        flow,
        &parsed,
        &limits,
    )
}

#[cfg(feature = "orchestrate")]
fn daemon_with_settings(
    registry: Registry,
    settings: crate::platform::settings::Settings,
) -> (Daemon, crate::platform::test_support::TempDir) {
    let (_sender, receiver) = mpsc::channel();
    let dir = crate::platform::test_support::TempDir::new();
    let config = Arc::new(crate::platform::config::Config::with_paths(
        settings,
        None,
        Paths::under(&dir.0),
    ));
    let raw_hub = crate::wire::contract::rawhub::RawHub::new(config.limits.clone());
    let daemon = Daemon::new_with_raw(
        registry,
        receiver,
        None,
        raw_hub,
        config,
        Arc::new(crate::face::uichannel::EventBus::new()),
        1_700_000_000_000,
    );
    (daemon, dir)
}

#[cfg(feature = "orchestrate")]
fn interval_flow() -> serde_json::Value {
    json!({
        "steps": [{"id": "ping", "target": "svc.version"}],
        "triggers": [{"id": "every-minute", "kind": "interval", "every_secs": 60}]
    })
}

#[cfg(feature = "orchestrate")]
#[test]
fn a_flow_starts_stops_and_restarts_through_the_engine() {
    let registry = registry(vec![flow_service("digest", interval_flow())]);
    let (mut daemon, _dir) = daemon_with_settings(registry, Default::default());
    let status = |daemon: &mut Daemon, method: &str, params: serde_json::Value| {
        send_on(daemon, channel::Endpoint::User, method, params)
    };

    let started = status(&mut daemon, "svc.start", json!({"id": "digest"}));
    assert_eq!(
        started["result"]["summary"]["state"], "running",
        "{started}"
    );
    assert!(daemon
        .engine
        .trigger_views("digest", clock().now())
        .is_some());

    let described = status(&mut daemon, "svc.status", json!({"id": "digest"}));
    assert_eq!(
        described["result"]["details"]["triggers"][0]["id"],
        "every-minute"
    );
    assert_eq!(
        described["result"]["details"]["triggers"][0]["kind"],
        "interval"
    );
    assert!(
        described["result"]["details"]["next_at"].is_u64(),
        "{described}"
    );

    let stopped = status(&mut daemon, "svc.stop", json!({"id": "digest"}));
    assert_eq!(
        stopped["result"]["summary"]["state"], "stopped",
        "{stopped}"
    );
    assert!(daemon
        .engine
        .trigger_views("digest", clock().now())
        .is_none());
    assert!(stopped["result"]["details"]["next_at"].is_null());

    let restarted = status(&mut daemon, "svc.restart", json!({"id": "digest"}));
    assert_eq!(
        restarted["result"]["summary"]["state"], "running",
        "{restarted}"
    );
}

#[cfg(feature = "orchestrate")]
#[test]
fn an_enabled_flow_boot_starts_but_a_manually_stopped_one_stays_stopped() {
    let registry = registry(vec![flow_service("enabled", interval_flow()), {
        let mut disabled = flow_service("disabled", interval_flow());
        disabled.enabled = false;
        disabled
    }]);
    let (mut daemon, _dir) = daemon_with_settings(registry, Default::default());
    crate::supervise::ops::flow::sync(&mut daemon.host, &mut daemon.engine, &clock());
    assert!(daemon.host.marked_running("enabled"));
    assert!(!daemon.host.marked_running("disabled"));

    let stopped = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.stop",
        json!({"id": "enabled"}),
    );
    assert_eq!(stopped["result"]["summary"]["state"], "stopped");
    // A later reconcile pass must not resurrect a manually stopped flow.
    crate::supervise::ops::flow::sync(&mut daemon.host, &mut daemon.engine, &clock());
    assert!(!daemon.host.marked_running("enabled"));
    // Removing the definition disarms it too.
    daemon.host.registry.remove("enabled");
    crate::supervise::ops::flow::sync(&mut daemon.host, &mut daemon.engine, &clock());
    assert!(daemon
        .engine
        .trigger_views("enabled", clock().now())
        .is_none());
}

#[cfg(feature = "orchestrate")]
#[test]
fn flow_trigger_creates_a_manual_run_and_reports_a_full_queue_as_conflict() {
    let registry = registry(vec![flow_service("digest", interval_flow())]);
    let (mut daemon, _dir) = daemon_with_settings(
        registry,
        crate::platform::settings::Settings {
            flow_queue: Some(1),
            ..Default::default()
        },
    );

    let created = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.trigger",
        json!({"flow": "digest", "input": {"city": "shanghai"}}),
    );
    assert!(created.get("error").is_none(), "{created}");
    let run_id = created["result"]["run_id"].as_str().expect("run id");
    assert_eq!(created["result"]["state"], "queued");
    let record = daemon.engine.get(run_id).expect("record");
    assert_eq!(record.flow, "digest");
    assert_eq!(
        record.trigger,
        crate::orchestrate::model::run::Trigger::Manual {
            source: "manual".into()
        }
    );

    let full = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.trigger",
        json!({"flow": "digest"}),
    );
    assert_error_kind(&full, -32003, "conflict");
    assert_eq!(full["error"]["message"], "run queue full");

    let unknown = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.trigger",
        json!({"flow": "nope"}),
    );
    assert_error_kind(&unknown, -32003, "unknown_service");

    let invalid = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.trigger",
        json!({"flow": "digest", "input": []}),
    );
    assert_eq!(invalid["error"]["code"], -32602, "{invalid}");
}

#[cfg(feature = "orchestrate")]
#[test]
fn a_zero_entry_flow_is_visible_but_has_no_tools_and_a_stopped_entry_flow_is_not_callable() {
    let zero = flow_service("zero", interval_flow());
    let one = flow_service(
        "one",
        json!({
            "steps": [{"id": "run", "target": "svc.version"}],
            "capability": {
                "name": "run", "desc": "d", "output": "run",
                "effect": "read", "idempotent": true
            }
        }),
    );
    let registry = registry(vec![zero, one]);
    let (mut daemon, _dir) = daemon_with_settings(registry, Default::default());

    let names: Vec<String> = service_tools(&mut daemon, now())
        .into_iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    assert!(
        !names.iter().any(|name| name.starts_with("zero.")),
        "a zero-entry flow has no tool surface: {names:?}"
    );
    assert!(names.contains(&"one.start".to_string()), "{names:?}");
    assert!(!names.contains(&"one.run".to_string()), "{names:?}");

    // The list still shows both composite services.
    let listed = send_on(&mut daemon, channel::Endpoint::User, "svc.list", json!({}));
    let ids: Vec<&str> = listed["result"]["services"]
        .as_array()
        .expect("services")
        .iter()
        .filter_map(|service| service["summary"]["id"].as_str())
        .collect();
    assert!(ids.contains(&"zero"), "{listed}");
    assert!(ids.contains(&"one"), "{listed}");

    // tools/call on the stopped entry flow is refused as not running.
    let refused = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "tools/call",
        json!({"name": "one.run", "arguments": {}}),
    );
    assert_eq!(refused["result"]["isError"], true, "{refused}");
    assert!(
        refused["result"]["content"][0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("not running")),
        "{refused}"
    );

    // Starting it makes the entrance callable.
    let started = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.start",
        json!({"id": "one"}),
    );
    assert_eq!(started["result"]["summary"]["state"], "running");
    let names: Vec<String> = service_tools(&mut daemon, now())
        .into_iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains(&"one.run".to_string()), "{names:?}");
}

#[cfg(feature = "orchestrate")]
#[test]
fn a_reload_rearms_a_changed_definition_and_cancels_its_queued_runs() {
    let registry = registry(vec![flow_service("digest", interval_flow())]);
    let (mut daemon, _dir) = daemon_with_settings(registry, Default::default());
    crate::supervise::ops::flow::sync(&mut daemon.host, &mut daemon.engine, &clock());
    assert!(daemon.host.marked_running("digest"));
    let queued = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.trigger",
        json!({"flow": "digest"}),
    );
    let run_id = queued["result"]["run_id"]
        .as_str()
        .expect("run")
        .to_string();

    // A changed definition arrives through the registry (what svc.reload does).
    let changed = json!({
        "steps": [{"id": "ping", "target": "svc.version"}],
        "triggers": [{"id": "changed", "kind": "cron", "expr": "0 2 * * *"}]
    });
    daemon
        .host
        .registry
        .get_mut("digest")
        .expect("flow")
        .impl_ref
        .as_mut()
        .expect("carrier")
        .binding = changed.clone();
    crate::supervise::ops::flow::sync(&mut daemon.host, &mut daemon.engine, &clock());

    assert_eq!(
        daemon.engine.armed_binding("digest"),
        Some(&changed),
        "the new plan is installed"
    );
    assert_eq!(
        daemon.engine.get(&run_id).expect("record").state,
        crate::orchestrate::model::RunState::Cancelled,
        "a queued run from the old definition is cancelled"
    );
    let status = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.status",
        json!({"id": "digest"}),
    );
    assert_eq!(status["result"]["summary"]["state"], "running", "{status}");
    assert_eq!(status["result"]["details"]["triggers"][0]["id"], "changed");
    assert_eq!(status["result"]["details"]["triggers"][0]["kind"], "cron");
    assert!(status["result"]["details"]["next_at"].is_u64(), "{status}");
}

#[cfg(feature = "orchestrate")]
#[test]
fn starting_a_running_flow_does_not_reset_its_first_fire() {
    let registry = registry(vec![flow_service("digest", interval_flow())]);
    let (mut daemon, _dir) = daemon_with_settings(registry, Default::default());
    // The wall clock is fixed but the monotonic half keeps running, so a
    // second start that re-armed would move the deadline back to a full
    // interval from now instead of keeping the countdown.
    let clock = crate::platform::clock::Clock::fixed(1_700_000_000_000);
    crate::supervise::ops::flow::start(&mut daemon.host, &mut daemon.engine, "digest", &clock)
        .expect("started");
    assert!(daemon.host.marked_running("digest"));
    let before = daemon.engine.next_trigger_wait(clock.now()).expect("armed");
    std::thread::sleep(std::time::Duration::from_millis(250));
    crate::supervise::ops::flow::start(&mut daemon.host, &mut daemon.engine, "digest", &clock)
        .expect("started");
    assert!(daemon.host.marked_running("digest"));
    let after = daemon.engine.next_trigger_wait(clock.now()).expect("armed");
    assert!(
        after + 100 < before,
        "a second start must not reset the first fire: {before} -> {after}"
    );
}

#[cfg(feature = "orchestrate")]
fn entry_flow(id: &str, desc: &str) -> Service {
    let limits = crate::platform::limits::test_default();
    let flow = json!({
        "steps": [{"id": "ping", "target": "svc.version"}],
        "capability": {
            "name": "digest", "desc": "d", "output": "ping",
            "inputSchema": {"type": "object", "properties": {"city": {"type": "string"}}},
            "effect": "read", "idempotent": true
        }
    });
    let parsed = crate::orchestrate::parse(&flow, &limits).expect("valid flow");
    crate::orchestrate::check::service_for(
        id.to_string(),
        "1.0.0".into(),
        desc.into(),
        flow,
        &parsed,
        &limits,
    )
}

#[cfg(feature = "orchestrate")]
#[test]
fn flow_list_projects_state_triggers_and_the_entry() {
    let registry = registry(vec![
        entry_flow("digest", "汇总一周"),
        flow_service("sweep", interval_flow()),
    ]);
    let (mut daemon, _dir) = daemon_with_settings(registry, Default::default());
    crate::supervise::ops::flow::sync(&mut daemon.host, &mut daemon.engine, &clock());

    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert!(listed.get("error").is_none(), "{listed}");
    let flows = listed["result"]["flows"].as_array().expect("flows");
    assert_eq!(flows.len(), 2, "{listed}");
    // Rows are sorted by id, so the console's table has a stable order.
    assert_eq!(flows[0]["id"], "digest");
    assert_eq!(flows[0]["desc"], "汇总一周");
    assert_eq!(flows[0]["state"], "running");
    assert_eq!(flows[0]["entry"]["name"], "digest");
    assert_eq!(
        flows[0]["entry"]["inputSchema"]["properties"]["city"]["type"],
        "string"
    );
    // A flow without a capability has no entry and cannot be called.
    assert_eq!(flows[0]["triggers"], json!([]));
    assert_eq!(flows[1]["id"], "sweep");
    assert!(flows[1]["entry"].is_null(), "{listed}");
    assert_eq!(flows[1]["triggers"][0]["id"], "every-minute");
    assert!(flows[1]["next_at"].is_u64(), "{listed}");

    // Stopping clears the armed triggers but keeps the row and its entry.
    let stopped = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.stop",
        json!({"id": "sweep"}),
    );
    assert_eq!(stopped["result"]["summary"]["state"], "stopped");
    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert_eq!(listed["result"]["flows"][1]["state"], "stopped");
    assert_eq!(listed["result"]["flows"][1]["triggers"], json!([]));
    assert!(listed["result"]["flows"][1]["next_at"].is_null());
}
