//! The bridge between the flow engine and the supervisor (#498).
//!
//! The engine (orchestrate domain) must not import `supervise`: the loader
//! already calls into orchestrate, and a second edge would make the module graph
//! cyclic. This adapter lives in `daemon` (compose) and is the only place a step
//! call reaches `invoke::call`.
//!
//! The flow lifecycle (arm, start/stop, manual trigger, reconcile) lives in
//! `supervise::ops::flow` (#499); this file only carries step calls.

use std::time::Duration;

use serde_json::Value;

use crate::kernel::contract::{
    CancelToken, CapabilityName, EventSink, Invocation, Reply, ReplySink,
};
use crate::kernel::failure::{Class, Failure, Retry};
use crate::kernel::registry::COMPOSITE_TAG;
use crate::orchestrate::ops::calls::{CallError, StepCalls, TargetFacts};
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::invoke::{self, Outcome};

pub(super) struct HostCalls<'a> {
    pub host: &'a mut Supervisor,
    pub paths: &'a crate::platform::paths::Paths,
}

impl StepCalls for HostCalls<'_> {
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts> {
        let service = self.host.registry.get(service)?;
        let capability = service
            .contract
            .capability(&CapabilityName::new(capability))?;
        Some(TargetFacts {
            effect: capability.effect,
            idempotent: capability.idempotent,
            default_timeout: service.contract.limits.default_timeout,
        })
    }

    fn version(&self, service: &str) -> Option<String> {
        self.host
            .registry
            .get(service)
            .map(|service| service.contract.version.clone())
    }

    fn binding(&self, service: &str) -> Option<Value> {
        self.host
            .registry
            .get(service)
            .and_then(|service| service.impl_ref.as_ref())
            .filter(|reference| reference.tag == COMPOSITE_TAG)
            .map(|reference| reference.binding.clone())
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke(
        &mut self,
        flow: &str,
        service: &str,
        capability: &str,
        arguments: Value,
        timeout: Duration,
        events: Option<EventSink>,
        parent: Option<crate::kernel::contract::ParentRef>,
        done: ReplySink,
    ) -> Result<CancelToken, CallError> {
        let mut arguments = arguments;
        if let Err(error) = crate::platform::storage::resolve_args(self.paths, &mut arguments) {
            return Err(CallError::Failure(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("cannot resolve step argument: {error}"),
            )));
        }
        let Some(target) = self.host.registry.get(service).cloned() else {
            return Err(CallError::Failure(Failure::new(
                Class::NotRunning,
                Retry::After(Duration::from_secs(1)),
                format!("target service \"{service}\" is gone"),
            )));
        };
        let mut invocation = Invocation::new(capability, arguments, timeout)
            .with_caller(crate::kernel::contract::Caller::Flow(flow.to_string()));
        if let Some(parent) = parent {
            invocation = invocation.with_parent(parent);
        }
        let token = invocation.cancel.clone();
        // A slot is a plugin: its reply is an MCP tools/call result, not the
        // capability value. Launchers (builtin svc, composite entrance) already
        // reply with a value, so they are left alone.
        let done: ReplySink = if target.impl_ref.is_none() {
            let inner = done;
            Box::new(move |outcome| {
                inner(match outcome {
                    Ok(Reply::Value(value)) => step_value(value).map(Reply::Value),
                    Err(failure) => Err(failure),
                })
            })
        } else {
            done
        };
        match invoke::call(self.host, &target, invocation, None, events, done) {
            Outcome::Started => Ok(token),
            Outcome::NoRuntime => Err(CallError::Failure(Failure::new(
                Class::NotRunning,
                Retry::After(Duration::from_secs(1)),
                format!("service \"{service}\" has no runtime"),
            ))),
            Outcome::BuiltinFailed(failure) | Outcome::SlotFailed(failure) => {
                Err(CallError::Failure(failure))
            }
            Outcome::Rejected(rejection) => Err(CallError::Rejected(rejection)),
        }
    }
}

/// Project a slot reply, which is an MCP tools/call result, to the capability
/// value. Only slots take this path: a launcher already answers with a value.
fn step_value(value: Value) -> Result<Value, Failure> {
    if let Some(detail) = tool_error(&value) {
        return Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            detail,
        ));
    }
    Ok(tool_payload(&value).unwrap_or(value))
}

/// The text of an isError result, if the plugin reported a failure.
fn tool_error(result: &Value) -> Option<String> {
    if result.get("isError").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    Some(if text.is_empty() {
        "the plugin reported an error".into()
    } else {
        text
    })
}

/// The value a tools/call result carries. structuredContent wins (a
/// materialized blob reference lands there); one text block is read as JSON
/// when it parses and as a string otherwise; several blocks stay together as
/// {"content":[...]}; an empty result is null. A non-tool value returns None.
fn tool_payload(result: &Value) -> Option<Value> {
    if let Some(structured) = result
        .get("structuredContent")
        .filter(|value| !value.is_null())
    {
        return Some(structured.clone());
    }
    let blocks = result.get("content")?.as_array()?;
    match blocks.as_slice() {
        [] => Some(Value::Null),
        [block] if block.get("type").and_then(Value::as_str) == Some("text") => {
            let text = block.get("text").and_then(Value::as_str)?;
            Some(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string())))
        }
        _ => Some(serde_json::json!({ "content": blocks })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_text_block_carrying_json_becomes_the_value() {
        let result =
            json!({"content":[{"type":"text","text":"{\"items\":[1,2]}"}],"isError":false});
        assert_eq!(step_value(result).expect("value"), json!({"items":[1,2]}));
    }

    #[test]
    fn a_text_block_that_is_not_json_stays_a_string() {
        let result = json!({"content":[{"type":"text","text":"pong"}],"isError":false});
        assert_eq!(step_value(result).expect("value"), json!("pong"));
    }

    #[test]
    fn structured_content_wins_over_the_text_block() {
        let result = json!({
            "content": [{"type":"text","text":"{\"ignored\":true}"}],
            "structuredContent": {"items":[3]},
            "isError": false
        });
        assert_eq!(step_value(result).expect("value"), json!({"items":[3]}));
    }

    #[test]
    fn a_materialized_blob_is_the_blob_reference() {
        let result = json!({
            "content": [
                {"type":"text","text":"blob b1"},
                {"type":"resource_link","uri":"svcd://blob/b1"}
            ],
            "structuredContent": {"$blob":"b1","size":4},
            "isError": false
        });
        assert_eq!(
            step_value(result).expect("value"),
            json!({"$blob":"b1","size":4})
        );
    }

    #[test]
    fn several_content_blocks_stay_one_content_array() {
        let result = json!({
            "content": [{"type":"text","text":"a"},{"type":"text","text":"b"}],
            "isError": false
        });
        assert_eq!(
            step_value(result).expect("value"),
            json!({"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]})
        );
    }

    #[test]
    fn an_empty_result_is_null() {
        assert_eq!(
            step_value(json!({"content":[],"isError":false})).expect("value"),
            Value::Null
        );
    }

    #[test]
    fn an_error_result_is_a_step_failure() {
        let failure = step_value(json!({
            "content": [{"type":"text","text":"disk full"}],
            "isError": true
        }))
        .expect_err("failure");
        assert_eq!(failure.class, Class::ImplementationError);
        assert_eq!(failure.retry, Retry::Never);
        assert!(failure.detail.contains("disk full"), "{}", failure.detail);
    }

    #[test]
    fn a_plain_value_passes_through() {
        assert_eq!(
            step_value(json!({"version":"0.1"})).expect("value"),
            json!({"version":"0.1"})
        );
    }
}
