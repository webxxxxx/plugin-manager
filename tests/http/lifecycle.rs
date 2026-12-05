//! lifecycle http tests.

use super::*;

#[test]
fn services_version_start_and_stop() {
    let mut sandbox = Sandbox::new();
    sandbox.write_core();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let services = request(&address, "GET", "/api/v1/services", "", b"");
    assert_eq!(services.status, 200);
    let ids: Vec<&str> = services.body["services"]
        .as_array()
        .expect("services")
        .iter()
        .filter_map(|service| service["id"].as_str())
        .collect();
    assert!(!ids.contains(&"svc"), "{ids:?}");
    assert!(ids.contains(&"demo"), "{ids:?}\n{}", sandbox.daemon_log());

    let status = request(&address, "GET", "/api/v1/services/demo", "", b"");
    assert_eq!(status.status, 200);
    assert_eq!(status.body["summary"]["kind"], "core");

    let version = request(&address, "GET", "/api/v1/version", "", b"");
    assert_eq!(version.status, 200);
    assert_eq!(version.body["protocol"], 1);
    assert!(version.body["platform"].is_string());

    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);
    assert_eq!(started.body["summary"]["state"], "running");

    let stopped = request(&address, "POST", "/api/v1/services/demo/stop", "", b"");
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    assert_eq!(stopped.body["summary"]["state"], "stopped");

    let missing = request(&address, "GET", "/api/v1/services/missing", "", b"");
    assert_eq!(missing.status, 404);
    assert!(missing.body["error"]["code"].is_string());
    assert!(missing.body["error"]["message"].is_string());

    // The daemon names every request it refuses: the number rides in a header
    // and the body keeps its `{code, message}` shape (#346).
    let call_number = |response: &Response| -> u64 {
        response
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("x-request-id"))
            .map(|(_, value)| value.clone())
            .expect("a daemon refusal names its call")
            .parse()
            .expect("the call number is a number")
    };
    let first = call_number(&missing);
    assert!(first > 0);
    let missing_again = request(&address, "GET", "/api/v1/services/missing", "", b"");
    let second = call_number(&missing_again);
    assert!(
        second > first,
        "the daemon counts up: {first} then {second}"
    );
    assert!(
        !services
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("x-request-id")),
        "a successful response carries no call number"
    );
}

/// #624: a tool-only package is installed and addressable as a package, but it
/// is not a service row. `GET /api/v1/services` (and the CLI list that projects
/// the same `svc.list`) omit it, while the service lifecycle verbs refuse with
/// the typed `NotAService` projection (HTTP 409, `conflict`) instead of
/// pretending the id is unknown.
#[test]
fn a_tool_only_plugin_is_installed_without_becoming_a_service_row() {
    let (sandbox, address) = tool_only_sandbox(65);

    let services = request(&address, "GET", "/api/v1/services", "", b"");
    assert_eq!(services.status, 200, "{}", services.body);
    let ids: Vec<&str> = services.body["services"]
        .as_array()
        .expect("services")
        .iter()
        .filter_map(|service| service["id"].as_str())
        .collect();
    assert!(
        !ids.contains(&"toolbox"),
        "a tool-only package has no service state: {ids:?}"
    );

    // It is still an installed package: the plugin face serves it by id, so
    // `plugin.where` / uninstall / upgrade / config keep working.
    let manifest = request(&address, "GET", "/api/v1/plugins/toolbox/manifest", "", b"");
    assert_eq!(manifest.status, 200, "{}", manifest.body);

    // `svc list` prints the same `svc.list` projection as the REST list.
    let list = sandbox.run_svc(&["list"]);
    assert_eq!(
        list.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&list.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&list.stdout)
            .lines()
            .any(|line| line.split_whitespace().next() == Some("toolbox")),
        "{}",
        String::from_utf8_lossy(&list.stdout)
    );

    for verb in ["start", "stop", "restart"] {
        let path = format!("/api/v1/services/toolbox/{verb}");
        let refused = request(&address, "POST", &path, "", b"");
        assert_eq!(refused.status, 409, "{verb}: {}", refused.body);
        assert_eq!(
            refused.body["error"]["code"], "conflict",
            "{verb}: {}",
            refused.body
        );
        assert!(
            refused.body["error"]["message"]
                .as_str()
                .is_some_and(|message| message.contains("tool-only")),
            "{verb}: {}",
            refused.body
        );
    }
}

