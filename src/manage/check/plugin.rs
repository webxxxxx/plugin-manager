//! 安装前的纯判定：策略、空间替换计划、hook 准入与包校验。
use std::path::Path;

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::Interpreter;
use crate::kernel::schema::{MAX_PROTOCOL, MAX_SCHEMA};
use crate::manage as package;
use crate::manage::check::interpreter;
use crate::manage::model::manifest::Package;
use crate::manage::ops::scan::resolve_interpreter;
use crate::platform::compat;
use crate::platform::paths::Paths;

/// Which install domain a package lands in (ADR-0050).
///
/// The domain is the caller's fact, never the package's: a manifest that
/// declares `kind` is refused at parse time, so what a package is allowed to do
/// is derived from where the host puts it, not from what it claims about
/// itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Domain {
    /// `<data>/plugins`: a user plugin, installed under the plugin signature
    /// policy (including the host-level insecure opt-in).
    #[default]
    Plugin,
    /// `<data>/cores`: a host-managed component. Only a package signed by a
    /// key in `trust.d`, never unsigned, never downgraded.
    Core,
}

impl Domain {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "plugin" => Some(Domain::Plugin),
            "core" => Some(Domain::Core),
            _ => None,
        }
    }

    // The console install job is the only reader: a lean build never
    // serializes a domain.
    #[cfg_attr(not(feature = "http"), allow(dead_code))]
    pub fn as_str(self) -> &'static str {
        match self {
            Domain::Plugin => "plugin",
            Domain::Core => "core",
        }
    }

    /// Whether the host-level `allow_insecure_install` opt-in covers this
    /// domain. A core package is host code: the plugin policy that accepts an
    /// unsigned upload does not reach it, so one setting cannot widen both.
    pub fn allows_insecure(self) -> bool {
        self == Domain::Plugin
    }

    /// Only a plugin install writes the root index (`locations`). A core is
    /// found by scanning `<data>/cores`; recording it there would let
    /// uninstall, export and `plugin where` treat host code as a plugin.
    pub fn records_location(self) -> bool {
        self == Domain::Plugin
    }

    /// A plugin may be rolled back to an older version by installing it; a core
    /// is upgrade-only, so a lower version is refused instead of written.
    pub fn allows_downgrade(self) -> bool {
        self == Domain::Plugin
    }
}

/// Compare two versions field by field: numeric fields numerically, anything
/// else as text.
///
/// Not full semver (no pre-release ordering): the callers ask "is the incoming
/// version older than the installed one" about `x.y.z` values the host itself
/// accepted, or about a package shipped in the release's `core/` directory.
pub(crate) fn compare_versions(left: &str, right: &str) -> std::cmp::Ordering {
    for (left, right) in left.split('.').zip(right.split('.')) {
        let ordering = match (left.parse::<u64>(), right.parse::<u64>()) {
            (Ok(left), Ok(right)) => left.cmp(&right),
            _ => left.cmp(right),
        };
        if ordering != std::cmp::Ordering::Equal {
            return ordering;
        }
    }
    std::cmp::Ordering::Equal
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    KeepOld,
    Replace,
}

