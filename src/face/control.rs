//! L5 face: control-channel RPC → Command.
//!
//! The control socket is a wire protocol, not the daemon's API. Method
//! spelling, required parameters and the error frame for a malformed request
//! all belong here; daemon.rs only runs the parsed command against the live
//! services. Adding a method is one variant plus one handler arm.

use std::path::PathBuf;

use serde_json::{json, Value};

use crate::kernel::contract::ProgressToken;
use crate::kernel::failure::Problem;
use crate::manage::ops::config::ConfigSource;
use crate::manage::Strategy;
use crate::platform::log::Level;
use crate::wire::message::rpc;

/// `svc.logs` defaults, shared by the wire parser. The CLI uses the same 200
/// for `--lines`; the ceiling keeps one tool call from hauling a whole log
/// file into a model's context.
const DEFAULT_LOG_LINES: usize = 200;

/// One parsed control request: the id the response must echo, plus the
/// command to run. The wire spelling is gone by the time this value exists.
#[derive(Debug)]
pub struct Call {
    pub id: Option<Value>,
    pub command: Command,
}

/// Every management method the control channel knows. tools/call is here
/// for symmetry, but it is deferred: the caller routes it to the reply sink
/// instead of the synchronous dispatch below.
#[derive(Debug)]
pub enum Command {
    Ping,
    Compat,
    Shutdown,
    ToolsPage {
        cursor: Option<String>,
        limit: Option<usize>,
    },
    Version,
    List,
    Status {
        service: String,
        probe: bool,
    },
    Start {
        service: String,
    },
    Stop {
        service: String,
    },
    Restart {
        service: String,
    },
    Enable {
        service: String,
    },
    Disable {
        service: String,
    },
    Reload,
    Install(Install),
    InstallStaged(Install),
    Uninstall {
        service: String,
        purge: bool,
        /// Forget the record even when the plugin's root is not available
        /// (`uninstall --force`); the volume is left untouched.
        force: bool,
    },
    AuthStatus,
    AuthPasswd {
        password: String,
    },
    /// Clear the daemon log (`None`) or one plugin's logs.
    LogsClear {
        service: Option<String>,
    },
    /// Read a log tail: one service's log, or every log merged when `service`
    /// is `None` (#420). Read-only, so it stays on the User endpoint.
    LogsRead {
        service: Option<String>,
        lines: usize,
        level: Option<Level>,
    },
    /// Where a plugin's install root is, and whether that volume is present.
    Location {
        service: String,
    },
    /// The active config text of one plugin.
    ConfigRead {
        service: String,
    },
    /// Replace one plugin's active config, or reset it to the packaged template.
    ConfigWrite {
        service: String,
        candidate: ConfigSource,
    },
    /// Write a plugin's `.spkb` backup (or its config text) to `out`.
    Export {
        service: String,
        config_only: bool,
        out: String,
    },
    /// Verify a package file against this host's trust roots.
    Verify {
        path: String,
        pubkey: Option<String>,
    },
    /// Pack a local directory into a signed `.spk` (the `plugin bundle` verb).
    Bundle(Box<crate::manage::ops::bundle::Options>),
    /// Restart the daemon itself (user mode) or answer how to restart it.
    RestartDaemon,
    ToolCall(ToolCall),
    /// List the flow runs the engine knows (active plus recent). The optional
    /// filters narrow the ring without paging it (#508).
    #[cfg(feature = "flow")]
    FlowRuns {
        flow: Option<String>,
        state: Option<String>,
        limit: Option<usize>,
    },
    /// Validate one candidate flow definition without writing it (#508).
    #[cfg(feature = "flow")]
    FlowValidate {
        definition: Value,
    },
    /// The step targets a flow definition may name (#508).
    #[cfg(feature = "flow")]
    FlowTargets {
        service: Option<String>,
    },
    /// The engine's own log, `flows.log` (#508).
    #[cfg(feature = "flow")]
    FlowLogs {
        lines: usize,
        level: Option<Level>,
    },
    /// Clear the engine's own log (#553). Admin-only: it is a delete, and the
    /// method tier fails closed onto the admin endpoint.
    #[cfg(feature = "flow")]
    FlowLogsClear,
    /// Write one flow definition into `services.d` and reload (#508).
    #[cfg(feature = "flow")]
    FlowUpsert {
        definition: Value,
    },
    /// Delete one flow definition and reload (#508).
    #[cfg(feature = "flow")]
    FlowDelete {
        id: String,
        force: bool,
    },
    /// 批准一条暂停 run 的人工闸门（#591）。
    #[cfg(feature = "flow")]
    FlowApprove {
        run: String,
        note: Option<String>,
    },
    /// Continue a finished run from its checkpoint (#518).
    #[cfg(feature = "flow")]
    FlowResume {
        run: String,
        from: Option<String>,
        force: bool,
    },
    /// The checkpoints currently on disk (#518).
    #[cfg(feature = "flow")]
    FlowCheckpoints {
        flow: Option<String>,
    },
    /// Remove finished checkpoints by flow/age/all (#518).
    #[cfg(feature = "flow")]
    FlowCheckpointClean {
        flow: Option<String>,
        older_than_days: Option<u32>,
        all: bool,
    },
    /// List the flow definitions the daemon is running (#501).
    #[cfg(feature = "flow")]
    FlowList,
    /// One stored flow definition, for the console editor (#536).
    #[cfg(feature = "flow")]
    FlowGet {
        flow: String,
    },
    /// One run record by id.
    #[cfg(feature = "flow")]
    FlowRun {
        run: String,
    },
    /// 一条 run 的完整输入（#579）：超限输入存在 `input_blob` 里，这里按 id 读回。
    #[cfg(feature = "flow")]
    FlowRunInput {
        run: String,
    },
    /// 只读聚合：按 flow / target 的调用次数与耗时（#580）。
    #[cfg(feature = "flow")]
    FlowStats {
        flow: Option<String>,
        since_secs: Option<u64>,
    },
    /// Delete one finished run record (#543).
    #[cfg(feature = "flow")]
    FlowRunDelete {
        run: String,
    },
    /// Delete every finished run record of one flow (#543).
    #[cfg(feature = "flow")]
    FlowRunsClear {
        flow: String,
    },
    /// Cancel a queued or running run.
    #[cfg(feature = "flow")]
    FlowCancel {
        run: String,
    },
    /// Start one manual flow run (#499).
    #[cfg(feature = "flow")]
    FlowTrigger {
        flow: String,
        input: Value,
    },
}

