//! Opening a plugin window straight from the daemon's API.
//!
//! The console resolves a plugin's UI URL (`services` → start/wait → `ui-token`)
//! and hands it back over IPC. A shortcut launch has no console on screen, so it
//! asks the daemon the same questions itself and opens the window directly
//! (#506). The console stays the fallback: it owns the login modal and it is the
//! surface that reports an unknown plugin or a failed start.
//!
//! The HTTP work belongs to a worker thread; the shell only receives the answer
//! (see `UserEvent::PluginReady`).

use std::time::{Duration, Instant};

use serde::Deserialize;

use super::base::Base;
use super::http;

/// How long a stopped plugin may take to come up before the console is asked to
/// report the failure. Matches the console's own wait (`waitForPlugin`).
const START_WAIT: Duration = Duration::from_secs(60);
/// Re-check period for a plugin that is still starting.
const POLL: Duration = Duration::from_millis(100);

#[derive(Debug, Deserialize)]
struct Services {
    #[serde(default)]
    services: Vec<Service>,
    /// tool-only 包（`modes: ["tool"]`，含带页面的那种）在 `packages` 里（#1156）。
    #[serde(default)]
    packages: Vec<Service>,
}

#[derive(Debug, Deserialize)]
struct Service {
    id: String,
    #[serde(rename = "displayName", default)]
    display_name: Option<String>,
    #[serde(rename = "hasUI", default)]
    has_ui: bool,
    /// 没有常驻进程可拉起（宿主：`it has no service to start`）：打开它只发 ui-token。
    #[serde(rename = "toolOnly", default)]
    tool_only: bool,
    #[serde(default)]
    state: String,
}

#[derive(Debug, Deserialize)]
struct Token {
    url: String,
}

/// What the shell should do with one open request.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Open {
    /// The daemon answered everything: load this URL in a plugin window.
    Ready { url: String, title: String },
    /// The console has to take over. The reason is for the log; the console is
    /// the surface the user reads.
    Fallback(String),
}

/// Resolve one plugin id to an openable window. Blocking; the caller runs it on
/// a worker thread and the shell never waits for it.
pub(crate) fn resolve(base: &Base, id: &str) -> Open {
    match resolve_or_reason(base, id) {
        Ok(ready) => ready,
        Err(reason) => Open::Fallback(reason),
    }
}

fn resolve_or_reason(base: &Base, id: &str) -> Result<Open, String> {
    if !crate::kernel::registry::valid_id(id) {
        return Err(format!("插件 id 无效：{id}"));
    }
    let service = service(base, id)?;
    if !service.has_ui {
        return Err(format!("{id} 没有界面"));
    }
    // tool-only 包没有常驻进程：没得 start，也不用等它变 running（#1156）。
    if !service.tool_only && service.state != "running" {
        // A stop in flight has to finish before a start can succeed; the console
        // waits the same way.
        if service.state == "stopping" {
            wait_not_stopping(base, id)?;
        }
        post(base, &format!("/api/v1/services/{id}/start"))?;
        wait_running(base, id)?;
    }
    let token: Token = json(base, "POST", &format!("/api/v1/plugins/{id}/ui-token"))?;
    Ok(Open::Ready {
        url: base.url(&token.url),
        title: service.display_name.unwrap_or_else(|| id.to_string()),
    })
}

fn service(base: &Base, id: &str) -> Result<Service, String> {
    services(base)?
        .into_iter()
        .find(|service| service.id == id)
        .ok_or_else(|| format!("找不到插件 {id}"))
}

fn services(base: &Base) -> Result<Vec<Service>, String> {
    let list: Services = json(base, "GET", "/api/v1/services")?;
    // `/api/v1/services` 分两堆：常驻件在 `services`，tool-only 包在 `packages` ——
    // 按 id 找就得两堆都看（#1156）。
    Ok(list.services.into_iter().chain(list.packages).collect())
}

