//! `/plugin-ui` face: a plugin's static web assets as a sans-IO stream.
//!
//! The server owns the socket and the output buffer. This face only answers
//! "which file is this URL" and "what bytes come next"; a non-HTML asset is
//! handed back as a server-side file send so the zero-copy path survives.
//! A browser loading one page therefore costs one connection, not one thread
//! per asset, and a one-shot asset never consumes `max_streams`.

use std::net::IpAddr;

use crate::face::plugin_streams::{self, StreamContext};
use crate::face::webui;
use crate::manage as plugin;
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::server::auth::lan::Lan;
use crate::server::http::model as http;
use crate::server::http::{
    dispatch_inline, BodyPolicy, Completion, Exchange, Face, Request, Route, StreamHandler,
};
#[cfg(test)]
use std::fs;
use std::sync::{Arc, Mutex};

/// One parsed `/plugin-ui/{id}/{token}/...` path.
pub(crate) struct UiPath<'a> {
    /// The plugin id segment (still unvalidated).
    pub(crate) id: &'a str,
    /// The per-plugin UI token.
    pub(crate) token: &'a str,
    /// Everything after the token; empty for the plugin root.
    pub(crate) sub: &'a str,
    /// True for `/plugin-ui/{id}` or `/plugin-ui/{id}/{token}` without the
    /// trailing slash.
    pub(crate) slashless: bool,
}

pub(crate) fn ui_path(path: &str) -> Option<UiPath<'_>> {
    let rest = path.strip_prefix("/plugin-ui/")?;
    let (id, after, root_slash) = match rest.split_once('/') {
        Some((id, after)) => (id, after, true),
        None => (rest, "", false),
    };
    if after.is_empty() && root_slash {
        return Some(UiPath {
            id,
            token: "",
            sub: "",
            slashless: false,
        });
    }
    let (token, sub, slashless) = match after.split_once('/') {
        Some((token, sub)) => (token, sub, false),
        None => (after, "", true),
    };
    Some(UiPath {
        id,
        token,
        sub,
        slashless,
    })
}

fn path_only(path: &str) -> &str {
    path.split_once('?').map(|(path, _)| path).unwrap_or(path)
}

/// SSE and WebSocket clients are not browser navigations: an unauthenticated
/// request gets a 401, never the console login redirect.
fn is_realtime(path: &str) -> bool {
    ui_path(path)
        .map(|ui| matches!(ui.sub, "events" | "ws" | "raw"))
        .unwrap_or(false)
}

fn unknown_ui() -> Vec<u8> {
    http::json_error(404, "not_found", "unknown plugin UI")
}

/// A valid plugin id with a browser-loadable web UI.
///
/// This is the only production place that combines `valid_id` with
/// `web_assets`; the slashless redirect, the static faces and the realtime
/// admission all ask this question here.
pub(crate) fn web_assets_for(paths: &Paths, id: &str) -> Option<plugin::WebAssets> {
    if let Some((app, dep)) = plugin::parse_ui_scope(id) {
        return plugin::component_web_assets(paths, app, dep);
    }
    if !crate::kernel::registry::valid_id(id) {
        return None;
    }
    plugin::web_assets(paths, id)
}

/// The static-asset admission: a valid id, a web UI, and a token minted for
/// that same plugin. Failures are the complete 404/401 bytes both static faces
/// send, so their status, code and message cannot drift.
pub(crate) fn static_assets(
    paths: &Paths,
    lan: &Arc<Mutex<Lan>>,
    ui: &UiPath<'_>,
) -> Result<plugin::WebAssets, Vec<u8>> {
    let Some(assets) = web_assets_for(paths, ui.id) else {
        if crate::kernel::registry::valid_id(ui.id) || plugin::parse_ui_scope(ui.id).is_some() {
            return Err(http::json_error(
                404,
                "not_found",
                &format!("plugin {} has no web UI", ui.id),
            ));
        }
        return Err(unknown_ui());
    };
    valid_token(paths, lan, ui)?;
    Ok(assets)
}

