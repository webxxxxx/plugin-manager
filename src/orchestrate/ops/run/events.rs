//! Step event acceptance (#523).

use super::*;
use crate::orchestrate::model::run::StepEvent;
use crate::orchestrate::ops::calls::{
    StepEventMsg, MAX_RUN_EVENT_BYTES, MAX_STEP_EVENTS, MAX_STEP_EVENT_BYTES,
};

impl ActiveRun {
    /// Accept one event the carrier sent while the attempt was in flight. A
    /// stale attempt (timeout/cancel/retry already moved on) is dropped. The
    /// caps are the record budget: overflow is counted, never a failure.
    pub(crate) fn apply_event(&mut self, event: StepEventMsg, now: Now) {
        let Some(step) = self.steps.get(&event.step) else {
            return;
        };
        // A loop item reports its own per-item attempt (#582); a one-shot step
        // reports the step attempt. Accept the event when either names a live
        // dispatch, and drop it once that dispatch has settled or retried.
        let live = step.state == StepState::Running
            && (step.attempts == event.attempt
                || step.loop_state.as_ref().is_some_and(|state| {
                    state
                        .inflight
                        .iter()
                        .any(|index| state.attempts[*index] == event.attempt)
                }));
        if !live {
            return;
        }
        let record_index = step.record_index;
        let (seq, started_mono_ms, step_bytes) =
            (step.event_seq, step.started_mono_ms, step.event_bytes);
        let full = self.record.steps[record_index].events.len() >= MAX_STEP_EVENTS
            || step_bytes.saturating_add(event.bytes) > MAX_STEP_EVENT_BYTES
            || self.event_bytes.saturating_add(event.bytes) > MAX_RUN_EVENT_BYTES;
        if full {
            if let Some(step) = self.steps.get(&event.step) {
                step.tally.drop_one();
            }
            return;
        }
        let at_ms = now
            .mono_ms
            .saturating_sub(started_mono_ms.unwrap_or(now.mono_ms));
        self.record.steps[record_index].events.push(StepEvent {
            seq,
            attempt: event.attempt,
            at_ms,
            kind: event.kind.as_str().to_string(),
            data: settle::preview_text(&event.json),
            bytes: event.bytes,
        });
        self.event_bytes = self.event_bytes.saturating_add(event.bytes);
        if let Some(step) = self.steps.get_mut(&event.step) {
            step.event_seq += 1;
            step.event_bytes = step.event_bytes.saturating_add(event.bytes);
        }
    }
}
