//! builtin url 能力（#520）。
//!
//! 没有 host 白名单：`http` 与 `https` 目标都可达（#546 起 `url.get` 接受明文
//! http；#547 起流式能力也接受各自的明文 scheme），重定向逐跳跟随并重新校验
//! scheme，响应体有上限。不发送凭据，也不走代理。
//!
//! 流式能力 url.sse 与 url.ws 在 builtin_stream（#521），复用同一套目标策略，
//! 另有各自的连接生命周期。
//!
//! TLS 走 rustls + webpki-roots 内置根（静态 Mozilla 根）：daemon 不读系统信任库，
//! 私有 CA 与系统本地的不信任不在 v1 范围内。

use std::fs;
use std::io::Read;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use url::Url;

use crate::kernel::contract::{CancelToken, EventSink, Limits};
use crate::kernel::failure::{Class, Failure, Retry};
use crate::platform::paths::Paths;
use crate::platform::storage;

const MAX_BODY: usize = 1024 * 1024;
const MAX_BODY_LIMIT: usize = 32 * 1024 * 1024;
const MAX_UPLOAD: usize = 32 * 1024 * 1024;
const MAX_MULTIPART_FILES: usize = 32;
const MAX_REDIRECTS: usize = 5;

pub(crate) fn dispatch(
    capability: &str,
    arguments: &Value,
    timeout: Duration,
    cancel: &CancelToken,
    limits: &Limits,
    events: Option<&EventSink>,
    paths: Option<&Paths>,
) -> Result<Value, Failure> {
    match capability {
        "sse" => {
            return super::builtin_stream::sse::dispatch(arguments, timeout, cancel, limits, events)
        }
        "ws" => {
            return super::builtin_stream::ws::dispatch(arguments, timeout, cancel, limits, events)
        }
        _ => {}
    }
    let mut url = super::builtin_stream::http::http_target(arguments)?;
    let (headers, header_content_type) = request_headers(arguments)?;
    let (mut method, mut payload, mut content_type) = match capability {
        "get" => ("GET", Payload::None, None),
        "head" => ("HEAD", Payload::None, None),
        "post" | "put" => {
            let (payload, content_type) = request_payload(paths, arguments)?;
            (
                if capability == "post" { "POST" } else { "PUT" },
                payload,
                content_type,
            )
        }
        _ => return Err(failure(format!("url has no capability {capability}"))),
    };
    // `request_payload` 会给 POST/PUT 一个 `text/plain` 的缺省，所以这里按
    // **调用方有没有显式给 content_type** 判断冲突，而不是看 `content_type` 是否为空。
    let explicit_content_type = arguments
        .get("content_type")
        .and_then(Value::as_str)
        .is_some();
    match (explicit_content_type, header_content_type) {
        (true, Some(_)) => {
            return Err(failure(
                "content_type 与 headers['content-type'] 只能给一个",
            ))
        }
        (false, Some(from_header)) => content_type = Some(from_header),
        _ => {}
    }
    let max_bytes = response_limit(arguments);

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
        super::builtin_stream::http::check_http_url(&url)?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(Failure::new(
                Class::Timeout,
                Retry::Never,
                "url request exceeded its budget",
            ));
        }
        let response = execute(
            &url,
            method,
            &payload,
            content_type.as_deref(),
            &headers,
            remaining,
            max_bytes,
        )?;
        let status = response.status;
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = response.location else {
                return result(
                    paths,
                    &url,
                    response.status,
                    response.content_type.as_deref(),
                    &response.bytes,
                    response.truncated,
                    max_bytes,
                );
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
                payload = Payload::None;
                content_type = None;
            }
            hops += 1;
            continue;
        }
        return result(
            paths,
            &url,
            response.status,
            response.content_type.as_deref(),
            &response.bytes,
            response.truncated,
            max_bytes,
        );
    }
}

/// 一次请求的 body：没有、UTF-8 文本、或已经读进内存的二进制。
enum Payload {
    None,
    Text(String),
    Bytes(Vec<u8>),
}

