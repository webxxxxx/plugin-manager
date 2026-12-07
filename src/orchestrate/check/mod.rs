//! Load-time parsing and the second validation phase.
//!
//! `parse` is pure: it takes the `flow` value from one definition and returns a
//! typed, validated `Flow` (or one `flow.*` error). `resolve` runs after the
//! registry is assembled (plugins included): it checks that every target exists,
//! derives `Service.deps`, and rejects self references and flow dependency
//! cycles. Both phases run at boot and on every `svc reload`.

pub(crate) mod budget;
mod dag;
mod error;
pub(crate) mod expr;
pub(crate) mod mapping;
mod notify;
mod parse;
mod resolve;
mod retention;
pub(crate) mod scope;
mod triggers;

pub use self::parse::parse;
pub use self::resolve::resolve;
pub(crate) use self::resolve::*;
pub(crate) use self::retention::{parse_loop_items, parse_retention, parse_step_output};

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::kernel::contract::{Capability, CapabilityName, Effect};
use crate::kernel::registry::{Carrier, Registry, Service};
use crate::orchestrate::model::{
    Entry, Expr, Flow, Fold, Join, Limits, Loop, OnError, Repeat, RetryPolicy, Step, Stream,
    StreamMode, Target,
};
use crate::platform::settings::{LoopItems, StepOutput};

pub(crate) use error::step_of;
pub use error::{Code, Error};

use self::budget::{
    Budget, MAX_LOOP_ITEMS, MAX_LOOP_PARALLEL, MAX_NEEDS, MAX_PARALLEL_STEPS, MAX_RUNS_PER_FLOW,
    MAX_STEPS, MAX_STREAM_EVENTS,
};
use self::scope::Scope;

/// Fields a flow may declare. A key outside this set is a load error instead of
/// a silently ignored field (491 §6).
const FLOW_FIELDS: [&str; 10] = [
    "const",
    "checkpoint",
    "recovery",
    "retention",
    "steps",
    "capability",
    "limits",
    "triggers",
    "on_complete",
    "on_error",
];
const STEP_FIELDS: [&str; 17] = [
    "id",
    "needs",
    "target",
    "input",
    "output",
    "join",
    "when",
    "loop",
    "timeout",
    "retry",
    "stream",
    "on_error",
    "gate",
    "repeat",
    "cache",
    "loop_items",
    "step_output",
];

/// One flow the resolver removed from the registry.
#[derive(Debug)]
pub struct ResolveIssue {
    pub id: String,
    pub error: Error,
}

pub(crate) struct RawStep {
    id: String,
    gate: bool,
    needs: Vec<String>,
    /// `None` 是值节点（#601）：不派发调用，只求值 `output`。
    target: Option<Target>,
    input: Value,
    output: Option<Value>,
    join: Join,
    when: Option<Value>,
    loop_: Option<RawLoop>,
    timeout_secs: Option<u64>,
    stream: Option<RawStream>,
    retry: Option<RetryPolicy>,
    on_error: OnError,
    repeat: Option<RawRepeat>,
    cache: bool,
    loop_items: Option<LoopItems>,
    step_output: Option<StepOutput>,
}

pub(crate) struct RawRepeat {
    max: u32,
    until: Value,
    interval_ms: u64,
}

pub(crate) struct RawStream {
    mode: Option<String>,
    max_events: Option<Value>,
    max_bytes: Option<Value>,
    fold: Option<RawFold>,
}

pub(crate) struct RawFold {
    acc: Value,
    chunk: Value,
}

struct RawLoop {
    over: Value,
    max: u32,
    filter: Option<Value>,
    parallel: u32,
    max_failures: u32,
}

const STREAM_FIELDS: [&str; 4] = ["mode", "max_events", "max_bytes", "fold"];

fn parse_target(target: &str) -> Result<Target, Error> {
    let Some((service, capability)) = target.split_once('.') else {
        return Err(Error::target(format!(
            "target \"{target}\" must be \"<service>.<capability>\""
        )));
    };
    if !crate::kernel::registry::valid_id(service) || capability.is_empty() {
        return Err(Error::target(format!(
            "target \"{target}\" must be a valid service id and a non-empty capability"
        )));
    }
    Ok(Target {
        service: service.to_string(),
        capability: capability.to_string(),
    })
}

