//! `flow migrate`: move legacy `services.d` flow files into `<data>/flows`.
//!
//! The write side of ADR-0050. The loader keeps reading a flow from
//! `services.d` during the transition; this command is the operator's way to
//! finish the move. It is dry-run by default, validates the copy from its new
//! location before deleting the old file, and is idempotent: a second run finds
//! no legacy flow files and changes nothing.
//!
//! Conflicts follow the loader's rule: the `data/flows` copy wins. An identical
//! legacy copy is removed as a duplicate; a differing one is reported and left
//! in place because deleting it would lose data.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::kernel::failure::{Problem, ProblemError};
use crate::supervise::model::definition::{self, DefinitionDir};

use super::flow_admin::{is_flow_document, write_atomic};
use super::host::Supervisor;

/// One flow file found in the legacy root.
struct LegacyFlow {
    path: PathBuf,
    stem: String,
    id: String,
    value: Value,
    bytes: Vec<u8>,
    disabled: bool,
}

/// Move every legacy flow into `flows_dir`. `apply = false` only reports.
pub(crate) fn migrate(host: &mut Supervisor, apply: bool) -> Result<Value, ProblemError> {
    let (legacy, mut failed) = scan_legacy(&host.config.paths.services_dir, &host.config.limits)?;
    let services_dir = host.config.paths.services_dir.clone();
    let flows_dir = host.config.paths.flows_dir.clone();
    let limits = host.config.limits.clone();

    let mut migrated = Vec::new();
    let mut deduplicated = Vec::new();
    let mut conflicts = Vec::new();
    let mut planned: Vec<(String, PathBuf, Value)> = Vec::new();

    for flow in legacy {
        let target = flows_dir.join(format!("{}.json", flow.id));
        let from = format!("services.d/{}", flow.stem);
        let to = format!("flows/{}.json", flow.id);

        if !apply {
            if let Some((_, _, first)) = planned.iter().find(|(id, _, _)| *id == flow.id) {
                if *first == flow.value {
                    deduplicated.push(json!({
                        "id": flow.id,
                        "from": from,
                        "to": to,
                        "reason": "another legacy file declares the same id with identical content; it would be removed as a duplicate",
                    }));
                } else {
                    conflicts.push(json!({
                        "id": flow.id,
                        "from": from,
                        "to": to,
                        "reason": "another legacy file declares this id with different content; the flows copy would win and both legacy files would stay",
                    }));
                }
                continue;
            }
        }

        if target.exists() {
            match fs::read(&target)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            {
                Some(existing) if existing == flow.value => {
                    if !apply {
                        planned.push((flow.id.clone(), target.clone(), flow.value.clone()));
                        deduplicated.push(json!({
                            "id": flow.id,
                            "from": from,
                            "to": to,
                            "reason": "the flows copy is identical; the legacy file would be removed",
                        }));
                        continue;
                    }
                    if let Err(error) = move_disabled(&flow, &flows_dir) {
                        failed.push(json!({
                            "id": flow.id,
                            "from": from,
                            "reason": format!("identical copy found, but the disabled marker could not be moved: {error}"),
                        }));
                        continue;
                    }
                    match fs::remove_file(&flow.path) {
                        Ok(()) => {
                            host.record_migrated_origin(&flow.id);
                            deduplicated.push(json!({
                                "id": flow.id,
                                "from": from,
                                "to": to,
                                "reason": "removed the identical legacy copy; the flows copy was already loaded",
                            }));
                        }
                        Err(error) => failed.push(json!({
                            "id": flow.id,
                            "from": from,
                            "reason": format!("flows copy is identical but the legacy file could not be removed: {error}"),
                        })),
                    }
                    continue;
                }
                Some(_) => {
                    conflicts.push(json!({
                        "id": flow.id,
                        "from": from,
                        "to": to,
                        "reason": "a different flow with this id already exists in data/flows; the flows copy wins and the legacy file is left in place",
                    }));
                    continue;
                }
                None => {
                    conflicts.push(json!({
                        "id": flow.id,
                        "from": from,
                        "to": to,
                        "reason": "the target file exists but is not readable as a flow definition; it was left in place",
                    }));
                    continue;
                }
            }
        }

        if !apply {
            planned.push((flow.id.clone(), target.clone(), flow.value.clone()));
            migrated.push(json!({ "id": flow.id, "from": from, "to": to }));
            continue;
        }

        if let Err(error) = fs::create_dir_all(&flows_dir) {
            failed.push(json!({
                "id": flow.id,
                "from": from,
                "reason": format!("cannot create {}: {error}", flows_dir.display()),
            }));
            continue;
        }
        if let Err(error) = write_atomic(&target, &flow.bytes) {
            failed.push(json!({
                "id": flow.id,
                "from": from,
                "reason": format!("cannot write {}: {error}", target.display()),
            }));
            continue;
        }
        // Validation reads the file from its new root through the same loader
        // path a reload uses. It must win the id, not merely parse: a core
        // definition or a drop-in script in `services.d` still owns its id
        // after the move, and deleting the legacy flow would silently lose it.
        let loaded = definition::load_services(&services_dir, &flows_dir, &limits);
        let moved = loaded.sources.get(&flow.id).is_some_and(|origin| {
            origin.directory == DefinitionDir::Flows && origin.file == format!("{}.json", flow.id)
        }) && loaded
            .registry
            .get(&flow.id)
            .is_some_and(definition::is_flow_service);
        if !moved {
            let _ = fs::remove_file(&target);
            failed.push(json!({
                "id": flow.id,
                "from": from,
                "reason": format!("{} would not be the loaded flow after the move (the id is owned by a core definition or another file); the legacy file was kept", to),
            }));
            continue;
        }
        if let Err(error) = move_disabled(&flow, &flows_dir) {
            let _ = fs::remove_file(&target);
            let _ = fs::remove_file(flows_dir.join(format!("{}.disabled", flow.id)));
            failed.push(json!({
                "id": flow.id,
                "from": from,
                "reason": format!("cannot move the disabled marker; the legacy file was kept: {error}"),
            }));
            continue;
        }
        match fs::remove_file(&flow.path) {
            Ok(()) => {
                host.record_migrated_origin(&flow.id);
                migrated.push(json!({ "id": flow.id, "from": from, "to": to }));
            }
            Err(error) => failed.push(json!({
                "id": flow.id,
                "from": from,
                "reason": format!("copied and validated as {to}, but the legacy file could not be removed: {error}"),
            })),
        }
    }

    let changed = apply && (!migrated.is_empty() || !deduplicated.is_empty());
    if changed {
        host.request_rescan();
    }
    Ok(json!({
        "dry_run": !apply,
        "migrated": migrated,
        "deduplicated": deduplicated,
        "conflicts": conflicts,
        "failed": failed,
    }))
}

