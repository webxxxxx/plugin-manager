//! `flow.retention` 与 step 级 `retention` 的解析（#694/#695）。
//!
//! 这里是加载期词汇：值非法、未知字段、`loop_items` 挂在非 loop step 上都是
//! 加载错误。运行期如何解析覆盖顺序见 `orchestrate::ops::run::retention`。

use serde_json::Value;

use super::Error;
use crate::orchestrate::model::Retention;
use crate::platform::settings::{LoopItems, StepOutput};

/// retention 对象：流级与 step 级共用；`field` 是错误信息里的完整路径。
pub(crate) fn parse_retention(value: Option<&Value>, field: &str) -> Result<Retention, Error> {
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(Retention::default());
    };
    let object = value
        .as_object()
        .ok_or_else(|| Error::schema(format!("{field} must be an object")))?;
    for key in object.keys() {
        if key != "loop_items" && key != "step_output" {
            return Err(Error::schema(format!("unknown {field} field \"{key}\"")));
        }
    }
    Ok(Retention {
        loop_items: parse_loop_items(object.get("loop_items"), &format!("{field}.loop_items"))?,
        step_output: parse_step_output(object.get("step_output"), &format!("{field}.step_output"))?,
    })
}

pub(crate) fn parse_loop_items(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<LoopItems>, Error> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => LoopItems::parse(text)
            .map(Some)
            .ok_or_else(|| Error::schema(format!("{field} must be all | failed | none"))),
        Some(_) => Err(Error::schema(format!(
            "{field} must be a string: all | failed | none"
        ))),
    }
}

pub(crate) fn parse_step_output(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<StepOutput>, Error> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => StepOutput::parse(text)
            .map(Some)
            .ok_or_else(|| Error::schema(format!("{field} must be keep | drop"))),
        Some(_) => Err(Error::schema(format!(
            "{field} must be a string: keep | drop"
        ))),
    }
}
