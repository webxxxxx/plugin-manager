//! run 的输出 blob（#798，ADR-0065 §12）。
//!
//! 大对象先进内容寻址存储：`<journal-root>/<run>/blobs/<64 hex>`，事件与 run
//! 视图只带 `sha256:` 引用 + preview。写走 journal 的原子替换（临时文件 →
//! fsync 文件 → rename → fsync 父目录）：引用会被 fsync 进事件，blob 本身也
//! 必须同样落盘，否则掉电后会留下悬空引用。同一内容只有一份。
//!
//! 读端先校验引用形状，再看文件是否存在、字节数与 JSON 是否对得上——任何一步
//! 失败都 fail closed，不能退回 preview 当完整值用。
//!
//! 归属是 run 目录：删除/清空 run 时连同 `blobs/` 一起删，不做跨 run GC；
//! 启动时清扫没有 journal 的孤儿 run 目录（旧删除顺序或掉电留下的空壳）。

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::PathBuf;

use serde_json::Value;

use crate::flow::event::{blob_hex, BlobRef};
use crate::platform::log::{record, Level};

use super::store::write_atomic;
use super::{valid_run_id, Error, JournalStore};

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
    ///
    /// 和 journal 的 meta/snapshot 共用 [`write_atomic`]：临时文件先 fsync，
    /// rename 后再 fsync 父目录，所以已引用的事件对应的 blob 一定已落盘。
    pub fn put_blob(&self, run: &str, bytes: &[u8]) -> Result<String, Error> {
        valid_run_id(run)?;
        let hex = sha256_hex(bytes);
        let path = self.blob_dir(run).join(&hex);
        if !path.exists() {
            write_atomic(&path, bytes)?;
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

    /// blob 的路径与元数据；校验规则与 [`JournalStore::read_blob`] 相同。
    ///
    /// face 的 blob 端点用它把文件交给流式下载设施，不再整块读进内存。
    pub fn blob_file(&self, run: &str, id: &str) -> Result<(PathBuf, fs::Metadata), Error> {
        valid_run_id(run)?;
        let hex = blob_hex(id)
            .ok_or_else(|| Error::InvalidBlobId(id.to_string()))?
            .to_ascii_lowercase();
        let path = self.blob_dir(run).join(hex);
        match fs::metadata(&path) {
            Ok(metadata) if metadata.is_file() => Ok((path, metadata)),
            Ok(_) => Err(Error::Blob {
                id: id.to_string(),
                detail: "不是普通文件".into(),
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Err(Error::NoBlob {
                run: run.to_string(),
                id: id.to_string(),
            }),
            Err(error) => Err(error.into()),
        }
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

    /// 清扫 journal 根下没有 journal 文件的 run 目录，返回被删掉的 run id。
    ///
    /// 旧删除顺序或掉电可能留下只有 `blobs/` 的目录：没有 journal 就再也无法
    /// 引用它们，属于孤儿。`active` 里的 run（启动时为空）不碰；目录里只要还有
    /// meta/snapshot/segment 就保留，留给 reader 解释。删不掉的目录记一条 warn，
    /// 不阻断启动。
    pub fn sweep_orphan_run_dirs(&self, active: &BTreeSet<String>) -> Vec<String> {
        let Ok(dir) = fs::read_dir(self.root()) else {
            return Vec::new();
        };
        let mut removed = Vec::new();
        for item in dir.flatten() {
            let path = item.path();
            if !path.is_dir() {
                continue;
            }
            let Some(name) = item.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if active.contains(&name) || valid_run_id(&name).is_err() {
                continue;
            }
            if !self.files(&name).is_empty() {
                continue;
            }
            match fs::remove_dir_all(&path) {
                Ok(()) => removed.push(name),
                Err(error) => record(
                    Level::Warn,
                    &format!("flow run {name}: 无 journal 的孤儿目录清不掉：{error}"),
                ),
            }
        }
        removed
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
