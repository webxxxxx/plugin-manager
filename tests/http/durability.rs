//! #696：真进程 kill - 恢复矩阵（耐久性档）。
//!
//! 起真的 `svcd run --foreground` 子进程，用 `SVCD_TEST_CRASH_AFTER` 在指定
//! journal/compact 点让 daemon 自己 SIGKILL，然后同 data 目录重启，断言恢复结果。
//! 快速逻辑档仍在 `orchestrate::ops::engine::tests::retention`。
#![cfg(feature = "flow")]

use super::support::target;
use super::*;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};

fn write_flow(sandbox: &Sandbox, id: &str, flow: Value) {
    let path = sandbox.config.join("services.d").join(format!("{id}.json"));
    fs::write(
        path,
        serde_json::to_vec(&json!({
            "schema": 1,
            "id": id,
            "version": "1.0.0",
            "desc": "durability",
            "flow": flow,
        }))
        .expect("flow definition"),
    )
    .expect("write flow");
}

fn daemon_with_flow(flow: Value, extra: &str, crash_after: Option<&str>) -> (Sandbox, String) {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with(extra);
    write_flow(&sandbox, "plain", flow);
    if let Some(point) = crash_after {
        sandbox.start_daemon_with_env("127.0.0.1:0", &[("SVCD_TEST_CRASH_AFTER", point)]);
    } else {
        sandbox.start_daemon();
    }
    let address = sandbox.wait_for_http();
    (sandbox, address)
}

/// crash 可能发生在 trigger 的响应回来之前，所以只发请求、不依赖响应。
fn trigger(address: &str, flow: &str) {
    let mut stream = TcpStream::connect(address).expect("connect");
    let body = "{}";
    let head = format!(
        "POST /api/v1/flows/{flow}/trigger HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut sink = Vec::new();
    let _ = stream.read_to_end(&mut sink);
}

fn run_id_from_data(sandbox: &Sandbox) -> String {
    let dir = sandbox.data.join("flow-runs");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut runs: Vec<String> = fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| {
                        let path = entry.ok()?.path();
                        let name = path.file_name()?.to_str()?.to_string();
                        (path.extension().is_some_and(|ext| ext == "json")
                            && name.starts_with("r-")
                            && !name.contains(".snapshot.")
                            && !name.contains(".journal."))
                        .then(|| name.trim_end_matches(".json").to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        runs.sort();
        if let Some(run) = runs.pop() {
            return run;
        }
        assert!(Instant::now() < deadline, "no run record under {dir:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_dead(sandbox: &mut Sandbox) {
    let mut child = sandbox.daemon.take().expect("daemon");
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            assert!(
                !status.success(),
                "daemon exited cleanly instead of crashing: {}",
                sandbox.daemon_log()
            );
            #[cfg(unix)]
            assert_eq!(
                status.signal(),
                Some(libc::SIGKILL),
                "daemon must die by SIGKILL, not a panic: {}",
                sandbox.daemon_log()
            );
            #[cfg(windows)]
            assert_eq!(
                status.code(),
                Some(1),
                "daemon must die by TerminateProcess(1), not a panic: {}",
                sandbox.daemon_log()
            );
            return;
        }
        assert!(
            Instant::now() < deadline,
            "daemon did not crash: {}",
            sandbox.daemon_log()
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn wait_run_state(sandbox: &Sandbox, address: &str, run: &str, want: &str) {
    wait_until_within(
        sandbox,
        &format!("run {run} never became {want}"),
        Duration::from_secs(20),
        || request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body["state"] == want,
        || {
            format!(
                "last record: {}",
                request(address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body
            )
        },
    );
}

fn restart(sandbox: &mut Sandbox) -> String {
    sandbox.start_daemon();
    sandbox.wait_for_http()
}

/// 读该 run 所有 journal 段的事件，按文件名 seq 排序。
fn journal_events(sandbox: &Sandbox, run: &str) -> Vec<Value> {
    let dir = sandbox.data.join("flow-runs");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .expect("flow-runs")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?.to_string();
            name.starts_with(&format!("{run}.journal.")).then_some(path)
        })
        .collect();
    files.sort();
    files
        .iter()
        .flat_map(|path| {
            fs::read_to_string(path)
                .expect("journal")
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(|line| serde_json::from_str::<Value>(line).expect("journal line"))
                .collect::<Vec<_>>()
        })
        .collect()
}

fn event_count(events: &[Value], kind: &str, step: &str) -> usize {
    events
        .iter()
        .filter(|event| event["type"] == kind && event["step"] == step)
        .count()
}

fn settled_count(events: &[Value], step: &str) -> usize {
    event_count(events, "step.settled", step)
}

fn kind_count(events: &[Value], kind: &str) -> usize {
    events.iter().filter(|event| event["type"] == kind).count()
}

fn wait_kind(sandbox: &Sandbox, run: &str, kind: &str, want: usize) {
    wait_until_within(
        sandbox,
        &format!("journal {kind} never reached {want}"),
        Duration::from_secs(10),
        || kind_count(&journal_events(sandbox, run), kind) >= want,
        || format!("journal: {:?}", journal_events(sandbox, run)),
    );
}

fn plain_flow() -> Value {
    json!({"steps": [{"id": "call", "target": "svc.version"}]})
}

fn data_flow(sandbox: &Sandbox, id: &str, flow: Value) {
    let dir = sandbox.data.join("flows");
    fs::create_dir_all(&dir).expect("flows dir");
    fs::write(
        dir.join(format!("{id}.json")),
        serde_json::to_vec(&json!({
            "schema": 1,
            "id": id,
            "version": "1.0.0",
            "desc": "durability",
            "flow": flow,
        }))
        .expect("flow definition"),
    )
    .expect("write data flow");
}

fn reload(sandbox: &Sandbox) {
    let output = sandbox.run_svc(&["reload"]);
    assert!(
        output.status.success(),
        "reload failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn wait_flow(address: &str, id: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let roster = request(address, "GET", "/api/v1/flows", "", b"");
        if roster.body["flows"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|row| row["id"] == id))
        {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "flow {id} not loaded: {}",
            roster.body
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn hook_package(
    key: &SigningKey,
    id: &str,
    capability: &str,
    hook: (&'static str, Vec<u8>),
    effect: &str,
    idempotent: bool,
) -> Vec<u8> {
    let (hook_name, hook_data) = hook;
    let hook_path = format!("hooks/{hook_name}");
    let exec_path = if cfg!(windows) {
        "payload/bin/hold.cmd".to_string()
    } else {
        "payload/bin/hold.sh".to_string()
    };
    let exec = if cfg!(windows) {
        b"@echo off\r\nexit /b 0\r\n".to_vec()
    } else {
        b"#!/bin/sh\nexit 0\n".to_vec()
    };
    let files = vec![
        (exec_path.clone(), exec, 0o755),
        (hook_path.clone(), hook_data, 0o755),
    ];
    let mut manifest = json!({
        "schema": 1,
        "id": id,
        "name": id,
        "version": "1.0.0",
        "desc": "durability hook fixture",
        "platform": target(),
        "protocol": 1,
        "modes": ["tool"],
        "exec": {"path": exec_path, "args": [], "ready": "exec"},
        "capabilities": [{
            "name": capability,
            "desc": capability,
            "inputSchema": {"type": "object"},
            "effect": effect,
            "idempotent": idempotent,
            "hook": {"path": hook_path},
        }],
    });
    manifest["interpreter"] = if cfg!(windows) {
        json!({"name": "cmd", "args": ["/C"]})
    } else {
        json!({"name": "sh"})
    };
    signed_package(key, manifest, &files)
}

fn hook_counting_script(calls: &Path) -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "count.cmd",
            format!(
                "@echo off\r\nset /p line=\r\necho call>>\"{}\"\r\necho {{\"ok\":true}}\r\n",
                calls.display()
            )
            .into_bytes(),
        )
    } else {
        (
            "count.sh",
            format!(
                "#!/bin/sh\ncat >/dev/null\nprintf 'call\\n' >> '{calls}'\nprintf '{{\"ok\":true}}'\n",
                calls = calls.display()
            )
            .into_bytes(),
        )
    }
}

/// 把调用输入原样回显：loop 的 item 值因此能进入输出数组。
fn hook_echo_script(calls: &Path) -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "echo.cmd",
            format!(
                "@echo off\r\nset /p line=\r\necho call>>\"{}\"\r\necho %line%\r\n",
                calls.display()
            )
            .into_bytes(),
        )
    } else {
        (
            "echo.sh",
            format!(
                "#!/bin/sh\ndata=$(cat)\nprintf 'call\\n' >> '{calls}'\nprintf '%s' \"$data\"\n",
                calls = calls.display()
            )
            .into_bytes(),
        )
    }
}

/// 每次调用回 `{"ok":true,"n":<调用序号>}`：repeat 的 `until` 靠它收敛。
fn hook_round_script(calls: &Path, counter: &Path) -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "round.cmd",
            format!(
                "@echo off\r\nset /p line=\r\necho call>>\"{calls}\"\r\nset n=0\r\nif exist \"{counter}\" set /p n=<\"{counter}\"\r\nset /a n+=1\r\n>\"{counter}\" echo %n%\r\necho {{\"ok\":true,\"n\":%n%}}\r\n",
                calls = calls.display(),
                counter = counter.display()
            )
            .into_bytes(),
        )
    } else {
        (
            "round.sh",
            format!(
                "#!/bin/sh\ncat >/dev/null\nprintf 'call\\n' >> '{calls}'\nn=0\nif [ -f '{counter}' ]; then n=$(cat '{counter}'); fi\nn=$((n+1))\nprintf '%s' \"$n\" > '{counter}'\nprintf '{{\"ok\":true,\"n\":%s}}' \"$n\"\n",
                calls = calls.display(),
                counter = counter.display()
            )
            .into_bytes(),
        )
    }
}

