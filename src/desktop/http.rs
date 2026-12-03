//! The one HTTP request the client itself makes.
//!
//! The shell renders the daemon-served page and lets that page call the API
//! (cookies, login, token issuance all stay in the WebView). The shortcut
//! commands are CLI-only, so they need one tiny loopback GET for the service
//! list. The minimal framing here is deliberate and covered by its own tests;
//! the daemon's HTTP model remains the server side of the contract.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

use serde::de::DeserializeOwned;

use super::base::Base;

const TIMEOUT: Duration = Duration::from_secs(2);
const MAX_BODY: u64 = 8 * 1024 * 1024;

pub(crate) fn get_json<T: DeserializeOwned>(
    base: &Base,
    path: &str,
    password: Option<&str>,
) -> Result<T, String> {
    let (status, body) = get(base, path, password)?;
    if status == 401 || status == 403 {
        return Err(
            "svcd requires authentication; set SVCD_UI_PASSWORD for `svc ui shortcut ...`".into(),
        );
    }
    if status != 200 {
        return Err(format!(
            "GET {path} answered {status}: {}",
            String::from_utf8_lossy(&body)
        ));
    }
    serde_json::from_slice(&body)
        .map_err(|error| format!("GET {path} returned invalid JSON: {error}"))
}

pub(crate) fn get(
    base: &Base,
    path: &str,
    password: Option<&str>,
) -> Result<(u16, Vec<u8>), String> {
    request(base, "GET", path, password)
}

/// POST with an empty body. Every action the desktop client asks the daemon for
/// (start a plugin, mint a UI token) takes its arguments in the path (#506).
pub(crate) fn post(
    base: &Base,
    path: &str,
    password: Option<&str>,
) -> Result<(u16, Vec<u8>), String> {
    request(base, "POST", path, password)
}

fn request(
    base: &Base,
    method: &str,
    path: &str,
    password: Option<&str>,
) -> Result<(u16, Vec<u8>), String> {
    let request_text = request_text(base, method, path, password)?;
    let mut stream = TcpStream::connect_timeout(&base.addr, TIMEOUT)
        .map_err(|error| format!("cannot connect to svcd at {}: {error}", base.addr))?;
    let _ = stream.set_read_timeout(Some(TIMEOUT));
    let _ = stream.set_write_timeout(Some(TIMEOUT));
    stream
        .write_all(request_text.as_bytes())
        .map_err(|error| format!("cannot send request to svcd: {error}"))?;
    let mut response = Vec::new();
    stream
        .take(MAX_BODY)
        .read_to_end(&mut response)
        .map_err(|error| format!("cannot read response from svcd: {error}"))?;
    parse_response(&response)
}

/// Build one loopback request. A LAN bind still requires a password on loopback;
/// the CLI shortcut commands take it from `SVCD_UI_PASSWORD` (never argv, so it
/// does not appear in the process list).
fn request_text(
    base: &Base,
    method: &str,
    path: &str,
    password: Option<&str>,
) -> Result<String, String> {
    if !path.starts_with('/') {
        return Err(format!("refusing a relative HTTP path {path:?}"));
    }
    let authorization = match password {
        Some(password) => {
            if password.contains(['\r', '\n']) {
                return Err("SVCD_UI_PASSWORD must not contain a newline".into());
            }
            format!("Authorization: Bearer {password}\r\n")
        }
        None => String::new(),
    };
    // A POST always carries an (empty) body, so its length has to be declared.
    let body = if method == "GET" {
        String::new()
    } else {
        "Content-Length: 0\r\n".to_string()
    };
    Ok(format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\n{authorization}{body}Connection: close\r\n\r\n",
        base.addr
    ))
}

fn parse_response(response: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let split = find_header_end(response).ok_or("svcd response has no header terminator")?;
    let (head, body) = response.split_at(split);
    let head = std::str::from_utf8(head).map_err(|_| "svcd response headers are not UTF-8")?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("empty response")?;
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("bad status line {status_line:?}"))?;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("transfer-encoding")
            && value.to_ascii_lowercase().contains("chunked")
        {
            chunked = true;
        }
    }
    let body = if chunked {
        decode_chunked(body)?
    } else {
        body.to_vec()
    };
    Ok((status, body))
}

fn find_header_end(response: &[u8]) -> Option<usize> {
    response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| index + 4)
}

fn decode_chunked(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let line_end = body
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or("chunked response ends inside a size line")?;
        let size_text =
            std::str::from_utf8(&body[..line_end]).map_err(|_| "chunk size is not ASCII")?;
        let size = usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| format!("bad chunk size {size_text:?}"))?;
        body = &body[line_end + 2..];
        if size == 0 {
            // Trailer section; all current API responses have none.
            return Ok(out);
        }
        if body.len() < size + 2 {
            return Err("chunked response is truncated".into());
        }
        out.extend_from_slice(&body[..size]);
        if &body[size..size + 2] != b"\r\n" {
            return Err("chunk is not followed by CRLF".into());
        }
        body = &body[size + 2..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plain_response_is_split_at_the_header_terminator() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}";
        assert_eq!(
            parse_response(raw).expect("response"),
            (200, b"{}".to_vec())
        );
    }

    #[test]
    fn a_chunked_response_is_decoded() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
        assert_eq!(parse_response(raw).expect("response").1, b"{}".to_vec());
    }

    #[test]
    fn a_truncated_chunk_is_an_error() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\n{}";
        assert!(parse_response(raw).is_err());
    }

    #[test]
    fn a_response_without_headers_is_an_error() {
        assert!(parse_response(b"garbage").is_err());
    }

    #[test]
    fn the_cli_request_carries_a_bearer_only_when_configured() {
        let base = Base {
            addr: "127.0.0.1:8787".parse().expect("addr"),
        };
        let plain = request_text(&base, "GET", "/api/v1/services", None).expect("plain");
        assert!(plain.contains("GET /api/v1/services HTTP/1.1\r\n"));
        assert!(!plain.contains("Authorization:"));
        let authenticated =
            request_text(&base, "GET", "/api/v1/services", Some("secret")).expect("auth");
        assert!(authenticated.contains("Authorization: Bearer secret\r\n"));
        assert!(request_text(&base, "GET", "/api/v1/services", Some("a\r\nb")).is_err());
    }

    /// A POST always carries a body, even when it is empty; a GET does not.
    #[test]
    fn a_post_declares_an_empty_body() {
        let base = Base {
            addr: "127.0.0.1:8787".parse().expect("addr"),
        };
        let post =
            request_text(&base, "POST", "/api/v1/plugins/demo/ui-token", None).expect("post");
        assert!(post.starts_with("POST /api/v1/plugins/demo/ui-token HTTP/1.1\r\n"));
        assert!(post.contains("\r\nContent-Length: 0\r\n"), "{post}");
        let get = request_text(&base, "GET", "/api/v1/services", None).expect("get");
        assert!(!get.contains("Content-Length"), "{get}");
    }
}
