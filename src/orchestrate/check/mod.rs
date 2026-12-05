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
pub(crate) mod scope;
mod triggers;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::kernel::contract::{Capability, CapabilityName, Effect};
use crate::kernel::registry::{Carrier, Registry, Service};
use crate::orchestrate::model::{
    Entry, Expr, Flow, Fold, Join, Limits, Loop, OnError, Repeat, RetryPolicy, Step, Stream,
    StreamMode, Target,
};

pub use error::{Code, Error};

use self::budget::{
    Budget, MAX_LOOP_ITEMS, MAX_LOOP_PARALLEL, MAX_NEEDS, MAX_PARALLEL_STEPS, MAX_RUNS_PER_FLOW,
    MAX_STEPS, MAX_STREAM_EVENTS,
};
use self::scope::Scope;

/// Fields a flow may declare. A key outside this set is a load error instead of
/// a silently ignored field (491 §6).
const FLOW_FIELDS: [&str; 8] = [
    "const",
    "checkpoint",
    "steps",
    "capability",
    "limits",
    "triggers",
    "on_complete",
    "on_error",
];
const STEP_FIELDS: [&str; 15] = [
    "id", "needs", "target", "input", "output", "join", "when", "loop", "timeout", "retry",
    "stream", "on_error", "gate", "repeat", "cache",
];

/// One flow the resolver removed from the registry.
#[derive(Debug)]
pub struct ResolveIssue {
    pub id: String,
    pub error: Error,
}

/// Parse and statically validate one `flow` section.
pub fn parse(value: &Value, limits: &crate::platform::limits::Limits) -> Result<Flow, Error> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::schema("flow must be a JSON object"))?;

    for key in object.keys() {
        if !FLOW_FIELDS.contains(&key.as_str()) {
            return Err(Error::schema(format!("unknown flow field \"{key}\"")));
        }
    }

    let consts = parse_consts(object.get("const"))?;
    let checkpoint = parse_checkpoint(object.get("checkpoint"))?;
    let flow_limits = parse_limits(object.get("limits"))?;
    let raw = parse_steps(object.get("steps"))?;
    let graph = dag::build(&raw)?;

    let mut steps = Vec::with_capacity(raw.len());
    let max_inline = crate::kernel::contract::Limits::default().max_inline;
    for step in raw {
        steps.push(parse_step(
            step,
            &graph.ancestors,
            &consts,
            limits.max_timeout,
            max_inline,
        )?);
    }

    let capability = parse_capability(object.get("capability"), &steps)?;
    // The entry step's output is the flow's answer: its failure cannot be
    // tolerated (#587), so `continue` on it is a load error.
    if let Some(entry) = capability.as_ref() {
        if let Some(step) = steps.iter().find(|step| step.id == entry.output) {
            if step.on_error == OnError::Continue {
                return Err(Error::new(
                    Code::Steps,
                    format!(
                        "entry step \"{}\" may not use on_error: continue; the entry's failure is the run's answer",
                        step.id
                    ),
                ));
            }
        }
    }
    let triggers = triggers::parse(object.get("triggers"))?;
    let step_ids: BTreeSet<String> = steps.iter().map(|step| step.id.clone()).collect();
    let on_complete = notify::parse(object.get("on_complete"), "on_complete", &step_ids, &consts)?;
    let on_error = notify::parse(object.get("on_error"), "on_error", &step_ids, &consts)?;
    Ok(Flow {
        consts,
        checkpoint,
        steps,
        capability,
        limits: flow_limits,
        triggers,
        on_complete,
        on_error,
    })
}

fn parse_consts(value: Option<&Value>) -> Result<BTreeMap<String, Value>, Error> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(BTreeMap::new());
    };
    let object = value
        .as_object()
        .ok_or_else(|| Error::schema("flow.const must be an object of literal values"))?;
    let mut consts = BTreeMap::new();
    for (name, value) in object {
        if !mapping::valid_const_name(name) {
            return Err(Error::map(format!(
                "const name \"{name}\" is invalid; expected [a-z0-9][a-z0-9_-]{{0,63}}"
            )));
        }
        consts.insert(name.clone(), value.clone());
    }
    Ok(consts)
}

