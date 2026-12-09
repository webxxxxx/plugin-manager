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
//! 需求矩阵（`requirements` 的五个字段）只落规格能判定的部分：
//!
//! - `ui: required` 在 edge 拒绝（§23.4 edge 允许 API-only）；
//! - `event_ingress: required` 只在 server 被承认（§23.2 只有 server 承诺入站）；
//! - `network: inbound` 在 edge 拒绝（§23.2 edge 的 HTTP API 是「可选（LAN）」）；
//! - `storage: shared` 一律拒绝（平台存储只在 hosted 形态，部署档只有本地库）；
//! - `memory` 是文档自述的档位（默认 `normal`），不构成对宿主的要求，不拒绝。
//!
//! 每条都带 `flow.requirement.*` 错误码与规格出处，编辑器能直接显示。

use crate::platform::profile::{DeploymentCaps, DeploymentProfile};

use super::doc::{
    EventIngress, FlowDoc, Graph, NetworkRequirement, Node, StorageRequirement, UiRequirement,
};
use super::validate::Issue;

/// 文档在当前部署档下不可加载的问题；空 = 通过。
pub fn check(doc: &FlowDoc, deployment: &DeploymentCaps) -> Vec<Issue> {
    let mut issues = Vec::new();
    static_limits(doc, deployment, &mut issues);
    check_node_count(doc, deployment, &mut issues);
    requirements(doc, deployment, &mut issues);
    issues
}

/// 文档实际的节点规模（含 region/recursion 的嵌套 body）。
///
/// 「展开节点数」在 v4 是**文档自身**的规模：subflow 目标是另一条 flow、
/// 另一条 run，由它自己的加载检查；递归体的动态层数由运行期深度夹取
/// （[`crate::platform::profile::Caps::max_depth`]）约束。只比
/// `contract.limits.max_nodes` 的声明会让这个上限形同虚设——不写 limits 的
/// 文档可以跑任意规模（#815）。
fn check_node_count(doc: &FlowDoc, deployment: &DeploymentCaps, issues: &mut Vec<Issue>) {
    let count = count_nodes(&doc.graph);
    if count > deployment.caps.max_nodes as usize {
        issues.push(Issue::new(
            "/graph/nodes",
            "flow.limit.nodes",
            format!(
                "文档有 {count} 个节点（含嵌套 body），超过部署档 {} 的上限 {}",
                deployment.profile, deployment.caps.max_nodes
            ),
        ));
    }
}

fn count_nodes(graph: &Graph) -> usize {
    graph
        .nodes
        .iter()
        .map(|node| {
            1 + match node {
                Node::Region(region) => count_nodes(&region.body),
                Node::Recursion(recursion) => count_nodes(&recursion.body),
                _ => 0,
            }
        })
        .sum()
}

fn static_limits(doc: &FlowDoc, deployment: &DeploymentCaps, issues: &mut Vec<Issue>) {
    let caps = deployment.caps;
    if let Some(limit) = doc.contract.limits.max_nodes {
        if limit > caps.max_nodes {
            issues.push(Issue::new(
                "/contract/limits/max_nodes",
                "flow.limit.nodes",
                format!(
                    "max_nodes {limit} 超过部署档 {} 的上限 {}",
                    deployment.profile, caps.max_nodes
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
                    deployment.profile, caps.max_depth
                ),
            ));
        }
    }
}

