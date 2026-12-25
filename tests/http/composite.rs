//! #955 复合应用包的完整安装/卸载、配置 tabs、应用 flow 与引用计数回归。
#![cfg(feature = "http")]

use super::support::target;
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
  [System.IO.File]::AppendAllText((Join-Path $env:SVCD_TEMP_DIR 'component-called.txt'), 'called' + [Environment]::NewLine)
  if ($arg -eq 'always-fail') {
    [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $id + ',"error":{"code":-32000,"message":"boom"}}')
    [Console]::Out.Flush()
    continue
  }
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
  printf 'called\n' >> "$SVCD_TEMP_DIR/component-called.txt"
  if [ "$arg" = "always-fail" ]; then
    printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"boom"}}\n' "$id"
    continue
  fi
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
        let out = sandbox.root.join(format!("{id}-{version}.spk"));
        self.bundle_component_signed(
            sandbox,
            id,
            version,
            token,
            with_schema,
            with_ui,
            Some(&self.key_path),
            &out,
        )
    }

    fn bundle_component_unsigned(
        &self,
        sandbox: &Sandbox,
        id: &str,
        version: &str,
        token: &str,
        with_schema: bool,
        with_ui: bool,
    ) -> PathBuf {
        let out = sandbox.root.join(format!("{id}-{version}-unsigned.spk"));
        self.bundle_component_signed(
            sandbox,
            id,
            version,
            token,
            with_schema,
            with_ui,
            None,
            &out,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn bundle_component_signed(
        &self,
        sandbox: &Sandbox,
        id: &str,
        version: &str,
        token: &str,
        with_schema: bool,
        with_ui: bool,
        key_path: Option<&Path>,
        out: &Path,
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
                {"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "write"}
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
        let mut args = vec![
            "bundle",
            dir.to_str().expect("dir"),
            "-o",
            out.to_str().expect("out"),
        ];
        if let Some(key_path) = key_path {
            args.extend(["--key", key_path.to_str().expect("key"), "--key-id", "test"]);
        } else {
            args.push("--unsigned");
        }
        let output = run_plugin(sandbox, &args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "bundle {id}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        out.to_path_buf()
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

    fn bundle_app_thin(
        &self,
        sandbox: &Sandbox,
        app: &str,
        app_name: &str,
        version: &str,
        components: &[&Path],
    ) -> PathBuf {
        self.bundle_app_full(
            sandbox, app, app_name, version, components, "greet", "1.0.0", false, false,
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
        self.bundle_app_full(
            sandbox,
            app,
            app_name,
            version,
            components,
            flow_name,
            flow_version,
            fail_hook,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn bundle_app_full(
        &self,
        sandbox: &Sandbox,
        app: &str,
        app_name: &str,
        version: &str,
        components: &[&Path],
        flow_name: &str,
        flow_version: &str,
        fail_hook: bool,
        fat: bool,
    ) -> PathBuf {
        self.bundle_app_full_with_call(
            sandbox,
            app,
            app_name,
            version,
            components,
            flow_name,
            flow_version,
            fail_hook,
            fat,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn bundle_app_full_with_call(
        &self,
        sandbox: &Sandbox,
        app: &str,
        app_name: &str,
        version: &str,
        components: &[&Path],
        flow_name: &str,
        flow_version: &str,
        fail_hook: bool,
        fat: bool,
        post_install_call: Option<(&str, Value)>,
    ) -> PathBuf {
        let dir = sandbox.root.join(format!("app-{app}-{version}"));
        let mut manifest = json!({
            "id": app,
            "name": app_name,
            "version": version,
            "desc": "fixture app",
            "ui": {"type": "web", "entry": "index.html"}
        });
        if fail_hook || post_install_call.is_some() {
            let mut hooks = serde_json::Map::new();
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
                hooks.insert("postInstall".into(), json!(hook_path));
            }
            if let Some((call, arguments)) = post_install_call {
                hooks.insert(
                    "postInstall".into(),
                    json!([{"call": call, "arguments": arguments}]),
                );
            }
            manifest["hooks"] = Value::Object(hooks);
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
        let out = sandbox.root.join(format!(
            "{app}-{version}-{}.spk",
            if fat { "fat" } else { "thin" }
        ));
        let mut args = vec![
            "bundle",
            dir.to_str().expect("dir"),
            "--key",
            self.key_path.to_str().expect("key"),
            "--key-id",
            "test",
            "-o",
            out.to_str().expect("out"),
        ];
        if fat {
            args.insert(6, "--fat");
        }
        let output = run_plugin(sandbox, &args);
        assert_eq!(
            output.status.code(),
            Some(0),
            "bundle {app}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        out
    }

    /// 应用 flow 带一个 human 节点：启动后停在 paused，供卸载/升级时验证
    /// 未结束的 run 也被一起清掉。
    fn bundle_app_with_human_flow(
        &self,
        sandbox: &Sandbox,
        app: &str,
        app_name: &str,
        version: &str,
        components: &[&Path],
        flow_name: &str,
    ) -> PathBuf {
        self.bundle_app_full(
            sandbox, app, app_name, version, components, flow_name, "1.0.0", false, true,
        );
        let dir = sandbox.root.join(format!("app-{app}-{version}"));
        let flow = json!({
            "ir": "flow/2.0",
            "id": flow_name,
            "version": "1.0.0",
            "meta": {"title": "Greeting", "desc": "fixture human app flow"},
            "contract": {"input": {"type": "object"}, "output": {"type": "object"}},
            "interface": {},
            "bindings": {},
            "graph": {
                "nodes": [{
                    "id": "ask",
                    "kind": "human",
                    "form": {"schema": {
                        "type": "object",
                        "required": ["ok"],
                        "additionalProperties": false,
                        "properties": {"ok": {"type": "boolean"}}
                    }}
                }],
                "edges": []
            }
        });
        write_package_file(
            &dir.join(format!("flows/{flow_name}.flow.json")),
            &serde_json::to_vec_pretty(&flow).expect("flow"),
        );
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

    fn install_store(&self, sandbox: &Sandbox, address: &str) {
        let feed = sandbox.root.join("store-feed");
        let log = sandbox.root.join("store-downloads.log");
        fs::create_dir_all(&feed).expect("store feed");
        let (name, agent, interpreter) = store_agent(&feed, &log);
        let exec = format!("payload/bin/{name}");
        let files = vec![(exec.clone(), agent, 0o755)];
        let manifest = json!({
            "schema": 1,
            "id": "store",
            "name": "store",
            "version": "1.0.0",
            "desc": "thin component feed fixture",
            "platform": target(),
            "protocol": 2,
            "exec": {"path": exec, "args": [], "ready": "notify"},
            "interpreter": interpreter,
            "capabilities": [
                {"name": "download", "desc": "", "inputSchema": {"type": "object"}},
                {"name": "download_status", "desc": "", "inputSchema": {"type": "object"}},
                {"name": "download_cancel", "desc": "", "inputSchema": {"type": "object"}}
            ]
        });
        let key = SigningKey::from_bytes(&[58u8; 32]);
        let package = signed_package(&key, manifest, &files);
        let installed = request(
            address,
            "POST",
            "/api/v1/plugins",
            "application/octet-stream",
            &package,
        );
        assert_eq!(installed.status, 200, "{:?}", installed.body);
    }
}

fn store_agent(feed: &Path, log: &Path) -> (&'static str, Vec<u8>, Value) {
    let delay = feed
        .parent()
        .map(|root| root.join("store-delay-ms"))
        .unwrap_or_else(|| PathBuf::from("store-delay-ms"));
    if cfg!(windows) {
        let script = r#"$ErrorActionPreference = 'Stop'
$in = [Console]::OpenStandardInput()
$out = [Console]::OpenStandardOutput()
$incoming = Join-Path $env:SVCD_TEMP_DIR 'incoming'
[IO.Directory]::CreateDirectory($incoming) | Out-Null
$feed = '<FEED>'
$log = '<LOG>'
$delay = '<DELAY>'
$current = $null
$currentJob = '{"phase":"error","message":"no download"}'
$len = [byte[]]::new(4)
while ($true) {
  $got = 0
  while ($got -lt 4) {
    $r = $in.Read($len, $got, 4 - $got)
    if ($r -le 0) { exit 0 }
    $got += $r
  }
  $n = ([uint32]$len[0] -shl 24) -bor ([uint32]$len[1] -shl 16) -bor ([uint32]$len[2] -shl 8) -bor [uint32]$len[3]
  $body = New-Object byte[] $n
  $got = 0
  while ($got -lt $n) {
    $r = $in.Read($body, $got, $n - $got)
    if ($r -le 0) { exit 0 }
    $got += $r
  }
  $text = [Text.Encoding]::UTF8.GetString($body)
  $msg = $text | ConvertFrom-Json
  $id = 1
  if ($null -ne $msg.id) { $id = $msg.id }
  $tool = ''
  if ($msg.params -and $msg.params.name) { $tool = ('' + $msg.params.name).Split('.')[-1] }
  $args = $null
  if ($msg.params -and $msg.params.arguments) { $args = $msg.params.arguments }
  $result = '{"content":[{"type":"text","text":"ok"}],"isError":false}'
  if ($tool -eq 'download') {
    [IO.File]::AppendAllText($log, ($args | ConvertTo-Json -Compress -Depth 8) + "`n")
    $name = '' + $args.name
    $version = '' + $args.version
    $source = Join-Path $feed ($name + '-' + $version + '.spk')
    if (-not (Test-Path -LiteralPath $source)) {
      $message = 'package ' + $name + ' ' + $version + ' for ' + ('' + $args.platform) + ' not found'
      $result = '{"content":[{"type":"text","text":"' + $message + '"}],"isError":true}'
    } else {
      if (Test-Path -LiteralPath $delay) {
        $ms = [int](([IO.File]::ReadAllText($delay)).Trim())
        if ($ms -gt 0) { Start-Sleep -Milliseconds $ms }
      }
      $dest = Join-Path $incoming ($name + '-' + $version + '.spk')
      Copy-Item -LiteralPath $source -Destination $dest -Force
      $path = $dest.Replace('\', '/')
      $size = (Get-Item -LiteralPath $dest).Length
      $current = $path
      $currentJob = '{"phase":"ready","downloaded":' + $size + ',"total":' + $size + ',"message":"ready","done":true,"ok":true,"path":"' + $path + '"}'
      $payload = '{"job":' + $currentJob + ',"path":"' + $path + '"}'
      $escaped = $payload.Replace('"', '\"')
      $result = '{"content":[{"type":"text","text":"' + $escaped + '"}],"isError":false}'
    }
  } elseif ($tool -eq 'download_status') {
    $payload = '{"job":' + $currentJob + '}'
    if ($null -ne $current) { $payload = '{"job":' + $currentJob + ',"path":"' + $current + '"}' }
    $escaped = $payload.Replace('"', '\"')
    $result = '{"content":[{"type":"text","text":"' + $escaped + '"}],"isError":false}'
  } elseif ($tool -eq 'download_cancel') {
    $current = $null
    $currentJob = '{"phase":"error","message":"cancelled"}'
    $result = '{"ok":true}'
  }
  $reply = [Text.Encoding]::UTF8.GetBytes('{"jsonrpc":"2.0","id":' + $id + ',"result":' + $result + '}')
  $head = [byte[]]@((($reply.Length -shr 24) -band 255), (($reply.Length -shr 16) -band 255), (($reply.Length -shr 8) -band 255), ($reply.Length -band 255))
  $out.Write($head, 0, 4)
  $out.Write($reply, 0, $reply.Length)
  $out.Flush()
}
"#;
        let script = script
            .replace("<FEED>", &feed.display().to_string().replace('\\', "/"))
            .replace("<LOG>", &log.display().to_string().replace('\\', "/"))
            .replace("<DELAY>", &delay.display().to_string().replace('\\', "/"));
        (
            "agent.ps1",
            script.into_bytes(),
            json!({"name": "powershell", "args": ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]}),
        )
    } else {
        let script = r#"#!/usr/bin/env python3
import json, os, shutil, struct, sys, time

FEED = '<FEED>'
LOG = '<LOG>'
DELAY = '<DELAY>'

def main():
    state = {"path": None, "job": {"phase": "error", "message": "no download"}}
    incoming = os.path.join(os.environ["SVCD_TEMP_DIR"], "incoming")
    os.makedirs(incoming, exist_ok=True)
    inp, out = sys.stdin.buffer, sys.stdout.buffer
    while True:
        head = inp.read(4)
        if len(head) < 4:
            break
        size = struct.unpack(">I", head)[0]
        body = inp.read(size)
        if len(body) < size:
            break
        try:
            message = json.loads(body)
        except ValueError:
            continue
        params = message.get("params") or {}
        tool = (params.get("name") or "").rsplit(".", 1)[-1]
        args = params.get("arguments") or {}
        result = {"content": [{"type": "text", "text": "ok"}], "isError": False}
        if tool == "download":
            with open(LOG, "a", encoding="utf-8") as log:
                log.write(json.dumps(args, sort_keys=True) + "\n")
            name = str(args.get("name", ""))
            version = str(args.get("version", ""))
            source = os.path.join(FEED, f"{name}-{version}.spk")
            if not os.path.isfile(source):
                result = {
                    "content": [{
                        "type": "text",
                        "text": f"package {name} {version} for {args.get('platform', '')} not found",
                    }],
                    "isError": True,
                }
            else:
                if os.path.isfile(DELAY):
                    delay = int(open(DELAY, encoding="utf-8").read().strip())
                    if delay > 0:
                        time.sleep(delay / 1000.0)
                dest = os.path.join(incoming, f"{name}-{version}.spk")
                shutil.copyfile(source, dest)
                size = os.path.getsize(dest)
                state["path"] = dest
                state["job"] = {
                    "phase": "ready", "downloaded": size, "total": size,
                    "message": "ready", "done": True, "ok": True, "path": dest,
                }
                payload = {"job": state["job"], "path": dest}
                result = {
                    "content": [{"type": "text", "text": json.dumps(payload)}],
                    "isError": False,
                }
        elif tool == "download_status":
            payload = {"job": state["job"]}
            if state["path"]:
                payload["path"] = state["path"]
            result = {
                "content": [{"type": "text", "text": json.dumps(payload)}],
                "isError": False,
            }
        elif tool == "download_cancel":
            state["path"] = None
            state["job"] = {"phase": "error", "message": "cancelled"}
            result = {"ok": True}
        reply = json.dumps({"jsonrpc": "2.0", "id": message.get("id", 1), "result": result}).encode()
        out.write(struct.pack(">I", len(reply)))
        out.write(reply)
        out.flush()

main()
"#;
        let script = script
            .replace("<FEED>", &feed.display().to_string())
            .replace("<LOG>", &log.display().to_string())
            .replace("<DELAY>", &delay.display().to_string());
        (
            "agent.py",
            script.into_bytes(),
            json!({"name": "python3", "version": ">=3.8"}),
        )
    }
}

fn feed_component(sandbox: &Sandbox, id: &str, version: &str, package: &Path) -> PathBuf {
    let feed = sandbox.root.join("store-feed");
    fs::create_dir_all(&feed).expect("store feed");
    let target = feed.join(format!("{id}-{version}.spk"));
    fs::copy(package, &target).expect("feed component");
    target
}

fn store_downloads(sandbox: &Sandbox) -> Vec<Value> {
    let log = sandbox.root.join("store-downloads.log");
    fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("download request json"))
        .collect()
}

fn no_temp_spk(sandbox: &Sandbox) -> bool {
    fn walk(dir: &Path) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return true;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if !walk(&path) {
                    return false;
                }
            } else if path.extension().is_some_and(|extension| extension == "spk") {
                return false;
            }
        }
        true
    }
    walk(&sandbox.data.join("temp"))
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
fn composite_app_flow_accepts_component_contract_major_independent_of_app_version() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "version-token");
    // The app version's major (0) differs from the component's (1); the flow's
    // `uses: dep-a.echo@1` must be checked against the component contract, not
    // the aggregate app service version.
    let app_package = fixture.bundle_app(
        &sandbox,
        "versionapp",
        "Version App",
        "0.1.0",
        &[&component],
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
    wait_component(&sandbox, &address, "versionapp", "dep-a", "running");

    let run = wait_flow_run(&sandbox, &address, "versionapp.greet");
    assert_eq!(run["status"], "succeeded", "{run:?}");
    assert!(run.to_string().contains("version-token"), "{run}");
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

/// 卸载应用时它自带的 flow 也走「删除 flow」的清理：未结束的 run 先取消再
/// 清掉，定义、journal、快照一起删除；清不掉的运行数据会阻止卸载。
#[test]
fn uninstalling_an_app_clears_its_unfinished_flow_runs() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "token");
    let app_package = fixture.bundle_app_with_human_flow(
        &sandbox,
        "pauseapp",
        "Pause App",
        "1.0.0",
        &[&component],
        "greet",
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

    let started = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &serde_json::to_vec(&json!({"flow": "pauseapp.greet"})).expect("run body"),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let last = RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        &format!("flow pauseapp.greet run {run} never paused"),
        Duration::from_secs(10),
        || {
            let view = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
            *last.borrow_mut() = view.body.clone();
            view.status == 200 && view.body["status"] == "paused"
        },
        || format!("last run: {}", last.borrow()),
    );

    let removed = request(
        &address,
        "DELETE",
        "/api/v1/plugins/pauseapp?purge=true",
        "",
        b"",
    );
    assert_eq!(removed.status, 200, "{:?}", removed.body);
    assert_eq!(
        request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").status,
        404,
        "卸载应用后未结束 run 的记录也应删除"
    );
    let runs_dir = sandbox.data.join("run").join("flow");
    assert!(
        !runs_dir.join(format!("{run}.journal.meta")).exists(),
        "未结束 run 的 journal 应删除"
    );
    assert!(
        !sandbox
            .data
            .join("flows")
            .join("pauseapp.greet.json")
            .exists(),
        "应用的 flow 定义应删除"
    );
}

/// 升级后不再声明的应用 flow 也走同一套删除逻辑：旧 flow 的未结束 run 先
/// 取消再删，旧定义与运行数据一起清掉，新 flow 正常装进来。
#[test]
fn upgrading_an_app_clears_runs_of_flows_it_no_longer_declares() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "token");
    let old_package = fixture.bundle_app_with_human_flow(
        &sandbox,
        "staleapp",
        "Stale App",
        "1.0.0",
        &[&component],
        "old",
    );
    let new_package = fixture.bundle_app_options(
        &sandbox,
        "staleapp",
        "Stale App",
        "2.0.0",
        &[&component],
        "new",
        "1.0.0",
        false,
    );

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&old_package).expect("read old package"),
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    let started = request(
        &address,
        "POST",
        "/api/v1/runs",
        "application/json",
        &serde_json::to_vec(&json!({"flow": "staleapp.old"})).expect("run body"),
    );
    assert_eq!(started.status, 202, "{}", started.body);
    let run = started.body["run_id"].as_str().expect("run_id").to_string();
    let last = RefCell::new(Value::Null);
    wait_until_within(
        &sandbox,
        &format!("flow staleapp.old run {run} never paused"),
        Duration::from_secs(10),
        || {
            let view = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"");
            *last.borrow_mut() = view.body.clone();
            view.status == 200 && view.body["status"] == "paused"
        },
        || format!("last run: {}", last.borrow()),
    );

    let upgraded = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&new_package).expect("read new package"),
    );
    assert_eq!(upgraded.status, 200, "{}", upgraded.body);
    assert_eq!(
        request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").status,
        404,
        "旧 flow 的未结束 run 应随升级清掉"
    );
    let flows = request(&address, "GET", "/api/v1/flows", "", b"");
    assert!(
        !flows.body.to_string().contains("staleapp.old"),
        "{:?}",
        flows.body
    );
    assert!(
        flows.body.to_string().contains("staleapp.new"),
        "{:?}",
        flows.body
    );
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
fn a_composite_install_runs_post_install_component_call_and_rolls_back_on_failure() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "call-token");
    let ok_app = fixture.bundle_app_full_with_call(
        &sandbox,
        "callapp",
        "Call App",
        "1.0.0",
        &[&component],
        "greet",
        "1.0.0",
        false,
        true,
        Some(("dep-a.echo", json!({"message": "init"}))),
    );
    let fail_app = fixture.bundle_app_full_with_call(
        &sandbox,
        "failapp",
        "Fail App",
        "1.0.0",
        &[&component],
        "greet",
        "1.0.0",
        false,
        true,
        Some(("dep-a.echo", json!({"message": "always-fail"}))),
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    // Path installs use the asynchronous worker bridge; HTTP uploads use the
    // in-loop synchronous runtime. Cover the worker path for the success case.
    let installed = run_plugin(&sandbox, &["install", ok_app.to_str().expect("ok app")]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "install: {}{}",
        String::from_utf8_lossy(&installed.stdout),
        String::from_utf8_lossy(&installed.stderr)
    );
    assert!(
        sandbox.data.join("temp").join("component-called.txt").is_file(),
        "the post-install call must reach the composite component"
    );

    let failed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&fail_app).expect("failing app package"),
    );
    assert_ne!(
        failed.status, 200,
        "a failing post-install component call must fail the install: {:?}",
        failed.body
    );
    let failed_plugin = sandbox.data.join("plugins").join("failapp");
    assert!(
        !failed_plugin.join("current").exists() && !failed_plugin.join("1.0.0").exists(),
        "the failed composite install must roll back its files and pointer"
    );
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

