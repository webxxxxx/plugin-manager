#![cfg(test)]

use super::tests::{bundle_options, entries, exec_payload, key_file, write};
use super::*;
use crate::manage::test_support::pem_from_public;
use crate::platform::test_support::TempDir;
use ed25519_dalek::SigningKey;
use serde_json::{json, Value};

const KEY_SEED: u8 = 61;

fn key() -> SigningKey {
    SigningKey::from_bytes(&[KEY_SEED; 32])
}

fn component_exec_path() -> &'static str {
    if cfg!(windows) {
        "payload/bin/agent.exe"
    } else {
        "payload/bin/agent"
    }
}

fn other_platform() -> String {
    let host = crate::platform::target();
    [
        "aarch64-unknown-linux-musl",
        "x86_64-unknown-linux-gnu",
        "x86_64-pc-windows-msvc",
    ]
    .into_iter()
    .find(|candidate| *candidate != host)
    .expect("a target triple different from the host")
    .to_string()
}

fn make_component(
    work: &TempDir,
    key_path: &Path,
    id: &str,
    version: &str,
    platform: Option<&str>,
    capabilities: Value,
    schema: Option<Value>,
) -> PathBuf {
    let source = TempDir::new();
    write(
        source.path(),
        component_exec_path(),
        &exec_payload(b"component"),
        0o755,
    );
    let mut manifest = json!({
        "id": id,
        "name": format!("{id} display"),
        "version": version,
        "desc": "fixture component",
        "capabilities": capabilities,
    });
    if let Some(schema) = schema {
        manifest["config"] = json!("config/config");
        manifest["configSchema"] = json!("config/config.schema.json");
        write(source.path(), "config/config", b"{}", 0o644);
        write(
            source.path(),
            "config/config.schema.json",
            &serde_json::to_vec(&schema).expect("schema"),
            0o644,
        );
    }
    write(
        source.path(),
        "manifest.json",
        &serde_json::to_vec(&manifest).expect("manifest"),
        0o644,
    );
    let out = work.path().join(format!("{id}-{version}.spk"));
    let mut options = bundle_options(source.path(), &out, key_path);
    options.id = Some(id.into());
    options.version = Some(version.into());
    options.platform = platform.map(str::to_string);
    bundle(&options).expect("component bundle");
    out
}

fn app_flow() -> Value {
    json!({
        "ir": "flow/2.0",
        "id": "greet",
        "version": "1.0.0",
        "meta": {"title": "Greeting", "desc": "fixture app flow"},
        "contract": {"input": {"type": "object"}, "output": {"type": "object"}},
        "interface": {},
        "bindings": {"dep-a.echo@1": {"provider": "demoapp"}},
        "graph": {
            "nodes": [{"id": "call", "kind": "task", "uses": "dep-a.echo@1", "in": {}}],
            "edges": []
        }
    })
}

fn make_app(components: &[&Path]) -> TempDir {
    let app = TempDir::new();
    let skeleton = json!({
        "id": "demoapp",
        "name": "Demo App",
        "version": "1.0.0",
        "desc": "fixture composite app",
        "components": [{
            "id": "dep-a",
            "source": {"store": "demo-store", "name": "dep-a"}
        }]
    });
    write(
        app.path(),
        "manifest.json",
        &serde_json::to_vec(&skeleton).expect("skeleton"),
        0o644,
    );
    write(
        app.path(),
        "payload/web/index.html",
        b"<!doctype html><html><body>demo app</body></html>",
        0o644,
    );
    write(
        app.path(),
        "flows/greet.flow.json",
        &serde_json::to_vec(&app_flow()).expect("flow"),
        0o644,
    );
    fs::create_dir_all(app.path().join("components")).expect("components dir");
    for (index, component) in components.iter().enumerate() {
        let target = app
            .path()
            .join("components")
            .join(format!("component-{index}.spk"));
        fs::copy(component, target).expect("copy component");
    }
    app
}

