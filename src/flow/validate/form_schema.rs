//! human 与 wait 表单 schema 的共享子集校验（#951）。
//!
//! 校验规则只在 [`crate::flow::form`] 一份；这里把它的带路径错误投影成 flow
//! 校验 issue，让 `flow validate` / 保存定义在加载期就 fail-closed，而不是等
//! run 起点才报 `invalid_schema`。

use serde_json::Value;

use super::Issue;
use crate::flow::doc::{HumanNode, WaitFor, WaitNode};
use crate::flow::form;

pub(super) fn validate_human(human: &HumanNode, path: &str, issues: &mut Vec<Issue>) {
    validate_schema(
        &human.form.schema,
        &format!("{path}/form/schema"),
        "flow.human.form",
        issues,
    );
    if human.timeout_secs == Some(0) {
        issues.push(Issue::new(
            format!("{path}/timeout_secs"),
            "flow.human.timeout",
            "timeout_secs 必须大于 0",
        ));
    }
}

pub(super) fn validate_wait(wait: &WaitNode, path: &str, issues: &mut Vec<Issue>) {
    match &wait.wait_for {
        WaitFor::Duration { duration_ms } => {
            if *duration_ms == 0 {
                issues.push(Issue::new(
                    format!("{path}/for/duration_ms"),
                    "flow.wait.duration",
                    "duration_ms 必须大于 0",
                ));
            }
            if wait.form.is_some() {
                issues.push(Issue::new(
                    format!("{path}/form"),
                    "flow.wait.form",
                    "只有 for.signal 的 wait 可以声明 form.schema",
                ));
            }
        }
        WaitFor::Signal { signal } => {
            if signal.trim().is_empty() {
                issues.push(Issue::new(
                    format!("{path}/for/signal"),
                    "flow.wait.signal",
                    "signal 不能为空",
                ));
            }
            if let Some(form) = &wait.form {
                validate_schema(
                    &form.schema,
                    &format!("{path}/form/schema"),
                    "flow.wait.form",
                    issues,
                );
            }
        }
    }
}

fn validate_schema(schema: &Value, path: &str, code: &str, issues: &mut Vec<Issue>) {
    let Err(error) = form::check_schema(schema) else {
        return;
    };
    issues.push(Issue::new(
        format!("{path}{}", error.path),
        code,
        error.detail,
    ));
}
