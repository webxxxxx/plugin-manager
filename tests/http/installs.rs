//! `/api/v1/installs` end-to-end: a fake store hands a signed package to the
//! host job, and the job installs it without the browser seeing a blob.

use super::support::target;
use super::*;

use std::path::{Path, PathBuf};

fn agent(package: &Path) -> (&'static str, Vec<u8>, Value) {
    if cfg!(windows) {
        let script = r#"$ErrorActionPreference = 'Stop'
$in = [Console]::OpenStandardInput()
$out = [Console]::OpenStandardOutput()
$incoming = Join-Path $env:SVCD_TEMP_DIR 'incoming'
[IO.Directory]::CreateDirectory($incoming) | Out-Null
$package = '<PACKAGE>'
$dest = Join-Path $incoming 'demo-1.0.0.spk'
$path = $dest.Replace('\', '/')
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
  if ($text -match '"name"\s*:\s*"[^"]*download_status"') {
    $size = (Get-Item -LiteralPath $package).Length
    $job = '{"job":{"phase":"ready","downloaded":' + $size + ',"total":' + $size + ',"message":"ready","done":true,"ok":true,"path":"' + $path + '"},"path":"' + $path + '"}'
    $escaped = $job.Replace('"', '\"')
    $result = '{"content":[{"type":"text","text":"' + $escaped + '"}],"isError":false}'
  } elseif ($text -match '"name"\s*:\s*"[^"]*download"') {
    Start-Sleep -Milliseconds 600
    Copy-Item -LiteralPath $package -Destination $dest -Force
    $size = (Get-Item -LiteralPath $package).Length
    $job = '{"job":{"phase":"ready","downloaded":' + $size + ',"total":' + $size + ',"message":"ready","done":true,"ok":true,"path":"' + $path + '"},"path":"' + $path + '"}'
    $escaped = $job.Replace('"', '\"')
    $result = '{"content":[{"type":"text","text":"' + $escaped + '"}],"isError":false}'
  } elseif ($text -match '"name"\s*:\s*"[^"]*download_cancel"') {
    $result = '{"ok":true}'
  }
  $reply = [Text.Encoding]::UTF8.GetBytes('{"jsonrpc":"2.0","id":' + $id + ',"result":' + $result + '}')
  $head = [byte[]]@((($reply.Length -shr 24) -band 255), (($reply.Length -shr 16) -band 255), (($reply.Length -shr 8) -band 255), ($reply.Length -band 255))
  $out.Write($head, 0, 4)
  $out.Write($reply, 0, $reply.Length)
  $out.Flush()
}
"#;
        let script = script.replace("<PACKAGE>", &package.display().to_string());
        (
            "agent.ps1",
            script.into_bytes(),
            json!({"name": "powershell", "args": ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]}),
        )
    } else {
        let script = r#"#!/usr/bin/env python3
import json, os, shutil, struct, sys

PACKAGE = '<PACKAGE>'

def main():
    incoming = os.path.join(os.environ["SVCD_TEMP_DIR"], "incoming")
    os.makedirs(incoming, exist_ok=True)
    destination = os.path.join(incoming, "demo-1.0.0.spk")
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
            if tool == "download":
                import time
                time.sleep(0.6)
                shutil.copyfile(PACKAGE, destination)
            if tool in ("download", "download_status"):
                current = os.path.getsize(PACKAGE)
                job = {"phase": "ready", "downloaded": current, "total": current,
                       "message": "ready", "done": True, "ok": True, "path": destination}
                result = {"content": [{"type": "text", "text": json.dumps({"job": job, "path": destination})}], "isError": False}
            elif tool == "download_cancel":
                result = {"ok": True}
        reply = json.dumps({"jsonrpc": "2.0", "id": message.get("id", 1), "result": result}).encode()
        out.write(struct.pack(">I", len(reply)))
        out.write(reply)
        out.flush()

main()
"#;
        let script = script.replace("<PACKAGE>", &package.display().to_string());
        (
            "agent.py",
            script.into_bytes(),
            json!({"name": "python3", "version": ">=3.8"}),
        )
    }
}

