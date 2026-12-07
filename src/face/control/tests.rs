#![cfg(test)]
//! control 通道 RPC 的测试：从 `control.rs` 外置，保持单文件预算。

use super::*;

#[allow(clippy::result_large_err)] // Same shape as the production parser under test.
fn call(method: &str, params: Value) -> Result<Call, rpc::Response> {
    parse(rpc::Request {
        jsonrpc: "2.0".into(),
        id: Some(json!(7)),
        method: method.into(),
        params,
    })
}

fn command(method: &str, params: Value) -> Command {
    call(method, params)
        .unwrap_or_else(|response| panic!("{method} should parse: {response:?}"))
        .command
}

#[test]
fn every_read_method_parses() {
    assert!(matches!(command("svcd.ping", json!({})), Command::Ping));
    assert!(matches!(command("svcd.compat", json!({})), Command::Compat));
    assert!(matches!(
        command("registry.tools", json!({})),
        Command::ToolsPage {
            cursor: None,
            limit: None
        }
    ));
    assert!(matches!(
        command("tools/list", json!({"cursor": "c1", "limit": 9})),
        Command::ToolsPage {
            cursor: Some(ref cursor),
            limit: Some(9)
        } if cursor == "c1"
    ));
    assert!(matches!(
        command("registry.version", json!({})),
        Command::Version
    ));
    assert!(matches!(command("svc.list", json!({})), Command::List));
    assert!(matches!(
        command("svc.status", json!({"id": "alpha", "probe": true})),
        Command::Status {
            ref service,
            probe: true
        } if service == "alpha"
    ));
    assert!(matches!(
        command("auth.status", json!({})),
        Command::AuthStatus
    ));
}

#[test]
fn every_lifecycle_method_parses() {
    for (method, expected) in [
        ("svc.start", "start"),
        ("svc.stop", "stop"),
        ("svc.restart", "restart"),
        ("svc.enable", "enable"),
        ("svc.disable", "disable"),
    ] {
        let command = command(method, json!({"id": "alpha"}));
        let service = match command {
            Command::Start { service } if expected == "start" => service,
            Command::Stop { service } if expected == "stop" => service,
            Command::Restart { service } if expected == "restart" => service,
            Command::Enable { service } if expected == "enable" => service,
            Command::Disable { service } if expected == "disable" => service,
            other => panic!("{method} parsed as {other:?}"),
        };
        assert_eq!(service, "alpha", "{method}");
    }
    assert!(matches!(command("svc.reload", json!({})), Command::Reload));
    assert!(matches!(command("svcd.reload", json!({})), Command::Reload));
}

#[test]
fn plugin_methods_parse_their_parameters() {
    let Command::Install(install) = command(
        "plugin.install",
        json!({"path": "/tmp/x.spk", "strategy": "keep-old", "allowHooks": true}),
    ) else {
        panic!("plugin.install did not parse");
    };
    assert_eq!(install.path, "/tmp/x.spk");
    assert_eq!(install.strategy, Strategy::KeepOld);
    assert!(install.allow_hooks);
    assert!(install.expected_id.is_none());

    let Command::InstallStaged(staged) = command(
        "plugin.install_staged",
        json!({"path": "/tmp/staging", "id": "alpha", "version": "1.2.3"}),
    ) else {
        panic!("plugin.install_staged did not parse");
    };
    assert_eq!(staged.strategy, Strategy::Replace);
    assert_eq!(staged.expected_id.as_deref(), Some("alpha"));
    assert_eq!(staged.expected_version.as_deref(), Some("1.2.3"));

    assert!(matches!(
        command("plugin.uninstall", json!({"id": "alpha", "purge": true})),
        Command::Uninstall {
            ref service,
            purge: true,
            force: false
        } if service == "alpha"
    ));
}

