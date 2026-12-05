//! Trigger scheduling: arm, fire on the daemon tick, disarm (#499).
//!
//! The schedule is in memory only. A daemon restart or a reload re-arms from
//! the definition, the first fire follows the new plan, and a missed fire is not
//! caught up. A due trigger whose previous run is still queued or running is
//! skipped and written to "flows.log"; different triggers, manual calls and
//! capability calls never skip each other.

use std::sync::Arc;

use serde_json::Value;

use crate::kernel::failure::Failure;
use crate::kernel::projection::TriggerStatus;
use crate::orchestrate::model::run::{RunState, Trigger};
use crate::orchestrate::model::{Flow, TriggerSpec};
use crate::platform::clock::{Clock, Now};
use crate::platform::log::Level;

use super::{log_line, Engine};

/// One armed trigger, with its next fire on the engine's monotonic timeline.
pub(super) struct Armed {
    pub(super) id: String,
    pub(super) spec: TriggerSpec,
    pub(super) next_at_ms: u64,
    pub(super) last_run: Option<u64>,
}

/// The installed triggers of one running flow, plus the admission snapshot the
/// queued runs were built from.
pub(super) struct Schedule {
    pub(super) flow: Arc<Flow>,
    pub(super) binding: Arc<Value>,
    pub(super) triggers: Vec<Armed>,
}

impl Engine {
    /// Install (or reinstall) the triggers of one flow. A changed definition
    /// keeps running runs on their admission snapshot but cancels the queued
    /// runs built from the old one.
    pub fn arm(&mut self, id: &str, flow: Flow, binding: Value, now: Now, clock: &Clock) {
        let changed = self
            .schedules
            .get(id)
            .map(|old| old.binding.as_ref() != &binding)
            .unwrap_or(false);
        if changed {
            self.cancel_queued_of(id, clock);
        }
        let triggers = flow
            .triggers
            .iter()
            .map(|trigger| Armed {
                id: trigger.id.clone(),
                spec: trigger.spec.clone(),
                next_at_ms: first_fire(&trigger.spec, now),
                last_run: None,
            })
            .collect();
        self.schedules.insert(
            id.to_string(),
            Schedule {
                flow: Arc::new(flow),
                binding: Arc::new(binding),
                triggers,
            },
        );
    }

    /// Remove the triggers of one flow and cancel its queued and running runs
    /// (a stop). Returns whether the flow was armed.
    pub fn disarm(&mut self, id: &str, clock: &Clock) -> bool {
        let was_armed = self.schedules.remove(id).is_some();
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| run.record.flow == id)
            .map(|(id, _)| id.clone())
            .collect();
        for run in ids {
            self.cancel(&run, clock);
        }
        was_armed
    }

    pub fn armed_binding(&self, id: &str) -> Option<&Value> {
        self.schedules
            .get(id)
            .map(|schedule| schedule.binding.as_ref())
    }

    pub fn armed_ids(&self) -> Vec<String> {
        self.schedules.keys().cloned().collect()
    }

    /// The nearest trigger deadline, in milliseconds from "now".
    pub fn next_trigger_wait(&self, now: Now) -> Option<u64> {
        self.schedules
            .values()
            .flat_map(|schedule| schedule.triggers.iter())
            .map(|armed| armed.next_at_ms.saturating_sub(now.mono_ms))
            .min()
    }

    /// One status view per armed trigger, with epoch-second times.
    pub fn trigger_views(&self, id: &str, now: Now) -> Option<Vec<TriggerStatus>> {
        let schedule = self.schedules.get(id)?;
        Some(
            schedule
                .triggers
                .iter()
                .map(|armed| TriggerStatus {
                    id: armed.id.clone(),
                    kind: armed.spec.kind().to_string(),
                    next_at: Some(epoch_at(now, armed.next_at_ms)),
                    last_run: armed.last_run,
                })
                .collect(),
        )
    }

    /// Create one manual run. The run is queued; the caller reports queued and
    /// the engine admits it on a later tick.
    pub fn submit_manual(
        &mut self,
        service: &str,
        flow: Flow,
        binding: Value,
        input: Value,
        clock: &Clock,
    ) -> Result<String, Failure> {
        self.submit(
            service.to_string(),
            flow,
            binding,
            input,
            Trigger::Manual {
                source: "manual".into(),
            },
            None,
            clock,
        )
    }

    /// Fire every trigger whose deadline has passed. Called once per engine
    /// tick, after step completions and before admission.
    pub(super) fn fire_triggers(&mut self, now: Now, clock: &Clock) {
        let mut due = Vec::new();
        for (flow_id, schedule) in &self.schedules {
            for (index, armed) in schedule.triggers.iter().enumerate() {
                if armed.next_at_ms <= now.mono_ms {
                    due.push((flow_id.clone(), index));
                }
            }
        }
        for (flow_id, index) in due {
            let Some(schedule) = self.schedules.get(&flow_id) else {
                continue;
            };
            let Some(armed) = schedule.triggers.get(index) else {
                continue;
            };
            let trigger_id = armed.id.clone();
            let spec = armed.spec.clone();
            let flow = schedule.flow.clone();
            let binding = schedule.binding.clone();
            let record = Trigger::Timer {
                schedule: trigger_id.clone(),
            };
            let mut started = false;
            let overlap = self
                .runs
                .values()
                .any(|run| run.record.flow == flow_id && run.record.trigger == record);
            if overlap {
                log_line(
                    &mut self.log,
                    clock.epoch_ms(),
                    Level::Warn,
                    &format!(
                        "trigger {trigger_id} on {flow_id} skipped: the previous run is still active"
                    ),
                );
            } else {
                match self.submit_shared(
                    flow_id.clone(),
                    flow,
                    binding,
                    Value::Object(Default::default()),
                    record,
                    None,
                    clock,
                ) {
                    Ok(run) => {
                        started = true;
                        log_line(
                            &mut self.log,
                            clock.epoch_ms(),
                            Level::Info,
                            &format!("trigger {trigger_id} on {flow_id} queued run {run}"),
                        );
                    }
                    Err(error) => log_line(
                        &mut self.log,
                        clock.epoch_ms(),
                        Level::Warn,
                        &format!(
                            "trigger {trigger_id} on {flow_id} dropped: {}",
                            error.detail
                        ),
                    ),
                }
            }
            if let Some(armed) = self
                .schedules
                .get_mut(&flow_id)
                .and_then(|schedule| schedule.triggers.get_mut(index))
            {
                // No catch-up: the next deadline re-bases on "now".
                armed.next_at_ms = first_fire(&spec, now);
                if started {
                    armed.last_run = Some(now.epoch_secs);
                }
            }
        }
    }

    fn cancel_queued_of(&mut self, flow_id: &str, clock: &Clock) {
        let ids: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, run)| run.record.flow == flow_id && run.record.state == RunState::Queued)
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            self.cancel(&id, clock);
        }
    }
}

