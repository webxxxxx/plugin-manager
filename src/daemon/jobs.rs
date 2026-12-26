//! 调用作业表（ADR-0070）：宿主内核的 job 状态、等待者与持久化。
//!
//! 所有能力调用都进入这里：同步的 `tools/call`、`svcd.call`、flow step 和
//! 通过 job API 提交的作业。只有 `persist` 且非内部的作业落
//! `<data>/run/jobs/index.json` 与 `<id>.result.json`；同步调用与内部作业只在
//! 内存，不落盘，也不跨重启。
//!
//! 作业完成回调可能从 daemon 事件循环之外的线程到达（hook worker、builtin
//! worker），所以表用 `Mutex` 共享；用户回调（等待者、同步 sink）一律在锁外
//! 调用，避免重入死锁。

mod store;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::kernel::contract::{CancelToken, Reply, ReplySink};
use crate::kernel::failure::{Class, Failure, Problem, ProblemError, Retry};
use crate::kernel::job::{JobFailure, JobOwner, JobState, JobView};
use crate::platform::paths::Paths;
use crate::wire::message::tool::{tools_call_result_owned, OwnedToolReply};

use super::bridge::fit_result;

/// 同时等待 `job_wait` 的上限。等待者只是控制连接上的一条在途请求；表本身
/// 有界，满了回 `Busy`，不无限增长。
pub(crate) const MAX_JOB_WAITERS: usize = 1024;

/// `job_wait` 的等待窗口上限（ADR-0070 §2）。
pub(crate) const MAX_WAIT_MS: u64 = 30_000;

/// 结果按载体怎么投影成能力值：slot/插件回的是 MCP tools/call 信封，builtin
/// 已经直接回能力值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JobProjector {
    Builtin,
    Slot,
}

impl JobProjector {
    pub(crate) fn project(self, outcome: Result<Reply, Failure>) -> Result<Value, Failure> {
        match outcome {
            Ok(Reply::Value(value)) => match self {
                JobProjector::Builtin => Ok(value),
                JobProjector::Slot => match tools_call_result_owned(value) {
                    OwnedToolReply::Value(value) => Ok(value),
                    OwnedToolReply::Raw(value) => Ok(value),
                    OwnedToolReply::Error(detail) => Err(Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        detail.unwrap_or_else(|| "the plugin reported an error".into()),
                    )),
                },
            },
            Err(failure) => Err(failure),
        }
    }
}

/// 新建一个作业需要的全部事实。
pub(crate) struct JobSpec {
    pub owner: JobOwner,
    pub service: String,
    pub capability: String,
    /// 内部用途标记；`None` 是普通作业。
    pub purpose: Option<String>,
    /// 执行预算（已按契约 `max_timeout` 夹取）。
    pub timeout: Duration,
    /// 通过 job API 提交且非内部的作业落盘；内部作业由 `purpose` 判定。
    pub persist: bool,
    pub projector: JobProjector,
}

/// 刚提交的作业：id 与取消令牌（交给调用进度的 `Invocation`）。
pub(crate) struct JobHandle {
    pub id: String,
    pub cancel: CancelToken,
}

struct JobRecord {
    /// owner 以 `view.owner` 为唯一来源；持久化记录也直接序列化同一个字段。
    view: JobView,
    persisted: bool,
    /// 结果旁挂文件的字节数；失败、内部作业或未落盘时为 0。
    result_bytes: u64,
    projector: JobProjector,
    cancel: CancelToken,
    exec_deadline: Instant,
    /// 同步调用把等待窗口也记在这里：到期就回 Timeout 并终止工作。
    wait_deadline: Option<Instant>,
    /// 同步调用方原本的完成 sink；作业在载体答复前到期/被取消时由这里补发。
    sync_sink: Option<ReplySink>,
}

impl JobRecord {
    /// 内部作业的结果只交付一次；`job_wait` 取走或 30 秒窗口到期后释放。
    fn release_internal_result(&mut self) {
        if !self.persisted && self.view.is_internal() {
            self.view.result = None;
        }
    }
}

/// `job_wait` 注册失败：未知/不可见作业、等待表已满，或持久化结果不可读。
#[derive(Debug)]
pub(crate) enum WaitError {
    Unknown(String),
    Busy,
    Unavailable(ProblemError),
}

struct Waiter {
    job_id: String,
    deadline: Instant,
    callback: Box<dyn FnOnce(JobView) + Send>,
}

struct Table {
    jobs: BTreeMap<String, JobRecord>,
    waiters: Vec<Waiter>,
    next_id: u64,
}

