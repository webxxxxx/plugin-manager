//! Completion notifications (#486): one capability call after a run reaches
//! its terminal state.
//!
//! The engine owns the call like any other step call: it goes through the
//! `StepCalls` seam (the daemon's `invoke::call`), never around it. The run
//! record is written `pending` at finish and rewritten once, with temp+rename,
//! when the call settles; a failed notification never changes the run state.

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};

use serde_json::Value;

use crate::kernel::contract::{Effect, Reply, ReplySink};
use crate::kernel::failure::{Failure, RetryShape};
use crate::orchestrate::model::run::{Notification, NotificationKind, NotificationState};
use crate::orchestrate::ops::journal::EventKind;
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::log::{Level, LogSink};

use super::calls::{CallError, StepCalls};
use super::log_line;
use super::run::{backoff_ms, RunJournal, MAX_ATTEMPTS};
use super::store::{FileStore, Ring};

struct Pending {
    run: String,
    /// The flow that owns this notification; the caller identity for builtins.
    flow: String,
    service: String,
    capability: String,
    args: Value,
    attempts: u32,
    next_at_ms: u64,
    safe_retry: bool,
    /// 重发去重键（#692）：`<run>:<kind>`。至少一次投递靠它收敛。
    idempotency_key: String,
}

struct Done {
    run: String,
    outcome: Result<Reply, Failure>,
}

/// The pending notification calls. One per terminal run; in memory only, so a
/// daemon restart leaves the record `pending` and the startup repair marks it
/// failed (no resend).
pub(super) struct Notifier {
    pending: BTreeMap<String, Pending>,
    tx: Sender<Done>,
    rx: Receiver<Done>,
}

impl Notifier {
    pub(super) fn new() -> Notifier {
        let (tx, rx) = std::sync::mpsc::channel();
        Notifier {
            pending: BTreeMap::new(),
            tx,
            rx,
        }
    }

