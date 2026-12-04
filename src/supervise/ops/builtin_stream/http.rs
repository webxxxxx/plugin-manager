//! Streaming HTTP/1.1 client shared by the builtin url streams (#521).
//!
//! The non-streaming path uses ureq; a stream needs the connection to stay open
//! while events arrive, so this module owns a blocking socket (optionally TLS),
//! the request head, and HTTP body framing. It is deliberately small: only the
//! shapes url.sse and url.ws need (no redirects, no proxy, no compression).
//!
//! TLS is rustls with the same ring provider and webpki-roots bundle ureq uses.
//! The socket carries 100 ms read/write timeouts so cancellation and the call
//! deadline are observed while a quiet stream waits for the next byte.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use serde_json::Value;
use url::{Host, Url};

use crate::kernel::contract::{CancelToken, Limits};
use crate::kernel::failure::{Class, Failure, Retry};

#[cfg(test)]
pub(crate) use super::tls::trust_for_test;

const POLL: Duration = Duration::from_millis(100);
const MAX_HEAD: usize = 16 * 1024;
const MAX_HEADERS: usize = 128;
const MAX_LINE: usize = 8 * 1024;

/// Why a streaming read stopped. The SSE path can recover from Eof and Io
/// by reconnecting; the other variants end the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NetError {
    Eof,
    Idle,
    Timeout,
    Cancelled,
    TooLarge,
    Io(String),
    Protocol(String),
}

impl NetError {
    pub(crate) fn into_failure(self) -> Failure {
        match self {
            NetError::Eof => Failure::new(
                Class::ImplementationError,
                Retry::Never,
                "url stream closed unexpectedly",
            ),
            NetError::Idle => Failure::new(
                Class::Timeout,
                Retry::Never,
                "url stream was idle for too long",
            ),
            NetError::Timeout => Failure::new(
                Class::Timeout,
                Retry::Never,
                "url stream exceeded its budget",
            ),
            NetError::Cancelled => {
                Failure::new(Class::Cancelled, Retry::Never, "url stream was cancelled")
            }
            NetError::TooLarge => Failure::new(
                Class::ImplementationError,
                Retry::Never,
                "url stream frame is larger than the configured cap",
            ),
            NetError::Io(detail) => Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("url stream failed: {detail}"),
            ),
            NetError::Protocol(detail) => Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("url stream protocol error: {detail}"),
            ),
        }
    }
}

impl std::fmt::Display for NetError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            NetError::Eof => write!(formatter, "connection closed"),
            NetError::Idle => write!(formatter, "stream idle"),
            NetError::Timeout => write!(formatter, "stream timed out"),
            NetError::Cancelled => write!(formatter, "stream cancelled"),
            NetError::TooLarge => write!(formatter, "stream frame too large"),
            NetError::Io(detail) => write!(formatter, "I/O error: {detail}"),
            NetError::Protocol(detail) => write!(formatter, "protocol error: {detail}"),
        }
    }
}

impl From<NetError> for Failure {
    fn from(error: NetError) -> Failure {
        error.into_failure()
    }
}

/// The call deadline. Reconnect attempts share it with the first connection.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deadline {
    end: Instant,
}

impl Deadline {
    pub(crate) fn after(budget: Duration) -> Deadline {
        Deadline {
            end: Instant::now() + budget,
        }
    }

    pub(crate) fn remaining(self) -> Duration {
        self.end.saturating_duration_since(Instant::now())
    }

    pub(crate) fn expired(self) -> bool {
        Instant::now() >= self.end
    }

    /// Sleep between reconnect attempts, bounded by the call deadline. The
    /// sleep is cut into POLL slices so cancellation is observed.
    pub(crate) fn sleep(self, cancel: &CancelToken, delay: Duration) -> Result<(), NetError> {
        let until = Instant::now() + delay.min(self.remaining());
        loop {
            if cancel.is_cancelled() {
                return Err(NetError::Cancelled);
            }
            if self.expired() {
                return Err(NetError::Timeout);
            }
            let now = Instant::now();
            if now >= until {
                return Ok(());
            }
            std::thread::sleep((until - now).min(POLL));
        }
    }
}

