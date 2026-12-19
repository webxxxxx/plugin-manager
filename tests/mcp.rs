use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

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
        let dirs = support::sandbox_dirs("mcp");
        // The derived limits follow the memory budget, and the budget follows
        // the machine running the suite. Stating the probe input keeps every
        // test in this file on the same 2 GiB budget — the shape the historical
        // `high` build produced — instead of depending on this host's RAM.
        fs::write(
            dirs.config.join("svcd.conf"),
            "probe_available_memory = 8589934592\n",
        )
        .expect("pin the probe");

        let sandbox = Sandbox {
            dirs,
            daemon: None,
            stop_timeout: support::STOP_TIMEOUT,
        };
        sandbox.write_plugin();
        sandbox
    }

    fn env(&self, command: &mut Command) {
        command
            .env("SVCD_CONFIG_DIR", &self.config)
            .env("SVCD_DATA_DIR", &self.data)
            .env("SVCD_LOG_DIR", &self.logs)
            .env("SVCD_BIND", "127.0.0.1:0")
            .env("SVCD_BOOT_SCAN_WAIT_MS", "0")
            .env("SVCD_RESCAN_INTERVAL_MS", "0")
            .env("SVCD_TEST_UNPRIVILEGED", "1");
    }

    fn write_plugin(&self) {
        let plugin = self.data.join("plugins").join("demo");
        let version = plugin.join("1.0.0");
        let bin = version.join("payload").join("bin");
        fs::create_dir_all(&bin).expect("plugin bin");
        fs::write(plugin.join("current"), "1.0.0").expect("current");

        let exec = {
            #[cfg(windows)]
            {
                let cmd = bin.join("agent.cmd");
                let ps1 = bin.join("agent.ps1");
                fs::write(
                    &cmd,
                    "@echo off\r\npowershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File \"%~dp0agent.ps1\"\r\n",
                )
                .expect("cmd");
                fs::write(
                    &ps1,
                    r#"$reader = [Console]::In
while ($null -ne ($line = $reader.ReadLine())) {
  $msg = $line | ConvertFrom-Json
  if ($msg.method -eq 'svcd.ping') {
    [Console]::Out.WriteLine('{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"ok":true}}')
    [Console]::Out.Flush()
    continue
  }
  if ($msg.method -eq 'tools/call') {
    $name = $msg.params.name
    if ($name -eq 'echo') {
      $out = '{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"content":[{"type":"text","text":"pong"}],"isError":false}}'
    } elseif ($name -eq 'fail') {
      $out = '{"jsonrpc":"2.0","id":' + $msg.id + ',"error":{"code":-32000,"message":"boom"}}'
    } elseif ($name -eq 'progress') {
      $token = $msg.params._meta.progressToken
      if ($null -ne $token) {
        [Console]::Out.WriteLine('{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1,"progressToken":"' + $token + '"}}')
        [Console]::Out.Flush()
      }
      $out = '{"jsonrpc":"2.0","id":' + $msg.id + ',"result":{"content":[{"type":"text","text":"done"}],"isError":false}}'
    } else {
      continue
    }
    [Console]::Out.WriteLine($out)
    [Console]::Out.Flush()
  }
}
"#,
                )
                .expect("ps1");
                "payload/bin/agent.cmd"
            }
            #[cfg(unix)]
            {
                let script = bin.join("agent.sh");
                fs::write(
                    &script,
                    r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | grep -o '"id":[0-9]*' | head -n1 | cut -d: -f2)
  case "$line" in
    *svcd.ping*) printf '{"jsonrpc":"2.0","id":%s,"result":{"ok":true}}\n' "$id" ;;
    *'"name":"echo"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"pong"}],"isError":false}}\n' "$id" ;;
    *'"name":"fail"'*) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"boom"}}\n' "$id" ;;
    *'"name":"progress"'*)
      meta=$(printf '%s' "$line" | sed -n 's/.*"_meta":{\([^}]*\)}.*/\1/p')
      token=$(printf '%s' "$meta" | sed -n 's/.*"progressToken":"\([^"]*\)".*/\1/p')
      if [ -z "$token" ]; then
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32602,"message":"progressToken must be under _meta"}}\n' "$id"
      else
        printf '{"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1,"progressToken":"%s"}}\n' "$token"
        printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"done"}],"isError":false}}\n' "$id"
      fi
      ;;
  esac