fn hook_blocking_script(calls: &Path, release: &Path) -> (&'static str, Vec<u8>) {
    if cfg!(windows) {
        (
            "block.cmd",
            format!(
                "@echo off\r\nset /p line=\r\necho call>>\"{calls}\"\r\n:wait\r\nif exist \"{release}\" goto reply\r\nping -n 2 127.0.0.1 >nul\r\ngoto wait\r\n:reply\r\necho {{\"ok\":true}}\r\n",
                calls = calls.display(),
                release = release.display()
            )
            .into_bytes(),
        )
    } else {
        (
            "block.sh",
            format!(
                "#!/bin/sh\ncat >/dev/null\nprintf 'call\\n' >> '{calls}'\nwhile [ ! -f '{release}' ]; do sleep 0.05; done\nprintf '{{\"ok\":true}}'\n",
                calls = calls.display(),
                release = release.display()
            )
            .into_bytes(),
        )
    }
}

fn daemon_with_hook_script(
    flow: Value,
    extra: &str,
    crash_after: Option<&str>,
    capability: &str,
    script: impl FnOnce(&Path) -> (&'static str, Vec<u8>),
) -> (Sandbox, String, PathBuf) {
    let mut sandbox = Sandbox::new();
    let calls = sandbox.root.join("calls.log");
    let key = SigningKey::from_bytes(&[0x66; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    sandbox.allow_insecure_install_with(extra);
    let package = hook_package(
        &key,
        "hold",
        capability,
        script(&sandbox.root),
        "read",
        true,
    );
    if let Some(point) = crash_after {
        sandbox.start_daemon_with_env("127.0.0.1:0", &[("SVCD_TEST_CRASH_AFTER", point)]);
    } else {
        sandbox.start_daemon();
    }
    let address = sandbox.wait_for_http();
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    data_flow(&sandbox, "plain", flow);
    reload(&sandbox);
    wait_flow(&address, "plain");
    (sandbox, address, calls)
}

fn daemon_with_hook_plugin(
    flow: Value,
    extra: &str,
    crash_after: Option<&str>,
    capability: &str,
    blocking: bool,
) -> (Sandbox, String, PathBuf) {
    if blocking {
        daemon_with_hook_script(flow, extra, crash_after, capability, |root| {
            hook_blocking_script(&root.join("calls.log"), &root.join("release"))
        })
    } else {
        daemon_with_hook_script(flow, extra, crash_after, capability, |root| {
            hook_counting_script(&root.join("calls.log"))
        })
    }
}

fn data_flow_with_capability(sandbox: &Sandbox, id: &str, mut flow: Value, capability: Value) {
    flow["capability"] = capability;
    let dir = sandbox.data.join("flows");
    fs::create_dir_all(&dir).expect("flows dir");
    fs::write(
        dir.join(format!("{id}.json")),
        serde_json::to_vec(&json!({
            "schema": 1,
            "id": id,
            "version": "1.0.0",
            "desc": "durability",
            "flow": flow,
        }))
        .expect("flow definition"),
    )
    .expect("write data flow");
}

fn daemon_with_subflow(
    parent: Value,
    child: Value,
    extra: &str,
    crash_after: Option<&str>,
    capability: Value,
) -> (Sandbox, String) {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with(extra);
    data_flow_with_capability(&sandbox, "child", child, capability);
    data_flow(&sandbox, "parent", parent);
    if let Some(point) = crash_after {
        sandbox.start_daemon_with_env("127.0.0.1:0", &[("SVCD_TEST_CRASH_AFTER", point)]);
    } else {
        sandbox.start_daemon();
    }
    let address = sandbox.wait_for_http();
    reload(&sandbox);
    reload(&sandbox);
    wait_flow(&address, "parent");
    (sandbox, address)
}

fn run_for_flow(sandbox: &Sandbox, flow: &str) -> String {
    let dir = sandbox.data.join("flow-runs");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut runs: Vec<String> = fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| {
                        let path = entry.ok()?.path();
                        let name = path.file_name()?.to_str()?.to_string();
                        if path.extension()?.to_str()? != "json"
                            || !name.starts_with("r-")
                            || name.contains(".snapshot.")
                            || name.contains(".journal.")
                        {
                            return None;
                        }
                        let text = fs::read_to_string(&path).ok()?;
                        let record: Value = serde_json::from_str(&text).ok()?;
                        (record["flow"] == flow).then(|| name.trim_end_matches(".json").to_string())
                    })
                    .collect()
            })
            .unwrap_or_default();
        runs.sort();
        if let Some(run) = runs.pop() {
            return run;
        }
        assert!(Instant::now() < deadline, "no run for flow {flow}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn child_flow() -> Value {
    json!({"steps": [{"id": "work", "target": "svc.version"}]})
}

/// 崩溃点之后最近一份 snapshot 的紧凑状态（journal 权威，投影 `.json` 可能
/// 还没重写）。
fn snapshot_state(sandbox: &Sandbox, run: &str) -> Value {
    let dir = sandbox.data.join("flow-runs");
    let mut files: Vec<_> = fs::read_dir(&dir)
        .expect("flow-runs")
        .filter_map(|entry| {
            let path = entry.ok()?.path();
            let name = path.file_name()?.to_str()?.to_string();
            name.starts_with(&format!("{run}.snapshot."))
                .then_some(path)
        })
        .collect();
    files.sort();
    let path = files.pop().expect("snapshot");
    serde_json::from_str::<Value>(&fs::read_to_string(path).expect("snapshot"))
        .expect("snapshot json")["state"]
        .clone()
}

fn read_entry() -> Value {
    json!({"name": "entry", "desc": "child entry", "output": "work",
           "effect": "read", "idempotent": true})
}

fn write_entry(idempotent: bool) -> Value {
    json!({"name": "entry", "desc": "child entry", "output": "work",
           "effect": "write", "idempotent": idempotent})
}

fn parent_flow() -> Value {
    json!({"steps": [{"id": "sub", "target": "child.entry"}]})
}

fn real_kill_subflow_intent(mode: &str) {
    let (mut sandbox, address) = daemon_with_subflow(
        parent_flow(),
        child_flow(),
        &fsync_line(mode),
        Some("step.dispatched"),
        read_entry(),
    );
    trigger(&address, "parent");
    wait_dead(&mut sandbox);
    let run = run_for_flow(&sandbox, "parent");

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    assert_eq!(record["steps"][0]["state"], "succeeded");
    let runs = request(&address, "GET", "/api/v1/runs", "", b"").body;
    let children = runs["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter(|run| run["flow"] == "child")
        .count();
    assert_eq!(
        children, 1,
        "subflow intent crash must create exactly one child run ({mode})"
    );
    let journal = journal_events(&sandbox, &run);
    assert_eq!(
        event_count(&journal, "step.dispatched", "sub"),
        2,
        "the parent step is retried after the crash before invoke ({mode})"
    );
}

fn daemon_with_writer(
    flow: Value,
    extra: &str,
    crash_after: Option<&str>,
    idempotent: bool,
) -> (Sandbox, String, PathBuf) {
    let mut sandbox = Sandbox::new();
    let calls = sandbox.root.join("calls.log");
    let key = SigningKey::from_bytes(&[0x44; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    sandbox.allow_insecure_install_with(extra);
    let package = hook_package(
        &key,
        "hold",
        "write",
        hook_counting_script(&calls),
        "write",
        idempotent,
    );
    if let Some(point) = crash_after {
        sandbox.start_daemon_with_env("127.0.0.1:0", &[("SVCD_TEST_CRASH_AFTER", point)]);
    } else {
        sandbox.start_daemon();
    }
    let address = sandbox.wait_for_http();
    let installed = request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(installed.status, 200, "{}", installed.body);
    data_flow(&sandbox, "plain", flow);
    reload(&sandbox);
    wait_flow(&address, "plain");
    (sandbox, address, calls)
}

fn writer_flow() -> Value {
    json!({"steps": [{"id": "write", "target": "hold.write"}]})
}

fn auto_writer_flow() -> Value {
    json!({"recovery": "auto", "steps": [{"id": "write", "target": "hold.write"}]})
}

/// 插件能力固定 `Write` / 非幂等，只有 `recovery: auto` 才自动重试；
/// 幂等标志本身由 `real_kill_idempotent_entry` 覆盖。
fn real_kill_auto_writer(mode: &str) {
    let (mut sandbox, address, _calls) = daemon_with_writer(
        auto_writer_flow(),
        &fsync_line(mode),
        Some("step.dispatched"),
        false,
    );
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        event_count(&after, "step.dispatched", "write"),
        2,
        "recovery: auto retries a non-idempotent write ({mode})"
    );
}

fn real_kill_non_idempotent_writer(mode: &str) {
    let (mut sandbox, address, _calls) = daemon_with_writer(
        writer_flow(),
        &fsync_line(mode),
        Some("step.dispatched"),
        false,
    );
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "paused");
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    assert_eq!(record["pause_reason"], "interrupted", "{record}");
    assert_eq!(record["steps"][0]["state"], "running", "{record}");
}

fn fsync_line(mode: &str) -> String {
    format!("flow_journal_fsync = {mode}\n")
}

fn real_kill_dispatch(mode: &str) {
    let (mut sandbox, address) =
        daemon_with_flow(plain_flow(), &fsync_line(mode), Some("step.dispatched"));
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    let before = journal_events(&sandbox, &run);
    assert_eq!(event_count(&before, "step.dispatched", "call"), 1);
    assert_eq!(
        settled_count(&before, "call"),
        0,
        "settled must be after the crash"
    );

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        event_count(&after, "step.dispatched", "call"),
        2,
        "dispatched crash is retried ({mode})"
    );
    assert_eq!(settled_count(&after, "call"), 1);
}

fn real_kill_completion(mode: &str) {
    let (mut sandbox, address) =
        daemon_with_flow(plain_flow(), &fsync_line(mode), Some("step.completed"));
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    let before = journal_events(&sandbox, &run);
    assert_eq!(event_count(&before, "step.dispatched", "call"), 1);
    assert_eq!(event_count(&before, "step.completed", "call"), 1);
    assert_eq!(
        settled_count(&before, "call"),
        0,
        "completion is not settled yet ({mode})"
    );

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        event_count(&after, "step.dispatched", "call"),
        1,
        "completion recovery must not call again ({mode})"
    );
    assert_eq!(settled_count(&after, "call"), 1);
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    let output = record["steps"][0]["output_preview"]
        .as_str()
        .expect("completion output");
    assert!(
        output.contains("\"version\""),
        "completion recovery must settle the recorded output ({mode}): {output}"
    );
}

