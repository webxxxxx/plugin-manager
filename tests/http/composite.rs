//! #955 复合应用包的完整安装/卸载、配置 tabs、应用 flow 与引用计数回归。
#![cfg(feature = "http")]

use super::*;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;

fn write_file(path: &Path, data: &[u8]) {
    write_file_mode(path, data, 0o755);
}

fn write_package_file(path: &Path, data: &[u8]) {
    write_file_mode(path, data, 0o644);
}

fn write_file_mode(path: &Path, data: &[u8], mode: u32) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create dir");
    }
    fs::write(path, data).expect("write file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
    }
    #[cfg(not(unix))]
    let _ = mode;
}

fn protocol_agent() -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "agent.ps1",
            br#"$ErrorActionPreference = 'Stop'
$cfg = if ($env:SVCD_CONFIG -and (Test-Path $env:SVCD_CONFIG)) { (Get-Content $env:SVCD_CONFIG -Raw).Trim() }
       elseif ($env:SVCD_PLUGIN_DIR -and (Test-Path (Join-Path $env:SVCD_PLUGIN_DIR 'config'))) { (Get-Content (Join-Path $env:SVCD_PLUGIN_DIR 'config') -Raw).Trim() }
       else { 'none' }
$tok = 'none'
if ($cfg -match '"token"[ ]*:[ ]*"([^"]*)"') { $tok = $Matches[1] }
while ($null -ne ($line = [Console]::In.ReadLine())) {
  $id = 1
  if ($line -match '"id"\s*:\s*(\d+)') { $id = [int]$Matches[1] }
  $arg = ''
  if ($line -match '"message"\s*:\s*"([^"]*)"') { $arg = $Matches[1] }
  $text = 'config=' + $tok + ';message=' + $arg
  [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $id + ',"result":{"content":[{"type":"text","text":"' + $text + '"}],"isError":false}}')
  [Console]::Out.Flush()
}
"#
            .to_vec(),
        )
    } else {
        (
            "agent.sh",
            br#"#!/bin/sh
if [ -n "$SVCD_CONFIG" ] && [ -f "$SVCD_CONFIG" ]; then
  cfg=$(tr -d '\r\n' < "$SVCD_CONFIG")
elif [ -n "$SVCD_PLUGIN_DIR" ] && [ -f "$SVCD_PLUGIN_DIR/config" ]; then
  cfg=$(tr -d '\r\n' < "$SVCD_PLUGIN_DIR/config")
else
  cfg=none
fi
tok=$(printf '%s' "$cfg" | sed -n 's/.*"token"[ ]*:[ ]*"//;s/".*//p')
[ -z "$tok" ] && tok=none
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":[ ]*\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && id=1
  arg=$(printf '%s' "$line" | sed -n 's/.*"message"[ ]*:[ ]*"\([^"]*\)".*/\1/p')
  printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"config=%s;message=%s"}],"isError":false}}\n' "$id" "$tok" "$arg"
done
"#
            .to_vec(),
        )
    }
}

fn run_plugin(sandbox: &Sandbox, args: &[&str]) -> std::process::Output {
    let mut command = Command::new(&sandbox.plugin);
    command.args(args);
    sandbox.env(&mut command);
    command.output().expect("run plugin")
}

struct BundleFixture {
    key_path: PathBuf,
}

impl BundleFixture {
    fn new(sandbox: &Sandbox) -> Self {
        let key = SigningKey::from_bytes(&[58u8; 32]);
        fs::write(
            sandbox.trust.join("test.pub"),
            pem_from_public(&key.verifying_key().to_bytes()),
        )
        .expect("trust key");
        let key_path = sandbox.root.join("fixture.key");
        fs::write(&key_path, pem_from_private(&key.to_bytes())).expect("key");
        BundleFixture { key_path }
    }

    fn bundle_component(&self, sandbox: &Sandbox, id: &str, token: &str) -> PathBuf {
        self.bundle_component_full(sandbox, id, "1.0.0", token, true, true)
    }