done
"#,
                )
                .expect("script");
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&script, fs::Permissions::from_mode(0o755))
                    .expect("chmod script");
                "payload/bin/agent.sh"
            }
        };

        let manifest = json!({
            "schema": 1,
            "id": "demo",
            "name": "demo",
            "version": "1.0.0",
            "desc": "mcp bridge test plugin",
            "platform": target(),
            "protocol": 1,
            "exec": {"path": exec, "args": [], "ready": "notify"},
            "capabilities": [
                {"name": "echo", "desc": "Echo", "inputSchema": {"type": "object"}, "effect": "read"},
                {"name": "fail", "desc": "Fail", "inputSchema": {"type": "object"}, "effect": "write"},
                {"name": "progress", "desc": "Progress", "inputSchema": {"type": "object"}}
            ],
            "files": []
        });
        fs::write(
            version.join("manifest.json"),
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");
    }

    fn start_daemon(&mut self) {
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

    fn wait_for_daemon(&self) {
        // `svc list` falls back to local definitions and exits 0 without a
        // daemon, so it cannot detect readiness. The control channel binds
        // before the HTTP API and the API writes `http.port`; wait for that.
        let _ = self.wait_for_http();
    }

    fn wait_for_http(&self) -> String {
        for _ in 0..200 {
            if let Ok(address) = fs::read_to_string(self.data.join("run").join("http.port")) {
                let address = address.trim().to_string();
                if std::net::TcpStream::connect(&address).is_ok() {
                    return address;
                }
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("HTTP API never became ready: {}", self.daemon_log());
    }

    /// Set the auth password without rebinding the listener, so /mcp can be
    /// exercised on the loopback surface.
    fn set_password(&self) -> String {
        let output = self.run_svc(&["lan", "passwd", TEST_PASSWORD]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "svc lan passwd failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        TEST_PASSWORD.to_string()
    }

    fn run_svc(&self, args: &[&str]) -> std::process::Output {
        let mut command = Command::new(&self.svc);
        command.args(args);
        self.env(&mut command);
        command.output().expect("run svc")
    }

    fn start_plugin(&self) {
        let output = self.run_svc(&["start", "demo"]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "svc start demo failed: {}\n{}",
            String::from_utf8_lossy(&output.stderr),
            self.daemon_log()
        );
    }

    /// A plugin with no protocol channel: `exec` is a process that just stays
    /// up, and the one capability is answered by a one-shot hook (#342).
    fn write_hook_plugin(&self) {
        let plugin = self.data.join("plugins").join("hookplug");
        let version = plugin.join("1.0.0");
        let bin = version.join("payload").join("bin");
        fs::create_dir_all(&bin).expect("hook plugin bin");
        fs::write(plugin.join("current"), "1.0.0").expect("current");

        let (exec_path, exec_data, hook_path, hook_data, fail_path, fail_data, interpreter) =
            if cfg!(windows) {
                (
                    "payload/bin/hook.cmd",
                    b"@echo off\r\n:loop\r\ntimeout /t 1 >nul 2>&1\r\ngoto loop\r\n".to_vec(),
                    "payload/bin/hook-mode.cmd",
                    b"@echo off\r\necho {\"mode\":\"tproxy\"}\r\n".to_vec(),
                    "payload/bin/hook-fail.cmd",
                    b"@echo off\r\necho boom 1>&2\r\nexit /b 3\r\n".to_vec(),
                    json!({"name": "cmd", "args": ["/C"]}),
                )
            } else {
                (
                    "payload/bin/hook.sh",
                    b"#!/bin/sh\nwhile :; do sleep 1; done\n".to_vec(),
                    "payload/bin/hook-mode.sh",
                    // The hook prints the answer; that the arguments reach its
                    // stdin is pinned by the slot unit test, where it echoes them.
                    br#"#!/bin/sh
printf '{"mode":"tproxy"}'
"#
                    .to_vec(),
                    "payload/bin/hook-fail.sh",
                    b"#!/bin/sh\necho boom >&2\nexit 3\n".to_vec(),
                    json!({"name": "sh"}),
                )
            };
        fs::write(version.join(exec_path), &exec_data).expect("hook exec");
        fs::write(version.join(hook_path), &hook_data).expect("hook action");
        fs::write(version.join(fail_path), &fail_data).expect("failing hook action");
        let manifest = json!({
            "schema": 1,
            "id": "hookplug",
            "name": "hookplug",
            "version": "1.0.0",
            "desc": "hook capability test plugin",
            "platform": target(),
            "protocol": 1,
            "exec": {"path": exec_path, "args": [], "ready": "exec"},
            "interpreter": interpreter,
            "capabilities": [
                {
                    "name": "mode",
                    "desc": "Proxy mode",
                    "inputSchema": {"type": "object"},
                    "hook": {"path": hook_path, "timeout": 10}
                },
                {
                    "name": "fail",
                    "desc": "Always fails",
                    "inputSchema": {"type": "object"},
                    "hook": {"path": fail_path, "timeout": 10}
                }
            ],
            "files": []
        });
        fs::write(
            version.join("manifest.json"),
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write hook manifest");
    }

    fn stop_plugin(&self) {
        let output = self.run_svc(&["stop", "demo"]);
        assert_eq!(
            output.status.code(),
            Some(0),
            "svc stop demo failed: {}\n{}",
            String::from_utf8_lossy(&output.stderr),
            self.daemon_log()
        );
    }

    fn daemon_log(&self) -> String {
        fs::read_to_string(&self.daemon_stderr).unwrap_or_default()
    }

    fn spawn_mcp(&self, tag: &str) -> McpClient {
        let mut command = Command::new(&self.mcp);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(
                fs::File::create(self.root.join(format!("mcp-{}.stderr", tag)))
                    .expect("mcp stderr"),
            ));
        self.env(&mut command);
        McpClient::new(
            command.spawn().expect("spawn mcp"),
            self.root.join(format!("mcp-{}.stderr", tag)),
        )
    }

    /// Stop the daemon with a bounded request and a bounded wait; see
    /// [`support::stop_daemon`].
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
        let mut command = Command::new(&self.svcd);
        command.arg("shutdown");
        self.env(&mut command);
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
}

/// The suite used to wait on `child.wait()` forever when the shutdown request
/// never reached the daemon. The wait is bounded now and reports why.
#[test]
fn stop_wait_is_bounded_when_the_request_cannot_reach_the_daemon() {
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

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.shutdown();
        let _ = fs::remove_dir_all(&self.root);
    }
}

const TEST_PASSWORD: &str = "test-password";

/// Start a daemon with the HTTP surface ready and a password set without
/// rebinding the listener. `plugin` starts the demo fixture too.
fn http_sandbox(plugin: bool) -> (Sandbox, String, String) {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let address = sandbox.wait_for_http();
    if plugin {
        sandbox.start_plugin();
    }
    let token = sandbox.set_password();
    (sandbox, address, token)
}

fn assert_header_mismatch(response: &HttpResponse) {
    assert_eq!(response.status, 400, "{:?}", response.body);
    assert_eq!(response.json()["error"]["code"], -32020);
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
    headers: Vec<(String, String)>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|error| {
            panic!(
                "invalid HTTP JSON body {:?}: {}",
                String::from_utf8_lossy(&self.body),
                error
            )
        })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn http(
    address: &str,
    method: &str,
    path: &str,
    body: &[u8],
    headers: &[(String, String)],
) -> HttpResponse {
    let mut stream = std::net::TcpStream::connect(address).expect("connect http");
    let mut request = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        method,
        path,
        address,
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{}: {}\r\n", name, value));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .expect("write http headers");
    stream.write_all(body).expect("write http body");
    read_http_response(&mut stream)
}

/// Announce a larger body than is sent: the server must reject on
/// Content-Length before waiting for the bytes.
fn http_declared(
    address: &str,
    path: &str,
    declared: usize,
    headers: &[(String, String)],
) -> HttpResponse {
    let mut stream = std::net::TcpStream::connect(address).expect("connect http");
    let mut request = format!(
        "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        path, address, declared
    );
    for (name, value) in headers {
        request.push_str(&format!("{}: {}\r\n", name, value));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .expect("write http headers");
    read_http_response(&mut stream)
}

fn read_http_response(stream: &mut std::net::TcpStream) -> HttpResponse {
    let mut response = Vec::new();
    stream
        .read_to_end(&mut response)
        .expect("read http response");
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP response headers");
    let head = String::from_utf8_lossy(&response[..split]);
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse::<u16>().ok())
        .expect("HTTP status");
    let headers = lines
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            Some((name.trim().to_string(), value.trim().to_string()))
        })
        .collect();
    HttpResponse {
        status,
        body: response[split + 4..].to_vec(),
        headers,
    }
}

