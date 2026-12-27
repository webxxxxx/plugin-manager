//! v4 运行时测试（P4，#726）：用真实的 `Supervisor` + 假控制面回答宿主请求。
//!
//! 测试不经过 HTTP：`pump` 返回的 `ControlCall` 直接在这里回答，等价于
//! daemon 的 `dispatch_control`；run 线程、journal、暂停/提交/取消/恢复都走
//! 生产路径。

#![cfg(test)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::daemon::blocking::{self, BoundedPool, HostTask};
use crate::flow::run::NodeState;
use crate::flow::store::FlowStore;
use crate::flow::validate;
use crate::kernel::contract::{Capability, Effect, Reply};
use crate::kernel::registry::{contract_for, Carrier, Registry, Service};
use crate::platform::paths::Paths;
use crate::platform::settings::{JournalOnExceed, Settings};
use crate::platform::test_support::TempDir;
use crate::wire::contract::rawhub::RawHub;

pub(super) struct Harness {
    _dir: TempDir,
    pub(super) config: Arc<Config>,
    wake: Arc<Wake>,
    pub(super) runtime: FlowRuntime,
    pub(super) host: Supervisor,
    pub(super) blocking: BoundedPool<HostTask>,
    pub(super) jobs: crate::daemon::jobs::CallJobs,
    pub(super) answered: Vec<String>,
}

impl Harness {
    pub(super) fn new() -> Harness {
        Harness::with_settings(Settings::default())
    }

    /// journal 上限很小 + 指定超限动作（#800）：事件数在第一个 value 节点
    /// 结算后到顶。
    fn with_journal(max_events: u64, on_exceed: JournalOnExceed) -> Harness {
        Harness::with_settings(Settings {
            flow_journal_max_events: Some(max_events),
            flow_journal_on_exceed: Some(on_exceed),
            ..Settings::default()
        })
    }

    pub(super) fn with_settings(settings: Settings) -> Harness {
        let dir = TempDir::with_prefix("flow-runtime");
        let config = Arc::new(Config::with_paths(settings, None, Paths::under(dir.path())));
        let wake = Arc::new(Wake::new());
        let mut host = Supervisor::new(
            config.clone(),
            Registry::new(),
            RawHub::new(config.limits.clone()),
            Arc::new(|_: &str, _: &str, _: &serde_json::Value| {}),
        );
        host.set_wake(wake.clone());
        let (completions, _done) = std::sync::mpsc::sync_channel(4);
        let blocking = blocking::pool(1, completions);
        let runtime = FlowRuntime::new(&config, wake.clone(), Arc::new(Hub::new()));
        let jobs = crate::daemon::jobs::CallJobs::new(
            config.paths.clone(),
            config.settings.job_ttl(),
            config.settings.job_max_per_owner(),
        );
        Harness {
            _dir: dir,
            config,
            wake,
            runtime,
            host,
            blocking,
            jobs,
            answered: Vec::new(),
        }
    }

    /// 起 run：直接走 HTTP 与触发器共用的 `start_doc`，文档在这里已经读好。
    fn start_request(flow: &str, bindings: serde_json::Value) -> StartRequest {
        StartRequest {
            flow: flow.to_string(),
            version: None,
            input: None,
            params: None,
            bindings,
            trigger: None,
        }
    }

    pub(super) fn start_result(
        &mut self,
        doc: serde_json::Value,
        bindings: serde_json::Value,
    ) -> Result<String, StartError> {
        let flow = doc["id"].as_str().expect("flow id").to_string();
        let doc = validate::parse(doc).expect("doc");
        self.runtime
            .start_doc(&self.host, doc, Harness::start_request(&flow, bindings))
    }

    pub(super) fn start(&mut self, doc: serde_json::Value, bindings: serde_json::Value) -> String {
        self.start_result(doc, bindings).expect("start")
    }

    /// 推进到 `until` 成立：每轮回答一次宿主请求（管理工具调用）。
    pub(super) fn serve(&mut self, run: &str, until: impl Fn(&RunView) -> bool) -> RunView {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let calls = self
                .runtime
                .pump(&mut self.host, &self.blocking, &self.jobs);
            for call in calls {
                self.answered.push(call.method.to_string());
                (call.done)(Ok(Reply::Value(json!({"ok": true}))));
            }
            self.runtime.tick(&self.host);
            if let Some(view) = self.runtime.raw_view(run) {
                if until(&view) {
                    return view;
                }
            }
            assert!(
                Instant::now() < deadline,
                "等不到期望状态；当前 {:?}",
                self.runtime.raw_view(run).map(|view| view.status)
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// 回答宿主请求直到 predicate 成立（用于暂停提交后仍在飞的回调）。
    pub(super) fn answer_until(&mut self, until: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let calls = self
                .runtime
                .pump(&mut self.host, &self.blocking, &self.jobs);
            for call in calls {
                self.answered.push(call.method.to_string());
                (call.done)(Ok(Reply::Value(json!({"ok": true}))));
            }
            self.runtime.tick(&self.host);
            if until(self) {
                return;
            }
            assert!(Instant::now() < deadline, "等不到宿主请求被回答");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    pub(super) fn paused(&mut self, run: &str) -> RunView {
        self.serve(run, |view| view.status == RunStatus::Paused)
    }

    pub(super) fn terminal(&mut self, run: &str) -> RunView {
        self.serve(run, |view| view.status.is_terminal())
    }
}

pub(super) fn task_doc(id: &str, uses: &str) -> serde_json::Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{"id": "call", "kind": "task", "uses": uses}],
            "edges": []
        }
    })
}

fn two_task_doc(id: &str, uses: &str) -> serde_json::Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "first", "kind": "task", "uses": uses},
                {"id": "second", "kind": "task", "uses": uses}
            ],
            "edges": [{"from": "first", "to": "second"}]
        }
    })
}