/// Give the demo core service three lifecycle actions that append their name
/// (or `stop:<reason>`) to `events`. A restart handler that only returned the
/// current summary would leave the file unchanged (#341).
fn write_core_with_hooks(sandbox: &Sandbox, events: &std::path::Path) {
    let (script, text) = if cfg!(windows) {
        (
            sandbox.root.join("core-hooks.cmd"),
            "@echo off\r\nif \"%~1\"==\"stop\" (\r\n  echo stop:%SVCD_STOP_REASON%>>\"%SVCD_TEST_MARKER%\"\r\n  exit /b 0\r\n)\r\necho %~1>>\"%SVCD_TEST_MARKER%\"\r\n"
                .to_string(),
        )
    } else {
        (
            sandbox.root.join("core-hooks.sh"),
            "#!/bin/sh\nif [ \"$1\" = stop ]; then\n  printf 'stop:%s\\n' \"$SVCD_STOP_REASON\" >> \"$SVCD_TEST_MARKER\"\nelse\n  printf '%s\\n' \"$1\" >> \"$SVCD_TEST_MARKER\"\nfi\n"
                .to_string(),
        )
    };
    fs::write(&script, text).expect("write hook script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod hook script");
    }

    let file = sandbox.config.join("services.d").join("demo.json");
    let mut definition: Value = serde_json::from_slice(&fs::read(&file).expect("demo definition"))
        .expect("demo definition json");
    let hook = |action: &str| {
        json!({
            "path": script.to_string_lossy(),
            "args": [action],
            "env": { "SVCD_TEST_MARKER": events.to_string_lossy() },
        })
    };
    definition["lifecycle"] = json!({
        "start": hook("start"),
        "started": hook("started"),
        "stop": hook("stop"),
    });
    fs::write(
        &file,
        serde_json::to_vec(&definition).expect("definition json"),
    )
    .expect("write demo definition");
}

