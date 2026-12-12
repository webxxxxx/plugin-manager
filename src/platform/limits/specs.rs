//! The derivation table: one `KeySpec` per derived key.
//!
//! Byte keys express their share as a fraction of the budget; count keys
//! express it as the budget one slot may claim. The three columns are the
//! reference budgets (128 MiB / 512 MiB / 2 GiB). The `high` ceiling is 8 GiB:
//! `auto` is a quarter of available memory, so a 2 GiB ceiling stopped tracking
//! the machine on any host with 8 GiB free (ADR-0026, 2026-11-21 修订三).
//!
//! 这张三列表只服务 edge。pc/server 走**容量模式**（ADR-0066 §2）：单列取值，
//! 不按形状分份额，`workload` 只剩 `streaming` / `interactive` 两种模式；
//! 解析口径由 [`Mode`] 选定，行内的容量取值由 [`Capacity`] 描述。

use crate::platform::resources::Workload;

/// The most this build may ever plan for. It only tightens: whatever the machine
/// reports and whatever the document asks for, the budget stays at or below it
/// (user stories 9 and 10).
#[cfg(mem_low)]
pub const BUDGET_CAP: u64 = 128 * 1024 * 1024;

#[cfg(mem_middle)]
pub const BUDGET_CAP: u64 = 512 * 1024 * 1024;

#[cfg(mem_high)]
pub const BUDGET_CAP: u64 = 8 * 1024 * 1024 * 1024;

pub(super) const MIB: u64 = 1024 * 1024;

/// What the process costs before any buffer: allocator, registry, the two
/// loops, log sinks.
///
/// Measured on the WSL reference host (2026-11-21, #107): an idle daemon with
/// no plugins settles at 3.4 MiB. The reserve is that measured floor with room
/// to spare, not the old 32 MiB guess that ate two thirds of a 50 MiB budget.
pub const RESIDENT_BASELINE_BYTES: u64 = 8 * MIB;

/// What one admitted connection costs in resident memory.
///
/// Measured on the same host: a plugin holding one WebSocket connection adds
/// 75-77 KiB to the daemon (100 -> 11.7 MiB, 200 -> 19.3, 300 -> 26.7,
/// 396 -> 33.7), and a plugin with no connection adds ~71 KiB, so most of this
/// is the supervision entry rather than the socket. The slot is charged the
/// larger of this floor and its worst-case buffers: buffers alone (29 KiB at
/// the tiny shape) under-state a real connection by more than half.
pub(super) const CONNECTION_RESIDENT_BYTES: u64 = 80 * 1024;

/// Threads that exist in every topology: the supervisor loop (which polls
/// plugin stdio) and the server loop.
pub(super) const LOOP_THREADS: usize = 2;

/// The invariant never shrinks concurrency below this. Eight clients is the
/// practical floor for a management service.
pub(super) const CONNECTION_FLOOR: usize = 8;

/// The control channel's frame limit. A queued management request holds at most
/// one frame.
pub(super) const IPC_FRAME_MAX: u64 = 64 * 1024;

/// Default blocking-pool workers at the interactive shape.
pub const DEFAULT_BLOCKING_THREADS: usize = 8;

/// A pool smaller than two workers cannot run a slow job and keep a second one
/// moving.
pub const MIN_BLOCKING_THREADS: usize = 2;

/// Upper bound so a typo cannot turn a small host into a thread farm. The
/// default scales with the shape instead of sitting at two: the pool runs the
/// management routes (install, upload, download, the API), and two workers
/// plus a 64-slot queue refused a fifty-client host that the memory budget
/// had already admitted.
pub const MAX_BLOCKING_THREADS: usize = 32;

/// A fraction of the quantized budget: `budget * num / den`.
///
/// One representation for both byte keys (`num/den` of the budget) and count
/// keys (`num = 1`, `den` = the budget one slot may claim), so the table has a
/// single shape and the arithmetic cannot drift between the two.
#[derive(Debug, Clone, Copy)]
struct Share {
    num: u64,
    den: u64,
}

impl Share {
    const fn of(num: u64, den: u64) -> Share {
        Share { num, den }
    }

    /// One slot per `unit` bytes of budget.
    const fn per(unit: u64) -> Share {
        Share::of(1, unit)
    }

