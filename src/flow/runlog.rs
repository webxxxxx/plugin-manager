//! journal 的写入端：追加一条事件并立刻更新 run 投影。
//!
//! 事件先落 journal、再更新视图（[`RunView`]）；视图永远可以从 journal 重放
//! 得到，进程崩在两者之间不会丢状态。`open` 先读 journal（有 snapshot 就从
//! snapshot 起），再接着写。

use std::collections::BTreeSet;
use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::platform::clock::iso8601;

use super::event::{
    preview_text_within, AttemptFinished, AttemptQueued, BlobRef, Event, EventKind, NodeRecovered,
    NodeSucceeded, RecoveryAction, RunQueued, RunSucceeded, WorkUnitOpened, PREVIEW_BYTES,
};
use super::journal::{Boundary, Error as JournalError, JournalRead, JournalStore, JournalWriter};
use super::run::{apply, NodeView, ProjectionError, RunView, VIEW_INLINE_BUDGET_BYTES};
use super::work::{is_work_event, WorkView};

mod batch;
mod changed;
mod started;
/// journal 写入与投影错误的合并类型。
pub enum LogError {
    Journal(JournalError),
    Projection(ProjectionError),
    /// snapshot 里存的状态不是可识别的 `RunView`/`{run,work}`。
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
    work: WorkView,
    /// 视图里现有内联输出的序列化字节数；[`VIEW_INLINE_BUDGET_BYTES`] 是上限。
    inline_bytes: usize,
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
            work: WorkView::default(),
            inline_bytes: 0,
            run_id: run_id.to_string(),
            store: store.clone(),
            tap: None,
        })
    }

    /// 打开已有 run：读 journal（或 snapshot）重建视图，再接着写。
    pub fn open(store: &JournalStore, run_id: &str) -> Result<RunLog, LogError> {
        let read = store.read(run_id)?;
        let (view, work) = rebuild_parts(&read)?;
        let inline_bytes = view.inline_payload_bytes();
        let writer = store.writer(run_id)?;
        Ok(RunLog {
            writer,
            view,
            work,
            inline_bytes,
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
    ///
    /// 内联判断不只看阈值：候选事件还要装进 writer 的 `max_event_bytes`。
    /// 两个配置互相独立（阈值可到 1 MiB，事件上限默认 64 KiB），只按阈值投影
    /// 会写出放不下的事件，writer 拒绝后 run 就卡死了。放不下时改走 blob，
    /// preview 也按同一上限收缩。
    ///
    /// 第三条预算：**整份视图**的内联输出合计不超过
    /// [`VIEW_INLINE_BUDGET_BYTES`]（本机管理帧的一半）。超出的输出即使没到
    /// 单节点内联上限也转 blob——内联输出会原样进 `RunView`，而视图要装进
    /// 1 MiB 的本机管理帧（`GET /api/v1/runs/{id}` 走控制帧）；不设总量预算，
    /// 节点数 × 内联上限就能把帧撑破。#814。
    pub fn append(&mut self, kind: EventKind, epoch_ms: u64) -> Result<Event, LogError> {
        let envelope = Envelope {
            seq: self.writer.next_seq(),
            at: iso8601(epoch_ms),
            run_id: &self.run_id,
            max_event_bytes: self.writer.max_event_bytes(),
        };
        let previous_inline = self.previous_inline_bytes(&kind);
        let view_remaining = VIEW_INLINE_BUDGET_BYTES
            .saturating_sub(self.inline_bytes.saturating_sub(previous_inline));
        let kind = project(
            kind,
            &self.store,
            &self.run_id,
            self.store.output_inline_bytes(),
            view_remaining,
            &envelope,
        )?;
        let candidate = Event::new(
            envelope.seq,
            envelope.at.clone(),
            self.run_id.clone(),
            kind.clone(),
        );
        let mut next_view = self.view.clone();
        apply(&mut next_view, &candidate)?;
        let next_work = if is_work_event(&candidate.kind) {
            let mut work = self.work.clone();
            work.apply(&candidate)?;
            Some(work)
        } else {
            None
        };
        let new_inline = inline_payload_bytes(&candidate.kind);
        let event = self.writer.append(kind, epoch_ms)?;
        debug_assert_eq!(event, candidate);
        self.view = next_view;
        if let Some(work) = next_work {
            self.work = work;
        }
        self.inline_bytes = self.inline_bytes.saturating_sub(previous_inline) + new_inline;
        self.notify(&event);
        Ok(event)
    }

    /// 通知视图观察者一条已落盘事件；观察者跑在写线程上，必须短小。
    fn notify(&self, event: &Event) {
        if let Some(tap) = &self.tap {
            tap(event);
        }
    }

    /// 把截至现在的强制事件落盘；外部可见动作（返回 run id、ack）之前必须调用。
    pub fn commit(&mut self) -> Result<(), LogError> {
        self.writer.commit()?;
        Ok(())
    }

    /// 这条事件会替换掉的旧内联输入/输出字节数：同一节点重试、run 输出重写时，
    /// 旧值已经算在 `inline_bytes` 里，要扣掉再加新值。
    fn previous_inline_bytes(&self, kind: &EventKind) -> usize {
        let node = match kind {
            // node.started 会把节点重置成 Started（旧输入与旧输出都清空），先扣掉旧值。
            EventKind::NodeStarted(started) => {
                return self.view.nodes.get(&started.node).map_or(0, |node| {
                    node.input.as_ref().map_or(0, serialized_len)
                        + node.output.as_ref().map_or(0, serialized_len)
                });
            }
            EventKind::NodeSucceeded(succeeded) => Some(&succeeded.node),
            EventKind::NodeRecovered(recovered) if recovered.action == RecoveryAction::Success => {
                Some(&recovered.node)
            }
            _ => None,
        };
        match node {
            Some(node) => self
                .view
                .nodes
                .get(node)
                .and_then(|node| node.output.as_ref())
                .map_or(0, serialized_len),
            None => match kind {
                EventKind::RunSucceeded(_) => self.view.output.as_ref().map_or(0, serialized_len),
                _ => 0,
            },
        }
    }

    /// 把当前视图写成 snapshot；返回它折叠到的 seq。
    pub fn snapshot(&mut self, epoch_ms: u64) -> Result<u64, LogError> {
        let state = self.state()?;
        Ok(self.writer.snapshot(&state, epoch_ms)?)
    }

    /// 到达安全边界：没超限返回 `Continue`；超限按配置 compact / pause / fail。
    /// compact 用的紧凑状态就是当前视图。
    pub fn boundary(&mut self, epoch_ms: u64) -> Result<Boundary, LogError> {
        let state = self.state()?;
        let (boundary, truncated) = self.writer.boundary(Some(&state), epoch_ms)?;
        if matches!(boundary, Boundary::Compacted { .. }) {
            self.sync_last_seq();
        }
        // 切段写下的 `journal.truncated` 也要通知观察者，否则它们的 seq 停在
        // 切段前，后续事件全部按缺口被拒绝，daemon 的共享视图会永远停在旧值。
        if let Some(event) = &truncated {
            self.notify(event);
        }
        Ok(boundary)
    }

    /// 操作员 compact（#800）：用当前投影写 snapshot、切段、删旧段。
    ///
    /// 只由 `paused(journal_limit)` 的 compact 路径调用：这种 run 的 journal
    /// 里一定有 `run.paused` 事件，所以「没有可删的事件」不是一种状态。
    pub fn compact(&mut self, epoch_ms: u64) -> Result<(), LogError> {
        let state = self.state()?;
        let (_, _, truncated) = self.writer.compact(&state, epoch_ms)?;
        self.sync_last_seq();
        // 同 boundary：compact 写下的 truncated 不能绕过视图观察者。
        if let Some(event) = &truncated {
            self.notify(event);
        }
        Ok(())
    }

    /// 当前投影的序列化状态；snapshot / compact 与边界 compact 共用一份。
    fn state(&self) -> Result<Value, LogError> {
        if self.work.is_empty() {
            serde_json::to_value(&self.view)
                .map_err(|error| LogError::Corrupt(format!("视图无法序列化: {error}")))
        } else {
            serde_json::to_value(SnapshotState {
                run: &self.view,
                work: &self.work,
            })
            .map_err(|error| LogError::Corrupt(format!("工作视图无法序列化: {error}")))
        }
    }

    /// compact 会追加一条 `journal.truncated`：内部事件，视图不消费内容，但
    /// seq 必须跟上，否则下一条 append 会对不上。
    fn sync_last_seq(&mut self) {
        self.view.last_seq = self.writer.next_seq() - 1;
    }

    pub fn view(&self) -> &RunView {
        &self.view
    }

    /// 供 #1186/#1187 的 Worker/activity 接线使用；当前由台账单测覆盖。
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn work(&self) -> &WorkView {
        &self.work
    }

    /// 按当前 journal 的引用回收这条 run 的输出 blob（#801）；返回删除数。
    ///
    /// 只由 prune 路径在 `output.pruned` 落盘之后调用：事件已经声明不再引用，
    /// 这里才动文件。失败不改变 run 状态，由调用方决定记日志还是忽略。
    pub fn gc_blobs(&self) -> Result<usize, LogError> {
        Ok(self.store.gc_run_blobs(&self.run_id)?)
    }
}

/// `RunView` 的重放入口，测试与恢复共用。
pub fn replay(store: &JournalStore, run_id: &str) -> Result<RunView, LogError> {
    rebuild(&store.read(run_id)?)
}

/// 只重放 work 视图；根 WorkUnit 仍由 run 本身表示。
#[cfg_attr(not(test), allow(dead_code))]
pub fn replay_work(store: &JournalStore, run_id: &str) -> Result<WorkView, LogError> {
    Ok(rebuild_parts(&store.read(run_id)?)?.1)
}

/// 用已经读出的一次 journal 重放视图；恢复入口一次读盘同时拿视图与
/// `run.queued.parent`，不重复读 journal。
pub fn project_read(read: &JournalRead) -> Result<RunView, LogError> {
    rebuild(read)
}

/// 读出的 journal 里的 `run.queued.parent`。
///
/// 返回 `Some(None)` 是根 run，`Some(Some(parent))` 是子 run；`None` 表示
/// `run.queued` 已被 compact 折叠进 snapshot（事件区间从 1 之后开始），调用方
/// 需要按 run id 关系兜底。
pub fn queued_parent(read: &JournalRead) -> Option<Option<String>> {
    read.events.iter().find_map(|event| match &event.kind {
        EventKind::RunQueued(queued) => Some(queued.parent.clone()),
        _ => None,
    })
}

/// 子 run id = `<父 run>.<事件>.<attempt>.<flow>`（见 `engine::child_run_id`）；
/// `run.queued` 被 compact 折叠后，用同一 journal 根里现存的 run id 反推父 run。
/// 取最长前缀：多层嵌套时短前缀是祖父。
pub fn parent_by_run_id<'a>(run: &'a str, known: &'a BTreeSet<String>) -> Option<&'a str> {
    run.match_indices('.')
        .map(|(index, _)| &run[..index])
        .filter(|prefix| known.contains(*prefix))
        .max_by_key(|prefix| prefix.len())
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

/// 投影判断用的事件信封：seq、at、run_id 与 writer 的单事件上限。
///
/// 内联阈值（`flow_output_inline_bytes`）可以配得远大于单事件上限（后者默认
/// 64 KiB、可低到 1 字节）。投影必须拿「装进事件后的真实序列化长度」判断，
/// 不能只比输出大小，否则 writer 拒绝后 run 会卡在 journal 不可写。
struct Envelope<'a> {
    seq: u64,
    at: String,
    run_id: &'a str,
    max_event_bytes: usize,
}

#[derive(Serialize)]
struct SnapshotState<'a> {
    run: &'a RunView,
    work: &'a WorkView,
}

impl Envelope<'_> {
    fn fits(&self, kind: &EventKind) -> bool {
        let event = Event::new(
            self.seq,
            self.at.clone(),
            self.run_id.to_string(),
            kind.clone(),
        );
        serde_json::to_vec(&event)
            .map(|line| line.len() <= self.max_event_bytes)
            .unwrap_or(false)
    }
}

