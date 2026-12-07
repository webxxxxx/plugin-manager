//! Engine 的 tick 驱动：暂停/取消、准入、事件与收尾。

use super::*;

impl Engine {
    /// 父 step 的 token 已触发时，取消它的子 run——queued / paused / running
    /// 都算（#589）：queued 不必等准入，paused 不必等批准。
    /// 子 run 刚进入 Paused：沿父子链逐级冻结调用它的父 step 超时（#589 × #591）。
    /// 一条 run 只要自己暂停、或有 step 被冻结，就算「被挡住的子 run」，它的
    /// 父 step 也要一起冻结——否则父 run 会在孙 run 等闸门时先超时。
    pub(super) fn freeze_paused_child(&mut self, child_id: &str, now: Now) {
        let mut current = child_id.to_string();
        for _ in 0..=crate::orchestrate::check::budget::MAX_FLOW_DEPTH {
            let Some(run) = self.runs.get(&current) else {
                break;
            };
            let blocked = run.record.state == crate::orchestrate::model::RunState::Paused
                || !run.suspended_steps.is_empty();
            if !blocked {
                break;
            }
            let (Some(parent_run), Some(step)) = (
                run.record.parent_run.clone(),
                run.record.parent_step.clone(),
            ) else {
                break;
            };
            let key = (parent_run.clone(), step);
            let already = self
                .suspended
                .get(&key)
                .is_some_and(|entry| entry.children.contains(&current));
            if !already {
                let first = self
                    .suspended
                    .get(&key)
                    .is_none_or(|entry| entry.children.is_empty());
                let frozen = if first {
                    self.runs
                        .get_mut(&parent_run)
                        .map(|parent| parent.suspend_deadlines(&key.1, now.mono_ms))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let entry = self
                    .suspended
                    .entry(key)
                    .or_insert_with(|| super::Suspension {
                        frozen: Vec::new(),
                        children: std::collections::BTreeSet::new(),
                    });
                if first {
                    entry.frozen = frozen;
                }
                entry.children.insert(current.clone());
            }
            current = parent_run;
        }
    }

    /// 暂停的子 run 恢复/结束：把冻结的剩余超时续回父 step。逐级处理到稳定，
    /// 这样孙 run 恢复后，父/祖父上的冻结也会依次解开。
    pub(super) fn restore_child_suspensions(&mut self, now: Now) {
        loop {
            let blocked: std::collections::BTreeSet<String> = self
                .runs
                .iter()
                .filter(|(_, run)| {
                    run.record.state == crate::orchestrate::model::RunState::Paused
                        || !run.suspended_steps.is_empty()
                })
                .map(|(id, _)| id.clone())
                .collect();
            let keys: Vec<(String, String)> = self.suspended.keys().cloned().collect();
            let mut changed = false;
            for key in keys {
                let (children_empty, frozen) = {
                    let Some(entry) = self.suspended.get_mut(&key) else {
                        continue;
                    };
                    entry.children.retain(|child| blocked.contains(child));
                    (entry.children.is_empty(), std::mem::take(&mut entry.frozen))
                };
                if !children_empty {
                    continue;
                }
                self.suspended.remove(&key);
                if let Some(parent) = self.runs.get_mut(&key.0) {
                    parent.restore_deadlines(&key.1, now.mono_ms, frozen);
                }
                changed = true;
            }
            if !changed {
                break;
            }
        }
    }

    pub(super) fn expire_child_cancels(&mut self, now: Now, clock: &Clock) {
        use crate::orchestrate::model::RunState;
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| {
                matches!(
                    run.record.state,
                    RunState::Queued | RunState::Paused | RunState::Running
                ) && (run.parent_cancelled()
                    || (run.recovered_flag() && parent_finished(self, run)))
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            if run.record.state == RunState::Queued {
                self.queue.retain(|queued| queued != &id);
                self.queued.fetch_sub(1, Ordering::SeqCst);
            }
            let mut env = RunEnv {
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
            };
            let end = run.cancel(clock.epoch_ms(), &mut env, "parent run cancelled");
            self.finish_run(run, end, now, clock);
        }
    }

    /// 暂停中的 run 不再派发，但已派发的调用仍要按自己的 deadline 结算（#591）。
    pub(super) fn tick_paused_runs(&mut self, now: Now, clock: &Clock) {
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| run.record.state == crate::orchestrate::model::RunState::Paused)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            let mut env = RunEnv {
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
            };
            run.expire_deadlines(now.mono_ms, clock.epoch_ms(), clock, &mut env);
            if run.finished {
                self.finish_run(run, RunEnd::Continue, now, clock);
            } else {
                self.runs.insert(id, run);
            }
        }
    }

    /// 暂停超时：把等太久的闸门按取消处理（#591）。
    pub(super) fn expire_pauses(&mut self, now: Now, clock: &Clock) {
        let Some(timeout) = self.pause_timeout else {
            return;
        };
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| {
                run.record.state == crate::orchestrate::model::RunState::Paused
                    && run.paused_mono_ms.is_some_and(|paused| {
                        now.mono_ms.saturating_sub(paused) >= timeout.as_millis() as u64
                    })
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            let mut env = RunEnv {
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
            };
            let end = run.cancel(clock.epoch_ms(), &mut env, "pause timed out");
            self.finish_run(run, end, now, clock);
        }
    }

    pub(super) fn drain_inbound(&mut self, clock: &Clock) {
        loop {
            match self.inbound_rx.try_recv() {
                Ok(enqueue) => self.admit_enqueued(enqueue, clock),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    pub(super) fn apply_events(&mut self, now: Now) {
        loop {
            match self.event_rx.try_recv() {
                Ok(event) => {
                    self.event_queue_bytes
                        .fetch_sub(event.bytes, Ordering::Relaxed);
                    if let Some(run) = self.runs.get_mut(&event.run) {
                        run.apply_event(event, now);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
    }

    pub(super) fn apply_completions(&mut self, now: Now, clock: &Clock) {
        loop {
            match self.done_rx.try_recv() {
                Ok(done) => {
                    let mut env = RunEnv {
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
                    };
                    if let Some(run) = self.runs.get_mut(&done.run) {
                        run.apply_done(done, now, clock, &mut env);
                    }
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        // A completion can fail the run itself (budget): such a run never
        // reaches `advance` again, so finish it here instead of leaking it.
        let finished: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| run.is_finished())
            .map(|(id, _)| id.clone())
            .collect();
        for id in finished {
            if let Some(mut run) = self.runs.remove(&id) {
                let end = run.take_end();
                self.finish_run(run, end, now, clock);
            }
        }
    }

    /// 并发根 run 数；子 run 不计入 `flow_max_runs`（#590）。
    pub(super) fn running_roots(&self) -> usize {
        self.runs
            .values()
            .filter(|run| {
                run.record.state == crate::orchestrate::model::RunState::Running
                    && run.record.parent_run.is_none()
            })
            .count()
    }

    /// 每流正在跑的 run 数（含子 run）；`approve` 与 `admit` 共用（#590）。
    pub(super) fn running_by_flow(&self) -> BTreeMap<String, usize> {
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for run in self.runs.values() {
            if run.record.state == crate::orchestrate::model::RunState::Running {
                *counts.entry(run.record.flow.clone()).or_default() += 1;
            }
        }
        counts
    }

    /// 根 run 是否已触到 `flow_max_runs`；子 run 永远不触这条线。
    pub(super) fn root_blocked(&self, run: &ActiveRun, running_roots: usize) -> bool {
        run.record.parent_run.is_none() && running_roots >= self.settings.max_runs
    }

    pub(super) fn admit(&mut self, now: Now, clock: &Clock, calls: &mut dyn StepCalls) {
        let mut running_roots = self.running_roots();
        let mut per_flow = self.running_by_flow();
        let mut deferred: VecDeque<String> = VecDeque::new();
        while let Some(id) = self.queue.pop_front() {
            let Some(run) = self.runs.get(&id) else {
                self.queued.fetch_sub(1, Ordering::SeqCst);
                continue;
            };
            if self.root_blocked(run, running_roots) {
                deferred.push_back(id);
                continue;
            }
            let limit = self.per_flow_limit(run);
            let current = per_flow.get(&run.record.flow).copied().unwrap_or(0);
            if current >= limit {
                deferred.push_back(id);
                continue;
            }
            let binding_changed = calls
                .binding(&run.service)
                .map(|binding| &binding != run.binding.as_ref())
                .unwrap_or(true);
            self.queued.fetch_sub(1, Ordering::SeqCst);
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            if binding_changed {
                let mut env = RunEnv {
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
                };
                let end = run.cancel(
                    clock.epoch_ms(),
                    &mut env,
                    "flow definition changed before start",
                );
                self.finish_run(run, end, now, clock);
                continue;
            }
            let mut env = RunEnv {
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
            };
            run.mark_started(clock.epoch_ms(), now.mono_ms, &mut env);
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Info,
                &format!("run {id} started flow={}", run.record.flow),
            );
            if run.record.parent_run.is_none() {
                running_roots += 1;
            }
            *per_flow.entry(run.record.flow.clone()).or_default() += 1;
            self.runs.insert(id, run);
        }
        self.queue = deferred;
    }

    pub(super) fn per_flow_limit(&self, run: &ActiveRun) -> usize {
        run.flow
            .limits
            .max_runs
            .map(|value| value as usize)
            .unwrap_or(self.settings.runs_per_flow as usize)
    }

    pub(super) fn tick_run(
        &mut self,
        id: &str,
        now: Now,
        clock: &Clock,
        calls: &mut dyn StepCalls,
    ) {
        let Some(mut run) = self.runs.remove(id) else {
            return;
        };
        let end = {
            let mut env = RunEnv {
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
            };
            run.advance(now, clock, &mut env, calls)
        };
        if matches!(end, RunEnd::Finished(_)) {
            self.finish_run(run, end, now, clock);
        } else {
            self.runs.insert(id.to_string(), run);
        }
    }

    pub(super) fn finish_run(&mut self, mut run: ActiveRun, end: RunEnd, now: Now, clock: &Clock) {
        // The capability caller is answered first; the notification starts
        // after it and never makes the caller wait (#486 §1).
        if let RunEnd::Finished(outcome) = end {
            if let Some(done) = run.reply.take() {
                done(outcome);
            }
        }
        if run.checkpoint_written() {
            if let Some(finished) = run.record.finished_at.clone() {
                if let Err(error) =
                    self.checkpoints
                        .mark_finished(&run.record.flow, &run.record.id, &finished)
                {
                    log_line(
                        &mut self.log,
                        clock.epoch_ms(),
                        Level::Warn,
                        &format!("run {} checkpoint finish failed: {error}", run.record.id),
                    );
                }
            }
        }
        self.ring.push(run.record.clone());
        self.enqueue_notification(&mut run, now, clock);
        // 顺序按 ADR-0055 §8：run 终态 → entry reply / 通知 → retention → GC。
        if let Err(error) = run.prune_terminal_outputs(clock.epoch_ms()) {
            // 已经终态，写不进去只留 blob（GC 会因引用尚在而保留），不改终态。
            log_line(
                &mut self.log,
                clock.epoch_ms(),
                Level::Warn,
                &format!("run {} output prune failed: {error}", run.record.id),
            );
        }
        // 通知 outbox 还要往 journal 里写 sent/failed：有 pending 就留住 writer。
        if self.notifier.contains(&run.record.id) {
            if let Some(journal) = run.take_journal() {
                self.journals.insert(run.record.id.clone(), journal);
            }
        }
    }

    /// Evaluate the matching hook while the run still holds every step output,
    /// then queue the call. An input that cannot be evaluated settles the
    /// notification failed; the run state does not change.
    pub(super) fn enqueue_notification(&mut self, run: &mut ActiveRun, now: Now, clock: &Clock) {
        let Some(notification) = run.record.notification.as_ref() else {
            return;
        };
        if notification.state != NotificationState::Pending {
            return;
        }
        let kind = notification.kind;
        let attempts = notification.attempts;
        let Some((notify, _)) = run.flow.notify_for(run.record.state) else {
            return;
        };
        let service = notify.target.service.clone();
        let capability = notify.target.capability.clone();
        match run.notification_args(clock.epoch_ms()) {
            Some(Ok(args)) => {
                // 先写 `notification.queued`（含参数 blob 与去重键）再发送：
                // 重启后 outbox 靠这两样重发（#692）。
                let key = crate::orchestrate::ops::notify::notification_key(&run.record.id, kind);
                // 写不进去就 fail closed：发出去的通知没有 durable 记录，
                // 重启会静默丢掉。
                let stored =
                    crate::orchestrate::ops::run::put_blob(&self.store, &args).and_then(|blob| {
                        let event =
                            crate::orchestrate::ops::journal::EventKind::NotificationQueued {
                                target: format!("{service}.{capability}"),
                                kind,
                                idempotency_key: Some(key.clone()),
                                input: Some(blob),
                            };
                        let Some(journal) = run.journal_mut() else {
                            return Ok(());
                        };
                        journal
                            .append(event, clock.epoch_ms())
                            .and_then(|()| journal.commit())
                            .map_err(|error| error.to_string())
                    });
                if let Err(error) = stored {
                    log_line(
                        &mut self.log,
                        clock.epoch_ms(),
                        Level::Error,
                        &format!("run {} notification not sent: {error}", run.record.id),
                    );
                    // outbox 的 writer 在 run 上；先交给引擎，failed 事件才写得进去。
                    if let Some(journal) = run.take_journal() {
                        self.journals.insert(run.record.id.clone(), journal);
                    }
                    crate::orchestrate::ops::notify::settle_failed(
                        &self.store,
                        &mut self.ring,
                        &mut self.log,
                        &mut self.journals,
                        &run.record.id,
                        Some("implementation_error".into()),
                        None,
                        format!("notification input could not be persisted: {error}"),
                        clock.epoch_ms(),
                    );
                    return;
                }
                self.notifier.enqueue(
                    run.record.id.clone(),
                    run.record.flow.clone(),
                    service,
                    capability,
                    args,
                    key,
                    attempts,
                    now.mono_ms,
                );
            }
            Some(Err(error)) => {
                log_line(
                    &mut self.log,
                    clock.epoch_ms(),
                    Level::Warn,
                    &format!(
                        "run {} notification input failed: {}",
                        run.record.id, error.detail
                    ),
                );
                crate::orchestrate::ops::notify::settle_failed(
                    &self.store,
                    &mut self.ring,
                    &mut self.log,
                    &mut self.journals,
                    &run.record.id,
                    Some("implementation_error".into()),
                    None,
                    error.detail,
                    clock.epoch_ms(),
                );
            }
            None => {}
        }
    }

    pub(super) fn next_id(&mut self) -> String {
        let seq = self.seq;
        self.seq = self.seq.wrapping_add(1);
        format!("r-{}-{}-{}", self.boot_ms, self.pid, seq)
    }
}

/// 子 run 的父 run 已经终态（或记录已被删）：这条 child 不再有调用方，
/// 不能继续跑（ADR-0044 的级联取消）。重启后 parent_cancel token 不在，
/// 这条规则补上那个缺口。
fn parent_finished(engine: &Engine, run: &ActiveRun) -> bool {
    let Some(parent) = run.record.parent_run.as_deref() else {
        return false;
    };
    if let Some(parent) = engine.runs.get(parent) {
        return parent.record.state.is_finished();
    }
    // 记录不存在（测试里的假父 id、或已被删）不算终态：不猜，别误杀子 run。
    engine
        .get(parent)
        .is_some_and(|record| record.state.is_finished())
}
