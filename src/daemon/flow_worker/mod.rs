//! durable activity 的 Worker 控制面（ADR-0083 §5）。
//!
//! Worker 通过 `svcd.call` 的 `flow` 服务调用 `worker.register/claim/heartbeat/finish`；
//! 这条通道不在 `svcd.*` 管理工具表里，也不进入 flow target 目录。Worker 只上报结果，
//! 不拥有 WorkUnit 状态。租约/心跳是进程内状态，状态转换写回 run journal。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::flow::binding::ResolvedBinding;
use crate::flow::event::{AttemptFinished, AttemptLeaseLost, AttemptLeased, EventKind};
use crate::flow::journal::JournalStore;
use crate::flow::run::RunError;
use crate::flow::runlog::{replay_work, RunLog};
use crate::flow::work::{AttemptOutcome, AttemptState, RequestGroupSpec, WorkView};
use crate::kernel::failure::{Problem, ProblemError};
use super::permissions::Principal;
mod request_group;
/// 未在 `flow_worker_slots` 中声明的 provider 的默认槽数。
pub(crate) const DEFAULT_WORKER_SLOTS: usize = 4;
const DEFAULT_LEASE_MS: u64 = 60_000;
const DEFAULT_HEARTBEAT_MS: u64 = 20_000;
const MAX_CLAIM_BATCH: usize = 64;
const CLAIM_RETRY_AFTER_MS: u64 = 1_000;

static BOOT_SEQ: AtomicU64 = AtomicU64::new(0);

fn boot_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let seq = BOOT_SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}-{}", std::process::id(), now, seq)
}

fn invalid(detail: impl Into<String>) -> ProblemError {
    ProblemError::new(Problem::Invalid, detail)
}

fn conflict(code: &str, detail: impl Into<String>) -> ProblemError {
    ProblemError::new(Problem::Conflict, detail).with_code(code)
}

