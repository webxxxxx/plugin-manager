#![cfg(test)]
#![allow(clippy::result_large_err)] // 测试与生产共用 ProblemError 的返回形状，不在测试里另包一层。

use super::*;

use crate::manage::model::hex::hex_sha256;
use crate::manage::test_support::{package_from, test_signing_key, trust_dir};
use serde_json::{json, Value};

fn verify(bytes: &[u8]) -> Result<Package, ProblemError> {
    crate::manage::verify_bytes(bytes, trust_dir())
}

fn file_entry(path: &str, data: &[u8], mode: u32) -> Value {
    json!({"path": path, "size": data.len(), "sha256": hex_sha256(data), "mode": mode})
}

fn outer_files_json(files: &[(String, Vec<u8>, u32)]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|(path, data, mode)| file_entry(path, data, *mode))
            .collect(),
    )
}

fn sign_outer(mut manifest: Value, files: &[(String, Vec<u8>, u32)]) -> Vec<u8> {
    manifest["files"] = outer_files_json(files);
    let manifest_bytes = serde_json::to_vec(&manifest).expect("outer manifest");
    let borrowed: Vec<(&str, Vec<u8>, u32)> = files
        .iter()
        .map(|(path, data, mode)| (path.as_str(), data.clone(), *mode))
        .collect();
    package_from(&test_signing_key(), "test", &manifest_bytes, &borrowed)
}

fn app_flow() -> Value {
    json!({
        "ir": "flow/2.0",
        "id": "app.run",
        "version": "1.0.0",
        "contract": {"input": {"type": "object"}},
        "interface": {},
        "bindings": {"dep-a.echo@1": {"provider": "app"}},
        "graph": {
            "nodes": [{"id": "call", "kind": "task", "uses": "dep-a.echo@1", "in": {}}],
            "edges": []
        }
    })
}

fn outer_manifest(components: Value, capabilities: Value, tabs: Value, platform: &str) -> Value {
    json!({
        "schema": 1,
        "id": "app",
        "name": "App",
        "version": "1.0.0",
        "desc": "composite fixture",
        "platform": platform,
        "protocol": 1,
        "components": components,
        "capabilities": capabilities,
        "flows": [app_flow()],
        "configTabs": tabs,
    })
}

fn component_reference(id: &str, platform: &str, path: Option<&str>) -> Value {
    let mut reference = json!({
        "id": id,
        "version": "1.0.0",
        "platform": platform,
        "sha256": "a".repeat(64),
    });
    if let Some(path) = path {
        reference["path"] = json!(path);
    }
    reference
}

fn outer_capability(name: &str) -> Value {
    json!({
        "name": name,
        "desc": "echo",
        "inputSchema": {"type": "object"},
        "effect": "read"
    })
}

/// 一个校验通过的最小完整包：一个组件（含 manifest + 可执行载荷 + 配置 schema
/// + 配置 tab）与一条固定 bindings 的应用 flow。
struct FatFixture {
    bytes: Vec<u8>,
    outer: Value,
    files: Vec<(String, Vec<u8>, u32)>,
    nested_manifest: Value,
}