/// 两个串行 value 节点：事件数上限 5 时第一个节点结算后停（#800）。
fn two_value_doc(id: &str) -> serde_json::Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "a", "kind": "value", "out": {"step": "a"}},
                {"id": "b", "kind": "value", "out": {"step": "b"}}
            ],
            "edges": [{"from": "a", "to": "b"}]
        }
    })
}

pub(super) fn human_doc(id: &str) -> serde_json::Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {"id": "ask", "kind": "human", "form": {"schema": {
                    "type": "object",
                    "required": ["ok"],
                    "additionalProperties": false,
                    "properties": {"ok": {"type": "boolean"}}
                }}},
                {"id": "done", "kind": "value", "out": {"ok": {"$from": "/nodes/ask/out/ok"}}}
            ],
            "edges": [{"from": "ask", "to": "done"}]
        }
    })
}

pub(super) fn svcd(uses: &str) -> serde_json::Value {
    json!({ uses: {"provider": "svcd"} })
}

/// 一条每秒触发的 flow；`nodes` 决定它有没有外部调用。
pub(super) fn triggered_doc(id: &str, nodes: serde_json::Value) -> serde_json::Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {"triggers": [
            {"id": "tick", "kind": "schedule", "cron": "*/1 * * * * *"}
        ]},
        "graph": {"nodes": nodes, "edges": []}
    })
}

/// 每 2 秒一次的值流；用来验证重扫不会推后 interval 的周期。
fn interval_doc(id: &str) -> serde_json::Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {"triggers": [
            {"id": "poll", "kind": "interval", "every_secs": 2}
        ]},
        "graph": {"nodes": [{"id": "v", "kind": "value", "out": {}}], "edges": []}
    })
}

pub(super) fn write_flow(harness: &Harness, value: &serde_json::Value) {
    let id = value["id"].as_str().expect("flow id");
    FlowStore::new(harness.config.paths.flows_dir.clone())
        .write(
            id,
            value,
            None,
            &harness.config.deployment,
            &crate::daemon::flow_targets::capabilities(&harness.host),
        )
        .expect("write flow");
}

/// 声明一项能力的测试 provider；没有 exec/impl_ref，调用会在宿主侧明确失败，
/// 但绑定解析只看契约。
pub(super) fn provider(id: &str, capability: &str, version: &str) -> Service {
    let limits = crate::platform::limits::test_default();
    let contract = contract_for(
        id,
        version,
        vec![Capability {
            name: crate::kernel::contract::CapabilityName::new(capability),
            desc: "trigger test".to_string(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
            stream: false,
        }],
        Carrier::Slot,
        &limits,
    );
    let mut service = Service::builtin_svc(&limits);
    service.id = id.to_string();
    service.version = version.to_string();
    service.contract = contract;
    service.impl_ref = None;
    service
}

#[test]
fn a_run_resolves_its_binding_calls_the_host_and_succeeds() {
    let mut harness = Harness::new();
    let run = harness.start(task_doc("hello", "services@0"), svcd("services@0"));
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(harness.answered, ["svc.list"]);
    let bound = view.bindings.expect("run.bound");
    assert_eq!(bound["services@0"].provider, "svcd");
}

#[test]
fn a_human_gate_pauses_until_the_wait_id_is_submitted() {
    let mut harness = Harness::new();
    let run = harness.start(human_doc("gate"), json!({}));
    let paused = harness.paused(&run);
    let wait_id = paused.wait_id.clone().expect("wait_id");
    harness
        .runtime
        .submit(&run, &wait_id, json!({"ok": true}))
        .expect("submit");
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!({"ok": true})));
}

#[test]
fn a_wrong_wait_id_is_refused_without_touching_the_run() {
    let mut harness = Harness::new();
    let run = harness.start(human_doc("gate"), json!({}));
    harness.paused(&run);
    let error = harness
        .runtime
        .submit(&run, "not-the-wait-id", json!({"ok": true}))
        .expect_err("错误的 wait_id");
    assert_eq!(error, ControlError::StaleWait(run.clone()));
    assert_eq!(
        harness.runtime.view(&run).expect("view").status,
        RunStatus::Paused
    );
    // 正确的令牌仍然可用：拒绝没有消费掉这次暂停。
    let wait_id = harness
        .runtime
        .view(&run)
        .expect("view")
        .wait_id
        .expect("wait_id");
    harness
        .runtime
        .submit(&run, &wait_id, json!({"ok": true}))
        .expect("submit");
    assert_eq!(harness.terminal(&run).status, RunStatus::Succeeded);
}

#[test]
fn a_cancel_on_a_paused_run_terminates_it() {
    let mut harness = Harness::new();
    let run = harness.start(human_doc("gate"), json!({}));
    harness.paused(&run);
    harness
        .runtime
        .cancel(&run, Some("测试取消".to_string()))
        .expect("cancel");
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Cancelled);
}

