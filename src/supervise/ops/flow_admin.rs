//! The authoring side of orchestration (#508): validate a candidate flow
//! definition, list the step targets a definition may call, and install or
//! delete a definition in `<data>/flows` (ADR-0050). `services.d` is still read
//! for legacy flows by the loader, by `flow.get`, and by the conflict checks
//! here; only a delete follows a flow back to its old copy.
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
use crate::supervise::model::definition::{self, DefinitionDir};

mod read;

pub(crate) use self::read::{
    checkpoints, retry_projection, runs, targets, validate, validation_json,
};

use super::host::Supervisor;

/// Optimistic-concurrency precondition for a definition write (#626/#627).
///
/// The HTTP editor requires a match when replacing an existing definition;
/// CLI/MCP callers do not. Keeping both facts in one value avoids threading two
/// parallel parameters through the command, driver and supervisor layers.
#[derive(Clone, Debug, Default)]
pub(crate) struct Precondition {
    pub if_match: Option<String>,
    pub required: bool,
}

/// One rejected definition, projected for `flow.validate`'s result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Issue {
    /// `flow.schema`, `flow.target`, … or `definition` for the document-level
    /// checks that run before the flow is parsed.
    pub code: String,
    pub detail: String,
    /// issue 说的那条流（#607）。只有候选连 id 都没有时才会缺——那种文档在
    /// 别的东西能点名它之前就已经被拒了。
    pub flow: Option<String>,
    /// detail 点名的那个 step。构造时从文案里推导一次，之后就是数据。
    pub step: Option<String>,
    /// 指进候选定义的 JSON 指针，字段能确定时才给。
    pub path: Option<String>,
}

/// 一条 issue 的身份，用来把 registry 本来就有的问题从候选的答案里减掉。
pub(crate) type IssueKey = (String, String, String);

