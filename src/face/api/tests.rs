//! Tests for the JSON API face: the route table, the auth/CSRF policy and the
//! projections the console reads. Kept beside `api.rs` (external test module)
//! so the file itself stays inside the production-line budget.

use super::dispatch::handler_for;
use super::*;

use std::io::Read;

use crate::kernel::events::HostEventBus;
use crate::platform::paths::Paths;
use crate::platform::test_support::config as test_config;
use crate::server::http::{dispatch_blocking_now, dispatch_inline};
use crate::server::http::{BodyPolicy, Dispatch};
use crate::server::http::{CompletionSlot, Exchange};

fn host_events() -> Arc<HostEventBus> {
    Arc::new(HostEventBus::new())
}

fn lan() -> Arc<Mutex<Lan>> {
    let bind = "127.0.0.1:0".parse().expect("bind");
    Arc::new(Mutex::new(Lan::new(bind, bind, false, None)))
}

fn face() -> ApiFace {
    ApiFace::new(
        test_config("face-unit"),
        lan(),
        Arc::new(ConsoleHub::new()),
        host_events(),
    )
}

fn face_with_password() -> ApiFace {
    let bind = "127.0.0.1:0".parse().expect("bind");
    let hash = crate::platform::auth::hash_password("secret").expect("hash");
    ApiFace::new(
        test_config("face-unit"),
        Arc::new(Mutex::new(Lan::new(bind, bind, true, Some(hash)))),
        Arc::new(ConsoleHub::new()),
        host_events(),
    )
}

fn request(method: &str, path: &str) -> Request {
    Request {
        method: method.to_string(),
        path: path.to_string(),
        headers: Vec::new(),
        principal: AuthKind::None,
        body: Vec::new(),
        deadline: None,
        cancel: None,
    }
}

#[test]
fn embedded_console_gzip_is_deterministic_and_matches_the_source() {
    for (asset, source) in [
        (
            console::find("/").expect("console page"),
            include_str!("../../assets/static/index.html"),
        ),
        (
            console::find("/assets/favicon.svg").expect("tab icon"),
            include_str!("../../assets/static/favicon.svg"),
        ),
    ] {
        assert_eq!(asset.encoding, console::Encoding::Gzip);
        assert_eq!(&asset.body[..2], &[0x1f, 0x8b][..], "gzip magic");
        assert!(
            asset.body[4..8].iter().all(|byte| *byte == 0),
            "fixed mtime"
        );
        assert_eq!(asset.body[9], 255, "fixed OS byte");
        let mut decoded = String::new();
        flate2::read::GzDecoder::new(asset.body)
            .read_to_string(&mut decoded)
            .expect("gunzip embedded console asset");
        assert_eq!(decoded, source, "{}", asset.path);
    }
}

#[test]
fn console_asset_paths_are_unique_and_root_shares_the_page() {
    for (index, asset) in console::assets().iter().enumerate() {
        assert!(
            !console::assets()[..index]
                .iter()
                .any(|other| other.path == asset.path),
            "duplicate console asset path {}",
            asset.path
        );
    }
    assert_eq!(
        console::find("/").map(|asset| asset.path),
        Some("index.html")
    );
    assert!(
        console::find("/assets/index.html").is_none(),
        "the page has one URL only"
    );
    assert!(
        console::find("/index.html").is_none(),
        "the page has no /index.html alias"
    );
    assert!(
        console::find("/favicon.svg").is_none(),
        "assets only live under /assets/"
    );
    assert!(console::find("/assets/missing").is_none());
}

#[test]
fn management_routes_have_the_expected_body_and_dispatch_policy() {
    let face = face();
    let login = face.route("POST", "/login").expect("login route");
    assert!(login.public);
    assert_eq!(login.dispatch, Dispatch::Blocking);
    assert!(matches!(login.body, BodyPolicy::Buffered { .. }));

    let logout = face.route("POST", "/logout").expect("logout route");
    assert!(logout.public);
    assert_eq!(logout.dispatch, Dispatch::Blocking);
    assert_eq!(logout.body, BodyPolicy::Empty);

    for path in ["/", "/assets/app.css"] {
        let route = face.route("GET", path).expect("console route");
        assert!(route.public, "{path}");
        assert_eq!(route.dispatch, Dispatch::Inline, "{path}");
    }
    assert!(
        face.route("GET", "/index.html").is_none(),
        "the page has no /index.html alias"
    );
    assert!(
        face.route("GET", "/favicon.svg").is_none(),
        "console assets only live under /assets/"
    );

    let auth = face.route("GET", "/api/v1/auth").expect("auth route");
    assert!(!auth.public);
    assert_eq!(auth.dispatch, Dispatch::Blocking);

    for (method, path) in [
        ("GET", "/api/v1/compat"),
        ("GET", "/api/v1/services/demo"),
        ("POST", "/api/v1/services/demo/start"),
        ("POST", "/api/v1/plugins/demo/ui-token"),
        ("DELETE", "/api/v1/plugins/demo"),
        ("GET", "/api/v1/config/demo"),
        ("GET", "/api/v1/config/demo/form"),
        ("GET", "/api/v1/mcp/servers"),
        ("GET", "/api/v1/export/demo/config"),
        ("GET", "/api/v1/logs/demo"),
        ("GET", "/api/v1/nope"),
    ] {
        let route = face
            .route(method, path)
            .unwrap_or_else(|| panic!("{method} {path}"));
        assert!(!route.public, "{method} {path}");
        assert_eq!(route.dispatch, Dispatch::Blocking, "{method} {path}");
    }

    let put = face
        .route("PUT", "/api/v1/config/demo")
        .expect("config write");
    assert!(matches!(put.body, BodyPolicy::Buffered { .. }));
    let form = face
        .route("PUT", "/api/v1/config/demo/form")
        .expect("config form write");
    assert!(matches!(form.body, BodyPolicy::Buffered { .. }));
    let trust = face.route("POST", "/api/v1/trust").expect("trust write");
    assert!(matches!(trust.body, BodyPolicy::Buffered { .. }));
    let tools = face
        .route("POST", "/api/v1/mcp/tools")
        .expect("mcp tools write");
    assert!(matches!(tools.body, BodyPolicy::Buffered { .. }));
    assert_eq!(tools.dispatch, Dispatch::Blocking);
}

