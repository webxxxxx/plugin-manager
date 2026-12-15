//! Settings screen http tests (#263).

use super::*;

fn user_command(sandbox: &Sandbox) -> std::process::Command {
    let mut command = std::process::Command::new(&sandbox.svcd);
    sandbox.env(&mut command);
    command.env("SVCD_TEST_PRIVILEGE", "unprivileged");
    command
}

/// The daemon appends one "svcd starting" line per start, to the same log both
/// the first process and a restarted one write.
fn daemon_starts(sandbox: &Sandbox) -> usize {
    fs::read_to_string(sandbox.logs.join("svcd.log"))
        .map(|text| text.matches("svcd starting").count())
        .unwrap_or(0)
}

fn write_conf(sandbox: &Sandbox, extra: &str) {
    fs::write(
        sandbox.config.join("svcd.conf"),
        format!("# hand-written comment stays\nlog_level = info\n{extra}"),
    )
    .expect("write svcd.conf");
}

/// A live HTTP address, if one is answering right now. Reading the port file
/// without panicking is what lets a poll span the restart gap.
fn current_address(sandbox: &Sandbox) -> Option<String> {
    let text = fs::read_to_string(sandbox.data.join("run").join("http.port")).ok()?;
    let address = text.trim().to_string();
    TcpStream::connect(&address).ok().map(|_| address)
}