fn parse_checkpoint(value: Option<&Value>) -> Result<Option<bool>, Error> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(Error::schema("flow.checkpoint must be a boolean")),
    }
}

fn parse_limits(value: Option<&Value>) -> Result<Limits, Error> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Limits::default());
    };
    let object = value
        .as_object()
        .ok_or_else(|| Error::schema("flow.limits must be an object"))?;
    for key in object.keys() {
        if key != "max_runs" && key != "max_parallel_steps" {
            return Err(Error::schema(format!(
                "unknown flow.limits field \"{key}\""
            )));
        }
    }
    Ok(Limits {
        max_runs: bound(
            object.get("max_runs"),
            "flow.limits.max_runs",
            MAX_RUNS_PER_FLOW,
        )?,
        max_parallel_steps: bound(
            object.get("max_parallel_steps"),
            "flow.limits.max_parallel_steps",
            MAX_PARALLEL_STEPS,
        )?,
    })
}

/// `1..=max`, or `None` when absent/null.
fn bound(value: Option<&Value>, field: &str, max: u32) -> Result<Option<u32>, Error> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let Some(number) = value.as_u64() else {
        return Err(Error::limit(format!("{field} must be a positive integer")));
    };
    if number < 1 || number > u64::from(max) {
        return Err(Error::limit(format!(
            "{field} must be between 1 and {max}, got {number}"
        )));
    }
    Ok(Some(number as u32))
}

struct RawStep {
    id: String,
    gate: bool,
    needs: Vec<String>,
    target: Target,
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
}

struct RawRepeat {
    max: u32,
    until: Value,
    interval_ms: u64,
}

struct RawStream {
    mode: Option<String>,
    max_events: Option<Value>,
    max_bytes: Option<Value>,
    fold: Option<RawFold>,
}

struct RawFold {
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

fn parse_steps(value: Option<&Value>) -> Result<Vec<RawStep>, Error> {
    let Some(value) = value else {
        return Err(Error::new(Code::Steps, "flow.steps is required"));
    };
    let array = value
        .as_array()
        .ok_or_else(|| Error::schema("flow.steps must be an array"))?;
    if array.is_empty() {
        return Err(Error::new(Code::Steps, "flow.steps must not be empty"));
    }
    if array.len() > MAX_STEPS {
        return Err(Error::limit(format!(
            "flow.steps has {} steps; the limit is {MAX_STEPS}",
            array.len()
        )));
    }
    let mut steps = Vec::with_capacity(array.len());
    for value in array {
        steps.push(parse_raw_step(value)?);
    }
    Ok(steps)
}

fn parse_raw_step(value: &Value) -> Result<RawStep, Error> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::schema("every step must be an object"))?;
    for key in object.keys() {
        if !STEP_FIELDS.contains(&key.as_str()) {
            return Err(Error::schema(format!("unknown step field \"{key}\"")));
        }
    }

    let id = object
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::schema("every step needs a string \"id\""))?
        .to_string();
    if !crate::kernel::registry::valid_id(&id) {
        return Err(Error::new(
            Code::Steps,
            format!("step id \"{id}\" is invalid; expected [a-z0-9][a-z0-9_-]{{0,63}}"),
        ));
    }

    let needs = match object.get("needs") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => {
            let mut needs = Vec::with_capacity(items.len());
            for item in items {
                let Some(need) = item.as_str() else {
                    return Err(Error::schema("steps[].needs must be an array of step ids"));
                };
                needs.push(need.to_string());
            }
            needs
        }
        Some(_) => return Err(Error::schema("steps[].needs must be an array of step ids")),
    };
    if needs.len() > MAX_NEEDS {
        return Err(Error::limit(format!(
            "step \"{id}\" has {} needs; the limit is {MAX_NEEDS}",
            needs.len()
        )));
    }

    let target = parse_target(
        object
            .get("target")
            .and_then(Value::as_str)
            .ok_or_else(|| Error::target(format!("step \"{id}\" needs a string \"target\"")))?,
    )?;

    let input = match object.get("input") {
        None | Some(Value::Null) => Value::Object(Map::new()),
        Some(value) => value.clone(),
    };
    let output = match object.get("output") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.clone()),
    };
    let join = match object.get("join") {
        None | Some(Value::Null) => Join::AllSuccess,
        Some(value) => parse_join(value, needs.len(), &id)?,
    };
    let when = match object.get("when") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.clone()),
    };
    let loop_ = match object.get("loop") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_loop(value, &id)?),
    };
    let timeout_secs = match object.get("timeout") {
        None | Some(Value::Null) => None,
        Some(value) => Some(value.as_u64().ok_or_else(|| {
            Error::schema(format!(
                "step \"{id}\": timeout must be a whole number of seconds"
            ))
        })?),
    };
    let stream = match object.get("stream") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_raw_stream(value, &id)?),
    };
    let retry = match object.get("retry") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_step_retry(value, &id)?),
    };
    let gate = match object.get("gate") {
        None | Some(Value::Null) => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| Error::schema(format!("step \"{id}\": gate must be a boolean")))?,
    };
    let on_error = match object.get("on_error") {
        None | Some(Value::Null) => OnError::Fail,
        Some(value) => match value.as_str() {
            Some("fail") => OnError::Fail,
            Some("continue") => OnError::Continue,
            _ => {
                return Err(Error::schema(format!(
                    "step \"{id}\": on_error must be \"fail\" or \"continue\""
                )))
            }
        },
    };
    let cache = match object.get("cache") {
        None | Some(Value::Null) => false,
        Some(value) => value
            .as_bool()
            .ok_or_else(|| Error::schema(format!("step \"{id}\": cache must be a boolean")))?,
    };
    let repeat = match object.get("repeat") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_repeat(value, &id)?),
    };
    Ok(RawStep {
        id,
        gate,
        needs,
        target,
        input,
        output,
        join,
        when,
        loop_,
        timeout_secs,
        stream,
        retry,
        on_error,
        repeat,
        cache,
    })
}

