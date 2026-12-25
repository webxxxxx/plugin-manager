//! 调用作业的持久化与保留策略（ADR-0070）。
//!
//! 通过 job API 提交且非内部的作业落 `<data>/run/jobs/index.json`（全部元数据，
//! 不含结果）和 `<id>.result.json`（结果）。启动只读索引，结果按需读取；内部
//! 作业不落盘。启动时把运行中的记录标 `interrupted`（不自动续跑）；过期或超出
//! 每 owner 条数 / 结果字节上限的旧记录与结果文件一起清理。

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::kernel::contract::CancelToken;
use crate::kernel::failure::{Class, Failure, Problem, ProblemError, Retry};
use crate::kernel::job::{JobOwner, JobState, JobView};
use crate::platform::paths::Paths;

use super::{
    duration_ms, lock, take_waiters, wall_ms, CallJobs, JobProjector, JobRecord, Table, WaitError,
};

const INDEX_FILE: &str = "index.json";
const RESULT_SUFFIX: &str = ".result.json";
/// 内部作业结果在终态后最多等待多久被 `job_wait` 取走；过期即释放。
pub(super) const INTERNAL_RESULT_GRACE_MS: u64 = 30_000;

/// 作业持久化目录的唯一拼法：`<data>/run/jobs`。
fn jobs_dir(paths: &Paths) -> PathBuf {
    paths.run_dir.join("jobs")
}

fn index_path(paths: &Paths) -> PathBuf {
    jobs_dir(paths).join(INDEX_FILE)
}

fn result_path(paths: &Paths, id: &str) -> PathBuf {
    jobs_dir(paths).join(format!("{id}{RESULT_SUFFIX}"))
}

/// 同目录临时文件 + rename：读者要么看到旧文件，要么看到新文件。
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("tmp");
    if let Err(error) = fs::write(&temporary, bytes) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temporary, path) {
        let _ = fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(())
}

fn remove_result(paths: &Paths, id: &str) {
    let path = result_path(paths, id);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warn!(
            "call job {}: cannot remove {}: {}",
            id,
            path.display(),
            error
        ),
    }
}

impl CallJobs {
    /// 写全部持久化作业的元数据索引；结果永远不进这个文件。
    pub(super) fn write_index(&self, table: &Table) {
        let mut index = BTreeMap::new();
        for (id, record) in &table.jobs {
            if !record.persisted {
                continue;
            }
            let mut view = record.view.clone();
            view.result = None;
            index.insert(id.clone(), view);
        }
        let Ok(bytes) = serde_json::to_vec_pretty(&index) else {
            warn!("call job: cannot serialize the index");
            return;
        };
        let path = index_path(&self.inner.paths);
        if let Err(error) = write_atomic(&path, &bytes) {
            warn!("call job: cannot write {}: {}", path.display(), error);
        }
    }

    /// 写一个持久化作业的结果文件，返回写入字节数。结果文件按 id 旁挂，
    /// 索引只记元数据；读侧不解析这个文件就不占它的内存。
    pub(super) fn write_result(&self, id: &str, result: &Value) -> Option<u64> {
        let Ok(bytes) = serde_json::to_vec(result) else {
            warn!("call job {}: cannot serialize the result", id);
            return None;
        };
        let path = result_path(&self.inner.paths, id);
        match write_atomic(&path, &bytes) {
            Ok(()) => Some(bytes.len() as u64),
            Err(error) => {
                warn!(
                    "call job {}: cannot write {}: {}",
                    id,
                    path.display(),
                    error
                );
                None
            }
        }
    }

    fn load_result(&self, id: &str) -> Result<Value, ProblemError> {
        let path = result_path(&self.inner.paths, id);
        let bytes = fs::read(&path).map_err(|error| {
            Problem::Internal.error(format!(
                "call job {id}: cannot read result {}: {error}",
                path.display()
            ))
        })?;
        serde_json::from_slice(&bytes).map_err(|error| {
            Problem::Internal.error(format!(
                "call job {id}: invalid result {}: {error}",
                path.display()
            ))
        })
    }

