//! P1-B 调度器：按边准入整张图，支持 join、region 与 subflow。
//!
//! 每个节点先写 `node.started`（intent）并落盘，再执行；settle 后写下
//! `node.succeeded/failed/skipped`。调度是单线程、按拓扑序推进的：`parallel`
//! 区域与并行分支的**准入**同时发生，物理并发留给执行器层（ENG-9）。
//!
//! 失败语义（IR 设计 §7.4.5）：失败边只决定谁接着跑，run 终态由节点的
//! `on_error` 决定——`fail` 让 run 失败，`continue` 让 run 成功并标 `partial`。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Map, Value};

use super::compile::{compile, Plan};
use super::doc::{
    Edge, EdgeOn, FlowDoc, Graph, Join, Node, OnError, RegionMode, RegionNode, SubflowNode,
};
use super::event::{
    EventKind, NodeFailed, NodeSkipped, NodeStarted, NodeSucceeded, RunFailed, RunQueued,
    RunSucceeded,
};
use super::expr::{self, Expr, Scope};
use super::journal::JournalStore;
use super::run::{NodeState, PauseReason, RunError, RunStatus, RunView};
use super::runlog::{LogError, RunLog};

/// 能力调用 seam；真实 bindings/retry 归 P1-C。
pub trait CapabilityRouter {
    fn call(&mut self, capability: &str, input: &Value) -> Result<Value, RunError>;
}

/// subflow 的 flow 来源；P4 接控制面时实现。
pub trait FlowCatalog {
    fn resolve(&self, flow: &str, version: Option<&str>) -> Option<FlowDoc>;
}

/// 执行循环在「跑出失败」之外的基础设施错误。
pub enum EngineError {
    Log(LogError),
    /// 文档形状超出本阶段范围。
    Unsupported(String),
    /// plan / 表达式等内部不一致。
    Invalid(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Log(error) => write!(formatter, "{error}"),
            EngineError::Unsupported(detail) => formatter.write_str(detail),
            EngineError::Invalid(detail) => formatter.write_str(detail),
        }
    }
}

impl std::fmt::Debug for EngineError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, formatter)
    }
}

impl std::error::Error for EngineError {}

impl From<LogError> for EngineError {
    fn from(error: LogError) -> EngineError {
        EngineError::Log(error)
    }
}

/// 一次执行需要的依赖。
pub struct Engine<'a> {
    pub router: &'a mut dyn CapabilityRouter,
    pub catalog: &'a dyn FlowCatalog,
    pub store: &'a JournalStore,
    pub epoch_ms: u64,
    child_prefix: Option<String>,
    child_runs: u64,
}

impl<'a> Engine<'a> {
    pub fn new(
        router: &'a mut dyn CapabilityRouter,
        catalog: &'a dyn FlowCatalog,
        store: &'a JournalStore,
        epoch_ms: u64,
    ) -> Engine<'a> {
        Engine {
            router,
            catalog,
            store,
            epoch_ms,
            child_prefix: None,
            child_runs: 0,
        }
    }
}

/// 表达式作用域里的外层值 + 区域变量。
#[derive(Clone)]
struct Frame {
    input: Value,
    params: Value,
    consts: BTreeMap<String, Value>,
    item: Option<Value>,
    index: Option<usize>,
    state: Option<Value>,
}

impl Frame {
    fn root(doc: &FlowDoc, input: Value) -> Frame {
        Frame {
            input,
            params: json!({}),
            consts: doc.constants.clone(),
            item: None,
            index: None,
            state: None,
        }
    }
}

#[derive(Clone)]
enum Outcome {
    Succeeded(Value),
    Failed(RunError),
    Skipped,
}

struct GraphResult {
    /// 本图内成功节点的输出（不含外层祖先）。
    values: BTreeMap<String, Value>,
    outcomes: BTreeMap<String, Outcome>,
    /// body sink 的值：单 sink 取其值，多 sink 为对象。
    sinks: Value,
    /// 第一个未被 `on_error: continue` 容忍的失败。
    error: Option<RunError>,
    /// 有被容忍的失败。
    partial: bool,
}

/// 一个节点执行成功后的结果。
struct NodeOutput {
    value: Value,
    partial: bool,
}