fn two_step_flow() -> Value {
    json!({"steps": [
        {"id": "first", "target": "svc.version"},
        {"id": "second", "target": "svc.version"},
    ]})
}

fn compact_config(mode: &str) -> String {
    format!(
        "flow_journal_fsync = {mode}\nflow_journal_max_events = 1\nflow_journal_on_exceed = compact\n"
    )
}

fn snapshot_files(sandbox: &Sandbox) -> Vec<String> {
    fs::read_dir(sandbox.data.join("flow-runs"))
        .expect("flow-runs")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().to_str()?.to_string();
            name.contains(".snapshot.").then_some(name)
        })
        .collect()
}

fn real_kill_snapshot(mode: &str) {
    let (mut sandbox, address) =
        daemon_with_flow(two_step_flow(), &compact_config(mode), Some("snapshot"));
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    assert!(
        !snapshot_files(&sandbox).is_empty(),
        "snapshot must exist before recovery"
    );
    let before = journal_events(&sandbox, &run);
    assert_eq!(settled_count(&before, "first"), 1);

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    let steps = record["steps"].as_array().expect("steps");
    let first = steps
        .iter()
        .find(|step| step["id"] == "first")
        .expect("first");
    let second = steps
        .iter()
        .find(|step| step["id"] == "second")
        .expect("second");
    assert_eq!(first["state"], "succeeded");
    assert_eq!(
        first["attempts"], 1,
        "snapshot recovery must not replay first ({mode})"
    );
    assert_eq!(second["state"], "succeeded");
    assert_eq!(second["attempts"], 1);
}

