//! 启动恢复、`flow.recover` 与 `flow.journal.compact`（#692，ADR-0055 §2/§5/§6）。
//!
//! journal 是权威：启动时逐条读 journal，把还没终态的 run 重建回引擎；`.json`
//! 只是重写出来的投影。带 journal 的 run 不再被启动修复标 failed，带
//! `notification.queued` 的通知由 outbox 重发。

use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::Value;

use crate::kernel::failure::{Class, Failure, Problem, ProblemError, Retry};
use crate::orchestrate::model::run::{RunState, StepState, PAUSE_INTERRUPTED, PAUSE_JOURNAL_LIMIT};
use crate::orchestrate::model::Flow;
use crate::orchestrate::ops::journal::{EventKind, JournalRead, RecoveryAction};
use crate::orchestrate::ops::log_line;
use crate::orchestrate::ops::run::{put_blob, read_blob, ActiveRun, RunEnv, RunJournal};
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::log::Level;

use super::Engine;

mod triage;

/// 恢复时解析 flow 定义（daemon 用 supervisor 注册表实现）。
pub trait FlowSource {
    /// 当前注册的 flow 定义与原始 binding；flow 不存在时 `None`。
    fn plan(&self, service: &str) -> Option<(Flow, Value)>;
}

impl Engine {
    pub(super) fn run_env(&mut self) -> RunEnv<'_> {
        RunEnv {
            store: &self.store,
            log: &mut self.log,
            done: self.done_tx.clone(),
            events: self.event_tx.clone(),
            queue_bytes: self.event_queue_bytes.clone(),
            budget: self.budget,
            retry: self.retry,
            target_in_flight: &mut self.target_in_flight,
            target_limits: &self.target_limits,
            cache: &self.cache,
            ids: &self.ids,
        }
    }

    /// 启动修复：journal 恢复 + 旧记录修复 + 通知 outbox + ring 播种。
    ///
    /// 顺序是：先清 `.tmp`，再按 journal 恢复（journal 权威），最后只修那些
    /// 没有 journal 的旧记录——它们的 `queued/running/paused` 确实续不上。
    pub fn restore(&mut self, clock: &Clock, flows: &dyn FlowSource) {
        let now_ms = clock.epoch_ms();
        match self.journal.cleanup_tmp() {
            Ok(0) => {}
            Ok(count) => log_line(
                &mut self.log,
                now_ms,
                Level::Debug,
                &format!("removed {count} journal temp file(s)"),
            ),
            Err(error) => log_line(
                &mut self.log,
                now_ms,
                Level::Warn,
                &format!("journal temp cleanup failed: {error}"),
            ),
        }
        let mut recovered = BTreeSet::new();
        for id in self.journal.runs() {
            match self.journal.read(&id) {
                Ok(read) => {
                    recovered.insert(id.clone());
                    self.recover_journal(&id, &read, clock, flows);
                }
                Err(error) => log_line(
                    &mut self.log,
                    now_ms,
                    Level::Error,
                    &format!("run {id} journal unreadable: {error}"),
                ),
            }
        }
        for id in self
            .store
            .mark_interrupted_except(&iso8601(now_ms), &recovered)
        {
            log_line(
                &mut self.log,
                now_ms,
                Level::Warn,
                &format!("run {id} marked failed: daemon restarted (no journal)"),
            );
        }
        for id in self
            .store
            .fail_pending_notifications_except(&iso8601(now_ms), &recovered)
        {
            log_line(
                &mut self.log,
                now_ms,
                Level::Warn,
                &format!("run {id} notification marked failed: no journal to resend from"),
            );
        }
        // `scan` 是新的在前；按旧到新压进 ring，队头被淘汰、队尾留最新。
        for record in self.store.scan().into_iter().rev() {
            if record.state.is_finished() {
                self.ring.push(record);
            }
        }
        self.next_gc_ms = 0;
    }

    /// 从一条 journal 恢复一条 run。
    fn recover_journal(
        &mut self,
        id: &str,
        read: &JournalRead,
        clock: &Clock,
        flows: &dyn FlowSource,
    ) {
        let now_ms = clock.epoch_ms();
        let Some(queued) = queued_fields(read) else {
            log_line(
                &mut self.log,
                now_ms,
                Level::Error,
                &format!("run {id} journal has no run.queued; left for the operator"),
            );
            return;
        };
        let flow_id = queued.flow;
        let Some((flow, binding)) = flows.plan(&flow_id) else {
            self.fail_orphan(id, now_ms, &flow_id);
            return;
        };
        let input = queued
            .input_value
            .clone()
            .or_else(|| {
                queued
                    .input
                    .as_deref()
                    .and_then(|blob| read_blob(&self.store, blob))
            })
            .unwrap_or(Value::Null);
        let binding = queued
            .binding
            .and_then(|blob| read_blob(&self.store, &blob))
            .unwrap_or(binding);
        let trigger = queued.trigger;
        let parent = queued.parent;
        let mut run = ActiveRun::from_journal(
            id.to_string(),
            flow_id.clone(),
            Arc::new(flow),
            Arc::new(binding),
            input,
            trigger,
            self.settings.parallel_steps,
            self.retention,
            self.budget.eval,
            read,
            &self.store,
            now_ms,
        );
        if let Some(parent) = parent {
            run.record.parent_run = Some(parent.run);
            run.record.parent_step = Some(parent.step);
            run.record.parent_attempt = (parent.attempt > 0).then_some(parent.attempt);
            run.record.parent_item = parent.item;
            run.record.parent_round = parent.round;
        }
        match RunJournal::open(&self.journal, id) {
            Ok(journal) => run.attach_journal(journal),
            Err(error) => {
                log_line(
                    &mut self.log,
                    now_ms,
                    Level::Error,
                    &format!("run {id} journal reopen failed: {error}"),
                );
                return;
            }
        }
        if let Err(error) = self.store.save(&run.record) {
            log_line(
                &mut self.log,
                now_ms,
                Level::Error,
                &format!("run {id} record write failed: {error}"),
            );
        }
        if run.record.state.is_finished() {
            // 终态只需要 outbox；不占运行名额。
            self.restore_outbox(id, read, clock);
            return;
        }
        log_line(
            &mut self.log,
            now_ms,
            Level::Info,
            &format!(
                "run {id} recovered flow={flow_id} state={} pause_reason={}",
                run.record.state.as_str(),
                run.record.pause_reason.as_deref().unwrap_or("")
            ),
        );
        if run.record.state == RunState::Paused {
            // 重启后暂停计时从 0 开始；flow_pause_timeout_secs 继续管超时。
            run.restart_pause_clock(clock.now().mono_ms);
        }
        let queued = run.record.state == RunState::Queued;
        self.runs.insert(id.to_string(), run);
        if queued {
            self.queue.push_back(id.to_string());
        }
    }

    /// 已经有 `notification.queued` 但还没 sent/failed 的通知：重建 outbox。
    fn restore_outbox(&mut self, id: &str, read: &JournalRead, clock: &Clock) {
        let mut queued = None;
        let mut settled = false;
        for event in read.events_after_snapshot() {
            match &event.kind {
                EventKind::NotificationQueued {
                    target,
                    kind,
                    idempotency_key,
                    input,
                } => {
                    queued = Some((
                        target.clone(),
                        *kind,
                        idempotency_key.clone(),
                        input.clone(),
                    ));
                    settled = false;
                }
                EventKind::NotificationSent { .. } | EventKind::NotificationFailed { .. } => {
                    settled = true;
                }
                _ => {}
            }
        }
        if settled {
            return;
        }
        let Some((target, kind, key, blob)) = queued else {
            return;
        };
        let Some(args) = blob.and_then(|blob| read_blob(&self.store, &blob)) else {
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Warn,
                &format!("run {id} notification input blob is gone; not resent"),
            );
            return;
        };
        let Some((service, capability)) = target.split_once('.') else {
            return;
        };
        let Ok(record) = self.store.load(id) else {
            return;
        };
        let flow = record.flow.clone();
        let attempts = record
            .notification
            .as_ref()
            .map_or(0, |notification| notification.attempts);
        let key =
            key.unwrap_or_else(|| crate::orchestrate::ops::notify::notification_key(id, kind));
        self.notifier.enqueue(
            id.to_string(),
            flow,
            service.to_string(),
            capability.to_string(),
            args,
            key,
            attempts,
            0,
        );
        if let Ok(journal) = RunJournal::open(&self.journal, id) {
            self.journals.insert(id.to_string(), journal);
        }
    }
}