fn parse_join(value: &Value, inputs: usize, id: &str) -> Result<Join, Error> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::new(Code::Join, format!("step \"{id}\": join must be an object")))?;
    for key in object.keys() {
        if key != "mode" && key != "count" {
            return Err(Error::new(
                Code::Join,
                format!("step \"{id}\": unknown join field \"{key}\""),
            ));
        }
    }
    let Some(mode) = object.get("mode").and_then(Value::as_str) else {
        return Err(Error::new(
            Code::Join,
            format!("step \"{id}\": join.mode is required"),
        ));
    };
    let count = object.get("count").filter(|value| !value.is_null());
    match mode {
        "all_success" | "any_success" | "best_effort" | "no_failure" => {
            if count.is_some() {
                return Err(Error::new(
                    Code::Join,
                    format!("step \"{id}\": join.count is only valid with mode \"quorum\""),
                ));
            }
            Ok(match mode {
                "all_success" => Join::AllSuccess,
                "any_success" => Join::AnySuccess,
                "best_effort" => Join::BestEffort,
                _ => Join::NoFailure,
            })
        }
        "quorum" => {
            let Some(count) = count.and_then(Value::as_u64) else {
                return Err(Error::new(
                    Code::Join,
                    format!("step \"{id}\": quorum needs an integer join.count"),
                ));
            };
            if count < 1 || count as usize > inputs {
                return Err(Error::new(
                    Code::Join,
                    format!(
                        "step \"{id}\": quorum count {count} must be between 1 and the {inputs} incoming edge(s)"
                    ),
                ));
            }
            Ok(Join::Quorum(count as u32))
        }
        other => Err(Error::new(
            Code::Join,
            format!("step \"{id}\": unknown join mode \"{other}\""),
        )),
    }
}

fn parse_loop(value: &Value, id: &str) -> Result<RawLoop, Error> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::new(Code::Loop, format!("step \"{id}\": loop must be an object")))?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "over" | "max" | "filter" | "parallel" | "max_failures"
        ) {
            return Err(Error::new(
                Code::Loop,
                format!("step \"{id}\": unknown loop field \"{key}\""),
            ));
        }
    }
    let over = object
        .get("over")
        .filter(|value| !value.is_null())
        .ok_or_else(|| Error::new(Code::Loop, format!("step \"{id}\": loop.over is required")))?
        .clone();
    let max = object
        .get("max")
        .filter(|value| !value.is_null())
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            Error::new(
                Code::Loop,
                format!("step \"{id}\": loop.max is required and must be an integer"),
            )
        })?;
    if max < 1 || max > u64::from(MAX_LOOP_ITEMS) {
        return Err(Error::new(
            Code::Loop,
            format!("step \"{id}\": loop.max must be between 1 and {MAX_LOOP_ITEMS}, got {max}"),
        ));
    }
    let filter = match object.get("filter") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.clone()),
    };
    let parallel = match object.get("parallel") {
        None | Some(Value::Null) => 1,
        Some(value) => {
            let number = value.as_u64().ok_or_else(|| {
                Error::new(
                    Code::Loop,
                    format!("step \"{id}\": loop.parallel must be an integer, got {value}"),
                )
            })?;
            if number < 1 || number > u64::from(MAX_LOOP_PARALLEL) {
                return Err(Error::new(
                    Code::Loop,
                    format!(
                        "step \"{id}\": loop.parallel must be between 1 and {MAX_LOOP_PARALLEL}, got {number}"
                    ),
                ));
            }
            number as u32
        }
    };
    let max_failures = match object.get("max_failures") {
        None | Some(Value::Null) => 0,
        Some(value) => {
            let number = value.as_u64().ok_or_else(|| {
                Error::new(
                    Code::Loop,
                    format!("step \"{id}\": loop.max_failures must be an integer, got {value}"),
                )
            })?;
            if number > max {
                return Err(Error::new(
                    Code::Loop,
                    format!(
                        "step \"{id}\": loop.max_failures must be between 0 and loop.max ({max}), got {number}"
                    ),
                ));
            }
            number as u32
        }
    };
    Ok(RawLoop {
        over,
        max: max as u32,
        filter,
        parallel,
        max_failures,
    })
}

/// 把表达式/映射的错误挂到所属 step 上：解析器本身拿不到 step id（#577），
/// 而 `flow.expr: $flatten takes ...` 单独看不知道是哪个 step 的。
fn in_step(id: &str, error: Error) -> Error {
    Error::new(error.code, format!("step \"{id}\": {}", error.detail))
}