#[test]
fn a_thin_composite_package_downloads_components_from_store() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "thin-token");
    let dep_b = fixture.bundle_component_full(&sandbox, "dep-b", "1.0.0", "", false, false);
    let app_package = fixture.bundle_app_thin(
        &sandbox,
        "thinapp",
        "Thin App",
        "1.0.0",
        &[&component, &dep_b],
    );
    feed_component(&sandbox, "dep-a", "1.0.0", &component);
    feed_component(&sandbox, "dep-b", "1.0.0", &dep_b);

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("thin app"),
    );
    assert_eq!(installed.status, 200, "{:?}", installed.body);
    assert!(service_row(&address, "thinapp").is_some());
    assert!(service_row(&address, "dep-a").is_none());
    wait_component(&sandbox, &address, "thinapp", "dep-a", "running");
    wait_component(&sandbox, &address, "thinapp", "dep-b", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "thinapp.dep-a.echo",
        json!({"message": "thin"}),
        "thin-token",
    );
    assert!(sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .join("1.0.0")
        .is_dir());
    assert!(sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-b")
        .join("1.0.0")
        .is_dir());
    let downloads = store_downloads(&sandbox);
    assert_eq!(
        downloads.len(),
        2,
        "each missing component is downloaded once: {downloads:?}"
    );
    let dep_a = downloads
        .iter()
        .find(|request| request["name"] == "dep-a")
        .expect("dep-a download request");
    assert_eq!(dep_a["kind"], "plugin");
    assert_eq!(dep_a["version"], "1.0.0");
    assert_eq!(dep_a["platform"], target());
    assert_eq!(dep_a["device"], "");
    assert!(sandbox
        .data
        .join("flows")
        .join("thinapp.greet.json")
        .is_file());
    let flows = request(&address, "GET", "/api/v1/flows", "", b"");
    assert_eq!(flows.status, 200, "{:?}", flows.body);
    let flow = flows
        .body
        .as_array()
        .and_then(|rows| rows.iter().find(|row| row["id"] == "thinapp.greet"))
        .cloned()
        .expect("thin app flow");
    assert_eq!(flow["readOnly"], true);
    let form = request(
        &address,
        "GET",
        "/api/v1/apps/thinapp/components/dep-a/config/form",
        "",
        b"",
    );
    assert_eq!(form.status, 200, "{:?}", form.body);
    assert_eq!(form.body["available"], true);
}

