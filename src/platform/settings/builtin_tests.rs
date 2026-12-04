//! Builtin `file` / `script` settings tests. Split out to keep `settings.rs`
//! inside the source budget.

use super::parse;
use std::path::Path;

#[test]
fn file_roots_are_absolute_and_comma_separated() {
    let a = std::env::temp_dir().join("svcd-roots-a");
    let b = std::env::temp_dir().join("svcd-roots-b");
    let text = format!("file_roots = {},{}\n", a.display(), b.display());
    let settings = parse(&text, Path::new(".")).expect("absolute roots");
    assert_eq!(settings.file_roots, Some(vec![a, b]));

    let error = parse("file_roots = relative/path\n", Path::new("."))
        .expect_err("relative roots are rejected");
    assert!(error.contains("absolute"), "{error}");
}

#[test]
fn script_allow_requires_absolute_paths() {
    let a = std::env::temp_dir().join("svcd-script-a");
    let text = format!("script_allow = {}\n", a.display());
    let settings = parse(&text, Path::new(".")).expect("absolute path");
    assert_eq!(settings.script_allow, Some(vec![a]));

    let error = parse("script_allow = python3\n", Path::new("."))
        .expect_err("relative path is rejected");
    assert!(error.contains("absolute"), "{error}");
}