fn wait_running(base: &Base, id: &str) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let service = service(base, id)?;
        match service.state.as_str() {
            "running" => return Ok(()),
            // The console reports these directly instead of waiting them out: a
            // start that already failed cannot become running.
            "failed" | "backoff" => return Err(format!("插件启动失败（{}）", service.state)),
            _ if started.elapsed() >= START_WAIT => return Err("插件启动超时".into()),
            _ => std::thread::sleep(POLL),
        }
    }
}

fn wait_not_stopping(base: &Base, id: &str) -> Result<(), String> {
    let started = Instant::now();
    loop {
        if service(base, id)?.state != "stopping" {
            return Ok(());
        }
        if started.elapsed() >= START_WAIT {
            return Err("等待插件停止超时".into());
        }
        std::thread::sleep(POLL);
    }
}

/// One action with no body; the response is only interesting as a status.
fn post(base: &Base, path: &str) -> Result<(), String> {
    let (status, body) = http::post(base, path, None)?;
    match status {
        200 => Ok(()),
        401 | 403 => Err(login_required()),
        other => Err(format!(
            "POST {path} answered {other}: {}",
            String::from_utf8_lossy(&body)
        )),
    }
}

fn json<T: serde::de::DeserializeOwned>(
    base: &Base,
    method: &str,
    path: &str,
) -> Result<T, String> {
    let (status, body) = if method == "GET" {
        http::get(base, path, None)?
    } else {
        http::post(base, path, None)?
    };
    match status {
        // 回环对端始终算本机、不要求登录（即使绑定了局域网地址）；这里保留
        // 401/403 兜底，真落到控制台时由控制台处理错误。
        401 | 403 => return Err(login_required()),
        200 => {}
        other => {
            return Err(format!(
                "{method} {path} answered {other}: {}",
                String::from_utf8_lossy(&body)
            ))
        }
    }
    serde_json::from_slice(&body)
        .map_err(|error| format!("{method} {path} returned invalid JSON: {error}"))
}