/// The first fire of a freshly armed trigger: one full interval later for an
/// interval, the next matching wall-clock minute for cron.
fn first_fire(spec: &TriggerSpec, now: Now) -> u64 {
    match spec {
        TriggerSpec::Interval { every_secs } => now.mono_ms.saturating_add(every_secs * 1000),
        TriggerSpec::Cron(cron) => match cron.next_after(now.epoch_secs) {
            Some(epoch) => mono_at(now, epoch),
            // The loader rejected an expression with no next fire; keep the
            // trigger armed but far enough away that a broken definition cannot
            // spin the event loop.
            None => now.mono_ms.saturating_add(8 * 366 * 86_400 * 1000),
        },
    }
}

fn mono_at(now: Now, epoch_secs: u64) -> u64 {
    now.mono_ms.saturating_add(
        epoch_secs
            .saturating_sub(now.epoch_secs)
            .saturating_mul(1000),
    )
}

/// 未来截止时间投影成 epoch 秒。
///
/// 先按毫秒算完整条时间轴再除一次：分别截断两半（epoch 秒与流逝秒）会让
/// 同一个截止时间在相邻 tick 上在 `T` 与 `T + 1` 之间跳，事件流的快照
/// 去重因此永远失效（#561）。已经到期/过去的截止仍投影成当前秒，保持
/// 「due 的 deadline 不往回走」的旧语义。
fn epoch_at(now: Now, mono_ms: u64) -> u64 {
    if mono_ms <= now.mono_ms {
        return now.epoch_secs;
    }
    let now_epoch_ms = now
        .epoch_secs
        .saturating_mul(1000)
        .saturating_add(u64::from(now.epoch_frac_ms));
    now_epoch_ms.saturating_add(mono_ms - now.mono_ms) / 1000
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_fires_one_full_interval_after_arming() {
        let now = Now::at(10_000, 1_700_000_000);
        let spec = TriggerSpec::Interval { every_secs: 60 };
        assert_eq!(first_fire(&spec, now), 70_000);
    }

    #[test]
    fn a_cron_first_fire_is_the_next_matching_minute() {
        let now = Now::at(10_000, 1_700_000_000);
        let cron =
            crate::orchestrate::model::cron::parse("*/15 * * * *", None).expect("valid cron");
        let spec = TriggerSpec::Cron(cron);
        // 1_700_000_000 is 22:13:20Z; the next quarter hour is 100 s away.
        assert_eq!(first_fire(&spec, now), 110_000);
    }

    #[test]
    fn a_future_deadline_projects_the_same_second_as_now_advances() {
        // #561：同一截止时间在相邻 tick 上必须投影成同一个 epoch 秒。
        let deadline_mono = 110_000u64;
        let base_epoch_ms = 1_700_000_000_500u64;
        let base_mono = 10_000u64;
        let mut seen = std::collections::BTreeSet::new();
        for step in 0..1_000u64 {
            let epoch_ms = base_epoch_ms + step;
            let now = Now {
                mono_ms: base_mono + step,
                epoch_secs: epoch_ms / 1000,
                epoch_frac_ms: (epoch_ms % 1000) as u16,
            };
            seen.insert(epoch_at(now, deadline_mono));
        }
        assert_eq!(
            seen.len(),
            1,
            "epoch_at jitters within one second: {seen:?}"
        );
        assert_eq!(seen.into_iter().next(), Some(1_700_000_100));
    }

    #[test]
    fn an_epoch_in_the_future_extends_the_monotonic_timeline() {
        let now = Now::at(10_000, 1_700_000_000);
        assert_eq!(mono_at(now, 1_700_000_100), 110_000);
        assert_eq!(epoch_at(now, 110_000), 1_700_000_100);
        // A due deadline projects as the current second instead of wrapping.
        assert_eq!(epoch_at(now, 5_000), 1_700_000_000);
    }
}