/// Move the `<id>.disabled` sidecar when the legacy flow had one. The marker is
/// part of the definition's boot state, so dropping it would silently enable a
/// flow the operator had disabled.
fn move_disabled(flow: &LegacyFlow, flows_dir: &Path) -> std::io::Result<()> {
    if !flow.disabled {
        return Ok(());
    }
    let target = flows_dir.join(format!("{}.disabled", flow.id));
    write_atomic(&target, b"")?;
    let legacy = flow.path.with_file_name(format!("{}.disabled", flow.id));
    match fs::remove_file(&legacy) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn scan_legacy(
    services_dir: &Path,
    limits: &crate::platform::limits::Limits,
) -> Result<(Vec<LegacyFlow>, Vec<Value>), ProblemError> {
    let mut flows = Vec::new();
    let mut failed = Vec::new();
    for path in json_files(services_dir)? {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("")
            .to_string();
        let from = format!("services.d/{}", stem);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                failed.push(json!({
                    "id": stem,
                    "from": from,
                    "reason": format!("cannot read the legacy file: {error}"),
                }));
                continue;
            }
        };
        let value: Value = match serde_json::from_slice(&bytes) {
            Ok(value) => value,
            // Invalid JSON is already a loader issue; migration only moves
            // documents it can identify as flows.
            Err(_) => continue,
        };
        if !is_flow_document(&value) {
            continue;
        }
        let id = value
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or(&stem)
            .to_string();
        if !crate::kernel::registry::valid_id(&id) {
            failed.push(json!({
                "id": id,
                "from": from,
                "reason": "the declared flow id is not path-safe; fix the definition before migrating it",
            }));
            continue;
        }
        if let Err(error) = definition::parse_definition(&value, &stem, limits) {
            failed.push(json!({
                "id": id,
                "from": from,
                "reason": error.reason,
            }));
            continue;
        }
        let disabled = services_dir.join(format!("{}.disabled", id)).exists();
        flows.push(LegacyFlow {
            path,
            stem,
            id,
            value,
            bytes,
            disabled,
        });
    }
    Ok((flows, failed))
}

fn json_files(dir: &Path) -> Result<Vec<PathBuf>, ProblemError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(Problem::Internal.error(format!("cannot read {}: {error}", dir.display())))
        }
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json")
        })
        .collect();
    files.sort();
    Ok(files)
}