#[test]
fn thin_package_cli_install_downloads_components_through_the_worker() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "cli-token");
    let app_package =
        fixture.bundle_app_thin(&sandbox, "cliapp", "CLI App", "1.0.0", &[&component]);
    feed_component(&sandbox, "dep-a", "1.0.0", &component);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);

    let output = run_plugin(&sandbox, &["install", app_package.to_str().expect("utf8")]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "install: {}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let address = sandbox.wait_for_http();
    wait_component(&sandbox, &address, "cliapp", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "cliapp.dep-a.echo",
        json!({"message": "cli"}),
        "cli-token",
    );
    assert_eq!(store_downloads(&sandbox).len(), 1);
}

#[test]
fn thin_install_fails_atomically_and_lists_missing_components() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "present-token");
    let dep_b = fixture.bundle_component_full(&sandbox, "dep-b", "1.0.0", "", false, false);
    let app_package = fixture.bundle_app_thin(
        &sandbox,
        "missingapp",
        "Missing App",
        "1.0.0",
        &[&component, &dep_b],
    );
    feed_component(&sandbox, "dep-a", "1.0.0", &component);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);

    let refused = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("app"),
    );
    assert_ne!(refused.status, 200, "{:?}", refused.body);
    let message = refused.body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("dep-b"), "{message}");
    assert!(message.contains("not found"), "{message}");
    assert!(service_row(&address, "missingapp").is_none());
    assert!(!sandbox.data.join("plugins").join("missingapp").exists());
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .exists());
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-b")
        .exists());
    assert!(!sandbox
        .data
        .join("flows")
        .join("missingapp.greet.json")
        .exists());
    assert!(no_temp_spk(&sandbox));
}