#[test]
fn log_tail_defaults_and_bounds() {
    let Command::LogsRead {
        service,
        lines,
        level,
    } = command("svc.logs", json!({"id": "alpha"}))
    else {
        panic!("svc.logs did not parse");
    };
    assert_eq!(service.as_deref(), Some("alpha"));
    assert_eq!(lines, DEFAULT_LOG_LINES);
    assert_eq!(level, None);

    let Command::LogsRead {
        service,
        lines,
        level,
    } = command("svc.logs", json!({"lines": 50, "level": "warn"}))
    else {
        panic!("svc.logs did not parse");
    };
    assert!(service.is_none(), "omitting id asks for the merged view");
    assert_eq!(lines, 50);
    assert_eq!(level, Some(Level::Warn));

    let Command::LogsRead { lines, .. } = command("svc.logs", json!({"lines": 0})) else {
        panic!("svc.logs with zero lines did not parse");
    };
    assert_eq!(lines, 0, "zero is a legal empty tail");

    for (params, needle) in [
        (json!({"lines": 2001}), "lines"),
        (json!({"level": "loud"}), "unknown level"),
    ] {
        let error = call("svc.logs", params).unwrap_err();
        let error = error.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains(needle), "{error:?}");
    }
}

#[test]
fn flow_authoring_methods_parse() {
    let definition = json!({
        "schema": 1,
        "id": "digest",
        "version": "1.0.0",
        "desc": "nightly digest",
        "flow": {"steps": [{"id": "ping", "target": "svc.version"}]}
    });

    let Command::FlowValidate { definition: parsed } =
        command("flow.validate", json!({"definition": definition}))
    else {
        panic!("flow.validate did not parse");
    };
    assert_eq!(parsed["id"], "digest");

    let Command::FlowUpsert(parsed, precondition) =
        command("flow.upsert", json!({"definition": definition}))
    else {
        panic!("flow.upsert did not parse");
    };
    assert_eq!(parsed["id"], "digest");
    assert!(precondition.if_match.is_none());
    assert!(!precondition.required);

    let Command::FlowUpsert(_, precondition) = command(
        "flow.upsert",
        json!({"definition": definition, "if_match": "sha256:abc", "require_if_match": true}),
    ) else {
        panic!("flow.upsert with if_match did not parse");
    };
    assert_eq!(precondition.if_match.as_deref(), Some("sha256:abc"));
    assert!(precondition.required);

    let Command::FlowEstimate { definition: parsed } =
        command("flow.estimate", json!({"definition": definition}))
    else {
        panic!("flow.estimate did not parse");
    };
    assert_eq!(parsed["id"], "digest");

    let Command::FlowStats { flow, since_secs } =
        command("flow.stats", json!({"flow": "digest", "since_secs": 3600}))
    else {
        panic!("flow.stats did not parse");
    };
    assert_eq!(flow.as_deref(), Some("digest"));
    assert_eq!(since_secs, Some(3600));

    let Command::FlowTargets { service } = command("flow.targets", json!({"service": "plug"}))
    else {
        panic!("flow.targets did not parse");
    };
    assert_eq!(service.as_deref(), Some("plug"));
    let Command::FlowTargets { service } = command("flow.targets", json!({})) else {
        panic!("flow.targets without a filter did not parse");
    };
    assert!(service.is_none());

    let Command::FlowLogs { lines, level } =
        command("flow.logs", json!({"lines": 10, "level": "info"}))
    else {
        panic!("flow.logs did not parse");
    };
    assert_eq!(lines, 10);
    assert_eq!(level, Some(Level::Info));

    let Command::FlowLogsClear = command("flow.logs.clear", json!({})) else {
        panic!("flow.logs.clear did not parse");
    };

    let Command::FlowDelete { id, force } =
        command("flow.delete", json!({"id": "digest", "force": true}))
    else {
        panic!("flow.delete did not parse");
    };
    assert_eq!(id, "digest");
    assert!(force);

    let Command::FlowMigrate(apply) = command("flow.migrate", json!({})) else {
        panic!("flow.migrate did not parse");
    };
    assert!(!apply, "flow.migrate is a dry run by default");
    let Command::FlowMigrate(apply) = command("flow.migrate", json!({"apply": true})) else {
        panic!("flow.migrate --apply did not parse");
    };
    assert!(apply);

    let Command::FlowRuns { flow, state, limit } = command(
        "flow.runs",
        json!({"flow": "digest", "state": "running", "limit": 5}),
    ) else {
        panic!("flow.runs did not parse");
    };
    assert_eq!(flow.as_deref(), Some("digest"));
    assert_eq!(state.as_deref(), Some("running"));
    assert_eq!(limit, Some(5));
    let Command::FlowRuns { flow, state, limit } = command("flow.runs", json!({})) else {
        panic!("flow.runs without filters did not parse");
    };
    assert!(flow.is_none() && state.is_none() && limit.is_none());

    let Command::FlowRunDelete { run } = command("flow.run.delete", json!({"id": "r-1"})) else {
        panic!("flow.run.delete did not parse");
    };
    assert_eq!(run, "r-1");
    let Command::FlowRunsClear { flow } = command("flow.runs.clear", json!({"flow": "digest"}))
    else {
        panic!("flow.runs.clear did not parse");
    };
    assert_eq!(flow, "digest");

    let Command::FlowApprove { run, note } =
        command("flow.approve", json!({"id": "r-1", "note": "ok"}))
    else {
        panic!("flow.approve did not parse");
    };
    assert_eq!(run, "r-1");
    assert_eq!(note.as_deref(), Some("ok"));
    let Command::FlowApprove { note, .. } = command("flow.approve", json!({"run": "r-1"})) else {
        panic!("flow.approve accepts run");
    };
    assert!(note.is_none());
    let Command::FlowResume { run, from, force } = command(
        "flow.resume",
        json!({"id": "r-1", "from": "second", "force": true}),
    ) else {
        panic!("flow.resume did not parse");
    };
    assert_eq!(run, "r-1");
    assert_eq!(from.as_deref(), Some("second"));
    assert!(force);
    let Command::FlowResume { from, force, .. } = command("flow.resume", json!({"id": "r-1"}))
    else {
        panic!("flow.resume without options did not parse");
    };
    assert!(from.is_none() && !force);

    // #692：flow.recover 的三动作与「显式 null 也是一次成功输出」。
    use crate::orchestrate::ops::journal::RecoveryAction;
    let Command::FlowRecover {
        run,
        step,
        item,
        action,
        output,
        note,
    } = command(
        "flow.recover",
        json!({"id": "r-1", "step": "two", "item": 3, "action": "success",
               "output": null, "note": "checked"}),
    )
    else {
        panic!("flow.recover did not parse");
    };
    assert_eq!(run, "r-1");
    assert_eq!(step.as_deref(), Some("two"));
    assert_eq!(item, Some(3));
    assert_eq!(action, RecoveryAction::Success);
    assert_eq!(output, Some(Value::Null), "显式 null 是合法输出");
    assert_eq!(note.as_deref(), Some("checked"));
    let Command::FlowRecover { action, output, .. } =
        command("flow.recover", json!({"run": "r-1", "action": "retry"}))
    else {
        panic!("flow.recover retry did not parse");
    };
    assert_eq!(action, RecoveryAction::Retry);
    assert!(output.is_none(), "没给 output 就是 None");
    let Command::FlowJournalCompact { run } =
        command("flow.journal.compact", json!({"run": "r-1"}))
    else {
        panic!("flow.journal.compact did not parse");
    };
    assert_eq!(run, "r-1");
    let Command::FlowReplay { run, verify } =
        command("flow.replay", json!({"id": "r-1", "verify": true}))
    else {
        panic!("flow.replay did not parse");
    };
    assert_eq!(run, "r-1");
    assert!(verify);
    let Command::FlowReplay { verify, .. } = command("flow.replay", json!({"run": "r-1"})) else {
        panic!("flow.replay run alias did not parse");
    };
    assert!(!verify);

    let Command::FlowCheckpoints { flow } = command("flow.checkpoints", json!({"flow": "digest"}))
    else {
        panic!("flow.checkpoints did not parse");
    };
    assert_eq!(flow.as_deref(), Some("digest"));

    let Command::FlowCheckpointClean {
        flow,
        older_than_days,
        all,
    } = command(
        "flow.checkpoint.clean",
        json!({"flow": "digest", "older_than_days": 7}),
    )
    else {
        panic!("flow.checkpoint.clean did not parse");
    };
    assert_eq!(flow.as_deref(), Some("digest"));
    assert_eq!(older_than_days, Some(7));
    assert!(!all);
    let Command::FlowCheckpointClean { all, .. } =
        command("flow.checkpoint.clean", json!({"all": true}))
    else {
        panic!("flow.checkpoint.clean all did not parse");
    };
    assert!(all);

    let Command::FlowResume { run, .. } = command("flow.resume", json!({"run": "r-1"})) else {
        panic!("flow.resume run alias did not parse");
    };
    assert_eq!(run, "r-1");
    let Command::FlowCheckpointClean {
        older_than_days, ..
    } = command("flow.checkpoint.clean", json!({"older_than": 7}))
    else {
        panic!("older_than alias did not parse");
    };
    assert_eq!(older_than_days, Some(7));

    for (method, params, needle) in [
        (
            "flow.validate",
            json!({"definition": "text"}),
            "definition object",
        ),
        (
            "flow.upsert",
            json!({"definition": []}),
            "definition object",
        ),
        ("flow.delete", json!({}), "requires id"),
        ("flow.run.delete", json!({}), "requires id"),
        ("flow.runs.clear", json!({}), "requires flow"),
        ("flow.resume", json!({}), "requires id"),
        (
            "flow.checkpoint.clean",
            json!({}),
            "needs older_than_days or all",
        ),
        (
            "flow.checkpoint.clean",
            json!({"older_than_days": 0}),
            "older_than_days",
        ),
        ("flow.logs", json!({"lines": 2001}), "lines"),
        ("flow.logs", json!({"level": "loud"}), "unknown level"),
        (
            "flow.runs",
            json!({"state": "done"}),
            "state must be one of",
        ),
        ("flow.runs", json!({"limit": 0}), "limit must be between"),
        ("flow.runs", json!({"limit": 1001}), "limit must be between"),
        ("flow.recover", json!({"id": "r-1"}), "requires action"),
        (
            "flow.recover",
            json!({"id": "r-1", "action": "maybe"}),
            "retry|fail|success",
        ),
        (
            "flow.recover",
            json!({"action": "retry"}),
            "requires id or run",
        ),
        ("flow.journal.compact", json!({}), "requires id or run"),
    ] {
        let error = call(method, params).unwrap_err();
        let error = error.error.expect("error");
        assert_eq!(error.code, -32602, "{method}: {error:?}");
        assert!(error.message.contains(needle), "{method}: {error:?}");
    }
}

