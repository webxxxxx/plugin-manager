//! P1-B/P1-C 的执行循环：图调度、绑定解析、调用策略与区域/子流。
//!
//! run 起点：
//! - `queued`：把调用方的 bindings 解析成 provider 声明，先写 `run.bound`，
//!   再写 `run.started`；绑定缺失、provider 契约不满足或策略不安全时，在写任何
//!   事件之前拒绝，run 留在 `queued`。
//! - `paused(interrupted)`：只使用 `run.bound` 里持久化的结果，不重新解析；
//!   in-flight 节点只有只读或幂等写才会自动重派发。非幂等写停在 `paused`，
//!   等 P3 的人工 retry/fail。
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
use std::fmt;
use std::rc::Rc;

use serde_json::{json, Map, Value};

use super::binding::{self, Bindings, ResolvedBinding};
use super::compile::{compile, Plan};
use super::doc::{
    Edge, EdgeOn, FlowDoc, Graph, Join, Node, OnError, RecursionDecl, RecursionMode, RecursionNode,
    RegionMode, RegionNode, SubflowNode, TaskNode,
};
use super::event::{
    EventKind, NodeAttemptFailed, NodeFailed, NodeSkipped, NodeStarted, NodeSucceeded, RunBound,
    RunFailed, RunQueued, RunSucceeded,
};
use super::expr::{self, Expr, Scope};
use super::journal::{Boundary, JournalStore};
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

/// subflow 的 flow 来源；loader 与引擎共用（P4 接控制面时实现）。
pub use super::catalog::FlowCatalog;

