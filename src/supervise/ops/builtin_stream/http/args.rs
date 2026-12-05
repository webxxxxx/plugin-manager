//! 参数边界与失败构造：从 `http.rs` 拆出，保持 700 行生产预算。

use super::*;

pub(crate) fn failure(detail: impl Into<String>) -> Failure {
    Failure::new(Class::ImplementationError, Retry::Never, detail.into())
}

/// Bounded integer argument; absent means the default.
pub(crate) fn integer_arg(
    arguments: &Value,
    name: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, Failure> {
    let Some(value) = arguments.get(name) else {
        return Ok(default);
    };
    let value = value
        .as_u64()
        .and_then(|value| usize::try_from(value).ok())
        .ok_or_else(|| failure(format!("{name} must be an integer")))?;
    if value < min || value > max {
        return Err(failure(format!("{name} must be between {min} and {max}")));
    }
    Ok(value)
}

pub(super) fn trim_line(line: &[u8]) -> &[u8] {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    line.strip_suffix(b"\r").unwrap_or(line)
}

pub(super) fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
