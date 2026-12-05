//! Resume 策略：选定步骤重试时到底重跑哪些步骤（#555、#556）。
//!
//! checkpoint 注入和 effect 门必须用同一个集合；门查得比调度器少，非幂等写
//! 就可能绕过 `force` 再执行一次。

use std::collections::BTreeSet;

use serde_json::Value;

use crate::kernel::contract::Effect;
use crate::orchestrate::model::run::{RunState, StepState};
use crate::orchestrate::model::Flow;
use crate::orchestrate::ops::checkpoint::Checkpoint;

/// 一个 step 是否隐藏了多次调用（loop / repeat）。这类步骤目前不能作为
/// resume 的恢复点：checkpoint 只存 step 粒度，没有 item/round 的输入（#625）。
fn is_iteration_step(flow: &Flow, id: &str) -> bool {
    flow.step(id)
        .is_some_and(|step| step.loop_.is_some() || step.repeat.is_some())
}

/// 从 `from` 恢复时新 run 会执行的步骤。
///
/// `from` 和它所有传递 `needs` 后代一定重跑；闭包外的步骤只有 checkpoint
/// 记录为成功时才继承，其余（failed、running、cancelled、skipped、没落盘）
/// 都保持 pending，会被重新调度。
pub fn rerun_steps(flow: &Flow, checkpoint: &Checkpoint, from: &str) -> BTreeSet<String> {
    let downstream = downstream_steps(flow, from);
    flow.steps
        .iter()
        .filter(|step| {
            downstream.contains(&step.id)
                || checkpoint
                    .steps
                    .get(&step.id)
                    .is_none_or(|saved| saved.state != StepState::Succeeded)
        })
        .map(|step| step.id.clone())
        .collect()
}

/// `from` 加上所有（传递）需要它的步骤。这是恢复的串行尾；并行兄弟由
/// [`rerun_steps`] 处理。
pub fn downstream_steps(flow: &Flow, from: &str) -> BTreeSet<String> {
    let mut downstream = BTreeSet::new();
    downstream.insert(from.to_string());
    loop {
        let mut changed = false;
        for step in &flow.steps {
            if downstream.contains(&step.id) {
                continue;
            }
            if step.needs.iter().any(|need| downstream.contains(need)) {
                downstream.insert(step.id.clone());
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    downstream
}

/// 构建重试计划时，宿主需要知道的单个步骤目标事实。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StepFacts {
    pub effect: Effect,
    pub idempotent: bool,
}

/// 运行详情可以拿来作为恢复点的一步。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryStep {
    pub id: String,
    pub rerun: Vec<String>,
    pub force: Vec<String>,
    pub reason: Option<String>,
}

/// `flow.run` 附带的只读 `retry` 投影（#556）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetryPlan {
    pub eligible: bool,
    pub reason: Option<String>,
    pub steps: Vec<RetryStep>,
}

impl RetryPlan {
    /// 整条 run 不可重试时的空计划。
    pub fn blocked(reason: impl Into<String>) -> RetryPlan {
        RetryPlan {
            eligible: false,
            reason: Some(reason.into()),
            steps: Vec::new(),
        }
    }
}

