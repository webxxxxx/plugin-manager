//! dry-run 预检（#581）：不调用任何能力，静态估计扇出规模、检查 target、估预算。
//!
//! 输入是一条 flow 定义与当前注册表；输出人读/JSON 都能用的一张报告。任何
//! 判断都只读注册表与定义本身，不触发 run。

use serde_json::{json, Value};

use crate::kernel::contract::CapabilityName;
use crate::kernel::registry::{Registry, COMPOSITE_TAG};
use crate::orchestrate::model::{Expr, Flow, Step};
use crate::platform::limits::Limits;

/// 记录内联预览的上限；超过它的流输出要落 blob（与 `PREVIEW_BYTES` 同口径）。
const INLINE_PREVIEW_BYTES: u64 = 8 * 1024;
/// 子流递归估计的深度上限，与加载期 `MAX_FLOW_DEPTH` 一致。
const MAX_ESTIMATE_DEPTH: usize = 8;

/// 对外入口：先走生产 validate（target/环/深度），再做静态估计。
pub(crate) fn estimate(host: &super::host::Supervisor, definition: &Value) -> Value {
    let max_steps = u64::from(host.config.settings.flow().max_steps_per_run);
    let validation = super::flow_admin::validate(host, definition);
    let Some(flow_value) = definition.get("flow") else {
        return json!({
            "ok": false,
            "issues": [{ "level": "error", "code": "flow.schema",
                         "detail": "definition has no \"flow\" object" }],
            "scale": Value::Null,
            "targets": [],
            "budget": Value::Null,
        });
    };
    let flow = match crate::orchestrate::parse(flow_value, &host.config.limits) {
        Ok(flow) => flow,
        Err(error) => {
            return json!({
                "ok": false,
                "issues": [{ "level": "error", "code": error.code.as_str(),
                             "detail": error.detail }],
                "scale": Value::Null,
                "targets": [],
                "budget": Value::Null,
            })
        }
    };
    let mut value = estimate_flow(&flow, &host.registry, &host.config.limits, max_steps);
    // validate 的 issues（自引用、环、深度、已有 id）也并进来，load 与 estimate
    // 不给出两套结论。
    let mut issues = validation
        .issues
        .into_iter()
        .map(|issue| json!({ "level": "error", "code": issue.code, "detail": issue.detail }))
        .collect::<Vec<_>>();
    if let Some(estimated) = value["issues"].as_array() {
        issues.extend(estimated.iter().cloned());
    }
    value["issues"] = json!(issues);
    value["ok"] = json!(!value["issues"]
        .as_array()
        .is_some_and(|issues| issues.iter().any(|issue| issue["level"] == "error")));
    value
}

/// 一个 step 的扇出区间：`exact` 为真时 min == max。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fanout {
    min: u64,
    max: u64,
    exact: bool,
    note: Option<String>,
}

impl Fanout {
    fn one() -> Fanout {
        Fanout {
            min: 1,
            max: 1,
            exact: true,
            note: None,
        }
    }
}

