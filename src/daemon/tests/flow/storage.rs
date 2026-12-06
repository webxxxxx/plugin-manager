//! Legacy `services.d` flow storage and `flow migrate` (#619).

use super::*;
use std::fs;

fn write_flow(path: &std::path::Path, document: &serde_json::Value) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("definition root");
    }
    fs::write(path, serde_json::to_vec_pretty(document).expect("json")).expect("write flow");
}

#[test]
fn a_legacy_flow_lists_with_the_legacy_source() {
    let (mut daemon, _dir) = builtin_daemon();
    let legacy = daemon.config.paths.services_dir.join("digest.json");
    write_flow(&legacy, &definition("digest", "svc.version"));
    let reloaded = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.reload",
        json!({}),
    );
    assert!(reloaded.get("error").is_none(), "{reloaded}");

    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert_eq!(listed["result"]["flows"][0]["id"], "digest", "{listed}");
    assert_eq!(
        listed["result"]["flows"][0]["source"], "services.d",
        "{listed}"
    );
}

#[test]
fn flow_migrate_is_dry_run_by_default_then_moves_and_is_idempotent() {
    let (mut daemon, _dir) = builtin_daemon();
    let legacy = daemon.config.paths.services_dir.join("digest.json");
    let target = daemon.config.paths.flows_dir.join("digest.json");
    write_flow(&legacy, &definition("digest", "svc.version"));
    let reloaded = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.reload",
        json!({}),
    );
    assert!(reloaded.get("error").is_none(), "{reloaded}");

    let dry = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.migrate",
        json!({}),
    );
    assert!(dry.get("error").is_none(), "{dry}");
    assert_eq!(dry["result"]["dry_run"], true, "{dry}");
    assert_eq!(dry["result"]["migrated"][0]["id"], "digest", "{dry}");
    assert!(legacy.exists(), "a dry run must not move the file");
    assert!(!target.exists());

    let applied = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.migrate",
        json!({"apply": true}),
    );
    assert!(applied.get("error").is_none(), "{applied}");
    assert_eq!(applied["result"]["dry_run"], false, "{applied}");
    assert_eq!(applied["result"]["migrated"].as_array().unwrap().len(), 1);
    assert!(!legacy.exists(), "the legacy file must be gone");
    assert!(target.exists(), "the definition must land in data/flows");
    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert_eq!(listed["result"]["flows"][0]["source"], "flows", "{listed}");

    // A second apply changes nothing: there is no legacy file left.
    let again = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.migrate",
        json!({"apply": true}),
    );
    assert!(again.get("error").is_none(), "{again}");
    assert_eq!(again["result"]["migrated"], json!([]), "{again}");
    assert_eq!(again["result"]["deduplicated"], json!([]), "{again}");
}

#[test]
fn flow_migrate_keeps_a_different_flows_copy_and_reports_the_conflict() {
    let (mut daemon, _dir) = builtin_daemon();
    let legacy = daemon.config.paths.services_dir.join("digest.json");
    let target = daemon.config.paths.flows_dir.join("digest.json");
    let mut old = definition("digest", "svc.version");
    old["desc"] = json!("legacy copy");
    write_flow(&legacy, &old);
    let mut current = definition("digest", "svc.version");
    current["desc"] = json!("current copy");
    write_flow(&target, &current);
    let reloaded = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.reload",
        json!({}),
    );
    assert!(reloaded.get("error").is_none(), "{reloaded}");

    let applied = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.migrate",
        json!({"apply": true}),
    );
    assert!(applied.get("error").is_none(), "{applied}");
    assert_eq!(applied["result"]["migrated"], json!([]), "{applied}");
    assert_eq!(applied["result"]["conflicts"].as_array().unwrap().len(), 1);
    assert!(legacy.exists(), "a differing legacy copy is not deleted");
    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert_eq!(
        listed["result"]["flows"][0]["source"], "flows",
        "the flows copy stays the winner"
    );
}

#[test]
fn flow_migrate_removes_an_identical_legacy_copy() {
    let (mut daemon, _dir) = builtin_daemon();
    let legacy = daemon.config.paths.services_dir.join("digest.json");
    let target = daemon.config.paths.flows_dir.join("digest.json");
    let document = definition("digest", "svc.version");
    write_flow(&legacy, &document);
    write_flow(&target, &document);
    let reloaded = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.reload",
        json!({}),
    );
    assert!(reloaded.get("error").is_none(), "{reloaded}");

    let applied = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.migrate",
        json!({"apply": true}),
    );
    assert!(applied.get("error").is_none(), "{applied}");
    assert_eq!(
        applied["result"]["deduplicated"].as_array().unwrap().len(),
        1,
        "{applied}"
    );
    assert!(!legacy.exists(), "the identical copy is redundant");
    assert!(target.exists());
}

