#![cfg(test)]

//! Tool-only call routing (#624, slice 2).
//!
//! A package with `modes: ["tool"]` has no supervised slot, so a capability
//! call is one short-lived process: the capability hook. A dual-mode package
//! keeps its slot but falls back to the same hook when the slot is not running,
//! while a live channel stays authoritative. These tests drive the real
//! `tools/call` seam and a real hook process on both hosts.

use super::*;

use crate::kernel::contract::{Invocation, ReplySink};
use crate::kernel::failure::Class;
#[cfg(unix)]
use crate::kernel::registry::Interpreter;
use crate::kernel::registry::{Hook, Modes};
use crate::supervise::ops::invoke::{self, Outcome};

/// A hook script under this test's own tree: `sh` on Unix, `cmd` on Windows.
/// Both platforms really run it — a hook is one contract with two launchers.
fn hook_script(root: &Path, tag: &str, unix: &str, windows: &str) -> Hook {
    let _ = (unix, windows);
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::fs::create_dir_all(root).expect("hook tree");
    #[cfg(unix)]
    {
        let path = root.join(format!("hook-{tag}-{nanos}.sh"));
        std::fs::write(&path, format!("#!/bin/sh\n{unix}\n")).expect("hook script");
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
    }
    #[cfg(not(unix))]
    {
        let path = root.join(format!("hook-{tag}-{nanos}.cmd"));
        std::fs::write(
            &path,
            format!("@echo off\r\n{}\r\n", windows.replace('\n', "\r\n")),
        )
        .expect("hook script");
        // `command_for_parts` wraps a `.cmd` in COMSPEC itself, which is the
        // path a real plugin takes on Windows.
        Hook {
            path: path.to_string_lossy().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout_ms: 5_000,
            interpreter: None,
        }
    }
}

fn temp_root(tag: &str) -> std::path::PathBuf {
    let nanos = SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = crate::platform::test_support::temp_dir()
        .join(format!("svcd-624-{tag}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(root.join("logs")).expect("test tree");
    root
}

/// The inert `exec` of a tool-only package: never spawned as a slot, only used
/// as the default hook source by scan (an explicit hook wins here).
fn tool_exec() -> Exec {
    let mut exec = crate::kernel::fixtures::test_exec();
    exec.modes = Modes {
        service: false,
        tool: true,
    };
    exec
}

fn with_hooks(mut service: Service, hooks: &[(&str, Hook)]) -> Service {
    service.capability_hooks = hooks
        .iter()
        .map(|(name, hook)| (name.to_string(), hook.clone()))
        .collect();
    service
}

fn tool_only(id: &str, caps: &[&str], root: &Path, hooks: &[(&str, Hook)]) -> Service {
    let mut service = plugin(id, caps);
    service.exec = Some(tool_exec());
    service.install_dir = Some(root.to_string_lossy().to_string());
    with_hooks(service, hooks)
}

fn dual_mode(id: &str, caps: &[&str], root: &Path, hooks: &[(&str, Hook)]) -> Service {
    let mut service = tool_service(id, Kind::Plugin, caps, root);
    service.exec.as_mut().expect("dual-mode service exec").modes = Modes {
        service: true,
        tool: true,
    };
    service.install_dir = Some(root.to_string_lossy().to_string());
    with_hooks(service, hooks)
}

/// (a) A tool-only package has no slot, so `invoke::call` must not answer
/// `NoRuntime`: the capability's hook runs without any `start`.
#[test]
fn a_tool_only_service_answers_a_call_through_its_hook_without_a_start() {
    let root = temp_root("tool-only");
    let hook = hook_script(&root, "echo", "cat", "set /p line=\necho %line%");
    let service = tool_only("tool", &["echo"], &root, &[("echo", hook)]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    assert!(
        daemon.host.slots.is_empty(),
        "a tool-only package never gets a supervised slot"
    );

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "tool.echo", "arguments": {"x": 1}}),
    );
    let result = wait(&mut daemon, &call).result.expect("the hook answers");
    assert_eq!(result["isError"], false, "{result}");
    // The arguments arrive on the hook's stdin, one JSON object, as #342 says.
    assert_eq!(result["content"][0]["text"], r#"{"x":1}"#);
    assert_eq!(
        daemon.host.service("tool").expect("service").state,
        State::Stopped,
        "the call must not start the package"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// (b) A dual-mode service is still stopped but declares a hook: the call is
/// answered by the hook, not by `NotRunning`.
#[test]
fn a_stopped_dual_mode_service_falls_back_to_its_hook() {
    let root = temp_root("dual-stopped");
    let hook = hook_script(&root, "hook", "printf 'from hook'", "echo from hook");
    let service = dual_mode("dual", &["echo"], &root, &[("echo", hook)]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    assert!(
        !daemon.host.is_live("dual", now()),
        "the service was never started"
    );

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "dual.echo", "arguments": {}}),
    );
    let result = wait(&mut daemon, &call).result.expect("the hook answers");
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["content"][0]["text"], "from hook");
    assert!(
        !daemon.host.is_live("dual", now()),
        "the fallback must not start the service"
    );

    let _ = std::fs::remove_dir_all(&root);
}

