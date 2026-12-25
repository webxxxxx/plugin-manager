use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

mod support;
use support::target;

struct Sandbox {
    dirs: support::SandboxDirs,
    daemon: Option<Child>,
    /// Overridable so the bounded-wait test does not spend the production bound.
    stop_timeout: Duration,
}

impl std::ops::Deref for Sandbox {
    type Target = support::SandboxDirs;

    fn deref(&self) -> &Self::Target {
        &self.dirs
    }
}

impl Sandbox {
    fn new() -> Self {
        Sandbox {
            dirs: support::sandbox_dirs("plugin"),
            daemon: None,
            stop_timeout: support::STOP_TIMEOUT,
        }
    }

    fn env(&self, command: &mut Command) {
        command
            .env("SVCD_CONFIG_DIR", &self.config)
            .env("SVCD_DATA_DIR", &self.data)
            .env("SVCD_LOG_DIR", &self.logs)
            .env("SVCD_BOOT_SCAN_WAIT_MS", "0")
            .env("SVCD_RESCAN_INTERVAL_MS", "0");
    }

    fn start_daemon(&mut self) {
        // 沙箱用系统分配的端口，别和机器上已安装的 daemon 抢默认的 8787
        // （测试会写在配置里 bind=0 的用例先落盘，这里不要覆盖它）。
        let config_path = self.config.join("svcd.conf");
        if !config_path.exists() {
            fs::write(&config_path, format!("bind = {}\n", support::free_bind()))
                .expect("write sandbox svcd.conf");
        }
        let stderr = fs::File::create(&self.daemon_stderr).expect("daemon stderr");
        let mut command = Command::new(&self.svcd);
        command
            .args(["run", "--foreground"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(stderr));
        self.env(&mut command);
        self.daemon = Some(command.spawn().expect("spawn daemon"));
    }

    fn command(&self, binary: &Path) -> Command {
        let mut command = Command::new(binary);
        self.env(&mut command);
        command
    }

    fn try_run(&self, binary: &Path, args: &[&str]) -> std::io::Result<Output> {
        self.command(binary).args(args).output()
    }

    fn run(&self, binary: &Path, args: &[&str]) -> Output {
        self.try_run(binary, args).unwrap_or_else(|error| {
            panic!("run {} {args:?}: {error}", binary.display());
        })
    }

    fn run_plugin(&self, args: &[&str]) -> Output {
        self.run(&self.plugin, args)
    }

    fn run_plugin_in(&self, directory: &Path, args: &[&str]) -> Output {
        self.command(&self.plugin)
            .args(args)
            .current_dir(directory)
            .output()
            .unwrap_or_else(|error| {
                panic!(
                    "run {} {args:?} in {}: {error}",
                    self.plugin.display(),
                    directory.display()
                );
            })
    }

    fn run_svc(&self, args: &[&str]) -> Output {
        self.run(&self.svc, args)
    }

    fn wait_for_daemon(&self) {
        for _ in 0..200 {
            let output = self.run_plugin(&["list"]);
            if output.status.code() != Some(2) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("daemon never became reachable: {}", self.daemon_log());
    }

    fn status(&self, id: &str) -> Value {
        let output = self.run_plugin(&["status", id, "--json"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        json(&output)
    }

    /// Start a service and wait for it to report `running`. A service that
    /// never gets there fails with the daemon log, so a start that reported
    /// success for a service that then died names the reason instead of only
    /// the state mismatch.
    fn start_and_wait(&self, id: &str, timeout: Duration) -> Value {
        let started = self.run_plugin(&["start", id]);
        assert_eq!(
            started.status.code(),
            Some(0),
            "start {id}: {}\ndaemon log (tail):\n{}",
            stderr(&started),
            support::tail_lines(&self.daemon_log(), 20)
        );
        self.wait_for_state(id, "running", timeout)
    }

    fn wait_for_state(&self, id: &str, expected: &str, timeout: Duration) -> Value {
        support::wait_for_state(
            id,
            expected,
            timeout,
            || self.status(id),
            || support::tail_lines(&self.daemon_log(), 20),
        )
    }

    fn daemon_log(&self) -> String {
        fs::read_to_string(&self.daemon_stderr).unwrap_or_default()
    }

    /// Stop the daemon with a bounded request and a bounded wait; see
    /// [`support::stop_daemon`] for why both bounds exist.
    fn stop_daemon(&mut self) -> Result<(), String> {
        let config = self.config.clone();
        self.stop_daemon_at(&config)
    }

    /// Stop, but target `config` instead of the sandbox's own. The control
    /// socket (Unix) and the pipe name (Windows) both derive from this string,
    /// so a dir no daemon bound makes the request genuinely unreachable.
    fn stop_daemon_at(&mut self, config: &Path) -> Result<(), String> {
        let Some(mut child) = self.daemon.take() else {
            return Ok(());
        };
        let log = self.daemon_stderr.clone();
        let mut command = self.command(&self.svcd);
        command.arg("shutdown");
        command.env("SVCD_CONFIG_DIR", config);
        // A different config is the "unreachable" probe: on Unix the control
        // socket is under data/run and on Windows the pipe name is derived from
        // config_dir, so move both. The normal stop keeps the sandbox roots.
        if config != self.config {
            command.env("SVCD_DATA_DIR", config.join("no-data"));
        }
        support::stop_daemon(&mut child, &mut command, self.stop_timeout, || {
            fs::read_to_string(&log).unwrap_or_default()
        })
    }

    fn shutdown(&mut self) {
        support::report_stop(self.stop_daemon());
    }

    fn write_key(&self, key: &SigningKey) {
        fs::write(
            self.trust.join("test.pub"),
            pem_from_public(&key.verifying_key().to_bytes()),
        )
        .expect("write trust key");
    }

    fn write_package(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.root.join(name);
        fs::write(&path, bytes).expect("write spk");
        path
    }

    fn write_core(&self, id: &str) {
        let directory = self.config.join("services.d");
        fs::create_dir_all(&directory).expect("services.d");
        let (path, args) = if cfg!(windows) {
            (r"C:\Windows\System32\cmd.exe", vec!["/c", "exit", "0"])
        } else {
            ("/bin/true", Vec::new())
        };
        let definition = json!({
            "schema": 1,
            "id": id,
            "version": "1.0.0",
            "desc": "core",
            "protocol": 1,
            "exec": {"path": path, "args": args, "ready": "exec"}
        });
        fs::write(
            directory.join(format!("{}.json", id)),
            serde_json::to_vec(&definition).expect("definition"),
        )
        .expect("write core definition");
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.shutdown();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn other_target() -> &'static str {
    if target() == "aarch64-unknown-linux-musl" {
        "x86_64-unknown-linux-musl"
    } else {
        "aarch64-unknown-linux-musl"
    }
}

fn script() -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        // `set /p` reading a redirected stdin is undocumented cmd behaviour
        // (see docs/research/2026-11-18-windows-cmd-stdin-pipe-and-job-object.md),
        // so the readiness loop uses the documented .NET console API the
        // daemon's own unit harness already relies on.
        (
            "agent.ps1",
            br#"$reader = [Console]::In
while ($null -ne ($line = $reader.ReadLine())) {
  $msg = $line | ConvertFrom-Json
  [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"ok":true}}')
  [Console]::Out.Flush()
}
"#
            .to_vec(),
        )
    } else {
        (
            "agent.sh",
            b"#!/bin/sh\nwhile IFS= read -r line; do\n  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n  printf '{\"jsonrpc\":\"2.0\",\"id\":%s,\"result\":{\"ok\":true}}\\n' \"$id\"\ndone\n".to_vec(),
        )
    }
}

/// A platform-native executable stub for tests that only need a valid exec
/// (bundling detection, manifest verification).
///
/// `detect_exec` only auto-detects native binaries, and a script payload has to
/// name `--exec` explicitly — so these fixtures don't use the readiness stub.
fn platform_exec() -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        ("agent.cmd", b"@echo off\r\nexit /b 0\r\n".to_vec())
    } else {
        ("agent", b"#!/bin/sh\nexit 0\n".to_vec())
    }
}

fn package(key: &SigningKey, version: &str) -> Vec<u8> {
    package_config(key, version, b"{}")
}

fn package_config(key: &SigningKey, version: &str, config: &[u8]) -> Vec<u8> {
    let (name, data) = script();
    let path = format!("payload/bin/{}", name);
    let config = config.to_vec();
    let files = vec![
        json!({
            "path": path,
            "size": data.len(),
            "sha256": hex_sha256(&data),
            "mode": 0o755
        }),
        json!({
            "path": "config/config",
            "size": config.len(),
            "sha256": hex_sha256(&config),
            "mode": 0o644
        }),
    ];
    let manifest = json!({
        "schema": 1,
        "id": "demo",
        "name": "demo",
        "version": version,
        "desc": "test plugin",
        "platform": target(),
        "protocol": 1,
        "exec": {"path": path, "args": [], "ready": "notify"},
        "config": "config/config",
        "files": files
    });
    let manifest = serde_json::to_vec(&manifest).expect("manifest");
    let signature =
        json!({"alg":"ed25519","keyId":"test","sig":BASE64.encode(key.sign(&manifest).to_bytes())});
    let signature = serde_json::to_vec(&signature).expect("signature");
    let mut tar = Vec::new();
    tar.extend_from_slice(&header("manifest.json", manifest.len(), 0o644));
    tar.extend_from_slice(&manifest);
    tar.extend(std::iter::repeat_n(0, padding(manifest.len())));
    tar.extend_from_slice(&header("signature.json", signature.len(), 0o644));
    tar.extend_from_slice(&signature);
    tar.extend(std::iter::repeat_n(0, padding(signature.len())));
    for (path, data, mode) in [
        (path.as_str(), data.as_slice(), 0o755),
        ("config/config", config.as_slice(), 0o644),
    ] {
        tar.extend_from_slice(&header(path, data.len(), mode));
        tar.extend_from_slice(data);
        tar.extend(std::iter::repeat_n(0, padding(data.len())));
    }
    tar.extend(std::iter::repeat_n(0, 1024));
    tar
}

/// The same fixture declared `kind: core`: the install routes it into
/// `data/cores` no matter which verb asked (ADR-0050).
fn core_package(key: &SigningKey, id: &str, version: &str) -> Vec<u8> {
    let (name, data) = script();
    let path = format!("payload/bin/{}", name);
    let config = b"{}".to_vec();
    let manifest = json!({
        "schema": 1,
        "id": id,
        "name": id,
        "version": version,
        "desc": "test core package",
        "kind": "core",
        "platform": target(),
        "protocol": 1,
        "exec": {"path": path, "args": [], "ready": "notify"},
        "config": "config/config",
        "files": [
            {"path": path, "size": data.len(), "sha256": hex_sha256(&data), "mode": 0o755},
            {"path": "config/config", "size": config.len(), "sha256": hex_sha256(&config), "mode": 0o644}
        ]
    });
    package_with_manifest(
        key,
        &manifest,
        &[
            (path.as_str(), data.as_slice(), 0o755),
            ("config/config", config.as_slice(), 0o644),
        ],
    )
}

/// The same fixture declared `kind: core` without any signature entry.
fn unsigned_core_package(id: &str, version: &str) -> Vec<u8> {
    let (name, data) = script();
    let path = format!("payload/bin/{name}");
    let config = b"{}".to_vec();
    let manifest = json!({
        "schema": 1,
        "id": id,
        "name": id,
        "version": version,
        "desc": "unsigned core package",
        "kind": "core",
        "platform": target(),
        "protocol": 1,
        "exec": {"path": path, "args": [], "ready": "notify"},
        "config": "config/config",
        "files": [
            {"path": path, "size": data.len(), "sha256": hex_sha256(&data), "mode": 0o755},
            {"path": "config/config", "size": config.len(), "sha256": hex_sha256(&config), "mode": 0o644}
        ]
    });
    let manifest = serde_json::to_vec(&manifest).expect("manifest");
    let mut tar = Vec::new();
    tar.extend_from_slice(&header("manifest.json", manifest.len(), 0o644));
    tar.extend_from_slice(&manifest);
    tar.extend(std::iter::repeat_n(0, padding(manifest.len())));
    for (path, data, mode) in [
        (path.as_str(), data.as_slice(), 0o755),
        ("config/config", config.as_slice(), 0o644),
    ] {
        tar.extend_from_slice(&header(path, data.len(), mode));
        tar.extend_from_slice(data);
        tar.extend(std::iter::repeat_n(0, padding(data.len())));
    }
    tar.extend(std::iter::repeat_n(0, 1024));
    tar
}

