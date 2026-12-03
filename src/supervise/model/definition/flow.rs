//! The `flow` branch of a core definition (#497).
//!
//! Kept in its own file so `definition.rs` stays under the source budget and the
//! process-definition path stays readable. The loader calls `validate_flow`; the
//! daemon assembly and every reload call `resolve_flow_services` after plugins
//! are merged, which is the second validation phase.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::kernel::registry::{Registry, Service};

use super::{CoreDefinition, LoadIssue, FLOW_FORBIDDEN};

pub(super) fn validate_flow(
    definition: CoreDefinition,
    flow: Value,
    limits: &crate::platform::limits::Limits,
) -> Result<Service, String> {
    let forbidden = [
        ("protocol", definition.protocol.is_some()),
        ("lifecycle", definition.lifecycle.is_some()),
        ("restart", definition.restart.is_some()),
        ("remain_after_exit", definition.remain_after_exit.is_some()),
        ("dependencies", definition.dependencies.is_some()),
    ];
    if let Some((field, _)) = forbidden
        .into_iter()
        .find(|(_, present): &(&str, bool)| *present)
    {
        return Err(format!(
            "{}a flow definition must not declare {field}; targets derive the dependencies",
            FLOW_FORBIDDEN
        ));
    }

    #[cfg(feature = "orchestrate")]
    {
        let parsed = crate::orchestrate::parse(&flow, limits).map_err(|error| error.to_string())?;
        Ok(crate::orchestrate::check::service_for(
            definition.id,
            definition.version,
            definition.desc,
            flow,
            &parsed,
            limits,
        ))
    }
    #[cfg(not(feature = "orchestrate"))]
    {
        let _ = (definition, flow, limits);
        Err(NO_ORCHESTRATE.to_string())
    }
}

/// Kept in sync with `tools/check_features.py`. The lean build compiles this
/// message and never the `orchestrate` module, so its presence is the marker.
#[cfg(not(feature = "orchestrate"))]
const NO_ORCHESTRATE: &str =
    "flow definitions need the orchestrate build feature; this build has no orchestration";

/// Second phase for flow definitions: run after the registry is assembled
/// (`services.d` files plus plugins) and before it is handed to the supervisor.
///
/// It is a no-op in a lean build: `load_one` already rejected every `flow`
/// definition there, so no composite service can exist.
pub(super) fn resolve_flow_services(
    registry: &mut Registry,
    sources: &BTreeMap<String, Option<String>>,
    limits: &crate::platform::limits::Limits,
) -> Vec<LoadIssue> {
    #[cfg(feature = "orchestrate")]
    {
        crate::orchestrate::resolve(registry, limits)
            .into_iter()
            .map(|issue| LoadIssue {
                file: sources.get(&issue.id).cloned().flatten(),
                id: issue.id,
                reason: issue.error.to_string(),
            })
            .collect()
    }
    #[cfg(not(feature = "orchestrate"))]
    {
        let _ = (registry, sources, limits);
        Vec::new()
    }
}
