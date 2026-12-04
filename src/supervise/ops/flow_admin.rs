//! The authoring side of orchestration (#508): validate a candidate flow
//! definition, list the step targets a definition may call, and install or
//! delete a definition in `services.d`.
//!
//! The runtime operations (roster, runs, run, cancel, trigger) live in
//! [`super::flow`]. This file only owns the definition lifecycle, and it is the
//! one place that writes a flow definition: the management face parses, the
//! daemon dispatches, and `Supervisor::reload` re-reads the file through the
//! same loader as boot, so "accepted here" and "accepted at boot" cannot drift.
//!
//! Everything here is `orchestrate`-gated: a lean build has no `flow` field to
//! validate and no composite service to delete.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::kernel::contract::{CapabilityName, Effect};
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::{Kind, Service, COMPOSITE_TAG};
use crate::orchestrate::model::run::StepState;
use crate::orchestrate::model::RunRecord;
use crate::orchestrate::ops::checkpoint::CheckpointStore;
use crate::orchestrate::ops::engine::Engine;
use crate::orchestrate::ops::resume::{holds_stream, rerun_steps, retry_plan, StepFacts};
use crate::orchestrate::ops::store::StoreLimits;
use crate::platform::clock::Clock;
use crate::supervise::model::definition;

use super::host::Supervisor;

/// One rejected definition, projected for `flow.validate`'s result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Issue {
    /// `flow.schema`, `flow.target`, … or `definition` for the document-level
    /// checks that run before the flow is parsed.
    pub code: String,
    pub detail: String,
}

/// What `validate` learned about one candidate definition.
pub(crate) struct Validation {
    /// The parsed service, present only when the candidate would load.
    pub service: Option<Service>,
    /// Every issue the load would report. A definition can be well-formed and
    /// still disturb another flow (a cycle), so `ok` requires both.
    pub issues: Vec<Issue>,
}

impl Validation {
    pub(crate) fn ok(&self) -> bool {
        self.service.is_some() && self.issues.is_empty()
    }
}

/// Validate one definition against the live registry without touching disk.
///
/// The candidate is inserted into a **clone** of the registry and the loader's
/// own resolve pass runs on that clone: target existence, self references,
/// dependency cycles and the derived `deps` all come from the production code
/// path instead of a copy of it.
pub(crate) fn validate(host: &Supervisor, value: &Value) -> Validation {
    let limits = &host.config.limits;
    let service = match definition::parse_definition(value, "", limits) {
        Ok(service) => service,
        Err(error) => {
            return Validation {
                service: None,
                issues: vec![project(&error.reason)],
            }
        }
    };
    if let Some(existing) = host.registry.get(&service.id) {
        if !is_composite(existing) {
            return Validation {
                service: None,
                issues: vec![Issue {
                    code: "definition".into(),
                    detail: format!(
                        "id \"{}\" already belongs to a {} service",
                        service.id,
                        existing.kind.as_str()
                    ),
                }],
            };
        }
    }
    let mut scratch = host.registry.clone();
    scratch.remove(&service.id);
    if let Err(reason) = scratch.insert(service.clone()) {
        return Validation {
            service: None,
            issues: vec![Issue {
                code: "definition".into(),
                detail: reason,
            }],
        };
    }
    let resolved = crate::orchestrate::resolve(&mut scratch, limits);
    let issues: Vec<Issue> = resolved
        .iter()
        .map(|issue| Issue {
            code: issue.error.code.as_str().to_string(),
            detail: issue.error.detail.clone(),
        })
        .collect();
    let survived = scratch.get(&service.id).is_some();
    Validation {
        service: survived.then_some(service),
        issues,
    }
}

/// The `flow.validate` result: `ok` plus every issue, so a caller can iterate
/// on a definition without treating a rejection as a transport error.
pub(crate) fn validation_json(validation: &Validation) -> Value {
    json!({
        "ok": validation.ok(),
        "issues": validation
            .issues
            .iter()
            .map(|issue| json!({"code": issue.code, "detail": issue.detail}))
            .collect::<Vec<_>>(),
    })
}