fn package_with_manifest(
    key: &SigningKey,
    manifest: &Value,
    files: &[(&str, &[u8], u32)],
) -> Vec<u8> {
    let manifest = serde_json::to_vec(manifest).expect("manifest");
    let signature =
        json!({"alg":"ed25519","keyId":"test","sig":BASE64.encode(key.sign(&manifest).to_bytes())});
    let signature = serde_json::to_vec(&signature).expect("signature");
    let mut tar = Vec::new();
    tar.extend_from_slice(&header("manifest.json", manifest.len(), 0o644));
    tar.extend_from_slice(&manifest);
    tar.extend(std::iter::repeat_n(0, padding(manifest.len())));
    tar.extend_from_slice(&header("signature.json", signature.len(), 0o644));
    tar.extend_from_slice(&signature);
    tar.extend(std::iter::repeat_n(0, padding(signature.len())));
    for (path, data, mode) in files {
        tar.extend_from_slice(&header(path, data.len(), *mode));
        tar.extend_from_slice(data);
        tar.extend(std::iter::repeat_n(0, padding(data.len())));
    }
    tar.extend(std::iter::repeat_n(0, 1024));
    tar
}

fn clock_script() -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "payload/bin/clock.cmd",
            b"@echo off\r\nif /I \"%~1\"==\"stop\" (\r\n  echo stopped>\"%SVCD_PLUGIN_DIR%\\clock.stopped\"\r\n  exit /b 0\r\n)\r\nif /I \"%~1\"==\"status\" (\r\n  echo clock ok\r\n  exit /b 0\r\n)\r\n:loop\r\nping -n 2 127.0.0.1 >nul\r\ngoto loop\r\n"
                .to_vec(),
        )
    } else {
        (
            "payload/bin/clock.sh",
            b"#!/bin/sh\ncase \"$1\" in\n  stop)\n    echo stopped > \"$SVCD_PLUGIN_DIR/clock.stopped\"\n    ;;\n  status)\n    echo clock ok\n    ;;\n  *)\n    while :; do sleep 1; done\n    ;;\nesac\n"
                .to_vec(),
        )
    }
}

fn clock_manifest(exec: &str, data: &[u8]) -> Value {
    let interpreter = if cfg!(windows) {
        json!({"name": "cmd", "args": ["/C"]})
    } else {
        json!({"name": "sh"})
    };
    json!({
        "schema": 1,
        "id": "clock",
        "name": "clock",
        "version": "1.0.0",
        "desc": "clock service",
        "platform": target(),
        "protocol": 1,
        // The start action is the process itself: it is the exec argv. Only
        // the actions around it are lifecycle hooks (#323).
        "exec": {"path": exec, "args": ["start"], "ready": "exec"},
        "interpreter": interpreter,
        "lifecycle": {
            "stop": {"path": exec, "args": ["stop"]},
            "status": {"path": exec, "args": ["status"]}
        },
        "files": [{
            "path": exec,
            "size": data.len(),
            "sha256": hex_sha256(data),
            "mode": 0o755
        }]
    })
}

fn gate_scripts(failing_started: bool) -> (String, Vec<u8>, String, Vec<u8>) {
    if cfg!(windows) {
        let exec = "payload/bin/gate.cmd".to_string();
        let started = "payload/bin/gate-started.cmd".to_string();
        let exec_data = b"@echo off\r\nif \"%~1\"==\"stop\" (\r\n  echo stop:%SVCD_STOP_REASON%:%SVCD_LAST_EXIT%>>\"%SVCD_PLUGIN_DIR%\\events.txt\"\r\n  exit /b 0\r\n)\r\nif \"%~1\"==\"status\" (\r\n  echo gate ok\r\n  exit /b 0\r\n)\r\nif \"%~1\"==\"crash\" (\r\n  ping -n 2 127.0.0.1 >nul\r\n  exit /b 1\r\n)\r\nif \"%~1\"==\"exit\" (\r\n  ping -n 2 127.0.0.1 >nul\r\n  exit /b 0\r\n)\r\n:loop\r\nping -n 2 127.0.0.1 >nul\r\ngoto loop\r\n"
            .to_vec();
        let started_data = if failing_started {
            b"@echo off\r\necho started-failed>>\"%SVCD_PLUGIN_DIR%\\events.txt\"\r\nexit /b 3\r\n"
                .to_vec()
        } else {
            b"@echo off\r\necho started>>\"%SVCD_PLUGIN_DIR%\\events.txt\"\r\nexit /b 0\r\n"
                .to_vec()
        };
        (exec, exec_data, started, started_data)
    } else {
        let exec = "payload/bin/gate.sh".to_string();
        let started = "payload/bin/gate-started.sh".to_string();
        let exec_data = b"#!/bin/sh\ncase \"$1\" in\n  stop)\n    printf 'stop:%s:%s\\n' \"$SVCD_STOP_REASON\" \"$SVCD_LAST_EXIT\" >> \"$SVCD_PLUGIN_DIR/events.txt\"\n    ;;\n  status)\n    echo 'gate ok'\n    ;;\n  crash)\n    sleep 1\n    exit 1\n    ;;\n  exit)\n    sleep 1\n    exit 0\n    ;;\n  *)\n    while :; do sleep 1; done\n    ;;\nesac\n"
            .to_vec();
        let started_data = if failing_started {
            b"#!/bin/sh\necho started-failed >> \"$SVCD_PLUGIN_DIR/events.txt\"\nexit 3\n".to_vec()
        } else {
            b"#!/bin/sh\necho started >> \"$SVCD_PLUGIN_DIR/events.txt\"\n".to_vec()
        };
        (exec, exec_data, started, started_data)
    }
}

/// A gateway-shaped plugin: one long-lived exec, a post-ready action, and a
/// stop action that records why it ran (`SVCD_STOP_REASON:SVCD_LAST_EXIT`).
fn gate_manifest(
    exec: &str,
    exec_data: &[u8],
    started: &str,
    started_data: &[u8],
    mode: &str,
) -> Value {
    let interpreter = if cfg!(windows) {
        json!({"name": "cmd", "args": ["/C"]})
    } else {
        json!({"name": "sh"})
    };
    json!({
        "schema": 1,
        "id": "gate",
        "name": "gate",
        "version": "1.0.0",
        "desc": "gateway service",
        "platform": target(),
        "protocol": 1,
        "exec": {"path": exec, "args": [mode], "ready": "exec"},
        "interpreter": interpreter,
        "lifecycle": {
            "started": {"path": started, "args": []},
            "stop": {"path": exec, "args": ["stop"]},
            "status": {"path": exec, "args": ["status"]}
        },
        "files": [
            {"path": exec, "size": exec_data.len(), "sha256": hex_sha256(exec_data), "mode": 0o755},
            {"path": started, "size": started_data.len(), "sha256": hex_sha256(started_data), "mode": 0o755}
        ]
    })
}

/// The plugin's events file: `<data>/plugins/<id>/events.txt` (the install
/// directory is the one tree a plugin is given).
fn events_path(sandbox: &Sandbox) -> PathBuf {
    sandbox.data.join("plugins").join("gate").join("events.txt")
}

fn event_lines(path: &Path) -> Vec<String> {
    match fs::read_to_string(path) {
        Ok(text) => text.lines().map(str::to_string).collect(),
        // The stop action creates the file on its first line; "not there yet"
        // is a real wait state, every other read error is not.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(error) => panic!("cannot read {}: {}", path.display(), error),
    }
}

/// Wait until one line satisfies `done`; returns the lines seen.
fn wait_for_event(
    sandbox: &Sandbox,
    path: &Path,
    done: impl Fn(&[String]) -> bool,
    timeout: Duration,
) -> Vec<String> {
    let deadline = Instant::now() + timeout;
    loop {
        let lines = event_lines(path);
        if done(&lines) {
            return lines;
        }
        assert!(
            Instant::now() < deadline,
            "{} never reached the expected state: {:?}\n{}",
            path.display(),
            lines,
            support::tail_lines(&sandbox.daemon_log(), 20)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn header(path: &str, size: usize, mode: u32) -> [u8; 512] {
    let mut header = [0u8; 512];
    header[..path.len()].copy_from_slice(path.as_bytes());
    let mode = format!("{:07o}", mode);
    header[100..100 + mode.len()].copy_from_slice(mode.as_bytes());
    let size = format!("{:011o}", size);
    header[124..124 + size.len()].copy_from_slice(size.as_bytes());
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar\0");
    header[263..265].copy_from_slice(b"00");
    header
}

fn padding(size: usize) -> usize {
    let remainder = size % 512;
    if remainder == 0 {
        0
    } else {
        512 - remainder
    }
}

fn tar_names(bytes: &[u8]) -> Vec<String> {
    let mut names = Vec::new();
    let mut offset = 0;
    while offset + 512 <= bytes.len() {
        let header = &bytes[offset..offset + 512];
        if header.iter().all(|byte| *byte == 0) {
            break;
        }
        let end = header[..100]
            .iter()
            .position(|byte| *byte == 0)
            .unwrap_or(100);
        names.push(String::from_utf8_lossy(&header[..end]).to_string());
        let size = std::str::from_utf8(&header[124..135])
            .ok()
            .and_then(|value| {
                usize::from_str_radix(value.trim_matches(char::from(0)).trim(), 8).ok()
            })
            .unwrap_or(0);
        offset += 512 + size + padding(size);
    }
    names
}

fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{:02x}", byte);
    }
    out
}

fn pem_from_private(key: &SigningKey) -> Vec<u8> {
    const PREFIX: [u8; 16] = [
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    let mut der = PREFIX.to_vec();
    der.extend_from_slice(&key.to_bytes());
    let body = BASE64.encode(der);
    let mut pem = String::from("-----BEGIN PRIVATE KEY-----\n");
    for chunk in body.as_bytes().chunks(48) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64"));
        pem.push('\n');
    }
    pem.push_str("-----END PRIVATE KEY-----\n");
    pem.into_bytes()
}

fn pem_from_public(key: &[u8; 32]) -> Vec<u8> {
    const PREFIX: [u8; 12] = [
        0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
    ];
    let mut der = PREFIX.to_vec();
    der.extend_from_slice(key);
    let body = BASE64.encode(der);
    let mut pem = String::from("-----BEGIN PUBLIC KEY-----\n");
    for chunk in body.as_bytes().chunks(64) {
        pem.push_str(std::str::from_utf8(chunk).expect("base64"));
        pem.push('\n');
    }
    pem.push_str("-----END PUBLIC KEY-----\n");
    pem.into_bytes()
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).expect("json status")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

/// The call number the CLI printed: the daemon stamps it as `(call=7)` at the
/// end of the error line (#343).
fn printed_call(text: &str) -> u64 {
    let opened = text
        .rfind("(call=")
        .unwrap_or_else(|| panic!("the error line carries no call: {text}"));
    let rest = &text[opened + "(call=".len()..];
    let (number, _) = rest
        .split_once(')')
        .unwrap_or_else(|| panic!("the call number is not closed: {text}"));
    number.parse().expect("a decimal call number")
}

/// The call number a daemon log line starts its message with (`call=7 ...`).
fn logged_call(line: &str) -> Option<u64> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix("call="))
        .and_then(|number| number.parse().ok())
}

/// A shutdown request that never reaches the daemon used to block the suite
/// forever in `child.wait()` (the failure inside `Sandbox::drop` after a
/// panicking test). The wait is bounded now and names what failed.
#[test]
fn shutdown_bounds_its_wait_when_the_daemon_cannot_be_reached() {
    let mut sandbox = Sandbox::new();
    let timeout = Duration::from_secs(1);
    sandbox.stop_timeout = timeout;
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let unreachable = sandbox.root.join("no-daemon");
    fs::create_dir_all(&unreachable).expect("unreachable config");

    support::assert_bounded_stop(|| sandbox.stop_daemon_at(&unreachable), timeout);
    assert!(sandbox.daemon.is_none(), "the handle must be consumed");
}

/// A daemon that accepts the control connection but never answers must not
/// hold the stop request: the request itself has a bound now.
#[cfg(unix)]
#[test]
fn a_silent_control_server_does_not_hold_the_shutdown_request() {
    use std::os::unix::net::UnixListener;

    let sandbox = Sandbox::new();
    // Bind the admin control socket (shutdown is an admin method) and never
    // accept or answer: the CLI connects, sends the request, and waits for a
    // reply that never comes.
    fs::create_dir_all(sandbox.data.join("run")).expect("run dir");
    let _listener = UnixListener::bind(sandbox.data.join("run").join("svcd-admin.sock"))
        .expect("bind admin control socket");
    let mut command = Command::new(&sandbox.svcd);
    command.arg("shutdown");
    sandbox.env(&mut command);

    let timeout = Duration::from_secs(1);
    let started = Instant::now();
    let error = support::run_bounded(&mut command, timeout)
        .expect_err("a request without a reply must be killed at the bound");

    assert!(
        started.elapsed() < timeout * 3,
        "the request wait must be bounded, took {:?}",
        started.elapsed()
    );
    assert!(
        error.contains("did not exit within"),
        "the error must name the bound: {error}"
    );
}

