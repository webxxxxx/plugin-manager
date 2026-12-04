//! daemon 事件循环的心跳与看门狗（#551）。
//!
//! 循环每进一个阶段就写一次心跳；独立的采样线程每 200 ms 看一眼"距上次心跳
//! 多久"，把卡住的位置（drain / host tick / engine tick）连同 phase 写进日志。
//! 之前 62 秒的阻塞没有留下任何 phase 线索，就是缺这一层。

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// 采样间隔。比 loop 的 50 ms poll 宽，采样本身不抢事件循环。
const SAMPLE: Duration = Duration::from_millis(200);
/// 超过 1 s 就算"卡住"：单次内存操作远不到它，超过即说明有阻塞活混进来了。
const WARN_MS: u64 = 1_000;
/// 超过 5 s 用 error：这已经是用户可感知的冻结。
const ERROR_MS: u64 = 5_000;
/// 采样线程的栈。与 `svcd-cpu` 采样线程同尺寸（governor 里也是 64 KiB）：
/// 这条线程只在卡顿时拼一行日志，不会跑到插件代码。Windows 的栈保留按
/// 64 KiB 粒度分配，写 96 KiB 反而会取整成 128 KiB。
const STACK_BYTES: usize = 64 * 1024;

/// 事件循环进入的阶段。看门狗用它回答"卡在哪一段"。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    Drain,
    HostTick,
    FlowSync,
    EngineTick,
    Idle,
}

impl Phase {
    fn as_str(self) -> &'static str {
        match self {
            Phase::Drain => "drain",
            Phase::HostTick => "host.tick",
            Phase::FlowSync => "flow.sync",
            Phase::EngineTick => "engine.tick",
            Phase::Idle => "idle-wait",
        }
    }

    fn code(self) -> u8 {
        match self {
            Phase::Drain => 0,
            Phase::HostTick => 1,
            Phase::FlowSync => 2,
            Phase::EngineTick => 3,
            Phase::Idle => 4,
        }
    }

    fn from_code(code: u8) -> Phase {
        match code {
            0 => Phase::Drain,
            1 => Phase::HostTick,
            2 => Phase::FlowSync,
            3 => Phase::EngineTick,
            _ => Phase::Idle,
        }
    }
}

/// 循环侧写的共享心跳：单调时钟起点、上次心跳毫秒数、当前阶段。
pub(crate) struct Heartbeat {
    start: Instant,
    last_ms: AtomicU64,
    phase: AtomicU8,
}

impl Heartbeat {
    fn new() -> Arc<Heartbeat> {
        Arc::new(Heartbeat {
            start: Instant::now(),
            last_ms: AtomicU64::new(0),
            phase: AtomicU8::new(Phase::Drain.code()),
        })
    }

    /// 进入一个阶段：先记时间，再记阶段，采样线程读到的组合总是"最近一次"。
    pub(crate) fn beat(&self, phase: Phase) {
        self.last_ms.store(self.now_ms(), Ordering::Release);
        self.phase.store(phase.code(), Ordering::Release);
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn age_ms(&self) -> u64 {
        self.now_ms()
            .saturating_sub(self.last_ms.load(Ordering::Acquire))
    }

    fn phase(&self) -> Phase {
        Phase::from_code(self.phase.load(Ordering::Acquire))
    }
}

/// 采样线程的持有者。关闭时整个 `Running` 都不存在：不分配心跳、不分配停止
/// 标志，`beat` 直接返回。停止只置 flag，不 join：测试里反复建 Daemon，join 会把
/// 每个用例拖慢 200 ms；线程在下一个采样点自行退出。
pub(crate) struct Watchdog {
    running: Option<Running>,
}

struct Running {
    heartbeat: Arc<Heartbeat>,
    stop: Arc<AtomicBool>,
    /// spawn 失败时为 None；此时心跳照写，只是没人采样。
    handle: Option<JoinHandle<()>>,
}

impl Watchdog {
    /// 建看门狗。`enabled == false`（tiny 默认，或显式 `watchdog = off`）时
    /// 不 spawn 采样线程，也不建心跳：没有读者，写它只是白付两次原子操作。
    pub(crate) fn new(enabled: bool) -> Watchdog {
        if !enabled {
            return Watchdog { running: None };
        }
        let heartbeat = Heartbeat::new();
        let stop = Arc::new(AtomicBool::new(false));
        let thread_heartbeat = heartbeat.clone();
        let thread_stop = stop.clone();
        let handle = thread::Builder::new()
            .name("svcd-loop-watchdog".into())
            .stack_size(STACK_BYTES)
            .spawn(move || sample(thread_heartbeat, thread_stop))
            .ok();
        Watchdog {
            running: Some(Running {
                heartbeat,
                stop,
                handle,
            }),
        }
    }

