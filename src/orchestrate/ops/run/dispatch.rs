//! Step dispatch: build the completion and event sinks, then one call out.
//!
//! Kept beside `run` so the file stays inside the source budget.

use std::sync::atomic::Ordering;

use super::stream::StreamState;
use super::*;
use crate::kernel::contract::{Event, EventKind, EventSink};
use crate::orchestrate::model::step::{Stream, Target};
use crate::orchestrate::ops::calls::{StepEventMsg, MAX_EVENT_QUEUE_BYTES, MAX_SINGLE_EVENT_BYTES};

/// 一次调度的只读快照：caller 取一次，`dispatch` 逐项复用。
///
/// loop 路径一个调度 pass 只构造一次，避免每个 item 重新查 step、
/// clone `service`/`capability` 与 stream policy。
pub(super) struct DispatchPlan {
    pub(super) target: Target,
    pub(super) cache_enabled: bool,
    pub(super) repeat_declared: bool,
    pub(super) timeout_secs: Option<u64>,
    pub(super) stream: Option<Stream>,
}

impl ActiveRun {
    /// 从一步的定义构造快照；值节点（无 target）返回 `None`。
    pub(super) fn plan_for(&self, step: &Step) -> Option<DispatchPlan> {
        Some(DispatchPlan {
            target: step.target.clone()?,
            cache_enabled: step.cache
                && step.stream.is_none()
                && self.record.resumed_from.is_none(),
            repeat_declared: step.repeat.is_some(),
            timeout_secs: step.timeout_secs,
            stream: step.stream.clone(),
        })
    }

    pub(super) fn dispatch_plan(&self, id: &str) -> Option<DispatchPlan> {
        self.plan_for(self.flow.step(id)?)
    }