impl Issue {
    fn key(&self) -> IssueKey {
        (
            self.flow.clone().unwrap_or_default(),
            self.code.clone(),
            self.detail.clone(),
        )
    }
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

/// One definition written to `<data>/flows`.
pub(crate) struct Applied {
    pub id: String,
    pub replaced: bool,
    pub path: String,
}

/// Validate and write one flow definition, without reloading.
pub(crate) struct PreparedUpsert {
    pub(crate) applied: Applied,
    pub(crate) target: PathBuf,
    pub(crate) existing: Option<LocatedFlow>,
}

pub(crate) fn prepare_upsert(
    host: &Supervisor,
    value: &Value,
    precondition: &Precondition,
) -> Result<PreparedUpsert, ProblemError> {
    let validation = validate(host, value);
    if !validation.ok() {
        return Err(Problem::Invalid.error(issues_text(&validation.issues)));
    }
    let service = validation.service.expect("ok() implies a parsed service");
    let id = service.id.clone();
    // New flows always land in the data root (ADR-0050). `services.d` is only
    // read: a legacy flow is superseded by the new copy, and a non-flow
    // definition still owns its id.
    let dir = host.config.paths.flows_dir.clone();
    let target = dir.join(format!("{id}.json"));
    let existing = find_definition(&dir, DefinitionDir::Flows, &id).map_err(|error| {
        Problem::Internal.error(format!("cannot scan {}: {error}", dir.display()))
    })?;
    let legacy = find_definition(
        &host.config.paths.services_dir,
        DefinitionDir::Services,
        &id,
    )
    .map_err(|error| {
        Problem::Internal.error(format!(
            "cannot scan {}: {error}",
            host.config.paths.services_dir.display()
        ))
    })?;
    if let Some(legacy) = &legacy {
        if !is_flow_document(&legacy.document) {
            return Err(Problem::Conflict.error(format!(
                "{} is not a flow definition; the id belongs to that service",
                display_name(&legacy.path)
            )));
        }
    }
    if let Some(existing) = &existing {
        if existing.path != target {
            return Err(Problem::Conflict.error(format!(
                "flow \"{id}\" is already defined in {}",
                display_name(&existing.path)
            )));
        }
        if !is_flow_document(&existing.document) {
            return Err(Problem::Conflict.error(format!(
                "{} is not a flow definition",
                display_name(&existing.path)
            )));
        }
    }
    let current = existing
        .as_ref()
        .or(legacy.as_ref())
        .map(|flow| &flow.document);
    check_precondition(current, precondition)?;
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
            replaced: existing.is_some() || legacy.is_some(),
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
        Some(flow) => definition_bytes(&flow.document)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
            .and_then(|bytes| write_atomic(&flow.path, &bytes)),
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

/// One flow definition removed from disk, before the reload.
pub(crate) struct PreparedDelete;

pub(crate) fn prepare_delete(
    host: &mut Supervisor,
    engine: &mut Engine,
    clock: &Clock,
    id: &str,
    force: bool,
) -> Result<PreparedDelete, ProblemError> {
    let flows_dir = host.config.paths.flows_dir.clone();
    let legacy_dir = host.config.paths.services_dir.clone();
    let flows = find_definition(&flows_dir, DefinitionDir::Flows, id).map_err(|error| {
        Problem::Internal.error(format!("cannot scan {}: {error}", flows_dir.display()))
    })?;
    let legacy = find_definition(&legacy_dir, DefinitionDir::Services, id).map_err(|error| {
        Problem::Internal.error(format!("cannot scan {}: {error}", legacy_dir.display()))
    })?;
    if let Some(flow) = &flows {
        if !is_flow_document(&flow.document) {
            return Err(Problem::Conflict.error(format!(
                "{} is not a flow definition",
                display_name(&flow.path)
            )));
        }
    }
    // A legacy `services.d` entry only belongs to the flow when it is a flow
    // document; an exec definition with the same id is somebody else's service.
    let (legacy_flow, legacy_other) = match legacy {
        Some(entry) if is_flow_document(&entry.document) => (Some(entry), None),
        other => (None, other),
    };
    if flows.is_none() && legacy_flow.is_none() {
        if let Some(flow) = legacy_other {
            return Err(Problem::Conflict.error(format!(
                "{} is not a flow definition",
                display_name(&flow.path)
            )));
        }
        return Err(Problem::UnknownService.error(format!("no definition file for flow \"{id}\"")));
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
    // Delete both copies: the intent is "this flow is gone", and leaving a
    // legacy file would resurrect it on the next reload.
    for (dir, entry) in [(flows_dir, flows), (legacy_dir, legacy_flow)] {
        if let Some(flow) = entry {
            fs::remove_file(&flow.path).map_err(|error| {
                Problem::Internal.error(format!("cannot remove {}: {error}", flow.path.display()))
            })?;
            let marker = dir.join(format!("{id}.disabled"));
            match fs::remove_file(&marker) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => warn!("flow.delete: cannot remove {}: {}", marker.display(), error),
            }
        }
    }
    engine.remove_flow_checkpoints(id);
    Ok(PreparedDelete)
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
    if definition.loop_.is_some() || definition.repeat.is_some() {
        return Err(Problem::Conflict.error(format!(
            "step {step} is a loop/repeat step; it is not a resume point yet"
        )));
    }
    let Some(step_checkpoint) = checkpoint.steps.get(&step) else {
        return Err(Problem::Invalid.error(format!("step {step} has no checkpoint")));
    };
    if holds_stream(&step_checkpoint.input) {
        return Err(Problem::Conflict.error(format!(
            "step {step} has a $stream input; it cannot be resumed"
        )));
    }
    // 值节点没有 target：纯计算，不存在「写副作用」需要 force（#601）。
    if let Some(step_target) = definition.target.as_ref() {
        let Some(target) = host.registry.get(&step_target.service) else {
            return Err(Problem::UnknownService.error(format!(
                "step {step} targets unknown service \"{}\"",
                step_target.service
            )));
        };
        let Some(capability) = target
            .contract
            .capability(&CapabilityName::new(step_target.capability.clone()))
        else {
            return Err(Problem::UnknownService.error(format!(
                "step {step} targets unknown capability \"{}\"",
                step_target.capability
            )));
        };
        if capability.effect == Effect::Write && !capability.idempotent && !force {
            return Err(Problem::Conflict.error(format!(
                "step {step} is a non-idempotent write; pass force to resume"
            )));
        }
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
        // 值节点没有 target，重跑它不会重放副作用（#601）。
        if let Some(step_target) = definition.target.as_ref() {
            let Some(target) = host.registry.get(&step_target.service) else {
                return Err(Problem::UnknownService.error(format!(
                    "step {id} targets unknown service {}",
                    step_target.service
                )));
            };
            let Some(capability) = target
                .contract
                .capability(&CapabilityName::new(step_target.capability.clone()))
            else {
                return Err(Problem::UnknownService.error(format!(
                    "step {id} targets unknown capability {}",
                    step_target.capability
                )));
            };
            if capability.effect == Effect::Write && !capability.idempotent && !force {
                return Err(Problem::Conflict.error(format!(
                    "step {id} can be re-run by this resume and is a non-idempotent write; pass force to resume"
                )));
            }
        }
    }
    let resumed = engine
        .resume(flow_id, flow, binding, checkpoint, &step, force, clock)
        .map_err(|failure| Problem::Internal.error(failure.detail))?;
    Ok(json!({ "run_id": resumed, "resumed_from": run }))
}

fn retry_off(reason: String) -> Value {
    json!({ "eligible": false, "reason": reason, "steps": [] })
}

/// One stored flow definition and the root it came from.
pub(crate) struct LocatedFlow {
    pub(crate) path: PathBuf,
    pub(crate) document: Value,
    pub(crate) directory: DefinitionDir,
}

/// Find `id` in one root. The JSON id is authoritative, so a file name match is
/// not enough.
fn find_definition(
    dir: &Path,
    directory: DefinitionDir,
    id: &str,
) -> io::Result<Option<LocatedFlow>> {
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
            return Ok(Some(LocatedFlow {
                path,
                document,
                directory,
            }));
        }
    }
    Ok(None)
}

