use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use serde_json::{json, Value};

mod support;

struct Sandbox {
    root: PathBuf,
    binary: PathBuf,
}

impl Sandbox {
    fn new() -> Self {
        let root = support::sandbox_root("cli");
        fs::create_dir_all(root.join("logs")).expect("create logs");

        let binary_name = if cfg!(windows) { "svc.exe" } else { "svc" };
        let binary = root.join(binary_name);
        support::install_multicall(Path::new(env!("CARGO_BIN_EXE_svcd")), &[&binary]);

        Sandbox { root, binary }
    }

    fn config_dir(&self) -> PathBuf {
        self.root.join("config")
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("data")
    }

    fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    fn write_definition(&self, name: &str, definition: Value) {
        let directory = self.config_dir().join("services.d");
        fs::create_dir_all(&directory).expect("create services.d");
        fs::write(
            directory.join(format!("{}.json", name)),
            serde_json::to_vec_pretty(&definition).expect("serialize definition"),
        )
        .expect("write definition");
    }

    /// The path of one multicall alias in this sandbox, copied from the binary
    /// `new` installed. Windows reports a sharing violation while another
    /// sandbox's copy of the freshly written binary is still being scanned or
    /// released, so the copy retries.
    fn alias(&self, name: &str) -> PathBuf {
        let suffix = if cfg!(windows) { ".exe" } else { "" };
        let binary = self.root.join(format!("{}{}", name, suffix));
        if binary == self.binary {
            return binary;
        }
        let mut last = None;
        for _ in 0..50 {
            match fs::copy(&self.binary, &binary) {
                Ok(_) => {
                    last = None;
                    break;
                }
                Err(error) => {
                    last = Some(error);
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
        if let Some(error) = last {
            panic!("copy alias {name}: {error}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o755))
                .expect("make alias executable");
        }
        binary
    }

    /// Run an installed alias (`svc` / `plugin` / `mcp` / `svcd`) from this
    /// sandbox. The multicall binary dispatches on its file stem.
    fn run_as(&self, name: &str, args: &[&str]) -> Output {
        let binary = self.alias(name);
        if binary == self.binary {
            return self.run(args);
        }
        let mut command = Command::new(&binary);
        command
            .args(args)
            .env("SVCD_CONFIG_DIR", self.config_dir())
            .env("SVCD_DATA_DIR", self.data_dir())
            .env("SVCD_LOG_DIR", self.logs_dir())
            // The tune document derives its numbers from the memory probe; pin
            // it so writing the document back cannot drift when the host's free
            // memory changes between the two runs (#285).
            .env("SVCD_PROBE_AVAILABLE_MEMORY", "8589934592")
            .env("SVCD_TEST_UNPRIVILEGED", "1");
        command.output().expect("run alias")
    }

    /// `svcd` (not the `svc` alias `run` uses) with string environment, for the
    /// keys a test needs to force: `SVCD_USER=0` is service mode without
    /// touching the host's privilege, `SVCD_TEST_NO_SERVICE_RESTART=1` pins a
    /// host with no init system to lean on.
    fn run_svcd_with_env(&self, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut command = Command::new(self.alias("svcd"));
        command
            .args(args)
            .env("SVCD_CONFIG_DIR", self.config_dir())
            .env("SVCD_DATA_DIR", self.data_dir())
            .env("SVCD_LOG_DIR", self.logs_dir())
            .env("SVCD_PROBE_AVAILABLE_MEMORY", "8589934592");
        for (key, value) in envs {
            command.env(key, value);
        }
        command.output().expect("run svcd with env")
    }

    /// The same command with extra environment, for the keys a test needs to
    /// pin (`SVCD_DATA_DIR`) without changing what `run` sets.
    fn run_env(&self, args: &[&str], envs: &[(&str, &std::path::Path)]) -> Output {
        let mut command = Command::new(&self.binary);
        command
            .args(args)
            .env("SVCD_CONFIG_DIR", self.config_dir())
            .env("SVCD_LOG_DIR", self.logs_dir())
            .env("SVCD_PROBE_AVAILABLE_MEMORY", "8589934592")
            .env("SVCD_TEST_UNPRIVILEGED", "1");
        for (key, value) in envs {
            command.env(key, value);
        }
        command.output().expect("run svc with env")
    }

    fn run(&self, args: &[&str]) -> Output {
        let mut command = Command::new(&self.binary);
        command
            .args(args)
            .env("SVCD_CONFIG_DIR", self.config_dir())
            .env("SVCD_DATA_DIR", self.data_dir())
            .env("SVCD_LOG_DIR", self.logs_dir())
            .env("SVCD_PROBE_AVAILABLE_MEMORY", "8589934592")
            .env("SVCD_TEST_UNPRIVILEGED", "1");
        // Parallel tests can briefly hit ETXTBSY while another sandbox copies
        // the multicall binary on a shared filesystem. Retry the exec only.
        for attempt in 0..50 {
            match command.output() {
                Ok(output) => return output,
                Err(error) if is_executable_busy(&error) && attempt < 49 => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => panic!("run svc: {error}"),
            }
        }
        unreachable!("the retry loop returns or panics")
    }
}

fn is_executable_busy(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::ExecutableFileBusy || error.raw_os_error() == Some(26)
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn absolute_exec() -> String {
    if cfg!(windows) {
        r"C:\Windows\System32\cmd.exe".to_string()
    } else {
        "/bin/sh".to_string()
    }
}

fn definition(id: &str) -> Value {
    json!({
        "schema": 1,
        "id": id,
        "version": "1.0.0",
        "desc": "demo service",
        "protocol": 1,
        "exec": { "path": absolute_exec(), "args": [], "ready": "exec" },
        "dependencies": []
    })
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

#[test]
fn list_without_a_daemon_reports_unreachable() {
    let sandbox = Sandbox::new();
    sandbox.write_definition("demo", definition("demo"));

    let output = sandbox.run(&["list"]);

    // The offline fallback is gone: a reachable daemon is required, and a dead
    // one must be reported instead of printing an empty table.
    assert_eq!(output.status.code(), Some(2), "stderr: {}", stderr(&output));
    assert!(
        stderr(&output).contains("svcd unreachable"),
        "stderr:\n{}",
        stderr(&output)
    );
}

/// The config is derived once at each entry. A broken file is a hard error
/// instead of a silent fallback to defaults; `--help`/usage stays available
/// because it never bootstraps.
#[test]
fn a_broken_config_is_a_hard_error_for_every_entry() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.config_dir()).expect("config dir");
    fs::write(
        sandbox.config_dir().join("svcd.conf"),
        "bind = not-an-address\n",
    )
    .expect("broken conf");

    for (name, args) in [("svc", &["list"][..]), ("plugin", &["list"][..])] {
        let output = sandbox.run_as(name, args);
        assert_eq!(output.status.code(), Some(1), "{name}: {}", stderr(&output));
        assert!(
            stderr(&output).contains("invalid config"),
            "{name}: {}",
            stderr(&output)
        );
    }

    // The daemon entry reports it before touching any service.
    let conf = sandbox.config_dir().join("svcd.conf");
    let mut daemon_command = Command::new(env!("CARGO_BIN_EXE_svcd"));
    daemon_command
        .arg("run")
        .arg("--foreground")
        .arg("--conf")
        .arg(&conf)
        .env("SVCD_CONFIG_DIR", sandbox.config_dir());
    let daemon = daemon_command.output().expect("run daemon entry");
    assert_eq!(daemon.status.code(), Some(1), "{}", stderr(&daemon));
    assert!(
        stderr(&daemon).contains("invalid config"),
        "{}",
        stderr(&daemon)
    );

    // MCP is an entry too: no stdin is read before the bootstrap fails. The
    // multicall binary dispatches on its file stem, so it must be `mcp`.
    let mcp = sandbox.run_as("mcp", &[]);
    assert_eq!(mcp.status.code(), Some(1), "{}", stderr(&mcp));
    assert!(stderr(&mcp).contains("invalid config"), "{}", stderr(&mcp));

    // Usage does not need a config.
    assert_eq!(sandbox.run(&["--help"]).status.code(), Some(64));

    // Stopping only pings the control endpoint: a broken config must not turn
    // a stop into "invalid config" (there would be no way to stop the daemon).
    let stop = sandbox.run_as("svcd", &["shutdown"]);
    assert_eq!(stop.status.code(), Some(2), "{}", stderr(&stop));
    assert!(
        !stderr(&stop).contains("invalid config"),
        "{}",
        stderr(&stop)
    );
}

/// `plugin bundle` works on a directory: it needs no runtime directories, so a
/// broken config must not block it (only the entries that need a directory
/// bootstrap).
#[test]
fn plugin_bundle_does_not_need_a_runtime_config() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.config_dir()).expect("config dir");
    fs::write(sandbox.config_dir().join("svcd.conf"), "bind = nope\n").expect("broken conf");

    let source = sandbox.root.join("source");
    fs::create_dir_all(source.join("payload/bin")).expect("payload");
    let exec = source.join("payload/bin/demo");
    fs::write(&exec, b"#!/bin/sh\nexit 0\n").expect("exec");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let out = sandbox.root.join("demo.spk");
    let output = sandbox.run_as(
        "plugin",
        &[
            "bundle",
            source.to_str().expect("utf8"),
            "--unsigned",
            "--id",
            "demo",
            "--exec",
            "payload/bin/demo",
            "-o",
            out.to_str().expect("utf8"),
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(out.is_file(), "bundle output missing");
}

#[test]
fn usage_errors_exit_sixty_four() {
    let sandbox = Sandbox::new();

    for args in [
        vec![],
        vec!["status"],
        vec!["status", "one", "two"],
        vec!["list", "--json"],
        vec!["describe", "demo"],
        vec!["logs"],
        vec!["logs", "demo", "--lines", "nope"],
    ] {
        let output = sandbox.run(&args);
        assert_eq!(
            output.status.code(),
            Some(64),
            "args {:?} stderr: {}",
            args,
            stderr(&output)
        );
        assert!(stderr(&output).contains("usage:"));
    }
}

#[test]
fn daemon_commands_exit_two_until_the_channel_exists() {
    let sandbox = Sandbox::new();
    sandbox.write_definition("demo", definition("demo"));

    for verb in ["start", "stop", "restart", "enable", "disable"] {
        let output = sandbox.run(&[verb, "demo"]);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{} stderr: {}",
            verb,
            stderr(&output)
        );
        assert!(stderr(&output).contains("unreachable"));
    }
}

/// #317: `svcd restart` takes the same route as a settings save and an upgrade.
/// A host with no restart program does not pretend to have restarted: it prints
/// the command to run and fails.
#[test]
fn restart_without_a_restart_program_prints_the_command() {
    let sandbox = Sandbox::new();
    let output = sandbox.run_svcd_with_env(
        &["restart"],
        &[("SVCD_USER", "0"), ("SVCD_TEST_NO_SERVICE_RESTART", "1")],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let text = stderr(&output);
    assert!(text.contains("restart the svcd service yourself"), "{text}");
}

#[test]
fn logs_print_the_tail_without_a_daemon() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.logs_dir().join("demo.log"), "one\ntwo\nthree\n").expect("write log");

    let output = sandbox.run(&["logs", "demo", "--lines", "2"]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), "two\nthree\n");
}

#[test]
fn logs_read_svcd_log_and_missing_logs_exit_one() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.logs_dir().join("svcd.log"), "svcd starting\n").expect("write log");

    let output = sandbox.run(&["logs", "svcd"]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(stdout(&output), "svcd starting\n");

    let missing = sandbox.run(&["logs", "missing"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("no log"));
}

const STATS_OLDER: &str = "2023-11-14T22:13:20.123Z INFO  stats demo calls=1 errors=0 in_flight=0 sum_ms=10 max_ms=10 age_s=300 last_s_ago=100 cap.echo=1\n";
const STATS_ALPHA: &str = "2023-11-14T22:13:25.123Z INFO  stats alpha calls=2 errors=1 in_flight=1 sum_ms=20 max_ms=15 age_s=300 last_s_ago=5 err.timeout=1 cap.echo=2\n";
const STATS_DEMO: &str = "2023-11-14T22:13:30.123Z INFO  stats demo calls=5 errors=2 in_flight=0 sum_ms=90 max_ms=40 age_s=600 last_s_ago=0 err.timeout=1 err_other=1 cap.echo=4 cap_other=1\n";

/// #180：`svc logs stats` 走「特殊 id」路径读原始 stats.log，不新增动词。
#[test]
fn logs_stats_reads_the_raw_stats_log() {
    let sandbox = Sandbox::new();
    fs::write(sandbox.logs_dir().join("stats.log"), STATS_DEMO).expect("write stats log");

    let output = sandbox.run(&["logs", "stats"]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(stdout(&output), STATS_DEMO);
}

/// 跟随起点在打印前取好：这里先读到尾部那一行，再追加一行，跟随必须打印它。
#[test]
fn logs_stats_follow_prints_a_line_appended_after_the_tail() {
    struct KillChild(std::process::Child);
    impl Drop for KillChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let sandbox = Sandbox::new();
    let path = sandbox.logs_dir().join("stats.log");
    fs::write(&path, STATS_OLDER).expect("write stats log");

    let mut child = KillChild(
        Command::new(&sandbox.binary)
            .args(["logs", "stats", "--follow"])
            .env("SVCD_CONFIG_DIR", sandbox.config_dir())
            .env("SVCD_DATA_DIR", sandbox.data_dir())
            .env("SVCD_LOG_DIR", sandbox.logs_dir())
            .env("SVCD_PROBE_AVAILABLE_MEMORY", "8589934592")
            .env("SVCD_TEST_UNPRIVILEGED", "1")
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn svc logs stats --follow"),
    );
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
        .expect("the tail line");
    assert!(first.contains("calls=1"), "{first}");
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open stats log");
    std::io::Write::write_all(&mut file, STATS_DEMO.as_bytes()).expect("append a stats line");
    let followed = receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("the followed line");

    assert_eq!(followed, STATS_DEMO);
    assert!(child.0.try_wait().expect("child state").is_none());
}

/// #180（维护者补充）：`svc stats` 是按服务的汇总入口，`--json` 的字段名与
/// stats.log 的键一致。
#[test]
fn stats_summarizes_the_latest_line_per_service() {
    let sandbox = Sandbox::new();
    fs::write(
        sandbox.logs_dir().join("stats.log"),
        format!("{STATS_OLDER}{STATS_ALPHA}{STATS_DEMO}"),
    )
    .expect("write stats log");

    let output = sandbox.run(&["stats"]);
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("SERVICE"), "{text}");
    assert!(text.contains("LAST_S_AGO"), "{text}");
    assert!(
        text.contains("  demo errors: err.timeout=1 err_other=1"),
        "{text}"
    );
    assert!(
        text.contains("  demo capabilities: cap.echo=4 cap_other=1"),
        "{text}"
    );
    assert!(text.contains("  alpha errors: err.timeout=1"), "{text}");
    // 每个服务只出现一行：demo 用的是最后一行（calls=5、age_s=600），不是旧的。
    let demo_row = text
        .lines()
        .find(|line| line.starts_with("demo "))
        .expect("the demo row");
    assert!(demo_row.contains(" 5 "), "calls=5: {demo_row:?}");
    assert!(demo_row.contains("600"), "age_s=600: {demo_row:?}");

    let json_output = sandbox.run(&["stats", "--json"]);
    assert_eq!(
        json_output.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&json_output)
    );
    let rows: Value = serde_json::from_str(&stdout(&json_output)).expect("stats json");
    let rows = rows.as_array().expect("an array");
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["service"], "alpha");
    assert_eq!(rows[0]["calls"], 2);
    assert_eq!(rows[0]["last_s_ago"], 5);
    assert_eq!(rows[0]["err.timeout"], 1);
    assert_eq!(rows[1]["service"], "demo");
    assert_eq!(rows[1]["calls"], 5);
    assert_eq!(rows[1]["age_s"], 600);
    assert_eq!(rows[1]["cap_other"], 1);
    assert!(rows[1].get("buckets").is_none(), "{:?}", rows[1]);
}