/// (c) The same service, now running: the channel stays authoritative even
/// though a hook exists. The hook would answer "from hook", the channel "pong".
#[test]
fn a_running_dual_mode_service_keeps_its_channel_authoritative() {
    let root = temp_root("dual-running");
    let hook = hook_script(&root, "hook", "printf 'from hook'", "echo from hook");
    let service = dual_mode("dual", &["echo"], &root, &[("echo", hook)]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    daemon.host.start_service("dual", &clock()).expect("start");
    assert!(daemon.host.is_live("dual", now()));

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "dual.echo", "arguments": {}}),
    );
    let result = wait(&mut daemon, &call)
        .result
        .expect("the channel answers");
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["content"][0]["text"], "pong");

    daemon.host.stop_service("dual", &clock()).expect("stop");
    let _ = std::fs::remove_dir_all(&root);
}

/// (d) A package without `tool` keeps today's failure verbatim: a stopped
/// service with no hook is `NotRunning`, not an attempted one-shot call.
#[test]
fn a_stopped_service_without_the_tool_mode_keeps_the_not_running_failure() {
    let service = plugin("cold", &["echo"]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    assert!(!daemon.host.is_live("cold", now()));

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "cold.echo", "arguments": {}}),
    );
    let result = wait(&mut daemon, &call)
        .result
        .expect("the failure answers");
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(
        result["content"][0]["text"],
        "plugin cold is not running; call cold.start first"
    );
}