/// The step targets a flow definition may name: every callable capability with
/// the facts a step needs (effect, idempotency and the input schema). Composite
/// services are included because a flow may call another flow's entrance, and
/// the builtin `svc` because its `health` / `version` are step calls like any
/// other (the loader's target check only asks whether the capability exists).
pub(crate) fn targets(host: &Supervisor, only: Option<&str>) -> Value {
    let mut rows = Vec::new();
    for service in host.registry.values() {
        if only.is_some_and(|only| only != service.id.as_str()) {
            continue;
        }
        // The capability surface, not the kind, decides what is callable: a
        // plugin, a composite's entrance and the builtin `svc` all carry
        // capabilities, and the engine's step call reaches all three.
        for capability in service.contract.surface() {
            let mut row = json!({
                "service": service.id,
                "capability": capability.name.as_str(),
                "desc": capability.desc,
                "effect": effect_str(capability.effect),
                "idempotent": capability.idempotent,
                "stream": capability.stream,
                "state": service.state.as_str(),
                "kind": if service.kind == Kind::Plugin {
                    "plugin"
                } else if is_composite(service) {
                    "flow"
                } else {
                    "core"
                },
                "category": category(service),
            });
            if let Some(input) = &capability.input_schema {
                row["inputSchema"] = input.clone();
            }
            if let Some(output) = &capability.output_schema {
                row["outputSchema"] = output.clone();
            }
            rows.push(row);
        }
    }
    rows.sort_by(|left, right| {
        (left["service"].as_str(), left["capability"].as_str())
            .cmp(&(right["service"].as_str(), right["capability"].as_str()))
    });
    json!({ "targets": rows })
}

/// `flow.runs` with the optional filters a roster of runs needs: one flow, one
/// state, and a cap. The engine's order (active first, then the recent ring) is
/// preserved; the cap applies after the filters.
pub(crate) fn runs(
    engine: &Engine,
    flow: Option<&str>,
    state: Option<&str>,
    limit: Option<usize>,
) -> Value {
    let mut records: Vec<RunRecord> = engine
        .list()
        .into_iter()
        .filter(|record| flow.is_none_or(|flow| record.flow == flow))
        .filter(|record| state.is_none_or(|state| record.state.as_str() == state))
        .collect();
    if let Some(limit) = limit {
        records.truncate(limit);
    }
    json!({ "runs": records })
}

/// Delete one finished run record. Active runs are still owned by the engine,
/// so they are a conflict rather than a silent disappearance.
pub(crate) fn delete_run(engine: &mut Engine, id: &str) -> Result<Value, ProblemError> {
    engine.delete_run(id)?;
    Ok(json!({ "id": id, "deleted": true }))
}

/// Delete every finished run record of one flow; active runs stay.
pub(crate) fn clear_runs(engine: &mut Engine, flow: &str) -> Result<Value, ProblemError> {
    let removed = engine.clear_runs(flow)?;
    Ok(json!({ "flow": flow, "removed": removed }))
}

/// One definition written to `services.d`.
pub(crate) struct Applied {
    pub id: String,
    pub replaced: bool,
    pub path: String,
}

/// Validate and write one flow definition, without reloading.
pub(crate) struct PreparedUpsert {
    pub(crate) applied: Applied,
    pub(crate) target: PathBuf,
    pub(crate) existing: Option<(PathBuf, Value)>,
}

