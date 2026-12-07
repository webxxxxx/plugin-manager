#![cfg(test)]
//! 复合目标走真实 launcher、叶子走 Fake 的测试载体（#589 / #593 审计补测）。
//!
//! `Fake` 只回答叶子能力，没法真正派发子流；这里把 `child.run` 这类复合
//! 目标交给引擎自己的 `CompositeLauncher`，于是子 run / 孙 run 都是真实 run。

use super::*;
use std::collections::BTreeMap;

use crate::kernel::contract::{Capability, CapabilityName, Contract, ImplRef, Invocation};
use crate::kernel::registry::{Carrier, COMPOSITE_TAG};
use crate::orchestrate::ops::calls::{CallError, StepCalls, TargetFacts};

pub(super) struct HybridCalls {
    handle: crate::orchestrate::ops::engine::EngineHandle,
    pub(super) fake: Fake,
    composites: BTreeMap<String, (Contract, Value)>,
}

impl HybridCalls {
    pub(super) fn new(handle: crate::orchestrate::ops::engine::EngineHandle, fake: Fake) -> Self {
        HybridCalls {
            handle,
            fake,
            composites: BTreeMap::new(),
        }
    }

    /// 注册一条复合服务；`flow` 是定义里的 `flow` 对象。
    pub(super) fn composite(&mut self, id: &str, flow: Value) {
        let limits = crate::platform::limits::test_default();
        let parsed = crate::orchestrate::parse(&flow, &limits).expect("valid composite flow");
        let name = parsed
            .capability
            .as_ref()
            .map(|entry| entry.name.clone())
            .expect("a composite needs an entry capability");
        let contract = crate::kernel::registry::contract_for(
            id,
            "1.0.0",
            vec![Capability {
                name: CapabilityName::new(name),
                stream: false,
                desc: "d".into(),
                input_schema: None,
                output_schema: None,
                effect: Effect::Read,
                idempotent: true,
            }],
            Carrier::Launcher,
            &limits,
        );
        self.composites.insert(id.to_string(), (contract, flow));
    }
}

impl StepCalls for HybridCalls {
    fn target(&self, service: &str, capability: &str) -> Option<TargetFacts> {
        if let Some((contract, _)) = self.composites.get(service) {
            let capability = contract.capability(&CapabilityName::new(capability))?;
            return Some(TargetFacts {
                effect: capability.effect,
                idempotent: capability.idempotent,
                default_timeout: contract.limits.default_timeout,
            });
        }
        self.fake.target(service, capability)
    }

    fn binding(&self, service: &str) -> Option<Value> {
        match self.composites.get(service) {
            Some((_, flow)) => Some(flow.clone()),
            None => self.fake.binding(service),
        }
    }

    fn is_composite(&self, service: &str) -> bool {
        self.composites.contains_key(service)
    }

    fn version(&self, service: &str) -> Option<String> {
        if self.composites.contains_key(service) {
            Some("1.0.0".into())
        } else {
            self.fake.version(service)
        }
    }

    fn invoke(
        &mut self,
        flow: &str,
        service: &str,
        capability: &str,
        arguments: Value,
        timeout: std::time::Duration,
        events: Option<crate::kernel::contract::EventSink>,
        parent: Option<crate::kernel::contract::ParentRef>,
        _idempotency: Option<&str>,
        done: ReplySink,
    ) -> Result<CancelToken, CallError> {
        if let Some((contract, binding)) = self.composites.get(service) {
            let launcher = self.handle.launcher();
            let mut wire = launcher
                .launch(
                    contract,
                    &ImplRef {
                        tag: COMPOSITE_TAG.into(),
                        binding: binding.clone(),
                    },
                )
                .map_err(CallError::Failure)?;
            let mut invocation = Invocation::new(capability, arguments, timeout);
            if let Some(parent) = parent {
                invocation = invocation.with_parent(parent);
            }
            let token = invocation.cancel.clone();
            wire.call(invocation, events, done)
                .map_err(CallError::Rejected)?;
            return Ok(token);
        }
        self.fake.invoke(
            flow, service, capability, arguments, timeout, events, parent, None, done,
        )
    }
}

