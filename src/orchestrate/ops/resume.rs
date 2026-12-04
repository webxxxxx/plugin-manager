//! Resume policy: which steps a chosen-step resume re-runs (#555).
//!
//! The checkpoint seeding and the effect gate must agree on one set. If the
//! gate checked less than the scheduler runs, a non-idempotent write could be
//! re-executed without `force`.

use std::collections::BTreeSet;

use crate::orchestrate::model::run::StepState;
use crate::orchestrate::model::Flow;
use crate::orchestrate::ops::checkpoint::Checkpoint;

/// The steps a resume from `from` will execute in the new run.
///
/// `from` and every transitive `needs` descendant always run again. A step
/// outside that closure is inherited only when its checkpoint recorded a
/// success; everything else (failed, running, cancelled, skipped, or never
/// persisted) stays pending and is dispatched again.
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

/// `from` plus every step that needs it, transitively. This is the serial
/// tail of a resume; parallel siblings are handled by [`rerun_steps`].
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
}