#[test]
fn a_flow_run_progress_event_tracks_pause_and_terminal_projection() {
    use crate::kernel::events::{HostEventBus, Polled, SERVICE_FLOW_RUN_PROGRESS};

    let mut harness = Harness::new();
    let events = Arc::new(HostEventBus::new());
    let subscription = events
        .subscribe(&[SERVICE_FLOW_RUN_PROGRESS.to_string()])
        .expect("subscribe");
    harness.runtime = harness.runtime.with_host_events(events.clone());
    let run = harness.start(human_doc("gate"), json!({}));
    let paused = harness.paused(&run);
    let Polled::Events(rows) = events.poll(subscription.id) else {
        panic!("缺少 gate 暂停的进度事件");
    };
    let progress: Vec<_> = rows
        .iter()
        .filter(|event| event.topic == SERVICE_FLOW_RUN_PROGRESS)
        .collect();
    let row = progress.last().expect("progress event");
    assert_eq!(row.payload["run_id"], json!(run));
    assert_eq!(row.payload["status"], json!("paused"));
    assert_eq!(row.payload["pause_reason"], json!("wait_input"));
    assert_eq!(row.payload["pause_node"], json!("ask"));
    assert_eq!(
        row.payload["wait_id"],
        json!(paused.wait_id.clone().unwrap())
    );
    assert!(row.payload.get("input").is_none());

    let wait_id = paused.wait_id.expect("wait_id");
    harness
        .runtime
        .submit(&run, &wait_id, json!({"ok": true}))
        .expect("submit");
    assert_eq!(harness.terminal(&run).status, RunStatus::Succeeded);
    let Polled::Events(rows) = events.poll(subscription.id) else {
        panic!("缺少 succeeded 的进度事件");
    };
    let row = rows
        .iter()
        .find(|event| event.topic == SERVICE_FLOW_RUN_PROGRESS)
        .expect("progress event");
    assert_eq!(row.payload["run_id"], json!(run));
    assert_eq!(row.payload["status"], json!("succeeded"));
    assert!(row.payload.get("pause_reason").is_none());

    let cancelled_run = harness.start(human_doc("gate"), json!({}));
    harness.paused(&cancelled_run);
    harness
        .runtime
        .cancel(&cancelled_run, Some("测试取消".to_string()))
        .expect("cancel");
    assert_eq!(harness.terminal(&cancelled_run).status, RunStatus::Cancelled);
    let Polled::Events(rows) = events.poll(subscription.id) else {
        panic!("缺少 cancelled 的进度事件");
    };
    let row = rows
        .iter()
        .find(|event| event.topic == SERVICE_FLOW_RUN_PROGRESS)
        .expect("progress event");
    assert_eq!(row.payload["run_id"], json!(cancelled_run));
    assert_eq!(row.payload["status"], json!("cancelled"));
}

#[test]
fn a_flow_run_terminal_event_is_published_but_gate_pause_is_not() {
    use crate::kernel::events::{HostEventBus, Polled, SERVICE_FLOW_RUN_CHANGED};

    let mut harness = Harness::new();
    let events = Arc::new(HostEventBus::new());
    let subscription = events
        .subscribe(&[SERVICE_FLOW_RUN_CHANGED.to_string()])
        .expect("subscribe");
    harness.runtime = harness.runtime.with_host_events(events.clone());
    let run = harness.start(human_doc("gate"), json!({}));
    harness.paused(&run);
    assert_eq!(
        events.poll(subscription.id),
        Polled::Empty,
        "正常 gate 暂停不应发布 flow run 停止事件"
    );
    harness
        .runtime
        .cancel(&run, Some("测试取消".to_string()))
        .expect("cancel");
    assert_eq!(harness.terminal(&run).status, RunStatus::Cancelled);
    let Polled::Events(rows) = events.poll(subscription.id) else {
        panic!("缺少 flow_run_changed 事件");
    };
    let row = rows
        .iter()
        .find(|event| event.topic == SERVICE_FLOW_RUN_CHANGED)
        .expect("flow run event");
    assert_eq!(row.payload["run_id"], json!(run));
    assert_eq!(row.payload["flow"], json!("gate"));
    assert_eq!(row.payload["status"], json!("cancelled"));
    assert_eq!(row.payload["reason"], json!("测试取消"));
    assert_eq!(
        harness.runtime.view(&run).expect("view").status,
        RunStatus::Cancelled,
        "收到事件后应能按 run_id 查到权威终态"
    );

    // 没有任何订阅者时发布仍不应影响 run 推进。
    harness.runtime = harness
        .runtime
        .with_host_events(Arc::new(HostEventBus::new()));
    let run2 = harness.start(human_doc("gate"), json!({}));
    harness.paused(&run2);
    harness
        .runtime
        .cancel(&run2, Some("无订阅者".to_string()))
        .expect("cancel");
    assert_eq!(harness.terminal(&run2).status, RunStatus::Cancelled);
}

/// 扣住第一次管理调用不回答：worker 停在这条调用上，run 保持 `Running`，
/// 暂停请求因此一定落在第一次派发之后、第二次派发之前。
fn hold_first_call(harness: &mut Harness) -> crate::kernel::contract::ReplySink {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut calls = harness
            .runtime
            .pump(&mut harness.host, &harness.blocking, &harness.jobs);
        if let Some(call) = calls.pop() {
            return call.done;
        }
        assert!(Instant::now() < deadline, "第一次管理调用没有到达");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// 操作员暂停：第一次管理调用在飞时请求暂停，调用收尾后 run 在下一个派发
/// 边界停成 `paused(manual)`；continue 后跑完，不重跑已完成的节点。
#[test]
fn an_operator_pause_stops_before_the_second_node_and_continue_finishes() {
    let mut harness = Harness::new();
    let run = harness.start(two_task_doc("manual", "services@0"), svcd("services@0"));
    let reply = hold_first_call(&mut harness);
    assert_eq!(
        harness.runtime.view(&run).expect("view").status,
        RunStatus::Running
    );

    harness.runtime.pause(&run).expect("pause");
    // 放行已派发的调用：worker 收尾后在下一次派发前停下。
    (reply)(Ok(Reply::Value(json!({"ok": true}))));

    let paused = harness.serve(&run, |view| view.status == RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::Manual));
    // 暂停在派发边界：节点记「下一个没派发的节点」（#882）。
    assert_eq!(paused.pause_node.as_deref(), Some("second"));
    assert_eq!(paused.nodes["first"].state, NodeState::Succeeded);
    assert!(
        !paused.nodes.contains_key("second"),
        "暂停后不能再派发第二个节点"
    );

    // 只有 running 的 run 可暂停；已经暂停的 run 再暂停是 409。
    assert_eq!(
        harness.runtime.pause(&run).expect_err("already paused"),
        ControlError::NotRunning(run.clone())
    );

    harness.runtime.continue_run(&run).expect("continue");
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["first"].attempts, 1);
    assert_eq!(view.nodes["second"].attempts, 1);
    // 第二次管理调用也是第一次派发。
    assert_eq!(view.nodes["second"].state, NodeState::Succeeded);
}