    /// 把记录变成对外视图：持久化完成作业的结果从旁挂文件按需读取。
    pub(super) fn view_with_result(&self, record: &JobRecord) -> Result<JobView, ProblemError> {
        let mut view = record.view.clone();
        if record.persisted && view.state == JobState::Completed && view.result.is_none() {
            view.result = Some(self.load_result(&view.id)?);
        }
        Ok(view)
    }

    /// `job_list` 只给摘要；任何作业都不在列表里携带完整结果。
    pub(super) fn summary_view(record: &JobRecord) -> JobView {
        let mut view = record.view.clone();
        view.result = None;
        view
    }

    /// 启动时恢复元数据索引并清理旧格式/孤立文件；结果留在磁盘上按需读取。
    pub(crate) fn load(&self) {
        let dir = jobs_dir(&self.inner.paths);
        let index = index_path(&self.inner.paths);
        let mut loaded = BTreeMap::new();
        let mut index_usable = true;
        match fs::read(&index) {
            Ok(bytes) => match serde_json::from_slice::<BTreeMap<String, JobView>>(&bytes) {
                Ok(value) => loaded = value,
                Err(error) => {
                    warn!(
                        "call job: ignoring invalid index {}: {}",
                        index.display(),
                        error
                    );
                    index_usable = match fs::remove_file(&index) {
                        Ok(()) => true,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
                        Err(error) => {
                            warn!(
                                "call job: cannot remove invalid index {}: {}",
                                index.display(),
                                error
                            );
                            false
                        }
                    };
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                warn!("call job: cannot read {}: {}", index.display(), error);
                index_usable = false;
            }
        }

        let mut legacy = 0usize;
        match fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                        continue;
                    };
                    if name == INDEX_FILE {
                        continue;
                    }
                    if name.ends_with(".tmp") {
                        let _ = fs::remove_file(&path);
                        continue;
                    }
                    if let Some(id) = name.strip_suffix(RESULT_SUFFIX) {
                        if index_usable && !loaded.contains_key(id) {
                            let _ = fs::remove_file(&path);
                        }
                        continue;
                    }
                    if name.ends_with(".json") {
                        match fs::remove_file(&path) {
                            Ok(()) => legacy += 1,
                            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                            Err(error) => warn!(
                                "call job: cannot remove legacy record {}: {}",
                                path.display(),
                                error
                            ),
                        }
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => warn!("call job: cannot read {}: {}", dir.display(), error),
        }
        if legacy > 0 {
            warn!("call job: removed {legacy} legacy job record(s)");
        }

        let now_ms = wall_ms();
        let now = Instant::now();
        let mut changed = false;
        let mut table = lock(&self.inner.table);
        for (id, mut view) in loaded {
            if view.id != id {
                warn!(
                    "call job: index entry {} names job {}; ignoring",
                    id, view.id
                );
                changed = true;
                continue;
            }
            // 索引是元数据源；即使外部把结果写进来了也不让它常驻。
            view.result = None;
            if view.state == JobState::Running {
                view.state = JobState::Interrupted;
                view.finished_at_ms = Some(now_ms);
                view.failure = None;
                changed = true;
            }
            let result_bytes = if view.state == JobState::Completed {
                fs::metadata(result_path(&self.inner.paths, &id))
                    .map(|meta| meta.len())
                    .unwrap_or(0)
            } else {
                0
            };
            table.jobs.insert(
                id,
                JobRecord {
                    view,
                    persisted: true,
                    projector: JobProjector::Builtin,
                    cancel: CancelToken::default(),
                    exec_deadline: now,
                    wait_deadline: None,
                    sync_sink: None,
                    result_bytes,
                },
            );
        }
        changed |= self.cleanup_expired(&mut table, now_ms);
        changed |= self.evict_all_owners(&mut table);
        if changed {
            self.write_index(&table);
        }
    }

