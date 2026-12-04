//! Builtin url.ws (#521): one WebSocket session per call.
//!
//! The call is still unary: it connects, sends the messages listed in send,
//! then streams inbound text frames as data events until the peer closes, a
//! cap is reached, the session goes idle, or the call deadline expires. Binary
//! frames are refused rather than smuggled through JSON (the #510 boundary);
//! follow-up sends need a session handle, which is a later slice, not a half
//! capability.

use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{json, Value};

use crate::kernel::contract::{CancelToken, Event, EventKind, EventSink, Limits};
use crate::kernel::failure::Failure;

use super::http::{self, failure, Conn, Deadline, NetError, Scheme};

const DEFAULT_MAX_MESSAGES: usize = 256;
const MAX_MESSAGES: usize = 65_536;
const DEFAULT_IDLE_MS: usize = 0;
const MAX_IDLE_MS: usize = 300_000;
const GUID: &str = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11";

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xA;

pub(crate) fn dispatch(
    allow: &[String],
    arguments: &Value,
    timeout: Duration,
    cancel: &CancelToken,
    limits: &Limits,
    events: Option<&EventSink>,
) -> Result<Value, Failure> {
    let url = http::target(allow, arguments, Scheme::WebSocket)?;
    let max_messages = http::integer_arg(
        arguments,
        "max_messages",
        DEFAULT_MAX_MESSAGES,
        1,
        MAX_MESSAGES,
    )?;
    let max_bytes = http::integer_arg(
        arguments,
        "max_bytes",
        limits.max_inline,
        1,
        limits.max_inline,
    )?;
    let idle_ms = http::integer_arg(
        arguments,
        "idle_timeout_ms",
        DEFAULT_IDLE_MS,
        0,
        MAX_IDLE_MS,
    )?;
    let send = messages(arguments, max_bytes)?;
    let budget = http::budget(arguments, timeout, limits);
    let deadline = Deadline::after(budget);

    let mut conn = open(&url, deadline, cancel)?;
    let mut sent = 0usize;
    for message in &send {
        write_frame(&mut conn, OP_TEXT, message.as_bytes(), true, cancel)?;
        sent += 1;
    }

    let idle = if idle_ms > 0 {
        Some(Duration::from_millis(idle_ms as u64))
    } else {
        None
    };
    let mut tally = Tally::default();
    let mut fragments: Option<Vec<u8>> = None;
    reset_idle(&mut conn, idle);
    loop {
        let frame = match read_frame(&mut conn, cancel, max_bytes) {
            Ok(frame) => frame,
            Err(NetError::Idle) => {
                close(&mut conn, 1000, "idle", cancel);
                return Ok(summary(tally.messages, tally.bytes, sent, "idle", None));
            }
            Err(NetError::TooLarge) => {
                close(&mut conn, 1009, "limit", cancel);
                return Ok(summary(tally.messages, tally.bytes, sent, "limit", None));
            }
            Err(error) => return Err(error.into_failure()),
        };
        reset_idle(&mut conn, idle);
        match frame.opcode {
            OP_PING => write_frame(&mut conn, OP_PONG, &frame.payload, true, cancel)?,
            OP_PONG => {}
            OP_CLOSE => {
                let code = close_code(&frame.payload)?;
                if !frame.payload.is_empty() {
                    let _ = write_frame(&mut conn, OP_CLOSE, &frame.payload, true, cancel);
                }
                return Ok(summary(tally.messages, tally.bytes, sent, "peer", code));
            }
            OP_TEXT | OP_BINARY => {
                if frame.opcode == OP_BINARY {
                    return Err(failure(
                        "url.ws received a binary frame; binary payloads are not event data",
                    ));
                }
                if fragments.is_some() {
                    return Err(NetError::Protocol(
                        "a new message started inside a fragmented message".into(),
                    )
                    .into_failure());
                }
                if frame.fin {
                    if deliver(&frame.payload, events, max_messages, max_bytes, &mut tally)? {
                        close(&mut conn, 1000, "limit", cancel);
                        return Ok(summary(tally.messages, tally.bytes, sent, "limit", None));
                    }
                } else {
                    fragments = Some(frame.payload);
                }
            }
            OP_CONTINUATION => {
                let Some(mut buffer) = fragments.take() else {
                    return Err(NetError::Protocol(
                        "continuation frame without a first fragment".into(),
                    )
                    .into_failure());
                };
                if buffer.len().saturating_add(frame.payload.len()) > max_bytes {
                    return Err(
                        NetError::Protocol("websocket message is too large".into()).into_failure()
                    );
                }
                buffer.extend_from_slice(&frame.payload);
                if frame.fin {
                    if deliver(&buffer, events, max_messages, max_bytes, &mut tally)? {
                        close(&mut conn, 1000, "limit", cancel);
                        return Ok(summary(tally.messages, tally.bytes, sent, "limit", None));
                    }
                } else {
                    fragments = Some(buffer);
                }
            }
            _ => {
                return Err(NetError::Protocol(format!(
                    "unknown websocket opcode {}",
                    frame.opcode
                ))
                .into_failure())
            }
        }
    }
}

