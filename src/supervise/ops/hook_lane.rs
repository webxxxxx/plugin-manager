//! 每个服务一条的 hook 并发 lane。
//!
//! 每次 hook 调用本来就是一个短命进程；lane 只决定一个包同一时刻能有多少个
//! 这样的进程，以及满了之后调用怎么办。
//!
//! - `concurrent`（默认）最多「包的 hook 并行上限」个在飞（`svcd.conf` 的
//!   `hook_parallel`，默认 4）；下一个直接回 `Busy`（背压，不排队）。
//! - `concurrent: false` 只允许一个；其余进有界 FIFO（`hook_queue` 深，
//!   默认 16），轮流跑。包的 hook 进程共享文件/配置、不能重叠时用这个形状。
//!
//! 队列里放的是 [`HookTask`]，调用预算在任务构造时就开始了：在 lane 里等待
//! 也算进调用方的超时；已过期的任务直接答 `Timeout`，不 spawn。lane 等待时
//! 不占池 worker：只有前一个任务答复了，才启动下一个。
//!
//! 完成是通过包一层任务的 reply sink 观察的；包装只持有 [`Weak`]，所以 lane
//! 被丢弃时不会因为自己的排队任务而自我引用。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};

use crate::supervise::ops::slot::HookTask;

/// lane 已满、也没有排队余量。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Full;

struct LaneState {
    running: usize,
    waiting: VecDeque<HookTask>,
}

/// launcher 负责“任务在哪跑”：槽起一条短命线程，工具型包把任务交给 daemon 的
/// 阻塞池。lane 只负责计数和排序。
type Launch = Box<dyn Fn(HookTask) + Send + Sync>;

pub(crate) struct HookLane {
    state: Mutex<LaneState>,
    max: usize,
    queue: usize,
    launch: Launch,
}

impl HookLane {
    pub(crate) fn new(
        max: usize,
        queue: usize,
        launch: impl Fn(HookTask) + Send + Sync + 'static,
    ) -> Arc<HookLane> {
        Arc::new(HookLane {
            state: Mutex::new(LaneState {
                running: 0,
                waiting: VecDeque::new(),
            }),
            max: max.max(1),
            queue,
            launch: Box::new(launch),
        })
    }

    /// 按包的 `concurrent` 声明建 lane。`parallel` 是配置里的 `hook_parallel`，
    /// 只对并行包有效；`queue` 是串行包的排队深度（`hook_queue`），并行包不用。
    pub(crate) fn for_policy(
        concurrent: bool,
        parallel: usize,
        queue: usize,
        launch: impl Fn(HookTask) + Send + Sync + 'static,
    ) -> Arc<HookLane> {
        if concurrent {
            HookLane::new(parallel, 0, launch)
        } else {
            HookLane::new(1, queue, launch)
        }
    }

    /// 收一个任务。`Err` 时任务从未计数、原样退回，调用方还能答复；`Ok` 时
    /// lane 接管它，直到它答复。
    pub(crate) fn submit(self: &Arc<Self>, task: HookTask) -> Result<(), (Full, HookTask)> {
        let mut state = self.state.lock().expect("hook lane");
        if state.running < self.max {
            state.running += 1;
            drop(state);
            self.launch_with_release(task);
            return Ok(());
        }
        if state.waiting.len() < self.queue {
            // 先不计数：等它离开队列时由 `finish` 计数。
            state.waiting.push_back(task);
            return Ok(());
        }
        drop(state);
        Err((Full, task))
    }

    /// 一个任务答复了：释放它的名额，并启动下一个等待者（如果有）。
    fn finish(self: &Arc<Self>) {
        let next = {
            let mut state = self.state.lock().expect("hook lane");
            state.running = state.running.saturating_sub(1);
            match state.waiting.pop_front() {
                Some(task) => {
                    state.running += 1;
                    Some(task)
                }
                None => None,
            }
        };
        if let Some(task) = next {
            self.launch_with_release(task);
        }
    }

