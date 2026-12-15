//! #952 复合应用包组件运行时的集成测试：直接构造已安装布局，覆盖托管、
//! 配置指纹、共享实例、隔离、版本并存、独立安装共享载荷与 UI 作用域。

use super::*;
use std::path::{Path, PathBuf};

fn write_exec(path: &Path, data: &[u8]) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create dir");
    }
    fs::write(path, data).expect("write exec");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
}

fn protocol_agent() -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "agent.ps1",
            br#"$ErrorActionPreference = 'Stop'
[Console]::Error.WriteLine('startup-log')
$cfg = if ($env:SVCD_CONFIG -and (Test-Path $env:SVCD_CONFIG)) { (Get-Content $env:SVCD_CONFIG -Raw).Trim() }
       elseif ($env:SVCD_PLUGIN_DIR -and (Test-Path (Join-Path $env:SVCD_PLUGIN_DIR 'config'))) { (Get-Content (Join-Path $env:SVCD_PLUGIN_DIR 'config') -Raw).Trim() }
       else { 'none' }
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $id = 1
  if ($line -match '"id"\s*:\s*(\d+)') { $id = [int]$Matches[1] }
  if ($line -match '"name"\s*:\s*"fail"') {
    [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $id + ',"error":{"code":-32000,"message":"boom"}}')
  } else {
    $arg = ''
    if ($line -match '"message"\s*:\s*"([^"]*)"') { $arg = $Matches[1] }
    $text = 'config=' + $cfg + ';message=' + $arg
    [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $id + ',"result":{"content":[{"type":"text","text":"' + $text + '"}],"isError":false}}')
  }
  [Console]::Out.Flush()
}
"#
            .to_vec(),
        )
    } else {
        (
            "agent.sh",
            br#"#!/bin/sh
printf 'startup-log\n' >&2
if [ -n "$SVCD_CONFIG" ] && [ -f "$SVCD_CONFIG" ]; then
  cfg=$(tr -d '\r\n' < "$SVCD_CONFIG")
elif [ -n "$SVCD_PLUGIN_DIR" ] && [ -f "$SVCD_PLUGIN_DIR/config" ]; then
  cfg=$(tr -d '\r\n' < "$SVCD_PLUGIN_DIR/config")
else
  cfg=none
fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":[ ]*\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"name":"fail"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"boom"}}\n' "$id" ;;
    *)
      arg=$(printf '%s' "$line" | sed -n 's/.*"message":"\([^"]*\)".*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"config=%s;message=%s"}],"isError":false}}\n' "$id" "$cfg" "$arg" ;;
  esac
done
"#
            .to_vec(),
        )
    }
}

fn loop_script() -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "loop.cmd",
            b"@echo off\r\n:loop\r\ntimeout /t 30 >nul 2>&1\r\ngoto loop\r\n".to_vec(),
        )
    } else {
        ("loop.sh", b"#!/bin/sh\nsleep 30\n".to_vec())
    }
}

fn hook_script() -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "hook.cmd",
            b"@echo off\r\nset /p line=\r\necho {\"mode\":\"hook-ok\"}\r\n".to_vec(),
        )
    } else {
        (
            "hook.sh",
            b"#!/bin/sh\ncat >/dev/null\nprintf '{\"mode\":\"hook-ok\"}'\n".to_vec(),
        )
    }
}

fn tool_script() -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "tool.cmd",
            b"@echo off\r\nset /p line=\r\necho {\"tool\":\"tool-ok\"}\r\n".to_vec(),
        )
    } else {
        (
            "tool.sh",
            b"#!/bin/sh\ncat >/dev/null\nprintf '{\"tool\":\"tool-ok\"}'\n".to_vec(),
        )
    }
}

fn interpreter_spec() -> Value {
    if cfg!(windows) {
        json!({"name": "cmd", "args": ["/C"]})
    } else {
        json!({"name": "sh"})
    }
}

fn manifest(id: &str, version: &str, exec_path: &str) -> Value {
    json!({
        "schema": 1,
        "id": id,
        "name": id,
        "version": version,
        "desc": "fixture component",
        "platform": super::support::target(),
        "protocol": 1,
        "exec": {"path": exec_path, "args": [], "ready": "notify"},
    })
}

/// 在共享安装目录写一份组件载荷。
fn install_component(
    sandbox: &Sandbox,
    id: &str,
    version: &str,
    sha: &str,
    manifest: Value,
    files: &[(&str, Vec<u8>)],
) -> PathBuf {
    let dir = sandbox
        .data
        .join("components")
        .join("installs")
        .join(id)
        .join(version)
        .join(&sha[..32]);
    fs::create_dir_all(&dir).expect("component install dir");
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&manifest).expect("manifest"),
    )
    .expect("write manifest");
    for (path, data) in files {
        write_exec(&dir.join(path), data);
    }
    fs::write(
        dir.join("component-identity.json"),
        serde_json::to_vec(&json!({
            "id": id,
            "version": version,
            "platform": super::support::target(),
            "sha256": sha,
        }))
        .expect("identity"),
    )
    .expect("write identity");
    dir
}

