//! 只读投影：validation、targets、runs、checkpoints 与重试视图。

use super::*;

use std::collections::{HashMap, HashSet};

use crate::kernel::registry::Registry;
use crate::platform::limits::Limits;
use crate::wire::control::management;

/// Validate one definition against the live registry without touching disk.
pub(crate) fn validate(host: &Supervisor, value: &Value) -> Validation {
    validate_against(&host.registry, &host.config.limits, value)
}

/// [`validate`] 的纯函数部分：候选放进 registry 的**克隆**，再跑 loader 自己的
/// resolve 一遍——目标是否存在、自引用、依赖环、推导出的 `deps` 全部走生产路径，
/// 不是另抄一份规则。
///
/// 同一趟还会在**没有候选**的 registry 上再跑一次。只报候选进来之后新出现的问题：
/// 调用方在验一份草稿，别的流本来就有的毛病不该算到草稿头上（#607）。
pub(crate) fn validate_against(registry: &Registry, limits: &Limits, value: &Value) -> Validation {
    if let Some(layout) = value.get("layout") {
        if let Err(detail) = validate_layout(layout) {
            return Validation {
                service: None,
                issues: vec![Issue {
                    code: "definition".into(),
                    detail,
                    flow: value.get("id").and_then(Value::as_str).map(str::to_string),
                    step: None,
                    path: None,
                }],
            };
        }
    }
    let service = match definition::parse_definition(value, "", limits) {
        Ok(service) => service,
        Err(error) => {
            let flow = value
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| (!error.id.is_empty()).then_some(error.id));
            return Validation {
                service: None,
                issues: vec![project(&error.reason, flow, &step_indices(value))],
            };
        }
    };
    if let Some(existing) = registry.get(&service.id) {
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
                    flow: Some(service.id.clone()),
                    step: None,
                    path: None,
                }],
            };
        }
    }
    // registry 本来就报的东西，且先把候选的旧版本摘掉：候选来之前就有的问题不算它
    // 头上，旧版本自己的毛病也不该盖住新版本的。
    //
    // 比较用 `(flow, code, detail)` 身份，所以别的流某个既有问题如果被候选**改了措辞**
    // （悬空目标的服务现在存在、但缺那个能力），会被当成新问题报出来。装着跑起来的
    // daemon 里不会发生：loader 会把被拒的流摘掉，registry 里只剩解析干净的流。
    // 这个漏口需要"registry 里还留着坏流"，只有测试会造这种状态。
    let mut baseline = registry.clone();
    baseline.remove(&service.id);
    let known = issue_keys(&mut baseline, limits);

    let mut scratch = registry.clone();
    scratch.remove(&service.id);
    if let Err(reason) = scratch.insert(service.clone()) {
        return Validation {
            service: None,
            issues: vec![Issue {
                code: "definition".into(),
                detail: reason,
                flow: Some(service.id.clone()),
                step: None,
                path: None,
            }],
        };
    }
    let steps = step_indices(value);
    let issues: Vec<Issue> = crate::orchestrate::resolve(&mut scratch, limits)
        .iter()
        .map(|issue| resolved_issue(issue, &service.id, &steps))
        .filter(|issue| !known.contains(&issue.key()))
        .collect();
    let survived = scratch.get(&service.id).is_some();
    Validation {
        service: survived.then_some(service),
        issues,
    }
}