pub(crate) fn prepare_upsert(
    host: &Supervisor,
    value: &Value,
) -> Result<PreparedUpsert, ProblemError> {
    let validation = validate(host, value);
    if !validation.ok() {
        return Err(Problem::Invalid.error(issues_text(&validation.issues)));
    }
    let service = validation.service.expect("ok() implies a parsed service");
    let id = service.id.clone();
    let dir = host.config.paths.services_dir.clone();
    let target = dir.join(format!("{id}.json"));
    let existing = find_definition(&dir, &id).map_err(|error| {
        Problem::Internal.error(format!("cannot scan {}: {error}", dir.display()))
    })?;
    if let Some((path, document)) = &existing {
        if path != &target {
            return Err(Problem::Conflict.error(format!(
                "flow \"{id}\" is already defined in {}",
                display_name(path)
            )));
        }
        if !is_flow_document(document) {
            return Err(
                Problem::Conflict.error(format!("{} is not a flow definition", display_name(path)))
            );
        }
    }
    let bytes = definition_bytes(value)
        .map_err(|error| Problem::Invalid.error(format!("cannot encode definition: {error}")))?;
    if let Err(error) = fs::create_dir_all(&dir) {
        return Err(Problem::Internal.error(format!("cannot create {}: {error}", dir.display())));
    }
    if let Err(error) = write_atomic(&target, &bytes) {
        return Err(Problem::Invalid.error(format!("cannot write {}: {error}", target.display())));
    }
    Ok(PreparedUpsert {
        applied: Applied {
            id,
            replaced: existing.is_some(),
            path: target.display().to_string(),
        },
        target,
        existing,
    })
}

/// The reloaded daemon must still see the flow as a flow.
pub(crate) fn accept_upsert(host: &Supervisor, id: &str) -> Result<(), ProblemError> {
    if super::flow::is_flow(host, id) {
        Ok(())
    } else {
        Err(Problem::Invalid.error(format!(
            "the daemon rejected \"{id}\" after writing it; the previous definition was restored"
        )))
    }
}

/// Restore the pre-upsert bytes; the caller triggers the reload.
pub(crate) fn restore_upsert(prepared: &PreparedUpsert) {
    let result = match &prepared.existing {
        Some((path, document)) => definition_bytes(document)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            .and_then(|bytes| write_atomic(path, &bytes)),
        None => fs::remove_file(&prepared.target),
    };
    if let Err(error) = result {
        warn!(
            "flow.upsert: cannot roll back {}: {}",
            prepared.target.display(),
            error
        );
    }
}

/// Validate, write, reload and verify one flow definition.
pub(crate) fn upsert(
    host: &mut Supervisor,
    engine: &mut Engine,
    clock: &Clock,
    value: &Value,
) -> Result<Applied, ProblemError> {
    let prepared = prepare_upsert(host, value)?;
    if let Err(error) = reload(host, engine, clock) {
        restore_upsert(&prepared);
        if let Err(again) = reload(host, engine, clock) {
            warn!(
                "flow.upsert: reload after rollback failed: {}",
                again.detail()
            );
        }
        return Err(error);
    }
    if let Err(error) = accept_upsert(host, &prepared.applied.id) {
        restore_upsert(&prepared);
        if let Err(again) = reload(host, engine, clock) {
            warn!(
                "flow.upsert: reload after rollback failed: {}",
                again.detail()
            );
        }
        return Err(error);
    }
    Ok(prepared.applied)
}

/// Remove one flow definition and its `.disabled` marker, then reload.
///
/// A flow with queued or running runs is a conflict unless `force`; forcing
/// stops the flow first, which cancels those runs through the engine.
/// One flow definition removed from disk, before the reload.
pub(crate) struct PreparedDelete;