fn real_kill_compact(mode: &str) {
    let (mut sandbox, address) =
        daemon_with_flow(two_step_flow(), &compact_config(mode), Some("compact"));
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    assert!(
        !snapshot_files(&sandbox).is_empty(),
        "compact snapshot must exist"
    );

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    let steps = record["steps"].as_array().expect("steps");
    let first = steps
        .iter()
        .find(|step| step["id"] == "first")
        .expect("first");
    let second = steps
        .iter()
        .find(|step| step["id"] == "second")
        .expect("second");
    assert_eq!(first["state"], "succeeded");
    assert_eq!(
        first["attempts"], 1,
        "compact recovery must not replay first ({mode})"
    );
    assert_eq!(second["state"], "succeeded");
    assert_eq!(second["attempts"], 1);
}

#[test]
fn real_sigkill_after_dispatch_event() {
    real_kill_dispatch("event");
}

#[test]
fn real_sigkill_after_dispatch_tick() {
    real_kill_dispatch("tick");
}

#[test]
fn real_sigkill_after_completion_event() {
    real_kill_completion("event");
}

#[test]
fn real_sigkill_after_completion_tick() {
    real_kill_completion("tick");
}

#[test]
fn real_sigkill_after_snapshot_event() {
    real_kill_snapshot("event");
}

