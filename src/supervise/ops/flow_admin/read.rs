//! 只读投影：validation、targets、runs、checkpoints 与重试视图。

use super::*;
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
    // 列表行只要摘要：输入预览与 blob 引用只属于单条详情（#579），否则 128
    // 条 ring 每行最多 8 KiB 的预览会把列表撑大。
    let runs: Vec<Value> = records
        .into_iter()
        .map(|record| {
            let mut value = json!(record);
            if let Some(object) = value.as_object_mut() {
                object.remove("input_preview");
                object.remove("input_blob");
            }
            value
        })
        .collect();
    json!({ "runs": runs })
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
        None,
        |id| {
            let definition = flow
                .steps
                .iter()
                .find(|step| step.id == id)
                .ok_or_else(|| format!("step {id} is not in flow {}", record.flow))?;
            let Some(step_target) = definition.target.as_ref() else {
                // 值节点没有能力面：纯计算，按只读且幂等计（#601）。
                return Ok(StepFacts {
                    effect: Effect::Read,
                    idempotent: true,
                });
            };
            let Some(target) = host.registry.get(&step_target.service) else {
                return Err(format!(
                    "step {id} targets unknown service {}",
                    step_target.service
                ));
            };
            let Some(capability) = target
                .contract
                .capability(&CapabilityName::new(step_target.capability.clone()))
            else {
                return Err(format!(
                    "step {id} targets unknown capability {}",
                    step_target.capability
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