/// The realtime admission's id/assets primitive. Realtime handlers use one
/// 404 for both an unknown id and a plugin without assets; that is why this
/// helper cannot simply return `web_assets_for`.
pub(crate) fn valid_ui(
    paths: &Paths,
    ui: &UiPath<'_>,
    require_assets: bool,
) -> Result<(), Vec<u8>> {
    if require_assets {
        web_assets_for(paths, ui.id).ok_or_else(unknown_ui)?;
        return Ok(());
    }
    if plugin::parse_ui_scope(ui.id).is_some() || !crate::kernel::registry::valid_id(ui.id) {
        return Err(unknown_ui());
    }
    Ok(())
}

/// The token half of both admissions. Scoped component tokens are also bound
/// to the current installation identity + config fingerprint, so switching the
/// app's component config/version invalidates the old page's token.
pub(crate) fn valid_token(
    paths: &Paths,
    lan: &Arc<Mutex<Lan>>,
    ui: &UiPath<'_>,
) -> Result<(), Vec<u8>> {
    let ok = if let Some((app, dep)) = plugin::parse_ui_scope(ui.id) {
        let binding = crate::manage::ops::component::component_scope_binding(paths, app, dep);
        binding.is_some_and(|binding| {
            crate::server::auth::admission::plugin_token_valid_for(
                lan,
                ui.token,
                ui.id,
                Some(&binding),
            )
        })
    } else {
        crate::server::auth::admission::plugin_token_valid(lan, ui.token, ui.id)
    };
    if ok {
        Ok(())
    } else {
        Err(http::json_error(
            401,
            "unauthorized",
            "invalid or expired plugin token",
        ))
    }
}

/// The face for everything under `/plugin-ui`: static assets, SSE, the page
/// WebSocket and the protocol-3 raw WebSocket.
pub struct PluginUiFace {
    lan: Arc<Mutex<Lan>>,
    /// The realtime routes need the config path for the control-channel bridge
    /// and the raw hub.
    streams: Arc<StreamContext>,
}

impl PluginUiFace {
    pub fn with_streams(
        lan: Arc<Mutex<Lan>>,
        config: Arc<Config>,
        raw_hub: Option<Arc<crate::wire::contract::rawhub::RawHub>>,
        bus: Arc<crate::face::uichannel::EventBus>,
    ) -> PluginUiFace {
        PluginUiFace {
            lan,
            streams: Arc::new(StreamContext {
                paths: config.paths.clone(),
                raw_hub,
                limits: config.limits.clone(),
                bus,
            }),
        }
    }

    /// The route decision, usable before the server has resolved a principal.
    /// Every realtime substream and every static asset is a `Streamed` route:
    /// the body (if any) is consumed through stream events, and the success
    /// result is a stream handler. `/rpc` stays on the buffered router.
    pub fn route_for(method: &str, path: &str) -> Option<Route> {
        if method != "GET" {
            return None;
        }
        let ui = ui_path(path_only(path))?;
        if ui.slashless || ui.sub == "rpc" {
            return None;
        }
        Some(Route::inline(BodyPolicy::Streamed))
    }