#[test]
fn downloads_and_exports_use_the_stream_face_and_uploads_use_the_prebody_face() {
    let face = face();
    for (method, path) in [
        ("GET", "/api/v1/blobs/abc"),
        ("HEAD", "/api/v1/file/abc"),
        ("GET", "/api/v1/export/demo"),
        ("GET", "/api/v1/export/demo/spk"),
    ] {
        let route = face
            .route(method, path)
            .unwrap_or_else(|| panic!("{method} {path} must be a face route"));
        assert!(
            matches!(route.body, BodyPolicy::Streamed),
            "{method} {path} must be a streamed response"
        );
        assert_eq!(route.dispatch, Dispatch::Inline);
    }
    // Uploads are claimed by the pre-body upload face, not by ApiFace.
    for (method, path) in [
        ("POST", "/api/v1/blobs"),
        ("PUT", "/api/v1/blobs/uploads/abc/parts/1"),
        ("PUT", "/api/v1/file/uploads/abc/parts/2"),
    ] {
        assert!(
            crate::face::blob_upload::upload_target(&crate::server::http::model::Head {
                method: method.to_string(),
                path: path.to_string(),
                version: "HTTP/1.1".to_string(),
                headers: Vec::new(),
            })
            .is_some(),
            "{method} {path} must use the pre-body upload face"
        );
    }
    for (method, path) in [
        ("POST", "/api/v1/plugins"),
        ("POST", "/api/v1/import"),
        ("GET", "/mcp"),
        ("GET", "/plugin-ui/demo/token/events"),
    ] {
        assert!(
            face.route(method, path).is_none(),
            "{method} {path} must stay legacy"
        );
    }
    // The other export shape is a management route: only the archive
    // downloads are streams.
    let config = face
        .route("GET", "/api/v1/export/demo/config")
        .expect("config export route");
    assert_eq!(config.dispatch, Dispatch::Blocking);
    let post = face
        .route("POST", "/api/v1/export/demo")
        .expect("405 route");
    assert_eq!(post.dispatch, Dispatch::Blocking);
}

#[test]
fn an_export_route_returns_a_stream_handler() {
    let face = face();
    let path = "/api/v1/export/missing-plugin";
    let route = face.route("GET", path).expect("export route");
    let exchange = dispatch_inline(&face, &route, request("GET", path))
        .expect("an unknown plugin is a streamed 404, not a dispatch error");
    assert!(matches!(exchange, Exchange::Stream(_)));
}

#[test]
fn cookie_writes_without_csrf_are_rejected_before_the_projection() {
    let face = face();
    let mut req = request("POST", "/api/v1/trust");
    req.principal = AuthKind::Cookie;
    req.headers = vec![("Host".into(), "127.0.0.1:8787".into())];
    let (slot, done) = CompletionSlot::new("POST /api/v1/trust");
    face.handle(req, done);
    let Some(Exchange::Response(response)) = slot.take() else {
        panic!("the face must answer");
    };
    assert_eq!(response.status, 403);
    let body: Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(body["error"]["code"], "forbidden");

    // A bearer write is not the cookie CSRF surface.
    let mut req = request("POST", "/api/v1/trust");
    req.principal = AuthKind::Bearer;
    let (slot, done) = CompletionSlot::new("POST /api/v1/trust");
    face.handle(req, done);
    let Some(Exchange::Response(response)) = slot.take() else {
        panic!("the face must answer");
    };
    assert_eq!(response.status, 400);
}

#[test]
fn login_is_public_and_sets_a_session_cookie() {
    let face = face_with_password();
    let mut req = request("POST", "/login");
    req.body = br#"{"password":"secret"}"#.to_vec();
    let (slot, done) = CompletionSlot::new("POST /login");
    face.handle(req, done);
    let Some(Exchange::Response(response)) = slot.take() else {
        panic!("login must answer");
    };
    assert_eq!(response.status, 200);
    assert!(
        response.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("set-cookie")
                && value.contains(lan::COOKIE_SESSION)
                && value.contains("Max-Age=86400")
        }),
        "login must set the session cookie: {:?}",
        response.headers
    );
    assert!(slot.take().is_none(), "the completion is exactly once");
}

#[test]
fn logout_is_public_and_clears_the_cookie() {
    let face = face_with_password();
    let req = request("POST", "/logout");
    let (slot, done) = CompletionSlot::new("POST /logout");
    face.handle(req, done);
    let Some(Exchange::Response(response)) = slot.take() else {
        panic!("logout must answer");
    };
    assert_eq!(response.status, 200);
    assert!(
        response.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("set-cookie")
                && value.contains(lan::COOKIE_SESSION)
                && value.contains("Max-Age=0")
        }),
        "logout must clear the session cookie"
    );
}

#[test]
fn console_page_is_public_html() {
    let face = face();
    let (slot, done) = CompletionSlot::new("GET /");
    face.handle(request("GET", "/"), done);
    let Some(Exchange::Response(response)) = slot.take() else {
        panic!("the console must answer");
    };
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type, "text/html; charset=utf-8");
    assert!(
        response.headers.iter().any(|(name, value)| {
            name.eq_ignore_ascii_case("content-encoding") && value == "gzip"
        }),
        "the console is served in its precompressed form"
    );
    let mut decoded = String::new();
    flate2::read::GzDecoder::new(&response.body[..])
        .read_to_string(&mut decoded)
        .expect("gunzip console");
    assert!(
        decoded.contains("id=\"rows\""),
        "the console table is missing"
    );
    assert!(
        decoded.contains("<link rel=\"icon\" type=\"image/svg+xml\" href=\"/assets/favicon.svg\">"),
        "the console must point the tab at /assets/favicon.svg"
    );
}

