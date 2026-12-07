//! Engine tests with a scripted `StepCalls`: no daemon, no real service.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{json, Value};

use super::*;
use crate::kernel::contract::{CancelToken, Effect, Reply, ReplySink};
use crate::kernel::failure::Rejection;
use crate::orchestrate::model::run::{
    NotificationKind, NotificationState, RunState, SkipReason, StepState, Trigger,
};
use crate::orchestrate::ops::calls::{CallError, TargetFacts};
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::platform::settings::Settings;
use crate::platform::test_support::TempDir;

struct Call {
    flow: String,
    capability: String,
    arguments: Value,
    idempotency: Option<String>,
    events: Option<crate::kernel::contract::EventSink>,
    done: ReplySink,
    token: CancelToken,
}

#[derive(Default)]
struct Fake {
    calls: Vec<Call>,
    last_parent: Option<crate::kernel::contract::ParentRef>,
    version: Option<String>,
    effects: BTreeMap<String, TargetFacts>,
    binding: Option<Value>,
    fail_next: Option<Failure>,
    reject_next: Option<Rejection>,
}

impl Fake {
    fn with_target(mut self, target: &str, effect: Effect, idempotent: bool) -> Fake {
        self.effects.insert(
            target.to_string(),
            TargetFacts {
                effect,
                idempotent,
                default_timeout: Duration::from_secs(30),
            },
        );
        self
    }

    fn complete(&mut self, value: Value) {
        self.complete_at(0, value);
    }

    fn complete_at(&mut self, slot: usize, value: Value) {
        let call = self.calls.remove(slot);
        (call.done)(Ok(Reply::Value(value)));
    }

    fn fail(&mut self, failure: Failure) {
        self.fail_at(0, failure);
    }

    fn fail_at(&mut self, slot: usize, failure: Failure) {
        let call = self.calls.remove(slot);
        (call.done)(Err(failure));
    }
}

impl StepCalls for Fake {
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts> {
        self.effects
            .get(&format!("{service}.{capability}"))
            .copied()
    }

    fn binding(&self, _service: &str) -> Option<Value> {
        self.binding.clone()
    }

    fn version(&self, _service: &str) -> Option<String> {
        self.version.clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn invoke(
        &mut self,
        flow: &str,
        service: &str,
        capability: &str,
        arguments: Value,
        _timeout: Duration,
        events: Option<crate::kernel::contract::EventSink>,
        parent: Option<crate::kernel::contract::ParentRef>,
        idempotency: Option<&str>,
        done: ReplySink,
    ) -> Result<CancelToken, CallError> {
        self.last_parent = parent;
        if let Some(rejection) = self.reject_next.take() {
            return Err(CallError::Rejected(rejection));
        }
        if let Some(failure) = self.fail_next.take() {
            return Err(CallError::Failure(failure));
        }
        let _ = service;
        let token = CancelToken::default();
        self.calls.push(Call {
            flow: flow.to_string(),
            capability: capability.to_string(),
            arguments,
            idempotency: idempotency.map(str::to_string),
            events,
            done,
            token: token.clone(),
        });
        Ok(token)
    }
}

/// 恢复时能重新解析的 flow 定义（模拟 supervisor 注册表）。
struct Flows {
    plans: BTreeMap<String, Value>,
}

impl Flows {
    fn new() -> Flows {
        Flows {
            plans: BTreeMap::new(),
        }
    }

    fn add(&mut self, service: &str, flow: &Value) {
        self.plans.insert(service.to_string(), flow.clone());
    }
}

impl FlowSource for Flows {
    fn plan(&self, service: &str) -> Option<(crate::orchestrate::model::Flow, Value)> {
        let flow = self.plans.get(service)?;
        let parsed =
            crate::orchestrate::parse(flow, &crate::platform::limits::test_default()).ok()?;
        Some((parsed, flow.clone()))
    }
}

/// 往 run 的 journal 段尾追加一条事件（模拟「进程在写事件前后的某一刻死掉」）。
/// 走生产的 blob 写入路径（#693 测试用）。
fn put_test_blob(harness: &Harness, value: &Value) -> String {
    harness.engine.put_blob_for_test(value).expect("test blob")
}

fn append_journal(harness: &Harness, run: &str, mut event: Value) {
    use std::io::Write as _;
    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    let mut path = None;
    let mut last_seq = 0u64;
    for entry in std::fs::read_dir(&dir).expect("journal dir").flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(&format!("{run}.journal.")) || !name.ends_with(".jsonl") {
            continue;
        }
        let text = std::fs::read_to_string(entry.path()).expect("journal");
        for line in text.lines() {
            if let Ok(event) = serde_json::from_str::<Value>(line) {
                last_seq = last_seq.max(event["seq"].as_u64().unwrap_or(0));
            }
        }
        path = Some(entry.path());
    }
    event["v"] = json!(1);
    event["seq"] = json!(last_seq + 1);
    event["at"] = json!("2026-12-07T00:00:00.000Z");
    event["run"] = json!(run);
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(path.expect("journal segment"))
        .expect("append");
    writeln!(file, "{event}").expect("write event");
}

