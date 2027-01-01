//! 一条 run 的推进线程（P4，#726）。
//!
//! 引擎是同步的：`drive` 一路跑到下一次暂停或终态。把这条线程交给 run 本身，
//! 事件循环就不会被 provider 调用或重试退避挡住。线程只做两件事：推进
//! `RunLog`、等控制动作；它从不碰 `Supervisor`（那是事件循环的所有权）。

use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::flow::binding::{Bindings, ResolvedBinding};
use crate::flow::catalog::Catalog;
use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{self, CapabilityRouter, Drive, EngineError};
use crate::flow::event::{Event, EventKind, RecoveryAction};
use crate::flow::expr::Limits;
use crate::flow::feed::Hub;
use crate::flow::policy::{CallCache, Clock, SystemClock};
use crate::flow::provider::{CallContext, CallError, Retry};
use crate::flow::run::{NodeState, PauseReason, RunStatus, RunView};
use crate::flow::runlog::RunLog;
use crate::kernel::events::{HostEventBus, SERVICE_FLOW_RUN_CHANGED, SERVICE_FLOW_RUN_PROGRESS};
use crate::platform::host::wake::Wake;

use super::host::{CallMessage, CallRequest, HostRequest};

/// 控制动作：HTTP/CLI 经 daemon 投递到这里，由 run 线程执行。
pub(in crate::daemon) enum Command {
    Submit {
        wait_id: String,
        values: Value,
    },
    Approve {
        wait_id: String,
    },
    Signal {
        wait_id: String,
        payload: Option<Value>,
    },
    /// 按信号名投递到 per-run 事件信箱（早到入队；匹配当前等待时立即消费）。
    SignalEvent {
        name: String,
        key: Option<String>,
        payload: Option<Value>,
    },
    Recover {
        node: String,
        action: RecoveryAction,
        output: Option<Value>,
        note: Option<String>,
    },
    Cancel {
        reason: Option<String>,
    },
    /// 操作员暂停：令牌已经置位，这里只让 worker 走一遍 `drive` 的入口检查。
    Pause,
    /// 操作员继续：令牌已经清掉，重走 `drive` 写 `run.resumed` 并恢复派发。
    Continue,
    /// 操作员 compact（#800）：compact `paused(journal_limit)` 的 journal，
    /// 成功后写 `run.resumed` 并继续；其它状态由引擎拒绝，run 保持原样。
    Compact,
    /// daemon 正在关闭：只退出线程，run 保持已落盘的状态。
    Shutdown,
}

/// 起一条 run 需要的全部东西；`log` 已经在调用方建好并写过 `run.queued`。
pub(in crate::daemon) struct RunSpec {
    pub run_id: String,
    pub flow: String,
    pub doc: FlowDoc,
    pub plan: Plan,
    pub catalog: Catalog,
    pub log: RunLog,
    pub view: Arc<Mutex<RunView>>,
    pub hub: Arc<Hub>,
    pub cancel: engine::Cancel,
    /// 操作员暂停令牌；与 daemon 侧共享，worker 在派发边界检查。
    pub pause: engine::Pause,
    /// 表达式求值上限；来自 daemon 的 `flow_eval_*` 配置。
    pub eval: Limits,
    /// 递归深度的档位上限（`Caps::max_depth`）；引擎取声明值与它的较小者。
    pub recursion_max_depth: u32,
    pub requests: Sender<HostRequest>,
    pub wake: Arc<Wake>,
    pub commands: Receiver<Command>,
    pub done: Sender<()>,
    pub events: Option<Arc<HostEventBus>>,
}

pub(in crate::daemon) fn spawn(spec: RunSpec) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name(format!("flow-{}", spec.run_id))
        .spawn(move || run(spec))
}

enum Wait {
    Command(Command),
    Deadline,
    Closed,
}

