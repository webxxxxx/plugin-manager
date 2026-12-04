use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::kernel::contract::{CancelToken, EventKind, Limits};
use crate::kernel::failure::Class;
use crate::supervise::ops::builtin_stream::test_loopback as server;
use crate::supervise::ops::builtin_stream::test_loopback::{allow, capture, drain};

#[test]
fn a_text_frame_becomes_a_data_event_and_peer_close_ends_the_session() {
    let server = server::serve(1, |_index, socket, request| {
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/socket");
        assert_eq!(request.header("sec-websocket-version"), Some("13"));
        assert!(server::accept_websocket(socket, &request));
        server::write_frame(socket, 0x1, b"hello", true);
        server::write_frame(socket, 0x8, &[0x03, 0xe8], true);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/socket")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("ws");
    server.join();
    assert_eq!(value["messages"], 1);
    assert_eq!(value["bytes"], 5);
    assert_eq!(value["closed"], "peer");
    assert_eq!(value["close_code"], 1000);
    let events = drain(&receiver);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, EventKind::Data);
    assert_eq!(events[0].data["text"], "hello");
}

#[test]
fn send_messages_are_written_before_receiving() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        let (fin, opcode, first) = server::read_frame(socket).expect("first frame");
        assert!(fin);
        assert_eq!(opcode, 0x1);
        assert_eq!(first, b"a");
        let (_, opcode, second) = server::read_frame(socket).expect("second frame");
        assert_eq!(opcode, 0x1);
        assert_eq!(second, b"b");
        server::write_frame(socket, 0x1, b"ok", true);
        server::write_frame(socket, 0x8, &[0x03, 0xe8], true);
    });
    let port = server.port;
    let value = dispatch(
        &allow(port),
        &json!({
            "url": format!("ws://127.0.0.1:{port}/"),
            "send": ["a", "b"]
        }),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("ws");
    server.join();
    assert_eq!(value["sent"], 2);
    assert_eq!(value["messages"], 1);
    assert_eq!(value["closed"], "peer");
}

#[test]
fn max_bytes_stops_before_an_oversized_message() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        server::write_frame(socket, 0x1, b"abcdef", true);
    });
    let port = server.port;
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/"), "max_bytes": 3}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("ws");
    server.join();
    assert_eq!(value["messages"], 0);
    assert_eq!(value["closed"], "limit");
}

#[test]
fn max_messages_stops_the_session_with_a_close_frame() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        for index in 0..2 {
            server::write_frame(socket, 0x1, format!("m{index}").as_bytes(), true);
        }
        // The client sends Close(1000, "limit") after the second message.
        let frame = server::read_frame(socket);
        assert!(frame.is_some(), "client close frame");
        let (_, opcode, payload) = frame.expect("close");
        assert_eq!(opcode, 0x8);
        assert_eq!(&payload[..2], &[0x03, 0xe8]);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/"), "max_messages": 2}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("ws");
    server.join();
    assert_eq!(value["messages"], 2);
    assert_eq!(value["closed"], "limit");
    assert_eq!(drain(&receiver).len(), 2);
}

#[test]
fn a_ping_is_answered_with_a_pong() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        server::write_frame(socket, 0x9, b"are you there", true);
        let (_, opcode, payload) = server::read_frame(socket).expect("pong");
        assert_eq!(opcode, 0xA);
        assert_eq!(payload, b"are you there");
        server::write_frame(socket, 0x1, b"yes", true);
        server::write_frame(socket, 0x8, &[0x03, 0xe8], true);
    });
    let port = server.port;
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("ws");
    server.join();
    assert_eq!(value["messages"], 1);
}

#[test]
fn fragmented_text_is_assembled_before_delivery() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        server::write_frame(socket, 0x1, b"hel", false);
        server::write_frame(socket, 0x0, b"lo", true);
        server::write_frame(socket, 0x8, &[0x03, 0xe8], true);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("ws");
    server.join();
    assert_eq!(value["messages"], 1);
    assert_eq!(drain(&receiver)[0].data["text"], "hello");
}

#[test]
fn a_binary_frame_is_refused() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        server::write_frame(socket, 0x2, b"\x00\x01", true);
    });
    let port = server.port;
    let error = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect_err("binary");
    server.join();
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn a_reserved_close_code_is_refused() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        // 1006 is reserved and must not appear on the wire.
        server::write_frame(socket, 0x8, &[0x03, 0xee], true);
    });
    let port = server.port;
    let error = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect_err("reserved close code");
    server.join();
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn a_wrong_accept_key_is_refused() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "101 Switching Protocols",
            &[
                ("Upgrade", "websocket"),
                ("Connection", "Upgrade"),
                ("Sec-WebSocket-Accept", "not-the-right-key"),
            ],
        );
    });
    let port = server.port;
    let error = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect_err("accept");
    server.join();
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn a_silent_session_goes_idle() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        let mut byte = [0u8; 1];
        while let Ok(read) = std::io::Read::read(socket, &mut byte) {
            if read == 0 {
                break;
            }
        }
    });
    let port = server.port;
    let value = dispatch(
        &allow(port),
        &json!({
            "url": format!("ws://127.0.0.1:{port}/"),
            "idle_timeout_ms": 100
        }),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("idle");
    server.join();
    assert_eq!(value["closed"], "idle");
    assert_eq!(value["messages"], 0);
}

#[test]
fn a_silent_session_times_out() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        let mut byte = [0u8; 1];
        while let Ok(read) = std::io::Read::read(socket, &mut byte) {
            if read == 0 {
                break;
            }
        }
    });
    let port = server.port;
    let error = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/"), "timeout_ms": 100}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect_err("timeout");
    server.join();
    assert_eq!(error.class, Class::Timeout);
}

#[test]
fn cancellation_ends_the_session_quickly() {
    let server = server::serve(1, |_index, socket, request| {
        assert!(server::accept_websocket(socket, &request));
        server::write_frame(socket, 0x1, b"first", true);
        let mut byte = [0u8; 1];
        while let Ok(read) = std::io::Read::read(socket, &mut byte) {
            if read == 0 {
                break;
            }
        }
    });
    let port = server.port;
    let token = Arc::new(CancelToken::default());
    let trigger = token.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(100));
        trigger.cancel();
    });
    let started = Instant::now();
    let error = dispatch(
        &allow(port),
        &json!({"url": format!("ws://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &token,
        &Limits::default(),
        None,
    )
    .expect_err("cancelled");
    let elapsed = started.elapsed();
    server.join();
    assert_eq!(error.class, Class::Cancelled);
    assert!(elapsed < Duration::from_secs(2), "took {elapsed:?}");
}