/// 顶层的 `layout` 是编辑器元数据：loader 忽略它，但 `flow.validate` /
/// `flow.upsert` 仍要拒绝坏形状，避免把垃圾写进定义。
fn validate_layout(layout: &Value) -> Result<(), String> {
    const MAX_POSITIONS: usize = 512;
    let object = layout
        .as_object()
        .ok_or_else(|| "layout must be an object".to_string())?;
    for key in object.keys() {
        if !matches!(key.as_str(), "schema" | "positions" | "end") {
            return Err(format!("layout has unknown field \"{key}\""));
        }
    }
    if object.get("schema").and_then(Value::as_u64) != Some(1) {
        return Err("layout.schema must be 1".into());
    }
    let positions = object
        .get("positions")
        .and_then(Value::as_object)
        .ok_or_else(|| "layout.positions must be an object".to_string())?;
    if positions.len() > MAX_POSITIONS {
        return Err(format!("layout.positions exceeds {MAX_POSITIONS} entries"));
    }
    for (step, point) in positions {
        if !crate::kernel::registry::valid_id(step) {
            return Err(format!(
                "layout.positions has an invalid step id \"{step}\""
            ));
        }
        layout_point(point, "layout.positions")?;
    }
    // `end` 是可选的；旧客户端/FlowDoc 曾经写 null，按缺失处理，避免
    // 一个展示字段把整份定义挡在门外。
    if let Some(end) = object.get("end").filter(|value| !value.is_null()) {
        layout_point(end, "layout.end")?;
    }
    Ok(())
}

fn layout_point(point: &Value, what: &str) -> Result<(), String> {
    let object = point
        .as_object()
        .ok_or_else(|| format!("{what} must be an object"))?;
    for key in object.keys() {
        if key != "x" && key != "y" {
            return Err(format!("{what} has unknown field \"{key}\""));
        }
    }
    for key in ["x", "y"] {
        let value = object
            .get(key)
            .and_then(Value::as_f64)
            .ok_or_else(|| format!("{what}.{key} must be a number"))?;
        if !value.is_finite() {
            return Err(format!("{what}.{key} must be finite"));
        }
    }
    Ok(())
}

/// 把 loader 的 `flow.<code>: <detail>` 字符串投影成一条 issue。
/// 解析阶段的拒绝没有 `ResolveIssue`，所以 step 与指针在这里按解析期同样的规则推导。
fn project(reason: &str, flow: Option<String>, steps: &HashMap<String, usize>) -> Issue {
    let (code, detail) = match reason.split_once(": ") {
        Some((code, detail)) if code.starts_with("flow.") => (code.to_string(), detail.to_string()),
        _ => ("definition".to_string(), reason.to_string()),
    };
    let step = crate::orchestrate::check::step_of(&detail);
    let path = step
        .as_ref()
        .and_then(|id| steps.get(id))
        .map(|index| pointer(*index, &code, &detail))
        .or_else(|| flow_pointer(&code, &detail));
    Issue {
        code,
        detail,
        flow,
        step,
        path,
    }
}

/// 一趟 resolve 报出来的每条 issue 的 `(flow, code, detail)` 身份。
fn issue_keys(registry: &mut Registry, limits: &Limits) -> HashSet<IssueKey> {
    crate::orchestrate::resolve(registry, limits)
        .iter()
        .map(|issue| {
            issue_key(
                Some(&issue.id),
                issue.error.code.as_str(),
                &issue.error.detail,
            )
        })
        .collect()
}

/// 一条 issue 的身份：用 `(flow, code, detail)` 判断"候选进来之前就有没有"。
fn issue_key(flow: Option<&str>, code: &str, detail: &str) -> IssueKey {
    (
        flow.unwrap_or_default().to_string(),
        code.to_string(),
        detail.to_string(),
    )
}

