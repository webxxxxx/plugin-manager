//! 持久执行底座（#691，[ADR-0055](../../../../docs/adr/0055-flow-journal-is-the-authority.md)）：
//! 每条 run 一个或多个 append-only journal segment、事件 schema、fsync 策略、
//! 上限/compact、snapshot 与读取器。
//!
//! 布局（`<root>` = `<data>/flow-runs`）：
//!
//! - `<run>.journal.meta`：snapshot 指针与保留起点，原子替换；
//! - `<run>.snapshot.<seq>.json`：compact 时的紧凑状态，`seq` 是已折叠的最后一
//!   个事件序号；正常 step 边界也可以写；
//! - `<run>.journal.<first_seq>.jsonl`：append-only 段；compact 后新段的
//!   `first_seq` = snapshot 的 `seq` + 1。
//!
//! 读取顺序是 meta → snapshot → 各 segment 尾。半行（没有结尾换行）只可能在
//! 最后一段的尾部，读取时忽略；`seq` 缺号说明有 compact 没解释的缺口，读取在
//! 缺口前截断并把 [`Gap`] 交给调用方。meta 损坏时 fail closed。
//!
//! `#692` 才会把 writer/reader 接进引擎；在那之前生产路径只构造 store 与清理
//! 临时文件，append/read/compact 由单元/集成测试驱动，所以非 test 构建暂时
//! 允许 dead code。接入引擎时删掉这条 `cfg_attr`。

// #692 已把 writer/reader 接进引擎；剩下的公开面（快照、事件名、读取器尾部、
// writer 计数）是 #693 replay 与 #694 retention 的入口，现在只有测试在用。
// 它们不是旧实现，删掉等于给下一张票重写一遍；等 #693/#694 用上再撤这条豁免。
#![cfg_attr(not(test), allow(dead_code))]

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

mod config;
mod event;
mod reader;
mod store;
#[cfg(test)]
mod tests;

#[allow(unused_imports)] // #692 从这里取 writer 与边界类型
pub use config::{
    Boundary, FsyncMode, JournalConfig, JournalLimit, LimitCause, LimitHit, OnExceed,
};
pub use event::{Event, EventKind, PruneScope, RecoveryAction, MAX_EVENT_BYTES, SCHEMA};
#[allow(unused_imports)] // #692 从这里取 snapshot/truncation 类型
pub use reader::{Gap, JournalRead, Snapshot, Truncation};
#[allow(unused_imports)] // #692 从这里取 writer 类型
pub use store::{JournalStore, JournalWriter};

/// snapshot 的体积上限：状态是紧凑的，per-item output 不进 snapshot。
pub const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;

/// `flow-runs` 目录名；`FileStore` 与 journal 共用同一个根。
pub(super) const RUNS_DIR: &str = "flow-runs";

/// journal 的错误。所有写入失败都要由调用方 fail closed（不派发、不 ack）。
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// run id 不是安全的文件名片段。
    InvalidRunId(String),
    /// 一条事件超过 [`MAX_EVENT_BYTES`]。
    EventTooLarge {
        bytes: usize,
        max: usize,
    },
    /// 事件引用了不是 `sha256:<64 hex>` 的 blob。
    InvalidBlobRef(String),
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
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(error) => write!(formatter, "journal I/O: {error}"),
            Error::InvalidRunId(id) => write!(formatter, "invalid run id {id:?}"),
            Error::EventTooLarge { bytes, max } => {
                write!(formatter, "journal event is {bytes} bytes, limit {max}")
            }
            Error::InvalidBlobRef(id) => {
                write!(formatter, "journal event has an invalid blob ref {id:?}")
            }
            Error::SnapshotTooLarge { bytes, max } => {
                write!(formatter, "journal snapshot is {bytes} bytes, limit {max}")
            }
            Error::Meta { path, detail } => {
                write!(formatter, "journal meta {}: {detail}", path.display())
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

/// run id 必须是一个安全的文件名片段；与 `FileStore` 的规则一致，另外不允许
/// 含 `.` 之后的路径片段歧义由 segment 解析兜住。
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

pub(super) fn root_path(data_dir: &Path) -> PathBuf {
    data_dir.join(RUNS_DIR)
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

/// 删除一条 run 的全部 journal 文件（meta、各 segment、snapshot）。
///
/// 记录被 retention 删掉时由 store 一并调用（#694）；调用方负责确认这条 run
/// 已经不需要恢复。
pub(crate) fn remove_run_files(root: &Path, run: &str) -> Result<bool, Error> {
    valid_run_id(run)?;
    let Ok(entries) = fs::read_dir(root) else {
        return Ok(false);
    };
    let mut removed = false;
    let meta = format!("{run}.journal.meta");
    let segment = format!("{run}.journal.");
    let snapshot = format!("{run}.snapshot.");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let ours = name == meta
            || (name.starts_with(&segment) && name.ends_with(".jsonl"))
            || (name.starts_with(&snapshot) && name.ends_with(".json"));
        if !ours {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => removed = true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(Error::Io(error)),
        }
    }
    Ok(removed)
}