fn response_cookie(response: &HttpResponse, name: &str) -> Option<String> {
    response
        .headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("set-cookie"))
        .find_map(|(_, value)| {
            let (pair, _) = value.split_once(';')?;
            let (key, value) = pair.split_once('=')?;
            (key == name).then(|| value.to_string())
        })
}

fn modern_request(id: u64, method: &str, params: Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": modern_params(params),
    }))
    .expect("serialize modern request")
}

fn modern_request_versioned(id: u64, method: &str, params: Value, version: &str) -> Vec<u8> {
    let mut params = modern_params(params);
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(version);
    serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": method,
        "params": params,
    }))
    .expect("serialize versioned request")
}

fn mcp_headers(method: &str, version: &str, name: Option<&str>) -> Vec<(String, String)> {
    let mut headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("MCP-Protocol-Version".to_string(), version.to_string()),
        ("Mcp-Method".to_string(), method.to_string()),
    ];
    if let Some(name) = name {
        headers.push(("Mcp-Name".to_string(), name.to_string()));
    }
    headers
}

fn authorized(mut headers: Vec<(String, String)>, token: &str) -> Vec<(String, String)> {
    headers.push(("Authorization".to_string(), format!("Bearer {}", token)));
    headers
}

fn mcp_post(
    address: &str,
    token: &str,
    method: &str,
    body: &[u8],
    name: Option<&str>,
) -> HttpResponse {
    http(
        address,
        "POST",
        "/mcp",
        body,
        &authorized(mcp_headers(method, "2026-07-28", name), token),
    )
}

struct McpClient {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<String>,
    stderr_path: PathBuf,
}

impl McpClient {
    fn new(mut child: Child, stderr_path: PathBuf) -> Self {
        let stdin = child.stdin.take().expect("mcp stdin");
        let stdout = child.stdout.take().expect("mcp stdout");
        let (sender, receiver) = mpsc::channel();
        std::thread::Builder::new()
            .name("mcp-test-reader".into())
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    match line {
                        Ok(line) => {
                            if sender.send(line).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })
            .expect("reader thread");
        McpClient {
            child,
            stdin,
            lines: receiver,
            stderr_path,
        }
    }

    fn send(&mut self, value: Value) {
        writeln!(
            self.stdin,
            "{}",
            serde_json::to_string(&value).expect("serialize request")
        )
        .expect("write mcp request");
        self.stdin.flush().expect("flush mcp request");
    }

    fn recv(&self, timeout: Duration) -> Value {
        match self.lines.recv_timeout(timeout) {
            Ok(line) => serde_json::from_str(&line).unwrap_or_else(|error| {
                panic!(
                    "invalid MCP line {line:?}: {error}; stderr: {}",
                    self.stderr()
                )
            }),
            Err(error) => panic!("no MCP line ({error}); stderr: {}", self.stderr()),
        }
    }

    fn recv_response(&self, id: u64, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let value = self.recv(remaining);
            if value.get("method").is_some() && value.get("id").is_none() {
                continue;
            }
            assert_eq!(value.get("id"), Some(&json!(id)), "response id: {value}");
            return value;
        }
    }

    fn request(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        self.recv_response(id, Duration::from_secs(10))
    }

    fn stderr(&self) -> String {
        fs::read_to_string(&self.stderr_path).unwrap_or_default()
    }

    fn wait_exit(&mut self, timeout: Duration) -> ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                panic!("mcp did not exit; stderr: {}", self.stderr());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn modern_meta() -> Value {
    json!({
        "_meta": {
            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
            "io.modelcontextprotocol/clientCapabilities": {}
        }
    })
}

fn modern_params(params: Value) -> Value {
    let mut params = params;
    if !params.is_object() {
        params = json!({});
    }
    params["_meta"] = modern_meta()["_meta"].clone();
    params
}

/// The service-derived tool names, without the daemon's fixed `svcd.*`
/// management table.
fn service_tool_names(tools: &Value) -> Vec<&str> {
    tool_names(tools)
        .into_iter()
        .filter(|name| !name.starts_with("svcd."))
        .collect()
}

