//! `flow stats` 的请求与渲染。

use super::*;
pub(super) fn stats(
    config: &Config,
    flow: Option<&str>,
    since_secs: Option<u64>,
    json: bool,
) -> i32 {
    let mut params = json!({});
    if let Some(flow) = flow {
        params["flow"] = json!(flow);
    }
    if let Some(secs) = since_secs {
        params["since_secs"] = json!(secs);
    }
    let result = match request(config, "flow.stats", params) {
        Ok(result) => result,
        Err(code) => return code,
    };
    if json {
        match serde_json::to_string_pretty(&result) {
            Ok(text) => println!("{text}"),
            Err(error) => {
                eprintln!("flow: cannot render stats: {error}");
                return EXIT_SERVICE_ERROR;
            }
        }
        return EXIT_OK;
    }
    print!("{}", render_stats(&result));
    EXIT_OK
}

/// 文本表：每 flow 一行，再每 target 一行；空窗口给出明确提示。
pub(super) fn render_stats(result: &Value) -> String {
    let runs = result
        .pointer("/window/runs")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if runs == 0 {
        return "no flow runs in the window\n".to_string();
    }
    let mut out = String::new();
    out.push_str("FLOW\tRUNS\tOK\tFAIL\tCANCELLED\tAVG_MS\tP95_MS\tSTEPS\n");
    if let Some(flows) = result.get("flows").and_then(Value::as_array) {
        for flow in flows {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                text(flow, "flow"),
                number(flow, "runs"),
                number(flow, "succeeded"),
                number(flow, "failed"),
                number(flow, "cancelled"),
                number(flow, "avg_ms"),
                number(flow, "p95_ms"),
                number(flow, "steps"),
            ));
        }
    }
    out.push_str("\nTARGET\tCALLS\tFAILED\tAVG_MS\tMAX_MS\tRETRIES\n");
    if let Some(targets) = result.get("targets").and_then(Value::as_array) {
        for target in targets {
            out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\t{}\n",
                text(target, "target"),
                number(target, "calls"),
                number(target, "failed"),
                number(target, "avg_ms"),
                number(target, "max_ms"),
                number(target, "retries"),
            ));
        }
    }
    out
}