fn fat_fixture() -> FatFixture {
    let payload = b"\x7fELF\x02\x01\x01\x00fixture".to_vec();
    let config = b"{}".to_vec();
    let schema = serde_json::to_vec(&json!({
        "format": "json",
        "title": "Dep A Config",
        "fields": [{"key": "token", "type": "string"}]
    }))
    .expect("schema");
    let nested_payload = [
        ("payload/bin/agent".to_string(), payload.clone(), 0o755),
        ("config/config".to_string(), config.clone(), 0o644),
        (
            "config/config.schema.json".to_string(),
            schema.clone(),
            0o644,
        ),
    ];
    let nested_files: Vec<Value> = nested_payload
        .iter()
        .map(|(path, data, mode)| file_entry(path, data, *mode))
        .collect();
    let nested_manifest = json!({
        "schema": 1,
        "id": "dep-a",
        "name": "Dep A",
        "version": "1.0.0",
        "desc": "fixture component",
        "platform": crate::platform::target(),
        "protocol": 1,
        "exec": {"path": "payload/bin/agent"},
        "config": "config/config",
        "configSchema": "config/config.schema.json",
        "capabilities": [{"name": "echo", "desc": "echo", "inputSchema": {"type": "object"}, "effect": "read"}],
        "files": nested_files,
    });
    let nested_bytes = serde_json::to_vec(&nested_manifest).expect("nested manifest");
    let mut canonical = nested_payload.clone();
    canonical.sort_by(|left, right| left.0.cmp(&right.0));
    let mut archive_entries: Vec<(&str, &[u8], u32)> =
        vec![("manifest.json", nested_bytes.as_slice(), 0o644)];
    for (path, data, mode) in &canonical {
        archive_entries.push((path.as_str(), data.as_slice(), *mode));
    }
    let archive_sha256 =
        hex_sha256(&crate::manage::write_tar(&archive_entries).expect("canonical archive"));
    let mut files = vec![
        (
            "payload/components/dep-a/manifest.json".to_string(),
            nested_bytes,
            0o644,
        ),
        (
            "payload/components/dep-a/payload/bin/agent".to_string(),
            payload,
            0o755,
        ),
        (
            "payload/components/dep-a/config/config".to_string(),
            config,
            0o644,
        ),
        (
            "payload/components/dep-a/config/config.schema.json".to_string(),
            schema,
            0o644,
        ),
        (
            "payload/web/index.html".to_string(),
            b"<!doctype html><html></html>".to_vec(),
            0o644,
        ),
    ];
    files.sort_by(|left, right| left.0.cmp(&right.0));
    let mut outer = outer_manifest(
        json!([component_reference(
            "dep-a",
            crate::platform::target(),
            Some("payload/components/dep-a")
        )]),
        json!([outer_capability("dep-a.echo")]),
        json!([{
            "dep": "dep-a",
            "title": "Dep A Config",
            "schema": {
                "format": "json",
                "title": "Dep A Config",
                "fields": [{"key": "token", "type": "string"}]
            }
        }]),
        crate::platform::target(),
    );
    outer["components"][0]["sha256"] = json!(archive_sha256);
    let bytes = sign_outer(outer.clone(), &files);
    FatFixture {
        bytes,
        outer,
        files,
        nested_manifest,
    }
}

#[test]
fn a_valid_fat_composite_package_verifies() {
    let fixture = fat_fixture();
    let package = verify(&fixture.bytes).expect("valid fat composite");
    assert_eq!(package.manifest.id(), "app");
    assert_eq!(package.manifest.components.len(), 1);
}

#[test]
fn a_component_capability_effect_must_match_the_component_manifest() {
    let mut fixture = fat_fixture();
    fixture.outer["capabilities"][0]["effect"] = json!("write");
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("outer effect differs from the component");
    assert!(
        error.detail().contains("does not match component"),
        "{error}"
    );
}

#[test]
fn a_thin_composite_package_verifies_without_component_payloads() {
    let outer = outer_manifest(
        json!([component_reference(
            "dep-a",
            crate::platform::target(),
            None
        )]),
        json!([outer_capability("dep-a.echo")]),
        json!([]),
        crate::platform::target(),
    );
    let files = vec![(
        "payload/web/index.html".to_string(),
        b"<!doctype html><html></html>".to_vec(),
        0o644,
    )];
    let bytes = sign_outer(outer, &files);
    let package = verify(&bytes).expect("valid thin composite");
    assert!(package.manifest.components[0].path.is_none());
    assert!(package
        .files
        .iter()
        .all(|file| !file.path.starts_with("payload/components/")));
}

