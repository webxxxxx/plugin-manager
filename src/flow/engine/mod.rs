//! P1-C 的执行循环：`task` / `value` 链 + 绑定解析 + 调用策略。
//!
//! run 起点：
//! - `queued`：把调用方的 bindings 解析成 provider 声明，先写 `run.bound`，
//!   再写 `run.started`；绑定缺失、provider 契约不满足或策略不安全时，在写任何
//!   事件之前拒绝，run 留在 `queued`。
//! - `paused(interrupted)`：只使用 `run.bound` 里持久化的结果，不重新解析；
//!   in-flight 节点只有只读或幂等写才会自动重派发。非幂等写停在 `paused`，
//!   等 P3 的人工 retry/fail。
//!
//! 每个 attempt 先写 `node.started`（intent），失败且允许重试时写
//! `node.attempt_failed`；最终失败写 `node.failed` + `run.failed`。
//!
//! `timeout` 是协作式的：`deadline_ms` 交给 provider 在调用内部中止；引擎在
//! 返回后再检查一次，已过点就按 timeout 失败处理。同步调用没有抢占，provider
//! 仍应自己早停，否则它只是在返回后被判超时。

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{json, Value};

use super::binding::{self, Bindings, ResolvedBinding};
use super::compile::Plan;
use super::doc::{EdgeOn, FlowDoc, Node, TaskNode};
use super::event::{
    EventKind, NodeAttemptFailed, NodeFailed, NodeStarted, NodeSucceeded, RunBound, RunFailed,
    RunSucceeded,
};
use super::expr::{self, Expr, Scope};
use super::journal::Boundary;
use super::policy::{self, CallCache, Clock, CompiledPolicy};
use super::provider::{CallContext, CallError, Retry};
use super::run::{NodeState, PauseReason, RunError, RunStatus, RunView};
use super::runlog::{LogError, RunLog};
use super::stream::StreamSink;

/// 能力调用 seam：run 起点解析一次，之后按解析结果派发。
pub trait CapabilityRouter {
    /// `uses` → provider 声明；缺失/未注册/契约不满足都返回明确错误。
    fn resolve(&mut self, uses: &str, bindings: &Bindings) -> Result<ResolvedBinding, RunError>;
    /// 一次派发。`deadline_ms` 是 run 内的绝对时间，provider 负责在内部中止。
    fn call(
        &mut self,
        binding: &ResolvedBinding,
        input: &Value,
        ctx: &mut CallContext<'_>,
    ) -> Result<Value, CallError>;
}

/// 执行循环在「不能跑」和「跑出失败」之外的基础设施错误。
pub enum EngineError {
    Log(LogError),
    /// 文档形状超出当前阶段的范围（不是运行失败）。
    Unsupported(String),
    /// run 起点的绑定或策略拒绝；没有写任何事件，run 仍在 `queued`。
    Rejected(RunError),
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Log(error) => write!(formatter, "{error}"),
            EngineError::Unsupported(detail) => formatter.write_str(detail),
            EngineError::Rejected(error) => write!(formatter, "{}: {}", error.class, error.detail),
        }
    }
}

impl fmt::Debug for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl std::error::Error for EngineError {}

