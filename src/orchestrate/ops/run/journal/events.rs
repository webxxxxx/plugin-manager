//! ActiveRun 的 journal 事件写入与安全边界。

use super::*;

impl ActiveRun {
    /// 开一条 run 的 journal 并写入 `run.queued`（ADR-0055 §4 的强制点）：
    /// 在返回 run id / 入队之前调用，写不进去就不准入。
    pub(crate) fn start_journal(
        &mut self,
        journal_store: &JournalStore,
        store: &FileStore,
        now_ms: u64,
    ) -> Result<(), String> {
        let input = self.input.clone();
        let input = put_blob(store, &input)?;
        let binding = (*self.binding).clone();
        let binding = put_blob(store, &binding)?;
        self.input_ref = Some(input.clone());
        self.binding_ref = Some(binding.clone());
        let kind = EventKind::RunQueued {
            flow: self.service.clone(),
            input: Some(input),
            trigger: serde_json::to_value(&self.record.trigger).unwrap_or(Value::Null),
            // flow 定义本身就在 binding 里；revision 取同一份内容的摘要，
            // 供 verify replay 对齐。
            revision: Some(binding.clone()),
            binding: Some(binding),
            parent_run: self.record.parent_run.clone(),
            parent_step: self.record.parent_step.clone(),
            parent_attempt: self.record.parent_attempt,
            parent_item: self.record.parent_item,
            parent_round: self.record.parent_round,
        };
        let mut journal =
            RunJournal::open(journal_store, &self.record.id).map_err(|error| error.to_string())?;
        journal
            .append(kind, now_ms)
            .and_then(|()| journal.commit())
            .map_err(|error| error.to_string())?;
        self.journal = Some(journal);
        Ok(())
    }

    pub(crate) fn record_started(&mut self, now_ms: u64, env: &mut RunEnv) -> bool {
        self.append_plain(EventKind::RunStarted, now_ms, env)
    }

    /// `step.admitted`（#625 的准入判定）。不是强制事件：跟着下一次 commit 落盘。
    pub(crate) fn record_admitted(&mut self, id: &str, now_ms: u64, env: &mut RunEnv) {
        let Some(record) = self.steps.get(id).map(|step| step.record_index) else {
            return;
        };
        let Some(admission) = self.record.steps[record].admission.clone() else {
            return;
        };
        let kind = EventKind::StepAdmitted {
            step: id.to_string(),
            join: admission.join,
            count: admission.count,
            needs: admission.needs,
            when: admission.when,
        };
        self.append_plain(kind, now_ms, env);
    }