#[test]
fn plugin_management_methods_parse() {
    assert!(matches!(
        command("plugin.where", json!({"id": "alpha"})),
        Command::Location { ref service } if service == "alpha"
    ));
    assert!(matches!(
        command("plugin.config", json!({"id": "alpha"})),
        Command::ConfigRead { ref service } if service == "alpha"
    ));

    let Command::ConfigWrite { service, candidate } =
        command("plugin.config.write", json!({"id": "alpha", "text": "a=1"}))
    else {
        panic!("plugin.config.write (text) did not parse");
    };
    assert_eq!(service, "alpha");
    assert!(matches!(candidate, ConfigSource::Text(ref bytes) if bytes == b"a=1"));

    let Command::ConfigWrite { candidate, .. } = command(
        "plugin.config.write",
        json!({"id": "alpha", "file": "/tmp/c"}),
    ) else {
        panic!("plugin.config.write (file) did not parse");
    };
    assert!(matches!(candidate, ConfigSource::File(ref path) if path == &PathBuf::from("/tmp/c")));

    let Command::ConfigWrite { candidate, .. } =
        command("plugin.config.write", json!({"id": "alpha", "reset": true}))
    else {
        panic!("plugin.config.write (reset) did not parse");
    };
    assert!(matches!(candidate, ConfigSource::Reset));

    for params in [
        json!({"id": "alpha"}),
        json!({"id": "alpha", "text": "x", "reset": true}),
        json!({"id": "alpha", "text": "x", "file": "/tmp/c"}),
    ] {
        let error = call("plugin.config.write", params).unwrap_err();
        assert_eq!(error.error.expect("error").code, -32602);
    }

    let Command::Export {
        service,
        config_only,
        out,
    } = command(
        "plugin.export",
        json!({"id": "alpha", "configOnly": true, "out": "/tmp/a.spkb"}),
    )
    else {
        panic!("plugin.export did not parse");
    };
    assert_eq!(service, "alpha");
    assert!(config_only);
    assert_eq!(out, "/tmp/a.spkb");
    assert_eq!(
        call("plugin.export", json!({"id": "alpha"}))
            .unwrap_err()
            .error
            .expect("error")
            .code,
        -32602
    );

    let Command::Verify { path, pubkey } = command(
        "plugin.verify",
        json!({"path": "/tmp/a.spk", "pubkey": "/tmp/k.pem"}),
    ) else {
        panic!("plugin.verify did not parse");
    };
    assert_eq!(path, "/tmp/a.spk");
    assert_eq!(pubkey.as_deref(), Some("/tmp/k.pem"));
    assert_eq!(
        call("plugin.verify", json!({}))
            .unwrap_err()
            .error
            .expect("error")
            .code,
        -32602
    );
}