pub(super) fn write_app(sandbox: &Sandbox, app: &str, components: &[(&str, &str, &str, &str)]) {
    let dir = sandbox.data.join("plugins").join(app).join("1.0.0");
    fs::create_dir_all(&dir).expect("app dir");
    let refs: Vec<Value> = components
        .iter()
        .map(|(id, version, platform, sha)| {
            json!({
                "id": id,
                "version": version,
                "platform": platform,
                "sha256": sha,
            })
        })
        .collect();
    let manifest = json!({
        "schema": 1,
        "id": app,
        "name": app,
        "version": "1.0.0",
        "desc": "fixture app",
        "platform": super::support::target(),
        "protocol": 1,
        "components": refs,
    });
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec(&manifest).expect("app manifest"),
    )
    .expect("write app manifest");
    fs::write(
        sandbox.data.join("plugins").join(app).join("current"),
        "1.0.0\n",
    )
    .expect("current");
}

pub(super) fn install_svc_component(sandbox: &Sandbox, version: &str, sha: &str, config: &str) {
    let (name, data) = protocol_agent();
    let exec_path = format!("payload/bin/{}", name);
    let mut m = manifest("svc-dep", version, &exec_path);
    m["capabilities"] = json!([
        {"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}},
        {"name": "fail", "desc": "fail", "inputSchema": {"type": "object"}}
    ]);
    m["config"] = json!("config/config");
    m["ui"] = json!({"type": "web", "entry": "index.html"});
    install_component(
        sandbox,
        "svc-dep",
        version,
        sha,
        m,
        &[
            (exec_path.as_str(), data),
            ("config/config", config.as_bytes().to_vec()),
            (
                "payload/web/index.html",
                b"<!doctype html><html><body>svc-dep-page</body></html>".to_vec(),
            ),
        ],
    );
}

fn install_hook_component(sandbox: &Sandbox, sha: &str) {
    let (loop_name, loop_data) = loop_script();
    let (hook_name, hook_data) = hook_script();
    let exec_path = format!("payload/bin/{}", loop_name);
    let hook_path = format!("payload/bin/{}", hook_name);
    let mut m = manifest("hook-dep", "1.0.0", &exec_path);
    m["interpreter"] = interpreter_spec();
    m["exec"]["ready"] = json!("exec");
    m["capabilities"] = json!([{
        "name": "mode",
        "desc": "hook capability",
        "inputSchema": {"type": "object"},
        "hook": {"path": hook_path, "timeout": 10}
    }]);
    install_component(
        sandbox,
        "hook-dep",
        "1.0.0",
        sha,
        m,
        &[
            (exec_path.as_str(), loop_data),
            (hook_path.as_str(), hook_data),
        ],
    );
}

fn install_tool_component(sandbox: &Sandbox, sha: &str) {
    let (exec_name, exec_data) = if cfg!(windows) {
        ("noop.cmd", b"@echo off\r\nexit /b 0\r\n".to_vec())
    } else {
        ("noop.sh", b"#!/bin/sh\nexit 0\n".to_vec())
    };
    let (hook_name, hook_data) = tool_script();
    let exec_path = format!("payload/bin/{}", exec_name);
    let hook_path = format!("payload/bin/{}", hook_name);
    let mut m = manifest("tool-dep", "1.0.0", &exec_path);
    m["interpreter"] = interpreter_spec();
    m["modes"] = json!(["tool"]);
    m["exec"]["ready"] = json!("exec");
    m["capabilities"] = json!([{
        "name": "echo",
        "desc": "tool capability",
        "inputSchema": {"type": "object"},
        "hook": {"path": hook_path}
    }]);
    install_component(
        sandbox,
        "tool-dep",
        "1.0.0",
        sha,
        m,
        &[
            (exec_path.as_str(), exec_data),
            (hook_path.as_str(), hook_data),
        ],
    );
}

fn call_capability(address: &str, name: &str, arguments: Value) -> Response {
    let body =
        serde_json::to_vec(&json!({ "name": name, "arguments": arguments })).expect("call body");
    request(address, "POST", "/api/v1/call", "application/json", &body)
}

fn component_rows(address: &str, app: &str) -> Vec<Value> {
    let response = request(
        address,
        "GET",
        &format!("/api/v1/apps/{app}/components"),
        "",
        b"",
    );
    assert_eq!(response.status, 200, "{:?}", response.body);
    response.body["components"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

pub(super) fn wait_component_state(address: &str, app: &str, dep: &str, state: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(row) = component_rows(address, app)
            .into_iter()
            .find(|row| row["dep"] == dep)
        {
            if row["state"] == state {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "{app}/{dep} never became {state}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_composite_app_starts_all_component_kinds_and_routes_calls() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = false\n");
    let sha_svc = "1".repeat(64);
    let sha_hook = "2".repeat(64);
    let sha_tool = "3".repeat(64);
    install_svc_component(&sandbox, "1.0.0", &sha_svc, "model-1\n");
    install_hook_component(&sandbox, &sha_hook);
    install_tool_component(&sandbox, &sha_tool);
    write_app(
        &sandbox,
        "demoapp",
        &[
            ("svc-dep", "1.0.0", super::support::target(), &sha_svc),
            ("hook-dep", "1.0.0", super::support::target(), &sha_hook),
            ("tool-dep", "1.0.0", super::support::target(), &sha_tool),
        ],
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_component_state(&address, "demoapp", "svc-dep", "running");

    let echo = call_capability(
        &address,
        "demoapp.svc-dep.echo",
        json!({"message": "hello"}),
    );
    assert_eq!(echo.status, 200, "{:?}", echo.body);
    assert!(
        echo.body
            .to_string()
            .contains("config=model-1;message=hello"),
        "protocol service result: {:?}",
        echo.body
    );
    let fail = call_capability(&address, "demoapp.svc-dep.fail", json!({}));
    assert_eq!(fail.status, 502, "{:?}", fail.body);

    let hook = call_capability(&address, "demoapp.hook-dep.mode", json!({}));
    assert_eq!(hook.status, 200, "{:?}", hook.body);
    assert!(hook.body.to_string().contains("hook-ok"), "{:?}", hook.body);

    let tool = call_capability(&address, "demoapp.tool-dep.echo", json!({}));
    assert_eq!(tool.status, 200, "{:?}", tool.body);
    assert!(tool.body.to_string().contains("tool-ok"), "{:?}", tool.body);

    // 能力以 `<app>.<dep>.<cap>` 暴露，应用只有一个顶层服务条目。
    let services = request(&address, "GET", "/api/v1/services", "", b"");
    let ids: Vec<&str> = services.body["services"]
        .as_array()
        .expect("services")
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert!(ids.contains(&"demoapp"), "{ids:?}");
    assert!(!ids.contains(&"svc-dep"), "{ids:?}");
    assert!(!ids.contains(&"hook-dep"), "{ids:?}");
    assert!(!ids.contains(&"tool-dep"), "{ids:?}");

    let status = request(&address, "GET", "/api/v1/services/demoapp", "", b"");
    assert_eq!(status.status, 200, "{:?}", status.body);
    assert_eq!(
        status.body["summary"]["state"], "running",
        "{:?}",
        status.body
    );
}

#[test]
fn shared_config_uses_one_instance_and_changes_follow_the_config_fingerprint() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = false\n");
    let sha = "4".repeat(64);
    install_svc_component(&sandbox, "1.0.0", &sha, "model-1\n");
    write_app(
        &sandbox,
        "app-a",
        &[("svc-dep", "1.0.0", super::support::target(), &sha)],
    );
    write_app(
        &sandbox,
        "app-b",
        &[("svc-dep", "1.0.0", super::support::target(), &sha)],
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_component_state(&address, "app-a", "svc-dep", "running");
    wait_component_state(&address, "app-b", "svc-dep", "running");

    let row_a = component_rows(&address, "app-a")
        .into_iter()
        .find(|row| row["dep"] == "svc-dep")
        .expect("row a");
    let row_b = component_rows(&address, "app-b")
        .into_iter()
        .find(|row| row["dep"] == "svc-dep")
        .expect("row b");
    assert_eq!(row_a["instanceId"], row_b["instanceId"]);
    assert_eq!(row_a["configFingerprint"], row_b["configFingerprint"]);

    // app-b 改成不同配置：新实例/进程，两个应用各自路由自己的配置。
    let put = request(
        &address,
        "PUT",
        "/api/v1/apps/app-b/components/svc-dep/config",
        "text/plain",
        b"model-2\n",
    );
    assert_eq!(put.status, 200, "{:?}", put.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let row_a = component_rows(&address, "app-a")
            .into_iter()
            .find(|row| row["dep"] == "svc-dep")
            .expect("row a");
        let row_b = component_rows(&address, "app-b")
            .into_iter()
            .find(|row| row["dep"] == "svc-dep")
            .expect("row b");
        if row_a["instanceId"] != row_b["instanceId"] && row_b["state"] == "running" {
            break;
        }
        assert!(Instant::now() < deadline, "app-b never switched instance");
        std::thread::sleep(Duration::from_millis(50));
    }
    let echo_a = call_capability(&address, "app-a.svc-dep.echo", json!({"message": "a"}));
    assert!(
        echo_a.body.to_string().contains("config=model-1"),
        "{:?}",
        echo_a.body
    );
    let echo_b = call_capability(&address, "app-b.svc-dep.echo", json!({"message": "b"}));
    assert!(
        echo_b.body.to_string().contains("config=model-2"),
        "{:?}",
        echo_b.body
    );

    // GET 配置返回应用当前保存的配置。
    let saved = raw_request(
        &address,
        "GET",
        "/api/v1/apps/app-b/components/svc-dep/config",
        "",
        b"",
    );
    assert_eq!(saved.status, 200);
    assert!(
        String::from_utf8_lossy(&saved.body).contains("model-2"),
        "{}",
        String::from_utf8_lossy(&saved.body)
    );

    // 两个应用配置不同时，各自的 UI token / 页面桥路由到自己的实例。
    for (app, expected) in [("app-a", "config=model-1"), ("app-b", "config=model-2")] {
        let token = request(
            &address,
            "POST",
            &format!("/api/v1/apps/{app}/components/svc-dep/ui-token"),
            "",
            b"",
        );
        assert_eq!(token.status, 200, "{:?}", token.body);
        let url = token.body["url"].as_str().expect("url").to_string();
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "echo", "arguments": {"message": "ui"}}
        }))
        .expect("rpc body");
        let rpc = request(
            &address,
            "POST",
            &format!("{url}rpc"),
            "application/json",
            &body,
        );
        assert_eq!(rpc.status, 200, "{:?}", rpc.body);
        assert!(
            rpc.body.to_string().contains(expected),
            "{app}: {:?}",
            rpc.body
        );
    }

    // 恢复成相同配置时默认模式可复用已有实例。
    let revert = request(
        &address,
        "PUT",
        "/api/v1/apps/app-b/components/svc-dep/config",
        "text/plain",
        b"model-1\n",
    );
    assert_eq!(revert.status, 200, "{:?}", revert.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let row_a = component_rows(&address, "app-a")
            .into_iter()
            .find(|row| row["dep"] == "svc-dep")
            .expect("row a");
        let row_b = component_rows(&address, "app-b")
            .into_iter()
            .find(|row| row["dep"] == "svc-dep")
            .expect("row b");
        if row_a["instanceId"] == row_b["instanceId"] && row_b["state"] == "running" {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "app-b never rejoined the shared instance"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // 停止 app-a 不能停掉仍被 app-b 引用的共享实例。
    let stop_a = request(&address, "POST", "/api/v1/services/app-a/stop", "", b"");
    assert_eq!(stop_a.status, 200, "{:?}", stop_a.body);
    std::thread::sleep(Duration::from_millis(150));
    let still_b = call_capability(&address, "app-b.svc-dep.echo", json!({"message": "alive"}));
    assert_eq!(still_b.status, 200, "{:?}", still_b.body);
}

#[test]
fn isolation_gives_each_app_its_own_instance_even_with_identical_config() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = true\n");
    let sha = "5".repeat(64);
    install_svc_component(&sandbox, "1.0.0", &sha, "model-1\n");
    write_app(
        &sandbox,
        "iso-a",
        &[("svc-dep", "1.0.0", super::support::target(), &sha)],
    );
    write_app(
        &sandbox,
        "iso-b",
        &[("svc-dep", "1.0.0", super::support::target(), &sha)],
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_component_state(&address, "iso-a", "svc-dep", "running");
    wait_component_state(&address, "iso-b", "svc-dep", "running");
    let row_a = component_rows(&address, "iso-a")
        .into_iter()
        .find(|row| row["dep"] == "svc-dep")
        .expect("row a");
    let row_b = component_rows(&address, "iso-b")
        .into_iter()
        .find(|row| row["dep"] == "svc-dep")
        .expect("row b");
    assert_ne!(row_a["instanceId"], row_b["instanceId"]);
    assert_eq!(row_a["configFingerprint"], row_b["configFingerprint"]);
    assert_ne!(row_a["pid"], row_b["pid"]);
}

#[test]
fn component_versions_and_standalone_installation_coexist() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = false\n");
    let sha_v1 = "6".repeat(64);
    let sha_v2 = "7".repeat(64);
    install_svc_component(&sandbox, "1.0.0", &sha_v1, "v1-config\n");
    install_svc_component(&sandbox, "2.0.0", &sha_v2, "v2-config\n");
    write_app(
        &sandbox,
        "ver-one",
        &[("svc-dep", "1.0.0", super::support::target(), &sha_v1)],
    );
    write_app(
        &sandbox,
        "ver-two",
        &[("svc-dep", "2.0.0", super::support::target(), &sha_v2)],
    );

    // 独立安装的同版本：共享同一份载荷目录（带身份标记），但有自己的顶层服务与配置。
    let standalone_ref = "8".repeat(64);
    let standalone_dir = sandbox.data.join("plugins").join("solo-dep");
    let version_dir = standalone_dir.join("1.0.0");
    fs::create_dir_all(version_dir.join("payload/bin")).expect("solo dir");
    let (name, data) = protocol_agent();
    let exec_path = format!("payload/bin/{}", name);
    let mut solo_manifest = manifest("solo-dep", "1.0.0", &exec_path);
    solo_manifest["capabilities"] = json!([
        {"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}},
        {"name": "fail", "desc": "fail", "inputSchema": {"type": "object"}}
    ]);
    solo_manifest["config"] = json!("config/config");
    solo_manifest["ui"] = json!({"type": "web", "entry": "index.html"});
    fs::write(
        version_dir.join("manifest.json"),
        serde_json::to_vec(&solo_manifest).expect("manifest"),
    )
    .expect("manifest");
    write_exec(&version_dir.join(&exec_path), &data);
    write_exec(&version_dir.join("config/config"), b"solo-config\n");
    write_exec(
        &version_dir.join("payload/web/index.html"),
        b"<!doctype html><html><body>solo-page</body></html>",
    );
    fs::write(
        version_dir.join("component-identity.json"),
        serde_json::to_vec(&json!({
            "id": "solo-dep",
            "version": "1.0.0",
            "platform": super::support::target(),
            "sha256": standalone_ref,
        }))
        .expect("identity"),
    )
    .expect("write identity");
    fs::write(standalone_dir.join("current"), "1.0.0\n").expect("current");
    fs::write(standalone_dir.join("enabled"), b"").expect("enabled");
    fs::write(standalone_dir.join("config"), b"solo-config\n").expect("solo config");
    write_app(
        &sandbox,
        "solo-app",
        &[(
            "solo-dep",
            "1.0.0",
            super::support::target(),
            &standalone_ref,
        )],
    );
    let solo_app_config_dir = sandbox
        .data
        .join("plugins")
        .join("solo-app")
        .join("components")
        .join("solo-dep");
    fs::create_dir_all(&solo_app_config_dir).expect("solo app config dir");
    fs::write(solo_app_config_dir.join("config"), b"app-solo-config\n").expect("solo app config");

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_component_state(&address, "ver-one", "svc-dep", "running");
    wait_component_state(&address, "ver-two", "svc-dep", "running");
    wait_component_state(&address, "solo-app", "solo-dep", "running");

    let v1 = call_capability(&address, "ver-one.svc-dep.echo", json!({"message": "x"}));
    assert!(
        v1.body.to_string().contains("config=v1-config"),
        "{:?}",
        v1.body
    );
    let v2 = call_capability(&address, "ver-two.svc-dep.echo", json!({"message": "x"}));
    assert!(
        v2.body.to_string().contains("config=v2-config"),
        "{:?}",
        v2.body
    );

    // 独立安装与依赖共享载荷目录，但配置/实例/顶层 UI 各自独立。
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let status = request(&address, "GET", "/api/v1/services/solo-dep", "", b"");
        if status.body["summary"]["state"] == "running" {
            break;
        }
        assert!(Instant::now() < deadline, "standalone service never ran");
        std::thread::sleep(Duration::from_millis(50));
    }
    let echo_top = call_capability(&address, "solo-dep.echo", json!({"message": "top"}));
    assert_eq!(echo_top.status, 200, "{:?}", echo_top.body);
    assert!(
        echo_top.body.to_string().contains("config=solo-config"),
        "{:?}",
        echo_top.body
    );
    let echo_comp = call_capability(
        &address,
        "solo-app.solo-dep.echo",
        json!({"message": "comp"}),
    );
    assert_eq!(echo_comp.status, 200, "{:?}", echo_comp.body);
    assert!(
        echo_comp
            .body
            .to_string()
            .contains("config=app-solo-config"),
        "{:?}",
        echo_comp.body
    );

    // 独立安装保留自己的顶层 UI；依赖实例的作用域 UI 也指向同一份载荷。
    let direct_ui = request(
        &address,
        "POST",
        "/api/v1/plugins/solo-dep/ui-token",
        "",
        b"",
    );
    assert_eq!(direct_ui.status, 200, "{:?}", direct_ui.body);
    let direct_url = direct_ui.body["url"].as_str().expect("url");
    let direct_page = raw_request(&address, "GET", direct_url, "", b"");
    assert_eq!(direct_page.status, 200);
    assert!(String::from_utf8_lossy(&direct_page.body).contains("solo-page"));
    let scoped_ui = request(
        &address,
        "POST",
        "/api/v1/apps/solo-app/components/solo-dep/ui-token",
        "",
        b"",
    );
    assert_eq!(scoped_ui.status, 200, "{:?}", scoped_ui.body);
    let scoped_url = scoped_ui.body["url"].as_str().expect("url");
    assert!(scoped_url.contains("solo-app:solo-dep"), "{scoped_url}");
    let scoped_page = raw_request(&address, "GET", scoped_url, "", b"");
    assert_eq!(scoped_page.status, 200);
    assert!(String::from_utf8_lossy(&scoped_page.body).contains("solo-page"));
}

#[test]
fn component_ui_is_scoped_to_the_app_and_component_bridge() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = false\n");
    let sha = "9".repeat(64);
    install_svc_component(&sandbox, "1.0.0", &sha, "ui-config\n");
    write_app(
        &sandbox,
        "uiapp",
        &[("svc-dep", "1.0.0", super::support::target(), &sha)],
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_component_state(&address, "uiapp", "svc-dep", "running");

    let token = request(
        &address,
        "POST",
        "/api/v1/apps/uiapp/components/svc-dep/ui-token",
        "",
        b"",
    );
    assert_eq!(token.status, 200, "{:?}", token.body);
    let url = token.body["url"].as_str().expect("url").to_string();
    assert!(url.starts_with("/plugin-ui/uiapp:svc-dep/"), "{url}");
    let page = raw_request(&address, "GET", &url, "", b"");
    assert_eq!(page.status, 200);
    assert!(
        String::from_utf8_lossy(&page.body).contains("svc-dep-page"),
        "{:?}",
        String::from_utf8_lossy(&page.body)
    );

    let rpc_path = format!("{url}rpc");
    let body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {"name": "echo", "arguments": {"message": "from-ui"}}
    }))
    .expect("rpc body");
    let rpc = request(&address, "POST", &rpc_path, "application/json", &body);
    assert_eq!(rpc.status, 200, "{:?}", rpc.body);
    assert!(
        rpc.body
            .to_string()
            .contains("config=ui-config;message=from-ui"),
        "{:?}",
        rpc.body
    );

    // 同一作用域 token 也能订阅 SSE 事件与 WebSocket 页面桥。
    let (sse_status, sse_stream) = sse_probe(&address, &format!("{url}events"));
    assert_eq!(sse_status, 200, "component events stream");
    drop(sse_stream);
    let (_ws, ws_status, head) = ws_handshake(&address, &format!("{url}ws"), &[]);
    assert_eq!(ws_status, 101, "{head}");

    // 作用域 id 不提供协议 3 raw 入口（组件 UI 只承诺 rpc/events/ws）。
    let raw_scope = raw_request(&address, "GET", &format!("{url}raw"), "", b"");
    assert_eq!(raw_scope.status, 404, "scoped raw must stay closed");

    // 配置指纹切换后旧作用域 token 失效，新 token 打开的是新实例。
    let put = request(
        &address,
        "PUT",
        "/api/v1/apps/uiapp/components/svc-dep/config",
        "text/plain",
        b"ui-config-2\n",
    );
    assert_eq!(put.status, 200, "{:?}", put.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let echoed = call_capability(&address, "uiapp.svc-dep.echo", json!({"message": "cfg"}));
        if echoed.body.to_string().contains("config=ui-config-2") {
            break;
        }
        assert!(Instant::now() < deadline, "component did not switch config");
        std::thread::sleep(Duration::from_millis(50));
    }
    let stale = raw_request(&address, "GET", &url, "", b"");
    assert_eq!(
        stale.status, 401,
        "old token must not drive the new instance"
    );
    let fresh = request(
        &address,
        "POST",
        "/api/v1/apps/uiapp/components/svc-dep/ui-token",
        "",
        b"",
    );
    assert_eq!(fresh.status, 200, "{:?}", fresh.body);
    let fresh_url = fresh.body["url"].as_str().expect("fresh url").to_string();
    let fresh_page = raw_request(&address, "GET", &fresh_url, "", b"");
    assert_eq!(fresh_page.status, 200);
    let fresh_rpc_path = format!("{fresh_url}rpc");
    let fresh_body = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": {"name": "echo", "arguments": {"message": "fresh"}}
    }))
    .expect("fresh rpc body");
    let fresh_rpc = request(
        &address,
        "POST",
        &fresh_rpc_path,
        "application/json",
        &fresh_body,
    );
    assert!(
        fresh_rpc
            .body
            .to_string()
            .contains("config=ui-config-2;message=fresh"),
        "{:?}",
        fresh_rpc.body
    );

    // 独立挂载的普通插件 UI token 仍使用裸 id。
    let direct = request(
        &address,
        "POST",
        "/api/v1/plugins/svc-dep/ui-token",
        "",
        b"",
    );
    assert_eq!(
        direct.status, 404,
        "component is not an installed standalone plugin"
    );
}

