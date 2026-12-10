//! `/api/v1/runs/{id}/events`：一条 run 的 SSE 事件流（P4，#726）。
//!
//! 先 replay 再增量：连接建立时从 journal 重放 `Last-Event-ID` 之后的事件
//! （新订阅者先拿一帧 `snapshot`），随后从进程内实时环取增量。`id:` 就是
//! journal 的 `seq`，断线重连带回来即可续传；续传点已被 compact 掉时不静默
//! 丢事件——退回全量重放、先补一帧新快照。
//!
//! 事件环只是「最新一段」的缓存，journal 才是权威：环里报缺口（`gap`）或
//! 根本没有环（daemon 重启过）时，回到 journal 重放。

#![cfg(all(feature = "http", feature = "flow"))]

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::face::asset::AssetStream;
use crate::face::reply::decode;
use crate::flow::event::{Event, EventKind};
use crate::flow::feed::Hub;
use crate::flow::journal::JournalStore;
use crate::flow::run::RunView;
use crate::server::http::model as http;
use crate::server::http::{
    CloseReason, Exchange, OutBuffer, Request, StreamAction, StreamClass, StreamEvent,
    StreamHandler, StreamStep,
};

use super::api::ApiFace;
use super::routes;

const HEAD: &[u8] = b"HTTP/1.1 200 OK\r\n\
Content-Type: text/event-stream\r\n\
Cache-Control: no-cache\r\n\
Connection: keep-alive\r\n\
X-Accel-Buffering: no\r\n\
Transfer-Encoding: chunked\r\n\r\n";
const PING: &[u8] = b": ping\n\n";
const HEARTBEAT: Duration = Duration::from_secs(15);
/// 有实时环时多久看一次环；环是内存里的 `VecDeque`，读一次很便宜。
const RING_POLL: Duration = Duration::from_millis(100);
/// 没有实时环（daemon 重启过 / run 是别的进程留下的）时回 journal 看一次。
const JOURNAL_POLL: Duration = Duration::from_secs(1);
/// 最长的十六进制 chunk 长度行加两组 CRLF。
const CHUNK_OVERHEAD: usize = 10 + 4;

/// `/api/v1/runs/{id}/events` 的 sans-IO handler。
/// chunked 传输的终止块（#836）：状态完成后必须补它，否则浏览器报
/// `ERR_INCOMPLETE_CHUNKED_ENCODING`。
const CHUNKED_END: &[u8] = b"0\r\n\r\n";

pub struct RunSse {
    run: String,
    store: JournalStore,
    hub: Arc<Hub>,
    /// 已经发出去的最后一条 seq；也是重连的续传点。
    last: u64,
    queue: VecDeque<Arc<Vec<u8>>>,
    pending: Option<(Arc<Vec<u8>>, usize)>,
    head_at: usize,
    heartbeat: Instant,
    next_poll: Instant,
    /// run 已经结束且队列发空：可以正常关闭。
    done: bool,
    /// 关闭前已经写出的 chunked 终止块字节数（`0\r\n\r\n`）：没有它浏览器
    /// 会报 `ERR_INCOMPLETE_CHUNKED_ENCODING`（#836）。
    tail_at: usize,
}

impl RunSse {
    /// 打开一条 run 的事件流；run 不存在（或 journal 读不出来）返回 `None`，
    /// 由路由层回 404。
    pub fn open(
        store: &JournalStore,
        hub: Arc<Hub>,
        run: &str,
        last_event_id: Option<u64>,
    ) -> Option<RunSse> {
        let view = crate::flow::runlog::replay(store, run).ok()?;
        let now = Instant::now();
        let mut sse = RunSse {
            run: run.to_string(),
            store: store.clone(),
            hub,
            last: 0,
            queue: VecDeque::new(),
            pending: None,
            head_at: 0,
            heartbeat: now,
            next_poll: now,
            done: false,
            tail_at: 0,
        };
        sse.replay(last_event_id);
        if view.status.is_terminal() {
            sse.done = true;
        }
        Some(sse)
    }