#[test]
fn console_lookup_ignores_the_query_string() {
    let face = face();
    for (path, expected) in [
        ("/?next=%2Fstatic%2Findex.html", 200),
        ("/assets/favicon.svg?v=1", 200),
        ("/assets/index.html", 404),
    ] {
        let (slot, done) = CompletionSlot::new(path);
        face.handle(request("GET", path), done);
        let Some(Exchange::Response(response)) = slot.take() else {
            panic!("{path} must answer");
        };
        assert_eq!(response.status, expected, "{path}");
    }
}

#[test]
fn console_asset_is_public_and_answers_304_for_a_matching_etag() {
    let face = face();
    let route = face
        .route("GET", "/assets/favicon.svg")
        .expect("console asset route");
    assert!(route.public, "the icon must load before login");
    assert_eq!(route.dispatch, Dispatch::Inline);
    assert!(
        face.route("HEAD", "/assets/favicon.svg").is_some(),
        "a HEAD probe must reach the icon"
    );

    let asset = console::find("/assets/favicon.svg").expect("icon asset");
    let (slot, done) = CompletionSlot::new("GET /assets/favicon.svg");
    face.handle(request("GET", "/assets/favicon.svg"), done);
    let Some(Exchange::Response(first)) = slot.take() else {
        panic!("the icon must answer");
    };
    assert_eq!(first.status, 200);
    assert_eq!(first.content_type, "image/svg+xml");
    assert_eq!(first.body, asset.body);
    let etag = first
        .headers
        .iter()
        .find(|(name, _)| name == "ETag")
        .map(|(_, value)| value.clone())
        .expect("the icon needs a validator");
    assert_eq!(
        etag,
        format!("\"{}\"", crate::manage::hex_sha256(asset.body)),
        "the validator is the content hash, so an upgrade invalidates it"
    );
    for (name, value) in [
        ("Content-Encoding", "gzip"),
        ("Cache-Control", "no-cache"),
        ("X-Content-Type-Options", "nosniff"),
    ] {
        assert!(
            first
                .headers
                .iter()
                .any(|(header, actual)| header == name && actual == value),
            "missing {name}: {value}"
        );
    }

    let mut revalidated = request("GET", "/assets/favicon.svg");
    revalidated
        .headers
        .push(("If-None-Match".to_string(), etag));
    let (slot, done) = CompletionSlot::new("GET /assets/favicon.svg");
    face.handle(revalidated, done);
    let Some(Exchange::Response(second)) = slot.take() else {
        panic!("the revalidation must answer");
    };
    assert_eq!(second.status, 304);
    assert!(second.body.is_empty(), "a 304 carries no body");
}

