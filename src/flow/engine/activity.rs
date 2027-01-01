//! durable activity 节点在根 run 平铺图中的执行与结算（ADR-0083 §1、§4）。
//!
//! 第一次到达时写 `node.started`、`workunit.opened` 与 `run.parked`，图线程退出；
//! Worker 完成后由 daemon 重新驱动同一条 run，这里按 WorkView 的终态结算节点
//! 输出并继续走成功/失败边。旧 `paused` / `wait_id` 语义不参与。

use std::collections::BTreeMap;

use serde_json::Value;

use super::{
    eval, CapabilityRouter, Engine, EngineError, Frame, NodeError, NodeOutput, NodePlan, Prepared,
};
use crate::flow::binding::ResolvedBinding;
use crate::flow::doc::ActivityNode;
use crate::flow::event::{EventKind, RunParked, WorkUnitOpened};
use crate::flow::run::{NodeState, RunError, RunStatus};
use crate::flow::work::{
    activity_attempt_id, activity_creation_key, activity_work_unit_id, WorkPolicy, WorkUnitState,
};

impl<R: CapabilityRouter> Engine<'_, R> {
    pub(super) fn exec_activity(
        &mut self,
        activity: &ActivityNode,
        prepared: &Prepared,
        frame: &Frame,
        nodes: &BTreeMap<String, Value>,
        admission: Value,
    ) -> Result<NodeOutput, NodeError> {
        let id = activity.common.id.clone();
        let event = self.event_id(&id);
        let started = self.started(&event);
        if !self.is_root || self.event_prefix.is_some() {
            let failure = RunError {
                class: "activity_nested_unsupported".into(),
                detail: format!(
                    "activity 节点 {id} 只能位于根 run 顶层平铺图；region/subflow/recursion 内暂不支持"
                ),
            };
            let attempt = self.ensure_started(started, &id, admission, None, frame)?;
            self.fail_node(&id, attempt, failure.clone())?;
            return Err(NodeError::Run(failure));
        }

        let Some(NodePlan::Activity { binding }) = prepared.get(&id) else {
            return Err(NodeError::Fatal(EngineError::Invalid(format!(
                "activity 节点 {id} 没有预计算"
            ))));
        };
        let binding: ResolvedBinding = binding.clone();
        let generation = if started {
            self.attempt_of(&id)
        } else {
            self.node_attempts(&id) + 1
        };
        let run_id = self.log.view().run_id.clone();
        let creation_key = activity_creation_key(&run_id, &id, generation);
        let existing = self.log.work().creation_index.get(&creation_key).cloned();

        if existing.is_none() {
            let input = match eval(&activity.input, frame, nodes, None, &self.eval_limits) {
                Ok(input) => input,
                Err(error) => {
                    let attempt = self.ensure_started(started, &id, admission, None, frame)?;
                    self.fail_node(&id, attempt, error.clone())?;
                    return Err(NodeError::Run(error));
                }
            };
            let attempt =
                self.ensure_started(started, &id, admission, Some(input.clone()), frame)?;
            debug_assert_eq!(attempt, generation);
            let work_unit_id = activity_work_unit_id(&run_id, &id, generation);
            let attempt_id = activity_attempt_id(&work_unit_id, 1);
            let retry = activity.policy.retry.unwrap_or_default();
            self.log.append(
                EventKind::WorkUnitOpened(WorkUnitOpened {
                    work_unit_id: work_unit_id.clone(),
                    parent_id: run_id,
                    creation_key,
                    node: id.clone(),
                    uses: activity.uses.clone(),
                    revision: self.revision.clone(),
                    binding,
                    policy: WorkPolicy {
                        timeout_secs: activity.policy.timeout_secs,
                        retry_attempts: retry.attempts.unwrap_or(1).saturating_sub(1),
                        retry_backoff_ms: retry.backoff_ms.unwrap_or(0),
                    },
                    input: Some(input),
                    input_blob: None,
                    input_preview: None,
                    worker_context: None,
                    attempt_id,
                }),
                self.clock.now_ms(),
            )?;
            self.log.append(
                EventKind::RunParked(RunParked {
                    node: event,
                    work_unit_id,
                }),
                self.clock.now_ms(),
            )?;
            self.log.commit()?;
            return Err(NodeError::Parked);
        }

        let work_unit_id = existing.expect("刚检查过存在");
        let attempt = if started {
            self.attempt_of(&id)
        } else {
            let input = self
                .log
                .work()
                .work_units
                .get(&work_unit_id)
                .and_then(|unit| unit.input.clone());
            self.start_node(&id, admission, input, Some(frame))?
        };
        let Some(unit) = self.log.work().work_units.get(&work_unit_id).cloned() else {
            return Err(NodeError::Fatal(EngineError::Invalid(format!(
                "activity 节点 {id} 的 WorkUnit {work_unit_id} 不见了"
            ))));
        };
        if !self.log.work().work_unit_ready(&work_unit_id) {
            if self.log.view().status == RunStatus::Running {
                self.log.append(
                    EventKind::RunParked(RunParked {
                        node: event,
                        work_unit_id,
                    }),
                    self.clock.now_ms(),
                )?;
                self.log.commit()?;
            }
            return Err(NodeError::Parked);
        }

        match unit.state {
            WorkUnitState::Completed => {
                let reply = match &unit.output {
                    Some(output) => match &output.blob {
                        Some(blob) => self
                            .log
                            .store()
                            .read_blob_value(&run_id, blob)
                            .map_err(EngineError::from)?,
                        None => output.value.clone(),
                    },
                    None => {
                        let Some(done) = self.log.work().completed_attempt(&work_unit_id).cloned()
                        else {
                            return Err(NodeError::Fatal(EngineError::Invalid(format!(
                                "activity 节点 {id} 的 WorkUnit {work_unit_id} 已完成但没有输出"
                            ))));
                        };
                        match &done.output_blob {
                            Some(blob) => self
                                .log
                                .store()
                                .read_blob_value(&run_id, blob)
                                .map_err(EngineError::from)?,
                            None => done.output.clone().unwrap_or(Value::Null),
                        }
                    }
                };
                let mapped = match &activity.output {
                    Some(mapping) => {
                        match eval(mapping, frame, nodes, Some(&reply), &self.eval_limits) {
                            Ok(value) => value,
                            Err(error) => {
                                self.fail_node(&id, attempt, error.clone())?;
                                return Err(NodeError::Run(error));
                            }
                        }
                    }
                    None => reply,
                };
                self.succeed_node(&id, attempt, mapped.clone())?;
                Ok(NodeOutput {
                    value: mapped,
                    partial: false,
                })
            }
            WorkUnitState::Failed | WorkUnitState::Cancelled | WorkUnitState::Waiting => {
                let fallback = if unit.state == WorkUnitState::Cancelled {
                    RunError {
                        class: "activity_cancelled".into(),
                        detail: format!("activity 节点 {id} 的 WorkUnit 已取消"),
                    }
                } else {
                    RunError {
                        class: "activity_failed".into(),
                        detail: format!("activity 节点 {id} 的 WorkUnit 失败但没有 error"),
                    }
                };
                let error = unit
                    .last_error
                    .or_else(|| {
                        self.log
                            .work()
                            .latest_attempt(&work_unit_id)
                            .and_then(|attempt| attempt.error.clone())
                    })
                    .unwrap_or(fallback);
                self.fail_node(&id, attempt, error.clone())?;
                Err(NodeError::Run(error))
            }
            WorkUnitState::Queued | WorkUnitState::Running => {
                Err(NodeError::Fatal(EngineError::Invalid(format!(
                    "activity 节点 {id} 的 WorkUnit {work_unit_id} 仍有活跃 Attempt"
                ))))
            }
        }
    }

    fn started(&self, event: &str) -> bool {
        self.log
            .view()
            .nodes
            .get(event)
            .is_some_and(|node| node.state == NodeState::Started)
    }

    fn ensure_started(
        &mut self,
        started: bool,
        id: &str,
        admission: Value,
        input: Option<Value>,
        frame: &Frame,
    ) -> Result<u32, NodeError> {
        if started {
            Ok(self.attempt_of(id))
        } else {
            self.start_node(id, admission, input, Some(frame))
        }
    }
}
