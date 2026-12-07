//! 一条 run 的 journal 接线（#692，[ADR-0055](../../../../docs/adr/0055-flow-journal-is-the-authority.md)）。
//!
//! journal 是 run 的唯一权威；`<run>.json` 只是它的只读投影。这里把 run 生命
//! 周期里的强制事件（ADR-0055 §4）写进 writer，并在每个强制点 `commit`：
//! writer 自己按 `flow_journal_fsync` 决定立即 fsync 还是攒到这次 commit。
//!
//! 写失败必须 fail closed：不派发、不 ack；run 直接进失败终态并留日志。

use serde_json::Value;

use crate::kernel::failure::{Class, Failure, Retry};
use std::sync::Arc;

use crate::orchestrate::model::run::{
    Notification, NotificationState, RunError, RunRecord, RunState, StepState, Trigger,
    PAUSE_INTERRUPTED, PAUSE_JOURNAL_LIMIT,
};
use crate::orchestrate::model::{Flow, RecoveryPolicy};
use crate::orchestrate::ops::journal::{
    Boundary, Error as JournalError, Event, EventKind, JournalRead, JournalStore, JournalWriter,
    RecoveryAction,
};
use crate::orchestrate::ops::log_line;
use crate::orchestrate::ops::store::FileStore;
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::log::Level;

use super::{
    eval_failure, ActiveRun, ItemReplay, LoopReplay, RecoveredCompletion, RepeatReplay,
    RoundReplay, RunEnv,
};

/// 一条 run 的 journal 写入端。写入失败后 writer 已中毒，调用方必须停下来。
pub(crate) struct RunJournal {
    writer: JournalWriter,
}

impl RunJournal {
    pub(crate) fn open(store: &JournalStore, run: &str) -> Result<RunJournal, JournalError> {
        Ok(RunJournal {
            writer: store.writer(run)?,
        })
    }

    pub(crate) fn append(&mut self, kind: EventKind, now_ms: u64) -> Result<(), JournalError> {
        self.writer.append(kind, now_ms)?;
        Ok(())
    }

    /// 强制点落盘。`event` 模式下强制事件 append 时已经 fsync，这里是空操作；
    /// `tick` 模式下由它保证调用方在 invoke / ack / 外部可见动作之前已经落盘。
    pub(crate) fn commit(&mut self) -> Result<(), JournalError> {
        self.writer.commit()
    }

    pub(crate) fn boundary(
        &mut self,
        state: Option<&Value>,
        now_ms: u64,
    ) -> Result<Boundary, JournalError> {
        self.writer.boundary(state, now_ms)
    }

    pub(crate) fn compact(
        &mut self,
        state: &Value,
        now_ms: u64,
    ) -> Result<(u64, u64), JournalError> {
        self.writer.compact(state, now_ms)
    }
}

/// 把一次调用的输入/输出写进内容寻址 blob，返回 `sha256:` 引用。
///
/// 大对象不进 journal（ADR-0055 §3）：写入失败按 storage 失败处理，调用方
/// fail closed，不能退化成「不带引用的事件」。
pub(crate) fn put_blob(store: &FileStore, value: &Value) -> Result<String, String> {
    let bytes = serde_json::to_vec(value).map_err(|error| format!("encode blob: {error}"))?;
    store
        .put_blob(&bytes)
        .map_err(|error| format!("write blob: {error}"))
}