fn tool_names(tools: &Value) -> Vec<&str> {
    tools
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn modern_bridge_discovers_lists_and_calls_tools() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    sandbox.start_plugin();
    let mut mcp = sandbox.spawn_mcp("modern");

    let discover = mcp.request(1, "server/discover", modern_params(json!({})));
    let result = discover.get("result").expect("discover result");
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"], json!(["2026-07-28"]));
    assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
    assert_eq!(result["ttlMs"], 1000);
    assert_eq!(result["cacheScope"], "private");
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "svcd"
    );

    let listed = mcp.request(2, "tools/list", modern_params(json!({})));
    let result = listed.get("result").expect("list result");
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], 1000);
    assert_eq!(result["cacheScope"], "private");
    let names = tool_names(&result["tools"]);
    assert!(names.contains(&"demo.echo"), "{names:?}");
    assert!(names.contains(&"demo.fail"), "{names:?}");
    assert!(names.contains(&"demo.start"), "{names:?}");
    let echo = result["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["name"] == "demo.echo")
        .expect("echo tool");
    assert_eq!(echo["inputSchema"]["type"], "object");
    assert_eq!(echo["annotations"]["readOnlyHint"], true);
    let fail = result["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["name"] == "demo.fail")
        .expect("fail tool");
    assert_eq!(fail["annotations"]["readOnlyHint"], false);
    let start = result["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["name"] == "demo.start")
        .expect("start tool");
    assert_eq!(start["annotations"]["readOnlyHint"], false);
    let progress = result["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .find(|tool| tool["name"] == "demo.progress")
        .expect("progress tool");
    assert_eq!(
        progress["annotations"]["readOnlyHint"], false,
        "a capability without effect defaults to write"
    );

    let called = mcp.request(
        3,
        "tools/call",
        modern_params(json!({"name": "demo.echo", "arguments": {}})),
    );
    let result = called.get("result").expect("call result");
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["text"], "pong");
    assert!(
        result["_meta"].get("io.svcd/call").is_none(),
        "a successful tool call carries no call number: {result}"
    );

    let failed = mcp.request(
        4,
        "tools/call",
        modern_params(json!({"name": "demo.fail", "arguments": {}})),
    );
    let result = failed.get("result").expect("failure result");
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], true);
    assert_eq!(result["content"][0]["text"], "boom");
    // The failure names the request, so a client can find the svcd.log line (#347).
    assert!(
        result["_meta"]["io.svcd/call"].as_u64().is_some(),
        "a failed tool call names the call: {result}"
    );

    // The builtin `svc` is assembled through Launchers, not a plugin slot.
    let builtin = mcp.request(
        8,
        "tools/call",
        modern_params(json!({"name": "svc.version", "arguments": {}})),
    );
    let result = builtin.get("result").expect("builtin result");
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], false);
    let text = result["content"][0]["text"].as_str().expect("builtin text");
    let value: Value = serde_json::from_str(text).expect("builtin json");
    assert_eq!(value["version"], env!("CARGO_PKG_VERSION"));

    let unknown = mcp.request(
        5,
        "tools/call",
        modern_params(json!({"name": "demo.nope", "arguments": {}})),
    );
    assert_eq!(unknown["error"]["code"], -32602);

    let missing = mcp.request(6, "tools/list", json!({}));
    assert_eq!(missing["error"]["code"], -32602);

    let bad_version = mcp.request(
        7,
        "tools/list",
        json!({"_meta": {
            "io.modelcontextprotocol/protocolVersion": "1900-01-01",
            "io.modelcontextprotocol/clientCapabilities": {}
        }}),
    );
    assert_eq!(bad_version["error"]["code"], -32022);
    assert_eq!(
        bad_version["error"]["data"]["supported"],
        json!(["2026-07-28"])
    );
}