#[test]
fn continue_refuses_a_run_paused_for_another_reason() {
    let mut harness = Harness::new();
    let run = harness.start(human_doc("gate"), json!({}));
    harness.paused(&run);
    // gate/wait 的暂停不能暂停、也不能 continue：各走自己的入口。
    assert_eq!(
        harness.runtime.pause(&run).expect_err("not running"),
        ControlError::NotRunning(run.clone())
    );
    assert_eq!(
        harness.runtime.continue_run(&run).expect_err("not manual"),
        ControlError::NotManualPaused(run.clone())
    );
    // wait_input 的暂停还要走它自己的入口：提交后正常结束。
    let wait_id = harness
        .runtime
        .view(&run)
        .expect("view")
        .wait_id
        .expect("wait_id");
    harness
        .runtime
        .submit(&run, &wait_id, json!({"ok": true}))
        .expect("submit");
    assert_eq!(harness.terminal(&run).status, RunStatus::Succeeded);
}

/// journal 上限暂停 → 视图带现场 → compact 后跑到成功（#800）。
#[test]
fn a_journal_limit_pause_shows_the_hit_and_compact_finishes_the_run() {
    let mut harness = Harness::with_journal(5, JournalOnExceed::Pause);
    let run = harness.start(two_value_doc("limit"), json!({}));
    let paused = harness.serve(&run, |view| {
        view.status == RunStatus::Paused && view.pause_reason == Some(PauseReason::JournalLimit)
    });
    // 边界在 run 级，没有暂停节点；a 已结算，b 还没派发。
    assert_eq!(paused.pause_node, None);
    let hit = paused.journal_limit.expect("上限现场");
    assert_eq!(hit.events, 5);
    assert_eq!(hit.cause, crate::flow::journal::LimitCause::Events);
    assert!(hit.bytes > 0);
    assert_eq!(paused.nodes["a"].state, NodeState::Succeeded);
    assert!(!paused.nodes.contains_key("b"));

    harness.runtime.compact(&run).expect("compact");
    let finished = harness.terminal(&run);
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.nodes["b"].state, NodeState::Succeeded);
    assert_eq!(finished.journal_limit, None);
}

/// `flow.runs.continue` 对 journal_limit 的 run 等价于 compact+continue。
#[test]
fn continue_on_a_journal_limit_run_compacts_first() {
    let mut harness = Harness::with_journal(5, JournalOnExceed::Pause);
    let run = harness.start(two_value_doc("continue-limit"), json!({}));
    harness.serve(&run, |view| {
        view.pause_reason == Some(PauseReason::JournalLimit)
    });
    harness.runtime.continue_run(&run).expect("continue");
    let finished = harness.terminal(&run);
    assert_eq!(finished.status, RunStatus::Succeeded);
    assert_eq!(finished.nodes["b"].state, NodeState::Succeeded);
}

/// 只有 paused(journal_limit) 能 compact：running / 其它暂停原因是 409，
/// 未知 run 是 404 的来源。
#[test]
fn compact_refuses_a_running_run_and_another_pause_reason() {
    let mut harness = Harness::new();
    let run = harness.start(
        two_task_doc("compact-running", "services@0"),
        svcd("services@0"),
    );
    let reply = hold_first_call(&mut harness);
    assert_eq!(
        harness.runtime.view(&run).expect("view").status,
        RunStatus::Running
    );
    assert_eq!(
        harness.runtime.compact(&run).expect_err("running"),
        ControlError::NotJournalLimit(run.clone())
    );
    (reply)(Ok(Reply::Value(json!({"ok": true}))));
    assert_eq!(harness.terminal(&run).status, RunStatus::Succeeded);

    // gate 暂停不是 journal_limit：compact 也是 409。
    let gate = harness.start(human_doc("gate"), json!({}));
    harness.paused(&gate);
    assert_eq!(
        harness.runtime.compact(&gate).expect_err("gate"),
        ControlError::NotJournalLimit(gate.clone())
    );
    assert_eq!(
        harness.runtime.compact("no-such-run").expect_err("unknown"),
        ControlError::UnknownRun("no-such-run".to_string())
    );
    let wait_id = harness
        .runtime
        .view(&gate)
        .expect("view")
        .wait_id
        .expect("wait_id");
    harness
        .runtime
        .submit(&gate, &wait_id, json!({"ok": true}))
        .expect("submit");
    assert_eq!(harness.terminal(&gate).status, RunStatus::Succeeded);
}

/// map 两项、每项 `big` → `echo`：`big` 输出大文本（blob），`echo` 从
/// `/nodes/big/out/text` 读回完整值再输出一份。第 1 项和第 2 项的内容相同，
/// run 输出是两段大文本的数组。
fn map_blob_doc(id: &str, text: &str) -> serde_json::Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{
                "id": "m",
                "kind": "region",
                "mode": "map",
                "over": [0, 1],
                "out": {"text": {"$from": "/nodes/echo/out/text"}},
                "body": {
                    "nodes": [
                        {"id": "big", "kind": "value", "out": {"text": text}},
                        {"id": "echo", "kind": "value",
                         "out": {"text": {"$from": "/nodes/big/out/text"}}}
                    ],
                    "edges": [{"from": "big", "to": "echo"}]
                }
            }],
            "edges": []
        }
    })
}

