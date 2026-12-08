//! P1-B/P1-C 的执行循环：图调度、绑定解析、调用策略与区域/子流。
//!
//! run 起点：
//! - `queued`：把调用方的 bindings 解析成 provider 声明，先写 `run.bound`，
//!   再写 `run.started`；绑定缺失、provider 契约不满足或策略不安全时，在写任何
//!   事件之前拒绝，run 留在 `queued`。
//! - `paused(interrupted)`：只使用 `run.bound` 里持久化的结果，不重新解析；
//!   in-flight 节点只有只读或幂等写才会自动重派发。非幂等写停在 `paused`，
//!   等人工 retry/fail 裁决。
//!
//! 调度（P1-B）：入边源全部 settle 后，逐边算 `on_match && when_match`，再按
//! join 汇总；失败边只决定谁接着跑，run 终态由节点的 `on_error` 决定（`fail`
//! → failed，`continue` → succeeded + `partial`）。region 的 body 是完整图，
//! `map`/`loop` 每轮都会再次执行 body 节点，`node.started` 的 attempt 递增。
//!
//! 每个 attempt 先写 `node.started`（intent），失败且允许重试时写
//! `node.attempt_failed`；最终失败写 `node.failed`，run 终态由调度器在整张图
//! 跑完后统一写。
//!
//! `timeout` 是协作式的：`deadline_ms` 交给 provider 在调用内部中止；引擎在
//! 返回后再检查一次，已过点就按 timeout 失败处理。同步调用没有抢占，provider
//! 仍应自己早停，否则它只是在返回后被判超时。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::{json, Map, Value};

use super::binding::{self, Bindings, ResolvedBinding};
use super::compile::{compile, Plan};
use super::doc::{
    Edge, EdgeOn, Effect, FlowDoc, Graph, HumanNode, Join, Node, OnError, OnTimeout, RecursionDecl,
    RecursionMode, RecursionNode, RegionMode, RegionNode, SubflowNode, TaskNode, WaitFor, WaitNode,
};
use super::event::{
    EventKind, NodeAttemptFailed, NodeFailed, NodeRecovered, NodeSkipped, NodeStarted,
    NodeSucceeded, RecoveryAction, RunBound, RunCancelled, RunFailed, RunPaused, RunQueued,
    RunSucceeded,
};
use super::expr::{self, EvalErrorKind, Expr, Limits, Scope};
use super::form;
use super::journal::{Boundary, Error as JournalError, JournalStore};
use super::policy::{self, CallCache, Clock, CompiledPolicy};
use super::provider::{CallContext, CallError, Retry};
use super::run::{ChildRef, NodeState, PauseReason, RunError, RunStatus, RunView};
use super::runlog::{LogError, RunLog};
use super::stream::StreamSink;

mod error;
mod scope;

use scope::human_output;

/// 能力调用 seam：run 起点解析一次，之后按解析结果派发。
pub trait CapabilityRouter {
    /// `uses` → provider 声明；缺失/未注册/契约不满足都返回明确错误。
    fn resolve(&mut self, uses: &str, bindings: &Bindings) -> Result<ResolvedBinding, RunError>;
    /// 一次派发。`uses` 是这次调用的需求（绑定只记 provider，不记需求），
    /// `deadline_ms` 是 run 内的绝对时间，provider 负责在内部中止。
    fn call(
        &mut self,
        uses: &str,
        binding: &ResolvedBinding,
        input: &Value,
        ctx: &mut CallContext<'_>,
    ) -> Result<Value, CallError>;
}

/// subflow 的 flow 来源；loader 与引擎共用（P4 接控制面时实现）。
pub use super::catalog::FlowCatalog;

/// 引擎的基础设施错误（类型定义见 `engine/error.rs`）。
pub use error::EngineError;

/// 节点执行失败的两类：可写进 journal 的业务失败，与必须中止的基础设施错误。
enum NodeError {
    Run(RunError),
    Fatal(EngineError),
    /// human / wait / gate 让整条 run 停进了 `paused`；向上展开，不结算节点。
    Paused,
    /// 子 run 停进了 paused；父 subflow 节点要把暂停信息写进父 run。
    ChildPaused(Box<ChildPause>),
}

/// 子 run 的一次暂停；父 run 的 `run.paused` 由它派生。
#[derive(Clone)]
struct ChildPause {
    child_run: String,
    child_wait_id: Option<String>,
    reason: PauseReason,
    form: Option<Value>,
    deadline_ms: Option<u64>,
    signal: Option<String>,
}

impl From<RunError> for NodeError {
    fn from(error: RunError) -> NodeError {
        NodeError::Run(error)
    }
}

impl From<EngineError> for NodeError {
    fn from(error: EngineError) -> NodeError {
        NodeError::Fatal(error)
    }
}

impl From<LogError> for NodeError {
    fn from(error: LogError) -> NodeError {
        NodeError::Fatal(EngineError::Log(error))
    }
}

/// blob 读回失败与写 journal 失败同级：节点不能带着一个读不回来的投影继续跑。
impl From<JournalError> for NodeError {
    fn from(error: JournalError) -> NodeError {
        NodeError::Fatal(EngineError::Corrupt(error.to_string()))
    }
}

/// 一个可执行节点的预计算结果。
enum NodePlan {
    /// 只求值的节点，不派发。
    Value,
    Task {
        binding: ResolvedBinding,
        policy: CompiledPolicy,
    },
    Human,
    Wait,
}

type Prepared = BTreeMap<String, NodePlan>;

/// 用系统时钟和一次性的 run 内缓存推进一条 run（测试入口）。
#[cfg(test)]
pub fn run<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    epoch_ms: u64,
) -> Result<RunView, EngineError> {
    let mut clock = policy::SystemClock;
    let mut cache = CallCache::new();
    run_with(log, doc, plan, router, &mut clock, &mut cache, epoch_ms)
}

/// 显式注入时钟与缓存（测试入口）。
#[cfg(test)]
pub fn run_with<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    clock: &mut dyn Clock,
    cache: &mut CallCache,
    epoch_ms: u64,
) -> Result<RunView, EngineError> {
    let mut env = Drive::new(clock, cache, epoch_ms);
    drive(log, doc, plan, router, &mut env)
}

/// 带 subflow catalog 的入口（测试入口）；`catalog` 为 `None` 时带 subflow
/// 的文档在 run 起点就被拒绝。
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub fn run_with_catalog<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    clock: &mut dyn Clock,
    cache: &mut CallCache,
    catalog: Option<&dyn FlowCatalog>,
    epoch_ms: u64,
) -> Result<RunView, EngineError> {
    let mut env = Drive::new(clock, cache, epoch_ms);
    env.catalog = catalog;
    drive(log, doc, plan, router, &mut env)
}

/// 协作式取消令牌：一个 run 一个，跨线程置位，引擎在派发边界检查。
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Cancel {
        Cancel::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// 协作式操作员暂停令牌：一个 run 一个，跨线程置位，引擎在派发边界检查。
///
/// 暂停只停**新派发**：已经发出的调用继续收尾，下一个派发边界由引擎写
/// `run.paused(manual)` 并把控制权交回 `drive`。和 `Cancel` 不同，暂停必须
/// 可逆：`resume` 清掉请求后，`drive` 写 `run.resumed` 并从暂停处继续，
/// 不重跑已完成节点。
#[derive(Clone, Default)]
pub struct Pause(Arc<AtomicBool>);

impl Pause {
    pub fn new() -> Pause {
        Pause::default()
    }

    /// 请求暂停；已派发的调用照常收尾。
    pub fn pause(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// 继续：清掉请求；`drive` 下一次进入时写 `run.resumed` 并恢复派发。
    pub fn resume(&self) {
        self.0.store(false, Ordering::SeqCst);
    }

    pub fn is_paused(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// 驱动一次 run 的环境。P4 的事件循环为每条 run 构造一份。
pub struct Drive<'a> {
    pub clock: &'a mut dyn Clock,
    pub cache: &'a mut CallCache,
    pub catalog: Option<&'a dyn FlowCatalog>,
    pub cancel: Option<Cancel>,
    /// 操作员暂停令牌；派发边界检查。子 run 共享父 run 的令牌。
    pub pause: Option<Pause>,
    /// 表达式求值上限；worker 从 `flow_eval_*` 配置填进来，子 run/子流继承。
    pub eval: Limits,
    pub epoch_ms: u64,
    /// 子 run 的协作式 deadline；root run 是 `None`。
    deadline_ms: Option<u64>,
    /// 跨 flow 递归组上下文；只有父 subflow 在组内时才设置。
    recursion: Option<RecursionCtx>,
}

impl<'a> Drive<'a> {
    pub fn new(clock: &'a mut dyn Clock, cache: &'a mut CallCache, epoch_ms: u64) -> Drive<'a> {
        Drive {
            clock,
            cache,
            catalog: None,
            cancel: None,
            pause: None,
            eval: Limits::default(),
            epoch_ms,
            deadline_ms: None,
            recursion: None,
        }
    }

    /// 子 run 的驱动环境：共享时钟/缓存/catalog/取消与暂停令牌，不带父组
    /// 递归帧。暂停令牌共享是刻意的：父 run 暂停后，子 run 也在下一个派发
    /// 边界停下；父 run 继续时同一个令牌被清掉，子 run 随之恢复。
    fn child(&mut self) -> Drive<'_> {
        Drive {
            clock: self.clock,
            cache: self.cache,
            catalog: self.catalog,
            cancel: self.cancel.clone(),
            pause: self.pause.clone(),
            eval: self.eval,
            epoch_ms: self.epoch_ms,
            deadline_ms: None,
            recursion: None,
        }
    }
}

/// 操作员暂停的 `run.paused`：暂停发生在派发边界，没有具体节点。
///
/// 事件只写一次：`run.paused` 只能从 `running` 转移过来，所以不在运行态时
/// 直接返回；重复进入 `drive` 不会重复记暂停（写两次是状态机错误）。
fn append_manual_pause(log: &mut RunLog, epoch_ms: u64) -> Result<(), LogError> {
    if log.view().status != RunStatus::Running {
        return Ok(());
    }
    log.append(
        EventKind::RunPaused(RunPaused {
            reason: PauseReason::Manual,
            node: None,
            wait_id: None,
            form: None,
            deadline_ms: None,
            signal: None,
            child_run: None,
            child_wait_id: None,
        }),
        epoch_ms,
    )?;
    log.commit()?;
    Ok(())
}

/// 把 run 推进到下一次暂停或终态。
///
/// `queued` 解析绑定并开跑；`paused` 处理到点/超时/已结算的暂停；
/// `running` 按 in-flight 契约做崩溃分流；终态原样返回。
pub fn drive<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
) -> Result<RunView, EngineError> {
    if log.view().is_terminal() {
        return Ok(log.view().clone());
    }
    // 操作员暂停：run 还在 `running` 就先把整条 run 停进 `paused(manual)`，
    // 不做任何新的解析或派发。已经派发的调用已经在上一次 `drive` 里收尾。
    if log.view().status == RunStatus::Running && env.pause.as_ref().is_some_and(Pause::is_paused) {
        append_manual_pause(log, env.epoch_ms).map_err(EngineError::Log)?;
        return Ok(log.view().clone());
    }

    let resolved = resolved_bindings(log, doc, router)?;
    let prepared = prepare(doc, &resolved, env.catalog)?;
    if log.view().status == RunStatus::Paused && log.view().child_run.is_some() {
        if !advance_child(log, doc, router, env)? {
            return Ok(log.view().clone());
        }
        return execute(log, doc, plan, router, env, resolved, prepared);
    }
    if !enter_running(log, doc, &prepared, &resolved, env)? {
        return Ok(log.view().clone());
    }
    execute(log, doc, plan, router, env, resolved, prepared)
}

/// 把 `queued` / `paused` / `running` 收口到 `running`；返回 `false` 表示
/// 本次没有可执行进展（仍在暂停或已取消）。
fn enter_running(
    log: &mut RunLog,
    doc: &FlowDoc,
    prepared: &Prepared,
    resolved: &BTreeMap<String, ResolvedBinding>,
    env: &mut Drive<'_>,
) -> Result<bool, EngineError> {
    let epoch_ms = env.epoch_ms;
    match log.view().status {
        RunStatus::Queued => {
            if log.view().bindings.is_none() {
                log.append(
                    EventKind::RunBound(RunBound {
                        bindings: resolved.clone(),
                    }),
                    epoch_ms,
                )?;
            }
            log.append(EventKind::RunStarted, epoch_ms)?;
            log.commit()?;
            Ok(true)
        }
        RunStatus::Running => {
            if in_flight(log.view()).is_empty() {
                // 进程可能死在两次派发之间：没有未知副作用，直接继续。
                return Ok(true);
            }
            let unsafe_node = first_unsafe_in_flight(log.view(), doc, prepared);
            log.append(
                EventKind::RunPaused(RunPaused {
                    reason: PauseReason::Interrupted,
                    node: unsafe_node.clone(),
                    wait_id: None,
                    form: None,
                    deadline_ms: None,
                    signal: None,
                    child_run: None,
                    child_wait_id: None,
                }),
                epoch_ms,
            )?;
            if unsafe_node.is_some() {
                log.commit()?;
                return Ok(false);
            }
            // in-flight 全是只读/幂等写/human/wait：记一次中断后自动重派发。
            log.append(EventKind::RunResumed, epoch_ms)?;
            log.commit()?;
            Ok(true)
        }
        RunStatus::Paused => {
            if paused_node_is_settled(log.view()) {
                log.append(EventKind::RunResumed, epoch_ms)?;
                log.commit()?;
                return Ok(true);
            }
            match log.view().pause_reason {
                Some(PauseReason::Interrupted) => {
                    if unsafe_in_flight(log.view(), doc, prepared) {
                        return Ok(false);
                    }
                    log.append(EventKind::RunResumed, epoch_ms)?;
                    log.commit()?;
                    Ok(true)
                }
                Some(PauseReason::Gate) => Ok(false),
                // 操作员暂停：令牌还在就保持暂停；`flow.runs.continue` 清掉
                // 令牌后写 `run.resumed`，从暂停处继续派发，不重跑已完成节点。
                Some(PauseReason::Manual) => {
                    if env.pause.as_ref().is_some_and(Pause::is_paused) {
                        return Ok(false);
                    }
                    log.append(EventKind::RunResumed, epoch_ms)?;
                    log.commit()?;
                    Ok(true)
                }
                Some(PauseReason::WaitInput) => {
                    let progressed = human_timeout(log, doc, env, epoch_ms)?;
                    if progressed && log.view().status == RunStatus::Paused {
                        log.append(EventKind::RunResumed, epoch_ms)?;
                        log.commit()?;
                    }
                    Ok(progressed)
                }
                Some(PauseReason::Wait) => {
                    let progressed = wait_wake(log, doc, env, epoch_ms)?;
                    if progressed && log.view().status == RunStatus::Paused {
                        log.append(EventKind::RunResumed, epoch_ms)?;
                        log.commit()?;
                    }
                    Ok(progressed)
                }
                None => Err(EngineError::Invalid(
                    "run 在 paused 状态却没有 pause_reason".into(),
                )),
            }
        }
        RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => Ok(false),
    }
}

