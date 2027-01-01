//! run 起点的能力绑定解析（P1-C）。
//!
//! IR 只写 `uses: "<capability>@<major>"`；调用方在 run 起点给一份
//! `bindings: {"<capability>@<major>": {"provider": "<provider id>"}}`。
//! 引擎把每条 `uses` 解析成 provider 声明，写进 `run.bound`，此后这条 run
//! 只用这份结果派发——飞行中不替换，也不做 fallback。
//!
//! 免费 provider 不会静默换付费：解析是一次性的、绑定即终点，没有可替换的
//! 备用 provider。

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::doc::{Effect, FlowDoc, Graph, Node};
#[cfg(test)]
use super::provider::ProviderSet;
use super::run::RunError;

/// bindings 不是合法的「需求 → provider」表。
pub const CLASS_INVALID: &str = "binding_invalid";
/// 某条 `uses` 在 bindings 里没有条目；不落默认 provider。
pub const CLASS_MISSING: &str = "binding_missing";
/// bindings 指向的 provider 没有注册。
pub const CLASS_PROVIDER_UNKNOWN: &str = "provider_unknown";
/// provider 声明的实现需求与绑定的 `uses` 不一致。
pub const CLASS_CONTRACT: &str = "provider_contract";

/// 调用方给的绑定清单。
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(transparent)]
pub struct Bindings(pub BTreeMap<String, BindRequest>);

/// 一条绑定的请求；只接受 `provider`，未识别的字段（例如 fallback）直接拒绝，
/// 避免静默忽略一个会影响派发的声明。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct BindRequest {
    pub provider: String,
}

/// 解析后的绑定：写进 `run.bound`，恢复时原样使用。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ResolvedBinding {
    pub provider: String,
    pub version: String,
    pub effect: Effect,
    pub idempotent: bool,
    pub stream: bool,
}

impl ResolvedBinding {
    /// 只读或幂等写才允许在崩溃后自动重派发（ENG-6/ENG-8）。
    pub fn retry_safe(&self) -> bool {
        self.effect == Effect::Read || self.idempotent
    }
}

impl Bindings {
    pub fn parse(value: &Value) -> Result<Bindings, RunError> {
        let bindings: Bindings =
            serde_json::from_value(value.clone()).map_err(|error| RunError {
                class: CLASS_INVALID.into(),
                detail: format!("bindings 形状不对：{error}"),
            })?;
        for (uses, request) in &bindings.0 {
            if request.provider.trim().is_empty() {
                return Err(RunError {
                    class: CLASS_INVALID.into(),
                    detail: format!("{uses} 的 provider 为空"),
                });
            }
        }
        Ok(bindings)
    }
}

/// 把一条 `uses` 解析成 provider 声明。缺失、未注册、契约不一致都明确失败。
/// 这是测试替身的参考实现；生产的解析在 daemon 的宿主桥（registry → ResolvedBinding）。
#[cfg(test)]
pub fn resolve(
    uses: &str,
    bindings: &Bindings,
    providers: &ProviderSet,
) -> Result<ResolvedBinding, RunError> {
    let Some(request) = bindings.0.get(uses) else {
        return Err(RunError {
            class: CLASS_MISSING.into(),
            detail: format!("{uses} 没有绑定 provider"),
        });
    };
    let Some(decl) = providers.decl(&request.provider) else {
        return Err(RunError {
            class: CLASS_PROVIDER_UNKNOWN.into(),
            detail: format!("{uses} 绑定的 provider {} 没有注册", request.provider),
        });
    };
    if decl.requirement != uses {
        return Err(RunError {
            class: CLASS_CONTRACT.into(),
            detail: format!(
                "provider {} 实现的是 {}，不是绑定的 {uses}",
                decl.id, decl.requirement
            ),
        });
    }
    Ok(ResolvedBinding {
        provider: decl.id.clone(),
        version: decl.version.clone(),
        effect: decl.effect,
        idempotent: decl.idempotent,
        stream: decl.stream,
    })
}

/// 文档里所有 task 的 `uses`（含 region / recursion 的 body）。
///
/// run 起点一次解析全部需求，包括本轮执行不到的分支：绑定是 run 的属性，
/// 不是「碰巧走到才解析」。P1-B 把嵌套执行接进来时不用再改解析时机。
pub fn requirements(doc: &FlowDoc) -> Vec<String> {
    let mut found = BTreeSet::new();
    collect(&doc.graph, &mut found);
    found.into_iter().collect()
}