/// 迭代内 journal 上限暂停 → daemon 重启 → compact 继续（#816）。恢复后
/// 第 2 项的 `echo` 必须从 `big` 的 blob seed 读回完整值（#798），map 边界
/// 再按 `loop_items` 释放 item 输出。
#[test]
fn a_map_journal_limit_pause_survives_a_restart_and_seeds_from_blob() {
    let mut harness = Harness::with_journal(10, JournalOnExceed::Pause);
    let text = "r".repeat(16 * 1024);
    let run = harness.start(map_blob_doc("map-restart", &text), json!({}));
    let paused = harness.serve(&run, |view| {
        view.status == RunStatus::Paused && view.pause_reason == Some(PauseReason::JournalLimit)
    });
    // 第 10 条事件后暂停：第 1 项两个节点都已结算、第 2 项 big 已结算，
    // 仍在迭代内部（map 包装节点还在 started）；此时还没有 prune。
    assert_eq!(paused.nodes["m#1/big"].state, NodeState::Succeeded);
    assert_eq!(paused.nodes["m#2/big"].state, NodeState::Succeeded);
    assert_eq!(paused.nodes["m"].state, NodeState::Started);
    assert!(!paused.pruned);

    harness.runtime.shutdown();
    // 重启：新的运行时读同一个 journal 根，run 仍是 paused(journal_limit)。
    harness.runtime = FlowRuntime::new(&harness.config, harness.wake.clone(), Arc::new(Hub::new()));
    harness.runtime.recover();
    let recovered = harness.runtime.view(&run).expect("recovered");
    assert_eq!(recovered.status, RunStatus::Paused);
    assert_eq!(recovered.pause_reason, Some(PauseReason::JournalLimit));
    assert_eq!(recovered.nodes["m#2/big"].state, NodeState::Succeeded);

    // 上界很小，恢复后可能再次到顶：每次 compact 后等 journal 推进到下一次
    // 暂停或终态，再继续；`compact` 只是投递命令，不能拿旧视图当结果。
    let mut view = recovered;
    let mut last_seq = view.last_seq;
    for _ in 0..4 {
        harness.runtime.compact(&run).expect("compact");
        view = harness.serve(&run, |view| {
            view.status.is_terminal()
                || (view.status == RunStatus::Paused && view.last_seq > last_seq)
        });
        last_seq = view.last_seq;
        if view.status.is_terminal() {
            break;
        }
    }
    assert_eq!(view.status, RunStatus::Succeeded);

    // 完整值从 journal 重放读回：echo 用的是 blob seed 的完整大文本。
    let store = JournalStore::new(
        &harness.config.paths.flow_runs_dir(),
        JournalConfig::from_flow(&harness.config.flow),
    );
    let replayed = crate::flow::runlog::replay(&store, &run).expect("replay");
    let output = crate::flow::runlog::resolved_run_output(&store, &replayed).expect("run output");
    assert_eq!(
        output,
        json!([{"text": text.clone()}, {"text": text.clone()}]),
        "map 输出必须是完整大文本"
    );
    assert!(
        replayed.nodes["m#1/big"].pruned && replayed.nodes["m#2/big"].pruned,
        "map 边界释放了两项的输出"
    );
    assert!(
        replayed.nodes["m#1/echo"].pruned && replayed.nodes["m#2/echo"].pruned,
        "同 digest 的 echo 输出也按 item 释放"
    );
}

/// map（迭代内）之后接一个人工闸门：用来观察 auto-compact 之后的实时视图。
fn map_then_human_doc(id: &str) -> serde_json::Value {
    json!({
        "ir": "flow/2.0",
        "id": id,
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [
                {
                    "id": "m",
                    "kind": "region",
                    "mode": "map",
                    "over": [0],
                    "body": {
                        "nodes": [{"id": "v", "kind": "value", "out": {"ok": true}}],
                        "edges": []
                    }
                },
                {
                    "id": "ask",
                    "kind": "human",
                    "form": {"schema": {"type": "object", "properties": {}}}
                },
                {"id": "done", "kind": "value", "out": {"ok": true}}
            ],
            "edges": [{"from": "m", "to": "ask"}, {"from": "ask", "to": "done"}]
        }
    })
}

/// `on_exceed = compact` 在迭代内自动压 journal、不 pause；`journal.truncated`
/// 也要通知共享视图，否则切段后的 seq 缺口会让 daemon 视图停在旧值（#816）。
#[test]
fn auto_compact_inside_an_iteration_keeps_the_shared_view_in_sync() {
    let mut harness = Harness::with_settings(Settings {
        flow_journal_max_events: Some(5),
        flow_journal_on_exceed: Some(JournalOnExceed::Compact),
        ..Settings::default()
    });
    let run = harness.start(map_then_human_doc("auto-compact"), json!({}));
    let paused = harness.serve(&run, |view| view.status == RunStatus::Paused);
    // 暂停原因必须是 human 闸门：迭代内的自动 compact 不应把 run 停成
    // paused(journal_limit)。
    assert_eq!(paused.pause_reason, Some(PauseReason::WaitInput));
    assert_eq!(paused.nodes["m"].state, NodeState::Succeeded);

    // 实时视图必须跟着 compact 后的 journal 走（tap 收到 journal.truncated）。
    let store = JournalStore::new(
        &harness.config.paths.flow_runs_dir(),
        JournalConfig::from_flow(&harness.config.flow),
    );
    let replayed = crate::flow::runlog::replay(&store, &run).expect("replay");
    assert_eq!(
        paused.last_seq, replayed.last_seq,
        "共享视图的 seq 不能停在切段前"
    );
    assert!(paused.last_seq > 5, "自动 compact 之后仍有后续事件");

    let wait_id = paused.wait_id.clone().expect("wait_id");
    harness
        .runtime
        .submit(&run, &wait_id, json!({}))
        .expect("submit");
    assert_eq!(harness.terminal(&run).status, RunStatus::Succeeded);
}

/// `on_exceed = fail`：节点结算后直接落 failed，class = limit。
#[test]
fn on_exceed_fail_lands_a_limit_terminal() {
    let mut harness = Harness::with_journal(5, JournalOnExceed::Fail);
    let run = harness.start(two_value_doc("limit-fail"), json!({}));
    let finished = harness.terminal(&run);
    assert_eq!(finished.status, RunStatus::Failed);
    let error = finished.error.expect("error");
    assert_eq!(error.class, "limit");
    assert!(error.detail.contains("events=5"), "{error:?}");
    assert!(!finished.nodes.contains_key("b"));
}