#[test]
fn stats_without_a_file_says_there_is_nothing_yet() {
    let sandbox = Sandbox::new();

    let output = sandbox.run(&["stats"]);
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    // bb48c6db 把空态文案改成「说清楚读的是哪个文件」，这里跟上。
    assert!(stdout(&output).contains("no call statistics in"));

    let json_output = sandbox.run(&["stats", "--json"]);
    assert_eq!(json_output.status.code(), Some(0));
    assert_eq!(stdout(&json_output).trim(), "[]");
}

#[test]
fn logs_filter_by_level_and_pass_unlevelled_lines_through() {
    let sandbox = Sandbox::new();
    fs::write(
        sandbox.logs_dir().join("demo.log"),
        "2023-11-14T22:13:20.000Z INFO  svcd quiet\n\
         2023-11-14T22:13:21.000Z WARN  svcd careful\n\
         2023-11-14T22:13:22.000Z ERROR svcd boom\n\
         old format line\n",
    )
    .expect("write log");

    let output = sandbox.run(&["logs", "demo", "--level", "warn"]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "2023-11-14T22:13:21.000Z WARN  svcd careful\n\
         2023-11-14T22:13:22.000Z ERROR svcd boom\n\
         old format line\n"
    );

    let invalid = sandbox.run(&["logs", "demo", "--level", "loud"]);
    assert_eq!(
        invalid.status.code(),
        Some(64),
        "stderr: {}",
        stderr(&invalid)
    );
}