/// The flow the daemon would use: `data/flows` first, then a legacy
/// `services.d` file.
pub(super) fn find_flow(
    paths: &crate::platform::paths::Paths,
    id: &str,
) -> io::Result<Option<LocatedFlow>> {
    if let Some(found) = find_definition(&paths.flows_dir, DefinitionDir::Flows, id)? {
        return Ok(Some(found));
    }
    find_definition(&paths.services_dir, DefinitionDir::Services, id)
}

/// Write `bytes` through a sibling temporary file and a rename, refusing to
/// replace a symlink: an id is validated to a path-safe charset, and this is
/// the second half of that guarantee.
pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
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

/// One place for the editor's optimistic-concurrency decision, so the
/// `(None, Some)` / `(Some, None)` branches are testable without a `Supervisor`.
fn check_precondition(
    existing: Option<&Value>,
    precondition: &Precondition,
) -> Result<(), ProblemError> {
    match (precondition.if_match.as_deref(), existing) {
        (Some(expected), Some(document)) => {
            let current = definition_revision(document);
            if current != expected {
                return Err(Problem::Conflict.error(format!(
                    "the flow definition changed since it was read (current revision: {current})"
                )));
            }
        }
        (Some(_), None) => {
            return Err(Problem::Conflict
                .error("If-Match names a definition that no longer exists; reload before saving"));
        }
        (None, Some(_)) if precondition.required => {
            return Err(Problem::Conflict
                .error("If-Match is required to replace an existing flow definition"));
        }
        (None, _) => {}
    }
    Ok(())
}