struct Inner {
    table: Mutex<Table>,
    paths: Arc<Paths>,
    ttl: Duration,
    max_per_owner: usize,
    result_bytes_per_owner: u64,
}

/// 可克隆的作业表句柄；回调线程与 daemon 事件循环共用同一张表。
#[derive(Clone)]
pub(crate) struct CallJobs {
    inner: Arc<Inner>,
}

fn lock(table: &Mutex<Table>) -> MutexGuard<'_, Table> {
    table.lock().unwrap_or_else(|poison| poison.into_inner())
}

fn wall_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

fn timeout_failure() -> Failure {
    Failure::new(
        Class::Timeout,
        Retry::After(Duration::from_secs(1)),
        "the call exceeded its execution budget",
    )
}

fn cancelled_failure() -> Failure {
    Failure::new(Class::Cancelled, Retry::Never, "the call was cancelled")
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{:02x}", byte);
    }
    out
}

impl CallJobs {
    pub(crate) fn new(paths: Arc<Paths>, ttl: Duration, max_per_owner: usize) -> CallJobs {
        let dir = paths.run_dir.join("jobs");
        if let Err(error) = fs::create_dir_all(&dir) {
            warn!(
                "cannot create the call-job directory {}: {}",
                dir.display(),
                error
            );
        }
        CallJobs {
            inner: Arc::new(Inner {
                table: Mutex::new(Table {
                    jobs: BTreeMap::new(),
                    waiters: Vec::new(),
                    next_id: 1,
                }),
                paths,
                ttl,
                max_per_owner: max_per_owner.max(1),
                result_bytes_per_owner: 64 * 1024 * 1024,
            }),
        }
    }

    /// 在构造期设置每 owner 的结果字节上限；必须在 `CallJobs` 被克隆前调用。
    pub(crate) fn with_result_bytes_per_owner(mut self, result_bytes_per_owner: u64) -> CallJobs {
        let inner =
            Arc::get_mut(&mut self.inner).expect("CallJobs must be configured before it is shared");
        inner.result_bytes_per_owner = result_bytes_per_owner.max(1);
        self
    }

    fn new_id(table: &mut Table) -> String {
        let mut attempt = 0u64;
        loop {
            let mut bytes = [0u8; 16];
            let suffix = if getrandom::getrandom(&mut bytes).is_ok() {
                hex(&bytes)
            } else {
                table.next_id = table.next_id.saturating_add(1);
                format!("{}-{}", wall_ms(), table.next_id)
            };
            let id = format!("job-{suffix}");
            if !table.jobs.contains_key(&id) {
                return id;
            }
            attempt += 1;
            if attempt > 16 {
                table.next_id = table.next_id.saturating_add(1);
                return format!("job-{}-{}", wall_ms(), table.next_id);
            }
        }
    }

    fn create(&self, spec: JobSpec, sync_sink: Option<ReplySink>) -> JobHandle {
        let started = Instant::now();
        let created_ms = wall_ms();
        let exec_deadline = started + spec.timeout;
        let timeout_ms = duration_ms(spec.timeout);
        let persisted = spec.persist && spec.purpose.is_none();
        let mut table = lock(&self.inner.table);
        let id = Self::new_id(&mut table);
        let view = JobView {
            id: id.clone(),
            state: JobState::Running,
            service: spec.service,
            capability: spec.capability,
            purpose: spec.purpose,
            owner: spec.owner,
            timeout_ms,
            created_at_ms: created_ms,
            started_at_ms: Some(created_ms),
            finished_at_ms: None,
            result: None,
            failure: None,
        };
        let cancel = CancelToken::default();
        let record = JobRecord {
            view: view.clone(),
            persisted,
            result_bytes: 0,
            projector: spec.projector,
            cancel: cancel.clone(),
            exec_deadline,
            wait_deadline: sync_sink.is_some().then_some(exec_deadline),
            sync_sink,
        };
        table.jobs.insert(id.clone(), record);
        if persisted {
            self.write_index(&table);
        }
        JobHandle { id, cancel }
    }

    /// 通过同步调用入口提交：等待窗口等于执行预算，到期回 Timeout 并终止工作。
    pub(crate) fn start_sync(&self, spec: JobSpec, sink: ReplySink) -> JobHandle {
        self.create(spec, Some(sink))
    }

    /// 通过 job API 提交：作业继续到执行预算到期或显式取消，等待窗口由
    /// `job_wait` 决定，不影响作业本身。
    pub(crate) fn start_api(&self, spec: JobSpec) -> JobHandle {
        self.create(spec, None)
    }

