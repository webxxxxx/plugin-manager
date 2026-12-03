//! Parsing and validation for the "flow.triggers" array (#499).
//!
//! Kept out of "check/mod.rs" so the flow parser stays readable. Every error is
//! a "flow.trigger": an unknown kind or field, a duplicate or invalid id, an
//! interval outside 1..=604800, a malformed cron expression/time zone, or an
//! expression that can never fire inside the eight-year bound.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::orchestrate::model::cron;
use crate::orchestrate::model::{FlowTrigger, TriggerSpec};

use super::budget::{MAX_INTERVAL_SECS, MAX_TRIGGERS};
use super::error::Error;

const INTERVAL_FIELDS: [&str; 3] = ["id", "kind", "every_secs"];
const CRON_FIELDS: [&str; 4] = ["id", "kind", "expr", "tz"];

pub(super) fn parse(value: Option<&Value>) -> Result<Vec<FlowTrigger>, Error> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Vec::new());
    };
    let array = value
        .as_array()
        .ok_or_else(|| Error::trigger("flow.triggers must be an array"))?;
    if array.len() > MAX_TRIGGERS {
        return Err(Error::limit(format!(
            "flow.triggers has {} triggers; the limit is {MAX_TRIGGERS}",
            array.len()
        )));
    }
    let mut triggers = Vec::with_capacity(array.len());
    let mut seen = BTreeSet::new();
    for (index, item) in array.iter().enumerate() {
        let trigger = parse_one(item, index)?;
        if !seen.insert(trigger.id.clone()) {
            return Err(Error::trigger(format!(
                "trigger id \"{}\" is not unique in this flow",
                trigger.id
            )));
        }
        triggers.push(trigger);
    }
    Ok(triggers)
}

fn parse_one(value: &Value, index: usize) -> Result<FlowTrigger, Error> {
    let object = value
        .as_object()
        .ok_or_else(|| Error::trigger(format!("flow.triggers[{index}] must be an object")))?;
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::trigger(format!("flow.triggers[{index}] needs a string \"id\"")))?;
    if !crate::kernel::registry::valid_id(id) {
        return Err(Error::trigger(format!(
            "trigger id \"{id}\" is invalid; expected [a-z0-9][a-z0-9_-]{{0,63}}"
        )));
    }
    let kind = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::trigger(format!("trigger \"{id}\" needs a string \"kind\"")))?;
    let spec = match kind {
        "interval" => {
            check_fields(id, object, kind, &INTERVAL_FIELDS)?;
            TriggerSpec::Interval {
                every_secs: parse_interval(id, object.get("every_secs"))?,
            }
        }
        "cron" => {
            check_fields(id, object, kind, &CRON_FIELDS)?;
            TriggerSpec::Cron(parse_cron(id, object)?)
        }
        other => {
            return Err(Error::trigger(format!(
                "trigger \"{id}\" has unknown kind \"{other}\"; expected interval or cron"
            )))
        }
    };
    Ok(FlowTrigger {
        id: id.to_string(),
        spec,
    })
}

/// Reject keys the selected kind does not own, so a typo is a load error and
/// not a silently ignored field.
fn check_fields(
    id: &str,
    object: &Map<String, Value>,
    kind: &str,
    allowed: &[&str],
) -> Result<(), Error> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(Error::trigger(format!(
                "trigger \"{id}\" has unknown field \"{key}\" for kind \"{kind}\""
            )));
        }
    }
    Ok(())
}

fn parse_cron(id: &str, object: &Map<String, Value>) -> Result<cron::Cron, Error> {
    let expr = object
        .get("expr")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::trigger(format!("trigger \"{id}\" needs a string \"expr\"")))?;
    let tz =
        match object.get("tz") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_str().ok_or_else(|| {
                Error::trigger(format!("trigger \"{id}\": \"tz\" must be a string"))
            })?),
        };
    let parsed = cron::parse(expr, tz)
        .map_err(|detail| Error::trigger(format!("trigger \"{id}\": {detail}")))?;
    if parsed.next_after(0).is_none() {
        return Err(Error::trigger(format!(
            "trigger \"{id}\": cron expression can never fire within eight years"
        )));
    }
    Ok(parsed)
}

fn parse_interval(id: &str, value: Option<&Value>) -> Result<u64, Error> {
    let value =
        value.ok_or_else(|| Error::trigger(format!("trigger \"{id}\" needs \"every_secs\"")))?;
    let secs = value.as_u64().ok_or_else(|| {
        Error::trigger(format!(
            "trigger \"{id}\": \"every_secs\" must be a positive integer"
        ))
    })?;
    if !(1..=MAX_INTERVAL_SECS).contains(&secs) {
        return Err(Error::trigger(format!(
            "trigger \"{id}\": \"every_secs\" must be between 1 and {MAX_INTERVAL_SECS}, got {secs}"
        )));
    }
    Ok(secs)
}
