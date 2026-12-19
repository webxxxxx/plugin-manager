#![cfg(test)]

//! Tool-only packages on the exit surfaces (#624, slice 3).
//!
//! A package with `modes: ["tool"]` is callable but is not a supervised
//! service: it has no slot and no service state. These tests pin the three
//! places that must not present it as a service — `svc.list` (what the CLI
//! `svc list` prints and `GET /api/v1/services` projects) and the console
//! snapshot — the lifecycle verbs that answer `NotAService`, and the two
//! projections that must stay coherent with the call path: `tools/list` keeps
//! the capabilities it can call, and `flow.targets` lists them with the
//! `state: "tool"` no-state marker. Every test also drives an ordinary plugin,
//! so a blanket filter cannot pass by hiding both.

use super::*;

use crate::kernel::registry::Modes;

/// A plugin whose manifest declared only `tool`: it keeps `exec` for its
/// one-shot capabilities but never gets a supervised slot.
fn tool_only_plugin(id: &str, caps: &[&str]) -> Service {
    let mut service = plugin(id, caps);
    service.exec.as_mut().expect("a plugin has an exec").modes = Modes {
        service: false,
        tool: true,
        concurrent: true,
    };
    service
}

fn daemon_with(services: Vec<Service>) -> Daemon {
    let (_sender, receiver) = mpsc::channel();
    Daemon::new(registry(services), receiver, None)
}

/// The ids of a `svc.list` reply, which is
/// `{"result":{"services":[{"summary":...}]}}`.
fn listed_ids(value: &Value) -> Vec<String> {
    value["result"]["services"]
        .as_array()
        .unwrap_or_else(|| panic!("no services array: {value}"))
        .iter()
        .filter_map(|row| row["summary"]["id"].as_str().map(str::to_string))
        .collect()
}

/// The ids of a console snapshot, whose rows are already flattened summaries.
#[cfg(feature = "http")]
fn snapshot_ids(snapshot: &Value) -> Vec<String> {
    snapshot["services"]
        .as_array()
        .unwrap_or_else(|| panic!("no snapshot services: {snapshot}"))
        .iter()
        .filter_map(|row| row["id"].as_str().map(str::to_string))
        .collect()
}

/// `svc.list` is the single source behind the CLI list and the REST list, and
/// `statuses()` is also what the console snapshot projects. The tool-only
/// package must be absent from all three; an ordinary plugin stays.
#[test]
fn a_tool_only_package_is_absent_from_every_service_list() {
    let mut daemon = daemon_with(vec![
        tool_only_plugin("tool", &["echo"]),
        plugin("demo", &["echo"]),
    ]);

    let listed = send_on(&mut daemon, channel::Endpoint::User, "svc.list", json!({}));
    assert!(listed.get("error").is_none(), "{listed}");
    let ids = listed_ids(&listed);
    assert!(ids.contains(&"demo".to_string()), "{listed}");
    assert!(
        !ids.contains(&"tool".to_string()),
        "a tool-only package has no service state: {listed}"
    );

    #[cfg(feature = "http")]
    {
        // `GET /api/v1/services` projects this same `svc.list` result, so the
        // list above is its source; the console snapshot takes the other path
        // (`host.statuses`) and is asserted separately here.
        #[cfg(feature = "flow")]
        let snapshot = crate::daemon::console_events::snapshot(
            &daemon.host,
            &daemon.flow,
            now(),
            &daemon.config,
        );
        #[cfg(not(feature = "flow"))]
        let snapshot = crate::daemon::console_events::snapshot(&daemon.host, now(), &daemon.config);
        let ids = snapshot_ids(&snapshot);
        assert!(ids.contains(&"demo".to_string()), "{snapshot}");
        assert!(
            !ids.contains(&"tool".to_string()),
            "the console must not show a state-less package: {snapshot}"
        );
        // 快照的 packages 行必须带 toolOnly（和 svc.list 的投影一致），
        // 否则控制台收到快照后会把工具型包画成「已停止 + 自启开关」。
        let packages = snapshot["packages"]
            .as_array()
            .unwrap_or_else(|| panic!("no snapshot packages: {snapshot}"));
        let tool_row = packages
            .iter()
            .find(|row| row["id"] == "tool")
            .unwrap_or_else(|| {
                panic!("tool-only package missing from snapshot packages: {snapshot}")
            });
        assert_eq!(tool_row["toolOnly"], true, "{snapshot}");
    }

    // Only the *list* hides it: `svc.status` still describes a loaded package,
    // which is what the plugin details page and uninstall/upgrade read.
    let status = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.status",
        json!({"id": "tool"}),
    );
    assert!(status.get("error").is_none(), "{status}");
}