    /// 包一层完成 sink：载体答复时先把作业表推到终态/通知等待者，再交给
    /// 同步 sink。作业已经终态（过期/取消/重启）时丢弃迟到结果。
    pub(crate) fn track(&self, id: &str) -> ReplySink {
        let jobs = self.clone();
        let id = id.to_string();
        Box::new(move |outcome| jobs.complete(&id, outcome))
    }

    fn complete(&self, id: &str, outcome: Result<Reply, Failure>) {
        self.finish(id, outcome, true);
    }

    /// 同步调用在派发前被拒（`Rejection`）：作业记失败，但不再调用原来的
    /// 完成 sink（调用方已经按既有拒绝形状回复了）；等待者照常收到终态视图。
    pub(crate) fn reject(&self, id: &str, failure: Failure) {
        self.finish(id, Err(failure), false);
    }

    fn finish(&self, id: &str, outcome: Result<Reply, Failure>, deliver_sync: bool) {
        let (projector, keep_outcome) = {
            let table = lock(&self.inner.table);
            match table.jobs.get(id) {
                Some(record) if !record.view.is_terminal() => {
                    (record.projector, deliver_sync && record.sync_sink.is_some())
                }
                _ => return,
            }
        };
        let mut original = Some(outcome);
        let projected = if keep_outcome {
            let copy = original
                .as_ref()
                .cloned()
                .expect("outcome is present before delivery");
            projector.project(copy)
        } else {
            projector.project(original.take().expect("outcome is present"))
        };
        let mut callbacks = Vec::new();
        let mut sync: Option<(ReplySink, Result<Reply, Failure>)> = None;
        let owner;
        let persisted;
        {
            let mut table = lock(&self.inner.table);
            let ready = {
                let Some(existing) = table.jobs.get(id) else {
                    return;
                };
                if existing.view.is_terminal() {
                    return;
                }
                take_waiters(&mut table, id)
            };
            {
                let Some(record) = table.jobs.get_mut(id) else {
                    return;
                };
                let finished = wall_ms();
                record.view.finished_at_ms = Some(finished);
                match projected {
                    Ok(value) => match fit_result(&self.inner.paths, value) {
                        Ok(value) => {
                            record.view.state = JobState::Completed;
                            record.view.result = Some(value);
                            record.view.failure = None;
                        }
                        Err(detail) => {
                            let failure =
                                Failure::new(Class::ImplementationError, Retry::Never, detail);
                            record.view.state = JobState::Failed;
                            record.view.failure = Some(JobFailure::from_failure(&failure));
                        }
                    },
                    Err(failure) => {
                        record.view.state = if failure.class == Class::Cancelled {
                            JobState::Cancelled
                        } else {
                            JobState::Failed
                        };
                        record.view.failure = Some(JobFailure::from_failure(&failure));
                    }
                }
                let had_sync = record.sync_sink.is_some();
                if let Some(sink) = record.sync_sink.take() {
                    if deliver_sync {
                        sync = Some((
                            sink,
                            original
                                .take()
                                .expect("the original outcome is retained for the sync sink"),
                        ));
                    }
                }
                owner = record.view.owner.clone();
                persisted = record.persisted;
                let internal = record.view.is_internal();
                if persisted {
                    let delivered = if ready.is_empty() {
                        None
                    } else {
                        Some(record.view.clone())
                    };
                    match record.view.result.as_ref() {
                        Some(result) => {
                            if let Some(bytes) = self.write_result(id, result) {
                                record.result_bytes = bytes;
                                record.view.result = None;
                            }
                        }
                        None => record.result_bytes = 0,
                    }
                    if let Some(delivered) = delivered {
                        for waiter in ready {
                            callbacks.push((waiter.callback, delivered.clone()));
                        }
                    }
                } else {
                    let base = record.view.without_result();
                    if internal {
                        if !ready.is_empty() {
                            let mut result = record.view.result.take();
                            for (index, waiter) in ready.into_iter().enumerate() {
                                let mut view = base.clone();
                                if index == 0 {
                                    view.result = result.take();
                                }
                                callbacks.push((waiter.callback, view));
                            }
                        }
                    } else {
                        for waiter in ready {
                            let mut view = base.clone();
                            view.result = record.view.result.clone();
                            callbacks.push((waiter.callback, view));
                        }
                        if had_sync {
                            // 同步调用已经拿到结果；临时作业只保留元数据到 TTL。
                            record.view.result = None;
                        }
                    }
                }
            }
            self.evict_owner(&mut table, &owner, persisted);
            if persisted {
                self.write_index(&table);
            }
        }
        for (callback, view) in callbacks {
            callback(view);
        }
        if let Some((sink, outcome)) = sync {
            sink(outcome);
        }
    }

