//! 内置服务定义（#519）。
//!
//! 一个内置能力只有**一处声明**：`capability(...)` 把那两套 schema 和其余事实
//! （名字、描述、effect、幂等、是否投递事件）一起定义。新增能力 = 在这个服务
//! 的能力表里加一条 `capability(...)`，没有第二份名单、没有映射要同步，所以不会
//! 出现「schema 声明了但实现没接」「实现了但 schema 忘了」这类漂移（#613）。
//!
//! schema 用 `json!` 直接写在声明旁边，而不是散到别处的数据文件：它是契约的一部分，
//! 跟 effect/幂等一起读才完整；编辑器通过 `flow.targets` 拿到的就是这两套 schema。

use serde_json::{json, Value};

use super::contract::{Capability as KernelCapability, CapabilityName, Effect, ImplRef};
use super::registry::{contract_for, Carrier, Kind, Restart, Service, State, RESERVED_ID};
use crate::platform::limits::Limits;

impl Service {
    /// 进程内的 core 服务。它永远 running，不进 supervisor 状态机；由 launcher
    /// 承载，所以契约用 launcher 的失败集与默认义务。
    pub fn builtin_svc(limits: &Limits) -> Service {
        let caps = vec![
            capability(
                "svc.version",
                "svcd version",
                Effect::Read,
                true,
                false,
                json!({"type": "object", "properties": {}}),
                json!({"type": "object", "properties": {"version": {"type": "string"}}, "required": ["version"]}),
            ),
            capability(
                "svc.health",
                "svcd health",
                Effect::Read,
                true,
                false,
                json!({"type": "object", "properties": {}}),
                json!({"type": "object", "properties": {"state": {"type": "string"}}, "required": ["state"]}),
            ),
        ];
        builtin_service(
            RESERVED_ID,
            "core service management",
            json!({}),
            caps,
            limits,
        )
    }