/// A parsed plugin.install / plugin.install_staged request.
#[derive(Debug, Clone)]
pub struct Install {
    pub path: String,
    pub strategy: Strategy,
    pub allow_hooks: bool,
    /// The staged uploader's id/version. plugin.install_staged refuses a
    /// package whose manifest disagrees; a plain install does not read them.
    pub expected_id: Option<String>,
    pub expected_version: Option<String>,
    /// An explicit install root (`--root` / `?root=`). The daemon checks it
    /// against `plugins_dir`; `None` lets the size rule decide (ADR-0030).
    pub root: Option<String>,
}

/// A parsed tools/call / registry.call.
#[derive(Debug)]
pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
    pub progress: Option<ProgressToken>,
}

/// Parse one control request. Errors are complete JSON-RPC frames so the
/// caller can forward them without knowing a method's error codes.
#[allow(clippy::result_large_err)] // The response is the wire value; this runs once per request, not per byte.
pub fn parse(request: rpc::Request) -> Result<Call, rpc::Response> {
    let id = request.id.clone();
    let params = &request.params;
    let command = match request.method.as_str() {
        "svcd.ping" => Command::Ping,
        "svcd.compat" => Command::Compat,
        "svcd.shutdown" => Command::Shutdown,
        "registry.tools" | "tools/list" => Command::ToolsPage {
            cursor: params
                .get("cursor")
                .and_then(Value::as_str)
                .map(str::to_string),
            limit: params
                .get("limit")
                .and_then(Value::as_u64)
                .map(|value| value.min(usize::MAX as u64) as usize),
        },
        "registry.version" => Command::Version,
        "svc.list" => Command::List,
        "svc.status" => Command::Status {
            service: required_service(id.clone(), params)?,
            probe: params
                .get("probe")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        },
        "svc.start" => Command::Start {
            service: required_service(id.clone(), params)?,
        },
        "svc.stop" => Command::Stop {
            service: required_service(id.clone(), params)?,
        },
        "svc.restart" => Command::Restart {
            service: required_service(id.clone(), params)?,
        },
        "svc.enable" => Command::Enable {
            service: required_service(id.clone(), params)?,
        },
        "svc.disable" => Command::Disable {
            service: required_service(id.clone(), params)?,
        },
        "svc.reload" | "svcd.reload" => Command::Reload,
        "plugin.install" => Command::Install(install(id.clone(), params, false)?),
        "plugin.install_staged" => Command::InstallStaged(install(id.clone(), params, true)?),
        "plugin.uninstall" => {
            let service = params
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    problem(
                        id.clone(),
                        -32007,
                        "plugin.uninstall requires id",
                        Problem::Internal,
                    )
                })?;
            Command::Uninstall {
                service,
                purge: params
                    .get("purge")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                force: params
                    .get("force")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            }
        }
        "auth.status" => Command::AuthStatus,
        "svcd.restart" => Command::RestartDaemon,
        "svc.logs.clear" => Command::LogsClear {
            service: params.get("id").and_then(Value::as_str).map(str::to_string),
        },
        "svc.logs" => {
            let (lines, level) = log_tail(id.clone(), params)?;
            Command::LogsRead {
                service: params.get("id").and_then(Value::as_str).map(str::to_string),
                lines,
                level,
            }
        }
        #[cfg(feature = "flow")]
        method if method.starts_with("flow.") => {
            crate::face::flow_control::parse(method, id.clone(), params)?
        }
        "plugin.where" => Command::Location {
            service: required_service(id.clone(), params)?,
        },
        "plugin.config" => Command::ConfigRead {
            service: required_service(id.clone(), params)?,
        },
        "plugin.config.write" => Command::ConfigWrite {
            service: required_service(id.clone(), params)?,
            candidate: config_candidate(id.clone(), params)?,
        },
        "plugin.export" => Command::Export {
            service: required_service(id.clone(), params)?,
            config_only: params
                .get("configOnly")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            out: required_string(id.clone(), params, "out", "plugin.export requires out")?,
        },
        "plugin.verify" => Command::Verify {
            path: required_string(id.clone(), params, "path", "plugin.verify requires path")?,
            pubkey: params
                .get("pubkey")
                .and_then(Value::as_str)
                .map(str::to_string),
        },
        "plugin.bundle" => Command::Bundle(Box::new(bundle_options(id.clone(), params)?)),
        "auth.passwd" => Command::AuthPasswd {
            password: params
                .get("password")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        },
        "registry.call" | "tools/call" => Command::ToolCall(tool_call(id.clone(), params)?),
        _ => {
            return Err(rpc::err_data(
                id,
                -32601,
                "method not found",
                Problem::Invalid.error_data(),
            ))
        }
    };
    Ok(Call { id, command })
}