    /// 清掉 TTL 到期的终态作业（内存与落盘）。
    pub(super) fn cleanup_expired(&self, table: &mut Table, now_ms: u64) -> bool {
        let ttl_ms = duration_ms(self.inner.ttl);
        let expired: Vec<(String, bool)> = table
            .jobs
            .iter()
            .filter(|(_, record)| {
                record.view.is_terminal()
                    && record
                        .view
                        .finished_at_ms
                        .is_some_and(|finished| finished.saturating_add(ttl_ms) <= now_ms)
            })
            .map(|(id, record)| (id.clone(), record.persisted))
            .collect();
        let mut changed = false;
        for (id, persisted) in expired {
            table.jobs.remove(&id);
            if persisted {
                remove_result(&self.inner.paths, &id);
                changed = true;
            }
        }
        changed
    }

    /// 每 owner 的保留额度只在同一类作业内计算：持久化作业与同步临时作业各自
    /// 有界，互不淘汰；运行中的作业不计入。旧终态先删（文件一并清理）。
    /// 持久化作业还受结果字节上限约束，按完成时间先淘汰带结果的旧作业。
    pub(super) fn evict_owner(&self, table: &mut Table, owner: &JobOwner, persisted: bool) -> bool {
        let mut changed = false;
        let mut terminals: Vec<(u64, u64, String)> = table
            .jobs
            .iter()
            .filter(|(_, record)| {
                record.view.owner == *owner
                    && record.persisted == persisted
                    && record.view.is_terminal()
            })
            .map(|(id, record)| {
                (
                    record.view.finished_at_ms.unwrap_or(0),
                    record.view.created_at_ms,
                    id.clone(),
                )
            })
            .collect();
        if terminals.len() > self.inner.max_per_owner {
            terminals.sort();
            let remove = terminals.len() - self.inner.max_per_owner;
            for (_, _, id) in terminals.into_iter().take(remove) {
                if table.jobs.remove(&id).is_some() && persisted {
                    remove_result(&self.inner.paths, &id);
                    changed = true;
                }
            }
        }
        if persisted {
            let mut total: u64 = table
                .jobs
                .values()
                .filter(|record| {
                    record.persisted && record.view.owner == *owner && record.view.is_terminal()
                })
                .map(|record| record.result_bytes)
                .sum();
            if total > self.inner.result_bytes_per_owner {
                let mut candidates: Vec<(u64, u64, String, u64)> = table
                    .jobs
                    .iter()
                    .filter(|(_, record)| {
                        record.persisted
                            && record.view.owner == *owner
                            && record.view.is_terminal()
                            && record.result_bytes > 0
                    })
                    .map(|(id, record)| {
                        (
                            record.view.finished_at_ms.unwrap_or(0),
                            record.view.created_at_ms,
                            id.clone(),
                            record.result_bytes,
                        )
                    })
                    .collect();
                candidates.sort();
                for (_, _, id, bytes) in candidates {
                    if total <= self.inner.result_bytes_per_owner {
                        break;
                    }
                    if table.jobs.remove(&id).is_some() {
                        remove_result(&self.inner.paths, &id);
                        total = total.saturating_sub(bytes);
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    pub(super) fn evict_all_owners(&self, table: &mut Table) -> bool {
        let owners: BTreeSet<JobOwner> = table
            .jobs
            .values()
            .filter(|record| record.persisted)
            .map(|record| record.view.owner.clone())
            .collect();
        let mut changed = false;
        for owner in owners {
            changed |= self.evict_owner(table, &owner, true);
        }
        changed
    }

    /// 内部作业的结果不落盘，终态后第一次被 `job_wait` 取走，或者超过窗口
    /// 自动释放；元数据仍按 TTL 保留给 operator 查询。
    pub(super) fn expire_internal_results(&self, table: &mut Table, now_ms: u64) {
        for record in table.jobs.values_mut() {
            let expired = !record.persisted
                && record.view.is_internal()
                && record.view.result.is_some()
                && record.view.finished_at_ms.is_some_and(|finished| {
                    finished.saturating_add(INTERNAL_RESULT_GRACE_MS) <= now_ms
                });
            if expired {
                record.release_internal_result();
            }
        }
    }

    /// 内部作业未读结果的最近清理时间，供事件循环按需唤醒。
    pub(super) fn next_internal_result_expiry(
        &self,
        table: &Table,
        now_ms: u64,
    ) -> Option<Duration> {
        table
            .jobs
            .values()
            .filter_map(|record| {
                if record.persisted || !record.view.is_internal() || record.view.result.is_none() {
                    return None;
                }
                record.view.finished_at_ms.map(|finished| {
                    Duration::from_millis(
                        finished
                            .saturating_add(INTERNAL_RESULT_GRACE_MS)
                            .saturating_sub(now_ms),
                    )
                })
            })
            .min()
    }

    /// 终态 job 的对外视图；持久化结果在这里按需读盘。内部作业的结果只交付这一次。
    pub(super) fn take_terminal_view(
        &self,
        table: &mut Table,
        caller: &JobOwner,
        id: &str,
    ) -> Result<Option<JobView>, WaitError> {
        let Some(record) = CallJobs::visible(table, caller, id) else {
            return Err(WaitError::Unknown(id.to_string()));
        };
        if !record.view.is_terminal() {
            return Ok(None);
        }
        let view = self
            .view_with_result(record)
            .map_err(WaitError::Unavailable)?;
        if let Some(record) = table.jobs.get_mut(id) {
            record.release_internal_result();
        }
        Ok(Some(view))
    }

    /// daemon 关闭：运行中的作业标 `interrupted`（持久化的立即落盘），取消令牌
    /// 交给载体；不再自动续跑。
    pub(crate) fn shutdown(&self) {
        let now_ms = wall_ms();
        let mut callbacks = Vec::new();
        let mut sync = Vec::new();
        {
            let mut table = lock(&self.inner.table);
            let running: Vec<String> = table
                .jobs
                .iter()
                .filter(|(_, record)| record.view.state == JobState::Running)
                .map(|(id, _)| id.clone())
                .collect();
            let mut changed = false;
            for id in running {
                let Some(record) = table.jobs.get_mut(&id) else {
                    continue;
                };
                record.cancel.cancel();
                record.view.state = JobState::Interrupted;
                record.view.finished_at_ms = Some(now_ms);
                record.view.result = None;
                record.view.failure = None;
                let view = record.view.clone();
                let persisted = record.persisted;
                if let Some(sink) = record.sync_sink.take() {
                    sync.push((
                        sink,
                        Failure::new(Class::Cancelled, Retry::Never, "daemon is shutting down"),
                    ));
                }
                for waiter in take_waiters(&mut table, &id) {
                    callbacks.push((waiter.callback, view.clone()));
                }
                changed |= persisted;
            }
            if changed {
                self.write_index(&table);
            }
        }
        for (callback, view) in callbacks {
            callback(view);
        }
        for (sink, failure) in sync {
            sink(Err(failure));
        }
    }
}

#[cfg(test)]
pub(super) fn index_file(paths: &Paths) -> PathBuf {
    index_path(paths)
}

#[cfg(test)]
pub(super) fn result_file(paths: &Paths, id: &str) -> PathBuf {
    result_path(paths, id)
}

#[cfg(test)]
pub(super) fn legacy_file(paths: &Paths, id: &str) -> PathBuf {
    jobs_dir(paths).join(format!("{id}.json"))
}

#[cfg(test)]
pub(super) fn index_has(paths: &Paths, id: &str) -> bool {
    fs::read(index_path(paths))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, JobView>>(&bytes).ok())
        .is_some_and(|index| index.contains_key(id))
}