#[test]
fn start_reads_the_definition_by_id_and_runs_it() {
    let mut harness = Harness::new();
    write_flow(&harness, &human_doc("gate"));
    let run = harness
        .runtime
        .start(
            &harness.host,
            StartRequest {
                flow: "gate".to_string(),
                version: Some("1.0.0".to_string()),
                input: None,
                params: None,
                bindings: json!({}),
                trigger: None,
            },
        )
        .expect("start");
    assert_eq!(harness.paused(&run).flow, "gate");
    harness.runtime.shutdown();
}

#[test]
fn an_unknown_flow_is_reported_before_a_run_is_written() {
    let mut harness = Harness::new();
    let error = harness
        .runtime
        .start(
            &harness.host,
            StartRequest {
                flow: "nope".to_string(),
                version: None,
                input: None,
                params: None,
                bindings: json!({}),
                trigger: None,
            },
        )
        .expect_err("没有这条 flow");
    assert!(
        matches!(&error, StartError::UnknownFlow(id) if id == "nope"),
        "{error:?}"
    );
    assert!(harness.runtime.runs(None, 50).is_empty());
}

#[test]
fn a_version_pin_mismatch_is_refused_before_a_run_is_written() {
    let mut harness = Harness::new();
    write_flow(&harness, &human_doc("gate"));
    let error = harness
        .runtime
        .start(
            &harness.host,
            StartRequest {
                flow: "gate".to_string(),
                version: Some("9.9.9".to_string()),
                input: None,
                params: None,
                bindings: json!({}),
                trigger: None,
            },
        )
        .expect_err("版本不符");
    assert!(matches!(error, StartError::Conflict(_)), "{error:?}");
    assert!(harness.runtime.runs(None, 50).is_empty());
}

#[test]
fn a_missing_binding_is_refused_before_a_run_is_written() {
    let mut harness = Harness::new();
    let error = harness
        .start_result(task_doc("hello", "services@0"), json!({}))
        .expect_err("缺少绑定");
    assert!(
        matches!(&error, StartError::Invalid(detail) if detail.contains("services@0")),
        "{error:?}"
    );
    // 拒绝发生在写 `run.queued` 之前：没有留下一条注定失败的 run。
    assert!(harness.runtime.runs(None, 50).is_empty());
    assert!(harness.answered.is_empty());
}

#[test]
fn an_unregistered_provider_is_refused_before_a_run_is_written() {
    let mut harness = Harness::new();
    let error = harness
        .start_result(
            task_doc("hello", "services@0"),
            json!({"services@0": {"provider": "missing"}}),
        )
        .expect_err("provider 未注册");
    assert!(
        matches!(&error, StartError::Invalid(detail) if detail.contains("missing")),
        "{error:?}"
    );
    assert!(harness.runtime.runs(None, 50).is_empty());
}

#[test]
fn a_deleted_run_disappears_from_the_roster() {
    let mut harness = Harness::new();
    let run = harness.start(task_doc("hello", "services@0"), svcd("services@0"));
    harness.terminal(&run);
    assert_eq!(harness.runtime.runs(None, 50).len(), 1);
    harness.runtime.delete(&run).expect("delete");
    assert!(harness.runtime.runs(None, 50).is_empty());
    assert!(harness.runtime.view(&run).is_none());
}

#[test]
fn recovery_reopens_a_paused_run_from_its_pinned_document() {
    let mut harness = Harness::new();
    let run = harness.start(human_doc("gate"), json!({}));
    let paused = harness.paused(&run);
    let wait_id = paused.wait_id.clone().expect("wait_id");
    harness.runtime.shutdown();
    // 重启：新的运行时读同一个 journal 根，文档从起跑快照读回。
    harness.runtime = FlowRuntime::new(&harness.config, harness.wake.clone(), Arc::new(Hub::new()));
    harness.runtime.recover();
    let recovered = harness.runtime.view(&run).expect("recovered");
    assert_eq!(recovered.status, RunStatus::Paused);
    assert_eq!(recovered.wait_id.as_deref(), Some(wait_id.as_str()));
    harness
        .runtime
        .submit(&run, &wait_id, json!({"ok": true}))
        .expect("submit after recovery");
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Succeeded);
}

/// `paused(manual)` 的暂停令牌只在进程内：重启后按 journal 重新武装，
/// run 不能自己继续；操作员 `continue` 后才恢复派发。
#[test]
fn a_manual_pause_survives_a_restart_and_still_continues() {
    let mut harness = Harness::new();
    let run = harness.start(two_task_doc("manual", "services@0"), svcd("services@0"));
    let reply = hold_first_call(&mut harness);
    harness.runtime.pause(&run).expect("pause");
    (reply)(Ok(Reply::Value(json!({"ok": true}))));
    let paused = harness.serve(&run, |view| view.status == RunStatus::Paused);
    assert_eq!(paused.pause_reason, Some(PauseReason::Manual));
    harness.runtime.shutdown();

    // 重启：新运行时重放 journal、重新起 worker。
    harness.runtime = FlowRuntime::new(&harness.config, harness.wake.clone(), Arc::new(Hub::new()));
    harness.runtime.recover();
    let until = Instant::now() + Duration::from_millis(200);
    while Instant::now() < until {
        let view = harness.runtime.view(&run).expect("view");
        assert_eq!(view.status, RunStatus::Paused, "重启后不能自动继续");
        assert_eq!(view.pause_reason, Some(PauseReason::Manual));
        std::thread::sleep(Duration::from_millis(10));
    }

    harness.runtime.continue_run(&run).expect("continue");
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.nodes["first"].attempts, 1);
}

