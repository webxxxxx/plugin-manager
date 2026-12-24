//! 调用作业的宿主侧集成：`svcd.job_*` 能力、等待预算与执行预算、所有权、
//! 载体取消与迟到结果（ADR-0070）。

use super::*;

use crate::daemon::jobs::{JobProjector, JobSpec};
use crate::kernel::job::{JobOwner, JobState};
use crate::kernel::registry::{Hook, Modes};
use crate::supervise::ops::slot::BridgeCall;

fn builtin_daemon() -> Daemon {
    let (_sender, receiver) = mpsc::channel();
    Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    )
}

fn response(receiver: &mpsc::Receiver<String>) -> Value {
    let line = receiver
        .recv_timeout(Duration::from_secs(5))
        .expect("the control reply arrives");
    serde_json::from_str(&line).expect("json response")
}

fn bridge(daemon: &mut Daemon, plugin: &str, capability: &str, arguments: Value) -> Value {
    let (tx, rx) = mpsc::sync_channel(4);
    daemon.handle_bridge(BridgeCall {
        plugin: plugin.to_string(),
        request: 7,
        service: "svcd".to_string(),
        capability: capability.to_string(),
        arguments,
        timeout_ms: None,
        reply: tx,
    });
    let line = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the bridge answers");
    serde_json::from_str(&line).expect("json frame")
}