#[test]
fn thin_offline_install_does_not_fall_back_to_a_local_same_name_plugin() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let local = fixture.bundle_component(&sandbox, "dep-a", "local-token");
    let local_path = sandbox.root.join("local-dep-a.spk");
    fs::copy(&local, &local_path).expect("copy local");
    let store_component = fixture.bundle_component(&sandbox, "dep-a", "store-token");
    let app_package = fixture.bundle_app_thin(
        &sandbox,
        "localfallback",
        "Local Fallback",
        "1.0.0",
        &[&store_component],
    );
    feed_component(&sandbox, "dep-a", "1.0.0", &store_component);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let installed_local = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&local_path).expect("local package"),
    );
    assert_eq!(installed_local.status, 200, "{:?}", installed_local.body);
    let refused = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("app"),
    );
    assert_ne!(refused.status, 200, "{:?}", refused.body);
    let message = refused.body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("dep-a"), "{message}");
    assert!(message.contains("store"), "{message}");
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .exists());
    assert!(!sandbox
        .data
        .join("flows")
        .join("localfallback.greet.json")
        .exists());
    assert!(service_row(&address, "dep-a").is_some());

    fixture.install_store(&sandbox, &address);
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("app"),
    );
    assert_eq!(installed.status, 200, "{:?}", installed.body);
    wait_component(&sandbox, &address, "localfallback", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "localfallback.dep-a.echo",
        json!({"message": "from-store"}),
        "store-token",
    );
    assert_eq!(store_downloads(&sandbox).len(), 1);
    let started = request(&address, "POST", "/api/v1/services/dep-a/start", "", b"");
    assert_eq!(started.status, 200, "{:?}", started.body);
    wait_call_contains(
        &sandbox,
        &address,
        "dep-a.echo",
        json!({"message": "local"}),
        "local-token",
    );
}