fn wait_terminal(harness: &mut Harness, run: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let calls = harness
            .runtime
            .pump(&mut harness.host, &harness.blocking, &harness.jobs);
        for call in calls {
            (call.done)(Ok(Reply::Value(json!({"ok": true}))));
        }
        if harness
            .runtime
            .view(run)
            .is_none_or(|view| view.status.is_terminal())
        {
            return;
        }
        assert!(Instant::now() < deadline, "run {run} 没有走到终态");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_schedule_trigger_starts_a_run_once_per_fire() {
    let mut harness = Harness::new();
    write_flow(
        &harness,
        &triggered_doc("tick", json!([{"id": "v", "kind": "value", "out": {}}])),
    );
    let t0 = 1_700_000_000_000u64;
    harness.runtime.tick_at(&harness.host, t0);
    assert!(
        harness.runtime.runs(None, 50).is_empty(),
        "刚武装（下一次在 +1s）时不该开火"
    );
    harness.runtime.tick_at(&harness.host, t0 + 1_000);
    let runs = harness.runtime.runs(None, 50);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].flow, "tick");
    // 同一时刻再 tick 一次：已经重新武装到下一秒，不重复开火。
    harness.runtime.tick_at(&harness.host, t0 + 1_000);
    assert_eq!(harness.runtime.runs(None, 50).len(), 1);
    harness.runtime.shutdown();
}

#[test]
fn an_interval_trigger_keeps_its_period_across_rescans() {
    let mut harness = Harness::new();
    write_flow(&harness, &interval_doc("poll"));
    let t0 = 1_700_000_000_000u64;
    harness.runtime.tick_at(&harness.host, t0);
    assert!(harness.runtime.runs(None, 50).is_empty());
    // 30 秒后的重扫不能把「t0 + 2s」推后：那一拍已经到点，应开一条 run，
    // 然后按触发时刻重新武装。
    harness.runtime.tick_at(&harness.host, t0 + 30_000);
    assert_eq!(harness.runtime.runs(None, 50).len(), 1);
    harness.runtime.tick_at(&harness.host, t0 + 30_000);
    assert_eq!(harness.runtime.runs(None, 50).len(), 1);
    harness.runtime.tick_at(&harness.host, t0 + 32_000);
    assert_eq!(harness.runtime.runs(None, 50).len(), 2);
    harness.runtime.shutdown();
}

#[test]
fn a_trigger_run_carries_the_auto_binding() {
    let mut harness = Harness::new();
    harness
        .host
        .registry
        .insert(provider("echoer", "echo", "1.0.0"))
        .expect("insert provider");
    write_flow(
        &harness,
        &triggered_doc(
            "solo",
            json!([{"id": "call", "kind": "task", "uses": "echo@1"}]),
        ),
    );
    let t0 = SystemClock.now_ms();
    harness.runtime.tick_at(&harness.host, t0);
    harness.runtime.tick_at(&harness.host, t0 + 1_000);
    let runs = harness.runtime.runs(None, 50);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(
        runs[0].requested_bindings,
        Some(json!({"echo@1": {"provider": "echoer"}}))
    );
    let run = runs[0].run_id.clone();
    wait_terminal(&mut harness, &run);
    harness.runtime.shutdown();
}

#[test]
fn a_trigger_is_skipped_without_panicking_when_flow_max_runs_is_reached() {
    let mut harness = Harness::new();
    // 上限收成 1：先占一条停在 human 节点的 run，触发到点时只记 warn。
    harness.runtime.max_runs = 1;
    let parked = harness.start(human_doc("gate"), json!({}));
    harness.paused(&parked);
    write_flow(&harness, &interval_doc("poll"));
    harness.runtime.flows_changed();
    let t0 = 1_700_000_000_000u64;
    harness.runtime.tick_at(&harness.host, t0);
    // poll 在 t0 + 2s 到点；并发已满，本次触发被跳过，不新增 run、不 panic。
    harness.runtime.tick_at(&harness.host, t0 + 2_000);
    let runs = harness.runtime.runs(None, 50);
    assert_eq!(runs.len(), 1, "{runs:?}");
    assert_eq!(runs[0].run_id, parked);
    harness.runtime.shutdown();
}

#[test]
fn a_trigger_binds_the_only_provider_that_declares_the_capability() {
    let doc = validate::parse(task_doc("solo", "echo@1")).expect("doc");
    let mut registry = Registry::new();
    registry
        .insert(provider("echoer", "echo", "1.0.0"))
        .expect("insert");
    let bindings = bindings_for_trigger(&registry, &doc).expect("唯一 provider");
    assert_eq!(bindings.0["echo@1"].provider, "echoer");
}

#[test]
fn a_trigger_refuses_an_ambiguous_capability() {
    let doc = validate::parse(task_doc("solo", "echo@1")).expect("doc");
    let mut registry = Registry::new();
    registry
        .insert(provider("one", "echo", "1.0.0"))
        .expect("insert one");
    registry
        .insert(provider("two", "echo", "1.0.0"))
        .expect("insert two");
    let error = bindings_for_trigger(&registry, &doc).expect_err("两个 provider");
    assert!(error.contains("one") && error.contains("two"), "{error}");
}

#[test]
fn a_trigger_refuses_a_capability_without_a_major_match() {
    let doc = validate::parse(task_doc("solo", "echo@1")).expect("doc");
    let mut registry = Registry::new();
    registry
        .insert(provider("legacy", "echo", "2.0.0"))
        .expect("insert");
    let error = bindings_for_trigger(&registry, &doc).expect_err("主版本不符");
    assert!(error.contains("echo@1"), "{error}");
}

#[test]
fn a_trigger_can_bind_the_host_management_tools() {
    // 管理工具是宿主自己的能力，不在 registry 里；触发起 run 时也要能绑到
    // `svcd`，否则只能用插件能力的 flow 才能被触发。
    let doc = validate::parse(task_doc("hello", "services@0")).expect("doc");
    let bindings = bindings_for_trigger(&Registry::new(), &doc).expect("svcd 候选");
    assert_eq!(bindings.0["services@0"].provider, "svcd");
}

/// 编排日志必须落在 `<logs>/flows.log`，行是 ADR-0022 的
/// `<stamp> <LEVEL> flows <message>`：tail 的 level 过滤直接读这一列。
#[test]
fn flows_log_records_the_run_start_with_the_shared_line_format() {
    let mut harness = Harness::new();
    let run = harness.start(task_doc("hello", "services@0"), svcd("services@0"));
    harness.terminal(&run);
    let text =
        crate::platform::log::tail_log(&harness.config.paths.logs_dir, Some("flows"), 50, None)
            .expect("tail flows.log");
    assert!(
        text.contains(&format!(
            " INFO  flows flow hello@1.0.0 起 run {run}（trigger: manual）"
        )),
        "{text}"
    );
    harness.runtime.shutdown();
}