/// Wait until a daemon answers again, identify it by the post-restart state the
/// caller expects, and return its address. "Some address answers" is not enough:
/// the old process is still serving while it shuts down, and the OS may hand the
/// replacement the same ephemeral port. The probe returns `None` while the
/// address cannot be reached yet (the old listener is being dropped, which
/// Windows reports as a refused connect or a reset): that is "not ready", not a
/// failure, and the deadline bounds the wait (#285).
fn wait_for_restarted<F>(sandbox: &Sandbox, before: usize, ready: F) -> String
where
    F: Fn(&str) -> Option<bool>,
{
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut seen = String::from("no address");
    while Instant::now() < deadline {
        if daemon_starts(sandbox) > before {
            if let Some(address) = current_address(sandbox) {
                match ready(&address) {
                    Some(true) => return address,
                    Some(false) => {
                        let auth = try_request(&address, "GET", "/api/v1/auth", "", b"")
                            .map(|response| response.body["passwordSet"].clone());
                        seen = format!(
                            "{address}: log_level={:?} auth={auth:?}",
                            try_effective(&address, "log_level")
                        );
                    }
                    None => seen = format!("{address}: not answering yet"),
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!(
        "the daemon did not come back with the saved state ({seen})\ndaemon log:\n{}\nsvcd.log:\n{}",
        sandbox.daemon_log(),
        fs::read_to_string(sandbox.logs.join("svcd.log")).unwrap_or_default()
    );
}

/// The effective value of one key, or `None` while the daemon is not reachable:
/// a restart probe treats "no answer yet" as "not ready", not as a regression.
fn try_effective(address: &str, key: &str) -> Option<Value> {
    let settings = try_request(address, "GET", "/api/v1/settings", "", b"").ok()?;
    key_value(&settings.body, key)
}

fn key_value(body: &Value, key: &str) -> Option<Value> {
    body["keys"]
        .as_array()?
        .iter()
        .find(|entry| entry["key"] == key)
        .map(|entry| entry["effective"].clone())
}

#[test]
fn settings_get_reports_values_sources_and_metadata() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "mem_budget_bytes = auto\n");
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();

    let response = request(&address, "GET", "/api/v1/settings", "", b"");
    assert_eq!(response.status, 200, "{:?}", response.body);
    let keys = response.body["keys"].as_array().expect("keys");
    // 路由必须投影当前构建能应用的每个配置键；config_doc 的守卫保证表是诚实的，
    // 这里再钉住投影的条数。基线 70：主表 69 键加 builtin 2 键减去桌面组
    // 1 键（`close_action`）。编排组（13 个键：
    // #726 的 5 个、#792 的 1 个 journal 单事件上限与 3 个求值上限、#798 的输出
    // 内联上限、#801 的输出保留三键）跟随 `flow`，桌面组（`close_action`）跟随
    // `gui`，所以 http-only 构建两组都不出现——控制台按这个 payload 的 group 生成
    // 一个 tab。builtin 的 `file` / `script` 白名单位于安全组，始终存在。
    let optional = if cfg!(feature = "flow") { 13 } else { 0 };
    let desktop = if cfg!(feature = "gui") { 1 } else { 0 };
    assert_eq!(
        keys.len(),
        70 + optional + desktop,
        "the screen shows every documented key its build can apply"
    );
    assert_eq!(
        keys.iter()
            .any(|entry| entry["key"].as_str().unwrap_or("").starts_with("flow_")),
        cfg!(feature = "flow"),
        "the 编排 tab follows the flow feature"
    );
    assert_eq!(
        keys.iter().any(|entry| entry["key"] == "close_action"),
        cfg!(feature = "gui"),
        "the 桌面 tab follows the gui feature"
    );
    let by_key = |key: &str| {
        keys.iter()
            .find(|entry| entry["key"] == key)
            .unwrap_or_else(|| panic!("missing {key}"))
            .clone()
    };
    let log_level = by_key("log_level");
    assert_eq!(log_level["source"], "file");
    assert_eq!(log_level["value"], "info");
    assert_eq!(log_level["kind"], "enum");
    assert_eq!(
        log_level["options"],
        json!(["error", "warn", "info", "debug", "trace"])
    );
    if cfg!(feature = "flow") {
        assert_eq!(
            by_key("flow_journal_fsync")["options"],
            json!(["tick", "event"])
        );
        assert_eq!(by_key("flow_max_runs")["effective"], json!(4));
        // #792：四个新上限进设置面，默认值就是历史常量。
        assert_eq!(
            by_key("flow_journal_max_event_bytes")["effective"],
            json!(65536)
        );
        assert_eq!(by_key("flow_eval_max_ops")["effective"], json!(100000));
        assert_eq!(
            by_key("flow_eval_max_collection_items")["effective"],
            json!(1000)
        );
        assert_eq!(
            by_key("flow_eval_max_reduce_bytes")["effective"],
            json!(1048576)
        );
        // #798：输出内联上限默认 8 KiB；节点/run 大输出走 blob。
        assert_eq!(by_key("flow_output_inline_bytes")["effective"], json!(8192));
        // #801：输出保留三键的默认值与枚举选项都进设置面。
        assert_eq!(by_key("flow_retention")["effective"], json!(true));
        assert_eq!(by_key("flow_retention")["kind"], "bool");
        assert_eq!(
            by_key("flow_retention_loop_items")["effective"],
            json!("failed")
        );
        assert_eq!(
            by_key("flow_retention_loop_items")["options"],
            json!(["all", "failed", "none"])
        );
        assert_eq!(
            by_key("flow_retention_step_output")["effective"],
            json!("keep")
        );
        assert_eq!(
            by_key("flow_retention_step_output")["options"],
            json!(["keep", "drop"])
        );
    }
    assert_eq!(log_level["editable"], true);
    assert_eq!(log_level["label"], "日志级别");
    assert!(log_level["doc"].as_str().unwrap_or("").contains("级别"));
    // The console renders a Chinese label and puts the English key in the
    // tooltip, so every row has to carry both.
    assert!(
        keys.iter()
            .all(|entry| !entry["label"].as_str().unwrap_or("").is_empty()),
        "every key carries its console label"
    );

    // An environment override wins over the file and says so.
    assert_eq!(by_key("rescan_interval_ms")["source"], "env");
    // The http sandbox pins the memory probe (`Sandbox::env`), so the derived
    // budget does not follow the host's free memory. Removing the pin makes the
    // export-transfer cases 413 on a loaded host (#285). `max_package_bytes` is
    // not derived from the budget any more: the install door measures the
    // volume when the upload starts.
    let probe = by_key("probe_available_memory");
    assert_eq!(probe["source"], "env");
    assert_eq!(probe["effective"], json!(8589934592u64));
    // Derived keys have no value of their own but do have a running number.
    let streams = by_key("max_streams");
    assert_eq!(streams["source"], "derived");
    assert!(streams["effective"].as_u64().unwrap_or(0) > 0, "{streams}");

    // The three roots (and the install prefix) are read-only facts.
    for root in ["config_dir", "data_dir", "logs_dir"] {
        let entry = by_key(root);
        assert_eq!(entry["kind"], "path", "{entry}");
        assert_eq!(entry["editable"], false, "{entry}");
        assert!(entry["effective"].is_string(), "{entry}");
    }
    // The install prefix is read-only; the two operator-owned roots are not —
    // `static_root` is a single path (#301), `plugins_dir` a list (#298).
    let install = by_key("install_dir");
    assert_eq!(install["kind"], "path");
    assert_eq!(install["editable"], false);
    let static_root = by_key("static_root");
    assert_eq!(static_root["kind"], "path");
    assert_eq!(static_root["editable"], true);
    assert!(static_root["effective"].is_null(), "{static_root}");
    let plugins_dir = by_key("plugins_dir");
    assert_eq!(plugins_dir["kind"], "path");
    assert_eq!(plugins_dir["editable"], true);
    assert!(plugins_dir["roots"].is_array(), "{plugins_dir}");
    let password = by_key("auth_passwd");
    assert_eq!(password["kind"], "password-hash");
    assert_eq!(password["editable"], true);
}

#[test]
fn a_save_rewrites_only_the_named_key_and_restarts_the_daemon() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "mem_budget_bytes = auto\n");
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();
    let before = daemon_starts(&sandbox);
    assert_eq!(before, 1);

    let response = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"log_level":"debug"}}"#,
    );
    assert_eq!(response.status, 200, "{:?}", response.body);
    assert_eq!(response.body["saved"], json!(["log_level"]));
    assert_eq!(response.body["restarting"], true, "{:?}", response.body);

    let text = fs::read_to_string(sandbox.config.join("svcd.conf")).expect("conf");
    assert!(text.contains("# hand-written comment stays"), "{text}");
    assert!(text.contains("log_level = debug"), "{text}");
    assert!(!text.contains("log_level = info"), "{text}");
    assert_eq!(text.matches("log_level").count(), 1, "{text}");

    let address = wait_for_restarted(&sandbox, before, |address| {
        try_effective(address, "log_level").map(|value| value == json!("debug"))
    });
    let settings = request(&address, "GET", "/api/v1/settings", "", b"");
    let debug = settings.body["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .find(|entry| entry["key"] == "log_level")
        .expect("log_level")
        .clone();
    assert_eq!(debug["value"], "debug");
    assert_eq!(debug["source"], "file");
}

