//! The builtin url capability (#520).
//!
//! Only hosts in flow_url_allow are reachable, only over HTTPS (loopback HTTP
//! is admitted in tests so the client path can be exercised without a local
//! CA), redirects are followed one hop at a time with the same check, and the
//! response body is capped. No credentials are sent and no proxy is used.
//!
//! The streaming capabilities url.sse and url.ws live in builtin_stream
//! (#521); they reuse the same target policy and add their own connection
//! lifecycle.
//!
//! TLS is rustls with the webpki-roots bundle (static Mozilla roots): the
//! daemon does not read the OS trust store, so private CAs and system-local
//! distrust are out of scope for v1.

use std::io::Read;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use url::Url;

use crate::kernel::contract::{CancelToken, EventSink, Limits};
use crate::kernel::failure::{Class, Failure, Retry};

const MAX_BODY: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 5;

pub(crate) fn dispatch(
    allow: &[String],
    capability: &str,
    arguments: &Value,
    timeout: Duration,
    cancel: &CancelToken,
    limits: &Limits,
    events: Option<&EventSink>,
) -> Result<Value, Failure> {
    if allow.is_empty() {
        return Err(unavailable(
            "url capability is not configured: set flow_url_allow",
        ));
    }
    match capability {
        "sse" => {
            return super::builtin_stream::sse::dispatch(
                allow, arguments, timeout, cancel, limits, events,
            )
        }
        "ws" => {
            return super::builtin_stream::ws::dispatch(
                allow, arguments, timeout, cancel, limits, events,
            )
        }
        _ => {}
    }
    let mut url = super::builtin_stream::http::target(
        allow,
        arguments,
        super::builtin_stream::http::Scheme::Https,
    )?;
    let (mut method, mut body) = match capability {
        "get" => ("GET", None),
        "head" => ("HEAD", None),
        "post" | "put" => {
            let body = arguments
                .get("body")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if body.len() > MAX_BODY {
                return Err(failure("body is larger than 1 MiB"));
            }
            (
                if capability == "post" { "POST" } else { "PUT" },
                Some(body),
            )
        }
        _ => return Err(failure(format!("url has no capability {capability}"))),
    };
    let content_type = arguments
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("text/plain");

    let requested = arguments
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(Duration::from_millis)
        .unwrap_or(limits.default_timeout);
    let budget = requested
        .min(limits.max_timeout)
        .min(timeout)
        .max(Duration::from_millis(1));
    let deadline = Instant::now() + budget;

    let mut hops = 0;
    loop {
        if cancel.is_cancelled() {
            return Err(Failure::new(
                Class::Cancelled,
                Retry::Never,
                "url request was cancelled",
            ));
        }
        super::builtin_stream::http::check_url(
            &url,
            allow,
            super::builtin_stream::http::Scheme::Https,
        )?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Failure::new(
                Class::Timeout,
                Retry::Never,
                "url request exceeded its budget",
            ));
        }
        let (status, location, bytes, truncated) =
            execute(&url, method, body.as_deref(), content_type, remaining)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = location else {
                return Ok(result(&url, status, &bytes, truncated));
            };
            if hops >= MAX_REDIRECTS {
                return Err(failure("too many redirects"));
            }
            url = url
                .join(&location)
                .map_err(|error| failure(format!("invalid redirect: {error}")))?;
            if status == 303 || (matches!(status, 301 | 302) && method != "GET" && method != "HEAD")
            {
                method = "GET";
                body = None;
            }
            hops += 1;
            continue;
        }
        return Ok(result(&url, status, &bytes, truncated));
    }
}

fn result(url: &Url, status: u16, bytes: &[u8], truncated: bool) -> Value {
    json!({
        "status": status,
        "url": url.as_str(),
        "body": String::from_utf8_lossy(bytes),
        "bytes": bytes.len(),
        "truncated": truncated,
    })
}