    /// 进程内的 url 服务（#520）。能力面永远声明，但整个 HTTP/TLS 客户端在 `flow`
    /// feature 后面，所以精简构建回答 `missing_dependency`，不隐藏服务。
    pub fn builtin_url(limits: &Limits) -> Service {
        let caps = vec![
            capability(
                "url.get",
                "HTTPS GET",
                Effect::Read,
                true,
                false,
                json!({"type": "object", "properties": {"url": {"type": "string"}, "timeout_ms": {"type": "integer"}, "max_bytes": {"type": "integer"}}, "required": ["url"]}),
                http_reply(),
            ),
            capability(
                "url.head",
                "HTTPS HEAD",
                Effect::Read,
                true,
                false,
                json!({"type": "object", "properties": {"url": {"type": "string"}, "timeout_ms": {"type": "integer"}, "max_bytes": {"type": "integer"}}, "required": ["url"]}),
                http_reply(),
            ),
            capability(
                "url.post",
                "HTTPS POST",
                Effect::Write,
                false,
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "url": {"type": "string"},
                        "body": {"type": "string"},
                        "body_blob": {
                            "type": "object",
                            "properties": {
                                "$blob": {"type": "string"},
                                "path": {"type": "string"},
                                "size": {"type": "integer"}
                            },
                            "required": ["$blob"]
                        },
                        "multipart": {
                            "type": "object",
                            "properties": {
                                "fields": {"type": "object", "additionalProperties": {"type": "string"}},
                                "files": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "field": {"type": "string"},
                                            "filename": {"type": "string"},
                                            "content_type": {"type": "string"},
                                            "blob": {
                                                "type": "object",
                                                "properties": {"$blob": {"type": "string"}},
                                                "required": ["$blob"]
                                            }
                                        },
                                        "required": ["field", "blob"]
                                    }
                                }
                            },
                            "required": ["files"]
                        },
                        "content_type": {"type": "string"},
                        "timeout_ms": {"type": "integer"},
                        "max_bytes": {"type": "integer"}
                    },
                    "required": ["url"]
                }),
                http_reply(),
            ),
            capability(
                "url.put",
                "HTTPS PUT",
                Effect::Write,
                false,
                false,
                json!({
                    "type": "object",
                    "properties": {
                        "url": {"type": "string"},
                        "body": {"type": "string"},
                        "body_blob": {
                            "type": "object",
                            "properties": {
                                "$blob": {"type": "string"},
                                "path": {"type": "string"},
                                "size": {"type": "integer"}
                            },
                            "required": ["$blob"]
                        },
                        "multipart": {
                            "type": "object",
                            "properties": {
                                "fields": {"type": "object", "additionalProperties": {"type": "string"}},
                                "files": {
                                    "type": "array",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "field": {"type": "string"},
                                            "filename": {"type": "string"},
                                            "content_type": {"type": "string"},
                                            "blob": {
                                                "type": "object",
                                                "properties": {"$blob": {"type": "string"}},
                                                "required": ["$blob"]
                                            }
                                        },
                                        "required": ["field", "blob"]
                                    }
                                }
                            },
                            "required": ["files"]
                        },
                        "content_type": {"type": "string"},
                        "timeout_ms": {"type": "integer"},
                        "max_bytes": {"type": "integer"}
                    },
                    "required": ["url"]
                }),
                http_reply(),
            ),
            capability(
                "url.sse",
                "HTTPS Server-Sent Events subscription",
                Effect::Read,
                true,
                true,
                json!({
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
                }),
                json!({
                    "type": "object",
                    "properties": {
                        "events": {"type": "integer"},
                        "bytes": {"type": "integer"},
                        "reconnects": {"type": "integer"},
                        "last_event_id": {"type": ["string", "null"]},
                        "closed": {"type": "string"}
                    },
                    "required": ["events", "bytes", "reconnects", "closed"]
                }),
            ),
            capability(
                "url.ws",
                "WebSocket session (send text, stream inbound text)",
                Effect::Write,
                false,
                true,
                json!({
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
                }),
                json!({
                    "type": "object",
                    "properties": {
                        "messages": {"type": "integer"},
                        "bytes": {"type": "integer"},
                        "sent": {"type": "integer"},
                        "closed": {"type": "string"},
                        "close_code": {"type": ["integer", "null"]}
                    },
                    "required": ["messages", "bytes", "sent", "closed"]
                }),
            ),
        ];
        builtin_service("url", "builtin url capabilities", json!({}), caps, limits)
    }

    /// 进程内的 script 服务（#522）。允许的根目录（调用方数据目录、`<data>/temp`
    /// 与配置的 extras）和工作目录由 supervisor 在 reload 时绑定。
    pub fn builtin_script(limits: &Limits) -> Service {
        let caps = vec![capability(
            "script.run",
            "Run an allowlisted program without a shell",
            Effect::Write,
            false,
            false,
            json!({
                "type": "object",
                "properties": {
                    "program": {"type": "string"},
                    "args": {"type": "array", "items": {"type": "string"}},
                    "timeout_ms": {"type": "integer"}
                },
                "required": ["program"]
            }),
            json!({
                "type": "object",
                "properties": {
                    "code": {"type": "integer"},
                    "stdout": {"type": "string"},
                    "stderr": {"type": "string"},
                    "truncated": {"type": "boolean"}
                },
                "required": ["code", "stdout", "stderr", "truncated"]
            }),
        )];
        builtin_service(
            "script",
            "builtin script capabilities",
            json!({"allow": [], "root": null}),
            caps,
            limits,
        )
    }

    /// 进程内的 file 服务（#519）。supervisor 绑定 `<data>/temp` 加配置的 extras；
    /// 调用方的数据目录按调用加入。
    pub fn builtin_file(limits: &Limits) -> Service {
        let caps = vec![
            capability(
                "file.list",
                "List a directory under a configured file root",
                Effect::Read,
                true,
                false,
                json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
                json!({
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
                }),
            ),
            capability(
                "file.read",
                "Read a UTF-8 file under a configured file root",
                Effect::Read,
                true,
                false,
                json!({"type": "object", "properties": {"path": {"type": "string"}}, "required": ["path"]}),
                json!({
                    "type": "object",
                    "properties": {
                        "path": {"type": "string"},
                        "text": {"type": "string"},
                        "bytes": {"type": "integer"}
                    },
                    "required": ["path", "text", "bytes"]
                }),
            ),
            capability(
                "file.write",
                "Write a UTF-8 file under a configured file root",
                Effect::Write,
                false,
                false,
                json!({"type": "object", "properties": {"path": {"type": "string"}, "text": {"type": "string"}}, "required": ["path", "text"]}),
                json!({
                    "type": "object",
                    "properties": {"path": {"type": "string"}, "bytes": {"type": "integer"}},
                    "required": ["path", "bytes"]
                }),
            ),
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

/// 一个内置能力的完整声明：两套 schema 与其余事实写在同一个调用里。
///
/// 参数顺序故意与 `flow.targets` 的行一致（名字、描述、effect、幂等、事件，
/// 然后入参与输出），读一处就知道这个能力对外是什么样。
fn capability(
    qualified: &str,
    desc: &str,
    effect: Effect,
    idempotent: bool,
    stream: bool,
    input_schema: Value,
    output_schema: Value,
) -> KernelCapability {
    // 声明写成 `service.capability` 便于阅读，契约里 name 只是能力名。
    let (service, name) = qualified
        .split_once('.')
        .unwrap_or_else(|| panic!("builtin capability {qualified} must be service.capability"));
    debug_assert!(
        !service.is_empty(),
        "a builtin capability belongs to a service"
    );
    KernelCapability {
        name: CapabilityName::new(name),
        stream,
        desc: desc.into(),
        input_schema: Some(input_schema),
        output_schema: Some(output_schema),
        effect,
        idempotent,
    }
}

/// HTTP 四个能力的回复是同一个形状（`url::result`）。
fn http_reply() -> Value {
    json!({
        "type": "object",
        "properties": {
            "status": {"type": "integer"},
            "url": {"type": "string"},
            "body": {"type": "string"},
            "bytes": {"type": "integer"},
            "truncated": {"type": "boolean"},
            "content_type": {"type": "string"},
            "blob": {
                "type": "object",
                "properties": {
                    "$blob": {"type": "string"},
                    "size": {"type": "integer"}
                },
                "required": ["$blob", "size"]
            }
        },
        "required": ["status", "url", "body", "bytes", "truncated"]
    })
}

fn builtin_service(
    id: &str,
    desc: &str,
    binding: Value,
    caps: Vec<KernelCapability>,
    limits: &Limits,
) -> Service {
    Service {
        category: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::limits::test_default;

    fn capability_of<'a>(surface: &'a [KernelCapability], name: &str) -> &'a KernelCapability {
        surface
            .iter()
            .find(|capability| capability.name.as_str() == name)
            .unwrap_or_else(|| panic!("no capability {name}"))
    }

    /// 一个能力只有一处声明；这里锁住一份具体形状，搬动或重排参数时手滑改掉
    /// required / 可空写法会红。
    #[test]
    fn a_builtin_capability_keeps_its_documented_shape() {
        let file = Service::builtin_file(&test_default());
        let file_surface = file.contract.surface();
        let read = capability_of(file_surface, "read");
        assert_eq!(
            read.input_schema,
            Some(json!({
                "type": "object",
                "properties": {"path": {"type": "string"}},
                "required": ["path"]
            }))
        );
        assert_eq!(
            read.output_schema,
            Some(json!({
                "type": "object",
                "properties": {
                    "path": {"type": "string"},
                    "text": {"type": "string"},
                    "bytes": {"type": "integer"}
                },
                "required": ["path", "text", "bytes"]
            }))
        );

        let url = Service::builtin_url(&test_default());
        let url_surface = url.contract.surface();
        let sse = capability_of(url_surface, "sse");
        assert_eq!(
            sse.output_schema.as_ref().unwrap()["properties"]["last_event_id"],
            json!({"type": ["string", "null"]}),
            "可空字段写成 type 数组才是对的"
        );
        assert!(sse.stream);
        let get = capability_of(url_surface, "get");
        assert!(!get.stream);
    }

    /// 每个服务声明的能力都带两套对象 schema：编辑器只靠 schema 装配节点（#607）。
    #[test]
    fn every_declared_capability_carries_both_schemas() {
        for service in [
            Service::builtin_svc(&test_default()),
            Service::builtin_url(&test_default()),
            Service::builtin_script(&test_default()),
            Service::builtin_file(&test_default()),
        ] {
            for capability in service.contract.surface() {
                let name = capability.name.as_str();
                for (label, schema) in [
                    ("input", &capability.input_schema),
                    ("output", &capability.output_schema),
                ] {
                    let schema = schema
                        .as_ref()
                        .unwrap_or_else(|| panic!("{} {name} 没有 {label} schema", service.id));
                    assert_eq!(
                        schema["type"], "object",
                        "{} {name} 的 {label} schema 不是对象",
                        service.id
                    );
                }
            }
        }
    }
}