struct Harness {
    engine: Engine,
    clock: crate::platform::clock::Clock,
    fake: Fake,
    now: Now,
    reply: Arc<Mutex<Option<Result<Reply, Failure>>>>,
    settings: Settings,
    last_binding: Option<Value>,
    boot: u64,
    _dir: TempDir,
}

impl Harness {
    fn new(settings: Settings) -> Harness {
        let _dir = TempDir::new();
        let config = Config::with_paths(settings.clone(), None, Paths::under(&_dir.0));
        let boot = 1_700_000_000_000u64;
        let engine = Engine::new(&config, boot);
        let now = Now::at(0, boot / 1000);
        Harness {
            engine,
            clock: crate::platform::clock::Clock::fixed(boot),
            fake: Fake::default(),
            now,
            reply: Arc::new(Mutex::new(None)),
            settings,
            last_binding: None,
            boot,
            _dir,
        }
    }

    /// 模拟 daemon 重启：丢掉进程内状态，同一个 data 目录起一个新引擎、同一个
    /// 时钟，只按 journal 恢复（等价于 kill -9 后重新起来，但没有真的换进程）。
    fn restart(&mut self, flows: &dyn super::super::engine::FlowSource) {
        self.boot += 1;
        let config = Config::with_paths(self.settings.clone(), None, Paths::under(&self._dir.0));
        let mut engine = Engine::new(&config, self.boot);
        engine.restore(&self.clock, flows);
        self.engine = engine;
        self.fake = Fake::default();
        self.reply = Arc::new(Mutex::new(None));
    }

    fn submit(&mut self, service: &str, flow: Value, binding: Value, input: Value) -> String {
        let parsed = crate::orchestrate::parse(&flow, &crate::platform::limits::test_default())
            .expect("valid flow");
        let slot = self.reply.clone();
        let done: ReplySink = Box::new(move |outcome| {
            *slot.lock().expect("reply slot") = Some(outcome);
        });
        self.fake.binding = Some(binding.clone());
        self.last_binding = Some(binding.clone());
        self.engine
            .submit(
                service.to_string(),
                parsed,
                binding,
                input,
                Trigger::Manual {
                    source: "test".into(),
                },
                Some(done),
                &self.clock,
            )
            .expect("admitted")
    }

    fn tick(&mut self) {
        // 恢复后的冒烟：新进程里 step calls 的 binding 还是同一条 flow 定义，
        // 否则 admission 会把 queued run 当成「定义变了」取消掉。
        if self.fake.binding.is_none() {
            self.fake.binding = self.last_binding.clone();
        }
        self.engine.tick(self.now, &self.clock, &mut self.fake);
    }

    fn reply(&self) -> Result<Reply, Failure> {
        self.reply
            .lock()
            .expect("reply")
            .take()
            .expect("run produced a reply")
    }
}

fn step(id: &str, target: &str) -> Value {
    json!({"id": id, "target": target})
}

/// 入口能力声明：测试里只需要 name/desc/output/effect/idempotent 五项。
fn entrance(output: &str) -> Value {
    json!({"name": "run", "desc": "d", "output": output,
           "effect": "read", "idempotent": true})
}

fn journal_text(harness: &Harness, run: &str) -> String {
    let dir = Paths::under(&harness._dir.0).data_dir.join("flow-runs");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return String::new();
    };
    let mut text = String::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with(&format!("{run}.journal.")) || !name.ends_with(".jsonl") {
            continue;
        }
        text.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
    }
    text
}

fn settings() -> Settings {
    Settings::default()
}

impl Harness {
    fn arm(&mut self, id: &str, flow: Value) {
        let parsed = crate::orchestrate::parse(&flow, &crate::platform::limits::test_default())
            .expect("valid flow");
        self.fake.binding = Some(flow.clone());
        self.engine.arm(id, parsed, flow, self.now, &self.clock);
    }

    fn advance(&mut self, secs: u64) {
        self.now = Now::at(self.now.mono_ms + secs * 1000, self.now.epoch_secs + secs);
    }

    fn flow_log(&self) -> String {
        std::fs::read_to_string(self._dir.0.join("logs").join("flows.log")).unwrap_or_default()
    }
}

mod authority;
mod children;
mod children_recovery;
mod eval_budget;
mod events;
mod execution;
mod gates;
mod hybrid;
mod journal;
mod loops;
mod per_item;
mod repeat;
mod replay;
mod resume;
mod retention;
mod retry;
mod triggers;
mod value_nodes;
mod wire;

fn repeat_until() -> Value {
    json!({"max": 5, "until": {"$eq": [{"$from": "/reply/done"}, true]}})
}