/// human 超时：`fail` 结算节点，`cancel` 直接把 run 落终态。
fn human_timeout(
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
        .ok_or_else(|| EngineError::Invalid("wait_input 暂停没有节点".into()))?;
    let human = human_node(doc, &node)?;
    let attempt = view_attempt(log.view(), &node);
    match human.on_timeout {
        OnTimeout::Fail => {
            // 先结算节点，再由 `enter_running` 补 `run.resumed`；进程死在两者
            // 之间时，下一次 drive 看到「暂停节点已结算」也会继续。
            log.append(
                EventKind::NodeFailed(NodeFailed {
                    node: node.clone(),
                    attempt,
                    error: RunError {
                        class: "timeout".into(),
                        detail: format!("人工节点 {node} 在 {deadline} 前没有提交"),
                    },
                }),
                epoch_ms,
            )?;
            log.commit()?;
            Ok(true)
        }
        OnTimeout::Cancel => {
            log.append(
                EventKind::RunCancelled(RunCancelled {
                    reason: Some("human timeout".into()),
                }),
                epoch_ms,
            )?;
            log.commit()?;
            Ok(false)
        }
    }
}

/// wait：duration 到点自动结算；signal 等 `signal()`。
fn wait_wake(
    log: &mut RunLog,
    doc: &FlowDoc,
    env: &mut Drive<'_>,
    epoch_ms: u64,
) -> Result<bool, EngineError> {
    if log.view().signal.is_some() {
        return Ok(false);
    }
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
    let duration_ms = match wait_node(doc, &node)?.wait_for {
        WaitFor::Duration { duration_ms } => duration_ms,
        WaitFor::Signal { .. } => return Ok(false),
    };
    settle_wait(log, &node, duration_ms, epoch_ms)?;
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

fn paused_node_is_settled(view: &RunView) -> bool {
    // 只有 human / wait 的暂停会因为节点结算而继续；interrupted 的 pause_node
    // 只是给 UI 的落点，不能拿它判断「可以恢复」。
    if !matches!(
        view.pause_reason,
        Some(PauseReason::WaitInput | PauseReason::Wait)
    ) {
        return false;
    }
    view.pause_node.as_ref().is_some_and(|node| {
        view.nodes
            .get(node)
            .is_some_and(|node| node.state != NodeState::Started)
    })
}

fn in_flight(view: &RunView) -> Vec<&String> {
    view.nodes
        .iter()
        .filter(|(_, node)| node.state == NodeState::Started)
        .map(|(id, _)| id)
        .collect()
}

/// in-flight 里有没有不能自动重派发的节点。
fn unsafe_in_flight(view: &RunView, doc: &FlowDoc, prepared: &Prepared) -> bool {
    first_unsafe_in_flight(view, doc, prepared).is_some()
}

/// 第一个不能自动重派发的 in-flight 节点；暂停事件用它给 UI 一个落点。
fn first_unsafe_in_flight(view: &RunView, doc: &FlowDoc, prepared: &Prepared) -> Option<String> {
    in_flight(view)
        .into_iter()
        .find(|id| {
            // recursion body 的节点事件带帧前缀（`<prefix>/<id>`）；判断必须按
            // 去掉前缀后的逻辑 id 找 prepare/文档，否则非幂等写会漏检。
            let logical = logical_node_id(id);
            match prepared.get(logical) {
                Some(NodePlan::Task { binding, .. }) => !binding.retry_safe(),
                Some(NodePlan::Value | NodePlan::Human | NodePlan::Wait) => false,
                None => match find_node(doc, logical) {
                    // 子流的结果在另一条 run 里，未知即不安全；区域/递归本身幂等，
                    // body 里不安全的 started 节点会各自出现在 in-flight 里。
                    Some(Node::Subflow(_)) => true,
                    Some(Node::Region(_) | Node::Recursion(_)) => false,
                    _ => true,
                },
            }
        })
        .cloned()
}

/// 起跑到下一次暂停或终态；调用前 run 必须是 `running`。
fn execute<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
    resolved: BTreeMap<String, ResolvedBinding>,
    prepared: Prepared,
) -> Result<RunView, EngineError> {
    let frame = Frame {
        input: log.view().input.clone().unwrap_or(Value::Null),
        params: log
            .view()
            .params
            .clone()
            .unwrap_or_else(|| Value::Object(Default::default())),
        consts: doc.constants.clone(),
        item: None,
        index: None,
        state: None,
        frame: None,
        result: None,
        child: None,
    };
    let run_deadline = env.deadline_ms;
    let mut engine = Engine {
        log,
        router,
        clock: env.clock,
        cache: env.cache,
        catalog: env.catalog,
        resolved,
        epoch_ms: env.epoch_ms,
        recursion: env.recursion.clone(),
        event_prefix: None,
        cancel: env.cancel.clone(),
        pause_token: env.pause.clone(),
        eval_limits: env.eval,
        deadline_ms: env.deadline_ms,
    };
    let seed = seed_for_prefix(engine.log.view(), None, engine.log.store())?;
    let result = match engine.run_graph(
        doc,
        &prepared,
        &doc.graph,
        &plan.order,
        &frame,
        &BTreeMap::new(),
        &seed,
    ) {
        Ok(result) => result,
        Err(EngineError::Cancelled) => {
            let timed_out = run_deadline.is_some_and(|deadline| engine.clock.now_ms() >= deadline);
            let reason = if timed_out { "timeout" } else { "cancelled" };
            engine.log.append(
                EventKind::RunCancelled(RunCancelled {
                    reason: Some(reason.into()),
                }),
                engine.epoch_ms,
            )?;
            engine.log.commit()?;
            return Ok(engine.log.view().clone());
        }
        Err(error) => return Err(error),
    };
    if result.paused {
        return Ok(engine.log.view().clone());
    }
    let terminal = match &result.error {
        Some(error) => Terminal::Failed(error.clone()),
        None => match output_of(doc, &result) {
            Ok(output) => Terminal::Succeeded {
                output,
                partial: result.partial,
            },
            Err(error) => Terminal::Failed(error),
        },
    };
    engine.finish(terminal)?;
    Ok(engine.log.view().clone())
}

/// human 表单提交；同一个 `wait_id` 重复投递只返回当前视图。
pub fn submit<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
    wait_id: &str,
    values: Value,
) -> Result<RunView, EngineError> {
    let view = log.view().clone();
    if view.closed_waits.contains(wait_id) {
        return Ok(view);
    }
    require_wait(&view, PauseReason::WaitInput, wait_id)?;
    if let Some(child_run) = view.child_run.clone() {
        let child_wait = view
            .child_wait_id
            .clone()
            .ok_or_else(|| stale_wait(wait_id, "子 run 暂停没有令牌"))?;
        return route_child_wait(
            log,
            doc,
            plan,
            router,
            env,
            &child_run,
            &child_wait,
            ChildRoute::Submit(values),
        );
    }
    let node_id = view
        .pause_node
        .clone()
        .ok_or_else(|| stale_wait(wait_id, "暂停没有节点"))?;
    if view
        .nodes
        .get(&node_id)
        .is_some_and(|node| node.state != NodeState::Started)
    {
        // 崩溃窗口：提交已写 node.succeeded、run.resumed 还没写。补 resume 后
        // 继续，重复投递不会再次执行，也不再报「节点不在 started」。
        log.append(EventKind::RunResumed, env.epoch_ms)?;
        log.commit()?;
        return drive(log, doc, plan, router, env);
    }
    let human = human_node(doc, &node_id)?;
    form::check(&human.form.schema, &values).map_err(EngineError::Rejected)?;
    let output = human_output(
        doc,
        human,
        &view,
        event_prefix_of(&node_id),
        &values,
        &env.eval,
        log.store(),
    )?;
    let attempt = view_attempt(&view, &node_id);
    log.append(
        EventKind::NodeSucceeded(NodeSucceeded {
            node: node_id,
            attempt,
            output: Some(output),
            blob: None,
            preview: None,
            cached: false,
        }),
        env.epoch_ms,
    )?;
    log.commit()?;
    drive(log, doc, plan, router, env)
}

/// gate 批准；批准记录由 `run.resumed` 的投影推导。
pub fn approve<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
    wait_id: &str,
) -> Result<RunView, EngineError> {
    let view = log.view().clone();
    if view.closed_waits.contains(wait_id) {
        return Ok(view);
    }
    require_wait(&view, PauseReason::Gate, wait_id)?;
    if let Some(child_run) = view.child_run.clone() {
        let child_wait = view
            .child_wait_id
            .clone()
            .ok_or_else(|| stale_wait(wait_id, "子 run 暂停没有令牌"))?;
        return route_child_wait(
            log,
            doc,
            plan,
            router,
            env,
            &child_run,
            &child_wait,
            ChildRoute::Approve,
        );
    }
    log.append(EventKind::RunResumed, env.epoch_ms)?;
    log.commit()?;
    drive(log, doc, plan, router, env)
}

/// wait 的信号投递；信号值就是节点输出。
pub fn signal<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
    wait_id: &str,
    payload: Option<Value>,
) -> Result<RunView, EngineError> {
    let view = log.view().clone();
    if view.closed_waits.contains(wait_id) {
        return Ok(view);
    }
    require_wait(&view, PauseReason::Wait, wait_id)?;
    if let Some(child_run) = view.child_run.clone() {
        let child_wait = view
            .child_wait_id
            .clone()
            .ok_or_else(|| stale_wait(wait_id, "子 run 暂停没有令牌"))?;
        return route_child_wait(
            log,
            doc,
            plan,
            router,
            env,
            &child_run,
            &child_wait,
            ChildRoute::Signal(payload),
        );
    }
    let node_id = view
        .pause_node
        .clone()
        .ok_or_else(|| stale_wait(wait_id, "暂停没有节点"))?;
    if view
        .nodes
        .get(&node_id)
        .is_some_and(|node| node.state != NodeState::Started)
    {
        // 同 submit：信号已结算但 run.resumed 未写时补 resume。
        log.append(EventKind::RunResumed, env.epoch_ms)?;
        log.commit()?;
        return drive(log, doc, plan, router, env);
    }
    let wait = wait_node(doc, &node_id)?;
    let WaitFor::Signal { signal } = &wait.wait_for else {
        return Err(stale_wait(wait_id, "这次等待不是信号"));
    };
    if view.signal.as_deref() != Some(signal.as_str()) {
        return Err(stale_wait(
            wait_id,
            &format!("信号名不是 {}", view.signal.clone().unwrap_or_default()),
        ));
    }
    let attempt = view_attempt(&view, &node_id);
    log.append(
        EventKind::NodeSucceeded(NodeSucceeded {
            node: node_id,
            attempt,
            output: Some(payload.unwrap_or(Value::Null)),
            blob: None,
            preview: None,
            cached: false,
        }),
        env.epoch_ms,
    )?;
    log.commit()?;
    drive(log, doc, plan, router, env)
}

/// 操作员对 `paused(interrupted)` 里的 in-flight 节点做裁决。
///
/// `output` 的 `None` 表示调用方没带值（`success` 会拒绝）；显式 `null` 是
/// `Some(Value::Null)`，可以合法结算。
#[allow(clippy::too_many_arguments)]
pub fn recover<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
    node: &str,
    action: RecoveryAction,
    output: Option<Value>,
    note: Option<String>,
) -> Result<RunView, EngineError> {
    let view = log.view().clone();
    if view.status != RunStatus::Paused || view.pause_reason != Some(PauseReason::Interrupted) {
        return Err(EngineError::Rejected(RunError {
            class: "not_paused".into(),
            detail: "只有 paused(interrupted) 可以裁决".into(),
        }));
    }
    if action == RecoveryAction::Success && output.is_none() {
        return Err(EngineError::Rejected(RunError {
            class: "invalid_input".into(),
            detail: "success 必须带显式 output（null 也算显式）".into(),
        }));
    }
    if let Some(child_run) = view.child_run.clone() {
        // 父 API 的 node 是 subflow 节点；裁决落到子 run 里第一个 in-flight
        // 节点，重复调用会把剩下的节点逐个裁决完。
        let (child_doc, child_plan) = child_document(
            doc,
            view.pause_node.as_deref().unwrap_or_default(),
            env.catalog,
        )?;
        let store = log.store().clone();
        let mut child_log = RunLog::open(&store, &child_run)?;
        let child_node = child_log
            .view()
            .nodes
            .iter()
            .find(|(_, node)| node.state == NodeState::Started)
            .map(|(id, _)| id.clone())
            .ok_or_else(|| {
                EngineError::Rejected(RunError {
                    class: "stale_recovery".into(),
                    detail: "子 run 没有 in-flight 节点".into(),
                })
            })?;
        {
            let mut child_env = env.child();
            recover(
                &mut child_log,
                &child_doc,
                &child_plan,
                router,
                &mut child_env,
                &child_node,
                action,
                output,
                note,
            )?;
        }
        return drive(log, doc, plan, router, env);
    }
    let attempt = view
        .nodes
        .get(node)
        .filter(|node| node.state == NodeState::Started)
        .map(|node| node.attempts)
        .ok_or_else(|| {
            EngineError::Rejected(RunError {
                class: "stale_recovery".into(),
                detail: format!("节点 {node} 不在 in-flight 里，无法裁决"),
            })
        })?;
    log.append(
        EventKind::NodeRecovered(NodeRecovered {
            node: node.to_string(),
            attempt,
            action,
            output,
            note,
        }),
        env.epoch_ms,
    )?;
    log.commit()?;
    drive(log, doc, plan, router, env)
}