/// The two per-session counters travel together.
#[derive(Default)]
struct Tally {
    messages: usize,
    bytes: usize,
}

/// Deliver one complete text message. Returns the limit summary kind when the
/// cap stops the session before this message is emitted.
fn deliver(
    payload: &[u8],
    events: Option<&EventSink>,
    max_messages: usize,
    max_bytes: usize,
    tally: &mut Tally,
) -> Result<bool, Failure> {
    let text = std::str::from_utf8(payload)
        .map_err(|_| failure("url.ws received a text frame that is not UTF-8"))?;
    if tally.messages >= max_messages || tally.bytes.saturating_add(text.len()) > max_bytes {
        return Ok(true);
    }
    if let Some(sink) = events {
        sink(Event {
            kind: EventKind::Data,
            data: json!({ "text": text }),
        });
    }
    tally.messages += 1;
    tally.bytes = tally.bytes.saturating_add(text.len());
    Ok(tally.messages >= max_messages)
}

fn reset_idle(conn: &mut Conn, idle: Option<Duration>) {
    conn.set_idle(idle.map(|idle| Instant::now() + idle));
}

fn summary(
    messages: usize,
    bytes: usize,
    sent: usize,
    closed: &str,
    close_code: Option<u16>,
) -> Value {
    json!({
        "messages": messages,
        "bytes": bytes,
        "sent": sent,
        "closed": closed,
        "close_code": close_code,
    })
}

fn messages(arguments: &Value, max_bytes: usize) -> Result<Vec<String>, Failure> {
    let Some(value) = arguments.get("send") else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(failure("send must be an array of strings"));
    };
    let mut messages = Vec::with_capacity(items.len());
    let mut total = 0usize;
    for item in items {
        let Some(text) = item.as_str() else {
            return Err(failure("send must be an array of strings"));
        };
        total = total.saturating_add(text.len());
        if text.len() > max_bytes || total > max_bytes {
            return Err(failure("send is larger than max_bytes"));
        }
        messages.push(text.to_string());
    }
    Ok(messages)
}

fn open(url: &url::Url, deadline: Deadline, cancel: &CancelToken) -> Result<Conn, NetError> {
    let mut conn = Conn::connect(url, deadline, cancel)?;
    let key = nonce()?;
    let expected = accept_key(&key);
    let headers = vec![
        ("Upgrade", "websocket".to_string()),
        ("Connection", "Upgrade".to_string()),
        ("Sec-WebSocket-Key", key),
        ("Sec-WebSocket-Version", "13".to_string()),
    ];
    conn.request("GET", url, &headers, cancel)?;
    let head = conn.read_head(cancel)?;
    if head.status != 101 {
        return Err(NetError::Protocol(format!(
            "websocket handshake returned HTTP {}",
            head.status
        )));
    }
    if !head.has_token("upgrade", "websocket") {
        return Err(NetError::Protocol(
            "websocket handshake is missing Upgrade: websocket".into(),
        ));
    }
    if !head.has_token("connection", "upgrade") {
        return Err(NetError::Protocol(
            "websocket handshake is missing Connection: Upgrade".into(),
        ));
    }
    if head.header("sec-websocket-accept") != Some(expected.as_str()) {
        return Err(NetError::Protocol(
            "websocket handshake returned a wrong Sec-WebSocket-Accept".into(),
        ));
    }
    if head.header("sec-websocket-extensions").is_some() {
        return Err(NetError::Protocol(
            "websocket extensions are not supported".into(),
        ));
    }
    Ok(conn)
}