// ---- 生命周期、状态探测、日志、失败路径、崩溃重启与 svcd.call 代理 ----

fn install_life_component(sandbox: &Sandbox, sha: &str) {
    let (loop_name, loop_data) = loop_script();
    let exec_path = format!("payload/bin/{}", loop_name);
    let (start_path, start_data, status_path, status_data, stop_path, stop_data) = if cfg!(windows)
    {
        (
            "payload/bin/life-start.cmd",
            b"@echo off\r\necho started>\"%SVCD_PLUGIN_DIR%\\started.marker\"\r\nexit /b 0\r\n"
                .to_vec(),
            "payload/bin/life-status.cmd",
            b"@echo off\r\necho life-ok\r\n".to_vec(),
            "payload/bin/life-stop.cmd",
            b"@echo off\r\necho stopped>\"%SVCD_PLUGIN_DIR%\\stopped.marker\"\r\nexit /b 0\r\n"
                .to_vec(),
        )
    } else {
        (
            "payload/bin/life-start.sh",
            b"#!/bin/sh\nprintf started > \"$SVCD_PLUGIN_DIR/started.marker\"\n".to_vec(),
            "payload/bin/life-status.sh",
            b"#!/bin/sh\nprintf life-ok\n".to_vec(),
            "payload/bin/life-stop.sh",
            b"#!/bin/sh\nprintf stopped > \"$SVCD_PLUGIN_DIR/stopped.marker\"\n".to_vec(),
        )
    };
    let mut m = manifest("life-dep", "1.0.0", &exec_path);
    m["interpreter"] = interpreter_spec();
    m["exec"]["ready"] = json!("exec");
    m["lifecycle"] = json!({
        "start": {"path": start_path, "timeout": 5},
        "status": {"path": status_path, "timeout": 5},
        "stop": {"path": stop_path, "timeout": 5}
    });
    install_component(
        sandbox,
        "life-dep",
        "1.0.0",
        sha,
        m,
        &[
            (exec_path.as_str(), loop_data),
            (start_path, start_data),
            (status_path, status_data),
            (stop_path, stop_data),
        ],
    );
}

