//! `/api/v1/installs` end-to-end: a fake store hands a signed package to the
//! host job, and the job installs it without the browser seeing a blob.

use super::support::target;
use super::*;

use std::path::{Path, PathBuf};

fn agent(package: &Path, size: usize) -> (&'static str, Vec<u8>, Value) {
    if cfg!(windows) {
        let script = r#"$ErrorActionPreference = 'Stop'
$in = [Console]::OpenStandardInput()
$out = [Console]::OpenStandardOutput()
$incoming = Join-Path $env:SVCD_TEMP_DIR 'incoming'
[IO.Directory]::CreateDirectory($incoming) | Out-Null
$package = '<PACKAGE>'
$size = <SIZE>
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
  $id = 1
  if ($text -match '"id"\s*:\s*(\d+)') { $id = [int]$Matches[1] }
  $result = '{"content":[{"type":"text","text":"ok"}],"isError":false}'
  if ($text -match '"name"\s*:\s*"[^"]*install_status"') {
    $job = '{"job":{"phase":"ready","downloaded":' + $size + ',"total":' + $size + ',"message":"ready","done":false,"ok":false}}'
    $escaped = $job.Replace('"', '\"')
    $result = '{"content":[{"type":"text","text":"' + $escaped + '"}],"isError":false}'
  } elseif ($text -match '"name"\s*:\s*"[^"]*install"') {
    Start-Sleep -Milliseconds 600
    $job = '{"job":{"phase":"ready","downloaded":' + $size + ',"total":' + $size + ',"message":"ready","done":false,"ok":false}}'
    $escaped = $job.Replace('"', '\"')
    $result = '{"content":[{"type":"text","text":"' + $escaped + '"}],"isError":false}'
  } elseif ($text -match '"name"\s*:\s*"[^"]*package_blob"') {
    $dest = Join-Path $incoming 'demo-1.0.0.spk'
    Copy-Item -LiteralPath $package -Destination $dest -Force
    $path = $dest.Replace('\', '\\')
    $result = '{"$blobPath":"' + $path + '"}'
  } elseif ($text -match '"name"\s*:\s*"[^"]*install_result"') {
    $result = '{"ok":true}'
  } elseif ($text -match '"name"\s*:\s*"[^"]*install_cancel"') {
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
            .replace("<PACKAGE>", &package.display().to_string())
            .replace("<SIZE>", &size.to_string());
        (
            "agent.ps1",
            script.into_bytes(),
            json!({"name": "powershell", "args": ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]}),
        )
    } else {
        let script = r#"#!/usr/bin/env python3
import json, os, shutil, struct, sys

PACKAGE = '<PACKAGE>'
SIZE = <SIZE>

def main():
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
        result = {"content": [{"type": "text", "text": "ok"}], "isError": False}
        if message.get("method") == "tools/call":
            name = ((message.get("params") or {}).get("name") or "")
            tool = name.rsplit(".", 1)[-1]
            if tool == "install":
                import time
                time.sleep(0.6)
            if tool in ("install", "install_status"):
                job = {"phase": "ready", "downloaded": SIZE, "total": SIZE,
                       "message": "ready", "done": False, "ok": False}
                result = {"content": [{"type": "text", "text": json.dumps({"job": job})}], "isError": False}
            elif tool == "package_blob":
                destination = os.path.join(incoming, "demo-1.0.0.spk")
                shutil.copyfile(PACKAGE, destination)
                result = {"$blobPath": destination}
            elif tool in ("install_result", "install_cancel"):
                result = {"ok": True}
        reply = json.dumps({"jsonrpc": "2.0", "id": message.get("id", 1), "result": result}).encode()
        out.write(struct.pack(">I", len(reply)))
        out.write(reply)
        out.flush()

main()
"#;
        let script = script
            .replace("<PACKAGE>", &package.display().to_string())
            .replace("<SIZE>", &size.to_string());
        (
            "agent.py",
            script.into_bytes(),
            json!({"name": "python3", "version": ">=3.8"}),
        )
    }
}

fn install_store(sandbox: &Sandbox, address: &str, package: &Path, size: usize) {
    let key = SigningKey::from_bytes(&[0x5a; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let (name, agent, interpreter) = agent(package, size);
    let exec = format!("payload/bin/{name}");
    let files = vec![
        (exec.clone(), agent, 0o755),
        (
            "payload/web/index.html".to_string(),
            b"<!doctype html><html><body>store</body></html>".to_vec(),
            0o644,
        ),
    ];
    let manifest = json!({
        "schema": 1,
        "id": "plugin-store",
        "name": "plugin-store",
        "version": "1.0.0",
        "desc": "install feed for the install-job tests",
        "platform": target(),
        "protocol": 2,
        "exec": {"path": exec, "args": [], "ready": "notify"},
        "interpreter": interpreter,
        "capabilities": [
            {"name": "install", "desc": "", "inputSchema": {"type": "object"}},
            {"name": "install_status", "desc": "", "inputSchema": {"type": "object"}},
            {"name": "package_blob", "desc": "", "inputSchema": {"type": "object"}},
            {"name": "install_result", "desc": "", "inputSchema": {"type": "object"}},
            {"name": "install_cancel", "desc": "", "inputSchema": {"type": "object"}}
        ]
    });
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

fn scene() -> (Sandbox, String, usize) {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let key = SigningKey::from_bytes(&[0x5a; 32]);
    let demo = plugin_bundle(&key, "demo", "1.0.0", Some(b"good template\n"), false);
    let demo_path: PathBuf = sandbox.root.join("demo-1.0.0.spk");
    fs::write(&demo_path, &demo).expect("demo package");
    install_store(&sandbox, &address, &demo_path, demo.len());
    (sandbox, address, demo.len())
}

fn create(address: &str, size: usize) -> Response {
    let body = json!({
        "source": "catalog",
        "store": "plugin-store",
        "id": "demo",
        "name": "demo",
        "version": "1.0.0",
        "platform": target(),
        "size": size,
    });
    request(
        address,
        "POST",
        "/api/v1/installs",
        "application/json",
        &serde_json::to_vec(&body).expect("json"),
    )
}

fn wait_for(address: &str, job: u64, wanted: &[&str]) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let status = request(address, "GET", &format!("/api/v1/installs/{job}"), "", b"");
        assert_eq!(status.status, 200, "{:?}", status.body);
        let body = status.body;
        let phase = body["phase"].as_str().unwrap_or("");
        if wanted.iter().any(|candidate| *candidate == phase) {
            return body;
        }
        if phase == "failed" || phase == "cancelled" {
            panic!("install job ended as {body}");
        }
        assert!(Instant::now() < deadline, "install job timed out: {body}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn install_job_installs_a_catalog_package_through_the_store() {
    let (_sandbox, address, size) = scene();
    let created = create(&address, size);
    assert_eq!(created.status, 202, "{:?}", created.body);
    let job = created.body["job"]["job"]
        .as_u64()
        .expect("job id in the created response");

    let last = wait_for(&address, job, &["done"]);
    assert_eq!(last["plugin"], "demo", "{last}");
    assert_eq!(last["percent"], 100, "{last}");

    let services = request(&address, "GET", "/api/v1/services", "", b"");
    assert_eq!(services.status, 200, "{:?}", services.body);
    assert!(
        services.body["services"]
            .as_array()
            .expect("services")
            .iter()
            .any(|service| service["id"] == "demo"),
        "demo was not installed: {:?}",
        services.body
    );
}

#[test]
fn install_job_rejects_a_second_start_while_one_is_running() {
    let (_sandbox, address, size) = scene();
    let first = create(&address, size);
    assert_eq!(first.status, 202, "{:?}", first.body);
    let job = first.body["job"]["job"].as_u64().expect("job id");

    std::thread::sleep(Duration::from_millis(50));
    let second = create(&address, size);
    assert_eq!(second.status, 409, "{:?}", second.body);
    assert_eq!(second.body["error"]["code"], "install_busy");
    assert_eq!(second.body["error"]["data"]["job"], json!(job));

    wait_for(&address, job, &["done"]);
}

#[test]
fn install_job_can_be_cancelled_while_downloading() {
    let (_sandbox, address, size) = scene();
    let created = create(&address, size);
    assert_eq!(created.status, 202, "{:?}", created.body);
    let job = created.body["job"]["job"].as_u64().expect("job id");

    std::thread::sleep(Duration::from_millis(100));
    let cancelled = request(
        &address,
        "DELETE",
        &format!("/api/v1/installs/{job}"),
        "",
        b"",
    );
    assert_eq!(cancelled.status, 202, "{:?}", cancelled.body);
    assert_eq!(cancelled.body["cancelled"], true);

    let last = wait_for(&address, job, &["cancelled"]);
    assert_eq!(last["phase"], "cancelled", "{last}");
}