/// 取消：任何非终态 run 直接落 `cancelled`；重复取消返回当前视图。
/// 暂停/运行在子 run 上时先级联取消子 run（有界：每层只认 child_run）。
pub fn cancel(
    log: &mut RunLog,
    reason: Option<String>,
    epoch_ms: u64,
) -> Result<RunView, EngineError> {
    if log.view().is_terminal() {
        return Ok(log.view().clone());
    }
    let store = log.store().clone();
    let mut cursor = log.view().child_run.clone();
    let mut depth = 0;
    while let Some(child) = cursor {
        depth += 1;
        if depth > 64 {
            break;
        }
        let Ok(mut child_log) = RunLog::open(&store, &child) else {
            break;
        };
        cursor = child_log.view().child_run.clone();
        if !child_log.view().is_terminal() {
            child_log.append(
                EventKind::RunCancelled(RunCancelled {
                    reason: reason.clone(),
                }),
                epoch_ms,
            )?;
            child_log.commit()?;
        }
    }
    log.append(EventKind::RunCancelled(RunCancelled { reason }), epoch_ms)?;
    log.commit()?;
    Ok(log.view().clone())
}

fn require_wait(view: &RunView, reason: PauseReason, wait_id: &str) -> Result<(), EngineError> {
    if view.status != RunStatus::Paused || view.pause_reason != Some(reason) {
        return Err(EngineError::Rejected(RunError {
            class: "not_paused".into(),
            detail: format!("run 不在 {reason:?} 暂停（当前 {:?}）", view.pause_reason),
        }));
    }
    if view.wait_id.as_deref() != Some(wait_id) {
        return Err(stale_wait(wait_id, "不是当前暂停令牌"));
    }
    Ok(())
}

fn stale_wait(wait_id: &str, detail: &str) -> EngineError {
    EngineError::Rejected(RunError {
        class: "stale_wait".into(),
        detail: format!("{wait_id}: {detail}"),
    })
}

fn view_attempt(view: &RunView, node: &str) -> u32 {
    view.nodes.get(node).map(|node| node.attempts).unwrap_or(1)
}

/// 父 run 暂停在子 run 上的时候，找到父文档里对应的 subflow 节点。
fn subflow_of_pause<'a>(
    doc: &'a FlowDoc,
    pause_node: &str,
) -> Result<&'a SubflowNode, EngineError> {
    match find_node(doc, logical_node_id(pause_node)) {
        Some(Node::Subflow(subflow)) => Ok(subflow),
        _ => Err(EngineError::Invalid(format!(
            "暂停节点 {pause_node} 不是 subflow"
        ))),
    }
}

/// 解析并编译一个 subflow 的目标文档。
fn child_document_for(
    subflow: &SubflowNode,
    catalog: Option<&dyn FlowCatalog>,
) -> Result<(FlowDoc, Plan), EngineError> {
    let Some(catalog) = catalog else {
        return Err(EngineError::Unsupported(
            "子 run 暂停需要 FlowCatalog；P4 接控制面".into(),
        ));
    };
    let child = catalog
        .resolve(&subflow.flow, subflow.version.as_deref())
        .ok_or_else(|| {
            EngineError::Rejected(RunError {
                class: "subflow_not_found".into(),
                detail: format!("找不到 flow {}", subflow.flow),
            })
        })?;
    let plan = compile(&child).map_err(|issues| {
        EngineError::Rejected(RunError {
            class: "subflow_invalid".into(),
            detail: format!("子流 {} 校验失败（{} 个 issue）", child.id, issues.len()),
        })
    })?;
    Ok((child, plan))
}

/// 根据父 run 的暂停节点解析子 flow，并编译它的 Plan。
fn child_document(
    doc: &FlowDoc,
    pause_node: &str,
    catalog: Option<&dyn FlowCatalog>,
) -> Result<(FlowDoc, Plan), EngineError> {
    child_document_for(subflow_of_pause(doc, pause_node)?, catalog)
}

/// 子 run 已存在就接着写；新建时补 `run.bound` / `run.started`。
fn open_child_log(
    store: &JournalStore,
    run_id: &str,
    queued: RunQueued,
    resolved: &BTreeMap<String, ResolvedBinding>,
    epoch_ms: u64,
) -> Result<RunLog, EngineError> {
    match store.read(run_id) {
        Ok(_) => {
            let mut log = RunLog::open(store, run_id)?;
            if log.view().status == RunStatus::Queued {
                log.append(
                    EventKind::RunBound(RunBound {
                        bindings: resolved.clone(),
                    }),
                    epoch_ms,
                )?;
                log.append(EventKind::RunStarted, epoch_ms)?;
                log.commit()?;
            }
            Ok(log)
        }
        Err(JournalError::NotFound(_)) => {
            let mut log = RunLog::create(store, run_id, queued, epoch_ms)?;
            log.append(
                EventKind::RunBound(RunBound {
                    bindings: resolved.clone(),
                }),
                epoch_ms,
            )?;
            log.append(EventKind::RunStarted, epoch_ms)?;
            log.commit()?;
            Ok(log)
        }
        Err(error) => Err(EngineError::Log(LogError::from(error))),
    }
}

fn child_pause_of(run_id: &str, view: &RunView) -> Result<ChildPause, EngineError> {
    Ok(ChildPause {
        child_run: run_id.to_string(),
        child_wait_id: view.wait_id.clone(),
        reason: view
            .pause_reason
            .ok_or_else(|| EngineError::Invalid("子 run 在 paused 却没有 reason".into()))?,
        form: view.form.clone(),
        deadline_ms: view.deadline_ms,
        signal: view.signal.clone(),
    })
}

/// 父 run 的 `run.paused`：`node` 是父 subflow 的事件 id，`child_*` 指向子 run。
fn write_child_pause(
    log: &mut RunLog,
    paused: RunPaused,
    epoch_ms: u64,
) -> Result<(), EngineError> {
    log.append(EventKind::RunPaused(paused), epoch_ms)?;
    log.commit()?;
    Ok(())
}

/// 父暂停在子 run 上时的 `run.paused` 内容；子暂停变化时调用方据此比对。
fn child_pause_event(parent_event: &str, info: &ChildPause) -> RunPaused {
    if info.reason == PauseReason::Interrupted {
        RunPaused {
            reason: PauseReason::Interrupted,
            node: Some(parent_event.to_string()),
            wait_id: None,
            form: None,
            deadline_ms: None,
            signal: None,
            child_run: Some(info.child_run.clone()),
            child_wait_id: None,
        }
    } else {
        RunPaused {
            reason: info.reason,
            node: Some(parent_event.to_string()),
            wait_id: Some(format!(
                "{}#{}",
                info.child_run,
                info.child_wait_id.as_deref().unwrap_or("child")
            )),
            form: info.form.clone(),
            deadline_ms: info.deadline_ms,
            signal: info.signal.clone(),
            child_run: Some(info.child_run.clone()),
            child_wait_id: info.child_wait_id.clone(),
        }
    }
}

/// 打开子 run，驱动到终态或下一次暂停；终态时父 run 补 `run.resumed`。
fn advance_child<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    router: &mut R,
    env: &mut Drive<'_>,
) -> Result<bool, EngineError> {
    let view = log.view().clone();
    let child_run = view
        .child_run
        .clone()
        .ok_or_else(|| EngineError::Invalid("父 run 没有 child_run".into()))?;
    let parent_event = view
        .pause_node
        .clone()
        .ok_or_else(|| EngineError::Invalid("父子暂停没有 node".into()))?;
    let (child_doc, child_plan) = child_document(doc, &parent_event, env.catalog)?;
    let store = log.store().clone();
    let mut child_log = RunLog::open(&store, &child_run)?;
    let child_view = {
        let mut child_env = env.child();
        drive(
            &mut child_log,
            &child_doc,
            &child_plan,
            router,
            &mut child_env,
        )?
    };
    if child_view.is_terminal() {
        log.append(EventKind::RunResumed, env.epoch_ms)?;
        log.commit()?;
        return Ok(true);
    }
    let info = child_pause_of(&child_run, &child_view)?;
    let paused = child_pause_event(&parent_event, &info);
    let unchanged = view.pause_reason == Some(paused.reason)
        && view.child_wait_id == paused.child_wait_id
        && view.form == paused.form
        && view.deadline_ms == paused.deadline_ms
        && view.signal == paused.signal
        && view.wait_id == paused.wait_id;
    if unchanged {
        return Ok(false);
    }
    // 子暂停信息变了（例如提交后进入下一次等待）：先 resume 清旧令牌，再
    // 以新令牌 pause；中间没有派发。
    log.append(EventKind::RunResumed, env.epoch_ms)?;
    write_child_pause(log, paused, env.epoch_ms)?;
    Ok(false)
}

/// 父 run 暂停在子 run 上时的提交/信号/裁决：路由到子 run。
#[allow(clippy::too_many_arguments)]
fn route_child_wait<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
    child_run: &str,
    child_wait: &str,
    route: ChildRoute,
) -> Result<RunView, EngineError> {
    let view = log.view().clone();
    let (child_doc, child_plan) = child_document(
        doc,
        view.pause_node.as_deref().unwrap_or_default(),
        env.catalog,
    )?;
    let store = log.store().clone();
    let mut child_log = RunLog::open(&store, child_run)?;
    {
        let mut child_env = env.child();
        match route {
            ChildRoute::Submit(values) => {
                submit(
                    &mut child_log,
                    &child_doc,
                    &child_plan,
                    router,
                    &mut child_env,
                    child_wait,
                    values,
                )?;
            }
            ChildRoute::Approve => {
                approve(
                    &mut child_log,
                    &child_doc,
                    &child_plan,
                    router,
                    &mut child_env,
                    child_wait,
                )?;
            }
            ChildRoute::Signal(payload) => {
                signal(
                    &mut child_log,
                    &child_doc,
                    &child_plan,
                    router,
                    &mut child_env,
                    child_wait,
                    payload,
                )?;
            }
        }
    }
    drive(log, doc, plan, router, env)
}

enum ChildRoute {
    Submit(Value),
    Approve,
    Signal(Option<Value>),
}

/// 绑定来源：`run.bound` 优先；只有 `queued` 才重新解析。
fn resolved_bindings<R: CapabilityRouter>(
    log: &RunLog,
    doc: &FlowDoc,
    router: &mut R,
) -> Result<BTreeMap<String, ResolvedBinding>, EngineError> {
    if let Some(bindings) = log.view().bindings.clone() {
        return Ok(bindings);
    }
    if log.view().status == RunStatus::Queued {
        return resolve_bindings(log, doc, router);
    }
    if binding::requirements(doc).is_empty() {
        return Ok(BTreeMap::new());
    }
    Err(EngineError::Rejected(RunError {
        class: binding::CLASS_MISSING.into(),
        detail: "run 没有绑定解析结果（旧 P1-A journal），不能继续".into(),
    }))
}

fn find_node<'a>(doc: &'a FlowDoc, id: &str) -> Option<&'a Node> {
    fn walk<'a>(graph: &'a Graph, id: &str) -> Option<&'a Node> {
        for node in &graph.nodes {
            if node.id() == id {
                return Some(node);
            }
            match node {
                Node::Region(region) => {
                    if let Some(found) = walk(&region.body, id) {
                        return Some(found);
                    }
                }
                Node::Recursion(recursion) => {
                    if let Some(found) = walk(&recursion.body, id) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }
    walk(&doc.graph, id)
}

fn human_node<'a>(doc: &'a FlowDoc, id: &str) -> Result<&'a HumanNode, EngineError> {
    match find_node(doc, logical_node_id(id)) {
        Some(Node::Human(human)) => Ok(human),
        _ => Err(EngineError::Invalid(format!("节点 {id} 不是 human"))),
    }
}

fn wait_node<'a>(doc: &'a FlowDoc, id: &str) -> Result<&'a WaitNode, EngineError> {
    match find_node(doc, logical_node_id(id)) {
        Some(Node::Wait(wait)) => Ok(wait),
        _ => Err(EngineError::Invalid(format!("节点 {id} 不是 wait"))),
    }
}

fn resolve_bindings<R: CapabilityRouter>(
    log: &RunLog,
    doc: &FlowDoc,
    router: &mut R,
) -> Result<BTreeMap<String, ResolvedBinding>, EngineError> {
    let requested = log
        .view()
        .requested_bindings
        .clone()
        .unwrap_or_else(|| Value::Object(Default::default()));
    let bindings = Bindings::parse(&requested).map_err(EngineError::Rejected)?;
    let mut resolved = BTreeMap::new();
    for uses in binding::requirements(doc) {
        let binding = router
            .resolve(&uses, &bindings)
            .map_err(EngineError::Rejected)?;
        resolved.insert(uses, binding);
    }
    Ok(resolved)
}

/// 预计算整棵树（含 region body）里的 value/task/human/wait；其余节点在写事件前拒绝。
fn prepare(
    doc: &FlowDoc,
    resolved: &BTreeMap<String, ResolvedBinding>,
    catalog: Option<&dyn FlowCatalog>,
) -> Result<Prepared, EngineError> {
    let mut nodes = BTreeMap::new();
    prepare_graph(&doc.graph, resolved, catalog, &mut nodes)?;
    Ok(nodes)
}

