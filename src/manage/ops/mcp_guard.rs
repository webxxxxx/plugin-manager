//! The MCP loopback rule's host half (ADR-0050).
//!
//! A host-managed MCP package may not treat svcd's own MCP/HTTP face as an
//! upstream server: doing so turns a flow step into a call back into the host
//! (and with a management tool, into an operator-credentialed action). The
//! package enforces the same rule at call time; this is the save-time half, so
//! a config that would loop is refused before it is written.
//!
//! Only the `mcp` component is checked: every other package's config is
//! unrelated to this seam.

use std::net::{IpAddr, SocketAddr};

use serde_json::Value;

use crate::kernel::failure::{Problem, ProblemError};

/// The system component this rule belongs to.
pub const MCP_ID: &str = "mcp";

/// The environment variable the host puts in a core package's spawn so the
/// package can repeat the check at call time. The value is `host:port`.
pub const SELF_BIND_ENV: &str = "SVCD_SELF_BIND";

/// Addresses whose MCP face belongs to svcd itself. `svc` is the builtin
/// service, `svcd` the management namespace, `mcp` this component.
const RESERVED_SERVERS: &[&str] = &["svc", "svcd", "mcp"];

/// The listener the host considers "its own" for the save-time check: the
/// `SVCD_BIND` override, then `svcd.conf`, then the documented default.
pub fn host_bind(configured: Option<SocketAddr>) -> SocketAddr {
    std::env::var("SVCD_BIND")
        .ok()
        .and_then(|value| value.parse().ok())
        .or(configured)
        .unwrap_or_else(default_bind)
}

/// The address the CLI and the console use when they validate a save. A daemon
/// child may already carry `SVCD_SELF_BIND`; prefer it, then fall back to the
/// daemon's own resolution.
pub fn effective_bind(configured: Option<SocketAddr>) -> SocketAddr {
    std::env::var(SELF_BIND_ENV)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| host_bind(configured))
}

fn default_bind() -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], 8787))
}

/// Refuse a config whose `servers[].url` points at svcd's own face.
///
/// The document is only inspected when it parses as JSON; malformed JSON and
/// missing `servers` are the package's `configCheck` business, not this rule.
pub fn validate(id: &str, text: &[u8], bind: SocketAddr) -> Result<(), ProblemError> {
    if id != MCP_ID {
        return Ok(());
    }
    let Ok(value) = serde_json::from_slice::<Value>(text) else {
        return Ok(());
    };
    let Some(servers) = value.get("servers") else {
        return Ok(());
    };
    let mut issues = Vec::new();
    match servers {
        Value::Array(items) => {
            for item in items {
                check_server(
                    item.get("name").and_then(Value::as_str),
                    item.get("url").and_then(Value::as_str),
                    bind,
                    &mut issues,
                );
            }
        }
        Value::Object(map) => {
            for (name, item) in map {
                check_server(
                    Some(name),
                    item.get("url").and_then(Value::as_str),
                    bind,
                    &mut issues,
                );
            }
        }
        _ => {}
    }
    if issues.is_empty() {
        Ok(())
    } else {
        Err(Problem::Invalid.error(issues.join("；")))
    }
}

fn check_server(name: Option<&str>, url: Option<&str>, bind: SocketAddr, issues: &mut Vec<String>) {
    if let Some(name) = name {
        if RESERVED_SERVERS.contains(&name) {
            issues.push(format!("server 名 {} 是宿主保留 id，换一个名字", name));
        }
    }
    let Some(url) = url else {
        return;
    };
    let Some(target) = parse_http_url(url) else {
        return;
    };
    if target.port != bind.port() || !is_local_target(&target.host, bind) {
        return;
    }
    if has_face_prefix(&target.path) {
        issues.push(format!(
            "server {} 指向 svcd 自己的 MCP/HTTP 面（{}），会形成回环",
            name.unwrap_or("?"),
            url
        ));
    }
}