    /// 这次派发在父 step 里的身份（#700）：loop item 用 item，repeat 用轮次，
    /// 其余是普通 step。同一 key 的 child 绑定在子 run 收尾前一直有效。
    fn dispatch_child_key(&self, id: &str, index: Option<usize>) -> ChildKey {
        if let Some(index) = index {
            return ChildKey::Item(index as u64);
        }
        match self
            .steps
            .get(id)
            .and_then(|step| step.repeat_state.as_ref())
        {
            Some(repeat) => ChildKey::Round(u64::from(repeat.rounds) + 1),
            None => ChildKey::Step,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch(
        &mut self,
        id: &str,
        plan: &DispatchPlan,
        facts: TargetFacts,
        item: Option<Value>,
        index: Option<usize>,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
        calls: &mut dyn StepCalls,
    ) -> bool {
        if self.finished {
            return false;
        }
        let input = match self.steps.get(id).and_then(|step| step.fixed_input.clone()) {
            Some(input) => input,
            None => {
                let Some(step) = self.flow.step(id) else {
                    return false;
                };
                match self.eval_value(&step.input, item.as_ref(), index) {
                    Ok(value) => value,
                    Err(error) => {
                        // A loop item's failure must cancel its siblings and name
                        // the item that triggered it (#582 review).
                        self.cancel_loop_inflight(id, env);
                        if let Some(state) = self.steps.get_mut(id) {
                            state.current_index = index;
                        }
                        self.settle_failed(id, eval_failure(error), clock.epoch_ms(), clock, env);
                        return true;
                    }
                }
            }
        };
        // 步骤缓存（#594）：只对只读、无 stream 的步骤生效；命中就当一次
        // 本地完成走正常结算（输出映射、loop item、记录都不变）。
        // 重跑（#593）的 run 绕过缓存：`flow.resume --from` 的语义是「真的再执行
        // 下游」，命中旧缓存会让重跑变成空操作。
        let cache_key = if plan.cache_enabled {
            let version = calls.version(&plan.target.service);
            Some(crate::orchestrate::ops::cache::CacheStore::key(
                &plan.target.service,
                &plan.target.capability,
                &input,
                version.as_deref(),
            ))
        } else {
            None
        };
        if let Some(key) = &cache_key {
            if let Some(reply) = env.cache.get(key) {
                return self.dispatch_cache_hit(id, index, input, reply, now, clock, env);
            }
            if let Some(state) = self.steps.get_mut(id) {
                state.cache_missed = true;
            }
        }
        // 以下才是真实调用：先过每 target 名额（#585），再查 run 预算。
        if target_blocked(env, &plan.target.service) {
            return false;
        }
        if self.budget_steps >= env.budget.max_steps {
            self.fail_run(
                Failure::new(
                    Class::ImplementationError,
                    Retry::Never,
                    format!(
                        "run budget exceeded: flow_max_steps_per_run = {} step calls",
                        env.budget.max_steps
                    ),
                ),
                clock.epoch_ms(),
                env,
            );
            return true;
        }
        // 名额与预算都过了才建 stream 累加器；被挡住的 pass 不付 policy clone。
        let stream = plan.stream.as_ref().map(StreamState::new);
        let timeout = plan
            .timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(facts.default_timeout);
        let attempt = {
            let Some(state) = self.steps.get_mut(id) else {
                return false;
            };
            // 第一轮 repeat：先建运行态，完成回调才知道要走 repeat 路径（#592）。
            if plan.repeat_declared && state.repeat_state.is_none() {
                state.repeat_state = Some(RepeatState {
                    rounds: 0,
                    next_at_ms: None,
                });
            }
            // queue_ms: first time this step leaves the ready queue (#585).
            let record_index = state.record_index;
            if self.record.steps[record_index].queue_ms.is_none() {
                let ready = state.ready_ms;
                self.record.steps[record_index].queue_ms =
                    Some(ready.map_or(0, |ready| now.mono_ms.saturating_sub(ready)));
            }
            state.attempts += 1;
            state.item_attempts += 1;
            state.state = StepState::Running;
            state.current_input = Some(input.clone());
            state.current_index = index;
            state.retry_at_ms = None;
            if state.started_ms.is_none() {
                state.started_ms = Some(clock.epoch_ms());
                state.started_mono_ms = Some(now.mono_ms);
                state.started_at = Some(iso8601(clock.epoch_ms()));
            }
            match index {
                Some(index) => {
                    let Some(loop_state) = state.loop_state.as_mut() else {
                        return false;
                    };
                    loop_state.status[index] = LoopItemStatus::Inflight;
                    loop_state.inflight.insert(index);
                    loop_state.retry_at[index] = None;
                    loop_state.attempts[index]
                }
                None => state.attempts,
            }
        };
        // #692：输入先写 blob，journal 只留引用；幂等键在第一次派发时定下，
        // 恢复重试沿用同一个键（至少一次投递靠它收敛）。
        let idempotency = if facts.idempotent {
            let key = self
                .steps
                .get(id)
                .and_then(|step| step.idempotency.clone())
                .unwrap_or_else(|| match index {
                    Some(index) => format!("{}:{id}#{index}", self.record.id),
                    None => format!("{}:{id}", self.record.id),
                });
            if let Some(step) = self.steps.get_mut(id) {
                step.idempotency = Some(key.clone());
            }
            Some(key)
        } else {
            None
        };
        let Some(input_blob) = self.blob_for(&input, clock.epoch_ms(), env) else {
            return true;
        };
        // 详情页要能按 step 查看输入；这里只留 8 KiB 示意，完整输入仍在
        // journal 的 blob 里（#579）。
        let input_text = serde_json::to_string(&input).unwrap_or_else(|_| "null".into());
        let input_preview = super::settle::preview_text(&input_text);
        if let Some(step) = self.steps.get(id) {
            let index = step.record_index;
            self.record.steps[index].input_preview = Some(input_preview);
        }
        // #700：子流 step 在这次派发前先定下 child run id，并与 attempt/item/round
        // 一起写进 `step.dispatched`；恢复靠它确定性重接，而不是反查历史 child。
        let child_key = self.dispatch_child_key(id, index);
        let round = match child_key {
            ChildKey::Round(round) => Some(round),
            _ => None,
        };
        let composite = calls.is_composite(&plan.target.service);
        let child = match self
            .steps
            .get_mut(id)
            .and_then(|step| step.forced_children.remove(&child_key))
        {
            Some(child) => Some(child),
            None if composite => Some(env.ids.mint()),
            None => None,
        };
        let target_name = format!("{}.{}", plan.target.service, plan.target.capability);
        if !self.record_dispatched(
            id,
            Some(&target_name),
            attempt,
            index.map(|index| index as u64),
            Some(&input_blob),
            idempotency.as_deref(),
            child.as_deref(),
            clock.epoch_ms(),
            env,
        ) {
            // journal 写失败：fail closed，不派发。
            return true;
        }
        if let (Some(child), Some(step)) = (&child, self.steps.get_mut(id)) {
            step.children.insert(child_key, child.clone());
        }
        // A declared stream policy accumulates this attempt's data events; a
        // retry creates a fresh accumulator, so fold restarts from null.
        if let Some(state) = &stream {
            if let Some(step_run) = self.steps.get_mut(id) {
                step_run.stream = Some(state.clone());
            }
        }
        self.budget_steps += 1;
        let run_id = self.record.id.clone();
        let step_id = id.to_string();
        let tx = env.done.clone();
        let tally = self
            .steps
            .get(id)
            .map(|step| step.tally.clone())
            .expect("a dispatched step is known");
        let event_tx = env.events.clone();
        let queue_bytes = env.queue_bytes.clone();
        let sink_stream = stream.clone();
        let event_run = self.record.id.clone();
        let event_step = id.to_string();
        let events: EventSink = Box::new(move |event: Event| {
            let json = match serde_json::to_string(&event.data) {
                Ok(json) => json,
                Err(_) => {
                    tally.drop_one();
                    return;
                }
            };
            let bytes = json.len();
            // The stream accumulator is independent of the record queue: a
            // collect accepts up to its own budget even when the record drops.
            if event.kind == EventKind::Data {
                if let Some(stream) = &sink_stream {
                    stream.push(event.data);
                }
            }
            // One event over the step budget can never fit; the byte budget
            // keeps the in-flight queue small even when every event is near
            // the per-event cap. A failed send (engine behind) is dropped with
            // a count: the record is lossy and must never block the producer.
            if bytes > MAX_SINGLE_EVENT_BYTES {
                tally.drop_one();
                return;
            }
            let queued = queue_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes;
            if queued > MAX_EVENT_QUEUE_BYTES {
                queue_bytes.fetch_sub(bytes, Ordering::Relaxed);
                tally.drop_one();
                return;
            }
            if event_tx
                .try_send(StepEventMsg {
                    run: event_run.clone(),
                    step: event_step.clone(),
                    attempt,
                    kind: event.kind,
                    json,
                    bytes,
                })
                .is_err()
            {
                queue_bytes.fetch_sub(bytes, Ordering::Relaxed);
                tally.drop_one();
            }
        });
        acquire_target(env, &plan.target.service);
        let done: ReplySink = Box::new(move |outcome| {
            let outcome = match outcome {
                Ok(Reply::Value(value)) => Ok(value),
                Err(failure) => Err(failure),
            };
            let _ = tx.send(StepDone {
                run: run_id,
                step: step_id,
                attempt,
                item: index,
                cache_key: cache_key.clone(),
                cached: false,
                outcome,
            });
        });
        let parent = crate::kernel::contract::ParentRef {
            run: self.record.id.clone(),
            step: id.to_string(),
            attempt,
            item: index.map(|index| index as u64),
            round,
            child: child.clone(),
        };
        match calls.invoke(
            &self.record.flow,
            &plan.target.service,
            &plan.target.capability,
            input,
            timeout,
            Some(events),
            Some(parent),
            idempotency.as_deref(),
            done,
        ) {
            Ok(token) => {
                self.in_flight += 1;
                let deadline = clock.now().mono_ms + timeout.as_millis() as u64;
                if let Some(index) = index {
                    if let Some(state) = self
                        .steps
                        .get_mut(id)
                        .and_then(|state| state.loop_state.as_mut())
                    {
                        state.tokens.insert(index, token);
                        state.deadlines.insert(index, deadline);
                    }
                } else if let Some(state) = self.steps.get_mut(id) {
                    state.token = Some(token);
                    state.deadline_ms = Some(deadline);
                }
            }
            Err(error) => {
                release_target(env, &plan.target.service);
                // 调用没送出去：child 没有被创建，别把这次绑定留给恢复（#700）。
                if let Some(step) = self.steps.get_mut(id) {
                    step.children.remove(&child_key);
                }
                let failure = error.into_failure();
                if let Some(index) = index {
                    if let Some(state) = self
                        .steps
                        .get_mut(id)
                        .and_then(|state| state.loop_state.as_mut())
                    {
                        state.inflight.remove(&index);
                    }
                    self.fail_loop_item(id, index, failure, clock.now(), clock, env);
                } else {
                    if let Some(state) = self.steps.get_mut(id) {
                        state.deadline_ms = None;
                    }
                    self.fail_step(id, failure, clock.now(), clock, env);
                }
            }
        }
        true
    }

    /// 缓存命中：按一次「已经完成的调用」结算，不耗预算、不占 target 名额（#594）。
    #[allow(clippy::too_many_arguments)]
    fn dispatch_cache_hit(
        &mut self,
        id: &str,
        index: Option<usize>,
        input: Value,
        reply: Value,
        now: Now,
        clock: &Clock,
        env: &mut RunEnv,
    ) -> bool {
        // 命中不派发：不占 target 名额、不耗预算、不增加 attempts（记录里是 0）。
        let attempt = {
            let Some(state) = self.steps.get_mut(id) else {
                return false;
            };
            state.state = StepState::Running;
            state.cached = true;
            state.current_input = Some(input);
            state.retry_at_ms = None;
            if state.started_ms.is_none() {
                state.started_ms = Some(clock.epoch_ms());
                state.started_mono_ms = Some(now.mono_ms);
                state.started_at = Some(iso8601(clock.epoch_ms()));
            }
            match index {
                Some(index) => {
                    let Some(loop_state) = state.loop_state.as_mut() else {
                        return false;
                    };
                    loop_state.status[index] = LoopItemStatus::Inflight;
                    loop_state.inflight.insert(index);
                    loop_state.retry_at[index] = None;
                    loop_state.attempts[index]
                }
                None => state.attempts,
            }
        };
        self.apply_done(
            StepDone {
                run: self.record.id.clone(),
                step: id.to_string(),
                attempt,
                item: index,
                cache_key: None,
                cached: true,
                outcome: Ok(reply),
            },
            now,
            clock,
            env,
        );
        true
    }
}

/// 该服务进程级的在途计数是否已达上限（#585）；没有条目的服务不限。
pub(super) fn target_blocked(env: &RunEnv, service: &str) -> bool {
    env.target_limits
        .get(service)
        .is_some_and(|limit| env.target_in_flight.get(service).copied().unwrap_or(0) >= *limit)
}

fn acquire_target(env: &mut RunEnv, service: &str) {
    if env.target_limits.contains_key(service) {
        *env.target_in_flight.entry(service.to_string()).or_insert(0) += 1;
    }
}

/// 释放一个名额；计数归零时把条目移出表，空闲的引擎报告空表。
pub(super) fn release_target(env: &mut RunEnv, service: &str) {
    let Some(count) = env.target_in_flight.get_mut(service) else {
        return;
    };
    if *count <= 1 {
        env.target_in_flight.remove(service);
    } else {
        *count -= 1;
    }
}