/// (e) The tool-only carrier is the same hook contract as the slot path, so a
/// non-zero exit is an `ImplementationError`, not a timeout or a transport
/// failure. This is asserted on the failure itself, before any face projects it.
#[test]
fn a_tool_only_hook_failure_keeps_the_slot_hook_class() {
    let root = temp_root("tool-class");
    let hook = hook_script(
        &root,
        "boom",
        "echo boom >&2; exit 3",
        "echo boom 1>&2\nexit /b 3",
    );
    let service = tool_only("tool", &["boom"], &root, &[("boom", hook)]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    let service = daemon.host.service("tool").cloned().expect("service");

    let (tx, rx) = mpsc::channel();
    let done: ReplySink = Box::new(move |outcome| {
        let _ = tx.send(outcome);
    });
    let invocation = Invocation::new("boom", json!({}), Duration::from_secs(5));
    match invoke::call(&mut daemon.host, &service, invocation, None, None, done) {
        Outcome::ToolHook(task) => daemon.submit_hook(task),
        _ => panic!("a tool-only service must use the hook carrier"),
    }
    let failure = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the hook answers")
        .expect_err("a non-zero exit must fail the call");
    assert_eq!(failure.class, Class::ImplementationError);
    assert!(failure.detail.contains("exited"), "{}", failure.detail);

    let _ = std::fs::remove_dir_all(&root);
}

/// #632: a caller-cancelled tool-only call must surface as `Cancelled`. The
/// contract deliberately omits Cancelled (a plugin may not claim it), but the
/// kernel emits it for a caller that hung up, so the tool carrier's done
/// wrapper must not rewrite it into `ImplementationError`.
#[test]
fn a_cancelled_tool_only_call_reports_cancelled() {
    let root = temp_root("tool-cancel");
    let hook = hook_script(
        &root,
        "hang",
        "while :; do sleep 0.02; done",
        ":spin\ngoto spin",
    );
    let service = tool_only("tool", &["hang"], &root, &[("hang", hook)]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    let service = daemon.host.service("tool").cloned().expect("service");

    // (1) Cancelled before the carrier is asked: `tool_call` answers through
    // the same normalizing wrapper and must keep the kernel class.
    let (tx, rx) = mpsc::channel();
    let done: ReplySink = Box::new(move |outcome| {
        let _ = tx.send(outcome);
    });
    let invocation = Invocation::new("hang", json!({}), Duration::from_secs(5));
    invocation.cancel.cancel();
    match invoke::call(&mut daemon.host, &service, invocation, None, None, done) {
        Outcome::Started => {}
        _ => panic!("a pre-cancelled tool call is accepted and answered"),
    }
    let failure = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("the pre-cancelled call answered its sink")
        .expect_err("a cancelled call must not succeed");
    assert_eq!(failure.class, Class::Cancelled, "{}", failure.detail);

    // (2) Cancelled while the hook runs: the hook wait also reports Cancelled,
    // and it must survive the same wrapper.
    let (tx, rx) = mpsc::channel();
    let done: ReplySink = Box::new(move |outcome| {
        let _ = tx.send(outcome);
    });
    let invocation = Invocation::new("hang", json!({}), Duration::from_secs(5));
    let cancel = invocation.cancel.clone();
    match invoke::call(&mut daemon.host, &service, invocation, None, None, done) {
        Outcome::ToolHook(task) => daemon.submit_hook(task),
        _ => panic!("a tool-only service must use the hook carrier"),
    }
    std::thread::sleep(Duration::from_millis(100));
    cancel.cancel();
    let failure = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the running call answered its sink")
        .expect_err("a cancelled call must not succeed");
    assert_eq!(failure.class, Class::Cancelled, "{}", failure.detail);

    let _ = std::fs::remove_dir_all(&root);
}

/// #632: a flow step reaches a tool-only package through the same one-shot
/// hook as `tools/call`; the engine's `Outcome::ToolHook` branch runs end to
/// end, not just the `flow.targets` projection.
#[cfg(feature = "flow")]
#[test]
fn a_flow_step_calls_a_tool_only_capability() {
    fn tool_flow(id: &str, target: &str) -> Service {
        let value = json!({"steps": [{"id": "call", "target": target}]});
        let limits = crate::platform::limits::test_default();
        let parsed = crate::orchestrate::parse(&value, &limits).expect("valid flow");
        crate::orchestrate::check::service_for(
            id.to_string(),
            "1.0.0".into(),
            "tool flow".into(),
            None,
            value,
            &parsed,
            &limits,
        )
    }

    let root = temp_root("flow-tool");
    let hook = hook_script(&root, "echo", "cat", "set /p line=\necho %line%");
    let service = tool_only("tool", &["echo"], &root, &[("echo", hook)]);
    let flow = tool_flow("digest", "tool.echo");
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service, flow]), receiver, None);

    let triggered = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.trigger",
        json!({"flow": "digest", "input": {}}),
    );
    assert!(triggered.get("error").is_none(), "{triggered}");
    let run_id = triggered["result"]["run_id"]
        .as_str()
        .expect("run id")
        .to_string();

    let clock = clock();
    let deadline = Instant::now() + Duration::from_secs(10);
    let record = loop {
        {
            let mut calls = crate::daemon::flow::HostCalls {
                host: &mut daemon.host,
                paths: &daemon.config.paths,
                blocking: &daemon.blocking,
                control: Vec::new(),
            };
            daemon.engine.tick(clock.now(), &clock, &mut calls);
        }
        let record = daemon.engine.get(&run_id).expect("run record");
        if record.state.is_finished() {
            break record;
        }
        assert!(
            Instant::now() < deadline,
            "flow run did not finish: {record:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        record.state,
        crate::orchestrate::model::RunState::Succeeded,
        "{record:?}"
    );
    assert_eq!(record.steps.len(), 1, "{record:?}");
    assert_eq!(
        record.steps[0].state,
        crate::orchestrate::model::run::StepState::Succeeded,
        "{record:?}"
    );
    assert!(
        record.steps[0].output_bytes.is_some_and(|bytes| bytes > 0),
        "the hook's stdout must be the step value: {record:?}"
    );
    assert!(record.error.is_none(), "{record:?}");

    let _ = std::fs::remove_dir_all(&root);
}

/// The hook's own timeout bounds the call even when the caller asks for far
/// longer, exactly like the slot hook path.
#[test]
fn a_tool_only_call_is_bounded_by_the_hook_timeout() {
    let root = temp_root("tool-timeout");
    let mut hook = hook_script(
        &root,
        "slow",
        "while :; do sleep 0.05; done",
        ":spin\ngoto spin",
    );
    hook.timeout_ms = 150;
    let service = tool_only("tool", &["slow"], &root, &[("slow", hook)]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    let service = daemon.host.service("tool").cloned().expect("service");

    let (tx, rx) = mpsc::channel();
    let done: ReplySink = Box::new(move |outcome| {
        let _ = tx.send(outcome);
    });
    let invocation = Invocation::new("slow", json!({}), Duration::from_secs(30));
    let started = Instant::now();
    match invoke::call(&mut daemon.host, &service, invocation, None, None, done) {
        Outcome::ToolHook(task) => daemon.submit_hook(task),
        _ => panic!("a tool-only service must use the hook carrier"),
    }
    let failure = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("the hook answers")
        .expect_err("the hook must not outlive its own timeout");
    assert_eq!(failure.class, Class::Timeout);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the caller's 30s budget must not extend the hook's 150ms window"
    );

    let _ = std::fs::remove_dir_all(&root);
}