fn prepare_graph(
    graph: &Graph,
    resolved: &BTreeMap<String, ResolvedBinding>,
    catalog: Option<&dyn FlowCatalog>,
    nodes: &mut Prepared,
) -> Result<(), EngineError> {
    for node in &graph.nodes {
        match node {
            Node::Value(_) => {
                nodes.insert(node.id().to_string(), NodePlan::Value);
            }
            Node::Task(task) => {
                let Some(binding) = resolved.get(&task.uses).cloned() else {
                    return Err(EngineError::Rejected(RunError {
                        class: binding::CLASS_MISSING.into(),
                        detail: format!("{} 没有解析结果", task.uses),
                    }));
                };
                let policy =
                    policy::compile(&task.policy, &binding).map_err(EngineError::Rejected)?;
                nodes.insert(node.id().to_string(), NodePlan::Task { binding, policy });
            }
            Node::Human(human) => {
                form::supported(&human.form.schema).map_err(|detail| {
                    EngineError::Rejected(RunError {
                        class: "invalid_schema".into(),
                        detail: format!("节点 {} 的 form.schema：{detail}", human.common.id),
                    })
                })?;
                nodes.insert(node.id().to_string(), NodePlan::Human);
            }
            Node::Wait(_) => {
                nodes.insert(node.id().to_string(), NodePlan::Wait);
            }
            Node::Region(region) => {
                if region.parallel.is_some() {
                    return Err(EngineError::Unsupported(format!(
                        "map 的 parallel（节点 {}）归 ENG-9 的执行器；P1-B 顺序执行",
                        region.common.id
                    )));
                }
                if region.interval_ms.is_some() {
                    return Err(EngineError::Unsupported(format!(
                        "loop 的 interval_ms（节点 {}）归 ENG-9 的定时器；P1-B 不等待",
                        region.common.id
                    )));
                }
                prepare_graph(&region.body, resolved, catalog, nodes)?;
            }
            Node::Recursion(recursion) => {
                prepare_graph(&recursion.body, resolved, catalog, nodes)?;
            }
            Node::Subflow(subflow) => {
                if subflow.policy.cache.is_some()
                    || subflow.policy.gate
                    || subflow.policy.stream.is_some()
                {
                    return Err(EngineError::Unsupported(format!(
                        "subflow policy（节点 {}）只允许 timeout/retry；cache/gate/stream 在加载期拒绝",
                        subflow.common.id
                    )));
                }
                let Some(catalog) = catalog else {
                    return Err(EngineError::Unsupported(format!(
                        "subflow（节点 {}）需要 FlowCatalog；P4 接控制面",
                        node.id()
                    )));
                };
                // 目标 flow 可以含暂停节点：子 run 的暂停会向父 run 传播
                // （见 `exec_subflow` / `advance_child`）。跨 flow 递归组的
                // calls/measure 不落 journal，组内暂停暂不支持。
                if let Some(child) = catalog.resolve(&subflow.flow, subflow.version.as_deref()) {
                    if child.contract.recursion.is_some()
                        && contains_pause_deep(&child, Some(catalog), &mut BTreeSet::new())
                    {
                        return Err(EngineError::Unsupported(format!(
                            "跨 flow 递归组成员 {} 含暂停节点；组上下文不落 journal，暂停恢复归后续",
                            child.id
                        )));
                    }
                    let attempts = subflow
                        .policy
                        .retry
                        .as_ref()
                        .and_then(|retry| retry.attempts)
                        .unwrap_or(1);
                    if u32::from(attempts) > 1
                        && child.contract.effect == Effect::Write
                        && !child.contract.idempotent
                    {
                        return Err(EngineError::Rejected(RunError {
                            class: "policy_retry_unsafe".into(),
                            detail: format!(
                                "非幂等写子流 {}（节点 {}）不能重试",
                                child.id,
                                node.id()
                            ),
                        }));
                    }
                }
            }
            other => {
                return Err(EngineError::Unsupported(format!(
                    "引擎不执行 {}（节点 {}）",
                    other.kind(),
                    other.id()
                )))
            }
        }
    }
    Ok(())
}

/// 连同 subflow 目标一起检查；用 (id, version) 去重防循环引用。
fn contains_pause_deep(
    doc: &FlowDoc,
    catalog: Option<&dyn FlowCatalog>,
    seen: &mut BTreeSet<(String, String)>,
) -> bool {
    if !seen.insert((doc.id.clone(), doc.version.clone())) {
        return false;
    }
    graph_has_pause(&doc.graph) || graph_has_pause_through_subflows(&doc.graph, catalog, seen)
}

fn graph_has_pause_through_subflows(
    graph: &Graph,
    catalog: Option<&dyn FlowCatalog>,
    seen: &mut BTreeSet<(String, String)>,
) -> bool {
    graph.nodes.iter().any(|node| match node {
        Node::Region(region) => graph_has_pause_through_subflows(&region.body, catalog, seen),
        Node::Recursion(recursion) => {
            graph_has_pause_through_subflows(&recursion.body, catalog, seen)
        }
        Node::Subflow(subflow) => catalog
            .and_then(|catalog| catalog.resolve(&subflow.flow, subflow.version.as_deref()))
            .is_some_and(|child| contains_pause_deep(&child, catalog, seen)),
        _ => false,
    })
}

fn graph_has_pause(graph: &Graph) -> bool {
    graph.nodes.iter().any(|node| match node {
        Node::Human(_) | Node::Wait(_) => true,
        Node::Task(task) => task.policy.gate,
        Node::Region(region) => graph_has_pause(&region.body),
        Node::Recursion(recursion) => graph_has_pause(&recursion.body),
        _ => false,
    })
}

/// 表达式作用域里的节点值 + 区域变量。
#[derive(Clone)]
struct Frame {
    input: Value,
    params: Value,
    consts: BTreeMap<String, Value>,
    item: Option<Value>,
    index: Option<usize>,
    state: Option<Value>,
    /// recursion 帧上下文：`/frame/input`、`/frame/output`、`/frame/depth`。
    frame: Option<Value>,
    /// recursion 的最终结果：`/result`，只在 `out` 里可见。
    result: Option<Value>,
    /// recurse 的子帧结果：`/child/out`，只在 `combine` 里可见。
    child: Option<Value>,
}

struct Engine<'a, R: CapabilityRouter> {
    log: &'a mut RunLog,
    router: &'a mut R,
    clock: &'a mut dyn Clock,
    cache: &'a mut CallCache,
    catalog: Option<&'a dyn FlowCatalog>,
    /// run 起点的解析结果；子流复用同一份 provider 声明。
    resolved: BTreeMap<String, ResolvedBinding>,
    epoch_ms: u64,
    /// 当前 run 所在的跨 flow 递归帧；普通 run 是 `None`。
    recursion: Option<RecursionCtx>,
    /// recursion body 里事件 id 的帧前缀（`<node>#<round|frame>`）。
    event_prefix: Option<String>,
    /// 协作式取消令牌；派发边界检查。
    cancel: Option<Cancel>,
    /// 操作员暂停令牌；派发边界检查。
    pause_token: Option<Pause>,
    /// 表达式求值上限；从 [`Drive::eval`] 复制，子流/帧共用同一份。
    eval_limits: Limits,
    /// 子 run 的协作式 deadline（父 subflow 的 timeout）；派发边界检查。
    deadline_ms: Option<u64>,
}

impl<'a, R: CapabilityRouter> Engine<'a, R> {
    fn cancelled(&self) -> bool {
        self.cancel.as_ref().is_some_and(Cancel::is_cancelled)
    }

    /// 操作员请求了暂停：派发下一个节点之前先把整条 run 停进 `paused`。
    fn pause_requested(&self) -> bool {
        self.pause_token.as_ref().is_some_and(Pause::is_paused)
    }

    /// 子 run 的 deadline 到点：派发边界检查，返回 `Cancelled` 由调用方写
    /// `run.cancelled`（reason 由父节点区分 timeout/cancelled）。
    fn timed_out(&self) -> bool {
        self.deadline_ms
            .is_some_and(|deadline| self.clock.now_ms() >= deadline)
    }

    /// 把 run 停进 `paused`；`wait_id` 只有 human/wait/gate 有。
    fn pause(
        &mut self,
        reason: PauseReason,
        node: &str,
        wait_id: Option<String>,
        form: Option<Value>,
        deadline_ms: Option<u64>,
        signal: Option<String>,
    ) -> Result<(), NodeError> {
        self.log.append(
            EventKind::RunPaused(RunPaused {
                reason,
                node: Some(node.to_string()),
                wait_id,
                form,
                deadline_ms,
                signal,
                child_run: None,
                child_wait_id: None,
            }),
            self.epoch_ms,
        )?;
        self.log.commit()?;
        Ok(())
    }

    /// 子流 reply 读不回：没有 wait 令牌，等操作员 `flow.recover` 裁决。
    fn pause_interrupted(&mut self, node: &str) -> Result<(), NodeError> {
        self.pause(PauseReason::Interrupted, node, None, None, None, None)
    }

    /// 子 run 暂停时，父 run 的 `run.paused`：node 是父 subflow 的事件 id。
    fn pause_child(&mut self, info: &ChildPause, parent_event: &str) -> Result<(), NodeError> {
        write_child_pause(
            self.log,
            child_pause_event(parent_event, info),
            self.epoch_ms,
        )
        .map_err(NodeError::Fatal)?;
        Ok(())
    }
}

/// 跨 flow 递归组的运行期帧：组名、根 run、深度、度量、共享调用数。
#[derive(Clone)]
struct RecursionCtx {
    group: String,
    depth: u32,
    max_depth: u32,
    max_calls: u32,
    calls: Rc<Cell<u32>>,
    measure: i64,
}

#[derive(Clone)]
enum Outcome {
    Succeeded(Value),
    Failed(RunError),
    Skipped,
}

struct GraphResult {
    /// 本图成功节点的原始输出（不含外层祖先）。
    values: BTreeMap<String, Value>,
    /// 供表达式使用的包络：节点 id → `{"out": ...}` 或 `{"error": {...}}`。
    nodes: BTreeMap<String, Value>,
    /// body sink 的值：单 sink 取其值，多 sink 为对象。
    sinks: Value,
    /// 第一个未被 `on_error: continue` 容忍的失败。
    error: Option<RunError>,
    /// 有被容忍的失败。
    partial: bool,
    /// 图里有人停进了 `paused`；run 终态不能写。
    paused: bool,
}

impl GraphResult {
    fn paused() -> GraphResult {
        GraphResult {
            values: BTreeMap::new(),
            nodes: BTreeMap::new(),
            sinks: Value::Null,
            error: None,
            partial: false,
            paused: true,
        }
    }
}

struct NodeOutput {
    value: Value,
    partial: bool,
}

#[derive(Default)]
struct Seed {
    outcomes: BTreeMap<String, Outcome>,
}

fn event_prefix_of(id: &str) -> Option<&str> {
    id.rsplit_once('/').map(|(prefix, _)| prefix)
}

/// 从视图里取出**某一帧**的已结算节点，键还原成逻辑 id。
///
/// 帧前缀是事件 id 的坐标：root 是 `None`，`map#2`、`loop#3`、
/// `recursion#1`（嵌套时叠加）。恢复时每个 frame 只看自己的事件，
/// 不会拿别的 item/round/frame 的输出。大输出在视图里只有 blob 引用，
/// 这里按 run 读回完整值——下游拿到的是完整值，不是 preview。
fn seed_for_prefix(
    view: &RunView,
    prefix: Option<&str>,
    store: &JournalStore,
) -> Result<Seed, EngineError> {
    let mut outcomes = BTreeMap::new();
    for (id, node) in &view.nodes {
        if event_prefix_of(id) != prefix {
            continue;
        }
        let outcome =
            match node.state {
                NodeState::Succeeded => Outcome::Succeeded(
                    crate::flow::runlog::resolved_node_output(store, &view.run_id, node)?,
                ),
                NodeState::Failed => Outcome::Failed(node.error.clone().unwrap_or(RunError {
                    class: "unknown".into(),
                    detail: format!("节点 {id} 失败了但没有 error"),
                })),
                NodeState::Skipped => Outcome::Skipped,
                // Started 的节点不 seed：暂停/崩溃窗口由调用方先结算再重跑。
                // Pending 是操作员选 retry 后的等派发状态，同样不 seed。
                // Cancelled 只出现在终态 run，不会走到这里。
                NodeState::Started | NodeState::Pending | NodeState::Cancelled => continue,
            };
        outcomes.insert(logical_node_id(id).to_string(), outcome);
    }
    Ok(Seed { outcomes })
}