    fn at(self, budget: u64) -> u64 {
        budget.saturating_mul(self.num) / self.den
    }
}

/// How the budget moves a key.
#[derive(Debug, Clone, Copy)]
enum Basis {
    /// The value is a fraction of the budget, so it follows both the machine and
    /// the shape.
    Share([Share; 3]),
    /// The budget does not move it; the shape alone picks the value. Timeouts,
    /// thread stacks and log sizes must not scale with RAM.
    Fixed([u64; 3]),
}

/// 派生口径（ADR-0066）：edge 走三列形状表，pc/server 走容量模式。
#[derive(Debug, Clone, Copy)]
pub(super) enum Mode {
    /// edge：值 = 形状 × 预算。
    Shape(Workload),
    /// pc/server：单列，不随形状分份额；`workload` 只区分长流与交互。
    Capacity(Workload),
}

impl Mode {
    /// 派生真正使用的模式：容量模式下 `tiny` 已被换成 `interactive`。
    pub(super) fn workload(self) -> Workload {
        match self {
            Mode::Shape(workload) | Mode::Capacity(workload) => workload,
        }
    }
}

/// 容量模式（pc/server）下这一行的取值方式。
///
/// 只给少数几行定制：容量模式要的是「固定预算下并发最大」，与形状份额目标
/// 相反的是每连接预留（body + stream）和线程池，别的行继续按预算缩放。
#[derive(Debug, Clone, Copy)]
enum Capacity {
    /// 沿用形状表的 `interactive` 列：仍按预算份额缩放，只是不再分形状。
    InteractiveColumn,
    /// 按机器核数取（再夹到本行的 `[min, max]`）。
    Cores,
    /// 两种模式各一个值：`[interactive, streaming]`。
    Modes([u64; 2]),
}

/// One row of the derivation table.
#[derive(Debug, Clone, Copy)]
pub(super) struct KeySpec {
    pub(super) key: &'static str,
    pub(super) min: u64,
    max: u64,
    basis: Basis,
    capacity: Capacity,
}

impl KeySpec {
    const fn share(key: &'static str, min: u64, max: u64, shares: [Share; 3]) -> KeySpec {
        KeySpec {
            key,
            min,
            max,
            basis: Basis::Share(shares),
            capacity: Capacity::InteractiveColumn,
        }
    }

    const fn fixed(key: &'static str, min: u64, max: u64, values: [u64; 3]) -> KeySpec {
        KeySpec {
            key,
            min,
            max,
            basis: Basis::Fixed(values),
            capacity: Capacity::InteractiveColumn,
        }
    }

    /// 这一行在容量模式下的取值方式（默认沿用形状表的 `interactive` 列）。
    const fn capacity(self, capacity: Capacity) -> KeySpec {
        KeySpec {
            key: self.key,
            min: self.min,
            max: self.max,
            basis: self.basis,
            capacity,
        }
    }

    /// 形状表：值 = 该形状的份额 × 预算。
    fn shape_value(&self, workload: Workload, budget: u64) -> u64 {
        match self.basis {
            Basis::Share(shares) => shares[workload.index()].at(budget),
            Basis::Fixed(values) => values[workload.index()],
        }
    }

    /// 容量模式：不看形状列，只看模式与核数。
    fn capacity_value(&self, mode: Workload, budget: u64, cpus: Option<usize>) -> u64 {
        match self.capacity {
            Capacity::InteractiveColumn => self.shape_value(Workload::Interactive, budget),
            Capacity::Cores => cpus.unwrap_or(DEFAULT_BLOCKING_THREADS) as u64,
            Capacity::Modes(values) => match mode {
                Workload::Tiny | Workload::Interactive => values[0],
                Workload::Streaming => values[1],
            },
        }
    }

    /// 文档没写这个键时它取什么值：形状表按「该形状的份额 × 实际预算」，
    /// 容量模式按行内的容量取值。
    ///
    /// 显式值越界时也回落到这里——回落目标是**当前形状/模式在生效预算下的
    /// 期望值**，不是上限，也不是更大构建会用的数；打错一个字回到合理值，
    /// 而不是「碰巧放得下的最大值」。
    pub(super) fn default_value(&self, mode: Mode, budget: u64, cpus: Option<usize>) -> u64 {
        let raw = match mode {
            Mode::Shape(workload) => self.shape_value(workload, budget),
            Mode::Capacity(workload) => self.capacity_value(workload, budget, cpus),
        };
        raw.clamp(self.min, self.max)
    }