pub(super) struct QueuedFields {
    pub(super) flow: String,
    pub(super) input: Option<String>,
    /// snapshot 兜底的输入值（旧 snapshot 没有 blob 引用时用 record 的预览）。
    pub(super) input_value: Option<Value>,
    pub(super) binding: Option<String>,
    pub(super) trigger: crate::orchestrate::model::run::Trigger,
    /// 父 run / step 与这次派发的坐标（#700）；顶层 run 为 None。
    pub(super) parent: Option<crate::kernel::contract::ParentRef>,
}

/// 最后一条 run.queued 的字段；没有就是不可恢复。
fn recovery_action_name(action: RecoveryAction) -> &'static str {
    match action {
        RecoveryAction::Retry => "retry",
        RecoveryAction::Fail => "fail",
        RecoveryAction::Success => "success",
    }
}

pub(super) fn queued_fields(read: &JournalRead) -> Option<QueuedFields> {
    let Some(event) = read
        .events_after_snapshot()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .find(|event| matches!(event.kind, EventKind::RunQueued { .. }))
    else {
        return snapshot_queued(read);
    };
    let EventKind::RunQueued {
        flow,
        input,
        trigger,
        binding,
        parent_run,
        parent_step,
        parent_attempt,
        parent_item,
        parent_round,
        ..
    } = &event.kind
    else {
        return None;
    };
    if flow.is_empty() {
        return None;
    }
    Some(QueuedFields {
        flow: flow.clone(),
        input: input.clone(),
        input_value: None,
        binding: binding.clone(),
        trigger: serde_json::from_value(trigger.clone()).unwrap_or(
            crate::orchestrate::model::run::Trigger::Manual {
                source: "recovered".into(),
            },
        ),
        parent: parent_run
            .clone()
            .zip(parent_step.clone())
            .map(|(run, step)| crate::kernel::contract::ParentRef {
                run,
                step,
                attempt: parent_attempt.unwrap_or(0),
                item: *parent_item,
                round: *parent_round,
                child: None,
            }),
    })
}