    /// Queue one settled run's call. The input was evaluated while the run
    /// still held its full step outputs.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn enqueue(
        &mut self,
        run: String,
        flow: String,
        service: String,
        capability: String,
        args: Value,
        idempotency_key: String,
        attempts: u32,
        now_ms: u64,
    ) {
        self.pending.insert(
            run.clone(),
            Pending {
                run,
                flow,
                service,
                capability,
                args,
                attempts,
                next_at_ms: now_ms,
                safe_retry: false,
                idempotency_key,
            },
        );
    }

    /// Whether a run still has a pending call (the engine keeps its journal
    /// writer open until the notification settles).
    pub(super) fn contains(&self, run: &str) -> bool {
        self.pending.contains_key(run)
    }

    /// The nearest retry deadline, in milliseconds from `now`.
    pub(super) fn next_wait(&self, now: Now) -> Option<u64> {
        self.pending
            .values()
            .map(|pending| pending.next_at_ms.saturating_sub(now.mono_ms))
            .min()
    }

    /// Dispatch every due call. Targets whose contract disappeared are settled
    /// failed here instead of being retried forever.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch(
        &mut self,
        now: Now,
        clock: &Clock,
        calls: &mut dyn StepCalls,
        store: &FileStore,
        ring: &mut Ring,
        log: &mut Option<LogSink>,
        journals: &mut BTreeMap<String, RunJournal>,
    ) {
        let due: Vec<String> = self
            .pending
            .iter()
            .filter(|(_, pending)| pending.next_at_ms <= now.mono_ms)
            .map(|(run, _)| run.clone())
            .collect();
        for run in due {
            let Some(mut pending) = self.pending.remove(&run) else {
                continue;
            };
            let Some(facts) = calls.target(&pending.service, &pending.capability) else {
                settle_failed(
                    store,
                    ring,
                    log,
                    journals,
                    &run,
                    None,
                    None,
                    format!(
                        "notification target {}.{} is gone",
                        pending.service, pending.capability
                    ),
                    clock.epoch_ms(),
                );
                continue;
            };
            pending.safe_retry = facts.effect == Effect::Read || facts.idempotent;
            let timeout = facts.default_timeout;
            let tx = self.tx.clone();
            let run_id = run.clone();
            let done: ReplySink = Box::new(move |outcome| {
                let _ = tx.send(Done {
                    run: run_id,
                    outcome,
                });
            });
            let args = pending.args.clone();
            match calls.invoke(
                &pending.flow,
                &pending.service,
                &pending.capability,
                args,
                timeout,
                None,
                None,
                Some(&pending.idempotency_key),
                done,
            ) {
                Ok(_token) => {
                    pending.attempts += 1;
                    // The completion removes it from the pending map; until then
                    // no second dispatch may fire for the same run.
                    pending.next_at_ms = u64::MAX;
                    update_record(store, ring, log, &run, clock.epoch_ms(), |notification| {
                        notification.attempts = pending.attempts;
                    });
                    log_line(
                        log,
                        clock.epoch_ms(),
                        Level::Info,
                        &format!(
                            "run {run} notification -> {}.{} attempt {} key={}",
                            pending.service,
                            pending.capability,
                            pending.attempts,
                            pending.idempotency_key
                        ),
                    );
                    self.pending.insert(run, pending);
                }
                Err(CallError::Rejected(rejection)) => settle_failed(
                    store,
                    ring,
                    log,
                    journals,
                    &run,
                    None,
                    Some(rejection.as_str().to_string()),
                    format!("notification was not attempted: {}", rejection.as_str()),
                    clock.epoch_ms(),
                ),
                Err(CallError::Failure(failure)) => {
                    pending.attempts += 1;
                    update_record(store, ring, log, &run, clock.epoch_ms(), |notification| {
                        notification.attempts = pending.attempts;
                    });
                    self.failed(pending, failure, now, clock, store, ring, log, journals);
                }
            }
        }
    }

    /// Collect the attempt replies.
    pub(super) fn drain(
        &mut self,
        now: Now,
        clock: &Clock,
        store: &FileStore,
        ring: &mut Ring,
        log: &mut Option<LogSink>,
        journals: &mut BTreeMap<String, RunJournal>,
    ) {
        loop {
            match self.rx.try_recv() {
                Ok(done) => {
                    let Some(pending) = self.pending.remove(&done.run) else {
                        continue;
                    };
                    match done.outcome {
                        Ok(Reply::Value(value)) => {
                            let bytes = serde_json::to_vec(&value)
                                .map(|bytes| bytes.len())
                                .unwrap_or(0);
                            settle_succeeded(
                                store,
                                ring,
                                log,
                                journals,
                                &pending,
                                bytes,
                                clock.epoch_ms(),
                            );
                        }
                        Err(failure) => {
                            self.failed(pending, failure, now, clock, store, ring, log, journals);
                        }
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    /// Shutdown: no sender can outlive the loop, so what is still pending is
    /// failed with the stop detail. The run's terminal state does not change.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn fail_all(
        &mut self,
        detail: &str,
        clock: &Clock,
        store: &FileStore,
        ring: &mut Ring,
        log: &mut Option<LogSink>,
        journals: &mut BTreeMap<String, RunJournal>,
    ) {
        for (_, pending) in std::mem::take(&mut self.pending) {
            settle_failed(
                store,
                ring,
                log,
                journals,
                &pending.run,
                None,
                None,
                detail.to_string(),
                clock.epoch_ms(),
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn failed(
        &mut self,
        pending: Pending,
        failure: Failure,
        now: Now,
        clock: &Clock,
        store: &FileStore,
        ring: &mut Ring,
        log: &mut Option<LogSink>,
        journals: &mut BTreeMap<String, RunJournal>,
    ) {
        let retryable = pending.safe_retry
            && pending.attempts < MAX_ATTEMPTS
            && failure.retry.shape() == RetryShape::Retryable;
        if !retryable {
            settle_failed(
                store,
                ring,
                log,
                journals,
                &pending.run,
                Some(failure.class.as_str().to_string()),
                None,
                failure.detail,
                clock.epoch_ms(),
            );
            return;
        }
        let backoff = backoff_ms(&failure);
        log_line(
            log,
            clock.epoch_ms(),
            Level::Warn,
            &format!(
                "run {} notification attempt {} failed class={} retrying in {backoff}ms",
                pending.run,
                pending.attempts,
                failure.class.as_str()
            ),
        );
        let mut next = pending;
        next.next_at_ms = now.mono_ms + backoff;
        self.pending.insert(next.run.clone(), next);
    }
}

/// 通知的重发去重键（#692）：一条 run 的每个 terminal kind 只有一个键。
pub(super) fn notification_key(run: &str, kind: NotificationKind) -> String {
    let kind = match kind {
        NotificationKind::Complete => "complete",
        NotificationKind::Error => "error",
    };
    format!("{run}:{kind}")
}

/// 记录里这条 run 的通知槽（ring 优先，其次文件）。
fn record_notification(store: &FileStore, ring: &Ring, run: &str) -> Option<Notification> {
    ring.get(run)
        .cloned()
        .or_else(|| store.load(run).ok())
        .and_then(|record| record.notification)
}

/// 写一条通知事件并落盘；写完就丢掉 writer（这条 run 的通知已经终结）。
fn settle_event(
    journals: &mut BTreeMap<String, RunJournal>,
    run: &str,
    kind: EventKind,
    now_ms: u64,
    log: &mut Option<LogSink>,
) {
    let Some(journal) = journals.get_mut(run) else {
        return;
    };
    if let Err(error) = journal.append(kind, now_ms).and_then(|()| journal.commit()) {
        log_line(
            log,
            now_ms,
            Level::Error,
            &format!("run {run} journal notification event failed: {error}"),
        );
    }
    journals.remove(run);
}

#[allow(clippy::too_many_arguments)]
fn settle_succeeded(
    store: &FileStore,
    ring: &mut Ring,
    log: &mut Option<LogSink>,
    journals: &mut BTreeMap<String, RunJournal>,
    pending: &Pending,
    output_bytes: usize,
    finished_at: u64,
) {
    let Some(notification) = record_notification(store, ring, &pending.run) else {
        log_line(
            log,
            finished_at,
            Level::Warn,
            &format!(
                "run {} notification record is gone; not journaling sent",
                pending.run
            ),
        );
        journals.remove(&pending.run);
        return;
    };
    settle_event(
        journals,
        &pending.run,
        EventKind::NotificationSent {
            target: notification.target,
            kind: notification.kind,
        },
        finished_at,
        log,
    );
    update_record(
        store,
        ring,
        log,
        &pending.run,
        finished_at,
        |notification| {
            notification.state = NotificationState::Succeeded;
            notification.finished_at = Some(iso8601(finished_at));
            notification.output_bytes = Some(output_bytes);
            notification.class = None;
            notification.rejection = None;
            notification.detail = None;
        },
    );
    log_line(
        log,
        finished_at,
        Level::Info,
        &format!(
            "run {} notification -> {}.{} succeeded attempts={}",
            pending.run, pending.service, pending.capability, pending.attempts
        ),
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn settle_failed(
    store: &FileStore,
    ring: &mut Ring,
    log: &mut Option<LogSink>,
    journals: &mut BTreeMap<String, RunJournal>,
    run: &str,
    class: Option<String>,
    rejection: Option<String>,
    detail: String,
    finished_at: u64,
) {
    let Some(notification) = record_notification(store, ring, run) else {
        log_line(
            log,
            finished_at,
            Level::Warn,
            &format!("run {run} notification record is gone; not journaling failed"),
        );
        journals.remove(run);
        return;
    };
    settle_event(
        journals,
        run,
        EventKind::NotificationFailed {
            target: notification.target,
            kind: notification.kind,
            class: class.clone(),
            detail: Some(detail.clone()),
        },
        finished_at,
        log,
    );
    let reason = detail.clone();
    update_record(store, ring, log, run, finished_at, |notification| {
        notification.state = NotificationState::Failed;
        notification.finished_at = Some(iso8601(finished_at));
        notification.class = class;
        notification.rejection = rejection;
        notification.detail = Some(detail);
    });
    log_line(
        log,
        finished_at,
        Level::Error,
        &format!("run {run} notification failed: {reason}"),
    );
}

/// Rewrite the record of a finished run: the ring copy when it is still held,
/// the file otherwise. A failed write is only logged (#486 §5).
fn update_record(
    store: &FileStore,
    ring: &mut Ring,
    log: &mut Option<LogSink>,
    run: &str,
    now_ms: u64,
    mutate: impl FnOnce(&mut Notification),
) {
    let held = ring.get(run).is_some();
    let record = ring.get(run).cloned().or_else(|| store.load(run).ok());
    let Some(mut record) = record else {
        log_line(
            log,
            now_ms,
            Level::Warn,
            &format!("run {run} notification record is gone"),
        );
        return;
    };
    let Some(notification) = record.notification.as_mut() else {
        return;
    };
    mutate(notification);
    if let Err(error) = store.save(&record) {
        log_line(
            log,
            now_ms,
            Level::Error,
            &format!("run {run} notification record write failed: {error}"),
        );
    }
    if held {
        // An evicted record stays evicted: only the file carries the update.
        ring.replace(record);
    }
}