impl<'a> Engine<'a> {
    /// 推进一条 run 到终态（queued 或 interrupted 续跑；其它状态原样返回或拒绝）。
    pub fn run(
        &mut self,
        log: &mut RunLog,
        doc: &FlowDoc,
        plan: &Plan,
    ) -> Result<RunView, EngineError> {
        ensure_supported(doc)?;
        match log.view().status {
            RunStatus::Queued => {
                log.append(EventKind::RunStarted, self.epoch_ms)?;
            }
            RunStatus::Paused if log.view().pause_reason == Some(PauseReason::Interrupted) => {
                if log
                    .view()
                    .nodes
                    .values()
                    .any(|node| node.state == NodeState::Started)
                {
                    return Err(EngineError::Unsupported(
                        "in-flight 节点的恢复语义归 P3（幂等/重试决策）".into(),
                    ));
                }
                log.append(EventKind::RunResumed, self.epoch_ms)?;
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
        }

        let frame = Frame::root(doc, log.view().input.clone().unwrap_or(Value::Null));
        let seed = seed_from_view(log.view());
        let mut tracker = Tracker::from_view(log.view());
        self.child_prefix = Some(log.view().run_id.clone());
        let result = self.run_graph(
            log,
            &doc.graph,
            &plan.order,
            &frame,
            &BTreeMap::new(),
            &seed,
            &mut tracker,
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
        self.finish(log, terminal)?;
        Ok(log.view().clone())
    }

    /// 子流：读 catalog、建子 run、递归执行。
    fn run_child(&mut self, doc: FlowDoc, input: Value) -> Result<NodeOutput, RunError> {
        ensure_supported(&doc).map_err(|error| RunError {
            class: "subflow_unsupported".into(),
            detail: error.to_string(),
        })?;
        let child_id = format!(
            "{}.{}.{}",
            self.child_prefix.as_deref().unwrap_or("child"),
            self.child_runs,
            doc.id
        );
        self.child_runs += 1;
        let queued = RunQueued {
            flow: doc.id.clone(),
            version: doc.version.clone(),
            input: Some(input.clone()),
            trigger: None,
            bindings: None,
        };
        let mut log =
            RunLog::create(self.store, &child_id, queued, self.epoch_ms).map_err(|error| {
                RunError {
                    class: "subflow_journal".into(),
                    detail: error.to_string(),
                }
            })?;
        log.append(EventKind::RunStarted, self.epoch_ms)
            .map_err(to_run_error)?;
        let plan = compile(&doc).map_err(|issues| RunError {
            class: "subflow_invalid".into(),
            detail: format!("子流 {0} 校验失败（{1} 个 issue）", doc.id, issues.len()),
        })?;
        let frame = Frame::root(&doc, input);
        let mut tracker = Tracker::default();
        let result = self
            .run_graph(
                &mut log,
                &doc.graph,
                &plan.order,
                &frame,
                &BTreeMap::new(),
                &Seed::default(),
                &mut tracker,
            )
            .map_err(|error| RunError {
                class: "subflow_engine".into(),
                detail: error.to_string(),
            })?;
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
        self.finish(&mut log, terminal.clone())
            .map_err(|error| RunError {
                class: "subflow_journal".into(),
                detail: error.to_string(),
            })?;
        match terminal {
            Terminal::Succeeded { output, partial } => Ok(NodeOutput {
                value: output,
                partial,
            }),
            Terminal::Failed(error) => Err(error),
        }
    }

    fn finish(&mut self, log: &mut RunLog, terminal: Terminal) -> Result<(), EngineError> {
        let event = match terminal {
            Terminal::Succeeded { output, partial } => EventKind::RunSucceeded(RunSucceeded {
                output: Some(output),
                partial,
            }),
            Terminal::Failed(error) => EventKind::RunFailed(RunFailed { error }),
        };
        log.append(event, self.epoch_ms)?;
        log.commit()?;
        Ok(())
    }

    fn run_graph(
        &mut self,
        log: &mut RunLog,
        graph: &Graph,
        order: &[String],
        frame: &Frame,
        outer: &BTreeMap<String, Value>,
        seed: &Seed,
        tracker: &mut Tracker,
    ) -> Result<GraphResult, EngineError> {
        if order.len() != graph.nodes.len() {
            return Err(EngineError::Invalid("plan 与图的节点数不一致".into()));
        }
        let mut nodes: BTreeMap<String, Value> = outer.clone();
        let mut outcomes: BTreeMap<String, Outcome> = BTreeMap::new();
        for id in order {
            if let Some(outcome) = seed.outcomes.get(id) {
                outcomes.insert(id.clone(), outcome.clone());
                if let Outcome::Succeeded(value) = outcome {
                    nodes.insert(id.clone(), value.clone());
                }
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
                let incoming: Vec<&Edge> =
                    graph.edges.iter().filter(|edge| edge.to == *id).collect();
                let all_settled = incoming
                    .iter()
                    .all(|edge| outcomes.contains_key(&edge.from));
                if !all_settled {
                    continue;
                }

                let admitted = if incoming.is_empty() {
                    true
                } else {
                    match admit(node, &incoming, &outcomes, &nodes, frame) {
                        Ok(admitted) => admitted,
                        Err(failure) => {
                            error = Some(failure);
                            break;
                        }
                    }
                };
                if !admitted {
                    if tracker.skipped.insert(id.clone()) {
                        log.append(
                            EventKind::NodeSkipped(NodeSkipped {
                                node: id.clone(),
                                reason: "准入条件不满足".into(),
                            }),
                            self.epoch_ms,
                        )?;
                    }
                    outcomes.insert(id.clone(), Outcome::Skipped);
                    progressed = true;
                    continue;
                }

                let attempt = tracker.next_attempt(id);
                log.append(
                    EventKind::NodeStarted(NodeStarted {
                        node: id.clone(),
                        attempt,
                    }),
                    self.epoch_ms,
                )?;
                log.commit()?;
                match self.exec_node(log, node, frame, &nodes, tracker) {
                    Ok(output) => {
                        log.append(
                            EventKind::NodeSucceeded(NodeSucceeded {
                                node: id.clone(),
                                attempt,
                                output: Some(output.value.clone()),
                            }),
                            self.epoch_ms,
                        )?;
                        outcomes.insert(id.clone(), Outcome::Succeeded(output.value.clone()));
                        if output.partial {
                            partial = true;
                        }
                        nodes.insert(id.clone(), output.value);
                        progressed = true;
                    }
                    Err(failure) => {
                        log.append(
                            EventKind::NodeFailed(NodeFailed {
                                node: id.clone(),
                                attempt,
                                error: failure.clone(),
                            }),
                            self.epoch_ms,
                        )?;
                        outcomes.insert(id.clone(), Outcome::Failed(failure));
                        progressed = true;
                    }
                }
            }
            if error.is_some() || !progressed {
                break;
            }
        }

        if let Some(settled) = log_boundary(log, self.epoch_ms)? {
            return Err(EngineError::Unsupported(settled));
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
            sinks,
            error: untolerated,
            partial,
        })
    }

    fn exec_node(
        &mut self,
        log: &mut RunLog,
        node: &Node,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        tracker: &mut Tracker,
    ) -> Result<NodeOutput, RunError> {
        match node {
            Node::Value(value) => Ok(NodeOutput {
                value: eval(&value.output, frame, nodes, None)?,
                partial: false,
            }),
            Node::Task(task) => {
                let input = eval(&task.input, frame, nodes, None)?;
                let reply = self.router.call(&task.uses, &input)?;
                let value = match &task.output {
                    Some(mapping) => eval(mapping, frame, nodes, Some(&reply))?,
                    None => reply,
                };
                Ok(NodeOutput {
                    value,
                    partial: false,
                })
            }
            Node::Region(region) => self.exec_region(log, region, frame, nodes, tracker),
            Node::Subflow(subflow) => self.exec_subflow(log, subflow, frame, nodes),
            other => Err(RunError {
                class: "unsupported_node".into(),
                detail: format!("P1-B 不执行 {}", other.kind()),
            }),
        }
    }

    fn exec_region(
        &mut self,
        log: &mut RunLog,
        region: &RegionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        tracker: &mut Tracker,
    ) -> Result<NodeOutput, RunError> {
        match region.mode {
            RegionMode::Sequence | RegionMode::Parallel => {
                let body = self.run_body(log, &region.body, frame, nodes, tracker)?;
                if let Some(error) = body.error {
                    return Err(error);
                }
                let value = match &region.output {
                    Some(mapping) => eval(mapping, frame, &body_values(nodes, &body), None)?,
                    None => body.sinks.clone(),
                };
                Ok(NodeOutput {
                    value,
                    partial: body.partial,
                })
            }
            RegionMode::Map => {
                let over = match &region.over {
                    Some(over) => eval(over, frame, nodes, None)?,
                    None => {
                        return Err(RunError {
                            class: "implementation_error".into(),
                            detail: format!("map 区域 {} 缺少 over", region.common.id),
                        })
                    }
                };
                let Some(items) = over.as_array() else {
                    return Err(RunError {
                        class: "implementation_error".into(),
                        detail: format!("map 区域 {} 的 over 不是数组", region.common.id),
                    });
                };
                if let Some(max) = region.max {
                    if items.len() > max as usize {
                        return Err(RunError {
                            class: "implementation_error".into(),
                            detail: format!(
                                "map 区域 {} 有 {} 项，超过 max {}",
                                region.common.id,
                                items.len(),
                                max
                            ),
                        });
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
                    let body = self.run_body(log, &region.body, &item_frame, nodes, tracker)?;
                    if let Some(error) = body.error {
                        failures += 1;
                        if failures > failures_allowed {
                            return Err(error);
                        }
                        partial = true;
                        outputs.push(Value::Null);
                        continue;
                    }
                    partial |= body.partial;
                    let value = match &region.output {
                        Some(mapping) => {
                            eval(mapping, &item_frame, &body_values(nodes, &body), None)?
                        }
                        None => body.sinks.clone(),
                    };
                    outputs.push(value);
                }
                Ok(NodeOutput {
                    value: Value::Array(outputs),
                    partial,
                })
            }
            RegionMode::Loop => self.exec_loop(log, region, frame, nodes, tracker),
        }
    }

    fn exec_loop(
        &mut self,
        log: &mut RunLog,
        region: &RegionNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        tracker: &mut Tracker,
    ) -> Result<NodeOutput, RunError> {
        let Some(until) = &region.until else {
            return Err(RunError {
                class: "implementation_error".into(),
                detail: format!("loop 区域 {} 缺少 until", region.common.id),
            });
        };
        let max = region.max.unwrap_or(1_000);
        let mut state = region.state.clone().unwrap_or_else(|| json!({}));
        let mut partial = false;
        for _ in 0..max {
            let mut round = frame.clone();
            round.state = Some(state.clone());
            let body = self.run_body(log, &region.body, &round, nodes, tracker)?;
            if let Some(error) = body.error {
                return Err(error);
            }
            partial |= body.partial;
            let scope_nodes = body_values(nodes, &body);
            if eval_bool(until, &round, &scope_nodes)? {
                let value = match &region.output {
                    Some(mapping) => eval(mapping, &round, &scope_nodes, None)?,
                    None => state,
                };
                return Ok(NodeOutput { value, partial });
            }
            let next = match &region.next {
                Some(mapping) => eval(mapping, &round, &scope_nodes, None)?,
                None => body.sinks.clone(),
            };
            if !next.is_object() {
                return Err(RunError {
                    class: "implementation_error".into(),
                    detail: format!("loop 区域 {} 的 next 必须是对象", region.common.id),
                });
            }
            state = next;
        }
        Err(RunError {
            class: "implementation_error".into(),
            detail: format!("loop 区域 {} 未在 {max} 轮内满足 until", region.common.id),
        })
    }

    fn exec_subflow(
        &mut self,
        _log: &mut RunLog,
        subflow: &SubflowNode,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
    ) -> Result<NodeOutput, RunError> {
        let doc = self
            .catalog
            .resolve(&subflow.flow, subflow.version.as_deref())
            .ok_or_else(|| RunError {
                class: "subflow_not_found".into(),
                detail: format!("找不到 flow {}", subflow.flow),
            })?;
        let input = eval(&subflow.input, frame, nodes, None)?;
        let child = self.run_child(doc, input)?;
        let value = match &subflow.output {
            Some(mapping) => eval(mapping, frame, nodes, Some(&child.value))?,
            None => child.value,
        };
        Ok(NodeOutput {
            value,
            partial: child.partial,
        })
    }

    fn run_body(
        &mut self,
        log: &mut RunLog,
        body: &Graph,
        frame: &Frame,
        outer: &BTreeMap<String, Value>,
        tracker: &mut Tracker,
    ) -> Result<GraphResult, RunError> {
        let order = super::validate::order(body);
        if order.len() != body.nodes.len() {
            return Err(RunError {
                class: "implementation_error".into(),
                detail: "区域 body 有环".into(),
            });
        }
        let seed = Seed::default();
        self.run_graph(log, body, &order, frame, outer, &seed, tracker)
            .map_err(|error| RunError {
                class: "implementation_error".into(),
                detail: error.to_string(),
            })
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

#[derive(Default)]
struct Seed {
    outcomes: BTreeMap<String, Outcome>,
}

/// 跨整个 run（含区域重复执行）的节点执行计数与已跳过集合。
///
/// 区域每轮都会再次执行 body 节点；`node.started` 的 attempt 必须递增，
/// `node.skipped` 一条 run 里只能写一次（状态机不接受重复跳过）。
#[derive(Default)]
struct Tracker {
    attempts: BTreeMap<String, u32>,
    skipped: BTreeSet<String>,
}

impl Tracker {
    fn from_view(view: &RunView) -> Tracker {
        let mut tracker = Tracker::default();
        for (id, node) in &view.nodes {
            tracker.attempts.insert(id.clone(), node.attempts);
            if node.state == NodeState::Skipped {
                tracker.skipped.insert(id.clone());
            }
        }
        tracker
    }

    fn next_attempt(&mut self, id: &str) -> u32 {
        let attempt = self.attempts.get(id).copied().unwrap_or(0) + 1;
        self.attempts.insert(id.to_string(), attempt);
        attempt
    }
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
            NodeState::Started => continue,
        };
        outcomes.insert(id.clone(), outcome);
    }
    Seed { outcomes }
}

fn admit(
    node: &Node,
    incoming: &[&Edge],
    outcomes: &BTreeMap<String, Outcome>,
    nodes: &BTreeMap<String, Value>,
    frame: &Frame,
) -> Result<bool, RunError> {
    let mut armed = 0usize;
    let mut no_failure = true;
    for edge in incoming {
        let source = &outcomes[&edge.from];
        let on_match = match edge.on {
            EdgeOn::Success => matches!(source, Outcome::Succeeded(_)),
            EdgeOn::Failure => matches!(source, Outcome::Failed(_)),
            EdgeOn::Skipped => matches!(source, Outcome::Skipped),
            EdgeOn::Settled => true,
        };
        let when_match = match &edge.when {
            Some(when) => eval_bool(when, frame, nodes)?,
            None => true,
        };
        if on_match && when_match {
            armed += 1;
        }
        if !matches!(source, Outcome::Succeeded(_) | Outcome::Skipped) {
            no_failure = false;
        }
    }
    Ok(match node.common().join {
        Join::All => armed == incoming.len(),
        Join::Any => armed >= 1,
        Join::Quorum(count) => armed >= count as usize,
        Join::BestEffort => true,
        Join::NoFailure => no_failure,
    })
}

fn sinks_of(graph: &Graph, outcomes: &BTreeMap<String, Outcome>) -> Value {
    let mut sinks: Vec<&Node> = graph
        .nodes
        .iter()
        .filter(|node| !graph.edges.iter().any(|edge| edge.from == node.id()))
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

fn body_values(outer: &BTreeMap<String, Value>, body: &GraphResult) -> BTreeMap<String, Value> {
    let mut values = outer.clone();
    values.extend(body.values.clone());
    values
}

fn eval(
    mapping: &Value,
    frame: &Frame,
    nodes: &BTreeMap<String, Value>,
    reply: Option<&Value>,
) -> Result<Value, RunError> {
    let expr = Expr::parse(mapping).map_err(|error| RunError {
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
    };
    expr::eval(&expr, &scope).map_err(|error| RunError {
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

fn to_run_error(error: LogError) -> RunError {
    RunError {
        class: "journal".into(),
        detail: error.to_string(),
    }
}

/// 边界检查：journal 达到上限时不能在写事件。
fn log_boundary(log: &mut RunLog, epoch_ms: u64) -> Result<Option<String>, EngineError> {
    match log.boundary(epoch_ms)? {
        super::journal::Boundary::Continue | super::journal::Boundary::Compacted { .. } => Ok(None),
        super::journal::Boundary::Paused(_) | super::journal::Boundary::Failed(_) => {
            Ok(Some("journal 达到上限；retention 策略归 P4".into()))
        }
    }
}

/// 本阶段能执行的节点/策略；其余在写任何事件前拒绝。
fn ensure_supported(doc: &FlowDoc) -> Result<(), EngineError> {
    if !doc.contract.params.is_empty() {
        return Err(EngineError::Unsupported(
            "P1-B 不计算 contract.params；带参数的文档归 P1-C".into(),
        ));
    }
    check_graph(&doc.graph)
}

fn check_graph(graph: &Graph) -> Result<(), EngineError> {
    for node in &graph.nodes {
        match node {
            Node::Value(_) => {}
            Node::Task(task) => {
                if !plain_policy(&task.policy) {
                    return Err(EngineError::Unsupported(format!(
                        "P1-B 不执行 policy（节点 {}）；retry/timeout 归 P1-C",
                        task.common.id
                    )));
                }
            }
            Node::Region(region) => check_graph(&region.body)?,
            Node::Subflow(_) => {}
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

fn plain_policy(policy: &super::doc::Policy) -> bool {
    policy.timeout_secs.is_none()
        && policy.retry.is_none()
        && policy.cache.is_none()
        && !policy.gate
        && policy.stream.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::compile;
    use crate::flow::event::{EventKind, NodeStarted, NodeSucceeded, RunQueued};
    use crate::flow::journal::{FsyncMode, JournalConfig, JournalLimit, JournalStore, OnExceed};
    use crate::flow::run::{PauseReason, RunStatus};
    use crate::flow::runlog::{recover, replay, RunLog};
    use crate::flow::validate;
    use crate::platform::test_support::TempDir;
    use serde_json::json;

    const AT: u64 = 1_700_000_000_000;

    fn paused() -> JournalConfig {
        JournalConfig {
            fsync: FsyncMode::Tick,
            limit: JournalLimit {
                max_events: 0,
                max_bytes: 0,
                on_exceed: OnExceed::Pause,
            },
        }
    }

    fn doc(nodes: Value, edges: Value) -> (FlowDoc, Plan) {
        build(json!({}), nodes, edges)
    }

    fn build(interface: Value, nodes: Value, edges: Value) -> (FlowDoc, Plan) {
        let value = json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": interface,
            "graph": {"nodes": nodes, "edges": edges}
        });
        let doc = validate::parse(value).expect("doc");
        let plan = compile::compile(&doc).expect("plan");
        (doc, plan)
    }

    fn queued(input: Value) -> RunQueued {
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: Some(input),
            trigger: None,
            bindings: None,
        }
    }

    struct FakeRouter {
        calls: Vec<(String, Value)>,
        handler: Box<dyn FnMut(&str, &Value) -> Result<Value, RunError>>,
    }

    impl FakeRouter {
        fn ok(value: Value) -> FakeRouter {
            FakeRouter {
                calls: Vec::new(),
                handler: Box::new(move |_, _| Ok(value.clone())),
            }
        }

        fn fail(class: &'static str) -> FakeRouter {
            FakeRouter {
                calls: Vec::new(),
                handler: Box::new(move |_, _| {
                    Err(RunError {
                        class: class.into(),
                        detail: "the capability failed".into(),
                    })
                }),
            }
        }

        fn custom(
            handler: impl FnMut(&str, &Value) -> Result<Value, RunError> + 'static,
        ) -> FakeRouter {
            FakeRouter {
                calls: Vec::new(),
                handler: Box::new(handler),
            }
        }
    }

    impl CapabilityRouter for FakeRouter {
        fn call(&mut self, capability: &str, input: &Value) -> Result<Value, RunError> {
            self.calls.push((capability.to_string(), input.clone()));
            (self.handler)(capability, input)
        }
    }

    #[derive(Default)]
    struct Catalog {
        flows: BTreeMap<String, FlowDoc>,
    }

    impl FlowCatalog for Catalog {
        fn resolve(&self, flow: &str, _version: Option<&str>) -> Option<FlowDoc> {
            self.flows.get(flow).cloned()
        }
    }

    struct Fixture {
        dir: TempDir,
        store: JournalStore,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        Fixture { dir, store }
    }

    fn start(fixture: &Fixture, input: Value) -> RunLog {
        RunLog::create(&fixture.store, "r-1", queued(input), AT).expect("run log")
    }

    fn drive(
        fixture: &Fixture,
        log: &mut RunLog,
        doc: &FlowDoc,
        plan: &Plan,
        router: &mut FakeRouter,
    ) -> Result<RunView, EngineError> {
        let catalog = Catalog::default();
        let mut engine = Engine::new(router, &catalog, &fixture.store, AT);
        engine.run(log, doc, plan)
    }

    #[test]
    fn a_value_chain_runs_to_the_sink() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "value", "out": {"y": {"$add": [{"$from": "/input/x"}, 1]}}},
                {"id": "b", "kind": "value", "out": {"z": {"$from": "/nodes/a/out/y"}}}
            ]),
            json!([{"from": "a", "to": "b"}]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, json!({"x": 1}));
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.status, RunStatus::Succeeded);
        assert_eq!(view.output, Some(json!({"z": 2})));
    }

    #[test]
    fn a_task_calls_the_router_and_maps_the_reply() {
        let (doc, plan) = doc(
            json!([{
                "id": "t",
                "kind": "task",
                "uses": "echo@1",
                "in": {"v": {"$from": "/input/x"}},
                "out": {"r": {"$from": "/reply/v"}}
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, json!({"x": 42}));
        let mut router = FakeRouter::ok(json!({"v": 42}));
        let view = drive(&fixture, &mut log, &doc, &plan, &mut router).expect("run");
        assert_eq!(view.nodes["t"].output, Some(json!({"r": 42})));
        assert_eq!(router.calls, vec![("echo@1".to_string(), json!({"v": 42}))]);
    }

    #[test]
    fn a_join_all_waits_for_every_branch() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "value", "out": {"x": 1}},
                {"id": "b", "kind": "value", "out": {"x": 2}},
                {"id": "c", "kind": "value", "out": {"s": {"$add": [{"$from": "/nodes/a/out/x"}, {"$from": "/nodes/b/out/x"}]}}}
            ]),
            json!([{"from": "a", "to": "c"}, {"from": "b", "to": "c"}]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.nodes["c"].output, Some(json!({"s": 3})));
    }

    #[test]
    fn a_false_when_skips_the_node_and_its_downstream() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "value", "out": {"ok": true}},
                {"id": "b", "kind": "value", "out": {"y": 1}},
                {"id": "c", "kind": "value", "out": {"z": 1}}
            ]),
            json!([
                {"from": "a", "to": "b", "when": {"$eq": [{"$from": "/nodes/a/out/ok"}, false]}},
                {"from": "b", "to": "c"}
            ]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.nodes["b"].state, NodeState::Skipped);
        assert_eq!(view.nodes["c"].state, NodeState::Skipped);
        assert_eq!(view.status, RunStatus::Succeeded);
    }

    #[test]
    fn a_failure_edge_runs_cleanup_but_the_run_still_fails() {
        let (doc, plan) = doc(
            json!([
                {"id": "t", "kind": "task", "uses": "echo@1"},
                {"id": "clean", "kind": "value", "out": {"done": true}, "join": {"mode": "any"}}
            ]),
            json!([{"from": "t", "to": "clean", "on": "failure"}]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::fail("timeout"),
        )
        .expect("run");
        assert_eq!(view.status, RunStatus::Failed);
        assert_eq!(view.nodes["clean"].state, NodeState::Succeeded);
        assert_eq!(view.error.as_ref().expect("error").class, "timeout");
    }

    #[test]
    fn on_error_continue_tolerates_a_failure_as_partial() {
        let (doc, plan) = doc(
            json!([{"id": "t", "kind": "task", "uses": "echo@1", "on_error": "continue"}]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::fail("boom"),
        )
        .expect("run");
        assert_eq!(view.status, RunStatus::Succeeded);
        assert!(view.partial);
    }

    #[test]
    fn join_any_admits_when_one_branch_armed() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "task", "uses": "echo@1"},
                {"id": "b", "kind": "value", "out": {"x": 1}},
                {"id": "c", "kind": "value", "out": {"y": 1}, "join": {"mode": "any"}}
            ]),
            json!([{"from": "a", "to": "c"}, {"from": "b", "to": "c"}]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::fail("boom"),
        )
        .expect("run");
        assert_eq!(view.nodes["c"].state, NodeState::Succeeded);
        assert_eq!(view.status, RunStatus::Failed);
    }

    #[test]
    fn a_sequence_region_runs_its_body_once() {
        let (doc, plan) = doc(
            json!([{
                "id": "r",
                "kind": "region",
                "mode": "sequence",
                "body": {"nodes": [{"id": "b1", "kind": "value", "out": {"v": 2}}], "edges": []},
                "out": {"$from": "/nodes/b1/out/v"}
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.output, Some(json!(2)));
    }

    #[test]
    fn a_parallel_region_runs_every_root() {
        let (doc, plan) = doc(
            json!([{
                "id": "p",
                "kind": "region",
                "mode": "parallel",
                "body": {
                    "nodes": [
                        {"id": "a", "kind": "value", "out": {"x": 1}},
                        {"id": "b", "kind": "value", "out": {"y": 2}}
                    ],
                    "edges": []
                }
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.output, Some(json!({"a": {"x": 1}, "b": {"y": 2}})));
    }

    #[test]
    fn a_map_region_projects_each_item() {
        let (doc, plan) = doc(
            json!([{
                "id": "m",
                "kind": "region",
                "mode": "map",
                "over": {"$from": "/input/items"},
                "body": {"nodes": [{"id": "double", "kind": "value", "out": {"v": {"$add": [{"$from": "/item"}, {"$from": "/item"}]}}}], "edges": []},
                "out": {"$from": "/nodes/double/out/v"}
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, json!({"items": [1, 2, 3]}));
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.output, Some(json!([2, 4, 6])));
    }

    #[test]
    fn a_loop_region_stops_at_until_with_state() {
        let (doc, plan) = doc(
            json!([{
                "id": "poll",
                "kind": "region",
                "mode": "loop",
                "state": {"n": 0},
                "until": {"$ge": [{"$from": "/state/n"}, 2]},
                "max": 5,
                "body": {"nodes": [{"id": "step", "kind": "value", "out": {"n": {"$add": [{"$from": "/state/n"}, 1]}}}], "edges": []},
                "next": {"n": {"$from": "/nodes/step/out/n"}}
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.output, Some(json!({"n": 2})));
        assert_eq!(view.nodes["step"].attempts, 3);
    }

    #[test]
    fn a_subflow_runs_a_child_run_from_the_catalog() {
        let (child, _) = doc(
            json!([{"id": "c", "kind": "value", "out": {"y": 7}}]),
            json!([]),
        );
        let mut catalog = Catalog::default();
        catalog.flows.insert("child".into(), child);

        let (parent, plan) = doc(
            json!([{
                "id": "s",
                "kind": "subflow",
                "flow": "child",
                "out": {"r": {"$from": "/reply/y"}}
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let mut router = FakeRouter::ok(Value::Null);
        let mut engine = Engine::new(&mut router, &catalog, &fixture.store, AT);
        let view = engine.run(&mut log, &parent, &plan).expect("run");
        assert_eq!(view.nodes["s"].output, Some(json!({"r": 7})));

        let child_view = replay(&fixture.store, "r-1.0.demo").expect("child journal");
        assert_eq!(child_view.status, RunStatus::Succeeded);
        assert_eq!(child_view.output, Some(json!({"y": 7})));
    }

    #[test]
    fn unsupported_nodes_are_rejected_before_any_event() {
        let (doc, plan) = doc(
            json!([{"id": "ask", "kind": "human", "form": {"schema": {}}}]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let error = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect_err("unsupported");
        assert!(matches!(error, EngineError::Unsupported(_)));
        let events = fixture.store.read("r-1").expect("read").events;
        assert_eq!(events.len(), 1);
    }

    #[test]
    fn a_crash_between_nodes_resumes_and_skips_settled_nodes() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "value", "out": {"y": {"$from": "/input/x"}}},
                {"id": "b", "kind": "value", "out": {"z": {"$from": "/nodes/a/out/y"}}}
            ]),
            json!([{"from": "a", "to": "b"}]),
        );
        let fixture = fixture();
        {
            let mut log = start(&fixture, json!({"x": 5}));
            log.append(EventKind::RunStarted, AT).expect("started");
            log.append(
                EventKind::NodeStarted(NodeStarted {
                    node: "a".into(),
                    attempt: 1,
                }),
                AT,
            )
            .expect("node started");
            log.append(
                EventKind::NodeSucceeded(NodeSucceeded {
                    node: "a".into(),
                    attempt: 1,
                    output: Some(json!({"y": 5})),
                }),
                AT,
            )
            .expect("node succeeded");
            log.commit().expect("commit");
        }

        let recovered = recover(&fixture.store, "r-1", AT).expect("recover");
        assert_eq!(recovered.status, RunStatus::Paused);
        assert_eq!(recovered.pause_reason, Some(PauseReason::Interrupted));

        let mut log = RunLog::open(&fixture.store, "r-1").expect("open");
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("resume");
        assert_eq!(view.status, RunStatus::Succeeded);
        assert_eq!(view.nodes["b"].output, Some(json!({"z": 5})));
    }

    #[test]
    fn quorum_needs_enough_armed_edges() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "task", "uses": "echo@1", "on_error": "continue"},
                {"id": "b", "kind": "value", "out": {"x": 1}},
                {"id": "c", "kind": "value", "out": {"x": 2}},
                {"id": "d", "kind": "value", "out": {"ok": true}, "join": {"mode": "quorum", "n": 2}}
            ]),
            json!([
                {"from": "a", "to": "d"},
                {"from": "b", "to": "d"},
                {"from": "c", "to": "d"}
            ]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::fail("boom"),
        )
        .expect("run");
        assert_eq!(view.nodes["d"].state, NodeState::Succeeded);
        assert_eq!(view.status, RunStatus::Succeeded);
        assert!(view.partial);
    }

    #[test]
    fn no_failure_join_accepts_skipped_sources() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "value", "out": {"ok": true}},
                {"id": "b", "kind": "value", "out": {"x": 1}},
                {"id": "d", "kind": "value", "out": {"done": true}, "join": {"mode": "no_failure"}}
            ]),
            json!([
                {"from": "a", "to": "b", "when": {"$eq": [{"$from": "/nodes/a/out/ok"}, false]}},
                {"from": "a", "to": "d"},
                {"from": "b", "to": "d"}
            ]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.nodes["b"].state, NodeState::Skipped);
        assert_eq!(view.nodes["d"].state, NodeState::Succeeded);
    }

    #[test]
    fn map_tolerates_up_to_max_failures() {
        let (doc, plan) = doc(
            json!([{
                "id": "m",
                "kind": "region",
                "mode": "map",
                "over": {"$from": "/input/items"},
                "max_failures": 1,
                "body": {"nodes": [{"id": "call", "kind": "task", "uses": "echo@1", "in": {"v": {"$from": "/item"}}}], "edges": []},
                "out": {"$from": "/nodes/call/out/v"}
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, json!({"items": [1, 2, 3]}));
        let mut router = FakeRouter::custom(|_, input| {
            let value = input.get("v").and_then(Value::as_i64).unwrap_or(0);
            if value == 2 {
                Err(RunError {
                    class: "boom".into(),
                    detail: "item 2 failed".into(),
                })
            } else {
                Ok(json!({"v": value}))
            }
        });
        let view = drive(&fixture, &mut log, &doc, &plan, &mut router).expect("run");
        assert_eq!(view.output, Some(json!([1, Value::Null, 3])));
        assert!(view.partial);
    }

    #[test]
    fn a_loop_that_never_stops_fails_the_region() {
        let (doc, plan) = doc(
            json!([{
                "id": "poll",
                "kind": "region",
                "mode": "loop",
                "state": {"n": 0},
                "until": {"$ge": [{"$from": "/state/n"}, 5]},
                "max": 2,
                "body": {"nodes": [{"id": "step", "kind": "value", "out": {"n": {"$add": [{"$from": "/state/n"}, 1]}}}], "edges": []},
                "next": {"n": {"$from": "/nodes/step/out/n"}}
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.status, RunStatus::Failed);
        assert_eq!(
            view.error.as_ref().expect("error").class,
            "implementation_error"
        );
    }

    #[test]
    fn a_missing_subflow_fails_the_node() {
        let (doc, plan) = doc(
            json!([{"id": "s", "kind": "subflow", "flow": "missing"}]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.status, RunStatus::Failed);
        assert_eq!(
            view.error.as_ref().expect("error").class,
            "subflow_not_found"
        );
    }

    #[test]
    fn the_interface_output_node_wins_over_sinks() {
        let (doc, plan) = build(
            json!({"capability": {"name": "run", "entry": "a", "output": "a"}}),
            json!([
                {"id": "a", "kind": "value", "out": {"x": 1}},
                {"id": "b", "kind": "value", "out": {"y": 2}}
            ]),
            json!([{"from": "a", "to": "b"}]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.output, Some(json!({"x": 1})));
    }

    #[test]
    fn nested_regions_see_their_own_body_scope() {
        let (doc, plan) = doc(
            json!([{
                "id": "outer",
                "kind": "region",
                "mode": "sequence",
                "body": {
                    "nodes": [{
                        "id": "inner",
                        "kind": "region",
                        "mode": "sequence",
                        "body": {"nodes": [{"id": "deep", "kind": "value", "out": {"v": 9}}], "edges": []},
                        "out": {"$from": "/nodes/deep/out/v"}
                    }],
                    "edges": []
                },
                "out": {"$from": "/nodes/inner/out"}
            }]),
            json!([]),
        );
        let fixture = fixture();
        let mut log = start(&fixture, Value::Null);
        let view = drive(
            &fixture,
            &mut log,
            &doc,
            &plan,
            &mut FakeRouter::ok(Value::Null),
        )
        .expect("run");
        assert_eq!(view.output, Some(json!(9)));
    }
}