    fn bundle_component_full(
        &self,
        sandbox: &Sandbox,
        id: &str,
        version: &str,
        token: &str,
        with_schema: bool,
        with_ui: bool,
    ) -> PathBuf {
        let dir = sandbox.root.join(format!("component-{id}-{version}"));
        let (name, data) = protocol_agent();
        let exec_path = format!("payload/bin/{name}");
        write_file(&dir.join(&exec_path), &data);
        let mut manifest = json!({
            "id": id,
            "name": if id == "dep-a" { "Dep A" } else { "Dep B" },
            "version": version,
            "desc": "fixture component",
            "exec": {"path": exec_path, "args": [], "ready": "notify"},
            "capabilities": [
                {"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}}
            ]
        });
        let config = if with_schema {
            format!("{{\"token\":\"{token}\"}}")
        } else {
            "{}".to_string()
        };
        write_package_file(&dir.join("config/config"), config.as_bytes());
        manifest["config"] = json!("config/config");
        if with_schema {
            write_package_file(
                &dir.join("config/config.schema.json"),
                br#"{"format":"json","title":"Dep A Config","fields":[{"key":"token","type":"string","required":true}]}"#,
            );
            manifest["configSchema"] = json!("config/config.schema.json");
        }
        if with_ui {
            write_package_file(
                &dir.join("payload/web/index.html"),
                b"<!doctype html><html><body>dep-a-page</body></html>",
            );
            manifest["ui"] = json!({"type": "web", "entry": "index.html"});
        }
        write_package_file(
            &dir.join("manifest.json"),
            &serde_json::to_vec_pretty(&manifest).expect("manifest"),
        );
        let out = sandbox.root.join(format!("{id}-{version}.spk"));
        let output = run_plugin(
            sandbox,
            &[
                "bundle",
                dir.to_str().expect("dir"),
                "--key",
                self.key_path.to_str().expect("key"),
                "--key-id",
                "test",
                "-o",
                out.to_str().expect("out"),
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "bundle {id}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        out
    }

    fn bundle_app(
        &self,
        sandbox: &Sandbox,
        app: &str,
        app_name: &str,
        version: &str,
        components: &[&Path],
    ) -> PathBuf {
        self.bundle_app_options(
            sandbox, app, app_name, version, components, "greet", "1.0.0", false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn bundle_app_options(
        &self,
        sandbox: &Sandbox,
        app: &str,
        app_name: &str,
        version: &str,
        components: &[&Path],
        flow_name: &str,
        flow_version: &str,
        fail_hook: bool,
    ) -> PathBuf {
        let dir = sandbox.root.join(format!("app-{app}-{version}"));
        let mut manifest = json!({
            "id": app,
            "name": app_name,
            "version": version,
            "desc": "fixture app",
            "ui": {"type": "web", "entry": "index.html"}
        });
        if fail_hook {
            let hook_path = if cfg!(windows) {
                "hooks/post-install.cmd"
            } else {
                "hooks/post-install.sh"
            };
            let hook = if cfg!(windows) {
                b"@echo off\r\nexit /b 1\r\n".to_vec()
            } else {
                b"#!/bin/sh\nexit 1\n".to_vec()
            };
            write_file(&dir.join(hook_path), &hook);
            manifest["hooks"] = json!({"postInstall": hook_path});
        }
        write_package_file(
            &dir.join("manifest.json"),
            &serde_json::to_vec_pretty(&manifest).expect("manifest"),
        );
        write_package_file(
            &dir.join("payload/web/index.html"),
            b"<!doctype html><html><body>app-page</body></html>",
        );
        let flow = json!({
            "ir": "flow/2.0",
            "id": flow_name,
            "version": flow_version,
            "meta": {"title": "Greeting", "desc": "fixture app flow"},
            "contract": {"input": {"type": "object"}, "output": {"type": "object"}},
            "interface": {},
            "bindings": {"dep-a.echo@1": {"provider": app}},
            "graph": {
                "nodes": [
                    {"id": "call", "kind": "task", "uses": "dep-a.echo@1", "in": {}}
                ],
                "edges": []
            }
        });
        write_package_file(
            &dir.join(format!("flows/{flow_name}.flow.json")),
            &serde_json::to_vec_pretty(&flow).expect("flow"),
        );
        fs::create_dir_all(dir.join("components")).expect("components");
        for (index, component) in components.iter().enumerate() {
            fs::copy(component, dir.join(format!("components/dep-{index}.spk")))
                .expect("copy component");
        }
        let out = sandbox.root.join(format!("{app}-{version}-fat.spk"));
        let output = run_plugin(
            sandbox,
            &[
                "bundle",
                dir.to_str().expect("dir"),
                "--key",
                self.key_path.to_str().expect("key"),
                "--key-id",
                "test",
                "--fat",
                "-o",
                out.to_str().expect("out"),
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(0),
            "bundle {app}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        out
    }
}

fn service_row(address: &str, id: &str) -> Option<Value> {
    let response = request(address, "GET", "/api/v1/services", "", b"");
    assert_eq!(response.status, 200, "{:?}", response.body);
    response.body["services"]
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == id))
        .cloned()
}

fn component_row(address: &str, app: &str, dep: &str) -> Option<Value> {
    service_row(address, app)
        .and_then(|row| row["components"].as_array().cloned())
        .and_then(|rows| rows.into_iter().find(|row| row["dep"] == dep))
}

fn wait_component(sandbox: &Sandbox, address: &str, app: &str, dep: &str, state: &str) -> Value {
    let last = RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("component {app}/{dep} reaches {state}"),
        Duration::from_secs(10),
        || {
            if let Some(row) = component_row(address, app, dep) {
                let ready = row["state"] == state;
                *last.borrow_mut() = row;
                ready
            } else {
                false
            }
        },
        || {
            format!(
                "last row: {}; services: {}",
                last.borrow(),
                request(address, "GET", "/api/v1/services", "", b"").body
            )
        },
    );
    last.into_inner()
}

fn call_capability(address: &str, name: &str, arguments: Value) -> Response {
    let body =
        serde_json::to_vec(&json!({ "name": name, "arguments": arguments })).expect("call body");
    request(address, "POST", "/api/v1/call", "application/json", &body)
}

fn wait_call_contains(
    sandbox: &Sandbox,
    address: &str,
    name: &str,
    arguments: Value,
    needle: &str,
) -> Response {
    let last = RefCell::new(None);
    wait_until_within(
        sandbox,
        &format!("call {name} answers with {needle:?}"),
        Duration::from_secs(10),
        || {
            let response = call_capability(address, name, arguments.clone());
            let ready = response.status == 200 && response.body.to_string().contains(needle);
            *last.borrow_mut() = Some(response);
            ready
        },
        || match last.borrow().as_ref() {
            Some(response) => format!("status {} body {}", response.status, response.body),
            None => "no response yet".to_string(),
        },
    );
    last.into_inner().expect("call response")
}

fn wait_flow_run(sandbox: &Sandbox, address: &str, flow_id: &str) -> Value {
    let last_start = RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("flow {flow_id} starts"),
        Duration::from_secs(10),
        || {
            let started = request(
                address,
                "POST",
                "/api/v1/runs",
                "application/json",
                &serde_json::to_vec(&json!({ "flow": flow_id })).expect("run body"),
            );
            *last_start.borrow_mut() = json!({"status": started.status, "body": started.body});
            started.status == 202
        },
        || format!("last start: {}", last_start.borrow()),
    );
    let run_id = last_start.borrow()["body"]["run_id"]
        .as_str()
        .expect("run_id")
        .to_string();
    let last_run = RefCell::new(Value::Null);
    wait_until_within(
        sandbox,
        &format!("flow {flow_id} run {run_id} finishes"),
        Duration::from_secs(10),
        || {
            let run = request(address, "GET", &format!("/api/v1/runs/{run_id}"), "", b"");
            let body = run.body.clone();
            let ready = run.status == 200
                && matches!(
                    body["status"].as_str(),
                    Some("succeeded" | "failed" | "cancelled")
                );
            *last_run.borrow_mut() = body;
            ready
        },
        || format!("last view: {}", last_run.borrow()),
    );
    last_run.into_inner()
}

#[test]
fn a_fat_composite_package_installs_runs_configures_flows_and_uninstalls_cleanly() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "template-token");
    let dep_b = fixture.bundle_component_full(&sandbox, "dep-b", "1.0.0", "", false, false);
    let app_package = fixture.bundle_app(
        &sandbox,
        "demoapp",
        "Demo App",
        "1.0.0",
        &[&component, &dep_b],
    );

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("read app package"),
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    assert_eq!(installed.body["id"], "demoapp");

    // 应用只有一个顶层条目；子插件不占顶层，手风琴数据来自同一投影。
    let services = request(&address, "GET", "/api/v1/services", "", b"");
    let ids: Vec<&str> = services.body["services"]
        .as_array()
        .expect("services")
        .iter()
        .filter_map(|row| row["id"].as_str())
        .collect();
    assert!(ids.contains(&"demoapp"), "{ids:?}");
    assert!(
        !ids.contains(&"dep-a"),
        "subplugin must not be top-level: {ids:?}"
    );
    let row = service_row(&address, "demoapp").expect("app row");
    assert_eq!(row["isComposite"], true);
    let components = row["components"].as_array().expect("components");
    let component_entry = components
        .iter()
        .find(|entry| entry["dep"] == "dep-a")
        .expect("dep-a row");
    assert_eq!(component_entry["hasConfigSchema"], true);
    assert_eq!(component_entry["hasUI"], true);
    let dep_b_entry = components
        .iter()
        .find(|entry| entry["dep"] == "dep-b")
        .expect("dep-b row");
    assert_eq!(
        dep_b_entry["hasConfigSchema"], false,
        "a component without a config schema gets no tab"
    );

    let component_running = wait_component(&sandbox, &address, "demoapp", "dep-a", "running");
    wait_component(&sandbox, &address, "demoapp", "dep-b", "running");
    let instance = component_running["instanceId"]
        .as_str()
        .expect("instance")
        .to_string();

    let echoed = wait_call_contains(
        &sandbox,
        &address,
        "demoapp.dep-a.echo",
        json!({"message": "hello"}),
        "template-token",
    );
    assert_eq!(echoed.status, 200, "{:?}", echoed.body);
    assert!(echoed.body.to_string().contains("message=hello"));

    // 同一份聚合能力也经 MCP 暴露并路由到该应用的组件实例。
    let listed = sandbox.mcp_stdio(json!({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/list",
        "params": {"_meta": modern_meta()},
    }));
    let list_text = listed.to_string();
    assert!(list_text.contains("demoapp.dep-a.echo"), "{listed}");
    assert!(list_text.contains("demoapp.dep-b.echo"), "{listed}");
    let called = sandbox.mcp_stdio(json!({
        "jsonrpc": "2.0",
        "id": 8,
        "method": "tools/call",
        "params": {
            "name": "demoapp.dep-a.echo",
            "arguments": {"message": "mcp"},
            "_meta": modern_meta(),
        },
    }));
    assert_eq!(called["result"]["isError"], false, "{called}");
    let called_text = called.to_string();
    assert!(called_text.contains("template-token"), "{called}");
    assert!(called_text.contains("message=mcp"), "{called}");

    // 组件 UI 页面通过应用作用域令牌打开。
    let token = request(
        &address,
        "POST",
        "/api/v1/apps/demoapp/components/dep-a/ui-token",
        "",
        b"",
    );
    assert_eq!(token.status, 200, "{:?}", token.body);
    let url = token.body["url"].as_str().expect("ui url").to_string();
    let page = raw_request(&address, "GET", &url, "", b"");
    assert_eq!(page.status, 200);
    assert!(
        String::from_utf8_lossy(&page.body).contains("dep-a-page"),
        "{:?}",
        String::from_utf8_lossy(&page.body)
    );

    // 配置 tab：表单读写落在应用自己的组件配置路径，运行时切换实例。
    let form = request(
        &address,
        "GET",
        "/api/v1/apps/demoapp/components/dep-a/config/form",
        "",
        b"",
    );
    assert_eq!(form.status, 200, "{:?}", form.body);
    assert_eq!(form.body["available"], true);
    assert_eq!(form.body["schema"]["fields"][0]["key"], "token");
    let saved = request(
        &address,
        "PUT",
        "/api/v1/apps/demoapp/components/dep-a/config/form",
        "application/json",
        &serde_json::to_vec(&json!({"values": {"token": "app-token"}})).expect("form body"),
    );
    assert_eq!(saved.status, 200, "{:?}", saved.body);
    wait_call_contains(
        &sandbox,
        &address,
        "demoapp.dep-a.echo",
        json!({"message": "after-config"}),
        "app-token",
    );
    let raw_config = raw_request(
        &address,
        "GET",
        "/api/v1/apps/demoapp/components/dep-a/config",
        "",
        b"",
    );
    assert_eq!(raw_config.status, 200);
    assert!(
        String::from_utf8_lossy(&raw_config.body).contains("app-token"),
        "{}",
        String::from_utf8_lossy(&raw_config.body)
    );

    // 应用 flow 写进 flow store，按应用分组、只读、触发器默认停用。
    let flows = request(&address, "GET", "/api/v1/flows", "", b"");
    assert_eq!(flows.status, 200, "{:?}", flows.body);
    let flow = flows
        .body
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == "demoapp.greet"))
        .cloned()
        .expect("installed app flow");
    assert_eq!(flow["app"], "demoapp");
    assert_eq!(flow["appName"], "Demo App");
    assert_eq!(flow["flowName"], "greet");
    assert_eq!(flow["readOnly"], true);
    assert_eq!(flow["armed"], false);

    let definition = request(
        &address,
        "GET",
        "/api/v1/flows/demoapp.greet/definition",
        "",
        b"",
    );
    assert_eq!(definition.status, 200, "{:?}", definition.body);
    assert_eq!(definition.body["readOnly"], true);
    assert_eq!(definition.body["definition"]["id"], "demoapp.greet");
    assert_eq!(
        definition.body["definition"]["bindings"]["dep-a.echo@1"]["provider"],
        "demoapp"
    );
    let overwrite = request(
        &address,
        "PUT",
        "/api/v1/flows/demoapp.greet/definition",
        "application/json",
        &serde_json::to_vec(&definition.body["definition"]).expect("definition body"),
    );
    assert_eq!(overwrite.status, 409, "{:?}", overwrite.body);
    let delete = request(&address, "DELETE", "/api/v1/flows/demoapp.greet", "", b"");
    assert_eq!(delete.status, 409, "{:?}", delete.body);

    // 复制到根级：新 id 不是应用内部的 `<app>.` 命名空间，允许保存与修改。
    let mut copy = definition.body["definition"].clone();
    copy["id"] = json!("greet");
    let copied = request(
        &address,
        "PUT",
        "/api/v1/flows/greet/definition",
        "application/json",
        &serde_json::to_vec(&copy).expect("copy body"),
    );
    assert_eq!(copied.status, 200, "{:?}", copied.body);
    let flows_with_copy = request(&address, "GET", "/api/v1/flows", "", b"");
    let root_row = flows_with_copy
        .body
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == "greet"))
        .cloned()
        .expect("root copied flow");
    assert!(root_row["app"].is_null());
    assert_eq!(root_row["readOnly"], false);
    let armed = request(
        &address,
        "PUT",
        "/api/v1/flows/demoapp.greet/armed",
        "application/json",
        b"{\"armed\":true}",
    );
    assert_eq!(armed.status, 200, "{:?}", armed.body);
    assert_eq!(armed.body["armed"], true);
    let run = wait_flow_run(&sandbox, &address, "demoapp.greet");
    assert_eq!(run["status"], "succeeded", "{run:?}");

    // 卸载应用：应用条目、应用 flow、组件载荷与实例一起清掉。
    let removed = request(
        &address,
        "DELETE",
        "/api/v1/plugins/demoapp?purge=true",
        "",
        b"",
    );
    assert_eq!(removed.status, 200, "{:?}", removed.body);
    assert!(service_row(&address, "demoapp").is_none());
    let flows_after = request(&address, "GET", "/api/v1/flows", "", b"");
    assert!(
        !flows_after.body.to_string().contains("demoapp.greet"),
        "{:?}",
        flows_after.body
    );
    assert!(!sandbox
        .data
        .join("flows")
        .join("demoapp.greet.json")
        .exists());
    assert!(
        sandbox.data.join("flows").join("greet.json").is_file(),
        "a root copy survives app uninstall"
    );
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .join("1.0.0")
        .exists());
    let _ = instance;
}