#[test]
fn thin_install_rejects_hash_mismatch_without_partial_state() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let good = fixture.bundle_component(&sandbox, "dep-a", "good-token");
    let app_package = fixture.bundle_app_thin(&sandbox, "hashapp", "Hash App", "1.0.0", &[&good]);
    let bad = fixture.bundle_component(&sandbox, "dep-a", "bad-token");
    feed_component(&sandbox, "dep-a", "1.0.0", &bad);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);

    let refused = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("app"),
    );
    assert_ne!(refused.status, 200, "{:?}", refused.body);
    let message = refused.body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("dep-a"), "{message}");
    assert!(message.contains("sha256 mismatch"), "{message}");
    assert!(service_row(&address, "hashapp").is_none());
    assert!(!sandbox.data.join("plugins").join("hashapp").exists());
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .exists());
    assert!(no_temp_spk(&sandbox));
}

#[test]
fn thin_install_rejects_an_untrusted_component_signature() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let alt = SigningKey::from_bytes(&[77u8; 32]);
    let alt_key = sandbox.root.join("alt.key");
    fs::write(&alt_key, pem_from_private(&alt.to_bytes())).expect("alt key");
    let component_out = sandbox.root.join("alt-dep-a.spk");
    let component = fixture.bundle_component_signed(
        &sandbox,
        "dep-a",
        "1.0.0",
        "alt-token",
        true,
        true,
        Some(&alt_key),
        &component_out,
    );
    let app_package =
        fixture.bundle_app_thin(&sandbox, "trustapp", "Trust App", "1.0.0", &[&component]);
    feed_component(&sandbox, "dep-a", "1.0.0", &component);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);

    let refused = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("app"),
    );
    assert_ne!(refused.status, 200, "{:?}", refused.body);
    let message = refused.body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("dep-a"), "{message}");
    assert!(
        message.contains("signature") || message.contains("trust") || message.contains("key"),
        "{message}"
    );
    assert!(service_row(&address, "trustapp").is_none());
    assert!(!sandbox.data.join("plugins").join("trustapp").exists());
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .exists());
    assert!(no_temp_spk(&sandbox));
}

