//! journal 的写入端：追加一条事件并立刻更新 run 投影。
//!
//! 事件先落 journal、再更新视图（[`RunView`]）；视图永远可以从 journal 重放
//! 得到，进程崩在两者之间不会丢状态。`open` 先读 journal（有 snapshot 就从
//! snapshot 起），再接着写。

use std::fmt;

use super::event::{Event, EventKind, RunPaused, RunQueued};
use super::journal::{Error as JournalError, JournalRead, JournalStore, JournalWriter};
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
}

impl RunLog {
    /// 新建一条 run：先写 `run.queued`，视图随之建立。
    pub fn create(
        store: &JournalStore,
        run_id: &str,
        queued: RunQueued,
        epoch_ms: u64,
    ) -> Result<RunLog, LogError> {
        let mut writer = store.writer(run_id)?;
        let event = writer.append(EventKind::RunQueued(queued), epoch_ms)?;
        let view = RunView::begin(&event)?;
        Ok(RunLog { writer, view })
    }

    /// 打开已有 run：读 journal（或 snapshot）重建视图，再接着写。
    pub fn open(store: &JournalStore, run_id: &str) -> Result<RunLog, LogError> {
        let read = store.read(run_id)?;
        let view = rebuild(&read)?;
        let writer = store.writer(run_id)?;
        Ok(RunLog { writer, view })
    }

    /// 追加一条事件，成功后立即更新投影。
    pub fn append(&mut self, kind: EventKind, epoch_ms: u64) -> Result<Event, LogError> {
        let event = self.writer.append(kind, epoch_ms)?;
        apply(&mut self.view, &event)?;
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

    pub fn view(&self) -> &RunView {
        &self.view
    }

    pub fn into_view(self) -> RunView {
        self.view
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
fn rebuild(read: &JournalRead) -> Result<RunView, LogError> {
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
