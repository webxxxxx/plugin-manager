//! run 的一次推进：从 seed 重放已结算节点，一路跑到下一次暂停或终态。
//!
//! `drive` 把 run 收口到 `running` 之后调用这里；journal 上限的 pause/fail
//! 也在同一条路径上收口（`result.paused` / `result.halted`）。拆成独立文件是
//! 为了不让 `engine/mod.rs` 继续膨胀（size-lint 的行数预算）。

use std::collections::BTreeMap;

use serde_json::Value;

use super::{
    seed_for_prefix, CapabilityRouter, Drive, Engine, EngineError, Frame, GraphResult, Prepared,
    Terminal,
};
use crate::flow::binding::ResolvedBinding;
use crate::flow::compile::Plan;
use crate::flow::doc::FlowDoc;
use crate::flow::run::{RunError, RunView};
use crate::flow::runlog::RunLog;

/// 起跑到下一次暂停或终态；调用前 run 必须是 `running`。
pub(super) fn execute<R: CapabilityRouter>(
    log: &mut RunLog,
    doc: &FlowDoc,
    plan: &Plan,
    router: &mut R,
    env: &mut Drive<'_>,
    resolved: BTreeMap<String, ResolvedBinding>,
    prepared: Prepared,
) -> Result<RunView, EngineError> {
    let frame = Frame {
        run_id: log.view().run_id.clone(),
        input: log.view().input.clone().unwrap_or(Value::Null),
        params: log
            .view()
            .params
            .clone()
            .unwrap_or_else(|| Value::Object(Default::default())),
        consts: doc.constants.clone(),
        item: None,
        index: None,
        state: None,
        frame: None,
        result: None,
        child: None,
    };
    let run_deadline = env.deadline_ms;
    let mut engine = Engine {
        log,
        router,
        clock: env.clock,
        cache: env.cache,
        catalog: env.catalog,
        resolved,
        recursion: env.recursion.clone(),
        event_prefix: None,
        cancel: env.cancel.clone(),
        pause_token: env.pause.clone(),
        eval_limits: env.eval,
        recursion_max_depth: env.recursion_max_depth,
        deadline_ms: env.deadline_ms,
        is_root: env.is_root,
        revision: plan.hash.clone(),
    };
    let seed = seed_for_prefix(engine.log.view(), None, engine.log.store())?;
    let result = match engine.run_graph(
        doc,
        &prepared,
        &doc.graph,
        &plan.order,
        &frame,
        &BTreeMap::new(),
        &seed,
    ) {
        Ok(result) => result,
        Err(EngineError::Cancelled) => {
            let timed_out = run_deadline.is_some_and(|deadline| engine.clock.now_ms() >= deadline);
            let reason = if timed_out { "timeout" } else { "cancelled" };
            // 取消也是终态：与显式 cancel 同一条路径，输出保留策略照样生效。
            return super::cancel(engine.log, Some(reason.into()), engine.clock.now_ms());
        }
        Err(error) => return Err(error),
    };
    if result.paused {
        return Ok(engine.log.view().clone());
    }
    if result.parked {
        return Ok(engine.log.view().clone());
    }
    // journal 上限判死：当前图已经展开（region/subflow 的包装节点都结算了），
    // 这时写 run.failed 才不会被「还有 in-flight」的投影校验拒绝。
    if let Some(error) = result.halted {
        engine.finish(Terminal::Failed(error))?;
        return Ok(engine.log.view().clone());
    }
    let terminal = match &result.error {
        Some(error) => Terminal::Failed(error.clone()),
        None => match output_of(doc, &result) {
            Ok(output) => Terminal::Succeeded {
                output,
                partial: result.partial,
            },
            Err(error) => Terminal::Failed(error),
        },
    };
    engine.finish(terminal)?;
    Ok(engine.log.view().clone())
}

/// run 的输出：`interface.capability.output` 指定的回复节点，否则取 body sink。
fn output_of(doc: &FlowDoc, result: &GraphResult) -> Result<Value, RunError> {
    if let Some(entry) = &doc.interface.capability {
        if let Some(id) = &entry.output {
            return result.values.get(id).cloned().ok_or_else(|| RunError {
                class: "implementation_error".into(),
                detail: format!("回复节点 {id} 没有成功输出"),
            });
        }
    }
    Ok(result.sinks.clone())
}