pub(crate) fn prepare_delete(
    host: &mut Supervisor,
    engine: &mut Engine,
    clock: &Clock,
    id: &str,
    force: bool,
) -> Result<PreparedDelete, ProblemError> {
    let dir = host.config.paths.services_dir.clone();
    let Some((path, document)) = find_definition(&dir, id).map_err(|error| {
        Problem::Internal.error(format!("cannot scan {}: {error}", dir.display()))
    })?
    else {
        return Err(Problem::UnknownService.error(format!("no definition file for flow \"{id}\"")));
    };
    if !is_flow_document(&document) {
        return Err(
            Problem::Conflict.error(format!("{} is not a flow definition", display_name(&path)))
        );
    }
    let active = engine
        .list()
        .iter()
        .any(|record| record.flow == id && !record.state.is_finished());
    if active {
        if !force {
            return Err(Problem::Conflict.error(format!(
                "flow \"{id}\" has queued or running runs; pass force to cancel them"
            )));
        }
        super::flow::stop(host, engine, id, clock)?;
    }
    fs::remove_file(&path).map_err(|error| {
        Problem::Internal.error(format!("cannot remove {}: {error}", path.display()))
    })?;
    engine.remove_flow_checkpoints(id);
    let marker = dir.join(format!("{id}.disabled"));
    match fs::remove_file(&marker) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => warn!("flow.delete: cannot remove {}: {}", marker.display(), error),
    }
    Ok(PreparedDelete)
}

pub(crate) fn delete(
    host: &mut Supervisor,
    engine: &mut Engine,
    clock: &Clock,
    id: &str,
    force: bool,
) -> Result<Value, ProblemError> {
    prepare_delete(host, engine, clock, id, force)?;
    reload(host, engine, clock)?;
    Ok(json!({ "id": id, "deleted": true }))
}

/// The checkpoints currently on disk (#518).
pub(crate) fn checkpoints(host: &Supervisor, flow: Option<&str>) -> Value {
    let settings = host.config.settings.flow();
    let store = CheckpointStore::new(
        &host.config.paths.data_dir,
        StoreLimits {
            runs_max: settings.checkpoint_max,
            keep_days: settings.checkpoint_keep_days,
        },
    );
    let rows: Vec<Value> = store
        .scan()
        .into_iter()
        .filter(|meta| flow.is_none_or(|flow| meta.flow == flow))
        .map(|meta| {
            json!({
                "run": meta.run,
                "flow": meta.flow,
                "mode": meta.mode,
                "queued_at": meta.queued_at,
                "finished_at": meta.finished_at,
                "resumed_from": meta.resumed_from,
            })
        })
        .collect();
    json!({ "checkpoints": rows })
}

/// Remove finished checkpoints by flow/age/all (#518).
pub(crate) fn clean_checkpoints(
    host: &Supervisor,
    clock: &Clock,
    flow: Option<&str>,
    older_than_days: Option<u32>,
    all: bool,
) -> Result<Value, ProblemError> {
    if !all && older_than_days.is_none() {
        return Err(Problem::Invalid.error("flow.checkpoint.clean needs older_than_days or all"));
    }
    let settings = host.config.settings.flow();
    let store = CheckpointStore::new(
        &host.config.paths.data_dir,
        StoreLimits {
            runs_max: settings.checkpoint_max,
            keep_days: settings.checkpoint_keep_days,
        },
    );
    let removed = store.clean(
        flow,
        if all { None } else { older_than_days },
        clock.epoch_ms(),
    );
    Ok(json!({ "removed": removed }))
}