/// The URL schemes a stream capability accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scheme {
    Https,
    WebSocket,
}

/// Parse and policy-check a stream target. There is no host allowlist; the
/// scheme and the credential rule are the whole policy. Loopback may stay
/// plaintext: those bytes never leave the host, and svcd's own plugin UI
/// (`/plugin-ui/{id}/{token}/events|ws`) is plain HTTP/WS.
pub(crate) fn target(arguments: &Value, scheme: Scheme) -> Result<Url, Failure> {
    let raw = arguments
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| failure("url must be a string"))?;
    let url = Url::parse(raw).map_err(|error| failure(format!("invalid url: {error}")))?;
    check_url(&url, scheme)?;
    Ok(url)
}

/// 非流式 HTTP 的目标校验（#546）：`url.get` / `head` / `post` / `put` 同时接受
/// 明文 `http` 与 `https`。流式能力仍走 [`target`]，非 loopback 只收 `https` / `wss`。
pub(crate) fn http_target(arguments: &Value) -> Result<Url, Failure> {
    let raw = arguments
        .get("url")
        .and_then(Value::as_str)
        .ok_or_else(|| failure("url must be a string"))?;
    let url = Url::parse(raw).map_err(|error| failure(format!("invalid url: {error}")))?;
    check_http_url(&url)?;
    Ok(url)
}

/// 非流式目标的逐跳校验：scheme 只允许 `http` / `https`，仍然拒绝凭据与空 host。
/// 重定向的每一跳也调用它。
pub(crate) fn check_http_url(url: &Url) -> Result<(), Failure> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(failure("url must be http or https"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(failure("url must not carry credentials"));
    }
    if url.host_str().is_none() {
        return Err(failure("url has no host"));
    }
    Ok(())
}

/// 流式目标（`url.sse` / `url.ws`）的逐 URL 校验：scheme 与凭据。非 loopback
/// 只收 `https` / `wss`，loopback 允许明文。
pub(crate) fn check_url(url: &Url, scheme: Scheme) -> Result<(), Failure> {
    let (secure, insecure, label) = match scheme {
        Scheme::Https => ("https", "http", "https"),
        Scheme::WebSocket => ("wss", "ws", "wss"),
    };
    let loopback_plain = url.scheme() == insecure && is_loopback(url);
    if url.scheme() != secure && !loopback_plain {
        return Err(failure(format!("url must be {label}")));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(failure("url must not carry credentials"));
    }
    if url.host_str().is_none() {
        return Err(failure("url has no host"));
    }
    Ok(())
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        Some(Host::Domain("localhost")) => true,
        _ => false,
    }
}

/// The invocation's effective deadline: the caller's timeout_ms, the
/// capability timeout, and the contract ceiling, whichever is smallest.
pub(crate) fn budget(arguments: &Value, timeout: Duration, limits: &Limits) -> Duration {
    let requested = arguments
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(Duration::from_millis)
        .unwrap_or(limits.default_timeout);
    requested
        .min(limits.max_timeout)
        .min(timeout)
        .max(Duration::from_millis(1))
}

enum Inner {
    Plain(TcpStream),
    Tls(Box<rustls::StreamOwned<rustls::ClientConnection, TcpStream>>),
}

impl Read for Inner {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Inner::Plain(socket) => socket.read(buf),
            Inner::Tls(stream) => stream.read(buf),
        }
    }
}

impl Write for Inner {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            Inner::Plain(socket) => socket.write(buf),
            Inner::Tls(stream) => stream.write(buf),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self {
            Inner::Plain(socket) => socket.flush(),
            Inner::Tls(stream) => stream.flush(),
        }
    }
}

/// One open connection: the socket, bytes already read past the head, and the
/// call deadline. set_idle adds the WebSocket idle bound on top.
pub(crate) struct Conn {
    inner: Inner,
    buf: Vec<u8>,
    pos: usize,
    deadline: Deadline,
    idle: Option<Instant>,
}