/// Build one validated `stream` policy. The bounds are static so a bad
/// definition fails at load, not after a trigger fires.
fn build_stream(
    raw: RawStream,
    id: &str,
    has_loop: bool,
    max_inline: usize,
) -> Result<Stream, Error> {
    if has_loop {
        return Err(Error::schema(format!(
            "step \"{id}\": stream is not supported on a looped step"
        )));
    }
    let mode = match raw.mode.as_deref() {
        None | Some("collect") => StreamMode::Collect,
        Some("fold") => StreamMode::Fold,
        Some(other) => {
            return Err(Error::schema(format!(
                "step \"{id}\": stream.mode must be \"collect\" or \"fold\", got \"{other}\""
            )))
        }
    };
    if mode == StreamMode::Fold && (raw.max_events.is_some() || raw.max_bytes.is_some()) {
        return Err(Error::schema(format!(
            "step \"{id}\": fold has no event or byte cap; bound it with the step timeout"
        )));
    }
    let max_events = match raw.max_events.as_ref() {
        None => 4096,
        Some(value) => {
            let Some(number) = value.as_u64() else {
                return Err(Error::schema(format!(
                    "step \"{id}\": stream.max_events must be a whole number"
                )));
            };
            if number < 1 || number > u64::from(MAX_STREAM_EVENTS) {
                return Err(Error::limit(format!(
                    "step \"{id}\": stream.max_events must be between 1 and {MAX_STREAM_EVENTS}"
                )));
            }
            number as u32
        }
    };
    let max_bytes = match raw.max_bytes.as_ref() {
        None => max_inline,
        Some(value) => {
            let Some(number) = value.as_u64() else {
                return Err(Error::schema(format!(
                    "step \"{id}\": stream.max_bytes must be a whole number"
                )));
            };
            if number < 1 || number > max_inline as u64 {
                return Err(Error::limit(format!(
                    "step \"{id}\": stream.max_bytes must be between 1 and {max_inline}"
                )));
            }
            number as usize
        }
    };
    let fold = match (mode, raw.fold) {
        (StreamMode::Collect, None) => None,
        (StreamMode::Collect, Some(_)) => {
            return Err(Error::schema(format!(
                "step \"{id}\": stream.fold is only valid with stream.mode \"fold\""
            )))
        }
        (StreamMode::Fold, None) => {
            return Err(Error::schema(format!(
                "step \"{id}\": stream.mode \"fold\" needs stream.fold"
            )))
        }
        (StreamMode::Fold, Some(raw_fold)) => {
            let empty_steps = BTreeSet::new();
            let empty_consts = BTreeMap::new();
            let scope = Scope {
                steps: &empty_steps,
                consts: &empty_consts,
                reply: false,
                item: false,
                acc: true,
                chunk: true,
                run: false,
            };
            let mut budget = Budget::expression();
            let acc = expr::parse(&raw_fold.acc, &scope, &mut budget)?;
            let mut budget = Budget::expression();
            let chunk = expr::parse(&raw_fold.chunk, &scope, &mut budget)?;
            Some(Fold { acc, chunk })
        }
    };
    Ok(Stream {
        mode,
        max_events,
        max_bytes,
        fold,
    })
}

fn parse_mapping(
    value: &Value,
    scope: &Scope,
    budget: &mut Budget,
    what: &str,
) -> Result<Expr, Error> {
    let Some(object) = value.as_object() else {
        return Err(Error::map(format!("{what} must be an object mapping")));
    };
    if object.keys().any(|key| key.starts_with('$')) {
        return Err(Error::map(format!(
            "{what} must be an object mapping; an operator object is a value, not a mapping"
        )));
    }
    expr::parse(value, scope, budget)
}

fn require_bool(parsed: &Expr, what: &str) -> Result<(), Error> {
    match parsed {
        Expr::Scalar(Value::Bool(_)) => Ok(()),
        Expr::Scalar(_) | Expr::Array(_) | Expr::Object(_) => Err(Error::expr(format!(
            "{what} must produce a boolean, but the literal is {}",
            literal_kind(parsed).unwrap_or("a literal")
        ))),
        _ => Ok(()),
    }
}

fn require_array(parsed: &Expr, what: &str) -> Result<(), Error> {
    match parsed {
        Expr::Array(_) => Ok(()),
        Expr::Scalar(_) | Expr::Object(_) => Err(Error::new(
            Code::Loop,
            format!(
                "{what} must produce an array, but the literal is {}",
                literal_kind(parsed).unwrap_or("a literal")
            ),
        )),
        _ => Ok(()),
    }
}

fn literal_kind(parsed: &Expr) -> Option<&'static str> {
    match parsed {
        Expr::Scalar(Value::Null) => Some("null"),
        Expr::Scalar(Value::Bool(_)) => Some("boolean"),
        Expr::Scalar(Value::Number(_)) => Some("number"),
        Expr::Scalar(Value::String(_)) => Some("string"),
        Expr::Array(_) => Some("array"),
        Expr::Object(_) => Some("object"),
        _ => None,
    }
}