#[test]
fn an_old_composite_package_without_capability_effects_still_verifies() {
    let outer = outer_manifest(
        json!([component_reference(
            "dep-a",
            crate::platform::target(),
            None
        )]),
        json!([{
            "name": "dep-a.echo",
            "desc": "echo",
            "inputSchema": {"type": "object"}
        }]),
        json!([]),
        crate::platform::target(),
    );
    let files = vec![(
        "payload/web/index.html".to_string(),
        b"<!doctype html><html></html>".to_vec(),
        0o644,
    )];
    let bytes = sign_outer(outer, &files);
    let package = verify(&bytes).expect("old package without effect still verifies");
    assert_eq!(package.manifest.capabilities[0].effect, None);
    assert_eq!(
        package.manifest.capability_effect_warnings(),
        vec!["capability dep-a.echo has no effect; treating it as write".to_string()]
    );
}

#[test]
fn a_missing_component_payload_is_rejected_with_its_path() {
    let fixture = fat_fixture();
    let files: Vec<(String, Vec<u8>, u32)> = fixture
        .files
        .into_iter()
        .filter(|(path, _, _)| !path.starts_with("payload/components/dep-a/"))
        .collect();
    let bytes = sign_outer(fixture.outer, &files);
    let error = verify(&bytes).expect_err("missing component");
    assert!(error.detail().contains("component dep-a"), "{error}");
    assert!(
        error.detail().contains("payload/components/dep-a"),
        "{error}"
    );
}

#[test]
fn a_component_platform_mismatch_is_rejected() {
    let mut fixture = fat_fixture();
    let other = [
        "aarch64-unknown-linux-musl",
        "x86_64-unknown-linux-gnu",
        "x86_64-pc-windows-msvc",
    ]
    .into_iter()
    .find(|candidate| *candidate != crate::platform::target())
    .expect("other platform");
    fixture.outer["components"][0]["platform"] = json!(other);
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("platform mismatch");
    assert_eq!(error.problem, Problem::UnsupportedPlatform);
    assert!(error.detail().contains("dep-a"), "{error}");
}

#[test]
fn a_component_sha256_lock_must_match_the_canonical_payload_archive() {
    let mut fixture = fat_fixture();
    fixture.outer["components"][0]["sha256"] = json!("b".repeat(64));
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("lock hash mismatch");
    assert!(
        error.detail().contains("component dep-a sha256 lock"),
        "{error}"
    );
    assert!(error.detail().contains("canonical archive"), "{error}");
}

#[test]
fn a_component_source_must_be_a_small_string_object() {
    let mut fixture = fat_fixture();
    fixture.outer["components"][0]["source"] = json!({"store": 7});
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("bad source");
    assert!(
        error.detail().contains("components[dep-a].source.store"),
        "{error}"
    );

    let outer = outer_manifest(
        json!([component_reference(
            "dep-a",
            crate::platform::target(),
            None
        )]),
        json!([]),
        json!([]),
        crate::platform::target(),
    );
    let files = vec![(
        "payload/web/index.html".to_string(),
        b"<html></html>".to_vec(),
        0o644,
    )];
    let mut thin = outer;
    thin["components"][0]["source"] = json!(["not", "an", "object"]);
    let error = verify(&sign_outer(thin, &files)).expect_err("bad source shape");
    assert!(
        error.detail().contains("source must be a JSON object"),
        "{error}"
    );
}

#[test]
fn flow_only_app_without_components_is_valid() {
    let outer = outer_manifest(json!([]), json!([]), json!([]), crate::platform::target());
    let files = vec![(
        "payload/web/index.html".to_string(),
        b"<html></html>".to_vec(),
        0o644,
    )];
    let package = verify(&sign_outer(outer, &files)).expect("flow-only app without components");
    assert!(package.manifest.is_composite());
    assert!(package.manifest.components.is_empty());
    assert_eq!(package.manifest.flows.len(), 1);
}

#[test]
fn a_component_file_hash_mismatch_is_rejected() {
    let mut fixture = fat_fixture();
    fixture.nested_manifest["files"][0]["sha256"] = json!("0".repeat(64));
    let nested_bytes = serde_json::to_vec(&fixture.nested_manifest).expect("manifest");
    fixture
        .files
        .iter_mut()
        .find(|(path, _, _)| path == "payload/components/dep-a/manifest.json")
        .expect("nested manifest file")
        .1 = nested_bytes;
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("inner hash mismatch");
    assert!(error.detail().contains("component dep-a"), "{error}");
    assert!(error.detail().contains("sha256 mismatch"), "{error}");
}