fn nonce() -> Result<String, NetError> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes).map_err(|error| NetError::Io(error.to_string()))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

fn accept_key(key: &str) -> String {
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(GUID.as_bytes());
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

struct Frame {
    fin: bool,
    opcode: u8,
    payload: Vec<u8>,
}

fn read_frame(conn: &mut Conn, cancel: &CancelToken, max_bytes: usize) -> Result<Frame, NetError> {
    let mut head = [0u8; 2];
    conn.read_exact(&mut head, cancel)?;
    let fin = head[0] & 0x80 != 0;
    let opcode = head[0] & 0x0f;
    if head[0] & 0x70 != 0 {
        return Err(NetError::Protocol("websocket RSV bits are set".into()));
    }
    let masked = head[1] & 0x80 != 0;
    if masked {
        return Err(NetError::Protocol("server frame is masked".into()));
    }
    let mut length = (head[1] & 0x7f) as u64;
    if length == 126 {
        let mut wide = [0u8; 2];
        conn.read_exact(&mut wide, cancel)?;
        length = u16::from_be_bytes(wide) as u64;
    } else if length == 127 {
        let mut wide = [0u8; 8];
        conn.read_exact(&mut wide, cancel)?;
        length = u64::from_be_bytes(wide);
        if length >> 63 != 0 {
            return Err(NetError::Protocol(
                "websocket length has the high bit".into(),
            ));
        }
    }
    if opcode >= 8 {
        if !fin {
            return Err(NetError::Protocol(
                "websocket control frame is fragmented".into(),
            ));
        }
        if length > 125 {
            return Err(NetError::Protocol(
                "websocket control frame is too long".into(),
            ));
        }
    }
    if opcode < 8 && length > max_bytes as u64 {
        return Err(NetError::TooLarge);
    }
    let mut payload = vec![0u8; length as usize];
    conn.read_exact(&mut payload, cancel)?;
    Ok(Frame {
        fin,
        opcode,
        payload,
    })
}

fn write_frame(
    conn: &mut Conn,
    opcode: u8,
    payload: &[u8],
    fin: bool,
    cancel: &CancelToken,
) -> Result<(), NetError> {
    let mut key = [0u8; 4];
    getrandom::getrandom(&mut key).map_err(|error| NetError::Io(error.to_string()))?;
    let mut frame = Vec::with_capacity(payload.len() + 14);
    frame.push(if fin { 0x80 | opcode } else { opcode });
    let length = payload.len();
    if length <= 125 {
        frame.push(0x80 | length as u8);
    } else if length <= u16::MAX as usize {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(length as u64).to_be_bytes());
    }
    frame.extend_from_slice(&key);
    for (index, byte) in payload.iter().enumerate() {
        frame.push(byte ^ key[index % 4]);
    }
    conn.write_all(&frame, cancel)
}

fn close(conn: &mut Conn, code: u16, reason: &str, cancel: &CancelToken) {
    let mut payload = Vec::with_capacity(2 + reason.len().min(123));
    payload.extend_from_slice(&code.to_be_bytes());
    let bytes = reason.as_bytes();
    payload.extend_from_slice(&bytes[..bytes.len().min(123)]);
    let _ = write_frame(conn, OP_CLOSE, &payload, true, cancel);
}

fn valid_close_code(code: u16) -> bool {
    ((1000..=1014).contains(&code) && !(1004..=1006).contains(&code))
        || (3000..=4999).contains(&code)
}

fn close_code(payload: &[u8]) -> Result<Option<u16>, Failure> {
    match payload.len() {
        0 => Ok(None),
        1 => Err(failure("websocket close frame has a one-byte payload")),
        _ => {
            let code = u16::from_be_bytes([payload[0], payload[1]]);
            if !valid_close_code(code) {
                return Err(failure(
                    "websocket close frame carries a reserved status code",
                ));
            }
            if std::str::from_utf8(&payload[2..]).is_err() {
                return Err(failure("websocket close reason is not UTF-8"));
            }
            Ok(Some(code))
        }
    }
}

#[cfg(test)]
mod tests;