/// A literal `over` or a direct `/const/<array>` can be measured now, before
/// any call; `loop.max` is the iteration budget (488 §3).
fn check_iteration_length(
    over: &Expr,
    consts: &BTreeMap<String, Value>,
    max: u32,
) -> Result<(), Error> {
    let length = match over {
        Expr::Array(items) => Some(items.len()),
        Expr::From { pointer, .. } => pointer
            .strip_prefix("/const/")
            .filter(|name| !name.contains('/'))
            .and_then(|name| consts.get(name))
            .and_then(Value::as_array)
            .map(Vec::len),
        _ => None,
    };
    if let Some(length) = length {
        if length > max as usize {
            return Err(Error::new(
                Code::Loop,
                format!(
                    "loop.over produces {length} item(s), above loop.max {max}; the check runs before any call"
                ),
            ));
        }
    }
    Ok(())
}

fn parse_capability(value: Option<&Value>, steps: &[Step]) -> Result<Option<Entry>, Error> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let object = value
        .as_object()
        .ok_or_else(|| Error::new(Code::Capability, "flow.capability must be an object"))?;
    for key in object.keys() {
        if !matches!(
            key.as_str(),
            "name" | "desc" | "inputSchema" | "outputSchema" | "output" | "effect" | "idempotent"
        ) {
            return Err(Error::new(
                Code::Capability,
                format!("unknown capability field \"{key}\""),
            ));
        }
    }
    let name = object
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(Code::Capability, "capability.name is required"))?;
    if name.is_empty() {
        return Err(Error::new(
            Code::Capability,
            "capability name must not be empty",
        ));
    }
    if name.starts_with("svc.") {
        return Err(Error::new(
            Code::Capability,
            format!("capability may not use the svc. prefix: {name}"),
        ));
    }
    if name == "start" {
        return Err(Error::new(
            Code::Capability,
            "capability name \"start\" is reserved for the lifecycle tool",
        ));
    }
    let desc = object
        .get("desc")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(Code::Capability, "capability.desc is required"))?;
    let input_schema = match object.get("inputSchema").filter(|value| !value.is_null()) {
        None => serde_json::json!({"type": "object"}),
        Some(value) if value.is_object() => value.clone(),
        Some(_) => {
            return Err(Error::new(
                Code::Capability,
                "capability.inputSchema must be an object",
            ))
        }
    };
    let output_schema = match object.get("outputSchema").filter(|value| !value.is_null()) {
        None => None,
        Some(value) if value.is_object() => Some(value.clone()),
        Some(_) => {
            return Err(Error::new(
                Code::Capability,
                "capability.outputSchema must be an object",
            ))
        }
    };
    let output = object
        .get("output")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::new(Code::Capability, "capability.output is required"))?;
    if !steps.iter().any(|step| step.id == output) {
        return Err(Error::new(
            Code::Capability,
            format!("capability.output names unknown step \"{output}\""),
        ));
    }
    let effect = match object.get("effect").and_then(Value::as_str) {
        Some("read") => Effect::Read,
        Some("write") => Effect::Write,
        Some(other) => {
            return Err(Error::new(
                Code::Capability,
                format!("capability.effect must be \"read\" or \"write\", got \"{other}\""),
            ))
        }
        None => {
            return Err(Error::new(
                Code::Capability,
                "capability.effect is required (read or write)",
            ))
        }
    };
    let idempotent = object
        .get("idempotent")
        .and_then(Value::as_bool)
        .ok_or_else(|| {
            Error::new(
                Code::Capability,
                "capability.idempotent is required and must be a boolean",
            )
        })?;
    Ok(Some(Entry {
        name: name.to_string(),
        desc: desc.to_string(),
        input_schema,
        output_schema,
        output: output.to_string(),
        effect,
        idempotent,
    }))
}

/// Build the `Core` service for one validated flow definition.
pub(crate) fn service_for(
    id: String,
    version: String,
    desc: String,
    category: Option<String>,
    flow_value: Value,
    flow: &Flow,
    limits: &crate::platform::limits::Limits,
) -> Service {
    let capabilities = flow
        .capability
        .as_ref()
        .map(|entry| vec![entrance_capability(entry)])
        .unwrap_or_default();
    let contract = crate::kernel::registry::contract_for(
        &id,
        &version,
        capabilities,
        Carrier::Launcher,
        limits,
    );
    Service {
        category,
        id,
        kind: crate::kernel::registry::Kind::Core,
        version,
        protocol: 1,
        desc,
        display_name: None,
        deps: flow.deps(),
        contract,
        impl_ref: Some(crate::kernel::contract::ImplRef {
            tag: crate::kernel::registry::COMPOSITE_TAG.to_string(),
            binding: flow_value,
        }),
        exec: None,
        lifecycle: None,
        capability_hooks: Default::default(),
        enabled: true,
        restart: crate::kernel::registry::Restart::Never,
        remain_after_exit: false,
        compat: None,
        state: crate::kernel::registry::State::Stopped,
        pid: None,
        since: None,
        ready_since: None,
        next_at: None,
        failures: 0,
        last_exit: None,
        config: None,
        install_dir: None,
    }
}

#[cfg(test)]
mod tests;