/// 执行循环在「不能跑」和「跑出失败」之外的基础设施错误。
pub enum EngineError {
    Log(LogError),
    /// 文档形状超出当前阶段的范围（不是运行失败）。
    Unsupported(String),
    /// run 起点的绑定或策略拒绝；没有写任何事件，run 仍在 `queued`。
    Rejected(RunError),
    /// plan 与文档不一致等内部错误。
    Invalid(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Log(error) => write!(formatter, "{error}"),
            EngineError::Unsupported(detail) => formatter.write_str(detail),
            EngineError::Rejected(error) => write!(formatter, "{}: {}", error.class, error.detail),
            EngineError::Invalid(detail) => formatter.write_str(detail),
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

/// 节点执行失败的两类：可写进 journal 的业务失败，与必须中止的基础设施错误。
enum NodeError {
    Run(RunError),
    Fatal(EngineError),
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
    run_with_catalog(log, doc, plan, router, clock, cache, None, epoch_ms)
}

/// 带 subflow catalog 的入口；`catalog` 为 `None` 时带 subflow 的文档在 run
/// 起点就被拒绝。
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
    if !doc.contract.params.is_empty() {
        return Err(EngineError::Unsupported(
            "contract.params 由 P4 的 run 启动参数注入；本阶段不接受带参数的文档".into(),
        ));
    }

    let (prepared, resolved) = match log.view().status {
        RunStatus::Queued => {
            let resolved = match log.view().bindings.clone() {
                Some(bindings) => bindings,
                None => resolve_bindings(log, doc, router)?,
            };
            let prepared = prepare(doc, &resolved, catalog)?;
            if log.view().bindings.is_none() {
                log.append(
                    EventKind::RunBound(RunBound {
                        bindings: resolved.clone(),
                    }),
                    epoch_ms,
                )?;
            }
            log.append(EventKind::RunStarted, epoch_ms)?;
            (prepared, resolved)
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
            let prepared = prepare(doc, &resolved, catalog)?;
            // recursion body 的节点事件带帧前缀（`<prefix>/<id>`）；恢复判断
            // 必须按去掉前缀后的逻辑 id 匹配，否则 in-flight 的非幂等写会漏检。
            let started: BTreeSet<&str> = log
                .view()
                .nodes
                .iter()
                .filter(|(_, node)| node.state == NodeState::Started)
                .map(|(id, _)| logical_node_id(id))
                .collect();
            let unsafe_in_flight = prepared.iter().any(|(id, plan)| {
                started.contains(id.as_str())
                    && matches!(plan, NodePlan::Task { binding, .. } if !binding.retry_safe())
            });
            if unsafe_in_flight {
                // 非幂等写已经可能发生；停在 paused(interrupted) 等人工决定。
                return Ok(log.view().clone());
            }
            log.append(EventKind::RunResumed, epoch_ms)?;
            (prepared, resolved)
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

    let frame = Frame {
        input: log.view().input.clone().unwrap_or(Value::Null),
        params: json!({}),
        consts: doc.constants.clone(),
        item: None,
        index: None,
        state: None,
        frame: None,
        result: None,
        child: None,
    };
    let mut engine = Engine {
        log,
        router,
        clock,
        cache,
        catalog,
        resolved,
        epoch_ms,
        child_runs: 0,
        recursion: None,
        event_prefix: None,
    };
    let seed = seed_from_view(engine.log.view());
    let result = engine.run_graph(
        doc,
        &prepared,
        &doc.graph,
        &plan.order,
        &frame,
        &BTreeMap::new(),
        &seed,
    )?;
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

/// 预计算整棵树（含 region body）里的 value/task；其余节点在写事件前拒绝。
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
                nodes.insert(node.id().to_string(), NodePlan::Task { binding, policy });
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
                if subflow.policy.timeout_secs.is_some()
                    || subflow.policy.cache.is_some()
                    || subflow.policy.gate
                    || subflow.policy.stream.is_some()
                    || subflow
                        .policy
                        .retry
                        .as_ref()
                        .is_some_and(|retry| retry.attempts.unwrap_or(1) > 1)
                {
                    return Err(EngineError::Unsupported(format!(
                        "subflow policy（节点 {}）的 timeout/retry/gate/stream 归 P3；cache 在加载期拒绝",
                        subflow.common.id
                    )));
                }
                if catalog.is_none() {
                    return Err(EngineError::Unsupported(format!(
                        "subflow（节点 {}）需要 FlowCatalog；P4 接控制面",
                        node.id()
                    )));
                }
            }
            other => {
                return Err(EngineError::Unsupported(format!(
                    "P1-B 不执行 {}（节点 {}）",
                    other.kind(),
                    other.id()
                )))
            }
        }
    }
    Ok(())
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
    child_runs: u64,
    /// 当前 run 所在的跨 flow 递归帧；普通 run 是 `None`。
    recursion: Option<RecursionCtx>,
    /// recursion body 里事件 id 的帧前缀（`<node>#<round|frame>`）。
    event_prefix: Option<String>,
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
    outcomes: BTreeMap<String, Outcome>,
    /// 供表达式使用的包络：节点 id → `{"out": ...}` 或 `{"error": {...}}`。
    nodes: BTreeMap<String, Value>,
    /// body sink 的值：单 sink 取其值，多 sink 为对象。
    sinks: Value,
    /// 第一个未被 `on_error: continue` 容忍的失败。
    error: Option<RunError>,
    /// 有被容忍的失败。
    partial: bool,
}

struct NodeOutput {
    value: Value,
    partial: bool,
}

#[derive(Default)]
struct Seed {
    outcomes: BTreeMap<String, Outcome>,
}