    /// Resolve the principal and dispatch one plugin UI request. `Err` is the
    /// response to send before the face runs: the login redirect for a browser
    /// navigation, a 401 for an API client, or a dispatch error.
    ///
    /// Both engines use this helper so endpoint policy and the wire bytes have
    /// one implementation; the caller owns the socket.
    pub(crate) fn exchange(
        head: &http::Head,
        lan: &Arc<Mutex<Lan>>,
        peer: IpAddr,
        config: Arc<Config>,
        raw_hub: Option<Arc<crate::wire::contract::rawhub::RawHub>>,
        bus: Arc<crate::face::uichannel::EventBus>,
    ) -> Result<Exchange, Vec<u8>> {
        let Some(route) = PluginUiFace::route_for(&head.method, &head.path) else {
            return Err(http::json_error(404, "not_found", "not a plugin UI path"));
        };
        let principal = match lan.lock() {
            Ok(mut state) => state.authenticate_from(peer, &head.headers),
            Err(_) => Err(()),
        };
        let principal = match principal {
            Ok(principal) => principal,
            Err(_) => {
                if is_realtime(path_only(&head.path)) {
                    return Err(http::json_error(
                        401,
                        "unauthorized",
                        "authentication required",
                    ));
                }
                return Err(unauthenticated(&head.headers, path_only(&head.path)));
            }
        };
        let request = Request {
            method: head.method.clone(),
            path: head.path.clone(),
            headers: head.headers.clone(),
            principal,
            body: Vec::new(),
            deadline: None,
            cancel: None,
        };
        let face = PluginUiFace::with_streams(lan.clone(), config, raw_hub, bus);
        dispatch_inline(&face, &route, request)
            .map_err(|error| http::json_error(500, "internal", &error.message()))
    }

    /// Endpoint policy: a valid plugin id with a web UI, and a token minted for
    /// that same plugin. Failures are response streams too, because a
    /// `Streamed` route may not complete with a memory response.
    fn open(&self, request: &Request) -> Box<dyn StreamHandler> {
        let path = request.path_only();
        let Some(ui) = ui_path(path) else {
            return Box::new(PluginUiStream::error(404, "not_found", "unknown plugin UI"));
        };
        match ui.sub {
            "events" => {
                return plugin_streams::open_sse(&ui, request, &self.lan, &self.streams);
            }
            "ws" => return plugin_streams::open_ws(&ui, request, &self.lan, &self.streams),
            "raw" => return plugin_streams::open_raw(&ui, request, &self.lan, &self.streams),
            _ => {}
        }
        let assets = match static_assets(&self.streams.paths, &self.lan, &ui) {
            Ok(assets) => assets,
            Err(response) => return Box::new(PluginUiStream::response(response)),
        };
        let base = format!("/plugin-ui/{}/{}/", ui.id, ui.token);
        Box::new(PluginUiStream::asset(
            &request.headers,
            ui.sub,
            &assets,
            &base,
        ))
    }
}

impl Face for PluginUiFace {
    fn route(&self, method: &str, path: &str) -> Option<Route> {
        PluginUiFace::route_for(method, path)
    }

    fn handle(&self, request: Request, done: Completion) {
        done.complete(Exchange::Stream(self.open(&request)));
    }
}

/// The response an unauthenticated plugin UI request gets. A browser
/// navigation goes to the console login; API clients keep the 401.
pub(crate) fn unauthenticated(headers: &[(String, String)], path: &str) -> Vec<u8> {
    if webui::wants_html(headers) {
        http::response_with_headers(
            303,
            "text/plain; charset=utf-8",
            &[(
                "Location".to_string(),
                format!("/?next={}", webui::encode_query_value(path)),
            )],
            b"",
        )
    } else {
        http::json_error(401, "unauthorized", "authentication required")
    }
}