#[test]
fn version_is_served_through_the_face_with_the_original_payload() {
    let face = face();
    let route = face.route("GET", "/api/v1/version").expect("route");
    let exchange = dispatch_blocking_now(
        &face,
        &route,
        request("GET", "/api/v1/version"),
        face.config.limits.control_timeout,
    )
    .expect("version must complete");
    let Exchange::Response(response) = exchange else {
        panic!("version returns a memory response");
    };
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type, "application/json");
    let body: Value = serde_json::from_slice(&response.body).expect("json");
    assert_eq!(body["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(body["protocol"], 1);
    assert_eq!(body["platform"], crate::platform::target());
    let features: Vec<&str> = crate::platform::features::enabled().collect();
    assert_eq!(body["features"], json!(features));
}

/// `/api/v1/settings` 的 JSON 负载。
fn settings_payload(face: &ApiFace) -> Value {
    let route = face.route("GET", "/api/v1/settings").expect("route");
    let exchange = dispatch_blocking_now(
        face,
        &route,
        request("GET", "/api/v1/settings"),
        face.config.limits.control_timeout,
    )
    .expect("settings must complete");
    let Exchange::Response(response) = exchange else {
        panic!("settings returns a memory response");
    };
    assert_eq!(response.status, 200);
    serde_json::from_slice(&response.body).expect("json")
}

/// 设置页的 tab 由 `/api/v1/settings` 的分组派生：没编进来的特性不能把
/// 分组送过去，否则操作员会改一份永远不生效的配置。
#[test]
fn the_settings_screen_drops_groups_whose_feature_is_not_built() {
    let body = settings_payload(&face());
    let keys: Vec<&str> = body["keys"]
        .as_array()
        .expect("keys")
        .iter()
        .filter_map(|entry| entry["key"].as_str())
        .collect();
    assert_eq!(
        keys.iter().any(|key| key.starts_with("flow_")),
        cfg!(feature = "flow"),
        "the 编排 tab follows the flow feature"
    );
    assert_eq!(
        keys.contains(&"close_action"),
        cfg!(feature = "gui"),
        "the 桌面 tab follows the gui feature"
    );
}

#[test]
fn every_macro_route_has_a_handler() {
    for def in route_defs() {
        assert!(
            handler_for(def.handler).is_some(),
            "{} has no handler",
            def.handler
        );
    }
}

#[test]
fn a_blocking_route_is_not_dispatched_inline() {
    let face = face();
    let route = face.route("GET", "/api/v1/services").expect("route");
    let error = match dispatch_inline(&face, &route, request("GET", "/api/v1/services")) {
        Ok(_) => panic!("a blocking route must not run on the server loop"),
        Err(error) => error,
    };
    assert_eq!(
        error,
        crate::server::http::DispatchError::UnsupportedDispatch(Dispatch::Blocking)
    );
}

#[test]
fn blob_downloads_are_inline_streamed_routes() {
    let face = face();
    for (method, path) in [
        ("GET", "/api/v1/blobs/sha256:abc"),
        ("HEAD", "/api/v1/file/sha256:abc"),
        ("GET", "/api/v1/files/sha256:abc"),
    ] {
        let route = face.route(method, path).expect("download route");
        assert_eq!(route.dispatch, Dispatch::Inline);
        assert_eq!(route.body, BodyPolicy::Streamed);
    }
    assert!(face.route("POST", "/api/v1/blobs/sha256:abc").is_none());
    assert!(face.route("GET", "/api/v1/blobs").is_none());
    assert!(face
        .route("PUT", "/api/v1/blobs/uploads/x/parts/1")
        .is_none());
    assert!(face.route("GET", "/api/v1/file/uploads/x").is_none());
}

#[test]
fn a_download_route_returns_a_stream_even_when_the_blob_is_missing() {
    let face = face();
    let path = "/api/v1/blobs/sha256:deadbeef";
    let route = face.route("GET", path).expect("download route");
    let exchange = dispatch_inline(&face, &route, request("GET", path))
        .expect("a missing blob is a streamed 404, not a dispatch error");
    assert!(matches!(exchange, Exchange::Stream(_)));
}

#[test]
fn service_summaries_carry_has_config_and_has_ui() {
    let with_config = json!({
        "summary": {
            "id": "unit-test-missing",
            "kind": "plugin",
            "installDir": "/tmp/plugins/unit-test-missing"
        },
        "details": { "config": "/tmp/config" }
    });
    let config = test_config("face-unit");
    let summary = project_service(&with_config, &config.paths).expect("summary");
    assert_eq!(summary["hasConfig"], true);
    assert_eq!(summary["hasUI"], false);
    assert_eq!(
        summary["installDir"], "/tmp/plugins/unit-test-missing",
        "the install directory reaches the console list unchanged"
    );
    assert_eq!(
        summary["hostManaged"], false,
        "a package under the plugin roots is user-managed"
    );

    // 宿主托管的 core 包（ADR-0050）：同一个包格式，落在 cores 域就是系统组件。
    let core_package = json!({
        "summary": {
            "id": "unit-test-core",
            "kind": "core",
            "installDir": config.paths.cores_dir.join("unit-test-core").join("1.0.0")
        }
    });
    let summary = project_service(&core_package, &config.paths).expect("summary");
    assert_eq!(summary["hostManaged"], true);

    let without_config = json!({
        "summary": { "id": "unit-test-missing", "kind": "core" }
    });
    let summary =
        project_service(&without_config, &test_config("face-unit").paths).expect("summary");
    assert_eq!(summary["hasConfig"], false);
    assert_eq!(summary["hasUI"], false);
}

#[test]
fn a_plugin_icon_is_projected_and_served_from_the_installed_package() {
    let config = test_config("face-icon");
    let directory = config.paths.default_plugin_root().join("demo");
    let version_dir = directory.join("1.0.0");
    std::fs::create_dir_all(version_dir.join("payload")).expect("payload");
    std::fs::write(version_dir.join("payload/icon.svg"), b"<svg/>").expect("icon");
    let manifest = json!({
        "schema": 1,
        "id": "demo",
        "name": "demo",
        "version": "1.0.0",
        "desc": "icon test",
        "platform": crate::platform::target(),
        "protocol": 1,
        "exec": {"path": "payload/demo", "ready": "exec"},
        "icons": {"svg": "payload/icon.svg"}
    });
    std::fs::write(version_dir.join("manifest.json"), manifest.to_string()).expect("manifest");
    std::fs::write(directory.join("current"), b"1.0.0\n").expect("current");

    let summary = project_service(
        &json!({"summary": {"id": "demo", "kind": "plugin"}}),
        &config.paths,
    )
    .expect("summary");
    assert_eq!(summary["icon"], "/api/v1/plugins/demo/icon");

    let face = ApiFace::new(
        config.clone(),
        lan(),
        Arc::new(ConsoleHub::new()),
        host_events(),
    );
    let response = face.plugin_icon_rpc("demo");
    assert_eq!(response.status, 200);
    assert_eq!(response.content_type, "image/svg+xml");
    assert_eq!(response.body, b"<svg/>");
    assert_eq!(
        response.headers,
        vec![
            ("Cache-Control".to_string(), "no-cache".to_string()),
            ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
        ]
    );
    assert_eq!(face.plugin_icon_rpc("missing").status, 404);
}

#[test]
fn a_plugin_summary_names_its_root_by_position() {
    let mut paths = crate::platform::paths::Paths::under(std::path::Path::new("/svcd-unit"));
    paths.plugin_roots = vec![
        std::path::PathBuf::from("/svcd-unit/data/plugins"),
        std::path::PathBuf::from("/svcd-unit/card/plugins"),
    ];
    let summary = |install_dir: &str| {
        project_service(
            &json!({
                "summary": { "id": "demo", "kind": "plugin", "installDir": install_dir }
            }),
            &paths,
        )
        .expect("summary")
    };

    assert_eq!(
        summary("/svcd-unit/data/plugins/demo")["installRootIndex"],
        1
    );
    assert_eq!(
        summary("/svcd-unit/card/plugins/demo")["installRootIndex"],
        2
    );
    // A directory no configured root holds carries no position: the row falls
    // back to the id alone.
    assert!(summary("/elsewhere/demo").get("installRootIndex").is_none());
    // A core service has no install directory at all.
    let core = project_service(
        &json!({ "summary": { "id": "svcd", "kind": "core" } }),
        &paths,
    )
    .expect("summary");
    assert!(core.get("installRootIndex").is_none());

    // Nested roots: the specific one wins even though the parent is listed
    // first, so `/data` cannot claim every plugin under `/data/plugins`.
    paths.plugin_roots = vec![
        std::path::PathBuf::from("/svcd-unit/data"),
        std::path::PathBuf::from("/svcd-unit/data/plugins"),
    ];
    let nested = project_service(
        &json!({
            "summary": {
                "id": "demo",
                "kind": "plugin",
                "installDir": "/svcd-unit/data/plugins/demo"
            }
        }),
        &paths,
    )
    .expect("summary");
    assert_eq!(nested["installRootIndex"], 2);
}

#[test]
fn a_public_face_route_skips_transport_auth() {
    use crate::server::auth::lan::AuthKind;
    use crate::server::http::{route_face_request, Face};

    let bind = "127.0.0.1:0".parse().expect("bind");
    let lan = Arc::new(Mutex::new(Lan::new(bind, bind, true, Some("hash".into()))));
    let face = ApiFace::new(
        test_config("face-unit"),
        lan.clone(),
        Arc::new(ConsoleHub::new()),
        host_events(),
    );

    assert!(face.route("POST", "/login").expect("route").public);
    let login = http::Head {
        method: "POST".into(),
        path: "/login".into(),
        version: "HTTP/1.1".into(),
        headers: Vec::new(),
    };
    let remote = "192.168.5.10".parse().expect("peer");
    let prepared = route_face_request(&face, &login, &lan, remote)
        .expect("a public route must not fail authentication")
        .expect("the face claims login");
    assert_eq!(prepared.request.principal, AuthKind::None);

    let protected = http::Head {
        method: "GET".into(),
        path: "/api/v1/auth".into(),
        version: "HTTP/1.1".into(),
        headers: Vec::new(),
    };
    assert!(
        route_face_request(&face, &protected, &lan, remote).is_err(),
        "a protected route still requires a principal from a remote peer"
    );
    assert_eq!(
        route_face_request(&face, &protected, &lan, "127.0.0.1".parse().expect("peer"))
            .expect("loopback route")
            .expect("the face claims the protected route")
            .request
            .principal,
        AuthKind::None,
        "a loopback peer stays local even when the bind requires auth"
    );
}
#[test]
fn a_probe_row_reports_the_measured_value_unless_the_document_states_one() {
    assert_eq!(
        super::settings::probe_reported(None, Some(512)),
        serde_json::json!(512),
        "an unstated probe row shows what this process measured"
    );
    assert_eq!(
        super::settings::probe_reported(Some(64), Some(512)),
        serde_json::json!(64),
        "a stated value wins over the probe"
    );
    assert_eq!(
        super::settings::probe_reported(None, None),
        serde_json::Value::Null,
        "an unreadable probe stays unknown, not zero"
    );
}

/// #298: the editor's first row is the default install root and only that row
/// is marked default. With `plugins_dir` unset the list is exactly
/// `<data_dir>/plugins`, which is what the console shows.
#[test]
fn the_plugin_root_editor_lists_the_default_root_first() {
    let temp = crate::platform::test_support::TempDir::new();
    let unset = Paths::under(&temp.0);
    let rows = super::settings::plugin_root_rows(&unset);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0]["path"],
        serde_json::json!(unset.data_dir.join("plugins").to_string_lossy()),
        "an unset list is the single <data_dir>/plugins root"
    );
    assert_eq!(rows[0]["default"], serde_json::json!(true));

    let mut paths = Paths::under(&temp.0);
    let card = temp.0.join("card/plugins");
    paths.plugin_roots = vec![paths.data_dir.join("plugins"), card.clone()];
    let rows = super::settings::plugin_root_rows(&paths);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["default"], serde_json::json!(true));
    assert_eq!(rows[1]["path"], serde_json::json!(card.to_string_lossy()));
    assert_eq!(rows[1]["default"], serde_json::json!(false));
}