fn execute(
    url: &Url,
    method: &str,
    body: Option<&str>,
    content_type: &str,
    timeout: Duration,
) -> Result<(u16, Option<String>, Vec<u8>, bool), Failure> {
    let agent = ureq::AgentBuilder::new()
        .timeout(timeout)
        .timeout_connect(timeout)
        .timeout_read(timeout)
        .redirects(0)
        .build();
    let request = match method {
        "GET" => agent.get(url.as_str()),
        "HEAD" => agent.head(url.as_str()),
        "POST" => agent.post(url.as_str()).set("Content-Type", content_type),
        "PUT" => agent.put(url.as_str()).set("Content-Type", content_type),
        _ => return Err(failure(format!("unsupported method {method}"))),
    };
    let outcome = match method {
        "GET" | "HEAD" => request.call(),
        _ => request.send_string(body.unwrap_or("")),
    };
    let response = match outcome {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            if !matches!(code, 301 | 302 | 303 | 307 | 308) {
                return read_response(response);
            }
            response
        }
        Err(ureq::Error::Transport(error)) => {
            let class = if transport_timed_out(&error) {
                Class::Timeout
            } else {
                Class::ImplementationError
            };
            return Err(Failure::new(
                class,
                Retry::Never,
                format!("request failed: {error}"),
            ));
        }
    };
    read_response(response)
}

