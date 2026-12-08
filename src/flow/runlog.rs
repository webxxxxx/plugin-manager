//! journal 的写入端：追加一条事件并立刻更新 run 投影。
//!
//! 事件先落 journal、再更新视图（[`RunView`]）；视图永远可以从 journal 重放
//! 得到，进程崩在两者之间不会丢状态。`open` 先读 journal（有 snapshot 就从
//! snapshot 起），再接着写。

use std::fmt;

use serde_json::Value;

use crate::platform::clock::iso8601;

use super::event::{preview_text, BlobRef, Event, EventKind, RunQueued};
use super::journal::{Boundary, Error as JournalError, JournalRead, JournalStore, JournalWriter};
use super::run::{apply, NodeView, ProjectionError, RunView};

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

/// 每条外部事件写完后的同步观察者：控制面用它实时推事件。
///
/// 观察者在 `append` 写盘成功后调用，必须短小且不能阻塞（它跑在推进 run 的
/// 那条线程上）。
pub type EventTap = Box<dyn Fn(&Event) + Send>;

/// 一条 run 的 journal 写入端与当前投影。
pub struct RunLog {
    writer: JournalWriter,
    view: RunView,
    run_id: String,
    /// 创建这条 run 的 store；subflow 起子 run 时复用同一份配置。
    store: JournalStore,
    tap: Option<EventTap>,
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
            tap: None,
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
            tap: None,
        })
    }

    /// 订阅这条 run 的外部事件。观察者在 `append` 写盘成功后同步调用，
    /// 必须短小且不能阻塞（它跑在推进 run 的那条线程上）。
    pub fn watch(&mut self, tap: impl Fn(&Event) + Send + 'static) {
        self.tap = Some(Box::new(tap));
    }

    /// 这条 run 所属的 journal store。
    pub fn store(&self) -> &JournalStore {
        &self.store
    }

    /// 追加一条事件：先在视图副本上校验转移，通过后才写 journal。
    ///
    /// 先写后校验会把非法事件永久留在 journal 里；所以顺序是「组装候选事件 →
    /// 在副本上 apply → 写盘 → 用候选视图替换」。
    ///
    /// 大输出在这里统一投影：`NodeSucceeded` / `RunSucceeded` 的 `output`
    /// 序列化后超过 `flow_output_inline_bytes` 时先写成 run 的 blob，事件只留
    /// `blob` 引用 + 8 KiB preview。引擎、控制动作、子流/递归/cache 都经过
    /// 这个入口，所以投影只有这一处。
    pub fn append(&mut self, kind: EventKind, epoch_ms: u64) -> Result<Event, LogError> {
        let kind = project(
            kind,
            &self.store,
            &self.run_id,
            self.store.output_inline_bytes(),
        )?;
        let seq = self.writer.next_seq();
        let candidate = Event::new(seq, iso8601(epoch_ms), self.run_id.clone(), kind.clone());
        let mut next_view = self.view.clone();
        apply(&mut next_view, &candidate)?;
        let event = self.writer.append(kind, epoch_ms)?;
        debug_assert_eq!(event, candidate);
        self.view = next_view;
        if let Some(tap) = &self.tap {
            tap(&event);
        }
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

/// `RunView` 的重放入口，测试与恢复共用。
pub fn replay(store: &JournalStore, run_id: &str) -> Result<RunView, LogError> {
    rebuild(&store.read(run_id)?)
}

/// 节点投影的完整输出：内联值原样用，blob 引用从 run 的 blob 目录读回。
///
/// 恢复（seed）与 human 输出映射都必须拿完整值；读不到时返回错误，调用方
/// fail closed，不能把 preview 当输出继续跑。
pub fn resolved_node_output(
    store: &JournalStore,
    run: &str,
    node: &NodeView,
) -> Result<Value, JournalError> {
    resolve_output(store, run, node.output.as_ref(), node.blob.as_ref())
}

/// run 投影的完整输出（子流 reply、恢复入口共用）。
pub fn resolved_run_output(store: &JournalStore, view: &RunView) -> Result<Value, JournalError> {
    resolve_output(
        store,
        &view.run_id,
        view.output.as_ref(),
        view.blob.as_ref(),
    )
}

fn resolve_output(
    store: &JournalStore,
    run: &str,
    inline: Option<&Value>,
    blob: Option<&BlobRef>,
) -> Result<Value, JournalError> {
    match blob {
        Some(blob) => store.read_blob_value(run, blob),
        None => Ok(inline.cloned().unwrap_or(Value::Null)),
    }
}

/// 输出投影：超过内联上限就写 blob，返回引用与 preview；未超限返回 `None`
/// 表示继续内联。序列化只做一次，preview 从同一份字节里截。
fn project(
    kind: EventKind,
    store: &JournalStore,
    run: &str,
    inline_bytes: usize,
) -> Result<EventKind, LogError> {
    match kind {
        EventKind::NodeSucceeded(mut succeeded) => {
            if let Some(output) = succeeded.output.take() {
                match project_output(store, run, inline_bytes, &output)? {
                    Some((blob, preview)) => {
                        succeeded.blob = Some(blob);
                        succeeded.preview = Some(preview);
                    }
                    None => succeeded.output = Some(output),
                }
            }
            Ok(EventKind::NodeSucceeded(succeeded))
        }
        EventKind::RunSucceeded(mut succeeded) => {
            if let Some(output) = succeeded.output.take() {
                match project_output(store, run, inline_bytes, &output)? {
                    Some((blob, preview)) => {
                        succeeded.blob = Some(blob);
                        succeeded.preview = Some(preview);
                    }
                    None => succeeded.output = Some(output),
                }
            }
            Ok(EventKind::RunSucceeded(succeeded))
        }
        other => Ok(other),
    }
}

fn project_output(
    store: &JournalStore,
    run: &str,
    inline_bytes: usize,
    value: &Value,
) -> Result<Option<(BlobRef, String)>, LogError> {
    let bytes = serde_json::to_vec(value)
        .map_err(|error| LogError::Corrupt(format!("输出无法序列化: {error}")))?;
    if inline_bytes != 0 && bytes.len() <= inline_bytes {
        return Ok(None);
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| LogError::Corrupt(format!("输出不是 UTF-8 JSON: {error}")))?;
    let id = store.put_blob(run, &bytes)?;
    Ok(Some((
        BlobRef {
            id,
            bytes: bytes.len(),
        },
        preview_text(text),
    )))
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
