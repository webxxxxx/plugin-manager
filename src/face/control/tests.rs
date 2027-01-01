#![cfg(test)]
//! control 通道 RPC 的测试：从 `control.rs` 外置，保持单文件预算。

use super::*;

use crate::face::flow_control::FlowCommand;
use crate::flow::event::RecoveryAction;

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
            force: false,
            allow_core: false
        } if service == "alpha"
    ));
    assert!(matches!(
        command("svc.uninstall", json!({"id": "alpha"})),
        Command::Uninstall {
            ref service,
            purge: false,
            force: false,
            allow_core: true
        } if service == "alpha"
    ));
    let Command::Install(install) = command("svc.install", json!({"path": "/tmp/x.spk"})) else {
        panic!("svc.install did not parse");
    };
    assert_eq!(install.path, "/tmp/x.spk");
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
fn flow_v4_methods_parse() {
    let definition = json!({
        "ir": "flow/2.0",
        "id": "digest",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": [], "edges": []}
    });
    let flow_command = |method: &str, params: Value| {
        let Command::FlowV4(command) = command(method, params) else {
            panic!("{method} did not parse as a v4 command");
        };
        *command
    };

    assert!(matches!(
        flow_command("flow.defs", json!({})),
        FlowCommand::Defs
    ));
    assert!(matches!(
        flow_command("flow.def", json!({"id": "digest"})),
        FlowCommand::Def { id } if id == "digest"
    ));
    assert!(matches!(
        flow_command(
            "flow.def.put",
            json!({"id": "digest", "definition": definition, "revision": "sha256:abc"}),
        ),
        FlowCommand::DefSave { id, revision: Some(revision), .. }
            if id == "digest" && revision == "sha256:abc"
    ));
    assert!(matches!(
        flow_command("flow.def.delete", json!({"id": "digest"})),
        FlowCommand::DefDelete { id } if id == "digest"
    ));
    assert!(matches!(
        flow_command("flow.def.validate", json!({"definition": definition})),
        FlowCommand::DefValidate { .. }
    ));
    assert!(matches!(
        flow_command("flow.def.arm", json!({"id": "digest", "armed": false})),
        FlowCommand::DefArm { id, armed: false } if id == "digest"
    ));
    assert!(matches!(
        flow_command("flow.targets", json!({"service": "plug"})),
        FlowCommand::Targets { service: Some(service) } if service == "plug"
    ));
    assert!(matches!(
        flow_command("flow.targets", json!({})),
        FlowCommand::Targets { service: None }
    ));

    let Command::FlowLogs { lines, level } =
        command("flow.logs", json!({"lines": 10, "level": "info"}))
    else {
        panic!("flow.logs did not parse");
    };
    assert_eq!(lines, 10);
    assert_eq!(level, Some(Level::Info));
    assert!(matches!(
        command("flow.logs.clear", json!({})),
        Command::FlowLogsClear
    ));

    assert!(matches!(
        flow_command(
            "flow.runs.start",
            json!({
                "flow": "digest",
                "version": "1.0.0",
                "input": {"a": 1},
                "params": {"p": 1},
                "bindings": {"svc.version@1": {"provider": "svc"}}
            }),
        ),
        FlowCommand::RunsStart { flow, version: Some(version), bindings, trigger: None, .. }
            if flow == "digest" && version == "1.0.0" && bindings["svc.version@1"]["provider"] == "svc"
    ));
    assert!(matches!(
        flow_command("flow.runs.start", json!({"flow": "fixed"})),
        FlowCommand::RunsStart { bindings, .. } if bindings.is_null()
    ));
    assert!(matches!(
        flow_command("flow.runs.list", json!({"flow": "digest", "limit": 5})),
        FlowCommand::RunsList { flow: Some(flow), limit: Some(5) } if flow == "digest"
    ));
    assert!(matches!(
        flow_command("flow.runs.list", json!({})),
        FlowCommand::RunsList {
            flow: None,
            limit: None
        }
    ));
    assert!(matches!(
        flow_command("flow.runs.get", json!({"id": "r-1"})),
        FlowCommand::Run { id } if id == "r-1"
    ));
    assert!(matches!(
        flow_command(
            "flow.runs.submit",
            json!({"id": "r-1", "wait_id": "w-1", "values": {"ok": true}}),
        ),
        FlowCommand::RunSubmit { id, wait_id, .. } if id == "r-1" && wait_id == "w-1"
    ));
    assert!(matches!(
        flow_command("flow.runs.approve", json!({"id": "r-1", "wait_id": "w-1"})),
        FlowCommand::RunApprove { id, wait_id } if id == "r-1" && wait_id == "w-1"
    ));
    assert!(matches!(
        flow_command(
            "flow.runs.signal",
            json!({"id": "r-1", "wait_id": "w-1", "payload": {"x": 1}}),
        ),
        FlowCommand::RunSignal { id, wait_id: Some(wait_id), name: None, key: None, payload: Some(_) }
            if id == "r-1" && wait_id == "w-1"
    ));
    assert!(matches!(
        flow_command(
            "flow.runs.recover",
            json!({"id": "r-1", "node": "call", "action": "success", "output": null}),
        ),
        FlowCommand::RunRecover { id, node, action: RecoveryAction::Success, output: Some(Value::Null), .. }
            if id == "r-1" && node == "call"
    ));
    assert!(matches!(
        flow_command(
            "flow.runs.retry",
            json!({"id": "r-1", "node": "call"}),
        ),
        FlowCommand::RunRetry { id, node } if id == "r-1" && node == "call"
    ));
    assert!(matches!(
        flow_command("flow.runs.cancel", json!({"id": "r-1", "reason": "ops"})),
        FlowCommand::RunCancel { id, reason: Some(_) } if id == "r-1"
    ));
    assert!(matches!(
        flow_command("flow.runs.pause", json!({"id": "r-1"})),
        FlowCommand::RunPause { id } if id == "r-1"
    ));
    assert!(matches!(
        flow_command("flow.runs.continue", json!({"id": "r-1"})),
        FlowCommand::RunContinue { id } if id == "r-1"
    ));
    assert!(matches!(
        flow_command("flow.runs.compact", json!({"id": "r-1"})),
        FlowCommand::RunCompact { id } if id == "r-1"
    ));
    assert!(matches!(
        flow_command("flow.runs.delete", json!({"id": "r-1"})),
        FlowCommand::RunDelete { id } if id == "r-1"
    ));
    assert!(matches!(
        flow_command("flow.runs.input", json!({"id": "r-1"})),
        FlowCommand::RunInput { id } if id == "r-1"
    ));
    assert!(matches!(
        flow_command("flow.runs.definition", json!({"id": "r-1"})),
        FlowCommand::RunDefinition { id } if id == "r-1"
    ));
    assert!(matches!(
        flow_command("flow.runs.clear", json!({"flow": "digest", "include_active": true})),
        FlowCommand::RunsClear { flow: Some(flow), include_active: true } if flow == "digest"
    ));
    assert!(matches!(
        flow_command("flow.runs.clear", json!({})),
        FlowCommand::RunsClear {
            flow: None,
            include_active: false
        }
    ));
    assert!(matches!(
        flow_command(
            "flow.requests.list",
            json!({"run": "r-1", "kind": "question", "status": "pending", "deadline": true, "limit": 5}),
        ),
        FlowCommand::RequestsList {
            run: Some(run),
            kind: Some(kind),
            status: Some(status),
            deadline: Some(Value::Bool(true)),
            limit: Some(5),
            ..
        } if run == "r-1" && kind == "question" && status == "pending"
    ));
    assert!(matches!(
        flow_command("flow.requests.get", json!({"id": "q-1", "run": "r-1"})),
        FlowCommand::RequestGet { id, run: Some(run) } if id == "q-1" && run == "r-1"
    ));
    assert!(matches!(
        flow_command(
            "flow.requests.answer",
            json!({
                "group_id": "g-1",
                "submission_id": "sub-1",
                "answers": {"q-1": "yes"}
            }),
        ),
        FlowCommand::RequestAnswer { group_id: Some(group_id), submission_id, .. }
            if group_id == "g-1" && submission_id == "sub-1"
    ));

    for (method, params, needle) in [
        ("flow.def", json!({}), "requires id"),
        (
            "flow.def.put",
            json!({"definition": definition}),
            "requires id",
        ),
        (
            "flow.def.put",
            json!({"id": "digest"}),
            "requires definition",
        ),
        ("flow.def.delete", json!({}), "requires id"),
        ("flow.def.validate", json!({}), "requires definition"),
        ("flow.def.arm", json!({"id": "digest"}), "requires armed"),
        (
            "flow.runs.clear",
            json!({"include_active": "yes"}),
            "include_active must be a boolean",
        ),
        ("flow.runs.start", json!({}), "requires flow"),
        ("flow.runs.get", json!({}), "requires id"),
        (
            "flow.runs.submit",
            json!({"id": "r-1", "values": {}}),
            "requires wait_id",
        ),
        (
            "flow.runs.approve",
            json!({"id": "r-1"}),
            "requires wait_id",
        ),
        ("flow.runs.signal", json!({"id": "r-1"}), "requires wait_id"),
        (
            "flow.runs.recover",
            json!({"id": "r-1", "node": "call", "action": "maybe"}),
            "retry, fail or success",
        ),
        (
            "flow.runs.recover",
            json!({"id": "r-1", "action": "retry"}),
            "requires node",
        ),
        ("flow.runs.cancel", json!({}), "requires id"),
        ("flow.runs.pause", json!({}), "requires id"),
        ("flow.runs.continue", json!({}), "requires id"),
        ("flow.runs.compact", json!({}), "requires id"),
        ("flow.runs.delete", json!({}), "requires id"),
        ("flow.runs.input", json!({}), "requires id"),
        ("flow.runs.definition", json!({}), "requires id"),
        ("flow.requests.get", json!({}), "requires id"),
        (
            "flow.requests.answer",
            json!({"group_id": "g-1", "submission_id": "sub-1"}),
            "requires answers",
        ),
        (
            "flow.requests.answer",
            json!({"group_id": "g-1", "id": "q-1", "submission_id": "sub-1", "answers": {}}),
            "requires exactly one",
        ),
        (
            "flow.requests.answer",
            json!({"group_id": "g-1", "submission_id": "sub-1", "answers": []}),
            "requires answers",
        ),
        (
            "flow.requests.list",
            json!({"deadline": "tomorrow"}),
            "deadline must be",
        ),
        (
            "flow.runs.list",
            json!({"limit": 0}),
            "limit must be between",
        ),
        (
            "flow.runs.list",
            json!({"limit": 1001}),
            "limit must be between",
        ),
        ("flow.logs", json!({"lines": 2001}), "lines"),
        ("flow.logs", json!({"level": "loud"}), "unknown level"),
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

#[test]
fn plugin_ui_job_methods_parse_with_their_scope() {
    let Command::UiJob {
        scope,
        command: job,
    } = command(
        "plugin_ui.job_start",
        json!({
            "scope": "webxui",
            "service": "webxui",
            "capability": "publish_app",
            "arguments": {"id": "app"},
            "timeout_ms": 600000
        }),
    )
    else {
        panic!("plugin_ui.job_start did not parse");
    };
    assert_eq!(scope, "webxui");
    assert!(matches!(
        job,
        JobCommand::Start {
            ref service,
            ref capability,
            timeout_ms: Some(600000),
            purpose: None,
            ..
        } if service == "webxui" && capability == "publish_app"
    ));

    let Command::UiJob {
        scope,
        command: job,
    } = command(
        "plugin_ui.job_wait",
        json!({"scope": "app:dep", "id": "job-1"}),
    )
    else {
        panic!("plugin_ui.job_wait did not parse");
    };
    assert_eq!(scope, "app:dep");
    assert!(matches!(job, JobCommand::Wait { ref id, .. } if id == "job-1"));

    assert!(matches!(
        command(
            "plugin_ui.job_get",
            json!({"scope": "webxui", "id": "job-1"})
        ),
        Command::UiJob { .. }
    ));
    assert!(matches!(
        command(
            "plugin_ui.job_cancel",
            json!({"scope": "webxui", "id": "job-1"})
        ),
        Command::UiJob { .. }
    ));

    for (method, params) in [
        (
            "plugin_ui.job_start",
            json!({"service": "webxui", "capability": "publish_app"}),
        ),
        (
            "plugin_ui.job_start",
            json!({"scope": "bad scope", "service": "webxui", "capability": "publish_app"}),
        ),
        (
            "plugin_ui.job_start",
            json!({"scope": "webxui", "service": "webxui", "capability": "publish_app", "purpose": "prefetch"}),
        ),
        ("plugin_ui.job_wait", json!({"scope": "webxui"})),
    ] {
        assert_eq!(
            call(method, params).unwrap_err().error.expect("error").code,
            -32602,
            "{method}"
        );
    }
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
fn staged_downloaded_components_need_every_identity_field_and_a_path() {
    let sha256 = "a".repeat(64);
    let Command::InstallStaged(install) = command(
        "plugin.install_staged",
        json!({
            "path": "/tmp/staging",
            "components": [{
                "id": "dep-a",
                "version": "1.0.0",
                "platform": "x86_64-unknown-linux-musl",
                "sha256": sha256,
                "path": "/tmp/dep-a.spk"
            }]
        }),
    ) else {
        panic!("plugin.install_staged did not parse");
    };
    assert_eq!(install.components.len(), 1);
    assert_eq!(install.components[0].id, "dep-a");
    assert_eq!(install.components[0].path, "/tmp/dep-a.spk");

    let incomplete = call(
        "plugin.install_staged",
        json!({"path": "/tmp/staging", "components": [{"id": "dep-a"}]}),
    )
    .unwrap_err();
    assert_eq!(incomplete.error.as_ref().unwrap().code, -32006);
    assert_eq!(incomplete.error.unwrap().data.unwrap()["kind"], "invalid");

    let not_array = call(
        "plugin.install_staged",
        json!({"path": "/tmp/staging", "components": {"id": "dep-a"}}),
    )
    .unwrap_err();
    assert_eq!(not_array.error.as_ref().unwrap().code, -32006);
    assert_eq!(not_array.error.unwrap().data.unwrap()["kind"], "invalid");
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
