//! 实时事件环（P4，#726）：worker 写、SSE 读，只保留最近的 [`RING_EVENTS`] 条。
//!
//! 这是「最新事件在内存、历史在 journal」的分工：读端先从 journal 重放，
//! 再接实时环；环里缺口不静默，`gap` 让读端回到 journal 重新重放。

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use crate::flow::event::Event;

/// 每条 run 在实时环里保留的事件数；超出后从最旧开始丢。
pub const RING_EVENTS: usize = 2048;

/// 已结束 run 的实时环最多保留几条；再老的丢弃（要历史走 journal 重放）。
pub const CLOSED_FEEDS: usize = 64;

/// 每条 run 的实时环；`closed` 之后不会再有新事件，但已保留的还能读。
pub struct Feed {
    inner: Mutex<FeedInner>,
}

struct FeedInner {
    events: VecDeque<Event>,
    closed: bool,
}

impl Feed {
    fn new() -> Feed {
        Feed {
            inner: Mutex::new(FeedInner {
                events: VecDeque::new(),
                closed: false,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, FeedInner> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn push(&self, event: Event) {
        let mut inner = self.lock();
        if inner.closed {
            return;
        }
        inner.events.push_back(event);
        while inner.events.len() > RING_EVENTS {
            inner.events.pop_front();
        }
    }

    pub(crate) fn close(&self) {
        self.lock().closed = true;
    }

    /// `seq` 之后的事件；`gap` 表示环里最旧的已经晚于 `seq + 1`，
    /// 读端应回到 journal 重放而不是按环续传。
    pub fn after(&self, seq: u64) -> Slice {
        let inner = self.lock();
        let mut events = Vec::new();
        let gap = match inner.events.front() {
            Some(first) => first.seq > seq.saturating_add(1),
            // 空环：只有「已经发出的 seq 之后还有事件」时才是缺口；
            // seq = 0 表示还没发过任何事件，不算缺口。
            None => seq > 0,
        };
        for event in &inner.events {
            if event.seq > seq {
                events.push(event.clone());
            }
        }
        Slice {
            events,
            done: inner.closed,
            gap,
        }
    }

    pub fn is_closed(&self) -> bool {
        self.lock().closed
    }
}

/// 一次读取的结果。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Slice {
    pub events: Vec<Event>,
    /// 这条 run 已经结束，读端可以在发完事件后关闭连接。
    pub done: bool,
    /// 环里缺了 `seq` 之后的一部分：要回 journal 重放。
    pub gap: bool,
}

/// 进程内全部 run 的实时环。daemon 写入，SSE 面订阅；两侧共用一个 `Arc`。
#[derive(Default)]
pub struct Hub {
    feeds: Mutex<BTreeMap<String, std::sync::Arc<Feed>>>,
}

impl Hub {
    pub fn new() -> Hub {
        Hub::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, std::sync::Arc<Feed>>> {
        self.feeds.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// 拿到（必要时创建）一条 run 的环。
    pub fn feed(&self, run: &str) -> std::sync::Arc<Feed> {
        let mut feeds = self.lock();
        feeds
            .entry(run.to_string())
            .or_insert_with(|| std::sync::Arc::new(Feed::new()))
            .clone()
    }

    /// 已存在才返回；SSE 订阅未知 run 时不必凭空建环。
    pub fn find(&self, run: &str) -> Option<std::sync::Arc<Feed>> {
        self.lock().get(run).cloned()
    }

    /// 追加一条事件；没有订阅者也要写，断线重连的读端靠它而不是回放整段 journal。
    pub fn publish(&self, run: &str, event: &Event) {
        let feed = self.feed(run);
        feed.push(event.clone());
    }

    /// run 结束：标 closed，并淘汰最老的已结束环（按 run id 的字典序，即时间序）。
    pub fn close(&self, run: &str) {
        let mut feeds = self.lock();
        if let Some(feed) = feeds.get(run) {
            feed.close();
        }
        let closed: Vec<String> = feeds
            .iter()
            .filter(|(_, feed)| feed.is_closed())
            .map(|(run, _)| run.clone())
            .collect();
        for stale in closed
            .into_iter()
            .rev()
            .skip(CLOSED_FEEDS)
            .collect::<Vec<_>>()
        {
            feeds.remove(&stale);
        }
    }

    /// 删除一条 run 的环（删 run / 清空历史时）。
    pub fn forget(&self, run: &str) {
        self.lock().remove(run);
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }
}
