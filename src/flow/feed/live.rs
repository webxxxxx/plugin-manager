//! 实时事件环（P4，#726）：worker 写、SSE 读，只保留最近的 [`RING_EVENTS`] 条。
//!
//! 这是「最新事件在内存、历史在 journal」的分工：读端先从 journal 重放，
//! 再接实时环；环里缺口不静默，`gap` 让读端回到 journal 重新重放。

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use crate::flow::event::Event;

/// 每条 run 在实时环里保留的事件数；超出后从最旧开始丢。
pub const RING_EVENTS: usize = 2048;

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

    /// 放掉环里的事件载荷，只留 `closed` 标记。
    ///
    /// run 结束后这些事件已经全部落进 journal（读端要历史就重放），继续留在
    /// 内存里只是为了让「可能有人续传」省一次重放：一条 161 节点的 run 就是
    /// ~3 MiB 的 preview（#911）。释放后 `after()` 报 `done`，读端照常结束。
    fn shed(&self) {
        self.lock().events.clear();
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

    /// run 结束：把这条环整块释放。
    ///
    /// 已连着的读端还持有 `Arc<Feed>`，`after()` 会报 `done`（续传点之后没有
    /// 事件），SSE 面本来就按 `gap`/`done` 走 journal 重放；之后新的订阅者
    /// `find()` 返回 `None`，直接读 journal——和 daemon 重启过的 run 同一条路。
    /// 所以结束的 run 不需要为「以后可能有人看」常驻内存（#911）。
    pub fn close(&self, run: &str) {
        let mut feeds = self.lock();
        if let Some(feed) = feeds.remove(run) {
            feed.close();
            feed.shed();
        }
    }

    /// 删除一条 run 的环（删 run / 清空历史时）。
    pub fn forget(&self, run: &str) {
        self.lock().remove(run);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::event::EventKind;

    fn event(seq: u64) -> Event {
        Event::new(
            seq,
            "2026-12-10T00:00:00Z".into(),
            "r-1".into(),
            EventKind::RunStarted,
        )
    }

    /// 运行中的环保留事件，供 SSE 续传。
    #[test]
    fn a_live_feed_keeps_its_events() {
        let hub = Hub::new();
        hub.publish("r-1", &event(1));
        hub.publish("r-1", &event(2));
        let feed = hub.find("r-1").expect("feed");
        let slice = feed.after(0);
        assert_eq!(slice.events.len(), 2);
        assert!(!slice.done);
        assert!(!slice.gap);
    }

    /// run 结束就把整条环放掉：内存不再随已结束的 run 增长（#911）。
    ///
    /// 已连着的读端还持有 `Arc<Feed>`，它看到的是 `done` + 空环；新的订阅者
    /// `find` 拿不到环，SSE 面会回 journal 重放（daemon 重启过也是这条路）。
    #[test]
    fn closing_a_run_sheds_the_ring_and_drops_it() {
        let hub = Hub::new();
        hub.publish("r-1", &event(1));
        let held = hub.find("r-1").expect("feed");
        hub.close("r-1");
        assert!(
            hub.find("r-1").is_none(),
            "a finished run must not keep a ring"
        );
        let slice = held.after(0);
        assert!(slice.events.is_empty(), "the payload was not shed");
        assert!(slice.done);
        // 再拿到的是全新的空环，而不是旧载荷。
        let fresh = hub.feed("r-1");
        assert!(fresh.after(0).events.is_empty());
    }
}
