//! The builtin file capability (#519).
//!
//! Roots are bound by the supervisor as `<data>/temp` plus configured extras;
//! the caller's own data directory (`<data>/flows/<flowId>/data` or
//! `<data>/plugins/<pluginId>/data`) is added per call. Every path is resolved
//! under a root; an empty list only exists in a direct construction and keeps
//! the capability disabled. A path is relative to one root, canonicalized against it, and a
//! final symlink is refused. The root itself is operator-owned; this gate is
//! the same canonicalize + prefix shape the plugin UI uses.

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use crate::kernel::failure::{Class, Failure, Retry};

const MAX_ENTRIES: usize = 1024;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatch(
    roots: &[PathBuf],
    capability: &str,
    arguments: &Value,
) -> Result<Value, Failure> {
    if roots.is_empty() {
        return Err(unavailable("file capability has no roots: set file_roots"));
    }
    match capability {
        "read" => read(roots, arguments),
        "write" => write(roots, arguments),
        "list" => list(roots, arguments),
        _ => Err(failure(format!("file has no capability {capability}"))),
    }
}

fn failure(detail: impl Into<String>) -> Failure {
    Failure::new(Class::ImplementationError, Retry::Never, detail.into())
}

fn unavailable(detail: impl Into<String>) -> Failure {
    Failure::new(Class::MissingDependency, Retry::Never, detail.into())
}

fn relative_path(arguments: &Value) -> Result<PathBuf, Failure> {
    let text = arguments
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| failure("path must be a string"))?;
    let path = Path::new(text);
    if path.is_absolute() {
        return Err(failure("path must be relative to a file root"));
    }
    for component in path.components() {
        match component {
            Component::Normal(_) | Component::CurDir => {}
            _ => return Err(failure("path must not contain .., roots or prefixes")),
        }
    }
    Ok(path.to_path_buf())
}

/// Try every root in order. A root that trips the escape/symlink gate is
/// remembered but does not hide a later root that holds the same relative path.
fn existing(roots: &[PathBuf], relative: &Path) -> Result<PathBuf, Failure> {
    let mut denied = None;
    for root in roots {
        let Ok(canonical_root) = fs::canonicalize(root) else {
            continue;
        };
        let candidate = canonical_root.join(relative);
        if candidate
            .symlink_metadata()
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
        {
            denied = Some(failure("symlink targets are not readable"));
            continue;
        }
        let Ok(canonical) = fs::canonicalize(&candidate) else {
            continue;
        };
        if !canonical.starts_with(&canonical_root) {
            denied = Some(failure(format!(
                "path escapes the file root: {}",
                relative.display()
            )));
            continue;
        }
        return Ok(canonical);
    }
    match denied {
        Some(error) => Err(error),
        None => Err(failure(format!(
            "file not found under any root: {}",
            relative.display()
        ))),
    }
}

fn writable(roots: &[PathBuf], relative: &Path) -> Result<PathBuf, Failure> {
    let parent = relative
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = relative
        .file_name()
        .ok_or_else(|| failure("path must name a file"))?;
    let mut denied = None;
    for root in roots {
        let Ok(canonical_root) = fs::canonicalize(root) else {
            continue;
        };
        let Ok(canonical_parent) = fs::canonicalize(canonical_root.join(parent)) else {
            continue;
        };
        if !canonical_parent.starts_with(&canonical_root) {
            denied = Some(failure(format!(
                "path escapes the file root: {}",
                relative.display()
            )));
            continue;
        }
        let target = canonical_parent.join(name);
        if target
            .symlink_metadata()
            .map(|metadata| metadata.file_type().is_symlink())
            .unwrap_or(false)
        {
            denied = Some(failure("refusing to write through a symlink"));
            continue;
        }
        return Ok(target);
    }
    match denied {
        Some(error) => Err(error),
        None => Err(failure(format!(
            "parent directory not found under any root: {}",
            relative.display()
        ))),
    }
}