#[allow(clippy::result_large_err)] // The response is the wire value, not an allocation per request.
fn required_service(id: Option<Value>, params: &Value) -> Result<String, rpc::Response> {
    params
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| rpc::err_data(id, -32602, "missing id", Problem::Invalid.error_data()))
}

#[allow(clippy::result_large_err)] // The response is the wire value, not an allocation per request.
pub(crate) fn required_string(
    id: Option<Value>,
    params: &Value,
    key: &str,
    message: &str,
) -> Result<String, rpc::Response> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| rpc::err_data(id, -32602, message, Problem::Invalid.error_data()))
}

/// `plugin.config.write` takes exactly one source. Zero or two is a parameter
/// error, not a silent precedence order: an operator who passes both wants to
/// know which one won.
#[allow(clippy::result_large_err)] // The response is the wire value.
fn config_candidate(id: Option<Value>, params: &Value) -> Result<ConfigSource, rpc::Response> {
    let text = params
        .get("text")
        .and_then(Value::as_str)
        .map(|text| text.as_bytes().to_vec());
    let file = params
        .get("file")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let reset = params
        .get("reset")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let chosen = [text.is_some(), file.is_some(), reset]
        .iter()
        .filter(|chosen| **chosen)
        .count();
    if chosen != 1 {
        return Err(rpc::err_data(
            id,
            -32602,
            "plugin.config.write takes exactly one of text, file, reset",
            Problem::Invalid.error_data(),
        ));
    }
    Ok(match (text, file, reset) {
        (Some(text), _, _) => ConfigSource::Text(text),
        (_, Some(file), _) => ConfigSource::File(file),
        _ => ConfigSource::Reset,
    })
}