/// #290: the package cap is an operator policy, not derived detail, so the
/// console shows it as a field; a byte field takes the human form and stores
/// the canonical digits.
#[test]
fn the_console_raises_max_package_bytes_with_a_byte_size() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "mem_budget_bytes = auto\n");
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();

    let settings = request(&address, "GET", "/api/v1/settings", "", b"");
    assert_eq!(settings.status, 200, "{:?}", settings.body);
    let cap = settings.body["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .find(|entry| entry["key"] == "max_package_bytes")
        .expect("max_package_bytes")
        .clone();
    assert_eq!(cap["editable"], true, "{cap}");

    let before = daemon_starts(&sandbox);
    let response = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"max_package_bytes":"32 MiB"}}"#,
    );
    assert_eq!(response.status, 200, "{:?}", response.body);
    let text = fs::read_to_string(sandbox.config.join("svcd.conf")).expect("conf");
    assert!(text.contains("max_package_bytes = 33554432"), "{text}");

    let address = wait_for_restarted(&sandbox, before, |address| {
        try_effective(address, "max_package_bytes").map(|value| value == json!(33_554_432))
    });
    let settings = request(&address, "GET", "/api/v1/settings", "", b"");
    let cap = settings.body["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .find(|entry| entry["key"] == "max_package_bytes")
        .expect("max_package_bytes")
        .clone();
    assert_eq!(cap["value"], "33554432", "{cap}");
    assert_eq!(cap["effective"], json!(33_554_432), "{cap}");
    assert_eq!(cap["source"], "file", "{cap}");
}

/// A byte field that cannot be read as a size is a 400, and the document is
/// left alone.
#[test]
fn an_unreadable_byte_size_is_rejected_without_writing() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "mem_budget_bytes = auto\n");
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();
    let path = sandbox.config.join("svcd.conf");
    let before = fs::read_to_string(&path).expect("conf");

    let response = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"max_package_bytes":"thirty two megs"}}"#,
    );
    assert_eq!(response.status, 400, "{:?}", response.body);
    let message = response.body["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("byte size"), "{message}");
    assert_eq!(fs::read_to_string(&path).expect("conf"), before);
}

