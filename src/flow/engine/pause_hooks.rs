//! 票 06 的暂停回调与事件信箱实现（从 `engine/mod.rs` 拆出，控制行数预算）。
//!
//! - `on_pause_hook`：`run.paused` commit 后轻量调用宿主能力（仅根 run，失败只记日志）。
//! - `drain_paused_mailbox` / `signal_event`：per-run 持久事件信箱消费/投递。
//! - `wait_wake` / `settle_wait`：定时等待与 signal 等待超时。

use std::collections::BTreeMap;

use serde_json::{json, Value};

use super::{
    eval, human_display, schema, signal, view_attempt, wait_node, CallContext,
    CapabilityRouter, Drive, Engine, EngineError, EventKind, FlowDoc, Frame, Node, NodeError,
    NodeFailed, NodeOutput, NodeSucceeded, OnPause, PauseReason, Plan, RunError,
    RunLog, RunStatus, RunView, SignalConsumed, SignalQueued, WaitFor, MAILBOX_CAPACITY,
};

impl<'a, R: CapabilityRouter> Engine<'a, R> {
    pub(super) fn exec_human(
        &mut self,
        node: &Node,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        admission: Value,
    ) -> Result<NodeOutput, NodeError> {
        let Node::Human(human) = node else {
            return Err(NodeError::Fatal(EngineError::Invalid(
                "exec_human 收到的不是 human".into(),
            )));
        };
        let id = human.common.id.clone();
        let attempt = self.start_node(&id, admission, None, Some(frame))?;
        let event = self.event_id(&id);
        let wait_id = format!("{event}#{attempt}");
        let display = match human_display(human, frame, nodes, &self.eval_limits) {
            Ok(display) => display,
            Err(error) => {
                self.fail_node(&id, attempt, error.clone())?;
                return Err(NodeError::Run(error));
            }
        };
        let deadline_ms = human.timeout_secs.map(|secs| {
            self.clock
                .now_ms()
                .saturating_add(secs.saturating_mul(1_000))
        });
        let form = human.form.schema.clone();
        let display_for_hook = display.clone();
        self.pause(
            PauseReason::WaitInput,
            &event,
            Some(wait_id),
            Some(form.clone()),
            display,
            deadline_ms,
            None,
            None,
        )?;
        self.on_pause_hook(
            &human.on_pause,
            &event,
            attempt,
            "submit",
            Some(&form),
            display_for_hook.as_ref(),
            frame,
            nodes,
        );
        Err(NodeError::Paused)
    }


    pub(super) fn exec_wait(
        &mut self,
        doc: &FlowDoc,
        node: &Node,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        admission: Value,
    ) -> Result<NodeOutput, NodeError> {
        let Node::Wait(wait) = node else {
            return Err(NodeError::Fatal(EngineError::Invalid(
                "exec_wait 收到的不是 wait".into(),
            )));
        };
        let id = wait.common.id.clone();
        let attempt = self.start_node(&id, admission, None, Some(frame))?;
        let event = self.event_id(&id);
        let wait_id = format!("{event}#{attempt}");
        match &wait.wait_for {
            WaitFor::Duration { duration_ms } => {
                let deadline = self.clock.now_ms().saturating_add(*duration_ms);
                self.pause(
                    PauseReason::Wait,
                    &event,
                    Some(wait_id),
                    None,
                    None,
                    Some(deadline),
                    None,
                    None,
                )?;
            }
            WaitFor::Signal { signal } => {
                // 早到的事件：信箱里已有同名事件时不暂停，直接消费并节点成功。
                if let Some(queued) = self
                    .log
                    .view()
                    .mailbox
                    .iter()
                    .find(|entry| entry.name == *signal)
                    .cloned()
                {
                    self.log.append(
                        EventKind::SignalConsumed(SignalConsumed { seq: queued.seq }),
                        self.clock.now_ms(),
                    )?;
                    self.log.commit()?;
                    if let Err(error) = schema::check_signal(wait, &queued.payload) {
                        let failure = RunError {
                            class: "invalid_signal".into(),
                            detail: error.detail,
                        };
                        self.fail_node(&event, attempt, failure.clone())?;
                        return Err(NodeError::Run(failure));
                    }
                    self.log.append(
                        EventKind::NodeSucceeded(NodeSucceeded {
                            node: event.clone(),
                            attempt,
                            output: Some(queued.payload.clone()),
                            blob: None,
                            preview: None,
                            cached: false,
                        }),
                        self.clock.now_ms(),
                    )?;
                    self.log.commit()?;
                    return Ok(NodeOutput {
                        value: queued.payload,
                        partial: false,
                    });
                }
                let (form, signal_schema) = schema::pause_schema(doc, &id, wait);
                let deadline = wait.timeout_secs.map(|secs| {
                    self.clock.now_ms().saturating_add(secs.saturating_mul(1_000))
                });
                self.pause(
                    PauseReason::Wait,
                    &event,
                    Some(wait_id),
                    form.clone(),
                    None,
                    deadline,
                    Some(signal.clone()),
                    signal_schema,
                )?;
                self.on_pause_hook(
                    &wait.on_pause,
                    &event,
                    attempt,
                    "signal",
                    form.as_ref(),
                    None,
                    frame,
                    nodes,
                );
            }
        }
        Err(NodeError::Paused)
    }


