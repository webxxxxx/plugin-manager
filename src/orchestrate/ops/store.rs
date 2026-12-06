//! File-backed run records and the in-memory ring (#490 §5).
//!
//! One run is one file under `<data>/flow-runs/<run-id>.json`, written after a
//! temp file and a rename so a crash never leaves half a record. The ring keeps
//! the newest records in memory for the management face; the files stay the
//! historical source.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::orchestrate::model::run::{NotificationState, RunRecord, RunState};
use crate::platform::clock::iso8601;

use super::journal::RUNS_DIR;

/// Retention bounds from `flow_runs_max` / `flow_runs_keep_days`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StoreLimits {
    pub runs_max: usize,
    pub keep_days: u32,
}

/// The file store. Every method is best-effort at the caller's boundary: a
/// failed write is logged and never fails a run (#490).
pub struct FileStore {
    root: PathBuf,
    limits: StoreLimits,
}

impl FileStore {
    pub fn new(data_dir: &Path, limits: StoreLimits) -> FileStore {
        FileStore {
            root: data_dir.join(RUNS_DIR),
            limits,
        }
    }

    #[cfg(test)]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 写入一条内容寻址的输入 blob（#579）：`<root>/blobs/<hex>`，返回
    /// `sha256:<hex>`。同一内容重复写入只有一份。
    pub fn put_blob(&self, bytes: &[u8]) -> std::io::Result<String> {
        use sha2::{Digest, Sha256};
        let dir = self.root.join("blobs");
        fs::create_dir_all(&dir)?;
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(64);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
        }
        let path = dir.join(&hex);
        if !path.exists() {
            let tmp = dir.join(format!("{hex}.tmp"));
            fs::write(&tmp, bytes)?;
            if let Err(error) = fs::rename(&tmp, &path) {
                let _ = fs::remove_file(&tmp);
                return Err(error);
            }
        }
        Ok(format!("sha256:{hex}"))
    }

    /// 读回一条输入 blob；id 非法或文件不存在时 `None`。
    pub fn read_blob(&self, id: &str) -> Option<Vec<u8>> {
        let hex = id.strip_prefix("sha256:")?;
        if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        fs::read(self.root.join("blobs").join(hex)).ok()
    }

    fn path(&self, id: &str) -> io::Result<PathBuf> {
        if id.is_empty()
            || id.contains('/')
            || id.contains('\\')
            || id == "."
            || id == ".."
            || id.contains("..")
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid run id \"{id}\""),
            ));
        }
        Ok(self.root.join(format!("{id}.json")))
    }

    /// Write one record: temp file, 0640, then rename over the target.
    pub fn save(&self, record: &RunRecord) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let path = self.path(&record.id)?;
        let tmp = self.root.join(format!(".{}.tmp", record.id));
        let bytes = serde_json::to_vec_pretty(record)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        fs::write(&tmp, &bytes)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o640));
        }
        #[cfg(windows)]
        if path.exists() {
            // A rename over an existing file fails on Windows; the run id is
            // unique per run, so this is only the queued→running→finished
            // rewrite of the same record.
            fs::remove_file(&path)?;
        }
        match fs::rename(&tmp, &path) {
            Ok(()) => Ok(()),
            Err(error) => {
                let _ = fs::remove_file(&tmp);
                Err(error)
            }
        }
    }

    pub fn load(&self, id: &str) -> io::Result<RunRecord> {
        let path = self.path(id)?;
        let bytes = fs::read(path)?;
        serde_json::from_slice(&bytes).map_err(|error| {
            io::Error::new(io::ErrorKind::InvalidData, format!("run {id}: {error}"))
        })
    }

    /// Remove one record file. A missing file is `false`, not an error: the
    /// caller may be deleting a record that only lived in the ring.
    pub fn remove(&self, id: &str) -> io::Result<bool> {
        let path = self.path(id)?;
        match fs::remove_file(path) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Every readable record, newest file first by `queued_at`.
    pub fn scan(&self) -> Vec<RunRecord> {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut records: Vec<RunRecord> = entries
            .flatten()
            .filter(|entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("json"))
            .filter_map(|entry| {
                let bytes = fs::read(entry.path()).ok()?;
                serde_json::from_slice(&bytes).ok()
            })
            .collect();
        records.sort_by(|left, right| right.queued_at.cmp(&left.queued_at));
        records
    }

    /// Startup repair: a queued/running record cannot be resumed, so it becomes
    /// failed with the documented detail. Returns the repaired ids.
    /// 带 journal 的 run 不在这里修：journal 是权威，启动恢复会重建它们（#692）。
    pub fn mark_interrupted_except(
        &self,
        finished_at: &str,
        recovered: &std::collections::BTreeSet<String>,
    ) -> Vec<String> {
        let mut repaired = Vec::new();
        for mut record in self.scan() {
            if recovered.contains(&record.id) {
                continue;
            }
            if !matches!(
                record.state,
                RunState::Queued | RunState::Running | RunState::Paused
            ) {
                continue;
            }
            record.state = RunState::Failed;
            record.finished_at = Some(finished_at.to_string());
            record.error = Some(crate::orchestrate::model::run::RunError {
                class: "implementation_error".into(),
                detail: "daemon restarted".into(),
            });
            if self.save(&record).is_ok() {
                repaired.push(record.id);
            }
        }
        repaired
    }

    /// Startup repair for the notification slot: a `pending` notification has
    /// no sender left, so it becomes `failed` with the documented detail. The
    /// run's terminal state does not change. Returns the repaired ids.
    /// 带 journal 的通知由 outbox 重发，不在启动时标 failed（#692）。
    pub fn fail_pending_notifications_except(
        &self,
        finished_at: &str,
        recovered: &std::collections::BTreeSet<String>,
    ) -> Vec<String> {
        let mut repaired = Vec::new();
        for mut record in self.scan() {
            if recovered.contains(&record.id) {
                continue;
            }
            let Some(notification) = record.notification.as_mut() else {
                continue;
            };
            if notification.state != NotificationState::Pending {
                continue;
            }
            notification.state = NotificationState::Failed;
            notification.detail = Some("daemon restarted".into());
            notification.finished_at = Some(finished_at.to_string());
            if self.save(&record).is_ok() {
                repaired.push(record.id);
            }
        }
        repaired
    }

    /// Prune finished records by age and count. Queued/running files are never
    /// removed; an unreadable file is removed once it is older than the keep
    /// window. Returns how many files were removed.
    pub fn gc(&self, now_ms: u64) -> usize {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return 0;
        };
        let cutoff = iso8601(now_ms.saturating_sub(u64::from(self.limits.keep_days) * 86_400_000));
        let mut finished: Vec<(String, PathBuf)> = Vec::new();
        let mut removed = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let parsed = fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<RunRecord>(&bytes).ok());
            match parsed {
                Some(record) if record.state.is_finished() => {
                    let stamp = record.finished_at.clone().unwrap_or_default();
                    if stamp < cutoff {
                        removed += usize::from(fs::remove_file(&path).is_ok());
                    } else {
                        finished.push((stamp, path));
                    }
                }
                Some(_) => {}
                None => {
                    if let Ok(metadata) = entry.metadata() {
                        if let Ok(modified) = metadata.modified() {
                            let mtime_ms = modified
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|duration| duration.as_millis() as u64)
                                .unwrap_or(0);
                            let age_ms = now_ms.saturating_sub(mtime_ms);
                            if age_ms > u64::from(self.limits.keep_days) * 86_400_000 {
                                removed += usize::from(fs::remove_file(&path).is_ok());
                            }
                        }
                    }
                }
            }
        }
        finished.sort_by(|left, right| left.0.cmp(&right.0));
        while finished.len() > self.limits.runs_max {
            let (_, path) = finished.remove(0);
            removed += usize::from(fs::remove_file(&path).is_ok());
        }
        // 输入 blob 只按「是否仍被记录引用」回收，不按 mtime：共享同一份
        // 输入的旧记录删掉后，新记录的一模一样的 blob 不能被误删（#579）。
        removed += self.purge_unreferenced_blobs();
        removed
    }

    /// 删掉不再被任何记录引用的输入 blob；返回删除条数（#579）。
    pub fn purge_unreferenced_blobs(&self) -> usize {
        let dir = self.root.join("blobs");
        let Ok(entries) = fs::read_dir(&dir) else {
            return 0;
        };
        let mut referenced: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        if let Ok(records) = fs::read_dir(&self.root) {
            for entry in records.flatten() {
                if entry.path().extension().and_then(|ext| ext.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(bytes) = fs::read(entry.path()) {
                    if let Ok(record) = serde_json::from_slice::<RunRecord>(&bytes) {
                        if let Some(id) = record.input_blob {
                            if let Some(hex) = id.strip_prefix("sha256:") {
                                referenced.insert(hex.to_string());
                            }
                        }
                    }
                }
            }
        }
        // journal 与 snapshot 里的 sha256: 引用同样是活引用（#692）：step 的输入/
        // 输出与通知参数只存在 journal 里，记录文件看不到它们。
        if let Ok(journal_files) = fs::read_dir(&self.root) {
            for entry in journal_files.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                let journal = name.ends_with(".jsonl")
                    || (name.contains(".snapshot.") && name.ends_with(".json"));
                if !journal {
                    continue;
                }
                if let Ok(bytes) = fs::read(entry.path()) {
                    referenced.extend(blob_refs(&bytes));
                }
            }
        }
        let mut removed = 0;
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            if !referenced.contains(name) {
                removed += usize::from(fs::remove_file(entry.path()).is_ok());
            }
        }
        removed
    }
}