/// 候选 `steps` 数组里每个 step 的下标，按 id 索引。
fn step_indices(value: &Value) -> HashMap<String, usize> {
    value
        .get("flow")
        .and_then(|flow| flow.get("steps"))
        .and_then(Value::as_array)
        .map(|steps| {
            steps
                .iter()
                .enumerate()
                .filter_map(|(index, step)| {
                    step.get("id")
                        .and_then(Value::as_str)
                        .map(|id| (id.to_string(), index))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// 一条 resolve 出来的 issue，补上调用方能用得上的 flow、step 与指针。
fn resolved_issue(
    issue: &crate::orchestrate::check::ResolveIssue,
    candidate: &str,
    steps: &HashMap<String, usize>,
) -> Issue {
    let step = issue.error.step.clone();
    let path = if issue.id == candidate {
        step.as_ref()
            .and_then(|id| steps.get(id))
            .map(|index| pointer(*index, issue.error.code.as_str(), &issue.error.detail))
            .or_else(|| flow_pointer(issue.error.code.as_str(), &issue.error.detail))
    } else {
        None
    };
    Issue {
        code: issue.error.code.as_str().to_string(),
        detail: issue.error.detail.clone(),
        flow: Some(issue.id.clone()),
        step,
        path,
    }
}

/// `/flow/steps/<index>`，code 能点名字段时再补上字段。
fn pointer(index: usize, code: &str, detail: &str) -> String {
    match field_for_detail(code, detail).or_else(|| field_for_code(code)) {
        Some(field) => format!("/flow/steps/{index}/{field}"),
        None => format!("/flow/steps/{index}"),
    }
}

/// 同一 code 覆盖多个字段时，从 detail 里取更精确的字段。只认解析器自己写出的
/// 字段名；认不出就停在步骤级，宁可少指一个字段，也不猜错。
fn field_for_detail(code: &str, detail: &str) -> Option<&'static str> {
    match code {
        "flow.join" => {
            if detail.contains("join.count") {
                Some("join/count")
            } else if detail.contains("join.mode") {
                Some("join/mode")
            } else {
                None
            }
        }
        "flow.loop" => {
            for (needle, field) in [
                ("loop.max_failures", "loop/max_failures"),
                ("loop.max", "loop/max"),
                ("loop.over", "loop/over"),
                ("loop.parallel", "loop/parallel"),
                ("loop.filter", "loop/filter"),
                ("loop.", "loop"),
            ] {
                if detail.contains(needle) {
                    return Some(field);
                }
            }
            None
        }
        "flow.schema" => {
            // A value node with a call-only field: point at that field, not at
            // the "only evaluates its output" phrase at the end of the detail.
            if detail.contains("has no target, so ") {
                for field in [
                    "input", "timeout", "stream", "retry", "gate", "repeat", "loop", "cache",
                ] {
                    if detail.contains(&format!("\"{field}\" has no meaning")) {
                        return Some(field);
                    }
                }
            }
            if detail.contains("has no target and no output") {
                return Some("output");
            }
            for (needle, field) in [
                ("retry.attempts", "retry/attempts"),
                ("retry.backoff_ms", "retry/backoff_ms"),
                ("retry.", "retry"),
                ("stream.max_events", "stream/max_events"),
                ("stream.max_bytes", "stream/max_bytes"),
                ("stream.fold", "stream/fold"),
                ("stream.", "stream"),
                ("output", "output"),
            ] {
                if detail.contains(needle) {
                    return Some(field);
                }
            }
            None
        }
        "flow.map" => {
            if detail.contains("output") {
                Some("output")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// code 能唯一确定字段时，指针指向的那个字段。
///
/// loader 的 detail 只点名 step、不点名字段，所以只有主题明确的 code 才给字段。
/// 其余一律停在步骤级：猜错一个字段比只给步骤更糟。
fn field_for_code(code: &str) -> Option<&'static str> {
    match code {
        // 只收主题就是某个字段的 code。`flow.target` 同时覆盖目标写错和
        // `cache` 用错，`flow.map` 可能说 `input`、`output` 或条件，
        // `flow.notify` 是 flow 级字段：这些只给步骤级指针，不猜字段。
        "flow.edge" => Some("needs"),
        "flow.loop" => Some("loop"),
        "flow.join" => Some("join"),
        _ => None,
    }
}

/// Flow-level fields (currently the entrance capability) get a JSON pointer too,
/// so the editor can put the server error next to the field.
fn flow_pointer(code: &str, detail: &str) -> Option<String> {
    if code != "flow.capability" {
        return None;
    }
    for field in [
        "name",
        "desc",
        "output",
        "effect",
        "idempotent",
        "inputSchema",
        "outputSchema",
    ] {
        if detail.contains(&format!("capability.{field}")) {
            return Some(format!("/flow/capability/{field}"));
        }
    }
    Some("/flow/capability".to_string())
}

/// The `flow.validate` result: `ok` plus every issue, so a caller can iterate
/// on a definition without treating a rejection as a transport error.
pub(crate) fn validation_json(validation: &Validation) -> Value {
    json!({
        "ok": validation.ok(),
        "issues": validation
            .issues
            .iter()
            .map(issue_json)
            .collect::<Vec<_>>(),
    })
}

/// 一条 issue 的线上形状。`flow`/`step`/`path` 只在知道时才出现：写成 null 会被
/// 读成"查过了，没有"。
fn issue_json(issue: &Issue) -> Value {
    let mut object = serde_json::Map::new();
    object.insert("code".into(), json!(issue.code));
    object.insert("detail".into(), json!(issue.detail));
    if let Some(flow) = &issue.flow {
        object.insert("flow".into(), json!(flow));
    }
    if let Some(step) = &issue.step {
        object.insert("step".into(), json!(step));
    }
    if let Some(path) = &issue.path {
        object.insert("path".into(), json!(path));
    }
    Value::Object(object)
}

/// The step targets a flow definition may name: every callable capability with
/// the facts a step needs (effect, idempotency, the input and output schemas).
/// Composite services are included because a flow may call another flow's
/// entrance, and the builtin `svc` because its `health` / `version` are step
/// calls like any other (the loader's target check only asks whether the
/// capability exists). A tool-only package is included too: the call path
/// reaches its hook, so it may be a step target; its row's `state` is the
/// no-state marker `"tool"` (#624).
///
/// The `svcd.*` management tools are appended from the control-surface table
/// (#636). Their `state` is also `"tool"`: the daemon executes them through the
/// control queue, not a supervised service.
pub(crate) fn targets(host: &Supervisor, only: Option<&str>) -> Value {
    targets_of(&host.registry, only, Some(&host.config.paths.cores_dir))
}

/// [`targets`] 的纯函数部分。
pub(crate) fn targets_of(registry: &Registry, only: Option<&str>, cores: Option<&Path>) -> Value {
    let mut rows = Vec::new();
    if only.is_none_or(|only| only == management::SERVICE) {
        for tool in management::all() {
            let Some(capability) = tool.name.strip_prefix("svcd.") else {
                continue;
            };
            let mut row = json!({
                "service": management::SERVICE,
                "capability": capability,
                "desc": tool.description,
                "effect": tool.effect.as_str(),
                "idempotent": tool.idempotent,
                "stream": false,
                "state": "tool",
                "kind": "core",
                "category": "builtin",
                "tier": match tool.tier {
                    crate::wire::control::channel::Endpoint::User => "user",
                    crate::wire::control::channel::Endpoint::Admin => "admin",
                },
                "hostManaged": false,
            });
            // The table is const and every schema is parsed by the MCP table
            // test; a malformed literal must fail loudly, not ship a different
            // shape to the editor.
            row["inputSchema"] = serde_json::from_str::<Value>(tool.input_schema)
                .expect("management tool schemas are JSON literals");
            rows.push(row);
        }
    }
    for service in registry.values() {
        if only.is_some_and(|only| only != service.id.as_str()) {
            continue;
        }
        // A tool-only package is a legal step target: the engine's call path
        // reaches its one-shot hook exactly like MCP's `tools/call` does (#624).
        // It has no supervised state, so its row says `state: "tool"` instead of
        // inventing `stopped`/`running` (#624 slice 3).
        let state = if service.is_tool_only() {
            "tool"
        } else {
            service.state.as_str()
        };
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
                "state": state,
                "kind": if service.kind == Kind::Plugin {
                    "plugin"
                } else if is_composite(service) {
                    "flow"
                } else {
                    "core"
                },
                "category": service.category_label(),
                // 宿主托管包（ADR-0050）：编辑器与设置页据此把它当系统组件。
                "hostManaged": service
                    .install_dir
                    .as_deref()
                    .is_some_and(|dir| cores.is_some_and(|cores| Path::new(dir).starts_with(cores))),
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
    // #693：投影改读 journal；checkpoint 不再是重跑计划的来源。
    let Some(checkpoint) = engine.journal_checkpoint(run) else {
        return retry_off(format!("run {run} has no journal"));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::contract::Capability;
    use crate::kernel::registry::{contract_for, Carrier, Exec, Ready};
    use crate::platform::limits::test_default;

    fn registry() -> Registry {
        Registry::with_builtin(&test_default())
    }

    fn draft(id: &str, steps: Value) -> Value {
        json!({
            "schema": 1,
            "id": id,
            "version": "1.0.0",
            "desc": "test",
            "flow": { "steps": steps }
        })
    }

    /// 一个能被别的 step 调用的流：入口就是它唯一的能力。
    fn callable(id: &str, steps: Value, entrance: &str, output: &str) -> Value {
        json!({
            "schema": 1,
            "id": id,
            "version": "1.0.0",
            "desc": "test",
            "flow": {
                "steps": steps,
                "capability": {
                    "name": entrance,
                    "desc": "entrance",
                    "inputSchema": {"type": "object"},
                    "output": output,
                    "effect": "read",
                    "idempotent": true
                }
            }
        })
    }

    fn insert(registry: &mut Registry, value: &Value, id: &str) {
        let service = definition::parse_definition(value, id, &test_default())
            .unwrap_or_else(|error| panic!("{id}: {}", error.reason));
        registry.insert(service).expect("insert");
    }

    #[test]
    fn a_valid_candidate_reports_nothing() {
        let result = validate_against(
            &registry(),
            &test_default(),
            &draft(
                "draft",
                json!([{"id": "probe", "target": "svc.health", "input": {}}]),
            ),
        );
        assert!(result.ok(), "unexpected issues: {:?}", result.issues);
    }

    #[test]
    fn pointers_prefer_the_specific_policy_field() {
        assert_eq!(
            pointer(
                2,
                "flow.join",
                "step \"x\": join.count is only valid with quorum"
            ),
            "/flow/steps/2/join/count"
        );
        assert_eq!(
            pointer(
                1,
                "flow.loop",
                "step \"x\": loop.max must be between 1 and 1000"
            ),
            "/flow/steps/1/loop/max"
        );
        assert_eq!(
            pointer(
                0,
                "flow.schema",
                "step \"x\": retry.attempts must be an integer"
            ),
            "/flow/steps/0/retry/attempts"
        );
        assert_eq!(
            pointer(3, "flow.map", "step \"x\": output names unknown step \"y\""),
            "/flow/steps/3/output"
        );
        assert_eq!(
            pointer(4, "flow.target", "step \"x\": unknown target"),
            "/flow/steps/4"
        );
        assert_eq!(
            pointer(
                0,
                "flow.schema",
                "step \"s1\" has no target, so \"input\" has no meaning; a value node only evaluates its output"
            ),
            "/flow/steps/0/input"
        );
        assert_eq!(
            pointer(
                0,
                "flow.schema",
                "step \"s1\" has no target and no output; a value node must declare the value it evaluates"
            ),
            "/flow/steps/0/output"
        );
        assert_eq!(
            flow_pointer("flow.capability", "capability.output is required").as_deref(),
            Some("/flow/capability/output")
        );
    }

    #[test]
    fn a_top_level_layout_is_validated_with_the_definition() {
        let mut candidate = draft(
            "draft",
            json!([{"id": "probe", "target": "svc.health", "input": {}}]),
        );
        candidate["layout"] = json!({
            "schema": 1,
            "positions": {"probe": {"x": 12, "y": 34}},
            "end": {"x": 300, "y": 34}
        });
        assert!(
            validate_against(&registry(), &test_default(), &candidate).ok(),
            "a well-formed top-level layout is accepted"
        );

        candidate["layout"] = json!({"schema": 1, "positions": {}, "end": null});
        assert!(
            validate_against(&registry(), &test_default(), &candidate).ok(),
            "an optional end may be null or absent"
        );

        candidate["layout"] = json!({"schema": 2, "positions": {}});
        let result = validate_against(&registry(), &test_default(), &candidate);
        assert!(!result.ok());
        assert!(
            result.issues[0].detail.contains("layout.schema"),
            "{:?}",
            result.issues
        );

        for bad in [
            json!({"schema": 1, "positions": {"probe": {"x": 1}}}),
            json!({"schema": 1, "positions": {"BAD ID": {"x": 1, "y": 2}}}),
            json!({"schema": 1, "positions": {}, "end": {"x": 1, "y": "2"}}),
        ] {
            candidate["layout"] = bad;
            let result = validate_against(&registry(), &test_default(), &candidate);
            assert!(
                !result.ok(),
                "layout should be rejected: {}",
                result.issues[0].detail
            );
        }
    }

    #[test]
    fn an_unknown_target_carries_the_flow_step_and_pointer() {
        let result = validate_against(
            &registry(),
            &test_default(),
            &draft(
                "draft",
                json!([{"id": "fetch", "target": "nope.cap", "input": {}}]),
            ),
        );
        let issue = result
            .issues
            .iter()
            .find(|issue| issue.code == "flow.target")
            .unwrap_or_else(|| panic!("no flow.target issue: {:?}", result.issues));
        assert_eq!(issue.flow.as_deref(), Some("draft"));
        assert_eq!(issue.step.as_deref(), Some("fetch"));
        // `flow.target` also covers a bad `cache` flag, so the pointer stops at
        // the step instead of guessing a field.
        assert_eq!(issue.path.as_deref(), Some("/flow/steps/0"));
    }

    #[test]
    fn a_needs_cycle_points_at_the_step_it_names() {
        let candidate = draft(
            "draft",
            json!([
                {"id": "one", "target": "svc.health", "needs": ["two"], "input": {}},
                {"id": "two", "target": "svc.health", "needs": ["one"], "input": {}}
            ]),
        );
        let result = validate_against(&registry(), &test_default(), &candidate);
        let issue = result
            .issues
            .iter()
            .find(|issue| issue.code == "flow.edge")
            .unwrap_or_else(|| panic!("no flow.edge issue: {:?}", result.issues));
        let step = issue
            .step
            .as_deref()
            .expect("a cycle names its first member");
        let index = if step == "one" { 0 } else { 1 };
        assert_eq!(
            issue.path.as_deref(),
            Some(&format!("/flow/steps/{index}/needs")[..])
        );
        assert_eq!(issue.flow.as_deref(), Some("draft"));
    }

    #[test]
    fn a_problem_the_registry_already_had_is_not_the_candidates_answer() {
        let limits = test_default();
        let mut host = registry();
        insert(
            &mut host,
            &draft(
                "broken",
                json!([{"id": "x", "target": "nope.cap", "input": {}}]),
            ),
            "broken",
        );
        // The registry on its own already reports this flow.
        let mut probe = host.clone();
        let baseline = crate::orchestrate::resolve(&mut probe, &limits);
        assert!(baseline.iter().any(|issue| issue.id == "broken"));

        let result = validate_against(
            &host,
            &limits,
            &draft(
                "draft",
                json!([{"id": "probe", "target": "svc.health", "input": {}}]),
            ),
        );
        assert!(
            result
                .issues
                .iter()
                .all(|issue| issue.flow.as_deref() != Some("broken")),
            "the other flow's problem leaked in: {:?}",
            result.issues
        );
        assert!(result.ok(), "unexpected issues: {:?}", result.issues);
    }

    #[test]
    fn a_candidate_that_makes_another_flow_cyclic_names_both_flows() {
        let limits = test_default();
        let mut host = registry();
        insert(
            &mut host,
            &callable(
                "b",
                json!([{"id": "call", "target": "a.run", "input": {}}]),
                "run",
                "call",
            ),
            "b",
        );
        let result = validate_against(
            &host,
            &limits,
            &callable(
                "a",
                json!([{"id": "call", "target": "b.run", "input": {}}]),
                "run",
                "call",
            ),
        );
        let cycles: Vec<&Issue> = result
            .issues
            .iter()
            .filter(|issue| issue.code == "flow.edge")
            .collect();
        assert!(!cycles.is_empty(), "no cycle reported: {:?}", result.issues);
        // 环上的两条流都要点名：候选 a 与它拖下水的 b。
        for flow in ["a", "b"] {
            assert!(
                cycles
                    .iter()
                    .any(|issue| issue.flow.as_deref() == Some(flow)),
                "flow {flow} is not named among the cycle issues: {:?}",
                result.issues
            );
        }
        assert!(
            cycles
                .iter()
                .any(|issue| issue.detail.contains("flow dependency cycle")),
            "the chain is not in the detail: {:?}",
            result.issues
        );
    }

    #[test]
    fn builtin_targets_carry_an_output_schema() {
        let rows = targets_of(&registry(), None, None);
        let rows = rows["targets"].as_array().expect("targets array");
        assert!(!rows.is_empty());
        for row in rows {
            let service = row["service"].as_str().unwrap_or_default();
            if service == "svcd" {
                // Management tools are control methods, not contract
                // capabilities: they have no authored outputSchema, so the
                // editor shows one opaque port.
                assert_eq!(row["state"], "tool");
                continue;
            }
            if matches!(service, "svc" | "file" | "script" | "url") {
                assert!(
                    row.get("outputSchema").is_some(),
                    "{} {} has no outputSchema: {row}",
                    service,
                    row["capability"]
                );
            }
        }
    }

    /// #636: the flow target list carries every `svcd.*` management tool from
    /// the one shared table, with the facts a step needs. No registry entry is
    /// created for them.
    #[test]
    fn management_tools_are_listed_as_flow_targets() {
        let rows = targets_of(&registry(), None, None);
        let rows = rows["targets"].as_array().expect("targets array");
        let listed: Vec<&Value> = rows.iter().filter(|row| row["service"] == "svcd").collect();
        assert_eq!(management::all().count(), 47);
        assert_eq!(listed.len(), 47);

        let services = listed
            .iter()
            .find(|row| row["capability"] == "services")
            .expect("svcd.services");
        assert_eq!(services["kind"], "core");
        assert_eq!(services["effect"], "read");
        assert_eq!(services["idempotent"], true);
        assert_eq!(services["tier"], "user");
        assert_eq!(services["inputSchema"]["type"], "object");

        let install = listed
            .iter()
            .find(|row| row["capability"] == "install")
            .expect("svcd.install");
        assert_eq!(install["effect"], "write");
        assert_eq!(install["idempotent"], false);
        assert_eq!(install["tier"], "admin");
    }

    #[test]
    fn a_service_filter_for_svcd_returns_only_management_tools() {
        let rows = targets_of(&registry(), Some("svcd"), None);
        let rows = rows["targets"].as_array().expect("targets array");
        assert!(!rows.is_empty());
        assert!(rows.iter().all(|row| row["service"] == "svcd"));
        assert_eq!(rows.len(), management::all().count());
    }

    /// 插件能力也走同一条 `outputSchema` 投影：样例 manifest 声明了 schema，编辑器
    /// 才画得出插件的字段端口（#612 / #607）。
    #[test]
    fn a_plugin_capability_output_schema_reaches_the_targets_row() {
        let mut host = registry();
        let mut service = Service::builtin_svc(&test_default());
        service.kind = Kind::Plugin;
        service.id = "sample-plugin".into();
        service.impl_ref = None;
        service.exec = Some(Exec {
            modes: Default::default(),
            path: "/bin/true".into(),
            args: Vec::new(),
            env: Default::default(),
            ready: Ready::Exec,
            interpreter: None,
        });
        service.contract = contract_for(
            "sample-plugin",
            &service.version,
            vec![Capability {
                name: CapabilityName::new("status"),
                stream: false,
                desc: "sample status".into(),
                input_schema: Some(json!({"type": "object"})),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {"tick": {"type": "integer"}},
                    "required": ["tick"]
                })),
                effect: Effect::Read,
                idempotent: true,
            }],
            Carrier::Slot,
            &test_default(),
        );
        host.insert(service).expect("insert plugin");
        let rows = targets_of(&host, Some("sample-plugin"), None);
        let row = &rows["targets"][0];
        assert_eq!(row["kind"], "plugin");
        assert_eq!(
            row["outputSchema"]["properties"]["tick"]["type"], "integer",
            "{row}"
        );
    }

    /// 编辑器的表单与端口只从 schema 生成，所以两套 schema 都不声明的内置能力根本
    /// 摆不上画布。这是新增内置能力的门禁：要么带齐两套 schema，要么就得改编辑器
    /// 才能装配（#607）。
    #[test]
    fn every_builtin_capability_declares_a_form_and_a_reply_shape() {
        let registry = Registry::with_builtin(&test_default());
        for service in registry.values() {
            for capability in service.contract.surface() {
                let name = capability.name.as_str();
                let input = capability.input_schema.as_ref().unwrap_or_else(|| {
                    panic!("{} {name} 没有 inputSchema：编辑器渲染不出表单", service.id)
                });
                assert_eq!(
                    input["type"], "object",
                    "{} {name} 的 inputSchema 不是对象：表单只认对象",
                    service.id
                );
                let output = capability.output_schema.as_ref().unwrap_or_else(|| {
                    panic!(
                        "{} {name} 没有 outputSchema：编辑器画不出输出端口",
                        service.id
                    )
                });
                assert_eq!(
                    output["type"], "object",
                    "{} {name} 的 outputSchema 不是对象：端口只从对象字段切出来",
                    service.id
                );
            }
        }
    }

    #[test]
    fn a_composite_entrance_without_output_schema_has_no_ports() {
        let mut host = registry();
        insert(
            &mut host,
            &callable(
                "probe-flow",
                json!([{"id": "call", "target": "svc.health", "input": {}}]),
                "run",
                "call",
            ),
            "probe-flow",
        );
        let rows = targets_of(&host, Some("probe-flow"), None);
        let row = &rows["targets"][0];
        assert_eq!(row["service"], "probe-flow");
        assert_eq!(row["kind"], "flow");
        assert!(
            row.get("outputSchema").is_none(),
            "an entrance without outputSchema has no field ports: {row}"
        );
    }

    #[test]
    fn a_composite_entrance_output_schema_reaches_the_targets_row() {
        let mut host = registry();
        let mut value = callable(
            "probe-flow",
            json!([{"id": "call", "target": "svc.health", "input": {}}]),
            "run",
            "call",
        );
        value["flow"]["capability"]["outputSchema"] =
            json!({"type": "object", "properties": {"ok": {"type": "boolean"}}});
        insert(&mut host, &value, "probe-flow");
        let rows = targets_of(&host, Some("probe-flow"), None);
        let row = &rows["targets"][0];
        assert_eq!(
            row["outputSchema"]["properties"]["ok"]["type"], "boolean",
            "a declared entrance outputSchema must be projected: {row}"
        );
    }

    #[test]
    fn validation_json_omits_locators_it_does_not_know() {
        let validation = Validation {
            service: None,
            issues: vec![
                Issue {
                    code: "flow.target".into(),
                    detail: "step \"s1\" targets unknown service \"nope\"".into(),
                    flow: Some("draft".into()),
                    step: Some("s1".into()),
                    path: Some("/flow/steps/0/target".into()),
                },
                Issue {
                    code: "definition".into(),
                    detail: "definition must be a JSON object".into(),
                    flow: None,
                    step: None,
                    path: None,
                },
            ],
        };
        let value = validation_json(&validation);
        let issues = value["issues"].as_array().expect("issues");
        assert_eq!(issues[0]["flow"], "draft");
        assert_eq!(issues[0]["step"], "s1");
        assert_eq!(issues[0]["path"], "/flow/steps/0/target");
        assert!(
            issues[1].get("flow").is_none(),
            "no null locators: {}",
            issues[1]
        );
        assert!(issues[1].get("step").is_none());
        assert!(issues[1].get("path").is_none());
    }
}