/// The failure that started the hang: a panicking test drops its sandbox while
/// unwinding. The Drop must stay bounded and must not panic again (a panic in
/// a destructor during unwind aborts the process and hides the real failure).
#[test]
fn dropping_a_sandbox_while_unwinding_stays_bounded() {
    let mut sandbox = Sandbox::new();
    sandbox.stop_timeout = Duration::from_secs(1);
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let moved = sandbox.root.join("config-moved");
    fs::rename(&sandbox.config, &moved).expect("move the config directory");

    let started = Instant::now();
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        // Own the sandbox in this frame so its Drop runs while unwinding.
        let _sandbox = sandbox;
        panic!("simulated test failure");
    }));

    assert!(outcome.is_err(), "the simulated failure must unwind");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "dropping the sandbox while unwinding must stay bounded, took {:?}",
        started.elapsed()
    );
}

/// `svc install` / `svc uninstall` cover both domains: a plugin package lands
/// under the plugin roots, a `kind: core` package under `data/cores`, and both
/// are removed by the generic verb.
#[test]
fn svc_install_and_uninstall_cover_plugins_and_core_packages() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[9u8; 32]);
    sandbox.write_key(&key);
    let demo = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let core = sandbox.write_package(
        "core-demo-1.0.0.spk",
        &core_package(&key, "core-demo", "1.0.0"),
    );
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_svc(&["install", demo.to_str().expect("utf8")]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&installed)
    );
    assert!(
        sandbox
            .data
            .join("plugins")
            .join("demo")
            .join("current")
            .is_file(),
        "svc install put the plugin in the plugin root"
    );
    let installed_core = sandbox.run_svc(&["install", core.to_str().expect("utf8")]);
    assert_eq!(
        installed_core.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&installed_core)
    );
    assert!(
        sandbox
            .data
            .join("cores")
            .join("core-demo")
            .join("current")
            .is_file(),
        "svc install routed kind: core into data/cores"
    );

    let removed_plugin = sandbox.run_svc(&["uninstall", "demo", "--purge"]);
    assert_eq!(
        removed_plugin.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&removed_plugin)
    );
    assert!(
        !sandbox.data.join("plugins").join("demo").exists(),
        "svc uninstall removed the plugin"
    );
    let removed_core = sandbox.run_svc(&["uninstall", "core-demo", "--purge"]);
    assert_eq!(
        removed_core.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&removed_core)
    );
    assert!(
        !sandbox.data.join("cores").join("core-demo").exists(),
        "svc uninstall removed the core package"
    );
}

/// `plugin install --core` accepts an unsigned system component only when
/// `allow_insecure_install` is on, and still routes it into data/cores.
#[test]
fn plugin_install_core_accepts_unsigned_when_allow_insecure_install_is_on() {
    let mut sandbox = Sandbox::new();
    fs::write(
        sandbox.config.join("svcd.conf"),
        format!(
            "bind = {}\nallow_insecure_install = true\n",
            support::free_bind()
        ),
    )
    .expect("write sandbox conf");
    let core = sandbox.write_package(
        "unsigned-core-1.0.0.spk",
        &unsigned_core_package("core-demo", "1.0.0"),
    );
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&["install", core.to_str().expect("utf8"), "--core"]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&installed.stdout),
        stderr(&installed)
    );
    assert!(
        sandbox
            .data
            .join("cores")
            .join("core-demo")
            .join("current")
            .is_file(),
        "unsigned core did not land in data/cores"
    );
    assert!(!sandbox.data.join("plugins").join("core-demo").exists());
}