#[test]
fn an_invalid_component_lifecycle_is_rejected() {
    let mut fixture = fat_fixture();
    fixture.nested_manifest["lifecycle"] = json!({
        "status": {"path": "payload/bin/missing", "args": ["status"]}
    });
    let nested_bytes = serde_json::to_vec(&fixture.nested_manifest).expect("manifest");
    fixture
        .files
        .iter_mut()
        .find(|(path, _, _)| path == "payload/components/dep-a/manifest.json")
        .expect("nested manifest file")
        .1 = nested_bytes;
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("invalid lifecycle");
    assert!(
        error.detail().contains("component dep-a manifest"),
        "{error}"
    );
    assert!(error.detail().contains("lifecycle.status"), "{error}");
}

#[test]
fn an_unparseable_component_manifest_is_rejected() {
    let mut fixture = fat_fixture();
    fixture
        .files
        .iter_mut()
        .find(|(path, _, _)| path == "payload/components/dep-a/manifest.json")
        .expect("nested manifest file")
        .1 = b"not a manifest".to_vec();
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("bad nested manifest");
    assert!(
        error.detail().contains("component dep-a manifest"),
        "{error}"
    );
}

#[test]
fn a_config_tab_schema_must_match_the_component_schema() {
    let mut fixture = fat_fixture();
    fixture.outer["configTabs"][0]["schema"]["fields"][0]["key"] = json!("other");
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("mismatched config tab");
    assert!(error.detail().contains("configTabs"), "{error}");
}

#[test]
fn composite_capabilities_must_be_namespaced_by_a_declared_component() {
    let mut fixture = fat_fixture();
    fixture.outer["capabilities"] = json!([outer_capability("echo")]);
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("bad capability namespace");
    assert!(error.detail().contains("dep"), "{error}");
}

#[test]
fn composite_flows_require_fixed_bindings_and_app_namespace() {
    let outer = outer_manifest(
        json!([component_reference(
            "dep-a",
            crate::platform::target(),
            None
        )]),
        json!([]),
        json!([]),
        crate::platform::target(),
    );
    let files = vec![(
        "payload/web/index.html".to_string(),
        b"<html></html>".to_vec(),
        0o644,
    )];
    let mut no_bindings = outer.clone();
    no_bindings["flows"][0]
        .as_object_mut()
        .expect("flow object")
        .remove("bindings");
    let error = verify(&sign_outer(no_bindings, &files)).expect_err("missing fixed bindings");
    assert!(error.detail().contains("fixed bindings"), "{error}");

    let mut local_id = outer;
    local_id["flows"][0]["id"] = json!("run");
    let error = verify(&sign_outer(local_id, &files)).expect_err("local flow id");
    assert!(error.detail().contains("<app>.<flow>"), "{error}");
}

#[test]
fn a_component_claiming_the_wrong_id_is_rejected() {
    let mut fixture = fat_fixture();
    fixture.outer["components"][0]["version"] = json!("2.0.0");
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("lock mismatch");
    assert!(error.detail().contains("component dep-a"), "{error}");
    assert!(
        error.detail().contains("does not match its lock"),
        "{error}"
    );
}

#[test]
fn undeclared_files_under_a_component_directory_are_rejected() {
    let mut fixture = fat_fixture();
    fixture.files.push((
        "payload/components/dep-a/extra.txt".to_string(),
        b"extra".to_vec(),
        0o644,
    ));
    fixture.files.sort_by(|left, right| left.0.cmp(&right.0));
    let bytes = sign_outer(fixture.outer, &fixture.files);
    let error = verify(&bytes).expect_err("extra component file");
    assert!(error.detail().contains("undeclared file"), "{error}");
    assert!(
        error
            .detail()
            .contains("payload/components/dep-a/extra.txt"),
        "{error}"
    );
}