#[test]
fn real_sigkill_after_snapshot_tick() {
    real_kill_snapshot("tick");
}

#[test]
fn real_sigkill_after_compact_event() {
    real_kill_compact("event");
}

#[test]
fn real_sigkill_after_compact_tick() {
    real_kill_compact("tick");
}

fn call_count(path: &Path) -> usize {
    fs::read_to_string(path)
        .map(|text| text.lines().count())
        .unwrap_or(0)
}

fn wait_calls(calls: &Path, want: usize) {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if call_count(calls) >= want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "call log {} never reached {want}: {:?}",
            calls.display(),
            fs::read_to_string(calls)
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn kill_daemon(sandbox: &mut Sandbox) {
    let mut child = sandbox.daemon.take().expect("daemon");
    child.kill().expect("kill daemon");
    let _ = child.wait();
}

fn blocking_flow() -> Value {
    json!({"recovery": "auto", "steps": [{"id": "hold", "target": "hold.hold"}]})
}

fn notification_flow() -> Value {
    json!({
        "steps": [{"id": "call", "target": "svc.version"}],
        "on_complete": {"target": "hold.notify"}
    })
}

fn real_kill_send(mode: &str) {
    let (mut sandbox, address, calls) =
        daemon_with_hook_plugin(blocking_flow(), &fsync_line(mode), None, "hold", true);
    trigger(&address, "plain");
    wait_calls(&calls, 1);
    kill_daemon(&mut sandbox);

    let address = restart(&mut sandbox);
    wait_calls(&calls, 2);
    fs::write(sandbox.root.join("release"), "go").expect("release");
    let run = run_id_from_data(&sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    assert!(
        call_count(&calls) >= 2,
        "send crash must be retried ({mode})"
    );
}

fn real_kill_notification(mode: &str) {
    let (mut sandbox, address, calls) = daemon_with_hook_plugin(
        notification_flow(),
        &fsync_line(mode),
        Some("notification.queued"),
        "notify",
        false,
    );
    let response = request(
        &address,
        "POST",
        "/api/v1/flows/plain/trigger",
        "application/json",
        b"{}",
    );
    assert_eq!(response.status, 200, "{}", response.body);
    let run = response.body["run_id"]
        .as_str()
        .expect("run id")
        .to_string();
    wait_dead(&mut sandbox);
    let before = journal_events(&sandbox, &run);
    assert_eq!(
        kind_count(&before, "notification.queued"),
        1,
        "queued event must be durable before the crash"
    );

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    wait_calls(&calls, 1);
    wait_kind(&sandbox, &run, "notification.sent", 1);
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        kind_count(&after, "notification.sent"),
        1,
        "outbox must send the queued notification once ({mode})"
    );
    assert_eq!(call_count(&calls), 1);
}

#[test]
fn real_sigkill_after_send_event() {
    real_kill_send("event");
}

#[test]
fn real_sigkill_after_send_tick() {
    real_kill_send("tick");
}

#[test]
fn real_sigkill_after_notification_queued_event() {
    real_kill_notification("event");
}

#[test]
fn real_sigkill_after_notification_queued_tick() {
    real_kill_notification("tick");
}

fn loop_flow() -> Value {
    json!({"steps": [{
        "id": "call", "target": "svc.version",
        "loop": {"over": [1, 2, 3], "max": 3, "parallel": 1}
    }]})
}

fn repeat_flow() -> Value {
    json!({"steps": [{
        "id": "call", "target": "svc.version",
        "repeat": {"max": 3, "until": {"$eq": [1, 1]}}
    }]})
}

fn item_event_count(events: &[Value], kind: &str) -> usize {
    events
        .iter()
        .filter(|event| event["type"] == kind && event["item"].is_number())
        .count()
}

fn real_kill_loop_completion(mode: &str) {
    let (mut sandbox, address) =
        daemon_with_flow(loop_flow(), &fsync_line(mode), Some("step.completed"));
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    let before = journal_events(&sandbox, &run);
    assert_eq!(item_event_count(&before, "step.dispatched"), 1);
    assert_eq!(item_event_count(&before, "step.completed"), 1);

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        item_event_count(&after, "step.dispatched"),
        3,
        "completed item must not be dispatched again ({mode})"
    );
    assert_eq!(item_event_count(&after, "step.settled"), 3);
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    let step = &record["steps"][0];
    assert_eq!(step["state"], "succeeded");
}

fn real_kill_repeat_completion(mode: &str) {
    let (mut sandbox, address) =
        daemon_with_flow(repeat_flow(), &fsync_line(mode), Some("step.completed"));
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    let before = journal_events(&sandbox, &run);
    assert_eq!(event_count(&before, "step.dispatched", "call"), 1);
    assert_eq!(event_count(&before, "step.completed", "call"), 1);
    assert_eq!(settled_count(&before, "call"), 0);

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        event_count(&after, "step.dispatched", "call"),
        1,
        "completed repeat round must not be dispatched again ({mode})"
    );
    assert_eq!(event_count(&after, "step.completed", "call"), 1);
    assert_eq!(settled_count(&after, "call"), 1);
}

#[test]
fn real_sigkill_loop_completion_event() {
    real_kill_loop_completion("event");
}

