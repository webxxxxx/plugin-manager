//! 重跑策略与运行详情的 retry 投影（#555/#556/#695）。
//!
//! 输入是 journal 重建的 step 视图（JournalView）：v2 checkpoint 已删除，
//! 重跑集合与效果门必须用同一份视图；门查得比调度器少，非幂等写就可能绕过
//! force 再执行一次。
//!
//! 视图看不到 compaction 删掉的前缀里有没有 output（只在 snapshot 里），
//! 所以「需要继承被删区间」的可用性错误在 `resume_from_journal` 才报；和
//! `output_pruned` 一样，投影仍可能给出一个最终 409 的候选。

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::kernel::contract::Effect;
use crate::orchestrate::model::run::{RunState, StepState};
use crate::orchestrate::model::Flow;

/// journal 里一个 step 的最新状态与派发输入（重跑计划只需要这两样）。
#[derive(Clone, Debug, PartialEq)]
pub struct JournalStep {
    pub state: StepState,
    pub input: Value,
}

/// 一条 run 从 journal 重建的视图：binding + 已派发过的 step。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct JournalView {
    pub binding: Value,
    pub steps: BTreeMap<String, JournalStep>,
}

/// 一个 step 是否隐藏了多次调用（loop / repeat）。控制台的 retry 投影只有
/// step 粒度，这类步骤不作为恢复点；API 的 --from step#item 另走 journal。
fn is_iteration_step(flow: &Flow, id: &str) -> bool {
    flow.step(id)
        .is_some_and(|step| step.loop_.is_some() || step.repeat.is_some())
}

/// 从 from 重跑时新 run 会执行的步骤。
///
/// from 和它所有传递 needs 后代一定重跑；闭包外的步骤只有 journal 记录为
/// 成功时才继承，其余（failed、running、cancelled、skipped、没落盘）都保持
/// pending，会被重新调度。
pub fn rerun_steps(flow: &Flow, view: &JournalView, from: &str) -> BTreeSet<String> {
    let succeeded: BTreeSet<String> = view
        .steps
        .iter()
        .filter(|(_, saved)| saved.state == StepState::Succeeded)
        .map(|(id, _)| id.clone())
        .collect();
    rerun_steps_from(flow, from, &succeeded)
}

/// 共用重跑集合：`from` 的传递下游，加上 journal 里没有成功记录的步骤。
/// 控制台的 retry 投影与真正的 `flow.resume` 用同一份规则，避免门查得比
/// 调度器少（#555/#695）。
pub fn rerun_steps_from(flow: &Flow, from: &str, succeeded: &BTreeSet<String>) -> BTreeSet<String> {
    let downstream = downstream_steps(flow, from);
    flow.steps
        .iter()
        .filter(|step| downstream.contains(&step.id) || !succeeded.contains(&step.id))
        .map(|step| step.id.clone())
        .collect()
}

/// from 加上所有（传递）需要它的步骤。这是恢复的串行尾；并行兄弟由
/// rerun_steps 处理。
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

