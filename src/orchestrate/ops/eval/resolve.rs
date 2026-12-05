//! 取值解析：指针 root 与路径遍历，从 `eval.rs` 拆出。
//!
//! 指针段在载入期由 `check::mapping::tokens` 切好并存在 `Expr::From` /
//! `Expr::Exists` 里；这里只遍历，不再 split/unescape。

use super::*;

pub(super) fn resolve<'a, 'v: 'a>(
    pointer: &str,
    tokens: &[String],
    scope: &Scope<'a, 'v>,
) -> Result<Resolved<'a>, EvalError> {
    let Some((root, rest)) = tokens.split_first() else {
        return Err(EvalError::missing(format!("\"{pointer}\": empty pointer")));
    };
    match root.as_str() {
        "input" => walk(scope.input, rest).map(Resolved::Borrowed),
        "const" => {
            let Some(name) = rest.first() else {
                return Err(EvalError::missing(format!(
                    "\"{pointer}\": /const needs a name"
                )));
            };
            let value = scope.consts.get(name).ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": unknown constant \"{name}\""))
            })?;
            walk(value, &rest[1..]).map(Resolved::Borrowed)
        }
        "steps" => {
            let Some(id) = rest.first() else {
                return Err(EvalError::missing(format!(
                    "\"{pointer}\": /steps needs a step id"
                )));
            };
            let view = (scope.steps)(id).ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": unknown step \"{id}\""))
            })?;
            steps_member(pointer, &view, &rest[1..])
        }
        "run" => {
            let value = scope.run.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /run is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "reply" => {
            let value = scope.reply.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /reply is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "acc" => {
            let value = scope.acc.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /acc is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "chunk" => {
            let value = scope.chunk.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /chunk is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "item" => {
            let value = scope.item.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /item is not in scope"))
            })?;
            walk(value, rest).map(Resolved::Borrowed)
        }
        "index" => {
            if !rest.is_empty() {
                return Err(EvalError::missing(format!(
                    "\"{pointer}\": /index has no children"
                )));
            }
            let index = scope.index.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": /index is not in scope"))
            })?;
            Ok(Resolved::Owned(json!(index)))
        }
        other => Err(EvalError::missing(format!(
            "\"{pointer}\": unknown pointer root \"{other}\""
        ))),
    }
}

fn steps_member<'a>(
    pointer: &str,
    view: &StepView<'a>,
    rest: &[String],
) -> Result<Resolved<'a>, EvalError> {
    let Some(member) = rest.first() else {
        let mut object = Map::new();
        object.insert("status".into(), json!(view.state.as_str()));
        if view.state == StepState::Failed {
            if let Some(class) = view.class {
                object.insert("class".into(), json!(class));
            }
        }
        if let Some(output) = view.output {
            object.insert("output".into(), output.clone());
        }
        return Ok(Resolved::Owned(Value::Object(object)));
    };
    match member.as_str() {
        "status" => {
            if rest.len() > 1 {
                return Err(EvalError::missing(format!(
                    "\"{pointer}\": status has no children"
                )));
            }
            Ok(Resolved::Owned(json!(view.state.as_str())))
        }
        "class" => match (view.class, rest.len()) {
            (Some(class), 1) => Ok(Resolved::Owned(json!(class))),
            _ => Err(EvalError::missing(format!(
                "\"{pointer}\": the step has no class"
            ))),
        },
        "output" => {
            let output = view.output.ok_or_else(|| {
                EvalError::missing(format!("\"{pointer}\": the step has no output"))
            })?;
            walk(output, &rest[1..]).map(Resolved::Borrowed)
        }
        other => Err(EvalError::missing(format!(
            "\"{pointer}\": step member \"{other}\" is not status/class/output"
        ))),
    }
}

fn walk<'a>(mut value: &'a Value, tokens: &[String]) -> Result<&'a Value, EvalError> {
    for token in tokens {
        match value {
            Value::Object(object) => {
                value = object.get(token).ok_or_else(|| {
                    EvalError::missing(format!("path segment \"{token}\" is missing"))
                })?;
            }
            Value::Array(items) => {
                let index = array_index(token).ok_or_else(|| {
                    EvalError::missing(format!("\"{token}\" is not an array index"))
                })?;
                value = items.get(index).ok_or_else(|| {
                    EvalError::missing(format!("array index {index} is out of bounds"))
                })?;
            }
            other => {
                return Err(EvalError::missing(format!(
                    "cannot descend into {} at \"{token}\"",
                    kind(other)
                )))
            }
        }
    }
    Ok(value)
}

/// RFC 6901 array indexes: `0` or digits without a leading zero.
fn array_index(token: &str) -> Option<usize> {
    if token == "0" {
        return Some(0);
    }
    if token.is_empty() || token.starts_with('0') || !token.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    token.parse().ok()
}