/// 输出投影：能内联就内联，否则写 blob 并返回引用 + preview。
///
/// `inline_limit` 是单节点阈值（`0` = 一律 blob）；`view_remaining` 是整份
/// 视图内联预算的剩余额度（`0` = 没有额度，不是不限）。两个 `usize` 的 0
/// 含义相反，参数名必须带着这层语义读。
fn project(
    kind: EventKind,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    view_remaining: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    match kind {
        EventKind::NodeStarted(started) => {
            started::project(started, store, run, inline_limit, view_remaining, envelope)
        }
        EventKind::NodeSucceeded(succeeded) => project_node_succeeded(
            succeeded,
            store,
            run,
            inline_limit,
            view_remaining,
            envelope,
        ),
        EventKind::RunSucceeded(succeeded) => project_run_succeeded(
            succeeded,
            store,
            run,
            inline_limit,
            view_remaining,
            envelope,
        ),
        EventKind::NodeRecovered(recovered) => project_node_recovered(
            recovered,
            store,
            run,
            inline_limit,
            view_remaining,
            envelope,
        ),
        EventKind::WorkUnitOpened(opened) => {
            project_workunit_opened(opened, store, run, inline_limit, envelope)
        }
        EventKind::AttemptQueued(queued) => {
            project_attempt_queued(queued, store, run, inline_limit, envelope)
        }
        EventKind::AttemptFinished(finished) => {
            project_attempt_finished(finished, store, run, inline_limit, envelope)
        }
        EventKind::WorkUnitChanged(changed) => {
            changed::project(changed, store, run, inline_limit, usize::MAX, envelope)
        }
        other => Ok(other),
    }
}

