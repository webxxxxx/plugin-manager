//! The core install domain end to end (#621): the landing point, the root
//! index, upgrade-only versions and the rollback path.
//!
//! The signature gate lives in `manage::check::plugin`'s tests; these start
//! from a `Package` that already passed it and cover the tree-writing half.

use super::*;
use crate::manage::model::layout::current_version_at;
use crate::manage::model::manifest::{FileData, Package};
use crate::platform::test_support::TempDir;

struct NoHooks;

impl Hooks for NoHooks {
    fn run(&mut self, _spec: &HookSpec<'_>) -> Result<(), ProblemError> {
        Ok(())
    }
}

/// A hook runner whose post-install always fails, to drive the rollback path.
struct FailingHooks;

impl Hooks for FailingHooks {
    fn run(&mut self, spec: &HookSpec<'_>) -> Result<(), ProblemError> {
        Err(Problem::Internal.error(format!("{} hook for {} failed", spec.action, spec.id)))
    }
}

fn host() -> (TempDir, Paths) {
    let temp = TempDir::new();
    let paths = Paths::under(temp.path());
    (temp, paths)
}

/// An in-memory package with one payload file and, when asked, a post-install
/// hook the caller's runner decides over.
fn core_package(id: &str, version: &str, hook: bool) -> Package {
    let mut payload: Vec<(String, Vec<u8>, u32)> = vec![(
        "payload/bin/demo".to_string(),
        crate::manage::test_support::native_payload(),
        0o755,
    )];
    if hook {
        payload.push((
            "hooks/post-install.sh".to_string(),
            b"#!/bin/sh\nexit 0\n".to_vec(),
            0o755,
        ));
    }
    let entries: Vec<serde_json::Value> = payload
        .iter()
        .map(|(path, data, mode)| {
            serde_json::json!({
                "path": path,
                "size": data.len(),
                "sha256": package::hex_sha256(data),
                "mode": mode,
            })
        })
        .collect();
    let mut value = serde_json::json!({
        "schema": 1,
        "id": id,
        "name": id,
        "version": version,
        "desc": "core install test",
        "platform": crate::platform::target(),
        "protocol": 1,
        "exec": {"path": "payload/bin/demo"},
        "files": entries,
    });
    if hook {
        value["hooks"] = serde_json::json!({"postInstall": "hooks/post-install.sh"});
    }
    let manifest_bytes = serde_json::to_vec(&value).expect("manifest json");
    let manifest = package::parse_manifest(&manifest_bytes).expect("manifest");
    Package {
        manifest,
        manifest_bytes,
        signature_bytes: Vec::new(),
        files: payload
            .into_iter()
            .map(|(path, data, mode)| FileData { path, data, mode })
            .collect(),
        archive_sha256: None,
    }
}

fn install(
    paths: &Paths,
    domain: Domain,
    package: &Package,
    strategy: Strategy,
    opt_in_hooks: bool,
    hooks: &mut dyn Hooks,
) -> Result<Service, InstallFailure> {
    install_package(
        paths,
        &crate::platform::limits::test_default(),
        package,
        strategy,
        opt_in_hooks,
        None,
        None,
        domain,
        hooks,
    )
}

/// The refusal category and text of an `InstallFailure`.
fn refusal(failure: InstallFailure) -> (Problem, String) {
    match failure {
        InstallFailure::OutOfSpace(error) | InstallFailure::Refused(error) => {
            (error.problem, error.detail().to_string())
        }
    }
}

/// A core lands in `<data>/cores`, not in a plugin root, and the root index
/// (the `locations` file uninstall and export read) stays untouched.
#[test]
fn a_core_lands_in_its_own_domain_and_stays_out_of_the_root_index() {
    let (_temp, paths) = host();
    let package = core_package("core-demo", "1.0.0", false);
    let service = install(
        &paths,
        Domain::Core,
        &package,
        Strategy::Replace,
        false,
        &mut NoHooks,
    )
    .expect("core install");
    assert_eq!(service.id.to_string(), "core-demo");
    assert_eq!(
        service.kind,
        crate::kernel::registry::Kind::Core,
        "the registry must hold it as a host-managed service, as the scan would"
    );

    let directory = paths.cores_dir.join("core-demo");
    assert!(directory.join("1.0.0").join("payload/bin/demo").is_file());
    assert_eq!(current_version_at(&directory).as_deref(), Some("1.0.0"));
    // A system component has no start/stop surface, so a fresh install arms
    // it: the host starts it on boot (ADR-0050).
    assert!(
        directory.join("enabled").is_file(),
        "a freshly installed system component must be enabled"
    );
    assert!(
        !paths.default_plugin_root().join("core-demo").exists(),
        "a core must not materialize in a plugin root"
    );
    assert_eq!(
        crate::platform::locations::root_of(&paths, "core-demo"),
        None,
        "a core is found by scanning data/cores, not through the root index"
    );
}

/// A plugin still lands in a plugin root and does get its root recorded: the
/// domain split must not change the plugin half.
#[test]
fn a_plugin_still_lands_in_a_plugin_root_and_records_it() {
    let (_temp, paths) = host();
    let package = core_package("demo", "1.0.0", false);
    install(
        &paths,
        Domain::Plugin,
        &package,
        Strategy::Replace,
        false,
        &mut NoHooks,
    )
    .expect("plugin install");
    assert!(paths
        .default_plugin_root()
        .join("demo")
        .join("1.0.0")
        .is_dir());
    assert!(!paths.cores_dir.join("demo").exists());
    assert!(
        !paths
            .default_plugin_root()
            .join("demo")
            .join("enabled")
            .exists(),
        "a plugin install must not arm autostart"
    );
    assert_eq!(
        crate::platform::locations::root_of(&paths, "demo"),
        Some(paths.default_plugin_root().to_path_buf())
    );
}