/// #180：起 daemon、调一次真实能力、等一个发线周期，`stats.log` 里出现这个
/// 服务的计数。只断言外部可见的文件，不读槽内状态。
#[test]
fn the_stats_log_records_a_called_capability_after_one_interval() {
    let mut sandbox = Sandbox::new();
    // 默认 300 秒不能用来跑测试：把周期压到 1 秒，走真实的配置文件解析。
    fs::write(
        sandbox.config.join("svcd.conf"),
        "probe_available_memory = 8589934592\nstats_interval_secs = 1\n",
    )
    .expect("write svcd.conf");
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    sandbox.start_plugin();
    let mut mcp = sandbox.spawn_mcp("stats");
    let called = mcp.request(
        1,
        "tools/call",
        modern_params(json!({"name": "demo.echo", "arguments": {}})),
    );
    assert_eq!(called["result"]["content"][0]["text"], "pong", "{called}");

    let path = sandbox.logs.join("stats.log");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let text = fs::read_to_string(&path).unwrap_or_default();
        if let Some(line) = text.lines().find(|line| line.contains("demo calls=1")) {
            assert!(
                line.contains(" INFO  stats "),
                "the stats source column: {line}"
            );
            assert!(line.contains("in_flight=0"), "{line}");
            assert!(line.contains("cap.echo=1"), "{line}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "stats.log never recorded the call: {text:?}\ndaemon: {}",
            sandbox.daemon_log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn modern_bridge_calls_a_management_tool() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    sandbox.start_plugin();
    let mut mcp = sandbox.spawn_mcp("admin");

    let listed = mcp.request(1, "tools/list", modern_params(json!({})));
    let names = tool_names(&listed["result"]["tools"]);
    assert!(names.contains(&"svcd.services"), "{names:?}");

    // A User-tier management method goes straight through the control channel.
    let called = mcp.request(
        2,
        "tools/call",
        modern_params(json!({"name": "svcd.services", "arguments": {}})),
    );
    let result = called.get("result").expect("services result");
    assert_eq!(result["isError"], false, "{result}");
    let text = result["content"][0]["text"].as_str().expect("text");
    let payload: Value = serde_json::from_str(text).expect("services json");
    assert!(
        payload["services"]
            .as_array()
            .expect("services")
            .iter()
            .any(|service| service["summary"]["id"] == "demo"),
        "{payload}"
    );

    // An Admin-tier method exercises the Admin endpoint. Both endpoints admit
    // local users (ADR-0043), so an unelevated client reaches it too: this is
    // what makes the full table usable no matter which transport the client
    // picked (#464).
    let enabled = mcp.request(
        3,
        "tools/call",
        modern_params(json!({"name": "svcd.enable", "arguments": {"id": "demo"}})),
    );
    let result = enabled.get("result").expect("enable result");
    assert_eq!(result["isError"], false, "{result}");

    // A management failure is an `isError` tool result, not a JSON-RPC error.
    let missing = mcp.request(
        4,
        "tools/call",
        modern_params(json!({"name": "svcd.describe", "arguments": {"id": "nope"}})),
    );
    let result = missing.get("result").expect("describe result");
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("unknown service"),
        "{result}"
    );
    assert!(
        result["_meta"]["io.svcd/call"].as_u64().is_some(),
        "a failed management call names the call: {result}"
    );
}

#[test]
fn tools_call_forwards_plugin_progress() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    sandbox.start_plugin();
    let mut mcp = sandbox.spawn_mcp("progress");

    mcp.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"}
        }),
    );
    mcp.send(json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "demo.progress",
            "arguments": {},
            "_meta": {"progressToken": "t1"}
        }
    }));

    let mut saw_progress = false;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let value = mcp.recv(deadline.saturating_duration_since(Instant::now()));
        if value.get("method") == Some(&json!("notifications/progress")) {
            assert_eq!(value["params"]["progressToken"], "t1");
            assert_eq!(value["params"]["progress"], 1);
            saw_progress = true;
            continue;
        }
        assert_eq!(value.get("id"), Some(&json!(2)), "{value}");
        assert_eq!(value["result"]["content"][0]["text"], "done");
        break;
    }
    assert!(saw_progress, "plugin progress was not forwarded");
}

#[test]
fn legacy_bridge_initializes_and_notifies_list_changes() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let mut mcp = sandbox.spawn_mcp("legacy");

    let initialized = mcp.request(
        1,
        "initialize",
        json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"}
        }),
    );
    let result = initialized.get("result").expect("initialize result");
    assert_eq!(result["protocolVersion"], "2025-11-25");
    assert_eq!(result["capabilities"]["tools"]["listChanged"], true);
    assert_eq!(result["serverInfo"]["name"], "svcd");
    assert!(result.get("resultType").is_none());

    mcp.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
    let ping = mcp.request(2, "ping", json!({}));
    assert_eq!(ping["result"], json!({}));

    let listed = mcp.request(3, "tools/list", json!({}));
    let result = listed.get("result").expect("legacy list result");
    assert!(result.get("resultType").is_none());
    assert!(result.get("ttlMs").is_none());
    let names = service_tool_names(&result["tools"]);
    assert_eq!(
        names,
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

    // Let the bridge take its first baseline poll before the list changes.
    std::thread::sleep(Duration::from_millis(1500));
    sandbox.start_plugin();

    // Keep the client busy while the list changes: a client that sends more
    // than one request per second must not starve the 1s list_changed poll.
    let deadline = Instant::now() + Duration::from_secs(6);
    let mut id = 10;
    let mut saw_list_changed = false;
    while Instant::now() < deadline && !saw_list_changed {
        mcp.send(json!({"jsonrpc": "2.0", "id": id, "method": "ping", "params": {}}));
        loop {
            let value = mcp.recv(Duration::from_secs(2));
            if value.get("method") == Some(&json!("notifications/tools/list_changed")) {
                saw_list_changed = true;
                continue;
            }
            if value.get("id") == Some(&json!(id)) {
                break;
            }
        }
        id += 1;
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(saw_list_changed, "busy legacy client starved list_changed");

    let listed = mcp.request(4, "tools/list", json!({}));
    let result = listed.get("result").expect("legacy list result");
    let names = tool_names(&result["tools"]);
    assert!(names.contains(&"demo.echo"), "{names:?}");

    let called = mcp.request(
        5,
        "tools/call",
        json!({"name": "demo.echo", "arguments": {}}),
    );
    let result = called.get("result").expect("legacy call result");
    assert!(result.get("resultType").is_none());
    assert_eq!(result["content"][0]["text"], "pong");

    // Legacy results carry the number too: it is part of the result the daemon
    // projected, and the legacy decoration leaves `_meta` alone (#347).
    let failed = mcp.request(
        6,
        "tools/call",
        json!({"name": "demo.fail", "arguments": {}}),
    );
    let result = failed.get("result").expect("legacy failure result");
    assert_eq!(result["isError"], true);
    assert!(
        result["_meta"]["io.svcd/call"].as_u64().is_some(),
        "legacy failures name the call: {result}"
    );
    assert!(result.get("resultType").is_none());
}

#[test]
fn bridge_exits_one_when_svcd_is_unreachable() {
    let sandbox = Sandbox::new();
    let mut mcp = sandbox.spawn_mcp("offline");

    let status = mcp.wait_exit(Duration::from_secs(10));

    assert_eq!(status.code(), Some(1), "stderr: {}", mcp.stderr());
    assert!(
        mcp.stderr().contains("svcd unreachable"),
        "stderr: {}",
        mcp.stderr()
    );
}

#[test]
fn multiple_bridges_can_share_one_svcd() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    sandbox.start_plugin();
    let mut one = sandbox.spawn_mcp("one");
    let mut two = sandbox.spawn_mcp("two");

    one.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list",
        "params": modern_params(json!({}))
    }));
    two.send(json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/list",
        "params": modern_params(json!({}))
    }));
    let first = one.recv_response(1, Duration::from_secs(10));
    let second = two.recv_response(1, Duration::from_secs(10));

    assert_eq!(
        tool_names(&first["result"]["tools"]),
        tool_names(&second["result"]["tools"])
    );
    assert!(tool_names(&first["result"]["tools"]).contains(&"demo.echo"));
}

