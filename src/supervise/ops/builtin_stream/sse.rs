//! Builtin url.sse (#521): subscribe to text/event-stream and deliver each
//! event through the call event sink.
//!
//! The call stays unary: events are observations during the call, and the
//! result is a bounded summary. Reconnects are opt-in (reconnect), bounded by
//! the call deadline, and resume with Last-Event-ID. A server 3xx is refused:
//! stream endpoints have no redirect policy in v1.

use std::time::Duration;

use serde_json::{json, Value};

use crate::kernel::contract::{CancelToken, Event, EventKind, EventSink, Limits};
use crate::kernel::failure::Failure;

use super::http::{self, failure, Conn, Deadline, NetError, Response, Scheme};

const DEFAULT_MAX_EVENTS: usize = 1024;
const MAX_EVENTS: usize = 65_536;
const DEFAULT_RETRY_MS: u64 = 1000;
const MAX_RETRY_MS: u64 = 30_000;

pub(crate) fn dispatch(
    allow: &[String],
    arguments: &Value,
    timeout: Duration,
    cancel: &CancelToken,
    limits: &Limits,
    events: Option<&EventSink>,
) -> Result<Value, Failure> {
    let url = http::target(allow, arguments, Scheme::Https)?;
    let max_events = http::integer_arg(arguments, "max_events", DEFAULT_MAX_EVENTS, 1, MAX_EVENTS)?;
    let max_bytes = http::integer_arg(
        arguments,
        "max_bytes",
        limits.max_inline,
        1,
        limits.max_inline,
    )?;
    let reconnects = http::integer_arg(arguments, "reconnect", 0, 0, 10)?;
    let retry_argument = arguments
        .get("retry_ms")
        .map(|_| {
            http::integer_arg(
                arguments,
                "retry_ms",
                DEFAULT_RETRY_MS as usize,
                0,
                MAX_RETRY_MS as usize,
            )
        })
        .transpose()?;
    let initial_id = match arguments.get("last_event_id") {
        Some(Value::String(id)) => {
            if id.contains('\r') || id.contains('\n') {
                return Err(failure("last_event_id must not contain CR or LF"));
            }
            Some(id.clone())
        }
        Some(Value::Null) | None => None,
        Some(_) => return Err(failure("last_event_id must be a string")),
    };
    let budget = http::budget(arguments, timeout, limits);
    let deadline = Deadline::after(budget);

    let mut parser = SseParser::new(initial_id.clone(), max_bytes);
    let mut emitted = 0usize;
    let mut bytes = 0usize;
    let mut attempts = 0usize;
    let mut retry = None;
    loop {
        if cancel.is_cancelled() {
            return Err(NetError::Cancelled.into_failure());
        }
        let id = parser.last_id().map(str::to_string).or(initial_id.clone());
        let opened = open(&url, deadline, cancel, id.as_deref());
        let mut response = match opened {
            Ok(response) => response,
            Err(error) if attempts < reconnects && recoverable(&error) => {
                attempts += 1;
                progress(events, attempts, id.as_deref());
                deadline.sleep(cancel, delay(retry_argument, retry, attempts))?;
                continue;
            }
            Err(error) => return Err(error.into_failure()),
        };
        let mut buffer = [0u8; 8192];
        let mut transport: Option<String> = None;
        loop {
            let read = match response.read_body(&mut buffer, cancel) {
                Ok(0) => break,
                Ok(read) => read,
                Err(NetError::Eof) => break,
                Err(error @ (NetError::Timeout | NetError::Cancelled | NetError::Idle)) => {
                    return Err(error.into_failure())
                }
                Err(NetError::Io(detail)) => {
                    transport = Some(detail);
                    break;
                }
                Err(NetError::Protocol(detail)) => {
                    return Err(NetError::Protocol(detail).into_failure())
                }
            };
            let mut parsed = Vec::new();
            if let Err(error) = parser.push(&buffer[..read], &mut parsed) {
                return match error {
                    ParseError::TooLarge => {
                        Ok(summary(emitted, bytes, attempts, parser.last_id(), "limit"))
                    }
                    ParseError::Invalid(detail) => Err(NetError::Protocol(detail).into_failure()),
                };
            }
            for event in parsed {
                let event_bytes =
                    event.data.len() + event.event.len() + event.id.as_deref().map_or(0, str::len);
                if emitted >= max_events || bytes.saturating_add(event_bytes) > max_bytes {
                    return Ok(summary(emitted, bytes, attempts, parser.last_id(), "limit"));
                }
                emitted += 1;
                bytes = bytes.saturating_add(event_bytes);
                if let Some(sink) = events {
                    sink(Event {
                        kind: EventKind::Data,
                        data: json!({
                            "event": event.event,
                            "id": event.id,
                            "data": event.data,
                        }),
                    });
                }
            }
            if let Some(hint) = parser.retry() {
                retry = Some(hint);
            }
        }
        let id = parser.last_id().map(str::to_string).or(initial_id.clone());
        if emitted >= max_events || bytes >= max_bytes {
            return Ok(summary(emitted, bytes, attempts, parser.last_id(), "limit"));
        }
        if let Some(detail) = transport {
            if attempts < reconnects {
                attempts += 1;
                progress(events, attempts, id.as_deref());
                deadline.sleep(cancel, delay(retry_argument, retry, attempts))?;
                continue;
            }
            return Err(NetError::Io(detail).into_failure());
        }
        if attempts < reconnects {
            attempts += 1;
            progress(events, attempts, id.as_deref());
            deadline.sleep(cancel, delay(retry_argument, retry, attempts))?;
            continue;
        }
        return Ok(summary(emitted, bytes, attempts, parser.last_id(), "eof"));
    }
}

