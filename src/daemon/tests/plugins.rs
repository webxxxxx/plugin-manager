//! Plugin-install tests: the temp payload cleanup (#286/#287) and the wire
//! projection of a typed management error. Split out of `daemon/tests.rs` to
//! keep that file inside its recorded size baseline.

use super::*;

use serde_json::json;

use crate::kernel::failure::Problem;

#[test]
fn a_typed_management_error_projects_its_wire_kind() {
    // The category is raised by the layer that rejected the input (#151);
    // the wire projection only reads it.
    let response = status_response(
        Some(json!(8)),
        -32006,
        Err(Problem::TooLarge.error("package exceeds 8 MiB")),
    );
    assert_eq!(
        response.error.expect("error").data.expect("data")["kind"],
        "too_large"
    );
}

/// #286: the payload the store staged in `<temp>` is a one-shot input. It must
/// not survive the attempt, whichever way the attempt ends.
#[test]
fn a_temp_payload_is_removed_after_a_refused_install() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    let temp = daemon.config.paths.temp_dir.clone();
    std::fs::create_dir_all(&temp).expect("temp dir");
    let payload = temp.join("6f".repeat(32));
    std::fs::write(
        &payload,
        crate::manage::test_support::test_signed_package("other", "other-triple"),
    )
    .expect("write package");

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "plugin.install",
        json!({"path": payload.to_string_lossy(), "strategy": "replace"}),
    );
    assert_error_kind(&response, -32006, "unsupported_platform");
    assert!(
        !payload.exists(),
        "a refused install must not keep its temp payload"
    );
}

#[test]
fn a_temp_payload_is_removed_after_a_successful_install() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    let temp = daemon.config.paths.temp_dir.clone();
    std::fs::create_dir_all(&temp).expect("temp dir");
    let payload = temp.join("3a".repeat(32));
    std::fs::write(
        &payload,
        crate::manage::test_support::test_signed_package("demo", crate::platform::target()),
    )
    .expect("write package");

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "plugin.install",
        json!({"path": payload.to_string_lossy(), "strategy": "replace"}),
    );
    assert!(response["error"].is_null(), "{response}");
    assert!(
        !payload.exists(),
        "an installed package must not keep its temp payload"
    );
    assert!(
        daemon
            .config
            .paths
            .default_plugin_root()
            .join("demo")
            .is_dir(),
        "the install itself must still have happened"
    );
}

/// The core domain end to end through the control channel (ADR-0050): the
/// request names the domain, the package lands in `data/cores`, the registry
/// holds it as host-managed, and a lower version is refused without touching
/// the installed one.
#[test]
fn a_core_install_lands_in_its_own_domain() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    let paths = daemon.config.paths.clone();
    let dir = crate::platform::test_support::TempDir::new();
    let newer = dir.path().join("core-2.spk");
    std::fs::write(
        &newer,
        crate::manage::test_support::core_package_at(
            "core-demo",
            "2.0.0",
            &crate::manage::test_support::test_signing_key(),
        ),
    )
    .expect("write package");

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "plugin.install",
        json!({"path": newer.to_string_lossy(), "strategy": "replace", "domain": "core"}),
    );
    assert!(response["error"].is_null(), "{response}");

    let directory = paths.cores_dir.join("core-demo");
    assert!(
        directory.join("2.0.0").is_dir(),
        "the core landed in data/cores"
    );
    assert_eq!(
        crate::manage::model::layout::current_version_at(&directory).as_deref(),
        Some("2.0.0")
    );
    assert!(
        !paths.default_plugin_root().join("core-demo").exists(),
        "a core never lands in a plugin root"
    );
    assert_eq!(
        daemon
            .host
            .registry
            .get("core-demo")
            .map(|service| service.kind),
        Some(crate::kernel::registry::Kind::Core),
        "the registry holds the installed core as host-managed"
    );

    // An upgrade replaces the installed core: the same id, a newer version,
    // through the same control call.
    let newest = dir.path().join("core-3.spk");
    std::fs::write(
        &newest,
        crate::manage::test_support::core_package_at(
            "core-demo",
            "3.0.0",
            &crate::manage::test_support::test_signing_key(),
        ),
    )
    .expect("write package");
    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "plugin.install",
        json!({"path": newest.to_string_lossy(), "strategy": "replace", "domain": "core"}),
    );
    assert!(response["error"].is_null(), "a core upgrades: {response}");
    assert_eq!(
        crate::manage::model::layout::current_version_at(&directory).as_deref(),
        Some("3.0.0")
    );
    assert!(
        !directory.join("2.0.0").exists(),
        "replace keeps one version"
    );

    // A lower version is upgrade-only in this domain, and the refusal leaves
    // the installed version alone.
    let older = dir.path().join("core-1.spk");
    std::fs::write(
        &older,
        crate::manage::test_support::core_package_at(
            "core-demo",
            "1.0.0",
            &crate::manage::test_support::test_signing_key(),
        ),
    )
    .expect("write package");
    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "plugin.install",
        json!({"path": older.to_string_lossy(), "strategy": "replace", "domain": "core"}),
    );
    // The upgrade above proves the id guard lets a host-managed core replace
    // itself, so the refusal here is the version gate in `install_package` (its
    // Conflict and "older" detail are asserted in that module's tests).
    assert_error_kind(&response, -32006, "conflict");
    assert_eq!(
        crate::manage::model::layout::current_version_at(&directory).as_deref(),
        Some("3.0.0"),
        "the installed core is still the current one"
    );
    assert!(!directory.join("1.0.0").exists());
}