fn run(mut spec: RunSpec) {
    let run_id = spec.run_id.clone();
    let shared = spec.view.clone();
    let hub = spec.hub.clone();
    let events = spec.events.clone();
    let flow_id = spec.flow.clone();
    let last_progress = Arc::new(Mutex::new(None::<RunProgressKey>));
    let progress_seen = Arc::clone(&last_progress);
    spec.log.watch(move |event: &Event| {
        let mut progress = None;
        if let Ok(mut view) = shared.lock() {
            let _ = crate::flow::run::apply(&mut view, event);
            let key = progress_key(&view);
            let mut seen = progress_seen
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if seen.as_ref() != Some(&key) {
                *seen = Some(key);
                progress = Some(run_progress_payload(&run_id, &flow_id, &view));
            }
        }
        hub.publish(&run_id, event);
        publish_run_changed(&events, &run_id, &flow_id, event);
        if let (Some(payload), Some(events)) = (progress, events.as_ref()) {
            let _ = events.publish(SERVICE_FLOW_RUN_PROGRESS, payload);
        }
    });

    let mut log = spec.log;
    let mut clock = SystemClock;
    let mut cache = CallCache::new();
    let mut bridge = Bridge {
        requests: spec.requests.clone(),
        wake: spec.wake.clone(),
        flow: spec.flow.clone(),
        run: spec.run_id.clone(),
        cancel: spec.cancel.clone(),
    };
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&spec.catalog);
    env.cancel = Some(spec.cancel.clone());
    env.pause = Some(spec.pause.clone());
    env.eval = spec.eval;
    env.recursion_max_depth = spec.recursion_max_depth;

    let mut view = match engine::drive(&mut log, &spec.doc, &spec.plan, &mut bridge, &mut env) {
        Ok(view) => Some(view),
        Err(error) => {
            if spec.cancel.is_cancelled() {
                // 取消优先：等待宿主回包时被取消令牌打断，run 直接落 cancelled，
                // 不把这次中断记成一个业务失败。
                match engine::cancel(
                    &mut log,
                    Some("run 已取消".to_string()),
                    SystemClock.now_ms(),
                ) {
                    Ok(view) => Some(view),
                    Err(error) => {
                        fail(&mut log, error, SystemClock.now_ms());
                        None
                    }
                }
            } else {
                fail(&mut log, error, SystemClock.now_ms());
                None
            }
        }
    };
    while let Some(current) = view {
        if current.status.is_terminal() {
            break;
        }
        if current.status == RunStatus::Parked {
            if !spec.cancel.is_cancelled() {
                break;
            }
            view = match engine::cancel(
                &mut log,
                Some("run 已取消".to_string()),
                SystemClock.now_ms(),
            ) {
                Ok(view) => Some(view),
                Err(error) => {
                    fail(&mut log, error, SystemClock.now_ms());
                    None
                }
            };
            continue;
        }
        let next = match wait(&spec.commands, current.deadline_ms) {
            Wait::Closed | Wait::Command(Command::Shutdown) => None,
            Wait::Deadline => Some(engine::drive(
                &mut log,
                &spec.doc,
                &spec.plan,
                &mut bridge,
                &mut env,
            )),
            Wait::Command(Command::Cancel { reason }) => {
                Some(engine::cancel(&mut log, reason, SystemClock.now_ms()))
            }
            // 暂停/继续都不另写一套推进逻辑：令牌已经由 daemon 侧置位或清掉，
            // 这里重走同一个 `drive`，入口检查与 `paused(manual)` 分支决定停或走。
            Wait::Command(Command::Pause) | Wait::Command(Command::Continue) => Some(
                engine::drive(&mut log, &spec.doc, &spec.plan, &mut bridge, &mut env),
            ),
            Wait::Command(Command::Compact) => Some(engine::compact_journal(
                &mut log,
                &spec.doc,
                &spec.plan,
                &mut bridge,
                &mut env,
            )),
            Wait::Command(Command::Submit { wait_id, values }) => Some(engine::submit(
                &mut log,
                &spec.doc,
                &spec.plan,
                &mut bridge,
                &mut env,
                &wait_id,
                values,
            )),
            Wait::Command(Command::Approve { wait_id }) => Some(engine::approve(
                &mut log,
                &spec.doc,
                &spec.plan,
                &mut bridge,
                &mut env,
                &wait_id,
            )),
            Wait::Command(Command::Signal { wait_id, payload }) => Some(engine::signal(
                &mut log,
                &spec.doc,
                &spec.plan,
                &mut bridge,
                &mut env,
                &wait_id,
                payload,
            )),
            Wait::Command(Command::SignalEvent { name, key, payload }) => {
                Some(engine::signal_event(
                    &mut log,
                    &spec.doc,
                    &spec.plan,
                    &mut bridge,
                    &mut env,
                    &name,
                    key.as_deref(),
                    payload,
                ))
            }
            Wait::Command(Command::Recover {
                node,
                action,
                output,
                note,
            }) => Some(engine::recover(
                &mut log,
                &spec.doc,
                &spec.plan,
                &mut bridge,
                &mut env,
                &node,
                action,
                output,
                note,
            )),
        };
        view = match next {
            None => None,
            Some(Ok(view)) => Some(view),
            Some(Err(error)) => match rejected(&error) {
                // 控制动作被引擎拒绝（wait_id 过期、状态不对）：run 没有变化，
                // 继续等下一次动作；这是客户端错误，不是 run 失败。
                true => Some(current),
                false => {
                    fail(&mut log, error, SystemClock.now_ms());
                    None
                }
            },
        };
    }
    if log.view().status == RunStatus::Parked && spec.cancel.is_cancelled() {
        let _ = engine::cancel(
            &mut log,
            Some("run 已取消".to_string()),
            SystemClock.now_ms(),
        );
    }
    if log.view().status.is_terminal() {
        let _ = log.snapshot(SystemClock.now_ms());
        let _ = log.commit();
    }
    spec.hub.close(&spec.run_id);
    let _ = spec.done.send(());
    spec.wake.notify();
}

