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

/// 恢复时解析 flow 定义（daemon 用 supervisor 注册表实现）。
pub trait FlowSource {
    /// 当前注册的 flow 定义与原始 binding；flow 不存在时 `None`。
    fn plan(&self, service: &str) -> Option<(Flow, Value)>;
}

impl Engine {
    fn run_env(&mut self) -> RunEnv<'_> {
        RunEnv {
            store: &self.store,
            checkpoints: &self.checkpoints,
            log: &mut self.log,
            done: self.done_tx.clone(),
            events: self.event_tx.clone(),
            queue_bytes: self.event_queue_bytes.clone(),
            budget: self.budget,
            retry: self.retry,
            target_in_flight: &mut self.target_in_flight,
            target_limits: &self.target_limits,
            cache: &self.cache,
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
        // 旧 checkpoint 的启动修复（v2 路径，#695 会删掉它）；journal 恢复
        // 不看 checkpoint。
        let repaired_checkpoints = self.checkpoints.mark_interrupted(&iso8601(now_ms));
        if repaired_checkpoints > 0 {
            log_line(
                &mut self.log,
                now_ms,
                Level::Warn,
                &format!("{repaired_checkpoints} checkpoint(s) marked interrupted"),
            );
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
            self.budget.eval,
            read,
            &self.store,
            now_ms,
        );
        if let Some((parent_run, parent_step)) = parent {
            run.record.parent_run = Some(parent_run);
            run.record.parent_step = Some(parent_step);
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

    /// 恢复出来的 run 里未知的 in-flight step：按 ADR-0055 §5 分流。
    pub(super) fn triage_recovered(
        &mut self,
        now: Now,
        clock: &Clock,
        calls: &mut dyn super::super::calls::StepCalls,
    ) {
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| run.pending_triage())
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            {
                let mut env = self.run_env();
                run.triage(now, clock, &mut env, calls);
            }
            if run.is_finished() {
                let end = run.take_end();
                self.finish_run(run, end, now, clock);
            } else {
                self.runs.insert(id, run);
            }
        }
    }