struct Target {
    host: String,
    port: u16,
    path: String,
}

/// Parse the `scheme://host[:port]/path` shape without pulling a URL crate
/// into builds that do not carry the flow feature. Userinfo, fragments and
/// query strings never decide the loopback question.
fn parse_http_url(raw: &str) -> Option<Target> {
    let (scheme, rest) = raw.split_once("://")?;
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "http" => 80,
        "https" => 443,
        _ => return None,
    };
    let rest = rest.split('#').next().unwrap_or(rest);
    let (authority, path) = match rest.find('/') {
        Some(index) => (&rest[..index], rest[index..].to_string()),
        None => (rest, "/".to_string()),
    };
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let (host, after) = stripped.split_once(']')?;
        let port = after
            .strip_prefix(':')
            .and_then(|port| port.parse().ok())
            .unwrap_or(default_port);
        (host.to_string(), port)
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) if port.chars().all(|c| c.is_ascii_digit()) => {
                (host.to_string(), port.parse().ok()?)
            }
            _ => (authority.to_string(), default_port),
        }
    };
    Some(Target { host, port, path })
}

fn is_local_target(host: &str, bind: SocketAddr) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let Ok(address) = host.parse::<IpAddr>() else {
        return false;
    };
    address.is_loopback() || address.is_unspecified() || address == bind.ip()
}

fn has_face_prefix(path: &str) -> bool {
    let path = path.split('?').next().unwrap_or(path);
    let path = path.trim_end_matches('/');
    path == "/api/v1"
        || path.starts_with("/api/v1/")
        || path == "/plugin-ui"
        || path.starts_with("/plugin-ui/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn bind() -> SocketAddr {
        "127.0.0.1:8787".parse().expect("bind")
    }

    fn config(servers: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({ "servers": servers })).expect("config")
    }

    #[test]
    fn a_server_pointing_at_the_host_face_is_refused() {
        let error = validate(
            MCP_ID,
            &config(json!([{
                "name": "self",
                "url": "http://127.0.0.1:8787/api/v1"
            }])),
            bind(),
        )
        .expect_err("loopback");
        assert!(error.detail().contains("回环"), "{error}");
    }

    #[test]
    fn an_external_server_on_the_same_port_is_fine() {
        validate(
            MCP_ID,
            &config(json!([{
                "name": "remote",
                "url": "https://mcp.example.com:8787/api/v1"
            }])),
            bind(),
        )
        .expect("external");
    }

    #[test]
    fn the_plugin_ui_prefix_and_localhost_are_covered() {
        for url in [
            "http://localhost:8787/plugin-ui/plugin-store/",
            "http://[::1]:8787/api/v1/services",
            "http://127.0.0.1:8787/plugin-ui",
        ] {
            let error = validate(
                MCP_ID,
                &config(json!([{ "name": "x", "url": url }])),
                bind(),
            )
            .expect_err(url);
            assert!(error.detail().contains("回环"), "{url}: {error}");
        }
    }

    #[test]
    fn a_reserved_server_name_is_refused_even_with_a_remote_url() {
        let error = validate(
            MCP_ID,
            &config(json!([{ "name": "svc", "url": "https://mcp.example.com/" }])),
            bind(),
        )
        .expect_err("reserved");
        assert!(error.detail().contains("保留"), "{error}");
    }

    #[test]
    fn the_map_shape_is_checked_too() {
        let error = validate(
            MCP_ID,
            &config(json!({ "self": { "url": "http://127.0.0.1:8787/api/v1" } })),
            bind(),
        )
        .expect_err("map loopback");
        assert!(error.detail().contains("回环"), "{error}");
    }

    #[test]
    fn other_packages_are_not_checked() {
        validate(
            "sqlite",
            &config(json!([{ "name": "x", "url": "http://127.0.0.1:8787/api/v1" }])),
            bind(),
        )
        .expect("not mcp");
    }
}