/// 静态估计一条 flow（子流会递归展开）。
pub(crate) fn estimate_flow(
    flow: &Flow,
    registry: &Registry,
    limits: &Limits,
    max_steps: u64,
) -> Value {
    let mut calls_min = 0u64;
    let mut calls_max = 0u64;
    let mut exact = true;
    let mut per_step = Vec::new();
    let mut targets = Vec::new();
    let mut issues = Vec::new();
    let mut blob_needed = false;
    let mut visited = std::collections::BTreeSet::new();
    estimate_into(
        flow,
        registry,
        limits,
        max_steps,
        &mut visited,
        &mut calls_min,
        &mut calls_max,
        &mut exact,
        &mut per_step,
        &mut targets,
        &mut issues,
        &mut blob_needed,
    );
    if calls_max > max_steps {
        issues.push(json!({
            "level": "warn",
            "code": "flow.limit",
            "detail": format!(
                "estimated {} calls exceed flow_max_steps_per_run = {max_steps}",
                if exact { calls_max.to_string() } else { format!("{calls_min}..{calls_max}") }
            ),
        }));
    }
    json!({
        "ok": !issues.iter().any(|issue| issue["level"] == "error"),
        "issues": issues,
        "scale": {
            "steps": flow.steps.len(),
            "calls_min": calls_min,
            "calls_max": calls_max,
            "exact": exact,
            "per_step": per_step,
            "max_steps_per_run": max_steps,
            "over_budget": calls_max > max_steps,
        },
        "targets": targets,
        "budget": {
            "inline_bytes_upper": calls_max.saturating_mul(INLINE_PREVIEW_BYTES),
            "blob_needed": blob_needed,
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn estimate_into(
    flow: &Flow,
    registry: &Registry,
    limits: &Limits,
    max_steps: u64,
    visited: &mut std::collections::BTreeSet<String>,
    calls_min: &mut u64,
    calls_max: &mut u64,
    exact: &mut bool,
    per_step: &mut Vec<Value>,
    targets: &mut Vec<Value>,
    issues: &mut Vec<Value>,
    blob_needed: &mut bool,
) {
    for step in &flow.steps {
        let fanout = fanout(step, &flow.consts);
        let mut step_min = fanout.min;
        let mut step_max = fanout.max;
        let mut step_exact = fanout.exact;
        let (exists, running, stream_ok) = check_target(step, registry);
        targets.push(json!({
            "step": step.id,
            "target": format!("{}.{}", step.target.service, step.target.capability),
            "exists": exists,
            "running": running,
            "stream_ok": stream_ok,
        }));
        if !exists {
            issues.push(json!({
                "level": "error",
                "code": "flow.target",
                "detail": format!(
                    "step \"{}\" targets missing {}.{}",
                    step.id, step.target.service, step.target.capability
                ),
            }));
        } else if !running {
            issues.push(json!({
                "level": "warn",
                "code": "flow.stopped",
                "detail": format!(
                    "step \"{}\": service \"{}\" is not running",
                    step.id, step.target.service
                ),
            }));
        }
        if let Some(stream) = &step.stream {
            if stream.max_bytes as u64 > INLINE_PREVIEW_BYTES {
                *blob_needed = true;
            }
        }
        // 子流：目标是一条 flow 时把它的调用量乘进来（递归，带上限）。
        if let Some(child) = child_flow(step, registry, limits) {
            if visited.insert(step.target.service.clone()) {
                if visited.len() <= MAX_ESTIMATE_DEPTH {
                    let child_value = estimate_flow(&child, registry, limits, max_steps);
                    let child_min = child_value["scale"]["calls_min"].as_u64().unwrap_or(0);
                    let child_max = child_value["scale"]["calls_max"].as_u64().unwrap_or(0);
                    step_min = step_min.saturating_mul(child_min);
                    step_max = step_max.saturating_mul(child_max);
                    step_exact =
                        step_exact && child_value["scale"]["exact"].as_bool().unwrap_or(false);
                    if let Some(child_issues) = child_value["issues"].as_array() {
                        for issue in child_issues {
                            if issue["level"] == "error" {
                                *exact = false;
                            }
                        }
                    }
                }
                visited.remove(&step.target.service);
            }
        }
        *calls_min = calls_min.saturating_add(step_min);
        *calls_max = calls_max.saturating_add(step_max);
        *exact = *exact && step_exact;
        per_step.push(json!({
            "id": step.id,
            "target": format!("{}.{}", step.target.service, step.target.capability),
            "min": step_min,
            "max": step_max,
            "exact": step_exact,
            "note": fanout.note,
        }));
    }
    let _ = (calls_min, calls_max, exact);
}

/// `loop.over` / `repeat.max` 的扇出；`over` 不是字面量或 `/const` 数组时给
/// 「未知，上界 loop.max」。
fn fanout(step: &Step, consts: &std::collections::BTreeMap<String, Value>) -> Fanout {
    if let Some(repeat) = &step.repeat {
        let max = u64::from(repeat.max);
        return Fanout {
            min: 1,
            max,
            exact: false,
            note: Some(format!(
                "repeat: until is evaluated at run time; at most {max} rounds"
            )),
        };
    }
    let Some(loop_) = &step.loop_ else {
        return Fanout::one();
    };
    let max = u64::from(loop_.max);
    match &loop_.over {
        Expr::Array(items) => Fanout {
            min: items.len() as u64,
            max: items.len() as u64,
            exact: true,
            note: None,
        },
        Expr::From { pointer } => {
            let length = pointer
                .strip_prefix("/const/")
                .and_then(|name| consts.get(name))
                .and_then(Value::as_array)
                .map(|items| items.len() as u64);
            match length {
                Some(length) => Fanout {
                    min: length,
                    max: length,
                    exact: true,
                    note: None,
                },
                None => dynamic(max),
            }
        }
        _ => dynamic(max),
    }
}

fn dynamic(max: u64) -> Fanout {
    Fanout {
        min: 0,
        max,
        exact: false,
        note: Some(format!(
            "loop.over is evaluated at run time; unknown, at most {max} items"
        )),
    }
}

fn check_target(step: &Step, registry: &Registry) -> (bool, bool, bool) {
    let Some(service) = registry.get(&step.target.service) else {
        return (false, false, false);
    };
    let Some(capability) = service
        .contract
        .capability(&CapabilityName::new(&step.target.capability))
    else {
        return (false, false, false);
    };
    let stream_ok = !step.stream.is_some() || capability.stream;
    (
        true,
        service.state == crate::kernel::registry::State::Running,
        stream_ok,
    )
}

/// 目标是复合服务时取它的 flow；解析失败或不是复合服务时 `None`。
fn child_flow(step: &Step, registry: &Registry, limits: &Limits) -> Option<Flow> {
    let service = registry.get(&step.target.service)?;
    let reference = service.impl_ref.as_ref()?;
    if reference.tag != COMPOSITE_TAG {
        return None;
    }
    crate::orchestrate::parse(&reference.binding, limits).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::limits::test_default;

    fn flow(value: serde_json::Value) -> Flow {
        crate::orchestrate::parse(&value, &test_default()).expect("valid flow")
    }

    fn registry() -> Registry {
        Registry::with_builtin(&test_default())
    }

    fn estimate(value: serde_json::Value, max_steps: u64) -> Value {
        let limits = test_default();
        let flow = flow(value);
        estimate_flow(&flow, &registry(), &limits, max_steps)
    }

    #[test]
    fn a_serial_flow_counts_each_step_once() {
        let value = estimate(
            serde_json::json!({"steps": [
                {"id": "a", "target": "nope.one"},
                {"id": "b", "target": "nope.two"}
            ]}),
            1024,
        );
        assert_eq!(value["scale"]["steps"], 2);
        assert_eq!(value["scale"]["calls_min"], 2);
        assert_eq!(value["scale"]["calls_max"], 2);
        assert_eq!(value["scale"]["exact"], true);
        assert_eq!(value["ok"], false, "both targets are missing");
        assert_eq!(
            value["issues"]
                .as_array()
                .expect("issues")
                .iter()
                .filter(|issue| issue["code"] == "flow.target")
                .count(),
            2
        );
    }

    #[test]
    fn a_literal_loop_gives_an_exact_fanout() {
        let value = estimate(
            serde_json::json!({"steps": [{
                "id": "scan", "target": "svc.version",
                "loop": {"over": [1, 2, 3], "max": 3}
            }]}),
            1024,
        );
        assert_eq!(value["scale"]["calls_min"], 3);
        assert_eq!(value["scale"]["calls_max"], 3);
        assert_eq!(value["scale"]["exact"], true);
    }

    #[test]
    fn a_const_loop_gives_an_exact_fanout() {
        let value = estimate(
            serde_json::json!({
                "const": {"nums": [1, 2, 3, 4]},
                "steps": [{
                    "id": "scan", "target": "svc.version",
                    "loop": {"over": {"$from": "/const/nums"}, "max": 4}
                }]
            }),
            1024,
        );
        assert_eq!(value["scale"]["calls_max"], 4);
        assert_eq!(value["scale"]["exact"], true);
    }

    #[test]
    fn a_dynamic_loop_reports_unknown_bounds() {
        let value = estimate(
            serde_json::json!({"steps": [{
                "id": "scan", "target": "svc.version",
                "loop": {"over": {"$from": "/input/list"}, "max": 10}
            }]}),
            1024,
        );
        assert_eq!(value["scale"]["calls_min"], 0);
        assert_eq!(value["scale"]["calls_max"], 10);
        assert_eq!(value["scale"]["exact"], false);
        let note = value["scale"]["per_step"][0]["note"]
            .as_str()
            .expect("note");
        assert!(note.contains("unknown, at most 10"), "{note}");
    }

    #[test]
    fn a_quorum_loop_is_still_a_fanout() {
        let value = estimate(
            serde_json::json!({"steps": [{
                "id": "vote", "target": "svc.version",
                "loop": {"over": [1, 2, 3, 4], "max": 4, "max_failures": 1}
            }]}),
            1024,
        );
        assert_eq!(value["scale"]["calls_max"], 4);
        assert_eq!(value["scale"]["over_budget"], false);
    }

    #[test]
    fn an_over_budget_flow_warns() {
        let value = estimate(
            serde_json::json!({"steps": [{
                "id": "scan", "target": "svc.version",
                "loop": {"over": [1, 2, 3, 4, 5], "max": 5}
            }]}),
            3,
        );
        assert_eq!(value["scale"]["over_budget"], true);
        assert!(value["issues"]
            .as_array()
            .expect("issues")
            .iter()
            .any(|issue| issue["level"] == "warn"
                && issue["detail"]
                    .as_str()
                    .is_some_and(|detail| detail.contains("flow_max_steps_per_run"))));
    }

    #[test]
    fn a_subflow_multiplies_its_own_calls() {
        // 子流是复合服务：用 registry 里的 binding 解析它的 steps。
        let limits = test_default();
        let child = serde_json::json!({
            "steps": [{"id": "inner", "target": "svc.version",
                       "loop": {"over": [1, 2], "max": 2}}],
            "capability": {"name": "run", "desc": "d", "output": "inner",
                           "effect": "read", "idempotent": true}
        });
        let mut registry = Registry::with_builtin(&limits);
        let parsed = crate::orchestrate::parse(&child, &limits).expect("child parses");
        let service = crate::orchestrate::check::service_for(
            "child".into(),
            "1.0.0".into(),
            "d".into(),
            child.clone(),
            &parsed,
            &limits,
        );
        registry.insert(service).expect("insert child");
        let parent = flow(serde_json::json!({
            "steps": [{
                "id": "call", "target": "child.run",
                "loop": {"over": [1, 2, 3], "max": 3}
            }]
        }));
        let value = estimate_flow(&parent, &registry, &limits, 1024);
        assert_eq!(value["scale"]["calls_min"], 6, "3 outer x 2 inner");
        assert_eq!(value["scale"]["calls_max"], 6);
        assert_eq!(value["scale"]["exact"], true);
    }
}