    /// 事件循环每轮调用：执行预算/同步等待到期、`job_wait` 窗口到期、TTL 清理。
    pub(crate) fn tick(&self) {
        let now = Instant::now();
        let now_ms = wall_ms();
        let mut callbacks: Vec<(Box<dyn FnOnce(JobView) + Send>, JobView)> = Vec::new();
        let mut sync: Vec<(ReplySink, Failure)> = Vec::new();
        {
            let mut table = lock(&self.inner.table);
            let mut changed = false;
            let overdue: Vec<String> = table
                .jobs
                .iter()
                .filter(|(_, record)| {
                    record.view.state == JobState::Running
                        && (now >= record.exec_deadline
                            || record.wait_deadline.is_some_and(|deadline| now >= deadline))
                })
                .map(|(id, _)| id.clone())
                .collect();
            for id in overdue {
                let failure = timeout_failure();
                let Some(record) = table.jobs.get_mut(&id) else {
                    continue;
                };
                if record.view.state != JobState::Running {
                    continue;
                }
                // 执行预算到期是 Timeout 终态，不是显式取消：不置取消令牌，
                // 让载体自己的超时路径完成（slot 写超时行、计 err.timeout、
                // 发 reason=timeout 的 notifications/cancelled 并降级；hook
                // 杀进程树后回 Timeout）；只有显式 job_cancel 才置取消令牌。
                record.view.state = JobState::Failed;
                record.view.finished_at_ms = Some(now_ms);
                record.view.failure = Some(JobFailure::from_failure(&failure));
                let view = record.view.clone();
                let owner = record.view.owner.clone();
                let persisted = record.persisted;
                if let Some(sink) = record.sync_sink.take() {
                    sync.push((sink, failure));
                }
                for waiter in take_waiters(&mut table, &id) {
                    callbacks.push((waiter.callback, view.clone()));
                }
                changed |= persisted;
                changed |= self.evict_owner(&mut table, &owner, persisted);
            }
            let mut remaining = Vec::new();
            let mut expired = Vec::new();
            for waiter in table.waiters.drain(..) {
                if waiter.deadline <= now {
                    expired.push(waiter);
                } else {
                    remaining.push(waiter);
                }
            }
            table.waiters = remaining;
            for waiter in expired {
                if let Some(record) = table.jobs.get(&waiter.job_id) {
                    callbacks.push((waiter.callback, record.view.clone()));
                }
            }
            self.expire_internal_results(&mut table, now_ms);
            changed |= self.cleanup_expired(&mut table, now_ms);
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

    /// 距离下一个需要事件循环处理的时间点还有多久（执行预算、等待窗口、
    /// `job_wait` 截止、TTL 清理）。
    pub(crate) fn next_wait(&self) -> Option<Duration> {
        let now = Instant::now();
        let now_ms = wall_ms();
        let ttl_ms = duration_ms(self.inner.ttl);
        let table = lock(&self.inner.table);
        let mut earliest: Option<Duration> = None;
        let mut consider = |candidate: Duration| {
            earliest = Some(match earliest {
                Some(current) if current <= candidate => current,
                _ => candidate,
            });
        };
        for record in table.jobs.values() {
            if record.view.state == JobState::Running {
                consider(record.exec_deadline.saturating_duration_since(now));
                if let Some(deadline) = record.wait_deadline {
                    consider(deadline.saturating_duration_since(now));
                }
            } else if let Some(finished) = record.view.finished_at_ms {
                let expires = finished.saturating_add(ttl_ms);
                let remaining = expires.saturating_sub(now_ms);
                consider(Duration::from_millis(remaining));
            }
        }
        for waiter in &table.waiters {
            consider(waiter.deadline.saturating_duration_since(now));
        }
        if let Some(internal) = self.next_internal_result_expiry(&table, now_ms) {
            consider(internal);
        }
        earliest
    }

    fn visible<'a>(table: &'a Table, caller: &JobOwner, id: &str) -> Option<&'a JobRecord> {
        let record = table.jobs.get(id)?;
        caller.can_access(&record.view.owner).then_some(record)
    }

    pub(crate) fn get(&self, caller: &JobOwner, id: &str) -> Result<JobView, ProblemError> {
        let table = lock(&self.inner.table);
        let record = Self::visible(&table, caller, id).ok_or_else(|| unknown_job(id))?;
        self.view_with_result(record)
    }