/// flow.run 附带的只读 retry 投影（#556）。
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
/// facts 解析一个步骤的目标能力；Err 是该步骤不能重试的原因（服务/能力
/// 不存在、定义已漂移等）。
pub fn plan_retry(
    flow: &Flow,
    view: &JournalView,
    state: RunState,
    binding_matches: bool,
    from: Option<&str>,
    facts: impl Fn(&str) -> Result<StepFacts, String>,
) -> RetryPlan {
    if !state.is_finished() {
        return RetryPlan::blocked("run is still active");
    }
    if !binding_matches {
        return RetryPlan::blocked("the flow definition changed since this run");
    }
    let mut skipped_iteration = false;
    let candidates: Vec<&str> = match from {
        Some(step) => {
            if !flow.steps.iter().any(|definition| definition.id == step) {
                return RetryPlan::blocked(format!("step {step} is not in this flow"));
            }
            if !view.steps.contains_key(step) {
                return RetryPlan::blocked(format!("step {step} has no journal record"));
            }
            if is_iteration_step(flow, step) {
                return RetryPlan::blocked(format!(
                    "step {step} is a loop/repeat step; use flow.resume --from {step}#<item>"
                ));
            }
            vec![step]
        }
        // 已结束（成功或取消）的 run：每个有 journal 记录的步骤都是重跑点（#593）。
        None if matches!(state, RunState::Succeeded | RunState::Cancelled) => flow
            .steps
            .iter()
            .filter(|definition| view.steps.contains_key(&definition.id))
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
                    view.steps.get(&step.id).map(|saved| saved.state),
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
            return RetryPlan::blocked("loop/repeat steps are not resume points in the console");
        }
        return RetryPlan::blocked(match state {
            RunState::Succeeded | RunState::Cancelled => "no recorded step",
            _ => "no failed or interrupted step",
        });
    }
    let steps: Vec<RetryStep> = candidates
        .into_iter()
        .map(|from| {
            let rerun = rerun_steps(flow, view, from);
            let mut force = Vec::new();
            let mut reason = None;
            for step in &flow.steps {
                if !rerun.contains(&step.id) {
                    continue;
                }
                if view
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

/// journal 里记录的输入不能带临时流句柄。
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

    fn flow(steps: Value) -> Flow {
        crate::orchestrate::parse(
            &json!({ "steps": steps }),
            &crate::platform::limits::test_default(),
        )
        .expect("flow")
    }

    fn view(states: &[(&str, StepState)]) -> JournalView {
        let mut steps = BTreeMap::new();
        for (id, state) in states {
            steps.insert(
                id.to_string(),
                JournalStep {
                    state: *state,
                    input: Value::Null,
                },
            );
        }
        JournalView {
            binding: Value::Null,
            steps,
        }
    }

    fn ids(set: BTreeSet<String>) -> Vec<String> {
        set.into_iter().collect()
    }

    struct Facts(BTreeMap<String, StepFacts>);

    impl Facts {
        fn new(entries: &[(&str, Effect, bool)]) -> Facts {
            Facts(
                entries
                    .iter()
                    .map(|(id, effect, idempotent)| {
                        (
                            id.to_string(),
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
        view: &JournalView,
        state: RunState,
        binding_matches: bool,
        facts: &Facts,
    ) -> RetryPlan {
        plan_retry(flow, view, state, binding_matches, None, |id| {
            facts.lookup(id)
        })
    }

    #[test]
    fn downstream_steps_follow_transitive_needs() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]},
            {"id": "c", "target": "svc.version", "needs": ["b"]}
        ]));
        assert_eq!(
            ids(downstream_steps(&flow, "a")),
            vec!["a", "b", "c"],
            "needs 的传递闭包"
        );
        assert_eq!(ids(downstream_steps(&flow, "c")), vec!["c"]);
    }

    #[test]
    fn rerun_inherits_a_succeeded_ancestor_and_reruns_the_failed_tail() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]},
            {"id": "c", "target": "svc.version", "needs": ["b"]}
        ]));
        let view = view(&[
            ("a", StepState::Succeeded),
            ("b", StepState::Failed),
            ("c", StepState::Pending),
        ]);
        assert_eq!(
            ids(rerun_steps(&flow, &view, "b")),
            vec!["b", "c"],
            "a 继承，b/c 重跑"
        );
    }

    #[test]
    fn rerun_includes_another_failed_branch() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "left", "target": "svc.version", "needs": ["a"]},
            {"id": "right", "target": "svc.version", "needs": ["a"]}
        ]));
        let view = view(&[
            ("a", StepState::Succeeded),
            ("left", StepState::Failed),
            ("right", StepState::Failed),
        ]);
        assert_eq!(
            ids(rerun_steps(&flow, &view, "left")),
            vec!["left", "right"],
            "另一个失败分支也必须重跑，effect 门才看得到"
        );
    }

    #[test]
    fn rerun_does_not_rerun_a_skipped_sibling_outside_the_tail() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]}
        ]));
        let view = view(&[("a", StepState::Succeeded), ("b", StepState::Skipped)]);
        assert_eq!(ids(rerun_steps(&flow, &view, "b")), vec!["b"]);
    }

    #[test]
    fn a_failed_run_lists_failed_and_running_steps() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]}
        ]));
        let view = view(&[("a", StepState::Succeeded), ("b", StepState::Failed)]);
        let plan = plan_with(
            &flow,
            &view,
            RunState::Failed,
            true,
            &Facts::new(&[("b", Effect::Read, true)]),
        );
        assert!(plan.eligible);
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].id, "b");
        assert_eq!(plan.steps[0].rerun, vec!["b"]);
        assert!(plan.steps[0].force.is_empty());
    }

    #[test]
    fn a_successful_run_lists_every_recorded_step() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version"}
        ]));
        let view = view(&[("a", StepState::Succeeded), ("b", StepState::Succeeded)]);
        let plan = plan_with(
            &flow,
            &view,
            RunState::Succeeded,
            true,
            &Facts::new(&[("a", Effect::Read, true), ("b", Effect::Read, true)]),
        );
        assert!(plan.eligible);
        assert_eq!(
            plan.steps
                .iter()
                .map(|step| step.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
    }

    #[test]
    fn a_non_idempotent_write_is_forced() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]}
        ]));
        let view = view(&[("a", StepState::Succeeded), ("b", StepState::Failed)]);
        let plan = plan_with(
            &flow,
            &view,
            RunState::Failed,
            true,
            &Facts::new(&[("b", Effect::Write, false)]),
        );
        assert_eq!(plan.steps[0].force, vec!["b"]);
    }

    #[test]
    fn a_stream_input_blocks_the_candidate() {
        let flow = flow(json!([
            {"id": "a", "target": "svc.version"},
            {"id": "b", "target": "svc.version", "needs": ["a"]}
        ]));
        let mut view = view(&[("a", StepState::Succeeded), ("b", StepState::Failed)]);
        view.steps.get_mut("b").expect("b").input = json!({"$stream": "h"});
        let plan = plan_with(
            &flow,
            &view,
            RunState::Failed,
            true,
            &Facts::new(&[("b", Effect::Read, true)]),
        );
        assert!(!plan.eligible);
        assert!(plan.steps[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("$stream")));
    }

    #[test]
    fn loop_and_repeat_steps_are_not_console_resume_points() {
        for step in [
            json!({"id": "each", "target": "svc.version",
                   "loop": {"over": [1, 2], "max": 2}}),
            json!({"id": "each", "target": "svc.version",
                   "repeat": {"max": 2, "until": {"$from": "/reply/done"}}}),
        ] {
            let flow = flow(json!([step]));
            let view = view(&[("each", StepState::Failed)]);
            let plan = plan_with(
                &flow,
                &view,
                RunState::Failed,
                true,
                &Facts::new(&[("each", Effect::Read, true)]),
            );
            assert!(!plan.eligible, "{plan:?}");
            assert!(plan
                .reason
                .as_deref()
                .is_some_and(|reason| reason.contains("loop/repeat")));
        }
    }

    #[test]
    fn a_changed_definition_blocks_every_step() {
        let flow = flow(json!([{"id": "run", "target": "svc.version"}]));
        let view = view(&[("run", StepState::Failed)]);
        let plan = plan_with(
            &flow,
            &view,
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
    fn an_unknown_target_blocks_the_candidate() {
        let flow = flow(json!([{"id": "run", "target": "svc.version"}]));
        let view = view(&[("run", StepState::Failed)]);
        let plan = plan_with(&flow, &view, RunState::Failed, true, &Facts::new(&[]));
        assert!(!plan.eligible);
        assert!(plan.steps[0]
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("unknown service")));
    }

    #[test]
    fn a_missing_journal_record_blocks_the_named_step() {
        let flow = flow(json!([{"id": "run", "target": "svc.version"}]));
        let view = view(&[]);
        let plan = plan_retry(&flow, &view, RunState::Failed, true, Some("run"), |_| {
            Ok(StepFacts {
                effect: Effect::Read,
                idempotent: true,
            })
        });
        assert!(!plan.eligible);
        assert!(plan
            .reason
            .as_deref()
            .is_some_and(|reason| reason.contains("no journal record")));
    }

    #[test]
    fn stream_inputs_are_detected_at_any_depth() {
        assert!(holds_stream(&json!({"$stream": "handle"})));
        assert!(holds_stream(&json!({"a": [{"b": {"$stream": "handle"}}]})));
        assert!(!holds_stream(&json!({"a": "$stream"})));
        assert!(!holds_stream(&json!({"a": 1})));
    }
}
