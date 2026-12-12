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
        concurrent: true,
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
        concurrent: true,
    };
    service.install_dir = Some(root.to_string_lossy().to_string());
    with_hooks(service, hooks)
}

/// A tool-only **core** package takes the same path. Before #919 the call gate
/// only accepted `Kind::Plugin` or a slot, so `tools/call` answered
/// `unknown tool` even though `tools/list` advertised the capability.
#[test]
fn a_core_tool_only_package_answers_a_call_without_a_start() {
    let root = temp_root("core-tool-only");
    let hook = hook_script(&root, "core", "printf 'pong'", "echo pong");
    let mut service = tool_service("coretool", Kind::Core, &["echo"], &root);
    service.exec = Some(tool_exec());
    service.install_dir = Some(root.to_string_lossy().to_string());
    service.contract = crate::kernel::registry::contract_for(
        "coretool",
        "1.0.0",
        vec![capability("echo")],
        crate::kernel::registry::Carrier::Tool,
        &crate::platform::limits::test_default(),
    );
    let service = with_hooks(service, &[("echo", hook)]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    assert!(
        daemon.host.slots.is_empty(),
        "a tool-only core package never gets a supervised slot"
    );

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "coretool.echo", "arguments": {}}),
    );
    let result = wait(&mut daemon, &call).result.expect("the hook answers");
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["content"][0]["text"], "pong");

    let _ = std::fs::remove_dir_all(&root);
}

/// The operator switch on a tool-only package is its only lifecycle: there is
/// no boot to arm, so `enabled` means "may this package be called". A disabled
/// package still reports the switch by name instead of "unknown tool".
#[test]
fn a_disabled_tool_only_package_refuses_the_call_by_name() {
    let root = temp_root("tool-disabled");
    let hook = hook_script(&root, "echo", "cat", "set /p line=\necho %line%");
    let mut service = tool_only("tool", &["echo"], &root, &[("echo", hook)]);
    service.enabled = false;
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "tool.echo", "arguments": {}}),
    );
    let result = wait(&mut daemon, &call).result.expect("a tool result");
    assert_eq!(result["isError"], true, "{result}");
    let text = result["content"][0]["text"].as_str().expect("a text error");
    assert!(text.contains("disabled"), "{text}");
    assert!(text.contains("svc.enable tool"), "{text}");

    let _ = std::fs::remove_dir_all(&root);
}

/// `concurrent: false` is about shared files, not about the process model:
/// two calls still each get a process, but the second process starts only after
/// the first one is gone.
#[test]
fn a_serial_tool_only_package_never_overlaps_two_hooks() {
    let root = temp_root("tool-serial");
    let trace = root.join("trace.txt");
    let unix = format!(
        "printf 'start\\n' >> '{path}'\nsleep 0.3\nprintf 'end\\n' >> '{path}'",
        path = trace.display()
    );
    let windows = format!(
        "echo start>>\"{path}\"\nping -n 2 127.0.0.1 >nul\necho end>>\"{path}\"",
        path = trace.display()
    );
    let hook = hook_script(&root, "serial", &unix, &windows);
    let mut service = tool_only("tool", &["echo"], &root, &[("echo", hook)]);
    service
        .exec
        .as_mut()
        .expect("a tool-only package keeps exec")
        .modes
        .concurrent = false;
    service.enabled = true;
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);

    let first = send(
        &mut daemon,
        "tools/call",
        json!({"name": "tool.echo", "arguments": {"n": 1}}),
    );
    let second = send(
        &mut daemon,
        "tools/call",
        json!({"name": "tool.echo", "arguments": {"n": 2}}),
    );
    let first = wait(&mut daemon, &first).result.expect("first result");
    assert_eq!(first["isError"], false, "{first}");
    let second = wait(&mut daemon, &second).result.expect("second result");
    assert_eq!(second["isError"], false, "{second}");

    let trace = std::fs::read_to_string(&trace).expect("trace file");
    let lines: Vec<&str> = trace.lines().collect();
    assert_eq!(lines, ["start", "end", "start", "end"], "{trace:?}");

    let _ = std::fs::remove_dir_all(&root);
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

    // (c2) The strict alias promises "do not touch the service". While the
    // service owns the data it must fail, not start a second process beside it.
    let strict = send(
        &mut daemon,
        "tools/call",
        json!({"name": "dual.tool.echo", "arguments": {}}),
    );
    let strict = wait(&mut daemon, &strict).result.expect("a tool result");
    assert_eq!(strict["isError"], true, "{strict}");
    let text = strict["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("requires it stopped"), "{text}");

    daemon.host.stop_service("dual", &clock()).expect("stop");
    let _ = std::fs::remove_dir_all(&root);
}

/// The strict alias is a real one-shot path while the service is stopped, and it
/// is not advertised in `tools/list`: the plain name already uses the hook.
#[test]
fn a_strict_tool_prefix_answers_through_the_hook_while_stopped() {
    let root = temp_root("dual-strict");
    let hook = hook_script(&root, "hook", "printf 'from hook'", "echo from hook");
    let service = dual_mode("dual", &["echo", "other"], &root, &[("echo", hook)]);
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);

    let listed = send(&mut daemon, "tools/list", json!({}));
    let listed = wait(&mut daemon, &listed);
    let names: Vec<String> = listed.result.expect("result")["tools"]
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_string))
        .collect();
    assert!(names.contains(&"dual.echo".to_string()), "{names:?}");
    assert!(!names.contains(&"dual.other".to_string()), "{names:?}");
    assert!(!names.contains(&"dual.tool.echo".to_string()), "{names:?}");
    assert!(names.contains(&"dual.start".to_string()), "{names:?}");

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "dual.tool.echo", "arguments": {}}),
    );
    let result = wait(&mut daemon, &call).result.expect("the hook answers");
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["content"][0]["text"], "from hook");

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
        Outcome::ToolHook {
            id,
            concurrent,
            task,
        } => daemon.submit_hook(&id, concurrent, task),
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
        Outcome::ToolHook {
            id,
            concurrent,
            task,
        } => daemon.submit_hook(&id, concurrent, task),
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
