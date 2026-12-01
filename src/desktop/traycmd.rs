//! Run a plugin's tray action.
//!
//! Two paths: a legacy/escape-hatch shell command, detached and discarded; or a
//! capability call sent over the control channel, which reaches the running
//! plugin process. `tools/call` is the same route `svcd upgrade` uses to call
//! `plugin-store`, so a tray click is an ordinary capability invocation (#449).

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::plugins::{Delivery, TrayPlugin};
use crate::wire::control::channel;

/// The longest a click waits for a stopped plugin to start, and for one
/// capability call to answer.
const START_TIMEOUT: Duration = Duration::from_secs(45);
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// One daemon request a tray item needs, in order.
pub(crate) struct Request {
    pub(crate) method: &'static str,
    /// Human-facing name for an error line (`<plugin>.<capability>`, or the
    /// service id for a lifecycle request).
    pub(crate) label: String,
    pub(crate) params: Value,
    pub(crate) timeout: Duration,
}

pub(crate) fn run(plugin: &TrayPlugin, line: &str) -> Result<(), String> {
    let mut command = shell_command(line);
    command
        .current_dir(&plugin.dir)
        .env("SVCD_PLUGIN_ID", &plugin.id)
        .env("SVCD_PLUGIN_DIR", &plugin.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // SAFETY: `setsid` only changes the child's session.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("cannot run tray command: {error}"))
}

/// The daemon requests one delivery needs, in order. `open` and `command` are
/// client-local and produce no request.
pub(crate) fn plan(plugin: &str, delivery: &Delivery) -> Vec<Request> {
    match delivery {
        Delivery::Call {
            capability,
            args,
            start,
        } => {
            let mut requests = Vec::with_capacity(2);
            if *start {
                requests.push(Request {
                    method: "tools/call",
                    label: format!("{plugin}.start"),
                    params: json!({"name": format!("{plugin}.start"), "arguments": {}}),
                    timeout: START_TIMEOUT,
                });
            }
            requests.push(Request {
                method: "tools/call",
                label: format!("{plugin}.{capability}"),
                params: json!({
                    "name": format!("{plugin}.{capability}"),
                    "arguments": args,
                }),
                timeout: CALL_TIMEOUT,
            });
            requests
        }
        Delivery::Stop => vec![Request {
            method: "svc.stop",
            label: plugin.to_string(),
            params: json!({"id": plugin}),
            timeout: CALL_TIMEOUT,
        }],
        Delivery::Open | Delivery::Command(_) => Vec::new(),
    }
}

/// Run the plan off the event loop; `done` is called exactly once with the
/// first failure or with success.
pub(crate) fn dispatch<F>(control: PathBuf, requests: Vec<Request>, done: F)
where
    F: FnOnce(Result<(), String>) + Send + 'static,
{
    std::thread::spawn(move || {
        let result = run_plan(requests, |request| {
            let deadline = Instant::now() + request.timeout;
            let response = channel::request_within(
                &control,
                request.method,
                request.params.clone(),
                deadline,
                || false,
            )
            .map_err(|error| error.to_string())?;
            if let Some(error) = response.error {
                return Err(error.message);
            }
            if let Some(message) = tool_error(&response.result) {
                return Err(message);
            }
            Ok(())
        });
        done(result);
    });
}

/// Send the requests in order and stop at the first failure, prefixing the
/// error with the request's label so the toast names what failed.
fn run_plan<F>(requests: Vec<Request>, mut send: F) -> Result<(), String>
where
    F: FnMut(&Request) -> Result<(), String>,
{
    for request in requests {
        if let Err(error) = send(&request) {
            return Err(format!("{}: {}", request.label, error));
        }
    }
    Ok(())
}

/// A capability that answered with an MCP tool error (`isError`) is a failed
/// click even though the JSON-RPC envelope was fine.
fn tool_error(result: &Option<Value>) -> Option<String> {
    let result = result.as_ref()?;
    if result.get("isError").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(
        result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|content| content.first())
            .and_then(|entry| entry.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("the call failed")
            .to_string(),
    )
}

#[cfg(windows)]
fn shell_command(line: &str) -> Command {
    let mut command = Command::new("cmd");
    command.arg("/C").arg(line);
    command
}

#[cfg(not(windows))]
fn shell_command(line: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(line);
    command
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_tray_command_keeps_the_plugin_identity_and_directory() {
        let plugin = TrayPlugin {
            id: "demo".into(),
            name: "Demo".into(),
            items: Vec::new(),
            default: crate::desktop::plugins::DefaultAction::Command("echo hi".into()),
            dir: PathBuf::from("D:/plugins/demo/1.0.0"),
        };
        // Build only; running a shell in a unit test would leave a process.
        let mut command = shell_command("echo hi");
        command.current_dir(&plugin.dir);
        assert_eq!(command.get_current_dir(), Some(plugin.dir.as_path()));
    }

    #[test]
    fn a_call_plan_starts_then_invokes_the_capability() {
        let plan = plan(
            "wireguard",
            &Delivery::Call {
                capability: "mode".into(),
                args: json!({"mode": "tun"}),
                start: true,
            },
        );
        assert_eq!(plan.len(), 2);
        assert_eq!(plan[0].method, "tools/call");
        assert_eq!(plan[0].params["name"], "wireguard.start");
        assert_eq!(plan[0].params["arguments"], json!({}));
        assert_eq!(plan[1].method, "tools/call");
        assert_eq!(plan[1].params["name"], "wireguard.mode");
        assert_eq!(plan[1].params["arguments"], json!({"mode": "tun"}));
        assert_eq!(plan[1].label, "wireguard.mode");
    }

    #[test]
    fn a_call_can_skip_the_start_step() {
        let plan = plan(
            "wireguard",
            &Delivery::Call {
                capability: "mode".into(),
                args: json!({}),
                start: false,
            },
        );
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].params["name"], "wireguard.mode");
    }

    #[test]
    fn a_stop_item_stops_the_service() {
        let plan = plan("wireguard", &Delivery::Stop);
        assert_eq!(plan.len(), 1);
        assert_eq!(plan[0].method, "svc.stop");
        assert_eq!(plan[0].params, json!({"id": "wireguard"}));
    }

    #[test]
    fn client_local_deliveries_need_no_request() {
        assert!(plan("demo", &Delivery::Open).is_empty());
        assert!(plan("demo", &Delivery::Command("svc ui".into())).is_empty());
    }

    #[test]
    fn a_tool_error_is_a_failed_click() {
        assert_eq!(
            tool_error(&Some(json!({
                "isError": true,
                "content": [{"type": "text", "text": "unknown capability nope"}]
            }))),
            Some("unknown capability nope".to_string())
        );
        assert_eq!(tool_error(&Some(json!({"isError": false}))), None);
        assert_eq!(tool_error(&None), None);
    }

    #[test]
    fn a_plan_runs_in_order_and_stops_at_the_first_failure() {
        let call = || {
            plan(
                "wireguard",
                &Delivery::Call {
                    capability: "mode".into(),
                    args: json!({}),
                    start: true,
                },
            )
        };
        let count = std::cell::Cell::new(0);
        run_plan(call(), |_| {
            count.set(count.get() + 1);
            Ok(())
        })
        .expect("both requests run");
        assert_eq!(count.get(), 2);

        let mut sent = Vec::new();
        let error = run_plan(call(), |request| {
            sent.push(request.params["name"].as_str().unwrap().to_string());
            Err("daemon refused".into())
        })
        .expect_err("the first request fails");
        assert_eq!(error, "wireguard.start: daemon refused");
        assert_eq!(sent, vec!["wireguard.start".to_string()]);
    }
}