#[test]
fn modern_bridge_paginates_tools_with_a_stable_cursor() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    sandbox.start_plugin();
    let mut mcp = sandbox.spawn_mcp("paged");

    let first = mcp.request(1, "tools/list", modern_params(json!({"limit": 1})));
    let first_result = first.get("result").expect("first result");
    let first_names = tool_names(&first_result["tools"]);
    assert_eq!(first_names.len(), 1);
    let cursor = first_result["nextCursor"]
        .as_str()
        .expect("next cursor")
        .to_string();

    let second = mcp.request(
        2,
        "tools/list",
        modern_params(json!({"limit": 1, "cursor": cursor})),
    );
    let second_result = second.get("result").expect("second result");
    let second_names = tool_names(&second_result["tools"]);
    assert_eq!(second_names.len(), 1);
    assert_ne!(first_names, second_names);

    let bad = mcp.request(
        3,
        "tools/list",
        modern_params(json!({"limit": 1, "cursor": "bm90LWEtY3Vyc29y"})),
    );
    assert_eq!(bad["error"]["code"], -32602);
}

#[test]
fn http_mcp_follows_the_loopback_admission_rule() {
    let (_sandbox, address, token) = http_sandbox(true);

    let body = modern_request(1, "server/discover", json!({}));
    let headers = mcp_headers("server/discover", "2026-07-28", None);

    // The sandbox binds loopback and sets an `auth_passwd`; the LAN state still
    // requires no credential there (ADR-0010), so `/mcp` admits the local
    // machine exactly like `/api/v1` does (#463). This is what makes a local
    // agent able to use the full `svcd.*` table without a password.
    let open = http(&address, "POST", "/mcp", &body, &headers);
    assert_eq!(open.status, 200, "{:?}", open.body);
    assert_eq!(open.json()["result"]["resultType"], "complete");

    // The cookie still proves nothing here, and a Bearer is still accepted when
    // one is offered (remote clients keep using it).
    let login_body = serde_json::to_vec(&json!({ "password": token })).expect("login body");
    let login = http(
        &address,
        "POST",
        "/login",
        &login_body,
        &[("Content-Type".to_string(), "application/json".to_string())],
    );
    assert_eq!(login.status, 200, "{:?}", login.body);
    let session_cookie = response_cookie(&login, "svcd_session").expect("session cookie");
    let mut cookie_headers = headers.clone();
    cookie_headers.push((
        "Cookie".to_string(),
        format!("svcd_session={}", session_cookie),
    ));
    let cookie_only = http(&address, "POST", "/mcp", &body, &cookie_headers);
    assert_eq!(cookie_only.status, 200, "{:?}", cookie_only.body);

    let with_bearer = http(
        &address,
        "POST",
        "/mcp",
        &body,
        &authorized(headers.clone(), &token),
    );
    assert_eq!(with_bearer.status, 200, "{:?}", with_bearer.body);

    // Cross-origin browser requests stay refused before admission, and the
    // method contract is untouched.
    let mut cross_origin = headers.clone();
    cross_origin.push(("Origin".to_string(), "http://evil.example".to_string()));
    let forbidden = http(&address, "POST", "/mcp", &body, &cross_origin);
    assert_eq!(forbidden.status, 403, "{:?}", forbidden.body);

    let get = http(&address, "GET", "/mcp", b"", &[]);
    assert_eq!(get.status, 405);
    assert_eq!(get.header("allow"), Some("POST"));
}