#[test]
fn invalid_read_only_and_conflicting_values_are_rejected_without_writing() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "mem_budget_percent = 50\n");
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();
    let path = sandbox.config.join("svcd.conf");
    let before = fs::read_to_string(&path).expect("conf");

    for (body, needle) in [
        (r#"{"values":{"log_level":"loud"}}"#, "level"),
        (r#"{"values":{"config_dir":"/tmp/elsewhere"}}"#, "read-only"),
        (r#"{"values":{"not_a_key":"1"}}"#, "unknown key"),
        (
            r#"{"values":{"mem_budget_bytes":"1"}}"#,
            "mutually exclusive",
        ),
        (r#"{"values":{"log_level":true}}"#, "string or null"),
        (r#"{"values":{"max_streams":"48"}}"#, "read-only"),
        (
            r#"{"values":{"log_level":"info\ninstall_dir = /tmp/x"}}"#,
            "single line",
        ),
    ] {
        let response = request(
            &address,
            "PUT",
            "/api/v1/settings",
            "application/json",
            body.as_bytes(),
        );
        assert_eq!(response.status, 400, "{body}: {:?}", response.body);
        let message = response.body["error"]["message"].as_str().unwrap_or("");
        assert!(message.contains(needle), "{body}: {message}");
        assert_eq!(
            fs::read_to_string(&path).expect("conf"),
            before,
            "a rejected save must not touch the document: {body}"
        );
    }

    // Clearing the conflicting key is allowed and then the other one may be set.
    let cleared = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"mem_budget_percent":null}}"#,
    );
    assert_eq!(cleared.status, 200, "{:?}", cleared.body);
}

#[test]
fn settings_routes_enforce_auth_methods_and_json() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();

    assert_eq!(
        raw_request(&address, "DELETE", "/api/v1/settings", "", b"").status,
        405
    );
    let not_json = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        b"not json",
    );
    assert_eq!(not_json.status, 400);
    let no_values = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        b"{}",
    );
    assert_eq!(no_values.status, 400);

    let (address, _password) = enable_auth(&mut sandbox);
    assert_eq!(
        raw_request(&address, "GET", "/api/v1/settings", "", b"").status,
        401
    );
    assert_eq!(
        raw_request(
            &address,
            "PUT",
            "/api/v1/settings",
            "application/json",
            b"{}"
        )
        .status,
        401
    );
}

#[test]
fn the_password_can_be_set_and_cleared_over_the_settings_route() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "");
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();

    let set = request_when_ready(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"auth_passwd":"hunter2hunter2"}}"#,
    );
    assert_eq!(set.status, 200, "{:?}", set.body);
    let text = fs::read_to_string(sandbox.config.join("svcd.conf")).expect("conf");
    assert!(text.contains("auth_passwd = pbkdf2-sha256$"), "{text}");
    assert!(
        !text.contains("hunter2"),
        "the hash is the only form on disk"
    );
    let address = wait_for_restarted(&sandbox, 1, |address| {
        try_request(address, "GET", "/api/v1/auth", "", b"")
            .ok()
            .map(|response| response.body["passwordSet"] == json!(true))
    });

    let cleared = request_when_ready(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"auth_passwd":null}}"#,
    );
    assert_eq!(cleared.status, 200, "{:?}", cleared.body);
    let text = fs::read_to_string(sandbox.config.join("svcd.conf")).expect("conf");
    assert!(!text.contains("auth_passwd"), "{text}");
    wait_for_restarted(&sandbox, 2, |address| {
        try_request(address, "GET", "/api/v1/auth", "", b"")
            .ok()
            .map(|response| response.body["passwordSet"] == json!(false))
    });
}

#[test]
fn svcd_restart_replaces_the_user_daemon() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon_as_user();
    sandbox.wait_for_http();
    assert_eq!(daemon_starts(&sandbox), 1);

    eprintln!("CHECKPOINT before restart");
    let mut command = user_command(&sandbox);
    command.arg("restart");
    let output = support::run_bounded(&mut command, Duration::from_secs(30))
        .expect("svcd restart must finish: the old daemon stops and a new one starts");
    assert!(
        output.status.success(),
        "svcd restart: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let address = wait_for_restarted(&sandbox, 1, |address| {
        try_request(address, "GET", "/api/v1/version", "", b"")
            .ok()
            .map(|response| response.status == 200)
    });
    let version = request(&address, "GET", "/api/v1/version", "", b"");
    assert_eq!(version.status, 200, "{:?}", version.body);
}