fn inspect_signed(bytes: &[u8]) -> package::Package {
    let pem = pem_from_public(&key().verifying_key().to_bytes());
    package::inspect_bytes_with(bytes, Some(&pem), Path::new(""))
        .expect("inspect composite package")
        .package
}

fn fixture(work: &TempDir) -> (TempDir, PathBuf, Value) {
    let key_path = key_file(work, KEY_SEED);
    let schema = json!({
        "format": "json",
        "title": "Dep A Config",
        "fields": [{"key": "token", "type": "string", "required": true}]
    });
    let dep_a = make_component(
        work,
        &key_path,
        "dep-a",
        "1.2.0",
        None,
        json!([
            {"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "read"},
            {
                "name": "greet",
                "desc": "greet",
                "inputSchema": {"type": "object"},
                "effect": "write",
                "outputSchema": {"type": "object", "properties": {"ok": {"type": "boolean"}}}
            }
        ]),
        Some(schema.clone()),
    );
    let dep_b = make_component(
        work,
        &key_path,
        "dep-b",
        "2.0.0",
        None,
        json!([{"name": "add", "desc": "add", "inputSchema": {"type": "object"}, "effect": "write"}]),
        None,
    );
    let app = make_app(&[&dep_a, &dep_b]);
    (app, key_path, schema)
}

#[test]
fn composite_bundle_builds_thin_and_fat_packages() {
    let work = TempDir::new();
    let (app, key_path, schema) = fixture(&work);

    let thin_out = work.path().join("demoapp-thin.spk");
    let thin_options = bundle_options(app.path(), &thin_out, &key_path);
    let thin_path = bundle(&thin_options).expect("thin bundle");
    let thin_bytes = fs::read(&thin_path).expect("thin bytes");
    let thin = inspect_signed(&thin_bytes);
    let thin_manifest = &thin.manifest;
    assert!(thin_manifest.is_composite());
    assert!(thin_manifest.exec.is_none());
    assert_eq!(thin_manifest.platform, crate::platform::target());
    assert_eq!(thin_manifest.ui.as_ref().expect("ui").kind, "web");
    assert_eq!(thin_manifest.components.len(), 2);
    assert_eq!(thin_manifest.components[0].id, "dep-a");
    assert_eq!(thin_manifest.components[0].version, "1.2.0");
    assert_eq!(thin_manifest.components[1].id, "dep-b");
    assert_eq!(thin_manifest.components[1].version, "2.0.0");
    let component_hashes = [
        package::hex_sha256(
            &fs::read(app.path().join("components/component-0.spk")).expect("dep-a"),
        ),
        package::hex_sha256(
            &fs::read(app.path().join("components/component-1.spk")).expect("dep-b"),
        ),
    ];
    for (reference, expected_sha) in thin_manifest.components.iter().zip(component_hashes) {
        assert_eq!(reference.platform, crate::platform::target());
        assert_eq!(reference.sha256, expected_sha);
        assert!(
            reference.path.is_none(),
            "thin package carries no payload path"
        );
    }
    assert_eq!(
        thin_manifest.components[0].source,
        Some(json!({"store": "demo-store", "name": "dep-a"}))
    );
    assert!(thin_manifest.components[1].source.is_none());
    assert!(thin_manifest
        .files
        .iter()
        .all(|file| !file.path.starts_with("payload/components/")));
    assert!(thin_manifest
        .files
        .iter()
        .all(|file| !file.path.starts_with("components/") && !file.path.starts_with("flows/")));
    assert_eq!(
        thin_manifest
            .files
            .iter()
            .map(|file| file.path.as_str())
            .collect::<Vec<_>>(),
        vec!["payload/web/index.html"]
    );
    let mut capability_names: Vec<&str> = thin_manifest
        .capabilities
        .iter()
        .map(|capability| capability.name.as_str())
        .collect();
    capability_names.sort_unstable();
    assert_eq!(
        capability_names,
        vec!["dep-a.echo", "dep-a.greet", "dep-b.add"]
    );
    let greet = thin_manifest
        .capabilities
        .iter()
        .find(|capability| capability.name == "dep-a.greet")
        .expect("greet capability");
    assert_eq!(
        greet.output_schema,
        Some(json!({"type": "object", "properties": {"ok": {"type": "boolean"}}}))
    );
    let echo = thin_manifest
        .capabilities
        .iter()
        .find(|capability| capability.name == "dep-a.echo")
        .expect("echo capability");
    assert_eq!(
        echo.effect,
        Some(package::CapabilityEffect::Read),
        "outer aggregation keeps the component's declared effect"
    );
    assert_eq!(
        greet.effect,
        Some(package::CapabilityEffect::Write),
        "outer aggregation keeps the component's declared effect"
    );
    assert!(thin_manifest
        .capabilities
        .iter()
        .all(|capability| capability.hook.is_none()));
    assert_eq!(thin_manifest.flows.len(), 1);
    assert_eq!(thin_manifest.flows[0]["id"], "demoapp.greet");
    assert_eq!(thin_manifest.flows[0]["meta"]["title"], "Greeting");
    assert_eq!(
        thin_manifest.flows[0]["bindings"]["dep-a.echo@1"]["provider"],
        "demoapp"
    );
    assert_eq!(thin_manifest.config_tabs.len(), 1);
    assert_eq!(thin_manifest.config_tabs[0].dep, "dep-a");
    assert_eq!(thin_manifest.config_tabs[0].title, "Dep A Config");
    assert_eq!(thin_manifest.config_tabs[0].schema, schema);
    assert!(String::from_utf8_lossy(&thin_bytes).contains("\"capabilities\""));
    assert!(!entries(&thin_bytes)
        .iter()
        .any(|entry| entry.path.ends_with(".spk")));

    let fat_out = work.path().join("demoapp-fat.spk");
    let mut fat_options = bundle_options(app.path(), &fat_out, &key_path);
    fat_options.fat = true;
    let fat_path = bundle(&fat_options).expect("fat bundle");
    let fat_bytes = fs::read(&fat_path).expect("fat bytes");
    let fat = inspect_signed(&fat_bytes);
    let fat_manifest = &fat.manifest;
    assert!(fat_manifest.exec.is_none());
    for (reference, id) in fat_manifest.components.iter().zip(["dep-a", "dep-b"]) {
        assert_eq!(reference.id, id);
        assert_eq!(
            reference.path.as_deref(),
            Some(format!("payload/components/{id}").as_str())
        );
    }
    let paths: Vec<&str> = fat_manifest
        .files
        .iter()
        .map(|file| file.path.as_str())
        .collect();
    assert!(paths.contains(&"payload/components/dep-a/manifest.json"));
    assert!(paths.contains(&"payload/components/dep-a/signature.json"));
    assert!(paths.contains(&"payload/components/dep-a/config/config"));
    assert!(paths.contains(&"payload/components/dep-a/config/config.schema.json"));
    let nested_exec = format!("payload/components/dep-a/{}", component_exec_path());
    assert!(paths.contains(&nested_exec.as_str()), "{paths:?}");
    assert!(paths.contains(&"payload/components/dep-b/manifest.json"));
    let nested_exec_b = format!("payload/components/dep-b/{}", component_exec_path());
    assert!(paths.contains(&nested_exec_b.as_str()), "{paths:?}");
    assert!(paths.contains(&"payload/web/index.html"));
    assert!(!paths.iter().any(|path| path.ends_with(".spk")));
    assert!(!paths.iter().any(|path| path.contains("supervisor")));
    let archives = entries(&fat_bytes);
    let config_entry = archives
        .iter()
        .find(|entry| entry.path == "payload/components/dep-a/config/config")
        .expect("nested config entry");
    let config_data = config_entry.data.as_slice();
    let config_meta = fat_manifest
        .files
        .iter()
        .find(|file| file.path == "payload/components/dep-a/config/config")
        .expect("nested config metadata");
    assert_eq!(config_meta.sha256, package::hex_sha256(config_data));
    assert_eq!(config_meta.size, config_data.len() as u64);

    let mut fat_capabilities: Vec<&str> = fat_manifest
        .capabilities
        .iter()
        .map(|capability| capability.name.as_str())
        .collect();
    fat_capabilities.sort_unstable();
    assert_eq!(
        fat_capabilities,
        vec!["dep-a.echo", "dep-a.greet", "dep-b.add"]
    );
    assert_eq!(fat_manifest.flows, thin_manifest.flows);
    assert_eq!(fat_manifest.config_tabs, thin_manifest.config_tabs);
}

#[test]
fn composite_bundle_preserves_an_explicit_exec_without_requiring_it() {
    let work = TempDir::new();
    let key_path = key_file(&work, KEY_SEED);
    let dep = make_component(
        &work,
        &key_path,
        "dep-a",
        "1.0.0",
        None,
        json!([{"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "write"}]),
        None,
    );
    let app = make_app(&[&dep]);
    write(
        app.path(),
        "payload/bin/outer",
        &exec_payload(b"outer"),
        0o755,
    );
    let manifest_path = app.path().join("manifest.json");
    let mut skeleton: Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("skeleton")).expect("json");
    skeleton["exec"] = json!({"path": "payload/bin/outer", "ready": "notify"});
    fs::write(&manifest_path, serde_json::to_vec(&skeleton).expect("json")).expect("write");
    let out = work.path().join("with-exec.spk");
    let path = bundle(&bundle_options(app.path(), &out, &key_path)).expect("bundle with exec");
    let bytes = fs::read(path).expect("bytes");
    let manifest = inspect_signed(&bytes).manifest;
    assert_eq!(
        manifest.exec.as_ref().expect("exec").path,
        "payload/bin/outer"
    );
}

#[test]
fn composite_bundle_rejects_a_component_for_another_platform() {
    let work = TempDir::new();
    let key_path = key_file(&work, KEY_SEED);
    let other = other_platform();
    let dep = make_component(
        &work,
        &key_path,
        "dep-a",
        "1.0.0",
        Some(&other),
        json!([{"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "write"}]),
        None,
    );
    let app = make_app(&[&dep]);
    let out = work.path().join("mismatch.spk");
    let error =
        bundle(&bundle_options(app.path(), &out, &key_path)).expect_err("platform mismatch");
    assert_eq!(error.problem, Problem::UnsupportedPlatform);
    assert!(error.detail().contains("dep-a"), "{error}");
    assert!(error.detail().contains(&other), "{error}");
    assert!(!out.exists(), "nothing should be written");
}

#[test]
fn composite_bundle_rejects_a_tampered_component_spk() {
    let work = TempDir::new();
    let key_path = key_file(&work, KEY_SEED);
    let dep = make_component(
        &work,
        &key_path,
        "dep-a",
        "1.0.0",
        None,
        json!([{"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "write"}]),
        None,
    );
    let mut bytes = fs::read(&dep).expect("component bytes");
    let payload = exec_payload(b"component");
    let position = bytes
        .windows(payload.len())
        .position(|window| window == payload.as_slice())
        .expect("component payload");
    bytes[position] = payload[0] ^ 0xff;
    fs::write(&dep, bytes).expect("tamper component");
    let app = make_app(&[&dep]);
    let out = work.path().join("tampered.spk");
    let error =
        bundle(&bundle_options(app.path(), &out, &key_path)).expect_err("tampered component");
    assert!(
        error.detail().contains("components/component-0.spk"),
        "{error}"
    );
    assert!(!out.exists());
}

#[test]
fn composite_bundle_requires_each_skeleton_component_to_have_an_spk() {
    let work = TempDir::new();
    let key_path = key_file(&work, KEY_SEED);
    let dep = make_component(
        &work,
        &key_path,
        "dep-a",
        "1.0.0",
        None,
        json!([{"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "write"}]),
        None,
    );
    let app = make_app(&[&dep]);
    let manifest_path = app.path().join("manifest.json");
    let mut skeleton: Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("skeleton")).expect("json");
    skeleton["components"] = json!([
        {"id": "dep-a"},
        {"id": "dep-missing"}
    ]);
    fs::write(&manifest_path, serde_json::to_vec(&skeleton).expect("json")).expect("write");
    let out = work.path().join("missing.spk");
    let error =
        bundle(&bundle_options(app.path(), &out, &key_path)).expect_err("missing component");
    assert!(error.detail().contains("dep-missing"), "{error}");
    assert!(!out.exists());
}

#[test]
fn composite_bundle_rejects_flows_without_fixed_bindings() {
    let work = TempDir::new();
    let key_path = key_file(&work, KEY_SEED);
    let dep = make_component(
        &work,
        &key_path,
        "dep-a",
        "1.0.0",
        None,
        json!([{"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "write"}]),
        None,
    );
    let app = make_app(&[&dep]);
    let flow_path = app.path().join("flows/greet.flow.json");
    let mut flow: Value =
        serde_json::from_slice(&fs::read(&flow_path).expect("flow")).expect("json");
    flow.as_object_mut()
        .expect("flow object")
        .remove("bindings");
    fs::write(&flow_path, serde_json::to_vec(&flow).expect("json")).expect("write");
    let out = work.path().join("unbound.spk");
    let error = bundle(&bundle_options(app.path(), &out, &key_path)).expect_err("missing bindings");
    assert!(error.detail().contains("fixed bindings"), "{error}");
    assert!(!out.exists());
}

#[test]
fn composite_bundle_accepts_a_flow_only_app_without_components() {
    let work = TempDir::new();
    let key_path = key_file(&work, KEY_SEED);
    let app = TempDir::new();
    let skeleton = json!({
        "id": "demoapp",
        "name": "Demo App",
        "version": "1.0.0",
        "desc": "flow-only app",
    });
    write(
        app.path(),
        "manifest.json",
        &serde_json::to_vec(&skeleton).expect("skeleton"),
        0o644,
    );
    write(
        app.path(),
        "payload/web/index.html",
        b"<!doctype html><html><body>flow-only</body></html>",
        0o644,
    );
    write(
        app.path(),
        "flows/greet.flow.json",
        &serde_json::to_vec(&app_flow()).expect("flow"),
        0o644,
    );
    let out = work.path().join("flow-only.spk");
    let path = bundle(&bundle_options(app.path(), &out, &key_path)).expect("flow-only bundle");
    let package = inspect_signed(&fs::read(path).expect("bytes"));
    assert!(package.manifest.is_composite());
    assert!(package.manifest.components.is_empty());
    assert_eq!(package.manifest.flows.len(), 1);
    assert!(package.manifest.exec.is_none());
}

#[test]
fn composite_bundle_rejects_a_stale_skeleton_lock() {
    let work = TempDir::new();
    let key_path = key_file(&work, KEY_SEED);
    let dep = make_component(
        &work,
        &key_path,
        "dep-a",
        "1.0.0",
        None,
        json!([{"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "write"}]),
        None,
    );
    let app = make_app(&[&dep]);
    let manifest_path = app.path().join("manifest.json");
    let mut skeleton: Value =
        serde_json::from_slice(&fs::read(&manifest_path).expect("skeleton")).expect("json");
    skeleton["components"][0]["version"] = json!("9.9.9");
    fs::write(&manifest_path, serde_json::to_vec(&skeleton).expect("json")).expect("write");
    let out = work.path().join("stale.spk");
    let error = bundle(&bundle_options(app.path(), &out, &key_path)).expect_err("stale lock");
    assert!(error.detail().contains("skeleton locks"), "{error}");
    assert!(error.detail().contains("9.9.9"), "{error}");
    assert!(!out.exists());
}