/// `repeat`（#592）：`max` 1..=1000、`until` 必填、`interval_ms` 0..=60000。
fn parse_repeat(value: &Value, id: &str) -> Result<RawRepeat, Error> {
    let object = value.as_object().ok_or_else(|| {
        Error::new(
            Code::Loop,
            format!("step \"{id}\": repeat must be an object"),
        )
    })?;
    for key in object.keys() {
        if !matches!(key.as_str(), "max" | "until" | "interval_ms") {
            return Err(Error::new(
                Code::Loop,
                format!("step \"{id}\": unknown repeat field \"{key}\""),
            ));
        }
    }
    let max = object.get("max").and_then(Value::as_u64).ok_or_else(|| {
        Error::new(
            Code::Loop,
            format!("step \"{id}\": repeat.max is required and must be an integer"),
        )
    })?;
    if !(1..=1000).contains(&max) {
        return Err(Error::new(
            Code::Loop,
            format!("step \"{id}\": repeat.max must be between 1 and 1000, got {max}"),
        ));
    }
    let until = object
        .get("until")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            Error::new(
                Code::Loop,
                format!("step \"{id}\": repeat.until is required"),
            )
        })?
        .clone();
    let interval_ms = match object.get("interval_ms") {
        None | Some(Value::Null) => 0,
        Some(value) => {
            let number = value.as_u64().ok_or_else(|| {
                Error::new(
                    Code::Loop,
                    format!("step \"{id}\": repeat.interval_ms must be an integer, got {value}"),
                )
            })?;
            if number > 60_000 {
                return Err(Error::new(
                    Code::Loop,
                    format!(
                        "step \"{id}\": repeat.interval_ms must be at most 60000, got {number}"
                    ),
                ));
            }
            number
        }
    };
    Ok(RawRepeat {
        max: max as u32,
        until,
        interval_ms,
    })
}