#[test]
fn thin_install_reuses_a_preinstalled_standalone_component_identity() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "shared-token");
    let app_package = fixture.bundle_app_thin(
        &sandbox,
        "standaloneapp",
        "Standalone App",
        "1.0.0",
        &[&component],
    );
    feed_component(&sandbox, "dep-a", "1.0.0", &component);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);

    let standalone = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&component).expect("component"),
    );
    assert_eq!(standalone.status, 200, "{:?}", standalone.body);
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("app"),
    );
    assert_eq!(installed.status, 200, "{:?}", installed.body);
    wait_component(&sandbox, &address, "standaloneapp", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "standaloneapp.dep-a.echo",
        json!({"message": "standalone"}),
        "shared-token",
    );
    assert!(
        store_downloads(&sandbox).is_empty(),
        "the already-installed identity is reused without a download"
    );
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .exists());
    assert!(service_row(&address, "dep-a").is_some());
}

#[test]
fn thin_install_downloads_a_shared_component_once_for_two_apps() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "shared-token");
    let app_a = fixture.bundle_app_thin(&sandbox, "appa", "App A", "1.0.0", &[&component]);
    let app_b = fixture.bundle_app_thin(&sandbox, "appb", "App B", "1.0.0", &[&component]);
    feed_component(&sandbox, "dep-a", "1.0.0", &component);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);

    for package in [&app_a, &app_b] {
        let installed = request(
            &address,
            "POST",
            "/api/v1/plugins",
            "application/octet-stream",
            &fs::read(package).expect("app"),
        );
        assert_eq!(installed.status, 200, "{:?}", installed.body);
    }
    wait_component(&sandbox, &address, "appa", "dep-a", "running");
    wait_component(&sandbox, &address, "appb", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "appa.dep-a.echo",
        json!({"message": "a"}),
        "shared-token",
    );
    wait_call_contains(
        &sandbox,
        &address,
        "appb.dep-a.echo",
        json!({"message": "b"}),
        "shared-token",
    );
    assert_eq!(store_downloads(&sandbox).len(), 1);
    let row_a = component_row(&address, "appa", "dep-a").expect("appa row");
    let row_b = component_row(&address, "appb", "dep-a").expect("appb row");
    assert_eq!(row_a["instanceId"], row_b["instanceId"]);
    let store = sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a");
    assert!(store.join("1.0.0").is_dir());

    let removed_a = request(&address, "DELETE", "/api/v1/plugins/appa", "", b"");
    assert_eq!(removed_a.status, 200, "{:?}", removed_a.body);
    assert!(store.join("1.0.0").is_dir());
    let removed_b = request(
        &address,
        "DELETE",
        "/api/v1/plugins/appb?purge=true",
        "",
        b"",
    );
    assert_eq!(removed_b.status, 200, "{:?}", removed_b.body);
    assert!(
        !store.exists(),
        "the unreferenced downloaded payload is removed after the last app"
    );
}

