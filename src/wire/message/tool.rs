//! MCP `tools/call` result 的投影：能力值 / 工具错误。
//!
//! 槽把插件的 MCP `result` 信封原样转交；宿主内部的值消费方用这里同一条规则
//! 解码（#612、#620）。这是协议解码：没有 IO、不认识 registry 或具体 face。

use serde_json::Value;

/// 一次 `tools/call` 结果投影后的三种去向。
#[derive(Debug, Clone, PartialEq)]
pub enum ToolReply {
    /// 结果携带的能力值。
    Value(Value),
    /// `isError: true`；`None` 表示插件没给可展示的错误文本。
    Error(Option<String>),
    /// 不是 MCP `tools/call` 结果；调用方保留原值。
    Raw,
}

/// 把插件 `tools/call` 结果投影成能力值、工具错误，或「不是信封」。
pub fn tools_call_result(result: &Value) -> ToolReply {
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return ToolReply::Error(error_text(result));
    }
    match payload(result) {
        Some(value) => ToolReply::Value(value),
        None => ToolReply::Raw,
    }
}

/// [`ToolReply`] 的消费版本：`Raw` 携带原值，供调用方不再需要输入时避免克隆。
#[derive(Debug, Clone, PartialEq)]
pub enum OwnedToolReply {
    Value(Value),
    Error(Option<String>),
    Raw(Value),
}

/// 与 [`tools_call_result`] 同一规则，但消费输入值：调用方不再需要原值时
/// 避免再克隆一份能力值。
pub fn tools_call_result_owned(result: Value) -> OwnedToolReply {
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        return OwnedToolReply::Error(error_text(&result));
    }
    match payload_owned(result) {
        Ok(value) => OwnedToolReply::Value(value),
        Err(original) => OwnedToolReply::Raw(original),
    }
}

/// `isError: true` 时取 content 里的文本；多个 text 块按换行拼接。
fn error_text(result: &Value) -> Option<String> {
    let text = result
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    (!text.is_empty()).then_some(text)
}

/// 能力值本身：`structuredContent` 优先（物化 blob 引用落在这里）；单个 text
/// 块能解析成 JSON 就给值、否则给字符串；多块保留为 `{"content":[…]}`；空结果
/// 是 `null`。不是工具结果时返回 `None`。
fn payload(result: &Value) -> Option<Value> {
    if let Some(structured) = result
        .get("structuredContent")
        .filter(|value| !value.is_null())
    {
        return Some(structured.clone());
    }
    let blocks = result.get("content")?.as_array()?;
    match blocks.as_slice() {
        [] => Some(Value::Null),
        [block] if block.get("type").and_then(Value::as_str) == Some("text") => {
            let text = block.get("text").and_then(Value::as_str)?;
            Some(serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string())))
        }
        _ => Some(serde_json::json!({ "content": blocks })),
    }
}