/// A root is occupied when a plugin is on it now *or* when the location index
/// remembers one there; only the second case survives a pulled card, which is
/// exactly the case the settings screen must not let an operator delete.
#[test]
fn a_root_that_still_holds_plugins_cannot_be_dropped() {
    let temp = crate::platform::test_support::TempDir::new();
    let internal = temp.0.join("data/plugins");
    let card = temp.0.join("card/plugins");
    let empty = temp.0.join("spare/plugins");
    for root in [&internal, &card, &empty] {
        std::fs::create_dir_all(root).expect("root");
    }
    let demo = internal.join("demo");
    std::fs::create_dir_all(demo.join("1.0.0")).expect("version dir");
    std::fs::write(demo.join("current"), "1.0.0").expect("current");
    let mut paths = Paths::under(&temp.0);
    paths.plugin_roots = vec![internal.clone(), card.clone(), empty.clone()];
    crate::platform::locations::record(&paths, "weather", &card).expect("record");

    let rows = super::settings::plugin_root_rows(&paths);
    assert_eq!(rows[0]["pluginIds"], serde_json::json!(["demo"]));
    assert_eq!(rows[1]["pluginIds"], serde_json::json!(["weather"]));

    let all: Vec<std::path::PathBuf> = vec![internal.clone(), card.clone(), empty.clone()];
    assert!(
        super::settings::removed_with_plugins(&paths, &all).is_none(),
        "keeping every root is never refused"
    );

    let on_disk = super::settings::removed_with_plugins(&paths, &[card.clone(), empty.clone()])
        .expect("demo lives on the internal root");
    assert!(on_disk.contains("demo"), "{on_disk}");
    assert!(on_disk.contains("still holds 1 plugin"), "{on_disk}");

    let index_only =
        super::settings::removed_with_plugins(&paths, &[internal.clone(), empty.clone()])
            .expect("weather is recorded on the card");
    assert!(
        index_only.contains("weather"),
        "an unmounted root keeps its plugins: {index_only}"
    );

    assert!(
        super::settings::removed_with_plugins(&paths, &[internal.clone(), card.clone()]).is_none(),
        "an empty root may be dropped"
    );
}

/// The settings screen reads `effective` for every document key; a key with no
/// arm projects `null`, and the screen renders a null toggle as "on". Every
/// boolean key must therefore project a real bool, or a default-off key such as
/// `vendor_login` shows up as enabled.
#[test]
fn every_bool_key_projects_a_boolean_value() {
    let config = test_config("settings-effective-bools");
    for entry in crate::platform::config_doc::conf_keys() {
        if entry.kind != crate::platform::config_doc::Kind::Bool {
            continue;
        }
        let value = super::settings::effective(&config, entry.key, None);
        assert!(
            value.is_boolean(),
            "{} projects {value} instead of a bool",
            entry.key
        );
    }
}

/// `vendor_login` defaults to false and follows the document when set.
#[test]
fn vendor_login_projects_the_document_value() {
    let paths = Paths::under(
        &crate::platform::test_support::temp_dir().join("svcd-vendor-login-projection"),
    );
    let settings = crate::platform::settings::Settings::default();
    let off = Config::with_paths(settings.clone(), None, paths.clone());
    assert_eq!(
        super::settings::effective(&off, "vendor_login", None),
        json!(false)
    );

    let mut settings = settings;
    settings.vendor_login = true;
    let on = Config::with_paths(settings, None, paths);
    assert_eq!(
        super::settings::effective(&on, "vendor_login", None),
        json!(true)
    );
}

