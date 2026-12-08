//! 加载期：文档对部署档上限的检查（DEP-1 / FR-12.6，#727）。
//!
//! 结构校验 [`super::validate`] 只看文档自身；这一层回答「这份文档能不能在
//! **当前部署档**里跑」。两类规则：
//!
//! - `contract.limits` 声明的静态上限超过档位上限 → 拒绝；错误里带维度、
//!   实际值、上限与档位，编辑器和 CLI 直接能显示。
//! - `contract.requirements` 要求了档位不保证的能力 → 拒绝（FR-12.6
//!   「编译期检查 requirements，不支持则拒绝」）。
//!
//! 需求矩阵只落规格写死的两条：`ui` 与 `event_ingress`。`network` / `memory`
//! / `storage` 在 §23.2 里没有按 profile 给保证（`storage: shared` 是 mode
//! 层的事，不是档位层），这里不发明规则。

use crate::platform::profile::{DeploymentProfile, Envelope};

use super::doc::{EventIngress, FlowDoc, UiRequirement};
use super::validate::Issue;

/// 文档在当前部署档下不可加载的问题；空 = 通过。
pub fn check(doc: &FlowDoc, envelope: &Envelope) -> Vec<Issue> {
    let mut issues = Vec::new();
    static_limits(doc, envelope, &mut issues);
    requirements(doc, envelope, &mut issues);
    issues
}

fn static_limits(doc: &FlowDoc, envelope: &Envelope, issues: &mut Vec<Issue>) {
    let caps = envelope.caps;
    if let Some(limit) = doc.contract.limits.max_nodes {
        if limit > caps.max_nodes {
            issues.push(Issue::new(
                "/contract/limits/max_nodes",
                "flow.limit.nodes",
                format!(
                    "max_nodes {limit} 超过部署档 {} 的上限 {}",
                    envelope.profile, caps.max_nodes
                ),
            ));
        }
    }
    if let Some(limit) = doc.contract.limits.max_depth {
        if limit > caps.max_depth {
            issues.push(Issue::new(
                "/contract/limits/max_depth",
                "flow.limit.depth",
                format!(
                    "max_depth {limit} 超过部署档 {} 的上限 {}",
                    envelope.profile, caps.max_depth
                ),
            ));
        }
    }
}

fn requirements(doc: &FlowDoc, envelope: &Envelope, issues: &mut Vec<Issue>) {
    let required = &doc.contract.requirements;
    if required.ui == UiRequirement::Required && envelope.profile == DeploymentProfile::Edge {
        issues.push(Issue::new(
            "/contract/requirements/ui",
            "flow.requirement.ui",
            "edge 档允许 API-only，不保证 UI 能力；声明 ui: required 需要 pc/server",
        ));
    }
    if required.event_ingress == EventIngress::Required
        && envelope.profile != DeploymentProfile::Server
    {
        issues.push(Issue::new(
            "/contract/requirements/event_ingress",
            "flow.requirement.event_ingress",
            format!(
                "部署档 {} 不保证事件入站（§23.2 只有 server 承诺）；声明 event_ingress: required 需要 server",
                envelope.profile
            ),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::validate;
    use crate::platform::profile::Caps;
    use serde_json::json;

    fn doc(contract: serde_json::Value) -> FlowDoc {
        validate::parse(json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": contract,
            "interface": {},
            "graph": {"nodes": [{"id": "a", "kind": "task", "uses": "a@1"}], "edges": []}
        }))
        .expect("doc")
    }

    fn envelope(profile: DeploymentProfile) -> Envelope {
        Envelope::new(profile, Caps::table(profile))
    }

    #[test]
    fn limits_inside_the_profile_pass() {
        let doc = doc(json!({"limits": {"max_nodes": 64, "max_depth": 8}}));
        assert!(check(&doc, &envelope(DeploymentProfile::Edge)).is_empty());
    }

    #[test]
    fn a_node_claim_above_the_profile_is_rejected_with_the_cap() {
        let doc = doc(json!({"limits": {"max_nodes": 65}}));
        let issues = check(&doc, &envelope(DeploymentProfile::Edge));
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "flow.limit.nodes");
        assert_eq!(issues[0].path, "/contract/limits/max_nodes");
        assert!(
            issues[0].detail.contains("65") && issues[0].detail.contains("64"),
            "detail names the value and the cap: {}",
            issues[0].detail
        );
        assert!(issues[0].detail.contains("edge"));
    }

    #[test]
    fn the_same_document_fits_a_wider_profile() {
        let doc = doc(json!({"limits": {"max_nodes": 65, "max_depth": 9}}));
        assert!(check(&doc, &envelope(DeploymentProfile::Server)).is_empty());
        assert_eq!(check(&doc, &envelope(DeploymentProfile::Edge)).len(), 2);
    }

    #[test]
    fn edge_rejects_a_ui_requirement() {
        let doc = doc(json!({"requirements": {"ui": "required"}}));
        let issues = check(&doc, &envelope(DeploymentProfile::Edge));
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "flow.requirement.ui");
        assert!(check(&doc, &envelope(DeploymentProfile::Pc)).is_empty());
    }

    #[test]
    fn only_server_promises_event_ingress() {
        let doc = doc(json!({"requirements": {"event_ingress": "required"}}));
        assert_eq!(check(&doc, &envelope(DeploymentProfile::Edge)).len(), 1);
        assert_eq!(check(&doc, &envelope(DeploymentProfile::Pc)).len(), 1);
        assert!(check(&doc, &envelope(DeploymentProfile::Server)).is_empty());
    }

    #[test]
    fn optional_requirements_never_reject() {
        let doc = doc(json!({"requirements": {"ui": "optional", "event_ingress": "optional"}}));
        for profile in [
            DeploymentProfile::Edge,
            DeploymentProfile::Pc,
            DeploymentProfile::Server,
        ] {
            assert!(check(&doc, &envelope(profile)).is_empty(), "{profile}");
        }
    }

    #[test]
    fn an_unbounded_envelope_accepts_every_claim() {
        let doc = doc(json!({"limits": {"max_nodes": 1_000_000, "max_depth": 1_000}}));
        assert!(check(&doc, &Envelope::unbounded()).is_empty());
    }
}
