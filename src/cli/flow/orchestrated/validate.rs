//! `flow validate` 的请求、估算渲染与校验打印。

use super::*;
pub(super) fn validate(config: &Config, path: &str, estimate: bool, json: bool) -> i32 {
    let definition = match read_definition(path) {
        Ok(definition) => definition,
        Err(code) => return code,
    };
    #[cfg(feature = "flow-v4")]
    if let Some(code) = validate_v4(&definition, estimate, json) {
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
#[cfg(feature = "flow-v4")]
fn validate_v4(definition: &Value, estimate: bool, json: bool) -> Option<i32> {
    let ir = definition.get("ir")?.as_str()?;
    if !ir.starts_with("flow/2.") {
        return None;
    }
    if estimate {
        eprintln!("flow: --estimate 暂不支持 flow/2.x");
        return Some(EXIT_USAGE);
    }
    match crate::flow::validate::parse(definition.clone()) {
        Ok(doc) => match crate::flow::compile::compile(&doc) {
            Ok(plan) => {
                if json {
                    let out = json!({"ok": true, "ir": doc.ir, "plan": plan});
                    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                } else {
                    println!("ok");
                }
                Some(EXIT_OK)
            }
            Err(issues) => {
                if json {
                    let out = json!({"ok": false, "issues": issues});
                    println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
                } else {
                    for issue in issues {
                        println!("{}: {} ({})", issue.code, issue.detail, issue.path);
                    }
                }
                Some(EXIT_SERVICE_ERROR)
            }
        },
        Err(issues) => {
            if json {
                let out = json!({"ok": false, "issues": issues});
                println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            } else {
                for issue in issues {
                    println!("{}: {} ({})", issue.code, issue.detail, issue.path);
                }
            }
            Some(EXIT_SERVICE_ERROR)
        }
    }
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
