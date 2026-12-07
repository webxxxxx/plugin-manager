//! 定义解析：把一份 flow 值解析成校验过的 `Flow`。

use super::*;
use crate::orchestrate::model::RecoveryPolicy;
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
    let recovery = parse_recovery(object.get("recovery"))?;
    let retention = parse_retention(object.get("retention"))?;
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
    // 入口的失败仍然是 run 的失败：它是答案的来源，若被 `continue` 容忍，调用方
    // 会拿到 null 而不自知（#587/#601）。`on_error` 是唯一的失败开关，入口不能关掉它。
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
        recovery,
        retention,
    })
}

/// flow.recovery（#692）：未知 in-flight step 的分流策略，默认 pause。
pub(crate) fn parse_recovery(value: Option<&Value>) -> Result<RecoveryPolicy, Error> {
    match value {
        None | Some(Value::Null) => Ok(RecoveryPolicy::Pause),
        Some(Value::String(text)) => RecoveryPolicy::parse(text)
            .ok_or_else(|| Error::schema("flow.recovery must be auto | pause | fail")),
        Some(_) => Err(Error::schema(
            "flow.recovery must be a string: auto | pause | fail",
        )),
    }
}

pub(crate) fn parse_consts(value: Option<&Value>) -> Result<BTreeMap<String, Value>, Error> {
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

pub(crate) fn parse_checkpoint(value: Option<&Value>) -> Result<Option<bool>, Error> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(Error::schema("flow.checkpoint must be a boolean")),
    }
}

pub(crate) fn parse_limits(value: Option<&Value>) -> Result<Limits, Error> {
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
pub(crate) fn bound(value: Option<&Value>, field: &str, max: u32) -> Result<Option<u32>, Error> {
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

pub(crate) fn parse_steps(value: Option<&Value>) -> Result<Vec<RawStep>, Error> {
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

pub(crate) fn parse_raw_step(value: &Value) -> Result<RawStep, Error> {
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

    let target = match object.get("target") {
        None | Some(Value::Null) => None,
        Some(value) => {
            let Some(text) = value.as_str() else {
                return Err(Error::target(format!(
                    "step \"{id}\": target must be a string"
                )));
            };
            Some(parse_target(text)?)
        }
    };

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
    let loop_items = parse_loop_items(
        object.get("loop_items"),
        &format!("step \"{id}\": loop_items"),
    )?;
    let step_output = parse_step_output(
        object.get("step_output"),
        &format!("step \"{id}\": step_output"),
    )?;
    if loop_items.is_some() && loop_.is_none() {
        return Err(Error::schema(format!(
            "step \"{id}\": loop_items needs a loop; it only applies at a loop boundary"
        )));
    }
    // 值节点（#601）：没有 target 就没有调用，调用才有的字段一律没有定义。
    if target.is_none() {
        for key in [
            "input",
            "timeout",
            "stream",
            "retry",
            "gate",
            "repeat",
            "loop",
            "cache",
            "loop_items",
        ] {
            if object.get(key).is_some_and(|value| !value.is_null()) {
                return Err(Error::schema(format!(
                    "step \"{id}\" has no target, so \"{key}\" has no meaning; \
                     a value node only evaluates its output"
                )));
            }
        }
        if output.is_none() {
            return Err(Error::schema(format!(
                "step \"{id}\" has no target and no output; \
                 a value node must declare the value it evaluates"
            )));
        }
    }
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
        loop_items,
        step_output,
    })
}

/// `repeat`（#592）：`max` 1..=1000、`until` 必填、`interval_ms` 0..=60000。
pub(crate) fn parse_repeat(value: &Value, id: &str) -> Result<RawRepeat, Error> {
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
pub(crate) fn parse_step_retry(value: &Value, id: &str) -> Result<RetryPolicy, Error> {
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

pub(crate) fn parse_raw_stream(value: &Value, id: &str) -> Result<RawStream, Error> {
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

pub(crate) fn parse_raw_fold(value: &Value, id: &str) -> Result<RawFold, Error> {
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

pub(crate) fn parse_step(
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
                // 值节点没有 reply（#601）：`/reply` 在这里是加载错误，
                // 而不是运行期才暴露的 missing path。
                reply: raw.target.is_some(),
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
        loop_items: raw.loop_items,
        step_output: raw.step_output,
    })
}