/// `steps[].retry` (#584): attempts 1..=10, backoff_ms 0..=30000; both
/// optional. It only narrows or widens the count/backoff — the failure class
/// still decides eligibility and the safety gate still applies.
fn parse_step_retry(value: &Value, id: &str) -> Result<RetryPolicy, Error> {
    let object = value.as_object().ok_or_else(|| {
        Error::new(
            Code::Schema,
            format!("step \"{id}\": retry must be an object"),
        )
    })?;
    for key in object.keys() {
        if !matches!(key.as_str(), "attempts" | "backoff_ms") {
            return Err(Error::new(
                Code::Schema,
                format!("step \"{id}\": unknown retry field \"{key}\""),
            ));
        }
    }
    let attempts = match object.get("attempts") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let number = value.as_u64().ok_or_else(|| {
                Error::new(
                    Code::Schema,
                    format!("step \"{id}\": retry.attempts must be an integer"),
                )
            })?;
            if !(1..=10).contains(&number) {
                return Err(Error::new(
                    Code::Schema,
                    format!("step \"{id}\": retry.attempts must be between 1 and 10, got {number}"),
                ));
            }
            Some(number as u8)
        }
    };
    let backoff_ms = match object.get("backoff_ms") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let number = value.as_u64().ok_or_else(|| {
                Error::new(
                    Code::Schema,
                    format!("step \"{id}\": retry.backoff_ms must be an integer"),
                )
            })?;
            if number > 30_000 {
                return Err(Error::new(
                    Code::Schema,
                    format!("step \"{id}\": retry.backoff_ms must be at most 30000, got {number}"),
                ));
            }
            Some(number)
        }
    };
    Ok(RetryPolicy {
        attempts,
        backoff_ms,
    })
}

const STREAM_FIELDS: [&str; 4] = ["mode", "max_events", "max_bytes", "fold"];

fn parse_raw_stream(value: &Value, id: &str) -> Result<RawStream, Error> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::schema(format!("step \"{id}\": stream must be an object")))?;
    for key in object.keys() {
        if !STREAM_FIELDS.contains(&key.as_str()) {
            return Err(Error::schema(format!(
                "step \"{id}\": unknown stream field \"{key}\""
            )));
        }
    }
    let mode = match object.get("mode") {
        None | Some(Value::Null) => None,
        Some(value) => Some(
            value
                .as_str()
                .ok_or_else(|| {
                    Error::schema(format!("step \"{id}\": stream.mode must be a string"))
                })?
                .to_string(),
        ),
    };
    let fold = match object.get("fold") {
        None | Some(Value::Null) => None,
        Some(value) => Some(parse_raw_fold(value, id)?),
    };
    Ok(RawStream {
        mode,
        max_events: object.get("max_events").cloned(),
        max_bytes: object.get("max_bytes").cloned(),
        fold,
    })
}

