//! Schema-driven config form over the real HTTP surface.

use super::*;

#[test]
fn schema_form_round_trips_and_rejects_bad_values() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[51; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let schema = r#"{
        "schema": 1,
        "title": "面板",
        "format": "json",
        "fields": [
            {"key": "bind", "label": "监听地址", "type": "string", "required": true},
            {"key": "mode", "type": "enum", "options": ["fast", "slow"], "default": "slow"},
            {"key": "verbose", "type": "bool"}
        ]
    }"#;
    let package = schema_plugin_bundle(
        &key,
        "schema-demo",
        br#"{"bind":"old","verbose":false}"#,
        schema.as_bytes(),
    );
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();

    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let form = raw_request(&address, "GET", "/api/v1/config/schema-demo/form", "", b"");
    assert_eq!(form.status, 200, "{}", String::from_utf8_lossy(&form.body));
    let body = json_body(&form);
    assert_eq!(body["available"], true);
    assert_eq!(body["format"], "json");
    assert_eq!(body["values"]["bind"], "old");
    assert_eq!(body["values"]["verbose"], false);
    assert_eq!(body["schema"]["title"], "面板");

    let saved = raw_request(
        &address,
        "PUT",
        "/api/v1/config/schema-demo/form",
        "application/json",
        br#"{"values":{"bind":"new","verbose":true}}"#,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    assert_eq!(json_body(&saved)["changed"], 2);
    let raw = raw_request(&address, "GET", "/api/v1/config/schema-demo", "", b"");
    let text = String::from_utf8_lossy(&raw.body);
    assert!(text.contains("\"bind\": \"new\""), "{text}");
    assert!(text.contains("\"verbose\": true"), "{text}");
    assert!(
        !text.contains("\"mode\""),
        "defaults are not materialized: {text}"
    );

    let missing = raw_request(
        &address,
        "PUT",
        "/api/v1/config/schema-demo/form",
        "application/json",
        br#"{"values":{"bind":""}}"#,
    );
    assert_eq!(
        missing.status,
        400,
        "{}",
        String::from_utf8_lossy(&missing.body)
    );
    let body = json_body(&missing);
    assert_eq!(body["error"]["fields"][0]["kind"], "required");

    let bad_type = raw_request(
        &address,
        "PUT",
        "/api/v1/config/schema-demo/form",
        "application/json",
        br#"{"values":{"bind":1}}"#,
    );
    assert_eq!(
        bad_type.status,
        400,
        "{}",
        String::from_utf8_lossy(&bad_type.body)
    );
    let body = json_body(&bad_type);
    assert_eq!(body["error"]["fields"][0]["kind"], "type");
}

#[test]
fn a_plugin_without_a_schema_keeps_the_raw_endpoint_and_hides_the_form() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[52; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let package = plugin_bundle(&key, "plain-demo", "1.0.0", Some(b"raw config\n"), false);
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let form = raw_request(&address, "GET", "/api/v1/config/plain-demo/form", "", b"");
    assert_eq!(form.status, 404, "{}", String::from_utf8_lossy(&form.body));
    let raw = raw_request(&address, "GET", "/api/v1/config/plain-demo", "", b"");
    assert_eq!(raw.status, 200);
    assert_eq!(raw.body, b"raw config\n");
}

#[test]
fn a_toml_form_reads_and_writes_tables_without_touching_comments() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[53; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let schema = r#"{
        "schema": 1,
        "title": "动态 DNS",
        "format": "toml",
        "fields": [
            {"key": "scheduler.cron", "type": "string"},
            {"key": "detect.0.url", "type": "string"},
            {"key": "provider.0.zone", "type": "string"}
        ]
    }"#;
    let config = br#"# keep
[scheduler]
cron = "0 */5 * * * *" # keep

