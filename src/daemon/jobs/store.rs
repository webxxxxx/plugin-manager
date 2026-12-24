//! 调用作业的持久化与保留策略（ADR-0070）。
//!
//! 只有通过 job API 提交的作业落 `<data>/run/jobs/<id>.json`；同步调用只在
//! 父模块的内存表里。启动时把运行中的持久记录标 `interrupted`（不自动续跑），
//! 已完成的结果在 TTL 内继续可读，过期或超出每 owner 上限的旧记录清掉。

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::kernel::contract::CancelToken;
use crate::kernel::job::{JobOwner, JobState, JobView};
use crate::platform::paths::Paths;

use super::{duration_ms, lock, wall_ms, CallJobs, JobProjector, JobRecord, Table};

impl CallJobs {
    fn jobs_dir(&self) -> PathBuf {
        self.inner.paths.run_dir.join("jobs")
    }

    fn record_path(&self, id: &str) -> PathBuf {
        self.jobs_dir().join(format!("{id}.json"))
    }

    pub(super) fn write_record(&self, view: &JobView) {
        let path = self.record_path(&view.id);
        let Ok(text) = serde_json::to_vec_pretty(view) else {
            warn!("call job {}: cannot serialize the record", view.id);
            return;
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(error) = fs::write(&tmp, &text) {
            warn!(
                "call job {}: cannot write {}: {}",
                view.id,
                tmp.display(),
                error
            );
            return;
        }
        #[cfg(windows)]
        let _ = fs::remove_file(&path);
        if let Err(error) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            warn!(
                "call job {}: cannot publish {}: {}",
                view.id,
                path.display(),
                error
            );
        }
    }

    /// 启动时恢复持久化记录：运行中/stopping 的作业标 `interrupted`（不重跑），
    /// 已完成的结果在 TTL 内继续可读，过期的与超出每 owner 上限的旧记录清掉。
    pub(crate) fn load(&self) {
        let dir = self.jobs_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                warn!("call job: cannot read {}: {}", dir.display(), error);
                return;
            }
        };
        let now_ms = wall_ms();
        let now = Instant::now();
        let mut loaded = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let Ok(text) = fs::read(&path) else {
                continue;
            };
            let Ok(view) = serde_json::from_slice::<JobView>(&text) else {
                warn!("call job: ignoring invalid record {}", path.display());
                continue;
            };
            let file_id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default()
                .to_string();
            if view.id != file_id {
                warn!(
                    "call job: record {} names job {}; ignoring",
                    path.display(),
                    view.id
                );
                continue;
            }
            let Some(owner) = JobOwner::parse(&view.owner) else {
                warn!(
                    "call job {}: unknown owner {:?}; ignoring",
                    view.id, view.owner
                );
                continue;
            };
            loaded.push((view, owner));
        }
        let mut table = lock(&self.inner.table);
        for (mut view, owner) in loaded {
            if view.state == JobState::Running {
                view.state = JobState::Interrupted;
                view.finished_at_ms = Some(now_ms);
                view.result = None;
                view.failure = None;
                self.write_record(&view);
            }
            let record = JobRecord {
                view,
                owner,
                persisted: true,
                projector: JobProjector::Builtin,
                cancel: CancelToken::default(),
                exec_deadline: now,
                wait_deadline: None,
                sync_sink: None,
            };
            table.jobs.insert(record.view.id.clone(), record);
        }
        cleanup_expired(&mut table, now_ms, self.inner.ttl, &self.inner.paths);
        evict_all_owners(&mut table, self.inner.max_per_owner, &self.inner.paths);
    }
}

/// 清掉 TTL 到期的终态作业（内存与落盘）。
pub(super) fn cleanup_expired(table: &mut Table, now_ms: u64, ttl: Duration, paths: &Paths) {
    let ttl_ms = duration_ms(ttl);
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
    for (id, persisted) in expired {
        table.jobs.remove(&id);
        if persisted {
            remove_record(paths, &id);
        }
    }
}

/// 每 owner 只保留最近的 `max` 条终态作业；旧的先删（运行中的不算）。
pub(super) fn evict_owner(table: &mut Table, owner: &JobOwner, max: usize, paths: &Paths) {
    let mut terminals: Vec<(u64, u64, String, bool)> = table
        .jobs
        .iter()
        .filter(|(_, record)| record.owner == *owner && record.view.is_terminal())
        .map(|(id, record)| {
            (
                record.view.finished_at_ms.unwrap_or(0),
                record.view.created_at_ms,
                id.clone(),
                record.persisted,
            )
        })
        .collect();
    if terminals.len() <= max {
        return;
    }
    terminals.sort();
    let remove = terminals.len() - max;
    for (_, _, id, persisted) in terminals.into_iter().take(remove) {
        table.jobs.remove(&id);
        if persisted {
            remove_record(paths, &id);
        }
    }
}

pub(super) fn evict_all_owners(table: &mut Table, max: usize, paths: &Paths) {
    let owners: Vec<JobOwner> = {
        let mut seen = std::collections::BTreeSet::new();
        table
            .jobs
            .values()
            .filter_map(|record| {
                seen.insert(record.owner.clone())
                    .then(|| record.owner.clone())
            })
            .collect()
    };
    for owner in owners {
        evict_owner(table, &owner, max, paths);
    }
}

fn remove_record(paths: &Paths, id: &str) {
    let path = jobs_dir_in(paths).join(format!("{id}.json"));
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

fn jobs_dir_in(paths: &Paths) -> PathBuf {
    paths.run_dir.join("jobs")
}

/// 测试（以及诊断）只需要知道目录约定；不暴露给生产调用方。
#[cfg(test)]
pub(super) fn job_file(paths: &Paths, id: &str) -> PathBuf {
    jobs_dir_in(paths).join(format!("{id}.json"))
}