/// An upgrade replaces the previous version in the same directory, so the
/// pointer, not a second copy, is what moves.
#[test]
fn a_core_upgrade_replaces_the_previous_version() {
    let (_temp, paths) = host();
    for version in ["1.0.0", "1.1.0"] {
        install(
            &paths,
            Domain::Core,
            &core_package("core-demo", version, false),
            Strategy::Replace,
            false,
            &mut NoHooks,
        )
        .unwrap_or_else(|failure| panic!("{version}: {}", refusal(failure).1));
    }
    let directory = paths.cores_dir.join("core-demo");
    assert_eq!(current_version_at(&directory).as_deref(), Some("1.1.0"));
    assert!(directory.join("1.1.0").is_dir());
    assert!(!directory.join("1.0.0").exists());
}

/// Injection: a lower version is refused for a core, and writing nothing means
/// the installed one keeps working. The same move is still allowed for a
/// plugin, so the tightening is scoped to the domain that needs it.
#[test]
fn a_core_cannot_be_downgraded_while_a_plugin_still_can() {
    let (_temp, paths) = host();
    install(
        &paths,
        Domain::Core,
        &core_package("core-demo", "1.1.0", false),
        Strategy::Replace,
        false,
        &mut NoHooks,
    )
    .expect("newer core");
    let (problem, detail) = refusal(
        install(
            &paths,
            Domain::Core,
            &core_package("core-demo", "1.0.0", false),
            Strategy::Replace,
            false,
            &mut NoHooks,
        )
        .expect_err("a core is upgrade-only"),
    );
    assert_eq!(problem, Problem::Conflict);
    assert!(detail.contains("1.1.0"), "{detail}");
    assert!(detail.contains("older"), "{detail}");
    let directory = paths.cores_dir.join("core-demo");
    assert_eq!(
        current_version_at(&directory).as_deref(),
        Some("1.1.0"),
        "the refusal must not touch the installed version"
    );
    assert!(!directory.join("1.0.0").exists());

    install(
        &paths,
        Domain::Plugin,
        &core_package("demo", "2.0.0", false),
        Strategy::Replace,
        false,
        &mut NoHooks,
    )
    .expect("newer plugin");
    install(
        &paths,
        Domain::Plugin,
        &core_package("demo", "1.0.0", false),
        Strategy::Replace,
        false,
        &mut NoHooks,
    )
    .expect("a plugin may be rolled back by installing an older version");
}

/// One id belongs to one domain: both directions are refused before anything is
/// written, because the registry has a single namespace and the commit would
/// fail after the files landed.
#[test]
fn one_id_is_either_a_plugin_or_a_core() {
    let (_temp, paths) = host();
    install(
        &paths,
        Domain::Plugin,
        &core_package("shared", "1.0.0", false),
        Strategy::Replace,
        false,
        &mut NoHooks,
    )
    .expect("plugin takes the id");
    let (problem, detail) = refusal(
        install(
            &paths,
            Domain::Core,
            &core_package("shared", "1.0.0", false),
            Strategy::Replace,
            false,
            &mut NoHooks,
        )
        .expect_err("the id is a plugin"),
    );
    assert_eq!(problem, Problem::Conflict);
    assert!(detail.contains("installed plugin"), "{detail}");
    assert!(!paths.cores_dir.join("shared").exists());

    install(
        &paths,
        Domain::Core,
        &core_package("core-demo", "1.0.0", false),
        Strategy::Replace,
        false,
        &mut NoHooks,
    )
    .expect("core takes its own id");
    let (problem, detail) = refusal(
        install(
            &paths,
            Domain::Plugin,
            &core_package("core-demo", "1.0.0", false),
            Strategy::Replace,
            false,
            &mut NoHooks,
        )
        .expect_err("the id is a system component"),
    );
    assert_eq!(problem, Problem::Conflict);
    assert!(detail.contains("system component"), "{detail}");
    assert!(!paths.default_plugin_root().join("core-demo").exists());
}

/// A commit that dies after the new tree is written (a failing post-install
/// hook) rolls the directory back to the installed version.
#[test]
fn a_failed_core_upgrade_keeps_the_installed_version() {
    let (_temp, paths) = host();
    install(
        &paths,
        Domain::Core,
        &core_package("core-demo", "1.0.0", false),
        Strategy::Replace,
        false,
        &mut NoHooks,
    )
    .expect("first version");
    let (problem, detail) = refusal(
        install(
            &paths,
            Domain::Core,
            &core_package("core-demo", "2.0.0", true),
            Strategy::Replace,
            true,
            &mut FailingHooks,
        )
        .expect_err("the post-install hook fails"),
    );
    assert_eq!(problem, Problem::Internal);
    assert!(detail.contains("post-install"), "{detail}");

    let directory = paths.cores_dir.join("core-demo");
    assert_eq!(
        current_version_at(&directory).as_deref(),
        Some("1.0.0"),
        "the installed version is still the current one"
    );
    assert!(
        directory.join("1.0.0").join("payload/bin/demo").is_file(),
        "the old tree survived the rollback"
    );
    assert!(
        !directory.join("2.0.0").exists(),
        "the failed version left nothing behind"
    );
}