fn read_response(
    response: ureq::Response,
) -> Result<(u16, Option<String>, Vec<u8>, bool), Failure> {
    let status = response.status();
    let location = response.header("location").map(str::to_string);
    if status == 204 || status == 304 {
        return Ok((status, location, Vec::new(), false));
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(MAX_BODY as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| failure(format!("read failed: {error}")))?;
    let truncated = bytes.len() > MAX_BODY;
    bytes.truncate(MAX_BODY);
    Ok((status, location, bytes, truncated))
}

fn transport_timed_out(error: &ureq::Transport) -> bool {
    use std::error::Error;
    let mut source = error.source();
    while let Some(current) = source {
        if let Some(io) = current.downcast_ref::<std::io::Error>() {
            if io.kind() == std::io::ErrorKind::TimedOut {
                return true;
            }
        }
        source = current.source();
    }
    false
}

fn failure(detail: impl Into<String>) -> Failure {
    Failure::new(Class::ImplementationError, Retry::Never, detail.into())
}

fn unavailable(detail: impl Into<String>) -> Failure {
    Failure::new(Class::MissingDependency, Retry::Never, detail.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervise::ops::builtin_stream::http;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    fn serve(responses: Vec<&'static str>) -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            for response in responses {
                let (mut socket, _) = listener.accept().expect("accept");
                read_request(&mut socket);
                let _ = socket.write_all(response.as_bytes());
            }
        });
        (port, handle)
    }

    /// Read the first packet, then drain a Content-Length body. Reading the
    /// whole body matters on Windows: closing while the client is still writing
    /// turns into WSAECONNABORTED.
    fn read_request(socket: &mut std::net::TcpStream) {
        let mut buffer = [0u8; 8192];
        let Ok(read) = socket.read(&mut buffer) else {
            return;
        };
        if read == 0 {
            return;
        }
        let mut request = buffer[..read].to_vec();
        let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
            return;
        };
        let head = String::from_utf8_lossy(&request[..end]);
        let length = head
            .lines()
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
            })
            .unwrap_or(0);
        let need = end + 4 + length;
        while request.len() < need {
            let Ok(read) = socket.read(&mut buffer) else {
                return;
            };
            if read == 0 {
                return;
            }
            request.extend_from_slice(&buffer[..read]);
        }
    }

    fn slow_server(delay: Duration) -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            read_request(&mut socket);
            std::thread::sleep(delay);
            let _ = socket.write_all(
                b"HTTP/1.1 200 OK
Content-Length: 2
Connection: close

ok",
            );
        });
        (port, handle)
    }

    fn allow(port: u16) -> Vec<String> {
        vec![format!("127.0.0.1:{port}")]
    }

    #[test]
    fn https_and_the_allowlist_are_checked_without_network() {
        let url = Url::parse("https://api.example.com/x").expect("url");
        assert!(
            http::check_url(&url, &["api.example.com".to_string()], http::Scheme::Https).is_ok()
        );
        assert!(http::check_url(
            &url,
            &["other.example.com".to_string()],
            http::Scheme::Https
        )
        .is_err());
        let plain = Url::parse("http://api.example.com").expect("url");
        assert!(http::check_url(
            &plain,
            &["api.example.com".to_string()],
            http::Scheme::Https
        )
        .is_err());
    }

    #[test]
    fn a_pre_cancelled_token_is_refused() {
        let token = CancelToken::default();
        token.cancel();
        let error = dispatch(
            &["api.example.com".to_string()],
            "get",
            &json!({"url": "https://api.example.com"}),
            Duration::from_secs(1),
            &token,
            &Limits::default(),
            None,
        )
        .expect_err("cancelled");
        assert_eq!(error.class, Class::Cancelled);
    }

    #[test]
    fn an_empty_allowlist_disables_the_capability() {
        let error = dispatch(
            &[],
            "get",
            &json!({"url": "https://example.com"}),
            Duration::from_secs(1),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect_err("disabled");
        assert_eq!(error.class, Class::MissingDependency);
    }

    #[test]
    fn a_host_outside_the_allowlist_is_refused() {
        let error = dispatch(
            &["api.example.com".to_string()],
            "get",
            &json!({"url": "https://other.example.com"}),
            Duration::from_secs(1),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect_err("host");
        assert!(error.detail.contains("flow_url_allow"), "{}", error.detail);
    }

    #[test]
    fn http_outside_test_loopback_is_refused() {
        let error = dispatch(
            &["example.com".to_string()],
            "get",
            &json!({"url": "http://example.com"}),
            Duration::from_secs(1),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect_err("scheme");
        assert!(error.detail.contains("https"), "{}", error.detail);
    }

    #[test]
    fn get_reads_a_loopback_response() {
        let (port, handle) = serve(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        ]);
        let value = dispatch(
            &allow(port),
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect("get");
        handle.join().expect("server");
        assert_eq!(value["status"], 200);
        assert_eq!(value["body"], "ok");
    }

    #[test]
    fn a_same_host_redirect_is_followed() {
        let (port, handle) = serve(vec![
            "HTTP/1.1 302 Found\r\nLocation: /next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone",
        ]);
        let value = dispatch(
            &allow(port),
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect("redirect");
        handle.join().expect("server");
        assert_eq!(value["status"], 200);
        assert_eq!(value["body"], "done");
    }

    #[test]
    fn a_cross_host_redirect_is_refused() {
        let (port, handle) = serve(vec![
            "HTTP/1.1 302 Found\r\nLocation: http://localhost/next\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        ]);
        let error = dispatch(
            &allow(port),
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect_err("cross-host redirect");
        handle.join().expect("server");
        assert!(error.detail.contains("flow_url_allow"), "{}", error.detail);
    }

    #[test]
    fn credentials_in_the_url_are_refused() {
        let (port, handle) = serve(Vec::new());
        let error = dispatch(
            &allow(port),
            "get",
            &json!({"url": format!("http://user:pass@127.0.0.1:{port}/")}),
            Duration::from_secs(1),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect_err("userinfo");
        drop(handle);
        assert!(error.detail.contains("credentials"), "{}", error.detail);
    }

    #[test]
    fn a_large_response_is_capped_and_marked() {
        let body = "x".repeat(MAX_BODY + 1);
        let response: &'static str = Box::leak(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .into_boxed_str(),
        );
        let (port, handle) = serve(vec![response]);
        let value = dispatch(
            &allow(port),
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect("caps");
        handle.join().expect("server");
        assert_eq!(value["truncated"], true);
        assert!(value["body"]
            .as_str()
            .is_some_and(|text| text.len() <= MAX_BODY));
    }

    #[test]
    fn a_slow_response_times_out() {
        let (port, handle) = slow_server(Duration::from_secs(2));
        let error = dispatch(
            &allow(port),
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/"), "timeout_ms": 100}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect_err("timeout");
        drop(handle);
        assert_eq!(error.class, Class::Timeout, "{}", error.detail);
    }

    #[test]
    fn post_sends_a_body() {
        let (port, handle) = serve(vec![
            "HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        ]);
        let value = dispatch(
            &allow(port),
            "post",
            &json!({"url": format!("http://127.0.0.1:{port}/"), "body": "hello"}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
        )
        .expect("post");
        handle.join().expect("server");
        assert_eq!(value["status"], 201);
    }
}