#[test]
fn flow_migrate_moves_the_disabled_marker() {
    let (mut daemon, _dir) = builtin_daemon();
    let legacy = daemon.config.paths.services_dir.join("digest.json");
    write_flow(&legacy, &definition("digest", "svc.version"));
    fs::write(daemon.config.paths.services_dir.join("digest.disabled"), "")
        .expect("disabled marker");
    let reloaded = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.reload",
        json!({}),
    );
    assert!(reloaded.get("error").is_none(), "{reloaded}");
    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert_eq!(listed["result"]["flows"][0]["enabled"], false, "{listed}");

    let applied = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.migrate",
        json!({"apply": true}),
    );
    assert!(applied.get("error").is_none(), "{applied}");
    assert!(!daemon
        .config
        .paths
        .services_dir
        .join("digest.disabled")
        .exists());
    assert!(daemon
        .config
        .paths
        .flows_dir
        .join("digest.disabled")
        .exists());
    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert_eq!(listed["result"]["flows"][0]["enabled"], false, "{listed}");
}

#[test]
fn flow_migrate_keeps_a_legacy_flow_when_a_core_owns_the_id() {
    let (mut daemon, _dir) = builtin_daemon();
    let services = daemon.config.paths.services_dir.clone();
    let legacy = services.join("legacy.json");
    write_flow(&legacy, &definition("digest", "svc.version"));
    // A second definition with the same id, but not a flow. The loader keeps
    // the core service (a flow may never shadow one), so moving the legacy
    // flow would silently drop it.
    let core = json!({
        "schema": 1,
        "id": "digest",
        "version": "1.0.0",
        "desc": "a core process service",
        "protocol": 1,
        "exec": {
            "path": std::env::current_exe().expect("test binary").to_string_lossy(),
            "args": [],
            "ready": "exec"
        },
        "dependencies": []
    });
    write_flow(&services.join("core.json"), &core);
    let reloaded = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.reload",
        json!({}),
    );
    assert!(reloaded.get("error").is_none(), "{reloaded}");

    let applied = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.migrate",
        json!({"apply": true}),
    );
    assert!(applied.get("error").is_none(), "{applied}");
    assert_eq!(applied["result"]["migrated"], json!([]), "{applied}");
    assert_eq!(applied["result"]["failed"].as_array().unwrap().len(), 1);
    assert!(
        legacy.exists(),
        "the flow that would be lost stays in place"
    );
    assert!(!daemon.config.paths.flows_dir.join("digest.json").exists());
}

#[test]
fn disabling_a_flow_writes_the_marker_beside_its_new_definition() {
    let (mut daemon, _dir) = builtin_daemon();
    let installed = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.upsert",
        json!({"definition": definition("digest", "svc.version")}),
    );
    assert!(installed.get("error").is_none(), "{installed}");

    let disabled = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.disable",
        json!({"id": "digest"}),
    );
    assert!(disabled.get("error").is_none(), "{disabled}");
    assert!(daemon
        .config
        .paths
        .flows_dir
        .join("digest.disabled")
        .exists());
    assert!(!daemon
        .config
        .paths
        .services_dir
        .join("digest.disabled")
        .exists());
    let reloaded = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.reload",
        json!({}),
    );
    assert!(reloaded.get("error").is_none(), "{reloaded}");
    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert_eq!(listed["result"]["flows"][0]["enabled"], false, "{listed}");

    let enabled = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.enable",
        json!({"id": "digest"}),
    );
    assert!(enabled.get("error").is_none(), "{enabled}");
    assert!(!daemon
        .config
        .paths
        .flows_dir
        .join("digest.disabled")
        .exists());
}

#[test]
fn flow_delete_removes_a_legacy_definition() {
    let (mut daemon, _dir) = builtin_daemon();
    let legacy = daemon.config.paths.services_dir.join("digest.json");
    write_flow(&legacy, &definition("digest", "svc.version"));
    let reloaded = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "svc.reload",
        json!({}),
    );
    assert!(reloaded.get("error").is_none(), "{reloaded}");

    let removed = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.delete",
        json!({"id": "digest"}),
    );
    assert_eq!(removed["result"]["deleted"], true, "{removed}");
    assert!(!legacy.exists(), "the legacy file is deleted too");
    let listed = send_on(&mut daemon, channel::Endpoint::User, "flow.list", json!({}));
    assert_eq!(listed["result"]["flows"], json!([]), "{listed}");
}