impl Conn {
    pub(crate) fn connect(
        url: &Url,
        deadline: Deadline,
        cancel: &CancelToken,
    ) -> Result<Conn, NetError> {
        let host = url
            .host_str()
            .ok_or_else(|| NetError::Protocol("url has no host".into()))?;
        let port = url
            .port_or_known_default()
            .ok_or_else(|| NetError::Protocol("url has no port".into()))?;
        let socket = open_socket(host, port, deadline, cancel)?;
        let secure = matches!(url.scheme(), "https" | "wss");
        let inner = if secure {
            let tls = super::tls::handshake(url, socket, deadline, cancel)?;
            Inner::Tls(Box::new(tls))
        } else {
            Inner::Plain(socket)
        };
        Ok(Conn {
            inner,
            buf: Vec::new(),
            pos: 0,
            deadline,
            idle: None,
        })
    }

    pub(crate) fn set_idle(&mut self, idle: Option<Instant>) {
        self.idle = idle;
    }

    fn check(&self, cancel: &CancelToken) -> Result<(), NetError> {
        if cancel.is_cancelled() {
            return Err(NetError::Cancelled);
        }
        if let Some(idle) = self.idle {
            if Instant::now() >= idle {
                return Err(NetError::Idle);
            }
        }
        if self.deadline.expired() {
            return Err(NetError::Timeout);
        }
        Ok(())
    }

    /// Read more bytes, keeping any unconsumed tail: read_line and read_head
    /// have already scanned the buffer and cannot make progress on it.
    fn read_more(&mut self, cancel: &CancelToken) -> Result<usize, NetError> {
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let mut chunk = [0u8; 8192];
        loop {
            self.check(cancel)?;
            match self.inner.read(&mut chunk) {
                Ok(0) => return Err(NetError::Eof),
                Ok(read) => {
                    self.buf.extend_from_slice(&chunk[..read]);
                    return Ok(read);
                }
                Err(error) if retryable(&error) => continue,
                Err(error) => return Err(NetError::Io(error.to_string())),
            }
        }
    }

    pub(crate) fn read_some(
        &mut self,
        out: &mut [u8],
        cancel: &CancelToken,
    ) -> Result<usize, NetError> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.pos >= self.buf.len() {
            self.read_more(cancel)?;
        }
        let available = self.buf.len() - self.pos;
        let take = available.min(out.len());
        out[..take].copy_from_slice(&self.buf[self.pos..self.pos + take]);
        self.pos += take;
        Ok(take)
    }

    pub(crate) fn read_exact(
        &mut self,
        out: &mut [u8],
        cancel: &CancelToken,
    ) -> Result<(), NetError> {
        let mut filled = 0;
        while filled < out.len() {
            let read = self.read_some(&mut out[filled..], cancel)?;
            if read == 0 {
                return Err(NetError::Eof);
            }
            filled += read;
        }
        Ok(())
    }

    fn read_line(&mut self, cancel: &CancelToken, max: usize) -> Result<Vec<u8>, NetError> {
        loop {
            if let Some(offset) = self.buf[self.pos..].iter().position(|byte| *byte == b'\n') {
                let end = self.pos + offset + 1;
                if end - self.pos > max {
                    return Err(NetError::Protocol("line is too long".into()));
                }
                let line = self.buf[self.pos..end].to_vec();
                self.pos = end;
                return Ok(line);
            }
            if self.buf.len() - self.pos > max {
                return Err(NetError::Protocol("line is too long".into()));
            }
            self.read_more(cancel)?;
        }
    }

    pub(crate) fn write_all(
        &mut self,
        mut bytes: &[u8],
        cancel: &CancelToken,
    ) -> Result<(), NetError> {
        while !bytes.is_empty() {
            self.check(cancel)?;
            match self.inner.write(bytes) {
                Ok(0) => return Err(NetError::Io("short write".into())),
                Ok(written) => bytes = &bytes[written..],
                Err(error) if retryable(&error) => continue,
                Err(error) => return Err(NetError::Io(error.to_string())),
            }
        }
        self.inner
            .flush()
            .map_err(|error| NetError::Io(error.to_string()))
    }

    /// Send one request head. The headers are already validated by the caller.
    pub(crate) fn request(
        &mut self,
        method: &str,
        url: &Url,
        headers: &[(&str, String)],
        cancel: &CancelToken,
    ) -> Result<(), NetError> {
        let mut path = url[url::Position::BeforePath..url::Position::AfterQuery].to_string();
        if path.is_empty() {
            path.push('/');
        } else if !path.starts_with('/') {
            // A query-only URL has an empty path; origin-form needs the slash.
            path.insert(0, '/');
        }
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nUser-Agent: svcd/{}\r\nAccept-Encoding: identity\r\n",
            authority(url),
            env!("CARGO_PKG_VERSION")
        );
        for (name, value) in headers {
            head.push_str(name);
            head.push_str(": ");
            head.push_str(value);
            head.push_str("\r\n");
        }
        head.push_str("\r\n");
        self.write_all(head.as_bytes(), cancel)
    }

    pub(crate) fn read_head(&mut self, cancel: &CancelToken) -> Result<Head, NetError> {
        loop {
            if let Some(offset) = find(&self.buf[self.pos..], b"\r\n\r\n") {
                let end = self.pos + offset + 4;
                if end - self.pos > MAX_HEAD {
                    return Err(NetError::Protocol("response head is too large".into()));
                }
                let raw = self.buf[self.pos..end].to_vec();
                self.pos = end;
                return parse_head(&raw);
            }
            if self.buf.len() - self.pos > MAX_HEAD {
                return Err(NetError::Protocol("response head is too large".into()));
            }
            self.read_more(cancel)?;
        }
    }
}