    /// 从 journal 重放 `after` 之后的事件；新订阅者（`None`）先拿快照。
    fn replay(&mut self, after: Option<u64>) {
        let replay = match crate::flow::feed::connect(&self.store, &self.run, after) {
            Ok(replay) => replay,
            // 续传点被 compact 掉了：退回全量重放，先给新快照而不是悄悄缺一段。
            Err(_) if after.is_some() => {
                match crate::flow::feed::connect(&self.store, &self.run, None) {
                    Ok(replay) => replay,
                    Err(_) => {
                        self.done = true;
                        return;
                    }
                }
            }
            Err(_) => {
                self.done = true;
                return;
            }
        };
        if let Some(snapshot) = replay.snapshot {
            self.push_snapshot(&snapshot);
        }
        for event in &replay.events {
            self.push_event(event);
        }
        self.last = self.last.max(replay.last_seq);
    }

    fn push_snapshot(&mut self, view: &RunView) {
        // 控制台视图只带 500 字符预览（#840），完整输出走 content 接口。
        let json = serde_json::to_string(&view.wire()).unwrap_or_else(|_| "{}".to_string());
        self.queue.push_back(Arc::new(
            format!("event: snapshot\ndata: {json}\n\n").into_bytes(),
        ));
    }

    fn push_event(&mut self, event: &Event) {
        let value = serde_json::to_value(event).unwrap_or(Value::Null);
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("run")
            .to_string();
        self.queue.push_back(Arc::new(
            format!("event: {kind}\ndata: {value}\nid: {}\n\n", event.seq).into_bytes(),
        ));
        self.last = self.last.max(event.seq);
    }

    /// 队列空时补事件：先看实时环，没有环再看 journal。
    fn fill(&mut self, now: Instant) {
        if self.done && self.queue.is_empty() {
            return;
        }
        if let Some(feed) = self.hub.find(&self.run) {
            let slice = feed.after(self.last);
            if slice.gap {
                self.replay(Some(self.last));
            } else {
                for event in &slice.events {
                    // `journal.truncated` 是 journal 内部事件：实时环保留它只是
                    // 为了 seq 连续，客户端与 `connect` 重放一样不发给客户端。
                    if !matches!(event.kind, EventKind::JournalTruncated(_)) {
                        self.push_event(event);
                    } else {
                        // 不发给客户端也要推进游标，否则下一次 `fill` 会从
                        // 环里反复取到同一条内部事件。
                        self.last = self.last.max(event.seq);
                    }
                }
            }
            if slice.done {
                self.done = true;
            }
            return;
        }
        if now < self.next_poll {
            return;
        }
        self.next_poll = now + JOURNAL_POLL;
        match crate::flow::runlog::replay(&self.store, &self.run) {
            Ok(view) => {
                self.replay(Some(self.last));
                if view.status.is_terminal() {
                    self.done = true;
                }
            }
            Err(_) => self.done = true,
        }
    }

    fn deadline(&self, now: Instant) -> Instant {
        let heartbeat = self.heartbeat + HEARTBEAT;
        let poll = match self.hub.find(&self.run) {
            Some(_) => now + RING_POLL,
            None => self.next_poll.max(now + Duration::from_millis(1)),
        };
        let next = heartbeat.min(poll);
        if next > now {
            next
        } else {
            now + Duration::from_millis(1)
        }
    }

    fn wait(&self, action: StreamAction, now: Instant) -> StreamStep {
        StreamStep::wait(action).within(self.deadline(now))
    }

    fn flush(&mut self, out: &mut OutBuffer<'_>) -> bool {
        let Some((frame, at)) = self.pending.as_mut() else {
            return true;
        };
        if *at >= frame.len() {
            return true;
        }
        if out.remaining() <= CHUNK_OVERHEAD {
            return false;
        }
        let take = (frame.len() - *at).min(out.remaining() - CHUNK_OVERHEAD);
        if take == 0 {
            return false;
        }
        out.write(format!("{:x}\r\n", take).as_bytes());
        out.write(&frame[*at..*at + take]);
        out.write(b"\r\n");
        *at += take;
        *at >= frame.len()
    }