impl From<LogError> for EngineError {
    fn from(error: LogError) -> EngineError {
        EngineError::Log(error)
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
}

type Prepared = BTreeMap<String, NodePlan>;

/// 用系统时钟和一次性的 run 内缓存推进一条 run。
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

/// 显式注入时钟与缓存；测试与 P4 的事件循环用这一层。
pub fn run_with<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    clock: &mut dyn Clock,
    cache: &mut CallCache,
    epoch_ms: u64,
) -> Result<RunView, EngineError> {
    ensure_chain(doc, plan)?;
    if !doc.contract.params.is_empty() {
        return Err(EngineError::Unsupported(
            "contract.params 由 P4 的 run 启动参数注入；本阶段不接受带参数的文档".into(),
        ));
    }

    let prepared = match log.view().status {
        RunStatus::Queued => {
            let resolved = match log.view().bindings.clone() {
                Some(bindings) => bindings,
                None => resolve_bindings(log, doc, router)?,
            };
            let nodes = prepare(doc, plan, &resolved)?;
            if log.view().bindings.is_none() {
                log.append(
                    EventKind::RunBound(RunBound { bindings: resolved }),
                    epoch_ms,
                )?;
            }
            log.append(EventKind::RunStarted, epoch_ms)?;
            nodes
        }
        RunStatus::Paused if log.view().pause_reason == Some(PauseReason::Interrupted) => {
            let resolved = match log.view().bindings.clone() {
                Some(resolved) => resolved,
                None if binding::requirements(doc).is_empty() => BTreeMap::new(),
                None => {
                    return Err(EngineError::Rejected(RunError {
                        class: binding::CLASS_MISSING.into(),
                        detail: "run 没有绑定解析结果（旧 P1-A journal），不能继续".into(),
                    }))
                }
            };
            let nodes = prepare(doc, plan, &resolved)?;
            let unsafe_in_flight = plan.order.iter().any(|id| {
                log.view()
                    .nodes
                    .get(id)
                    .is_some_and(|node| node.state == NodeState::Started)
                    && matches!(
                        nodes.get(id),
                        Some(NodePlan::Task { binding, .. }) if !binding.retry_safe()
                    )
            });
            if unsafe_in_flight {
                // 非幂等写已经可能发生；停在 paused(interrupted) 等人工决定。
                return Ok(log.view().clone());
            }
            log.append(EventKind::RunResumed, epoch_ms)?;
            nodes
        }
        RunStatus::Paused => {
            return Err(EngineError::Unsupported(
                "只有 interrupted 暂停可以续跑".into(),
            ))
        }
        RunStatus::Running => {
            return Err(EngineError::Unsupported(
                "run 已在执行；崩溃恢复先调用 recover".into(),
            ))
        }
        RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => {
            return Ok(log.view().clone())
        }
    };

    let input = log.view().input.clone().unwrap_or(Value::Null);
    let params = json!({});
    let mut outputs: BTreeMap<String, Value> = log
        .view()
        .nodes
        .iter()
        .filter(|(_, node)| node.state == NodeState::Succeeded)
        .filter_map(|(id, node)| node.output.clone().map(|output| (id.clone(), output)))
        .collect();

    for id in &plan.order {
        match log.view().nodes.get(id).map(|node| node.state) {
            Some(NodeState::Succeeded) | Some(NodeState::Skipped) => continue,
            Some(NodeState::Started) => {}
            Some(NodeState::Failed) | None => {}
        }
        let node = doc
            .graph
            .nodes
            .iter()
            .find(|node| node.id() == id)
            .ok_or_else(|| EngineError::Unsupported(format!("plan 里的节点 {id} 不在图里")))?;
        let node_plan = prepared
            .get(id)
            .ok_or_else(|| EngineError::Unsupported(format!("plan 里的节点 {id} 没有预计算")))?;
        let output = {
            let mut executor = Executor {
                log,
                doc,
                input: &input,
                params: &params,
                outputs: &outputs,
                router,
                clock,
                cache,
                epoch_ms,
            };
            executor.node(node, node_plan)?
        };
        match output {
            Some(output) => {
                outputs.insert(id.clone(), output);
            }
            // 失败已经写进 journal：run 是 failed，不再执行后续节点。
            None => return Ok(log.view().clone()),
        }
    }

    let output = plan.order.last().and_then(|id| outputs.get(id)).cloned();
    log.append(EventKind::RunSucceeded(RunSucceeded { output }), epoch_ms)?;
    log.commit()?;
    Ok(log.view().clone())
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

fn prepare(
    doc: &FlowDoc,
    plan: &Plan,
    resolved: &BTreeMap<String, ResolvedBinding>,
) -> Result<Prepared, EngineError> {
    let mut nodes = BTreeMap::new();
    for id in &plan.order {
        let node = doc
            .graph
            .nodes
            .iter()
            .find(|node| node.id() == id)
            .ok_or_else(|| EngineError::Unsupported(format!("plan 里的节点 {id} 不在图里")))?;
        match node {
            Node::Value(_) => {
                nodes.insert(id.clone(), NodePlan::Value);
            }
            Node::Task(task) => {
                if task.policy.gate {
                    return Err(EngineError::Unsupported(format!(
                        "gate 归 P3（节点 {}）",
                        task.common.id
                    )));
                }
                let Some(binding) = resolved.get(&task.uses).cloned() else {
                    return Err(EngineError::Rejected(RunError {
                        class: binding::CLASS_MISSING.into(),
                        detail: format!("{} 没有解析结果", task.uses),
                    }));
                };
                let policy =
                    policy::compile(&task.policy, &binding).map_err(EngineError::Rejected)?;
                nodes.insert(id.clone(), NodePlan::Task { binding, policy });
            }
            other => {
                return Err(EngineError::Unsupported(format!(
                    "P1-C 只执行 task/value，收到 {}",
                    other.kind()
                )))
            }
        }
    }
    Ok(nodes)
}

struct Executor<'a, R: CapabilityRouter> {
    log: &'a mut RunLog,
    doc: &'a FlowDoc,
    input: &'a Value,
    params: &'a Value,
    outputs: &'a BTreeMap<String, Value>,
    router: &'a mut R,
    clock: &'a mut dyn Clock,
    cache: &'a mut CallCache,
    epoch_ms: u64,
}