fn collect(graph: &Graph, found: &mut BTreeSet<String>) {
    for node in &graph.nodes {
        match node {
            Node::Task(task) => {
                found.insert(task.uses.clone());
            }
            Node::Activity(activity) => {
                found.insert(activity.uses.clone());
            }
            Node::Human(human) => {
                if let Some(on_pause) = &human.on_pause {
                    found.insert(on_pause.uses.clone());
                }
            }
            Node::Wait(wait) => {
                if let Some(on_pause) = &wait.on_pause {
                    found.insert(on_pause.uses.clone());
                }
            }
            Node::Region(region) => collect(&region.body, found),
            Node::Recursion(recursion) => collect(&recursion.body, found),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::doc::Effect;
    use crate::flow::provider::stub::{decl, ScriptedProvider};
    use crate::flow::provider::{ProviderDecl, ProviderSet};
    use crate::flow::validate;
    use serde_json::json;

    fn providers(decls: Vec<ProviderDecl>) -> ProviderSet {
        let mut set = ProviderSet::new();
        for decl in decls {
            set.insert(ScriptedProvider::new(decl, Vec::new()));
        }
        set
    }

    fn echo() -> ProviderDecl {
        decl("test:echo", "echo@1", Effect::Read, true, false)
    }

    #[test]
    fn bindings_reject_fields_that_would_change_dispatch() {
        let error = Bindings::parse(&json!({
            "echo@1": {"provider": "test:echo", "fallback": "equivalent"}
        }))
        .expect_err("fallback 还没实现，必须拒绝");
        assert_eq!(error.class, CLASS_INVALID);
    }

    #[test]
    fn a_binding_needs_a_non_empty_provider() {
        let error =
            Bindings::parse(&json!({"echo@1": {"provider": " "}})).expect_err("空 provider");
        assert_eq!(error.class, CLASS_INVALID);
    }

    #[test]
    fn resolving_records_the_provider_contract() {
        let set = providers(vec![decl(
            "test:echo",
            "echo@1",
            Effect::Write,
            false,
            true,
        )]);
        let bindings =
            Bindings::parse(&json!({"echo@1": {"provider": "test:echo"}})).expect("bindings");
        let resolved = resolve("echo@1", &bindings, &set).expect("resolve");
        assert_eq!(
            resolved,
            ResolvedBinding {
                provider: "test:echo".into(),
                version: "1.0.0".into(),
                effect: Effect::Write,
                idempotent: false,
                stream: true,
            }
        );
        assert!(!resolved.retry_safe());
    }

    #[test]
    fn a_missing_binding_is_an_explicit_failure() {
        let bindings = Bindings::parse(&json!({})).expect("bindings");
        let error = resolve("echo@1", &bindings, &providers(vec![echo()])).expect_err("missing");
        assert_eq!(error.class, CLASS_MISSING);
    }

    #[test]
    fn an_unregistered_provider_is_an_explicit_failure() {
        let bindings =
            Bindings::parse(&json!({"echo@1": {"provider": "test:ghost"}})).expect("bindings");
        let error = resolve("echo@1", &bindings, &providers(vec![echo()])).expect_err("unknown");
        assert_eq!(error.class, CLASS_PROVIDER_UNKNOWN);
    }

    #[test]
    fn a_provider_for_another_requirement_is_rejected() {
        let bindings =
            Bindings::parse(&json!({"echo@1": {"provider": "test:other"}})).expect("bindings");
        let set = providers(vec![decl(
            "test:other",
            "other@1",
            Effect::Read,
            true,
            false,
        )]);
        let error = resolve("echo@1", &bindings, &set).expect_err("contract");
        assert_eq!(error.class, CLASS_CONTRACT);
    }

    #[test]
    fn requirements_walk_region_and_recursion_bodies() {
        let doc = validate::parse(json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [
                    {"id": "a", "kind": "task", "uses": "a@1"},
                    {"id": "r", "kind": "region", "mode": "sequence",
                     "body": {"nodes": [{"id": "b", "kind": "task", "uses": "b@1"}], "edges": []}},
                    {"id": "c", "kind": "recursion", "mode": "iterate", "max": 3,
                     "until": {"$eq": [1, 1]},
                     "body": {"nodes": [{"id": "d", "kind": "task", "uses": "c@1"}], "edges": []}}
                ],
                "edges": [{"from": "c", "to": "c"}]
            }
        }))
        .expect("doc");
        assert_eq!(requirements(&doc), ["a@1", "b@1", "c@1"]);
    }

    #[test]
    fn resolved_bindings_round_trip_through_json() {
        let resolved = ResolvedBinding {
            provider: "test:echo".into(),
            version: "1.0.0".into(),
            effect: Effect::Read,
            idempotent: true,
            stream: false,
        };
        let text = serde_json::to_value(&resolved).expect("json");
        assert_eq!(text["effect"], "read");
        assert_eq!(
            serde_json::from_value::<ResolvedBinding>(text).expect("back"),
            resolved
        );
    }
}