/// 步骤条可见投影：run 状态/暂停字段和所有节点状态；签名不变不重复发进度事件。
#[derive(Clone, Debug, PartialEq, Eq)]
struct RunProgressKey {
    status: RunStatus,
    pause_reason: Option<PauseReason>,
    pause_node: Option<String>,
    wait_id: Option<String>,
    nodes: Vec<(String, NodeState)>,
}

fn progress_key(view: &RunView) -> RunProgressKey {
    RunProgressKey {
        status: view.status,
        pause_reason: view.pause_reason,
        pause_node: view.pause_node.clone(),
        wait_id: view.wait_id.clone(),
        nodes: view
            .nodes
            .iter()
            .map(|(id, node)| (id.clone(), node.state))
            .collect(),
    }
}

fn run_progress_payload(run_id: &str, flow: &str, view: &RunView) -> Value {
    let mut payload = json!({
        "run_id": run_id,
        "flow": flow,
        "status": view.status,
    });
    if let Some(pause_reason) = view.pause_reason {
        payload["pause_reason"] = json!(pause_reason);
    }
    if let Some(pause_node) = &view.pause_node {
        payload["pause_node"] = json!(pause_node);
    }
    if let Some(wait_id) = &view.wait_id {
        payload["wait_id"] = json!(wait_id);
    }
    payload
}

/// 把 flow run 的终态/中断暂停转成宿主事件；事件只是失效提示，不携带 input/输出。
pub(super) fn publish_run_changed(
    events: &Option<Arc<HostEventBus>>,
    run_id: &str,
    flow: &str,
    event: &Event,
) {
    let Some(events) = events else {
        return;
    };
    if let Some(payload) = run_changed_payload(run_id, flow, event) {
        let _ = events.publish(SERVICE_FLOW_RUN_CHANGED, payload);
    }
}

fn truncate_reason(value: &str, max_chars: usize) -> String {
    if value.chars().count() <= max_chars {
        return value.to_string();
    }
    let mut text: String = value.chars().take(max_chars).collect();
    text.push('…');
    text
}

