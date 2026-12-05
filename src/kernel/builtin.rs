//! Builtin service definitions (#519).
//!
//! Inherent impls live outside registry so the registry file stays inside the
//! source budget; the contract and the service literal are still the same ones
//! the registry's own tests exercise.

use serde_json::{json, Value};

use super::contract::{Capability as KernelCapability, CapabilityName, Effect, ImplRef};
use super::registry::{contract_for, Carrier, Kind, Restart, Service, State, RESERVED_ID};
use crate::platform::limits::Limits;

impl Service {
    /// The in-process core service. It is always running and never enters the
    /// supervisor state machine. It is launcher-backed, so its contract uses the
    /// launcher failure set and default obligations: there is no supervised
    /// process to drive hooks or probes.
    pub fn builtin_svc(limits: &Limits) -> Service {
        let caps = vec![
            KernelCapability {
                name: CapabilityName::new("version"),
                stream: false,
                desc: "svcd version".into(),
                input_schema: Some(json!({"type": "object", "properties": {}})),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {"version": {"type": "string"}},
                    "required": ["version"]
                })),
                effect: Effect::Read,
                idempotent: true,
            },
            KernelCapability {
                name: CapabilityName::new("health"),
                stream: false,
                desc: "svcd health".into(),
                input_schema: Some(json!({"type": "object", "properties": {}})),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {"state": {"type": "string"}},
                    "required": ["state"]
                })),
                effect: Effect::Read,
                idempotent: true,
            },
        ];
        builtin_service(
            RESERVED_ID,
            "core service management",
            json!({}),
            caps,
            limits,
        )
    }

    /// The in-process url service (#520). The capability surface is always
    /// declared, but the whole HTTP/TLS client lives behind the `flow` feature,
    /// so a lean build answers `missing_dependency` instead of hiding the
    /// service.
    pub fn builtin_url(limits: &Limits) -> Service {
        let caps = vec![
            KernelCapability {
                name: CapabilityName::new("get"),
                stream: false,
                desc: "HTTPS GET".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {"url": {"type": "string"}, "timeout_ms": {"type": "integer"}},
                    "required": ["url"]
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "status": {"type": "integer"},
                        "url": {"type": "string"},
                        "body": {"type": "string"},
                        "bytes": {"type": "integer"},
                        "truncated": {"type": "boolean"}
                    },
                    "required": ["status", "url", "body", "bytes", "truncated"]
                })),
                effect: Effect::Read,
                idempotent: true,
            },
            KernelCapability {
                name: CapabilityName::new("head"),
                stream: false,
                desc: "HTTPS HEAD".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {"url": {"type": "string"}, "timeout_ms": {"type": "integer"}},
                    "required": ["url"]
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "status": {"type": "integer"},
                        "url": {"type": "string"},
                        "body": {"type": "string"},
                        "bytes": {"type": "integer"},
                        "truncated": {"type": "boolean"}
                    },
                    "required": ["status", "url", "body", "bytes", "truncated"]
                })),
                effect: Effect::Read,
                idempotent: true,
            },
            KernelCapability {
                name: CapabilityName::new("post"),
                stream: false,
                desc: "HTTPS POST".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "url": {"type": "string"},
                        "body": {"type": "string"},
                        "content_type": {"type": "string"},
                        "timeout_ms": {"type": "integer"}
                    },
                    "required": ["url"]
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "status": {"type": "integer"},
                        "url": {"type": "string"},
                        "body": {"type": "string"},
                        "bytes": {"type": "integer"},
                        "truncated": {"type": "boolean"}
                    },
                    "required": ["status", "url", "body", "bytes", "truncated"]
                })),
                effect: Effect::Write,
                idempotent: false,
            },
            KernelCapability {
                name: CapabilityName::new("put"),
                stream: false,
                desc: "HTTPS PUT".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "url": {"type": "string"},
                        "body": {"type": "string"},
                        "content_type": {"type": "string"},
                        "timeout_ms": {"type": "integer"}
                    },
                    "required": ["url"]
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "status": {"type": "integer"},
                        "url": {"type": "string"},
                        "body": {"type": "string"},
                        "bytes": {"type": "integer"},
                        "truncated": {"type": "boolean"}
                    },
                    "required": ["status", "url", "body", "bytes", "truncated"]
                })),
                effect: Effect::Write,
                idempotent: false,
            },
            KernelCapability {
                name: CapabilityName::new("sse"),
                stream: true,
                desc: "HTTPS Server-Sent Events subscription".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "url": {"type": "string"},
                        "timeout_ms": {"type": "integer"},
                        "max_events": {"type": "integer"},
                        "max_bytes": {"type": "integer"},
                        "last_event_id": {"type": "string"},
                        "reconnect": {"type": "integer"},
                        "retry_ms": {"type": "integer"}
                    },
                    "required": ["url"]
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "events": {"type": "integer"},
                        "bytes": {"type": "integer"},
                        "reconnects": {"type": "integer"},
                        "last_event_id": {"type": ["string", "null"]},
                        "closed": {"type": "string"}
                    },
                    "required": ["events", "bytes", "reconnects", "closed"]
                })),
                effect: Effect::Read,
                idempotent: true,
            },
            KernelCapability {
                name: CapabilityName::new("ws"),
                stream: true,
                desc: "WebSocket session (send text, stream inbound text)".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "url": {"type": "string"},
                        "send": {"type": "array", "items": {"type": "string"}},
                        "timeout_ms": {"type": "integer"},
                        "max_messages": {"type": "integer"},
                        "max_bytes": {"type": "integer"},
                        "idle_timeout_ms": {"type": "integer"}
                    },
                    "required": ["url"]
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "messages": {"type": "integer"},
                        "bytes": {"type": "integer"},
                        "sent": {"type": "integer"},
                        "closed": {"type": "string"},
                        "close_code": {"type": ["integer", "null"]}
                    },
                    "required": ["messages", "bytes", "sent", "closed"]
                })),
                effect: Effect::Write,
                idempotent: false,
            },
        ];
        builtin_service("url", "builtin url capabilities", json!({}), caps, limits)
    }

    /// The in-process script service (#522). The allowed roots (caller data
    /// directory, `<data>/temp` and configured extras) and the working directory
    /// are bound by the supervisor at reload.
    pub fn builtin_script(limits: &Limits) -> Service {
        let caps = vec![KernelCapability {
            name: CapabilityName::new("run"),
            stream: false,
            desc: "Run an allowlisted program without a shell".into(),
            input_schema: Some(json!({
                "type": "object",
                "properties": {
                    "program": {"type": "string"},
                    "args": {"type": "array", "items": {"type": "string"}},
                    "timeout_ms": {"type": "integer"}
                },
                "required": ["program"]
            })),
            output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "code": {"type": "integer"},
                        "stdout": {"type": "string"},
                        "stderr": {"type": "string"},
                        "truncated": {"type": "boolean"}
                    },
                    "required": ["code", "stdout", "stderr", "truncated"]
                })),
            effect: Effect::Write,
            idempotent: false,
        }];
        builtin_service(
            "script",
            "builtin script capabilities",
            json!({"allow": [], "root": null}),
            caps,
            limits,
        )
    }

    /// The in-process file service (#519). The supervisor binds `<data>/temp`
    /// plus the configured extras; the caller's data directory is added per call.
    pub fn builtin_file(limits: &Limits) -> Service {
        let caps = vec![
            KernelCapability {
                name: CapabilityName::new("list"),
                stream: false,
                desc: "List a directory under a configured file root".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}}
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "entries": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "name": {"type": "string"},
                                    "kind": {"type": "string"},
                                    "size": {"type": "integer"}
                                },
                                "required": ["name", "kind", "size"]
                            }
                        }
                    },
                    "required": ["path", "entries"]
                })),
                effect: Effect::Read,
                idempotent: true,
            },
            KernelCapability {
                name: CapabilityName::new("read"),
                stream: false,
                desc: "Read a UTF-8 file under a configured file root".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}},
                    "required": ["path"]
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "text": {"type": "string"},
                        "bytes": {"type": "integer"}
                    },
                    "required": ["path", "text", "bytes"]
                })),
                effect: Effect::Read,
                idempotent: true,
            },
            KernelCapability {
                name: CapabilityName::new("write"),
                stream: false,
                desc: "Write a UTF-8 file under a configured file root".into(),
                input_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "text": {"type": "string"}
                    },
                    "required": ["path", "text"]
                })),
                output_schema: Some(json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "bytes": {"type": "integer"}
                    },
                    "required": ["path", "bytes"]
                })),
                effect: Effect::Write,
                idempotent: false,
            },
        ];
        builtin_service(
            "file",
            "builtin file capabilities",
            json!({"roots": []}),
            caps,
            limits,
        )
    }
}

fn builtin_service(
    id: &str,
    desc: &str,
    binding: Value,
    caps: Vec<KernelCapability>,
    limits: &Limits,
) -> Service {
    Service {
        id: id.into(),
        kind: Kind::Core,
        version: env!("CARGO_PKG_VERSION").into(),
        protocol: 1,
        desc: desc.into(),
        display_name: None,
        deps: Vec::new(),
        contract: contract_for(
            id,
            env!("CARGO_PKG_VERSION"),
            caps,
            Carrier::Launcher,
            limits,
        ),
        impl_ref: Some(ImplRef {
            tag: "builtin".into(),
            binding,
        }),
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