fn seed_from_view(view: &RunView) -> Seed {
    let mut outcomes = BTreeMap::new();
    for (id, node) in &view.nodes {
        let outcome = match node.state {
            NodeState::Succeeded => Outcome::Succeeded(node.output.clone().unwrap_or(Value::Null)),
            NodeState::Failed => Outcome::Failed(node.error.clone().unwrap_or(RunError {
                class: "unknown".into(),
                detail: format!("节点 {id} 失败了但没有 error"),
            })),
            NodeState::Skipped => Outcome::Skipped,
            // Started 的节点不 seed：按新 attempt 重新执行（是否安全由 run 起点判）。
            NodeState::Started => continue,
        };
        outcomes.insert(id.clone(), outcome);
    }
    Seed { outcomes }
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

                let admission = match admit(node, &incoming, &outcomes, &nodes, frame) {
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
            outcomes,
            nodes,
            sinks,
            error: untolerated,
            partial,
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
        match node {
            Node::Value(value) => {
                let mut executor = Executor {
                    log: self.log,
                    doc,
                    frame,
                    nodes,
                    router: self.router,
                    clock: self.clock,
                    cache: self.cache,
                    epoch_ms: self.epoch_ms,
                    prefix: self.event_prefix.clone(),
                };
                let output = executor.value(value, admission)?;
                Ok(NodeOutput {
                    value: output,
                    partial: false,
                })
            }
            Node::Task(task) => {
                let Some(NodePlan::Task { binding, policy }) = prepared.get(node.id()) else {
                    return Err(NodeError::Fatal(EngineError::Invalid(format!(
                        "task 节点 {} 没有预计算",
                        task.common.id
                    ))));
                };
                let mut executor = Executor {
                    log: self.log,
                    doc,
                    frame,
                    nodes,
                    router: self.router,
                    clock: self.clock,
                    cache: self.cache,
                    epoch_ms: self.epoch_ms,
                    prefix: self.event_prefix.clone(),
                };
                let output = executor.task(task, binding, policy, admission)?;
                Ok(NodeOutput {
                    value: output,
                    partial: false,
                })
            }
            Node::Region(region) => {
                self.exec_region(doc, prepared, region, frame, nodes, admission)
            }
            Node::Recursion(recursion) => {
                self.exec_recursion(doc, prepared, recursion, frame, nodes, admission, self_edge)
            }
            Node::Subflow(subflow) => self.exec_subflow(doc, subflow, frame, nodes, admission),
            other => Err(NodeError::Fatal(EngineError::Unsupported(format!(
                "P1-B 不执行 {}（节点 {}）",
                other.kind(),
                other.id()
            )))),
        }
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
            Some(mapping) => eval(mapping, frame, &body.nodes, None)?,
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
            Some(over) => eval(over, frame, nodes, None)?,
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
            let body = self.run_body(doc, prepared, &region.body, &item_frame, nodes)?;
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
                Some(mapping) => eval(mapping, &item_frame, &body.nodes, None)?,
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
        for _ in 0..max {
            let mut round = frame.clone();
            round.state = Some(state.clone());
            let body = self.run_body(doc, prepared, &region.body, &round, nodes)?;
            if let Some(error) = body.error {
                return Err(NodeError::Run(error));
            }
            partial |= body.partial;
            if eval_bool(until, &round, &body.nodes)? {
                let value = match &region.output {
                    Some(mapping) => eval(mapping, &round, &body.nodes, None)?,
                    // 停止时不再计算 next；输出「本轮开始时的 /state」。
                    None => state,
                };
                return Ok(NodeOutput { value, partial });
            }
            let next = match &region.next {
                Some(mapping) => eval(mapping, &round, &body.nodes, None)?,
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
        self.run_graph(doc, prepared, body, &order, frame, outer, &Seed::default())
            .map_err(NodeError::Fatal)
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
            eval(&recursion.input, frame, nodes, None)?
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
                (Some(until), _) => eval_bool(until, &round, &body.nodes)?,
                (None, Some(when)) => !eval_bool(when, &round, &body.nodes)?,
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
                Some(next) => eval(next, &round, &body.nodes, None)?,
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
            eval(&recursion.input, frame, nodes, None)?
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
                let value = eval(mapping, &round, nodes, None)?;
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
            if eval_bool(base, &round, nodes)? {
                let Some(base_out) = &recursion.base_out else {
                    return Err(NodeError::Run(RunError {
                        class: "implementation_error".into(),
                        detail: "recurse 缺少 base_out".into(),
                    }));
                };
                return eval(base_out, &round, nodes, None).map_err(NodeError::from);
            }
        }

        let body = self.run_body(doc, prepared, &recursion.body, &round, nodes)?;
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
            if !eval_bool(when, &round, &body.nodes)? {
                return Ok(output);
            }
        }
        let Some(next) = &recursion.next else {
            return Err(NodeError::Run(RunError {
                class: "implementation_error".into(),
                detail: "recurse 缺少 next".into(),
            }));
        };
        let child_input = eval(next, &round, &body.nodes, None)?;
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
        eval(combine, &round, &body.nodes, None).map_err(NodeError::from)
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
        self.start_node(&id, admission)?;
        match self.drive_subflow(subflow, frame, nodes) {
            Ok(child) => {
                let value = match &subflow.output {
                    Some(mapping) => eval(mapping, frame, nodes, Some(&child.value))?,
                    None => child.value,
                };
                let attempt = self.attempt_of(&id);
                self.succeed_node(&id, attempt, value.clone())?;
                Ok(NodeOutput {
                    value,
                    partial: child.partial,
                })
            }
            Err(NodeError::Run(failure)) => {
                let attempt = self.attempt_of(&id);
                self.fail_node(&id, attempt, failure.clone())?;
                Err(NodeError::Run(failure))
            }
            Err(NodeError::Fatal(error)) => Err(NodeError::Fatal(error)),
        }
    }

    fn drive_subflow(
        &mut self,
        subflow: &SubflowNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
    ) -> Result<NodeOutput, NodeError> {
        let Some(catalog) = self.catalog else {
            return Err(NodeError::Fatal(EngineError::Unsupported(
                "subflow 需要 FlowCatalog；P4 接控制面".into(),
            )));
        };
        let child_doc = catalog
            .resolve(&subflow.flow, subflow.version.as_deref())
            .ok_or_else(|| {
                NodeError::Run(RunError {
                    class: "subflow_not_found".into(),
                    detail: format!("找不到 flow {}", subflow.flow),
                })
            })?;
        let input = eval(&subflow.input, frame, nodes, None)?;
        self.child_runs += 1;
        let run_id = format!(
            "{}.{}.{}",
            self.log.view().run_id,
            self.child_runs,
            child_doc.id
        );
        let recursion = self.subflow_recursion(&child_doc, &input)?;
        drive_child(
            self.log.store(),
            child_doc,
            input,
            run_id,
            &mut *self.router,
            &mut *self.clock,
            &mut *self.cache,
            self.catalog,
            &self.resolved,
            recursion,
            self.epoch_ms,
        )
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
                let measure = measure_of(child, decl, input)?;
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
                let measure = measure_of(child, decl, input)?;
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
        eval(mapping, &frame, &BTreeMap::new(), None)
    }

    fn finish(&mut self, terminal: Terminal) -> Result<(), EngineError> {
        let event = match terminal {
            Terminal::Succeeded { output, partial } => EventKind::RunSucceeded(RunSucceeded {
                output: Some(output),
                partial,
            }),
            Terminal::Failed(error) => EventKind::RunFailed(RunFailed { error }),
        };
        self.log.append(event, self.epoch_ms)?;
        self.log.commit()?;
        Ok(())
    }
}

