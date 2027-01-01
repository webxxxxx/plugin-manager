//! journal 写入端（#691）：segment 追加、fsync、上限与 compact。
//!
//! 一条 run 的 writer 在安全边界上调用 [`JournalWriter::boundary`]：没超限就
//! 继续；按 `on_exceed` 返回 pause / fail 或执行 compact。compact 的顺序是
//! snapshot 先落盘、新段先写 `journal.truncated`、meta 再指向新 snapshot、
//! 最后删旧段 —— 任何一步崩溃都能由 meta + 旧段解释，不会出现无标记的缺口。

use std::fs::{self, File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

use crate::platform::clock::iso8601;

use crate::flow::event::{Event, EventKind, JournalTruncated};

use super::config::{Boundary, FsyncMode, JournalConfig, LimitCause, LimitHit, OnExceed};
use super::reader::{self, Meta, Snapshot};
use super::{
    meta_path, segment_path, snapshot_path, valid_run_id, Error, JOURNAL_SCHEMA, MAX_SNAPSHOT_BYTES,
};

mod batch;
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// 一个数据目录下的 journal 根。构造不碰磁盘；`writer` 才打开 run 的文件。
#[derive(Clone)]
pub struct JournalStore {
    pub(super) root: PathBuf,
    config: JournalConfig,
}

impl JournalStore {
    pub fn new(root: &Path, config: JournalConfig) -> JournalStore {
        JournalStore {
            root: root.to_path_buf(),
            config,
        }
    }

    /// journal 根目录；blob 目录与 run 的文档快照都在它下面。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 输出内联上限（#798）：投影在 `RunLog` 里做，阈值与 journal 配置同源。
    pub fn output_inline_bytes(&self) -> usize {
        self.config.output_inline_bytes
    }

    /// 输出保留策略（#801）：迭代边界（map/loop/recursion 帧）与 run 终态
    /// 按它决定 prune。
    pub fn retention(&self) -> crate::platform::settings::RetentionSettings {
        self.config.retention
    }

    /// 打开一条 run 的写入端；没有 journal 时建立 meta 与第一段。
    pub fn writer(&self, run: &str) -> Result<JournalWriter, Error> {
        valid_run_id(run)?;
        fs::create_dir_all(&self.root)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.root, fs::Permissions::from_mode(0o700));
        }

        let meta = match reader::load_meta(&self.root, run)? {
            Some(meta) => meta,
            None => {
                if !reader::list_segments(&self.root, run).is_empty() {
                    return Err(Error::Meta {
                        path: super::meta_path(&self.root, run),
                        detail: "segments exist without journal.meta".to_string(),
                    });
                }
                let meta = Meta {
                    v: JOURNAL_SCHEMA,
                    run: run.to_string(),
                    snapshot_seq: 0,
                    snapshot: None,
                    first_seq: 1,
                    max_event_bytes: self.config.max_event_bytes,
                };
                write_meta(&self.root, &meta)?;
                meta
            }
        };

        let read = reader::read(&self.root, run)?;
        if let Some(gap) = read.gap {
            return Err(Error::Gap {
                from: gap.from,
                to: gap.to,
            });
        }

        // compact 在 meta 落盘后、删旧段前崩溃：这里把残留旧段补删掉。
        prune_before(&self.root, run, meta.first_seq);
        prune_orphan_snapshots(&self.root, run, meta.snapshot_seq);

        // 最后一段尾部的半行是未提交的尾巴；截掉后才能继续 append。
        if read.tail_dropped_bytes > 0 {
            if let Some((_, path)) = reader::list_segments(&self.root, run).last() {
                truncate_half_line(path)?;
            }
        }

        let mut segments = reader::list_segments(&self.root, run);
        // 崩溃留下的空段如果 first_seq 已经越过下一条事件，删掉重开。
        while let Some((first, path)) = segments.last() {
            if *first <= read.next_seq {
                break;
            }
            let empty = fs::metadata(path)?.len() == 0;
            if !empty {
                return Err(Error::Corrupt {
                    segment: path.clone(),
                    line: 0,
                    detail: format!("segment starts at {first}, next seq is {}", read.next_seq),
                });
            }
            fs::remove_file(path)?;
            segments.pop();
        }
        let (segment_first, path) = match segments.last() {
            Some((first, path)) => (*first, path.clone()),
            None => {
                let path = segment_path(&self.root, run, read.next_seq);
                (read.next_seq, path)
            }
        };
        let file = open_segment(&path)?;
        let mut bytes = 0u64;
        for (_, path) in &segments {
            bytes += fs::metadata(path)?.len();
        }

        let mut writer = JournalWriter {
            root: self.root.clone(),
            run: run.to_string(),
            config: self.config,
            max_event_bytes: meta.max_event_bytes,
            file,
            path,
            segment_first,
            next_seq: read.next_seq,
            first_seq: meta.first_seq,
            snapshot_seq: meta.snapshot_seq,
            events: read.events.len() as u64,
            bytes,
            dirty: false,
            poisoned: false,
            hit: None,
        };
        writer.recompute_hit();
        Ok(writer)
    }

    /// 只读一条 run 的 journal。
    pub fn read(&self, run: &str) -> Result<super::JournalRead, Error> {
        reader::read(&self.root, run)
    }

    /// 根目录里有 journal 的全部 run id，按 id 排序；启动恢复与 roster 用。
    pub fn list_runs(&self) -> Vec<String> {
        let Ok(dir) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut runs = Vec::new();
        for item in dir.flatten() {
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(stem) = name.strip_suffix(".journal.meta") else {
                continue;
            };
            if valid_run_id(stem).is_ok() {
                runs.push(stem.to_string());
            }
        }
        runs.sort();
        runs
    }

    /// 删除一条 run 的全部文件（meta、snapshot、段、文档快照与父 run 旁注）与
    /// 输出 blob；返回是否删掉了东西。
    ///
    /// 顺序是**先 blob 后 journal**：blob 删失败就中止，journal 与已引用的 blob
    /// 都原样保留，run 仍然可读；反过来先删 journal 会在 blob 删不掉时留下一个
    /// 没有 journal 的孤儿目录（引用已经不存在，谁也读不到它）。删 journal 文件
    /// 失败会把错误交回调用方写日志，不会静默留下半删状态。
    pub fn remove(&self, run: &str) -> Result<bool, Error> {
        valid_run_id(run)?;
        let mut removed = self.remove_blobs(run)?;
        for path in self.removal_paths(run) {
            match fs::remove_file(&path) {
                Ok(()) => removed = true,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(removed)
    }

    /// 这条 run 在根目录里的文件；只认三种命名，`run` 里带点也不会误删邻居。
    pub(super) fn files(&self, run: &str) -> Vec<PathBuf> {
        let Ok(dir) = fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let prefix = format!("{run}.");
        let mut paths = Vec::new();
        for item in dir.flatten() {
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(rest) = name.strip_prefix(&prefix) else {
                continue;
            };
            if belongs(rest) {
                paths.push(item.path());
            }
        }
        paths
    }
}

/// `<run>.` 之后的文件名是否是 journal 归属的文件之一。文档快照与父 run 旁注
/// 与 journal 同属一条 run：`remove` 必须一起删，否则 delete/clear 会留下快照。
fn belongs(rest: &str) -> bool {
    if matches!(rest, "journal.meta" | "flow.json" | "parent") {
        return true;
    }
    if let Some(seq) = rest
        .strip_prefix("journal.")
        .and_then(|rest| rest.strip_suffix(".jsonl"))
    {
        return seq.parse::<u64>().is_ok();
    }
    if let Some(seq) = rest
        .strip_prefix("snapshot.")
        .and_then(|rest| rest.strip_suffix(".json"))
    {
        return seq.parse::<u64>().is_ok();
    }
    false
}

/// 一条 run 的 journal 写入端。所有错误都必须由调用方 fail closed。
pub struct JournalWriter {
    root: PathBuf,
    run: String,
    config: JournalConfig,
    /// 单条事件上限；从 meta 读，run 创建后不随配置变化。
    max_event_bytes: usize,
    file: File,
    path: PathBuf,
    /// 当前段的 `first_seq`。
    segment_first: u64,
    next_seq: u64,
    /// 保留区间的起点（compact 后 = snapshot_seq + 1）。
    first_seq: u64,
    snapshot_seq: u64,
    /// 保留段里的事件数（snapshot 之前的也算，除非 compact 删过）。
    events: u64,
    /// 保留段的字节数（不含 snapshot）。
    bytes: u64,
    /// 上次 fsync 之后是否有写入。
    dirty: bool,
    poisoned: bool,
    hit: Option<LimitCause>,
}

impl JournalWriter {
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// 单条事件的序列化上限；从 meta 读，身份在 run 创建时固定。
    ///
    /// `RunLog` 用它校验内联投影：可配置的 `flow_output_inline_bytes` 不能大过
    /// 事件信封，否则 `node.succeeded` 会写不进去，run 卡在 journal 不可写。
    pub fn max_event_bytes(&self) -> usize {
        self.max_event_bytes
    }

    /// 追加一条事件，返回带着 seq/at 的完整事件（调用方用它更新投影）。
    ///
    /// 写失败后 writer 中毒：半行可能已经留在段里，不能继续追加；调用方必须
    /// 停下来重新打开。`event` 模式下强制事件在返回前已经 fsync。
    pub fn append(&mut self, kind: EventKind, epoch_ms: u64) -> Result<Event, Error> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        let event = Event::new(self.next_seq, iso8601(epoch_ms), self.run.clone(), kind);
        let mut line = serde_json::to_vec(&event)
            .map_err(|error| Error::Io(io::Error::new(io::ErrorKind::InvalidData, error)))?;
        if line.len() > self.max_event_bytes {
            return Err(Error::EventTooLarge {
                bytes: line.len(),
                max: self.max_event_bytes,
            });
        }
        line.push(b'\n');
        let bytes = line.len() as u64;
        if let Err(error) = self.file.write_all(&line) {
            self.poisoned = true;
            return Err(Error::Io(error));
        }
        self.next_seq += 1;
        self.events += 1;
        self.bytes += bytes;
        self.dirty = true;
        self.note_hit();
        if self.config.fsync == FsyncMode::Event && event.is_barrier() {
            if let Err(error) = self.file.sync_data() {
                self.poisoned = true;
                return Err(Error::Io(error));
            }
            self.dirty = false;
            #[cfg(debug_assertions)]
            crate::platform::test_fault::record_fsync(&self.path);
        }
        Ok(event)
    }

    /// 把截至现在的强制事件落盘。`tick` 模式必须在 invoke / ack / 外部可见动作
    /// 之前调用；`event` 模式下只有非强制事件会留到这次提交。
    pub fn commit(&mut self) -> Result<(), Error> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        if !self.dirty {
            return Ok(());
        }
        if let Err(error) = self.file.sync_data() {
            self.poisoned = true;
            return Err(Error::Io(error));
        }
        self.dirty = false;
        #[cfg(debug_assertions)]
        crate::platform::test_fault::record_fsync(&self.path);
        Ok(())
    }

    /// 当前是否已经越过上限；`cause` 是第一次越过的那个阈值。
    pub fn limit_hit(&self) -> Option<LimitHit> {
        self.hit.map(|cause| LimitHit {
            events: self.events,
            bytes: self.bytes,
            cause,
        })
    }

    /// 安全边界：节点结算或迭代 item/frame settle 之后调用；命中 `pause` /
    /// `fail` 时先 commit。`compact` 分支把 `journal.truncated` 一并返回，调用
    /// 方须通知视图观察者，否则其 seq 停在切段前，后续事件会全部按缺口拒绝。
    pub fn boundary(
        &mut self,
        state: Option<&Value>,
        epoch_ms: u64,
    ) -> Result<(Boundary, Option<Event>), Error> {
        let Some(hit) = self.limit_hit() else {
            return Ok((Boundary::Continue, None));
        };
        match self.config.limit.on_exceed {
            OnExceed::Pause => {
                self.commit()?;
                Ok((Boundary::Paused(hit), None))
            }
            OnExceed::Fail => {
                self.commit()?;
                Ok((Boundary::Failed(hit), None))
            }
            OnExceed::Compact => {
                let state = state.ok_or(Error::SnapshotRequired)?;
                let (from, to, truncated) = self.compact(state, epoch_ms)?;
                if from > to {
                    // 已经 compact 到底、没有可删的事件：再 compact 也降不下来，
                    // 交给操作员处理，避免边界上空转。
                    return Ok((Boundary::Paused(hit), None));
                }
                Ok((Boundary::Compacted { from, to }, truncated))
            }
        }
    }

    /// 在 step 边界写紧凑 snapshot，不切段、不删事件（审计要留）。
    pub fn snapshot(&mut self, state: &Value, epoch_ms: u64) -> Result<u64, Error> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        self.commit()?;
        let seq = self.next_seq.saturating_sub(1);
        if seq == 0 || seq == self.snapshot_seq {
            return Ok(seq);
        }
        self.write_snapshot(state, seq, epoch_ms)?;
        let old = self.snapshot_file();
        let meta = Meta {
            v: JOURNAL_SCHEMA,
            run: self.run.clone(),
            snapshot_seq: seq,
            snapshot: Some(reader::snapshot_file_name(&self.run, seq)),
            first_seq: self.first_seq,
            max_event_bytes: self.max_event_bytes,
        };
        write_meta(&self.root, &meta)?;
        self.snapshot_seq = seq;
        if let Some(path) = old {
            let _ = fs::remove_file(path);
        }
        Ok(seq)
    }

    /// compact：snapshot + 切新段 + 删 `first_seq..=seq` + 写 `journal.truncated`。
    /// 返回被删区间与切段写下的 `journal.truncated` 事件（没有可删事件时为
    /// `None`）；只有 `on_exceed = compact` 或操作员显式 compact 才调用。
    pub fn compact(
        &mut self,
        state: &Value,
        epoch_ms: u64,
    ) -> Result<(u64, u64, Option<Event>), Error> {
        if self.poisoned {
            return Err(Error::Poisoned);
        }
        self.commit()?;
        let seq = self.next_seq.saturating_sub(1);
        let from = self.first_seq;
        if seq == 0 || from > seq {
            return Ok((from, seq, None));
        }
        if self.snapshot_seq < seq {
            self.write_snapshot(state, seq, epoch_ms)?;
        }

        // 同 seq 的 step snapshot 会被下面的 meta 直接复用，不能删。
        let old_snapshot = self.snapshot_file().filter(|_| self.snapshot_seq < seq);
        // 新段在 meta 指向它之前先建好；同 seq 的残留只可能来自未提交的尝试。
        let new_path = segment_path(&self.root, &self.run, seq + 1);
        if new_path.exists() {
            fs::remove_file(&new_path)?;
        }
        let file = open_segment(&new_path)?;

        let old_file = std::mem::replace(&mut self.file, file);
        drop(old_file);
        self.path = new_path;
        self.segment_first = seq + 1;
        self.snapshot_seq = seq;
        self.first_seq = seq + 1;
        self.events = 0;
        self.bytes = 0;
        self.hit = None;
        let truncated = self.append(
            EventKind::JournalTruncated(JournalTruncated { from, to: seq }),
            epoch_ms,
        )?;
        // 缺口标记先于 meta 落盘：这一步之后无论哪一步崩溃，读到的都是
        // 「旧 meta + 完整旧段 + 一条多余的 truncated」或「新 meta + 标记」。
        if let Err(error) = self.file.sync_data() {
            self.poisoned = true;
            return Err(Error::Io(error));
        }
        self.dirty = false;

        let meta = Meta {
            v: JOURNAL_SCHEMA,
            run: self.run.clone(),
            snapshot_seq: seq,
            snapshot: Some(reader::snapshot_file_name(&self.run, seq)),
            first_seq: seq + 1,
            max_event_bytes: self.max_event_bytes,
        };
        if let Err(error) = write_meta(&self.root, &meta) {
            // 新段与 truncated 已经落盘，meta 失败后内存状态与磁盘不一致：
            // 中毒，必须重新打开，不能继续追加。
            self.poisoned = true;
            return Err(error);
        }
        // 测试注入点：snapshot + meta 已落盘，旧 segment 还没删。
        #[cfg(debug_assertions)]
        crate::platform::test_fault::crash_if("snapshot", None);

        for (first, path) in reader::list_segments(&self.root, &self.run) {
            if first < self.first_seq {
                let _ = fs::remove_file(path);
            }
        }
        if let Some(path) = old_snapshot {
            let _ = fs::remove_file(path);
        }
        sync_dir(&self.root);
        // 测试注入点：compact 已完成（旧 segment 已删、目录已 sync）。
        #[cfg(debug_assertions)]
        crate::platform::test_fault::crash_if("compact", None);
        Ok((from, seq, Some(truncated)))
    }

    fn note_hit(&mut self) {
        if self.hit.is_some() {
            return;
        }
        let limit = self.config.limit;
        if limit.max_events > 0 && self.events >= limit.max_events {
            self.hit = Some(LimitCause::Events);
        } else if limit.max_bytes > 0 && self.bytes >= limit.max_bytes {
            self.hit = Some(LimitCause::Bytes);
        }
    }

    fn recompute_hit(&mut self) {
        self.hit = None;
        self.note_hit();
    }

    fn snapshot_file(&self) -> Option<PathBuf> {
        (self.snapshot_seq > 0).then(|| snapshot_path(&self.root, &self.run, self.snapshot_seq))
    }

    fn write_snapshot(&self, state: &Value, seq: u64, epoch_ms: u64) -> Result<(), Error> {
        let snapshot = Snapshot {
            v: JOURNAL_SCHEMA,
            run: self.run.clone(),
            seq,
            at: iso8601(epoch_ms),
            state: state.clone(),
        };
        let bytes = serde_json::to_vec(&snapshot)
            .map_err(|error| Error::Io(io::Error::new(io::ErrorKind::InvalidData, error)))?;
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(Error::SnapshotTooLarge {
                bytes: bytes.len(),
                max: MAX_SNAPSHOT_BYTES,
            });
        }
        let path = snapshot_path(&self.root, &self.run, seq);
        write_atomic(&path, &bytes)?;
        Ok(())
    }
}