#[test]
fn real_sigkill_loop_completion_tick() {
    real_kill_loop_completion("tick");
}

#[test]
fn real_sigkill_repeat_completion_event() {
    real_kill_repeat_completion("event");
}

#[test]
fn real_sigkill_repeat_completion_tick() {
    real_kill_repeat_completion("tick");
}
#[test]
fn real_sigkill_subflow_intent_event() {
    real_kill_subflow_intent("event");
}

#[test]
fn real_sigkill_subflow_intent_tick() {
    real_kill_subflow_intent("tick");
}
#[test]
fn real_sigkill_auto_writer_event() {
    real_kill_auto_writer("event");
}

#[test]
fn real_sigkill_auto_writer_tick() {
    real_kill_auto_writer("tick");
}

/// 能力契约写 `idempotent: true`：默认 recovery（pause）也允许自动重试。
fn real_kill_idempotent_entry(mode: &str) {
    let (mut sandbox, address) = daemon_with_subflow(
        parent_flow(),
        child_flow(),
        &fsync_line(mode),
        Some("step.dispatched"),
        write_entry(true),
    );
    trigger(&address, "parent");
    wait_dead(&mut sandbox);
    let run = run_for_flow(&sandbox, "parent");
    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        event_count(&after, "step.dispatched", "sub"),
        2,
        "an idempotent write entry is retried ({mode})"
    );
    let keys: Vec<&str> = after
        .iter()
        .filter(|event| event["type"] == "step.dispatched")
        .filter_map(|event| event["idempotency"].as_str())
        .collect();
    assert_eq!(
        keys.len(),
        2,
        "both dispatches carry a key ({mode}): {after:?}"
    );
    assert_eq!(
        keys[0], keys[1],
        "the retry must reuse the first attempt's idempotency key ({mode})"
    );
    let runs = request(&address, "GET", "/api/v1/runs", "", b"").body;
    let children = runs["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter(|row| row["flow"] == "child")
        .count();
    assert_eq!(
        children, 1,
        "the retry creates the child exactly once ({mode}): {runs}"
    );
}

/// 同一张写能力契约、`idempotent: false`：默认 recovery 必须停下等操作员。
fn real_kill_non_idempotent_entry(mode: &str) {
    let (mut sandbox, address) = daemon_with_subflow(
        parent_flow(),
        child_flow(),
        &fsync_line(mode),
        Some("step.dispatched"),
        write_entry(false),
    );
    trigger(&address, "parent");
    wait_dead(&mut sandbox);
    let run = run_for_flow(&sandbox, "parent");
    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "paused");
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    assert_eq!(record["pause_reason"], "interrupted", "{record}");
    assert_eq!(record["steps"][0]["state"], "running", "{record}");
    assert_eq!(record["steps"][0]["attempts"], 1, "{record}");
    let runs = request(&address, "GET", "/api/v1/runs", "", b"").body;
    let children = runs["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter(|row| row["flow"] == "child")
        .count();
    assert_eq!(
        children, 0,
        "a non-idempotent entry is not retried ({mode}): {runs}"
    );
}

#[test]
fn real_sigkill_idempotent_entry_event() {
    real_kill_idempotent_entry("event");
}

#[test]
fn real_sigkill_idempotent_entry_tick() {
    real_kill_idempotent_entry("tick");
}

#[test]
fn real_sigkill_non_idempotent_entry_event() {
    real_kill_non_idempotent_entry("event");
}

#[test]
fn real_sigkill_non_idempotent_entry_tick() {
    real_kill_non_idempotent_entry("tick");
}

#[test]
fn real_sigkill_non_idempotent_writer_event() {
    real_kill_non_idempotent_writer("event");
}

#[test]
fn real_sigkill_non_idempotent_writer_tick() {
    real_kill_non_idempotent_writer("tick");
}
fn gate_first_flow() -> Value {
    json!({"steps": [
        {"id": "first", "target": "svc.version", "gate": true},
        {"id": "second", "target": "svc.version", "needs": ["first"]},
    ]})
}

fn approve(address: &str, run: &str) {
    let mut stream = TcpStream::connect(address).expect("connect approve");
    let body = r#"{"note":"go"}"#;
    let head = format!(
        "POST /api/v1/runs/{run}/approve HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let mut sink = Vec::new();
    let _ = stream.read_to_end(&mut sink);
}

fn real_kill_prior_settled(mode: &str) {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with(&fsync_line(mode));
    write_flow(&sandbox, "plain", gate_first_flow());
    sandbox.start_daemon_with_env(
        "127.0.0.1:0",
        &[
            ("SVCD_TEST_CRASH_AFTER", "step.dispatched"),
            ("SVCD_TEST_CRASH_STEP", "second"),
        ],
    );
    let address = sandbox.wait_for_http();

    let queued = request(
        &address,
        "POST",
        "/api/v1/flows/plain/trigger",
        "application/json",
        b"{}",
    );
    assert_eq!(queued.status, 200, "{}", queued.body);
    let run = queued.body["run_id"].as_str().expect("run id").to_string();
    wait_run_state(&sandbox, &address, &run, "paused");
    approve(&address, &run);
    wait_dead(&mut sandbox);

    let before = journal_events(&sandbox, &run);
    assert_eq!(
        settled_count(&before, "first"),
        1,
        "first must be settled before second is dispatched ({mode})"
    );
    assert_eq!(event_count(&before, "step.dispatched", "second"), 1);

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        event_count(&after, "step.dispatched", "first"),
        1,
        "settled first step must not be replayed ({mode})"
    );
    assert_eq!(event_count(&after, "step.dispatched", "second"), 2);
    assert_eq!(settled_count(&after, "first"), 1);
    assert_eq!(settled_count(&after, "second"), 1);
}