/// [`payload`] 的消费版本；不是信封时把原值原样还回去。
fn payload_owned(mut result: Value) -> Result<Value, Value> {
    let Some(object) = result.as_object_mut() else {
        return Err(result);
    };
    if object
        .get("structuredContent")
        .is_some_and(|value| !value.is_null())
    {
        return Ok(object
            .remove("structuredContent")
            .expect("structuredContent was checked above"));
    }
    let Some(content) = object.remove("content") else {
        return Err(result);
    };
    let Value::Array(blocks) = content else {
        object.insert("content".to_string(), content);
        return Err(result);
    };
    if let [block] = blocks.as_slice() {
        if block.get("type").and_then(Value::as_str) == Some("text") {
            if let Some(text) = block.get("text").and_then(Value::as_str) {
                return Ok(
                    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
                );
            }
            object.insert("content".to_string(), Value::Array(blocks));
            return Err(result);
        }
    }
    if blocks.is_empty() {
        Ok(Value::Null)
    } else {
        Ok(serde_json::json!({ "content": blocks }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_text_block_carrying_json_becomes_the_value() {
        let result =
            json!({"content":[{"type":"text","text":"{\"items\":[1,2]}"}],"isError":false});
        assert_eq!(
            tools_call_result(&result),
            ToolReply::Value(json!({"items":[1,2]}))
        );
    }

    #[test]
    fn a_text_block_that_is_not_json_stays_a_string() {
        let result = json!({"content":[{"type":"text","text":"pong"}],"isError":false});
        assert_eq!(tools_call_result(&result), ToolReply::Value(json!("pong")));
    }

    #[test]
    fn structured_content_wins_over_the_text_block() {
        let result = json!({
            "content": [{"type":"text","text":"{\"ignored\":true}"}],
            "structuredContent": {"items":[3]},
            "isError": false
        });
        assert_eq!(
            tools_call_result(&result),
            ToolReply::Value(json!({"items":[3]}))
        );
    }

    #[test]
    fn a_materialized_blob_is_the_blob_reference() {
        let result = json!({
            "content": [
                {"type":"text","text":"blob b1"},
                {"type":"resource_link","uri":"svcd://blob/b1"}
            ],
            "structuredContent": {"$blob":"b1","size":4},
            "isError": false
        });
        assert_eq!(
            tools_call_result(&result),
            ToolReply::Value(json!({"$blob":"b1","size":4}))
        );
    }

    #[test]
    fn several_content_blocks_stay_one_content_array() {
        let result = json!({
            "content": [{"type":"text","text":"a"},{"type":"text","text":"b"}],
            "isError": false
        });
        assert_eq!(
            tools_call_result(&result),
            ToolReply::Value(
                json!({"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}]})
            )
        );
    }

    #[test]
    fn an_empty_result_is_null() {
        assert_eq!(
            tools_call_result(&json!({"content":[],"isError":false})),
            ToolReply::Value(Value::Null)
        );
    }

    #[test]
    fn an_error_result_is_a_tool_error() {
        let result = json!({
            "content": [{"type":"text","text":"disk full"}],
            "isError": true
        });
        assert_eq!(
            tools_call_result(&result),
            ToolReply::Error(Some("disk full".into()))
        );
    }

    #[test]
    fn an_error_without_text_has_no_detail() {
        assert_eq!(
            tools_call_result(&json!({"isError": true})),
            ToolReply::Error(None)
        );
    }

    #[test]
    fn a_multi_block_error_joins_every_text() {
        let result = json!({
            "content": [{"type":"text","text":"a"},{"type":"text","text":"b"}],
            "isError": true
        });
        assert_eq!(
            tools_call_result(&result),
            ToolReply::Error(Some("a\nb".into()))
        );
    }

    #[test]
    fn a_plain_value_is_not_an_envelope() {
        assert_eq!(tools_call_result(&json!({"version":"0.1"})), ToolReply::Raw);
    }

    #[test]
    fn the_consuming_projection_matches_the_borrowing_one() {
        let cases = [
            json!({"content":[{"type":"text","text":"{\"items\":[1,2]}"}],"isError":false}),
            json!({"content":[{"type":"text","text":"pong"}],"isError":false}),
            json!({
                "content": [{"type":"text","text":"{\"ignored\":true}"}],
                "structuredContent": {"items":[3]},
                "isError": false
            }),
            json!({"content":[{"type":"text","text":"a"},{"type":"text","text":"b"}],"isError":false}),
            json!({"content":[],"isError":false}),
            json!({"content":[{"type":"text","text":"disk full"}],"isError":true}),
            json!({"isError": true}),
            json!({"version":"0.1"}),
            json!({"structuredContent": null, "content": [{"type":"text","text":"ok"}]}),
        ];
        for result in cases {
            let expected = match tools_call_result(&result) {
                ToolReply::Value(value) => OwnedToolReply::Value(value),
                ToolReply::Error(detail) => OwnedToolReply::Error(detail),
                ToolReply::Raw => OwnedToolReply::Raw(result.clone()),
            };
            assert_eq!(tools_call_result_owned(result), expected);
        }
    }
}
