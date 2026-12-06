//! `POST /api/v1/call` (#645): the console's capability seam.
//!
//! These run a real daemon and go through its control channel, so the test
//! covers the route, the auth gate and the `registry.call` projection together.

use super::*;

fn call(address: &str, body: &[u8]) -> Response {
    request(address, "POST", "/api/v1/call", "application/json", body)
}

fn daemon() -> (Sandbox, String) {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    (sandbox, address)
}

#[test]
fn call_reaches_a_builtin_capability() {
    let (_sandbox, address) = daemon();
    let response = call(&address, br#"{"name":"svc.version"}"#);
    assert_eq!(response.status, 200, "{:?}", response.body);
    assert!(
        response.body["version"]
            .as_str()
            .is_some_and(|version| !version.is_empty()),
        "{:?}",
        response.body
    );
}

#[test]
fn call_rejects_a_malformed_request() {
    let (_sandbox, address) = daemon();
    for body in [
        br#"not-json"#.as_slice(),
        br#"{"arguments":{}}"#.as_slice(),
        br#"{"name":"svc.version","arguments":[1]}"#.as_slice(),
        br#"{"name":"svc"}"#.as_slice(),
        br#"{"name":".version"}"#.as_slice(),
    ] {
        let response = call(&address, body);
        assert_eq!(
            response.status,
            400,
            "{} -> {:?}",
            String::from_utf8_lossy(body),
            response.body
        );
    }
}

#[test]
fn call_rejects_an_unknown_capability() {
    let (_sandbox, address) = daemon();
    let response = call(&address, br#"{"name":"svc.no_such_capability"}"#);
    // `registry.call` reports an absent tool as -32602, the same code as a
    // shape rejection; the route keeps that typed mapping rather than reading
    // the probe text (failure categories live in error.data.kind, #151).
    assert_eq!(response.status, 400, "{:?}", response.body);
    assert_eq!(response.body["error"]["code"], "invalid");
}