    fn on_writable(&mut self, out: &mut OutBuffer<'_>) -> StreamStep {
        let now = Instant::now();
        if self.head_at < HEAD.len() {
            let take = (HEAD.len() - self.head_at).min(out.remaining());
            out.write(&HEAD[self.head_at..self.head_at + take]);
            self.head_at += take;
            if self.head_at < HEAD.len() {
                return self.wait(StreamAction::NeedWrite, now);
            }
        }
        loop {
            if self.pending.is_some() {
                if self.flush(out) {
                    self.pending = None;
                } else {
                    return self.wait(StreamAction::NeedWrite, now);
                }
            }
            self.fill(now);
            let Some(frame) = self.queue.pop_front() else {
                break;
            };
            self.pending = Some((frame, 0));
        }
        if self.done {
            // 终止块是 chunked 协议层字节，不能再套一层 chunk 包装（#836）。
            if self.tail_at < CHUNKED_END.len() {
                let take = (CHUNKED_END.len() - self.tail_at).min(out.remaining());
                out.write(&CHUNKED_END[self.tail_at..self.tail_at + take]);
                self.tail_at += take;
                if self.tail_at < CHUNKED_END.len() {
                    return self.wait(StreamAction::NeedWrite, now);
                }
            }
            return StreamStep::wait(StreamAction::Close(CloseReason::Completed));
        }
        if now.saturating_duration_since(self.heartbeat) >= HEARTBEAT {
            self.heartbeat = now;
            self.pending = Some((Arc::new(PING.to_vec()), 0));
            return self.wait(StreamAction::NeedWrite, now);
        }
        self.wait(StreamAction::NeedRead, now)
    }
}

impl StreamHandler for RunSse {
    fn stream_class(&self) -> StreamClass {
        StreamClass::EventBus
    }

    fn on_event(&mut self, event: StreamEvent<'_>, out: &mut OutBuffer<'_>) -> StreamStep {
        match event {
            StreamEvent::Writable => self.on_writable(out),
            StreamEvent::Tick(_) => self.on_writable(out),
            StreamEvent::Data(_) => self.on_writable(out),
            StreamEvent::BlockingDone(_) => self.on_writable(out),
            StreamEvent::Closed(reason) => StreamStep::wait(StreamAction::Close(reason)),
        }
    }
}

