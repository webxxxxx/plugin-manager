//! Parsing and static validation for `flow.on_complete` / `flow.on_error` (#486).
//!
//! Both hooks share one shape: `{target, input}`. The target is a plugin
//! capability checked in the second phase (plugins are registered only then);
//! the input is the same closed mapping tree a step uses, with `/run` and any
//! existing `/steps/<id>` added to its scope.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::orchestrate::model::{Notify, Target};

use super::budget::Budget;
use super::error::Error;
use super::scope::Scope;

/// Parse one optional notification hook. `field` is the flow key, used in
/// every message.
pub(super) fn parse(
    value: Option<&Value>,
    field: &str,
    steps: &BTreeSet<String>,
    consts: &BTreeMap<String, Value>,
) -> Result<Option<Notify>, Error> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let object = value.as_object().ok_or_else(|| {
        Error::notify(format!(
            "flow.{field} must be an object with target and input"
        ))
    })?;
    for key in object.keys() {
        if key != "target" && key != "input" {
            return Err(Error::notify(format!(
                "flow.{field} has unknown field \"{key}\""
            )));
        }
    }
    let target = object
        .get("target")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::notify(format!("flow.{field} needs a string \"target\"")))?;
    let target = parse_target(target, field)?;
    let input = match object.get("input") {
        None | Some(Value::Null) => Value::Object(Default::default()),
        Some(input) => input.clone(),
    };
    let scope = Scope {
        steps,
        consts,
        reply: false,
        item: false,
        acc: false,
        chunk: false,
        run: true,
    };
    let mut budget = Budget::mapping();
    let input = super::parse_mapping(&input, &scope, &mut budget, &format!("{field}.input"))?;
    Ok(Some(Notify { target, input }))
}

fn parse_target(target: &str, field: &str) -> Result<Target, Error> {
    let Some((service, capability)) = target.split_once('.') else {
        return Err(Error::notify(format!(
            "flow.{field} target \"{target}\" must be \"<plugin-id>.<capability>\""
        )));
    };
    if !crate::kernel::registry::valid_id(service) || capability.is_empty() {
        return Err(Error::notify(format!(
            "flow.{field} target \"{target}\" must be a valid service id and a non-empty capability"
        )));
    }
    Ok(Target {
        service: service.to_string(),
        capability: capability.to_string(),
    })
}
