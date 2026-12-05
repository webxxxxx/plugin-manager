//! Which signature policy an install domain gets (ADR-0050): whether a missing
//! signature is a refusal depends on where the package is going.

use super::*;

/// Verify one install package under its domain's signature policy (ADR-0050).
///
/// `allow_insecure` is the host-level opt-in for *plugin* uploads. A core
/// package is host code, so the opt-in does not reach it: an unsigned core is
/// refused even when `allow_insecure_install = on`. The bool is true when the
/// signature was verified; false means the insecure fallback accepted the
/// package.
pub fn verify_package_for(
    path: &Path,
    domain: Domain,
    allow_insecure: bool,
    trust_dir: &Path,
) -> Result<(Package, bool), ProblemError> {
    let mode = match domain {
        Domain::Plugin => SignatureMode::Required,
        Domain::Core => SignatureMode::RequiredCore,
    };
    if domain.allows_insecure() && allow_insecure {
        return match verify_package_mode(path, mode, trust_dir) {
            Ok(package) => Ok((package, true)),
            Err(_) => verify_package_with(path, SignatureCheck::AllowUnsigned, trust_dir)
                .map(|package| (package, false)),
        };
    }
    verify_package_mode(path, mode, trust_dir).map(|package| (package, true))
}

/// Read and verify one package with the signature mode the caller's domain
/// chose, instead of the plugin default [`SignatureCheck::Required`].
fn verify_package_mode(
    path: &Path,
    mode: SignatureMode,
    trust_dir: &Path,
) -> Result<Package, ProblemError> {
    let bytes = read_package_bytes(path)?;
    verify_bytes_mode(&bytes, mode, None, trust_dir).map(|(package, _)| package)
}