#[test]
fn installs_lists_starts_and_uninstalls_a_plugin() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[9u8; 32]);
    sandbox.write_key(&key);
    let package = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&["install", package.to_str().expect("utf8")]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&installed)
    );
    assert!(String::from_utf8_lossy(&installed.stdout).contains("demo"));
    let plugin_dir = sandbox.data.join("plugins").join("demo");
    assert_eq!(
        fs::read(plugin_dir.join("config")).expect("config"),
        b"{}".to_vec()
    );

    let listed = sandbox.run_plugin(&["list"]);
    let text = String::from_utf8_lossy(&listed.stdout);
    assert!(text.contains("demo"), "{}", text);
    assert!(text.contains("plugin"), "{}", text);

    let svc_list = sandbox.run_svc(&["list"]);
    assert!(
        String::from_utf8_lossy(&svc_list.stdout).contains("demo"),
        "{}",
        String::from_utf8_lossy(&svc_list.stdout)
    );

    let status = sandbox.run_plugin(&["status", "demo", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    assert_eq!(json(&status)["summary"]["kind"], "plugin");

    let running = sandbox.start_and_wait("demo", Duration::from_secs(10));
    assert_eq!(running["summary"]["state"], "running", "{running}");

    let stopped = sandbox.run_plugin(&["stop", "demo"]);
    assert_eq!(stopped.status.code(), Some(0), "{}", stderr(&stopped));
    let stopped_status = sandbox.run_plugin(&["status", "demo", "--json"]);
    assert_eq!(json(&stopped_status)["summary"]["state"], "stopped");

    sandbox.shutdown();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let after_restart = sandbox.run_plugin(&["list"]);
    assert!(
        String::from_utf8_lossy(&after_restart.stdout).contains("demo"),
        "plugin did not survive daemon restart: {}",
        String::from_utf8_lossy(&after_restart.stdout)
    );

    let core = sandbox.run_plugin(&["status", "svc"]);
    assert_eq!(core.status.code(), Some(1));
    assert!(stderr(&core).contains("not a plugin"));

    let start_core = sandbox.run_plugin(&["start", "svc"]);
    assert_eq!(start_core.status.code(), Some(1));
    assert!(stderr(&start_core).contains("not a plugin"));

    assert_eq!(
        sandbox.run_plugin(&["start", "demo"]).status.code(),
        Some(0)
    );
    // A plugin's own data lives inside the plugin tree (`<dir>/data`); an
    // uninstall without --purge keeps it next to the config.
    fs::create_dir_all(plugin_dir.join("data")).expect("data dir");
    fs::write(plugin_dir.join("data").join("host_key"), b"key").expect("data file");
    let removed = sandbox.run_plugin(&["uninstall", "demo"]);
    assert_eq!(removed.status.code(), Some(0), "{}", stderr(&removed));
    assert_eq!(
        sandbox.run_plugin(&["where", "demo"]).status.code(),
        Some(1),
        "an uninstalled plugin keeps no location record"
    );
    assert!(!sandbox
        .run_plugin(&["list"])
        .stdout
        .windows(4)
        .any(|w| w == b"demo"));
    assert!(
        plugin_dir.join("config").is_file(),
        "uninstall without --purge must keep config"
    );
    assert!(
        plugin_dir.join("data").join("host_key").is_file(),
        "uninstall without --purge must keep the plugin's data"
    );

    let reinstalled = sandbox.run_plugin(&["install", package.to_str().expect("utf8")]);
    assert_eq!(
        reinstalled.status.code(),
        Some(0),
        "{}",
        stderr(&reinstalled)
    );
    let purged = sandbox.run_plugin(&["uninstall", "demo", "--purge"]);
    assert_eq!(purged.status.code(), Some(0), "{}", stderr(&purged));
    assert!(!plugin_dir.exists(), "--purge must remove the plugin tree");
}

/// The CLI wiring for both strategies: the daemon accepts the flag and both
/// installs succeed. The directory layout that `keep-old` / `replace` leave
/// behind is asserted by `plugin::tests::keep_old_keeps_both_versions_and_
/// replace_drops_the_old_one`, which does not spawn a daemon.
#[test]
fn keep_old_and_replace_strategies_are_accepted() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[10u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let v2 = sandbox.write_package("demo-1.1.0.spk", &package(&key, "1.1.0"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    assert_eq!(
        sandbox
            .run_plugin(&["install", v1.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        sandbox
            .run_plugin(&[
                "install",
                v2.to_str().expect("utf8"),
                "--strategy",
                "keep-old"
            ])
            .status
            .code(),
        Some(0)
    );

    let replace = sandbox.run_plugin(&[
        "install",
        v2.to_str().expect("utf8"),
        "--strategy",
        "replace",
    ]);
    assert_eq!(replace.status.code(), Some(0), "{}", stderr(&replace));
}

#[test]
fn a_failed_replace_restores_the_old_version() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[17u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package_config(&key, "1.0.0", b"one"));
    let v2 = sandbox.write_package("demo-1.1.0.spk", &package_config(&key, "1.1.0", b"two"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", v1.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );

    let plugin = sandbox.data.join("plugins").join("demo");
    let hash = plugin.join("config.template.sha256");
    assert!(hash.is_file(), "v1 should write the template hash");
    // Force copy_config to fail after the new version has been written and
    // current has switched: the hash path now cannot be written as a file.
    fs::remove_file(&hash).expect("remove hash");
    fs::create_dir_all(&hash).expect("create hash directory");

    let failed = sandbox.run_plugin(&[
        "install",
        v2.to_str().expect("utf8"),
        "--strategy",
        "replace",
    ]);
    assert_eq!(failed.status.code(), Some(1), "{}", stderr(&failed));

    assert_eq!(
        fs::read_to_string(plugin.join("current")).expect("current"),
        "1.0.0"
    );
    assert!(
        plugin.join("1.0.0").is_dir(),
        "old version was not restored"
    );
    assert!(
        !plugin.join("1.1.0").exists(),
        "failed new version was not removed"
    );
    assert_eq!(fs::read(plugin.join("config")).expect("config"), b"one");
    assert!(
        !fs::read_dir(&plugin)
            .expect("plugin dir")
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".backup-")),
        "failed replace left a backup directory"
    );
}

/// Windows refuses to rename a directory that a process still uses as its
/// working directory, and the daemon spawns a plugin (and its hooks) with the
/// version directory as cwd, so a core process that outlives the shell the
/// stop waited for keeps the old tree locked. An upgrade must not depend on
/// that rename (#389).
#[cfg(windows)]
#[test]
fn a_running_old_version_does_not_fail_the_replace_install() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[31u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package_config(&key, "1.0.0", b"one"));
    let v2 = sandbox.write_package("demo-1.1.0.spk", &package_config(&key, "1.1.0", b"two"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let install = sandbox.run_plugin(&["install", v1.to_str().expect("utf8")]);
    assert_eq!(install.status.code(), Some(0), "{}", stderr(&install));

    let plugin = sandbox.data.join("plugins").join("demo");
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_string());
    let mut holder = Command::new(Path::new(&system_root).join("System32").join("ping.exe"))
        .args(["-n", "30", "127.0.0.1"])
        .current_dir(plugin.join("1.0.0"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a program inside the old version");
    std::thread::sleep(Duration::from_millis(300));

    let replace = sandbox.run_plugin(&[
        "install",
        v2.to_str().expect("utf8"),
        "--strategy",
        "replace",
    ]);
    let _ = holder.kill();
    let _ = holder.wait();

    assert_eq!(replace.status.code(), Some(0), "{}", stderr(&replace));
    assert_eq!(
        fs::read_to_string(plugin.join("current")).expect("current"),
        "1.1.0"
    );
    assert!(plugin.join("1.1.0").is_dir());
    assert!(
        !fs::read_dir(&plugin)
            .expect("plugin dir")
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".backup-")),
        "a version change parks nothing"
    );

    // With the program gone the stale copy is prunable again: a leftover is a
    // warning, never a failed upgrade.
    let again = sandbox.run_plugin(&[
        "install",
        v2.to_str().expect("utf8"),
        "--strategy",
        "replace",
    ]);
    assert_eq!(again.status.code(), Some(0), "{}", stderr(&again));
    assert!(
        !plugin.join("1.0.0").exists(),
        "the next install prunes the version the first one could not"
    );
}

#[test]
fn default_install_strategy_is_replace() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[24u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let v2 = sandbox.write_package("demo-1.1.0.spk", &package(&key, "1.1.0"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", v1.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        sandbox
            .run_plugin(&["install", v2.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );
    let plugin = sandbox.data.join("plugins").join("demo");
    assert_eq!(
        fs::read_to_string(plugin.join("current")).expect("current"),
        "1.1.0"
    );
    assert!(plugin.join("1.1.0").is_dir());
    assert!(
        !plugin.join("1.0.0").exists(),
        "the default install must replace the old version"
    );
}

#[test]
fn an_invalid_package_leaves_the_installed_version_alone() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[11u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", v1.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );

    let mut bad = package(&key, "1.1.0");
    let needle = b"\"demo\"";
    let position = bad
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("name");
    bad[position + 1] = b'D';
    let bad = sandbox.write_package("bad-1.1.0.spk", &bad);
    let failed = sandbox.run_plugin(&["install", bad.to_str().expect("utf8")]);
    assert_eq!(failed.status.code(), Some(1), "{}", stderr(&failed));

    let plugin = sandbox.data.join("plugins").join("demo");
    assert_eq!(
        fs::read_to_string(plugin.join("current")).expect("current"),
        "1.0.0"
    );
    assert!(plugin.join("1.0.0").is_dir());
    assert!(!plugin.join("1.1.0").exists());
}

#[test]
fn rejects_a_plugin_id_that_belongs_to_a_core_service() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[13u8; 32]);
    sandbox.write_key(&key);
    sandbox.write_core("demo");
    let package = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let output = sandbox.run_plugin(&["install", package.to_str().expect("utf8")]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    // The registry owns the collision and names both sides (#260).
    assert!(
        stderr(&output).contains("duplicate service id"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn running_upgrade_keeps_old_until_restart_and_replace_restarts_it() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[12u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let v2 = sandbox.write_package("demo-1.1.0.spk", &package(&key, "1.1.0"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", v1.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        sandbox.run_plugin(&["start", "demo"]).status.code(),
        Some(0)
    );

    assert_eq!(
        sandbox
            .run_plugin(&[
                "install",
                v2.to_str().expect("utf8"),
                "--strategy",
                "keep-old"
            ])
            .status
            .code(),
        Some(0)
    );
    let plugin = sandbox.data.join("plugins").join("demo");
    assert_eq!(
        fs::read_to_string(plugin.join("current")).expect("current"),
        "1.1.0"
    );
    let running = sandbox.wait_for_state("demo", "running", Duration::from_secs(10));
    assert_eq!(running["summary"]["version"], "1.1.0", "{running}");
    assert!(plugin.join("1.0.0").is_dir());

    assert_eq!(sandbox.run_plugin(&["stop", "demo"]).status.code(), Some(0));
    assert_eq!(
        sandbox.run_plugin(&["start", "demo"]).status.code(),
        Some(0)
    );

    let replace = sandbox.run_plugin(&[
        "install",
        v2.to_str().expect("utf8"),
        "--strategy",
        "replace",
    ]);
    assert_eq!(replace.status.code(), Some(0), "{}", stderr(&replace));
    assert!(!plugin.join("1.0.0").is_dir());
    // Replace stops the process to swap the files, and puts it back: a plugin
    // the operator was running must still be running when the upgrade returns
    // (#477).
    let restarted = sandbox.wait_for_state("demo", "running", Duration::from_secs(10));
    assert_eq!(restarted["summary"]["version"], "1.1.0", "{restarted}");
}

/// The restart after a replace install follows the process that was there, not
/// autostart: a plugin the operator left stopped stays stopped, even though a
/// fresh install is `enabled` (#477).
#[test]
fn a_stopped_plugin_stays_stopped_after_replace() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[13u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let v2 = sandbox.write_package("demo-1.1.0.spk", &package(&key, "1.1.0"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let install = sandbox.run_plugin(&["install", v1.to_str().expect("utf8")]);
    assert_eq!(install.status.code(), Some(0), "{}", stderr(&install));
    let before = sandbox.run_plugin(&["status", "demo", "--json"]);
    assert_eq!(json(&before)["summary"]["state"], "stopped");

    let replace = sandbox.run_plugin(&[
        "install",
        v2.to_str().expect("utf8"),
        "--strategy",
        "replace",
    ]);
    assert_eq!(replace.status.code(), Some(0), "{}", stderr(&replace));
    std::thread::sleep(Duration::from_millis(500));
    let after = sandbox.run_plugin(&["status", "demo", "--json"]);
    assert_eq!(json(&after)["summary"]["state"], "stopped");
}

#[test]
fn config_flow_copies_prints_exports_and_preserves_on_upgrade() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[14u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package_config(&key, "1.0.0", b"one"));
    let v2 = sandbox.write_package("demo-1.1.0.spk", &package_config(&key, "1.1.0", b"two"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", v1.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );
    let plugin = sandbox.data.join("plugins").join("demo");
    assert_eq!(fs::read(plugin.join("config")).expect("config"), b"one");

    let printed = sandbox.run_plugin(&["editconfig", "demo", "--print"]);
    assert_eq!(printed.status.code(), Some(0), "{}", stderr(&printed));
    assert_eq!(&printed.stdout, b"one");

    let config_out = sandbox.root.join("demo.config");
    let exported = sandbox.run_plugin(&[
        "export",
        "demo",
        "--config-only",
        "--out",
        config_out.to_str().expect("utf8"),
    ]);
    assert_eq!(exported.status.code(), Some(0), "{}", stderr(&exported));
    assert_eq!(fs::read(&config_out).expect("config export"), b"one");

    let full_out = sandbox.root.join("demo.spkb");
    let full = sandbox.run_plugin(&["export", "demo", "--out", full_out.to_str().expect("utf8")]);
    assert_eq!(full.status.code(), Some(0), "{}", stderr(&full));
    let names = tar_names(&fs::read(&full_out).expect("spkb"));
    assert_eq!(names.first().map(String::as_str), Some("backup.json"));
    assert!(names.iter().any(|name| name == "plugin.spk"), "{names:?}");
    assert!(names.iter().any(|name| name == "config"), "{names:?}");

    assert_eq!(
        sandbox
            .run_plugin(&["install", v2.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(fs::read(plugin.join("config")).expect("config"), b"one");
    assert_eq!(
        fs::read(plugin.join("config.new")).expect("config.new"),
        b"two"
    );

    let imported = sandbox.run_plugin(&["import", full_out.to_str().expect("utf8"), "--no-config"]);
    assert_eq!(imported.status.code(), Some(0), "{}", stderr(&imported));
    assert_eq!(
        fs::read_to_string(plugin.join("current")).expect("current"),
        "1.0.0"
    );

    let core = sandbox.run_plugin(&["export", "svc"]);
    assert_eq!(core.status.code(), Some(1));

    let spk = sandbox.run_plugin(&["import", v1.to_str().expect("utf8"), "--force"]);
    assert_eq!(spk.status.code(), Some(0), "{}", stderr(&spk));
}

#[test]
fn bundles_a_directory_into_a_working_signed_package() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[15u8; 32]);
    sandbox.write_key(&key);
    let source = sandbox.root.join("demo");
    let (script_name, data) = platform_exec();
    let exec = source.join("payload/bin").join(script_name);
    fs::create_dir_all(exec.parent().expect("exec parent")).expect("source");
    fs::write(&exec, &data).expect("exec");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let key_path = sandbox.root.join("bundle.key");
    fs::write(&key_path, pem_from_private(&key)).expect("key");

    let output = sandbox.run_plugin_in(
        &sandbox.root,
        &[
            "bundle",
            "demo",
            "--key",
            key_path.to_str().expect("key path"),
            "--key-id",
            "test",
            "--version",
            "1.0.0",
            "--desc",
            "bundled demo",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    // The default artifact name carries the entire target triple, not just the
    // arch: x86_64 is shared by the musl and gnu packages.
    let package_name = format!("demo-1.0.0-{}.spk", target());
    let package = sandbox.root.join(&package_name);
    assert!(package.is_file(), "missing {}", package.display());
    assert!(
        String::from_utf8_lossy(&output.stdout).contains(&package_name),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    assert!(sandbox
        .data
        .join("plugins")
        .join("demo")
        .join("1.0.0")
        .join("payload/bin")
        .join(script_name)
        .is_file());
}

#[test]
fn verify_reports_a_signed_package_without_installing_it() {
    let sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[17u8; 32]);
    sandbox.write_key(&key);
    let bytes = package(&key, "1.0.0");
    let package = sandbox.write_package("demo-1.0.0.spk", &bytes);

    let output = sandbox.run_plugin(&["verify", package.to_str().expect("package"), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).expect("verify json");
    assert_eq!(value["ok"], true);
    assert_eq!(value["file"], "demo-1.0.0.spk");
    assert_eq!(value["name"], "demo");
    assert_eq!(value["version"], "1.0.0");
    assert_eq!(value["platform"], target());
    assert_eq!(value["schema"], 1u64);
    assert_eq!(value["size"], bytes.len() as u64);
    assert_eq!(value["sha256"], hex_sha256(&bytes));
    assert_eq!(value["capabilities"], json!([]));
    assert_eq!(value["compat"], Value::Null);
    assert_eq!(value["signature"]["state"], "valid");
    assert_eq!(value["signature"]["keyId"], "test");
    assert_eq!(value["signature"]["trusted"], true);
    assert_eq!(value["host"]["matchesHost"], true);
    assert_eq!(value["host"]["device"], Value::Null);
    assert_eq!(value["host"]["interpreter"], Value::Null);
    assert_eq!(value["files"], 2u64);
    assert!(
        !sandbox.data.join("plugins").join("demo").exists(),
        "verify must not install the package"
    );
}

#[test]
fn verify_tells_a_manifest_author_that_started_must_be_idempotent() {
    let sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[39u8; 32]);
    sandbox.write_key(&key);
    let (exec, exec_data, started, started_data) = gate_scripts(false);
    let manifest = gate_manifest(&exec, &exec_data, &started, &started_data, "start");
    let bytes = package_with_manifest(
        &key,
        &manifest,
        &[
            (exec.as_str(), exec_data.as_slice(), 0o755),
            (started.as_str(), started_data.as_slice(), 0o755),
        ],
    );
    let package = sandbox.write_package("gate-1.0.0.spk", &bytes);
    let output = sandbox.run_plugin(&["verify", package.to_str().expect("package")]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("idempotent"), "{text}");
}

#[test]
fn verify_reports_capabilities_and_compat() {
    let sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[19u8; 32]);
    sandbox.write_key(&key);
    fs::write(sandbox.config.join("compat.conf"), "device = sr6110\n").expect("marker");

    let (name, data) = platform_exec();
    let path = format!("payload/bin/{}", name);
    let files = [(path.as_str(), data.as_slice(), 0o755u32)];
    let interpreter = if cfg!(windows) {
        json!({"name": "cmd", "args": ["/C"]})
    } else {
        json!({"name": "sh"})
    };
    let manifest = json!({
        "schema": 1,
        "id": "caps",
        "name": "caps",
        "version": "1.0.0",
        "desc": "capability package",
        "platform": target(),
        "protocol": 1,
        "exec": {"path": path.clone(), "args": [], "ready": "notify"},
        "interpreter": interpreter,
        "capabilities": [
            {"name": "status", "desc": "status", "inputSchema": {"type": "object"}},
            {"name": "up", "desc": "up", "inputSchema": {"type": "object"}}
        ],
        "compat": {"devices": ["sr6110"]},
        "files": [{
            "path": path,
            "size": data.len(),
            "sha256": hex_sha256(&data),
            "mode": 0o755
        }]
    });
    let bytes = package_with_manifest(&key, &manifest, &files);
    let package = sandbox.write_package("caps-1.0.0.spk", &bytes);

    let output = sandbox.run_plugin(&["verify", package.to_str().expect("package"), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).expect("verify json");
    assert_eq!(value["id"], "caps");
    assert_eq!(value["name"], "caps");
    assert_eq!(value["displayName"], "caps");
    assert_eq!(value["capabilities"], json!(["status", "up"]));
    assert_eq!(
        value["warnings"],
        json!([
            "capability status has no effect; treating it as write",
            "capability up has no effect; treating it as write"
        ])
    );
    assert_eq!(value["compat"], json!(["sr6110"]));
    assert_eq!(value["schema"], 1u64);
    assert_eq!(value["signature"]["trusted"], true);
    assert_eq!(value["host"]["matchesHost"], true);
    assert_eq!(value["host"]["device"], "sr6110");
    assert!(
        value["host"]["interpreter"].as_str().is_some(),
        "declared interpreter should resolve: {value}"
    );

    let human = sandbox.run_plugin(&["verify", package.to_str().expect("package")]);
    assert_eq!(human.status.code(), Some(0), "{}", stderr(&human));
    let text = String::from_utf8_lossy(&human.stdout);
    assert!(
        text.contains("warning: capability status has no effect; treating it as write"),
        "{text}"
    );
    assert!(
        text.contains("warning: capability up has no effect; treating it as write"),
        "{text}"
    );
}

#[test]
fn verify_separates_untrusted_keys_from_a_tampered_package() {
    let sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[18u8; 32]);
    let mut bytes = package(&key, "1.0.0");
    let package = sandbox.write_package("demo-1.0.0.spk", &bytes);

    let unknown = sandbox.run_plugin(&["verify", package.to_str().expect("package"), "--json"]);
    assert_eq!(unknown.status.code(), Some(0), "{}", stderr(&unknown));
    let value: Value = serde_json::from_slice(&unknown.stdout).expect("verify json");
    assert_eq!(value["ok"], true);
    // No key in trust.d means nothing was verified; claiming `valid` here would
    // let a gate publish a package whose signature was never checked.
    assert_eq!(value["signature"]["state"], "unknown-key");
    assert_eq!(value["signature"]["keyId"], "test");
    assert_eq!(value["signature"]["trusted"], false);

    sandbox.write_key(&key);
    // A valid JSON edit with the wrong bytes: the manifest signature no longer
    // matches, even though the package still parses.
    let marker = b"test plugin";
    let offset = bytes
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("manifest desc");
    bytes[offset] = b'u';
    let tampered = sandbox.write_package("tampered-1.0.0.spk", &bytes);
    let output = sandbox.run_plugin(&["verify", tampered.to_str().expect("package"), "--json"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).expect("verify failure json");
    assert_eq!(value["ok"], false);
    assert_eq!(value["file"], "tampered-1.0.0.spk");
    assert!(
        value["error"]
            .as_str()
            .expect("error string")
            .contains("signature is invalid"),
        "{value}"
    );
}

#[test]
fn verify_checks_the_signature_against_an_explicit_public_key() {
    let sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[23u8; 32]);
    let mut bytes = package(&key, "1.0.0");
    let package = sandbox.write_package("demo-1.0.0.spk", &bytes);
    let pubkey = sandbox.root.join("explicit.pub");
    fs::write(&pubkey, pem_from_public(&key.verifying_key().to_bytes())).expect("write pubkey");

    // The key is not in trust.d, so `trusted` stays false — but supplying it
    // lets verify check the cryptography instead of giving up.
    let output = sandbox.run_plugin(&[
        "verify",
        package.to_str().expect("package"),
        "--json",
        "--pubkey",
        pubkey.to_str().expect("pubkey"),
    ]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).expect("verify json");
    assert_eq!(value["signature"]["state"], "valid");
    assert_eq!(value["signature"]["trusted"], false);

    // With the key supplied, a tampered manifest is a hard failure rather than
    // an unknown-key shrug.
    let marker = b"test plugin";
    let offset = bytes
        .windows(marker.len())
        .position(|window| window == marker)
        .expect("manifest desc");
    bytes[offset] = b'u';
    let tampered = sandbox.write_package("tampered-1.0.0.spk", &bytes);
    let output = sandbox.run_plugin(&[
        "verify",
        tampered.to_str().expect("package"),
        "--json",
        "--pubkey",
        pubkey.to_str().expect("pubkey"),
    ]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).expect("verify failure json");
    assert!(
        value["error"]
            .as_str()
            .expect("error string")
            .contains("signature is invalid"),
        "{value}"
    );
}

#[test]
fn verify_reports_a_foreign_platform_as_a_host_fact() {
    let sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[20u8; 32]);
    sandbox.write_key(&key);

    let (name, data) = script();
    let path = format!("payload/bin/{}", name);
    let files = [(path.as_str(), data.as_slice(), 0o755u32)];
    let manifest = json!({
        "schema": 1,
        "id": "foreign",
        "name": "foreign",
        "version": "1.0.0",
        "desc": "other platform",
        "platform": other_target(),
        "protocol": 1,
        "exec": {"path": path.clone(), "args": [], "ready": "notify"},
        "files": [{
            "path": path,
            "size": data.len(),
            "sha256": hex_sha256(&data),
            "mode": 0o755
        }]
    });
    let bytes = package_with_manifest(&key, &manifest, &files);
    let package = sandbox.write_package("foreign-1.0.0.spk", &bytes);

    let output = sandbox.run_plugin(&["verify", package.to_str().expect("package"), "--json"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let value: Value = serde_json::from_slice(&output.stdout).expect("verify json");
    assert_eq!(value["ok"], true);
    assert_eq!(value["platform"], other_target());
    assert_eq!(value["signature"]["trusted"], true);
    assert_eq!(value["host"]["matchesHost"], false);
}

#[test]
fn bundle_refuses_missing_keys_ambiguous_execs_and_symlinks() {
    let sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[16u8; 32]);
    let key_path = sandbox.root.join("bundle.key");
    fs::write(&key_path, pem_from_private(&key)).expect("key");
    let source = sandbox.root.join("demo");
    let (name, data) = platform_exec();
    let exec = source.join("payload/bin").join(name);
    fs::create_dir_all(exec.parent().expect("exec parent")).expect("source");
    fs::write(&exec, &data).expect("exec");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let out = sandbox.root.join("out.spk");

    let no_key = sandbox.run_plugin(&[
        "bundle",
        source.to_str().expect("source"),
        "-o",
        out.to_str().expect("out"),
        "--id",
        "demo",
    ]);
    assert_eq!(no_key.status.code(), Some(1), "{}", stderr(&no_key));
    assert!(stderr(&no_key).contains("--key"), "{}", stderr(&no_key));
    assert!(!out.exists());

    let second = if cfg!(windows) {
        source.join("payload/bin/other.cmd")
    } else {
        source.join("payload/bin/other")
    };
    fs::write(&second, b"other").expect("second exec");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&second, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let ambiguous = sandbox.run_plugin(&[
        "bundle",
        source.to_str().expect("source"),
        "--key",
        key_path.to_str().expect("key"),
        "-o",
        out.to_str().expect("out"),
        "--id",
        "demo",
    ]);
    assert_eq!(ambiguous.status.code(), Some(1), "{}", stderr(&ambiguous));
    assert!(
        stderr(&ambiguous).contains("multiple executable candidates"),
        "{}",
        stderr(&ambiguous)
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link = source.join("payload/bin/alias");
        let _ = fs::remove_file(&link);
        symlink(&exec, &link).expect("symlink");
        let output = sandbox.run_plugin(&[
            "bundle",
            source.to_str().expect("source"),
            "--key",
            key_path.to_str().expect("key"),
            "-o",
            out.to_str().expect("out"),
            "--id",
            "demo",
        ]);
        assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
        assert!(
            stderr(&output).contains("symbolic links are not allowed"),
            "{}",
            stderr(&output)
        );
    }
}

fn hook_body(kind: &str) -> Vec<u8> {
    #[cfg(windows)]
    {
        format!(
            "@echo off\r\necho %SVCD_PLUGIN_ID% %SVCD_PLUGIN_VERSION% %SVCD_ACTION%>\"%SVCD_DATA_DIR%\\{kind}.txt\"\r\necho hook-stdout\r\n"
        )
        .into_bytes()
    }
    #[cfg(unix)]
    {
        format!(
            "#!/bin/sh\nprintf '%s %s %s\\n' \"$SVCD_PLUGIN_ID\" \"$SVCD_PLUGIN_VERSION\" \"$SVCD_ACTION\" > \"$SVCD_DATA_DIR/{kind}.txt\"\necho hook-stdout\n"
        )
        .into_bytes()
    }
}

fn failing_hook_body() -> Vec<u8> {
    #[cfg(windows)]
    {
        b"@echo off\r\nexit /b 3\r\n".to_vec()
    }
    #[cfg(unix)]
    {
        b"#!/bin/sh\nexit 3\n".to_vec()
    }
}

fn package_with_hooks(
    key: &SigningKey,
    version: &str,
    post: Option<&[u8]>,
    pre: Option<&[u8]>,
) -> Vec<u8> {
    let (name, exec) = script();
    let exec_path = format!("payload/bin/{}", name);
    let config = b"{}".to_vec();
    let extension = if cfg!(windows) { "cmd" } else { "sh" };
    let mut files: Vec<(String, Vec<u8>, u32)> = vec![
        (exec_path.clone(), exec, 0o755),
        ("config/config".to_string(), config, 0o644),
    ];
    let mut hooks = serde_json::Map::new();
    if let Some(body) = post {
        let path = format!("hooks/post-install.{}", extension);
        files.push((path.clone(), body.to_vec(), 0o755));
        hooks.insert("postInstall".into(), json!(path));
    }
    if let Some(body) = pre {
        let path = format!("hooks/pre-remove.{}", extension);
        files.push((path.clone(), body.to_vec(), 0o755));
        hooks.insert("preRemove".into(), json!(path));
    }
    let entries: Vec<Value> = files
        .iter()
        .map(|(path, data, mode)| {
            json!({
                "path": path,
                "size": data.len(),
                "sha256": hex_sha256(data),
                "mode": mode
            })
        })
        .collect();
    let mut manifest = json!({
        "schema": 1,
        "id": "demo",
        "name": "demo",
        "version": version,
        "desc": "test plugin",
        "platform": target(),
        "protocol": 1,
        "exec": {"path": exec_path, "args": [], "ready": "notify"},
        "config": "config/config",
        "files": entries
    });
    if !hooks.is_empty() {
        manifest["hooks"] = Value::Object(hooks);
    }
    let manifest = serde_json::to_vec(&manifest).expect("manifest");
    let signature =
        json!({"alg":"ed25519","keyId":"test","sig":BASE64.encode(key.sign(&manifest).to_bytes())});
    let signature = serde_json::to_vec(&signature).expect("signature");
    let mut tar = Vec::new();
    tar.extend_from_slice(&header("manifest.json", manifest.len(), 0o644));
    tar.extend_from_slice(&manifest);
    tar.extend(std::iter::repeat_n(0, padding(manifest.len())));
    tar.extend_from_slice(&header("signature.json", signature.len(), 0o644));
    tar.extend_from_slice(&signature);
    tar.extend(std::iter::repeat_n(0, padding(signature.len())));
    for (path, data, mode) in files {
        tar.extend_from_slice(&header(&path, data.len(), mode));
        tar.extend_from_slice(&data);
        tar.extend(std::iter::repeat_n(0, padding(data.len())));
    }
    tar.extend(std::iter::repeat_n(0, 1024));
    tar
}

/// A tool-only package whose one capability is a declarative post-install
/// call. `failing = true` makes the capability exit non-zero so the install
/// transaction must roll back the package files.
fn package_with_post_install_call(
    key: &SigningKey,
    version: &str,
    failing: bool,
) -> Vec<u8> {
    let (exec_name, exec_data) = platform_exec();
    let exec_path = format!("payload/bin/{exec_name}");
    let extension = if cfg!(windows) { "cmd" } else { "sh" };
    let hook_path = format!("hooks/post-install-call.{extension}");
    let hook_data: Vec<u8> = if cfg!(windows) {
        if failing {
            b"@echo off\r\nexit /b 3\r\n".to_vec()
        } else {
            b"@echo off\r\necho {\"ok\":true}>\"%SVCD_TEMP_DIR%\\post-install-call.txt\"\r\necho {\"ok\":true}\r\n".to_vec()
        }
    } else if failing {
        b"#!/bin/sh\nexit 3\n".to_vec()
    } else {
        b"#!/bin/sh\nprintf '{\"ok\":true}' > \"$SVCD_TEMP_DIR/post-install-call.txt\"\nprintf '{\"ok\":true}'\n".to_vec()
    };
    let interpreter = if cfg!(windows) {
        json!({"name": "cmd", "args": ["/C"]})
    } else {
        json!({"name": "sh"})
    };
    let files = vec![
        (
            exec_path.clone(),
            exec_data.clone(),
            0o755,
        ),
        (hook_path.clone(), hook_data.clone(), 0o755),
    ];
    let entries: Vec<Value> = files
        .iter()
        .map(|(path, data, mode)| {
            json!({
                "path": path,
                "size": data.len(),
                "sha256": hex_sha256(data),
                "mode": mode
            })
        })
        .collect();
    let manifest = json!({
        "schema": 1,
        "id": "caller",
        "name": "caller",
        "version": version,
        "desc": "post-install call test plugin",
        "platform": target(),
        "protocol": 1,
        "modes": ["tool"],
        "exec": {"path": exec_path, "args": [], "ready": "exec"},
        "interpreter": interpreter,
        "capabilities": [{
            "name": "ping",
            "desc": "post-install ping",
            "inputSchema": {"type": "object"},
            "hook": {"path": hook_path, "timeout": 10}
        }],
        "hooks": {"postInstall": [{
            "call": "ping",
            "arguments": {"source": "post-install"}
        }]},
        "files": entries
    });
    package_with_manifest(
        key,
        &manifest,
        &[
            (exec_path.as_str(), exec_data.as_slice(), 0o755),
            (hook_path.as_str(), hook_data.as_slice(), 0o755),
        ],
    )
}

#[test]
fn post_install_call_runs_without_hooks_opt_in() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[22u8; 32]);
    sandbox.write_key(&key);
    let package = sandbox.write_package(
        "caller-1.0.0.spk",
        &package_with_post_install_call(&key, "1.0.0", false),
    );
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
    assert!(
        fs::read_to_string(sandbox.data.join("temp").join("post-install-call.txt")).is_ok(),
        "the post-install call must have run the capability hook (daemon: {}; hooks: {})",
        sandbox.daemon_log(),
        fs::read_to_string(sandbox.logs.join("caller-hooks.log")).unwrap_or_default()
    );
}

#[test]
fn post_install_call_failure_rolls_back_package_files() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[23u8; 32]);
    sandbox.write_key(&key);
    let package = sandbox.write_package(
        "caller-1.0.0.spk",
        &package_with_post_install_call(&key, "1.0.0", true),
    );
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);
    assert!(
        !installed.status.success(),
        "a failing post-install call must fail the install"
    );
    let plugin = sandbox.data.join("plugins").join("caller");
    assert!(
        !plugin.join("current").exists() && !plugin.join("1.0.0").exists(),
        "the failed install must roll back the version tree and pointer"
    );
}

fn read_marker(sandbox: &Sandbox, name: &str) -> String {
    fs::read_to_string(sandbox.data.join(name)).unwrap_or_else(|error| {
        panic!(
            "marker {} was not written: {} (daemon: {})",
            sandbox.data.join(name).display(),
            error,
            sandbox.daemon_log()
        )
    })
}

#[test]
fn install_and_uninstall_run_the_declared_hooks() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[21u8; 32]);
    sandbox.write_key(&key);
    let post = hook_body("post-install");
    let pre = hook_body("pre-remove");
    let package = sandbox.write_package(
        "demo-1.0.0.spk",
        &package_with_hooks(&key, "1.0.0", Some(&post), Some(&pre)),
    );
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&["install", package.to_str().expect("utf8")]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&installed)
    );
    assert_eq!(
        read_marker(&sandbox, "post-install.txt").trim(),
        "demo 1.0.0 post-install"
    );
    // ADR-0022: hook output is labelled `hook:<id>` in `<id>-hooks.log`.
    let hooks_log = sandbox.logs.join("demo-hooks.log");
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    let text = loop {
        let text = fs::read_to_string(&hooks_log).unwrap_or_default();
        if text.contains("hook-stdout") {
            break text;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "hook output did not reach {}: {}",
            hooks_log.display(),
            text
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        text.lines()
            .any(|line| line.contains(" INFO  hook:demo ") && line.ends_with("hook-stdout")),
        "{text}"
    );

    let removed = sandbox.run_plugin(&["uninstall", "demo"]);
    assert_eq!(
        removed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&removed)
    );
    assert_eq!(
        read_marker(&sandbox, "pre-remove.txt").trim(),
        "demo 1.0.0 pre-remove"
    );
}

#[test]
fn a_failing_post_install_rolls_back_a_replace() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[22u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let failing = failing_hook_body();
    let v2 = sandbox.write_package(
        "demo-1.1.0.spk",
        &package_with_hooks(&key, "1.1.0", Some(&failing), None),
    );
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", v1.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );

    let failed = sandbox.run_plugin(&["install", v2.to_str().expect("utf8")]);
    assert_eq!(failed.status.code(), Some(1), "{}", stderr(&failed));
    assert!(
        stderr(&failed).contains("post-install"),
        "{}",
        stderr(&failed)
    );

    // #343: the rejected install hands back a call number, and the daemon's
    // log carries that same number on both ends of the attempt. The install
    // just before it succeeded, so one request, one number, in arrival order.
    let failed_call = printed_call(&stderr(&failed));
    let svcd_log = fs::read_to_string(sandbox.logs.join("svcd.log")).unwrap_or_default();
    let installed_line = svcd_log
        .lines()
        .find(|line| line.ends_with("plugin demo 1.0.0 installed (now)"))
        .unwrap_or_else(|| panic!("no install line in svcd.log:\n{svcd_log}"));
    let installed_call =
        logged_call(installed_line).expect("the install line carries its call number");
    assert_eq!(
        failed_call,
        installed_call + 1,
        "consecutive requests get consecutive numbers:\n{svcd_log}"
    );
    assert!(
        svcd_log.lines().any(|line| {
            logged_call(line) == Some(failed_call) && line.contains("install failed:")
        }),
        "no `call={failed_call} install failed:` line in svcd.log:\n{svcd_log}"
    );

    let plugin = sandbox.data.join("plugins").join("demo");
    assert_eq!(
        fs::read_to_string(plugin.join("current")).expect("current"),
        "1.0.0"
    );
    assert!(plugin.join("1.0.0").is_dir());
    assert!(
        !plugin.join("1.1.0").exists(),
        "failed new version was not removed"
    );
}

#[test]
fn a_failing_post_install_gets_no_hook_specific_rollback_from_keep_old() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[23u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let failing = failing_hook_body();
    let v2 = sandbox.write_package(
        "demo-1.1.0.spk",
        &package_with_hooks(&key, "1.1.0", Some(&failing), None),
    );
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", v1.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );

    let failed = sandbox.run_plugin(&[
        "install",
        v2.to_str().expect("utf8"),
        "--strategy",
        "keep-old",
    ]);
    assert_eq!(failed.status.code(), Some(1), "{}", stderr(&failed));

    // keep-old keeps both versions and switches current; rollback policy is the
    // strategy's, not the post-install hook's.
    let plugin = sandbox.data.join("plugins").join("demo");
    assert_eq!(
        fs::read_to_string(plugin.join("current")).expect("current"),
        "1.1.0"
    );
    assert!(plugin.join("1.0.0").is_dir());
    assert!(plugin.join("1.1.0").is_dir());
}

#[test]
fn installs_and_supervises_a_script_service_with_lifecycle() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[25u8; 32]);
    sandbox.write_key(&key);
    let (exec, data) = clock_script();
    let manifest = clock_manifest(exec, &data);
    let bytes = package_with_manifest(&key, &manifest, &[(exec, &data, 0o755)]);
    let package = sandbox.write_package("clock-1.0.0.spk", &bytes);

    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));

    let started = sandbox.run_plugin(&["start", "clock"]);
    assert_eq!(started.status.code(), Some(0), "{}", stderr(&started));

    let value = sandbox.wait_for_state("clock", "running", Duration::from_secs(10));
    assert!(
        value["details"]["probe"]
            .as_str()
            .unwrap_or("")
            .contains("clock ok"),
        "{value}"
    );

    let stopped = sandbox.run_plugin(&["stop", "clock"]);
    assert_eq!(stopped.status.code(), Some(0), "{}", stderr(&stopped));
    // The stop action wrote next to itself: the install directory is the one
    // tree a plugin is given (#312), not the daemon's data root.
    assert!(
        sandbox
            .data
            .join("plugins")
            .join("clock")
            .join("clock.stopped")
            .is_file(),
        "stop action did not run: {}",
        sandbox.daemon_log()
    );
}

fn install_gate(sandbox: &mut Sandbox, key: &SigningKey, mode: &str, failing_started: bool) {
    let (exec, exec_data, started, started_data) = gate_scripts(failing_started);
    let manifest = gate_manifest(&exec, &exec_data, &started, &started_data, mode);
    install_gate_manifest(
        sandbox,
        key,
        &manifest,
        &exec,
        &exec_data,
        &started,
        &started_data,
    );
}

fn install_gate_manifest(
    sandbox: &mut Sandbox,
    key: &SigningKey,
    manifest: &Value,
    exec: &str,
    exec_data: &[u8],
    started: &str,
    started_data: &[u8],
) {
    let bytes = package_with_manifest(
        key,
        manifest,
        &[(exec, exec_data, 0o755), (started, started_data, 0o755)],
    );
    let package = sandbox.write_package("gate-1.0.0.spk", &bytes);
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));
}

