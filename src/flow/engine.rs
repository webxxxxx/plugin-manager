//! P1-A 的最小执行循环：只跑一条链上的 `task` / `value` 节点。
//!
//! 每个节点先写 `node.started`（intent），执行成功写 `node.succeeded`
//! （result），失败写 `node.failed` + `run.failed`。事件先落 journal，视图由
//! [`super::runlog::RunLog`] 同步更新；P1-A 不处理边条件、join、region 与
//! 重试，遇到就明确拒绝，交给 P1-B/P1-C。

use std::collections::BTreeMap;
use std::fmt;

use serde_json::{json, Value};

use super::compile::Plan;
use super::doc::{EdgeOn, FlowDoc, Node, Policy};
use super::event::{EventKind, NodeFailed, NodeStarted, NodeSucceeded, RunFailed, RunSucceeded};
use super::expr::{self, Expr, Scope};
use super::journal::Boundary;
use super::run::{NodeState, PauseReason, RunError, RunStatus, RunView};
use super::runlog::{LogError, RunLog};

/// 能力调用 seam：P1-A 只定义它，真实 bindings/retry/cache/stream 归 P1-C。
pub trait CapabilityRouter {
    fn call(&mut self, capability: &str, input: &Value) -> Result<Value, RunError>;
}

/// 执行循环在「不能跑」和「跑出失败」之外的基础设施错误。
pub enum EngineError {
    Log(LogError),
    /// 文档形状超出 P1-A 的范围（不是运行失败）。
    Unsupported(String),
}

impl fmt::Display for EngineError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EngineError::Log(error) => write!(formatter, "{error}"),
            EngineError::Unsupported(detail) => formatter.write_str(detail),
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

/// 推进一条 run 到终态。
///
/// - `queued`：写 `run.started` 后从头跑；
/// - `paused(interrupted)` 且没有 in-flight 节点：写 `run.resumed`，跳过已成功
///   的节点继续（崩溃恢复的续跑）；
/// - 已经在执行（`running`）或其它暂停原因：返回 `Unsupported`，由 P3/P4 接；
/// - 终态：原样返回。
///
/// 执行失败不是 `Err`——失败已经写进 journal，`Err` 只表示基础设施出错或文档
/// 超出范围。
pub fn run<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    epoch_ms: u64,
) -> Result<RunView, EngineError> {
    ensure_chain(doc, plan)?;
    if !doc.contract.params.is_empty() {
        return Err(EngineError::Unsupported(
            "P1-A 不计算 contract.params；带参数的文档归 P1-C".into(),
        ));
    }
    match log.view().status {
        RunStatus::Queued => {
            log.append(EventKind::RunStarted, epoch_ms)?;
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
            log.append(EventKind::RunResumed, epoch_ms)?;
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
            Some(NodeState::Started) => {
                return Err(EngineError::Unsupported(format!("节点 {id} 仍在执行")))
            }
            Some(NodeState::Failed) | None => {}
        }
        let node = doc
            .graph
            .nodes
            .iter()
            .find(|node| node.id() == id)
            .ok_or_else(|| EngineError::Unsupported(format!("plan 里的节点 {id} 不在图里")))?;
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: id.clone(),
                attempt: 1,
            }),
            epoch_ms,
        )?;
        // intent 必须先落盘再产生副作用（ADR-0055）；否则崩在调用中会丢证据。
        log.commit()?;
        match execute(node, &input, &params, doc, &outputs, router) {
            Ok(output) => {
                log.append(
                    EventKind::NodeSucceeded(NodeSucceeded {
                        node: id.clone(),
                        attempt: 1,
                        output: Some(output.clone()),
                    }),
                    epoch_ms,
                )?;
                match log.boundary(epoch_ms)? {
                    Boundary::Continue | Boundary::Compacted { .. } => {}
                    Boundary::Paused(_) | Boundary::Failed(_) => {
                        return Err(EngineError::Unsupported(
                            "journal 达到上限；retention 策略归 P4".into(),
                        ))
                    }
                }
                outputs.insert(id.clone(), output);
            }
            Err(error) => {
                log.append(
                    EventKind::NodeFailed(NodeFailed {
                        node: id.clone(),
                        attempt: 1,
                        error: error.clone(),
                    }),
                    epoch_ms,
                )?;
                log.append(EventKind::RunFailed(RunFailed { error }), epoch_ms)?;
                log.commit()?;
                return Ok(log.view().clone());
            }
        }
    }

    let output = plan.order.last().and_then(|id| outputs.get(id)).cloned();
    log.append(EventKind::RunSucceeded(RunSucceeded { output }), epoch_ms)?;
    log.commit()?;
    Ok(log.view().clone())
}

