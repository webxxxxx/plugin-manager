use std::time::Duration;

use serde_json::json;
use url::Url;

use super::*;
use crate::kernel::failure::Class;

fn allow(host: &str) -> Vec<String> {
    vec![host.to_string()]
}

#[test]
fn an_empty_allowlist_is_a_missing_dependency() {
    let error = target(
        &[],
        &json!({"url": "https://api.example.com"}),
        Scheme::Https,
    )
    .expect_err("disabled");
    assert_eq!(error.class, Class::MissingDependency);
}

#[test]
fn a_stream_target_must_be_wss_outside_the_loopback_seam() {
    let error = target(
        &allow("api.example.com"),
        &json!({"url": "ws://api.example.com/socket"}),
        Scheme::WebSocket,
    )
    .expect_err("ws");
    assert_eq!(error.class, Class::ImplementationError);
    target(
        &allow("api.example.com"),
        &json!({"url": "wss://api.example.com/socket"}),
        Scheme::WebSocket,
    )
    .expect("wss");
}

#[test]
fn https_is_the_only_stream_scheme() {
    let error = target(
        &allow("api.example.com"),
        &json!({"url": "http://api.example.com"}),
        Scheme::Https,
    )
    .expect_err("http");
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn credentials_and_unknown_hosts_are_refused() {
    let error = target(
        &allow("api.example.com"),
        &json!({"url": "https://user:pass@api.example.com"}),
        Scheme::Https,
    )
    .expect_err("credentials");
    assert_eq!(error.class, Class::ImplementationError);

    let error = target(
        &allow("api.example.com"),
        &json!({"url": "https://other.example.com"}),
        Scheme::Https,
    )
    .expect_err("host");
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn the_budget_is_the_smallest_of_argument_timeout_and_ceiling() {
    let limits = Limits::default();
    assert_eq!(
        budget(
            &json!({"timeout_ms": 1000}),
            Duration::from_secs(2),
            &limits
        ),
        Duration::from_secs(1)
    );
    assert_eq!(
        budget(&json!({}), Duration::from_millis(250), &limits),
        Duration::from_millis(250)
    );
    let capped = Limits {
        max_timeout: Duration::from_millis(500),
        ..limits
    };
    assert_eq!(
        budget(
            &json!({"timeout_ms": 10_000}),
            Duration::from_secs(2),
            &capped
        ),
        Duration::from_millis(500)
    );
}

#[test]
fn a_response_head_is_parsed_case_insensitively() {
    let head =
        parse_head(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Test:  one \r\n\r\n")
            .expect("head");
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-type"), Some("text/event-stream"));
    assert_eq!(head.header("X-TEST"), Some("one"));
    assert!(parse_head(b"NOT HTTP\r\n\r\n").is_err());
}

#[test]
fn check_url_accepts_a_port_specific_allowlist_entry() {
    let url = Url::parse("https://api.example.com:8443/x").expect("url");
    check_url(&url, &allow("api.example.com:8443"), Scheme::Https).expect("port match");
    assert!(check_url(&url, &allow("api.example.com:9443"), Scheme::Https).is_err());
}
