//! 装配期解析：依赖、目标、深度与环。

use super::*;
use crate::wire::control::management::{self, ToolEffect};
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
pub(crate) fn deepest_over_limit(registry: &Registry) -> Option<(String, Vec<String>)> {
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
pub(crate) fn longest_chain(registry: &Registry, id: &str, limit: usize) -> Vec<String> {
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
pub(crate) fn remove_dangling(registry: &mut Registry, issues: &mut Vec<ResolveIssue>) -> bool {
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

pub(crate) fn check_targets(id: &str, flow: &Flow, registry: &Registry) -> Result<(), Error> {
    // 入口的能力面由作者声明，但它的 effect / idempotent 不能比成员更强（#601）：
    // 否则一条「读」入口可以藏一个写步骤，下游再按只读身份给它开 step.cache，
    // 写副作用就可能在缓存命中时被跳过。
    // (step id, "service.capability")：报错要同时点名是哪一步、调的哪个能力。
    let mut write_step: Option<(&str, String)> = None;
    let mut non_idempotent_step: Option<(&str, String)> = None;
    for step in &flow.steps {
        let Some(target) = step.target.as_ref() else {
            // 值节点没有能力面，也就没有 target 可查（#601）。
            continue;
        };
        if target.service == id {
            return Err(Error::target(format!(
                "step \"{}\" targets its own flow \"{id}\"; a flow may call a capability, not itself",
                step.id
            )));
        }
        let (effect, idempotent) = if target.service == management::SERVICE {
            // Management tools are control-surface operations, not registry
            // capabilities (#636). Their facts live in the one shared table;
            // the runtime dispatches them through the daemon's control queue,
            // never through a supervised service.
            let Some(tool) = management::find(&target.capability) else {
                return Err(Error::target(format!(
                    "step \"{}\" targets unknown capability \"{}\" on service \"{}\"",
                    step.id, target.capability, target.service
                )));
            };
            if step.stream.is_some() {
                return Err(Error::target(format!(
                    "step \"{}\": stream is not supported on svcd.* management tools",
                    step.id
                )));
            }
            let effect = match tool.effect {
                ToolEffect::Read => Effect::Read,
                ToolEffect::Write => Effect::Write,
            };
            (effect, tool.idempotent)
        } else {
            let Some(service) = registry.get(&target.service) else {
                return Err(Error::target(format!(
                    "step \"{}\" targets unknown service \"{}\"",
                    step.id, target.service
                )));
            };
            let Some(capability) = service
                .contract
                .capability(&CapabilityName::new(target.capability.clone()))
            else {
                return Err(Error::target(format!(
                    "step \"{}\" targets unknown capability \"{}\" on service \"{}\"",
                    step.id, target.capability, target.service
                )));
            };
            (capability.effect, capability.idempotent)
        };
        if step.cache && effect != Effect::Read {
            return Err(Error::target(format!(
                "step \"{}\": cache is only allowed on read capabilities ({} is a write)",
                step.id, target.capability
            )));
        }
        if effect == Effect::Write && write_step.is_none() {
            write_step = Some((
                step.id.as_str(),
                format!("{}.{}", target.service, target.capability),
            ));
        }
        if !idempotent && non_idempotent_step.is_none() {
            non_idempotent_step = Some((
                step.id.as_str(),
                format!("{}.{}", target.service, target.capability),
            ));
        }
    }
    if let Some(entry) = flow.capability.as_ref() {
        if entry.effect == Effect::Read {
            if let Some((step, capability)) = write_step {
                return Err(Error::new(
                    Code::Capability,
                    format!(
                        "capability.effect is \"read\" but step \"{step}\" calls write capability \
                         \"{capability}\"; a composite may not claim less than its steps do"
                    ),
                ));
            }
        }
        if entry.idempotent {
            if let Some((step, capability)) = non_idempotent_step {
                return Err(Error::new(
                    Code::Capability,
                    format!(
                        "capability.idempotent is true but step \"{step}\" calls non-idempotent \
                         capability \"{capability}\"; every step must be idempotent for the \
                         composite to claim it"
                    ),
                ));
            }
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
        output_schema: entry.output_schema.clone(),
        effect: entry.effect,
        idempotent: entry.idempotent,
    }
}

pub(crate) fn is_flow(service: &Service) -> bool {
    service
        .impl_ref
        .as_ref()
        .is_some_and(|reference| reference.tag == crate::kernel::registry::COMPOSITE_TAG)
}