impl ApiFace {
    /// `/api/v1/runs/{id}/events`：一条 run 的 SSE 事件流（#726）。
    /// 先 replay 再增量；`Last-Event-ID` 是 journal 的 `seq`，断线重连不丢事件。
    pub(super) fn run_events(&self, request: &Request, matched: &routes::Matched<'_>) -> Exchange {
        let Some(hub) = self.flow.clone() else {
            return Exchange::Stream(Box::new(AssetStream::error(
                404,
                "not_found",
                "this daemon has no flow runtime",
            )));
        };
        let run = matched.param("id").map(decode).unwrap_or_default();
        let store = JournalStore::new(
            &self.config.paths.flow_runs_dir(),
            crate::flow::journal::JournalConfig::from_flow(&self.config.flow),
        );
        let last = http::header(&request.headers, "last-event-id")
            .and_then(|value| value.trim().parse::<u64>().ok());
        match RunSse::open(&store, hub, &run, last) {
            Some(sse) => Exchange::Stream(Box::new(sse)),
            None => Exchange::Stream(Box::new(AssetStream::error(
                404,
                "not_found",
                "no such run",
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::event::{
        Event, EventKind, JournalTruncated, NodeStarted, NodeSucceeded, RunQueued, RunSucceeded,
    };
    use crate::flow::journal::JournalConfig;
    use crate::flow::runlog::RunLog;
    use crate::platform::test_support::TempDir;

    const AT: u64 = 1_700_000_000_000;

    /// 实时环里的 `journal.truncated` 不发给客户端，但游标必须推进：否则
    /// `fill` 会从环里反复取到同一条内部事件，后面的正常事件永远发不出去。
    #[test]
    fn a_truncated_ring_advances_the_cursor_without_reaching_the_client() {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, JournalConfig::default());
        let mut log = RunLog::create(
            &store,
            "r-1",
            RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input: None,
                params: None,
                trigger: None,
                bindings: None,
                parent: None,
            },
            AT,
        )
        .expect("run log");
        log.append(EventKind::RunStarted, AT).expect("run.started");
        log.append(
            EventKind::NodeStarted(NodeStarted {
                node: "a".into(),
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
                node: "a".into(),
                attempt: 1,
                output: Some(serde_json::json!({"ok": true})),
                blob: None,
                preview: None,
                cached: false,
            }),
            AT,
        )
        .expect("node.succeeded");
        log.commit().expect("commit");

        let hub = Arc::new(Hub::new());
        let mut sse = RunSse::open(&store, hub.clone(), "r-1", None).expect("sse");
        sse.queue.clear();
        let before = sse.last;
        assert!(before > 0);

        // 实时环里补一条内部事件（切段）和一条正常事件，模拟 auto-compact。
        let at = "2026-12-09T00:00:00.000Z".to_string();
        hub.publish(
            "r-1",
            &Event::new(
                before + 1,
                at.clone(),
                "r-1".into(),
                EventKind::JournalTruncated(JournalTruncated {
                    from: 1,
                    to: before,
                }),
            ),
        );
        hub.publish(
            "r-1",
            &Event::new(before + 2, at, "r-1".into(), EventKind::RunResumed),
        );

        sse.fill(Instant::now());
        assert_eq!(sse.last, before + 2, "游标必须跳过内部事件");
        assert_eq!(sse.queue.len(), 1, "只发正常事件");
        let frame = String::from_utf8(sse.queue[0].to_vec()).expect("frame");
        assert!(frame.contains("event: run.resumed"), "{frame}");
        assert!(!frame.contains("journal.truncated"), "{frame}");
        assert!(frame.contains(&format!("id: {}", before + 2)), "{frame}");

        // 再 fill 一次不应重复取到已经跳过的内部事件。
        sse.fill(Instant::now());
        assert_eq!(sse.queue.len(), 1);
        assert_eq!(sse.last, before + 2);
    }

    /// 终态 run 的 SSE 在关闭连接前必须写 chunked 终止块（#836）：没有它
    /// 浏览器报 `ERR_INCOMPLETE_CHUNKED_ENCODING`。
    #[test]
    fn a_terminal_run_closes_with_the_chunked_terminator() {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, JournalConfig::default());
        let mut log = RunLog::create(
            &store,
            "r-1",
            RunQueued {
                flow: "demo".into(),
                version: "1.0.0".into(),
                input: None,
                params: None,
                trigger: None,
                bindings: None,
                parent: None,
            },
            AT,
        )
        .expect("run log");
        log.append(EventKind::RunStarted, AT).expect("run.started");
        log.append(
            EventKind::RunSucceeded(RunSucceeded {
                output: None,
                blob: None,
                preview: None,
                partial: false,
            }),
            AT,
        )
        .expect("run.succeeded");
        log.commit().expect("commit");

        let mut sse = RunSse::open(&store, Arc::new(Hub::new()), "r-1", None).expect("stream");
        assert!(sse.done, "终态 run 打开后应准备收尾");

        let mut out = Vec::new();
        let mut step = sse.on_writable(&mut OutBuffer::new(&mut out, 4096));
        let mut guard = 0;
        while !matches!(step.action, StreamAction::Close(CloseReason::Completed)) {
            guard += 1;
            assert!(guard < 8, "handler 没有收敛到 Close");
            step = sse.on_writable(&mut OutBuffer::new(&mut out, 4096));
        }
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.ends_with("0\r\n\r\n"),
            "chunked 流没有终止块: {text:?}"
        );
    }
}