    /// 文档能写成多少还照原值生效的上界。
    ///
    /// 容量模式下**只有定制过容量取值的行**放宽到绝对上限：把 body 抬高是
    /// 拿功能换并发，压到 80 KiB 地板以下则是无效动作，两者都不该被形状
    /// 份额挡住；不变式仍会在最坏情况放不下时把它收回来（`invariant-shrink`）。
    /// 其余行（`max_json_body_bytes`、`max_body_bytes`、各类队列）继续按
    /// interactive 列的份额取上界，它们的宽窄与每连接预留无关，放宽只会让运维
    /// 以为预算不用管。
    pub(super) fn upper_bound(&self, mode: Mode, budget: u64) -> u64 {
        let share_band = |workload: Workload| -> u64 {
            match self.basis {
                Basis::Share(shares) => shares[workload.index()]
                    .at(budget)
                    .clamp(self.min, self.max),
                Basis::Fixed(_) => self.max,
            }
        };
        match mode {
            Mode::Shape(workload) => share_band(workload),
            Mode::Capacity(_) => match self.capacity {
                Capacity::InteractiveColumn => share_band(Workload::Interactive),
                Capacity::Cores | Capacity::Modes(_) => self.max,
            },
        }
    }
}

pub(super) const REQUEST_STACK: KeySpec = KeySpec::fixed(
    "request_stack_bytes",
    64 * 1024,
    8 * MIB,
    [128 * 1024, 192 * 1024, 256 * 1024],
);

pub(super) const IO_STACK: KeySpec = KeySpec::fixed(
    "io_stack_bytes",
    32 * 1024,
    4 * MIB,
    [64 * 1024, 96 * 1024, 128 * 1024],
);

pub(super) const BLOCKING_THREADS: KeySpec = KeySpec::fixed(
    "blocking_threads",
    MIN_BLOCKING_THREADS as u64,
    MAX_BLOCKING_THREADS as u64,
    // tiny / interactive / streaming
    [4, DEFAULT_BLOCKING_THREADS as u64, 16],
)
// 容量模式下按核数取（ADR-0066 §2）：池子跑的是管理路由，pc/server 的核数
// 是实测事实，形状给的 4/8/16 只是小机器上的猜测。
.capacity(Capacity::Cores);

/// 一个包同时最多能跑几个 hook 进程。4 是 #342 的历史上限（`MAX_HOOK_CALLS`），
/// 工具型包和停着的双模式包共用这个数。hook 是短命进程，数量不随内存预算缩放；
/// 上限与阻塞池一致，避免一个包把整台小机器变成进程农场。
pub(super) const HOOK_PARALLEL: KeySpec = KeySpec::fixed("hook_parallel", 1, 32, [4, 4, 4]);

/// 每个服务同时在飞的调用上限（宿主背压闸门）。默认 64，夹 1..=1024。
pub(super) const MAX_IN_FLIGHT: KeySpec = KeySpec::fixed("max_in_flight", 1, 1024, [64, 64, 64]);

/// `concurrent: false` 的包在 lane 里最多排多少个调用。它不是并行度，只控制
/// 等待队列深度；满了直接回 `Busy`（背压），所以仍然是有界队列。默认 16。
pub(super) const HOOK_QUEUE: KeySpec = KeySpec::fixed("hook_queue", 1, 1024, [16, 16, 16]);

/// Jobs the blocking pool may queue. The solved default is the smaller of the
/// connection count and 256; the invariant needs no term for it because a
/// queued job belongs to an already-admitted connection and its body was
/// already charged there.
pub(super) const BLOCKING_QUEUE: KeySpec = KeySpec::fixed("blocking_queue", 1, 4096, [8, 16, 24]);

/// The wire-level request cap. Complete bodies beyond `max_complete_body` are
/// spooled, so this one is a protocol bound and not a resident buffer.
pub(super) const MAX_BODY: KeySpec = KeySpec::share(
    "max_body_bytes",
    64 * 1024,
    1024 * MIB,
    [Share::of(1, 16), Share::of(1, 8), Share::of(1, 4)],
);