    /// 包一层任务的 sink，让它在调用方 sink 运行**之前**释放 lane 名额：
    /// 调用方紧接着发下一次调用时，名额已经回来了（#362）。
    fn launch_with_release(self: &Arc<Self>, task: HookTask) {
        let lane: Weak<HookLane> = Arc::downgrade(self);
        let task = task.map_sink(move |sink| {
            Box::new(move |outcome| {
                if let Some(lane) = lane.upgrade() {
                    lane.finish();
                }
                sink(outcome);
            })
        });
        (self.launch)(task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::contract::{Invocation, Reply, ReplySink};
    use crate::kernel::failure::{Class, Failure};
    use crate::kernel::registry::Hook;
    use crate::supervise::ops::slot::HookCall;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Duration;

    fn task(id: &str, done: Arc<AtomicUsize>) -> HookTask {
        let hook = Hook {
            path: "/bin/true".into(),
            args: Vec::new(),
            env: Default::default(),
            timeout_ms: 1_000,
            interpreter: None,
        };
        let invocation = Invocation::new("echo", serde_json::Value::Null, Duration::from_secs(1));
        let call = HookCall::new(
            id,
            hook,
            invocation,
            Duration::from_secs(1),
            std::sync::Arc::new(crate::platform::paths::Paths::under(
                &std::env::temp_dir().join("svcd-hook-lane-test"),
            )),
            None,
            None,
            None,
            crate::platform::test_support::limits(),
            1024,
        );
        let sink: ReplySink = Box::new(move |_| {
            done.fetch_add(1, Ordering::SeqCst);
        });
        HookTask::new(call, sink)
    }

    #[test]
    fn a_serial_lane_runs_one_at_a_time() {
        let done = Arc::new(AtomicUsize::new(0));
        let wake: Arc<Mutex<Vec<HookTask>>> = Arc::new(Mutex::new(Vec::new()));
        let held = wake.clone();
        let lane = HookLane::new(1, 4, move |task| held.lock().expect("wake").push(task));
        for index in 0..3 {
            lane.submit(task(&format!("call-{index}"), done.clone()))
                .unwrap_or_else(|_| panic!("lane has room"));
        }
        assert_eq!(lane.state.lock().unwrap().running, 1);
        assert_eq!(lane.state.lock().unwrap().waiting.len(), 2);
        // 答复第一个任务；lane 恰好启动一个等待者。
        let first = wake.lock().unwrap().pop().unwrap();
        first.run();
        assert_eq!(lane.state.lock().unwrap().running, 1);
        assert_eq!(lane.state.lock().unwrap().waiting.len(), 1);
    }

    #[test]
    fn a_parallel_lane_follows_the_configured_cap() {
        let done = Arc::new(AtomicUsize::new(0));
        let wake: Arc<Mutex<Vec<HookTask>>> = Arc::new(Mutex::new(Vec::new()));
        let held = wake.clone();
        let lane = HookLane::for_policy(true, 2, 0, move |task| {
            held.lock().expect("wake").push(task)
        });
        lane.submit(task("a", done.clone()))
            .unwrap_or_else(|_| panic!("a"));
        lane.submit(task("b", done.clone()))
            .unwrap_or_else(|_| panic!("b"));
        let (full, _) = lane
            .submit(task("c", done.clone()))
            .expect_err("cap is two");
        assert_eq!(full, Full);
        assert_eq!(lane.state.lock().unwrap().running, 2);
    }

    #[test]
    fn a_serial_lane_follows_the_configured_queue() {
        let done = Arc::new(AtomicUsize::new(0));
        let wake: Arc<Mutex<Vec<HookTask>>> = Arc::new(Mutex::new(Vec::new()));
        let held = wake.clone();
        let lane = HookLane::for_policy(false, 4, 1, move |task| {
            held.lock().expect("wake").push(task)
        });
        lane.submit(task("a", done.clone()))
            .unwrap_or_else(|_| panic!("a"));
        lane.submit(task("b", done.clone()))
            .unwrap_or_else(|_| panic!("b waits"));
        let (full, _) = lane
            .submit(task("c", done.clone()))
            .expect_err("queue is one");
        assert_eq!(full, Full);
        assert_eq!(lane.state.lock().unwrap().running, 1);
        assert_eq!(lane.state.lock().unwrap().waiting.len(), 1);
    }

    fn task_channel(
        id: &str,
        timeout: Duration,
        cancelled: bool,
        tx: mpsc::Sender<Result<Reply, Failure>>,
    ) -> HookTask {
        let hook = Hook {
            path: "/bin/true".into(),
            args: Vec::new(),
            env: Default::default(),
            timeout_ms: 60_000,
            interpreter: None,
        };
        let invocation = Invocation::new("echo", serde_json::Value::Null, timeout);
        if cancelled {
            invocation.cancel.cancel();
        }
        let call = HookCall::new(
            id,
            hook,
            invocation,
            timeout,
            std::sync::Arc::new(crate::platform::paths::Paths::under(
                &std::env::temp_dir().join("svcd-hook-lane-deadline"),
            )),
            None,
            None,
            None,
            crate::platform::test_support::limits(),
            1024,
        );
        let sink: ReplySink = Box::new(move |outcome| {
            let _ = tx.send(outcome);
        });
        HookTask::new(call, sink)
    }

    #[test]
    fn a_queued_task_past_its_deadline_answers_timeout_without_spawning() {
        let wake: Arc<Mutex<Vec<HookTask>>> = Arc::new(Mutex::new(Vec::new()));
        let held = wake.clone();
        let lane = HookLane::new(1, 1, move |task| held.lock().expect("wake").push(task));
        let (first_tx, _first_rx) = mpsc::channel();
        let (second_tx, second_rx) = mpsc::channel();
        lane.submit(task_channel("a", Duration::from_secs(5), false, first_tx))
            .unwrap_or_else(|_| panic!("first"));
        lane.submit(task_channel(
            "b",
            Duration::from_millis(20),
            false,
            second_tx,
        ))
        .unwrap_or_else(|_| panic!("queued"));
        std::thread::sleep(Duration::from_millis(60));
        let first = wake.lock().expect("wake").pop().expect("first");
        first.run();
        let second = wake.lock().expect("wake").pop().expect("second");
        second.run();
        let failure = second_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the queued task answers")
            .expect_err("a missed deadline must fail");
        assert_eq!(failure.class, Class::Timeout);
    }

    #[test]
    fn a_queued_cancelled_task_answers_cancelled_without_spawning() {
        let wake: Arc<Mutex<Vec<HookTask>>> = Arc::new(Mutex::new(Vec::new()));
        let held = wake.clone();
        let lane = HookLane::new(1, 1, move |task| held.lock().expect("wake").push(task));
        let (first_tx, _first_rx) = mpsc::channel();
        let (second_tx, second_rx) = mpsc::channel();
        lane.submit(task_channel("a", Duration::from_secs(5), false, first_tx))
            .unwrap_or_else(|_| panic!("first"));
        lane.submit(task_channel("b", Duration::from_secs(5), true, second_tx))
            .unwrap_or_else(|_| panic!("queued"));
        let first = wake.lock().expect("wake").pop().expect("first");
        first.run();
        let second = wake.lock().expect("wake").pop().expect("second");
        second.run();
        let failure = second_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the queued task answers")
            .expect_err("a cancelled task must fail");
        assert_eq!(failure.class, Class::Cancelled);
    }

    #[test]
    fn a_full_lane_hands_the_task_back() {
        let done = Arc::new(AtomicUsize::new(0));
        let wake: Arc<Mutex<Vec<HookTask>>> = Arc::new(Mutex::new(Vec::new()));
        let held = wake.clone();
        let lane = HookLane::new(1, 1, move |task| held.lock().expect("wake").push(task));
        lane.submit(task("a", done.clone()))
            .unwrap_or_else(|_| panic!("first"));
        lane.submit(task("b", done.clone()))
            .unwrap_or_else(|_| panic!("queued"));
        let (full, task) = lane.submit(task("c", done.clone())).expect_err("full");
        assert_eq!(full, Full);
        drop(task);
        assert_eq!(
            done.load(Ordering::SeqCst),
            1,
            "the refused task is answered"
        );
    }
}