#[test]
fn the_started_action_runs_before_the_service_is_running() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[31u8; 32]);
    sandbox.write_key(&key);
    install_gate(&mut sandbox, &key, "start", false);
    let events = events_path(&sandbox);

    let started_at = Instant::now();
    let start = sandbox.run_plugin(&["start", "gate"]);
    assert_eq!(start.status.code(), Some(0), "{}", stderr(&start));
    // The action gates the start: the call cannot return before it ended.
    assert!(
        started_at.elapsed() < Duration::from_secs(15),
        "the start waited out its whole window"
    );
    let lines = event_lines(&events);
    assert!(lines.iter().any(|line| line == "started"), "{lines:?}");
    let value = sandbox.wait_for_state("gate", "running", Duration::from_secs(10));
    assert_eq!(value["summary"]["state"], "running", "{value}");

    // Every spawn runs it again, including an explicit restart.
    let restarted = sandbox.run_plugin(&["restart", "gate"]);
    assert_eq!(restarted.status.code(), Some(0), "{}", stderr(&restarted));
    let lines = wait_for_event(
        &sandbox,
        &events,
        |lines| lines.iter().filter(|line| *line == "started").count() >= 2,
        Duration::from_secs(10),
    );
    assert_eq!(
        lines.iter().filter(|line| *line == "started").count(),
        2,
        "{lines:?}"
    );

    let stopped = sandbox.run_plugin(&["stop", "gate"]);
    assert_eq!(stopped.status.code(), Some(0), "{}", stderr(&stopped));
    // A user stop reports `stop`, and an instance that was alive has no exit
    // code to report.
    let lines = wait_for_event(
        &sandbox,
        &events,
        |lines| lines.iter().any(|line| line == "stop:stop:none"),
        Duration::from_secs(10),
    );
    assert!(
        lines.iter().any(|line| line == "stop:stop:none"),
        "{lines:?}"
    );
}