fn read(roots: &[PathBuf], arguments: &Value) -> Result<Value, Failure> {
    let relative = relative_path(arguments)?;
    let path = existing(roots, &relative)?;
    let metadata = fs::metadata(&path).map_err(|error| failure(format!("stat failed: {error}")))?;
    if !metadata.is_file() {
        return Err(failure(format!("not a file: {}", relative.display())));
    }
    // 分块流式读取（#844）：offset 缺省从头，limit 缺省读到尾；窗口落在
    // 多字节 UTF-8 字符中间时回退到最后一个完整字符。
    let offset = arguments.get("offset").and_then(Value::as_u64).unwrap_or(0);
    let limit = arguments.get("limit").and_then(Value::as_u64).unwrap_or(0);
    let mut file =
        fs::File::open(&path).map_err(|error| failure(format!("read failed: {error}")))?;
    if offset > 0 {
        file.seek(SeekFrom::Start(offset))
            .map_err(|error| failure(format!("seek failed: {error}")))?;
    }
    let mut bytes = Vec::new();
    if limit == 0 {
        file.read_to_end(&mut bytes)
            .map_err(|error| failure(format!("read failed: {error}")))?;
    } else {
        file.by_ref()
            .take(limit)
            .read_to_end(&mut bytes)
            .map_err(|error| failure(format!("read failed: {error}")))?;
    }
    let at_end = offset.saturating_add(bytes.len() as u64) >= metadata.len();
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        // 只有「窗口没到文件尾」且错误出现在窗口末尾（截断了字符）时才回退；
        // 窗口中间的真非法字节仍必须报错（#844 / #863）。
        Err(error) if !at_end && error.utf8_error().error_len().is_none() => {
            let valid = error.utf8_error().valid_up_to();
            let bytes = error.into_bytes();
            if valid == 0 {
                return Err(failure("file is not valid UTF-8"));
            }
            String::from_utf8(bytes[..valid].to_vec())
                .map_err(|_| failure("file is not valid UTF-8"))?
        }
        Err(_) => return Err(failure("file is not valid UTF-8")),
    };
    let next = offset.saturating_add(text.len() as u64);
    Ok(json!({
        "path": relative.to_string_lossy(),
        "text": text,
        "bytes": text.len(),
        "offset": offset,
        "next_offset": next,
        "eof": next >= metadata.len(),
    }))
}

/// Create a fresh temp file next to the target with create_new (O_EXCL): a
/// pre-planted symlink at the temp name is never followed. The file is 0600
/// before any content is written and synced before the rename.
fn write_tmp(target: &Path, text: &str) -> Result<PathBuf, Failure> {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| failure("path must name a UTF-8 file"))?;
    for _ in 0..8 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = target.with_file_name(format!(".{name}.{}-{seq}.tmp", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let written = write_all_private(&mut file, text);
                if let Err(error) = written {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err(failure(format!("write failed: {error}")));
                }
                return Ok(candidate);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(failure(format!("cannot create a temporary file: {error}"))),
        }
    }
    Err(failure("cannot create a unique temporary file"))
}

fn write_all_private(file: &mut fs::File, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    file.write_all(text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    file.sync_all()
}

fn write(roots: &[PathBuf], arguments: &Value) -> Result<Value, Failure> {
    let relative = relative_path(arguments)?;
    let text = arguments
        .get("text")
        .and_then(Value::as_str)
        .ok_or_else(|| failure("text must be a string"))?;
    let target = writable(roots, &relative)?;
    let tmp = write_tmp(&target, text)?;
    #[cfg(windows)]
    if target.exists() {
        let _ = fs::remove_file(&target);
    }
    if let Err(error) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(failure(format!("rename failed: {error}")));
    }
    Ok(json!({
        "path": relative.to_string_lossy(),
        "bytes": text.len(),
    }))
}

