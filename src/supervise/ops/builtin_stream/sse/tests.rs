use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::kernel::contract::{CancelToken, Limits};
use crate::kernel::failure::Class;
use crate::supervise::ops::builtin_stream::test_loopback as server;
use crate::supervise::ops::builtin_stream::test_loopback::{allow, capture, drain};

#[test]
fn chunked_events_keep_their_name_id_and_multiline_data() {
    let server = server::serve(1, |_index, socket, request| {
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/events");
        assert_eq!(request.header("accept"), Some("text/event-stream"));
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        server::write_chunk(socket, b"event: greeting\r\nid: 7\r\ndata: hello\r\n\r\n");
        server::write_chunk(socket, b"data: one\ndata: two\n\n");
        server::end_chunks(socket);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/events")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("sse");
    server.join();
    assert_eq!(value["events"], 2);
    assert_eq!(value["closed"], "eof");
    assert_eq!(value["last_event_id"], "7");
    let events = drain(&receiver);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].data["event"], "greeting");
    assert_eq!(events[0].data["id"], "7");
    assert_eq!(events[0].data["data"], "hello");
    assert_eq!(events[1].data["event"], "message");
    assert_eq!(events[1].data["id"], "7");
    assert_eq!(events[1].data["data"], "one\ntwo");
}

#[test]
fn a_query_only_url_uses_an_origin_form_path() {
    let server = server::serve(1, |_index, socket, request| {
        assert_eq!(request.path, "/?x=1");
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Content-Length", "0"),
            ],
        );
    });
    let port = server.port;
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}?x=1")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("sse");
    server.join();
    assert_eq!(value["events"], 0);
    assert_eq!(value["closed"], "eof");
}

#[test]
fn a_chunk_header_split_across_reads_does_not_spin() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        // A chunk size line, the chunk, and the last chunk arrive as separate
        // writes; a reader that only looks at its buffer would spin on "a".
        for piece in [
            &b"a"[..],
            b"\r\n",
            b"data: hi\n\n",
            b"\r\n",
            b"0\r\n",
            b"\r\n",
        ] {
            std::io::Write::write_all(socket, piece).expect("piece");
            std::io::Write::flush(socket).expect("flush");
            std::thread::sleep(Duration::from_millis(10));
        }
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("sse");
    server.join();
    assert_eq!(value["events"], 1);
    assert_eq!(value["closed"], "eof");
    assert_eq!(drain(&receiver)[0].data["data"], "hi");
}

#[test]
fn a_content_length_body_is_read_to_eof() {
    let body = b"data: single\n\n";
    let server = server::serve(1, move |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Content-Length", "14"),
            ],
        );
        std::io::Write::write_all(socket, body).expect("body");
    });
    let port = server.port;
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("sse");
    server.join();
    assert_eq!(value["events"], 1);
    assert_eq!(value["closed"], "eof");
}

#[test]
fn max_events_stops_the_stream_with_a_limit_summary() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        let mut body = Vec::new();
        for index in 0..5 {
            body.extend_from_slice(&server::chunk_bytes(
                format!("data: {index}\n\n").as_bytes(),
            ));
        }
        std::io::Write::write_all(socket, &body).expect("all chunks");
        server::wait_for_close(socket);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/"), "max_events": 2}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("sse");
    server.join();
    assert_eq!(value["events"], 2);
    assert_eq!(value["closed"], "limit");
    assert_eq!(drain(&receiver).len(), 2);
}

#[test]
fn max_bytes_stops_before_an_oversized_event() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        std::io::Write::write_all(socket, &server::chunk_bytes(b"data: 0123456789\n\n"))
            .expect("chunk");
        server::wait_for_close(socket);
    });
    let port = server.port;
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/"), "max_bytes": 5}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("sse");
    server.join();
    assert_eq!(value["events"], 0);
    assert_eq!(value["closed"], "limit");
}

#[test]
fn cancellation_ends_the_call_quickly() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        server::write_chunk(socket, b"data: first\n\n");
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
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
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

