//! `svcd.conf` 的块写入：从 `settings.rs` 拆出，保持单文件预算。

use super::*;
/// Replace or append one delimited block of a `svcd.conf` document.
///
/// Everything outside `begin`..`end` is preserved byte for byte, so the block
/// `svc config tune --write` owns can be re-written on every run and removed by
/// deleting its two marker lines. An unterminated block is an error: rewriting a
/// document whose structure cannot be trusted would lose the operator's edit.
pub fn upsert_block(path: &Path, begin: &str, end: &str, body: &str) -> Result<(), String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        // A host that never had a `svcd.conf` gets the block as its document.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("read {}: {}", path.display(), error)),
    };
    let mut output = String::with_capacity(text.len() + body.len() + 128);
    let mut inside = false;
    let mut wrote = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if inside {
            if trimmed == end {
                inside = false;
            }
            continue;
        }
        if trimmed == begin {
            output.push_str(&block(begin, end, body));
            wrote = true;
            inside = true;
            continue;
        }
        output.push_str(line);
        output.push('\n');
    }
    if inside {
        return Err(format!(
            "{}: the {:?} block has no {:?} line",
            path.display(),
            begin,
            end
        ));
    }
    if !wrote {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(&block(begin, end, body));
    }
    fs::write(path, output).map_err(|error| format!("write {}: {}", path.display(), error))
}

fn block(begin: &str, end: &str, body: &str) -> String {
    let mut out = String::with_capacity(body.len() + begin.len() + end.len() + 4);
    out.push_str(begin);
    out.push('\n');
    out.push_str(body);
    if !body.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(end);
    out.push('\n');
    out
}