#[test]
fn install_jobs_route_rejects_bad_input_and_starts_empty() {
    fn authorized(method: &str, path: &str, body: Vec<u8>) -> Request {
        let mut request = request(method, path);
        request.principal = AuthKind::Bearer;
        request.headers = vec![("Content-Type".into(), "application/json".into())];
        request.body = body;
        request
    }

    fn response(face: &ApiFace, request: Request) -> Response {
        let (slot, done) = CompletionSlot::new("install jobs test");
        face.handle(request, done);
        let Some(Exchange::Response(response)) = slot.take() else {
            panic!("install jobs must answer in memory");
        };
        response
    }

    let face = face();
    let listing = response(&face, authorized("GET", "/api/v1/installs", Vec::new()));
    assert_eq!(listing.status, 200);
    let body: Value = serde_json::from_slice(&listing.body).expect("json");
    assert_eq!(body["jobs"], json!([]));

    for (method, path) in [
        ("GET", "/api/v1/installs/999"),
        ("DELETE", "/api/v1/installs/999"),
    ] {
        let missing = response(&face, authorized(method, path, Vec::new()));
        assert_eq!(missing.status, 404, "{method} {path}");
    }

    let empty = response(
        &face,
        authorized("POST", "/api/v1/installs", b"{}".to_vec()),
    );
    assert_eq!(empty.status, 400);

    let zero = response(
        &face,
        authorized(
            "POST",
            "/api/v1/installs",
            serde_json::to_vec(&json!({
                "source": "catalog",
                "id": "demo",
                "name": "demo",
                "version": "1.0.0",
                "platform": crate::platform::target(),
                "size": 0,
            }))
            .expect("json"),
        ),
    );
    assert_eq!(zero.status, 400);

    let refused = response(
        &face,
        authorized(
            "POST",
            "/api/v1/installs",
            serde_json::to_vec(&json!({
                "source": "catalog",
                "id": "demo",
                "name": "demo",
                "version": "1.0.0",
                "platform": crate::platform::target(),
                "size": u64::MAX,
            }))
            .expect("json"),
        ),
    );
    assert_eq!(
        refused.status,
        507,
        "{}",
        String::from_utf8_lossy(&refused.body)
    );
    let body: Value = serde_json::from_slice(&refused.body).expect("json");
    assert_eq!(body["error"]["code"], "insufficient_space");
    assert_eq!(body["error"]["data"]["need"], json!(u64::MAX));
}

#[test]
fn orchestration_routes_are_registered_with_the_console_contract() {
    let face = face();
    for (method, path) in [
        ("GET", "/api/v1/flows"),
        ("GET", "/api/v1/flows/logs"),
        ("GET", "/api/v1/flows/targets"),
        ("GET", "/api/v1/flows/demo/definition"),
        ("DELETE", "/api/v1/flows/demo"),
        ("DELETE", "/api/v1/flows/demo/runs"),
        ("DELETE", "/api/v1/flows/logs"),
        ("GET", "/api/v1/runs"),
        ("GET", "/api/v1/runs/r-1"),
        ("GET", "/api/v1/runs/r-1/input"),
        ("DELETE", "/api/v1/runs"),
        ("DELETE", "/api/v1/runs/r-1"),
        ("GET", "/api/v1/flow/requests"),
        ("GET", "/api/v1/flow/requests/q-1"),
    ] {
        let route = face
            .route(method, path)
            .unwrap_or_else(|| panic!("{method} {path} is not routed"));
        assert_eq!(route.dispatch, Dispatch::Blocking, "{method} {path}");
        assert_eq!(route.body, BodyPolicy::Empty, "{method} {path}");
    }
    for (method, path) in [
        ("POST", "/api/v1/flows/validate"),
        ("PUT", "/api/v1/flows/demo/definition"),
        ("PUT", "/api/v1/flows/demo/armed"),
        ("POST", "/api/v1/runs"),
        ("POST", "/api/v1/runs/r-1/cancel"),
        ("POST", "/api/v1/runs/r-1/pause"),
        ("POST", "/api/v1/runs/r-1/continue"),
        ("POST", "/api/v1/runs/r-1/compact"),
        ("POST", "/api/v1/runs/r-1/submit"),
        ("POST", "/api/v1/runs/r-1/approve"),
        ("POST", "/api/v1/runs/r-1/signal"),
        ("POST", "/api/v1/runs/r-1/recover"),
        ("POST", "/api/v1/flow/requests/answer"),
    ] {
        let route = face
            .route(method, path)
            .unwrap_or_else(|| panic!("{method} {path} is not routed"));
        assert_eq!(route.dispatch, Dispatch::Blocking, "{method} {path}");
        assert!(
            matches!(route.body, BodyPolicy::Buffered { .. }),
            "{method} {path}"
        );
    }
    // 两条 SSE：编排页快照与一条 run 的事件流，都在 server loop 上流式写出。
    for path in ["/api/v1/flows/events", "/api/v1/runs/r-1/events"] {
        let route = face.route("GET", path).expect("SSE route");
        assert_eq!(route.dispatch, Dispatch::Inline, "{path}");
        assert!(matches!(route.body, BodyPolicy::Streamed), "{path}");
    }
}

/// 不带定义的 validate 在碰到 daemon 之前就答掉：控制台要能分开"请求不合法"与
/// "定义被拒"，只有后者是 200 + `ok: false`。
#[cfg(feature = "flow")]
#[test]
fn flow_validate_rejects_a_body_that_is_not_a_definition() {
    let face = face();
    let route = face
        .route("POST", "/api/v1/flows/validate")
        .expect("validate route");
    for body in [&b""[..], b"not json", b"[]"] {
        let mut call = request("POST", "/api/v1/flows/validate");
        call.body = body.to_vec();
        let exchange =
            dispatch_blocking_now(&face, &route, call, face.config.limits.control_timeout)
                .unwrap_or_else(|error| panic!("dispatch: {error:?}"));
        let Exchange::Response(response) = exchange else {
            panic!("validate must answer with a memory response");
        };
        assert_eq!(
            response.status,
            400,
            "body: {:?}",
            String::from_utf8_lossy(body)
        );
    }
}