impl<'a, R: CapabilityRouter> Engine<'a, R> {
    #[allow(clippy::too_many_arguments)]
    fn run_graph(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        graph: &Graph,
        order: &[String],
        frame: &Frame,
        outer: &BTreeMap<String, Value>,
        seed: &Seed,
    ) -> Result<GraphResult, EngineError> {
        if order.len() != graph.nodes.len() {
            return Err(EngineError::Invalid("plan 与图的节点数不一致".into()));
        }
        let mut nodes: BTreeMap<String, Value> = outer.clone();
        let mut outcomes: BTreeMap<String, Outcome> = BTreeMap::new();
        for id in order {
            if let Some(outcome) = seed.outcomes.get(id) {
                match outcome {
                    Outcome::Succeeded(value) => {
                        nodes.insert(id.clone(), json!({"out": value}));
                    }
                    Outcome::Failed(error) => {
                        nodes.insert(id.clone(), json!({"error": error}));
                    }
                    Outcome::Skipped => {}
                }
                outcomes.insert(id.clone(), outcome.clone());
            }
        }
        let mut error: Option<RunError> = None;
        let mut partial = false;

        loop {
            if self.cancelled() || self.timed_out() {
                return Err(EngineError::Cancelled);
            }
            let mut progressed = false;
            for id in order {
                if outcomes.contains_key(id) {
                    continue;
                }
                let node = graph
                    .nodes
                    .iter()
                    .find(|node| node.id() == id)
                    .ok_or_else(|| EngineError::Invalid(format!("plan 里的节点 {id} 不在图里")))?;
                let incoming: Vec<&Edge> = graph
                    .edges
                    .iter()
                    .filter(|edge| edge.to == *id && edge.from != *id)
                    .collect();
                if !incoming
                    .iter()
                    .all(|edge| outcomes.contains_key(&edge.from))
                {
                    continue;
                }

                let admission =
                    match admit(node, &incoming, &outcomes, &nodes, frame, &self.eval_limits) {
                        Ok(admission) => admission,
                        Err(failure) => {
                            error = Some(failure);
                            break;
                        }
                    };
                if !admission.admitted {
                    let event = self.event_id(id);
                    if !self.log.view().nodes.contains_key(&event) {
                        self.log.append(
                            EventKind::NodeSkipped(NodeSkipped {
                                node: event,
                                reason: "准入条件不满足".into(),
                                admission: Some(admission.record),
                            }),
                            self.epoch_ms,
                        )?;
                    }
                    outcomes.insert(id.clone(), Outcome::Skipped);
                    progressed = true;
                    continue;
                }

                let self_edge = graph
                    .edges
                    .iter()
                    .find(|edge| edge.from == *id && edge.to == *id);
                let next = match self.exec_node(
                    doc,
                    prepared,
                    node,
                    frame,
                    &nodes,
                    admission.record,
                    self_edge,
                ) {
                    Ok(output) => output,
                    Err(NodeError::Run(failure)) => {
                        nodes.insert(id.clone(), json!({"error": failure.clone()}));
                        outcomes.insert(id.clone(), Outcome::Failed(failure));
                        progressed = true;
                        continue;
                    }
                    Err(NodeError::Fatal(error)) => return Err(error),
                    // 暂停要把整条 run 交回调用方；当前图不再写任何终态。
                    Err(NodeError::Paused) => return Ok(GraphResult::paused()),
                    Err(NodeError::ChildPaused(_)) => {
                        return Err(EngineError::Invalid(
                            "子 run 暂停只能由 subflow 节点处理".into(),
                        ))
                    }
                };
                if next.partial {
                    partial = true;
                }
                nodes.insert(id.clone(), json!({"out": next.value.clone()}));
                outcomes.insert(id.clone(), Outcome::Succeeded(next.value));
                progressed = true;
            }
            if error.is_some() || !progressed {
                break;
            }
        }

        if error.is_none() && outcomes.len() != order.len() {
            return Err(EngineError::Invalid(
                "有节点无法完成调度（入边不满足或图不完整）".into(),
            ));
        }

        let mut untolerated: Option<RunError> = error;
        for (id, outcome) in &outcomes {
            if let Outcome::Failed(failure) = outcome {
                let node = graph.nodes.iter().find(|node| node.id() == id);
                match node.map(|node| node.common().on_error) {
                    Some(OnError::Continue) => partial = true,
                    _ => {
                        if untolerated.is_none() {
                            untolerated = Some(failure.clone());
                        }
                    }
                }
            }
        }

        let sinks = sinks_of(graph, &outcomes);
        let values = outcomes
            .iter()
            .filter_map(|(id, outcome)| match outcome {
                Outcome::Succeeded(value) => Some((id.clone(), value.clone())),
                _ => None,
            })
            .collect();
        Ok(GraphResult {
            values,
            nodes,
            sinks,
            error: untolerated,
            partial,
            paused: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_node(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        node: &Node,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        admission: Value,
        self_edge: Option<&Edge>,
    ) -> Result<NodeOutput, NodeError> {
        // 操作员暂停的派发边界：节点还没写 `node.started`，在这里停下不会留下
        // 在飞节点；`run.paused(manual)` 只写这一次，`NodeError::Paused` 沿
        // run_graph → execute 把控制权交回调用方。
        if self.pause_requested() {
            append_manual_pause(self.log, self.epoch_ms)?;
            return Err(NodeError::Paused);
        }
        match node {
            Node::Value(value) => {
                let mut executor = Executor {
                    log: self.log,
                    frame,
                    nodes,
                    router: self.router,
                    clock: self.clock,
                    cache: self.cache,
                    cancel: self.cancel.as_ref(),
                    pause: self.pause_token.as_ref(),
                    run_deadline: self.deadline_ms,
                    epoch_ms: self.epoch_ms,
                    eval_limits: self.eval_limits,
                    prefix: self.event_prefix.clone(),
                };
                let output = executor.value(value, admission)?;
                Ok(NodeOutput {
                    value: output,
                    partial: false,
                })
            }
            Node::Task(task) => {
                if task.policy.gate && !self.log.view().approved.contains(&task.common.id) {
                    // gate 在派发前停整条 run；批准按逻辑节点记（一次批准覆盖
                    // 后续帧/轮次），暂停事件不带帧前缀，因为还没派发。
                    let wait_id = format!("{}#gate", task.common.id);
                    self.pause(
                        PauseReason::Gate,
                        &task.common.id,
                        Some(wait_id),
                        None,
                        None,
                        None,
                    )?;
                    return Err(NodeError::Paused);
                }
                let Some(NodePlan::Task { binding, policy }) = prepared.get(node.id()) else {
                    return Err(NodeError::Fatal(EngineError::Invalid(format!(
                        "task 节点 {} 没有预计算",
                        task.common.id
                    ))));
                };
                let mut executor = Executor {
                    log: self.log,
                    frame,
                    nodes,
                    router: self.router,
                    clock: self.clock,
                    cache: self.cache,
                    cancel: self.cancel.as_ref(),
                    pause: self.pause_token.as_ref(),
                    run_deadline: self.deadline_ms,
                    epoch_ms: self.epoch_ms,
                    eval_limits: self.eval_limits,
                    prefix: self.event_prefix.clone(),
                };
                let output = executor.task(task, binding, policy, admission)?;
                Ok(NodeOutput {
                    value: output,
                    partial: false,
                })
            }
            Node::Human(_) => self.exec_human(node, admission),
            Node::Wait(_) => self.exec_wait(node, admission),
            Node::Region(region) => {
                self.exec_region(doc, prepared, region, frame, nodes, admission)
            }
            Node::Recursion(recursion) => {
                self.exec_recursion(doc, prepared, recursion, frame, nodes, admission, self_edge)
            }
            Node::Subflow(subflow) => self.exec_subflow(doc, subflow, frame, nodes, admission),
            other => Err(NodeError::Fatal(EngineError::Unsupported(format!(
                "引擎不执行 {}（节点 {}）",
                other.kind(),
                other.id()
            )))),
        }
    }

    fn exec_human(&mut self, node: &Node, admission: Value) -> Result<NodeOutput, NodeError> {
        let Node::Human(human) = node else {
            return Err(NodeError::Fatal(EngineError::Invalid(
                "exec_human 收到的不是 human".into(),
            )));
        };
        let id = human.common.id.clone();
        let attempt = self.start_node(&id, admission)?;
        let event = self.event_id(&id);
        let wait_id = format!("{event}#{attempt}");
        let deadline_ms = human.timeout_secs.map(|secs| {
            self.clock
                .now_ms()
                .saturating_add(secs.saturating_mul(1_000))
        });
        self.pause(
            PauseReason::WaitInput,
            &event,
            Some(wait_id),
            Some(human.form.schema.clone()),
            deadline_ms,
            None,
        )?;
        Err(NodeError::Paused)
    }

    fn exec_wait(&mut self, node: &Node, admission: Value) -> Result<NodeOutput, NodeError> {
        let Node::Wait(wait) = node else {
            return Err(NodeError::Fatal(EngineError::Invalid(
                "exec_wait 收到的不是 wait".into(),
            )));
        };
        let id = wait.common.id.clone();
        let attempt = self.start_node(&id, admission)?;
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
                    Some(deadline),
                    None,
                )?;
            }
            WaitFor::Signal { signal } => {
                self.pause(
                    PauseReason::Wait,
                    &event,
                    Some(wait_id),
                    None,
                    None,
                    Some(signal.clone()),
                )?;
            }
        }
        Err(NodeError::Paused)
    }

    fn exec_region(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        region: &RegionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        admission: Value,
    ) -> Result<NodeOutput, NodeError> {
        self.start_node(&region.common.id, admission)?;
        let result = match region.mode {
            RegionMode::Sequence | RegionMode::Parallel => {
                self.region_once(doc, prepared, region, frame, nodes)
            }
            RegionMode::Map => self.region_map(doc, prepared, region, frame, nodes),
            RegionMode::Loop => self.region_loop(doc, prepared, region, frame, nodes),
        };
        match result {
            Ok(output) => {
                let attempt = self.attempt_of(&region.common.id);
                self.succeed_node(&region.common.id, attempt, output.value.clone())?;
                Ok(output)
            }
            Err(NodeError::Run(failure)) => {
                let attempt = self.attempt_of(&region.common.id);
                self.fail_node(&region.common.id, attempt, failure.clone())?;
                Err(NodeError::Run(failure))
            }
            Err(NodeError::Fatal(error)) => Err(NodeError::Fatal(error)),
            Err(NodeError::Paused) => Err(NodeError::Paused),
            Err(NodeError::ChildPaused(_)) => Err(NodeError::Fatal(EngineError::Invalid(
                "子 run 暂停只能由 subflow 节点处理".into(),
            ))),
        }
    }

    fn region_once(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        region: &RegionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
    ) -> Result<NodeOutput, NodeError> {
        let body = self.run_body(doc, prepared, &region.body, frame, nodes)?;
        if let Some(error) = body.error {
            return Err(NodeError::Run(error));
        }
        let value = match &region.output {
            Some(mapping) => eval(mapping, frame, &body.nodes, None, &self.eval_limits)?,
            None => body.sinks.clone(),
        };
        Ok(NodeOutput {
            value,
            partial: body.partial,
        })
    }

    fn region_map(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        region: &RegionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
    ) -> Result<NodeOutput, NodeError> {
        let over = match &region.over {
            Some(over) => eval(over, frame, nodes, None, &self.eval_limits)?,
            None => {
                return Err(NodeError::Run(RunError {
                    class: "implementation_error".into(),
                    detail: format!("map 区域 {} 缺少 over", region.common.id),
                }))
            }
        };
        let Some(items) = over.as_array() else {
            return Err(NodeError::Run(RunError {
                class: "implementation_error".into(),
                detail: format!("map 区域 {} 的 over 不是数组", region.common.id),
            }));
        };
        if let Some(max) = region.max {
            if items.len() > max as usize {
                return Err(NodeError::Run(RunError {
                    class: "implementation_error".into(),
                    detail: format!(
                        "map 区域 {} 有 {} 项，超过 max {}",
                        region.common.id,
                        items.len(),
                        max
                    ),
                }));
            }
        }
        let failures_allowed = region.max_failures.unwrap_or(0);
        let mut failures = 0u32;
        let mut partial = false;
        let mut outputs = Vec::with_capacity(items.len());
        for (index, item) in items.iter().enumerate() {
            let mut item_frame = frame.clone();
            item_frame.item = Some(item.clone());
            item_frame.index = Some(index);
            item_frame.state = None;
            let previous_prefix = self.event_prefix.clone();
            self.event_prefix = Some(frame_prefix(
                previous_prefix.as_deref(),
                &region.common.id,
                index as u32 + 1,
            ));
            let body = self.run_body(doc, prepared, &region.body, &item_frame, nodes);
            self.event_prefix = previous_prefix;
            let body = body?;
            if let Some(error) = body.error {
                failures += 1;
                if failures > failures_allowed {
                    return Err(NodeError::Run(error));
                }
                partial = true;
                outputs.push(Value::Null);
                continue;
            }
            partial |= body.partial;
            let value = match &region.output {
                Some(mapping) => eval(mapping, &item_frame, &body.nodes, None, &self.eval_limits)?,
                None => body.sinks.clone(),
            };
            outputs.push(value);
        }
        Ok(NodeOutput {
            value: Value::Array(outputs),
            partial,
        })
    }

    fn region_loop(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        region: &RegionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
    ) -> Result<NodeOutput, NodeError> {
        let Some(until) = &region.until else {
            return Err(NodeError::Run(RunError {
                class: "implementation_error".into(),
                detail: format!("loop 区域 {} 缺少 until", region.common.id),
            }));
        };
        let max = region.max.unwrap_or(1_000);
        let mut state = region.state.clone().unwrap_or_else(|| json!({}));
        let mut partial = false;
        for round_index in 0..max {
            let mut round = frame.clone();
            round.state = Some(state.clone());
            let previous_prefix = self.event_prefix.clone();
            self.event_prefix = Some(frame_prefix(
                previous_prefix.as_deref(),
                &region.common.id,
                round_index + 1,
            ));
            let body = self.run_body(doc, prepared, &region.body, &round, nodes);
            self.event_prefix = previous_prefix;
            let body = body?;
            if let Some(error) = body.error {
                return Err(NodeError::Run(error));
            }
            partial |= body.partial;
            if eval_bool(until, &round, &body.nodes, &self.eval_limits)? {
                let value = match &region.output {
                    Some(mapping) => eval(mapping, &round, &body.nodes, None, &self.eval_limits)?,
                    // 停止时不再计算 next；输出「本轮开始时的 /state」。
                    None => state,
                };
                return Ok(NodeOutput { value, partial });
            }
            let next = match &region.next {
                Some(mapping) => eval(mapping, &round, &body.nodes, None, &self.eval_limits)?,
                None => body.sinks.clone(),
            };
            if !next.is_object() {
                return Err(NodeError::Run(RunError {
                    class: "implementation_error".into(),
                    detail: format!("loop 区域 {} 的 next 必须是对象", region.common.id),
                }));
            }
            state = next;
        }
        Err(NodeError::Run(RunError {
            class: "implementation_error".into(),
            detail: format!("loop 区域 {} 未在 {max} 轮内满足 until", region.common.id),
        }))
    }