    /// 列出调用方可见的作业。内部作业（带 `purpose`）只出现在 operator 的
    /// 列表里；插件/flow 仍可按 id `get` / `wait` / `cancel` 自己的内部作业。
    pub(crate) fn list(
        &self,
        caller: &JobOwner,
        state: Option<JobState>,
        service: Option<&str>,
        limit: usize,
    ) -> Vec<JobView> {
        let table = lock(&self.inner.table);
        let operator = matches!(caller, JobOwner::Operator);
        let mut jobs: Vec<&JobRecord> = table
            .jobs
            .values()
            .filter(|record| caller.can_access(&record.view.owner))
            .filter(|record| operator || !record.view.is_internal())
            .filter(|record| state.is_none_or(|state| record.view.state == state))
            .filter(|record| service.is_none_or(|service| record.view.service == service))
            .collect();
        jobs.sort_by(|left, right| {
            right
                .view
                .created_at_ms
                .cmp(&left.view.created_at_ms)
                .then_with(|| right.view.id.cmp(&left.view.id))
        });
        jobs.into_iter()
            .take(limit)
            .map(Self::summary_view)
            .collect()
    }

    /// 请求取消：标记取消、通知等待者、把取消令牌交给载体；已经是终态的
    /// 作业原样返回（幂等）。
    pub(crate) fn cancel(&self, caller: &JobOwner, id: &str) -> Result<JobView, ProblemError> {
        let mut callbacks = Vec::new();
        let mut sync = None;
        let view = {
            let mut table = lock(&self.inner.table);
            let owner = {
                let record = Self::visible(&table, caller, id).ok_or_else(|| unknown_job(id))?;
                if record.view.is_terminal() {
                    return self.view_with_result(record);
                }
                record.view.owner.clone()
            };
            let failure = cancelled_failure();
            let record = table
                .jobs
                .get_mut(id)
                .expect("the record was visible above");
            record.cancel.cancel();
            record.view.state = JobState::Cancelled;
            record.view.finished_at_ms = Some(wall_ms());
            record.view.failure = Some(JobFailure::from_failure(&failure));
            let view = record.view.clone();
            if let Some(sink) = record.sync_sink.take() {
                sync = Some((sink, failure));
            }
            let persisted = record.persisted;
            for waiter in take_waiters(&mut table, id) {
                callbacks.push((waiter.callback, view.clone()));
            }
            self.evict_owner(&mut table, &owner, persisted);
            if persisted {
                self.write_index(&table);
            }
            view
        };
        for (callback, view) in callbacks {
            callback(view);
        }
        if let Some((sink, failure)) = sync {
            sink(Err(failure));
        }
        Ok(view)
    }

    /// 注册一次 `job_wait`。`wait_ms` 已由调用方校验；这里按 30 秒上限与调用方
    /// 自身等待预算夹取。作业已终态（或 `wait==0`）时回调立即收到当前视图。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn wait(
        &self,
        caller: &JobOwner,
        id: &str,
        wait_ms: Option<u64>,
        caller_budget_ms: Option<u64>,
        callback: Box<dyn FnOnce(JobView) + Send>,
    ) -> Result<(), WaitError> {
        let requested = wait_ms.unwrap_or(MAX_WAIT_MS).min(MAX_WAIT_MS);
        let wait_ms = caller_budget_ms
            .map(|budget| requested.min(budget))
            .unwrap_or(requested);
        {
            let mut table = lock(&self.inner.table);
            if let Some(view) = self.take_terminal_view(&mut table, caller, id)? {
                drop(table);
                callback(view);
                return Ok(());
            }
            if wait_ms == 0 {
                let view = Self::visible(&table, caller, id)
                    .ok_or_else(|| WaitError::Unknown(id.to_string()))?
                    .view
                    .clone();
                drop(table);
                callback(view);
                return Ok(());
            }
            if table.waiters.len() >= MAX_JOB_WAITERS {
                return Err(WaitError::Busy);
            }
            let deadline = Instant::now() + Duration::from_millis(wait_ms);
            let job_id = id.to_string();
            table.waiters.push(Waiter {
                job_id,
                deadline,
                callback,
            });
        }
        Ok(())
    }

    #[cfg(test)]
    fn wait_count(&self) -> usize {
        lock(&self.inner.table).waiters.len()
    }
}

fn unknown_job(id: &str) -> ProblemError {
    Problem::Invalid.error(format!("unknown job {id}"))
}

fn take_waiters(table: &mut Table, job_id: &str) -> Vec<Waiter> {
    let mut ready = Vec::new();
    let mut remaining = Vec::new();
    for waiter in table.waiters.drain(..) {
        if waiter.job_id == job_id {
            ready.push(waiter);
        } else {
            remaining.push(waiter);
        }
    }
    table.waiters = remaining;
    ready
}

pub(crate) fn duration_ms(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}