/// Resume a finished run from its checkpoint (#518).
pub(crate) fn resume(
    host: &mut Supervisor,
    engine: &mut Engine,
    clock: &Clock,
    run: &str,
    from: Option<&str>,
    force: bool,
) -> Result<Value, ProblemError> {
    let Some(record) = engine.get(run) else {
        return Err(Problem::UnknownService.error(format!("unknown run: {run}")));
    };
    if !record.state.is_finished() {
        return Err(Problem::Conflict.error(format!("run {run} is still active")));
    }
    let flow_id = record.flow.clone();
    let Some(service) = host.registry.get(&flow_id) else {
        return Err(Problem::UnknownService.error(format!("unknown flow: {flow_id}")));
    };
    let Some(binding) = service
        .impl_ref
        .as_ref()
        .filter(|reference| reference.tag == COMPOSITE_TAG)
        .map(|reference| reference.binding.clone())
    else {
        return Err(Problem::UnknownService.error(format!("{flow_id} is not a flow")));
    };
    let flow = crate::orchestrate::parse(&binding, &host.config.limits)
        .map_err(|error| Problem::Invalid.error(error.to_string()))?;
    let Some(checkpoint) = engine.load_checkpoint(&flow_id, run) else {
        return Err(Problem::UnknownService.error(format!("run {run} has no checkpoint")));
    };
    if checkpoint.meta.binding != binding {
        return Err(Problem::Conflict
            .error("the flow definition changed since this checkpoint; resume refused"));
    }
    let step = match from {
        Some(step) => {
            if checkpoint.meta.mode != "each" {
                return Err(Problem::Conflict.error(
                    "resuming from a chosen step needs checkpoint on (flow.checkpoint=true)",
                ));
            }
            step.to_string()
        }
        None => checkpoint
            .steps
            .values()
            .find(|step| matches!(step.state, StepState::Failed | StepState::Running))
            .map(|step| step.id.clone())
            .ok_or_else(|| {
                Problem::Conflict.error(format!("run {run} has no failed or interrupted step"))
            })?,
    };
    let Some(definition) = flow.steps.iter().find(|definition| definition.id == step) else {
        return Err(Problem::Invalid.error(format!("step {step} is not in flow {flow_id}")));
    };
    let Some(step_checkpoint) = checkpoint.steps.get(&step) else {
        return Err(Problem::Invalid.error(format!("step {step} has no checkpoint")));
    };
    if holds_stream(&step_checkpoint.input) {
        return Err(Problem::Conflict.error(format!(
            "step {step} has a $stream input; it cannot be resumed"
        )));
    }
    let Some(target) = host.registry.get(&definition.target.service) else {
        return Err(Problem::UnknownService.error(format!(
            "step {step} targets unknown service \"{}\"",
            definition.target.service
        )));
    };
    let Some(capability) = target
        .contract
        .capability(&CapabilityName::new(definition.target.capability.clone()))
    else {
        return Err(Problem::UnknownService.error(format!(
            "step {step} targets unknown capability \"{}\"",
            definition.target.capability
        )));
    };
    if capability.effect == Effect::Write && !capability.idempotent && !force {
        return Err(Problem::Conflict.error(format!(
            "step {step} is a non-idempotent write; pass force to resume"
        )));
    }
    for id in rerun_steps(&flow, &checkpoint, &step) {
        if id == step {
            continue;
        }
        let definition = flow
            .steps
            .iter()
            .find(|definition| definition.id == id)
            .expect("rerun steps come from the flow");
        if let Some(step_checkpoint) = checkpoint.steps.get(&id) {
            if holds_stream(&step_checkpoint.input) {
                return Err(Problem::Conflict.error(format!(
                    "step {id} has a $stream input; it cannot be resumed"
                )));
            }
        }
        let Some(target) = host.registry.get(&definition.target.service) else {
            return Err(Problem::UnknownService.error(format!(
                "step {id} targets unknown service {}",
                definition.target.service
            )));
        };
        let Some(capability) = target
            .contract
            .capability(&CapabilityName::new(definition.target.capability.clone()))
        else {
            return Err(Problem::UnknownService.error(format!(
                "step {id} targets unknown capability {}",
                definition.target.capability
            )));
        };
        if capability.effect == Effect::Write && !capability.idempotent && !force {
            return Err(Problem::Conflict.error(format!(
                "step {id} can be re-run by this resume and is a non-idempotent write; pass force to resume"
            )));
        }
    }
    let resumed = engine
        .resume(flow_id, flow, binding, checkpoint, &step, force, clock)
        .map_err(|failure| Problem::Internal.error(failure.detail))?;
    Ok(json!({ "run_id": resumed, "resumed_from": run }))
}