fn definition_bytes(value: &Value) -> Result<Vec<u8>, serde_json::Error> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// Stable content hash for `If-Match` / editor revisions (#626).
///
/// It hashes the parsed document (serde's map order is deterministic), not the
/// file bytes, so formatting does not create a false conflict. The top-level
/// `layout` is included: a concurrent move must be detected too.
pub(crate) fn definition_revision(value: &Value) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(value).expect("a serde_json::Value is always serializable");
    let digest = Sha256::digest(&bytes);
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    format!("sha256:{hex}")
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

/// The name a conflict message shows: the file plus the root it came from, so
/// a legacy `services.d` flow and its replacement in `data/flows` are not
/// confused.
pub(super) fn display_name(path: &Path) -> String {
    let Some(file) = path.file_name().and_then(|name| name.to_str()) else {
        return path.display().to_string();
    };
    match path
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
    {
        Some(root @ ("services.d" | "flows")) => format!("{root}/{file}"),
        _ => format!("services.d/{file}"),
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

    /// #626: the editor revision is stable and covers the top-level layout.
    #[test]
    fn definition_revision_is_stable_and_covers_layout() {
        let mut value = serde_json::json!({
            "schema": 1,
            "id": "demo",
            "version": "1.0.0",
            "desc": "d",
            "flow": {"steps": []}
        });
        let first = definition_revision(&value);
        assert_eq!(
            first,
            definition_revision(&value),
            "stable for the same value"
        );
        value["layout"] = serde_json::json!({
            "schema": 1,
            "positions": {"a": {"x": 1, "y": 2}}
        });
        assert_ne!(
            first,
            definition_revision(&value),
            "layout is part of the revision"
        );
    }

    /// #626: the editor's precondition has explicit create/replace branches.
    #[test]
    fn precondition_branches_are_explicit() {
        let document = serde_json::json!({
            "schema": 1,
            "id": "demo",
            "version": "1.0.0",
            "desc": "d",
            "flow": {"steps": []}
        });
        let revision = definition_revision(&document);
        let required = Precondition {
            if_match: None,
            required: true,
        };
        assert_eq!(
            check_precondition(Some(&document), &required)
                .expect_err("missing If-Match on replace")
                .problem,
            Problem::Conflict
        );
        assert_eq!(
            check_precondition(
                Some(&document),
                &Precondition {
                    if_match: Some("sha256:stale".into()),
                    required: true
                }
            )
            .expect_err("stale If-Match")
            .problem,
            Problem::Conflict
        );
        assert!(check_precondition(
            Some(&document),
            &Precondition {
                if_match: Some(revision),
                required: true
            }
        )
        .is_ok());
        assert!(check_precondition(
            None,
            &Precondition {
                if_match: Some("sha256:gone".into()),
                required: true
            }
        )
        .is_err());
        assert!(
            check_precondition(None, &required).is_ok(),
            "create may omit If-Match"
        );
    }

    /// 内置能力由宿主声明为 `builtin`（#513），不再按 id 派生 file/url。
    #[test]
    fn the_builtins_are_categorized_as_builtin() {
        let limits = crate::platform::limits::test_default();
        for service in [
            crate::kernel::registry::Service::builtin_file(&limits),
            crate::kernel::registry::Service::builtin_script(&limits),
            crate::kernel::registry::Service::builtin_url(&limits),
            crate::kernel::registry::Service::builtin_svc(&limits),
        ] {
            assert_eq!(service.category_label(), crate::kernel::category::BUILTIN);
        }
    }

    /// 声明值优先；插件/流没声明就落到 `other`（#513）。
    #[test]
    fn a_declared_category_wins_and_an_absent_one_is_other() {
        let mut declared = crate::kernel::registry::Service::builtin_file(
            &crate::platform::limits::test_default(),
        );
        declared.category = Some("storage".into());
        assert_eq!(declared.category_label(), "storage");

        let undeclared = crate::kernel::fixtures::test_service();
        assert_eq!(undeclared.category_label(), crate::kernel::category::OTHER);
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