    /// 事件循环进入一个阶段。关闭时是空操作，开启时一次原子写。
    pub(crate) fn beat(&self, phase: Phase) {
        if let Some(running) = &self.running {
            running.heartbeat.beat(phase);
        }
    }

    #[cfg(test)]
    pub(crate) fn is_running(&self) -> bool {
        self.running.is_some()
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Some(running) = self.running.as_mut() {
            running.stop.store(true, Ordering::Release);
            // 不 join：线程最多再睡一个采样周期，自己退出。
            drop(running.handle.take());
        }
    }
}

/// 一次采样要做什么：只在跨过阈值时发一条，恢复时发一条并重新武装。
#[derive(Debug, PartialEq, Eq)]
enum StallAction {
    None,
    Recovered,
    Warn,
    Error,
}

/// 采样线程的判定状态。抽出来是为了能测：`observe` 必须在恢复后重新武装，
/// 否则第一次卡顿之后所有 warn 都会被 `level.max` 永久压掉。
#[derive(Default)]
struct StallState {
    level: u8,
}

impl StallState {
    fn observe(&mut self, age_ms: u64) -> StallAction {
        let next = level_for(age_ms);
        let action = match (self.level, next) {
            (0, 0) => StallAction::None,
            (_, 0) => StallAction::Recovered,
            (0, 1) => StallAction::Warn,
            (_, 1) => StallAction::None,
            (_, 2) if self.level < 2 => StallAction::Error,
            _ => StallAction::None,
        };
        self.level = next;
        action
    }
}

fn sample(heartbeat: Arc<Heartbeat>, stop: Arc<AtomicBool>) {
    let mut state = StallState::default();
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        thread::sleep(SAMPLE);
        let age = heartbeat.age_ms();
        let phase = heartbeat.phase().as_str();
        match state.observe(age) {
            StallAction::None => {}
            StallAction::Recovered => log_info("daemon loop is responsive again"),
            StallAction::Warn => log_warn(&format!(
                "daemon loop stalled for {age} ms in {phase}; something blocking runs on the event loop"
            )),
            StallAction::Error => log_error(&format!(
                "daemon loop frozen for {age} ms in {phase}; the management plane and orchestration are stopped"
            )),
        }
    }
}

fn level_for(age_ms: u64) -> u8 {
    if age_ms >= ERROR_MS {
        2
    } else if age_ms >= WARN_MS {
        1
    } else {
        0
    }
}

fn log_info(message: &str) {
    crate::platform::log::record(crate::platform::log::Level::Info, message);
}

fn log_warn(message: &str) {
    crate::platform::log::record(crate::platform::log::Level::Warn, message);
}

fn log_error(message: &str) {
    crate::platform::log::record(crate::platform::log::Level::Error, message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_disabled_watchdog_spawns_no_sampler_and_beats_nothing() {
        let off = Watchdog::new(false);
        assert!(!off.is_running());
        // 关闭时没有心跳对象，`beat` 必须是空操作而不是 panic。
        off.beat(Phase::EngineTick);
        assert!(Watchdog::new(true).is_running());
    }

    #[test]
    fn the_stall_thresholds_are_ordered() {
        assert_eq!(level_for(0), 0);
        assert_eq!(level_for(WARN_MS - 1), 0);
        assert_eq!(level_for(WARN_MS), 1);
        assert_eq!(level_for(ERROR_MS - 1), 1);
        assert_eq!(level_for(ERROR_MS), 2);
    }

    #[test]
    fn a_stall_is_reported_once_and_recovery_rearms_it() {
        let mut state = StallState::default();
        assert_eq!(state.observe(500), StallAction::None);
        assert_eq!(state.observe(2_000), StallAction::Warn);
        assert_eq!(state.observe(2_500), StallAction::None);
        assert_eq!(state.observe(6_000), StallAction::Error);
        assert_eq!(state.observe(7_000), StallAction::None);
        assert_eq!(state.observe(100), StallAction::Recovered);
        // 恢复后必须重新武装：第二次卡顿仍要报 warn。
        assert_eq!(state.observe(2_000), StallAction::Warn);
    }

    #[test]
    fn a_beat_moves_the_phase_and_resets_the_age() {
        let heartbeat = Heartbeat::new();
        heartbeat.beat(Phase::HostTick);
        assert!(heartbeat.age_ms() < WARN_MS);
        assert_eq!(heartbeat.phase(), Phase::HostTick);
        heartbeat.beat(Phase::EngineTick);
        assert_eq!(heartbeat.phase(), Phase::EngineTick);
    }
}
