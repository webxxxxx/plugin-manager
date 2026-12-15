//! 人工暂停动作的共享判定（#953）。
//!
//! `submit` / `approve` / `signal` 的幂等与状态校验原本分别写在引擎和 daemon
//! 控制面里；两处各写一份就容易出现「HTTP 判过期、引擎判幂等」的分叉。这里
//! 把判定收成一份：已关闭的 `wait_id` 是重复投递（幂等返回当前视图），当前
//! 暂停令牌匹配才执行，其余按 ADR-0061 拒绝 `stale_wait` / `not_paused`。

use super::run::{PauseReason, RunError, RunStatus, RunView};

/// 三种按 `wait_id` 投递的人工动作。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Submit,
    Approve,
    Signal,
}

impl Action {
    fn pause_reason(self) -> PauseReason {
        match self {
            Action::Submit => PauseReason::WaitInput,
            Action::Approve => PauseReason::Gate,
            Action::Signal => PauseReason::Wait,
        }
    }
}

/// 判定一次投递：`Ok(true)` 表示 `wait_id` 已关闭，直接返回当前视图（幂等）；
/// `Ok(false)` 表示是当前暂停令牌，可以执行。
pub fn check(view: &RunView, action: Action, wait_id: &str) -> Result<bool, RunError> {
    if view.closed_waits.contains(wait_id) {
        return Ok(true);
    }
    let reason = action.pause_reason();
    if view.status != RunStatus::Paused || view.pause_reason != Some(reason) {
        return Err(RunError {
            class: "not_paused".into(),
            detail: format!("run 不在 {reason:?} 暂停（当前 {:?}）", view.pause_reason),
        });
    }
    if view.wait_id.as_deref() != Some(wait_id) {
        return Err(RunError {
            class: "stale_wait".into(),
            detail: format!("{wait_id}: 不是当前暂停令牌"),
        });
    }
    if action == Action::Signal && view.signal.is_none() {
        return Err(RunError {
            class: "stale_wait".into(),
            detail: format!("{wait_id}: 这次等待不是信号等待"),
        });
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::run::RunView;
    use serde_json::json;

    fn view(status: RunStatus, reason: Option<PauseReason>, wait_id: &str) -> RunView {
        let mut view: RunView = serde_json::from_value(json!({
            "run_id": "r1",
            "flow": "demo",
            "version": "1.0.0",
            "status": status,
            "nodes": {},
            "last_seq": 1
        }))
        .expect("run view");
        view.pause_reason = reason;
        view.wait_id = Some(wait_id.to_string());
        view
    }

    #[test]
    fn a_current_token_may_execute() {
        let current = view(RunStatus::Paused, Some(PauseReason::WaitInput), "ask#1");
        assert_eq!(check(&current, Action::Submit, "ask#1"), Ok(false));
    }

    #[test]
    fn a_closed_token_is_idempotent_even_after_the_run_moved_on() {
        let mut done = view(RunStatus::Succeeded, None, "ask#1");
        done.closed_waits.insert("ask#1".into());
        assert_eq!(check(&done, Action::Submit, "ask#1"), Ok(true));
    }

    #[test]
    fn an_unknown_token_is_stale_and_a_wrong_pause_is_not_paused() {
        let current = view(RunStatus::Paused, Some(PauseReason::WaitInput), "ask#1");
        let stale = check(&current, Action::Submit, "other#1").expect_err("stale");
        assert_eq!(stale.class, "stale_wait");
        let wrong = check(&current, Action::Signal, "ask#1").expect_err("not paused");
        assert_eq!(wrong.class, "not_paused");
    }

    #[test]
    fn a_duration_wait_cannot_be_signalled() {
        let timer = view(RunStatus::Paused, Some(PauseReason::Wait), "w#1");
        let error = check(&timer, Action::Signal, "w#1").expect_err("not a signal wait");
        assert_eq!(error.class, "stale_wait");
    }
}