impl Strategy {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "keep-old" => Some(Strategy::KeepOld),
            "replace" => Some(Strategy::Replace),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReplacePlan {
    Fresh,
    Backup,
    Reclaim,
    NoSpace,
}

pub(crate) fn replace_plan(free: u64, old: Option<u64>, new: u64) -> ReplacePlan {
    match old {
        None if free >= new => ReplacePlan::Fresh,
        None => ReplacePlan::NoSpace,
        Some(_) if free >= new => ReplacePlan::Backup,
        Some(old) if free.saturating_add(old) >= new => ReplacePlan::Reclaim,
        Some(_) => ReplacePlan::NoSpace,
    }
}

/// Hooks run with the installer's privileges: a desktop build (the default
/// feature set, `hooks`) allows them, an embedded build (`--no-default-features`,
/// or the lean `http`-only build OpenWrt ships) only with the explicit opt-in.
/// `opt_in_hooks` is that escape hatch, so `false` does not mean "refuse" on
/// desktop. The gate sits on its own feature on purpose: `http` is needed for
/// the console and MCP on embedded targets, so keying on it would have allowed
/// hooks by default exactly where they must be opt-in (#43).
pub(crate) fn hooks_allowed(opt_in_hooks: bool) -> bool {
    opt_in_hooks || cfg!(feature = "hooks")
}

/// Reject a hook package before any install side effect (such as stopping the
/// running version) can happen.
pub fn ensure_hooks_allowed(package: &Package, opt_in_hooks: bool) -> Result<(), ProblemError> {
    ensure_hooks_allowed_manifest(&package.manifest, opt_in_hooks)
}

pub fn ensure_hooks_allowed_manifest(
    manifest: &package::Manifest,
    opt_in_hooks: bool,
) -> Result<(), ProblemError> {
    if package::declares_hooks(manifest) && !hooks_allowed(opt_in_hooks) {
        return Err(Problem::Invalid.error(format!(
            "package {} declares hooks; this build requires --allow-hooks",
            manifest.id()
        )));
    }
    Ok(())
}

/// Validate everything that can fail before the plugin tree is touched and
/// resolve the host interpreter. The daemon runs this before stopping a running
/// version, so a bad package or missing interpreter cannot leave the old
/// version stopped.
pub fn prepare(package: &Package) -> Result<Option<Interpreter>, ProblemError> {
    package::validate_manifest(&package.manifest)?;
    let files: Vec<(&str, &[u8])> = package
        .files
        .iter()
        .map(|file| (file.path.as_str(), file.data.as_slice()))
        .collect();
    package::validate_script_payload(&package.manifest, &files)?;
    resolve_interpreter(&package.manifest, interpreter::check)
}

/// A package that passed every install-time check, plus the host state the
/// install will use. Produced by [`verify`].
pub struct Verified {
    pub package: Package,
    /// False when the insecure fallback accepted a package whose signature was
    /// missing or untrusted; the caller must log that fact on install.
    pub signature_verified: bool,
    pub interpreter: Option<Interpreter>,
    /// The domain the package actually installs into. A `kind: core` manifest
    /// routes to the core half even when the caller asked for a plugin, so the
    /// commit has to use this value, not the requested one (ADR-0050 revision).
    pub domain: Domain,
}

/// Run every check an install performs before it touches the plugin tree:
/// package signature and file hashes, host compatibility, hook policy and the
/// interpreter lookup. It has no side effects, so the daemon can run it before
/// stopping a running version.
///
/// `domain` picks the signature policy: a core package is refused when it is
/// unsigned even on a host whose `allow_insecure_install` is on (ADR-0050).
pub fn verify(
    paths: &Paths,
    path: &Path,
    domain: Domain,
    allow_insecure: bool,
    opt_in_hooks: bool,
) -> Result<Verified, ProblemError> {
    let (package, signature_verified, domain) =
        package::verify_package_for(path, domain, allow_insecure, &paths.trust_dir)?;
    verify_package(paths, package, signature_verified, domain, opt_in_hooks)
}

fn verify_package(
    paths: &Paths,
    package: Package,
    signature_verified: bool,
    domain: Domain,
    opt_in_hooks: bool,
) -> Result<Verified, ProblemError> {
    let devices = package
        .manifest
        .compat
        .as_ref()
        .map(|spec| spec.devices.clone())
        .unwrap_or_default();
    if let Some(reason) = compat::verdict_reason(compat::evaluate(
        crate::platform::target(),
        &devices,
        &compat::detect(paths, MAX_SCHEMA, MAX_PROTOCOL),
    )) {
        // A restricted package on the wrong device generation is the same
        // family as a host triple mismatch: the host cannot run it (400).
        return Err(Problem::UnsupportedPlatform.error(reason));
    }
    ensure_hooks_allowed(&package, opt_in_hooks)?;
    let interpreter = prepare(&package)?;
    Ok(Verified {
        package,
        signature_verified,
        interpreter,
        domain,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::test_support::{
        core_package_at, install_test_trust, package_at, test_signing_key, unsigned_core_package_at,
    };
    use crate::platform::test_support::TempDir;

    /// The comparator the upgrade gates share: numeric fields numerically, a
    /// shorter version is equal to its own prefix.
    #[test]
    fn versions_compare_field_by_field() {
        use std::cmp::Ordering;
        assert_eq!(compare_versions("1.0.10", "1.0.9"), Ordering::Greater);
        assert_eq!(compare_versions("2.0.0", "10.0.0"), Ordering::Less);
        assert_eq!(compare_versions("1.2.3", "1.2.3"), Ordering::Equal);
        assert_eq!(compare_versions("1.2", "1.2.0"), Ordering::Equal);
    }

    /// The domain vocabulary is small enough to read in one place: two spellings
    /// and the four rules that differ between them.
    #[test]
    fn the_domain_is_the_callers_fact_and_carries_the_rules() {
        assert_eq!(Domain::parse("plugin"), Some(Domain::Plugin));
        assert_eq!(Domain::parse("core"), Some(Domain::Core));
        assert_eq!(Domain::parse("builtin"), None);
        assert_eq!(Domain::default(), Domain::Plugin);
        assert_eq!(Domain::Plugin.as_str(), "plugin");
        assert_eq!(Domain::Core.as_str(), "core");

        assert!(Domain::Plugin.allows_insecure());
        assert!(!Domain::Core.allows_insecure());
        assert!(Domain::Plugin.records_location());
        assert!(!Domain::Core.records_location());
        assert!(Domain::Plugin.allows_downgrade());
        assert!(!Domain::Core.allows_downgrade());
    }

    /// The trust root of a fresh host, with the shared test key installed.
    fn host() -> (TempDir, Paths) {
        let temp = TempDir::new();
        let paths = Paths::under(temp.path());
        install_test_trust(&paths.trust_dir);
        (temp, paths)
    }

    fn write(temp: &TempDir, name: &str, bytes: &[u8]) -> std::path::PathBuf {
        let path = temp.path().join(name);
        std::fs::write(&path, bytes).expect("write package");
        path
    }

    /// Injection: an unsigned core must be refused even on a host that accepts
    /// unsigned plugins. Replacing the package with a signed one turns the same
    /// call green.
    #[test]
    fn an_unsigned_core_is_refused_even_when_unsigned_plugins_are_allowed() {
        let (temp, paths) = host();
        let unsigned_core = write(
            &temp,
            "unsigned-core.spk",
            &unsigned_core_package_at("core-demo", "1.0.0"),
        );

        // The host-level opt-in is what an unsigned *plugin* needs...
        let unsigned_plugin = write(
            &temp,
            "unsigned-plugin.spk",
            &package_at("demo", "1.0.0", None),
        );
        verify(&paths, &unsigned_plugin, Domain::Plugin, true, false)
            .expect("unsigned plugin under allow_insecure_install");
        assert!(verify(&paths, &unsigned_plugin, Domain::Plugin, false, false).is_err());
        // ...and it stops at the core domain, naming the reason without
        // pointing the operator at a setting that cannot help.
        let error = verify(&paths, &unsigned_core, Domain::Core, true, false)
            .err()
            .expect("an unsigned core is host code");
        assert!(error.detail().contains("system component"), "{error}");
        assert!(
            error.detail().contains("sign it with a key in trust.d"),
            "{error}"
        );
        assert!(
            !error.detail().contains("allow_insecure_install"),
            "the core refusal must not mention the plugin-only setting: {error}"
        );
        // The declaration routes the package to the core half, and the core
        // policy has no insecure opt-in: the same upload that widens a plugin
        // cannot hand the host an unsigned system component.
        let error = verify(&paths, &unsigned_core, Domain::Plugin, true, false)
            .err()
            .expect("routing does not loosen the core policy");
        assert!(error.detail().contains("system component"), "{error}");

        let signed = write(
            &temp,
            "signed.spk",
            &core_package_at("core-demo", "1.0.0", &test_signing_key()),
        );
        verify(&paths, &signed, Domain::Core, true, false).expect("a host-signed core");
        // The same package through the plugin door installs too: it routes.
        verify(&paths, &signed, Domain::Plugin, true, false)
            .expect("a core package routes to the core half");
    }

    /// Injection: a package whose signature does not verify is refused for both
    /// domains, and the same package signed by the trusted key installs.
    #[test]
    fn a_core_with_a_broken_signature_is_refused() {
        let (temp, paths) = host();
        let rogue = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        // The manifest claims the trusted `test` key, but another key signed it.
        let broken = write(
            &temp,
            "broken.spk",
            &core_package_at("core-demo", "1.0.0", &rogue),
        );
        let error = verify(&paths, &broken, Domain::Core, true, false)
            .err()
            .expect("the manifest signature does not verify");
        assert!(error.detail().contains("signature is invalid"), "{error}");
        // A plugin cannot claim the core signature policy either, and the
        // insecure opt-in only widens signatures — a plugin package it accepts
        // stays a plugin.
        assert!(verify(&paths, &broken, Domain::Plugin, false, false).is_err());
        let broken_plugin = write(
            &temp,
            "broken-plugin.spk",
            &package_at("demo", "1.0.0", Some(&rogue)),
        );
        assert!(verify(&paths, &broken_plugin, Domain::Plugin, false, false).is_err());
        assert!(verify(&paths, &broken_plugin, Domain::Plugin, true, false).is_ok());

        let good = write(
            &temp,
            "good.spk",
            &core_package_at("core-demo", "1.0.0", &test_signing_key()),
        );
        verify(&paths, &good, Domain::Core, true, false).expect("the trusted key installs it");
    }

    #[test]
    fn hooks_are_allowed_by_default_only_with_the_hooks_feature() {
        assert!(hooks_allowed(true));
        assert_eq!(hooks_allowed(false), cfg!(feature = "hooks"));
    }

    #[test]
    fn replace_plan_decides_from_free_old_and_new_sizes() {
        // Fresh installs need the whole package to fit.
        assert_eq!(replace_plan(100, None, 100), ReplacePlan::Fresh);
        assert_eq!(replace_plan(99, None, 100), ReplacePlan::NoSpace);
        // A backup is only safe while the new copy also fits next to the old one.
        assert_eq!(replace_plan(100, Some(80), 100), ReplacePlan::Backup);
        assert_eq!(replace_plan(150, Some(1), 100), ReplacePlan::Backup);
        // Reclaiming the old version is the fallback when both copies cannot coexist.
        assert_eq!(replace_plan(99, Some(80), 100), ReplacePlan::Reclaim);
        assert_eq!(replace_plan(20, Some(80), 100), ReplacePlan::Reclaim);
        assert_eq!(replace_plan(19, Some(80), 100), ReplacePlan::NoSpace);
        assert_eq!(replace_plan(0, Some(100), 100), ReplacePlan::Reclaim);
        assert_eq!(replace_plan(0, Some(98), 100), ReplacePlan::NoSpace);
    }
}