/// 决定运行详情可以提供哪些恢复点。
///
/// `facts` 解析一个步骤的目标能力；`Err` 是该步骤不能重试的原因
/// （服务/能力不存在、定义已漂移等）。
pub fn retry_plan(
    flow: &Flow,
    checkpoint: &Checkpoint,
    state: RunState,
    binding_matches: bool,
    from: Option<&str>,
    facts: impl Fn(&str) -> Result<StepFacts, String>,
) -> RetryPlan {
    if !state.is_finished() {
        return RetryPlan::blocked("run is still active");
    }
    if !binding_matches {
        return RetryPlan::blocked("the flow definition changed since this checkpoint");
    }
    if checkpoint.meta.mode != "each" {
        return RetryPlan::blocked("per-step checkpoint is off");
    }
    let mut skipped_iteration = false;
    let candidates: Vec<&str> = match from {
        Some(step) => {
            if !flow.steps.iter().any(|definition| definition.id == step) {
                return RetryPlan::blocked(format!("step {step} is not in this flow"));
            }
            if !checkpoint.steps.contains_key(step) {
                return RetryPlan::blocked(format!("step {step} has no checkpoint"));
            }
            if is_iteration_step(flow, step) {
                return RetryPlan::blocked(format!(
                    "step {step} is a loop/repeat step; it is not a resume point yet"
                ));
            }
            vec![step]
        }
        // 已结束（成功或取消）的 run：每个有 checkpoint 的步骤都是重跑点（#593）。
        None if matches!(state, RunState::Succeeded | RunState::Cancelled) => flow
            .steps
            .iter()
            .filter(|definition| checkpoint.steps.contains_key(&definition.id))
            .filter(|definition| {
                let iteration = is_iteration_step(flow, &definition.id);
                skipped_iteration |= iteration;
                !iteration
            })
            .map(|definition| definition.id.as_str())
            .collect(),
        None => flow
            .steps
            .iter()
            .filter(|step| {
                matches!(
                    checkpoint.steps.get(&step.id).map(|saved| saved.state),
                    Some(StepState::Failed | StepState::Running)
                )
            })
            .filter(|step| {
                let iteration = is_iteration_step(flow, &step.id);
                skipped_iteration |= iteration;
                !iteration
            })
            .map(|step| step.id.as_str())
            .collect(),
    };
    if candidates.is_empty() {
        if skipped_iteration {
            return RetryPlan::blocked("loop/repeat steps are not resume points yet");
        }
        return RetryPlan::blocked(match state {
            RunState::Succeeded | RunState::Cancelled => "no checkpointed step",
            _ => "no failed or interrupted step",
        });
    }
    let steps: Vec<RetryStep> = candidates
        .into_iter()
        .map(|from| {
            let rerun = rerun_steps(flow, checkpoint, from);
            let mut force = Vec::new();
            let mut reason = None;
            for step in &flow.steps {
                if !rerun.contains(&step.id) {
                    continue;
                }
                if checkpoint
                    .steps
                    .get(&step.id)
                    .is_some_and(|saved| holds_stream(&saved.input))
                {
                    reason = Some(format!(
                        "step {} has a $stream input; it cannot be resumed",
                        step.id
                    ));
                    break;
                }
                match facts(&step.id) {
                    Ok(StepFacts {
                        effect: Effect::Write,
                        idempotent: false,
                    }) => force.push(step.id.clone()),
                    Ok(_) => {}
                    Err(detail) => {
                        reason = Some(detail);
                        break;
                    }
                }
            }
            RetryStep {
                id: from.to_string(),
                rerun: flow
                    .steps
                    .iter()
                    .filter(|step| rerun.contains(&step.id))
                    .map(|step| step.id.clone())
                    .collect(),
                force,
                reason,
            }
        })
        .collect();
    let eligible = steps.iter().any(|step| step.reason.is_none());
    RetryPlan {
        eligible,
        reason: if eligible {
            None
        } else {
            Some("no step can be retried".to_string())
        },
        steps,
    }
}

