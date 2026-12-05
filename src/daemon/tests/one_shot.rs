//! One-shot start tests (#159): a clean exit either settles the start or, with
//! `remain_after_exit`, leaves the service running. Split out of
//! `daemon/tests.rs` to keep that file inside its recorded size baseline.

use super::*;

#[test]
fn a_fire_and_forget_one_shot_still_settles_a_start() {
    // Regression for #159: an exec one-shot owes no channel, so a clean
    // exit right after spawn is a finished start.
    let (_sender, receiver) = mpsc::channel();
    let mut service = service("once", &[]);
    service.exec = Some(exit_zero_exec());
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.start",
        json!({"id": "once"}),
    );
    assert!(response.get("error").is_none(), "{response}");

    wait_for_stopped(&mut daemon, "once");
    let status = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.status",
        json!({"id": "once"}),
    );
    assert_eq!(status["result"]["summary"]["state"], "stopped", "{status}");
}

#[test]
fn a_remain_after_exit_one_shot_keeps_running_after_start() {
    // The other axis: "the effect is still there". The process exits, the
    // service stays running with no pid, and the start still succeeds.
    let (_sender, receiver) = mpsc::channel();
    let mut service = service("keep", &[]);
    service.exec = Some(exit_zero_exec());
    service.remain_after_exit = true;
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.start",
        json!({"id": "keep"}),
    );
    assert!(response.get("error").is_none(), "{response}");

    wait_until_remaining(&mut daemon, "keep");
    let status = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.status",
        json!({"id": "keep"}),
    );
    assert_eq!(status["result"]["summary"]["state"], "running", "{status}");
    assert!(status["result"]["summary"]["pid"].is_null(), "{status}");
}

/// #632: a `remain_after_exit` package also gets the default hook. Scan derives
/// `exec <capability>` for an omitted hook, and a call through the running slot
/// answers from it; no `capabilities[].hook` is declared anywhere.
#[test]
fn a_scanned_remain_after_exit_package_answers_with_the_default_hook() {
    let dir = crate::platform::test_support::TempDir::new();
    let version_dir = dir.path().join("data/plugins/keep/1.0.0");
    std::fs::create_dir_all(version_dir.join("payload")).expect("payload");
    std::fs::write(dir.path().join("data/plugins/keep/current"), "1.0.0").expect("current");

    // The same payload is both the supervised one-shot (no argv: exit 0) and
    // the capability hook (argv `run`: echo the arguments read from stdin).
    let (path, script, interpreter) = if cfg!(windows) {
        (
            "payload/keep.ps1",
            "param([string]$Action)\nif ($Action -eq 'run') { [Console]::In.ReadLine() } else { exit 0 }\n",
            json!({"name": "powershell", "args": ["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]}),
        )
    } else {
        (
            "payload/keep.sh",
            "#!/bin/sh\nif [ \"$1\" = \"run\" ]; then\n  cat\nelse\n  exit 0\nfi\n",
            json!({"name": "sh"}),
        )
    };
    std::fs::write(version_dir.join(path), script).expect("script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            version_dir.join(path),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("chmod");
    }
    let manifest = json!({
        "schema": 1,
        "id": "keep",
        "name": "keep",
        "version": "1.0.0",
        "desc": "remain default hook",
        "platform": crate::platform::target(),
        "protocol": 1,
        "exec": {"path": path, "ready": "exec"},
        "interpreter": interpreter,
        "remain_after_exit": true,
        "capabilities": [{"name": "run", "desc": "run it", "inputSchema": {"type": "object"}}],
        "files": []
    });
    std::fs::write(
        version_dir.join("manifest.json"),
        serde_json::to_vec(&manifest).expect("manifest"),
    )
    .expect("write manifest");

    let paths = Paths::under(dir.path());
    let (services, warnings) =
        crate::manage::ops::scan::scan(&paths, &crate::platform::limits::test_default());
    let service = services
        .into_iter()
        .find(|service| service.id == "keep")
        .unwrap_or_else(|| panic!("scan lost the remain_after_exit package: {warnings:?}"));
    assert_eq!(
        service.carrier(),
        Ok(crate::kernel::registry::Carrier::Slot)
    );
    let hook = service
        .capability_hooks
        .get("run")
        .expect("scan derives the omitted hook");
    assert_eq!(hook.args, vec!["run".to_string()]);
    assert!(hook.path.ends_with(path), "{}", hook.path);

    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);
    let started = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.start",
        json!({"id": "keep"}),
    );
    assert!(started.get("error").is_none(), "{started}");
    wait_until_remaining(&mut daemon, "keep");

    let call = send(
        &mut daemon,
        "tools/call",
        json!({"name": "keep.run", "arguments": {"x": 1}}),
    );
    let result = wait(&mut daemon, &call)
        .result
        .expect("the default hook answers");
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(result["content"][0]["text"], r#"{"x":1}"#);
}