    /// `step.dispatched`：必须在 `invoke` 之前落盘，否则崩溃后会以为没有发出去。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_dispatched(
        &mut self,
        id: &str,
        target: Option<&str>,
        attempt: u32,
        item: Option<u64>,
        input: Option<&str>,
        idempotency: Option<&str>,
        child: Option<&str>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::StepDispatched {
            step: id.to_string(),
            target: target.map(str::to_string),
            attempt,
            item,
            input: input.map(str::to_string),
            call: None,
            capability_version: None,
            revision: None,
            idempotency: idempotency.map(str::to_string),
            round: item.is_none().then(|| self.repeat_round(id)).flatten(),
            child: child.map(str::to_string),
        };
        self.append_forced(kind, now_ms, env)
    }

    /// `step.completed`：调用结果。结算或下一次派发之前必须落盘。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_completed(
        &mut self,
        id: &str,
        attempt: u32,
        item: Option<u64>,
        state: StepState,
        output: Option<&str>,
        class: Option<&str>,
        detail: Option<&str>,
        operator: bool,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::StepCompleted {
            step: id.to_string(),
            attempt,
            item,
            state,
            output: output.map(str::to_string),
            class: class.map(str::to_string),
            detail: detail.map(str::to_string),
            operator,
            round: item.is_none().then(|| self.repeat_round(id)).flatten(),
        };
        self.append_forced(kind, now_ms, env)
    }

    /// `step.settled`：写回 run 记录之后的终态与 mapped output。
    #[allow(clippy::too_many_arguments)] // 事件字段逐列传入，拆结构体只多一层解包
    pub(crate) fn record_settled(
        &mut self,
        id: &str,
        item: Option<u64>,
        round: Option<u64>,
        state: Option<StepState>,
        output: Option<&str>,
        class: Option<&str>,
        detail: Option<&str>,
        cached: bool,
        resumed: bool,
        now_ms: u64,
        env: &mut RunEnv,
    ) {
        let Some(state) = state.or_else(|| self.steps.get(id).map(|step| step.state)) else {
            return;
        };
        let kind = EventKind::StepSettled {
            step: id.to_string(),
            state,
            item,
            round,
            output: output.map(str::to_string),
            cached,
            resumed,
            class: class.map(str::to_string),
            detail: detail.map(str::to_string),
        };
        self.append_plain(kind, now_ms, env);
    }

    /// loop item 的 `step.settled`（#693）：成功项带 mapped output，被容忍的
    /// 失败项带类别/原因，过滤项是 `skipped`，可重试的失败项写 `pending`
    /// （重放时知道这一项还要再派发）。
    #[allow(clippy::too_many_arguments)] // 事件字段逐列传入，与 record_completed 一致
    pub(crate) fn record_item_settled(
        &mut self,
        id: &str,
        index: usize,
        state: StepState,
        output: Option<&str>,
        class: Option<&str>,
        detail: Option<&str>,
        now_ms: u64,
        env: &mut RunEnv,
    ) {
        self.record_settled(
            id,
            Some(index as u64),
            None,
            Some(state),
            output,
            class,
            detail,
            false,
            false,
            now_ms,
            env,
        );
    }

    /// `output.pruned`（#694）：只做逻辑删除，blob 由 store 的 GC 回收。
    /// 写入失败按 journal 失败处理（fail closed），调用方拿 `false` 停下。
    #[allow(clippy::too_many_arguments)] // 事件字段逐列传入，与 record_settled 一致
    pub(crate) fn record_output_pruned(
        &mut self,
        scope: crate::orchestrate::ops::journal::PruneScope,
        step: &str,
        item: Option<u64>,
        output: Option<&str>,
        reason: &str,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::OutputPruned {
            scope,
            step: step.to_string(),
            item,
            output: output.map(str::to_string),
            reason: reason.to_string(),
        };
        self.append_plain(kind, now_ms, env)
    }

    /// repeat 的下一轮编号（1 起）；非 repeat step 为 `None`。
    fn repeat_round(&self, id: &str) -> Option<u64> {
        self.steps
            .get(id)
            .and_then(|step| step.repeat_state.as_ref())
            .map(|state| u64::from(state.rounds) + 1)
    }

    pub(crate) fn record_gate_paused(
        &mut self,
        id: &str,
        note: Option<&str>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::GatePaused {
            step: id.to_string(),
            note: note.map(str::to_string),
        };
        self.append_forced(kind, now_ms, env)
    }

    pub(crate) fn record_gate_approved(
        &mut self,
        id: &str,
        note: Option<&str>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::GateApproved {
            step: id.to_string(),
            note: note.map(str::to_string),
        };
        self.append_forced(kind, now_ms, env)
    }

    pub(crate) fn record_paused(
        &mut self,
        reason: &str,
        from: Option<&str>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::RunPaused {
            reason: reason.to_string(),
            from: from.map(str::to_string),
        };
        self.append_forced(kind, now_ms, env)
    }

    pub(crate) fn record_resumed(
        &mut self,
        reason: Option<&str>,
        from: Option<&str>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::RunResumed {
            reason: reason.map(str::to_string),
            from: from.map(str::to_string),
        };
        self.append_forced(kind, now_ms, env)
    }

    #[allow(clippy::too_many_arguments)] // 同上：恢复决定的字段直接对应事件列
    pub(crate) fn record_recovery(
        &mut self,
        id: &str,
        item: Option<u64>,
        round: Option<u64>,
        action: RecoveryAction,
        output: Option<&str>,
        note: Option<&str>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::StepRecoveryDecided {
            step: id.to_string(),
            item,
            round,
            action,
            output: output.map(str::to_string),
            note: note.map(str::to_string),
        };
        self.append_forced(kind, now_ms, env)
    }

    pub(crate) fn record_finished(
        &mut self,
        state: RunState,
        error: Option<&RunError>,
        output: Option<&str>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::RunFinished {
            state,
            error: error.cloned(),
            output: output.map(str::to_string),
        };
        self.append_forced(kind, now_ms, env)
    }

    /// 一条不强制落盘的事件；写失败照样 fail closed。
    fn append_plain(&mut self, kind: EventKind, now_ms: u64, env: &mut RunEnv) -> bool {
        let Some(journal) = self.journal.as_mut() else {
            return true;
        };
        match journal.append(kind, now_ms) {
            Ok(()) => true,
            Err(error) => {
                let detail = format!("journal append failed: {error}");
                self.journal_storage_failed(&detail, now_ms, env);
                false
            }
        }
    }

    /// 强制事件：append + commit，任何一步失败都 fail closed。
    fn append_forced(&mut self, kind: EventKind, now_ms: u64, env: &mut RunEnv) -> bool {
        let Some(journal) = self.journal.as_mut() else {
            return true;
        };
        #[cfg(debug_assertions)]
        let injected = {
            let point = kind.type_name();
            let step = match &kind {
                EventKind::StepDispatched { step, .. }
                | EventKind::StepCompleted { step, .. }
                | EventKind::StepSettled { step, .. } => Some(step.clone()),
                _ => None,
            };
            (point, step)
        };
        let appended = journal.append(kind, now_ms);
        #[cfg(debug_assertions)]
        if appended.is_ok() {
            let before = format!("{}_before_commit", injected.0);
            crate::platform::test_fault::crash_if(&before, injected.1.as_deref());
        }
        let result = appended.and_then(|()| journal.commit());
        match result {
            Ok(()) => {
                #[cfg(debug_assertions)]
                crate::platform::test_fault::crash_if(injected.0, injected.1.as_deref());
                true
            }
            Err(error) => {
                let detail = format!("journal write failed: {error}");
                self.journal_storage_failed(&detail, now_ms, env);
                false
            }
        }
    }

    /// journal 写失败：停止推进，run 进失败终态。这里不再写 journal（写不了），
    /// 只把投影与日志落下，保证操作员看得到现场。
    pub(super) fn journal_storage_failed(&mut self, detail: &str, now_ms: u64, env: &mut RunEnv) {
        if self.finished {
            return;
        }
        log_line(
            env.log,
            now_ms,
            Level::Error,
            &format!("run {} {detail}", self.record.id),
        );
        self.finished = true;
        self.record.state = RunState::Failed;
        self.record.error = Some(RunError {
            class: Class::ImplementationError.as_str().to_string(),
            detail: detail.to_string(),
        });
        self.record.finished_at = Some(iso8601(now_ms));
        self.end_outcome = Some(Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            detail.to_string(),
        )));
        save_projection(&self.record, now_ms, env);
        self.journal = None;
    }

    /// 安全边界（step settle 之后）：处理 journal 上限。返回 `false` 表示 run
    /// 已经因为超限停下（暂停或失败），调用方不要再推进。
    pub(crate) fn journal_boundary(&mut self, clock: &Clock, env: &mut RunEnv) -> bool {
        let now = clock.now();
        let now_ms = clock.epoch_ms();
        let state = self.compact_state(env.store);
        let Some(journal) = self.journal.as_mut() else {
            return true;
        };
        let boundary = match journal.boundary(state.as_ref(), now_ms) {
            Ok(boundary) => boundary,
            Err(error) => {
                let detail = format!("journal boundary failed: {error}");
                self.journal_storage_failed(&detail, now_ms, env);
                return false;
            }
        };
        match boundary {
            Boundary::Continue | Boundary::Compacted { .. } => true,
            Boundary::Paused(hit) => {
                let cause = limit_cause(hit.cause);
                let reason = format!(
                    "journal limit: {} events / {} bytes ({cause})",
                    hit.events, hit.bytes
                );
                log_line(
                    env.log,
                    now_ms,
                    Level::Warn,
                    &format!("run {} paused: {reason}", self.record.id),
                );
                self.record.state = RunState::Paused;
                self.record.pause_reason = Some(PAUSE_JOURNAL_LIMIT.into());
                self.record.paused_at = Some(iso8601(now_ms));
                self.paused_mono_ms = Some(now.mono_ms);
                self.record_paused(PAUSE_JOURNAL_LIMIT, None, now_ms, env);
                save_projection(&self.record, now_ms, env);
                false
            }
            Boundary::Failed(hit) => {
                let cause = limit_cause(hit.cause);
                let failure = Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    format!(
                        "journal limit exceeded: {} events / {} bytes ({cause})",
                        hit.events, hit.bytes
                    ),
                );
                self.fail_run(failure, now_ms, env);
                false
            }
        }
    }

    /// 把值写进 blob；失败就 fail closed（journal 里只放 `sha256:` 引用）。
    pub(crate) fn blob_for(
        &mut self,
        value: &Value,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> Option<String> {
        blob_or_fail(self, env, now_ms, value)
    }

    /// snapshot 的紧凑状态：记录 + 已结算步骤的 output blob 引用 + 每步派发
    /// 输入的 blob 引用 + loop item 的状态位/blob 引用。恢复与 `flow.resume`
    /// 都从这里铺底（per-item output 只存引用，ADR-0055 §8）；输入 ref 让 compact
    /// 之后的 $stream 门仍能判断（#695），输出/item ref 让 resume 继承被删前缀（#697）。
    pub(crate) fn compact_state(
        &self,
        store: &crate::orchestrate::ops::store::FileStore,
    ) -> Option<Value> {
        let inputs: serde_json::Map<String, Value> = self
            .steps
            .iter()
            .filter_map(|(id, step)| {
                let input = step.current_input.as_ref()?;
                let blob = super::put_blob(store, input).ok()?;
                Some((id.clone(), Value::String(blob)))
            })
            .collect();
        let outputs: serde_json::Map<String, Value> = self
            .steps
            .iter()
            .filter_map(|(id, step)| {
                step.journal_output
                    .as_ref()
                    .map(|blob| (id.clone(), Value::String(blob.clone())))
            })
            .collect();
        // #700：compact 会删掉 `step.dispatched`，在飞 subflow 的 child 绑定必须
        // 留在 snapshot 里，否则恢复会把它当成「没有绑定」而 fail closed。
        let mut children: Vec<Value> = Vec::new();
        for (id, step) in &self.steps {
            for (key, child) in &step.children {
                let live = match key {
                    super::super::ChildKey::Step => step.state == StepState::Running,
                    super::super::ChildKey::Item(index) => {
                        step.loop_state
                            .as_ref()
                            .and_then(|state| state.status.get(*index as usize))
                            == Some(&super::super::LoopItemStatus::Inflight)
                    }
                    super::super::ChildKey::Round(_) => step.state == StepState::Running,
                };
                if !live {
                    continue;
                }
                let mut entry = serde_json::Map::new();
                entry.insert("step".into(), Value::String(id.clone()));
                entry.insert("child".into(), Value::String(child.clone()));
                let attempt = match key {
                    super::super::ChildKey::Step => step.attempts,
                    super::super::ChildKey::Item(index) => step
                        .loop_state
                        .as_ref()
                        .and_then(|state| state.attempts.get(*index as usize))
                        .copied()
                        .unwrap_or(0),
                    super::super::ChildKey::Round(_) => step.attempts,
                };
                entry.insert("attempt".into(), Value::from(attempt));
                match key {
                    super::super::ChildKey::Step => {}
                    super::super::ChildKey::Item(index) => {
                        entry.insert("item".into(), Value::from(*index));
                    }
                    super::super::ChildKey::Round(round) => {
                        entry.insert("round".into(), Value::from(*round));
                    }
                }
                children.push(Value::Object(entry));
            }
        }
        let mut loops = serde_json::Map::new();
        let mut repeats = serde_json::Map::new();
        for (id, step) in &self.steps {
            if let Some(loop_state) = step.loop_state.as_ref() {
                let status: Vec<&str> = loop_state
                    .status
                    .iter()
                    .map(|status| match status {
                        super::super::LoopItemStatus::Pending => "pending",
                        super::super::LoopItemStatus::Inflight => "inflight",
                        super::super::LoopItemStatus::Done => "done",
                        super::super::LoopItemStatus::Failed => "failed",
                        super::super::LoopItemStatus::Filtered => "filtered",
                    })
                    .collect();
                let blobs: serde_json::Map<String, Value> = loop_state
                    .blobs
                    .iter()
                    .enumerate()
                    .filter_map(|(index, blob)| {
                        blob.as_ref()
                            .map(|blob| (index.to_string(), Value::String(blob.clone())))
                    })
                    .collect();
                let failures: Vec<Value> = loop_state
                    .failures
                    .iter()
                    .map(|failure| {
                        serde_json::json!({
                            "index": failure.index,
                            "class": failure.class,
                            "detail": failure.detail,
                        })
                    })
                    .collect();
                loops.insert(
                    id.clone(),
                    serde_json::json!({
                        "status": status,
                        "attempts": loop_state.attempts,
                        "blobs": blobs,
                        "filtered": loop_state.filtered,
                        "succeeded": loop_state.succeeded,
                        "failed": loop_state.failed,
                        "failures": failures,
                    }),
                );
            }
            if let Some(repeat_state) = step.repeat_state.as_ref() {
                // 在飞的那一轮也要留 child 绑定（#700），否则 compact 之后
                // 恢复只能把它当未知轮重派。
                let dispatched = step
                    .children
                    .get(&super::super::ChildKey::Round(
                        u64::from(repeat_state.rounds) + 1,
                    ))
                    .cloned();
                repeats.insert(
                    id.clone(),
                    serde_json::json!({
                        "rounds": repeat_state.rounds,
                        "child": dispatched,
                    }),
                );
            }
        }
        Some(serde_json::json!({
            "schema": 1,
            "record": serde_json::to_value(&self.record).ok()?,
            "inputs": inputs,
            "outputs": outputs,
            "children": children,
            "loops": loops,
            "repeats": repeats,
            // compact 会删掉 run.queued；把恢复 run 需要的几项留在 snapshot 里。
            "queued": {
                "flow": self.service,
                "input": self.input_ref,
                "binding": self.binding_ref,
                "trigger": serde_json::to_value(&self.record.trigger).ok()?,
                "parent_run": self.record.parent_run,
                "parent_step": self.record.parent_step,
                "parent_attempt": self.record.parent_attempt,
                "parent_item": self.record.parent_item,
                "parent_round": self.record.parent_round,
            },
        }))
    }
}