#[test]
fn composite_reference_counting_shares_payload_and_config_instances() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "same-token");
    let app_a = fixture.bundle_app(&sandbox, "appa", "App A", "1.0.0", &[&component]);
    let app_b = fixture.bundle_app(&sandbox, "appb", "App B", "1.0.0", &[&component]);

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    for package in [&app_a, &app_b] {
        let installed = request(
            &address,
            "POST",
            "/api/v1/plugins",
            "application/octet-stream",
            &fs::read(package).expect("package"),
        );
        assert_eq!(installed.status, 200, "{}", installed.body);
    }
    wait_component(&sandbox, &address, "appa", "dep-a", "running");
    wait_component(&sandbox, &address, "appb", "dep-a", "running");

    // 同一安装身份只装一份共享载荷。
    let store = sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a");
    let versions: Vec<_> = fs::read_dir(&store)
        .expect("dep-a store")
        .flatten()
        .collect();
    assert_eq!(versions.len(), 1, "one version dir expected");
    let hashes: Vec<_> = fs::read_dir(versions[0].path())
        .expect("hashes")
        .flatten()
        .collect();
    assert_eq!(hashes.len(), 1, "one shared payload dir expected");

    // 默认隔离关闭：相同配置的两个应用共用同一实例/进程。
    let row_a = wait_component(&sandbox, &address, "appa", "dep-a", "running");
    let row_b = wait_component(&sandbox, &address, "appb", "dep-a", "running");
    assert_eq!(
        row_a["instanceId"], row_b["instanceId"],
        "same config shares one component instance by default"
    );
    assert_eq!(row_a["configFingerprint"], row_b["configFingerprint"]);

    let saved = request(
        &address,
        "PUT",
        "/api/v1/apps/appa/components/dep-a/config/form",
        "application/json",
        br#"{"values":{"token":"only-a"}}"#,
    );
    assert_eq!(saved.status, 200, "{:?}", saved.body);
    wait_call_contains(
        &sandbox,
        &address,
        "appa.dep-a.echo",
        json!({"message": "a"}),
        "only-a",
    );
    // app-b 不受 app-a 改配置影响，仍是自己原来的配置与实例。
    let b_call = call_capability(&address, "appb.dep-a.echo", json!({"message": "b"}));
    assert_eq!(b_call.status, 200, "{:?}", b_call.body);
    assert!(
        b_call.body.to_string().contains("same-token"),
        "{:?}",
        b_call.body
    );
    let row_a = wait_component(&sandbox, &address, "appa", "dep-a", "running");
    let row_b = wait_component(&sandbox, &address, "appb", "dep-a", "running");
    assert_ne!(row_a["instanceId"], row_b["instanceId"]);
    assert_ne!(row_a["pid"], row_b["pid"]);

    // 默认隔离关闭：把 app-a 的配置改回与 app-b 相同，复用已有共享实例。
    let restored = request(
        &address,
        "PUT",
        "/api/v1/apps/appa/components/dep-a/config/form",
        "application/json",
        br#"{"values":{"token":"same-token"}}"#,
    );
    assert_eq!(restored.status, 200, "{:?}", restored.body);
    let last_rows = RefCell::new((Value::Null, Value::Null));
    wait_until_within(
        &sandbox,
        "restored config reuses the shared instance",
        Duration::from_secs(10),
        || {
            let row_a = component_row(&address, "appa", "dep-a").unwrap_or(Value::Null);
            let row_b = component_row(&address, "appb", "dep-a").unwrap_or(Value::Null);
            let ready = row_a["instanceId"] == row_b["instanceId"] && row_a["state"] == "running";
            *last_rows.borrow_mut() = (row_a, row_b);
            ready
        },
        || {
            let (a, b) = &*last_rows.borrow();
            format!("a={a} b={b}")
        },
    );

    // 独立安装同身份插件：保留顶层条目，与依赖共享安装载荷；卸载被依赖的
    // 子插件被拒绝并列出依赖它的应用。
    let standalone = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&component).expect("component"),
    );
    assert_eq!(standalone.status, 200, "{}", standalone.body);
    assert!(service_row(&address, "dep-a").is_some());
    let refused = request(
        &address,
        "DELETE",
        "/api/v1/plugins/dep-a?purge=true",
        "",
        b"",
    );
    assert_eq!(refused.status, 409, "{:?}", refused.body);
    let message = refused.body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("appa"), "{message}");
    assert!(message.contains("appb"), "{message}");

    // 卸载 appa（不 purge）：appb 仍依赖 dep-a，载荷与独立安装保留；appa 的
    // flow 与组件私有配置删除。
    let removed_a = request(&address, "DELETE", "/api/v1/plugins/appa", "", b"");
    assert_eq!(removed_a.status, 200, "{:?}", removed_a.body);
    assert!(
        !sandbox
            .data
            .join("plugins")
            .join("appa")
            .join("components")
            .exists(),
        "the app's private component configs are removed on uninstall"
    );
    let b_still = wait_call_contains(
        &sandbox,
        &address,
        "appb.dep-a.echo",
        json!({"message": "still"}),
        "same-token",
    );
    assert_eq!(b_still.status, 200);
    assert!(!sandbox.data.join("flows").join("appa.greet.json").exists());
    assert!(sandbox.data.join("flows").join("appb.greet.json").exists());
    assert!(store.exists());
    let shared_config = component_row(&address, "appb", "dep-a")
        .and_then(|row| row["configPath"].as_str().map(str::to_string))
        .expect("shared instance config path");

    // 卸载最后一个依赖者 appb：独立安装仍在，载荷继续保留，flow 删除，不再被
    // 引用的共享实例停止并清理。
    let removed_b = request(
        &address,
        "DELETE",
        "/api/v1/plugins/appb?purge=true",
        "",
        b"",
    );
    assert_eq!(removed_b.status, 200, "{:?}", removed_b.body);
    assert!(service_row(&address, "dep-a").is_some());
    assert!(!sandbox.data.join("flows").join("appb.greet.json").exists());
    assert!(store.exists());
    wait_until_within(
        &sandbox,
        "the shared component instance retires after the last app uninstall",
        Duration::from_secs(10),
        || !Path::new(&shared_config).exists(),
        || format!("{shared_config} still exists"),
    );

    // 最后卸载独立安装：共享载荷与实例目录按引用计数清理。
    let removed_dep = request(
        &address,
        "DELETE",
        "/api/v1/plugins/dep-a?purge=true",
        "",
        b"",
    );
    assert_eq!(removed_dep.status, 200, "{:?}", removed_dep.body);
    assert!(
        !store.exists(),
        "unreferenced shared payload must be deleted"
    );
}