#[test]
fn a_failing_started_action_fails_the_start_and_runs_stop() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[32u8; 32]);
    sandbox.write_key(&key);
    install_gate(&mut sandbox, &key, "start", true);

    let started_at = Instant::now();
    let start = sandbox.run_plugin(&["start", "gate"]);
    assert_ne!(start.status.code(), Some(0), "{}", stderr(&start));
    assert!(
        stderr(&start).contains("started action"),
        "the failure must name the action: {}",
        stderr(&start)
    );
    // The reason comes back at once; the request does not wait out the window.
    assert!(
        started_at.elapsed() < Duration::from_secs(15),
        "a failed start waited out its whole window"
    );

    let events = events_path(&sandbox);
    let lines = wait_for_event(
        &sandbox,
        &events,
        |lines| lines.iter().any(|line| line == "stop:start-failed:none"),
        Duration::from_secs(10),
    );
    assert!(
        lines.iter().any(|line| line == "started-failed"),
        "{lines:?}"
    );
    let status = sandbox.status("gate");
    assert_ne!(status["summary"]["state"], "running", "{status}");
}

#[test]
fn a_crash_reports_the_crash_reason() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[33u8; 32]);
    sandbox.write_key(&key);
    install_gate(&mut sandbox, &key, "crash", false);
    let events = events_path(&sandbox);

    let start = sandbox.run_plugin(&["start", "gate"]);
    assert_eq!(start.status.code(), Some(0), "{}", stderr(&start));
    let lines = wait_for_event(
        &sandbox,
        &events,
        |lines| lines.iter().any(|line| line == "stop:crash:1"),
        Duration::from_secs(15),
    );
    assert!(lines.iter().any(|line| line == "stop:crash:1"), "{lines:?}");
}

#[test]
fn a_failed_start_action_reports_start_failed_to_the_stop_hook() {
    // The stop action spawns before the machine settles the failure, so this
    // reason cannot come from the machine's cause (#341).
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[36u8; 32]);
    sandbox.write_key(&key);
    let (exec, exec_data, started, started_data) = gate_scripts(true);
    let mut manifest = gate_manifest(&exec, &exec_data, &started, &started_data, "start");
    // The failing script doubles as the start action: it exits 3.
    manifest["lifecycle"]["start"] = json!({"path": started, "args": []});
    install_gate_manifest(
        &mut sandbox,
        &key,
        &manifest,
        &exec,
        &exec_data,
        &started,
        &started_data,
    );
    let events = events_path(&sandbox);

    let started_at = Instant::now();
    let start = sandbox.run_plugin(&["start", "gate"]);
    assert_ne!(start.status.code(), Some(0), "{}", stderr(&start));
    assert!(
        started_at.elapsed() < Duration::from_secs(15),
        "a failed start action must fail the request at once"
    );
    let lines = wait_for_event(
        &sandbox,
        &events,
        |lines| lines.iter().any(|line| line == "stop:start-failed:none"),
        Duration::from_secs(10),
    );
    assert!(
        lines.iter().any(|line| line == "stop:start-failed:none"),
        "{lines:?}"
    );
}