fn hook_lines(path: &std::path::Path) -> Vec<String> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn wait_for_hook_lines(path: &std::path::Path, count: usize, timeout: Duration) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    loop {
        let lines = hook_lines(path);
        if lines.len() >= count {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "the lifecycle actions never reached {count} lines: {lines:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn restart_reruns_the_whole_lifecycle() {
    // The restart verb is what a plugin page uses after writing a config the
    // process only reads at startup (#336).
    let mut sandbox = Sandbox::new();
    sandbox.write_core();
    let events = sandbox.root.join("hook-events.txt");
    write_core_with_hooks(&sandbox, &events);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);
    let first_pid = started.body["summary"]["pid"].clone();
    assert!(
        first_pid.is_number(),
        "a running service has a pid: {}",
        started.body
    );
    let lines = wait_for_hook_lines(&events, 2, Duration::from_secs(10));
    assert_eq!(&lines[..2], ["start", "started"], "{lines:?}");

    let restarted = request(&address, "POST", "/api/v1/services/demo/restart", "", b"");
    assert_eq!(restarted.status, 200, "{}", restarted.body);
    assert_eq!(restarted.body["summary"]["state"], "running");
    let second_pid = restarted.body["summary"]["pid"].clone();
    assert_ne!(
        second_pid, first_pid,
        "a restart must replace the process, not report the old one"
    );
    // stop half -> start half, in that order.
    let lines = wait_for_hook_lines(&events, 5, Duration::from_secs(10));
    assert_eq!(
        &lines[..5],
        ["start", "started", "stop:stop", "start", "started"],
        "{lines:?}"
    );

    // Both entry points run `svc.restart` and project the same status; the
    // restart response itself carries only `summary`, so compare the status the
    // projection reports after each one (#336).
    let live = request(&address, "GET", "/api/v1/services/demo", "", b"");
    assert_eq!(live.body["summary"]["pid"], second_pid, "{}", live.body);
    let http_last_exit = live.body["details"]["last_exit"].clone();
    let cli = sandbox.run_svc(&["restart", "demo"]);
    assert_eq!(
        cli.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let status = sandbox.run_svc(&["status", "demo", "--json"]);
    assert_eq!(
        status.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    let cli_status: Value = serde_json::from_slice(&status.stdout).expect("svc status --json");
    assert_eq!(
        cli_status["details"]["last_exit"], http_last_exit,
        "the HTTP and CLI restarts must project the same last exit"
    );
    let lines = wait_for_hook_lines(&events, 8, Duration::from_secs(10));
    assert_eq!(&lines[5..8], ["stop:stop", "start", "started"], "{lines:?}");

    let missing = request(
        &address,
        "POST",
        "/api/v1/services/missing/restart",
        "",
        b"",
    );
    assert_eq!(missing.status, 404, "{}", missing.body);
    assert!(missing.body["error"]["code"].is_string());

    let stopped = request(&address, "POST", "/api/v1/services/demo/stop", "", b"");
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    assert_eq!(stopped.body["summary"]["state"], "stopped");
    let lines = wait_for_hook_lines(&events, 9, Duration::from_secs(10));
    assert_eq!(lines[8], "stop:stop", "{lines:?}");
}

/// One installed plugin, exercised end to end across every surface this phase
/// built: HTTP install -> start -> MCP (Streamable HTTP and the stdio bridge
/// agree) -> config/reset -> Web UI -> logs -> stop shrinks the tool surface ->
/// uninstall removes it everywhere.
#[test]
fn phase_end_to_end_install_start_mcp_config_logs_and_uninstall() {
    let (sandbox, address) = web_ui_sandbox(34);
    set_password(&sandbox, TEST_PASSWORD);
    let token = TEST_PASSWORD.to_string();
    let base = plugin_ui_base(&address, "demo");

    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);
    assert_eq!(started.body["summary"]["state"], "running");

    // The CLI reports the same state the HTTP API just returned.
    let cli = sandbox.run_svc(&["status", "demo", "--json"]);
    assert_eq!(
        cli.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&cli.stderr)
    );
    let cli_status: Value = serde_json::from_slice(&cli.stdout).expect("svc status json");
    assert_eq!(cli_status["summary"]["state"], "running");

    // Streamable HTTP: a live plugin exposes start + its manifest capability.
    let listed = mcp_request(&address, &token, "tools/list", json!({}), None);
    assert_eq!(listed.status, 200, "{}", listed.body);
    let http_tools = tool_names(&listed.body["result"]["tools"]);
    assert!(
        http_tools.contains(&"demo.status".to_string()),
        "{http_tools:?}"
    );
    assert!(
        http_tools.contains(&"demo.start".to_string()),
        "{http_tools:?}"
    );

    let called = mcp_request(
        &address,
        &token,
        "tools/call",
        json!({"name": "demo.status", "arguments": {}}),
        Some("demo.status"),
    );
    assert_eq!(called.status, 200, "{}", called.body);
    assert_eq!(called.body["result"]["isError"], false, "{}", called.body);
    assert_eq!(called.body["result"]["content"][0]["text"], "pong");

    // The stdio bridge must expose exactly the same surface and result.
    let stdio_listed = sandbox.mcp_stdio(json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/list",
        "params": {"_meta": modern_meta()},
    }));
    assert_eq!(
        tool_names(&stdio_listed["result"]["tools"]),
        http_tools,
        "{stdio_listed}"
    );
    let stdio_called = sandbox.mcp_stdio(json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": {
            "name": "demo.status",
            "arguments": {},
            "_meta": modern_meta(),
        },
    }));
    assert_eq!(stdio_called["result"]["isError"], false, "{stdio_called}");
    assert_eq!(stdio_called["result"]["content"][0]["text"], "pong");

    // Config belongs to the same installed version.
    let config = raw_request(&address, "GET", "/api/v1/config/demo", "", b"");
    assert_eq!(config.status, 200);
    assert_eq!(config.body, b"initial config\n");
    let updated = raw_request(
        &address,
        "PUT",
        "/api/v1/config/demo",
        "text/plain",
        b"updated\n",
    );
    assert_eq!(
        updated.status,
        200,
        "{}",
        String::from_utf8_lossy(&updated.body)
    );
    let config = raw_request(&address, "GET", "/api/v1/config/demo", "", b"");
    assert_eq!(config.body, b"updated\n");
    let reset = raw_request(&address, "POST", "/api/v1/config/demo/reset", "", b"");
    assert_eq!(reset.status, 200);
    let config = raw_request(&address, "GET", "/api/v1/config/demo", "", b"");
    assert_eq!(config.body, b"initial config\n");

    // Web UI and logs are served from the same installation.
    let ui = raw_request(&address, "GET", &base, "", b"");
    assert_eq!(ui.status, 200);
    assert!(String::from_utf8_lossy(&ui.body).contains(&format!("<base href=\"{}\">", base)));
    let logs = raw_request(&address, "GET", "/api/v1/logs/demo?lines=10", "", b"");
    assert_eq!(logs.status, 200, "{}", String::from_utf8_lossy(&logs.body));

    // A stopped plugin only exposes start, on both transports.
    let stopped = request(&address, "POST", "/api/v1/services/demo/stop", "", b"");
    assert_eq!(stopped.status, 200, "{}", stopped.body);
    let listed = mcp_request(&address, &token, "tools/list", json!({}), None);
    assert_eq!(
        service_tool_names(&listed.body["result"]["tools"]),
        vec![
            "demo.start",
            "file.list",
            "file.read",
            "file.write",
            "script.run",
            "svc.health",
            "svc.version",
            "url.get",
            "url.head",
            "url.post",
            "url.put",
            "url.sse",
            "url.ws",
        ]
    );
    let stdio_listed = sandbox.mcp_stdio(json!({
        "jsonrpc": "2.0",
        "id": 9,
        "method": "tools/list",
        "params": {"_meta": modern_meta()},
    }));
    assert_eq!(
        service_tool_names(&stdio_listed["result"]["tools"]),
        vec![
            "demo.start",
            "file.list",
            "file.read",
            "file.write",
            "script.run",
            "svc.health",
            "svc.version",
            "url.get",
            "url.head",
            "url.post",
            "url.put",
            "url.sse",
            "url.ws",
        ]
    );

    // Uninstall removes the service from every surface.
    let deleted = request(&address, "DELETE", "/api/v1/plugins/demo", "", b"");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    let list = sandbox.run_svc(&["list"]);
    assert!(
        !String::from_utf8_lossy(&list.stdout)
            .lines()
            .any(|line| line.split_whitespace().next() == Some("demo")),
        "{}",
        String::from_utf8_lossy(&list.stdout)
    );
    let listed = mcp_request(&address, &token, "tools/list", json!({}), None);
    assert_eq!(listed.status, 200);
    assert_eq!(
        service_tool_names(&listed.body["result"]["tools"]),
        vec![
            "file.list",
            "file.read",
            "file.write",
            "script.run",
            "svc.health",
            "svc.version",
            "url.get",
            "url.head",
            "url.post",
            "url.put",
            "url.sse",
            "url.ws",
        ]
    );
    let stdio_listed = sandbox.mcp_stdio(json!({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "tools/list",
        "params": {"_meta": modern_meta()},
    }));
    assert_eq!(
        service_tool_names(&stdio_listed["result"]["tools"]),
        vec![
            "file.list",
            "file.read",
            "file.write",
            "script.run",
            "svc.health",
            "svc.version",
            "url.get",
            "url.head",
            "url.post",
            "url.put",
            "url.sse",
            "url.ws",
        ]
    );
}