fn execute<R: CapabilityRouter>(
    node: &Node,
    input: &Value,
    params: &Value,
    doc: &FlowDoc,
    outputs: &BTreeMap<String, Value>,
    router: &mut R,
) -> Result<Value, RunError> {
    match node {
        Node::Value(value) => eval_mapping(&value.output, input, params, doc, outputs, None),
        Node::Task(task) => {
            let call_input = eval_mapping(&task.input, input, params, doc, outputs, None)?;
            let reply = router.call(&task.uses, &call_input)?;
            match &task.output {
                Some(mapping) => eval_mapping(mapping, input, params, doc, outputs, Some(&reply)),
                None => Ok(reply),
            }
        }
        other => Err(RunError {
            class: "unsupported_node".into(),
            detail: format!("P1-A 只执行 task/value，收到 {}", other.kind()),
        }),
    }
}

fn eval_mapping(
    mapping: &Value,
    input: &Value,
    params: &Value,
    doc: &FlowDoc,
    outputs: &BTreeMap<String, Value>,
    reply: Option<&Value>,
) -> Result<Value, RunError> {
    let expr = Expr::parse(mapping).map_err(|error| RunError {
        class: "invalid_expression".into(),
        detail: error.detail,
    })?;
    let scope = Scope {
        input,
        params,
        consts: &doc.constants,
        nodes: outputs,
        reply,
    };
    expr::eval(&expr, &scope).map_err(|error| RunError {
        class: "eval_failed".into(),
        detail: error.detail,
    })
}

fn plain_policy(policy: &Policy) -> bool {
    policy.timeout_secs.is_none()
        && policy.retry.is_none()
        && policy.cache.is_none()
        && !policy.gate
        && policy.stream.is_none()
}