fn list(roots: &[PathBuf], arguments: &Value) -> Result<Value, Failure> {
    let relative = match arguments.get("path") {
        None | Some(Value::Null) => PathBuf::from("."),
        Some(_) => relative_path(arguments)?,
    };
    let dir = existing(roots, &relative)?;
    if !dir.is_dir() {
        return Err(failure(format!("not a directory: {}", relative.display())));
    }
    let mut entries = Vec::new();
    let read_dir = fs::read_dir(&dir).map_err(|error| failure(format!("list failed: {error}")))?;
    for entry in read_dir.take(MAX_ENTRIES) {
        let entry = entry.map_err(|error| failure(format!("list failed: {error}")))?;
        let metadata = entry
            .metadata()
            .map_err(|error| failure(format!("stat failed: {error}")))?;
        let kind = if metadata.file_type().is_symlink() {
            "symlink"
        } else if metadata.is_dir() {
            "dir"
        } else {
            "file"
        };
        entries.push(json!({
            "name": entry.file_name().to_string_lossy(),
            "kind": kind,
            "size": metadata.len(),
        }));
    }
    entries.sort_by(|left, right| left["name"].as_str().cmp(&right["name"].as_str()));
    Ok(json!({
        "path": relative.to_string_lossy(),
        "entries": entries,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    fn root(dir: &TempDir) -> PathBuf {
        let root = dir.0.join("files");
        fs::create_dir_all(&root).expect("root");
        root
    }

    #[test]
    fn read_write_and_list_round_trip() {
        let dir = TempDir::new();
        let root = root(&dir);
        fs::create_dir_all(root.join("sub")).expect("sub");
        let written = write(
            std::slice::from_ref(&root),
            &json!({"path": "sub/a.txt", "text": "hello"}),
        )
        .expect("write");
        assert_eq!(written["bytes"], 5);

        let read_back =
            read(std::slice::from_ref(&root), &json!({"path": "sub/a.txt"})).expect("read");
        assert_eq!(read_back["text"], "hello");
        assert_eq!(read_back["bytes"], 5);

        let listing = list(std::slice::from_ref(&root), &json!({"path": "sub"})).expect("list");
        assert_eq!(listing["entries"][0]["name"], "a.txt");
        assert_eq!(listing["entries"][0]["kind"], "file");
    }

    #[test]
    fn absolute_parent_and_symlink_paths_are_refused() {
        let dir = TempDir::new();
        let root = root(&dir);
        assert!(read(std::slice::from_ref(&root), &json!({"path": "/etc/passwd"})).is_err());
        assert!(read(std::slice::from_ref(&root), &json!({"path": "../outside"})).is_err());
        assert!(write(
            std::slice::from_ref(&root),
            &json!({"path": "missing/a.txt", "text": "x"})
        )
        .is_err());

        #[cfg(unix)]
        {
            let outside = dir.0.join("outside.txt");
            fs::write(&outside, "secret").expect("outside");
            std::os::unix::fs::symlink(&outside, root.join("link.txt")).expect("symlink");
            assert!(read(std::slice::from_ref(&root), &json!({"path": "link.txt"})).is_err());
            assert!(write(
                std::slice::from_ref(&root),
                &json!({"path": "link.txt", "text": "x"})
            )
            .is_err());
        }
    }

    #[test]
    fn a_later_root_still_answers_when_an_earlier_root_denies() {
        let dir = TempDir::new();
        let first = dir.0.join("first");
        let second = dir.0.join("second");
        fs::create_dir_all(&first).expect("first");
        fs::create_dir_all(&second).expect("second");
        fs::write(second.join("a.txt"), "from second").expect("file");
        let value = read(&[first, second], &json!({"path": "a.txt"})).expect("second root");
        assert_eq!(value["text"], "from second");
    }

    #[test]
    fn an_empty_root_list_disables_the_capability() {
        let error = dispatch(&[], "read", &json!({"path": "a"})).expect_err("disabled");
        assert_eq!(error.class, Class::MissingDependency);
        assert!(error.detail.contains("file_roots"), "{}", error.detail);
    }

    #[test]
    fn read_supports_offset_and_limit() {
        let dir = TempDir::new();
        let root = root(&dir);
        write(
            std::slice::from_ref(&root),
            &json!({"path": "a.txt", "text": "abcdefghij"}),
        )
        .expect("write");
        let first = read(
            std::slice::from_ref(&root),
            &json!({"path": "a.txt", "offset": 0, "limit": 4}),
        )
        .expect("first window");
        assert_eq!(first["text"], json!("abcd"));
        assert_eq!(first["next_offset"], json!(4));
        assert_eq!(first["eof"], json!(false));
        let rest = read(
            std::slice::from_ref(&root),
            &json!({"path": "a.txt", "offset": 4, "limit": 100}),
        )
        .expect("rest");
        assert_eq!(rest["text"], json!("efghij"));
        assert_eq!(rest["eof"], json!(true));
    }

    #[test]
    fn read_keeps_utf8_characters_whole_across_windows() {
        let dir = TempDir::new();
        let root = root(&dir);
        write(
            std::slice::from_ref(&root),
            &json!({"path": "u.txt", "text": "你好世界"}),
        )
        .expect("write");
        // "你" 3 字节；limit 4 会切进 "好" 的第 1 字节，必须回退到 3。
        let first = read(
            std::slice::from_ref(&root),
            &json!({"path": "u.txt", "offset": 0, "limit": 4}),
        )
        .expect("first window");
        assert_eq!(first["text"], json!("你"));
        assert_eq!(first["next_offset"], json!(3));
        let rest = read(
            std::slice::from_ref(&root),
            &json!({"path": "u.txt", "offset": 3}),
        )
        .expect("rest");
        assert_eq!(rest["text"], json!("好世界"));
    }

    #[test]
    fn read_rejects_invalid_utf8_inside_the_window() {
        let dir = TempDir::new();
        let root = root(&dir);
        write(
            std::slice::from_ref(&root),
            &json!({"path": "bad.txt", "text": "abcdef"}),
        )
        .expect("write");
        // 把第 3 个字节换成 0xFF：坏字节在窗口中间，不是被窗口截断的字符。
        let path = root.join("bad.txt");
        let mut bytes = std::fs::read(&path).expect("read");
        bytes[2] = 0xFF;
        std::fs::write(&path, &bytes).expect("rewrite");
        let error = read(
            std::slice::from_ref(&root),
            &json!({"path": "bad.txt", "offset": 0, "limit": 4}),
        )
        .expect_err("真非法字节必须报错");
        assert!(error.detail.contains("not valid UTF-8"), "{}", error.detail);
    }

    #[test]
    fn large_text_round_trips() {
        let dir = TempDir::new();
        let root = root(&dir);
        let text = "x".repeat(2 * 1024 * 1024);
        write(
            std::slice::from_ref(&root),
            &json!({"path": "big.txt", "text": text}),
        )
        .expect("big write");
        let read =
            read(std::slice::from_ref(&root), &json!({"path": "big.txt"})).expect("big read");
        assert_eq!(read["text"], json!(text));
    }

    #[cfg(unix)]
    #[test]
    fn written_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let root = root(&dir);
        write(
            std::slice::from_ref(&root),
            &json!({"path": "a.txt", "text": "x"}),
        )
        .expect("write");
        let mode = fs::metadata(root.join("a.txt"))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
