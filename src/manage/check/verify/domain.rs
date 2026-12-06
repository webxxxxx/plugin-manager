//! Which domain an install goes into and which signature policy that domain
//! gets (ADR-0050): the caller names the door, the manifest may name the half.

use super::*;

use crate::kernel::registry::Kind;

/// Verify one install package under its domain's signature policy (ADR-0050).
///
/// `allow_insecure` is the host-level opt-in for *plugin* uploads. A core
/// package is host code, so the opt-in does not reach it: an unsigned core is
/// refused even when `allow_insecure_install = on`. The bool is true when the
/// signature was verified; false means the insecure fallback accepted the
/// package. The returned domain is the one the caller must commit with — a
/// package that declares `kind: core` routes to the core half.
pub fn verify_package_for(
    path: &Path,
    domain: Domain,
    allow_insecure: bool,
    trust_dir: &Path,
) -> Result<(Package, bool, Domain), ProblemError> {
    let bytes = read_package_bytes(path)?;
    verify_bytes_for(&bytes, domain, allow_insecure, trust_dir)
}

/// [`verify_package_for`] on bytes the caller already holds.
pub fn verify_bytes_for(
    bytes: &[u8],
    domain: Domain,
    allow_insecure: bool,
    trust_dir: &Path,
) -> Result<(Package, bool, Domain), ProblemError> {
    // The declaration decides the half *before* the signature policy is picked:
    // a core package never gets the looser plugin policy, whichever door it
    // came in by.
    let domain = resolve_domain(domain, declared_kind(bytes)?);
    let mode = match domain {
        Domain::Plugin => SignatureMode::Required,
        Domain::Core => SignatureMode::RequiredCore,
    };
    let (package, verified) = if domain.allows_insecure() && allow_insecure {
        match verify_bytes_mode(bytes, mode, None, trust_dir) {
            Ok((package, _)) => (package, true),
            Err(_) => (
                verify_bytes_with(bytes, SignatureCheck::AllowUnsigned, trust_dir)?,
                false,
            ),
        }
    } else {
        let (package, _) = verify_bytes_mode(bytes, mode, None, trust_dir)?;
        (package, true)
    };
    ensure_kind_matches(domain, &package.manifest)?;
    Ok((package, verified, domain))
}

/// Where a package installs, given the door the caller used and the half the
/// manifest declares (ADR-0050 revision).
///
/// One direction only: a `kind: core` package routes into the core half, so the
/// console's upload or a bare `plugin install <file>` lands it in `data/cores`
/// instead of writing host code into a plugin root. A plugin package never
/// routes the other way — a plugin in `data/cores` would be host-managed without
/// ever having been built as one, so that stays a refusal.
pub fn resolve_domain(requested: Domain, declared: Kind) -> Domain {
    match (requested, declared) {
        (Domain::Plugin, Kind::Core) => Domain::Core,
        _ => requested,
    }
}

/// Refuse a package whose manifest declares the other half of the host.
///
/// Routing ([`resolve_domain`]) handles the core half; this is the gate that
/// remains for the two paths that cannot route — a plugin declaration inside
/// `data/cores` (a packaging mistake: a plugin must be built as a core to be
/// host-managed) and an import/transfer that only knows the plugin half
/// (ADR-0050 revision).
pub(crate) fn ensure_kind_matches(domain: Domain, manifest: &Manifest) -> Result<(), ProblemError> {
    match (domain, manifest.kind) {
        (Domain::Plugin, Kind::Core) => Err(Problem::Conflict.error(format!(
            "{} is a system component package (kind: core): install it from the settings page \
             (设置 → 系统组件) or with `plugin install --core`, not through the plugin upload",
            manifest.id()
        ))),
        (Domain::Core, Kind::Plugin) => Err(Problem::Conflict.error(format!(
            "{} is a plugin package: a system component has to be built as one (`plugin bundle \
             --kind core`, the plugins release's CORE_LIST); republish it as a core package",
            manifest.id()
        ))),
        (Domain::Plugin, Kind::Plugin) | (Domain::Core, Kind::Core) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::test_support::{compat_manifest_value, parse_and_validate};

    fn manifest_with_kind(kind: Option<&str>) -> Manifest {
        let mut value = compat_manifest_value(None, None);
        if let Some(kind) = kind {
            value["kind"] = serde_json::json!(kind);
        }
        parse_and_validate(value).expect("manifest")
    }

    /// The declaration routes one way only: a core package becomes a system
    /// component whichever door it came in by, and a plugin never becomes host
    /// code.
    #[test]
    fn a_declared_kind_routes_to_its_half() {
        assert_eq!(resolve_domain(Domain::Plugin, Kind::Core), Domain::Core);
        assert_eq!(resolve_domain(Domain::Core, Kind::Core), Domain::Core);
        assert_eq!(resolve_domain(Domain::Plugin, Kind::Plugin), Domain::Plugin);
        assert_eq!(resolve_domain(Domain::Core, Kind::Plugin), Domain::Core);

        let error = ensure_kind_matches(Domain::Core, &manifest_with_kind(None))
            .expect_err("an undeclared package is a plugin");
        assert!(error.detail().contains("plugin package"), "{error}");
        // The gate stays for the paths that cannot route (an import or a bundle
        // transfer only knows the plugin half): a core declaration is refused
        // there instead of landing in a plugin root.
        let error = ensure_kind_matches(Domain::Plugin, &manifest_with_kind(Some("core")))
            .expect_err("an import cannot route");
        assert!(error.detail().contains("kind: core"), "{error}");
    }

    #[test]
    fn an_unknown_kind_is_rejected_at_parse_time() {
        let mut value = compat_manifest_value(None, None);
        value["kind"] = serde_json::json!("kernel");
        let error = parse_and_validate(value).expect_err("kind has two values");
        assert!(error.detail().contains("unknown variant"), "{error}");
    }
}