fn open_segment(path: &Path) -> Result<File, Error> {
    let file = OpenOptions::new().append(true).create(true).open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    sync_dir(
        path.parent()
            .ok_or_else(|| Error::Io(io::Error::new(io::ErrorKind::InvalidInput, "no parent")))?,
    );
    Ok(file)
}

fn write_meta(root: &Path, meta: &Meta) -> Result<(), Error> {
    let bytes = serde_json::to_vec(meta)
        .map_err(|error| Error::Io(io::Error::new(io::ErrorKind::InvalidData, error)))?;
    write_atomic(&meta_path(root, &meta.run), &bytes)?;
    Ok(())
}

/// 原子替换：唯一临时文件 → fsync → rename（Unix 同时 fsync 父目录）。
///
/// blob 写入也走这里（[`JournalStore::put_blob`]）：事件里的 blob 引用会随
/// journal fsync，blob 文件必须用同样的落盘强度，掉电后才不会悬空。
pub(super) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent directory"))?;
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("journal");
    let mut tmp = PathBuf::new();
    for _ in 0..8 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.{}-{seq}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let written = (|| -> io::Result<()> {
                    file.write_all(bytes)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        file.set_permissions(fs::Permissions::from_mode(0o600))?;
                    }
                    file.sync_all()
                })();
                if let Err(error) = written {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err(error);
                }
                tmp = candidate;
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    if tmp.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot create a unique journal temp file",
        ));
    }
    match fs::rename(&tmp, path) {
        Ok(()) => {
            sync_dir(parent);
            Ok(())
        }
        Err(first) => {
            #[cfg(windows)]
            if path.exists() {
                fs::remove_file(path)?;
                fs::rename(&tmp, path)?;
                return Ok(());
            }
            let _ = fs::remove_file(&tmp);
            Err(first)
        }
    }
}