impl<R: CapabilityRouter> Executor<'_, R> {
    fn node(&mut self, node: &Node, plan: &NodePlan) -> Result<Option<Value>, EngineError> {
        let id = node.id().to_string();
        match node {
            Node::Value(value) => {
                let attempt = self.next_attempt(&id);
                self.start(&id, attempt)?;
                match self.eval_mapping(&value.output, None) {
                    Ok(output) => {
                        self.succeed(&id, attempt, output.clone(), false)?;
                        Ok(Some(output))
                    }
                    Err(error) => self.fail(&id, attempt, error),
                }
            }
            Node::Task(task) => self.task(task, plan),
            other => Err(EngineError::Unsupported(format!(
                "P1-C 只执行 task/value，收到 {}",
                other.kind()
            ))),
        }
    }

    fn task(&mut self, task: &TaskNode, plan: &NodePlan) -> Result<Option<Value>, EngineError> {
        let NodePlan::Task { binding, policy } = plan else {
            return Err(EngineError::Unsupported(format!(
                "task 节点 {} 没有绑定",
                task.common.id
            )));
        };
        let id = task.common.id.clone();
        let mut attempt = self.next_attempt(&id);
        // `attempts` 是这条节点整个生命周期内的总派发次数；恢复时的 in-flight
        // 重派发不重置预算，预算已用尽时只允许那一次、不再重试。
        let last_attempt = policy.attempts.max(attempt);
        loop {
            self.start(&id, attempt)?;

            let call_input = match self.eval_mapping(&task.input, None) {
                Ok(input) => input,
                Err(error) => return self.fail(&id, attempt, error),
            };
            let cache_key = policy
                .cache
                .map(|_| policy::cache_key(binding, &call_input));
            if let (Some(_), Some(key)) = (policy.cache, cache_key.as_ref()) {
                if let Some(reply) = self.cache.get(key, self.clock.now_ms()) {
                    return self.succeed_mapped(&id, attempt, &reply, task, true);
                }
            }

            let deadline_ms = policy
                .timeout_ms
                .map(|timeout| self.clock.now_ms().saturating_add(timeout));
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
                self.router.call(binding, &call_input, &mut context)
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
                        return self.succeed_mapped(&id, attempt, &reply, task, false);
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
                return self.fail(&id, attempt, error);
            }
            self.log.append(
                EventKind::NodeAttemptFailed(NodeAttemptFailed {
                    node: id.clone(),
                    attempt,
                    error,
                    retry_in_ms: policy.backoff_ms,
                }),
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

    fn next_attempt(&self, id: &str) -> u32 {
        self.log
            .view()
            .nodes
            .get(id)
            .map(|node| node.attempts)
            .unwrap_or(0)
            + 1
    }

    /// reply → 节点 `out` 映射 → `node.succeeded`。
    fn succeed_mapped(
        &mut self,
        id: &str,
        attempt: u32,
        reply: &Value,
        task: &TaskNode,
        cached: bool,
    ) -> Result<Option<Value>, EngineError> {
        let mapped = match &task.output {
            Some(mapping) => match self.eval_mapping(mapping, Some(reply)) {
                Ok(output) => output,
                Err(error) => return self.fail(id, attempt, error),
            },
            None => reply.clone(),
        };
        self.succeed(id, attempt, mapped.clone(), cached)?;
        Ok(Some(mapped))
    }

    fn start(&mut self, id: &str, attempt: u32) -> Result<(), EngineError> {
        self.log.append(
            EventKind::NodeStarted(NodeStarted {
                node: id.to_string(),
                attempt,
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
    ) -> Result<(), EngineError> {
        self.log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: id.to_string(),
                attempt,
                output: Some(output),
                cached,
            }),
            self.epoch_ms,
        )?;
        match self.log.boundary(self.epoch_ms)? {
            Boundary::Continue | Boundary::Compacted { .. } => Ok(()),
            Boundary::Paused(_) | Boundary::Failed(_) => Err(EngineError::Unsupported(
                "journal 达到上限；retention 策略归 P4".into(),
            )),
        }
    }

    fn fail(
        &mut self,
        id: &str,
        attempt: u32,
        error: RunError,
    ) -> Result<Option<Value>, EngineError> {
        self.log.append(
            EventKind::NodeFailed(NodeFailed {
                node: id.to_string(),
                attempt,
                error: error.clone(),
            }),
            self.epoch_ms,
        )?;
        self.log
            .append(EventKind::RunFailed(RunFailed { error }), self.epoch_ms)?;
        self.log.commit()?;
        Ok(None)
    }

    fn eval_mapping(&self, mapping: &Value, reply: Option<&Value>) -> Result<Value, RunError> {
        let expression = Expr::parse(mapping).map_err(|error| RunError {
            class: "invalid_expression".into(),
            detail: error.detail,
        })?;
        let scope = Scope {
            input: self.input,
            params: self.params,
            consts: &self.doc.constants,
            nodes: self.outputs,
            reply,
            acc: None,
            chunk: None,
        };
        expr::eval(&expression, &scope).map_err(|error| RunError {
            class: "eval_failed".into(),
            detail: error.detail,
        })
    }
}

/// P1-C 只接受一条链：节点顺序与 `plan.order` 一致，边只有相邻节点之间的
/// 无条件 success 边。
fn ensure_chain(doc: &FlowDoc, plan: &Plan) -> Result<(), EngineError> {
    if plan.order.is_empty() {
        return Err(EngineError::Unsupported("空图".into()));
    }
    let expected: Vec<(&str, &str)> = plan
        .order
        .windows(2)
        .map(|pair| (pair[0].as_str(), pair[1].as_str()))
        .collect();
    if doc.graph.edges.len() != expected.len() {
        return Err(EngineError::Unsupported(
            "P1-C 只执行线性图（边的数量与链不一致）".into(),
        ));
    }
    for edge in &doc.graph.edges {
        if edge.on != EdgeOn::Success || edge.when.is_some() || edge.port.is_some() {
            return Err(EngineError::Unsupported(
                "P1-C 只执行无条件的 success 边".into(),
            ));
        }
        if !expected
            .iter()
            .any(|(from, to)| *from == edge.from && *to == edge.to)
        {
            return Err(EngineError::Unsupported(format!(
                "P1-C 只执行线性图，边 {} -> {} 不在链上",
                edge.from, edge.to
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