#[test]
fn thin_upgrade_downloads_the_new_lock_and_keeps_referenced_old_payload() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component_v1 = fixture.bundle_component(&sandbox, "dep-a", "v1-token");
    let app_v1 = fixture.bundle_app_thin(&sandbox, "appa", "App A", "1.0.0", &[&component_v1]);
    let app_b = fixture.bundle_app_thin(&sandbox, "appb", "App B", "1.0.0", &[&component_v1]);
    let component_v2 =
        fixture.bundle_component_full(&sandbox, "dep-a", "2.0.0", "v2-token", true, true);
    let app_v2 = fixture.bundle_app_thin(&sandbox, "appa", "App A", "2.0.0", &[&component_v2]);
    feed_component(&sandbox, "dep-a", "1.0.0", &component_v1);
    feed_component(&sandbox, "dep-a", "2.0.0", &component_v2);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);
    for package in [&app_v1, &app_b] {
        let installed = request(
            &address,
            "POST",
            "/api/v1/plugins",
            "application/octet-stream",
            &fs::read(package).expect("app"),
        );
        assert_eq!(installed.status, 200, "{:?}", installed.body);
    }
    wait_component(&sandbox, &address, "appa", "dep-a", "running");
    wait_component(&sandbox, &address, "appb", "dep-a", "running");
    assert_eq!(store_downloads(&sandbox).len(), 1);

    let upgraded = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_v2).expect("app v2"),
    );
    assert_eq!(upgraded.status, 200, "{:?}", upgraded.body);
    wait_call_contains(
        &sandbox,
        &address,
        "appa.dep-a.echo",
        json!({"message": "v2"}),
        "v2-token",
    );
    wait_call_contains(
        &sandbox,
        &address,
        "appb.dep-a.echo",
        json!({"message": "v1"}),
        "v1-token",
    );
    assert_eq!(store_downloads(&sandbox).len(), 2);
    let store = sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a");
    assert!(store.join("1.0.0").is_dir());
    assert!(store.join("2.0.0").is_dir());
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
fn allow_insecure_install_relaxes_only_the_component_signature() {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with("allow_insecure_install = true\n");
    let fixture = BundleFixture::new(&sandbox);
    let unsigned =
        fixture.bundle_component_unsigned(&sandbox, "dep-a", "1.0.0", "unsigned-token", true, true);
    let app_package = fixture.bundle_app_thin(
        &sandbox,
        "insecureapp",
        "Insecure App",
        "1.0.0",
        &[&unsigned],
    );
    feed_component(&sandbox, "dep-a", "1.0.0", &unsigned);
    let good_v2 =
        fixture.bundle_component_unsigned(&sandbox, "dep-a", "2.0.0", "unsigned-v2", true, true);
    let bad_app = fixture.bundle_app_thin(
        &sandbox,
        "insecurebad",
        "Insecure Bad",
        "1.0.0",
        &[&good_v2],
    );
    let other_v2 =
        fixture.bundle_component_unsigned(&sandbox, "dep-a", "2.0.0", "unsigned-other", true, true);
    feed_component(&sandbox, "dep-a", "2.0.0", &other_v2);

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_package).expect("app"),
    );
    assert_eq!(installed.status, 200, "{:?}", installed.body);
    wait_component(&sandbox, &address, "insecureapp", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "insecureapp.dep-a.echo",
        json!({"message": "unsigned"}),
        "unsigned-token",
    );

    let refused = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&bad_app).expect("bad app"),
    );
    assert_ne!(refused.status, 200, "{:?}", refused.body);
    let message = refused.body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(message.contains("dep-a"), "{message}");
    assert!(message.contains("sha256 mismatch"), "{message}");
    assert!(service_row(&address, "insecurebad").is_none());
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .join("2.0.0")
        .exists());
}