/// checkpoint 里的输入不能带临时流句柄。
pub fn holds_stream(value: &Value) -> bool {
    match value {
        Value::Object(fields) => {
            fields.contains_key("$stream") || fields.values().any(holds_stream)
        }
        Value::Array(items) => items.iter().any(holds_stream),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::orchestrate::ops::checkpoint::{CheckpointMeta, StepCheckpoint};

    fn flow(steps: Value) -> Flow {
        crate::orchestrate::parse(
            &json!({ "steps": steps }),
            &crate::platform::limits::test_default(),
        )
        .expect("flow")
    }

    fn checkpoint(states: &[(&str, StepState)]) -> Checkpoint {
        Checkpoint {
            meta: CheckpointMeta {
                schema: 1,
                run: "run".into(),
                flow: "flow".into(),
                binding: json!({}),
                input: json!({}),
                mode: "each".into(),
                resumed_from: None,
                resumed_step: None,
                resumed_force: false,
                queued_at: "2026-01-01T00:00:00.000Z".into(),
                finished_at: None,
            },
            steps: states
                .iter()
                .map(|(id, state)| {
                    (
                        (*id).to_string(),
                        StepCheckpoint {
                            id: (*id).to_string(),
                            state: *state,
                            input: json!({}),
                            output: None,
                            error: None,
                            loop_: None,
                        },
                    )
                })
                .collect(),
        }
    }

    fn ids(steps: BTreeSet<String>) -> Vec<String> {
        steps.into_iter().collect()
    }

    #[test]
    fn a_serial_resume_reruns_the_point_and_its_downstream() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]},
            {"id": "c", "target": "svc.version", "needs": ["b"]}
        ]));
        let checkpoint = checkpoint(&[
            ("a", StepState::Succeeded),
            ("b", StepState::Failed),
            ("c", StepState::Skipped),
        ]);
        assert_eq!(
            ids(rerun_steps(&flow, &checkpoint, "b")),
            vec!["b", "c"],
            "the completed ancestor is inherited, the failed point and its tail run"
        );
    }

    #[test]
    fn a_failed_parallel_sibling_is_rerun_not_inherited() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "left", "target": "svc.version", "needs": ["a"]},
            {"id": "right", "target": "svc.version", "needs": ["a"]}
        ]));
        let checkpoint = checkpoint(&[
            ("a", StepState::Succeeded),
            ("left", StepState::Failed),
            ("right", StepState::Failed),
        ]);
        assert_eq!(
            ids(rerun_steps(&flow, &checkpoint, "left")),
            vec!["left", "right"],
            "the other failed branch runs too, so the gate must see it"
        );
    }

    #[test]
    fn a_succeeded_parallel_sibling_is_inherited() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "left", "target": "svc.version", "needs": ["a"]},
            {"id": "right", "target": "svc.version", "needs": ["a"]}
        ]));
        let checkpoint = checkpoint(&[
            ("a", StepState::Succeeded),
            ("left", StepState::Failed),
            ("right", StepState::Succeeded),
        ]);
        assert_eq!(
            ids(rerun_steps(&flow, &checkpoint, "left")),
            vec!["left"],
            "a completed sibling is not re-executed"
        );
    }

    #[test]
    fn a_skipped_sibling_stays_pending_and_is_counted() {
        let flow = flow(json!([
            {"id": "left", "target": "svc.version"},
            {"id": "right", "target": "svc.version"}
        ]));
        let checkpoint = checkpoint(&[("left", StepState::Failed), ("right", StepState::Skipped)]);
        assert_eq!(
            ids(rerun_steps(&flow, &checkpoint, "left")),
            vec!["left", "right"],
            "a skipped step is re-evaluated, so the conservative gate counts it"
        );
    }

    #[test]
    fn a_resume_running_step_is_rerun_and_the_rest_inherited() {
        let flow = flow(json!([
            {"id": "done", "target": "svc.version"},
            {"id": "interrupted", "target": "svc.version", "needs": ["done"]}
        ]));
        let checkpoint = checkpoint(&[
            ("done", StepState::Succeeded),
            ("interrupted", StepState::Running),
        ]);
        assert_eq!(
            ids(rerun_steps(&flow, &checkpoint, "interrupted")),
            vec!["interrupted"],
            "an interrupted step is a valid resume point"
        );
    }

    struct Facts(std::collections::BTreeMap<String, StepFacts>);

    impl Facts {
        fn new(pairs: &[(&str, Effect, bool)]) -> Facts {
            Facts(
                pairs
                    .iter()
                    .map(|(id, effect, idempotent)| {
                        (
                            (*id).to_string(),
                            StepFacts {
                                effect: *effect,
                                idempotent: *idempotent,
                            },
                        )
                    })
                    .collect(),
            )
        }

        fn lookup(&self, id: &str) -> Result<StepFacts, String> {
            self.0
                .get(id)
                .copied()
                .ok_or_else(|| format!("step {id} targets unknown service"))
        }
    }

    fn plan_with(
        flow: &Flow,
        checkpoint: &Checkpoint,
        state: RunState,
        binding_matches: bool,
        facts: &Facts,
    ) -> RetryPlan {
        retry_plan(flow, checkpoint, state, binding_matches, None, |id| {
            facts.lookup(id)
        })
    }

    #[test]
    fn a_failed_serial_run_plans_the_failed_step() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]},
            {"id": "c", "target": "svc.version", "needs": ["b"]}
        ]));
        let checkpoint = checkpoint(&[
            ("a", StepState::Succeeded),
            ("b", StepState::Failed),
            ("c", StepState::Skipped),
        ]);
        let plan = plan_with(
            &flow,
            &checkpoint,
            RunState::Failed,
            true,
            &Facts::new(&[
                ("a", Effect::Read, true),
                ("b", Effect::Read, true),
                ("c", Effect::Read, true),
            ]),
        );
        assert!(plan.eligible, "{plan:?}");
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].id, "b");
        assert_eq!(plan.steps[0].rerun, vec!["b", "c"]);
        assert!(plan.steps[0].force.is_empty(), "{plan:?}");
        assert!(plan.steps[0].reason.is_none(), "{plan:?}");
    }

    #[test]
    fn a_parallel_run_plans_both_failed_branches_and_flags_the_write() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "left", "target": "svc.version", "needs": ["a"]},
            {"id": "right", "target": "svc.version", "needs": ["a"]}
        ]));
        let checkpoint = checkpoint(&[
            ("a", StepState::Succeeded),
            ("left", StepState::Failed),
            ("right", StepState::Failed),
        ]);
        let plan = plan_with(
            &flow,
            &checkpoint,
            RunState::Failed,
            true,
            &Facts::new(&[
                ("a", Effect::Read, true),
                ("left", Effect::Read, true),
                ("right", Effect::Write, false),
            ]),
        );
        let ids: Vec<&str> = plan.steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, vec!["left", "right"], "{plan:?}");
        assert_eq!(plan.steps[0].rerun, vec!["left", "right"]);
        assert_eq!(plan.steps[0].force, vec!["right"]);
        assert_eq!(plan.steps[1].force, vec!["right"]);
        assert!(plan.eligible, "{plan:?}");
    }

    #[test]
    fn an_interrupted_step_is_a_candidate() {
        let flow = flow(json!([
            {"id": "done", "target": "svc.version"},
            {"id": "interrupted", "target": "svc.version", "needs": ["done"]}
        ]));
        let checkpoint = checkpoint(&[
            ("done", StepState::Succeeded),
            ("interrupted", StepState::Running),
        ]);
        let plan = plan_with(
            &flow,
            &checkpoint,
            RunState::Failed,
            true,
            &Facts::new(&[
                ("done", Effect::Read, true),
                ("interrupted", Effect::Read, true),
            ]),
        );
        assert!(plan.eligible, "{plan:?}");
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].id, "interrupted");
    }

    #[test]
    fn an_active_run_has_no_plan() {
        let flow = flow(json!([{"id": "run", "target": "svc.version"}]));
        let checkpoint = checkpoint(&[("run", StepState::Running)]);
        let read = Facts::new(&[("run", Effect::Read, true)]);
        let active = plan_with(&flow, &checkpoint, RunState::Running, true, &read);
        assert!(!active.eligible);
        assert_eq!(active.reason.as_deref(), Some("run is still active"));
    }

    #[test]
    fn a_cancelled_run_offers_its_checkpointed_steps() {
        let flow = flow(json!([{"id": "run", "target": "svc.version"}]));
        let checkpoint = checkpoint(&[("run", StepState::Cancelled)]);
        let read = Facts::new(&[("run", Effect::Read, true)]);
        let cancelled = plan_with(&flow, &checkpoint, RunState::Cancelled, true, &read);
        assert!(cancelled.eligible, "{cancelled:?}");
        assert_eq!(cancelled.steps.len(), 1);
        assert_eq!(cancelled.steps[0].id, "run");
    }

    #[test]
    fn a_succeeded_run_offers_every_checkpointed_step() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]},
            {"id": "c", "target": "svc.version", "needs": ["b"]}
        ]));
        let checkpoint = checkpoint(&[
            ("a", StepState::Succeeded),
            ("b", StepState::Succeeded),
            ("c", StepState::Succeeded),
        ]);
        let read = Facts::new(&[
            ("a", Effect::Read, true),
            ("b", Effect::Read, true),
            ("c", Effect::Read, true),
        ]);
        let plan = plan_with(&flow, &checkpoint, RunState::Succeeded, true, &read);
        assert!(plan.eligible, "{plan:?}");
        let ids: Vec<&str> = plan.steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, vec!["a", "b", "c"]);
        assert_eq!(plan.steps[1].rerun, vec!["b", "c"]);
    }

    #[test]
    fn a_succeeded_run_can_rerun_from_a_chosen_step() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]},
            {"id": "c", "target": "svc.version", "needs": ["b"]}
        ]));
        let checkpoint = checkpoint(&[
            ("a", StepState::Succeeded),
            ("b", StepState::Succeeded),
            ("c", StepState::Succeeded),
        ]);
        let read = Facts::new(&[
            ("a", Effect::Read, true),
            ("b", Effect::Read, true),
            ("c", Effect::Read, true),
        ]);
        let plan = super::retry_plan(
            &flow,
            &checkpoint,
            RunState::Succeeded,
            true,
            Some("b"),
            |id| read.lookup(id),
        );
        assert!(plan.eligible, "{plan:?}");
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].id, "b");
        assert_eq!(plan.steps[0].rerun, vec!["b", "c"]);

        let outside = super::retry_plan(
            &flow,
            &checkpoint,
            RunState::Succeeded,
            true,
            Some("missing"),
            |id| read.lookup(id),
        );
        assert!(!outside.eligible);
        assert_eq!(
            outside.reason.as_deref(),
            Some("step missing is not in this flow")
        );
    }

    #[test]
    fn a_loop_or_repeat_step_is_not_a_resume_point() {
        for (id, step) in [
            (
                "each",
                json!({"id": "each", "target": "svc.version",
                    "loop": {"over": {"$from": "/input/items"}, "max": 2}}),
            ),
            (
                "poll",
                json!({"id": "poll", "target": "svc.version",
                    "repeat": {"max": 2, "until": true}}),
            ),
        ] {
            let flow = flow(json!([step]));
            let checkpoint = checkpoint(&[(id, StepState::Failed)]);
            let facts = Facts::new(&[(id, Effect::Read, true)]);
            let plan = plan_with(&flow, &checkpoint, RunState::Failed, true, &facts);
            assert!(!plan.eligible, "{id}: {plan:?}");
            assert_eq!(
                plan.reason.as_deref(),
                Some("loop/repeat steps are not resume points yet")
            );

            let from = super::retry_plan(
                &flow,
                &checkpoint,
                RunState::Failed,
                true,
                Some(id),
                |step| facts.lookup(step),
            );
            assert!(!from.eligible, "from {id}: {from:?}");
            assert!(from
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("loop/repeat")));
        }
    }

    #[test]
    fn a_loop_candidate_does_not_hide_a_normal_step() {
        let flow = flow(json!([
            {"id": "each", "target": "svc.version",
             "loop": {"over": {"$from": "/input/items"}, "max": 2}},
            {"id": "normal", "target": "svc.version"}
        ]));
        let checkpoint = checkpoint(&[("each", StepState::Failed), ("normal", StepState::Failed)]);
        let plan = plan_with(
            &flow,
            &checkpoint,
            RunState::Failed,
            true,
            &Facts::new(&[("each", Effect::Read, true), ("normal", Effect::Read, true)]),
        );
        assert!(plan.eligible, "{plan:?}");
        let ids: Vec<&str> = plan.steps.iter().map(|step| step.id.as_str()).collect();
        assert_eq!(ids, vec!["normal"]);
    }

    #[test]
    fn a_failure_mode_checkpoint_has_no_plan() {
        let flow = flow(json!([{"id": "run", "target": "svc.version"}]));
        let mut checkpoint = checkpoint(&[("run", StepState::Failed)]);
        checkpoint.meta.mode = "failure".into();
        let plan = plan_with(
            &flow,
            &checkpoint,
            RunState::Failed,
            true,
            &Facts::new(&[("run", Effect::Read, true)]),
        );
        assert!(!plan.eligible);
        assert_eq!(plan.reason.as_deref(), Some("per-step checkpoint is off"));
    }

    #[test]
    fn a_changed_definition_blocks_every_step() {
        let flow = flow(json!([{"id": "run", "target": "svc.version"}]));
        let checkpoint = checkpoint(&[("run", StepState::Failed)]);
        let plan = plan_with(
            &flow,
            &checkpoint,
            RunState::Failed,
            false,
            &Facts::new(&[("run", Effect::Read, true)]),
        );
        assert!(!plan.eligible);
        assert!(plan
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("definition changed")));
    }

    #[test]
    fn a_stream_input_blocks_the_candidate() {
        let flow = flow(json!([
            {"id": "left", "target": "svc.version"},
            {"id": "right", "target": "svc.version"}
        ]));
        let mut checkpoint =
            checkpoint(&[("left", StepState::Failed), ("right", StepState::Failed)]);
        checkpoint.steps.get_mut("right").expect("right").input = json!({"$stream": "h"});
        let plan = plan_with(
            &flow,
            &checkpoint,
            RunState::Failed,
            true,
            &Facts::new(&[("left", Effect::Read, true), ("right", Effect::Read, true)]),
        );
        assert!(!plan.eligible);
        assert!(plan.steps.iter().all(|step| step
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("$stream"))));
    }

    #[test]
    fn an_unknown_target_blocks_the_candidate() {
        let flow = flow(json!([{"id": "run", "target": "svc.version"}]));
        let checkpoint = checkpoint(&[("run", StepState::Failed)]);
        let plan = plan_with(&flow, &checkpoint, RunState::Failed, true, &Facts::new(&[]));
        assert!(!plan.eligible);
        assert!(plan.steps[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("unknown service")));
    }

    #[test]
    fn stream_inputs_are_detected_at_any_depth() {
        assert!(holds_stream(&json!({"$stream": "handle"})));
        assert!(holds_stream(&json!({"a": [{"b": {"$stream": "handle"}}]})));
        assert!(!holds_stream(&json!({"a": "$stream"})));
        assert!(!holds_stream(&json!({"a": 1})));
    }
}
