//! 暂停/批准与父取消：从 `run.rs` 拆出。

use super::*;

impl ActiveRun {
    /// 在派发 `id` 之前把整条 run 停进 `Paused`（#591）。
    pub(crate) fn pause(&mut self, id: &str, now: Now, clock: &Clock, env: &mut RunEnv) {
        self.record.state = RunState::Paused;
        self.record.gate_step = Some(id.to_string());
        self.record.paused_at = Some(iso8601(clock.epoch_ms()));
        self.record.pause_reason = Some(crate::orchestrate::model::run::PAUSE_GATE.into());
        self.paused_mono_ms = Some(now.mono_ms);
        self.record_gate_paused(id, None, clock.epoch_ms(), env);
        save(&self.record, env);
    }

    /// 操作员从控制台暂停一条 Running run：只停调度，已派发的 step 照常
    /// 收尾；不取消 run，也不动 trigger/flow 生命周期。
    pub(crate) fn pause_manual(&mut self, now: Now, clock: &Clock, env: &mut RunEnv) -> bool {
        if self.record.state != RunState::Running {
            return false;
        }
        self.record.state = RunState::Paused;
        self.record.pause_reason = Some(crate::orchestrate::model::run::PAUSE_MANUAL.into());
        self.record.gate_step = None;
        self.record.paused_at = Some(iso8601(clock.epoch_ms()));
        self.paused_mono_ms = Some(now.mono_ms);
        self.record_paused(
            crate::orchestrate::model::run::PAUSE_MANUAL,
            None,
            clock.epoch_ms(),
            env,
        );
        save(&self.record, env);
        true
    }

    /// 继续一条操作员手动暂停的 run；暂停时长从墙钟预算里扣掉。
    pub(crate) fn continue_manual(&mut self, now: Now, clock: &Clock, env: &mut RunEnv) -> bool {
        if self.record.state != RunState::Paused
            || self.record.pause_reason.as_deref()
                != Some(crate::orchestrate::model::run::PAUSE_MANUAL)
        {
            return false;
        }
        if let (Some(start), Some(paused)) = (self.start_mono_ms, self.paused_mono_ms) {
            self.start_mono_ms = Some(start + now.mono_ms.saturating_sub(paused));
        }
        self.record.state = RunState::Running;
        self.record.pause_reason = None;
        self.record.paused_at = None;
        self.paused_mono_ms = None;
        self.record_resumed(Some("manual continue"), None, clock.epoch_ms(), env);
        save(&self.record, env);
        true
    }

    /// 批准当前闸门：回到 Running，并把暂停时长从墙钟预算里扣掉（#591）。
    pub(crate) fn approve(
        &mut self,
        note: Option<String>,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) -> bool {
        if self.record.state != RunState::Paused {
            return false;
        }
        if let (Some(start), Some(paused)) = (self.start_mono_ms, self.paused_mono_ms) {
            self.start_mono_ms = Some(start + now.mono_ms.saturating_sub(paused));
        }
        let gate = self.record.gate_step.clone();
        if let Some(gate) = &gate {
            if let Some(step) = self.steps.get_mut(gate) {
                step.gate_approved = true;
            }
        }
        self.record.state = RunState::Running;
        self.record.pause_reason = None;
        let approved_at = iso8601(clock.epoch_ms());
        self.record.approved_at = Some(approved_at.clone());
        self.record.approve_note = note.clone();
        self.record.paused_at = None;
        if let Some(step) = gate {
            self.record_gate_approved(&step, note.as_deref(), clock.epoch_ms(), env);
            self.record
                .approvals
                .push(crate::orchestrate::model::run::GateApproval {
                    step,
                    approved_at,
                    note,
                });
        }
        self.record_resumed(Some("gate approved"), None, clock.epoch_ms(), env);
        save(&self.record, env);
        true
    }

    /// 父 step 的取消 token 是否已触发（#589）。
    pub(crate) fn parent_cancelled(&self) -> bool {
        self.parent_cancel
            .as_ref()
            .is_some_and(|cancel| cancel.is_cancelled())
    }

    pub(super) fn all_settled(&self) -> bool {
        self.steps.values().all(|step| step.state.is_settled())
    }
}