fn install_bad_timeout_component(sandbox: &Sandbox, sha: &str) {
    let (loop_name, loop_data) = loop_script();
    let exec_path = format!("payload/bin/{}", loop_name);
    let (start_path, start_data) = if cfg!(windows) {
        (
            "payload/bin/bad-start.cmd",
            b"@echo off\r\nping -n 6 127.0.0.1 >nul\r\nexit /b 0\r\n".to_vec(),
        )
    } else {
        ("payload/bin/bad-start.sh", b"#!/bin/sh\nsleep 5\n".to_vec())
    };
    let mut m = manifest("bad-dep", "1.0.0", &exec_path);
    m["interpreter"] = interpreter_spec();
    m["exec"]["ready"] = json!("exec");
    m["lifecycle"] = json!({"start": {"path": start_path, "timeout": 1}});
    install_component(
        sandbox,
        "bad-dep",
        "1.0.0",
        sha,
        m,
        &[(exec_path.as_str(), loop_data), (start_path, start_data)],
    );
}

fn install_crash_component(sandbox: &Sandbox, sha: &str) {
    let (_, data) = if cfg!(windows) {
        (
            "payload/bin/crash.ps1",
            br#"$null = [Console]::In.ReadLine()
[Console]::Out.WriteLine('{"jsonrpc":"2.0","id":1,"result":{"ok":true}}')
[Console]::Out.Flush()
Start-Sleep -Milliseconds 300
exit 1
"#
            .to_vec(),
        )
    } else {
        (
            "payload/bin/crash.sh",
            b"#!/bin/sh\nIFS= read -r line\nprintf '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"ok\":true}}\\n'\nsleep 0.3\nexit 1\n".to_vec(),
        )
    };
    let exec_path = format!(
        "payload/bin/{}",
        if cfg!(windows) {
            "crash.ps1"
        } else {
            "crash.sh"
        }
    );
    let mut m = manifest("crash-dep", "1.0.0", &exec_path);
    m["capabilities"] =
        json!([{"name": "ping", "desc": "ping", "inputSchema": {"type": "object"}}]);
    install_component(
        sandbox,
        "crash-dep",
        "1.0.0",
        sha,
        m,
        &[(exec_path.as_str(), data)],
    );
}