#[test]
fn a_daemon_shutdown_reports_the_shutdown_reason() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[37u8; 32]);
    sandbox.write_key(&key);
    install_gate(&mut sandbox, &key, "start", false);
    let events = events_path(&sandbox);

    let start = sandbox.run_plugin(&["start", "gate"]);
    assert_eq!(start.status.code(), Some(0), "{}", stderr(&start));
    sandbox.stop_daemon().expect("the daemon must stop");
    let lines = wait_for_event(
        &sandbox,
        &events,
        |lines| lines.iter().any(|line| line == "stop:shutdown:none"),
        Duration::from_secs(10),
    );
    assert!(
        lines.iter().any(|line| line == "stop:shutdown:none"),
        "{lines:?}"
    );
}

#[test]
fn a_crash_retry_runs_the_started_action_again() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[38u8; 32]);
    sandbox.write_key(&key);
    install_gate(&mut sandbox, &key, "crash", false);
    let events = events_path(&sandbox);

    let start = sandbox.run_plugin(&["start", "gate"]);
    assert_eq!(start.status.code(), Some(0), "{}", stderr(&start));
    // The first instance crashes; the retry spawns a second one, which owes
    // the post-ready action again.
    let lines = wait_for_event(
        &sandbox,
        &events,
        |lines| lines.iter().filter(|line| *line == "started").count() >= 2,
        Duration::from_secs(15),
    );
    assert!(
        lines.iter().filter(|line| *line == "started").count() >= 2,
        "{lines:?}"
    );
    assert!(lines.iter().any(|line| line == "stop:crash:1"), "{lines:?}");
    let stopped = sandbox.run_plugin(&["stop", "gate"]);
    assert_eq!(stopped.status.code(), Some(0), "{}", stderr(&stopped));
}

#[test]
fn a_clean_exit_reports_the_exit_reason() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[34u8; 32]);
    sandbox.write_key(&key);
    install_gate(&mut sandbox, &key, "exit", false);
    let events = events_path(&sandbox);

    let start = sandbox.run_plugin(&["start", "gate"]);
    assert_eq!(start.status.code(), Some(0), "{}", stderr(&start));
    let lines = wait_for_event(
        &sandbox,
        &events,
        |lines| lines.iter().any(|line| line == "stop:exit:0"),
        Duration::from_secs(15),
    );
    assert!(lines.iter().any(|line| line == "stop:exit:0"), "{lines:?}");
}

#[test]
fn a_port_ready_service_refuses_a_port_someone_else_holds() {
    // `ready: port` must not mistake a squatter for its own listener: the
    // preflight bind fails the start before the probe could lie.
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[35u8; 32]);
    sandbox.write_key(&key);
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
    let port = probe.local_addr().expect("addr").port();
    let (exec, data) = clock_script();
    let mut manifest = clock_manifest(exec, &data);
    manifest["exec"]["ready"] = json!("port");
    manifest["exec"]["port"] = json!(port);
    let bytes = package_with_manifest(&key, &manifest, &[(exec, &data, 0o755)]);
    let package = sandbox.write_package("clock-1.0.0.spk", &bytes);

    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));

    let started_at = Instant::now();
    let started = sandbox.run_plugin(&["start", "clock"]);
    assert_ne!(started.status.code(), Some(0), "{}", stderr(&started));
    assert!(
        stderr(&started).contains(&port.to_string()),
        "the failure must name the port: {}",
        stderr(&started)
    );
    assert!(
        started_at.elapsed() < Duration::from_secs(15),
        "a taken port must fail the start at once"
    );
    drop(probe);
}

// --- ready: port, success path (#340) ---------------------------------------
//
// The payload has to bind the declared port itself. A `.sh` / `.cmd` script
// cannot bind TCP, and this process cannot hold the listener: the daemon's
// preflight bind would rightly call the port taken. So the package carries a
// tiny native helper compiled from `tests/fixtures/port_listener.rs`; the suite
// needs no interpreter beyond the Rust compiler it is already running on.

const PORT_LISTENER_SRC: &str = include_str!("fixtures/port_listener.rs");

/// Compile the listener payload once into the sandbox and return the path it
/// will have in the package plus its bytes.
fn compile_port_listener(sandbox: &Sandbox) -> (&'static str, Vec<u8>) {
    let directory = sandbox.root.join("port-listener-build");
    fs::create_dir_all(&directory).expect("listener build dir");
    let source = directory.join("port_listener.rs");
    fs::write(&source, PORT_LISTENER_SRC).expect("write listener source");
    let binary = directory.join(if cfg!(windows) {
        "port-listener.exe"
    } else {
        "port-listener"
    });
    // `RUSTC` is set when cargo drives the suite; a direct `cargo`-less run
    // falls back to PATH, exactly like the project's other tool invocations.
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let output = Command::new(&rustc)
        .args(["--edition", "2021", "-o"])
        .arg(&binary)
        .arg(&source)
        // Keep the linker's scratch files next to the sandbox: %TEMP% is
        // shared with whatever else runs on the machine, and a stray lock
        // there must not fail a test that never asked for it.
        .env("TMP", &directory)
        .env("TEMP", &directory)
        .output()
        .unwrap_or_else(|error| {
            panic!(
                "run {:?}: the ready=port payload needs a Rust compiler: {error}",
                rustc
            )
        });
    assert!(
        output.status.success(),
        "rustc could not build the ready=port payload:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let in_package = if cfg!(windows) {
        "payload/bin/port-listener.exe"
    } else {
        "payload/bin/port-listener"
    };
    (in_package, fs::read(&binary).expect("listener binary"))
}

/// A loopback port nothing is listening on right now.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve a port");
    let port = listener.local_addr().expect("reserved addr").port();
    drop(listener);
    port
}

#[test]
fn a_port_ready_start_waits_for_the_port_and_then_runs_started() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[41u8; 32]);
    sandbox.write_key(&key);
    let (exec, data) = compile_port_listener(&sandbox);
    let port = free_port();
    let addr = format!("127.0.0.1:{port}");
    let marker = sandbox.root.join("port-listening.txt");
    let marker_arg = marker.to_string_lossy().into_owned();
    let events = sandbox.root.join("port-events.txt");
    let events_arg = events.to_string_lossy().into_owned();
    let manifest = json!({
        "schema": 1,
        "id": "port",
        "name": "port",
        "version": "1.0.0",
        "desc": "a service whose port opens one second after the spawn",
        "platform": target(),
        "protocol": 1,
        "exec": {
            "path": exec,
            "args": ["--listen", addr, "1000", marker_arg],
            "ready": "port",
            "port": port
        },
        "lifecycle": {
            // The action only exits zero when the port already accepts, so a
            // start that ran it before Ready cannot succeed.
            "started": {"path": exec, "args": ["--check", addr, events_arg]}
        },
        "files": [{
            "path": exec,
            "size": data.len(),
            "sha256": hex_sha256(&data),
            "mode": 0o755
        }]
    });
    let bytes = package_with_manifest(&key, &manifest, &[(exec, data.as_slice(), 0o755)]);
    let package = sandbox.write_package("port-1.0.0.spk", &bytes);

    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));

    let started_at = Instant::now();
    let start = sandbox.run_plugin(&["start", "port"]);
    let elapsed = started_at.elapsed();
    assert_eq!(
        start.status.code(),
        Some(0),
        "start: {}\ndaemon log (tail):\n{}",
        stderr(&start),
        support::tail_lines(&sandbox.daemon_log(), 20)
    );
    // The port opens one second after the payload spawns. A start that
    // returned earlier trusted the spawn instead of the probe.
    assert!(
        elapsed >= Duration::from_millis(1000),
        "start returned after {elapsed:?}, before the port could accept"
    );
    let lines = event_lines(&events);
    assert!(
        lines.iter().any(|line| line == "started-after-listening"),
        "started did not run after the port was live: {lines:?}"
    );

    let status = sandbox.status("port");
    assert_eq!(status["summary"]["state"], "running", "{status}");
    let marker_text = fs::read_to_string(&marker).expect("the payload did not write its marker");
    assert!(
        marker_text.contains(&addr),
        "the payload did not bind {addr}: {marker_text}"
    );

    let stopped = sandbox.run_plugin(&["stop", "port"]);
    assert_eq!(stopped.status.code(), Some(0), "{}", stderr(&stopped));
}

#[test]
fn install_rejects_a_missing_interpreter() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[26u8; 32]);
    sandbox.write_key(&key);
    let (exec, data) = clock_script();
    let mut manifest = clock_manifest(exec, &data);
    manifest["interpreter"] = json!({"name": "svcd-no-such-interpreter"});
    let bytes = package_with_manifest(&key, &manifest, &[(exec, &data, 0o755)]);
    let package = sandbox.write_package("clock-1.0.0.spk", &bytes);

    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);

    assert_ne!(installed.status.code(), Some(0), "{}", stderr(&installed));
    assert!(
        stderr(&installed).contains("not found"),
        "{}",
        stderr(&installed)
    );
    assert!(!sandbox.data.join("plugins/clock/current").exists());
}

#[test]
fn a_missing_interpreter_on_upgrade_leaves_the_old_version_running() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[27u8; 32]);
    sandbox.write_key(&key);
    let (exec, data) = clock_script();
    let mut manifest = clock_manifest(exec, &data);
    manifest["version"] = json!("1.0.0");
    let first = sandbox.write_package(
        "clock-1.0.0.spk",
        &package_with_manifest(&key, &manifest, &[(exec, &data, 0o755)]),
    );

    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", first.to_str().expect("package")])
            .status
            .code(),
        Some(0)
    );
    assert_eq!(
        sandbox.run_plugin(&["start", "clock"]).status.code(),
        Some(0)
    );

    let mut broken = clock_manifest(exec, &data);
    broken["version"] = json!("1.1.0");
    broken["interpreter"] = json!({"name": "svcd-no-such-interpreter"});
    let second = sandbox.write_package(
        "clock-1.1.0.spk",
        &package_with_manifest(&key, &broken, &[(exec, &data, 0o755)]),
    );

    let failed = sandbox.run_plugin(&["install", second.to_str().expect("package")]);
    assert_ne!(failed.status.code(), Some(0), "{}", stderr(&failed));
    assert!(stderr(&failed).contains("not found"), "{}", stderr(&failed));

    let value = sandbox.wait_for_state("clock", "running", Duration::from_secs(10));
    assert_eq!(value["summary"]["version"], "1.0.0", "{value}");
}

#[test]
fn a_failing_pre_remove_hook_does_not_block_uninstall() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[24u8; 32]);
    sandbox.write_key(&key);
    let failing = failing_hook_body();
    let package = sandbox.write_package(
        "demo-1.0.0.spk",
        &package_with_hooks(&key, "1.0.0", None, Some(&failing)),
    );
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    assert_eq!(
        sandbox
            .run_plugin(&["install", package.to_str().expect("utf8")])
            .status
            .code(),
        Some(0)
    );

    let removed = sandbox.run_plugin(&["uninstall", "demo"]);

    assert_eq!(removed.status.code(), Some(0), "{}", stderr(&removed));
    assert!(!sandbox
        .data
        .join("plugins")
        .join("demo")
        .join("current")
        .exists());
}

#[test]
fn the_manifest_id_is_the_identity_and_the_name_is_the_display_name() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[29u8; 32]);
    sandbox.write_key(&key);
    let (name, data) = script();
    let path = format!("payload/bin/{}", name);
    let manifest = json!({
        "schema": 1,
        "id": "identity",
        "name": "身份插件",
        "version": "1.0.0",
        "desc": "identity plugin",
        "platform": target(),
        "protocol": 1,
        "exec": {"path": path, "args": [], "ready": "notify"},
        "capabilities": [
            {"name": "echo", "desc": "echo", "inputSchema": {"type": "object"},
             "outputSchema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}}
        ],
        "files": [{"path": path, "size": data.len(), "sha256": hex_sha256(&data), "mode": 0o755}]
    });
    let bytes = package_with_manifest(&key, &manifest, &[(path.as_str(), &data, 0o755)]);
    let package = sandbox.write_package("identity-1.0.0.spk", &bytes);

    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&["install", package.to_str().expect("package")]);
    assert_eq!(installed.status.code(), Some(0), "{}", stderr(&installed));

    // The id is the identity: the tree, the log file and every command key on it.
    assert!(sandbox
        .data
        .join("plugins")
        .join("identity")
        .join("current")
        .is_file());

    let status = sandbox.run_plugin(&["status", "identity", "--json"]);
    assert_eq!(status.status.code(), Some(0), "{}", stderr(&status));
    let value = json(&status);
    assert_eq!(value["summary"]["id"], "identity");
    assert_eq!(value["summary"]["displayName"], "身份插件");

    // Commands do not resolve the display name.
    let by_name = sandbox.run_plugin(&["status", "身份插件", "--json"]);
    assert_ne!(by_name.status.code(), Some(0), "{}", stderr(&by_name));

    let started = sandbox.run_plugin(&["start", "identity"]);
    assert_eq!(started.status.code(), Some(0), "{}", stderr(&started));
    assert!(
        sandbox.logs.join("identity.log").is_file(),
        "the plugin log must be named after the id"
    );

    let text =
        String::from_utf8_lossy(&sandbox.run_plugin(&["status", "identity"]).stdout).into_owned();
    assert!(text.contains("name:"), "{text}");
    assert!(text.contains("身份插件"), "{text}");
}