#[test]
fn bundle_requires_absolute_paths_and_parses_every_option() {
    let base = std::env::temp_dir();
    let dir = base.join("svcd-bundle-src");
    let out = base.join("demo.spk");
    let key = base.join("demo.key");
    let Command::Bundle(options) = command(
        "plugin.bundle",
        json!({
            "dir": dir.to_string_lossy().to_string(),
            "out": out.to_string_lossy().to_string(),
            "key": key.to_string_lossy().to_string(),
            "keyId": "release",
            "id": "demo",
            "name": "Demo",
            "version": "1.0.0",
            "exec": "payload/bin/demo",
            "desc": "demo",
            "fromCore": true,
            "interpreter": "python3",
            "interpreterVersion": ">=3.8",
            "interpreterArgs": ["-u"],
            "compat": ["sr6110"],
            "platform": "x86_64-unknown-linux-musl",
        }),
    ) else {
        panic!("plugin.bundle did not parse");
    };
    assert_eq!(options.dir, dir);
    assert_eq!(options.out.as_deref(), Some(out.as_path()));
    assert_eq!(options.key.as_deref(), Some(key.as_path()));
    assert_eq!(options.key_id.as_deref(), Some("release"));
    assert_eq!(options.id.as_deref(), Some("demo"));
    assert_eq!(options.name.as_deref(), Some("Demo"));
    assert_eq!(options.version.as_deref(), Some("1.0.0"));
    assert_eq!(options.exec.as_deref(), Some("payload/bin/demo"));
    assert!(options.from_core);
    assert_eq!(options.interpreter.as_deref(), Some("python3"));
    assert_eq!(options.interpreter_args, vec!["-u".to_string()]);
    assert_eq!(options.compat, vec!["sr6110".to_string()]);
    assert_eq!(
        options.platform.as_deref(),
        Some("x86_64-unknown-linux-musl")
    );
    assert!(!options.unsigned);

    for params in [
        json!({"out": out.to_string_lossy().to_string()}),
        json!({"dir": "src", "out": out.to_string_lossy().to_string()}),
        json!({"dir": dir.to_string_lossy().to_string(), "out": "demo.spk"}),
        json!({"dir": dir.to_string_lossy().to_string(), "out": out.to_string_lossy().to_string(), "key": "k.pem"}),
        json!({"dir": dir.to_string_lossy().to_string(), "out": out.to_string_lossy().to_string(), "interpreterArgs": "x"}),
    ] {
        let error = call("plugin.bundle", params).unwrap_err();
        assert_eq!(error.error.expect("error").code, -32602);
    }
}

