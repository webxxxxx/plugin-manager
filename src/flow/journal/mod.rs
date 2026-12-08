//! v4 run 的 journal 存储（P1-A，#720）。
//!
//! 存储层从 v1 的 `orchestrate::ops::journal` 移植：append-only segment、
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
//! P1-A 进行中：执行循环与 SSE 接线还在同一张票的后续提交里，接入前非 test
//! 构建允许暂时未用；接线完成后删除这条豁免。

#![allow(dead_code)]

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

mod config;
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

/// 删除一条 run 的全部 journal 文件（meta、各 segment、snapshot）。
///
/// 记录被 retention 删掉时由 store 一并调用；调用方负责确认这条 run 已经
/// 不需要恢复。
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