fn project_workunit_opened(
    mut opened: WorkUnitOpened,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    let input = opened.input.take();
    let mut budget = usize::MAX;
    opened.input = started::fit_inline(
        input.clone(),
        store,
        run,
        inline_limit,
        &mut budget,
        &mut opened.input_blob,
        &mut opened.input_preview,
    )?;
    let kind = EventKind::WorkUnitOpened(opened.clone());
    if envelope.fits(&kind) {
        return Ok(kind);
    }
    let mut budget = 0;
    opened.input = started::fit_inline(
        input,
        store,
        run,
        0,
        &mut budget,
        &mut opened.input_blob,
        &mut opened.input_preview,
    )?;
    let kind = EventKind::WorkUnitOpened(opened.clone());
    if envelope.fits(&kind) {
        return Ok(kind);
    }
    opened.input_preview = None;
    Ok(EventKind::WorkUnitOpened(opened))
}

fn project_attempt_queued(
    mut queued: AttemptQueued,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    let input = queued.input.take();
    let mut budget = usize::MAX;
    queued.input = started::fit_inline(
        input.clone(),
        store,
        run,
        inline_limit,
        &mut budget,
        &mut queued.input_blob,
        &mut queued.input_preview,
    )?;
    let kind = EventKind::AttemptQueued(queued.clone());
    if envelope.fits(&kind) {
        return Ok(kind);
    }
    let mut budget = 0;
    queued.input = started::fit_inline(
        input,
        store,
        run,
        0,
        &mut budget,
        &mut queued.input_blob,
        &mut queued.input_preview,
    )?;
    let kind = EventKind::AttemptQueued(queued.clone());
    if envelope.fits(&kind) {
        return Ok(kind);
    }
    queued.input_preview = None;
    Ok(EventKind::AttemptQueued(queued))
}