/// The plugin UI serves the same file stream as the configured static site.
/// Only the URL-to-file decision differs; `AssetStream` owns the bytes.
pub(crate) use crate::face::asset::AssetStream as PluginUiStream;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;
    use crate::server::http::engine::HttpRequest;
    use crate::server::http::{
        BodyPolicy, CloseReason, OutBuffer, StreamAction, StreamClass, StreamEvent,
    };
    use std::time::{Instant, UNIX_EPOCH};

    const PAGE: &[u8] =
        b"<!doctype html>\n<html><head><title>demo</title></head><body>plugin page</body></html>";

    fn assets(dir: &TempDir) -> plugin::WebAssets {
        plugin::WebAssets {
            root: dir.0.clone(),
            entry: "index.html".to_string(),
        }
    }

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn drive(mut handler: PluginUiStream, limit: usize) -> (Vec<u8>, CloseReason) {
        crate::server::http::test_support::drive_stream(
            &mut handler,
            limit,
            crate::server::http::test_support::SendFilePolicy::Finish,
            false,
        )
    }

    #[test]
    fn only_plugin_ui_gets_are_claimed() {
        assert!(PluginUiFace::route_for("GET", "/plugin-ui/demo/tok/").is_some());
        assert!(PluginUiFace::route_for("GET", "/plugin-ui/demo/tok/app.js?x=1").is_some());
        assert!(PluginUiFace::route_for("GET", "/plugin-ui/Demo/tok/deep/page").is_some());
        assert!(PluginUiFace::route_for("POST", "/plugin-ui/demo/tok/").is_none());
        assert!(PluginUiFace::route_for("GET", "/plugin-ui/demo").is_none());
        assert!(
            PluginUiFace::route_for("GET", "/plugin-ui/demo/tok/rpc").is_none(),
            "/rpc stays on the buffered router"
        );
        for sub in ["events", "ws", "raw"] {
            let route = PluginUiFace::route_for("GET", &format!("/plugin-ui/demo/tok/{}", sub))
                .unwrap_or_else(|| panic!("{sub} is a streamed route"));
            assert_eq!(route.body, BodyPolicy::Streamed, "{sub}");
        }
        let route = PluginUiFace::route_for("GET", "/plugin-ui/demo/tok/app.js").expect("route");
        assert_eq!(route.body, BodyPolicy::Streamed);
    }

    #[test]
    fn an_html_page_gets_the_plugin_base_and_etag() {
        let dir = TempDir::new();
        fs::write(dir.0.join("index.html"), PAGE).expect("write page");
        let handler = PluginUiStream::asset(
            &headers(&[("Accept", "text/html")]),
            "",
            &assets(&dir),
            "/plugin-ui/demo/tok/",
        );
        let (bytes, reason) = drive(handler, 1024);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert!(
            text.contains("Content-Type: text/html; charset=utf-8\r\n"),
            "{text}"
        );
        assert!(text.contains("Cache-Control: no-cache\r\n"), "{text}");
        assert!(text.contains("Vary: Accept, Accept-Encoding\r\n"), "{text}");
        assert!(
            text.contains("<base href=\"/plugin-ui/demo/tok/\">\n"),
            "{text}"
        );
        assert!(text.ends_with("plugin page</body></html>"), "{text}");
        assert_eq!(reason, CloseReason::Completed);
    }

    #[test]
    fn an_matching_etag_returns_304_without_a_body() {
        let dir = TempDir::new();
        fs::write(dir.0.join("index.html"), PAGE).expect("write page");
        let metadata = fs::metadata(dir.0.join("index.html")).expect("metadata");
        let etag = webui::etag(metadata.modified().unwrap_or(UNIX_EPOCH), metadata.len());
        let request_headers = headers(&[("If-None-Match", &etag)]);
        let handler =
            PluginUiStream::asset(&request_headers, "", &assets(&dir), "/plugin-ui/demo/tok/");
        let (bytes, reason) = drive(handler, 1024);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("HTTP/1.1 304 Not Modified\r\n"), "{text}");
        assert!(text.contains(&format!("ETag: {}\r\n", etag)), "{text}");
        assert_eq!(reason, CloseReason::Completed);
    }

    /// One metadata plus one `If-None-Match` must give both faces the same
    /// ETag header and the same 304 decision. The streamed face is driven with
    /// the bytes the server would write; the buffered face is the fallback's
    /// own response builder, reached here through its crate-visible entry.
    #[test]
    fn both_faces_agree_on_the_conditional_request_for_one_asset() {
        let dir = TempDir::new();
        fs::write(dir.0.join("app.js"), b"console.log(1);").expect("write asset");
        let path = dir.0.join("app.js");
        let metadata = fs::metadata(&path).expect("metadata");
        let tag = webui::etag(metadata.modified().unwrap_or(UNIX_EPOCH), metadata.len());
        let base = "/plugin-ui/demo/tok/";

        for (if_none_match, status) in [
            (tag.clone(), "HTTP/1.1 304 Not Modified\r\n"),
            ("\"other\"".to_string(), "HTTP/1.1 200 OK\r\n"),
        ] {
            let request_headers = headers(&[("If-None-Match", if_none_match.as_str())]);
            let (streamed, _) = drive(
                PluginUiStream::asset(&request_headers, "app.js", &assets(&dir), base),
                4096,
            );
            let buffered = crate::face::fallback::serve_web_file(
                &HttpRequest {
                    method: "GET".into(),
                    path: "/plugin-ui/demo/tok/app.js".into(),
                    version: "HTTP/1.1".into(),
                    headers: request_headers,
                    body: Vec::new(),
                    peer: "127.0.0.1".parse().expect("peer"),
                },
                &path,
                &metadata,
                base,
            );
            for (side, response) in [("streamed", streamed), ("buffered", buffered)] {
                let response = String::from_utf8_lossy(&response).to_string();
                assert!(response.starts_with(status), "{side}: {response}");
                assert!(
                    response.contains(&format!("ETag: {}\r\n", tag)),
                    "{side}: {response}"
                );
                assert!(
                    response.contains("Cache-Control: no-cache\r\n"),
                    "{side}: {response}"
                );
                if status.contains("304") {
                    assert!(
                        response.ends_with("\r\n\r\n"),
                        "{side} 304 must carry no body: {response}"
                    );
                }
            }
        }
    }

    #[test]
    fn gzip_compressible_assets_negotiate_encoding_and_etag() {
        use std::io::Read;

        let dir = TempDir::new();
        let script = b"export const answer = 42;\n".repeat(80);
        fs::write(dir.0.join("app.js"), &script).expect("write asset");
        let base = "/plugin-ui/demo/tok/";
        let request_headers = headers(&[("Accept-Encoding", "gzip")]);
        let (all, reason) = drive(
            PluginUiStream::asset(&request_headers, "app.js", &assets(&dir), base),
            4096,
        );
        assert_eq!(reason, CloseReason::Completed);
        let split = all
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("response head");
        let head = String::from_utf8_lossy(&all[..split]).to_string();
        let body = &all[split + 4..];
        assert!(
            head.lines().any(|line| line.trim() == "Content-Encoding: gzip"),
            "{head}"
        );
        assert!(
            head.lines()
                .any(|line| line.trim() == "Vary: Accept, Accept-Encoding"),
            "{head}"
        );
        assert!(
            head.contains(&format!("Content-Length: {}\r\n", body.len())),
            "{head}"
        );
        assert!(body.len() < script.len());
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(body)
            .read_to_end(&mut decoded)
            .expect("gunzip");
        assert_eq!(decoded, script);
        let etag = head
            .lines()
            .find_map(|line| line.strip_prefix("ETag: "))
            .expect("etag")
            .trim()
            .to_string();
        assert!(etag.ends_with("-gzip\""), "etag: {etag}");
        let conditional = headers(&[
            ("Accept-Encoding", "gzip"),
            ("If-None-Match", etag.as_str()),
        ]);
        let (not_modified, _) = drive(
            PluginUiStream::asset(&conditional, "app.js", &assets(&dir), base),
            4096,
        );
        assert!(
            String::from_utf8_lossy(&not_modified)
                .starts_with("HTTP/1.1 304 Not Modified\r\n"),
            "{}",
            String::from_utf8_lossy(&not_modified)
        );

        let declined = headers(&[("Accept-Encoding", "gzip;q=0")]);
        let mut handler =
            PluginUiStream::asset(&declined, "app.js", &assets(&dir), base);
        let mut out = Vec::new();
        let step = handler.on_event(StreamEvent::Writable, &mut OutBuffer::new(&mut out, 4096));
        let text = String::from_utf8_lossy(&out);
        assert!(matches!(step.action, StreamAction::SendFile(_)));
        assert!(!text.contains("Content-Encoding"), "{text}");
    }

    #[test]
    fn a_large_page_is_written_across_bounded_writable_events() {
        let dir = TempDir::new();
        let mut html = Vec::from(&b"<!doctype html>\n<body>\n"[..]);
        for line in 0..400 {
            html.extend_from_slice(
                format!("<p>line {} xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx</p>\n", line).as_bytes(),
            );
        }
        fs::write(dir.0.join("index.html"), &html).expect("write page");
        let handler = PluginUiStream::asset(&[], "", &assets(&dir), "/plugin-ui/demo/tok/");
        let (all, reason) = drive(handler, 64);
        assert_eq!(reason, CloseReason::Completed);
        let text = String::from_utf8_lossy(&all);
        assert!(text.ends_with("</p>\n"), "the last chunk is not truncated");
        assert!(
            all.len() > 4096,
            "the page is larger than one writable event"
        );
        let expected = webui::inject_base(&html, "/plugin-ui/demo/tok/");
        assert!(
            text.contains(&format!("Content-Length: {}\r\n", expected.len())),
            "the injected body length is announced: expected {} in {:?}",
            expected.len(),
            &text[..text.len().min(300)]
        );
    }

    #[test]
    fn split_data_tick_and_close_events_need_no_socket() {
        let dir = TempDir::new();
        fs::write(dir.0.join("index.html"), PAGE).expect("write page");
        let mut handler = PluginUiStream::asset(
            &headers(&[("Accept", "text/html")]),
            "",
            &assets(&dir),
            "/plugin-ui/demo/tok/",
        );
        let mut out = Vec::new();
        for chunk in [
            &b"GET"[..],
            &b" /plugin-ui/demo/tok/ HTTP/1.1\r\n"[..],
            &b"Accept: text/html\r\n\r\n"[..],
        ] {
            let step =
                handler.on_event(StreamEvent::Data(chunk), &mut OutBuffer::new(&mut out, 64));
            assert!(matches!(step.action, StreamAction::Continue));
            assert!(
                out.is_empty(),
                "an asset response does not answer request bytes"
            );
        }
        let step = handler.on_event(
            StreamEvent::Tick(Instant::now()),
            &mut OutBuffer::new(&mut out, 64),
        );
        assert!(matches!(
            step.action,
            StreamAction::Close(CloseReason::TimedOut)
        ));
        let step = handler.on_event(
            StreamEvent::Closed(CloseReason::PeerClosed),
            &mut OutBuffer::new(&mut out, 64),
        );
        assert!(matches!(
            step.action,
            StreamAction::Close(CloseReason::PeerClosed)
        ));
    }

    #[test]
    fn a_non_html_asset_requests_a_server_side_file_send() {
        let dir = TempDir::new();
        let script = b"export const answer = 42;\n";
        fs::write(dir.0.join("app.js"), script).expect("write asset");
        let mut handler =
            PluginUiStream::asset(&[], "app.js", &assets(&dir), "/plugin-ui/demo/tok/");
        let mut out = Vec::new();
        let step = handler.on_event(StreamEvent::Writable, &mut OutBuffer::new(&mut out, 4096));
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert!(text.contains("Content-Type: text/javascript\r\n"), "{text}");
        assert!(
            text.contains(&format!("Content-Length: {}\r\n", script.len())),
            "{text}"
        );
        let StreamAction::SendFile(send) = step.action else {
            panic!("a non-HTML asset must keep the zero-copy file path");
        };
        assert_eq!(send.offset, 0);
        assert_eq!(send.length, script.len() as u64);
        let mut content = Vec::new();
        let mut file = send.file;
        std::io::Read::read_to_end(&mut file, &mut content).expect("read the sent file");
        assert_eq!(content, script);
    }

    #[test]
    fn an_uppercase_html_accept_still_redirects_to_login() {
        let response = unauthenticated(&headers(&[("Accept", "TEXT/HTML")]), "/plugin-ui/demo/");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 303 See Other"), "{text}");
        assert!(
            text.contains("Location: /?next=/plugin-ui/demo/\r\n"),
            "{text}"
        );
    }

    #[test]
    fn a_missing_asset_is_404_except_for_an_html_navigation() {
        let dir = TempDir::new();
        fs::write(dir.0.join("index.html"), PAGE).expect("write page");
        let handler =
            PluginUiStream::asset(&[], "missing.js", &assets(&dir), "/plugin-ui/demo/tok/");
        let (bytes, _) = drive(handler, 1024);
        assert!(
            String::from_utf8_lossy(&bytes).starts_with("HTTP/1.1 404 Not Found"),
            "a missing script must stay a 404"
        );
        let handler = PluginUiStream::asset(
            &headers(&[("Accept", "text/html")]),
            "settings/tunnel",
            &assets(&dir),
            "/plugin-ui/demo/tok/",
        );
        let (bytes, _) = drive(handler, 4096);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("HTTP/1.1 200 OK"), "{text}");
        assert!(text.contains("plugin page"), "{text}");
    }

    #[test]
    fn a_token_error_is_still_a_stream_response() {
        let handler = PluginUiStream::error(401, "unauthorized", "invalid or expired plugin token");
        let (bytes, reason) = drive(handler, 1024);
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.starts_with("HTTP/1.1 401 Unauthorized"), "{text}");
        assert!(text.contains("invalid or expired plugin token"), "{text}");
        assert_eq!(reason, CloseReason::Completed);
    }

    #[test]
    fn the_asset_handler_is_a_one_shot_stream() {
        let handler = PluginUiStream::response(Vec::new());
        assert_eq!(handler.stream_class(), StreamClass::OneShot);
    }
    fn installed_ui(dir: &TempDir, id: &str) -> Paths {
        let paths = Paths::under(&dir.0);
        let plugin = paths.default_plugin_root().join(id);
        let version = plugin.join("1.0.0");
        fs::create_dir_all(version.join("payload/web")).expect("web root");
        fs::write(version.join("payload/web/index.html"), PAGE).expect("page");
        fs::write(plugin.join("current"), "1.0.0").expect("current");
        let manifest = serde_json::json!({
            "schema": 1,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "desc": "admission test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/bin/demo"},
            "files": [],
            "ui": {"type": "web", "entry": "index.html"}
        });
        fs::write(
            version.join("manifest.json"),
            serde_json::to_vec(&manifest).expect("manifest"),
        )
        .expect("write manifest");
        paths
    }

    #[test]
    fn static_admission_distinguishes_id_ui_and_token() {
        let dir = TempDir::new();
        let paths = installed_ui(&dir, "demo");
        let bind = "127.0.0.1:0".parse().expect("bind");
        let lan = Arc::new(Mutex::new(Lan::new(bind, bind, false, None)));

        let bad_id = UiPath {
            id: "Bad",
            token: "tok",
            sub: "",
            slashless: false,
        };
        let response = static_assets(&paths, &lan, &bad_id).expect_err("invalid id");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 404 Not Found"), "{text}");
        assert!(text.contains("unknown plugin UI"), "{text}");

        let missing = UiPath {
            id: "missing",
            token: "tok",
            sub: "",
            slashless: false,
        };
        let response = static_assets(&paths, &lan, &missing).expect_err("no web UI");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 404 Not Found"), "{text}");
        assert!(text.contains("plugin missing has no web UI"), "{text}");

        let bad_token = UiPath {
            id: "demo",
            token: "tok",
            sub: "",
            slashless: false,
        };
        let response = static_assets(&paths, &lan, &bad_token).expect_err("bad token");
        let text = String::from_utf8_lossy(&response);
        assert!(text.starts_with("HTTP/1.1 401 Unauthorized"), "{text}");
        assert!(text.contains("invalid or expired plugin token"), "{text}");

        let token = {
            let mut state = lan.lock().expect("lan");
            state.issue_plugin_token("demo")
        };
        let good = UiPath {
            id: "demo",
            token: &token,
            sub: "",
            slashless: false,
        };
        let assets = static_assets(&paths, &lan, &good).expect("valid admission");
        assert_eq!(
            assets.root,
            paths.default_plugin_root().join("demo/1.0.0/payload/web")
        );
    }
}
