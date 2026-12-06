//! Host-side MCP component routes (ADR-0050).
//!
//! The component itself is built in webxxxxx/plugins; these tests cover the
//! host's side of the contract when it is not installed, which is the state of
//! every development build (the preinstall table is empty without the release
//! artifact).

use super::*;

#[test]
fn the_component_routes_point_at_settings_when_nothing_is_installed() {
    let mut sandbox = Sandbox::new();
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let servers = request(&address, "GET", "/api/v1/mcp/servers", "", b"");
    assert_eq!(servers.status, 404, "{:?}", servers.body);
    let message = servers.body["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(
        message.contains("系统组件"),
        "the 404 must point at the console entry: {message:?}"
    );

    let tools = request(
        &address,
        "POST",
        "/api/v1/mcp/tools",
        "application/json",
        br#"{"server":"gh"}"#,
    );
    assert_eq!(tools.status, 404, "{:?}", tools.body);
}
