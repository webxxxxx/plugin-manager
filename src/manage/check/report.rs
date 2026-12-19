//! The `plugin verify` report: one value projection for the CLI and the
//! control channel (#425).
//!
//! `plugin verify --json` and `svcd.verify` describe the same inspected
//! package, so the fields live here instead of in the CLI's renderer. The
//! host half (does this package match this machine, which interpreter) needs
//! the platform layer, which is why it is a domain function rather than a
//! presentation one.

use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::schema::{MAX_PROTOCOL, MAX_SCHEMA};
use crate::platform::compat;
use crate::platform::paths::Paths;

use crate::manage::model::manifest::Inspection;

/// Read, size-check and verify one package file. The CLI and the control
/// method share this so the two error paths cannot drift (#430).
pub fn inspect_file(
    paths: &Paths,
    path: &Path,
    pubkey: Option<&Path>,
) -> Result<(Vec<u8>, Inspection), ProblemError> {
    let metadata = fs::metadata(path).map_err(|error| {
        Problem::Invalid.error(format!("cannot read {}: {}", path.display(), error))
    })?;
    if metadata.len() > crate::manage::MAX_PACKAGE_BYTES {
        return Err(Problem::TooLarge.error(format!(
            "package exceeds {} MiB",
            crate::manage::MAX_PACKAGE_BYTES / (1024 * 1024)
        )));
    }
    let bytes = fs::read(path).map_err(|error| {
        Problem::Invalid.error(format!("cannot read {}: {}", path.display(), error))
    })?;
    let explicit_key = match pubkey {
        Some(key) => Some(fs::read(key).map_err(|error| {
            Problem::Invalid.error(format!("cannot read {}: {}", key.display(), error))
        })?),
        None => None,
    };
    let inspection =
        crate::manage::inspect_bytes_with(&bytes, explicit_key.as_deref(), &paths.trust_dir)?;
    Ok((bytes, inspection))
}

/// The host facts a verify report carries.
pub struct VerifyHost {
    pub matches_host: bool,
    pub device: Option<String>,
    pub interpreter: Option<String>,
}

/// Where this package would run on this host.
pub fn verify_host(paths: &Paths, inspection: &Inspection) -> VerifyHost {
    let host = compat::detect(paths, MAX_SCHEMA, MAX_PROTOCOL);
    VerifyHost {
        matches_host: inspection.package.manifest.platform == host.platform,
        device: host.device,
        interpreter: crate::manage::prepare(&inspection.package)
            .ok()
            .flatten()
            .map(|interpreter| interpreter.path),
    }
}

/// The `ok: true` report. A refused package never reaches this function; the
/// caller projects the failure with the same `file` key.
pub fn verify_json(file: &str, bytes: &[u8], inspection: &Inspection, host: &VerifyHost) -> Value {
    let manifest = &inspection.package.manifest;
    let mut signature = json!({
        "state": inspection.signature.state,
        "trusted": inspection.signature.trusted,
    });
    if let Some(key_id) = &inspection.signature.key_id {
        signature["keyId"] = Value::String(key_id.clone());
    }
    let warnings = manifest.capability_effect_warnings();
    json!({
        "ok": true,
        "file": file,
        "id": manifest.id(),
        "name": manifest.name,
        "displayName": manifest.name,
        "version": manifest.version,
        "platform": manifest.platform,
        "schema": manifest.schema,
        "size": bytes.len(),
        "sha256": crate::manage::hex_sha256(bytes),
        "capabilities": manifest
            .capabilities
            .iter()
            .map(|capability| capability.name.clone())
            .collect::<Vec<_>>(),
        "compat": match &manifest.compat {
            Some(spec) => json!(spec.devices),
            None => Value::Null,
        },
        "signature": signature,
        "host": {
            "matchesHost": host.matches_host,
            "device": host.device,
            "interpreter": host.interpreter,
        },
        "files": manifest.files.len(),
        "warnings": warnings,
    })
}