fn install_caller_component(sandbox: &Sandbox, sha: &str) {
    let (name, data) = if cfg!(windows) {
        (
            "payload/bin/caller.ps1",
            br#"$ErrorActionPreference = 'Stop'
$reader = [Console]::In
while ($null -ne ($line = $reader.ReadLine())) {
  $id = 1
  if ($line -match '"id"\s*:\s*(\d+)') { $id = [int]$Matches[1] }
  if ($line -match '"name"\s*:\s*"deny"') {
    $req = '{"jsonrpc":"2.0","id":900,"method":"svcd.call","params":{"token":"' + $env:SVCD_PLUGIN_TOKEN + '","service":"demoapp","capability":"svc-dep.echo","arguments":{}}}'
    [Console]::Out.WriteLine($req); [Console]::Out.Flush()
    $resp = $reader.ReadLine()
    if ($resp -match '"error"') { $text = 'denied' } else { $text = 'NOT-denied' }
    [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $id + ',"result":{"content":[{"type":"text","text":"' + $text + '"}],"isError":false}}')
  } elseif ($line -match '"name"\s*:\s*"core"') {
    $req = '{"jsonrpc":"2.0","id":901,"method":"svcd.call","params":{"token":"' + $env:SVCD_PLUGIN_TOKEN + '","service":"svc","capability":"version","arguments":{}}}'
    [Console]::Out.WriteLine($req); [Console]::Out.Flush()
    $resp = $reader.ReadLine()
    if ($resp -match '"error"') { $text = 'core-call-failed' } else { $text = 'proxy-ok' }
    [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $id + ',"result":{"content":[{"type":"text","text":"' + $text + '"}],"isError":false}}')
  } else {
    [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $id + ',"result":{"ok":true}}')
  }
  [Console]::Out.Flush()
}
"#
            .to_vec(),
        )
    } else {
        (
            "payload/bin/caller.sh",
            br#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":[ ]*\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  case "$line" in
    *'"name":"deny"'*)
      printf '{"jsonrpc":"2.0","id":900,"method":"svcd.call","params":{"token":"%s","service":"demoapp","capability":"svc-dep.echo","arguments":{}}}\n' "$SVCD_PLUGIN_TOKEN"
      IFS= read -r resp
      case "$resp" in
        *'"error"'*) text=denied ;;
        *) text=NOT-denied ;;
      esac
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"%s"}],"isError":false}}\n' "$id" "$text"
      ;;
    *'"name":"core"'*)
      printf '{"jsonrpc":"2.0","id":901,"method":"svcd.call","params":{"token":"%s","service":"svc","capability":"version","arguments":{}}}\n' "$SVCD_PLUGIN_TOKEN"
      IFS= read -r resp
      case "$resp" in
        *'"error"'*) text=core-call-failed ;;
        *) text=proxy-ok ;;
      esac
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"%s"}],"isError":false}}\n' "$id" "$text"
      ;;
    *)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id"
      ;;
  esac