/// `flow.run` 附带的只读 `retry` 投影（#556）。它不会失败：run、flow 或
/// checkpoint 解析不了时返回 `eligible: false` 和原因，运行详情照常渲染。
pub(crate) fn retry_projection(host: &Supervisor, engine: &Engine, run: &str) -> Value {
    let Some(record) = engine.get(run) else {
        return retry_off(format!("unknown run: {run}"));
    };
    if !record.state.is_finished() {
        return retry_off("run is still active".to_string());
    }
    let Some(service) = host.registry.get(&record.flow) else {
        return retry_off(format!("unknown flow: {}", record.flow));
    };
    let Some(binding) = service
        .impl_ref
        .as_ref()
        .filter(|reference| reference.tag == COMPOSITE_TAG)
        .map(|reference| reference.binding.clone())
    else {
        return retry_off(format!("{} is not a flow", record.flow));
    };
    let Ok(flow) = crate::orchestrate::parse(&binding, &host.config.limits) else {
        return retry_off("the flow definition no longer parses".to_string());
    };
    let Some(checkpoint) = engine.load_checkpoint(&record.flow, run) else {
        return retry_off(format!("run {run} has no checkpoint"));
    };
    let plan = retry_plan(
        &flow,
        &checkpoint,
        record.state,
        checkpoint.meta.binding == binding,
        |id| {
            let definition = flow
                .steps
                .iter()
                .find(|step| step.id == id)
                .ok_or_else(|| format!("step {id} is not in flow {}", record.flow))?;
            let Some(target) = host.registry.get(&definition.target.service) else {
                return Err(format!(
                    "step {id} targets unknown service {}",
                    definition.target.service
                ));
            };
            let Some(capability) = target
                .contract
                .capability(&CapabilityName::new(definition.target.capability.clone()))
            else {
                return Err(format!(
                    "step {id} targets unknown capability {}",
                    definition.target.capability
                ));
            };
            Ok(StepFacts {
                effect: capability.effect,
                idempotent: capability.idempotent,
            })
        },
    );
    json!({
        "eligible": plan.eligible,
        "reason": plan.reason,
        "steps": plan.steps.iter().map(|step| json!({
            "id": step.id,
            "rerun": step.rerun,
            "force": step.force,
            "reason": step.reason,
        })).collect::<Vec<_>>(),
    })
}

fn retry_off(reason: String) -> Value {
    json!({ "eligible": false, "reason": reason, "steps": [] })
}

/// Rebuild the registry from disk and reinstall the armed triggers. This is the
/// same pair `svc reload` runs, so an upsert picks up exactly what a reload
/// would.
fn reload(host: &mut Supervisor, engine: &mut Engine, clock: &Clock) -> Result<(), ProblemError> {
    host.reload(clock)?;
    super::flow::sync(host, engine, clock);
    Ok(())
}

/// The file that declares `id`, with its parsed document. The loader treats the
/// JSON id as authoritative, so the file name alone is not enough.
pub(super) fn find_definition(dir: &Path, id: &str) -> io::Result<Option<(PathBuf, Value)>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    files.sort();
    for path in files {
        let Ok(bytes) = fs::read(&path) else {
            continue;
        };
        let Ok(document) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        if document.get("id").and_then(Value::as_str) == Some(id) {
            return Ok(Some((path, document)));
        }
    }
    Ok(None)
}

/// Write `bytes` through a sibling temporary file and a rename, refusing to
/// replace a symlink: an id is validated to a path-safe charset, and this is
/// the second half of that guarantee.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "refusing to replace a symlink",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("definition.json");
    let temporary = path.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
    fs::write(&temporary, bytes)?;
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

fn definition_bytes(value: &Value) -> Result<Vec<u8>, serde_json::Error> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn is_composite(service: &Service) -> bool {
    service
        .impl_ref
        .as_ref()
        .is_some_and(|reference| reference.tag == COMPOSITE_TAG)
}