/// A parsed response head.
#[derive(Debug, Clone)]
pub(crate) struct Head {
    pub status: u16,
    pub headers: Vec<(String, String)>,
}

impl Head {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    pub(crate) fn has_token(&self, name: &str, token: &str) -> bool {
        self.header(name).is_some_and(|value| {
            value
                .split(',')
                .any(|part| part.trim().eq_ignore_ascii_case(token))
        })
    }
}

/// A response whose body is decoded from chunked/content-length framing.
pub(crate) struct Response {
    conn: Conn,
    mode: BodyMode,
    left: u64,
    done: bool,
}

enum BodyMode {
    UntilClose,
    Length,
    Chunked,
}

impl Response {
    pub(crate) fn new(conn: Conn, head: Head) -> Result<Response, NetError> {
        if let Some(encoding) = head.header("content-encoding") {
            if !encoding.eq_ignore_ascii_case("identity") && !encoding.is_empty() {
                return Err(NetError::Protocol(format!(
                    "unsupported content-encoding {encoding}"
                )));
            }
        }
        let (mode, left) = if head.has_token("transfer-encoding", "chunked") {
            (BodyMode::Chunked, 0)
        } else if let Some(length) = head.header("content-length") {
            let left = length
                .parse::<u64>()
                .map_err(|_| NetError::Protocol("invalid content-length".into()))?;
            (BodyMode::Length, left)
        } else {
            (BodyMode::UntilClose, 0)
        };
        Ok(Response {
            conn,
            mode,
            left,
            done: false,
        })
    }

    /// Read decoded body bytes; Ok(0) means the body ended normally.
    pub(crate) fn read_body(
        &mut self,
        out: &mut [u8],
        cancel: &CancelToken,
    ) -> Result<usize, NetError> {
        if out.is_empty() || self.done {
            return Ok(0);
        }
        match self.mode {
            BodyMode::UntilClose => self.conn.read_some(out, cancel),
            BodyMode::Length => {
                if self.left == 0 {
                    self.done = true;
                    return Ok(0);
                }
                let take = out.len().min(self.left as usize);
                let read = self.conn.read_some(&mut out[..take], cancel)?;
                if read == 0 {
                    return Err(NetError::Eof);
                }
                self.left -= read as u64;
                Ok(read)
            }
            BodyMode::Chunked => self.read_chunked(out, cancel),
        }
    }