done
"#
            .to_vec(),
        )
    };
    let exec_path = format!("payload/bin/{}", name);
    let mut m = manifest("caller-dep", "1.0.0", &exec_path);
    m["capabilities"] = json!([
        {"name": "core", "desc": "call core", "inputSchema": {"type": "object"}},
        {"name": "deny", "desc": "try plugin target", "inputSchema": {"type": "object"}}
    ]);
    install_component(
        sandbox,
        "caller-dep",
        "1.0.0",
        sha,
        m,
        &[(exec_path.as_str(), data)],
    );
}

#[test]
fn component_lifecycle_status_probe_logs_and_stop_are_observable() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = false\n");
    let sha_life = "a".repeat(64);
    install_life_component(&sandbox, &sha_life);
    write_app(
        &sandbox,
        "lifeapp",
        &[("life-dep", "1.0.0", super::support::target(), &sha_life)],
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_component_state(&address, "lifeapp", "life-dep", "running");
    let rows = component_rows(&address, "lifeapp");
    let row = rows
        .iter()
        .find(|row| row["dep"] == "life-dep")
        .expect("life row");
    let config_path = PathBuf::from(row["configPath"].as_str().expect("config path"));
    let instance_dir = config_path.parent().expect("instance dir");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !instance_dir.join("started.marker").is_file() {
        assert!(Instant::now() < deadline, "start hook did not run");
        std::thread::sleep(Duration::from_millis(50));
    }
    // 状态探测：svc status 带 probe 时合并组件自己的 status 钩子。
    let probe = sandbox.run_svc(&["status", "lifeapp", "--json"]);
    assert_eq!(probe.status.code(), Some(0), "{:?}", probe.stderr);
    let probe_value: Value = serde_json::from_slice(&probe.stdout).expect("status json");
    assert!(
        probe_value["details"]["probe"]
            .as_str()
            .unwrap_or("")
            .contains("life-ok"),
        "{probe_value}"
    );
    // 停止应用 => 组件实例停止并跑 stop 钩子。
    let stopped = request(&address, "POST", "/api/v1/services/lifeapp/stop", "", b"");
    assert_eq!(stopped.status, 200, "{:?}", stopped.body);
    let deadline = Instant::now() + Duration::from_secs(5);
    while !instance_dir.join("stopped.marker").is_file() {
        assert!(Instant::now() < deadline, "stop hook did not run");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn component_logs_and_svcd_call_proxy_work() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = false\n");
    let sha_svc = "b".repeat(64);
    let sha_caller = "c".repeat(64);
    install_svc_component(&sandbox, "1.0.0", &sha_svc, "model-1\n");
    install_caller_component(&sandbox, &sha_caller);
    write_app(
        &sandbox,
        "demoapp",
        &[("svc-dep", "1.0.0", super::support::target(), &sha_svc)],
    );
    write_app(
        &sandbox,
        "proxyapp",
        &[("caller-dep", "1.0.0", super::support::target(), &sha_caller)],
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_component_state(&address, "demoapp", "svc-dep", "running");
    wait_component_state(&address, "proxyapp", "caller-dep", "running");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let logs = raw_request(
            &address,
            "GET",
            "/api/v1/apps/demoapp/components/svc-dep/logs",
            "",
            b"",
        );
        if logs.status == 200 && String::from_utf8_lossy(&logs.body).contains("startup-log") {
            break;
        }
        assert!(Instant::now() < deadline, "component log never appeared");
        std::thread::sleep(Duration::from_millis(50));
    }

    // 应用服务条目的日志接口与 CLI 也合并组件实例日志。
    let app_logs = raw_request(&address, "GET", "/api/v1/logs/demoapp", "", b"");
    assert_eq!(app_logs.status, 200, "app log route");
    assert!(
        String::from_utf8_lossy(&app_logs.body).contains("startup-log"),
        "{}",
        String::from_utf8_lossy(&app_logs.body)
    );
    let cli_logs = sandbox.run_svc(&["logs", "demoapp"]);
    assert_eq!(cli_logs.status.code(), Some(0), "{:?}", cli_logs.stderr);
    assert!(
        String::from_utf8_lossy(&cli_logs.stdout).contains("startup-log"),
        "{}",
        String::from_utf8_lossy(&cli_logs.stdout)
    );

    // 组件应用日志的 --follow 也会跟随组件实例日志文件。
    let rows = component_rows(&address, "demoapp");
    let instance = rows
        .iter()
        .find(|row| row["dep"] == "svc-dep")
        .and_then(|row| row["instanceId"].as_str())
        .expect("component instance id")
        .to_string();
    let log_path = sandbox.logs.join(format!("{}.log", instance));
    struct KillChild(std::process::Child);
    impl Drop for KillChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let mut command = std::process::Command::new(&sandbox.svc);
    command
        .args(["logs", "demoapp", "--follow"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    sandbox.env(&mut command);
    let mut child = KillChild(command.spawn().expect("spawn svc logs follow"));
    let stdout = child.0.stdout.take().expect("follow stdout");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = std::io::BufReader::new(stdout);
        loop {
            let mut line = String::new();
            match std::io::BufRead::read_line(&mut reader, &mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if sender.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    let first = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("initial component log line");
    assert!(first.contains("startup-log"), "{first}");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&log_path)
        .expect("open component log");
    std::io::Write::write_all(
        &mut file,
        b"2023-11-14T22:13:20.000Z INFO  svcd followed-line\n",
    )
    .expect("append component log");
    let followed = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("followed component log line");
    assert!(followed.contains("followed-line"), "{followed}");
    drop(child);

    let core = call_capability(&address, "proxyapp.caller-dep.core", json!({}));
    assert_eq!(core.status, 200, "{:?}", core.body);
    assert!(
        core.body.to_string().contains("proxy-ok"),
        "{:?}",
        core.body
    );
    let deny = call_capability(&address, "proxyapp.caller-dep.deny", json!({}));
    assert_eq!(deny.status, 200, "{:?}", deny.body);
    assert!(deny.body.to_string().contains("denied"), "{:?}", deny.body);
}

#[test]
fn failed_and_crashing_components_are_observable_without_hurting_others() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = false\n");
    let sha_svc = "d".repeat(64);
    let sha_bad = "e".repeat(64);
    let sha_crash = "f".repeat(64);
    install_svc_component(&sandbox, "1.0.0", &sha_svc, "model-1\n");
    install_bad_timeout_component(&sandbox, &sha_bad);
    install_crash_component(&sandbox, &sha_crash);
    write_app(
        &sandbox,
        "goodapp",
        &[("svc-dep", "1.0.0", super::support::target(), &sha_svc)],
    );
    write_app(
        &sandbox,
        "badapp",
        &[("bad-dep", "1.0.0", super::support::target(), &sha_bad)],
    );
    write_app(
        &sandbox,
        "crashapp",
        &[("crash-dep", "1.0.0", super::support::target(), &sha_crash)],
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    wait_component_state(&address, "goodapp", "svc-dep", "running");

    let bad = request(&address, "GET", "/api/v1/services/badapp", "", b"");
    assert_eq!(bad.status, 200, "{:?}", bad.body);
    let rows = component_rows(&address, "badapp");
    assert!(
        rows.iter()
            .any(|row| row["dep"] == "bad-dep" && row["state"] != "running"),
        "{rows:?}"
    );
    let bad_status = request(&address, "GET", "/api/v1/services/badapp", "", b"");
    assert_ne!(
        bad_status.body["summary"]["state"], "running",
        "{:?}",
        bad_status.body
    );

    // 崩溃实例会重启：pid 变化，实例保持可观察。
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut seen_pids = std::collections::BTreeSet::new();
    loop {
        for row in component_rows(&address, "crashapp") {
            if let Some(pid) = row["pid"].as_u64() {
                seen_pids.insert(pid);
            }
        }
        if seen_pids.len() >= 2 {
            break;
        }
        assert!(Instant::now() < deadline, "crash component never restarted");
        std::thread::sleep(Duration::from_millis(100));
    }

    // 无关应用继续可用。
    let echo = call_capability(&address, "goodapp.svc-dep.echo", json!({"message": "ok"}));
    assert_eq!(echo.status, 200, "{:?}", echo.body);
    assert!(
        echo.body.to_string().contains("config=model-1"),
        "{:?}",
        echo.body
    );
}