/// 读回一条 blob；缺失或损坏返回 `None`。
pub(crate) fn read_blob(store: &FileStore, id: &str) -> Option<Value> {
    let bytes = store.read_blob(id)?;
    serde_json::from_slice(&bytes).ok()
}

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
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let kind = EventKind::RunFinished {
            state,
            error: error.cloned(),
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
        let result = journal.append(kind, now_ms).and_then(|()| journal.commit());
        match result {
            Ok(()) => true,
            Err(error) => {
                let detail = format!("journal write failed: {error}");
                self.journal_storage_failed(&detail, now_ms, env);
                false
            }
        }
    }

    /// journal 写失败：停止推进，run 进失败终态。这里不再写 journal（写不了），
    /// 只把投影与日志落下，保证操作员看得到现场。
    fn journal_storage_failed(&mut self, detail: &str, now_ms: u64, env: &mut RunEnv) {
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
        let state = self.compact_state();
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

    /// snapshot 的紧凑状态：记录 + 已结算步骤的 output blob 引用。恢复只看这些
    /// 就能接上（per-item output 不进 snapshot，ADR-0055 §8）。
    pub(crate) fn compact_state(&self) -> Option<Value> {
        let outputs: serde_json::Map<String, Value> = self
            .steps
            .iter()
            .filter_map(|(id, step)| {
                step.journal_output
                    .as_ref()
                    .map(|blob| (id.clone(), Value::String(blob.clone())))
            })
            .collect();
        let mut loops = serde_json::Map::new();
        let mut repeats = serde_json::Map::new();
        for (id, step) in &self.steps {
            if let Some(loop_state) = step.loop_state.as_ref() {
                let status: Vec<&str> = loop_state
                    .status
                    .iter()
                    .map(|status| match status {
                        super::LoopItemStatus::Pending => "pending",
                        super::LoopItemStatus::Inflight => "inflight",
                        super::LoopItemStatus::Done => "done",
                        super::LoopItemStatus::Failed => "failed",
                        super::LoopItemStatus::Filtered => "filtered",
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
                repeats.insert(
                    id.clone(),
                    serde_json::json!({"rounds": repeat_state.rounds}),
                );
            }
        }
        Some(serde_json::json!({
            "schema": 1,
            "record": serde_json::to_value(&self.record).ok()?,
            "outputs": outputs,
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
            },
        }))
    }
}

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
        eval_caps: super::super::eval::EvalCaps,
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
            false,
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
        let outputs = state.get("outputs").and_then(Value::as_object);
        let loops = state.get("loops").and_then(Value::as_object).cloned();
        let repeats = state.get("repeats").and_then(Value::as_object).cloned();
        for (id, step) in &mut self.steps {
            let record = &self.record.steps[step.record_index];
            step.state = record.state;
            step.attempts = record.attempts;
            step.started_at = record.started_at.clone();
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
                step_run.repeat_replay = Some(replay);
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
                ..
            } => {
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
                        let (preview, truncated, blob) = super::settle::preview(value);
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
            EventKind::RunFinished { state, error } => {
                self.record.state = *state;
                self.record.error = error.clone();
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
            EventKind::OutputPruned { .. } | EventKind::JournalTruncated { .. } => {}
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

    fn record_index(&self, id: &str) -> Option<usize> {
        self.steps.get(id).map(|step| step.record_index)
    }
}

impl ActiveRun {
    /// 未知 in-flight step 的分流（ADR-0055 §5）：只读或幂等写自动重试；
    /// 非幂等写 / 契约缺失把同一条 run 停进 `paused(interrupted)`。
    pub(crate) fn triage(
        &mut self,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn crate::orchestrate::ops::calls::StepCalls,
    ) {
        if !std::mem::take(&mut self.pending_triage) {
            return;
        }
        let ids: Vec<String> = self
            .steps
            .iter()
            .filter(|(_, step)| {
                step.state == StepState::Running
                    || step.loop_replay.is_some()
                    || step.repeat_replay.is_some()
            })
            .map(|(id, _)| id.clone())
            .collect();
        let mut pause: Option<(String, String)> = None;
        let mut fail: Option<String> = None;
        // loop/repeat 分支已经自己决定停/继续；别再被末尾的「没有 pause 就恢复」
        // 覆盖掉（#693）。
        let mut item_decision = false;
        for id in ids {
            // 崩溃在 completion 之后：结果已经在 journal 里，直接结算，不重放。
            let completion = self
                .steps
                .get(&id)
                .and_then(|step| step.recovered_completion.clone());
            if let Some(completion) = completion {
                self.settle_recovered_completion(&id, completion, clock, env);
                continue;
            }
            let replay = self
                .steps
                .get_mut(&id)
                .and_then(|step| step.loop_replay.take());
            if let Some(replay) = replay {
                self.recover_loop_items(&id, replay, now, clock, env, calls);
                item_decision |= self.record.state == RunState::Paused || self.finished;
                continue;
            }
            let replay = self
                .steps
                .get_mut(&id)
                .and_then(|step| step.repeat_replay.take());
            if let Some(replay) = replay {
                self.recover_repeat(&id, replay, now, clock, env, calls);
                item_decision |= self.record.state == RunState::Paused || self.finished;
                continue;
            }
            let Some(step) = self.flow.step(&id) else {
                continue;
            };
            let Some(target) = step.target.as_ref() else {
                if let Some(state) = self.steps.get_mut(&id) {
                    state.state = StepState::Pending;
                }
                continue;
            };
            let facts = calls.target(&target.service, &target.capability);
            let recoverable = facts.is_some_and(|facts| {
                facts.effect == crate::kernel::contract::Effect::Read || facts.idempotent
            });
            let retry = match self.flow.recovery {
                // auto：写不幂等也重试（至少一次，作者自担重复副作用）。
                RecoveryPolicy::Auto => facts.is_some(),
                RecoveryPolicy::Fail => {
                    fail = Some(format!(
                        "step {id}: unknown in-flight call and flow.recovery = fail"
                    ));
                    continue;
                }
                RecoveryPolicy::Pause => recoverable,
            };
            if retry {
                if let Some(state) = self.steps.get_mut(&id) {
                    state.state = StepState::Pending;
                    state.attempts = state.attempts.saturating_sub(1);
                    state.retry_at_ms = None;
                    state.facts = facts;
                }
                if let Some(index) = self.record_index(&id) {
                    self.record.steps[index].state = StepState::Pending;
                }
                log_line(
                    env.log,
                    clock.epoch_ms(),
                    Level::Warn,
                    &format!(
                        "run {} step {id} has an unknown in-flight call: retrying automatically",
                        self.record.id
                    ),
                );
            } else {
                let detail = match facts {
                    None => format!("step {id}: target contract is gone"),
                    Some(_) => format!("step {id}: the write is not idempotent"),
                };
                pause = Some((id, detail));
            }
        }
        if let Some(detail) = fail {
            let failure = Failure::new(Class::ImplementationError, Retry::Never, detail);
            self.fail_run(failure, clock.epoch_ms(), env);
            return;
        }
        match pause {
            Some((step, detail)) => self.pause_interrupted(&step, &detail, now, clock, env),
            None if item_decision || self.finished => {}
            None => {
                self.record.state = RunState::Running;
                self.record.pause_reason = None;
                self.record_resumed(
                    Some("interrupted in-flight retried automatically"),
                    None,
                    clock.epoch_ms(),
                    env,
                );
                save_projection(&self.record, clock.epoch_ms(), env);
            }
        }
    }

    pub(super) fn pause_interrupted(
        &mut self,
        step: &str,
        detail: &str,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        self.record.state = RunState::Paused;
        self.record.pause_reason = Some(PAUSE_INTERRUPTED.into());
        self.record.paused_at = Some(iso8601(clock.epoch_ms()));
        self.paused_mono_ms = Some(now.mono_ms);
        self.record_paused(PAUSE_INTERRUPTED, Some(step), clock.epoch_ms(), env);
        log_line(
            env.log,
            clock.epoch_ms(),
            Level::Warn,
            &format!(
                "run {} paused: unknown side effect at step {step} ({detail}); resolve with flow.recover",
                self.record.id
            ),
        );
        save_projection(&self.record, clock.epoch_ms(), env);
    }

    /// `flow.recover --retry`：把未知 step 退回 Pending，保留幂等键与事件。
    pub(crate) fn reset_interrupted_step(&mut self, id: &str) {
        if let Some(step) = self.steps.get_mut(id) {
            step.recovered_round = None;
            step.state = StepState::Pending;
            step.attempts = step.attempts.saturating_sub(1);
            step.retry_at_ms = None;
            step.deadline_ms = None;
            step.current_index = None;
        }
        if let Some(index) = self.record_index(id) {
            self.record.steps[index].state = StepState::Pending;
        }
    }

    /// `flow.recover --success`：记录标注这一步由操作员结算。
    pub(crate) fn mark_operator(&mut self, id: &str) {
        if let Some(index) = self.record_index(id) {
            self.record.steps[index].operator = true;
        }
    }

    pub(crate) fn resume_after_recovery(&mut self, now: Now, now_ms: u64, env: &mut RunEnv) {
        // 和 flow.approve 一样：暂停时长不占墙钟预算。
        if let (Some(start), Some(paused)) = (self.start_mono_ms, self.paused_mono_ms) {
            self.start_mono_ms = Some(start + now.mono_ms.saturating_sub(paused));
        }
        self.record.state = RunState::Running;
        self.record.pause_reason = None;
        self.record.paused_at = None;
        self.record_resumed(Some("recovered by operator"), None, now_ms, env);
        save_projection(&self.record, now_ms, env);
    }

    pub(crate) fn resume_after_compact(&mut self, now_ms: u64, env: &mut RunEnv) {
        self.record.state = RunState::Running;
        self.record.pause_reason = None;
        self.record.paused_at = None;
        self.record_resumed(Some("journal compacted"), None, now_ms, env);
        save_projection(&self.record, now_ms, env);
    }

    /// `flow.journal.compact`：写 snapshot、切段、删旧段。
    pub(crate) fn compact_journal(
        &mut self,
        state: &Value,
        now_ms: u64,
    ) -> Result<(u64, u64), String> {
        let Some(journal) = self.journal.as_mut() else {
            return Err("run has no journal writer".into());
        };
        journal
            .compact(state, now_ms)
            .map_err(|error| error.to_string())
    }
}

impl ActiveRun {
    /// 崩溃在 step.completed 之后、settle 之前：按 journal 里记下的结果结算。
    /// output 映射重新求值（表达式封闭确定性，ADR-0055 §7），与正常完成同路。
    fn settle_recovered_completion(
        &mut self,
        id: &str,
        completion: RecoveredCompletion,
        clock: &Clock,
        env: &mut RunEnv,
    ) {
        let now_ms = clock.epoch_ms();
        log_line(
            env.log,
            now_ms,
            Level::Info,
            &format!(
                "run {} step {id} completed before the restart: settling from the journal",
                self.record.id
            ),
        );
        if completion.state == StepState::Succeeded {
            let reply = completion.output.unwrap_or(Value::Null);
            let mapped = match self.flow.step(id).and_then(|step| step.output.as_ref()) {
                None => Ok(reply),
                Some(mapping) => self.eval_output(mapping, &reply, None, None),
            };
            match mapped {
                Ok(output) => self.succeed_step(id, output, now_ms, clock, env),
                Err(error) => self.settle_failed(id, eval_failure(error), now_ms, clock, env),
            }
            return;
        }
        let class = completion
            .class
            .as_deref()
            .and_then(Class::from_str)
            .unwrap_or(Class::ImplementationError);
        let failure = Failure::new(
            class,
            Retry::Never,
            completion
                .detail
                .unwrap_or_else(|| "recovered an interrupted call result".into()),
        );
        self.settle_failed(id, failure, now_ms, clock, env);
    }

    /// 把一次 completion（调用结果）写进 journal；返回 false 表示已 fail closed。
    pub(super) fn record_result(
        &mut self,
        done: &crate::orchestrate::ops::calls::StepDone,
        item: Option<u64>,
        now_ms: u64,
        env: &mut RunEnv,
    ) -> bool {
        let output = match &done.outcome {
            Ok(value) => self.blob_for(value, now_ms, env),
            Err(_) => None,
        };
        if self.finished {
            return false;
        }
        let (state, class, detail) = match &done.outcome {
            Ok(_) => (StepState::Succeeded, None, None),
            Err(failure) => (
                StepState::Failed,
                Some(failure.class.as_str().to_string()),
                Some(failure.detail.clone()),
            ),
        };
        self.record_completed(
            &done.step,
            done.attempt,
            item,
            state,
            output.as_deref(),
            class.as_deref(),
            detail.as_deref(),
            false,
            now_ms,
            env,
        )
    }
}

fn limit_cause(cause: crate::orchestrate::ops::journal::LimitCause) -> &'static str {
    use crate::orchestrate::ops::journal::LimitCause;
    match cause {
        LimitCause::Events => "max_events",
        LimitCause::Bytes => "max_bytes",
    }
}

fn blob_or_fail(
    run: &mut ActiveRun,
    env: &mut RunEnv,
    now_ms: u64,
    value: &Value,
) -> Option<String> {
    match put_blob(env.store, value) {
        Ok(id) => Some(id),
        Err(detail) => {
            run.journal_storage_failed(&detail, now_ms, env);
            None
        }
    }
}

/// 写 `<run>.json` 投影；失败只记日志（journal 仍是权威）。
pub(super) fn save_projection(record: &RunRecord, now_ms: u64, env: &mut RunEnv) {
    if let Err(error) = env.store.save(record) {
        log_line(
            env.log,
            now_ms,
            Level::Error,
            &format!("run {} record write failed: {error}", record.id),
        );
    }
}