    /// `run.paused` 已 commit 后调用 on_pause：注入暂停上下文并叠加 `in`
    /// 求值结果；仅根 run；失败只记日志、不重试、不影响暂停。
    #[allow(clippy::too_many_arguments)]
    fn on_pause_hook(
        &mut self,
        on_pause: &Option<OnPause>,
        node: &str,
        attempt: u32,
        resume_action: &str,
        form: Option<&Value>,
        display: Option<&Value>,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
    ) {
        let Some(hook) = on_pause else { return };
        if !self.is_root {
            return;
        }
        let Some(binding) = self.resolved.get(&hook.uses).cloned() else {
            warn!("flow run {} on_pause {} 没有绑定，跳过", self.log.view().run_id, hook.uses);
            return;
        };
        let mut fields = match eval(&hook.input, frame, nodes, None, &self.eval_limits) {
            Ok(Value::Object(map)) => map,
            Ok(_) => {
                warn!("flow run {} on_pause.in 不是对象，跳过", self.log.view().run_id);
                return;
            }
            Err(error) => {
                warn!(
                    "flow run {} on_pause.in 求值失败：{}",
                    self.log.view().run_id, error.detail
                );
                return;
            }
        };
        let view = self.log.view();
        fields.insert("run_id".into(), json!(view.run_id));
        fields.insert("wait_id".into(), json!(view.wait_id.clone().unwrap_or_default()));
        fields.insert("node".into(), json!(node));
        fields.insert("attempt".into(), json!(attempt));
        fields.insert("resume_action".into(), json!(resume_action));
        fields.insert("form".into(), form.cloned().unwrap_or(Value::Null));
        fields.insert("display".into(), display.cloned().unwrap_or(Value::Null));
        let input = Value::Object(fields);
        let deadline_ms = Some(self.clock.now_ms().saturating_add(5_000));
        let mut context = CallContext {
            deadline_ms,
            sink: None,
        };
        if let Err(error) = self
            .router
            .call(&hook.uses, &binding, &input, &mut context)
        {
            warn!(
                "flow run {} on_pause {} 失败（不影响暂停）：{}",
                view.run_id, hook.uses, error.error.detail
            );
        }
    }
}

/// 暂停在 signal 等待上时消费信箱里的同名早到事件：节点结算为成功（payload
/// 不满足 wait 表单时失败）；调用方随后走正常恢复/推进。
pub(super) fn drain_paused_mailbox(
    log: &mut RunLog,
    doc: &FlowDoc,
    epoch_ms: u64,
) -> Result<bool, EngineError> {
    let view = log.view();
    let Some(signal) = view.signal.clone() else {
        return Ok(false);
    };
    let Some(node) = view.pause_node.clone() else {
        return Ok(false);
    };
    let Some(queued) = view
        .mailbox
        .iter()
        .find(|entry| entry.name == signal)
        .cloned()
    else {
        return Ok(false);
    };
    let wait = wait_node(doc, &node)?;
    let attempt = view_attempt(view, &node);
    log.append(
        EventKind::SignalConsumed(SignalConsumed { seq: queued.seq }),
        epoch_ms,
    )?;
    match schema::check_signal(wait, &queued.payload) {
        Ok(()) => {
            log.append(
                EventKind::NodeSucceeded(NodeSucceeded {
                    node,
                    attempt,
                    output: Some(queued.payload),
                    blob: None,
                    preview: None,
                    cached: false,
                }),
                epoch_ms,
            )?;
        }
        Err(error) => {
            log.append(
                EventKind::NodeFailed(NodeFailed {
                    node,
                    attempt,
                    error: RunError {
                        class: "invalid_signal".into(),
                        detail: error.detail,
                    },
                }),
                epoch_ms,
            )?;
        }
    }
    log.commit()?;
    Ok(true)
}

