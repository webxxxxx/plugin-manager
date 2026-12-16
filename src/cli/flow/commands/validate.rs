//! `flow validate`：本地 `flow/2.0` 校验 + Plan，不依赖 daemon。
//!
//! v1 文档（没有 `ir: flow/2.x`）明确拒绝：v1 执行器已删除，再把它送去
//! daemon 只会得到一个误导性的「未知方法」。

use super::*;
use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::validate::Issue;
use crate::platform::profile::DeploymentCaps;

pub(super) fn validate(config: &Config, path: &str, json: bool) -> i32 {
    let definition = match read_definition(path) {
        Ok(definition) => definition,
        Err(code) => return code,
    };
    if !is_v4(&definition) {
        eprintln!("flow: {path} 不是 flow/2.0 文档（缺少 ir: flow/2.x）；v1 流程实现已删除");
        return EXIT_USAGE;
    }
    match check_v4(definition, &config.deployment) {
        Ok((doc, plan)) => print_plan(&doc, &plan, json),
        Err(issues) => print_issues(&issues, json),
    }
}

fn is_v4(definition: &Value) -> bool {
    definition
        .get("ir")
        .and_then(Value::as_str)
        .is_some_and(|ir| ir.starts_with("flow/2."))
}

/// 本地校验 + 编译，返回文档与 Plan；不打印，便于单元测试。
///
/// `deployment` 是当前部署档的上限（#727）：`contract.limits` 与
/// `contract.requirements` 在编译前先过这一层，超限的文档在本地就被拒绝。
fn check_v4(definition: Value, deployment: &DeploymentCaps) -> Result<(FlowDoc, Plan), Vec<Issue>> {
    let doc = crate::flow::validate::parse(definition)?;
    let issues = crate::flow::deployment::check(&doc, deployment);
    if !issues.is_empty() {
        return Err(issues);
    }
    let plan = crate::flow::compile::compile(&doc)?;
    Ok((doc, plan))
}

fn print_plan(doc: &FlowDoc, plan: &Plan, json: bool) -> i32 {
    if !json {
        println!("ok");
        return EXIT_OK;
    }
    let out = json!({"ok": true, "ir": doc.ir, "plan": plan});
    match serde_json::to_string_pretty(&out) {
        Ok(text) => {
            println!("{text}");
            EXIT_OK
        }
        Err(error) => {
            eprintln!("flow: 无法渲染结果：{error}");
            EXIT_SERVICE_ERROR
        }
    }
}

fn print_issues(issues: &[Issue], json: bool) -> i32 {
    if json {
        let out = json!({"ok": false, "issues": issues});
        match serde_json::to_string_pretty(&out) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("flow: 无法渲染结果：{error}");
                return EXIT_SERVICE_ERROR;
            }
        }
    } else {
        for issue in issues {
            println!("{}: {} ({})", issue.code, issue.detail, issue.path);
        }
    }
    EXIT_SERVICE_ERROR
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition() -> Value {
        json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{"id": "fetch", "kind": "task", "uses": "http.get@1"}],
                "edges": []
            }
        })
    }

    #[test]
    fn only_flow_two_documents_are_accepted_locally() {
        assert!(is_v4(&definition()));
        assert!(!is_v4(&json!({"ir": "flow/1.9"})));
        assert!(!is_v4(&json!({"steps": []})));
    }

    #[test]
    fn a_v4_document_compiles_a_plan() {
        let (doc, plan) = check_v4(definition(), &DeploymentCaps::unbounded()).expect("plan");
        assert_eq!(doc.ir, "flow/2.0");
        assert_eq!(plan.order, ["fetch"]);
    }

    #[test]
    fn a_v4_document_with_issues_returns_their_codes() {
        let mut value = definition();
        value["graph"]["nodes"][0]["uses"] = json!("http.get");
        let issues = check_v4(value, &DeploymentCaps::unbounded()).expect_err("issues");
        assert!(issues.iter().any(|issue| issue.code == "flow.uses"));
    }

    #[test]
    fn an_edge_deployment_rejects_a_declared_depth_above_its_caps() {
        use crate::platform::profile::{Caps, DeploymentProfile};
        let edge = DeploymentCaps::new(
            DeploymentProfile::Edge,
            Caps::table(DeploymentProfile::Edge),
        );
        let mut value = definition();
        value["graph"]["nodes"][0]["kind"] = json!("value");
        value["graph"]["nodes"][0]["out"] = json!({});
        value["graph"]["nodes"][0]
            .as_object_mut()
            .unwrap()
            .remove("uses");
        value["contract"]["limits"] = json!({"max_depth": 9});
        let issues = check_v4(value, &edge).expect_err("issues");
        assert!(issues.iter().any(|issue| issue.code == "flow.limit.depth"));
    }
}