pub(super) const MAX_JSON_BODY: KeySpec = KeySpec::share(
    "max_json_body_bytes",
    4 * 1024,
    64 * MIB,
    [Share::of(1, 2048), Share::of(1, 2048), Share::of(1, 2048)],
);

/// 容量模式两种模式的 stream 缓冲：interactive 8 KiB / streaming 16 KiB。
///
/// 不压到 4 KiB：那只会多出约 24 KiB/连接，而 pc/server 的连接数本来就被
/// 4096 天花板截住，换来的是每次写多几倍 syscall（ADR-0066 §2）。
const CAPACITY_STREAM_INTERACTIVE: u64 = 8 * 1024;
const CAPACITY_STREAM_STREAMING: u64 = 16 * 1024;

/// The per-connection resident body: this is the term the invariant charges for
/// every connection. It must stay small enough that connections × it fits.
///
/// 容量模式取「不抬高每连接地板的最大值」：`80 KiB − stream_buffer`，也就是
/// 64 KiB（streaming）与 72 KiB（interactive）。压到地板以下不会多出连接，
/// 只会缩小功能上限（ADR-0066 §2）；分片清单已改走 `max_json_body`，不需要
/// 它来接大 body。
pub(super) const MAX_COMPLETE_BODY: KeySpec = KeySpec::share(
    "max_complete_body_bytes",
    16 * 1024,
    128 * MIB,
    [Share::of(1, 2048), Share::of(1, 512), Share::of(1, 1024)],
)
.capacity(Capacity::Modes([
    CONNECTION_RESIDENT_BYTES - CAPACITY_STREAM_INTERACTIVE,
    CONNECTION_RESIDENT_BYTES - CAPACITY_STREAM_STREAMING,
]));

pub(super) const MAX_HEADER: KeySpec = KeySpec::fixed(
    "max_header_bytes",
    1024,
    MIB,
    [8 * 1024, 16 * 1024, 64 * 1024],
);

/// Streams are cheap (one stream buffer each) and they are the realtime
/// admission path. The upper bound matches the connection ceiling: a UI page
/// holds one WS per plugin panel, so a stream cap below the connection count
/// makes most of the connection budget unreachable for the dominant realtime
/// workload (many plugin UIs, one stream each). The reference values stay the
/// shape defaults for an explicit smaller number.
pub(super) const MAX_STREAMS: KeySpec = KeySpec::fixed("max_streams", 1, 4096, [24, 48, 96]);

pub(super) const STREAM_BUFFER: KeySpec = KeySpec::share(
    "stream_buffer_bytes",
    4 * 1024,
    MIB,
    [
        Share::of(1, 16384),
        Share::of(1, 16384),
        Share::of(1, 16384),
    ],
)
// 容量模式下它在地板里被计两次（每连接一次 + 每条流一次），固定成 8/16 KiB
// 比预算份额更省：份额在 8 GiB 预算下会涨到 512 KiB/条（ADR-0066 §2）。
.capacity(Capacity::Modes([
    CAPACITY_STREAM_INTERACTIVE,
    CAPACITY_STREAM_STREAMING,
]));

/// One connection slot may claim this much budget. The three shares are strictly
/// ordered, so the shapes stay distinguishable at any budget.
/// The connection count is solved against the budget instead of being a share
/// of it (see `Limits::fitting_connections`): one slot's worst case is tens of
/// kilobytes, not megabytes, so a share only ever under-filled the budget.
/// This spec bounds an explicit value; an unconfigured one starts at the
/// ceiling and is replaced by the solved count before the invariant runs.
pub(super) const MAX_CONNECTIONS: KeySpec =
    KeySpec::fixed("max_connections", 1, 4096, [4096, 4096, 4096]);

pub(super) const MAX_CONNECTIONS_PER_IP: KeySpec =
    KeySpec::fixed("max_connections_per_ip", 1, 4096, [16, 32, 64]);

/// One subscriber costs a cursor, not a queue: the bound lives in the single
/// UI ring (see UI_RING_BYTES), so the count can follow the stream cap.
pub(super) const MAX_SUBSCRIPTIONS: KeySpec =
    KeySpec::fixed("max_subscriptions", 0, 4096, [64, 128, 256]);