fn open(
    url: &url::Url,
    deadline: Deadline,
    cancel: &CancelToken,
    last_id: Option<&str>,
) -> Result<Response, NetError> {
    let mut conn = Conn::connect(url, deadline, cancel)?;
    let mut headers = vec![
        ("Accept", "text/event-stream".to_string()),
        ("Cache-Control", "no-cache".to_string()),
        ("Connection", "close".to_string()),
    ];
    if let Some(id) = last_id.filter(|id| !id.is_empty()) {
        headers.push(("Last-Event-ID", id.to_string()));
    }
    conn.request("GET", url, &headers, cancel)?;
    let head = conn.read_head(cancel)?;
    if head.status != 200 {
        return Err(NetError::Protocol(format!(
            "SSE endpoint returned HTTP {}",
            head.status
        )));
    }
    let content_type = head.header("content-type").unwrap_or_default();
    let media = content_type.split(';').next().unwrap_or_default().trim();
    if !media.eq_ignore_ascii_case("text/event-stream") {
        return Err(NetError::Protocol(format!(
            "SSE endpoint returned content-type {content_type:?}"
        )));
    }
    Response::new(conn, head)
}

fn recoverable(error: &NetError) -> bool {
    matches!(error, NetError::Eof | NetError::Io(_))
}

fn delay(argument: Option<usize>, hint: Option<u64>, attempt: usize) -> Duration {
    let base = argument
        .map(|ms| ms as u64)
        .or(hint)
        .unwrap_or(DEFAULT_RETRY_MS)
        .min(MAX_RETRY_MS);
    // Exponential backoff after the first reconnect, still bounded.
    let factor = 1u64 << (attempt.saturating_sub(1).min(4));
    Duration::from_millis(base.saturating_mul(factor).min(MAX_RETRY_MS))
}

fn summary(
    events: usize,
    bytes: usize,
    reconnects: usize,
    last_id: Option<&str>,
    closed: &str,
) -> Value {
    json!({
        "events": events,
        "bytes": bytes,
        "reconnects": reconnects,
        "last_event_id": last_id,
        "closed": closed,
    })
}

fn progress(events: Option<&EventSink>, attempt: usize, last_id: Option<&str>) {
    if let Some(sink) = events {
        sink(Event {
            kind: EventKind::Progress,
            data: json!({ "reconnect": attempt, "last_event_id": last_id }),
        });
    }
}

/// One dispatched SSE event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedEvent {
    pub event: String,
    pub id: Option<String>,
    pub data: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ParseError {
    TooLarge,
    Invalid(String),
}

/// Incremental SSE parser. It accepts \n and \r\n line ends, keeps an
/// incomplete line for the next chunk, and dispatches only on a blank line.
pub(crate) struct SseParser {
    line: Vec<u8>,
    data: String,
    event: String,
    last_id: Option<String>,
    retry: Option<u64>,
    max_event_bytes: usize,
}

impl SseParser {
    pub(crate) fn new(last_id: Option<String>, max_event_bytes: usize) -> SseParser {
        SseParser {
            line: Vec::new(),
            data: String::new(),
            event: String::new(),
            last_id,
            retry: None,
            max_event_bytes,
        }
    }

    pub(crate) fn last_id(&self) -> Option<&str> {
        self.last_id.as_deref()
    }

    pub(crate) fn retry(&self) -> Option<u64> {
        self.retry
    }

    pub(crate) fn push(
        &mut self,
        bytes: &[u8],
        out: &mut Vec<ParsedEvent>,
    ) -> Result<(), ParseError> {
        for byte in bytes {
            if *byte == b'\n' {
                let line = std::mem::take(&mut self.line);
                self.line(&line, out)?;
            } else {
                self.line.push(*byte);
                if self.line.len() > self.max_event_bytes.saturating_add(16) {
                    return Err(ParseError::TooLarge);
                }
            }
        }
        Ok(())
    }

    fn line(&mut self, bytes: &[u8], out: &mut Vec<ParsedEvent>) -> Result<(), ParseError> {
        let line = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        let line = std::str::from_utf8(line)
            .map_err(|_| ParseError::Invalid("SSE line is not UTF-8".into()))?;
        if line.is_empty() {
            if self.data.is_empty() {
                self.event.clear();
                return Ok(());
            }
            if self.data.ends_with('\n') {
                self.data.pop();
            }
            out.push(ParsedEvent {
                event: if self.event.is_empty() {
                    "message".to_string()
                } else {
                    std::mem::take(&mut self.event)
                },
                id: self.last_id.clone(),
                data: std::mem::take(&mut self.data),
            });
            self.event.clear();
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(());
        }
        let (field, value) = line.split_once(':').unwrap_or((line, ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "data" => {
                if self.data.len().saturating_add(value.len()) + 1 > self.max_event_bytes {
                    return Err(ParseError::TooLarge);
                }
                self.data.push_str(value);
                self.data.push('\n');
            }
            "event" => self.event = value.to_string(),
            "id" if !value.contains('\0') => self.last_id = Some(value.to_string()),
            "retry"
                if !value.is_empty()
                    && value.len() <= 10
                    && value.bytes().all(|b| b.is_ascii_digit()) =>
            {
                self.retry = value.parse::<u64>().ok();
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
