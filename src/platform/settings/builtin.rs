//! Settings for the builtin `file` / `script` capabilities.
//!
//! The two services do not depend on the `flow` feature: they are registered
//! and configured in every build. The keys are the attachment the operator adds
//! to the caller data directories and `<data>/temp`.

use super::values::parse_paths;
use super::Settings;

/// Whether the parser should hand this key to the builtin parser.
pub(super) fn is_key(key: &str) -> bool {
    matches!(key, "file_roots" | "script_allow")
}

/// Parse one builtin key; `None` means "not mine".
pub(super) fn parse(
    settings: &mut Settings,
    key: &str,
    value: &str,
    index: usize,
) -> Option<Result<(), String>> {
    let result: Result<(), String> = match key {
        "file_roots" => {
            parse_paths(key, value, index).map(|roots| settings.file_roots = Some(roots))
        }
        "script_allow" => {
            parse_paths(key, value, index).map(|allow| settings.script_allow = Some(allow))
        }
        _ => return None,
    };
    Some(result)
}