#[test]
fn auth_password_and_tool_calls_parse() {
    assert!(matches!(
        command("auth.passwd", json!({"password": "secret"})),
        Command::AuthPasswd { ref password } if password == "secret"
    ));
    assert!(matches!(
        command("auth.passwd", json!({})),
        Command::AuthPasswd { ref password } if password.is_empty()
    ));

    let Command::ToolCall(tool) = command(
        "tools/call",
        json!({"name": "alpha.echo", "arguments": {"x": 1}, "progressToken": 3}),
    ) else {
        panic!("tools/call did not parse");
    };
    assert_eq!(tool.name, "alpha.echo");
    assert_eq!(tool.arguments, json!({"x": 1}));
    assert!(tool.progress.is_some());

    let Command::ToolCall(tool) = command("registry.call", json!({"tool": "alpha.echo"})) else {
        panic!("registry.call did not parse");
    };
    assert_eq!(tool.name, "alpha.echo");
    assert_eq!(tool.arguments, json!({}));
}

/// The install domain is the caller's declaration (ADR-0050): it defaults to
/// `plugin`, accepts `core` only for a plain install, and a value the host does
/// not know is a parameter error rather than a silent fallback.
#[test]
fn the_install_domain_comes_from_the_request() {
    let Command::Install(install) = command("plugin.install", json!({"path": "x"})) else {
        panic!("plugin.install did not parse");
    };
    assert_eq!(install.domain, Domain::Plugin);

    let Command::Install(install) =
        command("plugin.install", json!({"path": "x", "domain": "core"}))
    else {
        panic!("plugin.install did not parse");
    };
    assert_eq!(install.domain, Domain::Core);

    let unknown = call("plugin.install", json!({"path": "x", "domain": "builtin"})).unwrap_err();
    assert_eq!(unknown.error.as_ref().unwrap().code, -32006);
    assert_eq!(unknown.error.unwrap().data.unwrap()["kind"], "invalid");

    // A staged tree is committed by the browser's plugin path, so it cannot ask
    // for the host-managed domain.
    let staged = call(
        "plugin.install_staged",
        json!({"path": "x", "id": "demo", "version": "1.0.0", "domain": "core"}),
    )
    .unwrap_err();
    assert_eq!(staged.error.as_ref().unwrap().code, -32006);
    assert_eq!(staged.error.unwrap().data.unwrap()["kind"], "invalid");
}