fn parse_raw_fold(value: &Value, id: &str) -> Result<RawFold, Error> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::schema(format!("step \"{id}\": stream.fold must be an object")))?;
    for key in object.keys() {
        if key != "acc" && key != "chunk" {
            return Err(Error::schema(format!(
                "step \"{id}\": unknown stream.fold field \"{key}\""
            )));
        }
    }
    let Some(acc) = object.get("acc") else {
        return Err(Error::schema(format!(
            "step \"{id}\": stream.fold needs \"acc\""
        )));
    };
    let Some(chunk) = object.get("chunk") else {
        return Err(Error::schema(format!(
            "step \"{id}\": stream.fold needs \"chunk\""
        )));
    };
    Ok(RawFold {
        acc: acc.clone(),
        chunk: chunk.clone(),
    })
}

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
        "all_success" | "any_success" | "best_effort" => {
            if count.is_some() {
                return Err(Error::new(
                    Code::Join,
                    format!("step \"{id}\": join.count is only valid with mode \"quorum\""),
                ));
            }
            Ok(match mode {
                "all_success" => Join::AllSuccess,
                "any_success" => Join::AnySuccess,
                _ => Join::BestEffort,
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

fn parse_step(
    raw: RawStep,
    ancestors: &BTreeMap<String, BTreeSet<String>>,
    consts: &BTreeMap<String, Value>,
    max_timeout: std::time::Duration,
    max_inline: usize,
) -> Result<Step, Error> {
    let empty = BTreeSet::new();
    let base = Scope {
        steps: ancestors.get(&raw.id).unwrap_or(&empty),
        consts,
        reply: false,
        item: false,
        acc: false,
        chunk: false,
        run: false,
    };

    let when = match raw.when {
        None => None,
        Some(value) => {
            let mut budget = Budget::expression();
            let parsed =
                expr::parse(&value, &base, &mut budget).map_err(|error| in_step(&raw.id, error))?;
            require_bool(&parsed, "when")?;
            Some(parsed)
        }
    };

    let has_loop = raw.loop_.is_some();
    let loop_ = match raw.loop_ {
        None => None,
        Some(raw_loop) => {
            let mut budget = Budget::expression();
            let over = expr::parse(&raw_loop.over, &base, &mut budget)
                .map_err(|error| in_step(&raw.id, error))?;
            require_array(&over, "loop.over")?;
            check_iteration_length(&over, consts, raw_loop.max)?;
            let filter = match raw_loop.filter {
                None => None,
                Some(value) => {
                    let scope = Scope { item: true, ..base };
                    let mut budget = Budget::expression();
                    let parsed = expr::parse(&value, &scope, &mut budget)
                        .map_err(|error| in_step(&raw.id, error))?;
                    require_bool(&parsed, "loop.filter")?;
                    Some(parsed)
                }
            };
            Some(Loop {
                over,
                max: raw_loop.max,
                filter,
                parallel: raw_loop.parallel,
                max_failures: raw_loop.max_failures,
            })
        }
    };

    let item = loop_.is_some();
    let input = {
        let scope = Scope { item, ..base };
        let mut budget = Budget::mapping();
        parse_mapping(&raw.input, &scope, &mut budget, "input")
            .map_err(|error| in_step(&raw.id, error))?
    };
    let output = match raw.output {
        None => None,
        Some(value) => {
            let scope = Scope {
                item,
                reply: true,
                ..base
            };
            let mut budget = Budget::mapping();
            Some(
                parse_mapping(&value, &scope, &mut budget, "output")
                    .map_err(|error| in_step(&raw.id, error))?,
            )
        }
    };

    let repeat = match raw.repeat {
        None => None,
        Some(raw_repeat) => {
            if has_loop || raw.stream.is_some() || raw.cache {
                return Err(Error::new(
                    Code::Loop,
                    format!(
                        "step \"{}\": repeat cannot be combined with loop, stream or cache",
                        raw.id
                    ),
                ));
            }
            let scope = Scope {
                reply: true,
                ..base
            };
            let mut budget = Budget::expression();
            let until = expr::parse(&raw_repeat.until, &scope, &mut budget)
                .map_err(|error| in_step(&raw.id, error))?;
            require_bool(&until, "repeat.until")?;
            Some(Repeat {
                max: raw_repeat.max,
                until,
                interval_ms: raw_repeat.interval_ms,
            })
        }
    };

    if let Some(seconds) = raw.timeout_secs {
        let max = max_timeout.as_secs();
        if seconds < 1 || seconds > max {
            return Err(Error::limit(format!(
                "step \"{}\": timeout {seconds}s must be between 1 and {max}s",
                raw.id
            )));
        }
    }

    let stream = match raw.stream {
        None => None,
        Some(raw_stream) => Some(build_stream(raw_stream, &raw.id, has_loop, max_inline)?),
    };
    if raw.cache && stream.is_some() {
        return Err(Error::schema(format!(
            "step \"{}\": cache cannot be combined with stream",
            raw.id
        )));
    }

    Ok(Step {
        id: raw.id,
        gate: raw.gate,
        needs: raw.needs,
        target: raw.target,
        input,
        output,
        join: raw.join,
        when,
        loop_,
        timeout_secs: raw.timeout_secs,
        stream,
        retry: raw.retry,
        on_error: raw.on_error,
        repeat,
        cache: raw.cache,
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
        Expr::From { pointer } => pointer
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
            "name" | "desc" | "inputSchema" | "output" | "effect" | "idempotent"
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
        output: output.to_string(),
        effect,
        idempotent,
    }))
}

fn is_flow(service: &Service) -> bool {
    service
        .impl_ref
        .as_ref()
        .is_some_and(|reference| reference.tag == crate::kernel::registry::COMPOSITE_TAG)
}

/// Second phase: check targets, derive dependencies, reject cycles and call
/// chains deeper than `MAX_FLOW_DEPTH`.
///
/// Callers run this after the registry is assembled (plugins included). Every
/// rejected flow is removed from the registry so one bad definition cannot hide
/// the others; the returned issues carry the service id, and the loader adds the
/// file name.
pub fn resolve(
    registry: &mut Registry,
    limits: &crate::platform::limits::Limits,
) -> Vec<ResolveIssue> {
    let mut issues = Vec::new();
    let initial: Vec<String> = registry
        .managed_values()
        .filter(|service| is_flow(service))
        .map(|service| service.id.clone())
        .collect();
    if initial.is_empty() {
        return issues;
    }

    // Each pass either removes at least one flow or stops, so the bound is the
    // number of flows that existed when the phase started.
    let mut passes = 0;
    loop {
        passes += 1;
        if passes > initial.len() {
            break;
        }
        let mut removed = false;

        for id in &initial {
            let Some(service) = registry.get(id).cloned() else {
                continue;
            };
            let binding = service
                .impl_ref
                .as_ref()
                .map(|reference| reference.binding.clone())
                .unwrap_or(Value::Null);
            let flow = match parse(&binding, limits) {
                Ok(flow) => flow,
                Err(error) => {
                    registry.remove(id);
                    issues.push(ResolveIssue {
                        id: id.clone(),
                        error,
                    });
                    removed = true;
                    continue;
                }
            };
            if let Err(error) = check_targets(id, &flow, registry) {
                registry.remove(id);
                issues.push(ResolveIssue {
                    id: id.clone(),
                    error,
                });
                removed = true;
                continue;
            }
            let mut updated = service;
            updated.deps = flow.deps();
            if let Err(reason) = registry.replace(updated) {
                registry.remove(id);
                issues.push(ResolveIssue {
                    id: id.clone(),
                    error: Error::schema(reason),
                });
                removed = true;
            }
        }

        if removed {
            continue;
        }

        let Some(cycle) = registry.find_cycle() else {
            break;
        };
        let members: Vec<String> = cycle
            .iter()
            .filter(|id| registry.get(id).is_some_and(is_flow))
            .cloned()
            .collect();
        if members.is_empty() {
            break;
        }
        let path = format!("{} -> {}", cycle.join(" -> "), cycle[0]);
        for id in members {
            registry.remove(&id);
            issues.push(ResolveIssue {
                id,
                error: Error::new(Code::Edge, format!("flow dependency cycle: {path}")),
            });
        }
    }
    // 环删完之后再算静态深度：沿「step.target 是另一条 flow」的边取最长链，
    // 超过上限的 flow 逐条移除并报 flow.limit，detail 带链（#590）。删掉一个
    // flow 后，指向它的调用者会变成坏 target——与主循环同口径，一并移除，
    // 否则它们会带着悬空 target 静默存活。
    loop {
        if remove_dangling(registry, &mut issues) {
            continue;
        }
        let Some((id, chain)) = deepest_over_limit(registry) else {
            break;
        };
        let depth = chain.len() - 1;
        registry.remove(&id);
        issues.push(ResolveIssue {
            id: id.clone(),
            error: Error::limit(format!(
                "flow call depth {depth} exceeds {}: {}",
                budget::MAX_FLOW_DEPTH,
                chain.join(" -> ")
            )),
        });
    }
    issues
}

/// 最长链超过 `MAX_FLOW_DEPTH` 的第一个 flow 及其链。
fn deepest_over_limit(registry: &Registry) -> Option<(String, Vec<String>)> {
    for id in registry
        .managed_values()
        .filter(|service| is_flow(service))
        .map(|service| service.id.clone())
    {
        let chain = longest_chain(registry, &id, budget::MAX_FLOW_DEPTH);
        if chain.len().saturating_sub(1) > budget::MAX_FLOW_DEPTH {
            return Some((id, chain));
        }
    }
    None
}

/// 从 `id` 出发的最长「调用另一条 flow」链（含自身），最多探到
/// `limit + 2` 个节点——只需要知道它是否超限，不追求完整链。
fn longest_chain(registry: &Registry, id: &str, limit: usize) -> Vec<String> {
    let mut best = vec![id.to_string()];
    if best.len() > limit + 1 {
        return best;
    }
    let Some(service) = registry.get(id) else {
        return best;
    };
    for dep in &service.deps {
        if !registry.get(dep).is_some_and(is_flow) {
            continue;
        }
        let mut chain = vec![id.to_string()];
        chain.extend(longest_chain(registry, dep, limit));
        if chain.len() > best.len() {
            best = chain;
        }
        if best.len() > limit + 1 {
            break;
        }
    }
    best
}

/// 移除 target 已不存在的 flow（深度/环删除的级联），返回是否删过。
fn remove_dangling(registry: &mut Registry, issues: &mut Vec<ResolveIssue>) -> bool {
    let mut removed = false;
    loop {
        let dangling: Vec<(String, String)> = registry
            .managed_values()
            .filter(|service| is_flow(service))
            .find_map(|service| {
                service
                    .deps
                    .iter()
                    .find(|dep| registry.get(dep).is_none())
                    .map(|dep| (service.id.clone(), dep.clone()))
            })
            .into_iter()
            .collect();
        if dangling.is_empty() {
            return removed;
        }
        for (id, dep) in dangling {
            registry.remove(&id);
            issues.push(ResolveIssue {
                id: id.clone(),
                error: Error::target(format!(
                    "flow \"{id}\" still targets removed service \"{dep}\""
                )),
            });
            removed = true;
        }
    }
}

fn check_targets(id: &str, flow: &Flow, registry: &Registry) -> Result<(), Error> {
    for step in &flow.steps {
        if step.target.service == id {
            return Err(Error::target(format!(
                "step \"{}\" targets its own flow \"{id}\"; a flow may call a capability, not itself",
                step.id
            )));
        }
        let Some(target) = registry.get(&step.target.service) else {
            return Err(Error::target(format!(
                "step \"{}\" targets unknown service \"{}\"",
                step.id, step.target.service
            )));
        };
        let Some(capability) = target
            .contract
            .capability(&CapabilityName::new(step.target.capability.clone()))
        else {
            return Err(Error::target(format!(
                "step \"{}\" targets unknown capability \"{}\" on service \"{}\"",
                step.id, step.target.capability, step.target.service
            )));
        };
        if step.cache && capability.effect != Effect::Read {
            return Err(Error::target(format!(
                "step \"{}\": cache is only allowed on read capabilities ({} is a write)",
                step.id, step.target.capability
            )));
        }
    }
    for (field, notify) in [
        ("on_complete", flow.on_complete.as_ref()),
        ("on_error", flow.on_error.as_ref()),
    ] {
        let Some(notify) = notify else {
            continue;
        };
        let Some(target) = registry.get(&notify.target.service) else {
            return Err(Error::notify(format!(
                "flow.{field} targets unknown service \"{}\"",
                notify.target.service
            )));
        };
        if target.kind != crate::kernel::registry::Kind::Plugin {
            return Err(Error::notify(format!(
                "flow.{field} targets \"{}\", which is not a plugin; a notification may only call a plugin capability",
                notify.target.service
            )));
        }
        if target
            .contract
            .capability(&CapabilityName::new(notify.target.capability.clone()))
            .is_none()
        {
            return Err(Error::notify(format!(
                "flow.{field} targets unknown capability \"{}\" on plugin \"{}\"",
                notify.target.capability, notify.target.service
            )));
        }
    }
    Ok(())
}

/// Build the contract's only capability from an entrance, if the flow has one.
pub(crate) fn entrance_capability(entry: &Entry) -> Capability {
    Capability {
        name: CapabilityName::new(entry.name.clone()),
        stream: false,
        desc: entry.desc.clone(),
        input_schema: Some(entry.input_schema.clone()),
        output_schema: None,
        effect: entry.effect,
        idempotent: entry.idempotent,
    }
}

/// Build the `Core` service for one validated flow definition.
pub(crate) fn service_for(
    id: String,
    version: String,
    desc: String,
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