#[test]
fn isolation_upgrade_keeps_old_payload_and_config_referenced_by_another_app() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("app_component_isolation = true\n");
    let fixture = BundleFixture::new(&sandbox);
    let component_v1 = fixture.bundle_component(&sandbox, "dep-a", "v1-token");
    let component_v2 =
        fixture.bundle_component_full(&sandbox, "dep-a", "2.0.0", "v2-token", true, true);
    let app_a_v1 = fixture.bundle_app(&sandbox, "appa", "App A", "1.0.0", &[&component_v1]);
    let app_a_v2 = fixture.bundle_app(&sandbox, "appa", "App A", "2.0.0", &[&component_v2]);
    let app_b = fixture.bundle_app(&sandbox, "appb", "App B", "1.0.0", &[&component_v1]);

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    for package in [&app_a_v1, &app_b] {
        let installed = request(
            &address,
            "POST",
            "/api/v1/plugins",
            "application/octet-stream",
            &fs::read(package).expect("package"),
        );
        assert_eq!(installed.status, 200, "{}", installed.body);
    }
    wait_component(&sandbox, &address, "appa", "dep-a", "running");
    wait_component(&sandbox, &address, "appb", "dep-a", "running");
    let row_a = component_row(&address, "appa", "dep-a").expect("appa row");
    let row_b = component_row(&address, "appb", "dep-a").expect("appb row");
    assert_eq!(row_a["configFingerprint"], row_b["configFingerprint"]);
    assert_ne!(
        row_a["instanceId"], row_b["instanceId"],
        "isolation=true gives each app its own instance"
    );
    assert_ne!(row_a["pid"], row_b["pid"]);
    let initial_config = row_a["configPath"]
        .as_str()
        .expect("initial config path")
        .to_string();

    let saved = request(
        &address,
        "PUT",
        "/api/v1/apps/appa/components/dep-a/config/form",
        "application/json",
        br#"{"values":{"token":"only-a"}}"#,
    );
    assert_eq!(saved.status, 200, "{:?}", saved.body);
    wait_call_contains(
        &sandbox,
        &address,
        "appa.dep-a.echo",
        json!({"message": "a"}),
        "only-a",
    );
    wait_until_within(
        &sandbox,
        "the unreferenced instance of appa's old config retires",
        Duration::from_secs(10),
        || !Path::new(&initial_config).exists(),
        || format!("{initial_config} still exists"),
    );
    let upgraded_old_config = component_row(&address, "appa", "dep-a")
        .and_then(|row| row["configPath"].as_str().map(str::to_string))
        .expect("appa config path before upgrade");

    // 升级 appa 到依赖 dep-a 2.0.0：自己的配置保留，旧 1.0.0 载荷仍被 appb
    // 引用所以保留，appb 继续运行旧版本不受影响。
    let upgraded = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_a_v2).expect("package"),
    );
    assert_eq!(upgraded.status, 200, "{}", upgraded.body);
    let last_row = RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        "appa switches to dep-a 2.0.0",
        Duration::from_secs(10),
        || {
            let row = component_row(&address, "appa", "dep-a").unwrap_or(Value::Null);
            let ready = row["version"] == "2.0.0" && row["state"] == "running";
            *last_row.borrow_mut() = row;
            ready
        },
        || format!("last row: {}", last_row.borrow()),
    );
    wait_call_contains(
        &sandbox,
        &address,
        "appa.dep-a.echo",
        json!({"message": "v2"}),
        "only-a",
    );
    wait_until_within(
        &sandbox,
        "the old appa component instance retires after upgrade",
        Duration::from_secs(10),
        || !Path::new(&upgraded_old_config).exists(),
        || format!("{upgraded_old_config} still exists"),
    );
    let b_call = call_capability(&address, "appb.dep-a.echo", json!({"message": "b"}));
    assert_eq!(b_call.status, 200, "{:?}", b_call.body);
    assert!(
        b_call.body.to_string().contains("v1-token"),
        "{:?}",
        b_call.body
    );
    let store = sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a");
    assert!(
        store.join("1.0.0").is_dir(),
        "old payload still referenced by appb"
    );
    assert!(
        store.join("2.0.0").is_dir(),
        "new payload installed for appa"
    );

    // 卸载升级后的 appa：2.0.0 无引用者被清掉，1.0.0 仍留给 appb。
    let removed_a = request(
        &address,
        "DELETE",
        "/api/v1/plugins/appa?purge=true",
        "",
        b"",
    );
    assert_eq!(removed_a.status, 200, "{:?}", removed_a.body);
    assert!(store.join("1.0.0").is_dir());
    assert!(!store.join("2.0.0").exists());
    let b_still = wait_call_contains(
        &sandbox,
        &address,
        "appb.dep-a.echo",
        json!({"message": "still"}),
        "v1-token",
    );
    assert_eq!(b_still.status, 200);
    let removed_b = request(
        &address,
        "DELETE",
        "/api/v1/plugins/appb?purge=true",
        "",
        b"",
    );
    assert_eq!(removed_b.status, 200, "{:?}", removed_b.body);
    assert!(!store.exists());
}