#[cfg(feature = "flow")]
#[test]
fn flow_request_params_project_filters_and_answer_bodies() {
    use super::flow::{request_answer_params, request_list_params};

    let params = request_list_params(
        "run=r-1&flow=demo&kind=question&provider=agent&status=pending&deadline=1234&work_unit_id=w-1&cursor=cur-1&limit=5",
    )
    .expect("合法查询");
    assert_eq!(
        params,
        json!({
            "run": "r-1",
            "flow": "demo",
            "kind": "question",
            "provider": "agent",
            "status": "pending",
            "deadline": 1234,
            "work_unit_id": "w-1",
            "cursor": "cur-1",
            "limit": 5
        })
    );
    assert_eq!(
        request_list_params("deadline=true").expect("布尔 deadline")["deadline"],
        json!(true)
    );
    assert_eq!(
        request_list_params("deadline=false").expect("布尔 deadline")["deadline"],
        json!(false)
    );
    assert!(request_list_params("deadline=tomorrow").is_err());
    assert!(request_list_params("limit=0").is_err());
    assert!(request_list_params("limit=1001").is_err());

    let body = json!({
        "run": "r-1",
        "group_id": "g-1",
        "request_id": "q-1",
        "submission_id": "sub-1",
        "answers": {"q-1": "yes"},
        "unknown": true
    });
    assert_eq!(
        request_answer_params(&body),
        json!({
            "run": "r-1",
            "group_id": "g-1",
            "request_id": "q-1",
            "submission_id": "sub-1",
            "answers": {"q-1": "yes"}
        }),
        "回答体只投影控制方法认得的键"
    );
}

/// operator 的 Request 路由是控制方法的薄投影：过滤与游标到达
/// `flow.requests.list`，答案体到达 `flow.requests.answer`，list/get 回 200、
/// answer 回 202。
///
/// 只在 Unix 跑：这里的假控制服务用 `spawn_control_only`，它本身是 Unix-only；
/// Windows 的控制管道由 HTTP server 循环持有，没有独立的停止句柄，Windows 上
/// 的投影由真实 daemon 的 HTTP/MCP 夹具测试覆盖。
#[cfg(all(feature = "flow", unix))]
#[test]
fn flow_request_routes_project_to_the_operator_control_methods() {
    let config = test_config("face-requests");
    std::fs::create_dir_all(config.paths.control_dir()).expect("控制目录");
    let (sender, receiver) =
        std::sync::mpsc::sync_channel::<crate::wire::control::channel::PendingCall>(8);
    let seen = Arc::new(Mutex::new(Vec::<Value>::new()));
    let captured = Arc::clone(&seen);
    let responder = std::thread::spawn(move || {
        for call in receiver {
            let value: Value = serde_json::from_str(&call.line).expect("控制请求");
            let id = value.get("id").cloned();
            let method = value["method"].as_str().unwrap_or("").to_string();
            let result = match method.as_str() {
                "flow.requests.list" => json!({
                    "requests": [{"id": "q-1", "run_id": "r-1"}],
                    "next": "cursor-2"
                }),
                "flow.requests.get" => json!({"id": "q-1", "run_id": "r-1"}),
                "flow.requests.answer" => json!({
                    "accepted": true,
                    "run_id": "r-1",
                    "group_id": "g-1",
                    "submission_id": "sub-1"
                }),
                other => panic!("意外的控制方法 {other}"),
            };
            captured.lock().expect("记录请求").push(value);
            call.reply.send(crate::wire::message::rpc::to_line(
                &crate::wire::message::rpc::ok(id, result),
            ));
        }
    });
    let control = crate::wire::control::channel::bind_server(
        config.paths.control_dir(),
        sender,
        Arc::new(crate::platform::host::wake::Wake::new()),
        64 * 1024,
    )
    .expect("控制通道");
    let server = crate::server::control::spawn_control_only(
        control,
        Arc::new(crate::platform::limits::test_default()),
    )
    .expect("控制服务");
    let face = ApiFace::new(config, lan(), Arc::new(ConsoleHub::new()), host_events());
    let dispatch = |method: &str, path: &str, body: &[u8]| -> Response {
        let route = face.route(method, path).expect("路由");
        let mut call = request(method, path);
        call.body = body.to_vec();
        match dispatch_blocking_now(&face, &route, call, face.config.limits.control_timeout)
            .expect("分发")
        {
            Exchange::Response(response) => response,
            _ => panic!("Request 路由应在内存中应答"),
        }
    };

    let listing = dispatch(
        "GET",
        "/api/v1/flow/requests?run=r-1&flow=demo&kind=question&provider=agent&status=pending&deadline=1234&work_unit_id=w-1&cursor=cur-1&limit=5",
        b"",
    );
    assert_eq!(listing.status, 200);
    let body: Value = serde_json::from_slice(&listing.body).expect("JSON");
    assert_eq!(body["requests"][0]["id"], "q-1");
    assert_eq!(body["next"], "cursor-2");
    let first = seen.lock().expect("已记录")[0].clone();
    assert_eq!(first["method"], "flow.requests.list");
    assert_eq!(
        first["params"],
        json!({
            "run": "r-1",
            "flow": "demo",
            "kind": "question",
            "provider": "agent",
            "status": "pending",
            "deadline": 1234,
            "work_unit_id": "w-1",
            "cursor": "cur-1",
            "limit": 5
        })
    );

    let boolean = dispatch("GET", "/api/v1/flow/requests?deadline=true", b"");
    assert_eq!(boolean.status, 200);
    assert_eq!(
        seen.lock().expect("已记录").last().expect("已捕获")["params"]["deadline"],
        json!(true)
    );
    let invalid = dispatch("GET", "/api/v1/flow/requests?deadline=tomorrow", b"");
    assert_eq!(invalid.status, 400);
    assert!(String::from_utf8_lossy(&invalid.body).contains("deadline"));
    let invalid = dispatch("GET", "/api/v1/flow/requests?limit=0", b"");
    assert_eq!(invalid.status, 400);
    assert!(String::from_utf8_lossy(&invalid.body).contains("limit"));

    let detail = dispatch("GET", "/api/v1/flow/requests/q-1?run=r-1", b"");
    assert_eq!(detail.status, 200);
    let last = seen.lock().expect("已记录").last().expect("已捕获").clone();
    assert_eq!(last["method"], "flow.requests.get");
    assert_eq!(last["params"], json!({"id": "q-1", "run": "r-1"}));

    let answer = dispatch(
        "POST",
        "/api/v1/flow/requests/answer",
        &serde_json::to_vec(&json!({
            "run": "r-1",
            "group_id": "g-1",
            "submission_id": "sub-1",
            "answers": {"q-1": "yes"}
        }))
        .expect("回答体"),
    );
    assert_eq!(answer.status, 202);
    let last = seen.lock().expect("已记录").last().expect("已捕获").clone();
    assert_eq!(last["method"], "flow.requests.answer");
    assert_eq!(
        last["params"],
        json!({
            "run": "r-1",
            "group_id": "g-1",
            "submission_id": "sub-1",
            "answers": {"q-1": "yes"}
        })
    );

    server.shutdown();
    responder.join().expect("应答线程");
}