fn request_payload(
    paths: Option<&Paths>,
    arguments: &Value,
) -> Result<(Payload, Option<String>), Failure> {
    let has_body = arguments.get("body").is_some();
    let has_blob = arguments.get("body_blob").is_some();
    let has_multipart = arguments.get("multipart").is_some();
    if [has_body, has_blob, has_multipart]
        .into_iter()
        .filter(|present| *present)
        .count()
        > 1
    {
        return Err(failure(
            "body, body_blob and multipart are mutually exclusive",
        ));
    }
    if let Some(multipart) = arguments.get("multipart") {
        return multipart_payload(paths, multipart);
    }
    if let Some(blob) = arguments.get("body_blob") {
        let bytes = read_blob(paths, blob, MAX_UPLOAD)?;
        let content_type = arguments
            .get("content_type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        return Ok((Payload::Bytes(bytes), Some(content_type.to_string())));
    }
    let content_type = arguments
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("text/plain")
        .to_string();
    let text = match arguments.get("body") {
        Some(value) => value
            .as_str()
            .ok_or_else(|| failure("body must be a string"))?,
        None => "",
    };
    if text.len() > MAX_BODY {
        return Err(failure("body is larger than 1 MiB; send it as body_blob"));
    }
    Ok((Payload::Text(text.to_string()), Some(content_type)))
}

/// 读取 `$blob` 参数。只认 id，path 由宿主按 id 解析；调用方伪造 path 不会
/// 让 url 能力读到 blob store 之外的文件。
fn read_blob(paths: Option<&Paths>, value: &Value, limit: usize) -> Result<Vec<u8>, Failure> {
    let object = value
        .as_object()
        .ok_or_else(|| failure("body_blob must be a $blob reference"))?;
    let id = object
        .get("$blob")
        .and_then(Value::as_str)
        .ok_or_else(|| failure("body_blob must be a $blob reference"))?;
    let paths = paths.ok_or_else(|| failure("blob store is not available in this build"))?;
    let path = storage::locate(paths, id)
        .map_err(|error| failure(format!("resolve blob {id}: {error}")))?;
    let size = fs::metadata(&path)
        .map_err(|error| failure(format!("read blob metadata {id}: {error}")))?
        .len();
    if size > limit as u64 {
        return Err(failure("blob is larger than the request limit"));
    }
    let bytes = fs::read(&path).map_err(|error| failure(format!("read blob {id}: {error}")))?;
    if bytes.len() > limit {
        return Err(failure("blob is larger than the request limit"));
    }
    Ok(bytes)
}

fn multipart_payload(
    paths: Option<&Paths>,
    value: &Value,
) -> Result<(Payload, Option<String>), Failure> {
    let object = value
        .as_object()
        .ok_or_else(|| failure("multipart must be an object"))?;
    let files = object
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| failure("multipart.files must be an array"))?;
    if files.len() > MAX_MULTIPART_FILES {
        return Err(failure("multipart.files has too many entries"));
    }
    let boundary = format!(
        "svcd-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    );
    let mut body = Vec::new();
    if let Some(fields) = object.get("fields") {
        let fields = fields
            .as_object()
            .ok_or_else(|| failure("multipart.fields must be an object"))?;
        for (name, value) in fields {
            let value = value
                .as_str()
                .ok_or_else(|| failure("multipart.fields values must be strings"))?;
            let name = header_token(name)?;
            if body.len() + value.len() + 128 > MAX_UPLOAD {
                return Err(failure("multipart body is larger than 32 MiB"));
            }
            body.extend_from_slice(
                format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n")
                    .as_bytes(),
            );
            body.extend_from_slice(value.as_bytes());
            body.extend_from_slice(b"\r\n");
        }
    }
    for file in files {
        let file = file
            .as_object()
            .ok_or_else(|| failure("multipart.files entries must be objects"))?;
        let field = file
            .get("field")
            .and_then(Value::as_str)
            .ok_or_else(|| failure("multipart file is missing field"))?;
        let field = header_token(field)?;
        let filename = header_token(
            file.get("filename")
                .and_then(Value::as_str)
                .unwrap_or("blob"),
        )?;
        let content_type = file
            .get("content_type")
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        header_token(content_type)?;
        let blob = file
            .get("blob")
            .ok_or_else(|| failure("multipart file is missing blob"))?;
        let limit = MAX_UPLOAD.saturating_sub(body.len() + 256);
        let bytes = read_blob(paths, blob, limit)?;
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"{filename}\"\r\nContent-Type: {content_type}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(&bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    if body.len() > MAX_UPLOAD {
        return Err(failure("multipart body is larger than 32 MiB"));
    }
    Ok((
        Payload::Bytes(body),
        Some(format!("multipart/form-data; boundary={boundary}")),
    ))
}

/// 调用方能给的请求头：普通 HTTP 头（含 Authorization / Cookie），但帧头与
/// `Content-Type` 由调用方用 `content_type` 表达，`headers` 里的同名值另外处理。
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "transfer-encoding",
    "connection",
    "upgrade",
    "te",
];