#[test]
fn package_path_install_also_resolves_composite_components_and_flows() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "path-token");
    let app_package = fixture.bundle_app(&sandbox, "pathapp", "Path App", "1.0.0", &[&component]);
    sandbox.start_daemon();
    let _address = sandbox.wait_for_http();

    let output = run_plugin(&sandbox, &["install", app_package.to_str().expect("utf8")]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "install: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let address = sandbox.wait_for_http();
    wait_component(&sandbox, &address, "pathapp", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "pathapp.dep-a.echo",
        json!({"message": "path"}),
        "path-token",
    );
    let flows = request(&address, "GET", "/api/v1/flows", "", b"");
    assert!(
        flows.body.to_string().contains("pathapp.greet"),
        "{:?}",
        flows.body
    );
    let removed = request(
        &address,
        "DELETE",
        "/api/v1/plugins/pathapp?purge=true",
        "",
        b"",
    );
    assert_eq!(removed.status, 200, "{:?}", removed.body);
    assert!(component_row(&address, "pathapp", "dep-a").is_none());
}

#[test]
fn a_preinstalled_standalone_component_is_reused_by_a_composite_install() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "shared-token");
    let app_package = fixture.bundle_app(&sandbox, "reuseapp", "Reuse App", "1.0.0", &[&component]);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let standalone = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&component).expect("component"),
    );
    assert_eq!(standalone.status, 200, "{}", standalone.body);
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("app"),
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    wait_component(&sandbox, &address, "reuseapp", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "reuseapp.dep-a.echo",
        json!({"message": "reuse"}),
        "shared-token",
    );
    assert!(
        !sandbox
            .data
            .join("components")
            .join("installs")
            .join("dep-a")
            .exists(),
        "an already-installed identical identity is reused instead of copied into the shared store"
    );
    assert!(service_row(&address, "dep-a").is_some());
    let started = request(&address, "POST", "/api/v1/services/dep-a/start", "", b"");
    assert_eq!(started.status, 200, "{:?}", started.body);
    wait_call_contains(
        &sandbox,
        &address,
        "dep-a.echo",
        json!({"message": "top"}),
        "shared-token",
    );
    let removed = request(
        &address,
        "DELETE",
        "/api/v1/plugins/reuseapp?purge=true",
        "",
        b"",
    );
    assert_eq!(removed.status, 200, "{:?}", removed.body);
    assert!(service_row(&address, "dep-a").is_some());
}