#[test]
fn a_silent_stream_times_out() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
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
        &json!({"url": format!("http://127.0.0.1:{port}/"), "timeout_ms": 100}),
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
fn reconnect_resumes_with_the_last_event_id() {
    let server = server::serve(2, |index, socket, request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        match index {
            0 => {
                assert_eq!(request.header("last-event-id"), None);
                server::write_chunk(socket, b"id: 1\ndata: first\n\n");
            }
            _ => {
                assert_eq!(request.header("last-event-id"), Some("1"));
                server::write_chunk(socket, b"id: 2\ndata: second\n\n");
            }
        }
        server::end_chunks(socket);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({
            "url": format!("http://127.0.0.1:{port}/"),
            "reconnect": 1,
            "retry_ms": 10
        }),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("sse");
    server.join();
    assert_eq!(value["events"], 2);
    assert_eq!(value["reconnects"], 1);
    assert_eq!(value["last_event_id"], "2");
    assert_eq!(value["closed"], "eof");
    let events = drain(&receiver);
    assert_eq!(events.len(), 3);
    assert_eq!(events[1].kind, crate::kernel::contract::EventKind::Progress);
    assert_eq!(events[1].data["reconnect"], 1);
    assert_eq!(events[2].data["data"], "second");
}

#[test]
fn a_non_200_response_is_a_failure() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "503 Service Unavailable",
            &[("Content-Length", "0")],
        );
    });
    let port = server.port;
    let error = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect_err("status");
    server.join();
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn a_wrong_content_type_is_a_failure() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "application/json"),
                ("Content-Length", "0"),
            ],
        );
    });
    let port = server.port;
    let error = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect_err("content type");
    server.join();
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn invalid_utf8_is_replaced_without_ending_the_stream() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        server::write_chunk(socket, b"data: \xff\n\n");
        server::end_chunks(socket);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("lossy utf8");
    server.join();
    assert_eq!(value["events"], 1);
    assert_eq!(drain(&receiver)[0].data["data"], "\u{FFFD}");
}

#[test]
fn cr_only_line_endings_are_accepted() {
    let body = b"data: one\r\r";
    let length = body.len().to_string();
    let server = server::serve(1, move |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Content-Length", length.as_str()),
            ],
        );
        std::io::Write::write_all(socket, body).expect("body");
    });
    let port = server.port;
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("cr only");
    server.join();
    assert_eq!(value["events"], 1);
    assert_eq!(value["closed"], "eof");
}

#[test]
fn a_leading_bom_split_across_chunks_is_ignored() {
    let server = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        for piece in [&b"\xef"[..], b"\xbb", b"\xbfdata: hi\n\n"] {
            server::write_chunk(socket, piece);
        }
        server::end_chunks(socket);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({"url": format!("http://127.0.0.1:{port}/")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("bom");
    server.join();
    assert_eq!(value["events"], 1);
    assert_eq!(drain(&receiver)[0].data["data"], "hi");
}

#[test]
fn a_partial_event_does_not_leak_into_the_reconnect() {
    let server = server::serve(2, |index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        match index {
            0 => server::write_chunk(socket, b"id: 1\ndata: first\n"),
            _ => server::write_chunk(socket, b"id: 2\ndata: second\n\n"),
        }
        server::end_chunks(socket);
    });
    let port = server.port;
    let (sink, receiver) = capture();
    let value = dispatch(
        &allow(port),
        &json!({
            "url": format!("http://127.0.0.1:{port}/"),
            "reconnect": 1,
            "retry_ms": 10
        }),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        Some(&sink),
    )
    .expect("reconnect");
    server.join();
    assert_eq!(value["events"], 1);
    assert_eq!(value["last_event_id"], "2");
    let events = drain(&receiver);
    let data: Vec<_> = events
        .iter()
        .filter(|event| event.kind == crate::kernel::contract::EventKind::Data)
        .collect();
    assert_eq!(data.len(), 1);
    assert_eq!(data[0].data["data"], "second");
}

#[test]
fn https_loopback_uses_the_rustls_client() {
    let server = server::serve_tls(|stream, request| {
        assert_eq!(request.path, "/events");
        server::write_head(
            stream,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        server::write_chunk(stream, b"data: secure\n\n");
        server::end_chunks(stream);
    });
    http::trust_for_test(server.certificate.clone());
    let port = server.port;
    let value = dispatch(
        &[format!("localhost:{port}")],
        &json!({"url": format!("https://localhost:{port}/events")}),
        Duration::from_secs(5),
        &CancelToken::default(),
        &Limits::default(),
        None,
    )
    .expect("tls sse");
    server.join();
    assert_eq!(value["events"], 1);
    assert_eq!(value["closed"], "eof");
}