/// `svc.list` keeps the tool-only package out of `services` but carries it in
/// the separate `cores` inventory the settings page reads. Without that second
/// key an installed tool-only core (for example `openai`) renders as 未安装.
#[test]
fn the_list_reply_carries_tool_only_cores_in_their_own_key() {
    let mut core = tool_service("coretool", Kind::Core, &["echo"], Path::new("."));
    core.exec.as_mut().expect("core exec").modes = Modes {
        service: false,
        tool: true,
        concurrent: true,
    };
    let mut daemon = daemon_with(vec![core, plugin("demo", &["echo"])]);

    let listed = send_on(&mut daemon, channel::Endpoint::User, "svc.list", json!({}));
    assert!(listed.get("error").is_none(), "{listed}");
    assert!(
        !listed_ids(&listed).contains(&"coretool".to_string()),
        "a tool-only package must stay out of the service list: {listed}"
    );
    let cores = listed["result"]["cores"]
        .as_array()
        .unwrap_or_else(|| panic!("no cores array: {listed}"));
    let core = cores
        .iter()
        .find(|row| row["summary"]["id"] == "coretool")
        .unwrap_or_else(|| panic!("tool-only core is missing from cores: {listed}"));
    assert_eq!(core["summary"]["toolOnly"], true, "{core}");

    let status = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.status",
        json!({"id": "coretool"}),
    );
    assert_eq!(status["result"]["summary"]["toolOnly"], true, "{status}");
}

/// 控制台的已安装列表是 `services` + `packages`：工具型插件没有服务状态，
/// 但它仍是操作员可以开关的已安装包。
#[test]
fn the_list_reply_carries_tool_only_plugins_in_their_own_key() {
    let mut package = tool_service("toolpkg", Kind::Plugin, &["echo"], Path::new("."));
    package.exec.as_mut().expect("package exec").modes = Modes {
        service: false,
        tool: true,
        concurrent: true,
    };
    package.enabled = true;
    let mut daemon = daemon_with(vec![package, plugin("demo", &["echo"])]);

    let listed = send_on(&mut daemon, channel::Endpoint::User, "svc.list", json!({}));
    assert!(listed.get("error").is_none(), "{listed}");
    assert!(
        !listed_ids(&listed).contains(&"toolpkg".to_string()),
        "a tool-only plugin must stay out of the service list: {listed}"
    );
    let packages = listed["result"]["packages"]
        .as_array()
        .unwrap_or_else(|| panic!("no packages array: {listed}"));
    let package = packages
        .iter()
        .find(|row| row["summary"]["id"] == "toolpkg")
        .unwrap_or_else(|| panic!("tool-only plugin is missing from packages: {listed}"));
    assert_eq!(package["summary"]["toolOnly"], true, "{package}");
    assert_eq!(package["summary"]["enabled"], true, "{package}");
}

