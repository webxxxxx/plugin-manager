//! ActiveRun 从 journal 恢复状态与重放事件。

use super::*;

impl ActiveRun {
    /// 从 journal 重建一条 run（#692）：snapshot 先铺底，再按 snapshot 之后的
    /// 事件重放。返回的 run 还带着 `pending_triage`，未知 in-flight step 由
    /// 引擎在第一个 tick 里分流。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn from_journal(
        id: String,
        service: String,
        flow: Arc<Flow>,
        binding: Arc<Value>,
        input: Value,
        trigger: Trigger,
        parallel_steps: u32,
        retention: RetentionSettings,
        eval_caps: crate::orchestrate::ops::eval::EvalCaps,
        read: &JournalRead,
        store: &FileStore,
        now_ms: u64,
    ) -> ActiveRun {
        let mut run = ActiveRun::new(
            id,
            service,
            flow,
            binding,
            input,
            trigger,
            None,
            now_ms,
            parallel_steps,
            retention,
            eval_caps,
            None,
            None,
        );
        run.replay(read, store);
        run.recovered = true;
        run
    }

    /// 把 snapshot 与事件叠回已构造好的 run。缺失/损坏的事件按损坏跳过，
    /// 不猜：宁可让操作员看到 paused，也不伪造终态。
    pub(crate) fn replay(&mut self, read: &JournalRead, store: &FileStore) {
        if let Some(snapshot) = &read.snapshot {
            self.apply_snapshot(&snapshot.state, store);
        }
        for event in read.events_after_snapshot() {
            self.replay_event(event, store);
        }
        self.after_replay();
    }

    fn apply_snapshot(&mut self, state: &Value, store: &FileStore) {
        let Some(record) = state.get("record") else {
            return;
        };
        let Ok(record) = serde_json::from_value::<RunRecord>(record.clone()) else {
            return;
        };
        // 定义变过（step 集合不同）时 snapshot 的记录不可信。
        let same_steps = record.steps.len() == self.record.steps.len()
            && record
                .steps
                .iter()
                .all(|step| self.steps.contains_key(&step.id));
        if !same_steps {
            return;
        }
        let queued_at = record.queued_at.clone();
        self.record = record;
        self.record.queued_at = queued_at;
        let inputs = state.get("inputs").and_then(Value::as_object);
        let outputs = state.get("outputs").and_then(Value::as_object);
        let loops = state.get("loops").and_then(Value::as_object).cloned();
        let repeats = state.get("repeats").and_then(Value::as_object).cloned();
        for (id, step) in &mut self.steps {
            let record = &self.record.steps[step.record_index];
            step.state = record.state;
            step.attempts = record.attempts;
            step.started_at = record.started_at.clone();
            if let Some(blob) = inputs
                .and_then(|inputs| inputs.get(id))
                .and_then(Value::as_str)
            {
                step.current_input = read_blob(store, blob);
            }
            if record.state.is_settled() {
                if let Some(blob) = outputs
                    .and_then(|outputs| outputs.get(id))
                    .and_then(Value::as_str)
                {
                    step.journal_output = Some(blob.to_string());
                    step.output = read_blob(store, blob);
                }
            }
        }
        // loop/repeat 的逐项/逐轮状态（#693）：outputs 只存 blob 引用。
        if let Some(loops) = loops {
            for (id, snapshot) in loops {
                let Some(step_run) = self.steps.get_mut(&id) else {
                    continue;
                };
                let mut replay = LoopReplay::default();
                let failures: Vec<Value> = snapshot
                    .get("failures")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let status = snapshot
                    .get("status")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let blobs = snapshot.get("blobs").and_then(Value::as_object);
                for (index, status) in status.iter().enumerate() {
                    let entry = match status.as_str().unwrap_or("pending") {
                        "done" => {
                            let blob = blobs
                                .and_then(|blobs| blobs.get(&index.to_string()))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            ItemReplay::SettledSucceeded {
                                value: blob.as_deref().and_then(|blob| read_blob(store, blob)),
                                blob,
                            }
                        }
                        "failed" => {
                            let failure = failures.iter().find(|failure| {
                                failure.get("index").and_then(Value::as_u64) == Some(index as u64)
                            });
                            ItemReplay::SettledFailed {
                                class: failure
                                    .and_then(|failure| failure.get("class"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                                detail: failure
                                    .and_then(|failure| failure.get("detail"))
                                    .and_then(Value::as_str)
                                    .map(str::to_string),
                            }
                        }
                        "filtered" => ItemReplay::SettledSkipped,
                        "inflight" => ItemReplay::Dispatched,
                        _ => ItemReplay::SettledPending,
                    };
                    replay.items.insert(index, entry);
                }
                if let Some(attempts) = snapshot.get("attempts").and_then(Value::as_array) {
                    for (index, attempt) in attempts.iter().enumerate() {
                        if let Some(attempt) = attempt.as_u64() {
                            replay.attempts.insert(index, attempt as u32);
                        }
                    }
                }
                step_run.loop_replay = Some(replay);
            }
        }
        if let Some(repeats) = repeats {
            for (id, snapshot) in repeats {
                let Some(step_run) = self.steps.get_mut(&id) else {
                    continue;
                };
                let rounds = snapshot.get("rounds").and_then(Value::as_u64).unwrap_or(0);
                let mut replay = RepeatReplay::default();
                for round in 1..=rounds {
                    replay.settled.insert(round);
                }
                // 在飞的那一轮：compact 后只能从 snapshot 读回它的 child 绑定（#700）。
                if let Some(child) = snapshot.get("child").and_then(Value::as_str) {
                    let round = rounds + 1;
                    replay.dispatched_round = Some(round);
                    step_run
                        .children
                        .insert(super::super::ChildKey::Round(round), child.to_string());
                }
                step_run.repeat_replay = Some(replay);
            }
        }
        // 在飞 subflow 的 child 绑定（#700）：snapshot 的扁平表，key 与
        // `step.dispatched` 的 item/round 对齐。
        if let Some(children) = state.get("children").and_then(Value::as_array) {
            for entry in children {
                let Some(step) = entry.get("step").and_then(Value::as_str) else {
                    continue;
                };
                let Some(child) = entry.get("child").and_then(Value::as_str) else {
                    continue;
                };
                let Some(step_run) = self.steps.get_mut(step) else {
                    continue;
                };
                let key = if let Some(item) = entry.get("item").and_then(Value::as_u64) {
                    super::super::ChildKey::Item(item)
                } else if let Some(round) = entry.get("round").and_then(Value::as_u64) {
                    if let Some(replay) = step_run.repeat_replay.as_mut() {
                        replay.dispatched_round = Some(round);
                    }
                    super::super::ChildKey::Round(round)
                } else {
                    super::super::ChildKey::Step
                };
                step_run.children.insert(key, child.to_string());
                // snapshot 的 record 是在 step 结算时写的，在飞 step 可能还是
                // Pending；有 child 绑定说明它确实已派发，恢复要按 Running 处理
                // （否则会把它当没派发过再派一条 child，重复副作用）。
                step_run.state = StepState::Running;
                step_run.deadline_ms = None;
                step_run.token = None;
                if let Some(attempt) = entry.get("attempt").and_then(Value::as_u64) {
                    if matches!(
                        key,
                        super::super::ChildKey::Step | super::super::ChildKey::Round(_)
                    ) {
                        step_run.attempts = attempt as u32;
                    }
                }
                let record_index = step_run.record_index;
                let state = step_run.state;
                let attempts = step_run.attempts;
                let record = &mut self.record.steps[record_index];
                record.state = state;
                if !matches!(key, super::super::ChildKey::Item(_)) {
                    record.attempts = attempts;
                }
            }
        }
    }

    fn replay_event(&mut self, event: &Event, store: &FileStore) {
        match &event.kind {
            EventKind::RunQueued {
                flow,
                trigger,
                parent_run,
                parent_step,
                parent_attempt,
                parent_item,
                parent_round,
                ..
            } => {
                if !flow.is_empty() {
                    self.record.flow = flow.clone();
                }
                if let Ok(trigger) = serde_json::from_value::<Trigger>(trigger.clone()) {
                    self.record.trigger = trigger;
                }
                self.record.parent_run = parent_run.clone();
                self.record.parent_step = parent_step.clone();
                self.record.parent_attempt = *parent_attempt;
                self.record.parent_item = *parent_item;
                self.record.parent_round = *parent_round;
                self.record.queued_at = event.at.clone();
            }
            EventKind::RunStarted => {
                self.record.started_at = Some(event.at.clone());
                if !self.record.state.is_finished() {
                    self.record.state = RunState::Running;
                }
            }
            EventKind::StepAdmitted {
                step,
                join,
                count,
                needs,
                when,
            } => {
                if let Some(index) = self.record_index(step) {
                    self.record.steps[index].admission =
                        Some(crate::orchestrate::model::run::AdmissionRecord {
                            join: join.clone(),
                            count: *count,
                            admitted: true,
                            needs: needs.clone(),
                            when: *when,
                        });
                }
            }
            EventKind::StepDispatched {
                step,
                target,
                attempt,
                item,
                round,
                child,
                ..
            } => {
                if let (Some(step_run), Some(child)) = (self.steps.get_mut(step), child) {
                    step_run
                        .children
                        .insert(super::super::ChildKey::of(*item, *round), child.clone());
                }
                if let Some(index) = item {
                    // #693：这一项进入在飞状态；后面的 completed 会覆盖它。
                    if let Some(step_run) = self.steps.get_mut(step) {
                        let replay = step_run.loop_replay.get_or_insert_with(LoopReplay::default);
                        replay.items.insert(*index as usize, ItemReplay::Dispatched);
                        let attempts = replay.attempts.entry(*index as usize).or_insert(0);
                        *attempts = (*attempts).max(*attempt);
                    }
                } else if let Some(round) = round {
                    if let Some(step_run) = self.steps.get_mut(step) {
                        step_run
                            .repeat_replay
                            .get_or_insert_with(RepeatReplay::default)
                            .dispatched_round = Some(*round);
                    }
                }
                if !self.record.state.is_finished() {
                    self.record.state = RunState::Running;
                }
                if let Some(step_run) = self.steps.get_mut(step) {
                    step_run.state = StepState::Running;
                    if item.is_none() {
                        step_run.attempts = *attempt;
                    }
                    step_run.started_at = Some(event.at.clone());
                }
                if let Some(index) = self.record_index(step) {
                    self.record.steps[index].state = StepState::Running;
                    if item.is_none() {
                        self.record.steps[index].attempts = *attempt;
                    }
                    if let Some(target) = target {
                        self.record.steps[index].target = Some(target.clone());
                    }
                }
            }
            EventKind::StepCompleted {
                step,
                item,
                state,
                output,
                class,
                detail,
                round,
                ..
            } => {
                if let Some(step_run) = self.steps.get_mut(step) {
                    step_run
                        .children
                        .remove(&super::super::ChildKey::of(*item, *round));
                }
                let value = output.as_deref().and_then(|blob| read_blob(store, blob));
                if let Some(index) = item {
                    if let Some(step_run) = self.steps.get_mut(step) {
                        step_run
                            .loop_replay
                            .get_or_insert_with(LoopReplay::default)
                            .items
                            .insert(
                                *index as usize,
                                ItemReplay::Completed {
                                    state: *state,
                                    reply: value,
                                    class: class.clone(),
                                    detail: detail.clone(),
                                },
                            );
                    }
                    return;
                }
                if let Some(round) = round {
                    if let Some(step_run) = self.steps.get_mut(step) {
                        let replay = step_run
                            .repeat_replay
                            .get_or_insert_with(RepeatReplay::default);
                        replay.completed.insert(
                            *round,
                            RoundReplay {
                                state: *state,
                                reply: value,
                                class: class.clone(),
                                detail: detail.clone(),
                            },
                        );
                        if replay.dispatched_round == Some(*round) {
                            replay.dispatched_round = None;
                        }
                    }
                    return;
                }
                if let Some(step_run) = self.steps.get_mut(step) {
                    step_run.recovered_completion = Some(RecoveredCompletion {
                        state: *state,
                        output: value,
                        class: class.clone(),
                        detail: detail.clone(),
                    });
                }
            }
            EventKind::StepSettled {
                step,
                state,
                item,
                round,
                output,
                cached,
                resumed,
                class,
                detail,
            } => {
                if let Some(step_run) = self.steps.get_mut(step) {
                    step_run
                        .children
                        .remove(&super::super::ChildKey::of(*item, *round));
                }
                if let Some(index) = item {
                    if let Some(step_run) = self.steps.get_mut(step) {
                        let value = output.as_deref().and_then(|blob| read_blob(store, blob));
                        let replayed = match state {
                            StepState::Succeeded => ItemReplay::SettledSucceeded {
                                value,
                                blob: output.clone(),
                            },
                            StepState::Failed => ItemReplay::SettledFailed {
                                class: class.clone(),
                                detail: detail.clone(),
                            },
                            StepState::Skipped => ItemReplay::SettledSkipped,
                            _ => ItemReplay::SettledPending,
                        };
                        step_run
                            .loop_replay
                            .get_or_insert_with(LoopReplay::default)
                            .items
                            .insert(*index as usize, replayed);
                    }
                    return;
                }
                if let Some(round) = round {
                    if let Some(step_run) = self.steps.get_mut(step) {
                        let replay = step_run
                            .repeat_replay
                            .get_or_insert_with(RepeatReplay::default);
                        replay.settled.insert(*round);
                        if replay.dispatched_round == Some(*round) {
                            replay.dispatched_round = None;
                        }
                    }
                    return;
                }
                let value = output.as_deref().and_then(|blob| read_blob(store, blob));
                if let Some(step_run) = self.steps.get_mut(step) {
                    step_run.state = *state;
                    step_run.journal_output = output.clone();
                    step_run.recovered_completion = None;
                    if value.is_some() {
                        step_run.output = value.clone();
                    }
                    step_run.current_index = None;
                    step_run.deadline_ms = None;
                    step_run.token = None;
                }
                if let Some(index) = self.record_index(step) {
                    let record = &mut self.record.steps[index];
                    record.state = *state;
                    record.cached = *cached;
                    record.resumed = *resumed;
                    if let Some(value) = &value {
                        let bytes = crate::orchestrate::ops::json_bytes(value);
                        let (preview, truncated, blob) = super::super::settle::preview(value);
                        record.output_bytes = Some(bytes);
                        record.output_preview = Some(preview);
                        record.truncated = truncated;
                        if blob.is_some() {
                            record.blob = blob;
                        }
                    }
                }
            }
            EventKind::GatePaused { step, .. } => {
                self.record.state = RunState::Paused;
                self.record.gate_step = Some(step.clone());
                self.record.pause_reason = Some("gate".into());
                self.record.paused_at = Some(event.at.clone());
            }
            EventKind::GateApproved { step, note } => {
                if let Some(step_run) = self.steps.get_mut(step) {
                    step_run.gate_approved = true;
                }
                self.record.paused_at = None;
                self.record.pause_reason = None;
                self.record.state = RunState::Running;
                self.record
                    .approvals
                    .push(crate::orchestrate::model::run::GateApproval {
                        step: step.clone(),
                        approved_at: event.at.clone(),
                        note: note.clone(),
                    });
            }
            EventKind::RunPaused { reason, .. } => {
                self.record.state = RunState::Paused;
                self.record.pause_reason = Some(reason.clone());
                self.record.paused_at = Some(event.at.clone());
            }
            EventKind::RunResumed { .. } => {
                self.record.state = RunState::Running;
                self.record.pause_reason = None;
                self.record.paused_at = None;
            }
            EventKind::StepRecoveryDecided {
                step,
                item,
                action,
                output,
                ..
            } => {
                if item.is_some() || *action != RecoveryAction::Success {
                    return;
                }
                let value = output.as_deref().and_then(|blob| read_blob(store, blob));
                if let Some(step_run) = self.steps.get_mut(step) {
                    step_run.state = StepState::Succeeded;
                    step_run.journal_output = output.clone();
                    if value.is_some() {
                        step_run.output = value;
                    }
                }
                if let Some(index) = self.record_index(step) {
                    self.record.steps[index].state = StepState::Succeeded;
                    self.record.steps[index].operator = true;
                }
            }
            EventKind::RunFinished {
                state,
                error,
                output,
            } => {
                self.record.state = *state;
                self.record.error = error.clone();
                self.record.reply_blob = output.clone();
                self.record.finished_at = Some(event.at.clone());
            }
            EventKind::NotificationQueued { target, kind, .. } => {
                self.record.notification = Some(Notification {
                    kind: *kind,
                    target: target.clone(),
                    state: NotificationState::Pending,
                    attempts: self
                        .record
                        .notification
                        .as_ref()
                        .map_or(0, |notification| notification.attempts),
                    class: None,
                    rejection: None,
                    detail: None,
                    started_at: event.at.clone(),
                    finished_at: None,
                    output_bytes: None,
                });
            }
            EventKind::NotificationSent { .. } => {
                if let Some(notification) = self.record.notification.as_mut() {
                    notification.state = NotificationState::Succeeded;
                    notification.finished_at = Some(event.at.clone());
                }
            }
            EventKind::NotificationFailed { class, detail, .. } => {
                if let Some(notification) = self.record.notification.as_mut() {
                    notification.state = NotificationState::Failed;
                    notification.class = class.clone();
                    notification.detail = detail.clone();
                    notification.finished_at = Some(event.at.clone());
                }
            }
            // 逻辑删除（#694）：compact 一个已 prune 的终态 run 时，snapshot
            // 不能再把这些引用写回去，否则 GC 会永远认为它们还活着。
            EventKind::OutputPruned {
                scope, step, item, ..
            } => self.apply_output_pruned(*scope, step, *item),
            EventKind::JournalTruncated { .. } => {}
        }
    }

    /// 重放结束后补齐引擎的运行态：预算计数、未完成 step 的分流标记。
    fn after_replay(&mut self) {
        self.finished = self.record.state.is_finished();
        self.in_flight = 0;
        let outputs: usize = self
            .steps
            .values()
            .filter_map(|step| step.output.as_ref())
            .map(crate::orchestrate::ops::json_bytes)
            .sum();
        self.bytes = outputs;
        self.budget_steps = self.steps.values().map(|step| step.attempts).sum();
        // 已结算的 loop/repeat 不再需要逐项/逐轮恢复。snapshot 里仍可能留着
        // 这些状态，若不丢掉，重启会把一个已成功的 loop 当未知 in-flight 再
        // 恢复一次；item output 被 prune 后就会误报 output_pruned（#694/#696）。
        for step in self.steps.values_mut() {
            if step.state.is_settled() {
                if let Some(replay) = &step.loop_replay {
                    step.tolerated_failures = replay
                        .items
                        .values()
                        .filter(|item| matches!(item, ItemReplay::SettledFailed { .. }))
                        .count() as u32;
                }
                step.loop_replay = None;
                step.repeat_replay = None;
            }
        }
        let unknown = self.steps.values().any(|step| {
            step.state == StepState::Running
                || step.loop_replay.is_some()
                || step.repeat_replay.is_some()
        });
        self.pending_triage = unknown && self.record.state == RunState::Running;
        for step in self.steps.values_mut() {
            if step.state == StepState::Running {
                step.deadline_ms = None;
                step.retry_at_ms = None;
            }
        }
    }

    pub(super) fn record_index(&self, id: &str) -> Option<usize> {
        self.steps.get(id).map(|step| step.record_index)
    }
}