#[test]
fn real_sigkill_prior_settled_event() {
    real_kill_prior_settled("event");
}

#[test]
fn real_sigkill_prior_settled_tick() {
    real_kill_prior_settled("tick");
}
fn fsync_marker(path: &Path) -> (PathBuf, u64) {
    let text = fs::read_to_string(path).expect("fsync log");
    let last = text.lines().last().expect("at least one fsync");
    let (file, len) = last.split_once('\t').expect("path\tlen");
    (PathBuf::from(file), len.parse().expect("len"))
}

fn truncate_to(path: &Path, len: u64) {
    let file = fs::OpenOptions::new()
        .write(true)
        .open(path)
        .expect("open segment");
    file.set_len(len).expect("truncate segment");
}

fn real_kill_before_completion_commit(mode: &str, expect_retry: bool) {
    let mut sandbox = Sandbox::new();
    sandbox.allow_insecure_install_with(&fsync_line(mode));
    let fsync_log = sandbox.root.join("fsync.log");
    write_flow(&sandbox, "plain", plain_flow());
    sandbox.start_daemon_with_env(
        "127.0.0.1:0",
        &[
            ("SVCD_TEST_CRASH_AFTER", "step.completed_before_commit"),
            ("SVCD_TEST_FSYNC_LOG", fsync_log.to_str().expect("utf8")),
        ],
    );
    let address = sandbox.wait_for_http();
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);

    let (segment, durable) = fsync_marker(&fsync_log);
    assert!(
        segment.starts_with(sandbox.data.join("flow-runs")),
        "marker must name the run journal segment: {}",
        segment.display()
    );
    truncate_to(&segment, durable);

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let after = journal_events(&sandbox, &run);
    assert_eq!(settled_count(&after, "call"), 1);
    assert_eq!(
        event_count(&after, "step.dispatched", "call"),
        if expect_retry { 2 } else { 1 },
        "fsync mode decides whether the completed event survives the power cut ({mode})"
    );
}

#[test]
fn real_sigkill_tick_drops_uncommitted_completion() {
    real_kill_before_completion_commit("tick", true);
}

#[test]
fn real_sigkill_event_keeps_fsynced_completion() {
    real_kill_before_completion_commit("event", false);
}

fn loop_echo_flow() -> Value {
    json!({"steps": [{
        "id": "call", "target": "hold.hold",
        "loop": {"over": [1, 2, 3], "max": 3, "parallel": 1},
        "input": {"item": {"$from": "/item"}},
        "output": {"got": {"$from": "/reply/item"}}
    }]})
}

/// loop 的 item 边界写完 snapshot 后崩溃：从第一个未完成 item 继续，已成功
/// item 不重复调用，输出数组顺序与 item 一致（#696）。
fn real_kill_loop_snapshot(mode: &str) {
    let (mut sandbox, address, calls) = daemon_with_hook_script(
        loop_echo_flow(),
        &compact_config(mode),
        Some("snapshot"),
        "hold",
        |root| hook_echo_script(&root.join("calls.log")),
    );
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    assert!(
        !snapshot_files(&sandbox).is_empty(),
        "loop snapshot must be written before the crash ({mode})"
    );
    // 崩溃必须落在 item 1 结算之后（第一个安全边界），而不是跑完整条 loop。
    let before = journal_events(&sandbox, &run);
    assert_eq!(
        item_event_count(&before, "step.settled"),
        1,
        "the crash must land on the first loop item boundary ({mode}): {before:?}"
    );
    assert_eq!(
        call_count(&calls),
        1,
        "only item 1 ran before the crash ({mode})"
    );

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        call_count(&calls),
        3,
        "a settled loop item must not be dispatched again ({mode})"
    );
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    let step = &record["steps"][0];
    assert_eq!(step["state"], "succeeded");
    let output: Value = serde_json::from_str(
        step["output_preview"]
            .as_str()
            .expect("loop output preview"),
    )
    .expect("loop output");
    assert_eq!(
        output,
        json!([{"got": 1}, {"got": 2}, {"got": 3}]),
        "loop output order survives the snapshot recovery ({mode})"
    );
}

#[test]
fn real_sigkill_loop_snapshot_event() {
    real_kill_loop_snapshot("event");
}

#[test]
fn real_sigkill_loop_snapshot_tick() {
    real_kill_loop_snapshot("tick");
}

fn subflow_chain_flow() -> Value {
    json!({"steps": [
        {"id": "a", "target": "child.entry"},
        {"id": "b", "target": "child.entry", "needs": ["a"]},
        {"id": "c", "target": "child.entry", "needs": ["b"]}
    ]})
}

