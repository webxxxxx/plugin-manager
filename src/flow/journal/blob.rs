//! run 的输出 blob（#798，ADR-0065 §12）。
//!
//! 大对象先进内容寻址存储：`<journal-root>/<run>/blobs/<64 hex>`，事件与 run
//! 视图只带 `sha256:` 引用 + preview。写是「临时文件 + rename」；同一内容只有
//! 一份。读端先校验引用形状，再看文件是否存在、字节数与 JSON 是否对得上——
//! 任何一步失败都 fail closed，不能退回 preview 当完整值用。
//!
//! 归属是 run 目录：删除/清空 run 时连同 `blobs/` 一起删，不做跨 run GC。

use std::fs;
use std::io;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::flow::event::{blob_hex, BlobRef};

use super::{valid_run_id, Error, JournalStore};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

impl JournalStore {
    /// `<journal-root>/<run>`：这条 run 的 blob 归属目录。
    fn run_dir(&self, run: &str) -> std::path::PathBuf {
        self.root().join(run)
    }

    /// `<journal-root>/<run>/blobs`。
    fn blob_dir(&self, run: &str) -> std::path::PathBuf {
        self.run_dir(run).join("blobs")
    }

    /// 写入一条内容寻址的 blob，返回 `sha256:<hex>`；同一内容重复写入只有一份。
    pub fn put_blob(&self, run: &str, bytes: &[u8]) -> Result<String, Error> {
        valid_run_id(run)?;
        let dir = self.blob_dir(run);
        fs::create_dir_all(&dir)?;
        let hex = sha256_hex(bytes);
        let path = dir.join(&hex);
        if !path.exists() {
            let tmp = dir.join(format!(
                "{hex}.{}.{}.tmp",
                std::process::id(),
                TMP_SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::write(&tmp, bytes)?;
            if let Err(error) = fs::rename(&tmp, &path) {
                let _ = fs::remove_file(&tmp);
                return Err(error.into());
            }
        }
        Ok(format!("sha256:{hex}"))
    }

    /// 读回一条 blob 的原始字节；id 形状不对、文件缺失或读写失败都返回错误。
    pub fn read_blob(&self, run: &str, id: &str) -> Result<Vec<u8>, Error> {
        valid_run_id(run)?;
        let hex = blob_hex(id)
            .ok_or_else(|| Error::InvalidBlobId(id.to_string()))?
            .to_ascii_lowercase();
        match fs::read(self.blob_dir(run).join(hex)) {
            Ok(bytes) => Ok(bytes),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(Error::NoBlob {
                run: run.to_string(),
                id: id.to_string(),
            }),
            Err(error) => Err(error.into()),
        }
    }

    /// 读回并解析一条输出 blob；`BlobRef.bytes` 与实际字节数不符按损坏处理。
    pub fn read_blob_value(&self, run: &str, blob: &BlobRef) -> Result<Value, Error> {
        let bytes = self.read_blob(run, &blob.id)?;
        if bytes.len() != blob.bytes {
            return Err(Error::Blob {
                id: blob.id.clone(),
                detail: format!("引用 {} 字节，文件实际 {} 字节", blob.bytes, bytes.len()),
            });
        }
        serde_json::from_slice(&bytes).map_err(|error| Error::Blob {
            id: blob.id.clone(),
            detail: format!("不是合法 JSON: {error}"),
        })
    }

    /// 删除这条 run 的 blob 目录（连同空的 run 目录）；返回是否删掉了东西。
    pub(super) fn remove_blobs(&self, run: &str) -> Result<bool, Error> {
        let blobs = self.blob_dir(run);
        let removed = match fs::remove_dir_all(&blobs) {
            Ok(()) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        // run 目录只放 blobs/；删空后一起收掉，不留下空壳。
        let _ = fs::remove_dir(self.run_dir(run));
        Ok(removed)
    }
}

/// 内容寻址的 hex：`sha256` 的小写 64 位十六进制。
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