/// The console hides its 编排 tab when `GET /api/v1/flows` answers 404, so an
/// http-only build must answer 404 instead of dropping the route (a routing
/// hole would be a 404 too, but the method miss would be a 405).
#[cfg(not(feature = "flow"))]
#[test]
fn orchestration_routes_answer_404_without_the_feature() {
    let face = face();
    for (method, path) in [
        ("GET", "/api/v1/flows"),
        ("GET", "/api/v1/flows/logs"),
        ("GET", "/api/v1/flows/targets"),
        ("POST", "/api/v1/flows/validate"),
        ("GET", "/api/v1/flows/demo/definition"),
        ("PUT", "/api/v1/flows/demo/definition"),
        ("PUT", "/api/v1/flows/demo/armed"),
        ("DELETE", "/api/v1/flows/demo"),
        ("DELETE", "/api/v1/flows/demo/runs"),
        ("DELETE", "/api/v1/flows/logs"),
        ("POST", "/api/v1/runs"),
        ("GET", "/api/v1/runs"),
        ("GET", "/api/v1/runs/r-1"),
        ("GET", "/api/v1/runs/r-1/input"),
        ("DELETE", "/api/v1/runs"),
        ("DELETE", "/api/v1/runs/r-1"),
        ("POST", "/api/v1/runs/r-1/cancel"),
        ("POST", "/api/v1/runs/r-1/pause"),
        ("POST", "/api/v1/runs/r-1/continue"),
        ("POST", "/api/v1/runs/r-1/compact"),
        ("POST", "/api/v1/runs/r-1/submit"),
        ("POST", "/api/v1/runs/r-1/approve"),
        ("POST", "/api/v1/runs/r-1/signal"),
        ("POST", "/api/v1/runs/r-1/recover"),
        ("GET", "/api/v1/flow/requests"),
        ("GET", "/api/v1/flow/requests/q-1"),
        ("POST", "/api/v1/flow/requests/answer"),
    ] {
        let route = face
            .route(method, path)
            .unwrap_or_else(|| panic!("{method} {path} is not routed"));
        let exchange = dispatch_blocking_now(
            &face,
            &route,
            request(method, path),
            face.config.limits.control_timeout,
        )
        .unwrap_or_else(|error| panic!("{method} {path}: {error:?}"));
        let Exchange::Response(response) = exchange else {
            panic!("{method} {path} must answer with a memory response");
        };
        assert_eq!(response.status, 404, "{method} {path}");
    }
}

#[test]
fn a_host_managed_core_summary_carries_its_installed_size() {
    let config = test_config("face-core-size");
    let directory = config.paths.cores_dir.join("unit-test-core");
    let version_dir = directory.join("1.0.0");
    std::fs::create_dir_all(&version_dir).expect("version dir");
    let digest = "0".repeat(64);
    let manifest = |id: &str| {
        json!({
            "schema": 1,
            "id": id,
            "name": id,
            "version": "1.0.0",
            "desc": "size test",
            "platform": crate::platform::target(),
            "protocol": 1,
            "exec": {"path": "payload/demo", "ready": "exec"},
            "files": [
                {"path": "payload/demo", "size": 1200, "sha256": &digest, "mode": 493},
                {"path": "payload/data", "size": 300, "sha256": &digest, "mode": 420}
            ]
        })
    };
    std::fs::write(
        version_dir.join("manifest.json"),
        manifest("unit-test-core").to_string(),
    )
    .expect("manifest");
    std::fs::write(directory.join("current"), "1.0.0\n").expect("current");

    // The producer writes `<cores>/<id>` as `installDir` and the version beside
    // it; the projection must read exactly that pair.
    let status = json!({
        "summary": {
            "id": "unit-test-core",
            "kind": "core",
            "version": "1.0.0",
            "installDir": directory
        }
    });
    let summary = project_service(&status, &config.paths).expect("summary");
    assert_eq!(summary["hostManaged"], true);
    assert_eq!(
        summary["size"], 1500,
        "the system components list shows the installed payload size: {summary}"
    );

    // A core whose manifest is gone still lists; it just has no size.
    std::fs::remove_file(version_dir.join("manifest.json")).expect("remove manifest");
    let summary = project_service(&status, &config.paths).expect("summary");
    assert!(
        summary.get("size").is_none(),
        "an unreadable manifest must not invent a size: {summary}"
    );

    // Ordinary plugins stay size-free even when their manifest is readable.
    let plugin_dir = config.paths.default_plugin_root().join("demo");
    std::fs::create_dir_all(plugin_dir.join("1.0.0")).expect("plugin dir");
    std::fs::write(
        plugin_dir.join("1.0.0/manifest.json"),
        manifest("demo").to_string(),
    )
    .expect("plugin manifest");
    std::fs::write(plugin_dir.join("current"), "1.0.0\n").expect("plugin current");
    let plugin = json!({
        "summary": {
            "id": "demo",
            "kind": "plugin",
            "version": "1.0.0",
            "installDir": plugin_dir
        }
    });
    let summary = project_service(&plugin, &config.paths).expect("summary");
    assert!(summary.get("size").is_none(), "{summary}");
}