fn temp_root(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = crate::platform::test_support::temp_dir().join(format!(
        "svcd-jobs-test-{tag}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(root.join("logs")).expect("test tree");
    root
}

/// 一个慢速工具型包：`wait` 睡 250ms 后输出 `pong`。
fn slow_tool(root: &Path) -> Service {
    #[cfg(unix)]
    let hook = {
        use crate::kernel::registry::Interpreter;
        let path = root.join("slow.sh");
        std::fs::write(&path, "#!/bin/sh\nsleep 0.25\nprintf pong\n").expect("hook script");
        Hook {
            path: path.to_string_lossy().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout_ms: 5_000,
            interpreter: Some(Interpreter {
                path: "/bin/sh".into(),
                args: Vec::new(),
            }),
        }
    };
    #[cfg(not(unix))]
    let hook = {
        let path = root.join("slow.cmd");
        std::fs::write(
            &path,
            "@echo off\r\npowershell -NoProfile -Command \"Start-Sleep -Milliseconds 250; Write-Output pong\"\r\n",
        )
        .expect("hook script");
        Hook {
            path: path.to_string_lossy().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout_ms: 5_000,
            interpreter: None,
        }
    };
    let mut service = plugin("tool", &["wait"]);
    let mut exec = crate::kernel::fixtures::test_exec();
    exec.modes = Modes {
        service: false,
        tool: true,
        concurrent: true,
    };
    service.exec = Some(exec);
    service.install_dir = Some(root.to_string_lossy().to_string());
    service.capability_hooks = [("wait".to_string(), hook)].into_iter().collect();
    service
}

fn api_spec(owner: JobOwner) -> JobSpec {
    JobSpec {
        owner,
        service: "demo".into(),
        capability: "echo".into(),
        timeout: Duration::from_secs(30),
        persist: false,
        projector: JobProjector::Builtin,
    }
}

#[test]
fn job_start_returns_the_value_and_clamps_the_execution_budget() {
    let mut daemon = builtin_daemon();
    let started = response(&send(
        &mut daemon,
        "svcd.job_start",
        json!({"service": "svc", "capability": "version"}),
    ));
    assert_eq!(started["result"]["state"], "completed", "{started}");
    assert!(
        started["result"]["result"]["version"].is_string(),
        "{started}"
    );
    assert_eq!(started["result"]["timeout_ms"], 30_000, "{started}");

    let clamped = response(&send(
        &mut daemon,
        "svcd.job_start",
        json!({"service": "svc", "capability": "version", "timeout_ms": 9_999_999}),
    ));
    assert_eq!(clamped["result"]["timeout_ms"], 300_000, "{clamped}");

    for bad in [json!(0), json!(-1), json!(1.5), json!("10")] {
        let reply = response(&send(
            &mut daemon,
            "svcd.job_start",
            json!({"service": "svc", "capability": "version", "timeout_ms": bad}),
        ));
        assert_eq!(reply["error"]["code"], -32602, "{bad}: {reply}");
    }
    // `tools/call` 的旧调用没有 timeout_ms 时形状完全不变。
    let old = response(&send(
        &mut daemon,
        "tools/call",
        json!({"name": "svc.version", "arguments": {}}),
    ));
    assert_eq!(old["result"]["isError"], false, "{old}");
    for bad in [json!(0), json!(-1), json!(1.5), json!("10")] {
        let reply = response(&send(
            &mut daemon,
            "tools/call",
            json!({"name": "svc.version", "arguments": {}, "timeout_ms": bad}),
        ));
        assert_eq!(reply["error"]["code"], -32602, "{bad}: {reply}");
    }
}

#[test]
fn job_start_reports_invalid_targets_and_arguments_as_errors() {
    let mut daemon = builtin_daemon();
    let missing = response(&send(
        &mut daemon,
        "svcd.job_start",
        json!({"service": "ghost", "capability": "version"}),
    ));
    assert_eq!(missing["error"]["code"], -32602, "{missing}");
    let unknown = response(&send(
        &mut daemon,
        "svcd.job_start",
        json!({"service": "svc", "capability": "ghost"}),
    ));
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    let not_object = response(&send(
        &mut daemon,
        "svcd.job_start",
        json!({"service": "svc", "capability": "version", "arguments": []}),
    ));
    assert_eq!(not_object["error"]["code"], -32602, "{not_object}");
}

#[test]
fn job_wait_is_deferred_and_never_blocks_the_event_loop() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(Registry::new(), receiver, None);
    let handle = daemon.jobs.start_api(api_spec(JobOwner::Operator));
    let wait = send(
        &mut daemon,
        "svcd.job_wait",
        json!({"id": handle.id, "wait_ms": 1_000}),
    );
    assert!(
        wait.try_recv().is_err(),
        "a running job's wait stays pending"
    );
    // 等待在飞时另一个请求照常答复：事件循环没有被 job_wait 阻塞。
    let ping = send(&mut daemon, "svcd.ping", json!({}));
    assert_eq!(response(&ping)["result"]["ok"], true);
    // 取消后等待者收到同一个 job 的终态，不新建作业。
    let cancelled = response(&send(
        &mut daemon,
        "svcd.job_cancel",
        json!({"id": handle.id}),
    ));
    assert_eq!(cancelled["result"]["state"], "cancelled");
    let waited = response(&wait);
    assert_eq!(waited["result"]["id"], handle.id);
    assert_eq!(waited["result"]["state"], "cancelled");
    assert_eq!(
        daemon.jobs.list(&JobOwner::Operator, None, None, 10).len(),
        1,
        "job_wait must not start another job"
    );
}

#[test]
fn a_wait_window_expiry_returns_running_and_leaves_the_job_alone() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(Registry::new(), receiver, None);
    let handle = daemon.jobs.start_api(api_spec(JobOwner::Operator));
    let wait = send(
        &mut daemon,
        "svcd.job_wait",
        json!({"id": handle.id, "wait_ms": 20}),
    );
    assert!(wait.try_recv().is_err());
    std::thread::sleep(Duration::from_millis(40));
    daemon.jobs.tick();
    let waited = response(&wait);
    assert_eq!(waited["result"]["state"], "running", "{waited}");
    assert_eq!(waited["result"]["id"], handle.id);
    assert!(
        !handle.cancel.is_cancelled(),
        "wait expiry must not cancel work"
    );
    assert_eq!(
        daemon
            .jobs
            .get(&JobOwner::Operator, &handle.id)
            .expect("job")
            .state,
        JobState::Running
    );
}