    fn run_body(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        body: &Graph,
        frame: &Frame,
        outer: &BTreeMap<String, Value>,
    ) -> Result<GraphResult, NodeError> {
        let order = super::validate::order(body);
        if order.len() != body.nodes.len() {
            return Err(NodeError::Fatal(EngineError::Invalid(
                "区域 body 有环".into(),
            )));
        }
        let seed = seed_for_prefix(
            self.log.view(),
            self.event_prefix.as_deref(),
            self.log.store(),
        )?;
        match self.run_graph(doc, prepared, body, &order, frame, outer, &seed) {
            Ok(result) if result.paused => Err(NodeError::Paused),
            Ok(result) => Ok(result),
            Err(error) => Err(NodeError::Fatal(error)),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_recursion(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        recursion: &RecursionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        admission: Value,
        self_edge: Option<&Edge>,
    ) -> Result<NodeOutput, NodeError> {
        let id = recursion.common.id.clone();
        self.start_node(&id, admission)?;
        let result = match recursion.effective_mode() {
            RecursionMode::Iterate => {
                self.recursion_iterate(doc, prepared, recursion, frame, nodes, self_edge)
            }
            RecursionMode::Recurse => {
                self.recursion_recurse(doc, prepared, recursion, frame, nodes, self_edge)
            }
        };
        match result {
            Ok(output) => {
                let attempt = self.attempt_of(&id);
                self.succeed_node(&id, attempt, output.value.clone())?;
                Ok(output)
            }
            Err(NodeError::Run(failure)) => {
                let attempt = self.attempt_of(&id);
                self.fail_node(&id, attempt, failure.clone())?;
                Err(NodeError::Run(failure))
            }
            Err(NodeError::Fatal(error)) => Err(NodeError::Fatal(error)),
            Err(NodeError::Paused) => Err(NodeError::Paused),
            Err(NodeError::ChildPaused(_)) => Err(NodeError::Fatal(EngineError::Invalid(
                "子 run 暂停只能由 subflow 节点处理".into(),
            ))),
        }
    }

    /// `iterate`：单帧循环。`until` 或 self-edge 的 `when` 二选一作为终止；
    /// self-edge 不进入准入/join，只在这里被消费。
    fn recursion_iterate(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        recursion: &RecursionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        self_edge: Option<&Edge>,
    ) -> Result<NodeOutput, NodeError> {
        let max = recursion.max.unwrap_or(1_000);
        let when = self_edge.and_then(|edge| edge.when.as_ref());
        if recursion.until.is_none() && when.is_none() {
            return Err(NodeError::Run(RunError {
                class: "implementation_error".into(),
                detail: format!(
                    "recursion 节点 {} 缺少 until 或 self-edge.when",
                    recursion.common.id
                ),
            }));
        }
        // `in` 缺省 = `/input`；空对象是 serde 默认值的形状。
        let mut state = if recursion
            .input
            .as_object()
            .is_some_and(|map| map.is_empty())
        {
            frame.input.clone()
        } else {
            eval(&recursion.input, frame, nodes, None, &self.eval_limits)?
        };
        let mut partial = false;
        for iteration in 0..max {
            let mut round = frame.clone();
            round.frame = Some(json!({"input": state, "depth": 0}));
            let previous_prefix = self.event_prefix.clone();
            self.event_prefix = Some(frame_prefix(
                previous_prefix.as_deref(),
                &recursion.common.id,
                iteration + 1,
            ));
            let body = self.run_body(doc, prepared, &recursion.body, &round, nodes);
            self.event_prefix = previous_prefix;
            let body = body?;
            if let Some(error) = body.error {
                return Err(NodeError::Run(error));
            }
            partial |= body.partial;
            let output = if recursion.body.nodes.is_empty() {
                state.clone()
            } else {
                body.sinks.clone()
            };
            round.frame = Some(json!({"input": state, "output": output, "depth": 0}));

            let stop = match (&recursion.until, when) {
                (Some(until), _) => eval_bool(until, &round, &body.nodes, &self.eval_limits)?,
                (None, Some(when)) => !eval_bool(when, &round, &body.nodes, &self.eval_limits)?,
                (None, None) => unreachable!("前面已经拒绝没有终止条件的 iterate"),
            };
            if stop {
                let value = match &recursion.output {
                    Some(mapping) => self.eval_out(mapping, output.clone())?,
                    None => output,
                };
                return Ok(NodeOutput { value, partial });
            }
            state = match &recursion.next {
                Some(next) => eval(next, &round, &body.nodes, None, &self.eval_limits)?,
                None => output,
            };
        }
        Err(NodeError::Run(RunError {
            class: "limit".into(),
            detail: format!("iterate 递归在 max={max} 内没有终止"),
        }))
    }

    /// `recurse`：帧栈线性递归。`base` 命中返回 `base_out`；否则 body → next →
    /// 子帧 → combine。`/child/out` 只在 combine 可见。
    fn recursion_recurse(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        recursion: &RecursionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        self_edge: Option<&Edge>,
    ) -> Result<NodeOutput, NodeError> {
        let input = if recursion
            .input
            .as_object()
            .is_some_and(|map| map.is_empty())
        {
            frame.input.clone()
        } else {
            eval(&recursion.input, frame, nodes, None, &self.eval_limits)?
        };
        let mut calls = 0u32;
        let mut partial = false;
        let base_prefix = self.event_prefix.clone();
        let result = self.recurse_frame(
            doc,
            prepared,
            recursion,
            frame,
            nodes,
            self_edge,
            input,
            0,
            None,
            &mut calls,
            &mut partial,
            base_prefix.as_deref(),
        )?;
        let value = match &recursion.output {
            Some(mapping) => self.eval_out(mapping, result)?,
            None => result,
        };
        Ok(NodeOutput { value, partial })
    }

    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    fn recurse_frame(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        recursion: &RecursionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        self_edge: Option<&Edge>,
        input: Value,
        depth: u32,
        parent_measure: Option<i64>,
        calls: &mut u32,
        partial: &mut bool,
        base_prefix: Option<&str>,
    ) -> Result<Value, NodeError> {
        // 帧前缀基于 recursion 节点外层的基准前缀；同一节点的各帧是兄弟，
        // 不互相嵌套（外层已带前缀时再叠加外层路径）。
        let previous_prefix = self.event_prefix.clone();
        self.event_prefix = Some(frame_prefix(base_prefix, &recursion.common.id, depth));
        let result = self.recurse_frame_inner(
            doc,
            prepared,
            recursion,
            frame,
            nodes,
            self_edge,
            input,
            depth,
            parent_measure,
            calls,
            partial,
            base_prefix,
        );
        self.event_prefix = previous_prefix;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn recurse_frame_inner(
        &mut self,
        doc: &FlowDoc,
        prepared: &Prepared,
        recursion: &RecursionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        self_edge: Option<&Edge>,
        input: Value,
        depth: u32,
        parent_measure: Option<i64>,
        calls: &mut u32,
        partial: &mut bool,
        base_prefix: Option<&str>,
    ) -> Result<Value, NodeError> {
        *calls += 1;
        let max_calls = recursion.max_calls.unwrap_or(10_000);
        if *calls > max_calls {
            return Err(NodeError::Run(RunError {
                class: "limit".into(),
                detail: format!("recurse 调用数超过 max_calls={max_calls}"),
            }));
        }
        let max_depth = recursion.max_depth.unwrap_or(64);
        if depth > max_depth {
            return Err(NodeError::Run(RunError {
                class: "limit".into(),
                detail: format!("recurse 深度超过 max_depth={max_depth}"),
            }));
        }

        let mut round = frame.clone();
        round.frame = Some(frame_object(&input, None, depth, None));
        let measure = match &recursion.measure {
            Some(mapping) => {
                let value = eval(mapping, &round, nodes, None, &self.eval_limits)?;
                let value = value.as_i64().ok_or_else(|| {
                    NodeError::Run(RunError {
                        class: "implementation_error".into(),
                        detail: "recurse 的 measure 必须是整数".into(),
                    })
                })?;
                if let Some(parent) = parent_measure {
                    if value >= parent {
                        return Err(NodeError::Run(RunError {
                            class: "implementation_error".into(),
                            detail: format!("recurse measure 未严格递减：{parent} -> {value}"),
                        }));
                    }
                }
                round.frame = Some(frame_object(&input, None, depth, Some(value)));
                Some(value)
            }
            None => None,
        };

        if let Some(base) = &recursion.base {
            if eval_bool(base, &round, nodes, &self.eval_limits)? {
                let Some(base_out) = &recursion.base_out else {
                    return Err(NodeError::Run(RunError {
                        class: "implementation_error".into(),
                        detail: "recurse 缺少 base_out".into(),
                    }));
                };
                return eval(base_out, &round, nodes, None, &self.eval_limits)
                    .map_err(NodeError::from);
            }
        }

        let body = self.run_body(doc, prepared, &recursion.body, &round, nodes);
        let body = body?;
        if let Some(error) = body.error {
            return Err(NodeError::Run(error));
        }
        *partial |= body.partial;
        let output = if recursion.body.nodes.is_empty() {
            input.clone()
        } else {
            body.sinks.clone()
        };
        round.frame = Some(frame_object(&input, Some(&output), depth, measure));

        // self-edge 的 when 为假 = 本帧提前返回（不再压栈）。
        if let Some(when) = self_edge.and_then(|edge| edge.when.as_ref()) {
            if !eval_bool(when, &round, &body.nodes, &self.eval_limits)? {
                return Ok(output);
            }
        }
        let Some(next) = &recursion.next else {
            return Err(NodeError::Run(RunError {
                class: "implementation_error".into(),
                detail: "recurse 缺少 next".into(),
            }));
        };
        let child_input = eval(next, &round, &body.nodes, None, &self.eval_limits)?;
        let child = self.recurse_frame(
            doc,
            prepared,
            recursion,
            frame,
            nodes,
            self_edge,
            child_input,
            depth + 1,
            measure,
            calls,
            partial,
            base_prefix,
        )?;
        round.child = Some(json!({"out": child}));
        let Some(combine) = &recursion.combine else {
            return Err(NodeError::Run(RunError {
                class: "implementation_error".into(),
                detail: "recurse 缺少 combine".into(),
            }));
        };
        eval(combine, &round, &body.nodes, None, &self.eval_limits).map_err(NodeError::from)
    }

    fn exec_subflow(
        &mut self,
        _doc: &FlowDoc,
        subflow: &SubflowNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        admission: Value,
    ) -> Result<NodeOutput, NodeError> {
        let id = subflow.common.id.clone();
        let event = self.event_id(&id);
        let Some(catalog) = self.catalog else {
            return Err(NodeError::Fatal(EngineError::Unsupported(
                "subflow 需要 FlowCatalog；P4 接控制面".into(),
            )));
        };
        let child_doc = match catalog.resolve(&subflow.flow, subflow.version.as_deref()) {
            Some(doc) => doc,
            None => {
                let failure = RunError {
                    class: "subflow_not_found".into(),
                    detail: format!("找不到 flow {}", subflow.flow),
                };
                let attempt = self.start_node(&id, admission)?;
                self.fail_node(&id, attempt, failure.clone())?;
                return Err(NodeError::Run(failure));
            }
        };
        let attempts = subflow
            .policy
            .retry
            .as_ref()
            .and_then(|retry| retry.attempts)
            .map(u32::from)
            .unwrap_or(1)
            .max(1);
        let backoff = subflow
            .policy
            .retry
            .as_ref()
            .and_then(|retry| retry.backoff_ms)
            .unwrap_or(0);
        let timeout_ms = subflow
            .policy
            .timeout_secs
            .map(|secs| secs.saturating_mul(1_000));
        // 写目标非幂等时不允许重试；加载期也会拒绝，这里防御。
        if attempts > 1
            && child_doc.contract.effect == Effect::Write
            && !child_doc.contract.idempotent
        {
            let failure = RunError {
                class: "implementation_error".into(),
                detail: format!("非幂等写子流 {} 不能重试", child_doc.id),
            };
            let attempt = self.start_node(&id, admission)?;
            self.fail_node(&id, attempt, failure.clone())?;
            return Err(NodeError::Run(failure));
        }
        // attempts 是总派发次数；恢复后续跑时从已有的 attempts 接着算。
        let existing = self.node_attempts(&id);
        let total = attempts.max(existing + 1);
        let mut remaining = total - existing;
        // 从子 run 的暂停里恢复：复用记录的父节点 attempt 与 child run，
        // 不再按新 attempt 另开一条。
        let mut reuse = self.reuse_child(&event, existing);
        while remaining > 0 {
            if self.cancelled() {
                return Err(NodeError::Fatal(EngineError::Cancelled));
            }
            // 操作员暂停：上一个 child 已经收尾（终态或暂停），不再开下一条。
            if self.pause_requested() {
                append_manual_pause(self.log, self.epoch_ms)?;
                return Err(NodeError::Paused);
            }
            remaining -= 1;
            let (attempt, child_override) = match reuse.take() {
                Some(child) => (child.attempt, Some(child.run_id)),
                None => (self.start_node(&id, admission.clone())?, None),
            };
            let deadline = timeout_ms.map(|timeout| self.clock.now_ms().saturating_add(timeout));
            let outcome = self.drive_subflow(
                &child_doc,
                subflow,
                frame,
                nodes,
                attempt,
                deadline,
                child_override,
            );
            let failure = match outcome {
                Ok(child) => {
                    let value = match &subflow.output {
                        Some(mapping) => {
                            eval(mapping, frame, nodes, Some(&child.value), &self.eval_limits)?
                        }
                        None => child.value,
                    };
                    self.succeed_node(&id, attempt, value.clone())?;
                    return Ok(NodeOutput {
                        value,
                        partial: child.partial,
                    });
                }
                Err(NodeError::Run(failure)) => failure,
                Err(NodeError::Fatal(error)) => return Err(NodeError::Fatal(error)),
                Err(NodeError::Paused) => return Err(NodeError::Paused),
                Err(NodeError::ChildPaused(info)) => {
                    self.pause_child(&info, &event)?;
                    return Err(NodeError::Paused);
                }
            };
            if remaining > 0 && retryable(&failure) {
                self.attempt_failed(&id, attempt, &failure, backoff)?;
                self.clock.sleep(backoff);
                continue;
            }
            self.fail_node(&id, attempt, failure.clone())?;
            return Err(NodeError::Run(failure));
        }
        Err(NodeError::Run(RunError {
            class: "implementation_error".into(),
            detail: format!("subflow {id} 的重试循环没有执行"),
        }))
    }

    fn node_attempts(&self, id: &str) -> u32 {
        let event = self.event_id(id);
        self.log
            .view()
            .nodes
            .get(&event)
            .map(|node| node.attempts)
            .unwrap_or(0)
    }

    fn reuse_child(&self, event: &str, existing: u32) -> Option<ChildRef> {
        let child = self.log.view().children.get(event)?.clone();
        let node = self.log.view().nodes.get(event)?;
        (node.state == NodeState::Started
            && node.attempts == child.attempt
            && child.attempt == existing)
            .then_some(child)
    }

    fn attempt_failed(
        &mut self,
        id: &str,
        attempt: u32,
        error: &RunError,
        retry_in_ms: u64,
    ) -> Result<(), NodeError> {
        append_attempt_failed(
            self.log,
            self.event_id(id),
            attempt,
            error,
            retry_in_ms,
            self.epoch_ms,
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn drive_subflow(
        &mut self,
        child_doc: &FlowDoc,
        subflow: &SubflowNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        attempt: u32,
        deadline: Option<u64>,
        child_override: Option<String>,
    ) -> Result<NodeOutput, NodeError> {
        let input = eval(&subflow.input, frame, nodes, None, &self.eval_limits)?;
        let params = crate::flow::params::resolve(child_doc, None).map_err(NodeError::Run)?;
        // child run id 必须标识「父 run + 父节点（含帧坐标）+ attempt」；
        // 帧里的同一 subflow 节点每项/每轮都是不同的 child。`/` 先编码。
        let parent_event = self.event_id(&subflow.common.id);
        let run_id = child_override.unwrap_or_else(|| {
            format!(
                "{}.{}.{}.{}",
                self.log.view().run_id,
                run_id_component(&parent_event),
                attempt,
                child_doc.id
            )
        });
        let recursion = self.subflow_recursion(child_doc, &input)?;
        let child_plan = compile(child_doc).map_err(|issues| {
            NodeError::Run(RunError {
                class: "subflow_invalid".into(),
                detail: format!(
                    "子流 {} 校验失败（{} 个 issue）",
                    child_doc.id,
                    issues.len()
                ),
            })
        })?;
        let store = self.log.store().clone();
        let queued = RunQueued {
            flow: child_doc.id.clone(),
            version: child_doc.version.clone(),
            input: Some(input),
            params: Some(params),
            trigger: None,
            bindings: None,
        };
        let mut child_log = open_child_log(&store, &run_id, queued, &self.resolved, self.epoch_ms)
            .map_err(|error| match error {
                EngineError::Rejected(rejected) => NodeError::Run(rejected),
                other => NodeError::Fatal(other),
            })?;
        let child_view = {
            let mut child_env = Drive {
                clock: self.clock,
                cache: self.cache,
                catalog: self.catalog,
                cancel: self.cancel.clone(),
                pause: self.pause_token.clone(),
                eval: self.eval_limits,
                epoch_ms: self.epoch_ms,
                recursion,
                deadline_ms: deadline,
            };
            drive(
                &mut child_log,
                child_doc,
                &child_plan,
                self.router,
                &mut child_env,
            )
            .map_err(|error| match error {
                // 子流的绑定/策略拒绝按节点失败收口，不升级为父 run 的
                // 基础设施错误。
                EngineError::Rejected(rejected) => NodeError::Run(rejected),
                other => NodeError::Fatal(other),
            })?
        };
        if !child_view.is_terminal() {
            return Err(NodeError::ChildPaused(Box::new(
                child_pause_of(&run_id, &child_view).map_err(NodeError::Fatal)?,
            )));
        }
        match child_view.status {
            RunStatus::Succeeded => {
                match crate::flow::runlog::resolved_run_output(&store, &child_view) {
                    // 子 run 的输出可能已经 blob 投影；父节点拿到完整 reply。
                    Ok(value) => Ok(NodeOutput {
                        value,
                        partial: child_view.partial,
                    }),
                    // child 已终态但 reply 读不回：按 ADR-0055 §5 暂停等 recover。
                    Err(error) => {
                        crate::platform::log::record(
                            crate::platform::log::Level::Warn,
                            &format!(
                                "flow run {}: 子 run {run_id} 的 reply blob 读不回（{error}）；节点 {parent_event} 暂停等 recover",
                                self.log.view().run_id
                            ),
                        );
                        self.pause_interrupted(&parent_event)?;
                        Err(NodeError::Paused)
                    }
                }
            }
            RunStatus::Failed => Err(NodeError::Run(child_view.error.unwrap_or(RunError {
                class: "subflow_failed".into(),
                detail: format!("子 run {run_id} 失败但没有 error"),
            }))),
            RunStatus::Cancelled => {
                let timed_out = child_view
                    .error
                    .as_ref()
                    .is_some_and(|error| error.detail == "timeout")
                    || deadline.is_some_and(|deadline| self.clock.now_ms() >= deadline);
                if timed_out {
                    Err(NodeError::Run(timeout_failure(&run_id, deadline)))
                } else {
                    Err(NodeError::Run(RunError {
                        class: "cancelled".into(),
                        detail: child_view
                            .error
                            .map(|error| error.detail)
                            .unwrap_or_else(|| format!("子 run {run_id} 被取消")),
                    }))
                }
            }
            other => Err(NodeError::Fatal(EngineError::Invalid(format!(
                "子 run {run_id} 停在了 {other:?}"
            )))),
        }
    }

    /// 跨 flow 递归组的帧推进：进入组、校验度量/深度/调用数，或普通子流。
    fn subflow_recursion(
        &mut self,
        child: &FlowDoc,
        input: &Value,
    ) -> Result<Option<RecursionCtx>, NodeError> {
        let decl = child.contract.recursion.as_ref();
        match (&self.recursion, decl) {
            (None, None) => Ok(None),
            (None, Some(decl)) => {
                let measure = measure_of(child, decl, input, &self.eval_limits)?;
                Ok(Some(RecursionCtx {
                    group: decl.group.clone().unwrap_or_else(|| child.id.clone()),
                    depth: 0,
                    max_depth: decl.max_depth.unwrap_or(64),
                    max_calls: decl.max_calls.unwrap_or(10_000),
                    calls: Rc::new(Cell::new(1)),
                    measure,
                }))
            }
            (Some(parent), Some(decl)) => {
                let group = decl.group.clone().unwrap_or_else(|| child.id.clone());
                if group != parent.group {
                    return Err(NodeError::Run(RunError {
                        class: "implementation_error".into(),
                        detail: format!("递归组调用要求同一 group：{} vs {}", parent.group, group),
                    }));
                }
                // 护栏顺序按规格 §7.4.9 5：深度 → 总调用数 → 度量。
                let depth = parent.depth + 1;
                if depth > parent.max_depth {
                    return Err(NodeError::Run(RunError {
                        class: "limit".into(),
                        detail: format!("递归深度超过 max_depth={}", parent.max_depth),
                    }));
                }
                let calls = parent.calls.get() + 1;
                if calls > parent.max_calls {
                    return Err(NodeError::Run(RunError {
                        class: "limit".into(),
                        detail: format!("递归调用数超过 max_calls={}", parent.max_calls),
                    }));
                }
                let measure = measure_of(child, decl, input, &self.eval_limits)?;
                if measure >= parent.measure {
                    return Err(NodeError::Run(RunError {
                        class: "implementation_error".into(),
                        detail: format!(
                            "递归 measure 未严格递减：{} -> {}（flow {}）",
                            parent.measure, measure, child.id
                        ),
                    }));
                }
                parent.calls.set(calls);
                Ok(Some(RecursionCtx {
                    depth,
                    measure,
                    ..parent.clone()
                }))
            }
            (Some(_), None) => Err(NodeError::Run(RunError {
                class: "implementation_error".into(),
                detail: format!(
                    "递归组成员只能调用已声明 contract.recursion 的 flow（{} 未声明）",
                    child.id
                ),
            })),
        }
    }

    fn event_id(&self, id: &str) -> String {
        frame_event_id(self.event_prefix.as_deref(), id)
    }

    fn start_node(&mut self, id: &str, admission: Value) -> Result<u32, NodeError> {
        let event = self.event_id(id);
        let attempt = next_attempt(self.log, &event);
        self.log.append(
            EventKind::NodeStarted(NodeStarted {
                node: event,
                attempt,
                admission: Some(admission),
            }),
            self.epoch_ms,
        )?;
        self.log.commit()?;
        Ok(attempt)
    }

    fn attempt_of(&self, id: &str) -> u32 {
        let event = self.event_id(id);
        self.log
            .view()
            .nodes
            .get(&event)
            .map(|node| node.attempts)
            .unwrap_or(1)
    }

    fn succeed_node(&mut self, id: &str, attempt: u32, output: Value) -> Result<(), NodeError> {
        let event = self.event_id(id);
        self.log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: event,
                attempt,
                output: Some(output),
                blob: None,
                preview: None,
                cached: false,
            }),
            self.epoch_ms,
        )?;
        self.log.commit()?;
        Ok(())
    }

    fn fail_node(&mut self, id: &str, attempt: u32, error: RunError) -> Result<(), NodeError> {
        let event = self.event_id(id);
        self.log.append(
            EventKind::NodeFailed(NodeFailed {
                node: event,
                attempt,
                error,
            }),
            self.epoch_ms,
        )?;
        self.log.commit()?;
        Ok(())
    }

    /// recursion 的 `out` 只读 `/result`（规格 §7.4.10 作用域表）。
    fn eval_out(&self, mapping: &Value, result: Value) -> Result<Value, RunError> {
        let frame = Frame {
            input: Value::Null,
            params: json!({}),
            consts: BTreeMap::new(),
            item: None,
            index: None,
            state: None,
            frame: None,
            result: Some(result),
            child: None,
        };
        eval(mapping, &frame, &BTreeMap::new(), None, &self.eval_limits)
    }

    fn finish(&mut self, terminal: Terminal) -> Result<(), EngineError> {
        let event = match terminal {
            Terminal::Succeeded { output, partial } => EventKind::RunSucceeded(RunSucceeded {
                output: Some(output),
                blob: None,
                preview: None,
                partial,
            }),
            Terminal::Failed(error) => EventKind::RunFailed(RunFailed { error }),
        };
        self.log.append(event, self.epoch_ms)?;
        self.log.commit()?;
        Ok(())
    }
}

enum Terminal {
    Succeeded { output: Value, partial: bool },
    Failed(RunError),
}

impl Clone for Terminal {
    fn clone(&self) -> Terminal {
        match self {
            Terminal::Succeeded { output, partial } => Terminal::Succeeded {
                output: output.clone(),
                partial: *partial,
            },
            Terminal::Failed(error) => Terminal::Failed(error.clone()),
        }
    }
}

struct Executor<'a, R: CapabilityRouter> {
    log: &'a mut RunLog,
    frame: &'a Frame,
    /// 表达式作用域里的节点包络（id → `{out|error}`）。
    nodes: &'a BTreeMap<String, Value>,
    router: &'a mut R,
    clock: &'a mut dyn Clock,
    cache: &'a mut CallCache,
    /// 协作式取消令牌；每次派发前检查。
    cancel: Option<&'a Cancel>,
    /// 操作员暂停令牌；每次派发前检查（重试的第二次派发也算一次新派发）。
    pause: Option<&'a Pause>,
    /// 子 subflow 的 run deadline；provider deadline 取它与节点自身 timeout 的较小值。
    run_deadline: Option<u64>,
    epoch_ms: u64,
    /// 表达式求值上限；与父 [`Engine`] 同一份。
    eval_limits: Limits,
    /// recursion body 的帧前缀；事件 id 用 `<prefix>/<id>`。
    prefix: Option<String>,
}

impl<R: CapabilityRouter> Executor<'_, R> {
    fn value(
        &mut self,
        value: &crate::flow::doc::ValueNode,
        admission: Value,
    ) -> Result<Value, NodeError> {
        let id = value.common.id.clone();
        let event = frame_event_id(self.prefix.as_deref(), &id);
        let attempt = next_attempt(self.log, &event);
        self.start(&event, attempt, admission)?;
        match self.eval_mapping(&value.output, None) {
            Ok(output) => {
                self.succeed(&event, attempt, output.clone(), false)?;
                Ok(output)
            }
            Err(error) => self.fail(&event, attempt, error),
        }
    }