/// `plugin.bundle` takes absolute paths only: the daemon's working directory
/// is not the caller's, so a relative `dir` / `out` / `key` would land
/// somewhere nobody chose.
#[allow(clippy::result_large_err)] // The response is the wire value.
fn bundle_options(
    id: Option<Value>,
    params: &Value,
) -> Result<crate::manage::ops::bundle::Options, rpc::Response> {
    let dir = absolute_path(
        id.clone(),
        "dir",
        required_string(id.clone(), params, "dir", "plugin.bundle requires dir")?,
    )?;
    let out = absolute_path(
        id.clone(),
        "out",
        required_string(id.clone(), params, "out", "plugin.bundle requires out")?,
    )?;
    let key = match params.get("key").and_then(Value::as_str) {
        Some(key) => Some(absolute_path(id.clone(), "key", key.to_string())?),
        None => None,
    };
    Ok(crate::manage::ops::bundle::Options {
        dir,
        out: Some(out),
        key,
        key_id: optional_string(params, "keyId"),
        id: optional_string(params, "id"),
        name: optional_string(params, "name"),
        version: optional_string(params, "version"),
        exec: optional_string(params, "exec"),
        desc: optional_string(params, "desc"),
        from_core: params
            .get("fromCore")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        interpreter: optional_string(params, "interpreter"),
        interpreter_version: optional_string(params, "interpreterVersion"),
        interpreter_args: string_array(id.clone(), params, "interpreterArgs")?,
        compat: string_array(id.clone(), params, "compat")?,
        platform: optional_string(params, "platform"),
        unsigned: params
            .get("unsigned")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn optional_string(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_string)
}

/// `svc.logs` and `flow.logs` share the tail parameters: `lines` in
/// `0..=MAX_TAIL_LINES` and a known `level`.
#[allow(clippy::result_large_err)] // The response is the wire value.
pub(crate) fn log_tail(
    id: Option<Value>,
    params: &Value,
) -> Result<(usize, Option<Level>), rpc::Response> {
    let level = match params.get("level").and_then(Value::as_str) {
        Some(text) => Some(Level::parse(text).ok_or_else(|| {
            rpc::err_data(
                id.clone(),
                -32602,
                "unknown level",
                Problem::Invalid.error_data(),
            )
        })?),
        None => None,
    };
    let max = crate::platform::log::MAX_TAIL_LINES as u64;
    let lines = match params.get("lines") {
        Some(value) => value
            .as_u64()
            .filter(|lines| *lines <= max)
            .ok_or_else(|| {
                rpc::err_data(
                    id,
                    -32602,
                    &format!("lines must be between 0 and {}", max),
                    Problem::Invalid.error_data(),
                )
            })? as usize,
        None => DEFAULT_LOG_LINES,
    };
    Ok((lines, level))
}

#[allow(clippy::result_large_err)] // The response is the wire value.
fn absolute_path(id: Option<Value>, field: &str, value: String) -> Result<PathBuf, rpc::Response> {
    let path = PathBuf::from(value);
    if !path.is_absolute() {
        return Err(rpc::err_data(
            id,
            -32602,
            &format!("{} must be an absolute path", field),
            Problem::Invalid.error_data(),
        ));
    }
    Ok(path)
}

#[allow(clippy::result_large_err)] // The response is the wire value.
fn string_array(
    id: Option<Value>,
    params: &Value,
    key: &str,
) -> Result<Vec<String>, rpc::Response> {
    let Some(value) = params.get(key) else {
        return Ok(Vec::new());
    };
    let Some(values) = value.as_array() else {
        return Err(rpc::err_data(
            id,
            -32602,
            &format!("{} must be an array of strings", key),
            Problem::Invalid.error_data(),
        ));
    };
    let mut out = Vec::with_capacity(values.len());
    for value in values {
        let Some(text) = value.as_str() else {
            return Err(rpc::err_data(
                id.clone(),
                -32602,
                &format!("{} must be an array of strings", key),
                Problem::Invalid.error_data(),
            ));
        };
        out.push(text.to_string());
    }
    Ok(out)
}

/// plugin.install / plugin.install_staged share path/strategy/hooks. The
/// staged variant additionally pins the id/version the uploader inspected.
#[allow(clippy::result_large_err)] // The response is the wire value, not an allocation per request.
fn install(id: Option<Value>, params: &Value, staged: bool) -> Result<Install, rpc::Response> {
    let path = params
        .get("path")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| {
            problem(
                id.clone(),
                -32006,
                if staged {
                    "plugin.install_staged requires path"
                } else {
                    "plugin.install requires path"
                },
                Problem::Internal,
            )
        })?;
    let strategy = Strategy::parse(
        params
            .get("strategy")
            .and_then(Value::as_str)
            .unwrap_or("replace"),
    )
    .ok_or_else(|| {
        problem(
            id.clone(),
            -32006,
            "unknown strategy",
            Problem::UnknownStrategy,
        )
    })?;
    let allow_hooks = params
        .get("allowHooks")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (expected_id, expected_version) = if staged {
        (
            params.get("id").and_then(Value::as_str).map(str::to_string),
            params
                .get("version")
                .and_then(Value::as_str)
                .map(str::to_string),
        )
    } else {
        (None, None)
    };
    Ok(Install {
        path,
        strategy,
        allow_hooks,
        expected_id,
        expected_version,
        root: params
            .get("root")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

#[allow(clippy::result_large_err)] // The response is the wire value, not an allocation per request.
fn tool_call(id: Option<Value>, params: &Value) -> Result<ToolCall, rpc::Response> {
    let name = params
        .get("name")
        .or_else(|| params.get("tool"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| rpc::err(id.clone(), -32602, "tools/call requires params.name"))?;
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => json!({}),
        Some(value) if value.is_object() => value.clone(),
        Some(_) => {
            return Err(rpc::err(
                id,
                -32602,
                "tools/call arguments must be an object",
            ))
        }
    };
    let progress = params.get("progressToken").and_then(|token| match token {
        Value::String(token) => Some(ProgressToken::new(token.clone())),
        Value::Number(token) => Some(ProgressToken::new(token.to_string())),
        _ => None,
    });
    Ok(ToolCall {
        name,
        arguments,
        progress,
    })
}

fn problem(id: Option<Value>, code: i32, message: &str, problem: Problem) -> rpc::Response {
    rpc::err_data(id, code, message, problem.error_data())
}

#[cfg(test)]
mod tests {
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

        let Command::FlowUpsert { definition: parsed } =
            command("flow.upsert", json!({"definition": definition}))
        else {
            panic!("flow.upsert did not parse");
        };
        assert_eq!(parsed["id"], "digest");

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

        let Command::FlowRunDelete { run } = command("flow.run.delete", json!({"id": "r-1"}))
        else {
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
        let Command::FlowApprove { note, .. } = command("flow.approve", json!({"run": "r-1"}))
        else {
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

        let Command::FlowCheckpoints { flow } =
            command("flow.checkpoints", json!({"flow": "digest"}))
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
        assert!(
            matches!(candidate, ConfigSource::File(ref path) if path == &PathBuf::from("/tmp/c"))
        );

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

        let Command::ToolCall(tool) = command("registry.call", json!({"tool": "alpha.echo"}))
        else {
            panic!("registry.call did not parse");
        };
        assert_eq!(tool.name, "alpha.echo");
        assert_eq!(tool.arguments, json!({}));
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
}
