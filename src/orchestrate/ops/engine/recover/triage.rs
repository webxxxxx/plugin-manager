//! 恢复后的未知 step 分流、裁决与收口。

use std::collections::BTreeMap;

use super::*;

impl Engine {
    /// 恢复出来的 run 里未知的 in-flight step：按 ADR-0055 §5 分流。
    pub(in crate::orchestrate::ops::engine) fn triage_recovered(
        &mut self,
        now: Now,
        clock: &Clock,
        calls: &mut dyn crate::orchestrate::ops::calls::StepCalls,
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
            // #700：按父 journal 里记下的 child id 解析「这次派发」的 child 状态。
            let outcomes = self.child_outcomes(&run);
            {
                let mut env = self.run_env();
                run.triage(now, clock, &mut env, calls, &outcomes);
            }
            if run.is_finished() {
                let end = run.take_end();
                self.finish_run(run, end, now, clock);
            } else {
                self.runs.insert(id, run);
            }
        }
    }

    /// 每轮 tick：在飞的 child 终态后结算父 step（#700）。父 run 保持 Running，
    /// 不因「child 还在跑」暂停。
    pub(crate) fn settle_awaiting_children(&mut self, now: Now, clock: &Clock) {
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| {
                run.record.state == crate::orchestrate::model::RunState::Running
                    && run.has_children()
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let Some(mut run) = self.runs.remove(&id) else {
                continue;
            };
            let outcomes = self.child_outcomes(&run);
            {
                let mut env = self.run_env();
                run.settle_ready_children(&outcomes, now, clock, &mut env);
            }
            if run.is_finished() {
                let end = run.take_end();
                self.finish_run(run, end, now, clock);
            } else {
                self.runs.insert(id, run);
            }
        }
    }

    fn child_outcomes(
        &self,
        run: &ActiveRun,
    ) -> BTreeMap<String, crate::orchestrate::ops::run::ChildOutcome> {
        run.child_ids()
            .into_iter()
            .filter_map(|child| self.child_outcome(&child).map(|outcome| (child, outcome)))
            .collect()
    }

    /// 一次 subflow 派发的 child 现在处于什么状态（#700）。
    fn child_outcome(&self, id: &str) -> Option<crate::orchestrate::ops::run::ChildOutcome> {
        use crate::orchestrate::ops::run::ChildOutcome;
        if self.runs.contains_key(id) {
            return Some(ChildOutcome::Alive);
        }
        let record = if let Some(record) = self.ring.get(id) {
            record.clone()
        } else {
            match self.store.load(id) {
                Ok(record) => record,
                // 记录不存在 = child 从未创建；读失败/损坏 = 读不回，必须 fail
                // closed，不能当成“没派发过”去重派。
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
                Err(error) => {
                    return Some(ChildOutcome::Unreadable {
                        detail: format!("child run {id} record is unreadable: {error}"),
                    });
                }
            }
        };
        match record.state {
            crate::orchestrate::model::RunState::Succeeded => {
                let Some(blob) = record.reply_blob.as_deref() else {
                    return Some(ChildOutcome::Unreadable {
                        detail: format!("child run {id} finished without a reply blob"),
                    });
                };
                let Some(value) = read_blob(&self.store, blob) else {
                    return Some(ChildOutcome::Unreadable {
                        detail: format!("child run {id} reply blob {blob} is unreadable"),
                    });
                };
                Some(ChildOutcome::Succeeded(value))
            }
            crate::orchestrate::model::RunState::Failed => {
                let error = record
                    .error
                    .unwrap_or(crate::orchestrate::model::run::RunError {
                        class: "implementation_error".into(),
                        detail: "child run failed without an error".into(),
                    });
                Some(ChildOutcome::Failed {
                    class: error.class,
                    detail: error.detail,
                })
            }
            crate::orchestrate::model::RunState::Cancelled => Some(ChildOutcome::Cancelled {
                detail: record
                    .error
                    .map(|error| error.detail)
                    .unwrap_or_else(|| "cancelled".into()),
            }),
            other => Some(ChildOutcome::Unreadable {
                detail: format!("child run {id} is {} but not loaded", other.as_str()),
            }),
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
        if action == RecoveryAction::Retry {
            // #700：这一步在 journal 里已经有本次派发的 child 绑定（读不回或
            // 旧 journal 才可能停在 paused）。重派会再建一条 child，必须先让
            // 操作员处理那条 child（--success / 取消后再重试）。
            if let Some((step_id, child)) = run.child_blocking_retry(step) {
                self.runs.insert(id.to_string(), run);
                return Err(Problem::Conflict.error(format!(
                    "step {step_id} has child run {child} from this dispatch; resolve this dispatch with --success (or cancel the child) before retrying"
                )));
            }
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
    pub(super) fn finish_recovery(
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
        let Some(compact) = run.compact_state(&self.store) else {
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
    pub(super) fn fail_orphan(&mut self, id: &str, now_ms: u64, flow_id: &str) {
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