    fn read_chunked(&mut self, out: &mut [u8], cancel: &CancelToken) -> Result<usize, NetError> {
        loop {
            if self.left > 0 {
                let take = out.len().min(self.left as usize);
                let read = self.conn.read_some(&mut out[..take], cancel)?;
                if read == 0 {
                    return Err(NetError::Eof);
                }
                self.left -= read as u64;
                if self.left == 0 {
                    let mut crlf = [0u8; 2];
                    self.conn.read_exact(&mut crlf, cancel)?;
                    if &crlf != b"\r\n" {
                        return Err(NetError::Protocol("chunk is not followed by CRLF".into()));
                    }
                }
                return Ok(read);
            }
            let line = self.conn.read_line(cancel, MAX_LINE)?;
            let line = trim_line(&line);
            if line.is_empty() {
                continue;
            }
            let size = line
                .split(|byte| *byte == b';')
                .next()
                .and_then(|value| std::str::from_utf8(value).ok())
                .and_then(|value| usize::from_str_radix(value.trim(), 16).ok())
                .ok_or_else(|| NetError::Protocol("invalid chunk size".into()))?;
            if size == 0 {
                loop {
                    let trailer = self.conn.read_line(cancel, MAX_LINE)?;
                    if trim_line(&trailer).is_empty() {
                        self.done = true;
                        return Ok(0);
                    }
                }
            }
            self.left = size as u64;
        }
    }
}

fn parse_head(raw: &[u8]) -> Result<Head, NetError> {
    let text = std::str::from_utf8(raw)
        .map_err(|_| NetError::Protocol("response head is not UTF-8".into()))?;
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .ok_or_else(|| NetError::Protocol("empty response".into()))?;
    let mut parts = status.splitn(3, ' ');
    let version = parts.next().unwrap_or_default();
    if version != "HTTP/1.1" && version != "HTTP/1.0" {
        return Err(NetError::Protocol(format!("bad status line {status:?}")));
    }
    let status = parts
        .next()
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| NetError::Protocol(format!("bad status line {status:?}")))?;
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| NetError::Protocol("header is missing a colon".into()))?;
        if headers.len() >= MAX_HEADERS {
            return Err(NetError::Protocol("too many response headers".into()));
        }
        headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
    }
    Ok(Head { status, headers })
}

fn open_socket(
    host: &str,
    port: u16,
    deadline: Deadline,
    cancel: &CancelToken,
) -> Result<TcpStream, NetError> {
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|error| NetError::Io(format!("cannot resolve {host}: {error}")))?
        .collect();
    if addresses.is_empty() {
        return Err(NetError::Io(format!("{host} resolved to no address")));
    }
    let mut last = None;
    for address in addresses {
        if cancel.is_cancelled() {
            return Err(NetError::Cancelled);
        }
        if deadline.expired() {
            return Err(NetError::Timeout);
        }
        let wait = deadline.remaining().min(Duration::from_secs(10));
        match TcpStream::connect_timeout(&address, wait) {
            Ok(socket) => {
                socket
                    .set_nodelay(true)
                    .map_err(|error| NetError::Io(error.to_string()))?;
                socket
                    .set_read_timeout(Some(POLL))
                    .and_then(|()| socket.set_write_timeout(Some(POLL)))
                    .map_err(|error| NetError::Io(error.to_string()))?;
                return Ok(socket);
            }
            Err(error) => last = Some(error.to_string()),
        }
    }
    Err(NetError::Io(
        last.unwrap_or_else(|| "cannot connect".into()),
    ))
}

fn authority(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    let host = if host.contains(':') {
        format!("[{host}]")
    } else {
        host.to_string()
    };
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    }
}

pub(crate) fn retryable(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
    )
}

fn trim_line(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

pub(crate) fn failure(detail: impl Into<String>) -> Failure {
    Failure::new(Class::ImplementationError, Retry::Never, detail.into())
}

/// Bounded integer argument; absent means the default.
#[cfg(test)]
mod tests;

pub(crate) fn integer_arg(
    arguments: &Value,
    name: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, Failure> {
    let Some(value) = arguments.get(name) else {
        return Ok(default);
    };
    let value = value
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| failure(format!("{name} must be an integer")))?;
    if value < min || value > max {
        return Err(failure(format!("{name} must be between {min} and {max}")));
    }
    Ok(value)
}
