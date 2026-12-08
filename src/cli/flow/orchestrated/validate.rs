//! `flow validate` 的请求、估算渲染与校验打印。

use super::*;
use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::validate::Issue;
use crate::platform::profile::DeploymentCaps;
pub(super) fn validate(config: &Config, path: &str, estimate: bool, json: bool) -> i32 {
    let definition = match read_definition(path) {
        Ok(definition) => definition,
        Err(code) => return code,
    };
    if let Some(code) = validate_v4(&definition, config, estimate, json) {
        return code;
    }
    let method = if estimate {
        "flow.estimate"
    } else {
        "flow.validate"
    };
    let result = match request(config, method, json!({ "definition": definition })) {
        Ok(result) => result,
        Err(code) => return code,
    };
    if json {
        match serde_json::to_string_pretty(&result) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("flow: cannot render the result: {error}");
                return EXIT_SERVICE_ERROR;
            }
        }
        return if result.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            EXIT_OK
        } else {
            EXIT_SERVICE_ERROR
        };
    }
    if estimate {
        print!("{}", render_estimate(&result));
        return if result.get("ok").and_then(Value::as_bool).unwrap_or(false) {
            EXIT_OK
        } else {
            EXIT_SERVICE_ERROR
        };
    }
    print_validation(&result)
}

/// `flow/2.x` 文档在本地校验，不经过 daemon：daemon 的 `flow.validate` 目前
/// 只认 v1。CLI 名字仍是 `flow`，不新增 `flow4`。
fn validate_v4(definition: &Value, config: &Config, estimate: bool, json: bool) -> Option<i32> {
    if !is_v4(definition) {
        return None;
    }
    if estimate {
        eprintln!("flow: --estimate 暂不支持 flow/2.x");
        return Some(EXIT_USAGE);
    }
    match check_v4(definition.clone(), &config.deployment) {
        Ok((doc, plan)) => Some(print_plan(&doc, &plan, json)),
        Err(issues) => Some(print_issues(&issues, json)),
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

/// 预检文本：先列问题，再给规模、target 与预算。
pub(super) fn render_estimate(result: &Value) -> String {
    let mut out = String::new();
    if let Some(issues) = result.get("issues").and_then(Value::as_array) {
        for issue in issues {
            out.push_str(&format!(
                "{} {}: {}\n",
                text(issue, "level").to_uppercase(),
                text(issue, "code"),
                text(issue, "detail")
            ));
        }
    }
    let Some(scale) = result.get("scale").filter(|scale| !scale.is_null()) else {
        return out;
    };
    let exact = scale.get("exact").and_then(Value::as_bool).unwrap_or(false);
    let calls = if exact {
        format!("{}", number(scale, "calls_min"))
    } else {
        format!(
            "{}..{}",
            number(scale, "calls_min"),
            number(scale, "calls_max")
        )
    };
    out.push_str(&format!(
        "scale: {} steps, {} calls{}\n",
        number(scale, "steps"),
        calls,
        if exact { "" } else { " (unknown, bounds)" }
    ));
    for step in scale
        .get("per_step")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let note = step.get("note").and_then(Value::as_str);
        out.push_str(&format!(
            "  {} -> {}: {}{}\n",
            text(step, "id"),
            text(step, "target"),
            if step.get("exact").and_then(Value::as_bool).unwrap_or(false) {
                format!("{}", number(step, "min"))
            } else {
                format!("{}..{}", number(step, "min"), number(step, "max"))
            },
            note.map(|note| format!(" ({note})")).unwrap_or_default()
        ));
    }
    for target in result
        .get("targets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        out.push_str(&format!(
            "  target {}: exists={} running={} stream_ok={}\n",
            text(target, "target"),
            flag(target, "exists"),
            flag(target, "running"),
            flag(target, "stream_ok")
        ));
    }
    if let Some(budget) = result.get("budget").filter(|budget| !budget.is_null()) {
        out.push_str(&format!(
            "budget: inline <= {} bytes, blob_needed={}\n",
            number(budget, "inline_bytes_upper"),
            flag(budget, "blob_needed")
        ));
    }
    if result.get("ok").and_then(Value::as_bool).unwrap_or(false) {
        out.push_str("ok\n");
    }
    out
}

pub(super) fn print_validation(result: &Value) -> i32 {
    let ok = result.get("ok").and_then(Value::as_bool).unwrap_or(false);
    if ok {
        println!("ok");
        return EXIT_OK;
    }
    if let Some(issues) = result.get("issues").and_then(Value::as_array) {
        for issue in issues {
            println!("{}: {}", text(issue, "code"), text(issue, "detail"));
        }
    }
    EXIT_SERVICE_ERROR
}

pub(super) fn flag(value: &Value, key: &str) -> &'static str {
    if value.get(key).and_then(Value::as_bool).unwrap_or(false) {
        "yes"
    } else {
        "no"
    }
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
    fn v1_documents_stay_with_the_daemon() {
        assert!(!is_v4(&json!({"ir": "flow/1.9"})));
        assert!(is_v4(&definition()));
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
    fn an_edge_deployment_rejects_a_document_above_its_caps() {
        use crate::platform::profile::{Caps, DeploymentProfile};
        let edge = DeploymentCaps::new(
            DeploymentProfile::Edge,
            Caps::table(DeploymentProfile::Edge),
        );
        let mut value = definition();
        value["contract"]["limits"] = json!({"max_nodes": 100});
        let issues = check_v4(value, &edge).expect_err("issues");
        assert!(issues.iter().any(|issue| issue.code == "flow.limit.nodes"));
    }
}
