//! v4 run 的 journal 存储（P1-A，#720）。
//!
//! 存储层从 v1 实现移植：append-only segment、
//! `journal.meta`、snapshot、fsync 策略、compact、gap 检测与 reader 的行为不变；
//! 事件 schema 换成 [`crate::flow::event`] 的 v4 形状（ADR-0055）。
//!
//! 布局（`<root>` 由调用方给，P4 接控制面时决定具体数据目录）：
//!
//! - `<run>.journal.meta`：snapshot 指针与保留起点，原子替换；
//! - `<run>.snapshot.<seq>.json`：compact 时的紧凑状态；
//! - `<run>.journal.<first_seq>.jsonl`：append-only 段。
//!
//! 读取顺序是 meta → snapshot → 各 segment 尾。半行只可能在最后一段尾部，
//! 读取时忽略；`seq` 缺号说明有 compact 没解释的缺口，读取在缺口前截断并把
//! [`Gap`] 交给调用方。meta 损坏时 fail closed。
//!
//! v4 引擎在 P4 接控制面之前没有二进制调用方（调用方是 `engine`/`feed`/
//! `runlog` 与测试）；看到这条豁免时说明仓库还没到 P4。

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

mod blob;
mod config;
mod doc;
mod reader;
mod store;
#[cfg(test)]
mod tests;

#[allow(unused_imports)] // P1-A 后续提交从这些入口接引擎
pub use config::{
    Boundary, FsyncMode, JournalConfig, JournalLimit, LimitCause, LimitHit, OnExceed,
};
#[allow(unused_imports)] // P1-A 后续提交从这些入口取读取结果
pub use reader::{Gap, JournalRead, Snapshot, Truncation};
#[allow(unused_imports)] // P1-A 后续提交从这些入口打开 writer
pub use store::{JournalStore, JournalWriter};

/// snapshot 的体积上限：状态是紧凑的，per-item output 不进 snapshot。
pub const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;

/// journal 自身的文件格式版本（`journal.meta` 与 snapshot）。与事件 schema
/// 分开：事件可以加类型而不动文件格式。
pub const JOURNAL_SCHEMA: u32 = 1;

/// journal 的错误。所有写入失败都要由调用方 fail closed（不派发、不 ack）。
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// run id 不是安全的文件名片段。
    InvalidRunId(String),
    /// 一条事件超过 [`crate::flow::event::MAX_EVENT_BYTES`]。
    EventTooLarge {
        bytes: usize,
        max: usize,
    },
    /// snapshot 超过 [`MAX_SNAPSHOT_BYTES`]。
    SnapshotTooLarge {
        bytes: usize,
        max: usize,
    },
    /// `journal.meta` / snapshot 缺失或损坏；journal 宁可读不出也不猜。
    Meta {
        path: PathBuf,
        detail: String,
    },
    /// segment 中间的行不是合法事件（半行只允许出现在最后一段尾部）。
    Corrupt {
        segment: PathBuf,
        line: usize,
        detail: String,
    },
    /// 没有 compact 解释的 seq 缺口；writer 拒绝在这种情况下继续追加。
    Gap {
        from: u64,
        to: u64,
    },
    /// 配置要求 compact，但调用方没有在安全边界交出紧凑状态。
    SnapshotRequired,
    /// 没有任何 journal 文件（不是错误的一种「不存在」）。
    NotFound(String),
    /// 写失败后 writer 已中毒：半行可能留在段里，必须重新打开。
    Poisoned,
    /// 事件里的 run id 与文件名不一致。
    RunMismatch {
        expected: String,
        found: String,
    },
    /// blob 引用不是 `sha256:<64 hex>`；读端在拼路径前就拒绝。
    InvalidBlobId(String),
    /// 事件引用的 blob 不在 run 的 blob 目录里（可能被删了，或 run 已删除）。
    NoBlob {
        run: String,
        id: String,
    },
    /// blob 存在但读不出来或内容对不上引用（字节数不符 / 不是 JSON）。
    Blob {
        id: String,
        detail: String,
    },
    /// run 的文档快照存在但读不成文档（损坏 / 校验失败）：恢复必须 fail closed，
    /// 不能当成「没有快照」回退到当前定义。
    Doc {
        path: PathBuf,
        detail: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(error) => write!(formatter, "journal I/O: {error}"),
            Error::InvalidRunId(id) => write!(formatter, "invalid run id {id:?}"),
            Error::EventTooLarge { bytes, max } => {
                write!(formatter, "journal event is {bytes} bytes, limit {max}")
            }
            Error::SnapshotTooLarge { bytes, max } => {
                write!(formatter, "journal snapshot is {bytes} bytes, limit {max}")
            }
            Error::Meta { path, detail } => {
                write!(formatter, "journal {}: {detail}", path.display())
            }
            Error::Corrupt {
                segment,
                line,
                detail,
            } => write!(
                formatter,
                "journal segment {} line {line}: {detail}",
                segment.display()
            ),
            Error::Gap { from, to } => write!(formatter, "journal gap {from}..={to}"),
            Error::SnapshotRequired => formatter.write_str("compact needs a snapshot state"),
            Error::NotFound(run) => write!(formatter, "run {run} has no journal"),
            Error::Poisoned => formatter.write_str("journal writer is poisoned"),
            Error::RunMismatch { expected, found } => {
                write!(formatter, "journal run {found:?}, expected {expected:?}")
            }
            Error::InvalidBlobId(id) => write!(formatter, "invalid blob id {id:?}"),
            Error::NoBlob { run, id } => write!(formatter, "run {run} has no blob {id}"),
            Error::Blob { id, detail } => write!(formatter, "blob {id}: {detail}"),
            Error::Doc { path, detail } => {
                write!(formatter, "run document {}: {detail}", path.display())
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Error {
        Error::Io(error)
    }
}

/// run id 必须是一个安全的文件名片段；与 `FileStore` 的规则一致。
pub(super) fn valid_run_id(id: &str) -> Result<(), Error> {
    let bad = id.is_empty()
        || id == "."
        || id == ".."
        || id.contains('/')
        || id.contains('\\')
        || id.contains("..")
        || id.chars().any(char::is_control);
    if bad {
        return Err(Error::InvalidRunId(id.to_string()));
    }
    Ok(())
}

pub(super) fn meta_path(root: &Path, run: &str) -> PathBuf {
    root.join(format!("{run}.journal.meta"))
}

pub(super) fn snapshot_path(root: &Path, run: &str, seq: u64) -> PathBuf {
    root.join(format!("{run}.snapshot.{seq}.json"))
}

pub(super) fn segment_path(root: &Path, run: &str, first_seq: u64) -> PathBuf {
    root.join(format!("{run}.journal.{first_seq}.jsonl"))
}