/// 解析 `headers`：对象、值为字符串、名字是 RFC 7230 token、值里不能有换行。
/// 返回 (要发的头, headers 里的 content-type)。
fn request_headers(arguments: &Value) -> Result<(Vec<(String, String)>, Option<String>), Failure> {
    let Some(value) = arguments.get("headers") else {
        return Ok((Vec::new(), None));
    };
    if value.is_null() {
        return Ok((Vec::new(), None));
    }
    let object = value
        .as_object()
        .ok_or_else(|| failure("headers must be an object of string values"))?;
    let mut headers = Vec::with_capacity(object.len());
    let mut content_type = None;
    for (name, value) in object {
        let name = name.trim();
        if !valid_header_name(name) {
            return Err(failure(format!("invalid header name {name:?}")));
        }
        let lower = name.to_ascii_lowercase();
        if FORBIDDEN_HEADERS.contains(&lower.as_str()) {
            return Err(failure(format!(
                "header {name:?} is managed by the request; remove it"
            )));
        }
        let text = value
            .as_str()
            .ok_or_else(|| failure(format!("headers.{name} must be a string")))?;
        if text.contains(['\r', '\n']) {
            return Err(failure(format!("headers.{name} must not contain newlines")));
        }
        if lower == "content-type" {
            content_type = Some(text.trim().to_string());
            continue;
        }
        headers.push((name.to_string(), text.to_string()));
    }
    Ok((headers, content_type))
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn header_token(value: &str) -> Result<String, Failure> {
    if value.is_empty() || value.chars().any(|unit| matches!(unit, '\r' | '\n' | '"')) {
        return Err(failure(
            "multipart header value contains an unsafe character",
        ));
    }
    Ok(value.to_string())
}

fn response_limit(arguments: &Value) -> usize {
    arguments
        .get("max_bytes")
        .and_then(Value::as_u64)
        .map(|value| value.clamp(1, MAX_BODY_LIMIT as u64) as usize)
        .unwrap_or(MAX_BODY)
}

fn is_text_response(content_type: &str, bytes: &[u8], truncated: bool) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if media.is_empty() {
        return std::str::from_utf8(bytes).is_ok();
    }
    let text_media = media.starts_with("text/")
        || media.ends_with("+json")
        || media.ends_with("+xml")
        || matches!(
            media.as_str(),
            "application/json" | "application/xml" | "image/svg+xml"
        );
    if text_media {
        // 完整文本必须是 UTF-8；截断可能切在多字节字符中间，仍按旧行为展示。
        return truncated || std::str::from_utf8(bytes).is_ok();
    }
    if media.starts_with("image/")
        || media.starts_with("audio/")
        || media.starts_with("video/")
        || matches!(
            media.as_str(),
            "application/pdf" | "application/octet-stream"
        )
    {
        return false;
    }
    std::str::from_utf8(bytes).is_ok()
}

