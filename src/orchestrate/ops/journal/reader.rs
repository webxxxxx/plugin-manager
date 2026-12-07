//! journal 读取器（#691）：meta + snapshot + 各 segment 尾。
//!
//! 读取只做两件事：按 seq 还原连续事件、把「读不下去」的原因显式交回去。
//! 半行只允许出现在最后一段的尾部；中间行损坏是 fail closed；缺号在缺口前
//! 截断并返回 [`Gap`]，compact 解释过的缺口由 `journal.truncated` 事件承载。

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    meta_path, snapshot_path, valid_run_id, Error, Event, EventKind, MAX_EVENT_BYTES,
    MAX_SNAPSHOT_BYTES, SCHEMA,
};

/// `journal.meta` 的形状。它是 snapshot 指针与保留起点，不是第二份事件流。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Meta {
    pub v: u32,
    pub run: String,
    /// 已折叠进 snapshot 的最后一个 seq；0 表示还没有 snapshot。
    pub snapshot_seq: u64,
    /// snapshot 文件名；`snapshot_seq` 为 0 时缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    /// 仍然保留的最早 seq。compact 之后等于 `snapshot_seq + 1`；只做 step
    /// 边界 snapshot 时保持 1，因为旧段还留着给审计。
    pub first_seq: u64,
}

/// 一次 snapshot 的紧凑状态。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub v: u32,
    pub run: String,
    /// 这个 snapshot 折叠到的最后一个事件序号。
    pub seq: u64,
    pub at: String,
    /// 引擎给的紧凑状态；store 不解释内容，只负责持久化与大小上限。
    pub state: Value,
}

/// compact 删掉的一段连续 seq（闭区间）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Truncation {
    pub from: u64,
    pub to: u64,
}

/// 读取在缺口前停下的位置：`from..=to` 没有事件，也没有 `journal.truncated`。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gap {
    pub from: u64,
    pub to: u64,
}

/// 一次完整读取的结果。`events` 是从保留起点开始的所有事件，包含 snapshot
/// 之前的部分（审计要）；用状态恢复的调用方只看 `seq > snapshot.seq` 的事件。
#[derive(Clone, Debug, PartialEq)]
pub struct JournalRead {
    pub run: String,
    pub snapshot: Option<Snapshot>,
    pub events: Vec<Event>,
    pub truncations: Vec<Truncation>,
    /// 下一条事件应该用的 seq。
    pub next_seq: u64,
    pub gap: Option<Gap>,
    /// 最后一段尾部被忽略的半行字节数（有尾无换行）。
    pub tail_dropped_bytes: u64,
}

impl JournalRead {
    /// 已读取的最后一个 seq（没有事件时等于 snapshot 的 seq，或 0）。
    pub fn last_seq(&self) -> u64 {
        self.events
            .last()
            .map(|event| event.seq)
            .or_else(|| self.snapshot.as_ref().map(|snapshot| snapshot.seq))
            .unwrap_or(0)
    }

    /// snapshot 之后的事件，供恢复/重放从状态继续。
    pub fn events_after_snapshot(&self) -> impl Iterator<Item = &Event> {
        let seq = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.seq)
            .unwrap_or(0);
        self.events.iter().filter(move |event| event.seq > seq)
    }
}

/// 读一条 run 的完整 journal。没有 meta 与 segment 时返回 [`Error::NotFound`]；
/// 有 segment 但没有 meta 视为损坏（compact 删过旧段后，没有 meta 无法解释缺口）。
pub(super) fn read(root: &Path, run: &str) -> Result<JournalRead, Error> {
    valid_run_id(run)?;
    let segments = list_segments(root, run);
    let meta = load_meta(root, run)?;
    let meta = match (meta, segments.is_empty()) {
        (Some(meta), _) => meta,
        (None, true) => return Err(Error::NotFound(run.to_string())),
        (None, false) => {
            return Err(Error::Meta {
                path: meta_path(root, run),
                detail: "segments exist without journal.meta".to_string(),
            })
        }
    };

    let snapshot = match meta.snapshot_seq {
        0 => None,
        seq => Some(load_snapshot(root, &meta, seq)?),
    };

    let mut events = Vec::new();
    let mut truncations = Vec::new();
    let mut gap = None;
    let mut tail_dropped_bytes = 0;
    let mut last = meta.first_seq.saturating_sub(1);

    'segments: for (index, (_, path)) in segments.iter().enumerate() {
        let is_last_segment = index + 1 == segments.len();
        let file = fs::File::open(path)?;
        let mut reader = BufReader::new(file);
        let mut bytes = Vec::new();
        let mut line = 0usize;
        loop {
            bytes.clear();
            let read = reader.read_until(b'\n', &mut bytes)?;
            if read == 0 {
                break;
            }
            line += 1;
            let complete = bytes.last() == Some(&b'\n');
            if !complete {
                if !is_last_segment {
                    return Err(Error::Corrupt {
                        segment: path.clone(),
                        line,
                        detail: "half line before the last segment".into(),
                    });
                }
                // 最后一段尾部的半行：崩溃留下的未提交尾巴，忽略。
                tail_dropped_bytes += bytes.len() as u64;
                break;
            }
            if bytes.len() > MAX_EVENT_BYTES + 1 {
                return Err(Error::Corrupt {
                    segment: path.clone(),
                    line,
                    detail: format!(
                        "line is {} bytes, limit {}",
                        bytes.len() - 1,
                        MAX_EVENT_BYTES
                    ),
                });
            }
            let event: Event = serde_json::from_slice(&bytes).map_err(|error| Error::Corrupt {
                segment: path.clone(),
                line,
                detail: error.to_string(),
            })?;
            if event.v != SCHEMA {
                return Err(Error::Corrupt {
                    segment: path.clone(),
                    line,
                    detail: format!("schema version {}, expected {SCHEMA}", event.v),
                });
            }
            if event.run != run {
                return Err(Error::RunMismatch {
                    expected: run.to_string(),
                    found: event.run,
                });
            }
            // compact 之前、尚未删掉的旧段：逻辑上已经不在保留区间。
            if event.seq < meta.first_seq {
                continue;
            }
            // 同一 seq 出现在相邻段里（compact 后旧段残留）：只认第一次。
            if event.seq <= last {
                continue;
            }
            if event.seq != last + 1 {
                gap = Some(Gap {
                    from: last + 1,
                    to: event.seq - 1,
                });
                break 'segments;
            }
            if let Some(id) = event.kind.invalid_blob_ref() {
                return Err(Error::Corrupt {
                    segment: path.clone(),
                    line,
                    detail: format!("invalid blob ref {id:?}"),
                });
            }
            if let EventKind::JournalTruncated { from, to } = &event.kind {
                if *from == 0 || from > to || *to + 1 != event.seq {
                    return Err(Error::Corrupt {
                        segment: path.clone(),
                        line,
                        detail: format!(
                            "journal.truncated {from}..={to} does not end at seq {}",
                            event.seq
                        ),
                    });
                }
                truncations.push(Truncation {
                    from: *from,
                    to: *to,
                });
            }
            last = event.seq;
            events.push(event);
        }
    }

    Ok(JournalRead {
        run: run.to_string(),
        snapshot,
        events,
        truncations,
        next_seq: last + 1,
        gap,
        tail_dropped_bytes,
    })
}