/// compact 之后 run.queued 已经不在 journal 里：从 snapshot 的 queued 字段恢复。
fn snapshot_queued(read: &JournalRead) -> Option<QueuedFields> {
    let state = &read.snapshot.as_ref()?.state;
    let queued = state.get("queued");
    let flow = queued
        .and_then(|queued| queued.get("flow"))
        .and_then(Value::as_str)
        .or_else(|| {
            state
                .get("record")
                .and_then(|record| record.get("flow"))
                .and_then(Value::as_str)
        })?
        .to_string();
    if flow.is_empty() {
        return None;
    }
    let input = queued
        .and_then(|queued| queued.get("input"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let input_value = match input {
        Some(_) => None,
        None => state
            .get("record")
            .and_then(|record| record.get("input_preview"))
            .and_then(Value::as_str)
            .and_then(|preview| serde_json::from_str(preview).ok()),
    };
    let trigger = queued
        .and_then(|queued| queued.get("trigger"))
        .and_then(|trigger| serde_json::from_value(trigger.clone()).ok())
        .unwrap_or(crate::orchestrate::model::run::Trigger::Manual {
            source: "recovered".into(),
        });
    let parent = queued.and_then(|queued| {
        Some(crate::kernel::contract::ParentRef {
            run: queued.get("parent_run")?.as_str()?.to_string(),
            step: queued.get("parent_step")?.as_str()?.to_string(),
            attempt: queued
                .get("parent_attempt")
                .and_then(Value::as_u64)
                .map_or(0, |attempt| attempt as u32),
            item: queued.get("parent_item").and_then(Value::as_u64),
            round: queued.get("parent_round").and_then(Value::as_u64),
            child: None,
        })
    });
    Some(QueuedFields {
        flow,
        input,
        input_value,
        binding: queued
            .and_then(|queued| queued.get("binding"))
            .and_then(Value::as_str)
            .map(str::to_string),
        trigger,
        parent,
    })
}