fn internal(detail: impl Into<String>) -> ProblemError {
    ProblemError::new(Problem::Internal, detail)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegisterArgs {
    provider: String,
    #[serde(default)]
    capacity: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimArgs {
    session_id: String,
    request_id: String,
    #[serde(default)]
    max: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeartbeatLease {
    attempt_id: String,
    lease_id: String,
    fence: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HeartbeatArgs {
    session_id: String,
    leases: Vec<HeartbeatLease>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FinishArgs {
    session_id: String,
    attempt_id: String,
    lease_id: String,
    fence: u64,
    status: AttemptOutcome,
    #[serde(default)]
    output: Option<Value>,
    #[serde(default)]
    error: Option<RunError>,
    #[serde(default)]
    request_group: Option<RequestGroupSpec>,
    #[serde(default)]
    worker_context: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Grant {
    attempt_id: String,
    work_unit_id: String,
    lease_id: String,
    fence: u64,
    lease_expires_at_ms: u64,
    provider: String,
    node: String,
    uses: String,
    binding: ResolvedBinding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_blob: Option<crate::flow::event::BlobRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    worker_context: Option<Value>,
}

#[derive(Clone)]
struct WorkerSession {
    id: String,
    plugin: String,
    provider: String,
    capacity: usize,
    lease_ms: u64,
    heartbeat_ms: u64,
    claims: BTreeMap<String, Vec<Grant>>,
    finishes: BTreeMap<String, FinishMemo>,
}

#[derive(Clone)]
struct FinishMemo {
    args: FinishArgs,
    response: Value,
}

#[derive(Clone)]
struct LeaseRecord {
    run_id: String,
    work_unit_id: String,
    attempt_id: String,
    session_id: String,
    lease_id: String,
    fence: u64,
    expires_at_ms: u64,
    provider: String,
}

pub(crate) struct WorkerRuntime {
    journal: JournalStore,
    slots: BTreeMap<String, usize>,
    sessions: BTreeMap<String, WorkerSession>,
    leases: BTreeMap<String, LeaseRecord>,
    boot: String,
    next_session: u64,
    next_lease: u64,
}

impl WorkerRuntime {
    pub(crate) fn new(journal: JournalStore, slots: BTreeMap<String, usize>) -> WorkerRuntime {
        WorkerRuntime {
            journal,
            slots,
            sessions: BTreeMap::new(),
            leases: BTreeMap::new(),
            boot: boot_id(),
            next_session: 1,
            next_lease: 1,
        }
    }

    pub(crate) fn capacity_for(&self, provider: &str) -> usize {
        self.slots
            .get(provider)
            .copied()
            .unwrap_or(DEFAULT_WORKER_SLOTS)
            .clamp(1, 1024)
    }

    pub(crate) fn command(
        &mut self,
        principal: &Principal,
        capability: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let plugin = match principal {
            Principal::Plugin(plugin) => plugin,
            Principal::Operator => {
                return Err(invalid("flow worker control requires a plugin principal"));
            }
        };
        match capability {
            "worker.register" => self.register(plugin, arguments, now_ms),
            "worker.claim" => self.claim(plugin, arguments, now_ms),
            "worker.heartbeat" => self.heartbeat(plugin, arguments, now_ms),
            "worker.finish" => self.finish(plugin, arguments, now_ms),
            _ => Err(Problem::UnknownService
                .error(format!("unknown flow worker capability {capability:?}"))),
        }
    }

    fn register(
        &mut self,
        plugin: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let args: RegisterArgs = serde_json::from_value(arguments.clone())
            .map_err(|error| invalid(error.to_string()))?;
        if args.provider.trim().is_empty() || args.provider != plugin {
            return Err(conflict(
                "provider_forbidden",
                format!(
                    "plugin {plugin} may only register its own provider, not {:?}",
                    args.provider
                ),
            ));
        }
        let max = self.capacity_for(&args.provider);
        let requested = args.capacity.unwrap_or(max);
        if requested == 0 || requested > 1024 {
            return Err(invalid("worker capacity must be between 1 and 1024"));
        }
        let capacity = requested.min(max).max(1);
        self.expire_leases(now_ms)?;
        let id = format!("ws-{}-{}", self.boot, self.next_session);
        self.next_session += 1;
        let session = WorkerSession {
            id: id.clone(),
            plugin: plugin.to_string(),
            provider: args.provider.clone(),
            capacity,
            lease_ms: DEFAULT_LEASE_MS,
            heartbeat_ms: DEFAULT_HEARTBEAT_MS,
            claims: BTreeMap::new(),
            finishes: BTreeMap::new(),
        };
        let lease_ms = session.lease_ms;
        let heartbeat_ms = session.heartbeat_ms;
        self.sessions.insert(id.clone(), session);
        Ok(json!({
            "session_id": id,
            "provider": args.provider,
            "capacity": capacity,
            "lease_ms": lease_ms,
            "heartbeat_ms": heartbeat_ms,
        }))
    }

    fn claim(
        &mut self,
        plugin: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let args: ClaimArgs = serde_json::from_value(arguments.clone())
            .map_err(|error| invalid(error.to_string()))?;
        if args.request_id.trim().is_empty() {
            return Err(invalid("claim request_id must not be empty"));
        }
        self.expire_leases(now_ms)?;
        let session = self
            .sessions
            .get(&args.session_id)
            .cloned()
            .ok_or_else(|| conflict("unknown_session", "worker session 不存在或已因重启失效"))?;
        if session.plugin != plugin {
            return Err(conflict(
                "session_forbidden",
                "worker session 不属于当前插件",
            ));
        }
        if let Some(previous) = session.claims.get(&args.request_id) {
            if !previous.is_empty()
                && previous
                    .iter()
                    .all(|grant| self.grant_is_active(&session, grant))
            {
                return Ok(json!({ "grants": previous }));
            }
        }
        let max = args.max.unwrap_or(1).clamp(1, MAX_CLAIM_BATCH);
        let provider_capacity = self.capacity_for(&session.provider);
        let mut provider_free = provider_capacity.saturating_sub(
            self.leases
                .values()
                .filter(|lease| lease.provider == session.provider)
                .count(),
        );
        let mut session_free = session
            .capacity
            .saturating_sub(self.session_lease_count(&session.id));
        if provider_free == 0 || session_free == 0 {
            return Ok(json!({
                "grants": [],
                "retry_after_ms": CLAIM_RETRY_AFTER_MS,
            }));
        }
        let snapshots = self.work_snapshots()?;
        let mut max_fence = max_work_fence(&snapshots);
        for lease in self.leases.values() {
            max_fence = max_fence.max(lease.fence);
        }
        let mut candidates = Vec::new();
        for (run_id, view) in &snapshots {
            for attempt in view.attempts.values() {
                if attempt.state != AttemptState::Queued {
                    continue;
                }
                let Some(unit) = view.work_units.get(&attempt.work_unit_id) else {
                    continue;
                };
                if unit.state.is_terminal() || unit.binding.provider != session.provider {
                    continue;
                }
                if self.leases.contains_key(&attempt.id) {
                    continue;
                }
                candidates.push((run_id.clone(), unit.clone(), attempt.clone()));
            }
        }
        candidates.sort_by(|left, right| {
            (&left.0, &left.1.id, left.2.ordinal, &left.2.id).cmp(&(
                &right.0,
                &right.1.id,
                right.2.ordinal,
                &right.2.id,
            ))
        });
        let mut grants = Vec::new();
        for (run_id, unit, attempt) in candidates {
            if grants.len() >= max || provider_free == 0 || session_free == 0 {
                break;
            }
            let lease_id = format!("lease-{}-{}", self.boot, self.next_lease);
            self.next_lease += 1;
            let fence = max_fence + 1;
            max_fence = fence;
            let expires_at_ms = now_ms.saturating_add(session.lease_ms);
            let event = EventKind::AttemptLeased(AttemptLeased {
                work_unit_id: unit.id.clone(),
                attempt_id: attempt.id.clone(),
                session_id: session.id.clone(),
                lease_id: lease_id.clone(),
                fence,
                lease_expires_at_ms: expires_at_ms,
            });
            if let Err(error) = self.append_work(&run_id, event, now_ms) {
                if !grants.is_empty() {
                    if let Some(current) = self.sessions.get_mut(&args.session_id) {
                        current.claims.insert(args.request_id.clone(), grants);
                    }
                }
                return Err(error);
            }
            let input = attempt.input.clone().or_else(|| unit.input.clone());
            let input_blob = attempt
                .input_blob
                .clone()
                .or_else(|| unit.input_blob.clone());
            let input_preview = attempt
                .input_preview
                .clone()
                .or_else(|| unit.input_preview.clone());
            let worker_context = attempt
                .worker_context
                .clone()
                .or_else(|| unit.worker_context.clone());
            let grant = Grant {
                attempt_id: attempt.id.clone(),
                work_unit_id: unit.id.clone(),
                lease_id: lease_id.clone(),
                fence,
                lease_expires_at_ms: expires_at_ms,
                provider: unit.binding.provider.clone(),
                node: unit.node.clone(),
                uses: unit.uses.clone(),
                binding: unit.binding.clone(),
                input,
                input_blob,
                input_preview,
                worker_context,
            };
            grants.push(grant);
            self.leases.insert(
                attempt.id.clone(),
                LeaseRecord {
                    run_id,
                    work_unit_id: unit.id,
                    attempt_id: attempt.id,
                    session_id: session.id.clone(),
                    lease_id,
                    fence,
                    expires_at_ms,
                    provider: session.provider.clone(),
                },
            );
            provider_free -= 1;
            session_free -= 1;
        }
        if let Some(current) = self.sessions.get_mut(&args.session_id) {
            if grants.is_empty() {
                current.claims.remove(&args.request_id);
            } else {
                current
                    .claims
                    .insert(args.request_id.clone(), grants.clone());
            }
        }
        if grants.is_empty() {
            Ok(json!({
                "grants": [],
                "retry_after_ms": CLAIM_RETRY_AFTER_MS,
            }))
        } else {
            Ok(json!({ "grants": grants }))
        }
    }

    fn heartbeat(
        &mut self,
        plugin: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let args: HeartbeatArgs = serde_json::from_value(arguments.clone())
            .map_err(|error| invalid(error.to_string()))?;
        self.expire_leases(now_ms)?;
        let session = self
            .sessions
            .get(&args.session_id)
            .cloned()
            .ok_or_else(|| conflict("unknown_session", "worker session 不存在或已因重启失效"))?;
        if session.plugin != plugin {
            return Err(conflict(
                "session_forbidden",
                "worker session 不属于当前插件",
            ));
        }
        let mut controls = Vec::with_capacity(args.leases.len());
        for requested in &args.leases {
            let lease = self
                .leases
                .get(&requested.attempt_id)
                .ok_or_else(|| conflict("stale_lease", "lease 不存在或已结束"))?;
            if lease.session_id != session.id
                || lease.lease_id != requested.lease_id
                || lease.fence != requested.fence
            {
                return Err(conflict("stale_lease", "lease/session/fence 不匹配"));
            }
            if lease.expires_at_ms <= now_ms {
                return Err(conflict("lease_expired", "lease 已过期"));
            }
            let cancel_requested =
                self.attempt_cancel_requested(&lease.run_id, &requested.attempt_id)?;
            controls.push((
                requested.attempt_id.clone(),
                requested.lease_id.clone(),
                requested.fence,
                cancel_requested,
            ));
        }
        let expires_at_ms = now_ms.saturating_add(session.lease_ms);
        for (attempt_id, _, _, _) in &controls {
            if let Some(lease) = self.leases.get_mut(attempt_id) {
                lease.expires_at_ms = expires_at_ms;
            }
        }
        let leases: Vec<Value> = controls
            .into_iter()
            .map(|(attempt_id, lease_id, fence, cancel_requested)| {
                json!({
                    "attempt_id": attempt_id,
                    "lease_id": lease_id,
                    "fence": fence,
                    "lease_expires_at_ms": expires_at_ms,
                    "cancel_requested": cancel_requested,
                })
            })
            .collect();
        Ok(json!({ "leases": leases }))
    }

    fn finish(
        &mut self,
        plugin: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let args: FinishArgs = serde_json::from_value(arguments.clone())
            .map_err(|error| invalid(error.to_string()))?;
        request_group::validate_finish_group(args.status, args.request_group.as_ref())?;
        self.expire_leases(now_ms)?;
        let session = self
            .sessions
            .get(&args.session_id)
            .cloned()
            .ok_or_else(|| conflict("unknown_session", "worker session 不存在或已因重启失效"))?;
        if session.plugin != plugin {
            return Err(conflict(
                "session_forbidden",
                "worker session 不属于当前插件",
            ));
        }
        if let Some(memo) = session.finishes.get(&args.attempt_id) {
            if memo.args == args {
                return Ok(memo.response.clone());
            }
            return Err(conflict(
                "conflicting_finish",
                "同一 Attempt 的 finish 内容不一致",
            ));
        }
        let lease = self
            .leases
            .get(&args.attempt_id)
            .cloned()
            .ok_or_else(|| conflict("stale_lease", "lease 不存在或已结束"))?;
        if lease.session_id != args.session_id
            || lease.lease_id != args.lease_id
            || lease.fence != args.fence
        {
            return Err(conflict("stale_lease", "lease/session/fence 不匹配"));
        }
        if lease.expires_at_ms <= now_ms {
            return Err(conflict("lease_expired", "lease 已过期"));
        }
        let event = EventKind::AttemptFinished(AttemptFinished {
            work_unit_id: lease.work_unit_id.clone(),
            attempt_id: args.attempt_id.clone(),
            fence: args.fence,
            status: args.status,
            output: args.output.clone(),
            output_blob: None,
            output_preview: None,
            error: args.error.clone(),
            request_group: args.request_group.clone(),
            worker_context: args.worker_context.clone(),
        });
        self.append_work(&lease.run_id, event, now_ms)?;
        self.leases.remove(&args.attempt_id);
        let response = json!({
            "accepted": true,
            "run_id": lease.run_id,
            "work_unit_id": lease.work_unit_id,
            "attempt_id": args.attempt_id,
            "status": args.status,
        });
        if let Some(current) = self.sessions.get_mut(&args.session_id) {
            current.finishes.insert(
                args.attempt_id.clone(),
                FinishMemo {
                    args,
                    response: response.clone(),
                },
            );
        }
        Ok(response)
    }

    /// daemon 启动时调用：上一个启动代次的 lease/session 全部失效。
    pub(crate) fn recover_leases(&mut self, epoch_ms: u64) -> Result<usize, ProblemError> {
        let snapshots = self.work_snapshots()?;
        let mut recovered = 0;
        for (run_id, view) in snapshots {
            for attempt in view.attempts.values() {
                if attempt.state != AttemptState::Leased {
                    continue;
                }
                let Some(unit) = view.work_units.get(&attempt.work_unit_id) else {
                    continue;
                };
                self.append_work(
                    &run_id,
                    EventKind::AttemptLeaseLost(AttemptLeaseLost {
                        work_unit_id: unit.id.clone(),
                        attempt_id: attempt.id.clone(),
                        error: Some(RunError {
                            class: "lease_lost".into(),
                            detail: "daemon restarted with an active lease".into(),
                        }),
                    }),
                    epoch_ms,
                )?;
                recovered += 1;
            }
        }
        Ok(recovered)
    }

    fn expire_leases(&mut self, now_ms: u64) -> Result<(), ProblemError> {
        let expired: Vec<LeaseRecord> = self
            .leases
            .values()
            .filter(|lease| lease.expires_at_ms <= now_ms)
            .cloned()
            .collect();
        for lease in expired {
            self.append_work(
                &lease.run_id,
                EventKind::AttemptLeaseLost(AttemptLeaseLost {
                    work_unit_id: lease.work_unit_id.clone(),
                    attempt_id: lease.attempt_id.clone(),
                    error: Some(RunError {
                        class: "lease_lost".into(),
                        detail: "worker lease expired".into(),
                    }),
                }),
                now_ms,
            )?;
            self.leases.remove(&lease.attempt_id);
        }
        Ok(())
    }

    fn append_work(
        &self,
        run_id: &str,
        kind: EventKind,
        epoch_ms: u64,
    ) -> Result<(), ProblemError> {
        let mut log = RunLog::open(&self.journal, run_id).map_err(|error| {
            internal(format!("worker 打开 run {run_id} 的 journal 失败：{error}"))
        })?;
        log.append(kind, epoch_ms).map_err(|error| {
            conflict(
                "work_event_rejected",
                format!("worker 事件被 run {run_id} 的 journal 拒绝：{error}"),
            )
        })?;
        log.commit().map_err(|error| {
            internal(format!(
                "worker commit run {run_id} 的 journal 失败：{error}"
            ))
        })?;
        Ok(())
    }

    fn work_snapshots(&self) -> Result<Vec<(String, WorkView)>, ProblemError> {
        let mut runs = self.journal.list_runs();
        runs.sort();
        let mut views = Vec::new();
        for run in runs {
            let view = replay_work(&self.journal, &run).map_err(|error| {
                internal(format!("worker 重放 run {run} 的 WorkView 失败：{error}"))
            })?;
            if !view.is_empty() {
                views.push((run, view));
            }
        }
        Ok(views)
    }

    fn attempt_cancel_requested(
        &self,
        run_id: &str,
        attempt_id: &str,
    ) -> Result<bool, ProblemError> {
        let view = replay_work(&self.journal, run_id)
            .map_err(|error| internal(format!("重放 run {run_id} 的 WorkView 失败：{error}")))?;
        let attempt = view
            .attempts
            .get(attempt_id)
            .ok_or_else(|| internal(format!("Attempt {attempt_id} 不在 run {run_id} 中")))?;
        Ok(attempt.cancel_requested)
    }

    fn grant_is_active(&self, session: &WorkerSession, grant: &Grant) -> bool {
        self.leases.get(&grant.attempt_id).is_some_and(|lease| {
            lease.session_id == session.id
                && lease.lease_id == grant.lease_id
                && lease.fence == grant.fence
        })
    }

    fn session_lease_count(&self, session_id: &str) -> usize {
        self.leases
            .values()
            .filter(|lease| lease.session_id == session_id)
            .count()
    }
}

fn max_work_fence(snapshots: &[(String, WorkView)]) -> u64 {
    snapshots
        .iter()
        .flat_map(|(_, view)| view.attempts.values())
        .filter_map(|attempt| attempt.lease.as_ref().map(|lease| lease.fence))
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