fn login_required() -> String {
    "svcd 需要登录".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::sync::{Arc, Mutex};

    /// A one-request-at-a-time loopback daemon: each connection gets the next
    /// canned response, and the request lines are recorded for order assertions.
    fn serve(responses: Vec<String>) -> (Base, Arc<Mutex<Vec<String>>>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let addr: SocketAddr = listener.local_addr().expect("addr");
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut head = Vec::new();
                let mut buffer = [0u8; 1024];
                while !head.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(read) => head.extend_from_slice(&buffer[..read]),
                    }
                }
                let line = String::from_utf8_lossy(&head)
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                record.lock().expect("record").push(line);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (Base { addr }, seen)
    }

    fn reply(status: u16, body: &str) -> String {
        format!(
            "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    const SERVICES_RUNNING: &str = r#"{"services":[{"id":"plugin-store","displayName":"插件商店","hasUI":true,"state":"running"}]}"#;
    const SERVICES_STOPPED: &str = r#"{"services":[{"id":"plugin-store","displayName":"插件商店","hasUI":true,"state":"stopped"}]}"#;

    #[test]
    fn a_running_plugin_opens_at_the_token_url() {
        let (base, seen) = serve(vec![
            reply(200, SERVICES_RUNNING),
            reply(
                200,
                r#"{"token":"abc","url":"/plugin-ui/plugin-store/abc/"}"#,
            ),
        ]);

        let open = resolve(&base, "plugin-store");

        assert_eq!(
            open,
            Open::Ready {
                url: format!("http://{}/plugin-ui/plugin-store/abc/", base.addr),
                title: "插件商店".into(),
            }
        );
        let seen = seen.lock().expect("seen");
        assert!(
            seen[0].starts_with("GET /api/v1/services "),
            "{:?}",
            seen[0]
        );
        assert!(
            seen[1].starts_with("POST /api/v1/plugins/plugin-store/ui-token "),
            "{:?}",
            seen[1]
        );
    }

    #[test]
    fn a_stopped_plugin_is_started_first() {
        let (base, seen) = serve(vec![
            reply(200, SERVICES_STOPPED),
            reply(200, "{}"),
            reply(200, SERVICES_RUNNING),
            reply(200, r#"{"url":"/plugin-ui/plugin-store/tok/"}"#),
        ]);

        let open = resolve(&base, "plugin-store");

        assert!(matches!(open, Open::Ready { .. }), "{open:?}");
        let seen = seen.lock().expect("seen");
        assert!(
            seen[1].starts_with("POST /api/v1/services/plugin-store/start "),
            "{:?}",
            seen[1]
        );
    }

    /// tool-only 且带页面的包在 `/api/v1/services` 的 `packages` 里（`services` 里没有它），
    /// 也没有常驻进程可拉起：打开它只发 ui-token，不许去 /start（#1156）。
    #[test]
    fn a_tool_only_package_in_packages_opens_without_a_start() {
        let (base, seen) = serve(vec![
            reply(
                200,
                r#"{"services":[{"id":"plugin-store","hasUI":true,"state":"running"}],"packages":[{"id":"pdf-edit","displayName":"pdf-edit","hasUI":true,"toolOnly":true,"state":"stopped"}]}"#,
            ),
            reply(200, r#"{"url":"/plugin-ui/pdf-edit/tok/"}"#),
        ]);

        let open = resolve(&base, "pdf-edit");

        assert_eq!(
            open,
            Open::Ready {
                url: format!("http://{}/plugin-ui/pdf-edit/tok/", base.addr),
                title: "pdf-edit".into(),
            }
        );
        let seen = seen.lock().expect("seen");
        assert_eq!(seen.len(), 2, "只该有读列表 + 发 token 两次请求: {seen:?}");
        assert!(
            seen[1].starts_with("POST /api/v1/plugins/pdf-edit/ui-token "),
            "{:?}",
            seen[1]
        );
    }

    #[test]
    fn a_login_challenge_falls_back_to_the_console() {
        let (base, _seen) = serve(vec![reply(401, "{}")]);

        let open = resolve(&base, "plugin-store");

        assert_eq!(open, Open::Fallback("svcd 需要登录".into()));
    }

    #[test]
    fn an_unknown_plugin_falls_back_to_the_console() {
        let (base, _seen) = serve(vec![reply(
            200,
            r#"{"services":[{"id":"other","hasUI":true,"state":"running"}]}"#,
        )]);

        let open = resolve(&base, "plugin-store");

        assert_eq!(open, Open::Fallback("找不到插件 plugin-store".into()));
    }

    #[test]
    fn a_plugin_without_a_ui_falls_back_to_the_console() {
        let (base, _seen) = serve(vec![reply(
            200,
            r#"{"services":[{"id":"job","hasUI":false,"state":"running"}]}"#,
        )]);

        let open = resolve(&base, "job");

        assert_eq!(open, Open::Fallback("job 没有界面".into()));
    }

    #[test]
    fn a_failed_start_falls_back_to_the_console() {
        let (base, _seen) = serve(vec![
            reply(200, SERVICES_STOPPED),
            reply(200, "{}"),
            reply(
                200,
                r#"{"services":[{"id":"plugin-store","hasUI":true,"state":"failed"}]}"#,
            ),
        ]);

        let open = resolve(&base, "plugin-store");

        assert_eq!(open, Open::Fallback("插件启动失败（failed）".into()));
    }

    #[test]
    fn an_invalid_id_never_reaches_the_daemon() {
        let (base, seen) = serve(Vec::new());

        let open = resolve(&base, "../etc/passwd");

        assert_eq!(open, Open::Fallback("插件 id 无效：../etc/passwd".into()));
        assert!(seen.lock().expect("seen").is_empty(), "no request was sent");
    }
}