fn sync_dir(path: &Path) {
    #[cfg(unix)]
    if let Ok(dir) = File::open(path) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// 截掉最后一段尾部的半行（没有结尾换行的未提交事件）。
fn truncate_half_line(path: &Path) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.metadata()?.len();
    if len == 0 {
        return Ok(());
    }
    let mut chunk = [0u8; 64 * 1024];
    let mut end = len;
    while end > 0 {
        let start = end.saturating_sub(chunk.len() as u64);
        let count = (end - start) as usize;
        file.seek(SeekFrom::Start(start))?;
        use std::io::Read;
        file.read_exact(&mut chunk[..count])?;
        if let Some(position) = chunk[..count].iter().rposition(|byte| *byte == b'\n') {
            file.set_len(start + position as u64 + 1)?;
            file.sync_all()?;
            return Ok(());
        }
        end = start;
    }
    file.set_len(0)?;
    file.sync_all()
}

fn prune_before(root: &Path, run: &str, first_seq: u64) {
    if first_seq <= 1 {
        return;
    }
    for (first, path) in reader::list_segments(root, run) {
        if first < first_seq {
            let _ = fs::remove_file(path);
        }
    }
}

fn prune_orphan_snapshots(root: &Path, run: &str, keep_seq: u64) {
    let prefix = format!("{run}.snapshot.");
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some(rest) = name.strip_prefix(&prefix) else {
            continue;
        };
        let Some(seq) = rest.strip_suffix(".json") else {
            continue;
        };
        let Ok(seq) = seq.parse::<u64>() else {
            continue;
        };
        if seq != keep_seq {
            let _ = fs::remove_file(&path);
        }
    }
}
