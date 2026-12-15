//! 定义自带固定 bindings 的静态校验（#953）。
//!
//! 应用 flow 把 `uses → provider` 固定写在文档里；加载期先确认它与图里的
//! `uses` 逐条对应，避免带着缺项或拼错的固定绑定起跑到半路才失败。

use std::collections::BTreeSet;

use super::Issue;
use crate::flow::binding;
use crate::flow::doc::FlowDoc;

pub(super) fn validate_bindings(doc: &FlowDoc, issues: &mut Vec<Issue>) {
    let Some(bindings) = &doc.bindings else {
        return;
    };
    let requirements: BTreeSet<String> = binding::requirements(doc).into_iter().collect();
    for (uses, request) in &bindings.0 {
        let path = format!("/bindings/{}", pointer(uses));
        if request.provider.trim().is_empty() {
            issues.push(Issue::new(
                path.clone(),
                "flow.bindings",
                "provider 不能为空",
            ));
        }
        if !requirements.contains(uses) {
            issues.push(Issue::new(
                path,
                "flow.bindings",
                format!("固定 bindings 里的 {uses} 不是文档里的 uses"),
            ));
        }
    }
    for uses in &requirements {
        if !bindings.0.contains_key(uses) {
            issues.push(Issue::new(
                "/bindings",
                "flow.bindings",
                format!("固定 bindings 缺少 {uses}"),
            ));
        }
    }
}

fn pointer(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

#[cfg(test)]
mod tests {
    use crate::flow::validate;
    use serde_json::json;

    fn flow(bindings: &serde_json::Value) -> serde_json::Value {
        json!({
            "ir": "flow/2.0",
            "id": "fixed",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "bindings": bindings,
            "graph": {
                "nodes": [{"id": "call", "kind": "task", "uses": "echo@1"}],
                "edges": []
            }
        })
    }

    #[test]
    fn fixed_bindings_must_cover_exactly_the_uses() {
        validate::parse(flow(&json!({"echo@1": {"provider": "app-a"}}))).expect("valid fixed");
        let issues = validate::parse(flow(&json!({}))).expect_err("missing binding");
        assert!(issues.iter().any(|issue| issue.code == "flow.bindings"));
        let issues = validate::parse(flow(&json!({
            "echo@1": {"provider": "app-a"},
            "other@1": {"provider": "app-a"}
        })))
        .expect_err("extra binding");
        assert!(issues.iter().any(|issue| issue.code == "flow.bindings"));
        let issues = validate::parse(flow(&json!({"echo@1": {"provider": " "}})))
            .expect_err("blank provider");
        assert!(issues.iter().any(|issue| issue.code == "flow.bindings"));
    }
}