fn run_changed_payload(run_id: &str, flow: &str, event: &Event) -> Option<Value> {
    let (status, pause_reason, reason) = match &event.kind {
        EventKind::RunSucceeded(_) => ("succeeded", None, None),
        EventKind::RunFailed(failed) => (
            "failed",
            None,
            Some(truncate_reason(&failed.error.detail, 1024)),
        ),
        EventKind::RunCancelled(cancelled) => (
            "cancelled",
            None,
            cancelled
                .reason
                .as_deref()
                .map(|reason| truncate_reason(reason, 1024)),
        ),
        EventKind::RunPaused(paused) if paused.reason == PauseReason::Interrupted => {
            ("paused", Some("interrupted"), None)
        }
        _ => return None,
    };
    let mut payload = json!({
        "run_id": run_id,
        "flow": flow,
        "status": status,
    });
    if let Some(pause_reason) = pause_reason {
        payload["pause_reason"] = json!(pause_reason);
    }
    if let Some(reason) = reason {
        payload["reason"] = json!(reason);
    }
    Some(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(value: serde_json::Value) -> Event {
        serde_json::from_value(value).expect("event json")
    }

    #[test]
    fn run_changed_payload_covers_terminal_and_interrupted_events() {
        let base = |kind: serde_json::Value| {
            let mut value = json!({
                "v": crate::flow::event::SCHEMA,
                "seq": 1,
                "at": "2026-12-27T00:00:00Z",
                "run_id": "run-1",
            });
            value["type"] = kind["type"].clone();
            value["payload"] = kind["payload"].clone();
            event(value)
        };
        assert_eq!(
            run_changed_payload(
                "run-1",
                "flow-1",
                &base(json!({"type": "run.cancelled", "payload": {"reason": "stop"}})),
            ),
            Some(json!({
                "run_id": "run-1",
                "flow": "flow-1",
                "status": "cancelled",
                "reason": "stop",
            }))
        );
        assert_eq!(
            run_changed_payload(
                "run-1",
                "flow-1",
                &base(json!({"type": "run.succeeded", "payload": {}})),
            ),
            Some(json!({
                "run_id": "run-1",
                "flow": "flow-1",
                "status": "succeeded",
            }))
        );
        assert_eq!(
            run_changed_payload(
                "run-1",
                "flow-1",
                &base(
                    json!({"type": "run.failed", "payload": {"error": {"class": "x", "detail": "boom"}}})
                ),
            ),
            Some(json!({
                "run_id": "run-1",
                "flow": "flow-1",
                "status": "failed",
                "reason": "boom",
            }))
        );
        assert_eq!(
            run_changed_payload(
                "run-1",
                "flow-1",
                &base(json!({"type": "run.paused", "payload": {"reason": "interrupted"}})),
            ),
            Some(json!({
                "run_id": "run-1",
                "flow": "flow-1",
                "status": "paused",
                "pause_reason": "interrupted",
            }))
        );
        assert_eq!(
            run_changed_payload(
                "run-1",
                "flow-1",
                &base(json!({"type": "run.paused", "payload": {"reason": "gate"}})),
            ),
            None
        );
        let long_reason = "x".repeat(2000);
        let payload = run_changed_payload(
            "run-1",
            "flow-1",
            &base(json!({"type": "run.cancelled", "payload": {"reason": long_reason}})),
        )
        .expect("payload");
        assert!(payload["reason"].as_str().unwrap().chars().count() <= 1025);
        let wide_reason = "界".repeat(2000);
        let payload = run_changed_payload(
            "run-1",
            "flow-1",
            &base(json!({"type": "run.cancelled", "payload": {"reason": wide_reason}})),
        )
        .expect("payload");
        assert!(payload["reason"].as_str().unwrap().chars().count() <= 1025);
    }

    fn view(value: serde_json::Value) -> RunView {
        serde_json::from_value(value).expect("run view json")
    }

    #[test]
    fn progress_key_tracks_status_pause_and_node_states() {
        let running = view(json!({
            "run_id": "run-1",
            "flow": "flow-1",
            "version": "1",
            "status": "running",
            "last_seq": 0,
            "nodes": {}
        }));
        let paused = view(json!({
            "run_id": "run-1",
            "flow": "flow-1",
            "version": "1",
            "status": "paused",
            "pause_reason": "gate",
            "pause_node": "gate1",
            "wait_id": "gate1#1",
            "last_seq": 1,
            "nodes": {}
        }));
        let node_started = view(json!({
            "run_id": "run-1",
            "flow": "flow-1",
            "version": "1",
            "status": "running",
            "last_seq": 2,
            "nodes": {"req_open": {"state": "started", "attempts": 1}}
        }));
        let output_a = view(json!({
            "run_id": "run-1",
            "flow": "flow-1",
            "version": "1",
            "status": "running",
            "last_seq": 3,
            "nodes": {"req_open": {"state": "succeeded", "attempts": 1, "output": {"value": 1}}}
        }));
        let output_b = view(json!({
            "run_id": "run-1",
            "flow": "flow-1",
            "version": "1",
            "status": "running",
            "last_seq": 4,
            "nodes": {"req_open": {"state": "succeeded", "attempts": 1, "output": {"value": 2}}}
        }));
        assert_eq!(
            progress_key(&output_a),
            progress_key(&output_b),
            "只改输出/seq 不应触发进度事件"
        );
        assert_ne!(progress_key(&running), progress_key(&paused));
        assert_ne!(progress_key(&running), progress_key(&node_started));
        assert_eq!(progress_key(&running), progress_key(&running.clone()));
        assert_eq!(
            run_progress_payload("run-1", "flow-1", &paused),
            json!({
                "run_id": "run-1",
                "flow": "flow-1",
                "status": "paused",
                "pause_reason": "gate",
                "pause_node": "gate1",
                "wait_id": "gate1#1",
            })
        );
        assert_eq!(
            run_progress_payload("run-1", "flow-1", &running),
            json!({
                "run_id": "run-1",
                "flow": "flow-1",
                "status": "running",
            })
        );
    }
}

/// 等控制动作或到点。`deadline` 是 run 内的绝对毫秒。
fn wait(commands: &Receiver<Command>, deadline: Option<u64>) -> Wait {
    let remain = deadline
        .map(|deadline| Duration::from_millis(deadline.saturating_sub(SystemClock.now_ms())));
    match remain {
        Some(remain) => match commands.recv_timeout(remain) {
            Ok(command) => Wait::Command(command),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Wait::Deadline,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Wait::Closed,
        },
        None => match commands.recv() {
            Ok(command) => Wait::Command(command),
            Err(_) => Wait::Closed,
        },
    }
}

/// 引擎拒绝的是「这个控制动作现在不合法」，run 本身没坏。
fn rejected(error: &EngineError) -> bool {
    matches!(error, EngineError::Rejected(_))
}

/// 把引擎错误落成 run 的终态；journal 本身坏了就没法再写。
fn fail(log: &mut RunLog, error: EngineError, epoch_ms: u64) {
    let failure = match error {
        EngineError::Cancelled => {
            let _ = engine::cancel(log, Some("cancel 令牌生效".to_string()), epoch_ms);
            let _ = log.commit();
            return;
        }
        EngineError::Rejected(error) => error,
        EngineError::Invalid(detail) => crate::flow::run::RunError {
            class: "invalid".to_string(),
            detail,
        },
        EngineError::Unsupported(detail) => crate::flow::run::RunError {
            class: "unsupported".to_string(),
            detail,
        },
        EngineError::Corrupt(detail) => crate::flow::run::RunError {
            class: "journal_corrupt".to_string(),
            detail,
        },
        EngineError::Log(error) => {
            crate::platform::log::record(
                crate::platform::log::Level::Warn,
                &format!("flow run {}: journal 不可写：{error}", log.view().run_id),
            );
            return;
        }
    };
    let _ = log.append(
        crate::flow::event::EventKind::RunFailed(crate::flow::event::RunFailed { error: failure }),
        epoch_ms,
    );
    let _ = log.commit();
    // 终态之后按输出保留策略收口；写不进 prune 事件时 blob 原样留着。
    let _ = engine::prune_terminal(log, epoch_ms);
}

/// worker 侧 router：把 resolve / call 送回 daemon 事件循环。
struct Bridge {
    requests: Sender<HostRequest>,
    wake: Arc<Wake>,
    flow: String,
    run: String,
    /// 与 daemon 共享的取消令牌。等待宿主回包时也要看它：否则事件循环
    /// 正忙（例如正在等这条 run 退出）时，worker 会一直等一个已经没人
    /// 派发的回包，取消与清空就卡成死锁。
    cancel: engine::Cancel,
}

impl Bridge {
    fn send(&self, request: HostRequest) -> Result<(), CallError> {
        self.requests.send(request).map_err(|_| {
            CallError::never(
                "host_unavailable",
                format!("run {} 的宿主桥已经关闭", self.run),
            )
        })?;
        self.wake.notify();
        Ok(())
    }
}

/// resolve 是 run 起点的一次读：宿主几分钟不答说明进程已经不对了。
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(30);
/// 等宿主回包时的轮询粒度：期间检查一次取消令牌，取消不用等 provider 返回。
const WAIT_SLICE: Duration = Duration::from_millis(20);

impl Bridge {
    fn cancelled(&self) -> CallError {
        CallError::never(
            "cancelled",
            format!("run {} 已取消，停止等待宿主回包", self.run),
        )
    }
}

impl CapabilityRouter for Bridge {
    fn resolve(
        &mut self,
        uses: &str,
        bindings: &Bindings,
    ) -> Result<ResolvedBinding, crate::flow::run::RunError> {
        let (reply, received) = std::sync::mpsc::channel();
        self.send(HostRequest::Resolve {
            uses: uses.to_string(),
            bindings: bindings.clone(),
            reply,
        })
        .map_err(|error| error.error)?;
        let deadline = Instant::now() + RESOLVE_TIMEOUT;
        loop {
            if self.cancel.is_cancelled() {
                return Err(crate::flow::run::RunError {
                    class: "cancelled".to_string(),
                    detail: format!("run {} 已取消，停止等待绑定解析", self.run),
                });
            }
            let remain = deadline.saturating_duration_since(Instant::now());
            if remain.is_zero() {
                return Err(crate::flow::run::RunError {
                    class: "host_unavailable".to_string(),
                    detail: format!("run {} 的绑定解析没有回答", self.run),
                });
            }
            match received.recv_timeout(remain.min(WAIT_SLICE)) {
                Ok(result) => return result,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(crate::flow::run::RunError {
                        class: "host_unavailable".to_string(),
                        detail: format!("run {} 的绑定解析没有回答", self.run),
                    })
                }
            }
        }
    }

    fn call(
        &mut self,
        uses: &str,
        binding: &ResolvedBinding,
        input: &Value,
        ctx: &mut CallContext<'_>,
    ) -> Result<Value, CallError> {
        let (reply, received) = std::sync::mpsc::channel();
        self.send(HostRequest::Call(CallRequest {
            flow: self.flow.clone(),
            run: self.run.clone(),
            uses: uses.to_string(),
            binding: binding.clone(),
            input: input.clone(),
            deadline_ms: ctx.deadline_ms,
            reply,
        }))?;
        loop {
            if self.cancel.is_cancelled() {
                return Err(self.cancelled());
            }
            let wait = match ctx.deadline_ms {
                Some(deadline) => {
                    Duration::from_millis(deadline.saturating_sub(SystemClock.now_ms()))
                        .max(Duration::from_millis(1))
                        .min(WAIT_SLICE)
                }
                None => WAIT_SLICE,
            };
            let message = match received.recv_timeout(wait) {
                Ok(message) => message,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    if ctx
                        .deadline_ms
                        .is_some_and(|deadline| SystemClock.now_ms() >= deadline)
                    {
                        let deadline = ctx.deadline_ms.unwrap_or_default();
                        return Err(CallError::transient(
                            "timeout",
                            format!("provider 超过节点 deadline（{deadline}ms）没有返回"),
                        ));
                    }
                    continue;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(CallError::never(
                        "host_unavailable",
                        format!("run {} 的宿主调用通道断了", self.run),
                    ))
                }
            };
            match message {
                CallMessage::Stream(chunk) => {
                    if let Some(sink) = ctx.sink.as_mut() {
                        if let Err(error) = sink(chunk) {
                            return Err(CallError {
                                error,
                                retry: Retry::Never,
                            });
                        }
                    }
                }
                CallMessage::Done(result) => return result,
            }
        }
    }
}