#[test]
fn minimal_svcd_conf_keeps_the_daemon_alive() {
    run_min_config_phase("floor", false);
    run_min_config_phase("usable", true);
}

#[cfg(unix)]
use super::checks::{wait_until, wait_until_within};
#[cfg(unix)]
use super::support::pid_alive;

/// A plugin that forks a child leaving the process group with `setsid`, the way
/// dropbear's per-connection child does. The child outlives the group signal,
/// so stopping the plugin has to take the tree, not the group (#332).
#[cfg(unix)]
const SETSID_AGENT: &[u8] = br#"#!/bin/sh
set -u
mkdir -p "$SVCD_PLUGIN_DIR/data"
setsid sleep 300 >/dev/null 2>&1 &
echo $! > "$SVCD_PLUGIN_DIR/data/child.pid"
while IFS= read -r line; do
  printf '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}\n'
done
"#;

/// The same child, but it ignores SIGTERM: only the kill half of the stop
/// (`KillTimeout` after `STOP_TIMEOUT_MS`) can take it, so this is what proves
/// the service still converges to `Stopped` instead of hanging or going
/// unkillable (#334).
#[cfg(unix)]
const STUBBORN_AGENT: &[u8] = br#"#!/bin/sh
set -u
mkdir -p "$SVCD_PLUGIN_DIR/data"
setsid sh -c 'trap "" TERM; while :; do sleep 1; done' >/dev/null 2>&1 &
echo $! > "$SVCD_PLUGIN_DIR/data/child.pid"
while IFS= read -r line; do
  printf '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}\n'
