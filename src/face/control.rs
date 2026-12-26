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
use crate::manage::{Domain, Strategy};
use crate::platform::log::Level;
use crate::wire::message::rpc;

mod jobs;
mod log;
pub use jobs::JobCommand;
pub(crate) use jobs::{optional_timeout_ms, parse_job_command};
pub(crate) use log::log_tail;
#[cfg(test)]
pub(crate) use log::DEFAULT_LOG_LINES;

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
        /// `svc.uninstall` also removes host-managed core packages
        /// (`data/cores`); `plugin.uninstall` stays plugin-only.
        allow_core: bool,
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
    /// Manifest view (with declared dependencies) of one installed plugin.
    Manifest {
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
    /// 查询一个复合应用载入的组件实例与绑定状态。
    Components {
        service: String,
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
    /// 调用作业的五个能力（ADR-0070）：schema 与参数解析在 [`parse_job_command`]
    /// 里，MCP 工具面、`svcd.call` 桥与 flow 的 `svcd.*` 目标共用同一份。
    Job(JobCommand),
    /// 插件页面（`/plugin-ui/{id}/{token}/rpc`）的显式作业方法（ADR-0072）：
    /// `scope` 是页面 token 绑定的作用域，owner 为 `JobOwner::Ui(scope)`。
    UiJob {
        scope: String,
        command: JobCommand,
    },
    ToolCall(ToolCall),
    /// v4 控制面（#726）：定义存储、run 起点与控制动作。装箱是因为
    /// `Command` 的其它分支都很小，v4 的参数表不该把整个枚举撑大。
    #[cfg(feature = "flow")]
    FlowV4(Box<super::flow_control::FlowCommand>),
    /// The engine's own log, `flows.log` (#508).
    #[cfg(feature = "flow")]
    FlowLogs {
        lines: usize,
        level: Option<Level>,
    },
    /// Clear the engine's own log (#553); admin-only.
    #[cfg(feature = "flow")]
    FlowLogsClear,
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
    /// The install domain (ADR-0050); a manifest cannot name it.
    pub domain: Domain,
    /// 精简应用包在宿主临时目录里已下载好的组件 `.spk`（#956）。上传面在
    /// 调用本方法前完成 store 下载，并把这些路径随请求交给 daemon。
    pub components: Vec<ComponentPackage>,
}

/// 一个已下载到宿主临时目录的组件包。
#[derive(Debug, Clone)]
pub struct ComponentPackage {
    pub id: String,
    pub version: String,
    pub platform: String,
    pub sha256: String,
    pub path: String,
}

/// A parsed tools/call / registry.call.
#[derive(Debug)]
pub struct ToolCall {
    pub name: String,
    pub arguments: Value,
    pub progress: Option<ProgressToken>,
    /// 可选的执行预算（毫秒）；缺省走契约的 `default_timeout`（ADR-0070）。
    pub timeout_ms: Option<u64>,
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
        "plugin.install" | "svc.install" => Command::Install(install(id.clone(), params, false)?),
        "plugin.install_staged" => Command::InstallStaged(install(id.clone(), params, true)?),
        "plugin.uninstall" | "svc.uninstall" => {
            let method = request.method.as_str();
            let service = params
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .ok_or_else(|| {
                    problem(
                        id.clone(),
                        -32007,
                        &format!("{} requires id", method),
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
                allow_core: method == "svc.uninstall",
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
        "plugin.manifest" => Command::Manifest {
            service: required_service(id.clone(), params)?,
        },
        "plugin.config" => Command::ConfigRead {
            service: required_service(id.clone(), params)?,
        },
        "plugin.config.write" => Command::ConfigWrite {
            service: required_service(id.clone(), params)?,
            candidate: config_candidate(id.clone(), params)?,
        },
        "app.components" => Command::Components {
            service: required_string(id.clone(), params, "app", "app.components requires app")?,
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
        "svcd.job_start" | "svcd.job_wait" | "svcd.job_get" | "svcd.job_cancel"
        | "svcd.job_list" => {
            let command = parse_job_command(request.method.as_str(), params).map_err(|error| {
                rpc::err_data(
                    id.clone(),
                    -32602,
                    error.detail(),
                    error.problem.error_data(),
                )
            })?;
            Command::Job(command)
        }
        "plugin_ui.job_start"
        | "plugin_ui.job_wait"
        | "plugin_ui.job_get"
        | "plugin_ui.job_cancel" => {
            let scope = params
                .get("scope")
                .and_then(Value::as_str)
                .filter(|scope| {
                    crate::kernel::registry::valid_id(scope)
                        || crate::manage::parse_ui_scope(scope).is_some()
                })
                .ok_or_else(|| {
                    rpc::err_data(
                        id.clone(),
                        -32602,
                        "invalid UI scope",
                        Problem::Invalid.error_data(),
                    )
                })?
                .to_string();
            let suffix = request
                .method
                .strip_prefix("plugin_ui.")
                .unwrap_or(request.method.as_str());
            let command = parse_job_command(suffix, params).map_err(|error| {
                rpc::err_data(
                    id.clone(),
                    -32602,
                    error.detail(),
                    error.problem.error_data(),
                )
            })?;
            if matches!(
                &command,
                JobCommand::Start {
                    purpose: Some(_),
                    ..
                }
            ) {
                return Err(rpc::err_data(
                    id,
                    -32602,
                    "plugin UI jobs cannot set purpose",
                    Problem::Invalid.error_data(),
                ));
            }
            Command::UiJob { scope, command }
        }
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
/// somewhere nobody chose. It only builds plugins: a system component's `kind`
/// comes from the release CI's CORE_LIST (ADR-0050 revision).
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
        from_core: optional_bool(params, "fromCore"),
        interpreter: optional_string(params, "interpreter"),
        interpreter_version: optional_string(params, "interpreterVersion"),
        interpreter_args: string_array(id.clone(), params, "interpreterArgs")?,
        compat: string_array(id.clone(), params, "compat")?,
        platform: optional_string(params, "platform"),
        unsigned: optional_bool(params, "unsigned"),
        fat: false,
        kind: crate::kernel::registry::Kind::Plugin,
    })
}

fn optional_string(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_string)
}

fn optional_bool(params: &Value, key: &str) -> bool {
    params.get(key).and_then(Value::as_bool).unwrap_or(false)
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
    let domain = match params.get("domain").and_then(Value::as_str) {
        None => Domain::Plugin,
        Some(text) => Domain::parse(text)
            .ok_or_else(|| problem(id.clone(), -32006, "unknown domain", Problem::Invalid))?,
    };
    if staged && domain != Domain::Plugin {
        return Err(problem(
            id,
            -32006,
            "staged is plugin-only",
            Problem::Invalid,
        ));
    }
    let components = parse_component_packages(id.clone(), params)?;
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
        domain,
        components,
    })
}

fn parse_component_packages(
    id: Option<Value>,
    params: &Value,
) -> Result<Vec<ComponentPackage>, rpc::Response> {
    let items = match params.get("components") {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(items)) => items,
        Some(_) => {
            return Err(problem(
                id,
                -32006,
                "components must be an array",
                Problem::Invalid,
            ))
        }
    };
    let mut components = Vec::with_capacity(items.len());
    for item in items {
        let text = |key: &str| {
            item.get(key)
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let (Some(id_value), Some(version), Some(platform), Some(sha256), Some(path)) = (
            text("id"),
            text("version"),
            text("platform"),
            text("sha256"),
            text("path"),
        ) else {
            return Err(problem(
                id,
                -32006,
                "each component requires id, version, platform, sha256 and path",
                Problem::Invalid,
            ));
        };
        components.push(ComponentPackage {
            id: id_value,
            version,
            platform,
            sha256,
            path,
        });
    }
    Ok(components)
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
    let timeout_ms = optional_timeout_ms(params).map_err(|error| {
        rpc::err_data(
            id.clone(),
            -32602,
            error.detail(),
            error.problem.error_data(),
        )
    })?;
    Ok(ToolCall {
        name,
        arguments,
        progress,
        timeout_ms,
    })
}

fn problem(id: Option<Value>, code: i32, message: &str, problem: Problem) -> rpc::Response {
    rpc::err_data(id, code, message, problem.error_data())
}

#[cfg(test)]
mod tests;