/// A service-mode save restarts the daemon through its init system — except on
/// a host with no supervisor to lean on (#306). The hook pins that branch: this
/// machine has a `systemctl` binary but no `svcd` service, so the real decision
/// would spawn a helper that stops the daemon the assertions then talk to.
#[test]
fn a_save_in_service_mode_saves_without_restarting() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "");
    sandbox.start_daemon_with_env(
        "127.0.0.1:0",
        &[
            ("SVCD_TEST_PRIVILEGE", "privileged"),
            ("SVCD_TEST_NO_SERVICE_RESTART", "1"),
        ],
    );
    let address = sandbox.wait_for_http();

    let response = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"log_level":"debug"}}"#,
    );
    assert_eq!(response.status, 200, "{:?}", response.body);
    assert_eq!(response.body["restarting"], false, "{:?}", response.body);
    let hint = response.body["hint"].as_str().unwrap_or("");
    // #317: the save and the upgrade share one sentence; the command after the
    // colon is the one this host's init system answers to.
    assert!(hint.starts_with("saved; "), "{hint}");
    assert!(hint.contains("restart the svcd service yourself"), "{hint}");
    assert!(fs::read_to_string(sandbox.config.join("svcd.conf"))
        .expect("conf")
        .contains("log_level = debug"));
    // The daemon that is answering is still the original one.
    assert_eq!(daemon_starts(&sandbox), 1);
    assert_eq!(
        request(&address, "GET", "/api/v1/version", "", b"").status,
        200
    );
}

#[test]
fn the_effective_budget_matches_the_running_snapshot() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "");
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();

    let saved = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"mem_budget_percent":"90"}}"#,
    );
    assert_eq!(saved.status, 200, "{:?}", saved.body);
    let address = wait_for_restarted(&sandbox, 1, |address| {
        try_effective(address, "mem_budget_bytes").map(|value| value.as_u64().unwrap_or(0) > 0)
    });

    let settings = request(&address, "GET", "/api/v1/settings", "", b"");
    let budget = settings.body["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .find(|entry| entry["key"] == "mem_budget_bytes")
        .expect("mem_budget_bytes")["effective"]
        .as_u64()
        .expect("a number");

    // `svc status --resources --json` prints the snapshot the daemon wrote, so
    // the two projections of one derivation must agree.
    let resources = sandbox.run_svc(&["status", "--resources", "--json"]);
    assert_eq!(resources.status.code(), Some(0));
    let snapshot: Value = serde_json::from_slice(&resources.stdout).expect("resources json");
    assert_eq!(
        snapshot["budget_quantized"].as_u64(),
        Some(budget),
        "{snapshot}"
    );
}