    /// `flow.recover`：未知副作用的人工裁决（ADR-0055 §6）。
    #[allow(clippy::too_many_arguments)]
    pub fn recover(
        &mut self,
        id: &str,
        step: Option<&str>,
        item: Option<u64>,
        action: RecoveryAction,
        output: Option<Value>,
        note: Option<String>,
        now: Now,
        clock: &Clock,
    ) -> Result<Value, ProblemError> {
        if item.is_some() && step.is_none() {
            return Err(Problem::Invalid.error("flow.recover --item requires --step"));
        }
        let Some(mut run) = self.runs.remove(id) else {
            return Err(Problem::UnknownService.error(format!("unknown run: {id}")));
        };
        if run.record.state != RunState::Paused
            || run.record.pause_reason.as_deref() != Some(PAUSE_INTERRUPTED)
        {
            self.runs.insert(id.to_string(), run);
            return Err(Problem::Conflict
                .error(format!("run {id} is not paused on an unknown side effect")));
        }
        if action == RecoveryAction::Success && output.is_none() {
            self.runs.insert(id.to_string(), run);
            return Err(Problem::Invalid
                .error("flow.recover --success requires --output (explicit null allowed)"));
        }
        // 恢复等同于把 run 放回运行名额：和 flow.approve 用同一套上限。
        let running_roots = self.running_roots();
        let per_flow = self
            .running_by_flow()
            .get(&run.record.flow)
            .copied()
            .unwrap_or(0);
        if self.root_blocked(&run, running_roots) || per_flow >= self.per_flow_limit(&run) {
            self.runs.insert(id.to_string(), run);
            return Err(Problem::Conflict.error("no free run slot for recovery"));
        }
        let now_ms = clock.epoch_ms();
        // #693：loop item / repeat round 的逐项裁决。
        if let Some(step_id) = step {
            if item.is_some() || run.is_loop_step(step_id) {
                let unknown_items = run.unknown_loop_items(step_id);
                if !run.is_loop_step(step_id) {
                    self.runs.insert(id.to_string(), run);
                    return Err(Problem::Conflict.error(format!(
                        "step {step_id} is not a loop step; --item needs one"
                    )));
                }
                let targets: Vec<usize> = match item {
                    Some(index) => {
                        let index = index as usize;
                        if !unknown_items.contains(&index) {
                            self.runs.insert(id.to_string(), run);
                            return Err(Problem::Conflict.error(format!(
                                "item {index} of step {step_id} is not an unknown in-flight item"
                            )));
                        }
                        vec![index]
                    }
                    None => unknown_items,
                };
                if targets.is_empty() {
                    self.runs.insert(id.to_string(), run);
                    return Err(
                        Problem::Conflict.error(format!("step {step_id} has no unknown loop item"))
                    );
                }
                let result = self.recover_loop_items_action(
                    &mut run,
                    step_id,
                    &targets,
                    action,
                    output.as_ref(),
                    note.as_deref(),
                    now,
                    clock,
                    now_ms,
                );
                let extra = serde_json::json!({
                    "run": id,
                    "action": recovery_action_name(action),
                    "step": step_id,
                    "items": targets,
                });
                return self.finish_recovery(run, id, result, now, clock, extra);
            }
            if let Some(round) = run.recovered_round(step_id) {
                let result = self.recover_repeat_action(
                    &mut run,
                    step_id,
                    round,
                    action,
                    output.as_ref(),
                    note.as_deref(),
                    now,
                    clock,
                    now_ms,
                );
                let extra = serde_json::json!({
                    "run": id,
                    "action": recovery_action_name(action),
                    "step": step_id,
                    "round": round,
                });
                return self.finish_recovery(run, id, result, now, clock, extra);
            }
        }
        let unknown: Vec<String> = run
            .record
            .steps
            .iter()
            .filter(|step| step.state == StepState::Running)
            .map(|step| step.id.clone())
            .collect();
        let targets: Vec<String> = match step {
            Some(step) => {
                if !unknown.iter().any(|known| known == step) {
                    self.runs.insert(id.to_string(), run);
                    return Err(Problem::Conflict
                        .error(format!("step {step} is not an unknown in-flight step")));
                }
                vec![step.to_string()]
            }
            None => unknown,
        };
        if targets.is_empty() {
            self.runs.insert(id.to_string(), run);
            return Err(Problem::Conflict.error(format!("run {id} has no unknown in-flight step")));
        }
        if action == RecoveryAction::Retry {
            // 子流（ADR-0044）：这一步可能刚调起一条 child run。重启后那条
            // child 还在跑；现在重试会再派一条子 run，重复副作用。先让操作员
            // 处理在飞的 child（reply 重接属于 #693 的 replay 范围之外）。
            let live_child = self
                .runs
                .values()
                .find(|child| {
                    child.record.parent_run.as_deref() == Some(id)
                        && step.is_none_or(|step| child.record.parent_step.as_deref() == Some(step))
                        && !child.record.state.is_finished()
                })
                .map(|child| child.record.id.clone());
            if let Some(child) = live_child {
                self.runs.insert(id.to_string(), run);
                return Err(Problem::Conflict.error(format!(
                    "step {} has a live child run {child}; cancel it or decide with --success before retrying",
                    step.unwrap_or("<all>")
                )));
            }
        }
        let rejected = {
            let mut env = self.run_env();
            let mut rejected: Option<ProblemError> = None;
            for target in &targets {
                // repeat 的未知轮标记必须一起清掉，否则 run 永远停在 paused。
                run.clear_recovered_round(target);
                let blob = match (&action, &output) {
                    (RecoveryAction::Success, Some(value)) => {
                        let bytes = crate::orchestrate::ops::json_bytes(value);
                        if run.output_bytes().saturating_add(bytes) > env.budget.max_bytes {
                            rejected = Some(Problem::Invalid.error(format!(
                                "recovered output is {bytes} bytes; it would exceed flow_max_bytes_per_run = {}",
                                env.budget.max_bytes
                            )));
                            break;
                        }
                        match put_blob(env.store, value) {
                            Ok(blob) => Some(blob),
                            Err(detail) => {
                                rejected = Some(Problem::Internal.error(detail));
                                break;
                            }
                        }
                    }
                    _ => None,
                };
                if !run.record_recovery(
                    target,
                    None,
                    None,
                    action,
                    blob.as_deref(),
                    note.as_deref(),
                    now_ms,
                    &mut env,
                ) {
                    rejected = Some(Problem::Internal.error("journal write failed"));
                    break;
                }
                match action {
                    RecoveryAction::Retry => run.reset_interrupted_step(target),
                    RecoveryAction::Fail => {
                        let failure = Failure::new(
                            Class::ImplementationError,
                            Retry::Never,
                            "interrupted, recovered by operator",
                        );
                        run.settle_failed(target, failure, now_ms, clock, &mut env);
                    }
                    RecoveryAction::Success => {
                        let value = output.clone().unwrap_or(Value::Null);
                        run.record_completed(
                            target,
                            0,
                            None,
                            StepState::Succeeded,
                            blob.as_deref(),
                            None,
                            None,
                            true,
                            now_ms,
                            &mut env,
                        );
                        run.mark_operator(target);
                        run.succeed_step(target, value, now_ms, clock, &mut env);
                    }
                }
            }
            // --step 逐项裁决：还有别的未知 step 时保持暂停，等下一次
            // flow.recover；全都裁决完（或只剩能自动结算的 completion）才继续。
            let still_unknown = run.unknown_steps_remain();
            if rejected.is_none()
                && !run.is_finished()
                && !still_unknown
                && run.record.pause_reason.as_deref() != Some(PAUSE_JOURNAL_LIMIT)
            {
                run.resume_after_recovery(now, now_ms, &mut env);
            }
            rejected
        };
        if let Some(error) = rejected {
            if run.is_finished() {
                let end = run.take_end();
                self.finish_run(run, end, now, clock);
            } else {
                self.runs.insert(id.to_string(), run);
            }
            return Err(error);
        }
        let state = run.record.state.as_str();
        self.runs.insert(id.to_string(), run);
        Ok(serde_json::json!({
            "run": id,
            "state": state,
            "action": recovery_action_name(action),
            "steps": targets,
        }))
    }