fn project_attempt_finished(
    mut finished: AttemptFinished,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    let output = finished.output.take();
    let mut budget = usize::MAX;
    finished.output = started::fit_inline(
        output.clone(),
        store,
        run,
        inline_limit,
        &mut budget,
        &mut finished.output_blob,
        &mut finished.output_preview,
    )?;
    let kind = EventKind::AttemptFinished(finished.clone());
    if envelope.fits(&kind) {
        return Ok(kind);
    }
    let mut budget = 0;
    finished.output = started::fit_inline(
        output,
        store,
        run,
        0,
        &mut budget,
        &mut finished.output_blob,
        &mut finished.output_preview,
    )?;
    let kind = EventKind::AttemptFinished(finished.clone());
    if envelope.fits(&kind) {
        return Ok(kind);
    }
    finished.output_preview = None;
    Ok(EventKind::AttemptFinished(finished))
}

fn project_node_succeeded(
    mut succeeded: NodeSucceeded,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    view_remaining: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    let Some(output) = succeeded.output.take() else {
        return Ok(EventKind::NodeSucceeded(succeeded));
    };
    let bytes = serialize(&output)?;
    if inline_limit != 0 && bytes.len() <= inline_limit.min(view_remaining) {
        succeeded.output = Some(output);
        let kind = EventKind::NodeSucceeded(succeeded);
        if envelope.fits(&kind) {
            return Ok(kind);
        }
        let EventKind::NodeSucceeded(mut succeeded) = kind else {
            unreachable!("刚装好的就是 node.succeeded 事件");
        };
        // 内联放不下：完整值已经写成 blob，事件里不能再带一份 output。
        succeeded.output = None;
        return blob_kind(store, run, &bytes, envelope, |blob, preview| {
            let mut candidate = succeeded.clone();
            candidate.blob = Some(blob.clone());
            candidate.preview = preview.map(str::to_string);
            EventKind::NodeSucceeded(candidate)
        });
    }
    blob_kind(store, run, &bytes, envelope, |blob, preview| {
        let mut candidate = succeeded.clone();
        candidate.blob = Some(blob.clone());
        candidate.preview = preview.map(str::to_string);
        EventKind::NodeSucceeded(candidate)
    })
}