/// `svc install` routes by the package's declared kind; `svc uninstall` removes
/// both plugin and host-managed core packages, while `plugin.uninstall` stays
/// plugin-only (ADR-0050).
#[test]
fn svc_uninstall_removes_a_host_managed_core_package() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    let paths = daemon.config.paths.clone();
    let dir = crate::platform::test_support::TempDir::new();
    let package = dir.path().join("core-1.spk");
    std::fs::write(
        &package,
        crate::manage::test_support::core_package_at(
            "core-demo",
            "1.0.0",
            &crate::manage::test_support::test_signing_key(),
        ),
    )
    .expect("write package");

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.install",
        json!({"path": package.to_string_lossy(), "strategy": "replace"}),
    );
    assert!(response["error"].is_null(), "{response}");
    let directory = paths.cores_dir.join("core-demo");
    assert!(directory.join("1.0.0").is_dir(), "the core landed in cores");

    let refused = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "plugin.uninstall",
        json!({"id": "core-demo"}),
    );
    assert_error_kind(&refused, -32007, "not_a_plugin");
    assert!(directory.join("1.0.0").is_dir(), "refusal touched nothing");

    let removed = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.uninstall",
        json!({"id": "core-demo", "purge": true}),
    );
    assert!(removed["error"].is_null(), "{removed}");
    assert!(!directory.exists(), "a purged core package is gone");
    assert!(
        daemon.host.registry.get("core-demo").is_none(),
        "the registry forgot the uninstalled core"
    );

    let builtin = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.uninstall",
        json!({"id": "svc"}),
    );
    assert_error_kind(&builtin, -32007, "invalid");
    assert_eq!(
        builtin["error"]["message"], "not an installed package: svc",
        "{builtin}"
    );
}

/// The store may hand over a file-bundle part (`temp/files/<id>/payload.spk`):
/// the manifest and the other parts belong to the same consumed entry.
#[test]
fn a_temp_file_bundle_is_removed_whole() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    let temp = daemon.config.paths.temp_dir.clone();
    let bundle = temp.join("files").join("ab".repeat(16));
    std::fs::create_dir_all(&bundle).expect("bundle dir");
    let payload = bundle.join("payload.spk");
    std::fs::write(
        &payload,
        crate::manage::test_support::test_signed_package("other", "other-triple"),
    )
    .expect("write package");

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "plugin.install",
        json!({"path": payload.to_string_lossy(), "strategy": "replace"}),
    );
    assert_error_kind(&response, -32006, "unsupported_platform");
    assert!(!bundle.exists(), "the whole temp bundle is one payload");
}

/// Only the area the daemon owns is cleaned: a package the caller keeps
/// somewhere else is the caller's to delete.
#[test]
fn a_package_outside_temp_is_not_removed() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    let dir = crate::platform::test_support::TempDir::new();
    let path = dir.path().join("other.spk");
    std::fs::write(
        &path,
        crate::manage::test_support::test_signed_package("other", "other-triple"),
    )
    .expect("write package");

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "plugin.install",
        json!({"path": path.to_string_lossy(), "strategy": "replace"}),
    );
    assert_error_kind(&response, -32006, "unsupported_platform");
    assert!(path.exists(), "a package outside temp is the caller's file");
}

/// #432: the store download and the plugin root share one volume by default
/// (`<data>/temp`, `<data>/plugins`). The downloaded package is a one-shot
/// input the install reads into memory before it checks space, so that copy
/// must be released before the check. Counted, it demands room for two copies
/// and refuses an upgrade that fits — the same package installs fine through
/// the upload path, which stages straight into the root with no second copy.
#[test]
fn a_store_install_releases_its_download_before_measuring_room() {
    let (_sender, receiver) = mpsc::channel();
    let mut daemon = Daemon::new(
        Registry::with_builtin(&crate::platform::limits::test_default()),
        receiver,
        None,
    );
    let paths = daemon.config.paths.clone();
    std::fs::create_dir_all(&paths.temp_dir).expect("temp dir");
    let payload = paths.temp_dir.join("43".repeat(16));
    let bytes = crate::manage::test_support::test_signed_package("demo", crate::platform::target());
    std::fs::write(&payload, &bytes).expect("write package");

    let need = crate::manage::verify(&paths, &payload, crate::manage::Domain::Plugin, true, false)
        .expect("the fixture verifies")
        .package
        .unpacked_size();
    let source = bytes.len() as u64;
    assert!(source > 0, "the fixture needs bytes to release");

    // A volume that holds the new tree only once the download is gone:
    // its free bytes are `need - 1` while the package still sits in temp.
    let base = need + source - 1;
    let measured = payload.clone();
    let response = crate::platform::locations::with_free_bytes(
        move |_root| Some(base.saturating_sub(if measured.exists() { source } else { 0 })),
        || {
            send_on(
                &mut daemon,
                channel::Endpoint::Admin,
                "plugin.install",
                json!({
                    "path": payload.to_string_lossy(),
                    "strategy": "replace",
                    "root": paths.default_plugin_root().to_string_lossy(),
                }),
            )
        },
    );
    assert!(response["error"].is_null(), "{response}");
    assert!(
        !payload.exists(),
        "the install must release the download before it measures room"
    );
}