/// ADR-0030: who lives where is a recorded fact, not the list order.
///
/// A plugin moved onto a second root is still listed, its recorded root lands
/// in `plugin-locations.json`, and the same id sitting in two roots is
/// reported as a conflict instead of one copy silently winning.
#[test]
fn plugins_on_a_second_root_are_listed_and_a_duplicate_is_a_conflict() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[6u8; 32]);
    sandbox.write_key(&key);
    let package = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let installed = sandbox.run_plugin(&["install", package.to_str().expect("utf8")]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&installed)
    );
    sandbox.shutdown();

    // The plugin now lives on a second root; the list names both roots in
    // priority order, so the second root is the default install root.
    // Two components, so the configured root and the path the daemon reports
    // back use one spelling on every host (#310).
    let second_root = sandbox.root.join("sd").join("plugins");
    fs::create_dir_all(second_root.join("demo").parent().expect("parent")).expect("sd root");
    fs::rename(sandbox.data.join("plugins/demo"), second_root.join("demo")).expect("move demo");
    let default_root = sandbox.data.join("plugins");
    fs::write(
        sandbox.config.join("svcd.conf"),
        format!(
            "bind = 127.0.0.1:0\nplugins_dir = {},{}\n",
            second_root.display(),
            default_root.display()
        ),
    )
    .expect("write svcd.conf");

    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let listed = sandbox.run_plugin(&["list"]);
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("demo"),
        "a plugin on the second root must still be listed: {}",
        String::from_utf8_lossy(&listed.stdout)
    );
    let locations = fs::read_to_string(sandbox.data.join("plugin-locations.json"))
        .expect("the install root is recorded");
    let locations: Value = serde_json::from_str(&locations).expect("locations json");
    assert_eq!(
        locations["plugins"]["demo"],
        json!(second_root.display().to_string()),
        "the record must name the root the plugin actually lives on"
    );
    sandbox.shutdown();

    // The same id in both roots: one row, one conflict naming both paths.
    fs::create_dir_all(&default_root).expect("default root");
    copy_tree(&second_root.join("demo"), &default_root.join("demo"));
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let log = sandbox.daemon_log();
    assert!(log.contains("installed in both"), "{log}");
    assert!(log.contains("demo"), "{log}");
    let listed = sandbox.run_plugin(&["list"]);
    let text = String::from_utf8_lossy(&listed.stdout);
    let rows = text
        .lines()
        .filter(|line| line.split_whitespace().any(|field| field == "demo"))
        .count();
    assert_eq!(rows, 1, "a duplicate id is one row, not two: {text}");
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    fs::create_dir_all(to).expect("copy root");
    for entry in fs::read_dir(from).expect("read source").flatten() {
        let target = to.join(entry.file_name());
        if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
            copy_tree(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy file");
        }
    }
}

/// ADR-0030: an explicit root places a new plugin there, and an upgrade keeps
/// the root the index recorded — even when another root is listed first and
/// has room. A second copy of one id is refused, not silently created.
#[test]
fn an_explicit_root_installs_there_and_an_upgrade_stays_on_the_recorded_root() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[8u8; 32]);
    sandbox.write_key(&key);
    let v1 = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let v2 = sandbox.write_package("demo-1.1.0.spk", &package(&key, "1.1.0"));
    let default_root = sandbox.data.join("plugins");
    let second = sandbox.root.join("sd").join("plugins");
    fs::create_dir_all(&second).expect("second root");
    fs::write(
        sandbox.config.join("svcd.conf"),
        format!(
            "bind = 127.0.0.1:0\nplugins_dir = {},{}\n",
            default_root.display(),
            second.display()
        ),
    )
    .expect("write svcd.conf");
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let installed = sandbox.run_plugin(&[
        "install",
        v1.to_str().expect("utf8"),
        "--root",
        second.to_str().expect("utf8"),
    ]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&installed)
    );
    assert!(
        second.join("demo/current").is_file(),
        "the plugin must land on the requested root"
    );
    assert!(
        !default_root.join("demo").exists(),
        "the other root must stay untouched"
    );

    let upgraded = sandbox.run_plugin(&["install", v2.to_str().expect("utf8")]);
    assert_eq!(
        upgraded.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&upgraded)
    );
    assert_eq!(
        fs::read_to_string(second.join("demo/current"))
            .expect("current")
            .trim(),
        "1.1.0",
        "an upgrade stays on the recorded root"
    );
    assert!(
        !default_root.join("demo").exists(),
        "no copy on the other root"
    );

    let refused = sandbox.run_plugin(&[
        "install",
        v1.to_str().expect("utf8"),
        "--root",
        default_root.to_str().expect("utf8"),
    ]);
    assert_ne!(refused.status.code(), Some(0), "a second copy is refused");
    let message = stderr(&refused);
    assert!(message.contains("installed in"), "{message}");
    assert!(!default_root.join("demo").exists(), "nothing was written");
}

/// #294 / ADR-0030: when a plugin's volume is out, the record survives, `where`
/// says which root it wants, an uninstall refuses to guess, and `--force`
/// forgets only the record — the files come back with the card.
#[test]
fn an_unavailable_root_is_reported_and_force_only_forgets_the_record() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[5u8; 32]);
    sandbox.write_key(&key);
    let package = sandbox.write_package("demo-1.0.0.spk", &package(&key, "1.0.0"));
    let second = sandbox.root.join("sd").join("plugins");
    fs::create_dir_all(&second).expect("second root");
    fs::write(
        sandbox.config.join("svcd.conf"),
        format!(
            "bind = 127.0.0.1:0\nplugins_dir = {},{}\n",
            sandbox.data.join("plugins").display(),
            second.display()
        ),
    )
    .expect("write svcd.conf");
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let installed = sandbox.run_plugin(&[
        "install",
        package.to_str().expect("utf8"),
        "--root",
        second.to_str().expect("utf8"),
    ]);
    assert_eq!(
        installed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&installed)
    );

    // The card comes out: the root is gone when the daemon boots.
    let pulled = sandbox.root.join("sd-pulled");
    fs::rename(&second, &pulled).expect("pull the card");
    sandbox.shutdown();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();

    let where_is = sandbox.run_plugin(&["where", "demo", "--json"]);
    let value = json(&where_is);
    assert_eq!(value["root"], json!(second.display().to_string()));
    assert_eq!(value["available"], false, "{value}");
    assert_eq!(value["installed"], true, "{value}");
    let log = sandbox.daemon_log();
    assert!(
        log.contains("stay hidden"),
        "the boot must say which plugins are hidden: {log}"
    );

    let listed = sandbox.run_plugin(&["list"]);
    assert!(
        !String::from_utf8_lossy(&listed.stdout).contains("demo"),
        "a plugin on a missing root is not listed"
    );

    let refused = sandbox.run_plugin(&["uninstall", "demo"]);
    assert_ne!(
        refused.status.code(),
        Some(0),
        "uninstalling a missing root"
    );
    let message = stderr(&refused);
    assert!(message.contains("not available"), "{message}");
    assert!(message.contains("--force"), "{message}");

    let forced = sandbox.run_plugin(&["uninstall", "demo", "--force"]);
    assert_eq!(forced.status.code(), Some(0), "stderr: {}", stderr(&forced));
    let log = sandbox.daemon_log();
    assert!(
        log.contains("location record forgotten"),
        "the audit line must say the volume was left alone: {log}"
    );
    assert!(
        pulled.join("demo/current").is_file(),
        "force must not touch the volume"
    );
    assert_eq!(
        sandbox.run_plugin(&["where", "demo"]).status.code(),
        Some(1),
        "the record is gone"
    );

    // Plug it back in: the scan finds the plugin again on the volume.
    fs::rename(&pulled, &second).expect("plug the card back");
    sandbox.shutdown();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let listed = sandbox.run_plugin(&["list"]);
    assert!(
        String::from_utf8_lossy(&listed.stdout).contains("demo"),
        "the plugin is discovered again once the root returns: {}",
        String::from_utf8_lossy(&listed.stdout)
    );
}

#[test]
fn composite_fixture_bundles_thin_and_fat_and_verifies() {
    fn copy_fixture_component(
        sandbox: &Sandbox,
        fixtures: &Path,
        key: &Path,
        name: &str,
    ) -> PathBuf {
        let source = sandbox.root.join(format!("fixture-{name}"));
        copy_tree(&fixtures.join("components").join(name), &source);
        let exec = source.join("payload/bin/agent");
        fs::create_dir_all(exec.parent().expect("exec parent")).expect("exec dir");
        fs::write(&exec, b"\x7fELF\x02\x01\x01\x00fixture").expect("exec");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        let out = sandbox.root.join(format!("{name}.spk"));
        let output = sandbox.run_plugin(&[
            "bundle",
            source.to_str().expect("source"),
            "--key",
            key.to_str().expect("key"),
            "--key-id",
            "test",
            "--exec",
            "payload/bin/agent",
            "-o",
            out.to_str().expect("out"),
        ]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        out
    }

    let sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[58u8; 32]);
    sandbox.write_key(&key);
    let key_path = sandbox.root.join("composite.key");
    fs::write(&key_path, pem_from_private(&key)).expect("key");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/composite");
    let dep_a = copy_fixture_component(&sandbox, &fixtures, &key_path, "dep-a");
    let dep_b = copy_fixture_component(&sandbox, &fixtures, &key_path, "dep-b");

    let app = sandbox.root.join("fixture-app");
    copy_tree(&fixtures.join("app"), &app);
    fs::create_dir_all(app.join("components")).expect("components dir");
    fs::copy(&dep_a, app.join("components/dep-a.spk")).expect("copy dep-a");
    fs::copy(&dep_b, app.join("components/dep-b.spk")).expect("copy dep-b");

    let thin = sandbox.root.join("demoapp-thin.spk");
    let thin_output = sandbox.run_plugin(&[
        "bundle",
        app.to_str().expect("app"),
        "--key",
        key_path.to_str().expect("key"),
        "--key-id",
        "test",
        "-o",
        thin.to_str().expect("thin"),
    ]);
    assert_eq!(
        thin_output.status.code(),
        Some(0),
        "{}",
        stderr(&thin_output)
    );

    let fat = sandbox.root.join("demoapp-fat.spk");
    let fat_output = sandbox.run_plugin(&[
        "bundle",
        app.to_str().expect("app"),
        "--key",
        key_path.to_str().expect("key"),
        "--key-id",
        "test",
        "--fat",
        "-o",
        fat.to_str().expect("fat"),
    ]);
    assert_eq!(fat_output.status.code(), Some(0), "{}", stderr(&fat_output));

    let thin_verify = sandbox.run_plugin(&["verify", thin.to_str().expect("thin"), "--json"]);
    assert_eq!(
        thin_verify.status.code(),
        Some(0),
        "{}",
        stderr(&thin_verify)
    );
    let thin_value: Value = serde_json::from_slice(&thin_verify.stdout).expect("thin json");
    assert_eq!(thin_value["ok"], true);
    assert_eq!(thin_value["files"], 1u64);
    assert_eq!(
        thin_value["capabilities"],
        json!(["dep-a.echo", "dep-b.add"])
    );
    assert_eq!(thin_value["signature"]["state"], "valid");
    assert_eq!(thin_value["signature"]["trusted"], true);

    let fat_verify = sandbox.run_plugin(&["verify", fat.to_str().expect("fat"), "--json"]);
    assert_eq!(fat_verify.status.code(), Some(0), "{}", stderr(&fat_verify));
    let fat_value: Value = serde_json::from_slice(&fat_verify.stdout).expect("fat json");
    assert_eq!(fat_value["ok"], true);
    assert!(fat_value["files"].as_u64().expect("file count") > 1);
    assert_eq!(
        fat_value["capabilities"],
        json!(["dep-a.echo", "dep-b.add"])
    );
    assert_eq!(fat_value["signature"]["state"], "valid");
    assert_eq!(fat_value["signature"]["trusted"], true);
}