/// 按信号名把事件投递进 per-run 持久信箱：早到入队；正好暂停在同名 signal
/// 等待时立即消费并结算节点；`key` 在 run 生命周期内去重；满则明确拒绝。
pub fn signal_event<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
    name: &str,
    key: Option<&str>,
    payload: Option<Value>,
) -> Result<RunView, EngineError> {
    let view = log.view().clone();
    if let Some(key) = key {
        if view.signal_keys.contains(key) {
            return Ok(view);
        }
    }
    if view.status.is_terminal() {
        return Err(EngineError::Rejected(RunError {
            class: "not_running".into(),
            detail: format!("run {} 已经结束，不能再投递信号事件", view.run_id),
        }));
    }
    if view.mailbox.len() >= MAILBOX_CAPACITY {
        return Err(EngineError::Rejected(RunError {
            class: "mailbox_full".into(),
            detail: format!("run {} 的事件信箱已满（{MAILBOX_CAPACITY}）", view.run_id),
        }));
    }
    let payload = payload.unwrap_or(Value::Null);
    let active_wait = view.status == RunStatus::Paused
        && view.pause_reason == Some(PauseReason::Wait)
        && view.signal.as_deref() == Some(name)
        && view.child_run.is_none();
    if active_wait {
        if let Some(node) = view.pause_node.as_deref() {
            let wait = wait_node(doc, node)?;
            schema::check_signal(wait, &payload).map_err(EngineError::Rejected)?;
        }
    }
    log.append(
        EventKind::SignalQueued(SignalQueued {
            name: name.to_string(),
            key: key.map(str::to_string),
            payload: payload.clone(),
        }),
        env.clock.now_ms(),
    )?;
    log.commit()?;
    if active_wait {
        if let Some(wait_id) = view.wait_id.clone() {
            let current = log.view();
            if let Some(queued) = current.mailbox.last() {
                let seq = queued.seq;
                log.append(
                    EventKind::SignalConsumed(SignalConsumed { seq }),
                    env.clock.now_ms(),
                )?;
                log.commit()?;
            }
            return signal(log, doc, plan, router, env, &wait_id, Some(payload));
        }
    }
    Ok(log.view().clone())
}


/// wait：duration 到点自动结算；signal 等 `signal()`。
pub(super) fn wait_wake(
    log: &mut RunLog,
    doc: &FlowDoc,
    env: &mut Drive<'_>,
    epoch_ms: u64,
) -> Result<bool, EngineError> {
    let Some(deadline) = log.view().deadline_ms else {
        return Ok(false);
    };
    if env.clock.now_ms() < deadline {
        return Ok(false);
    }
    let node = log
        .view()
        .pause_node
        .clone()
        .ok_or_else(|| EngineError::Invalid("wait 暂停没有节点".into()))?;
    let wait = wait_node(doc, &node)?;
    match &wait.wait_for {
        WaitFor::Duration { duration_ms } => settle_wait(log, &node, *duration_ms, epoch_ms)?,
        WaitFor::Signal { signal } => {
            let attempt = view_attempt(log.view(), &node);
            log.append(
                EventKind::NodeFailed(NodeFailed {
                    node: node.clone(),
                    attempt,
                    error: RunError {
                        class: "timeout".into(),
                        detail: format!("wait 节点 {node} 在 signal {signal} 超时前没有等到事件"),
                    },
                }),
                epoch_ms,
            )?;
            log.commit()?;
        }
    }
    Ok(true)
}

fn settle_wait(
    log: &mut RunLog,
    node: &str,
    duration_ms: u64,
    epoch_ms: u64,
) -> Result<(), EngineError> {
    let attempt = view_attempt(log.view(), node);
    log.append(
        EventKind::NodeSucceeded(NodeSucceeded {
            node: node.to_string(),
            attempt,
            output: Some(json!({"waited_ms": duration_ms})),
            blob: None,
            preview: None,
            cached: false,
        }),
        epoch_ms,
    )?;
    log.commit()?;
    Ok(())
}