fn result(
    paths: Option<&Paths>,
    url: &Url,
    status: u16,
    content_type: Option<&str>,
    bytes: &[u8],
    truncated: bool,
    max_bytes: usize,
) -> Result<Value, Failure> {
    let content_type = content_type.unwrap_or("");
    if is_text_response(content_type, bytes, truncated) {
        return Ok(json!({
            "status": status,
            "url": url.as_str(),
            "body": String::from_utf8_lossy(bytes),
            "bytes": bytes.len(),
            "truncated": truncated,
            "content_type": content_type,
        }));
    }
    if truncated {
        return Err(failure(format!(
            "response body exceeds max_bytes {max_bytes}; raise max_bytes"
        )));
    }
    if bytes.is_empty() {
        // HEAD 或 204 的 Content-Type 仍可能是 image/png，但没有响应体可存。
        return Ok(json!({
            "status": status,
            "url": url.as_str(),
            "body": "",
            "bytes": 0,
            "truncated": false,
            "content_type": content_type,
        }));
    }
    let Some(paths) = paths else {
        return Err(failure("blob store is not available in this build"));
    };
    let meta = storage::put_bytes(paths, bytes)
        .map_err(|error| failure(format!("store response blob: {error}")))?;
    Ok(json!({
        "status": status,
        "url": url.as_str(),
        "body": "",
        "bytes": bytes.len(),
        "truncated": false,
        "content_type": content_type,
        "blob": {"$blob": meta.id, "size": meta.size},
    }))
}

/// 一次 HTTP 响应：状态行、重定向目标、内容类型与已截断的 body。
struct HttpResponse {
    status: u16,
    location: Option<String>,
    content_type: Option<String>,
    bytes: Vec<u8>,
    truncated: bool,
}