/// 从一段 journal/snapshot 文本里扫出所有 sha256:<64 hex> 引用。
fn blob_refs(bytes: &[u8]) -> Vec<String> {
    const PREFIX: &[u8] = b"sha256:";
    let mut refs = Vec::new();
    let mut at = 0;
    while let Some(found) = bytes[at..]
        .windows(PREFIX.len())
        .position(|window| window == PREFIX)
    {
        let start = at + found + PREFIX.len();
        let end = start + 64;
        if end <= bytes.len() {
            let hex = &bytes[start..end];
            if hex.iter().all(u8::is_ascii_hexdigit) {
                if let Ok(text) = std::str::from_utf8(hex) {
                    refs.push(text.to_string());
                }
            }
        }
        at = start;
    }
    refs
}

/// The newest finished records, bounded by count and bytes (128 / 2 MiB).
pub struct Ring {
    records: VecDeque<RunRecord>,
    bytes: usize,
    max_records: usize,
    max_bytes: usize,
}

impl Ring {
    pub fn new(max_records: usize, max_bytes: usize) -> Ring {
        Ring {
            records: VecDeque::new(),
            bytes: 0,
            max_records,
            max_bytes,
        }
    }

    pub fn push(&mut self, record: RunRecord) {
        let size = serde_json::to_vec(&record)
            .map(|bytes| bytes.len())
            .unwrap_or(0);
        if size > self.max_bytes {
            // A single record above the byte cap stays out instead of evicting
            // every smaller record.
            return;
        }
        self.bytes = self.bytes.saturating_add(size);
        self.records.push_back(record);
        while self.records.len() > self.max_records
            || (self.bytes > self.max_bytes && self.records.len() > 1)
        {
            if let Some(dropped) = self.records.pop_front() {
                let size = serde_json::to_vec(&dropped)
                    .map(|bytes| bytes.len())
                    .unwrap_or(0);
                self.bytes = self.bytes.saturating_sub(size);
            }
        }
        if self.bytes > self.max_bytes {
            // A single record above the byte cap stays out of the ring.
            self.records.clear();
            self.bytes = 0;
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &RunRecord> {
        self.records.iter()
    }

    pub fn get(&self, id: &str) -> Option<&RunRecord> {
        self.records.iter().find(|record| record.id == id)
    }

    /// Drop one record and keep the byte accounting exact. Returns whether the
    /// ring held it; the file may still exist and is removed by the caller.
    pub fn remove(&mut self, id: &str) -> bool {
        let Some(index) = self.records.iter().position(|record| record.id == id) else {
            return false;
        };
        if let Some(record) = self.records.remove(index) {
            self.bytes = self.bytes.saturating_sub(record_bytes(&record));
        }
        true
    }

    /// Replace one record in place, or push it when it is not in the ring. The
    /// byte accounting is recomputed over the (bounded) deque, which is cheaper
    /// to keep right than to patch incrementally. An over-cap record is kept
    /// out, exactly like `push`, instead of evicting every smaller record.
    pub fn replace(&mut self, record: RunRecord) {
        if record_bytes(&record) > self.max_bytes {
            self.records.retain(|held| held.id != record.id);
            self.bytes = self.records.iter().map(record_bytes).sum();
            return;
        }
        let Some(slot) = self.records.iter_mut().find(|held| held.id == record.id) else {
            self.push(record);
            return;
        };
        *slot = record;
        self.bytes = self.records.iter().map(record_bytes).sum();
        while self.records.len() > self.max_records
            || (self.bytes > self.max_bytes && self.records.len() > 1)
        {
            let Some(dropped) = self.records.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(record_bytes(&dropped));
        }
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.records.len()
    }
}

fn record_bytes(record: &RunRecord) -> usize {
    serde_json::to_vec(record)
        .map(|bytes| bytes.len())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
