//! Pure model/check tests: no file system and no daemon.

use serde_json::{json, Value};

use crate::kernel::contract::{Capability, CapabilityName, Effect};
use crate::kernel::registry::{Carrier, Kind, Registry, Restart, Service, State};
use crate::platform::limits::test_default;

use super::*;

fn parse(flow: &Value) -> Result<Flow, Error> {
    super::parse(flow, &test_default())
}

fn code(flow: &Value) -> Code {
    parse(flow).expect_err("flow must be rejected").code
}

fn step(id: &str, target: &str) -> Value {
    json!({"id": id, "target": target})
}

fn flow(steps: Value) -> Value {
    json!({"steps": steps})
}

fn minimal() -> Value {
    flow(json!([step("ping", "svc.version")]))
}

fn limits() -> crate::platform::limits::Limits {
    test_default()
}

fn callable(id: &str, capability: &str) -> Service {
    let limits = limits();
    let contract = crate::kernel::registry::contract_for(
        id,
        "1.0.0",
        vec![Capability {
            name: CapabilityName::new(capability),
            stream: false,
            desc: "test".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
        }],
        Carrier::Slot,
        &limits,
    );
    Service {
        category: None,
        id: id.to_string(),
        kind: Kind::Core,
        version: "1.0.0".into(),
        protocol: 1,
        desc: "test".into(),
        display_name: None,
        deps: Vec::new(),
        contract,
        impl_ref: None,
        exec: None,
        lifecycle: None,
        capability_hooks: Default::default(),
        enabled: true,
        restart: Restart::Never,
        remain_after_exit: false,
        compat: None,
        state: State::Running,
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

fn plugin(id: &str, capability: &str) -> Service {
    let mut service = callable(id, capability);
    service.kind = Kind::Plugin;
    service
}

fn writer(id: &str, capability: &str) -> Service {
    let limits = limits();
    let contract = crate::kernel::registry::contract_for(
        id,
        "1.0.0",
        vec![Capability {
            name: CapabilityName::new(capability),
            stream: false,
            desc: "test".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Write,
            idempotent: false,
        }],
        Carrier::Slot,
        &limits,
    );
    let mut service = callable(id, capability);
    service.contract = contract;
    service
}

fn flow_service(id: &str, flow: Value) -> Service {
    let parsed = parse(&flow).expect("valid flow");
    super::service_for(
        id.to_string(),
        "1.0.0".into(),
        "test flow".into(),
        None,
        flow,
        &parsed,
        &limits(),
    )
}

fn registry(services: Vec<Service>) -> Registry {
    let mut registry = Registry::with_builtin(&limits());
    for service in services {
        registry.insert(service).expect("insert");
    }
    registry
}

fn flow_with_entrance(steps: Value) -> Value {
    flow_with_capability(steps, "read", true)
}

/// 入口声明可调：effect/idempotent 的跨字段校验要正反例都覆盖（#601）。
fn flow_with_capability(steps: Value, effect: &str, idempotent: bool) -> Value {
    let mut value = flow(steps);
    value["capability"] = json!({
        "name": "run", "desc": "run", "output": "x",
        "effect": effect, "idempotent": idempotent
    });
    value
}

fn chain_flow(next: &str) -> Value {
    json!({
        "steps": [{"id": "run", "target": next}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    })
}

fn streamed(stream: Value) -> Value {
    let mut value = minimal();
    value["steps"][0]["stream"] = stream;
    value
}

mod parse;
mod resolve;
mod rules;