    /// loop item 的 retry/fail/success：一次裁决一个或多个 item。
    #[allow(clippy::too_many_arguments)]
    fn recover_loop_items_action(
        &mut self,
        run: &mut ActiveRun,
        step: &str,
        targets: &[usize],
        action: RecoveryAction,
        output: Option<&Value>,
        note: Option<&str>,
        now: Now,
        clock: &Clock,
        now_ms: u64,
    ) -> Result<(), ProblemError> {
        let value = output.cloned().unwrap_or(Value::Null);
        if action == RecoveryAction::Success {
            let bytes = crate::orchestrate::ops::json_bytes(&value);
            if run.output_bytes().saturating_add(bytes) > self.budget.max_bytes {
                return Err(Problem::Invalid.error(format!(
                    "recovered output is {bytes} bytes; it would exceed flow_max_bytes_per_run = {}",
                    self.budget.max_bytes
                )));
            }
        }
        let mut env = self.run_env();
        for index in targets {
            let blob = if action == RecoveryAction::Success {
                match put_blob(env.store, &value) {
                    Ok(blob) => Some(blob),
                    Err(detail) => return Err(Problem::Internal.error(detail)),
                }
            } else {
                None
            };
            if !run.record_recovery(
                step,
                Some(*index as u64),
                None,
                action,
                blob.as_deref(),
                note,
                now_ms,
                &mut env,
            ) {
                return Err(Problem::Internal.error("journal write failed"));
            }
            match action {
                RecoveryAction::Retry => run.reset_loop_item(step, *index),
                RecoveryAction::Fail => {
                    let failure = Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        "interrupted, recovered by operator",
                    );
                    run.fail_loop_item(step, *index, failure, now, clock, &mut env);
                }
                RecoveryAction::Success => {
                    run.record_completed(
                        step,
                        0,
                        Some(*index as u64),
                        StepState::Succeeded,
                        blob.as_deref(),
                        None,
                        None,
                        true,
                        now_ms,
                        &mut env,
                    );
                    run.mark_loop_item_done(step, *index, value.clone(), blob.clone());
                    run.record_item_settled(
                        step,
                        *index,
                        StepState::Succeeded,
                        blob.as_deref(),
                        None,
                        None,
                        now_ms,
                        &mut env,
                    );
                }
            }
            if run.is_finished() {
                break;
            }
        }
        if !run.is_finished() {
            run.settle_loop_if_ready(step, now, clock, &mut env);
        }
        Ok(())
    }

    /// repeat 停在未知轮次上的裁决。
    #[allow(clippy::too_many_arguments)]
    fn recover_repeat_action(
        &mut self,
        run: &mut ActiveRun,
        step: &str,
        round: u64,
        action: RecoveryAction,
        output: Option<&Value>,
        note: Option<&str>,
        _now: Now,
        clock: &Clock,
        now_ms: u64,
    ) -> Result<(), ProblemError> {
        let value = output.cloned().unwrap_or(Value::Null);
        if action == RecoveryAction::Success {
            let bytes = crate::orchestrate::ops::json_bytes(&value);
            if run.output_bytes().saturating_add(bytes) > self.budget.max_bytes {
                return Err(Problem::Invalid.error(format!(
                    "recovered output is {bytes} bytes; it would exceed flow_max_bytes_per_run = {}",
                    self.budget.max_bytes
                )));
            }
        }
        let mut env = self.run_env();
        let blob = if action == RecoveryAction::Success {
            match put_blob(env.store, &value) {
                Ok(blob) => Some(blob),
                Err(detail) => return Err(Problem::Internal.error(detail)),
            }
        } else {
            None
        };
        if !run.record_recovery(
            step,
            None,
            Some(round),
            action,
            blob.as_deref(),
            note,
            now_ms,
            &mut env,
        ) {
            return Err(Problem::Internal.error("journal write failed"));
        }
        match action {
            RecoveryAction::Retry => run.reset_repeat_round(step, round),
            RecoveryAction::Fail => {
                run.clear_recovered_round(step);
                let failure = Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    "interrupted, recovered by operator",
                );
                run.settle_failed(step, failure, now_ms, clock, &mut env);
            }
            RecoveryAction::Success => {
                run.record_completed(
                    step,
                    0,
                    None,
                    StepState::Succeeded,
                    blob.as_deref(),
                    None,
                    None,
                    true,
                    now_ms,
                    &mut env,
                );
                run.mark_operator(step);
                run.clear_recovered_round(step);
                run.succeed_step(step, value, now_ms, clock, &mut env);
            }
        }
        Ok(())
    }

    /// 裁决之后：需要时继续 run；需要时收口。
    fn finish_recovery(
        &mut self,
        mut run: ActiveRun,
        id: &str,
        result: Result<(), ProblemError>,
        now: Now,
        clock: &Clock,
        mut extra: Value,
    ) -> Result<Value, ProblemError> {
        if let Err(error) = result {
            if run.is_finished() {
                let end = run.take_end();
                self.finish_run(run, end, now, clock);
            } else {
                self.runs.insert(id.to_string(), run);
            }
            return Err(error);
        }
        let now_ms = clock.epoch_ms();
        {
            let mut env = self.run_env();
            if !run.is_finished()
                && !run.unknown_steps_remain()
                && run.record.pause_reason.as_deref() != Some(PAUSE_JOURNAL_LIMIT)
            {
                run.resume_after_recovery(now, now_ms, &mut env);
            }
        }
        let state = run.record.state.as_str();
        if run.is_finished() {
            let end = run.take_end();
            self.finish_run(run, end, now, clock);
        } else {
            self.runs.insert(id.to_string(), run);
        }
        extra["state"] = serde_json::json!(state);
        Ok(extra)
    }

    /// `flow.journal.compact`：手动压缩并继续（ADR-0055 §10）。
    pub fn compact_journal(&mut self, id: &str, clock: &Clock) -> Result<Value, ProblemError> {
        let Some(mut run) = self.runs.remove(id) else {
            return Err(Problem::UnknownService.error(format!("unknown run: {id}")));
        };
        if run.record.state != RunState::Paused {
            let state = run.record.state.as_str();
            self.runs.insert(id.to_string(), run);
            return Err(Problem::Conflict.error(format!(
                "run {id} is {state}; flow.journal.compact only serves paused runs"
            )));
        }
        let Some(compact) = run.compact_state() else {
            self.runs.insert(id.to_string(), run);
            return Err(Problem::Internal.error("cannot build the compact state"));
        };
        let now_ms = clock.epoch_ms();
        let from_to = {
            let mut env = self.run_env();
            match run.compact_journal(&compact, now_ms) {
                Ok(range) => {
                    // 只有 journal 上限暂停的 run 在 compact 之后继续；gate 暂停
                    // 仍然等 flow.approve。
                    if run.record.pause_reason.as_deref() == Some(PAUSE_JOURNAL_LIMIT) {
                        run.resume_after_compact(now_ms, &mut env);
                    }
                    Ok(range)
                }
                Err(detail) => Err(detail),
            }
        };
        match from_to {
            Ok((from, to)) => {
                let state = run.record.state.as_str();
                self.runs.insert(id.to_string(), run);
                Ok(serde_json::json!({
                    "run": id,
                    "state": state,
                    "truncated": {"from": from, "to": to},
                }))
            }
            Err(detail) => {
                self.runs.insert(id.to_string(), run);
                Err(Problem::Internal.error(detail))
            }
        }
    }

    /// flow 定义没了：把投影写成 failed，保留现场并说明原因。
    fn fail_orphan(&mut self, id: &str, now_ms: u64, flow_id: &str) {
        let Ok(mut record) = self.store.load(id) else {
            log_line(
                &mut self.log,
                now_ms,
                Level::Error,
                &format!("run {id} flow {flow_id} is gone and the record is unreadable"),
            );
            return;
        };
        if record.state.is_finished() {
            return;
        }
        record.state = RunState::Failed;
        record.finished_at = Some(iso8601(now_ms));
        record.error = Some(crate::orchestrate::model::run::RunError {
            class: Class::MissingDependency.as_str().to_string(),
            detail: format!("flow {flow_id} is no longer defined; run cannot continue"),
        });
        if let Err(error) = self.store.save(&record) {
            log_line(
                &mut self.log,
                now_ms,
                Level::Error,
                &format!("run {id} record write failed: {error}"),
            );
        }
        log_line(
            &mut self.log,
            now_ms,
            Level::Warn,
            &format!("run {id} failed: flow {flow_id} is no longer defined"),
        );
    }
}

pub(super) struct QueuedFields {
    pub(super) flow: String,
    pub(super) input: Option<String>,
    /// snapshot 兜底的输入值（旧 snapshot 没有 blob 引用时用 record 的预览）。
    pub(super) input_value: Option<Value>,
    pub(super) binding: Option<String>,
    pub(super) trigger: crate::orchestrate::model::run::Trigger,
    pub(super) parent: Option<(String, String)>,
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
        parent: parent_run.clone().zip(parent_step.clone()),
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
        Some((
            queued.get("parent_run")?.as_str()?.to_string(),
            queued.get("parent_step")?.as_str()?.to_string(),
        ))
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