#[test]
fn a_sync_timeout_terminates_while_a_job_keeps_running_past_its_wait_window() {
    let root = temp_root("slow");
    let service = slow_tool(&root);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);

    // 同步调用：等待窗口 == 执行预算，到期回原来的 Timeout 形状并终止工作。
    let sync_reply = response(&send(
        &mut daemon,
        "tools/call",
        json!({"name": "tool.wait", "arguments": {}, "timeout_ms": 40}),
    ));
    assert_eq!(sync_reply["result"]["isError"], true, "{sync_reply}");
    let text = sync_reply["result"]["content"][0]["text"]
        .as_str()
        .expect("text");
    assert!(text.contains("timed out"), "{text}");

    // job API：等待窗口到期回 running，作业继续到自身完成。
    let started = response(&send(
        &mut daemon,
        "svcd.job_start",
        json!({"service": "tool", "capability": "wait", "arguments": {}, "timeout_ms": 5_000}),
    ));
    let id = started["result"]["id"]
        .as_str()
        .expect("job id")
        .to_string();
    assert_eq!(started["result"]["state"], "running", "{started}");
    let first_wait = send(
        &mut daemon,
        "svcd.job_wait",
        json!({"id": id, "wait_ms": 30}),
    );
    std::thread::sleep(Duration::from_millis(60));
    daemon.jobs.tick();
    let running = response(&first_wait);
    assert_eq!(running["result"]["state"], "running", "{running}");

    let second_wait = send(
        &mut daemon,
        "svcd.job_wait",
        json!({"id": id, "wait_ms": 5_000}),
    );
    let done = response(&second_wait);
    assert_eq!(done["result"]["state"], "completed", "{done}");
    assert_eq!(done["result"]["result"], "pong", "{done}");

    // 迟到结果：取消后的作业不再被 hook 的迟到答复改写。
    let slow = response(&send(
        &mut daemon,
        "svcd.job_start",
        json!({"service": "tool", "capability": "wait", "arguments": {}, "timeout_ms": 5_000}),
    ));
    let slow_id = slow["result"]["id"].as_str().expect("job id").to_string();
    let cancelled = response(&send(
        &mut daemon,
        "svcd.job_cancel",
        json!({"id": slow_id}),
    ));
    assert_eq!(cancelled["result"]["state"], "cancelled");
    std::thread::sleep(Duration::from_millis(400));
    let after = response(&send(&mut daemon, "svcd.job_get", json!({"id": slow_id})));
    assert_eq!(after["result"]["state"], "cancelled", "{after}");
    assert!(after["result"].get("result").is_none(), "{after}");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_bridge_exposes_only_job_capabilities_and_isolates_plugin_owners() {
    let mut daemon = builtin_daemon();
    let started = bridge(
        &mut daemon,
        "alpha",
        "job_start",
        json!({"service": "svc", "capability": "version", "arguments": {}}),
    );
    let id = started["result"]["id"]
        .as_str()
        .expect("job id")
        .to_string();

    let own = bridge(&mut daemon, "alpha", "job_get", json!({"id": id}));
    assert_eq!(own["result"]["id"], id, "{own}");

    let other = bridge(&mut daemon, "beta", "job_get", json!({"id": id}));
    assert!(other.get("error").is_some(), "{other}");
    let other_list = bridge(&mut daemon, "beta", "job_list", json!({}));
    assert_eq!(other_list["result"]["jobs"], json!([]), "{other_list}");

    for capability in ["services", "install", "config", "shutdown"] {
        let denied = bridge(&mut daemon, "alpha", capability, json!({}));
        assert_eq!(denied["error"]["code"], -32601, "{capability}: {denied}");
    }
}

#[test]
fn job_list_filters_by_state_and_service_and_bounds_the_page() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(Registry::new(), receiver, None);
    let first = daemon.jobs.start_api(api_spec(JobOwner::Operator));
    let second = daemon.jobs.start_api(api_spec(JobOwner::Operator));
    daemon.jobs.track(&first.id)(Err(crate::kernel::failure::Failure::new(
        crate::kernel::failure::Class::Busy,
        crate::kernel::failure::Retry::After(Duration::from_millis(100)),
        "busy",
    )));
    let failed = response(&send(
        &mut daemon,
        "svcd.job_list",
        json!({"state": "failed"}),
    ));
    let jobs = failed["result"]["jobs"].as_array().expect("jobs");
    assert_eq!(jobs.len(), 1, "{failed}");
    assert_eq!(jobs[0]["id"], first.id);
    let limited = response(&send(&mut daemon, "svcd.job_list", json!({"limit": 1})));
    assert_eq!(limited["result"]["jobs"].as_array().expect("jobs").len(), 1);
    let _ = second;
    let bad = response(&send(
        &mut daemon,
        "svcd.job_list",
        json!({"state": "stopping"}),
    ));
    assert_eq!(bad["error"]["code"], -32602, "{bad}");
}