fn requirements(doc: &FlowDoc, deployment: &DeploymentCaps, issues: &mut Vec<Issue>) {
    let required = &doc.contract.requirements;
    if required.ui == UiRequirement::Required && deployment.profile == DeploymentProfile::Edge {
        issues.push(Issue::new(
            "/contract/requirements/ui",
            "flow.requirement.ui",
            "edge 档允许 API-only，不保证 UI 能力；声明 ui: required 需要 pc/server",
        ));
    }
    if required.event_ingress == EventIngress::Required
        && deployment.profile != DeploymentProfile::Server
    {
        issues.push(Issue::new(
            "/contract/requirements/event_ingress",
            "flow.requirement.event_ingress",
            format!(
                "部署档 {} 不保证事件入站（§23.2 只有 server 承诺）；声明 event_ingress: required 需要 server",
                deployment.profile
            ),
        ));
    }
    if required.network == NetworkRequirement::Inbound
        && deployment.profile == DeploymentProfile::Edge
    {
        issues.push(Issue::new(
            "/contract/requirements/network",
            "flow.requirement.network",
            "edge 档的入站面是可选的（§23.2 HTTP API「可选（LAN）」）；声明 network: inbound 需要 pc/server",
        ));
    }
    if required.storage == StorageRequirement::Shared {
        issues.push(Issue::new(
            "/contract/requirements/storage",
            "flow.requirement.storage",
            "平台存储只在 hosted 形态提供；本仓库的部署档只有本地库（file/SQLite）",
        ));
    }
    // `memory` 是文档自述的资源档位（默认 `normal`），不是宿主必须提供的能力，
    // 因此不做拒绝；真正约束它的是静态上限与运行期预算。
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

    fn deployment(profile: DeploymentProfile) -> DeploymentCaps {
        DeploymentCaps::new(profile, Caps::table(profile))
    }

    #[test]
    fn limits_inside_the_profile_pass() {
        let doc = doc(json!({"limits": {"max_nodes": 64, "max_depth": 8}}));
        assert!(check(&doc, &deployment(DeploymentProfile::Edge)).is_empty());
    }

    #[test]
    fn a_node_claim_above_the_profile_is_rejected_with_the_cap() {
        let doc = doc(json!({"limits": {"max_nodes": 65}}));
        let issues = check(&doc, &deployment(DeploymentProfile::Edge));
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
        assert!(check(&doc, &deployment(DeploymentProfile::Server)).is_empty());
        assert_eq!(check(&doc, &deployment(DeploymentProfile::Edge)).len(), 2);
    }

    #[test]
    fn edge_rejects_a_ui_requirement() {
        let doc = doc(json!({"requirements": {"ui": "required"}}));
        let issues = check(&doc, &deployment(DeploymentProfile::Edge));
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "flow.requirement.ui");
        assert!(check(&doc, &deployment(DeploymentProfile::Pc)).is_empty());
    }

    #[test]
    fn only_server_promises_event_ingress() {
        let doc = doc(json!({"requirements": {"event_ingress": "required"}}));
        assert_eq!(check(&doc, &deployment(DeploymentProfile::Edge)).len(), 1);
        assert_eq!(check(&doc, &deployment(DeploymentProfile::Pc)).len(), 1);
        assert!(check(&doc, &deployment(DeploymentProfile::Server)).is_empty());
    }

    #[test]
    fn edge_rejects_inbound_network() {
        let doc = doc(json!({"requirements": {"network": "inbound"}}));
        let issues = check(&doc, &deployment(DeploymentProfile::Edge));
        assert_eq!(issues.len(), 1);
        assert_eq!(issues[0].code, "flow.requirement.network");
        assert!(check(&doc, &deployment(DeploymentProfile::Pc)).is_empty());
        assert!(check(&doc, &deployment(DeploymentProfile::Server)).is_empty());
    }

    #[test]
    fn outbound_network_is_fine_everywhere() {
        let doc = doc(json!({"requirements": {"network": "outbound"}}));
        for profile in [
            DeploymentProfile::Edge,
            DeploymentProfile::Pc,
            DeploymentProfile::Server,
        ] {
            assert!(check(&doc, &deployment(profile)).is_empty(), "{profile}");
        }
    }

    #[test]
    fn shared_storage_needs_a_hosted_platform() {
        let shared = doc(json!({"requirements": {"storage": "shared"}}));
        for profile in [
            DeploymentProfile::Edge,
            DeploymentProfile::Pc,
            DeploymentProfile::Server,
        ] {
            let issues = check(&shared, &deployment(profile));
            assert_eq!(issues.len(), 1, "{profile}");
            assert_eq!(issues[0].code, "flow.requirement.storage");
        }
        let local = doc(json!({"requirements": {"storage": "local"}}));
        assert!(check(&local, &deployment(DeploymentProfile::Edge)).is_empty());
    }

    #[test]
    fn memory_is_a_claim_not_a_host_requirement() {
        // `memory` 默认就是 `normal`；把它当宿主需求会在 edge 上拒掉所有文档。
        let claimed = doc(json!({"requirements": {"memory": "normal"}}));
        assert!(check(&claimed, &deployment(DeploymentProfile::Edge)).is_empty());
    }

    #[test]
    fn optional_requirements_never_reject() {
        let doc = doc(json!({"requirements": {"ui": "optional", "event_ingress": "optional"}}));
        for profile in [
            DeploymentProfile::Edge,
            DeploymentProfile::Pc,
            DeploymentProfile::Server,
        ] {
            assert!(check(&doc, &deployment(profile)).is_empty(), "{profile}");
        }
    }

    #[test]
    fn an_unbounded_deployment_accepts_every_claim() {
        let doc = doc(json!({"limits": {"max_nodes": 1_000_000, "max_depth": 1_000}}));
        assert!(check(&doc, &DeploymentCaps::unbounded()).is_empty());
    }

    fn doc_with_nodes(count: usize) -> FlowDoc {
        let nodes: Vec<serde_json::Value> = (0..count)
            .map(|index| json!({"id": format!("n{index}"), "kind": "value", "out": {}}))
            .collect();
        validate::parse(json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {"nodes": nodes, "edges": []}
        }))
        .expect("doc")
    }

    #[test]
    fn a_document_over_the_profile_node_cap_is_rejected() {
        let issues = check(&doc_with_nodes(65), &deployment(DeploymentProfile::Edge));
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].code, "flow.limit.nodes");
        assert_eq!(issues[0].path, "/graph/nodes");
        assert!(
            issues[0].detail.contains("65") && issues[0].detail.contains("64"),
            "detail names the size and the cap: {}",
            issues[0].detail
        );
    }

    #[test]
    fn exactly_max_nodes_is_accepted() {
        assert!(check(&doc_with_nodes(64), &deployment(DeploymentProfile::Edge)).is_empty());
        assert!(check(&doc_with_nodes(65), &deployment(DeploymentProfile::Pc)).is_empty());
    }

    #[test]
    fn nested_region_bodies_count_toward_the_node_cap() {
        // 60 个顶层节点 + region 节点本身 + body 5 个 = 66，超过 edge 的 64。
        let mut nodes: Vec<serde_json::Value> = (0..60)
            .map(|index| json!({"id": format!("n{index}"), "kind": "value", "out": {}}))
            .collect();
        let body: Vec<serde_json::Value> = (0..5)
            .map(|index| json!({"id": format!("b{index}"), "kind": "value", "out": {}}))
            .collect();
        nodes.push(json!({
            "id": "loop",
            "kind": "region",
            "mode": "sequence",
            "body": {"nodes": body, "edges": []}
        }));
        let doc = validate::parse(json!({
            "ir": "flow/2.0",
            "id": "nested",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {"nodes": nodes, "edges": []}
        }))
        .expect("doc");
        let issues = check(&doc, &deployment(DeploymentProfile::Edge));
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].code, "flow.limit.nodes");
        assert!(
            issues[0].detail.contains("66"),
            "嵌套 body 没算进规模：{}",
            issues[0].detail
        );
    }
}