#[test]
fn a_thin_upload_cancelled_while_downloading_cleans_up() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component = fixture.bundle_component(&sandbox, "dep-a", "cancel-token");
    let app_package =
        fixture.bundle_app_thin(&sandbox, "cancelapp", "Cancel App", "1.0.0", &[&component]);
    feed_component(&sandbox, "dep-a", "1.0.0", &component);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);
    fs::write(sandbox.root.join("store-delay-ms"), b"1200").expect("delay file");

    let body = fs::read(&app_package).expect("app package");
    let mut stream = TcpStream::connect(&address).expect("connect");
    let head = format!(
        "POST /api/v1/plugins HTTP/1.1\r\nHost: {}\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        address,
        body.len()
    );
    stream.write_all(head.as_bytes()).expect("write head");
    stream.write_all(&body).expect("write body");
    stream.flush().expect("flush");
    wait_until_within(
        &sandbox,
        "the store download starts",
        Duration::from_secs(10),
        || !store_downloads(&sandbox).is_empty(),
        || "no store download request".to_string(),
    );
    drop(stream);

    let last = RefCell::new(0u16);
    wait_until_within(
        &sandbox,
        "the cancelled upload releases the install gate",
        Duration::from_secs(10),
        || {
            let response = request(
                &address,
                "POST",
                "/api/v1/plugins",
                "application/octet-stream",
                b"",
            );
            let released = response.status != 409;
            *last.borrow_mut() = response.status;
            released
        },
        || format!("the install gate stayed busy with status {}", last.borrow()),
    );
    assert!(service_row(&address, "cancelapp").is_none());
    assert!(!sandbox.data.join("plugins").join("cancelapp").exists());
    assert!(!sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .exists());
    assert!(!sandbox
        .data
        .join("flows")
        .join("cancelapp.greet.json")
        .exists());
    assert!(no_temp_spk(&sandbox));
}

#[test]
fn thin_lock_change_at_the_same_version_keeps_both_identities() {
    let mut sandbox = Sandbox::new();
    let fixture = BundleFixture::new(&sandbox);
    let component_a = fixture.bundle_component(&sandbox, "dep-a", "token-a");
    let bytes_a = fs::read(&component_a).expect("component a");
    let short_a = hex_sha256(&bytes_a)[..32].to_string();
    let app_a_v1 = fixture.bundle_app_thin(&sandbox, "appa", "App A", "1.0.0", &[&component_a]);
    let app_b = fixture.bundle_app_thin(&sandbox, "appb", "App B", "1.0.0", &[&component_a]);
    let component_b = fixture.bundle_component(&sandbox, "dep-a", "token-b");
    let bytes_b = fs::read(&component_b).expect("component b");
    let short_b = hex_sha256(&bytes_b)[..32].to_string();
    let app_a_v2 = fixture.bundle_app_thin(&sandbox, "appa", "App A", "2.0.0", &[&component_b]);
    let saved_a = sandbox.root.join("feed-a.spk");
    fs::write(&saved_a, &bytes_a).expect("save component a");
    feed_component(&sandbox, "dep-a", "1.0.0", &saved_a);

    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    fixture.install_store(&sandbox, &address);
    for package in [&app_a_v1, &app_b] {
        let installed = request(
            &address,
            "POST",
            "/api/v1/plugins",
            "application/octet-stream",
            &fs::read(package).expect("app"),
        );
        assert_eq!(installed.status, 200, "{:?}", installed.body);
    }
    wait_component(&sandbox, &address, "appa", "dep-a", "running");
    wait_component(&sandbox, &address, "appb", "dep-a", "running");
    wait_call_contains(
        &sandbox,
        &address,
        "appa.dep-a.echo",
        json!({"message": "a"}),
        "token-a",
    );
    assert_eq!(store_downloads(&sandbox).len(), 1);

    feed_component(&sandbox, "dep-a", "1.0.0", &component_b);
    let upgraded = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &fs::read(&app_a_v2).expect("app a v2"),
    );
    assert_eq!(upgraded.status, 200, "{:?}", upgraded.body);
    assert_eq!(store_downloads(&sandbox).len(), 2);
    wait_call_contains(
        &sandbox,
        &address,
        "appa.dep-a.echo",
        json!({"message": "b"}),
        "token-b",
    );
    wait_call_contains(
        &sandbox,
        &address,
        "appb.dep-a.echo",
        json!({"message": "a"}),
        "token-a",
    );
    let version_dir = sandbox
        .data
        .join("components")
        .join("installs")
        .join("dep-a")
        .join("1.0.0");
    assert!(version_dir.join(&short_a).is_dir());
    assert!(version_dir.join(&short_b).is_dir());

    let removed_a = request(
        &address,
        "DELETE",
        "/api/v1/plugins/appa?purge=true",
        "",
        b"",
    );
    assert_eq!(removed_a.status, 200, "{:?}", removed_a.body);
    assert!(version_dir.join(&short_a).is_dir());
    assert!(!version_dir.join(&short_b).exists());
    let removed_b = request(
        &address,
        "DELETE",
        "/api/v1/plugins/appb?purge=true",
        "",
        b"",
    );
    assert_eq!(removed_b.status, 200, "{:?}", removed_b.body);
    assert!(!version_dir.join(&short_a).exists());
}