#[test]
fn logs_all_merges_files_by_timestamp() {
    let sandbox = Sandbox::new();
    fs::write(
        sandbox.logs_dir().join("svcd.log"),
        "2023-11-14T22:13:20.000Z INFO  svcd one\n\
         2023-11-14T22:13:23.000Z INFO  svcd four\n",
    )
    .expect("write svcd log");
    fs::write(
        sandbox.logs_dir().join("demo.log"),
        "2023-11-14T22:13:21.000Z INFO  plugin:demo two\n\
         2023-11-14T22:13:22.000Z INFO  plugin:demo three\n",
    )
    .expect("write demo log");

    let output = sandbox.run(&["logs", "--all"]);

    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "2023-11-14T22:13:20.000Z INFO  svcd one\n\
         2023-11-14T22:13:21.000Z INFO  plugin:demo two\n\
         2023-11-14T22:13:22.000Z INFO  plugin:demo three\n\
         2023-11-14T22:13:23.000Z INFO  svcd four\n"
    );
}

/// Test-only Ed25519 public key. `samples/keys/` is generated locally by
/// `tools/gen_sample_key.mjs` and never committed, so tests must not read it.
const SAMPLE_PUBLIC_KEY: &str = "-----BEGIN PUBLIC KEY-----\n\
MCowBQYDK2VwAyEAOLVjY8cVextWNtjO6wCg0g25/7mN+wRpMkd597CV3Nk=\n\
-----END PUBLIC KEY-----\n";