fn execute(
    url: &Url,
    method: &str,
    payload: &Payload,
    content_type: Option<&str>,
    headers: &[(String, String)],
    timeout: Duration,
    max_bytes: usize,
) -> Result<HttpResponse, Failure> {
    let agent = ureq::AgentBuilder::new()
        .timeout(timeout)
        .timeout_connect(timeout)
        .timeout_read(timeout)
        .redirects(0)
        .build();
    let request = match method {
        "GET" => agent.get(url.as_str()),
        "HEAD" => agent.head(url.as_str()),
        "POST" | "PUT" => {
            let mut request = if method == "POST" {
                agent.post(url.as_str())
            } else {
                agent.put(url.as_str())
            };
            if let Some(value) = content_type {
                request = request.set("Content-Type", value);
            }
            request
        }
        _ => return Err(failure(format!("unsupported method {method}"))),
    };
    // 调用方给的头放在最后：非 `x-` 开头的同名头会被 ureq 替换，
    // 所以 Authorization 这类可以盖掉默认值，而 X- 开头的会追加。
    let request = headers
        .iter()
        .fold(request, |request, (name, value)| request.set(name, value));
    let outcome = match payload {
        Payload::None => request.call(),
        Payload::Text(text) => request.send_string(text),
        Payload::Bytes(bytes) => request.send_bytes(bytes),
    };
    let response = match outcome {
        Ok(response) => response,
        Err(ureq::Error::Status(code, response)) => {
            if !matches!(code, 301 | 302 | 303 | 307 | 308) {
                return read_response(response, max_bytes);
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
    read_response(response, max_bytes)
}

fn read_response(response: ureq::Response, max_bytes: usize) -> Result<HttpResponse, Failure> {
    let status = response.status();
    let location = response.header("location").map(str::to_string);
    let content_type = response.header("content-type").map(str::to_string);
    if status == 204 || status == 304 {
        return Ok(HttpResponse {
            status,
            location,
            content_type,
            bytes: Vec::new(),
            truncated: false,
        });
    }
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| failure(format!("read failed: {error}")))?;
    let truncated = bytes.len() > max_bytes;
    bytes.truncate(max_bytes);
    Ok(HttpResponse {
        status,
        location,
        content_type,
        bytes,
        truncated,
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::supervise::ops::builtin_stream::http;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    fn serve(responses: Vec<&'static str>) -> (u16, JoinHandle<()>) {
        serve_bytes(
            responses
                .into_iter()
                .map(|response| response.as_bytes().to_vec())
                .collect(),
        )
    }

    fn serve_bytes(responses: Vec<Vec<u8>>) -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            for response in responses {
                let (mut socket, _) = listener.accept().expect("accept");
                let _ = read_request(&mut socket);
                let _ = socket.write_all(&response);
            }
        });
        (port, handle)
    }

    /// Accept one request, hand its raw bytes back to the test, then answer.
    fn serve_capture(
        response: &'static str,
    ) -> (u16, std::sync::mpsc::Receiver<Vec<u8>>, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let (sender, receiver) = std::sync::mpsc::channel();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            let request = read_request(&mut socket);
            let _ = sender.send(request);
            let _ = socket.write_all(response.as_bytes());
        });
        (port, receiver, handle)
    }

    /// Read the first packet, then drain a Content-Length body. Reading the
    /// whole body matters on Windows: closing while the client is still writing
    /// turns into WSAECONNABORTED.
    fn read_request(socket: &mut std::net::TcpStream) -> Vec<u8> {
        let mut buffer = [0u8; 8192];
        let Ok(read) = socket.read(&mut buffer) else {
            return Vec::new();
        };
        if read == 0 {
            return Vec::new();
        }
        let mut request = buffer[..read].to_vec();
        let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
            return Vec::new();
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
                return Vec::new();
            };
            if read == 0 {
                return Vec::new();
            }
            request.extend_from_slice(&buffer[..read]);
        }
        request
    }

    fn slow_server(delay: Duration) -> (u16, JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("addr").port();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            let _ = read_request(&mut socket);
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

    #[test]
    fn stream_scheme_family_is_checked_without_network() {
        let url = Url::parse("https://api.example.com/x").expect("url");
        assert!(http::check_url(&url, http::Scheme::Https).is_ok());
        let plain = Url::parse("http://api.example.com").expect("url");
        assert!(http::check_url(&plain, http::Scheme::Https).is_ok());
        let wrong = Url::parse("ws://api.example.com/x").expect("url");
        assert!(http::check_url(&wrong, http::Scheme::Https).is_err());
    }

    #[test]
    fn a_pre_cancelled_token_is_refused() {
        let token = CancelToken::default();
        token.cancel();
        let error = dispatch(
            "get",
            &json!({"url": "https://api.example.com"}),
            Duration::from_secs(1),
            &token,
            &Limits::default(),
            None,
            None,
        )
        .expect_err("cancelled");
        assert_eq!(error.class, Class::Cancelled);
    }

    #[test]
    fn http_outside_test_loopback_is_accepted_by_policy() {
        // #546：非流式的 url.get 接受明文 http；流式能力按各自 scheme 家族校验（#547）。
        let target =
            http::http_target(&json!({"url": "http://api.example.com"})).expect("plain http");
        assert_eq!(target.scheme(), "http");
        assert!(
            http::http_target(&json!({"url": "ftp://api.example.com"})).is_err(),
            "only http and https are accepted"
        );
        assert!(http::http_target(&json!({"url": "http://user:pass@api.example.com"})).is_err());
        assert!(http::http_target(&json!({"url": "http://"})).is_err());
    }

    #[test]
    fn get_reads_a_loopback_response() {
        let (port, handle) = serve(vec![
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        ]);
        let value = dispatch(
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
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
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            None,
        )
        .expect("redirect");
        handle.join().expect("server");
        assert_eq!(value["status"], 200);
        assert_eq!(value["body"], "done");
    }

    #[test]
    fn credentials_in_the_url_are_refused() {
        let (port, handle) = serve(Vec::new());
        let error = dispatch(
            "get",
            &json!({"url": format!("http://user:pass@127.0.0.1:{port}/")}),
            Duration::from_secs(1),
            &CancelToken::default(),
            &Limits::default(),
            None,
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
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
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
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/"), "timeout_ms": 100}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            None,
        )
        .expect_err("timeout");
        drop(handle);
        assert_eq!(error.class, Class::Timeout, "{}", error.detail);
    }

    #[test]
    fn head_with_a_binary_content_type_does_not_create_an_empty_blob() {
        let (_dir, paths) = paths_for_test();
        let (port, handle) = serve_bytes(vec![response_with("image/png", &[])]);
        let value = dispatch(
            "head",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            Some(&paths),
        )
        .expect("head");
        handle.join().expect("server");
        assert_eq!(value["body"], "");
        assert!(value.get("blob").is_none(), "{value}");
    }

    #[test]
    fn headers_are_sent_and_content_type_can_come_from_them() {
        let (port, receiver, handle) =
            serve_capture("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        let value = dispatch(
            "post",
            &json!({
                "url": format!("http://127.0.0.1:{port}/"),
                "body": "{}",
                "headers": {
                    "Authorization": "Bearer secret-token",
                    "X-Trace": "abc",
                    "content-type": "application/json"
                }
            }),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            None,
        )
        .expect("post with headers");
        let request = receiver.recv().expect("request");
        handle.join().expect("server");
        assert_eq!(value["status"], 200);
        let head = String::from_utf8_lossy(&request).to_ascii_lowercase();
        assert!(
            head.contains("authorization: bearer secret-token"),
            "{head}"
        );
        assert!(head.contains("x-trace: abc"), "{head}");
        assert!(head.contains("content-type: application/json"), "{head}");
    }

    #[test]
    fn get_takes_headers_too() {
        let (port, receiver, handle) =
            serve_capture("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        dispatch(
            "get",
            &json!({
                "url": format!("http://127.0.0.1:{port}/"),
                "headers": {"Accept": "application/json", "Cookie": "a=1"}
            }),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            None,
        )
        .expect("get with headers");
        let request = receiver.recv().expect("request");
        handle.join().expect("server");
        let head = String::from_utf8_lossy(&request).to_ascii_lowercase();
        assert!(head.contains("accept: application/json"), "{head}");
        assert!(head.contains("cookie: a=1"), "{head}");
    }

    #[test]
    fn a_content_type_argument_and_header_conflict() {
        let error =
            request_headers(&json!({"headers": {"content-type": "text/plain"}})).expect("headers");
        assert_eq!(error.1.as_deref(), Some("text/plain"));

        let token = CancelToken::default();
        let error = dispatch(
            "post",
            &json!({
                "url": "http://127.0.0.1:1/",
                "body": "x",
                "content_type": "text/plain",
                "headers": {"content-type": "application/json"}
            }),
            Duration::from_secs(1),
            &token,
            &Limits::default(),
            None,
            None,
        )
        .expect_err("conflict");
        assert!(error.detail.contains("只能给一个"), "{}", error.detail);
    }

    #[test]
    fn unsafe_headers_are_rejected_before_the_request() {
        for headers in [
            json!({"host": "evil.example"}),
            json!({"Content-Length": "3"}),
            json!({"Connection": "keep-alive"}),
            json!({"X-Test": "a\r\nInjected: 1"}),
            json!({"X-Test": 1}),
            json!({"bad name": "x"}),
            json!("not an object"),
        ] {
            let error = dispatch(
                "get",
                &json!({"url": "http://127.0.0.1:1/", "headers": headers}),
                Duration::from_secs(1),
                &CancelToken::default(),
                &Limits::default(),
                None,
                None,
            )
            .expect_err("unsafe headers");
            assert!(
                error.detail.contains("header")
                    || error.detail.contains("headers")
                    || error.detail.contains("managed"),
                "{}",
                error.detail
            );
        }
    }

    #[test]
    fn post_sends_a_body() {
        let (port, handle) = serve(vec![
            "HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
        ]);
        let value = dispatch(
            "post",
            &json!({"url": format!("http://127.0.0.1:{port}/"), "body": "hello"}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            None,
        )
        .expect("post");
        handle.join().expect("server");
        assert_eq!(value["status"], 201);
    }

    fn paths_for_test() -> (crate::platform::test_support::TempDir, Paths) {
        let dir = crate::platform::test_support::TempDir::new();
        let paths = Paths::under(&dir.0);
        (dir, paths)
    }

    fn response_with(content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            content_type,
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(body);
        response
    }

    #[test]
    fn a_binary_response_is_stored_as_a_blob() {
        let (_dir, paths) = paths_for_test();
        let png = vec![0x89, b'P', b'N', b'G', 13, 10, 26, 10];
        let (port, handle) = serve_bytes(vec![response_with("image/png", &png)]);
        let value = dispatch(
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            Some(&paths),
        )
        .expect("blob response");
        handle.join().expect("server");
        assert_eq!(value["body"], "");
        assert_eq!(value["content_type"], "image/png");
        let id = value["blob"]["$blob"].as_str().expect("blob id");
        assert_eq!(storage::read(&paths, id).expect("stored"), png);
    }

    #[test]
    fn a_non_utf8_body_without_a_type_is_a_blob() {
        let (_dir, paths) = paths_for_test();
        let bytes = vec![0xff, 0x00, 0xfe];
        let (port, handle) = serve_bytes(vec![response_with("", &bytes)]);
        let value = dispatch(
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            Some(&paths),
        )
        .expect("blob response");
        handle.join().expect("server");
        assert_eq!(value["body"], "");
        assert!(value["blob"]["$blob"].is_string(), "{value}");
    }

    #[test]
    fn a_non_utf8_text_response_is_a_blob() {
        let (_dir, paths) = paths_for_test();
        let bytes = vec![0xff, 0xfe];
        let (port, handle) = serve_bytes(vec![response_with("text/plain", &bytes)]);
        let value = dispatch(
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/")}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            Some(&paths),
        )
        .expect("blob response");
        handle.join().expect("server");
        assert_eq!(value["body"], "");
        assert!(value["blob"]["$blob"].is_string(), "{value}");
    }

    #[test]
    fn a_truncated_binary_response_is_refused() {
        let (_dir, paths) = paths_for_test();
        let (port, handle) = serve_bytes(vec![response_with("image/png", &[1, 2, 3, 4])]);
        let error = dispatch(
            "get",
            &json!({"url": format!("http://127.0.0.1:{port}/"), "max_bytes": 3}),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            Some(&paths),
        )
        .expect_err("truncated binary");
        handle.join().expect("server");
        assert!(error.detail.contains("max_bytes"), "{}", error.detail);
    }

    #[test]
    fn post_uploads_a_blob_body() {
        let (dir, paths) = paths_for_test();
        let bytes = vec![0x89, b'P', b'N', b'G'];
        let meta = storage::put_bytes(&paths, &bytes).expect("put blob");
        let secret = dir.0.join("secret.txt");
        std::fs::write(&secret, b"secret").expect("secret");
        let (port, receiver, handle) =
            serve_capture("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        let value = dispatch(
            "post",
            &json!({
                "url": format!("http://127.0.0.1:{port}/"),
                "content_type": "image/png",
                "body_blob": {"$blob": meta.id, "path": secret.to_string_lossy(), "size": 6}
            }),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            Some(&paths),
        )
        .expect("post blob");
        let request = receiver.recv().expect("request");
        handle.join().expect("server");
        assert_eq!(value["status"], 200);
        let end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("headers");
        assert_eq!(&request[end + 4..], &bytes[..]);
        let head = String::from_utf8_lossy(&request[..end]);
        assert!(head.contains("Content-Type: image/png"), "{head}");
    }

    #[test]
    fn post_builds_a_multipart_body() {
        let (_dir, paths) = paths_for_test();
        let bytes = vec![0x89, b'P', b'N', b'G'];
        let meta = storage::put_bytes(&paths, &bytes).expect("put blob");
        let (port, receiver, handle) =
            serve_capture("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        let value = dispatch(
            "post",
            &json!({
                "url": format!("http://127.0.0.1:{port}/"),
                "multipart": {
                    "fields": {"title": "hello"},
                    "files": [{
                        "field": "image",
                        "filename": "a.png",
                        "content_type": "image/png",
                        "blob": {"$blob": meta.id}
                    }]
                }
            }),
            Duration::from_secs(5),
            &CancelToken::default(),
            &Limits::default(),
            None,
            Some(&paths),
        )
        .expect("multipart post");
        let request = receiver.recv().expect("request");
        handle.join().expect("server");
        assert_eq!(value["status"], 200);
        let end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("headers");
        let head = String::from_utf8_lossy(&request[..end]);
        assert!(
            head.to_ascii_lowercase()
                .contains("content-type: multipart/form-data; boundary="),
            "{head}"
        );
        let body = String::from_utf8_lossy(&request[end + 4..]);
        assert!(body.contains("name=\"title\""), "{body}");
        assert!(body.contains("hello"), "{body}");
        assert!(
            body.contains("name=\"image\"; filename=\"a.png\""),
            "{body}"
        );
        assert!(body.contains("Content-Type: image/png"), "{body}");
        assert!(
            request
                .windows(bytes.len())
                .any(|window| window == bytes.as_slice()),
            "file bytes are missing from the multipart body"
        );
        let boundary = head
            .split("boundary=")
            .nth(1)
            .and_then(|value| value.lines().next())
            .expect("boundary");
        assert!(body.ends_with(&format!("--{boundary}--\r\n")), "{body}");
    }
}