fn project_run_succeeded(
    mut succeeded: RunSucceeded,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    view_remaining: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    let Some(output) = succeeded.output.take() else {
        return Ok(EventKind::RunSucceeded(succeeded));
    };
    let bytes = serialize(&output)?;
    if inline_limit != 0 && bytes.len() <= inline_limit.min(view_remaining) {
        succeeded.output = Some(output);
        let kind = EventKind::RunSucceeded(succeeded);
        if envelope.fits(&kind) {
            return Ok(kind);
        }
        let EventKind::RunSucceeded(mut succeeded) = kind else {
            unreachable!("刚装好的就是 run.succeeded 事件");
        };
        succeeded.output = None;
        return blob_kind(store, run, &bytes, envelope, |blob, preview| {
            let mut candidate = succeeded.clone();
            candidate.blob = Some(blob.clone());
            candidate.preview = preview.map(str::to_string);
            EventKind::RunSucceeded(candidate)
        });
    }
    blob_kind(store, run, &bytes, envelope, |blob, preview| {
        let mut candidate = succeeded.clone();
        candidate.blob = Some(blob.clone());
        candidate.preview = preview.map(str::to_string);
        EventKind::RunSucceeded(candidate)
    })
}

fn serialize(value: &Value) -> Result<Vec<u8>, LogError> {
    serde_json::to_vec(value).map_err(|error| LogError::Corrupt(format!("输出无法序列化: {error}")))
}

/// `node.recovered(success)` 也带输出：与 `node.succeeded` 同一套预算。
///
/// 这条事件以前没有 blob/preview 字段、也绕过了投影，server 档的大输出能直接
/// 把视图顶出 1 MiB 帧（#814 复审）。现在超出预算时写 blob，事件只留引用 +
/// preview。
fn project_node_recovered(
    mut recovered: NodeRecovered,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    view_remaining: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    if recovered.action != RecoveryAction::Success {
        return Ok(EventKind::NodeRecovered(recovered));
    }
    let Some(output) = recovered.output.take() else {
        return Ok(EventKind::NodeRecovered(recovered));
    };
    let bytes = serialize(&output)?;
    if inline_limit != 0 && bytes.len() <= inline_limit.min(view_remaining) {
        recovered.output = Some(output);
        let kind = EventKind::NodeRecovered(recovered);
        if envelope.fits(&kind) {
            return Ok(kind);
        }
        let EventKind::NodeRecovered(mut recovered) = kind else {
            unreachable!("刚装好的就是 node.recovered 事件");
        };
        recovered.output = None;
        return blob_kind(store, run, &bytes, envelope, |blob, preview| {
            let mut candidate = recovered.clone();
            candidate.blob = Some(blob.clone());
            candidate.preview = preview.map(str::to_string);
            EventKind::NodeRecovered(candidate)
        });
    }
    blob_kind(store, run, &bytes, envelope, |blob, preview| {
        let mut candidate = recovered.clone();
        candidate.blob = Some(blob.clone());
        candidate.preview = preview.map(str::to_string);
        EventKind::NodeRecovered(candidate)
    })
}

/// 事件里内联输出的序列化字节数；blob 投影的事件是 0。
fn inline_payload_bytes(kind: &EventKind) -> usize {
    match kind {
        EventKind::NodeStarted(started) => started.input.as_ref().map_or(0, serialized_len),
        EventKind::NodeSucceeded(succeeded) => succeeded.output.as_ref().map_or(0, serialized_len),
        EventKind::RunSucceeded(succeeded) => succeeded.output.as_ref().map_or(0, serialized_len),
        EventKind::NodeRecovered(recovered) => recovered.output.as_ref().map_or(0, serialized_len),
        _ => 0,
    }
}

/// 输出值的序列化字节数；序列化失败按 0 计（与 `project` 的失败路径分开）。
fn serialized_len(value: &Value) -> usize {
    serde_json::to_vec(value).map_or(0, |bytes| bytes.len())
}

/// 把序列化后的输出写成 blob，并按事件上限收缩 preview，直到整条事件放得下。
///
/// preview 是 JSON 文本的前缀，装进事件会被再转义一次（引号、反斜杠变两
/// 字节），所以不能按固定 8 KiB 硬算。这里从 8 KiB 起对半缩；`end == 0` 仍放
/// 不下说明信封本身超过上限，交给 writer 按 `EventTooLarge` 拒绝。
fn blob_kind(
    store: &JournalStore,
    run: &str,
    bytes: &[u8],
    envelope: &Envelope<'_>,
    mut make: impl FnMut(&BlobRef, Option<&str>) -> EventKind,
) -> Result<EventKind, LogError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|error| LogError::Corrupt(format!("输出不是 UTF-8 JSON: {error}")))?;
    let id = store.put_blob(run, bytes)?;
    let blob = BlobRef {
        id,
        bytes: bytes.len(),
    };
    let mut end = PREVIEW_BYTES.min(text.len());
    loop {
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        let preview = (end > 0).then(|| preview_text_within(text, end));
        let kind = make(&blob, preview.as_deref());
        if end == 0 || envelope.fits(&kind) {
            return Ok(kind);
        }
        end /= 2;
    }
}