/// A tool-only package is not a service, so the service lifecycle verbs
/// (`start`, `stop`, and `restart` — which stops first) answer the new typed
/// `NotAService` — not `NotAPlugin` (it is a plugin) and not `UnknownService`
/// (it is loaded). No slot is created as a side effect.
#[test]
fn the_service_lifecycle_verbs_answer_not_a_service() {
    let mut daemon = daemon_with(vec![tool_only_plugin("tool", &["echo"])]);
    assert!(!daemon.host.slots.contains_key("tool"));

    for (method, code) in [
        ("svc.start", -32003),
        ("svc.stop", -32004),
        ("svc.restart", -32010),
    ] {
        let refused = send_on(
            &mut daemon,
            channel::Endpoint::User,
            method,
            json!({"id": "tool"}),
        );
        assert_eq!(refused["error"]["code"], code, "{method}: {refused}");
        assert_eq!(
            refused["error"]["data"]["kind"], "not_a_service",
            "{method}: {refused}"
        );
        assert!(
            refused["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("tool-only")),
            "{method}: {refused}"
        );
    }
    assert!(
        !daemon.host.slots.contains_key("tool"),
        "a refused start must not create a slot"
    );
}

/// `tools/list` advertises the capability surface, and a tool-only package is
/// never "live": hiding it would hide the only thing the package can do. The
/// ordinary plugin keeps its lifecycle tool in the same listing.
#[test]
fn tools_list_keeps_a_tool_only_package_callable() {
    let daemon = daemon_with(vec![
        tool_only_plugin("tool", &["echo", "fetch"]),
        plugin("demo", &["echo"]),
    ]);
    assert!(
        !daemon.host.is_live("tool", now()),
        "a tool-only package has no slot to be live in"
    );

    let names: Vec<String> = daemon
        .tool_list(now())
        .into_iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains(&"tool.echo".to_string()), "{names:?}");
    assert!(names.contains(&"tool.fetch".to_string()), "{names:?}");
    // A tool-only package has no lifecycle, so the `<id>.start` management tool
    // would only answer `NotAService`; it must not be advertised (#632).
    assert!(
        !names.contains(&"tool.start".to_string()),
        "a tool-only package has no start tool: {names:?}"
    );
    // The ordinary plugin still has its start tool while it is stopped.
    assert!(names.contains(&"demo.start".to_string()), "{names:?}");
    // The daemon's own management table keeps riding along (#420).
    assert!(
        names.iter().any(|name| name.starts_with("svcd.")),
        "{names:?}"
    );
}

/// A tool-only package is a legal step target — the engine's call path reaches
/// its hook exactly like MCP `tools/call` does — so `flow.targets` lists its
/// capabilities. Its row carries the `state: "tool"` no-state marker instead of
/// a supervised state it does not have. The ordinary plugin's rows are
/// unchanged.
#[cfg(feature = "flow")]
#[test]
fn flow_targets_lists_a_tool_only_package_with_the_no_state_marker() {
    let mut daemon = daemon_with(vec![
        tool_only_plugin("tool", &["echo"]),
        plugin("demo", &["echo"]),
    ]);
    let listed = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.targets",
        json!({}),
    );
    let rows = listed["result"]["targets"]
        .as_array()
        .unwrap_or_else(|| panic!("no targets: {listed}"));
    let tool = rows
        .iter()
        .find(|row| row["service"] == "tool" && row["capability"] == "echo")
        .unwrap_or_else(|| panic!("a tool-only capability is a step target: {listed}"));
    assert_eq!(tool["state"], "tool", "{tool}");
    assert_eq!(tool["kind"], "plugin", "{tool}");
    let demo = rows
        .iter()
        .find(|row| row["service"] == "demo" && row["capability"] == "echo")
        .unwrap_or_else(|| panic!("an ordinary plugin still offers its capabilities: {listed}"));
    assert_eq!(demo["state"], "stopped", "{demo}");
}

/// One regression sweep over every exit surface: an ordinary plugin must keep
/// appearing in the service list, the console snapshot, `tools/list` and
/// `flow.targets` when a tool-only sibling is present.
#[test]
fn an_ordinary_plugin_still_appears_on_every_surface() {
    let mut daemon = daemon_with(vec![
        tool_only_plugin("tool", &["echo"]),
        plugin("demo", &["echo"]),
    ]);

    let listed = send_on(&mut daemon, channel::Endpoint::User, "svc.list", json!({}));
    assert!(
        listed_ids(&listed).contains(&"demo".to_string()),
        "{listed}"
    );

    #[cfg(feature = "http")]
    {
        #[cfg(feature = "flow")]
        let snapshot = crate::daemon::console_events::snapshot(
            &daemon.host,
            &daemon.flow,
            now(),
            &daemon.config,
        );
        #[cfg(not(feature = "flow"))]
        let snapshot = crate::daemon::console_events::snapshot(&daemon.host, now(), &daemon.config);
        assert!(
            snapshot_ids(&snapshot).contains(&"demo".to_string()),
            "{snapshot}"
        );
    }

    let tools: Vec<String> = daemon
        .tool_list(now())
        .into_iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    assert!(tools.contains(&"demo.start".to_string()), "{tools:?}");

    #[cfg(feature = "flow")]
    {
        let listed = send_on(
            &mut daemon,
            channel::Endpoint::User,
            "flow.targets",
            json!({}),
        );
        assert!(
            listed["result"]["targets"]
                .as_array()
                .is_some_and(|rows| rows.iter().any(|row| row["service"] == "demo")),
            "{listed}"
        );
    }
}
