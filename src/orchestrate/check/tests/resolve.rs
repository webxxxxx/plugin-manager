#![cfg(test)]
//! `resolve` 阶段的测试：从 `tests.rs` 拆出，保持单文件预算。

use super::*;

#[test]
fn resolve_rejects_cache_on_a_write_capability() {
    let mut registry = registry(vec![
        writer("writer", "put"),
        flow_service(
            "digest",
            flow(json!([{"id": "w", "target": "writer.put", "cache": true}])),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Target);
    assert!(issues[0].error.detail.contains("cache is only allowed"));
    assert!(registry.get("digest").is_none());
}

#[test]
fn resolve_allows_cache_on_a_read_capability() {
    let mut registry = registry(vec![
        callable("weather", "get"),
        flow_service(
            "digest",
            flow(json!([{"id": "w", "target": "weather.get", "cache": true}])),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn resolve_rejects_a_read_entry_that_hides_a_write_step() {
    // 一条「读」入口里藏着写步骤：下游会按只读身份给它开 step.cache，
    // 写副作用可能在缓存命中时被跳过（#601）。
    let mut registry = registry(vec![
        writer("writer", "put"),
        flow_service(
            "digest",
            flow_with_capability(json!([step("x", "writer.put")]), "read", false),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Capability);
    assert!(issues[0]
        .error
        .detail
        .contains("capability.effect is \"read\""));
    assert!(issues[0].error.detail.contains("\"x\""), "{issues:?}");
    assert!(registry.get("digest").is_none());
}

#[test]
fn resolve_allows_a_write_entry_that_calls_a_write_step() {
    let mut registry = registry(vec![
        writer("writer", "put"),
        flow_service(
            "digest",
            flow_with_capability(json!([step("x", "writer.put")]), "write", false),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn resolve_rejects_an_idempotent_entry_over_a_non_idempotent_step() {
    let mut registry = registry(vec![
        writer("writer", "put"),
        flow_service(
            "digest",
            flow_with_capability(json!([step("x", "writer.put")]), "write", true),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Capability);
    assert!(issues[0]
        .error
        .detail
        .contains("capability.idempotent is true"));
    assert!(registry.get("digest").is_none());
}

#[test]
fn resolve_allows_a_read_entry_over_read_steps() {
    let mut registry = registry(vec![
        callable("weather", "get"),
        flow_service(
            "digest",
            flow_with_capability(json!([step("x", "weather.get")]), "read", true),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn resolve_derives_deps_from_targets() {
    let mut registry = registry(vec![
        callable("weather", "get"),
        flow_service("digest", flow(json!([step("w", "weather.get")]))),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
    let digest = registry.get("digest").expect("flow");
    assert_eq!(digest.deps, vec!["weather"]);
}

#[test]
fn resolve_rejects_a_missing_service_or_capability() {
    let mut registry = registry(vec![
        callable("weather", "get"),
        flow_service("a", flow(json!([step("x", "nope.get")]))),
        flow_service("b", flow(json!([step("x", "weather.nope")]))),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 2);
    assert!(issues.iter().all(|issue| issue.error.code == Code::Target));
    assert!(registry.get("a").is_none());
    assert!(registry.get("b").is_none());
}

#[test]
fn resolve_rejects_a_self_target() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow(json!([step("x", "digest.run")])),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].error.code, Code::Target);
}

#[test]
fn resolve_accepts_a_chain_of_eight_and_rejects_nine() {
    let mut services = vec![callable("leaf", "get")];
    for n in 0..9 {
        let target = if n == 8 {
            "leaf.get".to_string()
        } else {
            format!("f{}.run", n + 1)
        };
        services.push(flow_service(&format!("f{n}"), chain_flow(&target)));
    }
    let mut ok_registry = registry(services);
    let issues = resolve(&mut ok_registry, &limits());
    assert!(issues.is_empty(), "depth 8 must pass: {issues:?}");

    // 再来一层：f0 -> ... -> f9，深度 9 被拒，detail 带链。
    let mut services = vec![callable("leaf", "get")];
    for n in 0..10 {
        let target = if n == 9 {
            "leaf.get".to_string()
        } else {
            format!("f{}.run", n + 1)
        };
        services.push(flow_service(&format!("f{n}"), chain_flow(&target)));
    }
    let mut deep_registry = registry(services);
    let issues = resolve(&mut deep_registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Limit);
    assert!(
        issues[0].error.detail.contains("9"),
        "{}",
        issues[0].error.detail
    );
    assert!(
        issues[0].error.detail.contains("f0 -> f1"),
        "{}",
        issues[0].error.detail
    );
    assert!(deep_registry.get("f0").is_none());
    assert!(deep_registry.get("f1").is_some());
}

#[test]
fn resolve_removes_callers_of_a_flow_rejected_for_depth() {
    let mut services = vec![callable("leaf", "get")];
    for n in 0..10 {
        let target = if n == 9 {
            "leaf.get".to_string()
        } else {
            format!("f{}.run", n + 1)
        };
        services.push(flow_service(&format!("f{n}"), chain_flow(&target)));
    }
    services.push(flow_service("caller", chain_flow("f0.run")));
    let mut deep_registry = registry(services);
    let issues = resolve(&mut deep_registry, &limits());
    // caller 本身也在超限链上（深度 10），所以两条都以 flow.limit 拒绝；
    // 关键是 caller 不能带着悬空 target 存活。
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(issues.iter().all(|issue| issue.error.code == Code::Limit));
    assert!(issues
        .iter()
        .any(|issue| issue.id == "f0" && issue.error.detail.contains("depth 9")));
    assert!(issues
        .iter()
        .any(|issue| issue.id == "caller" && issue.error.detail.contains("depth 10")));
    assert!(deep_registry.get("caller").is_none());
    assert!(deep_registry.get("f0").is_none());
    // 留下的 flow 不能指向已删除的 service。
    for id in ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9"] {
        let service = deep_registry.get(id).expect("shallow flow survives");
        assert!(
            service
                .deps
                .iter()
                .all(|dep| deep_registry.get(dep).is_some()),
            "{id} has a dangling dependency"
        );
    }
}

#[test]
fn resolve_rejects_a_flow_cycle_and_its_dependants() {
    let a = flow_service("a", flow_with_entrance(json!([step("x", "b.run")])));
    let b = flow_service("b", flow_with_entrance(json!([step("x", "a.run")])));
    let mut registry = registry(vec![a, b]);
    let issues = resolve(&mut registry, &limits());
    let codes: Vec<Code> = issues.iter().map(|issue| issue.error.code).collect();
    assert!(codes.contains(&Code::Edge), "{issues:?}");
    assert!(registry.get("a").is_none());
    assert!(registry.get("b").is_none());
}

#[test]
fn resolve_allows_the_builtin_without_a_dependency() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow(json!([step("x", "svc.version")])),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
    assert!(registry.get("digest").expect("flow").deps.is_empty());
}

#[test]
fn resolve_fails_dependants_of_a_removed_flow() {
    let broken = flow_service("broken", flow(json!([step("x", "nope.run")])));
    let dependent = flow_service("dependent", flow(json!([step("x", "broken.run")])));
    let mut registry = registry(vec![broken, dependent]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(registry.get("broken").is_none());
    assert!(registry.get("dependent").is_none());
}

#[test]
fn resolve_accepts_a_value_node_entrance() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow_with_capability(json!([{"id": "x", "output": {"ok": true}}]), "read", true),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
}

#[test]
fn resolve_derives_deps_ignoring_value_nodes() {
    let mut registry = registry(vec![
        callable("weather", "get"),
        flow_service(
            "digest",
            flow_with_capability(
                json!([
                    step("x", "weather.get"),
                    {"id": "v", "needs": ["x"], "output": {"ok": true}}
                ]),
                "read",
                true,
            ),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
    assert_eq!(
        registry.get("digest").expect("flow").deps,
        vec!["weather"],
        "a value node contributes no dependency"
    );
}

#[test]
fn resolve_accepts_a_management_read_target() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow(json!([{"id": "list", "target": "svcd.services", "input": {}}])),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
    assert!(registry.get("digest").is_some());
}

#[test]
fn resolve_rejects_an_unknown_management_target() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow(json!([{"id": "list", "target": "svcd.not_a_tool", "input": {}}])),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Target);
    assert!(issues[0].error.detail.contains("not_a_tool"));
    assert!(issues[0].error.detail.contains("svcd"));
    assert!(registry.get("digest").is_none());
}

#[test]
fn resolve_rejects_cache_on_a_management_write_target() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow(json!([{"id": "start", "target": "svcd.start", "cache": true, "input": {"id": "x"}}])),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0].error.detail.contains("cache is only allowed"));
}

#[test]
fn resolve_rejects_stream_on_a_management_target() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow(json!([{
            "id": "list",
            "target": "svcd.services",
            "stream": {"mode": "collect"}
        }])),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert!(issues[0]
        .error
        .detail
        .contains("stream is not supported on svcd.*"));
}

#[test]
fn resolve_rejects_a_read_entry_that_hides_a_management_write() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow_with_capability(
            json!([{"id": "x", "target": "svcd.start", "input": {"id": "x"}}]),
            "read",
            false,
        ),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Capability);
    assert!(issues[0].error.detail.contains("svcd.start"));
}

#[test]
fn resolve_rejects_an_idempotent_entry_over_a_non_idempotent_management_write() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow_with_capability(
            json!([{"id": "x", "target": "svcd.start", "input": {"id": "x"}}]),
            "write",
            true,
        ),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Capability);
    assert!(issues[0]
        .error
        .detail
        .contains("capability.idempotent is true"));
}
