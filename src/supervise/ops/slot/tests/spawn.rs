#![cfg(test)]
//! 子进程的 spawn 面：解释器包装、子进程环境、插件文件路径。

use super::*;

#[test]
fn an_interpreter_wraps_the_script_and_its_arguments() {
    let exec = Exec {
        modes: Default::default(),
        path: "clock.sh".into(),
        args: vec!["start".into()],
        env: BTreeMap::new(),
        ready: Ready::Exec,
        interpreter: Some(Interpreter {
            path: "/usr/bin/sh".into(),
            args: vec!["-e".into()],
        }),
    };

    let command = command_for(&exec);
    let args: Vec<String> = command
        .get_args()
        .map(|argument| argument.to_string_lossy().to_string())
        .collect();

    assert_eq!(command.get_program().to_string_lossy(), "/usr/bin/sh");
    assert_eq!(args, vec!["-e", "clock.sh", "start"]);
}

#[test]
fn a_hook_with_an_interpreter_keeps_the_action_environment() {
    let hook = Hook {
        path: "actions.sh".into(),
        args: vec!["stop".into()],
        env: BTreeMap::new(),
        timeout_ms: 1_000,
        interpreter: Some(Interpreter {
            path: "/usr/bin/bash".into(),
            args: Vec::new(),
        }),
    };

    let command = hook_command("demo", "stop", &hook, &test_paths(), None, None, None);
    let args: Vec<String> = command
        .get_args()
        .map(|argument| argument.to_string_lossy().to_string())
        .collect();

    assert_eq!(command.get_program().to_string_lossy(), "/usr/bin/bash");
    assert_eq!(args, vec!["actions.sh", "stop"]);
    assert!(command.get_envs().any(|(key, value)| {
        key.to_string_lossy() == "SVCD_ACTION"
            && value
                .map(|value| value.to_string_lossy() == "stop")
                .unwrap_or(false)
    }));
    // A core service is the operator's own code: the plugin-only directory is
    // not invented for it.
    assert!(!command
        .get_envs()
        .any(|(key, _)| key.to_string_lossy() == "SVCD_PLUGIN_DIR"));
}

/// ADR-0050: only a host-managed core package learns the daemon's own
/// listener. The package repeats the MCP loopback check at call time; a user
/// plugin has no business knowing the host's bind.
#[test]
fn only_a_core_package_learns_the_hosts_own_bind() {
    let hook = Hook {
        path: "actions.sh".into(),
        args: Vec::new(),
        env: BTreeMap::new(),
        timeout_ms: 1_000,
        interpreter: None,
    };
    let paths = test_paths();
    let core_dir = paths.cores_dir.join("mcp");
    let command = hook_command(
        "mcp",
        "call",
        &hook,
        &paths,
        Some(&core_dir),
        None,
        Some("127.0.0.1:8787"),
    );
    let bind = command
        .get_envs()
        .find(|(key, _)| key.to_string_lossy() == "SVCD_SELF_BIND")
        .and_then(|(_, value)| value)
        .map(|value| value.to_string_lossy().to_string());
    assert_eq!(bind.as_deref(), Some("127.0.0.1:8787"));

    let plugin_dir = paths.default_plugin_root().join("demo");
    let command = hook_command(
        "demo",
        "call",
        &hook,
        &paths,
        Some(&plugin_dir),
        None,
        Some("127.0.0.1:8787"),
    );
    assert!(!command
        .get_envs()
        .any(|(key, _)| key.to_string_lossy() == "SVCD_SELF_BIND"));
}

/// #312: a plugin is third-party code. It learns where to put its own files and
/// nothing about the daemon's config (password hash, `trust.d`) or data tree.
#[test]
fn a_plugin_child_learns_only_where_to_put_its_files() {
    let hook = Hook {
        path: "actions.sh".into(),
        args: vec!["stop".into()],
        env: BTreeMap::new(),
        timeout_ms: 1_000,
        interpreter: None,
    };
    let paths = test_paths();
    let plugin_dir = std::path::Path::new("/mnt/sd/plugins/demo");

    let command = hook_command("demo", "stop", &hook, &paths, Some(plugin_dir), None, None);
    let env: BTreeMap<String, String> = command
        .get_envs()
        .filter_map(|(key, value)| {
            value.map(|value| {
                (
                    key.to_string_lossy().to_string(),
                    value.to_string_lossy().to_string(),
                )
            })
        })
        .collect();
    // The daemon's own environment carries these; a plugin child must not
    // inherit them, so they are removed rather than merely left unset.
    let mut removed: Vec<String> = command
        .get_envs()
        .filter(|(_, value)| value.is_none())
        .map(|(key, _)| key.to_string_lossy().to_string())
        .collect();
    removed.sort();
    assert_eq!(
        removed,
        vec![
            "SVCD_ACTION",
            "SVCD_CONFIG_DIR",
            "SVCD_DATA_DIR",
            "SVCD_PLUGIN_TOKEN",
            "SVCD_SERVICE_ID"
        ]
    );

    let keys: Vec<&str> = env.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        vec!["SVCD_LOG_DIR", "SVCD_PLUGIN_DIR", "SVCD_TEMP_DIR"],
        "a plugin gets exactly the directories it places files in"
    );
    assert_eq!(
        env["SVCD_PLUGIN_DIR"],
        plugin_dir.to_string_lossy(),
        "the directory is the one the package was installed into"
    );
    assert_eq!(env["SVCD_LOG_DIR"], paths.logs_dir.to_string_lossy());
    assert_eq!(env["SVCD_TEMP_DIR"], paths.temp_dir.to_string_lossy());
    assert_eq!(
        command.get_current_dir(),
        Some(plugin_dir),
        "a plugin child must not inherit a daemon cwd that may have been deleted"
    );
}

/// #618: the authorization a plugin presents on `svcd.call` arrives with the
/// child, not through a config file or a login session.
#[test]
fn a_plugin_child_receives_the_service_token() {
    let hook = Hook {
        path: "actions.sh".into(),
        args: vec!["call".into()],
        env: BTreeMap::new(),
        timeout_ms: 1_000,
        interpreter: None,
    };
    let paths = test_paths();
    let plugin_dir = std::path::Path::new("/mnt/sd/plugins/demo");
    let command = hook_command(
        "demo",
        "call",
        &hook,
        &paths,
        Some(plugin_dir),
        Some("svc-token"),
        None,
    );
    let token = command
        .get_envs()
        .find(|(key, _)| key.to_string_lossy() == "SVCD_PLUGIN_TOKEN")
        .and_then(|(_, value)| value)
        .map(|value| value.to_string_lossy().to_string());
    assert_eq!(token.as_deref(), Some("svc-token"));
}