#[test]
fn http_mcp_discovers_lists_and_calls_with_stdio_semantics() {
    let (sandbox, address, token) = http_sandbox(true);

    let discover = mcp_post(
        &address,
        &token,
        "server/discover",
        &modern_request(1, "server/discover", json!({})),
        None,
    );
    assert_eq!(discover.status, 200, "{:?}", discover.body);
    assert_eq!(discover.header("content-type"), Some("application/json"));
    assert!(discover.header("mcp-session-id").is_none());
    assert!(!discover
        .headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("set-cookie")));
    let result = discover.json()["result"].clone();
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["supportedVersions"], json!(["2026-07-28"]));
    assert_eq!(result["capabilities"]["tools"]["listChanged"], false);
    assert_eq!(result["ttlMs"], 1000);
    assert_eq!(result["cacheScope"], "private");
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "svcd"
    );

    let listed = mcp_post(
        &address,
        &token,
        "tools/list",
        &modern_request(2, "tools/list", json!({})),
        None,
    );
    assert_eq!(listed.status, 200, "{:?}", listed.body);
    let result = listed.json()["result"].clone();
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["ttlMs"], 1000);
    assert_eq!(result["cacheScope"], "private");
    let names = tool_names(&result["tools"]);
    assert!(names.contains(&"demo.echo"), "{names:?}");
    assert!(names.contains(&"demo.fail"), "{names:?}");
    assert!(names.contains(&"demo.start"), "{names:?}");

    let called = mcp_post(
        &address,
        &token,
        "tools/call",
        &modern_request(
            3,
            "tools/call",
            json!({"name": "demo.echo", "arguments": {}}),
        ),
        Some("demo.echo"),
    );
    assert_eq!(called.status, 200, "{:?}", called.body);
    let result = called.json()["result"].clone();
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["text"], "pong");
    assert!(
        result["_meta"].get("io.svcd/call").is_none(),
        "a successful tool call carries no call number: {result}"
    );

    let failed = mcp_post(
        &address,
        &token,
        "tools/call",
        &modern_request(
            4,
            "tools/call",
            json!({"name": "demo.fail", "arguments": {}}),
        ),
        Some("demo.fail"),
    );
    let result = failed.json()["result"].clone();
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["isError"], true);
    assert_eq!(result["content"][0]["text"], "boom");
    // The failure names the request, so a client can find the svcd.log line (#347).
    assert!(
        result["_meta"]["io.svcd/call"].as_u64().is_some(),
        "a failed tool call names the call: {result}"
    );

    let unknown_tool = mcp_post(
        &address,
        &token,
        "tools/call",
        &modern_request(
            5,
            "tools/call",
            json!({"name": "demo.nope", "arguments": {}}),
        ),
        Some("demo.nope"),
    );
    assert_eq!(unknown_tool.status, 200);
    assert_eq!(unknown_tool.json()["error"]["code"], -32602);

    // A dead plugin only exposes <id>.start, exactly like the stdio bridge.
    sandbox.stop_plugin();
    let after_stop = mcp_post(
        &address,
        &token,
        "tools/list",
        &modern_request(6, "tools/list", json!({})),
        None,
    );
    let after_stop = after_stop.json();
    let names = service_tool_names(&after_stop["result"]["tools"]);
    assert_eq!(
        names,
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

    // No modern client notification exists in the core protocol; a
    // notification POST is still accepted with an empty 202.
    let notification = mcp_post(
        &address,
        &token,
        "notifications/cancelled",
        br#"{"jsonrpc":"2.0","method":"notifications/cancelled"}"#,
        None,
    );
    assert_eq!(notification.status, 202);
    assert!(notification.body.is_empty());

    // Legacy `initialize` is not spoken over HTTP; unknown methods use the
    // standard JSON-RPC error and HTTP 404.
    let initialize = mcp_post(
        &address,
        &token,
        "initialize",
        &modern_request(7, "initialize", json!({})),
        None,
    );
    assert_eq!(initialize.status, 404);
    assert_eq!(initialize.json()["error"]["code"], -32601);
}

#[test]
fn http_mcp_validates_mirrored_headers_and_versions() {
    let (_sandbox, address, token) = http_sandbox(false);
    let json_type = || ("Content-Type".to_string(), "application/json".to_string());

    // The protocol version header is required.
    let body = modern_request(1, "tools/list", json!({}));
    let headers = authorized(
        vec![json_type(), ("Mcp-Method".into(), "tools/list".into())],
        &token,
    );
    let res = http(&address, "POST", "/mcp", &body, &headers);
    assert_header_mismatch(&res);

    // The version header must match the body _meta, not stand alone.
    let headers = authorized(mcp_headers("tools/list", "2025-11-25", None), &token);
    let res = http(&address, "POST", "/mcp", &body, &headers);
    assert_header_mismatch(&res);

    // Mcp-Method is required for every request and must match the body.
    let headers = authorized(
        vec![
            json_type(),
            ("MCP-Protocol-Version".into(), "2026-07-28".into()),
        ],
        &token,
    );
    let res = http(&address, "POST", "/mcp", &body, &headers);
    assert_header_mismatch(&res);

    let headers = authorized(mcp_headers("tools/call", "2026-07-28", None), &token);
    let res = http(&address, "POST", "/mcp", &body, &headers);
    assert_header_mismatch(&res);

    // tools/call mirrors params.name into Mcp-Name.
    let call = modern_request(
        2,
        "tools/call",
        json!({"name": "demo.echo", "arguments": {}}),
    );
    let headers = authorized(mcp_headers("tools/call", "2026-07-28", None), &token);
    let res = http(&address, "POST", "/mcp", &call, &headers);
    assert_header_mismatch(&res);

    let headers = authorized(
        mcp_headers("tools/call", "2026-07-28", Some("demo.other")),
        &token,
    );
    let res = http(&address, "POST", "/mcp", &call, &headers);
    assert_header_mismatch(&res);

    // A version both header and body agree on, but the server does not
    // implement, is UnsupportedProtocolVersionError with the supported list.
    let unsupported = modern_request_versioned(3, "tools/list", json!({}), "1900-01-01");
    let headers = authorized(mcp_headers("tools/list", "1900-01-01", None), &token);
    let res = http(&address, "POST", "/mcp", &unsupported, &headers);
    assert_eq!(res.status, 400, "{:?}", res.body);
    let error = res.json()["error"].clone();
    assert_eq!(error["code"], -32022);
    assert_eq!(error["data"]["supported"], json!(["2026-07-28"]));

    // Missing per-request _meta is the core -32602 case, mapped to 400.
    let no_meta = br#"{"jsonrpc":"2.0","id":4,"method":"tools/list","params":{}}"#;
    let headers = authorized(mcp_headers("tools/list", "2026-07-28", None), &token);
    let res = http(&address, "POST", "/mcp", &no_meta[..], &headers);
    assert_eq!(res.status, 400, "{:?}", res.body);
    assert_eq!(res.json()["error"]["code"], -32602);

    // subscriptions/listen is deliberately not implemented; unknown methods
    // use the transport-level 404 with a MethodNotFoundError body.
    let listen = modern_request(5, "subscriptions/listen", json!({}));
    let headers = authorized(
        mcp_headers("subscriptions/listen", "2026-07-28", None),
        &token,
    );
    let res = http(&address, "POST", "/mcp", &listen, &headers);
    assert_eq!(res.status, 404, "{:?}", res.body);
    assert_eq!(res.json()["error"]["code"], -32601);

    // Malformed JSON is a parse error, not a 200.
    let headers = authorized(mcp_headers("tools/list", "2026-07-28", None), &token);
    let res = http(&address, "POST", "/mcp", b"{not json", &headers);
    assert_eq!(res.status, 400, "{:?}", res.body);
    assert_eq!(res.json()["error"]["code"], -32700);

    // Origin validation: same origin passes, any other origin is forbidden.
    let mut headers = authorized(mcp_headers("tools/list", "2026-07-28", None), &token);
    headers.push(("Origin".into(), format!("http://{}", address)));
    let res = http(&address, "POST", "/mcp", &body, &headers);
    assert_eq!(res.status, 200, "{:?}", res.body);

    let mut headers = authorized(mcp_headers("tools/list", "2026-07-28", None), &token);
    headers.push(("Origin".into(), "http://evil.example".into()));
    let res = http(&address, "POST", "/mcp", &body, &headers);
    assert_eq!(res.status, 403, "{:?}", res.body);
}

