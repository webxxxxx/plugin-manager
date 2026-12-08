//! journal 的写入端：追加一条事件并立刻更新 run 投影。
//!
//! 事件先落 journal、再更新视图（[`RunView`]）；视图永远可以从 journal 重放
//! 得到，进程崩在两者之间不会丢状态。`open` 先读 journal（有 snapshot 就从
//! snapshot 起），再接着写。

use std::fmt;

use crate::platform::clock::iso8601;

use super::event::{Event, EventKind, RunPaused, RunQueued};
use super::journal::{Boundary, Error as JournalError, JournalRead, JournalStore, JournalWriter};
use super::run::{apply, PauseReason, ProjectionError, RunStatus, RunView};

/// journal 写入与投影错误的合并类型。
pub enum LogError {
    Journal(JournalError),
    Projection(ProjectionError),
    /// snapshot 里存的状态不是 `RunView`。
    Corrupt(String),
}

impl fmt::Display for LogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LogError::Journal(error) => write!(formatter, "{error}"),
            LogError::Projection(error) => write!(formatter, "{error}"),
            LogError::Corrupt(detail) => formatter.write_str(detail),
        }
    }
}

impl fmt::Debug for LogError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl std::error::Error for LogError {}

impl From<JournalError> for LogError {
    fn from(error: JournalError) -> LogError {
        LogError::Journal(error)
    }
}

impl From<ProjectionError> for LogError {
    fn from(error: ProjectionError) -> LogError {
        LogError::Projection(error)
    }
}

/// 一条 run 的 journal 写入端与当前投影。
pub struct RunLog {
    writer: JournalWriter,
    view: RunView,
    run_id: String,
    /// 创建这条 run 的 store；subflow 起子 run 时复用同一份配置。
    store: JournalStore,
}

impl RunLog {
    /// 新建一条 run：先确认 run id 还没用过，再写 `run.queued`。
    pub fn create(
        store: &JournalStore,
        run_id: &str,
        queued: RunQueued,
        epoch_ms: u64,
    ) -> Result<RunLog, LogError> {
        match store.read(run_id) {
            Ok(_) => {
                return Err(LogError::Corrupt(format!("run {run_id} 已经存在")));
            }
            Err(JournalError::NotFound(_)) => {}
            Err(error) => return Err(LogError::Journal(error)),
        }
        let mut writer = store.writer(run_id)?;
        let event = writer.append(EventKind::RunQueued(queued), epoch_ms)?;
        let view = RunView::begin(&event)?;
        Ok(RunLog {
            writer,
            view,
            run_id: run_id.to_string(),
            store: store.clone(),
        })
    }

    /// 打开已有 run：读 journal（或 snapshot）重建视图，再接着写。
    pub fn open(store: &JournalStore, run_id: &str) -> Result<RunLog, LogError> {
        let read = store.read(run_id)?;
        let view = rebuild(&read)?;
        let writer = store.writer(run_id)?;
        Ok(RunLog {
            writer,
            view,
            run_id: run_id.to_string(),
            store: store.clone(),
        })
    }

    /// 这条 run 所属的 journal store。
    pub fn store(&self) -> &JournalStore {
        &self.store
    }

    /// 追加一条事件：先在视图副本上校验转移，通过后才写 journal。
    ///
    /// 先写后校验会把非法事件永久留在 journal 里；所以顺序是「组装候选事件 →
    /// 在副本上 apply → 写盘 → 用候选视图替换」。
    pub fn append(&mut self, kind: EventKind, epoch_ms: u64) -> Result<Event, LogError> {
        let seq = self.writer.next_seq();
        let candidate = Event::new(seq, iso8601(epoch_ms), self.run_id.clone(), kind.clone());
        let mut next_view = self.view.clone();
        apply(&mut next_view, &candidate)?;
        let event = self.writer.append(kind, epoch_ms)?;
        debug_assert_eq!(event, candidate);
        self.view = next_view;
        Ok(event)
    }

    /// 把截至现在的强制事件落盘；外部可见动作（返回 run id、ack）之前必须调用。
    pub fn commit(&mut self) -> Result<(), LogError> {
        self.writer.commit()?;
        Ok(())
    }

    /// 把当前视图写成 snapshot；返回它折叠到的 seq。
    pub fn snapshot(&mut self, epoch_ms: u64) -> Result<u64, LogError> {
        let state = serde_json::to_value(&self.view)
            .map_err(|error| LogError::Corrupt(format!("视图无法序列化: {error}")))?;
        Ok(self.writer.snapshot(&state, epoch_ms)?)
    }

    /// 到达安全边界：没超限返回 `Continue`；超限按配置 compact / pause / fail。
    /// compact 用的紧凑状态就是当前视图。
    pub fn boundary(&mut self, epoch_ms: u64) -> Result<Boundary, LogError> {
        let state = serde_json::to_value(&self.view)
            .map_err(|error| LogError::Corrupt(format!("视图无法序列化: {error}")))?;
        let boundary = self.writer.boundary(Some(&state), epoch_ms)?;
        if matches!(boundary, Boundary::Compacted { .. }) {
            // compact 在 journal 里追加了一条 `journal.truncated`；它是内部事件，
            // 视图不消费内容，但 seq 必须跟上，否则下一条 append 会对不上。
            self.view.last_seq = self.writer.next_seq() - 1;
        }
        Ok(boundary)
    }

    pub fn view(&self) -> &RunView {
        &self.view
    }
}

/// boot 时的恢复：还在 `running` 的 run 一定经历过进程退出，转入
/// `paused(interrupted)`；已经终态或已暂停的 run 原样返回。
pub fn recover(store: &JournalStore, run_id: &str, epoch_ms: u64) -> Result<RunView, LogError> {
    let mut log = RunLog::open(store, run_id)?;
    if log.view().status == RunStatus::Running {
        log.append(
            EventKind::RunPaused(RunPaused {
                reason: PauseReason::Interrupted,
                wait_id: None,
                form: None,
                deadline: None,
            }),
            epoch_ms,
        )?;
        log.commit()?;
    }
    Ok(log.view().clone())
}

/// `RunView` 的重放入口，测试与恢复共用。
pub fn replay(store: &JournalStore, run_id: &str) -> Result<RunView, LogError> {
    rebuild(&store.read(run_id)?)
}

/// 从读取结果重建视图：有 snapshot 就从 snapshot 起，否则从 `run.queued` 起。
pub(crate) fn rebuild(read: &JournalRead) -> Result<RunView, LogError> {
    let mut view = match &read.snapshot {
        Some(snapshot) => serde_json::from_value::<RunView>(snapshot.state.clone())
            .map_err(|error| LogError::Corrupt(format!("snapshot 不是 RunView: {error}")))?,
        None => {
            let first = read
                .events
                .first()
                .ok_or(LogError::Corrupt("journal 里没有 run.queued".into()))?;
            RunView::begin(first)?
        }
    };
    let start = if read.snapshot.is_some() { 0 } else { 1 };
    let skip = read
        .snapshot
        .as_ref()
        .map(|snapshot| snapshot.seq)
        .unwrap_or(0);
    for event in read.events.iter().skip(start) {
        if event.seq > skip {
            apply(&mut view, event)?;
        }
    }
    Ok(view)
}