/// A definition this module may overwrite or delete: it declares a flow and no
/// process. Anything else belongs to a plugin install or to an operator's exec
/// service and stays off-limits.
pub(super) fn is_flow_document(value: &Value) -> bool {
    value
        .as_object()
        .is_some_and(|object| object.contains_key("flow") && !object.contains_key("exec"))
}

pub(super) fn display_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .map(|name| format!("services.d/{name}"))
        .unwrap_or_else(|| path.display().to_string())
}

/// The editor groups targets by the capability domain, not by carrier kind.
fn category(service: &crate::kernel::registry::Service) -> &'static str {
    match service.id.as_str() {
        "file" => "file",
        "script" => "script",
        "url" => "url",
        _ if service.kind == Kind::Plugin => "plugin",
        _ if is_composite(service) => "flow",
        _ => "core",
    }
}

fn effect_str(effect: Effect) -> &'static str {
    match effect {
        Effect::Pure => "pure",
        Effect::Read => "read",
        Effect::Write => "write",
    }
}

/// Project one loader reason onto `{code, detail}`. Flow errors are already
/// `flow.<code>: <detail>`; everything else is a document-level rejection.
fn project(reason: &str) -> Issue {
    match reason.split_once(": ") {
        Some((code, detail)) if code.starts_with("flow.") => Issue {
            code: code.to_string(),
            detail: detail.to_string(),
        },
        _ => Issue {
            code: "definition".to_string(),
            detail: reason.to_string(),
        },
    }
}

fn issues_text(issues: &[Issue]) -> String {
    issues
        .iter()
        .map(|issue| format!("{}: {}", issue.code, issue.detail))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_builtin_is_categorized_as_file() {
        let service = crate::kernel::registry::Service::builtin_file(
            &crate::platform::limits::test_default(),
        );
        assert_eq!(category(&service), "file");
        let url =
            crate::kernel::registry::Service::builtin_url(&crate::platform::limits::test_default());
        assert_eq!(category(&url), "url");
    }

    /// The samples under `samples/flows` are documentation that must stay
    /// loadable. This drives the production path (definition parse, one shared
    /// registry, then the resolver) instead of a second JSON schema.
    #[test]
    fn every_sample_flow_loads_and_resolves() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("samples")
            .join("flows");
        let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(&dir)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", dir.display()))
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
            .collect();
        paths.sort();
        assert!(
            paths.len() >= 9,
            "{}: expected the builtin and complex samples, found {}",
            dir.display(),
            paths.len()
        );

        let limits = crate::platform::limits::test_default();
        let mut registry = crate::kernel::registry::Registry::with_builtin(&limits);
        let mut ids = Vec::new();
        for path in &paths {
            let bytes =
                std::fs::read(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let value: Value = serde_json::from_slice(&bytes)
                .unwrap_or_else(|error| panic!("{}: invalid JSON: {error}", path.display()));
            let stem = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            let service = definition::parse_definition(&value, stem, &limits)
                .unwrap_or_else(|error| panic!("{}: {}", path.display(), error.reason));
            assert_eq!(
                service.id,
                stem,
                "{}: the file stem must be the flow id",
                path.display()
            );
            registry
                .insert(service.clone())
                .unwrap_or_else(|reason| panic!("{}: {reason}", path.display()));
            ids.push(service.id);
        }

        let issues = crate::orchestrate::resolve(&mut registry, &limits);
        let rejected: Vec<String> = issues
            .iter()
            .map(|issue| format!("{}: {}", issue.id, issue.error))
            .collect();
        assert!(rejected.is_empty(), "rejected sample flow(s): {rejected:?}");
        // One sample must exist per builtin service; the rest are combinations.
        for id in [
            "sample-svc-probe",
            "sample-url-fetch",
            "sample-script-report",
            "sample-file-roundtrip",
        ] {
            assert!(
                ids.iter().any(|present| present == id),
                "missing the builtin sample {id}"
            );
        }
        for id in ids {
            assert!(registry.get(&id).is_some(), "the resolver removed {id}");
        }
    }
}