/// 从读取结果重建视图：有 snapshot 就从 snapshot 起，否则从 `run.queued` 起。
pub(crate) fn rebuild(read: &JournalRead) -> Result<RunView, LogError> {
    Ok(rebuild_parts(read)?.0)
}

/// 同时重放 RunView 和 WorkView；旧 snapshot 的 state 仍是单个 RunView。
pub(crate) fn rebuild_parts(read: &JournalRead) -> Result<(RunView, WorkView), LogError> {
    let (mut view, mut work) = match &read.snapshot {
        Some(snapshot) => decode_snapshot_state(snapshot.state.clone())?,
        None => {
            let first = read
                .events
                .first()
                .ok_or(LogError::Corrupt("journal 里没有 run.queued".into()))?;
            (RunView::begin(first)?, WorkView::default())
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
            work.apply(event)?;
        }
    }
    Ok((view, work))
}

fn decode_snapshot_state(state: Value) -> Result<(RunView, WorkView), LogError> {
    if let Some(object) = state.as_object() {
        if object.len() == 2 && object.contains_key("run") && object.contains_key("work") {
            let run =
                serde_json::from_value::<RunView>(object["run"].clone()).map_err(|error| {
                    LogError::Corrupt(format!("snapshot.run 不是 RunView: {error}"))
                })?;
            let work =
                serde_json::from_value::<WorkView>(object["work"].clone()).map_err(|error| {
                    LogError::Corrupt(format!("snapshot.work 不是 WorkView: {error}"))
                })?;
            return Ok((run, work));
        }
    }
    let run = serde_json::from_value::<RunView>(state)
        .map_err(|error| LogError::Corrupt(format!("snapshot 不是 RunView: {error}")))?;
    Ok((run, WorkView::default()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::event::{
        NodeRecovered, NodeStarted, NodeSucceeded, RunPaused, RunQueued, RunSucceeded,
    };
    use crate::flow::journal::JournalConfig;
    use crate::flow::run::{NodeState, PauseReason};
    use crate::platform::test_support::TempDir;

    const AT: u64 = 1_700_000_000_000;

    fn store(dir: &TempDir) -> JournalStore {
        JournalStore::new(
            dir.path(),
            JournalConfig {
                output_inline_bytes: 1024 * 1024,
                ..JournalConfig::default()
            },
        )
    }

    fn queued() -> RunQueued {
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: None,
            params: None,
            trigger: None,
            bindings: None,
            parent: None,
        }
    }

    fn succeed(log: &mut RunLog, node: &str, bytes: usize) {
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: node.into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("node.started");
        log.append(
            EventKind::NodeSucceeded(NodeSucceeded {
                node: node.into(),
                attempt: 1,
                output: Some(serde_json::json!({"pad": "x".repeat(bytes)})),
                blob: None,
                preview: None,
                cached: false,
            }),
            AT,
        )
        .expect("node.succeeded");
    }

    /// 派发上下文和输入走同一套预算（#913）：小的一起内联，大的那份转 blob，
    /// 视图里 `frame` 变成 `None` 但保留 blob 引用与预览。
    #[test]
    fn the_dispatch_context_is_inlined_or_spilled_like_the_input() {
        let dir = TempDir::new();
        let store = store(&dir);
        let mut log = RunLog::create(&store, "run-1", queued(), AT).expect("create");
        log.append(EventKind::RunStarted, AT).expect("run.started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "small".into(),
                attempt: 1,
                admission: None,
                input: Some(serde_json::json!({"a": 1})),
                input_blob: None,
                input_preview: None,
                frame: Some(serde_json::json!({"item": 3, "index": 0})),
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("node.started");
        let node = &log.view().nodes["small"];
        assert_eq!(node.input, Some(serde_json::json!({"a": 1})));
        assert_eq!(node.frame, Some(serde_json::json!({"item": 3, "index": 0})));

        // `numbers` 那种迭代输入会到几 MB：超过单节点内联上限就写 blob。
        let big = serde_json::json!({"text": "x".repeat(2 * 1024 * 1024)});
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "big".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: Some(big.clone()),
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("node.started");
        let node = &log.view().nodes["big"];
        assert!(node.frame.is_none(), "大上下文应转 blob");
        let blob = node.frame_blob.clone().expect("blob");
        assert!(node.frame_preview.as_ref().is_some_and(|p| !p.is_empty()));
        assert_eq!(store.read_blob_value("run-1", &blob).expect("读回"), big);
    }

    /// 单个输出没到内联上限，但视图总量超预算：后面的转 blob，重开接上账。
    #[test]
    fn the_view_inline_budget_spills_to_blobs_and_reopens_with_the_same_account() {
        let dir = TempDir::new();
        let store = store(&dir);
        let mut log = RunLog::create(&store, "run-1", queued(), AT).expect("create");
        log.append(EventKind::RunStarted, AT).expect("run.started");
        // 每个输出 20 KiB：没到内联上限（1 MiB）也没到单事件上限（64 KiB），
        // 但 30 个加起来 600 KiB，超过视图总预算（512 KiB）。
        for index in 0..30 {
            succeed(&mut log, &format!("n{index}"), 20 * 1024);
        }
        assert!(log.view().nodes["n0"].output.is_some(), "第一个输出应内联");
        assert!(
            log.view().nodes["n29"].blob.is_some(),
            "n29 超过视图总预算，应转 blob"
        );
        assert!(log.view().inline_payload_bytes() <= VIEW_INLINE_BUDGET_BYTES);

        // 转 blob 不丢数据：完整值能读回。
        let blob = log.view().nodes["n29"].blob.clone().expect("n29 blob");
        let value = store.read_blob_value("run-1", &blob).expect("读回 blob");
        assert_eq!(value["pad"].as_str().map(str::len), Some(20 * 1024));

        drop(log);
        let mut reopened = RunLog::open(&store, "run-1").expect("reopen");
        assert_eq!(
            reopened.inline_bytes,
            reopened.view().inline_payload_bytes()
        );
        succeed(&mut reopened, "n30", 20 * 1024);
        assert!(
            reopened.view().nodes["n30"].blob.is_some(),
            "重开后预算账没有接上，n30 又内联了"
        );
    }

    /// `node.recovered(success)` 的输出也走投影：超过单节点内联上限就转 blob。
    #[test]
    fn a_recovered_success_output_is_projected_into_a_blob() {
        let dir = TempDir::new();
        let store = JournalStore::new(
            dir.path(),
            JournalConfig {
                output_inline_bytes: 8 * 1024,
                ..JournalConfig::default()
            },
        );
        let mut log = RunLog::create(&store, "run-rec", queued(), AT).expect("create");
        log.append(EventKind::RunStarted, AT).expect("run.started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "n0".into(),
                attempt: 1,
                admission: None,
                input: None,
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("node.started");
        log.append(
            EventKind::RunPaused(RunPaused {
                reason: PauseReason::Interrupted,
                node: Some("n0".into()),
                wait_id: None,
                form: None,
                display: None,
                deadline_ms: None,
                signal: None,
                signal_schema: None,
                child_run: None,
                child_wait_id: None,
                journal_limit: None,
            }),
            AT,
        )
        .expect("run.paused");
        log.append(
            EventKind::NodeRecovered(NodeRecovered {
                node: "n0".into(),
                attempt: 1,
                action: RecoveryAction::Success,
                output: Some(serde_json::json!({"pad": "x".repeat(20 * 1024)})),
                blob: None,
                preview: None,
                note: None,
            }),
            AT,
        )
        .expect("node.recovered");

        let node = &log.view().nodes["n0"];
        assert_eq!(node.state, NodeState::Succeeded);
        assert!(node.blob.is_some(), "恢复的大输出应写成 blob");
        assert!(node.output.is_none());
        let blob = node.blob.clone().expect("blob");
        let value = store
            .read_blob_value("run-rec", &blob)
            .expect("读回恢复输出");
        assert_eq!(value["pad"].as_str().map(str::len), Some(20 * 1024));
        assert_eq!(log.inline_bytes, log.view().inline_payload_bytes());
    }

    /// `run.succeeded` 的输出与节点输出共用同一份视图预算。
    #[test]
    fn a_run_output_that_exceeds_the_view_budget_becomes_a_blob() {
        let dir = TempDir::new();
        let store = store(&dir);
        let mut log = RunLog::create(&store, "run-out", queued(), AT).expect("create");
        log.append(EventKind::RunStarted, AT).expect("run.started");
        for index in 0..25 {
            succeed(&mut log, &format!("n{index}"), 20 * 1024);
        }
        log.append(
            EventKind::RunSucceeded(RunSucceeded {
                output: Some(serde_json::json!({"pad": "x".repeat(20 * 1024)})),
                blob: None,
                preview: None,
                partial: false,
            }),
            AT,
        )
        .expect("run.succeeded");

        let view = log.view();
        assert!(view.output.is_none(), "run 输出超过剩余预算应转 blob");
        let blob = view.blob.clone().expect("run blob");
        let value = store
            .read_blob_value("run-out", &blob)
            .expect("读回 run 输出");
        assert_eq!(value["pad"].as_str().map(str::len), Some(20 * 1024));
        assert_eq!(log.inline_bytes, view.inline_payload_bytes());
    }

    /// 节点输入超过单条事件上限时与输出同一套投影：完整值进 blob，事件只留
    /// 引用 + preview；重开 run 后仍能读回。
    #[test]
    fn an_oversized_node_input_becomes_a_blob_and_replays() {
        let dir = TempDir::new();
        let store = store(&dir);
        let mut log = RunLog::create(&store, "run-input", queued(), AT).expect("create");
        log.append(EventKind::RunStarted, AT).expect("run.started");
        let input = serde_json::json!({"pad": "x".repeat(70 * 1024)});
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "t".into(),
                attempt: 1,
                admission: None,
                input: Some(input.clone()),
                input_blob: None,
                input_preview: None,
                frame: None,
                frame_blob: None,
                frame_preview: None,
            }),
            AT,
        )
        .expect("node.started");

        let node = &log.view().nodes["t"];
        assert!(node.input.is_none(), "放不进事件时不应内联输入");
        let blob = node.input_blob.clone().expect("input blob");
        assert!(node.input_preview.is_some(), "blob 投影要留 preview");
        assert_eq!(
            store.read_blob_value("run-input", &blob).expect("读回输入"),
            input
        );

        drop(log);
        let reopened = RunLog::open(&store, "run-input").expect("reopen");
        assert_eq!(reopened.view().nodes["t"].input_blob, Some(blob));
    }

    /// 视图总预算把节点输入和输出算在一起：前两个输入内联，第三个转 blob。
    #[test]
    fn node_inputs_share_the_view_inline_budget() {
        let dir = TempDir::new();
        let store = JournalStore::new(
            &dir.0,
            JournalConfig {
                max_event_bytes: 2 * 1024 * 1024,
                output_inline_bytes: 2 * 1024 * 1024,
                ..JournalConfig::default()
            },
        );
        let mut log = RunLog::create(&store, "run-budget", queued(), AT).expect("create");
        log.append(EventKind::RunStarted, AT).expect("run.started");
        for index in 0..3 {
            log.append(
                EventKind::NodeStarted(NodeStarted {
                    node: format!("n{index}"),
                    attempt: 1,
                    admission: None,
                    input: Some(serde_json::json!({"pad": "x".repeat(200 * 1024)})),
                    input_blob: None,
                    input_preview: None,
                    frame: None,
                    frame_blob: None,
                    frame_preview: None,
                }),
                AT,
            )
            .expect("node.started");
        }
        let view = log.view();
        assert!(view.nodes["n0"].input.is_some(), "第一个输入应内联");
        assert!(view.nodes["n1"].input.is_some(), "第二个输入应内联");
        assert!(view.nodes["n2"].input.is_none(), "第三个输入超过视图预算");
        assert!(view.nodes["n2"].input_blob.is_some());
        assert!(view.inline_payload_bytes() <= VIEW_INLINE_BUDGET_BYTES);
        assert_eq!(log.inline_bytes, view.inline_payload_bytes());
    }

    /// compact 把 `run.queued` 折叠掉后，`recover` 用 run id 前缀反推子 run
    /// 的父：取最长前缀，多层嵌套时短前缀只是祖父。
    #[test]
    fn a_child_run_id_finds_its_parent_by_the_longest_existing_prefix() {
        let known: BTreeSet<String> = ["r-1", "r-1.s.1.mid"]
            .iter()
            .map(|run| run.to_string())
            .collect();
        assert_eq!(
            parent_by_run_id("r-1.s.1.mid.g.1.leaf", &known),
            Some("r-1.s.1.mid")
        );
        assert_eq!(parent_by_run_id("r-1", &known), None);
        assert_eq!(parent_by_run_id("run-2", &known), None);
    }
}