#[test]
fn malformed_requests_keep_their_wire_error() {
    let unknown = call("no.such.method", json!({})).unwrap_err();
    assert_eq!(unknown.error.as_ref().unwrap().code, -32601);
    assert_eq!(unknown.error.unwrap().data.unwrap()["kind"], "invalid");

    let missing = call("svc.start", json!({})).unwrap_err();
    assert_eq!(missing.error.as_ref().unwrap().code, -32602);
    assert_eq!(missing.error.unwrap().data.unwrap()["kind"], "invalid");

    let no_path = call("plugin.install", json!({})).unwrap_err();
    assert_eq!(no_path.error.as_ref().unwrap().code, -32006);
    assert_eq!(no_path.error.unwrap().data.unwrap()["kind"], "internal");

    let bad_strategy =
        call("plugin.install", json!({"path": "x", "strategy": "nope"})).unwrap_err();
    assert_eq!(bad_strategy.error.as_ref().unwrap().code, -32006);
    assert_eq!(
        bad_strategy.error.unwrap().data.unwrap()["kind"],
        "unknown_strategy"
    );

    let no_id = call("plugin.uninstall", json!({})).unwrap_err();
    assert_eq!(no_id.error.as_ref().unwrap().code, -32007);
    assert_eq!(no_id.error.unwrap().data.unwrap()["kind"], "internal");
}

#[test]
fn malformed_tool_calls_are_parameter_errors() {
    let no_name = call("tools/call", json!({})).unwrap_err();
    assert_eq!(no_name.error.as_ref().unwrap().code, -32602);
    assert_eq!(
        no_name.error.as_ref().unwrap().message,
        "tools/call requires params.name"
    );
    assert!(no_name.error.unwrap().data.is_none());

    let bad_arguments =
        call("tools/call", json!({"name": "alpha.echo", "arguments": []})).unwrap_err();
    assert_eq!(bad_arguments.error.as_ref().unwrap().code, -32602);
    assert_eq!(
        bad_arguments.error.as_ref().unwrap().message,
        "tools/call arguments must be an object"
    );
    assert!(bad_arguments.error.unwrap().data.is_none());
}
