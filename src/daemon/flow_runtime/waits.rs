//! 人工暂停动作的同步预检与投递（#953）。
//!
//! 输入 schema 校验和 `wait_id` 幂等判定发生在 daemon 控制面：非法提交直接
//! 回 4xx，不再被 worker 吞掉只留 202。worker 仍会按同一判定执行一次，防住
//! 预检与派发之间的状态变化。

use serde_json::{json, Value};

use crate::flow::form;
use crate::flow::journal::Error as JournalError;
use crate::flow::run::RunView;
use crate::flow::wait::{self, Action};

use super::control::ControlError;
use super::worker::Command;
use super::FlowRuntime;

/// 一次人工暂停动作的结果：新命令已投递，或 `wait_id` 已关闭、返回当前视图。
#[derive(Debug)]
pub enum WaitOutcome {
    Accepted,
    Idempotent(Box<RunView>),
}

impl FlowRuntime {
    /// human 表单提交：先做 `wait_id` 与 schema 同步校验，再投递给 run 线程。
    pub fn submit(
        &mut self,
        run: &str,
        wait_id: &str,
        values: Value,
    ) -> Result<WaitOutcome, ControlError> {
        let view = self.view(run).ok_or_else(|| unknown_run(run))?;
        if check_action(run, &view, Action::Submit, wait_id)? {
            return Ok(WaitOutcome::Idempotent(Box::new(view)));
        }
        if let Some(schema) = view.form.as_ref() {
            check_form(schema, &values)?;
        }
        self.deliver(
            run,
            |view| check_action(run, view, Action::Submit, wait_id).map(|_| ()),
            Command::Submit {
                wait_id: wait_id.to_string(),
                values,
            },
        )?;
        Ok(WaitOutcome::Accepted)
    }

    /// gate 批准：`wait_id` 对不上同步拒绝，重复投递返回当前视图。
    pub fn approve(&mut self, run: &str, wait_id: &str) -> Result<WaitOutcome, ControlError> {
        let view = self.view(run).ok_or_else(|| unknown_run(run))?;
        if check_action(run, &view, Action::Approve, wait_id)? {
            return Ok(WaitOutcome::Idempotent(Box::new(view)));
        }
        self.deliver(
            run,
            |view| check_action(run, view, Action::Approve, wait_id).map(|_| ()),
            Command::Approve {
                wait_id: wait_id.to_string(),
            },
        )?;
        Ok(WaitOutcome::Accepted)
    }

    /// wait 信号：显式 `form.schema` 同步校验 payload；未声明时不额外校验。
    pub fn signal(
        &mut self,
        run: &str,
        wait_id: &str,
        payload: Option<Value>,
    ) -> Result<WaitOutcome, ControlError> {
        let view = self.view(run).ok_or_else(|| unknown_run(run))?;
        if check_action(run, &view, Action::Signal, wait_id)? {
            return Ok(WaitOutcome::Idempotent(Box::new(view)));
        }
        if let Some(schema) = view.form.as_ref() {
            check_form(schema, payload.as_ref().unwrap_or(&Value::Null))?;
        }
        self.deliver(
            run,
            |view| check_action(run, view, Action::Signal, wait_id).map(|_| ()),
            Command::Signal {
                wait_id: wait_id.to_string(),
                payload,
            },
        )?;
        Ok(WaitOutcome::Accepted)
    }

    /// 按信号名投递事件到 per-run 持久信箱；key 已出现过时幂等返回当前视图。
    pub fn signal_event(
        &mut self,
        run: &str,
        name: &str,
        key: Option<&str>,
        payload: Option<Value>,
    ) -> Result<WaitOutcome, ControlError> {
        let view = self.view(run).ok_or_else(|| unknown_run(run))?;
        if let Some(key) = key {
            if view.signal_keys.contains(key) {
                return Ok(WaitOutcome::Idempotent(Box::new(view)));
            }
        }
        if view.status.is_terminal() {
            return Err(ControlError::Finished(run.to_string()));
        }
        self.deliver(
            run,
            |view| {
                if view.status.is_terminal() {
                    return Err(ControlError::Finished(run.to_string()));
                }
                if view.mailbox.len() >= crate::flow::event::MAILBOX_CAPACITY {
                    return Err(ControlError::MailboxFull(run.to_string()));
                }
                if let Some(key) = key {
                    if view.signal_keys.contains(key) {
                        return Ok(());
                    }
                }
                Ok(())
            },
            Command::SignalEvent {
                name: name.to_string(),
                key: key.map(str::to_string),
                payload,
            },
        )?;
        Ok(WaitOutcome::Accepted)
    }

    /// `flow.runs.input`：起跑时留下的完整输入（`run.queued` 的原样投影）。
    /// 未知 run 返回 `None`，由 HTTP 层投影成 404。
    pub fn input(&self, run: &str) -> Option<Value> {
        let view = self.view(run)?;
        Some(json!({
            "run_id": view.run_id,
            "flow": view.flow,
            "version": view.version,
            "input": view.input,
            "params": view.params,
            "bindings": view.bindings,
            "requested_bindings": view.requested_bindings,
            "trigger": view.trigger,
        }))
    }

    /// `flow.runs.definition`：只读返回起跑时冻结的文档快照与 revision。
    ///
    /// 快照先于 journal 落盘（ADR-0065 §3），读不到快照时 fail closed，不回退
    /// 宿主当前定义。
    pub fn definition(&self, run: &str) -> Result<Option<Value>, ControlError> {
        match self.journal.get_doc_snapshot(run) {
            Ok(Some((doc, revision))) => {
                let definition = serde_json::to_value(&doc)
                    .map_err(|error| ControlError::Io(error.to_string()))?;
                Ok(Some(json!({
                    "run_id": run,
                    "flow": doc.id,
                    "version": doc.version,
                    "revision": revision,
                    "definition": definition,
                })))
            }
            Ok(None) => match self.journal.read(run) {
                Err(JournalError::NotFound(_)) => Ok(None),
                Err(error) => Err(ControlError::Io(error.to_string())),
                Ok(_) => Err(ControlError::Io(format!("run {run} 的起跑文档快照缺失"))),
            },
            Err(error) => Err(ControlError::Io(error.to_string())),
        }
    }
}

fn unknown_run(run: &str) -> ControlError {
    ControlError::UnknownRun(run.to_string())
}

fn check_action(
    run: &str,
    view: &RunView,
    action: Action,
    wait_id: &str,
) -> Result<bool, ControlError> {
    wait::check(view, action, wait_id).map_err(|error| match error.class.as_str() {
        "not_paused" => ControlError::WaitNotPaused(run.to_string()),
        _ => ControlError::StaleWait(run.to_string()),
    })
}

fn check_form(schema: &Value, value: &Value) -> Result<(), ControlError> {
    form::check_input(schema, value).map_err(|error| ControlError::InvalidInput {
        path: error.path,
        message: error.message,
    })
}