/// #298: the console edits the plugin-root list, but the host refuses to drop a
/// root that still holds a plugin — whether the plugin is on disk right now or
/// only remembered by the location index because its volume is not mounted.
#[test]
fn a_plugin_root_that_holds_plugins_cannot_be_removed_from_the_settings_screen() {
    let mut sandbox = Sandbox::new();
    let internal = sandbox.data.join("plugins");
    let card = sandbox.data.join("card").join("plugins");
    let spare = sandbox.data.join("spare").join("plugins");
    // The card root is deliberately *not* created: a root whose volume is not
    // mounted is the case the index has to speak for.
    for root in [&internal, &spare] {
        fs::create_dir_all(root).expect("root");
    }
    fs::create_dir_all(internal.join("demo")).expect("demo");
    fs::write(internal.join("demo/current"), "1.0.0").expect("current");
    fs::write(
        sandbox.data.join("plugin-locations.json"),
        json!({"version": 1, "plugins": {"weather": card.to_string_lossy()}}).to_string(),
    )
    .expect("location index");
    // The default root comes first (the daemon creates it, so it is always
    // available); the card root after it stays absent.
    write_conf(
        &sandbox,
        &format!(
            "plugins_dir = {}, {}, {}\n",
            internal.display(),
            card.display(),
            spare.display()
        ),
    );
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();

    let settings = request(&address, "GET", "/api/v1/settings", "", b"");
    assert_eq!(settings.status, 200, "{:?}", settings.body);
    let entry = settings.body["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .find(|entry| entry["key"] == "plugins_dir")
        .expect("plugins_dir")
        .clone();
    assert_eq!(entry["editable"], true, "{entry}");
    let rows = entry["roots"].as_array().expect("roots");
    assert_eq!(rows.len(), 3, "{entry}");
    assert_eq!(
        rows[0]["path"],
        json!(internal.to_string_lossy()),
        "the first configured root is the default install root: {entry}"
    );
    assert_eq!(rows[0]["default"], true);
    assert_eq!(rows[0]["pluginIds"], json!(["demo"]), "{entry}");
    assert_eq!(rows[1]["path"], json!(card.to_string_lossy()), "{entry}");
    assert_eq!(
        rows[1]["pluginIds"],
        json!(["weather"]),
        "the index still speaks for an unmounted root: {entry}"
    );
    assert_eq!(rows[2]["plugins"], json!(0), "{entry}");

    let save = |roots: &str| {
        request(
            &address,
            "PUT",
            "/api/v1/settings",
            "application/json",
            &serde_json::to_vec(&json!({"values": {"plugins_dir": roots}})).expect("body"),
        )
    };

    let unmounted = save(&format!("{}, {}", internal.display(), spare.display()));
    assert_eq!(unmounted.status, 409, "{:?}", unmounted.body);
    let message = unmounted.body["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("weather"), "{message}");
    assert!(message.contains("still holds 1 plugin"), "{message}");

    let on_disk = save(&format!("{}, {}", card.display(), spare.display()));
    assert_eq!(on_disk.status, 409, "{:?}", on_disk.body);
    let message = on_disk.body["error"]["message"].as_str().unwrap_or("");
    assert!(message.contains("demo"), "{message}");

    // Clearing the key falls back to the single default root, which drops the
    // other two: the same rule applies to `null`.
    let cleared = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"plugins_dir":null}}"#,
    );
    assert_eq!(cleared.status, 409, "{:?}", cleared.body);

    // A list that keeps every occupied root is accepted, even though it drops
    // the empty one.
    let kept = save(&format!("{}, {}", internal.display(), card.display()));
    assert_eq!(kept.status, 200, "{:?}", kept.body);
    assert_eq!(kept.body["saved"], json!(["plugins_dir"]));
}

/// #299: the install-root switch is one host setting, and both surfaces read it
/// from the host — the upload page through `/api/v1/settings`, the plugin store
/// through `/api/v1/disk`. A save restarts the daemon like every other
/// file-backed key, so the two cannot disagree after it comes back.
#[test]
fn the_install_root_switch_reaches_the_upload_page_and_the_store() {
    let mut sandbox = Sandbox::new();
    write_conf(&sandbox, "mem_budget_bytes = auto\n");
    sandbox.start_daemon_as_user();
    let address = sandbox.wait_for_http();

    let before = request(&address, "GET", "/api/v1/disk", "", b"");
    assert_eq!(
        before.body["manualInstallRoot"],
        json!(true),
        "{:?}",
        before.body
    );

    let started = daemon_starts(&sandbox);
    let saved = request(
        &address,
        "PUT",
        "/api/v1/settings",
        "application/json",
        br#"{"values":{"manual_install_root":"off"}}"#,
    );
    assert_eq!(saved.status, 200, "{:?}", saved.body);
    assert_eq!(saved.body["saved"], json!(["manual_install_root"]));
    assert_eq!(saved.body["restarting"], json!(true));

    let address = wait_for_restarted(&sandbox, started, |address| {
        try_request(address, "GET", "/api/v1/disk", "", b"")
            .ok()
            .map(|response| response.body["manualInstallRoot"] == json!(false))
    });
    let disk = request(&address, "GET", "/api/v1/disk", "", b"");
    assert_eq!(
        disk.body["manualInstallRoot"],
        json!(false),
        "{:?}",
        disk.body
    );
    let settings = request(&address, "GET", "/api/v1/settings", "", b"");
    let entry = settings.body["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .find(|entry| entry["key"] == "manual_install_root")
        .expect("manual_install_root")
        .clone();
    assert_eq!(entry["kind"], "bool", "{entry}");
    assert_eq!(entry["editable"], true, "{entry}");
    assert_eq!(entry["effective"], json!(false), "{entry}");
    let text = fs::read_to_string(sandbox.config.join("svcd.conf")).expect("conf");
    assert!(text.contains("manual_install_root = off"), "{text}");
}