#[test]
fn a_failed_upgrade_hook_rolls_back_flows_and_component_payloads() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component_v1 = fixture.bundle_component(&sandbox, "dep-a", "v1-token");
    let component_v2 =
        fixture.bundle_component_full(&sandbox, "dep-a", "2.0.0", "v2-token", true, true);
    let app_v1 = fixture.bundle_app(
        &sandbox,
        "rollbackapp",
        "Rollback App",
        "1.0.0",
        &[&component_v1],
    );
    let app_v2 = fixture.bundle_app_options(
        &sandbox,
        "rollbackapp",
        "Rollback App",
        "2.0.0",
        &[&component_v2],
        "greet",
        "2.0.0",
        true,
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_v1).expect("v1 package"),
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    wait_component(&sandbox, &address, "rollbackapp", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "rollbackapp.dep-a.echo",
        json!({"message": "v1"}),
        "v1-token",
    );
    let flow_file = sandbox.data.join("flows").join("rollbackapp.greet.json");
    let flow_before = fs::read(&flow_file).expect("v1 flow");
    let flow_config = sandbox
        .data
        .join("flows")
        .join("rollbackapp.greet.config.json");
    assert!(flow_config.is_file());

    let failed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_v2).expect("v2 package"),
    );
    assert_ne!(
        failed.status, 200,
        "failing hook must fail the upgrade: {:?}",
        failed.body
    );
    let app_row = service_row(&address, "rollbackapp").expect("app row");
    assert_eq!(app_row["version"], "1.0.0");
    wait_call_contains(
        &sandbox,
        &address,
        "rollbackapp.dep-a.echo",
        json!({"message": "still"}),
        "v1-token",
    );
    assert_eq!(fs::read(&flow_file).expect("restored flow"), flow_before);
    assert!(flow_config.is_file());
    let store = sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a");
    assert!(store.join("1.0.0").is_dir());
    assert!(
        !store.join("2.0.0").exists(),
        "failed upgrade must not leave the new payload"
    );
    assert!(!sandbox
        .data
        .join("plugins")
        .join("rollbackapp")
        .join("2.0.0")
        .exists());
}