/// P1-A 只接受一条链：节点顺序与 `plan.order` 一致，边只有相邻节点之间的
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
            "P1-A 只执行线性图（边的数量与链不一致）".into(),
        ));
    }
    for edge in &doc.graph.edges {
        if edge.on != EdgeOn::Success || edge.when.is_some() || edge.port.is_some() {
            return Err(EngineError::Unsupported(
                "P1-A 只执行无条件的 success 边".into(),
            ));
        }
        if !expected
            .iter()
            .any(|(from, to)| *from == edge.from && *to == edge.to)
        {
            return Err(EngineError::Unsupported(format!(
                "P1-A 只执行线性图，边 {} -> {} 不在链上",
                edge.from, edge.to
            )));
        }
    }
    for id in &plan.order {
        let node = doc
            .graph
            .nodes
            .iter()
            .find(|node| node.id() == id)
            .ok_or_else(|| EngineError::Unsupported(format!("plan 里的节点 {id} 不在图里")))?;
        match node {
            Node::Value(_) => {}
            Node::Task(task) if plain_policy(&task.policy) => {}
            Node::Task(task) => {
                return Err(EngineError::Unsupported(format!(
                    "P1-A 不执行 policy（节点 {}）；retry/timeout 归 P1-C",
                    task.common.id
                )))
            }
            other => {
                return Err(EngineError::Unsupported(format!(
                    "P1-A 只执行 task/value，收到 {}",
                    other.kind()
                )))
            }
        }
    }
    Ok(())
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
        let value = json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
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
        reply: Result<Value, RunError>,
        calls: Vec<(String, Value)>,
    }

    impl FakeRouter {
        fn ok(reply: Value) -> FakeRouter {
            FakeRouter {
                reply: Ok(reply),
                calls: Vec::new(),
            }
        }

        fn err() -> FakeRouter {
            FakeRouter {
                reply: Err(RunError {
                    class: "boom".into(),
                    detail: "the capability failed".into(),
                }),
                calls: Vec::new(),
            }
        }
    }

    impl CapabilityRouter for FakeRouter {
        fn call(&mut self, capability: &str, input: &Value) -> Result<Value, RunError> {
            self.calls.push((capability.to_string(), input.clone()));
            self.reply.clone()
        }
    }

    fn run_log(store: &JournalStore, input: Value) -> RunLog {
        RunLog::create(store, "r-1", queued(input), AT).expect("run log")
    }

    #[test]
    fn a_value_chain_computes_from_input_and_previous_nodes() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "value", "out": {"y": {"$add": [{"$from": "/input/x"}, 1]}}},
                {"id": "b", "kind": "value", "out": {"z": {"$from": "/nodes/a/out/y"}}}
            ]),
            json!([{"from": "a", "to": "b"}]),
        );
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        let mut log = run_log(&store, json!({"x": 1}));
        let view = run(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null), AT).expect("run");
        assert_eq!(view.status, crate::flow::run::RunStatus::Succeeded);
        assert_eq!(view.nodes["b"].output, Some(json!({"z": 2})));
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
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        let mut log = run_log(&store, json!({"x": 42}));
        let mut router = FakeRouter::ok(json!({"v": 42}));
        let view = run(&mut log, &doc, &plan, &mut router, AT).expect("run");
        assert_eq!(view.status, crate::flow::run::RunStatus::Succeeded);
        assert_eq!(view.nodes["t"].output, Some(json!({"r": 42})));
        assert_eq!(router.calls, vec![("echo@1".to_string(), json!({"v": 42}))]);
    }

    #[test]
    fn a_router_failure_lands_as_node_and_run_failure() {
        let (doc, plan) = doc(
            json!([{"id": "t", "kind": "task", "uses": "echo@1"}]),
            json!([]),
        );
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        let mut log = run_log(&store, Value::Null);
        let view = run(&mut log, &doc, &plan, &mut FakeRouter::err(), AT).expect("run");
        assert_eq!(view.status, crate::flow::run::RunStatus::Failed);
        assert_eq!(view.nodes["t"].error.as_ref().expect("error").class, "boom");
        assert_eq!(view.error.as_ref().expect("run error").class, "boom");
    }

    #[test]
    fn branching_graphs_are_rejected_until_p1_b() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "value", "out": {}},
                {"id": "b", "kind": "value", "out": {}},
                {"id": "c", "kind": "value", "out": {}}
            ]),
            json!([{"from": "a", "to": "c"}, {"from": "b", "to": "c"}]),
        );
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        let mut log = run_log(&store, Value::Null);
        let error = run(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null), AT)
            .expect_err("unsupported");
        assert!(matches!(error, EngineError::Unsupported(_)));
    }

    #[test]
    fn the_run_can_be_replayed_and_reopened_from_the_journal() {
        let (doc, plan) = doc(
            json!([{"id": "a", "kind": "value", "out": {"y": {"$from": "/input/x"}}}]),
            json!([]),
        );
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        let mut log = run_log(&store, json!({"x": 7}));
        let view = run(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null), AT).expect("run");

        let replayed = replay(&store, "r-1").expect("replay");
        assert_eq!(replayed, view);
        let reopened = RunLog::open(&store, "r-1").expect("open");
        assert_eq!(reopened.view(), &view);
    }

    #[test]
    fn a_crash_between_nodes_resumes_from_the_journal() {
        let (doc, plan) = doc(
            json!([
                {"id": "a", "kind": "value", "out": {"y": {"$from": "/input/x"}}},
                {"id": "b", "kind": "value", "out": {"z": {"$from": "/nodes/a/out/y"}}}
            ]),
            json!([{"from": "a", "to": "b"}]),
        );
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        {
            // 模拟进程在 a 完成、b 还没开始之间退出：run 停在 running。
            let mut log = run_log(&store, json!({"x": 5}));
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

        let recovered = recover(&store, "r-1", AT).expect("recover");
        assert_eq!(recovered.status, RunStatus::Paused);
        assert_eq!(recovered.pause_reason, Some(PauseReason::Interrupted));

        let mut log = RunLog::open(&store, "r-1").expect("open");
        let view =
            run(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null), AT).expect("resume");
        assert_eq!(view.status, RunStatus::Succeeded);
        assert_eq!(view.nodes["b"].output, Some(json!({"z": 5})));
    }

    #[test]
    fn a_crash_with_an_in_flight_node_refuses_to_resume() {
        let (doc, plan) = doc(
            json!([{"id": "a", "kind": "task", "uses": "echo@1"}]),
            json!([]),
        );
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        {
            let mut log = run_log(&store, Value::Null);
            log.append(EventKind::RunStarted, AT).expect("started");
            log.append(
                EventKind::NodeStarted(NodeStarted {
                    node: "a".into(),
                    attempt: 1,
                }),
                AT,
            )
            .expect("node started");
            log.commit().expect("commit");
        }

        let recovered = recover(&store, "r-1", AT).expect("recover");
        assert_eq!(recovered.status, RunStatus::Paused);
        assert_eq!(
            recovered.nodes["a"].state,
            crate::flow::run::NodeState::Started
        );

        let mut log = RunLog::open(&store, "r-1").expect("open");
        let error = run(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null), AT)
            .expect_err("in-flight");
        assert!(matches!(error, EngineError::Unsupported(_)));
    }

    #[test]
    fn a_task_with_policy_is_rejected_before_any_event() {
        let (doc, plan) = doc(
            json!([{
                "id": "t",
                "kind": "task",
                "uses": "echo@1",
                "policy": {"timeout_secs": 5}
            }]),
            json!([]),
        );
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, paused());
        let mut log = run_log(&store, Value::Null);
        let error = run(&mut log, &doc, &plan, &mut FakeRouter::ok(Value::Null), AT)
            .expect_err("policy");
        assert!(matches!(error, EngineError::Unsupported(_)));
        // 拒绝发生在写 run.started 之前：journal 里只有 run.queued。
        let read = store.read("r-1").expect("read");
        assert_eq!(read.events.len(), 1);
    }
}