fn install_store(sandbox: &Sandbox, address: &str, package: &Path) {
    let key = SigningKey::from_bytes(&[0x5a; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let (name, agent, interpreter) = agent(package);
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
            {"name": "download", "desc": "", "inputSchema": {"type": "object"}},
            {"name": "download_status", "desc": "", "inputSchema": {"type": "object"}},
            {"name": "download_cancel", "desc": "", "inputSchema": {"type": "object"}}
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
    install_store(&sandbox, &address, &demo_path);
    (sandbox, address, demo.len())
}

/// [`scene`] with a package that declares `kind: core`: the fake store hands the
/// host a system-component package, which is what the core install job expects.
fn scene_core() -> (Sandbox, String, usize) {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let key = SigningKey::from_bytes(&[0x5a; 32]);
    let demo = core_bundle(&key, "demo", "1.0.0", Some(b"good template\n"));
    let demo_path: PathBuf = sandbox.root.join("demo-1.0.0.spk");
    fs::write(&demo_path, &demo).expect("demo package");
    install_store(&sandbox, &address, &demo_path);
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

/// The same create request for the host-managed core domain. `domain` is the
/// caller's fact; a package can never declare it (ADR-0050).
fn create_core(address: &str, size: usize, version: &str) -> Response {
    let body = json!({
        "source": "catalog",
        "store": "plugin-store",
        "id": "demo",
        "name": "demo",
        "version": version,
        "platform": target(),
        "size": size,
        "domain": "core",
    });
    request(
        address,
        "POST",
        "/api/v1/installs",
        "application/json",
        &serde_json::to_vec(&body).expect("json"),
    )
}

/// Start a core install and hand back its job id. The single active job slot is
/// released just after a `done` is published, so a 409 means "wait for the
/// previous job", not a failure.
fn start_core_install(sandbox: &Sandbox, address: &str, size: usize, version: &str) -> u64 {
    let mut job = None;
    wait_until_within(
        sandbox,
        &format!("core {version} install job never started"),
        Duration::from_secs(10),
        || {
            let created = create_core(address, size, version);
            if created.status == 202 {
                job = created.body["job"]["job"].as_u64();
                return job.is_some();
            }
            assert_eq!(created.status, 409, "{:?}", created.body);
            assert_eq!(created.body["error"]["code"], "install_busy");
            false
        },
        || "the previous install job never released the active slot".to_string(),
    );
    job.expect("job id in the created response")
}

/// Wait for a job to reach one of `wanted`, failing fast on a failed or
/// cancelled job. The timeout carries the daemon log.
fn wait_for(sandbox: &Sandbox, address: &str, job: u64, wanted: &[&str]) -> Value {
    let mut last = Value::Null;
    wait_until_within(
        sandbox,
        &format!("install job {job} never reached {wanted:?}"),
        Duration::from_secs(30),
        || {
            last = job_status(address, job);
            let phase = last["phase"].as_str().unwrap_or("");
            assert!(
                wanted.contains(&phase) || (phase != "failed" && phase != "cancelled"),
                "install job ended as {last}"
            );
            wanted.contains(&phase)
        },
        String::new,
    );
    last
}

/// Like [`wait_for`], except a failed or cancelled job is a result rather than
/// a panic: the rollback test asserts on the refusal.
fn wait_for_job_phase(sandbox: &Sandbox, address: &str, job: u64, wanted: &[&str]) -> Value {
    let mut last = Value::Null;
    wait_until_within(
        sandbox,
        &format!("install job {job} never reached {wanted:?}"),
        Duration::from_secs(30),
        || {
            last = job_status(address, job);
            wanted.contains(&last["phase"].as_str().unwrap_or(""))
        },
        String::new,
    );
    last
}

fn job_status(address: &str, job: u64) -> Value {
    let status = request(address, "GET", &format!("/api/v1/installs/{job}"), "", b"");
    assert_eq!(status.status, 200, "{:?}", status.body);
    status.body
}

/// `domain: "core"` routes the same store download into `data/cores`: the
/// package is host-managed, the job reports the domain, and nothing lands in a
/// plugin root (ADR-0050).
#[test]
fn a_core_install_job_lands_in_the_cores_domain() {
    let (sandbox, address, size) = scene_core();
    let created = create_core(&address, size, "1.0.0");
    assert_eq!(created.status, 202, "{:?}", created.body);
    assert_eq!(created.body["job"]["domain"], "core", "{}", created.body);
    let job = created.body["job"]["job"]
        .as_u64()
        .expect("job id in the created response");

    let last = wait_for(&sandbox, &address, job, &["done"]);
    assert_eq!(last["domain"], "core", "{last}");

    let core = sandbox.data.join("cores").join("demo");
    assert!(
        core.join("1.0.0").is_dir(),
        "the core tree is not in data/cores: {:?}",
        last
    );
    assert_eq!(
        fs::read_to_string(core.join("current")).expect("current pointer"),
        "1.0.0"
    );
    assert!(
        !sandbox.data.join("plugins").join("demo").exists(),
        "a core package must not land in a plugin root"
    );

    let services = request(&address, "GET", "/api/v1/services", "", b"");
    assert_eq!(services.status, 200, "{:?}", services.body);
    let demo = services.body["services"]
        .as_array()
        .expect("services")
        .iter()
        .find(|service| service["id"] == "demo")
        .expect("the core service is listed");
    assert_eq!(demo["hostManaged"], true, "{demo}");
    // A fresh system component has no start surface: the install must start it
    // and land its config template, or the settings row would show "stopped"
    // with no config entry (ADR-0050).
    assert_eq!(
        demo["state"], "running",
        "a fresh system component must start after install: {demo}"
    );
    assert_eq!(demo["hasConfig"], true, "{demo}");
    assert_eq!(
        fs::read_to_string(core.join("config")).expect("core config"),
        "good template\n"
    );
}

/// The settings page's 升级 button drives this transaction: a core install job
/// replaces the installed version, and a stale catalog that offers an older
/// package is refused before anything is written (ADR-0050: upgrade-only). The
/// mid-install rollback is unit-tested in `manage::ops::install_plugin`.
#[test]
fn a_core_install_job_upgrades_and_refuses_a_downgrade() {
    let (sandbox, address, size) = scene_core();
    let key = SigningKey::from_bytes(&[0x5a; 32]);
    // `scene` embeds this path in the fake store; rewriting the file changes
    // what the next download hands the host.
    let package = sandbox.root.join("demo-1.0.0.spk");

    let job = start_core_install(&sandbox, &address, size, "1.0.0");
    wait_for(&sandbox, &address, job, &["done"]);

    let next = core_bundle(&key, "demo", "1.1.0", Some(b"good template\n"));
    fs::write(&package, &next).expect("1.1.0 package");
    let job = start_core_install(&sandbox, &address, next.len(), "1.1.0");
    let last = wait_for(&sandbox, &address, job, &["done"]);
    assert_eq!(last["version"], "1.1.0", "{last}");

    let core = sandbox.data.join("cores").join("demo");
    assert_eq!(
        fs::read_to_string(core.join("current")).expect("current pointer"),
        "1.1.0"
    );
    assert!(core.join("1.1.0").is_dir());
    assert!(
        !core.join("1.0.0").exists(),
        "replace moves the pointer, it must not keep a second tree"
    );
    let services = request(&address, "GET", "/api/v1/services", "", b"");
    assert_eq!(services.status, 200, "{:?}", services.body);
    let demo = services.body["services"]
        .as_array()
        .expect("services")
        .iter()
        .find(|service| service["id"] == "demo")
        .expect("the upgraded core is listed");
    assert_eq!(demo["version"], "1.1.0", "{demo}");
    assert_eq!(demo["hostManaged"], true, "{demo}");

    // A catalog that is behind must not roll a core back. The job reports the
    // refusal, and the installed version is still the one serving.
    let older = core_bundle(&key, "demo", "0.9.0", Some(b"good template\n"));
    fs::write(&package, &older).expect("0.9.0 package");
    let job = start_core_install(&sandbox, &address, older.len(), "0.9.0");
    let failed = wait_for_job_phase(&sandbox, &address, job, &["failed"]);
    assert_eq!(failed["phase"], "failed", "{failed}");
    let error = failed["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("1.1.0") && error.contains("0.9.0"),
        "the refusal names both versions: {error}"
    );
    assert_eq!(
        fs::read_to_string(core.join("current")).expect("current pointer"),
        "1.1.0",
        "a refused downgrade must not touch the installed version"
    );
    assert!(core.join("1.1.0").is_dir());
    assert!(!core.join("0.9.0").exists());
}

#[test]
fn install_job_installs_a_catalog_package_through_the_store() {
    let (sandbox, address, size) = scene();
    let created = create(&address, size);
    assert_eq!(created.status, 202, "{:?}", created.body);
    let job = created.body["job"]["job"]
        .as_u64()
        .expect("job id in the created response");

    let last = wait_for(&sandbox, &address, job, &["done"]);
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
    let (sandbox, address, size) = scene();
    let first = create(&address, size);
    assert_eq!(first.status, 202, "{:?}", first.body);
    let job = first.body["job"]["job"].as_u64().expect("job id");

    std::thread::sleep(Duration::from_millis(50));
    let second = create(&address, size);
    assert_eq!(second.status, 409, "{:?}", second.body);
    assert_eq!(second.body["error"]["code"], "install_busy");
    assert_eq!(second.body["error"]["data"]["job"], json!(job));

    wait_for(&sandbox, &address, job, &["done"]);
}

#[test]
fn install_job_blocks_stopping_its_store() {
    let (sandbox, address, size) = scene();
    let created = create(&address, size);
    assert_eq!(created.status, 202, "{:?}", created.body);
    let job = created.body["job"]["job"].as_u64().expect("job id");

    std::thread::sleep(Duration::from_millis(100));
    for action in ["stop", "restart"] {
        let blocked = request(
            &address,
            "POST",
            &format!("/api/v1/services/plugin-store/{action}"),
            "",
            b"",
        );
        assert_eq!(blocked.status, 409, "{action}: {:?}", blocked.body);
        assert_eq!(blocked.body["error"]["code"], "install_busy", "{action}");
        assert_eq!(blocked.body["error"]["data"]["job"], json!(job), "{action}");
    }

    let cancelled = request(
        &address,
        "DELETE",
        &format!("/api/v1/installs/{job}"),
        "",
        b"",
    );
    assert_eq!(cancelled.status, 202, "{:?}", cancelled.body);
    wait_for(&sandbox, &address, job, &["cancelled"]);

    // The guard is only for the running job: once it is cancelled the store is
    // free to stop (and its cleanup is already done). `finish` clears the
    // registry's active slot just after publishing `cancelled`, so wait for
    // that hand-off instead of assuming the first poll sees both.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let stopped = request(
            &address,
            "POST",
            "/api/v1/services/plugin-store/stop",
            "",
            b"",
        );
        if stopped.status == 200 {
            break;
        }
        assert_eq!(stopped.status, 409, "{:?}", stopped.body);
        assert!(
            Instant::now() < deadline,
            "stop stayed blocked: {:?}",
            stopped.body
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn install_job_can_be_cancelled_while_downloading() {
    let (sandbox, address, size) = scene();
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

    let last = wait_for(&sandbox, &address, job, &["cancelled"]);
    assert_eq!(last["phase"], "cancelled", "{last}");
    // The fake store says the transfer is gone but deliberately leaves the
    // package it copied; the host must remove its own temp copy on cancel.
    let package = sandbox
        .data
        .join("temp")
        .join("incoming")
        .join("demo-1.0.0.spk");
    assert!(
        !package.exists(),
        "a cancelled job left its package in host temp: {}",
        package.display()
    );
}