#[test]
fn a_conflicting_app_flow_rolls_back_payloads_and_leaves_no_partial_install() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "template-token");
    let app_package = fixture.bundle_app(&sandbox, "demoapp", "Demo App", "1.0.0", &[&component]);
    let flow_dir = sandbox.data.join("flows");
    fs::create_dir_all(&flow_dir).expect("flows dir");
    let conflicting = flow_dir.join("demoapp.greet.json");
    let original = br#"{"ir":"flow/2.0","id":"demoapp.greet","version":"1.0.0","contract":{},"interface":{},"graph":{"nodes":[{"id":"t","kind":"task","uses":"echo@1"}],"edges":[]}}"#;
    fs::write(&conflicting, original).expect("conflicting flow");

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let refused = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("package"),
    );
    assert_ne!(refused.status, 200, "{:?}", refused.body);
    let message = refused.body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("already exists"), "{message}");
    assert_eq!(
        fs::read(&conflicting).expect("original flow"),
        original,
        "the conflicting flow is untouched"
    );
    assert!(
        !sandbox.data.join("plugins").join("demoapp").exists(),
        "no partially installed app directory"
    );
    assert!(
        !sandbox
            .data
            .join("components")
            .join("installs")
            .join("dep-a")
            .exists(),
        "newly installed component payload is rolled back"
    );
}