[[detect]]
url = "https://ipinfo.io/ip"
"#;
    let package = schema_plugin_bundle(&key, "toml-demo", config, schema.as_bytes());
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let form = raw_request(&address, "GET", "/api/v1/config/toml-demo/form", "", b"");
    assert_eq!(form.status, 200, "{}", String::from_utf8_lossy(&form.body));
    let body = json_body(&form);
    assert_eq!(body["available"], true);
    assert_eq!(body["format"], "toml");
    assert_eq!(body["values"]["scheduler"]["cron"], "0 */5 * * * *");
    assert_eq!(body["values"]["detect"][0]["url"], "https://ipinfo.io/ip");

    let saved = raw_request(
        &address,
        "PUT",
        "/api/v1/config/toml-demo/form",
        "application/json",
        br#"{"values":{"scheduler.cron":"0 */10 * * * *","provider.0.zone":"example.com"}}"#,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/toml-demo", "", b"");
    let text = String::from_utf8_lossy(&raw.body);
    assert!(text.contains("# keep"), "{text}");
    assert!(text.contains("cron = \"0 */10 * * * *\" # keep"), "{text}");
    assert!(text.contains("[[provider]]"), "{text}");
    assert!(text.contains("zone = \"example.com\""), "{text}");

    let nested = raw_request(
        &address,
        "PUT",
        "/api/v1/config/toml-demo/form",
        "application/json",
        br#"{"values":{"provider":[{"zone":"a.example"},{"zone":"b.example"}]}}"#,
    );
    assert_eq!(
        nested.status,
        200,
        "{}",
        String::from_utf8_lossy(&nested.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/toml-demo", "", b"");
    let text = String::from_utf8_lossy(&raw.body);
    assert_eq!(text.matches("[[provider]]").count(), 2, "{text}");
    assert!(text.contains("zone = \"a.example\""), "{text}");
    assert!(text.contains("# keep"), "{text}");

    let shrink = raw_request(
        &address,
        "PUT",
        "/api/v1/config/toml-demo/form",
        "application/json",
        br#"{"values":{"provider":[{"zone":"c.example"}]}}"#,
    );
    assert_eq!(
        shrink.status,
        200,
        "{}",
        String::from_utf8_lossy(&shrink.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/toml-demo", "", b"");
    let text = String::from_utf8_lossy(&raw.body);
    assert_eq!(text.matches("[[provider]]").count(), 1, "{text}");
    assert!(text.contains("zone = \"c.example\""), "{text}");
}

#[test]
fn a_v2_schema_array_round_trips_and_enforces_min_items() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[54; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let schema = r#"{
        "schema": 2,
        "format": "toml",
        "definitions": {
            "Provider": {
                "type": "object",
                "fields": [
                    {"key": "zone", "label": "根域名", "type": "string", "required": true}
                ]
            }
        },
        "fields": [
            {"key": "provider", "label": "服务商", "type": "array", "minItems": 1,
             "titleKey": "zone", "items": {"ref": "Provider"}}
        ]
    }"#;
    let package = schema_plugin_bundle(&key, "v2-demo", b"# empty\n", schema.as_bytes());
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let form = raw_request(&address, "GET", "/api/v1/config/v2-demo/form", "", b"");
    assert_eq!(form.status, 200, "{}", String::from_utf8_lossy(&form.body));
    let body = json_body(&form);
    assert_eq!(body["available"], true);
    assert!(body["schema"]["fields"][0]["items"].is_object());

    let empty = raw_request(
        &address,
        "PUT",
        "/api/v1/config/v2-demo/form",
        "application/json",
        br#"{"values":{"provider":[]}}"#,
    );
    assert_eq!(
        empty.status,
        400,
        "{}",
        String::from_utf8_lossy(&empty.body)
    );
    assert!(
        String::from_utf8_lossy(&empty.body).contains("至少需要 1 项"),
        "{}",
        String::from_utf8_lossy(&empty.body)
    );

    let blank = raw_request(
        &address,
        "PUT",
        "/api/v1/config/v2-demo/form",
        "application/json",
        br#"{"values":{"provider":[{}]}}"#,
    );
    assert_eq!(
        blank.status,
        400,
        "{}",
        String::from_utf8_lossy(&blank.body)
    );

    let saved = raw_request(
        &address,
        "PUT",
        "/api/v1/config/v2-demo/form",
        "application/json",
        br#"{"values":{"provider":[{"zone":"a.example"},{"zone":"b.example"}]}}"#,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/v2-demo", "", b"");
    let text = String::from_utf8_lossy(&raw.body);
    assert_eq!(text.matches("[[provider]]").count(), 2, "{text}");
    assert!(text.contains("zone = \"a.example\""), "{text}");

    let form = raw_request(&address, "GET", "/api/v1/config/v2-demo/form", "", b"");
    let body = json_body(&form);
    assert_eq!(body["values"]["provider"][1]["zone"], "b.example");
}

#[test]
fn a_v2_multi_field_renders_options_and_round_trips_selected_platforms() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[59; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let schema = r#"{
        "schema": 2,
        "title": "模板工具链",
        "format": "json",
        "fields": [
            {
                "key": "default_platforms",
                "label": "默认目标平台",
                "type": "multi",
                "options": [
                    "x86_64-unknown-linux-musl",
                    "aarch64-unknown-linux-musl",
                    "armv7-unknown-linux-musleabihf",
                    "x86_64-unknown-linux-gnu",
                    "x86_64-pc-windows-msvc",
                    "aarch64-apple-darwin",
                    "x86_64-apple-darwin"
                ]
            }
        ]
    }"#;
    let config = br#"{"default_platforms":["x86_64-pc-windows-msvc"]}"#;
    let package = schema_plugin_bundle(&key, "multi-demo", config, schema.as_bytes());
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let form = raw_request(&address, "GET", "/api/v1/config/multi-demo/form", "", b"");
    assert_eq!(form.status, 200, "{}", String::from_utf8_lossy(&form.body));
    let body = json_body(&form);
    assert_eq!(body["available"], true);
    assert_eq!(body["schema"]["fields"][0]["type"], "multi");
    assert_eq!(
        body["schema"]["fields"][0]["options"]
            .as_array()
            .expect("options")
            .len(),
        7
    );
    assert_eq!(
        body["values"]["default_platforms"],
        serde_json::json!(["x86_64-pc-windows-msvc"])
    );

    let saved = raw_request(
        &address,
        "PUT",
        "/api/v1/config/multi-demo/form",
        "application/json",
        br#"{"values":{"default_platforms":["x86_64-pc-windows-msvc","x86_64-unknown-linux-musl"]}}"#,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/multi-demo", "", b"");
    let text = String::from_utf8_lossy(&raw.body);
    let value: serde_json::Value = serde_json::from_str(&text).expect("json");
    assert_eq!(
        value["default_platforms"],
        serde_json::json!(["x86_64-pc-windows-msvc", "x86_64-unknown-linux-musl"])
    );

    let invalid = raw_request(
        &address,
        "PUT",
        "/api/v1/config/multi-demo/form",
        "application/json",
        br#"{"values":{"default_platforms":["bogus"]}}"#,
    );
    assert_eq!(
        invalid.status,
        400,
        "{}",
        String::from_utf8_lossy(&invalid.body)
    );
    assert_eq!(json_body(&invalid)["error"]["fields"][0]["kind"], "type");
}

#[test]
fn a_v2_nested_array_round_trips_without_dropping_unknown_siblings() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[55; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let schema = r#"{
        "schema": 2,
        "format": "json",
        "definitions": {
            "User": {
                "type": "object",
                "fields": [
                    {"key": "name", "label": "用户名", "type": "string", "required": true},
                    {"key": "password", "label": "密码", "type": "string", "secret": true}
                ]
            },
            "Inbound": {
                "type": "object",
                "fields": [
                    {"key": "type", "type": "enum", "options": ["hysteria2"], "default": "hysteria2"},
                    {"key": "listen_port", "label": "端口", "type": "integer", "required": true, "min": 1, "max": 65535},
                    {"key": "users", "label": "用户", "type": "array", "minItems": 1, "items": {"ref": "User"}},
                    {"key": "tls", "label": "TLS", "type": "object", "fields": [
                        {"key": "enabled", "label": "启用", "type": "bool"},
                        {"key": "alpn", "label": "ALPN", "type": "array", "items": {"type": "string"}}
                    ]}
                ]
            }
        },
        "fields": [
            {"key": "inbounds", "label": "入站", "type": "array", "minItems": 1, "items": {"ref": "Inbound"}}
        ]
    }"#;
    let config = br#"{"inbounds":[{"type":"hysteria2","listen_port":8443,"users":[{"name":"old","password":"p"}],"tls":{"enabled":true,"alpn":["h3"]}}],"outbounds":[{"type":"direct"}]}"#;
    let package = schema_plugin_bundle(&key, "nested-demo", config, schema.as_bytes());
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let form = raw_request(&address, "GET", "/api/v1/config/nested-demo/form", "", b"");
    assert_eq!(form.status, 200, "{}", String::from_utf8_lossy(&form.body));
    let body = json_body(&form);
    assert_eq!(body["available"], true);
    assert_eq!(body["values"]["inbounds"][0]["users"][0]["name"], "old");

    let saved = raw_request(
        &address,
        "PUT",
        "/api/v1/config/nested-demo/form",
        "application/json",
        br#"{"values":{"inbounds":[{"type":"hysteria2","listen_port":9443,"users":[{"name":"a","password":"x"},{"name":"b","password":"y"}],"tls":{"enabled":false,"alpn":["h3","h2"]}}]}}"#,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/nested-demo", "", b"");
    let value: serde_json::Value = serde_json::from_slice(&raw.body).expect("json");
    assert_eq!(value["inbounds"][0]["listen_port"], 9443);
    assert_eq!(
        value["inbounds"][0]["users"]
            .as_array()
            .expect("users")
            .len(),
        2
    );
    assert_eq!(value["inbounds"][0]["users"][1]["name"], "b");
    assert_eq!(value["inbounds"][0]["tls"]["enabled"], false);
    assert_eq!(value["inbounds"][0]["tls"]["alpn"][1], "h2");
    assert_eq!(value["outbounds"][0]["type"], "direct");
}

#[test]
fn saving_one_field_does_not_require_unsubmitted_array_elements() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[56; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let schema = r#"{
        "schema": 2,
        "format": "json",
        "fields": [
            {"key": "name", "label": "名称", "type": "string"},
            {"key": "provider", "label": "服务商", "type": "array", "minItems": 1,
             "items": {"type": "object", "fields": [
                 {"key": "zone", "label": "根域名", "type": "string", "required": true}
             ]}}
        ]
    }"#;
    let config = br#"{"name":"old","provider":[{}]}"#;
    let package = schema_plugin_bundle(&key, "partial-demo", config, schema.as_bytes());
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let saved = raw_request(
        &address,
        "PUT",
        "/api/v1/config/partial-demo/form",
        "application/json",
        br#"{"values":{"name":"new"}}"#,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/partial-demo", "", b"");
    let value: serde_json::Value = serde_json::from_slice(&raw.body).expect("json");
    assert_eq!(value["name"], "new");
    assert_eq!(value["provider"], serde_json::json!([{}]));
}

#[test]
fn a_toml_array_element_with_a_scalar_array_round_trips() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[57; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let schema = r#"{
        "schema": 2,
        "format": "toml",
        "definitions": {
            "Provider": {
                "type": "object",
                "fields": [
                    {"key": "zone", "label": "根域名", "type": "string", "required": true},
                    {"key": "records", "label": "记录", "type": "array",
                     "items": {"type": "string"}}
                ]
            }
        },
        "fields": [
            {"key": "provider", "label": "服务商", "type": "array", "minItems": 1,
             "items": {"ref": "Provider"}}
        ]
    }"#;
    let config = b"[[provider]]\nzone = \"a.example\"\nrecords = [\"@\", \"home\"]\n";
    let package = schema_plugin_bundle(&key, "records-demo", config, schema.as_bytes());
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let form = raw_request(&address, "GET", "/api/v1/config/records-demo/form", "", b"");
    assert_eq!(form.status, 200, "{}", String::from_utf8_lossy(&form.body));
    let body = json_body(&form);
    assert_eq!(body["available"], true);
    assert_eq!(
        body["values"]["provider"][0]["records"],
        serde_json::json!(["@", "home"])
    );

    let saved = raw_request(
        &address,
        "PUT",
        "/api/v1/config/records-demo/form",
        "application/json",
        br#"{"values":{"provider":[{"zone":"b.example","records":["x"]},{"zone":"c.example","records":[]}]}}"#,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/records-demo", "", b"");
    let text = String::from_utf8_lossy(&raw.body);
    assert_eq!(text.matches("[[provider]]").count(), 2, "{text}");
    assert!(text.contains("zone = \"b.example\""), "{text}");
    assert!(text.contains("records = [\"x\"]"), "{text}");
    assert!(text.contains("zone = \"c.example\""), "{text}");
}

#[test]
fn a_yaml_form_reads_and_replaces_sequences() {
    let mut sandbox = Sandbox::new();
    let key = SigningKey::from_bytes(&[58; 32]);
    fs::write(
        sandbox.trust.join("test.pub"),
        pem_from_public(&key.verifying_key().to_bytes()),
    )
    .expect("trust key");
    let schema = r#"{
        "schema": 2,
        "format": "yaml",
        "fields": [{"key": "dns", "type": "object", "fields": [
            {"key": "enable", "type": "bool"},
            {"key": "fake-ip-filter", "type": "array", "items": {"type": "string"}}
        ]}]
    }"#;
    let config = b"dns:\n  enable: true\n  fake-ip-filter:\n    - \"*.lan\"\n    - \"*.local\"\n";
    let package = schema_plugin_bundle(&key, "yaml-seq", config, schema.as_bytes());
    sandbox.start_daemon();
    let address = sandbox.wait_for_http();
    let installed = raw_request(
        &address,
        "POST",
        "/api/v1/plugins",
        "application/octet-stream",
        &package,
    );
    assert_eq!(
        installed.status,
        200,
        "{}",
        String::from_utf8_lossy(&installed.body)
    );

    let form = raw_request(&address, "GET", "/api/v1/config/yaml-seq/form", "", b"");
    assert_eq!(form.status, 200, "{}", String::from_utf8_lossy(&form.body));
    let body = json_body(&form);
    assert_eq!(body["available"], true);
    assert!(body.get("raw").is_none());
    assert_eq!(
        body["values"]["dns"]["fake-ip-filter"],
        serde_json::json!(["*.lan", "*.local"])
    );

    let saved = raw_request(
        &address,
        "PUT",
        "/api/v1/config/yaml-seq/form",
        "application/json",
        br#"{"values":{"dns":{"fake-ip-filter":["*.test","example.lan"]}}}"#,
    );
    assert_eq!(
        saved.status,
        200,
        "{}",
        String::from_utf8_lossy(&saved.body)
    );
    let raw = raw_request(&address, "GET", "/api/v1/config/yaml-seq", "", b"");
    let text = String::from_utf8_lossy(&raw.body);
    assert!(text.contains("enable: true"), "{text}");
    assert!(text.contains("- \"*.test\""), "{text}");
    assert!(text.contains("- example.lan"), "{text}");
    assert!(!text.contains("*.local"), "{text}");
}