#[test]
fn compat_reports_and_provisions_the_device_id() {
    let sandbox = Sandbox::new();

    let output = sandbox.run(&["compat"]);
    assert_eq!(output.status.code(), Some(0), "stderr: {}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("platform:"), "compat:\n{}", text);
    assert!(text.contains("device:        -"), "compat:\n{}", text);

    let json = sandbox.run(&["compat", "--json"]);
    assert_eq!(json.status.code(), Some(0));
    let value: Value = serde_json::from_str(&stdout(&json)).expect("compat json");
    assert_eq!(value["schema_max"], 1);
    assert!(value["device"].is_null(), "{value}");

    let init = sandbox.run(&["compat", "init", "--device", "sr6110"]);
    assert_eq!(init.status.code(), Some(0), "stderr: {}", stderr(&init));
    assert!(sandbox.config_dir().join("compat.conf").is_file());

    let text = stdout(&sandbox.run(&["compat"]));
    assert!(text.contains("sr6110"), "compat:\n{}", text);

    let bad = sandbox.run(&["compat", "init", "--device", "SR6110"]);
    assert_eq!(bad.status.code(), Some(1));
    assert!(stderr(&bad).contains("device id"), "{}", stderr(&bad));
}

#[test]
fn trust_add_list_and_remove_manage_the_trust_store() {
    let sandbox = Sandbox::new();
    let public_key = sandbox.root.join("sample-2026.pub");
    fs::write(&public_key, SAMPLE_PUBLIC_KEY).expect("write public key");

    let added = sandbox.run(&["trust", "add", public_key.to_str().expect("utf8")]);
    assert_eq!(added.status.code(), Some(0), "stderr: {}", stderr(&added));
    assert!(stdout(&added).contains("sample-2026"));
    let stored = sandbox.config_dir().join("trust.d").join("sample-2026.pub");
    assert!(stored.is_file());

    let listed = sandbox.run(&["trust", "list"]);
    assert_eq!(listed.status.code(), Some(0), "stderr: {}", stderr(&listed));
    assert!(stdout(&listed).contains("sample-2026"));

    let removed = sandbox.run(&["trust", "remove", "sample-2026"]);
    assert_eq!(
        removed.status.code(),
        Some(0),
        "stderr: {}",
        stderr(&removed)
    );
    assert!(!stored.exists());

    let missing = sandbox.run(&["trust", "remove", "sample-2026"]);
    assert_eq!(missing.status.code(), Some(1));

    let bad = sandbox.root.join("bad.pub");
    fs::write(&bad, "not a public key").expect("bad key");
    let rejected = sandbox.run(&["trust", "add", bad.to_str().expect("utf8")]);
    assert_eq!(
        rejected.status.code(),
        Some(1),
        "stdout: {}",
        stdout(&rejected)
    );
    assert!(!sandbox
        .config_dir()
        .join("trust.d")
        .join("bad.pub")
        .exists());
}

#[test]
fn config_tune_prints_a_document_that_derives_the_same_values() {
    let sandbox = Sandbox::new();
    let output = sandbox.run_as("svc", &["config", "tune"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = stdout(&output);
    for needle in [
        "# machine:",
        "memory budget:",
        "% of the",
        "mem_budget_bytes =",
        "workload =",
        "max_connections =",
        "# disk (does not enter the memory budget):",
    ] {
        assert!(text.contains(needle), "missing {needle} in:\n{text}");
    }

    // The printed text is a document: writing it back must derive the same
    // numbers, which is what "写入后运行时以 svcd.conf 为准" means.
    fs::create_dir_all(sandbox.config_dir()).expect("config dir");
    fs::write(sandbox.config_dir().join("svcd.conf"), &text).expect("write tuned conf");
    let again = sandbox.run_as("svc", &["config", "tune"]);
    assert_eq!(
        again.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let tuned = |output: &Output| {
        stdout(output)
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        tuned(&again),
        tuned(&output),
        "a tuned document must not drift"
    );
}

#[test]
fn config_tune_write_keeps_one_block_and_the_rest_of_the_document() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.config_dir()).expect("config dir");
    let conf = sandbox.config_dir().join("svcd.conf");
    fs::write(&conf, "bind = 127.0.0.1:8787\n").expect("write conf");

    let output = sandbox.run_as("svc", &["config", "tune", "--write"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = fs::read_to_string(&conf).expect("read conf");
    assert!(text.starts_with("bind = 127.0.0.1:8787\n"), "{text}");
    assert!(text.contains("# BEGIN svcd config tune"), "{text}");
    assert!(text.contains("max_connections ="), "{text}");

    // Re-running owns exactly one block, and the document still loads.
    let output = sandbox.run_as("svc", &["config", "tune", "--write"]);
    assert_eq!(output.status.code(), Some(0));
    let text = fs::read_to_string(&conf).expect("read conf");
    assert_eq!(
        text.matches("# BEGIN svcd config tune").count(),
        1,
        "{text}"
    );
    assert_eq!(text.matches("# END svcd config tune").count(), 1, "{text}");

    let output = sandbox.run_as("svc", &["config", "tune"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "the written document must load: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn status_resources_reports_the_last_start_and_falls_back_without_one() {
    let sandbox = Sandbox::new();
    let data = sandbox.root.join("data");
    fs::create_dir_all(data.join("run").join("resources")).expect("data dir");

    // No snapshot yet: the command still answers and says where the numbers
    // came from.
    let output = sandbox.run_env(
        &["status", "--resources", "--json"],
        &[("SVCD_DATA_DIR", &data)],
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("resource report");
    assert!(report["budget_quantized"].as_u64().unwrap() >= 64 * 1024 * 1024);
    assert!(report["worst_case"].as_u64().unwrap() <= report["budget_quantized"].as_u64().unwrap());

    // A snapshot stands in for the last start.
    fs::write(
        data.join("run").join("resources").join("startup.json"),
        serde_json::to_vec_pretty(&report).expect("serialize"),
    )
    .expect("write snapshot");
    let output = sandbox.run_env(&["status", "--resources"], &[("SVCD_DATA_DIR", &data)]);
    assert_eq!(output.status.code(), Some(0));
    let text = stdout(&output);
    for needle in ["source:  last start", "memory:", "workload:", "worst case:"] {
        assert!(text.contains(needle), "missing {needle} in:\n{text}");
    }

    // Without a snapshot the command still answers and says where the numbers
    // came from. This sandbox runs in system mode, so the machine-wide data dir
    // is not ours to assume empty: a host that really runs svcd leaves
    // `run/resources/startup.json` there and the answer becomes "last start".
    // An empty sandbox data dir is the same "no snapshot yet" state without
    // depending on the host.
    let empty = sandbox.root.join("empty-data");
    fs::create_dir_all(&empty).expect("empty data dir");
    let plain = sandbox.run_env(&["status", "--resources"], &[("SVCD_DATA_DIR", &empty)]);
    assert_eq!(plain.status.code(), Some(0), "{}", stderr(&plain));
    assert!(
        stdout(&plain).contains("this process"),
        "without a snapshot the source must say so:\n{}",
        stdout(&plain)
    );
}

#[test]
fn an_unrunnable_document_is_still_inspectable() {
    let sandbox = Sandbox::new();
    fs::create_dir_all(sandbox.config_dir()).expect("config dir");
    // The connection floor is eight, and eight 8 MiB stacks already exceed a
    // 32 MiB budget: the invariant adds the two loop threads on top, so the
    // document is refused on every host.
    // Leaving the connection count unconfigured would instead let the solver
    // pick a count that fits, which is a runnable plan and not this test.
    fs::write(
        sandbox.config_dir().join("svcd.conf"),
        "mem_budget_bytes = 33554432\nrequest_stack_bytes = 8388608\nblocking_threads = 8\nmax_connections = 64\n",
    )
    .expect("write conf");

    // The status and tuning views still answer: they are how the operator finds
    // out what is wrong.
    let output = sandbox.run(&["status", "--resources"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout(&output).contains("refused:"),
        "the refusal must be visible:\n{}",
        stdout(&output)
    );
    assert!(
        stdout(&output).contains("thread stacks"),
        "the refusal must name the stacks that do not fit:\n{}",
        stdout(&output)
    );

    let output = sandbox.run(&["config", "tune"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout(&output).contains("WARNING: the daemon refuses to start"),
        "the tuning output must warn:\n{}",
        stdout(&output)
    );

    // The process entry that would run the daemon keeps refusing, with a
    // readable reason and a non-zero exit code. `user status` goes through the
    // strict bootstrap without needing a daemon.
    let output = sandbox.run_as("svcd", &["user", "status"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("does not fit"),
        "{}",
        stderr(&output)
    );
}

/// Pins the wording that `tools/check_features.py` looks for inside release
/// archives. That notice is the only trace of "this build has no desktop
/// shell", so rewording it has to fail here before it can silently turn the
/// archive check green (a gui build replaces this branch and never contains
/// it, which is what the release rows assert).
#[test]
#[cfg(not(feature = "gui"))]
fn svc_ui_without_the_desktop_shell_prints_the_marker() {
    let sandbox = Sandbox::new();
    let output = sandbox.run(&["ui"]);
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    let notice = "svc: this build has no desktop UI; rebuild with --features gui";
    assert!(
        stderr(&output).lines().any(|line| line == notice),
        "the headless build must print the marker line tools/check_features.py greps for:\n{}",
        stderr(&output)
    );
}

#[test]
fn multicall_falls_back_to_copy_when_link_fails() {
    let root = support::sandbox_root("multicall-fallback");
    let copy = root.join("svc-copy");
    let source = Path::new(env!("CARGO_BIN_EXE_svcd"));
    support::link_or_copy_with(source, &copy, |_, _| {
        Err(std::io::Error::other("injected link failure"))
    })
    .expect("the fallback copies when the link fails");
    assert_eq!(
        fs::read(&copy).expect("read fallback copy"),
        fs::read(source).expect("read source binary")
    );
}

#[test]
fn flow_without_a_subcommand_prints_usage() {
    let sandbox = Sandbox::new();
    let output = sandbox.run_as("flow", &[]);
    assert_eq!(output.status.code(), Some(64));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("usage: flow"), "{stderr}");
    assert!(stderr.contains("run <id> [--binding"), "{stderr}");
    assert!(stderr.contains("validate <file>"), "{stderr}");
}

/// `flow validate` 是唯一不依赖 daemon 的动词：本地校验 flow/2.0 并编译 Plan。
#[test]
fn flow_validate_checks_a_v4_document_locally() {
    let sandbox = Sandbox::new();
    let path = sandbox.root.join("demo.flow.json");
    fs::write(
        &path,
        serde_json::to_vec_pretty(&json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{"id": "fetch", "kind": "task", "uses": "http.get@1"}],
                "edges": []
            }
        }))
        .expect("encode"),
    )
    .expect("write flow");
    let output = sandbox.run_as("flow", &["validate", path.to_str().expect("path")]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(stdout(&output), "ok\n");

    // v1 文档明确拒绝：v1 执行器已经删除，不再发给 daemon。
    let legacy = sandbox.root.join("legacy.flow.json");
    fs::write(
        &legacy,
        r#"{"schema":1,"id":"demo","version":"1.0.0","desc":"x","flow":{"steps":[]}}"#,
    )
    .expect("write v1 flow");
    let output = sandbox.run_as("flow", &["validate", legacy.to_str().expect("path")]);
    assert_eq!(output.status.code(), Some(64));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("flow/2.0"), "{stderr}");
}

#[test]
fn flow_reports_an_unreachable_daemon() {
    let sandbox = Sandbox::new();
    let output = sandbox.run_as("flow", &["list"]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unreachable"), "{stderr}");
}

#[test]
fn flow_run_reports_an_unreachable_daemon() {
    let sandbox = Sandbox::new();
    let output = sandbox.run_as("flow", &["run", "demo", "--binding", "svc.version@1=svc"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("unreachable"), "{stderr}");
}

#[test]
fn svc_flow_is_gone() {
    let sandbox = Sandbox::new();
    let output = sandbox.run_as("svc", &["flow", "list"]);
    assert_eq!(output.status.code(), Some(64));
}
