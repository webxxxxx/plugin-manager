//! 一条 run 的 journal 接线（#692，[ADR-0055](../../../../docs/adr/0055-flow-journal-is-the-authority.md)）。
//!
//! journal 是 run 的唯一权威；`<run>.json` 只是它的只读投影。这里把 run 生命
//! 周期里的强制事件（ADR-0055 §4）写进 writer，并在每个强制点 `commit`：
//! writer 自己按 `flow_journal_fsync` 决定立即 fsync 还是攒到这次 commit。
//!
//! 写失败必须 fail closed：不派发、不 ack；run 直接进失败终态并留日志。

use serde_json::Value;

use crate::kernel::failure::{Class, Failure, Retry};
use std::sync::Arc;

use crate::orchestrate::model::run::{
    Notification, NotificationState, RunError, RunRecord, RunState, StepState, Trigger,
    PAUSE_INTERRUPTED, PAUSE_JOURNAL_LIMIT,
};
use crate::orchestrate::model::{Flow, RecoveryPolicy};
use crate::orchestrate::ops::journal::{
    Boundary, Error as JournalError, Event, EventKind, JournalRead, JournalStore, JournalWriter,
    RecoveryAction,
};
use crate::orchestrate::ops::log_line;
use crate::orchestrate::ops::store::FileStore;
use crate::platform::clock::{iso8601, Clock, Now};
use crate::platform::log::Level;

use super::{
    eval_failure, ActiveRun, ChildKey, ChildOutcome, ChildSettle, ItemReplay, LoopReplay,
    RecoveredCompletion, RepeatReplay, RepeatState, RetentionSettings, RoundReplay, RunEnv,
};

mod events;
mod recovery;
mod replay;

/// 一条 run 的 journal 写入端。写入失败后 writer 已中毒，调用方必须停下来。
pub(crate) struct RunJournal {
    writer: JournalWriter,
}

impl RunJournal {
    pub(crate) fn open(store: &JournalStore, run: &str) -> Result<RunJournal, JournalError> {
        Ok(RunJournal {
            writer: store.writer(run)?,
        })
    }

    pub(crate) fn append(&mut self, kind: EventKind, now_ms: u64) -> Result<(), JournalError> {
        self.writer.append(kind, now_ms)?;
        Ok(())
    }

    /// 强制点落盘。`event` 模式下强制事件 append 时已经 fsync，这里是空操作；
    /// `tick` 模式下由它保证调用方在 invoke / ack / 外部可见动作之前已经落盘。
    pub(crate) fn commit(&mut self) -> Result<(), JournalError> {
        self.writer.commit()
    }

    pub(crate) fn boundary(
        &mut self,
        state: Option<&Value>,
        now_ms: u64,
    ) -> Result<Boundary, JournalError> {
        self.writer.boundary(state, now_ms)
    }

    pub(crate) fn compact(
        &mut self,
        state: &Value,
        now_ms: u64,
    ) -> Result<(u64, u64), JournalError> {
        self.writer.compact(state, now_ms)
    }
}

/// 把一次调用的输入/输出写进内容寻址 blob，返回 `sha256:` 引用。
///
/// 大对象不进 journal（ADR-0055 §3）：写入失败按 storage 失败处理，调用方
/// fail closed，不能退化成「不带引用的事件」。
pub(crate) fn put_blob(store: &FileStore, value: &Value) -> Result<String, String> {
    let bytes = serde_json::to_vec(value).map_err(|error| format!("encode blob: {error}"))?;
    store
        .put_blob(&bytes)
        .map_err(|error| format!("write blob: {error}"))
}

/// 读回一条 blob；缺失或损坏返回 `None`。
pub(crate) fn read_blob(store: &FileStore, id: &str) -> Option<Value> {
    let bytes = store.read_blob(id)?;
    serde_json::from_slice(&bytes).ok()
}

fn limit_cause(cause: crate::orchestrate::ops::journal::LimitCause) -> &'static str {
    use crate::orchestrate::ops::journal::LimitCause;
    match cause {
        LimitCause::Events => "max_events",
        LimitCause::Bytes => "max_bytes",
    }
}

fn blob_or_fail(
    run: &mut ActiveRun,
    env: &mut RunEnv,
    now_ms: u64,
    value: &Value,
) -> Option<String> {
    match put_blob(env.store, value) {
        Ok(id) => Some(id),
        Err(detail) => {
            run.journal_storage_failed(&detail, now_ms, env);
            None
        }
    }
}

/// 写 `<run>.json` 投影；失败只记日志（journal 仍是权威）。
pub(super) fn save_projection(record: &RunRecord, now_ms: u64, env: &mut RunEnv) {
    if let Err(error) = env.store.save(record) {
        log_line(
            env.log,
            now_ms,
            Level::Error,
            &format!("run {} record write failed: {error}", record.id),
        );
    }
}
