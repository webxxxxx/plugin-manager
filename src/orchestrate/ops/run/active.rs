//! ActiveRun 的构造、完成回调与推进实现。

use super::*;

impl ActiveRun {
    // Context (now/clock/env/calls) is threaded explicitly instead of being
    // stored or reconstructed; the argument count is the seam's shape.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        id: String,
        service: String,
        flow: Arc<crate::orchestrate::model::Flow>,
        binding: Arc<Value>,
        input: Value,
        trigger: Trigger,
        reply: Option<ReplySink>,
        now_ms: u64,
        parallel_steps: u32,
        retention: RetentionSettings,
        eval_caps: EvalCaps,
        parent: Option<crate::kernel::contract::ParentRef>,
        parent_cancel: Option<crate::kernel::contract::CancelToken>,
    ) -> ActiveRun {
        let input_bytes = crate::orchestrate::ops::json_bytes(&input);
        let steps: Vec<StepRecord> = flow
            .steps
            .iter()
            .map(|step| StepRecord {
                queue_ms: None,
                repeat_: None,
                cached: false,
                id: step.id.clone(),
                target: step
                    .target
                    .as_ref()
                    .map(|target| format!("{}.{}", target.service, target.capability)),
                state: StepState::Pending,
                attempts: 0,
                started_at: None,
                finished_at: None,
                duration_ms: None,
                class: None,
                detail: None,
                skip_reason: None,
                admission: None,
                output_bytes: None,
                output_preview: None,
                input_preview: None,
                truncated: false,
                blob: None,
                events: Vec::new(),
                events_truncated: false,
                events_dropped: 0,
                loop_: None,
                resumed: false,
                operator: false,
            })
            .collect();
        let record = RunRecord {
            schema: 1,
            id,
            parent_run: parent.as_ref().map(|parent| parent.run.clone()),
            parent_step: parent.as_ref().map(|parent| parent.step.clone()),
            parent_attempt: parent
                .as_ref()
                .and_then(|parent| (parent.attempt > 0).then_some(parent.attempt)),
            parent_item: parent.as_ref().and_then(|parent| parent.item),
            parent_round: parent.as_ref().and_then(|parent| parent.round),
            reply_blob: None,
            flow: service.clone(),
            trigger,
            state: RunState::Queued,
            partial: false,
            input_bytes,
            input_preview: None,
            input_truncated: false,
            input_blob: None,
            queued_at: iso8601(now_ms),
            started_at: None,
            finished_at: None,
            steps,
            error: None,
            notification: None,
            resumed_from: None,
            resumed_step: None,
            resumed_item: None,
            resumed_force: false,
            gate_step: None,
            paused_at: None,
            approved_at: None,
            approve_note: None,
            approvals: Vec::new(),
            pause_reason: None,
        };
        let mut map = BTreeMap::new();
        for (index, step) in flow.steps.iter().enumerate() {
            map.insert(
                step.id.clone(),
                StepRun {
                    record_index: index,
                    state: StepState::Pending,
                    attempts: 0,
                    item_attempts: 0,
                    ready_ms: None,
                    gate_approved: false,
                    repeat_state: None,
                    cached: false,
                    cache_missed: false,
                    facts: None,
                    token: None,
                    deadline_ms: None,
                    started_ms: None,
                    started_mono_ms: None,
                    started_at: None,
                    retry_at_ms: None,
                    last_failure: None,
                    class: None,
                    detail: None,
                    output: None,
                    current_input: None,
                    fixed_input: None,
                    when_checked: false,
                    loop_state: None,
                    tolerated_failures: 0,
                    current_index: None,
                    tally: Arc::new(EventTally::default()),
                    event_seq: 0,
                    event_bytes: 0,
                    stream: None,
                    journal_output: None,
                    idempotency: None,
                    children: BTreeMap::new(),
                    forced_children: BTreeMap::new(),
                    recovered_completion: None,
                    loop_replay: None,
                    repeat_replay: None,
                    recovered_round: None,
                },
            );
        }
        let order: Vec<String> = flow.steps.iter().map(|step| step.id.clone()).collect();
        let parallel_steps = flow
            .limits
            .max_parallel_steps
            .unwrap_or(parallel_steps)
            .max(1) as usize;
        ActiveRun {
            record,
            flow,
            binding,
            service,
            input,
            reply,
            steps: map,
            order,
            parallel_steps,
            retention,
            in_flight: 0,
            budget_steps: 0,
            eval_work: Cell::new(EvalWork::default()),
            eval_caps,
            bytes: 0,
            event_bytes: 0,
            finished: false,
            cancelled: false,
            paused_mono_ms: None,
            parent_cancel,
            suspended_steps: std::collections::BTreeSet::new(),
            end_outcome: None,
            queued_ms: now_ms,
            started_ms: None,
            start_mono_ms: None,
            journal: None,
            pending_triage: false,
            recovered: false,
            input_ref: None,
            binding_ref: None,
        }
    }

    /// 接上这条 run 的 journal（#692）。引擎派生 run 后第一件事。
    pub(crate) fn attach_journal(&mut self, journal: RunJournal) {
        self.journal = Some(journal);
    }

    /// 把 journal 写入端交给引擎（通知 outbox 在 run 结束后还要写事件）。
    pub(crate) fn take_journal(&mut self) -> Option<RunJournal> {
        self.journal.take()
    }

    /// 通知 outbox 在 run 终态之后写 `notification.queued` 用。
    pub(crate) fn journal_mut(&mut self) -> Option<&mut RunJournal> {
        self.journal.as_mut()
    }

    /// 已写进记录的输出字节数（恢复时做 size 检查用）。
    pub(crate) fn output_bytes(&self) -> usize {
        self.bytes
    }

    /// 这条 run 是不是从 journal 恢复出来的（#692）。
    pub(crate) fn recovered_flag(&self) -> bool {
        self.recovered
    }

    /// 恢复出来的暂停 run：暂停计时从重启这一刻重新开始（#692）。
    pub(crate) fn restart_pause_clock(&mut self, mono_ms: u64) {
        self.paused_mono_ms = Some(mono_ms);
    }

    /// 是否还有不能自动结算的未知 in-flight step（#692）：决定 --step 裁决
    /// 之后 run 能不能继续。带 recovered_completion 的步骤由 triage 自动结算。
    pub(crate) fn unknown_steps_remain(&self) -> bool {
        self.steps.values().any(|step| {
            let loop_inflight = step
                .loop_state
                .as_ref()
                .is_some_and(|loop_state| loop_state.status.contains(&LoopItemStatus::Inflight));
            // loop step 没有在飞 item 时不算未知：剩下的 Pending 项会被调度。
            let step_unknown = step.state == StepState::Running
                && step.recovered_completion.is_none()
                && (step.loop_state.is_none() || loop_inflight);
            step_unknown || step.recovered_round.is_some() || loop_inflight
        })
    }

    /// 恢复出来的 run 是否还要分流未知 in-flight step（#692）。
    pub(crate) fn pending_triage(&self) -> bool {
        self.pending_triage
    }

    pub(crate) fn mark_started(&mut self, now_ms: u64, mono_ms: u64, env: &mut RunEnv) {
        self.record.state = RunState::Running;
        self.record.started_at = Some(iso8601(now_ms));
        self.started_ms = Some(now_ms);
        self.start_mono_ms = Some(mono_ms);
        if let Err(error) = env.store.save(&self.record) {
            log_line(
                env.log,
                now_ms,
                Level::Error,
                &format!("run {} record write failed: {}", self.record.id, error),
            );
        }
        self.record_started(now_ms, env);
    }

    /// Apply one completion. A stale attempt (timeout or cancellation already
    /// settled the step) is ignored.
    pub(crate) fn apply_done(&mut self, done: StepDone, now: Now, clock: &Clock, env: &mut RunEnv) {
        if self.finished {
            return;
        }
        let now_ms = clock.epoch_ms();
        let service = self
            .flow
            .step(&done.step)
            .and_then(|step| step.target.as_ref())
            .map(|target| target.service.clone());
        let Some(step) = self.steps.get(&done.step) else {
            return;
        };
        if let Some(index) = done.item {
            let live = step.loop_state.as_ref().is_some_and(|state| {
                matches!(state.status.get(index), Some(LoopItemStatus::Inflight))
                    && state.attempts.get(index).copied() == Some(done.attempt)
            });
            if !live {
                return;
            }
            // #692：先把调用结果写进 journal，再结算。
            if !self.record_result(&done, Some(index as u64), now_ms, env) {
                return;
            }
            // 这一项已收尾，child 绑定失效（#700）。
            if let Some(state) = self.steps.get_mut(&done.step) {
                state.children.remove(&ChildKey::Item(index as u64));
            }
            if !done.cached {
                if let Some(service) = &service {
                    release_target(env, service);
                }
                self.in_flight = self.in_flight.saturating_sub(1);
            }
            if let Some(state) = self
                .steps
                .get_mut(&done.step)
                .and_then(|step| step.loop_state.as_mut())
            {
                state.inflight.remove(&index);
                state.tokens.remove(&index);
                state.deadlines.remove(&index);
            }
            match done.outcome {
                Ok(value) => {
                    if let Some(key) = &done.cache_key {
                        store_cache(env, now_ms, key, &value);
                    }
                    self.loop_item_succeeded(&done.step, index, value, now, clock, env);
                }
                Err(failure) => self.fail_loop_item(&done.step, index, failure, now, clock, env),
            }
            return;
        }
        if step.state != StepState::Running || step.attempts != done.attempt {
            return;
        }
        // #692：先把调用结果写进 journal，再结算。
        if !self.record_result(&done, None, now_ms, env) {
            return;
        }
        // 这一步已收尾，child 绑定失效（#700）；repeat 的 key 是轮次。
        if let Some(state) = self.steps.get_mut(&done.step) {
            state.children.remove(&ChildKey::Step);
            let round = state
                .repeat_state
                .as_ref()
                .map(|repeat| u64::from(repeat.rounds) + 1);
            if let Some(round) = round {
                state.children.remove(&ChildKey::Round(round));
            }
        }
        if !done.cached {
            if let Some(service) = &service {
                release_target(env, service);
            }
        }
        let Some(step) = self.steps.get_mut(&done.step) else {
            return;
        };
        step.token = None;
        step.deadline_ms = None;
        if !done.cached {
            self.in_flight = self.in_flight.saturating_sub(1);
        }
        if self
            .steps
            .get(&done.step)
            .is_some_and(|state| state.repeat_state.is_some())
        {
            match done.outcome {
                Ok(value) => self.repeat_round_done(&done.step, value, now, clock, env),
                Err(failure) => {
                    self.fail_step(&done.step, failure, now, clock, env);
                }
            }
            return;
        }
        match done.outcome {
            Ok(value) => {
                if let Some(key) = &done.cache_key {
                    store_cache(env, now_ms, key, &value);
                }
                let value = match self.take_stream_value(&done.step) {
                    None => value,
                    Some(Ok(value)) => value,
                    Some(Err(failure)) => {
                        self.fail_step(&done.step, failure, now, clock, env);
                        return;
                    }
                };
                let output = match self
                    .flow
                    .step(&done.step)
                    .and_then(|step| step.output.as_ref())
                {
                    None => value,
                    Some(mapping) => match self.eval_output(mapping, &value, None, None) {
                        Ok(output) => output,
                        Err(error) => {
                            self.fail_step(&done.step, eval_failure(error), now, clock, env);
                            return;
                        }
                    },
                };
                self.succeed_step(&done.step, output, now_ms, clock, env);
            }
            Err(failure) => {
                // A deterministic stream failure (overflow, bad fold
                // expression) outranks the call failure: retrying would only
                // reproduce it.
                let failure = match self.take_stream_value(&done.step) {
                    Some(Err(stream_failure)) => stream_failure,
                    _ => failure,
                };
                self.fail_step(&done.step, failure, now, clock, env);
            }
        }
    }
    /// One scheduling pass: deadlines, retry timers, then ready steps.
    pub(crate) fn advance(
        &mut self,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) -> RunEnd {
        if self.finished || self.cancelled {
            return self.take_end();
        }
        // 父 run 取消/父 step 超时：子 run 走同一条取消路径（#589）。
        if self
            .parent_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.is_cancelled())
        {
            return self.cancel(clock.epoch_ms(), env, "parent run cancelled");
        }
        let now_ms = clock.epoch_ms();
        // 墙钟预算走与 `flow.cancel` 相同的取消路径：卡死的 run 不能一直占着
        // 并发槽（#578）。
        if let Some(timeout) = env.budget.timeout {
            if self.start_mono_ms.is_some_and(|start| {
                now.mono_ms.saturating_sub(start) >= timeout.as_millis() as u64
            }) {
                return self.cancel(
                    now_ms,
                    env,
                    &format!("run exceeded flow_max_run_secs = {}s", timeout.as_secs()),
                );
            }
        }
        self.expire_deadlines(now.mono_ms, now_ms, clock, env);
        if self.finished {
            return RunEnd::Continue;
        }
        self.wake_retries(now.mono_ms);
        // 闸门暂停后不再调度：这一趟到此为止（#591）。
        if self.record.state != RunState::Running {
            return RunEnd::Continue;
        }
        loop {
            let mut changed = false;
            for id in self.order.clone() {
                if self.finished || self.record.state != RunState::Running {
                    break;
                }
                let (step_state, ready, retry_at, facts, looped) = {
                    let Some(step) = self.steps.get(&id) else {
                        continue;
                    };
                    (
                        step.state,
                        step.ready_ms,
                        step.retry_at_ms,
                        step.facts,
                        step.loop_state.is_some(),
                    )
                };
                // A running loop tops up its in-flight items on every pass
                // (#582); a pending step starts.
                let top_up = step_state == StepState::Running && looped;
                if step_state != StepState::Pending && !top_up {
                    continue;
                }
                if retry_at.is_some_and(|at| at > now.mono_ms) {
                    continue;
                }
                if !self.needs_settled(&id) {
                    continue;
                }
                // First time this step is ready to run: start its queue clock
                // (#585). Retry backoff does not restart it.
                if step_state == StepState::Pending && ready.is_none() {
                    if let Some(state) = self.steps.get_mut(&id) {
                        state.ready_ms = Some(now.mono_ms);
                    }
                }
                // 值节点不占调用名额，也不该被满额的在飞调用挡住（#601）。
                let is_call = self
                    .flow
                    .step(&id)
                    .is_some_and(|step| step.target.is_some());
                if is_call && self.in_flight >= self.parallel_limit() {
                    continue;
                }
                if top_up {
                    let Some(facts) = facts else {
                        continue;
                    };
                    let Some(plan) = self.dispatch_plan(&id) else {
                        continue;
                    };
                    let before = self.in_flight;
                    self.schedule_loop(&id, &plan, facts, now, clock, env, calls);
                    changed |= self.in_flight > before;
                } else {
                    changed |= self.schedule(&id, now, clock, env, calls);
                }
            }
            if !changed || self.finished {
                break;
            }
        }
        if self.finished {
            return self.take_end();
        }
        if self.all_settled() {
            return self.finalize(now, clock, env);
        }
        RunEnd::Continue
    }
}