pub(super) const MAX_SUBSCRIBERS_PER_PLUGIN: KeySpec =
    KeySpec::fixed("max_subscribers_per_plugin", 0, 1024, [16, 32, 64]);

/// Share of the machine's CPU the daemon may use. 0 disables the governor.
/// Unlike the memory keys this is a live policy, not a reservation: the
/// governor sheds new connections once its own measured use stays above it.
pub(super) const CPU_BUDGET_PERCENT: KeySpec =
    KeySpec::fixed("cpu_budget_percent", 0, 100, [0, 0, 0]);

pub(super) const IDLE_TIMEOUT: KeySpec =
    KeySpec::fixed("http_idle_timeout_secs", 1, 3600, [30, 60, 120])
        // 容量模式下 idle 超时是模式的旋钮之一：长流挂得久，交互缩短回收。
        .capacity(Capacity::Modes([60, 120]));

pub(super) const LOG_MAX_BYTES: KeySpec = KeySpec::fixed(
    "log_max_bytes",
    4 * 1024,
    16 * MIB,
    [64 * 1024, 64 * 1024, 64 * 1024],
);

pub(super) const LOG_ROTATIONS: KeySpec = KeySpec::fixed("log_rotations", 1, 10, [3, 3, 3]);

pub(super) const MAX_PACKAGE_BYTES: KeySpec = KeySpec::fixed(
    "max_package_bytes",
    MIB,
    1024 * MIB,
    [8 * MIB, 64 * MIB, 512 * MIB],
);

pub(super) const TRANSFER_TIMEOUT: KeySpec =
    KeySpec::fixed("transfer_timeout_secs", 10, 3600, [120, 120, 120]);

pub(super) const CONTROL_TIMEOUT: KeySpec =
    KeySpec::fixed("control_timeout_secs", 1, 300, [30, 30, 30]);

pub(super) const DEFAULT_TIMEOUT: KeySpec =
    KeySpec::fixed("default_timeout", 100, 300_000, [30_000, 30_000, 30_000]);

pub(super) const MAX_TIMEOUT: KeySpec =
    KeySpec::fixed("max_timeout", 100, 600_000, [300_000, 300_000, 300_000]);

pub(super) const WS_MAX_MESSAGE: KeySpec =
    KeySpec::fixed("ws_max_message_bytes", 1024, 16 * MIB, [MIB, MIB, MIB]);

pub(super) const WS_INFLIGHT_BYTES: KeySpec = KeySpec::share(
    "ws_inflight_bytes",
    64 * 1024,
    1024 * MIB,
    [Share::of(1, 64), Share::of(1, 64), Share::of(1, 32)],
);

pub(super) const WS_INFLIGHT_REQUESTS: KeySpec = KeySpec::share(
    "ws_inflight_requests",
    1,
    4096,
    [
        Share::per(32 * MIB),
        Share::per(32 * MIB),
        Share::per(16 * MIB),
    ],
);

pub(super) const WS_BUFFER_SHRINK: KeySpec = KeySpec::fixed(
    "ws_buffer_shrink_bytes",
    4 * 1024,
    16 * MIB,
    [64 * 1024, 64 * 1024, 64 * 1024],
);

pub(super) const WS_RAW_MAX: KeySpec =
    KeySpec::fixed("ws_raw_max_bytes", 1024, 16 * MIB, [MIB, MIB, MIB]);

pub(super) const WS_RAW_QUEUE: KeySpec = KeySpec::share(
    "ws_raw_queue",
    4,
    4096,
    [
        Share::per(16 * MIB),
        Share::per(16 * MIB),
        Share::per(16 * MIB),
    ],
);

pub(super) const PENDING_QUEUE: KeySpec = KeySpec::share(
    "pending_queue",
    8,
    4096,
    [
        Share::per(4 * MIB),
        Share::per(4 * MIB),
        Share::per(4 * MIB),
    ],
);

pub(super) const PROGRESS_QUEUE: KeySpec = KeySpec::share(
    "progress_queue",
    4,
    1024,
    [
        Share::per(8 * MIB),
        Share::per(8 * MIB),
        Share::per(8 * MIB),
    ],
);