/// 父子流：父的 compact 删掉已结算 step 之后崩溃；恢复不能重新创建那些
/// child run，也不能重跑已结算的父 step（#696）。
fn real_kill_subflow_compact(mode: &str) {
    let extra = format!(
        "flow_journal_fsync = {mode}\nflow_journal_max_events = 8\nflow_journal_on_exceed = compact\n"
    );
    let (mut sandbox, address) = daemon_with_subflow(
        subflow_chain_flow(),
        child_flow(),
        &extra,
        Some("compact"),
        read_entry(),
    );
    trigger(&address, "parent");
    wait_dead(&mut sandbox);
    let run = run_for_flow(&sandbox, "parent");
    assert!(
        !snapshot_files(&sandbox).is_empty(),
        "parent compact snapshot must exist ({mode})"
    );
    // 崩溃必须落在 b 结算之后、c 派发之前：否则这条用例测不到「compact 后
    // 从 snapshot 接上已结算步骤」。
    let before = snapshot_state(&sandbox, &run);
    let steps = before["record"]["steps"]
        .as_array()
        .expect("snapshot steps");
    assert_eq!(steps[0]["state"], "succeeded", "{before}");
    assert_eq!(steps[1]["state"], "succeeded", "{before}");
    assert_eq!(steps[2]["state"], "pending", "{before}");
    assert!(
        journal_events(&sandbox, &run)
            .iter()
            .any(|event| event["type"] == "journal.truncated"),
        "the parent journal must explain the compacted gap ({mode})"
    );

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    let steps = record["steps"].as_array().expect("steps");
    assert_eq!(steps.len(), 3, "{record}");
    for step in steps {
        assert_eq!(step["state"], "succeeded", "{record}");
        assert_eq!(
            step["attempts"], 1,
            "a compacted parent step must not run again ({mode}): {record}"
        );
    }
    let runs = request(&address, "GET", "/api/v1/runs", "", b"").body;
    let children: Vec<&Value> = runs["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter(|row| row["flow"] == "child")
        .collect();
    assert_eq!(
        children.len(),
        3,
        "the recovered parent must not create a child run twice ({mode}): {runs}"
    );
    for child in children {
        let id = child["id"].as_str().expect("child id");
        let state =
            request(&address, "GET", &format!("/api/v1/runs/{id}"), "", b"").body["state"].clone();
        assert_eq!(state, "succeeded", "child {id} must finish ({mode})");
    }
}

#[test]
fn real_sigkill_subflow_compact_event() {
    real_kill_subflow_compact("event");
}

#[test]
fn real_sigkill_subflow_compact_tick() {
    real_kill_subflow_compact("tick");
}

fn repeat_rounds_flow() -> Value {
    json!({"steps": [{
        "id": "call", "target": "hold.hold",
        "repeat": {"max": 3, "until": {"$eq": [{"$from": "/reply/n"}, 3]}}
    }]})
}

fn round_values(events: &[Value], kind: &str) -> Vec<u64> {
    events
        .iter()
        .filter(|event| event["type"] == kind)
        .filter_map(|event| event["round"].as_u64())
        .collect()
}

/// repeat 只完成第 1 轮就崩溃：恢复从第 2 轮接上，已完成的轮不重派，
/// `repeat.rounds` 与最终输出一致（#696）。
fn real_kill_repeat_rounds(mode: &str) {
    let (mut sandbox, address, calls) = daemon_with_hook_script(
        repeat_rounds_flow(),
        &fsync_line(mode),
        Some("step.completed"),
        "hold",
        |root| hook_round_script(&root.join("calls.log"), &root.join("round.txt")),
    );
    trigger(&address, "plain");
    wait_dead(&mut sandbox);
    let run = run_id_from_data(&sandbox);
    let before = journal_events(&sandbox, &run);
    assert_eq!(round_values(&before, "step.completed"), vec![1]);

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "succeeded");
    assert_eq!(
        call_count(&calls),
        3,
        "round 1 must not be called again after recovery ({mode})"
    );
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    let step = &record["steps"][0];
    assert_eq!(step["state"], "succeeded");
    assert_eq!(step["repeat"]["rounds"], 3, "{record}");
    let output: Value = serde_json::from_str(
        step["output_preview"]
            .as_str()
            .expect("repeat output preview"),
    )
    .expect("repeat output");
    assert_eq!(output, json!({"ok": true, "n": 3}), "{record}");
    let after = journal_events(&sandbox, &run);
    assert_eq!(
        round_values(&after, "step.completed"),
        vec![1, 2, 3],
        "each repeat round completes exactly once ({mode})"
    );
    assert_eq!(round_values(&after, "step.dispatched"), vec![1, 2, 3]);
}

#[test]
fn real_sigkill_repeat_rounds_event() {
    real_kill_repeat_rounds("event");
}

#[test]
fn real_sigkill_repeat_rounds_tick() {
    real_kill_repeat_rounds("tick");
}

/// crash 落在 child run 的 compact 上：父 run 还没拿到 reply。恢复不能重派
/// 这条 subflow step（会再建一条 child），停下等 `flow.recover`（#696）。
fn real_kill_subflow_inflight(mode: &str) {
    let extra = format!(
        "flow_journal_fsync = {mode}\nflow_journal_max_events = 6\nflow_journal_on_exceed = compact\n"
    );
    let (mut sandbox, address) = daemon_with_subflow(
        parent_flow(),
        child_flow(),
        &extra,
        Some("compact"),
        read_entry(),
    );
    trigger(&address, "parent");
    wait_dead(&mut sandbox);
    let run = run_for_flow(&sandbox, "parent");

    let address = restart(&mut sandbox);
    wait_run_state(&sandbox, &address, &run, "paused");
    let record = request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body;
    assert_eq!(record["pause_reason"], "interrupted", "{record}");
    assert_eq!(record["steps"][0]["state"], "running", "{record}");
    assert_eq!(record["steps"][0]["attempts"], 1, "{record}");

    let runs = request(&address, "GET", "/api/v1/runs", "", b"").body;
    let children: Vec<&Value> = runs["runs"]
        .as_array()
        .expect("runs")
        .iter()
        .filter(|row| row["flow"] == "child")
        .collect();
    assert_eq!(
        children.len(),
        1,
        "the recovered parent must not create a second child ({mode}): {runs}"
    );
    // 原来的 child 恢复后照常跑完；父 run 仍等操作员裁决。
    let child = children[0]["id"].as_str().expect("child id");
    wait_run_state(&sandbox, &address, child, "succeeded");
    let state =
        request(&address, "GET", &format!("/api/v1/runs/{run}"), "", b"").body["state"].clone();
    assert_eq!(state, "paused", "{mode}");
}

#[test]
fn real_sigkill_subflow_inflight_event() {
    real_kill_subflow_inflight("event");
}

#[test]
fn real_sigkill_subflow_inflight_tick() {
    real_kill_subflow_inflight("tick");
}
