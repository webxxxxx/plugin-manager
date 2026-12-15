//! 上传暂存树携带的原始 `.spk` sha256 旁路元数据。
//!
//! `StagingInstaller` 在流式结束时写入，daemon 通过 RPC 重新打开暂存树时读出并
//! 删除；它不进入安装树，也不出现在 manifest 的 `files[]`。

use std::fs;
use std::path::Path;

use crate::kernel::failure::{Problem, ProblemError};

fn sidecar(root: &Path) -> std::path::PathBuf {
    root.join(crate::manage::model::manifest::STAGED_ARCHIVE_SHA256)
}

pub(super) fn write_staged_hash(root: &Path, hash: &str) -> Result<(), ProblemError> {
    let path = sidecar(root);
    fs::write(&path, hash.as_bytes())
        .map_err(|error| Problem::Internal.error(format!("write {}: {}", path.display(), error)))
}

pub(super) fn take_staged_hash(root: &Path) -> Result<Option<String>, ProblemError> {
    let path = sidecar(root);
    match fs::read_to_string(&path) {
        Ok(text) => {
            let hash = text.trim().to_string();
            let _ = fs::remove_file(&path);
            if hash.len() != 64
                || !hash
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            {
                return Err(Problem::Invalid.error("staged archive sha256 is malformed"));
            }
            Ok(Some(hash))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(Problem::Internal.error(format!("read {}: {}", path.display(), error))),
    }
}
