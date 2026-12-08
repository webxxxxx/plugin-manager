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
use crate::flow::compile;
use crate::flow::validate;
use crate::kernel::contract::Reply;
use crate::kernel::registry::Registry;
use crate::platform::paths::Paths;
use crate::platform::settings::Settings;
use crate::platform::test_support::TempDir;
use crate::wire::contract::rawhub::RawHub;

struct Harness {
    _dir: TempDir,
    config: Arc<Config>,
    wake: Arc<Wake>,
    runtime: FlowRuntime,
    host: Supervisor,
    blocking: BoundedPool<HostTask>,
    answered: Vec<String>,
}

impl Harness {
    fn new() -> Harness {
        let dir = TempDir::with_prefix("flow-runtime");
        let config = Arc::new(Config::with_paths(
            Settings::default(),
            None,
            Paths::under(dir.path()),
        ));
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
        Harness {
            _dir: dir,
            config,
            wake,
            runtime,
            host,
            blocking,
            answered: Vec::new(),
        }
    }

    fn start(&mut self, doc: serde_json::Value, bindings: serde_json::Value) -> String {
        let doc = validate::parse(doc).expect("doc");
        let plan = compile::compile(&doc).expect("plan");
        self.runtime
            .start(
                doc,
                plan,
                Catalog::new(),
                StartRequest {
                    input: None,
                    params: None,
                    bindings,
                    trigger: None,
                },
            )
            .expect("start")
    }

    /// 推进到 `until` 成立：每轮回答一次宿主请求（管理工具调用）。
    fn serve(&mut self, run: &str, until: impl Fn(&RunView) -> bool) -> RunView {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let calls = self.runtime.pump(&mut self.host, &self.blocking);
            for call in calls {
                self.answered.push(call.method.to_string());
                (call.done)(Ok(Reply::Value(json!({"ok": true}))));
            }
            self.runtime.tick();
            if let Some(view) = self.runtime.view(run) {
                if until(&view) {
                    return view;
                }
            }
            assert!(
                Instant::now() < deadline,
                "等不到期望状态；当前 {:?}",
                self.runtime.view(run).map(|view| view.status)
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn paused(&mut self, run: &str) -> RunView {
        self.serve(run, |view| view.status == RunStatus::Paused)
    }

    fn terminal(&mut self, run: &str) -> RunView {
        self.serve(run, |view| view.status.is_terminal())
    }
}

fn task_doc(id: &str, uses: &str) -> serde_json::Value {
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

fn human_doc(id: &str) -> serde_json::Value {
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

fn svcd(uses: &str) -> serde_json::Value {
    json!({ uses: {"provider": "svcd"} })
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
fn a_missing_binding_fails_the_run_before_any_call() {
    let mut harness = Harness::new();
    let run = harness.start(task_doc("hello", "services@0"), json!({}));
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Failed);
    assert_eq!(
        view.error.expect("run.failed").class,
        crate::flow::binding::CLASS_MISSING
    );
    assert!(harness.answered.is_empty());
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