/// 读 meta；不存在返回 `None`，解析/校验失败返回 [`Error::Meta`]。
pub(super) fn load_meta(root: &Path, run: &str) -> Result<Option<Meta>, Error> {
    let path = meta_path(root, run);
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(Error::Io(error)),
    };
    let meta: Meta = serde_json::from_slice(&bytes).map_err(|error| Error::Meta {
        path: path.clone(),
        detail: error.to_string(),
    })?;
    validate_meta(&path, run, &meta)?;
    Ok(Some(meta))
}

pub(super) fn validate_meta(path: &Path, run: &str, meta: &Meta) -> Result<(), Error> {
    let bad = |detail: String| Error::Meta {
        path: path.to_path_buf(),
        detail,
    };
    if meta.v != SCHEMA {
        return Err(bad(format!("schema version {}, expected {SCHEMA}", meta.v)));
    }
    if meta.run != run {
        return Err(Error::RunMismatch {
            expected: run.to_string(),
            found: meta.run.clone(),
        });
    }
    if meta.first_seq == 0 {
        return Err(bad("first_seq must be at least 1".into()));
    }
    match (&meta.snapshot, meta.snapshot_seq) {
        (None, 0) => {
            if meta.first_seq != 1 {
                return Err(bad(format!(
                    "first_seq {} without snapshot",
                    meta.first_seq
                )));
            }
        }
        (Some(file), seq) if seq > 0 => {
            let expected = snapshot_file_name(run, seq);
            if *file != expected {
                return Err(bad(format!("snapshot {file:?}, expected {expected:?}")));
            }
            if meta.first_seq > seq + 1 {
                return Err(bad(format!(
                    "first_seq {} past snapshot {seq}",
                    meta.first_seq
                )));
            }
        }
        _ => return Err(bad("snapshot pointer and snapshot_seq disagree".into())),
    }
    Ok(())
}

pub(super) fn snapshot_file_name(run: &str, seq: u64) -> String {
    format!("{run}.snapshot.{seq}.json")
}

fn load_snapshot(root: &Path, meta: &Meta, seq: u64) -> Result<Snapshot, Error> {
    let path = snapshot_path(root, &meta.run, seq);
    let bytes = fs::read(&path).map_err(|error| Error::Meta {
        path: path.clone(),
        detail: error.to_string(),
    })?;
    if bytes.len() > MAX_SNAPSHOT_BYTES {
        return Err(Error::Meta {
            path,
            detail: format!(
                "snapshot is {} bytes, limit {MAX_SNAPSHOT_BYTES}",
                bytes.len()
            ),
        });
    }
    let snapshot: Snapshot = serde_json::from_slice(&bytes).map_err(|error| Error::Meta {
        path: path.clone(),
        detail: error.to_string(),
    })?;
    if snapshot.v != SCHEMA || snapshot.run != meta.run || snapshot.seq != seq {
        return Err(Error::Meta {
            path,
            detail: format!(
                "snapshot does not match meta (v={}, run={:?}, seq={})",
                snapshot.v, snapshot.run, snapshot.seq
            ),
        });
    }
    Ok(snapshot)
}

/// 列出 `<run>.journal.<first_seq>.jsonl`，按 `first_seq` 升序。目录不存在
/// 视为没有段；文件名里 `first_seq` 不是纯数字的条目忽略（可能是别的 run）。
pub(super) fn list_segments(root: &Path, run: &str) -> Vec<(u64, PathBuf)> {
    let prefix = format!("{run}.journal.");
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut segments: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            let rest = name.strip_prefix(&prefix)?;
            let first = rest.strip_suffix(".jsonl")?;
            if first.is_empty() || !first.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let first: u64 = first.parse().ok()?;
            Some((first, entry.path()))
        })
        .collect();
    segments.sort_by_key(|(first, _)| *first);
    segments
}