/// 清空编排日志后写端仍然可用：行落进新文件，而不是一个已删除的 inode。
#[test]
fn clear_logs_truncates_flows_log_and_keeps_writing() {
    let mut harness = Harness::new();
    let run = harness.start(task_doc("hello", "services@0"), svcd("services@0"));
    harness.terminal(&run);
    assert!(harness.runtime.clear_logs().expect("clear") >= 1);
    let empty =
        crate::platform::log::tail_log(&harness.config.paths.logs_dir, Some("flows"), 10, None)
            .expect("tail");
    assert_eq!(empty, "");

    let run = harness.start(human_doc("gate"), json!({}));
    harness.paused(&run);
    let text =
        crate::platform::log::tail_log(&harness.config.paths.logs_dir, Some("flows"), 10, None)
            .expect("tail");
    assert!(text.contains(&format!("起 run {run}")), "{text}");
    harness.runtime.shutdown();
}

/// `armed = false` 的 flow 不进调度：重扫跳过它，已武装的触发随整体替换被
/// 移除；手动起 run 不受开关影响，重新启用后下一拍恢复开火。
#[test]
fn a_disarmed_flow_keeps_its_triggers_out_of_the_schedule() {
    let mut harness = Harness::new();
    write_flow(
        &harness,
        &triggered_doc("tick", json!([{"id": "v", "kind": "value", "out": {}}])),
    );
    crate::flow::config::set_armed(&harness.config.paths.flows_dir, "tick", false).expect("disarm");
    let t0 = 1_700_000_000_000u64;
    harness.runtime.tick_at(&harness.host, t0);
    harness.runtime.tick_at(&harness.host, t0 + 1_000);
    assert!(
        harness.runtime.runs(None, 50).is_empty(),
        "停用的 flow 不能开火"
    );

    // 手动 `POST /runs` 走 `start`/`start_doc`，不读开关。
    let manual = harness.start(
        triggered_doc("tick", json!([{"id": "v", "kind": "value", "out": {}}])),
        json!({}),
    );
    wait_terminal(&mut harness, &manual);
    assert_eq!(harness.runtime.runs(None, 50).len(), 1);

    crate::flow::config::set_armed(&harness.config.paths.flows_dir, "tick", true).expect("arm");
    harness.runtime.flows_changed();
    harness.runtime.tick_at(&harness.host, t0 + 1_001);
    harness.runtime.tick_at(&harness.host, t0 + 2_001);
    assert_eq!(
        harness.runtime.runs(None, 50).len(),
        2,
        "重新启用后下一拍恢复开火"
    );
    harness.runtime.shutdown();
}

/// #632：tool-only 包没有槽，flow step 通过一次性的 capability hook 调用它。
/// v1 引擎的同名测试随引擎删除，这条检查 v4 宿主桥的 `Outcome::ToolHook`
/// 分支仍然走得通。
#[test]
fn a_step_calls_a_tool_only_provider_through_its_hook() {
    use crate::kernel::registry::{Hook, Modes};

    let mut harness = Harness::new();
    let root = harness._dir.path().join("tool");
    std::fs::create_dir_all(&root).expect("hook tree");
    #[cfg(unix)]
    let (path, interpreter) = {
        let path = root.join("echo.sh");
        std::fs::write(&path, "#!/bin/sh\ncat\n").expect("hook script");
        (
            path,
            Some(crate::kernel::registry::Interpreter {
                path: "/bin/sh".into(),
                args: Vec::new(),
            }),
        )
    };
    #[cfg(not(unix))]
    let (path, interpreter) = {
        let path = root.join("echo.cmd");
        std::fs::write(&path, "@echo off\r\nset /p line=\r\necho %line%\r\n").expect("hook script");
        (path, None)
    };
    let hook = Hook {
        path: path.to_string_lossy().to_string(),
        args: Vec::new(),
        env: std::collections::BTreeMap::new(),
        timeout_ms: 5_000,
        interpreter,
    };
    let mut service = provider("tool", "echo", "1.0.0");
    service.kind = crate::kernel::registry::Kind::Plugin;
    let mut exec = crate::kernel::fixtures::test_exec();
    exec.modes = Modes {
        service: false,
        tool: true,
        concurrent: true,
    };
    service.exec = Some(exec);
    service.capability_hooks.insert("echo".into(), hook);
    service.install_dir = Some(root.to_string_lossy().to_string());
    harness
        .host
        .registry
        .insert(service)
        .expect("tool provider");

    let run = harness.start(
        task_doc("echo-run", "echo@1"),
        json!({"echo@1": {"provider": "tool"}}),
    );
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Succeeded, "{view:?}");
    let node = view.nodes.get("call").expect("call node");
    assert_eq!(node.state, NodeState::Succeeded, "{node:?}");
    assert_eq!(node.output, Some(json!({})), "{node:?}");
}

#[test]
fn a_webxui_flow_install_denial_is_audited() {
    let mut harness = Harness::with_settings(Settings {
        allow_insecure_install: true,
        ..Settings::default()
    });
    let flow = "webxui.install_flow";
    crate::daemon::permissions::set_flow_owner(&harness.config.paths, flow, "webxui")
        .expect("flow owner");
    let run = harness.start(task_doc(flow, "install@1"), svcd("install@1"));
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Failed, "{view:?}");
    let entries = crate::daemon::permissions::audit_entries(&harness.config.paths);
    assert!(entries.iter().any(|entry| {
        entry["tool"] == "svcd.install"
            && entry["allowed"] == json!(false)
            && entry["reason"] == "flow_install_denied"
            && entry["principal"] == "plugin:webxui"
            && entry["flow"] == flow
            && entry["run"] == run
    }), "flow install denial must be audited: {entries:?}");
}
