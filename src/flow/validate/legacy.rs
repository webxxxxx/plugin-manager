//! v1 文档的明确拒绝（#726 之后仓库只剩 `flow/2.0`）。
//!
//! 不转换、不静默升级：旧文件只能被重写成 `flow/2.0`。单独成文件是为了
//! 让 [`super::parse`] 的校验主流程留在预算内。

use serde_json::Value;

use super::Issue;

/// v1 文档（没有 `ir`）与 `flow/1.x` 在这里明确拒绝：
/// 不转换、不静默升级。旧文件只能被重写成 `flow/2.0`。
pub(super) fn legacy(value: &Value) -> Option<Issue> {
    let object = value.as_object()?;
    match object.get("ir") {
        Some(Value::String(ir)) if ir.starts_with("flow/2.") => None,
        Some(Value::String(ir)) => Some(Issue::new(
            "/ir",
            "flow.ir",
            format!("只支持 flow/2.0，收到 {ir}；v1 文档不迁移"),
        )),
        Some(_) => Some(Issue::new("/ir", "flow.ir", "ir 必须是字符串")),
        None if object.contains_key("steps") => Some(Issue::new(
            "/ir",
            "flow.ir",
            "v1 文档不再支持：只接受 flow/2.0，不转换、不迁移",
        )),
        None => Some(Issue::new(
            "/ir",
            "flow.ir",
            "缺少 ir：只接受 flow/2.0；v1 文档不再支持",
        )),
    }
}