#[test]
fn a_retried_subflow_step_creates_a_child_run_per_attempt() {
    let mut harness = Harness::new(settings());
    let mut calls = HybridCalls::new(
        harness.engine.handle(),
        Fake::default().with_target("a.get", Effect::Read, true),
    );
    calls.fake.binding = Some(json!({}));
    calls.composite(
        "child",
        json!({
            "steps": [{"id": "run", "target": "a.get",
                       "retry": {"attempts": 1}}],
            "capability": {"name": "run", "desc": "d", "output": "run",
                           "effect": "read", "idempotent": true}
        }),
    );
    let parent_flow = crate::orchestrate::parse(
        &json!({"steps": [{"id": "call", "target": "child.run",
                            "retry": {"attempts": 2, "backoff_ms": 0}}]}),
        &crate::platform::limits::test_default(),
    )
    .expect("parent flow");
    let parent = harness
        .engine
        .submit(
            "parent".into(),
            parent_flow,
            json!({}),
            json!({}),
            crate::orchestrate::model::run::Trigger::Manual {
                source: "test".into(),
            },
            None,
            &harness.clock,
        )
        .expect("submit parent");
    // 第一次叶子调用失败（Busy 可重试），第二次成功。
    calls.fake.fail_next = Some(Failure::new(
        crate::kernel::failure::Class::Busy,
        crate::kernel::failure::Retry::After(Duration::from_millis(0)),
        "busy",
    ));
    for _ in 0..40 {
        harness.advance(1);
        harness.engine.tick(harness.now, &harness.clock, &mut calls);
        if !calls.fake.calls.is_empty() {
            calls.fake.complete(json!({"v": 1}));
        }
        if harness
            .engine
            .get(&parent)
            .is_some_and(|record| record.state.is_finished())
        {
            break;
        }
    }
    let record = harness.engine.get(&parent).expect("parent record");
    assert_eq!(record.state, RunState::Succeeded, "{record:?}");
    let runs = harness.engine.list();
    let children: Vec<_> = runs
        .iter()
        .filter(|run| run.parent_run.as_deref() == Some(parent.as_str()))
        .collect();
    assert_eq!(
        children.len(),
        2,
        "one child run per parent attempt: {runs:?}"
    );
    assert!(children.iter().any(|run| run.state == RunState::Failed));
    assert!(children.iter().any(|run| run.state == RunState::Succeeded));
    for child in children {
        assert_eq!(child.parent_step.as_deref(), Some("call"));
    }
}

#[test]
fn cancelling_the_parent_cancels_child_and_grandchild() {
    let mut harness = Harness::new(settings());
    let mut calls = HybridCalls::new(
        harness.engine.handle(),
        Fake::default().with_target("a.get", Effect::Read, true),
    );
    calls.fake.binding = Some(json!({}));
    calls.composite(
        "grand",
        json!({
            "steps": [{"id": "wait", "target": "a.get", "gate": true}],
            "capability": {"name": "run", "desc": "d", "output": "wait",
                           "effect": "read", "idempotent": true}
        }),
    );
    calls.composite(
        "child",
        json!({
            "steps": [{"id": "down", "target": "grand.run"}],
            "capability": {"name": "run", "desc": "d", "output": "down",
                           "effect": "read", "idempotent": true}
        }),
    );
    let parent_flow = crate::orchestrate::parse(
        &json!({"steps": [{"id": "call", "target": "child.run"}]}),
        &crate::platform::limits::test_default(),
    )
    .expect("parent flow");
    let parent = harness
        .engine
        .submit(
            "parent".into(),
            parent_flow,
            json!({}),
            json!({}),
            crate::orchestrate::model::run::Trigger::Manual {
                source: "test".into(),
            },
            None,
            &harness.clock,
        )
        .expect("submit parent");

    let mut paused_grand = None;
    let mut seen = Vec::new();
    for _ in 0..40 {
        harness.advance(1);
        harness.engine.tick(harness.now, &harness.clock, &mut calls);
        let runs = harness.engine.list();
        seen.push(
            runs.iter()
                .map(|r| (r.flow.clone(), r.state))
                .collect::<Vec<_>>(),
        );
        if let Some(run) = runs
            .into_iter()
            .find(|run| run.flow == "grand" && run.state == RunState::Paused)
        {
            if run.state == RunState::Paused {
                paused_grand = Some(run.id);
                break;
            }
        }
    }
    let _ = seen;
    let grand = paused_grand.expect("the grandchild reaches its gate");
    let child = harness
        .engine
        .list()
        .into_iter()
        .find(|run| {
            run.parent_run.as_deref() == Some(parent.as_str())
                && run.parent_step.as_deref() == Some("call")
        })
        .expect("child record");
    assert_eq!(child.state, RunState::Running);

    // 孙 run 停在闸门上时，整条父链的 step 超时都要冻结：等 35s 也不能超时。
    for _ in 0..35 {
        harness.advance(1);
        harness.engine.tick(harness.now, &harness.clock, &mut calls);
    }
    assert_eq!(
        harness.engine.get(&parent).expect("parent").state,
        RunState::Running,
        "the parent chain waits for the grandchild's gate"
    );
    assert_eq!(
        harness.engine.get(&grand).expect("grand").state,
        RunState::Paused
    );

    assert!(harness.engine.cancel(&parent, &harness.clock));
    for _ in 0..20 {
        harness.advance(1);
        harness.engine.tick(harness.now, &harness.clock, &mut calls);
    }
    let runs = harness.engine.list();
    let state = |id: &str| {
        runs.iter()
            .find(|run| run.id == id)
            .map(|run| run.state)
            .expect("run record")
    };
    assert_eq!(state(&parent), RunState::Cancelled);
    assert_eq!(state(&child.id), RunState::Cancelled);
    assert_eq!(state(&grand), RunState::Cancelled);
}