#[test]
fn http_mcp_caps_the_request_body_at_one_mib() {
    let (_sandbox, address, token) = http_sandbox(false);
    let headers = authorized(mcp_headers("tools/list", "2026-07-28", None), &token);

    // A larger declared body is rejected from Content-Length alone, before
    // any of it is read (the client never sends the payload).
    let over = http_declared(&address, "/mcp", 1024 * 1024 + 1, &headers);
    assert_eq!(over.status, 413, "{:?}", over.body);

    // Exactly 1 MiB passes the size gate and fails in the JSON parser, which
    // proves the cap is inclusive rather than an off-by-one.
    let body = vec![b' '; 1024 * 1024];
    let exact = http(&address, "POST", "/mcp", &body, &headers);
    assert_eq!(exact.status, 400, "{:?}", exact.body);
    assert_eq!(exact.json()["error"]["code"], -32700);
}

/// A plugin with no protocol channel answers its capabilities with a one-shot
/// hook (#342): the tool is still listed and callable over MCP, and the hook's
/// stdout is the result.
#[test]
fn a_capability_hook_answers_tools_call() {
    let mut sandbox = Sandbox::new();
    sandbox.write_hook_plugin();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    let started = sandbox.run_svc(&["start", "hookplug"]);
    assert_eq!(
        started.status.code(),
        Some(0),
        "svc start failed: {}",
        String::from_utf8_lossy(&started.stderr)
    );

    let mut mcp = sandbox.spawn_mcp("hooked");
    let listed = mcp.request(1, "tools/list", modern_params(json!({"limit": 100})));
    let names = tool_names(&listed["result"]["tools"]);
    assert!(names.contains(&"hookplug.mode"), "{names:?}");

    let called = mcp.request(
        2,
        "tools/call",
        modern_params(json!({"name": "hookplug.mode", "arguments": {}})),
    );
    let result = called.get("result").expect("call result");
    assert_eq!(result["isError"], false, "{result}");
    let text = result["content"][0]["text"].as_str().expect("text");
    let value: Value = serde_json::from_str(text).expect("the hook prints JSON");
    assert_eq!(value["mode"], "tproxy");

    // A hook that fails is a tool error that names its exit, not a timeout and
    // never a successful call with an empty answer.
    let failed = mcp.request(
        3,
        "tools/call",
        modern_params(json!({"name": "hookplug.fail", "arguments": {}})),
    );
    let failed = failed.get("result").expect("call result");
    assert_eq!(failed["isError"], true, "{failed}");
    let detail = failed["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    assert!(detail.contains("exited"), "{detail}");
    assert!(!detail.contains("timed out"), "{detail}");

    // The hook log names each run with the request number (#348), and the MCP
    // failure carries the same number (#347): the chain closes end to end.
    let failed_call = failed["_meta"]["io.svcd/call"]
        .as_u64()
        .expect("the failure names its call");
    let log = fs::read_to_string(sandbox.logs.join("hookplug-hooks.log")).expect("hook log");
    assert!(
        log.contains(&format!("call={failed_call} fail start")),
        "the hook log names the request; wanted call={failed_call} fail start in:\n{log}"
    );
    assert!(
        log.contains("boom"),
        "the hook's stderr stays in the log:\n{log}"
    );
}

/// When the Admin endpoint is unreachable, an Admin-tier management call is a
/// tool error rather than a dead session, and the bridge keeps serving the
/// tools it can still reach (#420, #430).
#[cfg(unix)]
#[test]
fn an_unreachable_admin_endpoint_is_a_tool_error() {
    use std::os::unix::fs::PermissionsExt;

    // Root opens a 000-mode socket regardless of mode bits; the test only
    // proves anything as a normal user.
    // SAFETY: `geteuid` takes no arguments and dereferences nothing.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    sandbox.wait_for_daemon();
    sandbox.start_plugin();

    let admin = sandbox.data.join("run").join("svcd-admin.sock");
    let original = fs::metadata(&admin).expect("admin socket").permissions();
    fs::set_permissions(&admin, fs::Permissions::from_mode(0o000)).expect("chmod");

    let mut mcp = sandbox.spawn_mcp("tier");
    let called = mcp.request(
        1,
        "tools/call",
        modern_params(json!({"name": "svcd.enable", "arguments": {"id": "demo"}})),
    );
    fs::set_permissions(&admin, original).expect("restore admin socket");

    let result = called.get("result").expect("tool result");
    assert_eq!(result["isError"], true, "{result}");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap_or("")
            .contains("not authorized"),
        "{result}"
    );

    // The bridge is still alive: a User-tier request still works.
    let listed = mcp.request(2, "tools/list", modern_params(json!({})));
    assert!(listed.get("error").is_none(), "{listed}");
}