done
"#;

#[cfg(unix)]
fn child_pid(sandbox: &Sandbox) -> Option<u32> {
    let file = sandbox
        .data
        .join("plugins")
        .join("demo")
        .join("data")
        .join("child.pid");
    std::fs::read_to_string(file)
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()
}

/// Wait until the plugin has recorded the pid of its `setsid` child.
#[cfg(unix)]
fn started_child(sandbox: &Sandbox) -> u32 {
    wait_until(
        sandbox,
        "the plugin records the pid of its child",
        || child_pid(sandbox).is_some(),
        || "no data/child.pid".to_string(),
    );
    child_pid(sandbox).expect("child pid")
}

#[cfg(unix)]
fn wait_gone(sandbox: &Sandbox, pid: u32, within: std::time::Duration) {
    wait_until_within(
        sandbox,
        &format!("pid {pid} must be gone"),
        within,
        || !pid_alive(pid),
        || format!("pid {pid} is still alive"),
    );
}

/// Uninstall while the plugin runs: no stop first, the DELETE has to take the
/// whole tree (#332).
#[cfg(unix)]
#[test]
fn uninstalling_a_running_plugin_takes_the_tree_outside_its_group() {
    let (sandbox, address) = sandbox_with_agent(41, ("agent.sh", SETSID_AGENT.to_vec()));
    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);

    let child = started_child(&sandbox);
    let deleted = request(&address, "DELETE", "/api/v1/plugins/demo", "", b"");
    assert_eq!(deleted.status, 200, "{}", deleted.body);
    wait_gone(&sandbox, child, Duration::from_secs(5));
}

/// The same promise for `svc stop`: the acceptance bullet was about stop, not
/// only about uninstall (#334).
#[cfg(unix)]
#[test]
fn stopping_a_plugin_takes_the_tree_outside_its_group() {
    let (sandbox, address) = sandbox_with_agent(42, ("agent.sh", SETSID_AGENT.to_vec()));
    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);
    let child = started_child(&sandbox);

    let stopped = sandbox.run_svc(&["stop", "demo"]);
    assert!(
        stopped.status.success(),
        "{}",
        String::from_utf8_lossy(&stopped.stderr)
    );
    wait_gone(&sandbox, child, Duration::from_secs(5));
}

/// A descendant that ignores SIGTERM is not killed by the polite half, so the
/// service has to stay `Stopping` until `KillTimeout` takes it, and then report
/// `Stopped` — not `Failed` (unkillable) (#334).
#[cfg(unix)]
#[test]
fn a_descendant_that_ignores_sigterm_still_converges_to_stopped() {
    let (sandbox, address) = sandbox_with_agent(43, ("agent.sh", STUBBORN_AGENT.to_vec()));
    let started = request(&address, "POST", "/api/v1/services/demo/start", "", b"");
    assert_eq!(started.status, 200, "{}", started.body);
    let child = started_child(&sandbox);
    assert!(pid_alive(child), "the stubborn child is running");

    let deleted = request(&address, "DELETE", "/api/v1/plugins/demo", "", b"");
    assert_eq!(
        deleted.status, 200,
        "the stop must converge instead of going unkillable: {}",
        deleted.body
    );
    wait_gone(&sandbox, child, Duration::from_secs(5));
}