    fn task(
        &mut self,
        task: &TaskNode,
        binding: &ResolvedBinding,
        policy: &CompiledPolicy,
        admission: Value,
    ) -> Result<Value, NodeError> {
        let id = task.common.id.clone();
        let event = frame_event_id(self.prefix.as_deref(), &id);
        let mut attempt = next_attempt(self.log, &event);
        // `attempts` 是这条节点整个生命周期内的总派发次数；恢复时的 in-flight
        // 重派发不重置预算，预算已用尽时只允许那一次、不再重试。
        let last_attempt = policy.attempts.max(attempt);
        loop {
            if self.cancel.is_some_and(Cancel::is_cancelled) {
                return Err(NodeError::Fatal(EngineError::Cancelled));
            }
            // 操作员暂停：上一次 attempt 已经收尾（成功就返回了，失败则写在
            // `node.attempt_failed` 里），下一次派发前停整条 run。
            if self.pause.is_some_and(Pause::is_paused) {
                append_manual_pause(self.log, self.epoch_ms)?;
                return Err(NodeError::Paused);
            }
            self.start(&event, attempt, admission.clone())?;

            let call_input = match self.eval_mapping(&task.input, None) {
                Ok(input) => input,
                Err(error) => return self.fail(&event, attempt, error),
            };
            let cache_key = policy
                .cache
                .map(|_| policy::cache_key(binding, &call_input));
            if let (Some(_), Some(key)) = (policy.cache, cache_key.as_ref()) {
                if let Some(reply) = self.cache.get(key, self.clock.now_ms()) {
                    return self.succeed_mapped(&event, attempt, &reply, task, true);
                }
            }

            let own_deadline = policy
                .timeout_ms
                .map(|timeout| self.clock.now_ms().saturating_add(timeout));
            // provider 拿到的是「节点 timeout」与「父 subflow deadline」的较小值。
            let deadline_ms = match (own_deadline, self.run_deadline) {
                (Some(own), Some(run)) => Some(own.min(run)),
                (own, run) => own.or(run),
            };
            let mut sink = policy.stream.as_ref().map(StreamSink::new);
            let outcome = {
                let mut callback = |chunk: Value| -> Result<(), RunError> {
                    match sink.as_mut() {
                        Some(sink) => sink.push(chunk),
                        None => Ok(()),
                    }
                };
                let mut context = CallContext {
                    deadline_ms,
                    sink: if policy.stream.is_some() {
                        Some(&mut callback)
                    } else {
                        None
                    },
                };
                self.router
                    .call(&task.uses, binding, &call_input, &mut context)
            };
            let stream_error = sink.as_mut().and_then(|sink| sink.error().cloned());
            let stream_value = sink.map(StreamSink::finish);
            // 协作式 deadline 的事后兜底：provider 返回时已经过点，就算它返回
            // 成功也按 timeout 失败处理（写能力已可能发生副作用，安全门决定是否重试）。
            let timed_out = deadline_ms.is_some_and(|deadline| self.clock.now_ms() >= deadline);

            let failure = match outcome {
                Ok(reply) => {
                    if let Some(error) = stream_error {
                        Some((error, Retry::Never))
                    } else if timed_out {
                        Some((self.timeout_error(&id, deadline_ms), Retry::Transient))
                    } else {
                        let reply = stream_value.unwrap_or(reply);
                        if let (Some(plan), Some(key)) = (policy.cache, cache_key) {
                            self.cache
                                .put(key, reply.clone(), self.clock.now_ms(), plan);
                        }
                        return self.succeed_mapped(&event, attempt, &reply, task, false);
                    }
                }
                Err(call_error) => Some(match stream_error {
                    Some(error) => (error, Retry::Never),
                    None if timed_out => (self.timeout_error(&id, deadline_ms), Retry::Transient),
                    None => (call_error.error, call_error.retry),
                }),
            };
            let (error, retry) = failure.expect("成功分支已经返回");
            // 策略编译已拒绝「非幂等写 + attempts > 1」，这里只看预算。
            let retry_allowed = retry == Retry::Transient && attempt < last_attempt;
            if !retry_allowed {
                return self.fail(&event, attempt, error);
            }
            append_attempt_failed(
                self.log,
                event.clone(),
                attempt,
                &error,
                policy.backoff_ms,
                self.epoch_ms,
            )?;
            self.clock.sleep(policy.backoff_ms);
            attempt += 1;
        }
    }