/// 起一条子 run 并把子流跑到终态；子 run 用自己的 journal，不共享父 run 的事件。
#[allow(clippy::too_many_arguments)]
fn drive_child<R: CapabilityRouter>(
    store: &JournalStore,
    doc: FlowDoc,
    input: Value,
    run_id: String,
    router: &mut R,
    clock: &mut dyn Clock,
    cache: &mut CallCache,
    catalog: Option<&dyn FlowCatalog>,
    resolved: &BTreeMap<String, ResolvedBinding>,
    recursion: Option<RecursionCtx>,
    epoch_ms: u64,
) -> Result<NodeOutput, NodeError> {
    if !doc.contract.params.is_empty() {
        return Err(NodeError::Run(RunError {
            class: "subflow_invalid".into(),
            detail: format!("子流 {} 带 contract.params；启动参数归 P4", doc.id),
        }));
    }
    let plan = compile(&doc).map_err(|issues| {
        NodeError::Run(RunError {
            class: "subflow_invalid".into(),
            detail: format!("子流 {} 校验失败（{} 个 issue）", doc.id, issues.len()),
        })
    })?;
    let prepared = prepare(&doc, resolved, catalog).map_err(|error| match error {
        // 子流缺绑定是这一节点的失败，不是父 run 的基础设施错误。
        EngineError::Rejected(rejected) => NodeError::Run(rejected),
        other => NodeError::Fatal(other),
    })?;
    let queued = RunQueued {
        flow: doc.id.clone(),
        version: doc.version.clone(),
        input: Some(input.clone()),
        trigger: None,
        bindings: None,
    };
    let mut log = RunLog::create(store, &run_id, queued, epoch_ms)?;
    log.append(
        EventKind::RunBound(RunBound {
            bindings: resolved.clone(),
        }),
        epoch_ms,
    )?;
    log.append(EventKind::RunStarted, epoch_ms)?;
    let frame = Frame {
        input,
        params: json!({}),
        consts: doc.constants.clone(),
        item: None,
        index: None,
        state: None,
        frame: None,
        result: None,
        child: None,
    };
    let mut engine = Engine {
        log: &mut log,
        router,
        clock,
        cache,
        catalog,
        resolved: resolved.clone(),
        epoch_ms,
        child_runs: 0,
        recursion,
        event_prefix: None,
    };
    let result = engine.run_graph(
        &doc,
        &prepared,
        &doc.graph,
        &plan.order,
        &frame,
        &BTreeMap::new(),
        &Seed::default(),
    )?;
    let terminal = match &result.error {
        Some(error) => Terminal::Failed(error.clone()),
        None => match output_of(&doc, &result) {
            Ok(output) => Terminal::Succeeded {
                output,
                partial: result.partial,
            },
            Err(error) => Terminal::Failed(error),
        },
    };
    engine.finish(terminal.clone())?;
    match terminal {
        Terminal::Succeeded { output, partial } => Ok(NodeOutput {
            value: output,
            partial,
        }),
        Terminal::Failed(error) => Err(NodeError::Run(error)),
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
    doc: &'a FlowDoc,
    frame: &'a Frame,
    /// 表达式作用域里的节点包络（id → `{out|error}`）。
    nodes: &'a BTreeMap<String, Value>,
    router: &'a mut R,
    clock: &'a mut dyn Clock,
    cache: &'a mut CallCache,
    epoch_ms: u64,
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
            self.log.append(
                EventKind::NodeAttemptFailed(NodeAttemptFailed {
                    node: event.clone(),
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
        eval(mapping, self.frame, self.nodes, reply)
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
            Some(when) if on_match => eval_bool(when, frame, nodes)?,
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

/// 跨 flow 递归的帧度量：只读 `/input`（run 没有 `/params`）。
fn measure_of(doc: &FlowDoc, decl: &RecursionDecl, input: &Value) -> Result<i64, NodeError> {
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
    let value = eval(mapping, &frame, &BTreeMap::new(), None)?;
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
    expr::eval(&expression, &scope).map_err(|error| RunError {
        class: "eval_failed".into(),
        detail: error.detail,
    })
}

fn eval_bool(
    mapping: &Value,
    frame: &Frame,
    nodes: &BTreeMap<String, Value>,
) -> Result<bool, RunError> {
    eval(mapping, frame, nodes, None)?
        .as_bool()
        .ok_or_else(|| RunError {
            class: "eval_failed".into(),
            detail: "条件表达式必须返回布尔".into(),
        })
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod scheduler_tests;