    fn timeout_error(&self, id: &str, deadline_ms: Option<u64>) -> RunError {
        RunError {
            class: "timeout".into(),
            detail: format!(
                "节点 {id} 在 deadline {} 之后才返回",
                deadline_ms.unwrap_or_default()
            ),
        }
    }

    /// reply → 节点 `out` 映射 → `node.succeeded`。
    fn succeed_mapped(
        &mut self,
        id: &str,
        attempt: u32,
        reply: &Value,
        task: &TaskNode,
        cached: bool,
    ) -> Result<Value, NodeError> {
        let mapped = match &task.output {
            Some(mapping) => match self.eval_mapping(mapping, Some(reply)) {
                Ok(output) => output,
                Err(error) => return self.fail(id, attempt, error),
            },
            None => reply.clone(),
        };
        self.succeed(id, attempt, mapped.clone(), cached)?;
        Ok(mapped)
    }

    fn start(&mut self, id: &str, attempt: u32, admission: Value) -> Result<(), NodeError> {
        self.log.append(
            EventKind::NodeStarted(NodeStarted {
                node: id.to_string(),
                attempt,
                admission: Some(admission),
            }),
            self.epoch_ms,
        )?;
        // intent 必须先落盘再产生副作用（ADR-0055）。
        self.log.commit()?;
        Ok(())
    }

    fn succeed(
        &mut self,
        id: &str,
        attempt: u32,
        output: Value,
        cached: bool,
    ) -> Result<(), NodeError> {
        self.log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: id.to_string(),
                attempt,
                output: Some(output),
                blob: None,
                preview: None,
                cached,
            }),
            self.epoch_ms,
        )?;
        match self.log.boundary(self.epoch_ms)? {
            Boundary::Continue | Boundary::Compacted { .. } => Ok(()),
            Boundary::Paused(_) | Boundary::Failed(_) => Err(NodeError::Fatal(
                EngineError::Unsupported("journal 达到上限；retention 策略归 P4".into()),
            )),
        }
    }

    fn fail(&mut self, id: &str, attempt: u32, error: RunError) -> Result<Value, NodeError> {
        self.log.append(
            EventKind::NodeFailed(NodeFailed {
                node: id.to_string(),
                attempt,
                error: error.clone(),
            }),
            self.epoch_ms,
        )?;
        self.log.commit()?;
        Err(NodeError::Run(error))
    }

    fn eval_mapping(&self, mapping: &Value, reply: Option<&Value>) -> Result<Value, RunError> {
        eval(mapping, self.frame, self.nodes, reply, &self.eval_limits)
    }
}

fn next_attempt(log: &RunLog, id: &str) -> u32 {
    log.view()
        .nodes
        .get(id)
        .map(|node| node.attempts)
        .unwrap_or(0)
        + 1
}

fn admit(
    node: &Node,
    incoming: &[&Edge],
    outcomes: &BTreeMap<String, Outcome>,
    nodes: &BTreeMap<String, Value>,
    frame: &Frame,
    limits: &Limits,
) -> Result<Admission, RunError> {
    let mut armed = 0usize;
    let mut no_failure = true;
    let mut edges = Map::new();
    for edge in incoming {
        let source = &outcomes[&edge.from];
        let on_match = match edge.on {
            EdgeOn::Success => matches!(source, Outcome::Succeeded(_)),
            EdgeOn::Failure => matches!(source, Outcome::Failed(_)),
            EdgeOn::Skipped => matches!(source, Outcome::Skipped),
            EdgeOn::Settled => true,
        };
        // `when` 只在 `on` 命中时求值：失败源上的 success 边即使带 when，也不该
        // 因为读不到 `/out` 把整条 run 拖成实现错误。
        let when_match = match &edge.when {
            Some(when) if on_match => eval_bool(when, frame, nodes, limits)?,
            Some(_) => false,
            None => true,
        };
        let is_armed = on_match && when_match;
        if is_armed {
            armed += 1;
        }
        if !matches!(source, Outcome::Succeeded(_) | Outcome::Skipped) {
            no_failure = false;
        }
        edges.insert(
            format!("{}->{}", edge.from, edge.to),
            json!({
                "on_match": on_match,
                "when_match": when_match,
                "armed": is_armed,
            }),
        );
    }
    let join = node.common().join;
    let mode = match join {
        Join::All => "all",
        Join::Any => "any",
        Join::Quorum(_) => "quorum",
        Join::BestEffort => "best_effort",
        Join::NoFailure => "no_failure",
    };
    let admitted = match join {
        Join::All => armed == incoming.len(),
        Join::Any => armed >= 1,
        Join::Quorum(count) => armed >= count as usize,
        Join::BestEffort => true,
        Join::NoFailure => no_failure,
    };
    let mut record = Map::new();
    record.insert("mode".into(), Value::from(mode));
    if let Join::Quorum(count) = join {
        record.insert("n".into(), Value::from(count));
    }
    record.insert("edges".into(), Value::Object(edges));
    record.insert("admitted".into(), Value::Bool(admitted));
    Ok(Admission {
        admitted,
        record: Value::Object(record),
    })
}

/// 一次准入的判定与可写进 journal 的记录（IR 规格 §6）。
struct Admission {
    admitted: bool,
    record: Value,
}

fn sinks_of(graph: &Graph, outcomes: &BTreeMap<String, Outcome>) -> Value {
    let mut sinks: Vec<&Node> = graph
        .nodes
        .iter()
        .filter(|node| {
            // self-edge 不是调度边：recursion 节点没有普通出边时仍是 sink。
            !graph
                .edges
                .iter()
                .any(|edge| edge.from == node.id() && edge.from != edge.to)
        })
        .collect();
    sinks.sort_by(|left, right| left.id().cmp(right.id()));
    let mut map = Map::new();
    for sink in &sinks {
        if let Some(Outcome::Succeeded(value)) = outcomes.get(sink.id()) {
            map.insert(sink.id().to_string(), value.clone());
        }
    }
    if sinks.len() == 1 {
        return outcomes
            .get(sinks[0].id())
            .and_then(|outcome| match outcome {
                Outcome::Succeeded(value) => Some(value.clone()),
                _ => None,
            })
            .unwrap_or(Value::Null);
    }
    Value::Object(map)
}

fn output_of(doc: &FlowDoc, result: &GraphResult) -> Result<Value, RunError> {
    if let Some(entry) = &doc.interface.capability {
        if let Some(id) = &entry.output {
            return result.values.get(id).cloned().ok_or_else(|| RunError {
                class: "implementation_error".into(),
                detail: format!("回复节点 {id} 没有成功输出"),
            });
        }
    }
    Ok(result.sinks.clone())
}

fn frame_object(input: &Value, output: Option<&Value>, depth: u32, measure: Option<i64>) -> Value {
    let mut map = Map::new();
    map.insert("input".into(), input.clone());
    map.insert("depth".into(), Value::from(depth));
    if let Some(output) = output {
        map.insert("output".into(), output.clone());
    }
    if let Some(measure) = measure {
        map.insert("measure".into(), Value::from(measure));
    }
    Value::Object(map)
}

/// 写 `node.attempt_failed`；task 与 subflow 重试共用同一事件形状。
fn append_attempt_failed(
    log: &mut RunLog,
    node: String,
    attempt: u32,
    error: &RunError,
    retry_in_ms: u64,
    epoch_ms: u64,
) -> Result<(), LogError> {
    log.append(
        EventKind::NodeAttemptFailed(NodeAttemptFailed {
            node,
            attempt,
            error: error.clone(),
            retry_in_ms,
        }),
        epoch_ms,
    )?;
    Ok(())
}

/// 确定性失败不重试（规格：`Retry::Never` 的同一类错误不再派发）。
fn retryable(error: &RunError) -> bool {
    !matches!(
        error.class.as_str(),
        "implementation_error"
            | "limit"
            | "binding_missing"
            | "provider_unknown"
            | "provider_contract"
            | "subflow_invalid"
            | "subflow_not_found"
            | "unsupported"
            | "invalid_expression"
            | "eval_failed"
            | "not_paused"
            | "stale_recovery"
            | "stale_wait"
            | "invalid_input"
            | "cancelled"
    )
}

/// 子 run deadline 到点时的父节点失败。
fn timeout_failure(subject: &str, deadline: Option<u64>) -> RunError {
    RunError {
        class: "timeout".into(),
        detail: format!(
            "节点 {subject} 在 deadline {} 之后仍未完成",
            deadline.unwrap_or_default()
        ),
    }
}

/// recursion body 内的事件 id：`<prefix>/<id>`；没有帧前缀时保持原 id。
fn frame_event_id(prefix: Option<&str>, id: &str) -> String {
    match prefix {
        Some(prefix) => format!("{prefix}/{id}"),
        None => id.to_string(),
    }
}

/// 去掉帧前缀后的图节点 id；用于 run 视图与 prepare 的对齐。
fn logical_node_id(id: &str) -> &str {
    id.rsplit_once('/').map(|(_, id)| id).unwrap_or(id)
}

/// 帧前缀：嵌套时叠加 `parent/<node>#<frame>`。
fn frame_prefix(parent: Option<&str>, node: &str, frame: u32) -> String {
    match parent {
        Some(parent) => format!("{parent}/{node}#{frame}"),
        None => format!("{node}#{frame}"),
    }
}

/// 帧限定的事件 id 进 child run id 前做文件名安全编码（`/` 是路径分隔符）。
fn run_id_component(id: &str) -> String {
    id.replace('%', "%25").replace('/', "%2F")
}

/// 跨 flow 递归的帧度量：只读 `/input`（run 没有 `/params`）。
fn measure_of(
    doc: &FlowDoc,
    decl: &RecursionDecl,
    input: &Value,
    limits: &Limits,
) -> Result<i64, NodeError> {
    let Some(mapping) = &decl.measure else {
        return Err(NodeError::Run(RunError {
            class: "implementation_error".into(),
            detail: format!("flow {} 的 contract.recursion 缺少 measure", doc.id),
        }));
    };
    let frame = Frame {
        input: input.clone(),
        params: json!({}),
        consts: doc.constants.clone(),
        item: None,
        index: None,
        state: None,
        frame: None,
        result: None,
        child: None,
    };
    let value = eval(mapping, &frame, &BTreeMap::new(), None, limits)?;
    value.as_i64().ok_or_else(|| {
        NodeError::Run(RunError {
            class: "implementation_error".into(),
            detail: format!("flow {} 的 measure 必须是整数", doc.id),
        })
    })
}

fn eval(
    mapping: &Value,
    frame: &Frame,
    nodes: &BTreeMap<String, Value>,
    reply: Option<&Value>,
    limits: &Limits,
) -> Result<Value, RunError> {
    let expression = Expr::parse(mapping).map_err(|error| RunError {
        class: "invalid_expression".into(),
        detail: error.detail,
    })?;
    let scope = Scope {
        input: &frame.input,
        params: &frame.params,
        consts: &frame.consts,
        nodes,
        reply,
        item: frame.item.as_ref(),
        index: frame.index,
        state: frame.state.as_ref(),
        frame: frame.frame.as_ref(),
        result: frame.result.as_ref(),
        child: frame.child.as_ref(),
        acc: None,
        chunk: None,
    };
    expr::eval_with_limits(&expression, &scope, limits).map_err(|error| RunError {
        // 求值预算撞上限是确定性失败，单独归到 `limit`；类型/路径等其它求值
        // 错误仍是 `eval_failed`。
        class: match error.kind {
            EvalErrorKind::Limit => "limit",
            _ => "eval_failed",
        }
        .into(),
        detail: error.detail,
    })
}

fn eval_bool(
    mapping: &Value,
    frame: &Frame,
    nodes: &BTreeMap<String, Value>,
    limits: &Limits,
) -> Result<bool, RunError> {
    eval(mapping, frame, nodes, None, limits)?
        .as_bool()
        .ok_or_else(|| RunError {
            class: "eval_failed".into(),
            detail: "条件表达式必须返回布尔".into(),
        })
}

#[cfg(test)]
mod blob_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod pause_tests;

#[cfg(test)]
mod frame_tests;

#[cfg(test)]
mod scheduler_tests;
