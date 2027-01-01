//! v4 运行时的配置（P4，#726）：并发根 run 上限、Worker 槽、journal、输出保留
//! 与表达式求值上限。
//!
//! v1 的队列、每流并发、run 记录保留、重试、target 并发与缓存键都跟着 v1
//! 执行器删除了；这里只留 v4 `FlowRuntime` 真正读取的组。

use std::collections::BTreeMap;

use super::values::{parse_bool, parse_min, parse_range};
use super::Settings;

/// journal 强制事件的落盘时机（#691）。默认 `tick`：同一 tick 的强制事件
/// append 后一次 commit，commit 必须在 invoke / ack 之前。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JournalFsync {
    Event,
    #[default]
    Tick,
}

impl JournalFsync {
    pub fn parse(value: &str) -> Option<JournalFsync> {
        match value.trim().to_ascii_lowercase().as_str() {
            "event" => Some(JournalFsync::Event),
            "tick" => Some(JournalFsync::Tick),
            _ => None,
        }
    }
}

/// 超过 journal 上限时的动作（#691）。默认 `pause`，不悄悄丢审计。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum JournalOnExceed {
    Compact,
    #[default]
    Pause,
    Fail,
}

impl JournalOnExceed {
    pub fn parse(value: &str) -> Option<JournalOnExceed> {
        match value.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(JournalOnExceed::Compact),
            "pause" => Some(JournalOnExceed::Pause),
            "fail" => Some(JournalOnExceed::Fail),
            _ => None,
        }
    }
}

/// 迭代边界 item output 的保留策略（#801，随 v1 #694 恢复；#816 覆盖全部构造）。
///
/// - `failed`（默认，与 v1 一致）：只保留有失败节点的 item，成功 item 的
///   blob 释放；
/// - `all`：全部保留；
/// - `none`：成功结算的 item 输出全部释放。
///
/// v4 的 `region.mode = map` 每项、`region.mode = loop` 每轮、`recursion` 的
/// `iterate` 每轮与 `recurse` 每帧各算一个 item（`item` 记帧序号）；失败/中止
/// 的构造不 prune。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoopItems {
    All,
    #[default]
    Failed,
    None,
}

impl LoopItems {
    pub fn parse(value: &str) -> Option<LoopItems> {
        match value.trim().to_ascii_lowercase().as_str() {
            "all" => Some(LoopItems::All),
            "failed" => Some(LoopItems::Failed),
            "none" => Some(LoopItems::None),
            _ => None,
        }
    }
}

/// run 终态 node output blob 的保留策略（#801）：`keep` 全留，`drop` 只留 run
/// 最终输出。run 输出本身永远保留。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StepOutput {
    #[default]
    Keep,
    Drop,
}

impl StepOutput {
    pub fn parse(value: &str) -> Option<StepOutput> {
        match value.trim().to_ascii_lowercase().as_str() {
            "keep" => Some(StepOutput::Keep),
            "drop" => Some(StepOutput::Drop),
            _ => None,
        }
    }
}

/// 输出保留策略（#801，ADR-0065 §14）。策略键不是容量：部署档位不夹取它，
/// 由 operator 显式选择。`enabled = false`（`flow_retention = off`）时两个
/// 粒度都不 prune，只用于调试。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RetentionSettings {
    pub enabled: bool,
    pub loop_items: LoopItems,
    pub step_output: StepOutput,
}

impl Default for RetentionSettings {
    fn default() -> RetentionSettings {
        RetentionSettings {
            enabled: true,
            loop_items: LoopItems::Failed,
            step_output: StepOutput::Keep,
        }
    }
}

/// journal 保留段的事件数默认值；0 才是「不限」。
pub const JOURNAL_MAX_EVENTS_DEFAULT: u64 = 50_000;
/// journal 保留段的字节数默认值；0 才是「不限」。
pub const JOURNAL_MAX_BYTES_DEFAULT: u64 = 64 * 1024 * 1024;
/// 单条 journal 事件的序列化字节默认上限（#792）。
pub const JOURNAL_MAX_EVENT_BYTES_DEFAULT: u64 = 64 * 1024;
/// 节点/run 输出内联进事件的默认字节上限（#798）。超过就写内容寻址 blob，
/// 事件只留 `sha256:` 引用与 8 KiB preview；0 表示「一律 blob」。
pub const OUTPUT_INLINE_BYTES_DEFAULT: u64 = 8 * 1024;
/// `flow_output_inline_bytes` 的配置上限；再大就退回把大对象塞进事件。
pub const OUTPUT_INLINE_BYTES_MAX: u64 = 1024 * 1024;
/// 一次表达式求值的步数默认上限（#792）。
pub const EVAL_MAX_OPS_DEFAULT: usize = 100_000;
/// 集合算子一次处理的项数默认上限（#792）。
pub const EVAL_MAX_COLLECTION_ITEMS_DEFAULT: usize = 1_000;
/// `$reduce` 累加值的序列化字节默认上限（#792）。
pub const EVAL_MAX_REDUCE_BYTES_DEFAULT: usize = 1024 * 1024;

/// journal 的 fsync 与上限（#691）。`max_events`/`max_bytes` 为 0 表示不限；
/// `max_bytes` 只算 journal segments，不算 blob。`max_event_bytes` 是单条事件
/// 的序列化上限（#792）；节点/run 输出超过 `flow_output_inline_bytes` 后走
/// blob（#798），事件只剩 preview + 引用，所以它通常不必调高。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalSettings {
    pub fsync: JournalFsync,
    pub max_events: u64,
    pub max_bytes: u64,
    pub on_exceed: JournalOnExceed,
    pub max_event_bytes: u64,
}

impl Default for JournalSettings {
    fn default() -> JournalSettings {
        JournalSettings {
            fsync: JournalFsync::Tick,
            max_events: JOURNAL_MAX_EVENTS_DEFAULT,
            max_bytes: JOURNAL_MAX_BYTES_DEFAULT,
            on_exceed: JournalOnExceed::Pause,
            max_event_bytes: JOURNAL_MAX_EVENT_BYTES_DEFAULT,
        }
    }
}

/// 表达式求值上限（#792）。默认值与 `flow::expr::Limits` 的默认值一致；
/// daemon 用这组配置放宽，`stream.fold` 不读它。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EvalSettings {
    /// 一次求值允许的表达式节点步数。
    pub max_ops: usize,
    /// 集合算子一次最多处理的项数。
    pub max_collection_items: usize,
    /// `$reduce` 累加器的序列化字节上限。
    pub max_reduce_bytes: usize,
}

impl Default for EvalSettings {
    fn default() -> EvalSettings {
        EvalSettings {
            max_ops: EVAL_MAX_OPS_DEFAULT,
            max_collection_items: EVAL_MAX_COLLECTION_ITEMS_DEFAULT,
            max_reduce_bytes: EVAL_MAX_REDUCE_BYTES_DEFAULT,
        }
    }
}

/// v4 运行时的有效配置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowSettings {
    /// 并发根 run 数的硬顶；子流产生的子 run 不计入（#590）。
    pub max_runs: usize,
    /// durable activity Worker 槽；未配置的 provider 使用 `DEFAULT_WORKER_SLOTS`。
    pub worker_slots: BTreeMap<String, usize>,
    /// journal 的 fsync 与上限（#691）。
    pub journal: JournalSettings,
    /// 输出内联上限（#798）：序列化后超过它的节点/run 输出写 blob，
    /// 事件与视图只留引用 + preview。0 = 一律 blob。它不保证事件放得下：
    /// 投影还会按 `max_event_bytes` 校验真实事件大小，放不下改走 blob。
    pub output_inline_bytes: usize,
    /// 输出保留策略（#801）：迭代边界（map/loop/recursion 帧）与 run 终态
    /// 是否删 blob。
    pub retention: RetentionSettings,
    /// 表达式求值上限（#792）；`submit`/`signal` 等控制动作走同一份。
    pub eval: EvalSettings,
}

impl Settings {
    /// v4 运行时的配置。解析已经做过范围校验，这里只填默认值。
    pub fn flow(&self) -> FlowSettings {
        let eval = EvalSettings::default();
        FlowSettings {
            max_runs: self.flow_max_runs.unwrap_or(4),
            worker_slots: self.flow_worker_slots.clone().unwrap_or_default(),
            journal: JournalSettings {
                fsync: self.flow_journal_fsync.unwrap_or_default(),
                max_events: self
                    .flow_journal_max_events
                    .unwrap_or(JournalSettings::default().max_events),
                max_bytes: self
                    .flow_journal_max_bytes
                    .unwrap_or(JournalSettings::default().max_bytes),
                on_exceed: self.flow_journal_on_exceed.unwrap_or_default(),
                max_event_bytes: self
                    .flow_journal_max_event_bytes
                    .unwrap_or(JournalSettings::default().max_event_bytes),
            },
            output_inline_bytes: self
                .flow_output_inline_bytes
                .unwrap_or(OUTPUT_INLINE_BYTES_DEFAULT) as usize,
            retention: RetentionSettings {
                enabled: self.flow_retention.unwrap_or(true),
                loop_items: self.flow_retention_loop_items.unwrap_or_default(),
                step_output: self.flow_retention_step_output.unwrap_or_default(),
            },
            eval: EvalSettings {
                max_ops: self.flow_eval_max_ops.unwrap_or(eval.max_ops),
                max_collection_items: self
                    .flow_eval_max_collection_items
                    .unwrap_or(eval.max_collection_items),
                max_reduce_bytes: self
                    .flow_eval_max_reduce_bytes
                    .unwrap_or(eval.max_reduce_bytes),
            },
        }
    }
}

/// Whether the parser should hand this key to the flow parser.
pub(super) fn is_key(key: &str) -> bool {
    matches!(
        key,
        "flow_max_runs"
            | "flow_worker_slots"
            | "flow_journal_fsync"
            | "flow_journal_max_events"
            | "flow_journal_max_bytes"
            | "flow_journal_on_exceed"
            | "flow_journal_max_event_bytes"
            | "flow_output_inline_bytes"
            | "flow_retention"
            | "flow_retention_loop_items"
            | "flow_retention_step_output"
            | "flow_eval_max_ops"
            | "flow_eval_max_collection_items"
            | "flow_eval_max_reduce_bytes"
    )
}

/// P4 随 v1 执行器删除的 19 个配置键。
///
/// 保留这张表只为了给旧文档一条明确的启动错误（「已删除」而不是笼统的
/// `unknown key`），不是兼容或迁移层：这些键不会被解析，也不会被写回。
const REMOVED_KEYS: &[&str] = &[
    "flow_queue",
    "flow_runs_per_flow",
    "flow_parallel_steps",
    "flow_runs_store",
    "flow_runs_max",
    "flow_runs_keep_days",
    "flow_runs_ring",
    "flow_runs_ring_bytes",
    "flow_max_steps_per_run",
    "flow_max_bytes_per_run",
    "flow_max_run_secs",
    "flow_max_eval_nodes",
    "flow_max_eval_walked_bytes",
    "flow_max_eval_scans",
    "flow_retry_attempts",
    "flow_retry_backoff_max_ms",
    "flow_target_concurrency",
    "flow_pause_timeout_secs",
    "flow_cache_max",
];

/// 这个键是不是 v1 执行器的旧配置（已在 P4 删除）。
pub(super) fn removed(key: &str) -> bool {
    REMOVED_KEYS.contains(&key)
}

/// Parse one flow key; `None` means "not mine". Every value is range-checked.
pub(super) fn parse(
    settings: &mut Settings,
    key: &str,
    value: &str,
    index: usize,
) -> Option<Result<(), String>> {
    let result: Result<(), String> = match key {
        "flow_max_runs" => parse_min(value, key, index, 1)
            .map(|value| settings.flow_max_runs = Some(value as usize)),
        "flow_worker_slots" => parse_worker_slots(value, key, index)
            .map(|slots| settings.flow_worker_slots = Some(slots)),
        "flow_journal_fsync" => match JournalFsync::parse(value) {
            Some(mode) => {
                settings.flow_journal_fsync = Some(mode);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_journal_fsync {:?} (event|tick)",
                index + 1,
                value
            )),
        },
        "flow_journal_max_events" => parse_min(value, key, index, 0)
            .map(|value| settings.flow_journal_max_events = Some(value)),
        "flow_journal_max_bytes" => parse_min(value, key, index, 0)
            .map(|value| settings.flow_journal_max_bytes = Some(value)),
        // 单条事件的序列化上限（#792）：节点输出（例如 1 MB 文件读回）随
        // `node.succeeded` 落 journal；默认 64 KiB，按单节点输出规模调高。
        "flow_journal_max_event_bytes" => parse_min(value, key, index, 1)
            .map(|value| settings.flow_journal_max_event_bytes = Some(value)),
        // #798：输出 blob 投影的内联上限。0 是合法值（一律 blob），上限 1 MiB；
        // 部署档位会在这个区间内再夹一次。
        "flow_output_inline_bytes" => parse_range(value, key, index, 0, OUTPUT_INLINE_BYTES_MAX)
            .map(|value| settings.flow_output_inline_bytes = Some(value)),
        // #801：输出保留策略。三个键都是策略选择，不是容量，部署档位不夹取。
        "flow_retention" => match parse_bool(value) {
            Some(enabled) => {
                settings.flow_retention = Some(enabled);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_retention {:?} (on|off)",
                index + 1,
                value
            )),
        },
        "flow_retention_loop_items" => match LoopItems::parse(value) {
            Some(policy) => {
                settings.flow_retention_loop_items = Some(policy);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_retention_loop_items {:?} (all|failed|none)",
                index + 1,
                value
            )),
        },
        "flow_retention_step_output" => match StepOutput::parse(value) {
            Some(policy) => {
                settings.flow_retention_step_output = Some(policy);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_retention_step_output {:?} (keep|drop)",
                index + 1,
                value
            )),
        },
        "flow_journal_on_exceed" => match JournalOnExceed::parse(value) {
            Some(action) => {
                settings.flow_journal_on_exceed = Some(action);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_journal_on_exceed {:?} (compact|pause|fail)",
                index + 1,
                value
            )),
        },
        // #792：求值上限不再写死。步数与集合项数是计数，字节是 `$reduce`
        // 累加器的序列化体积；三者都取正数（0 会让表达式寸步难行）。
        "flow_eval_max_ops" => parse_min(value, key, index, 1)
            .map(|value| settings.flow_eval_max_ops = Some(value as usize)),
        "flow_eval_max_collection_items" => parse_min(value, key, index, 1)
            .map(|value| settings.flow_eval_max_collection_items = Some(value as usize)),
        "flow_eval_max_reduce_bytes" => parse_min(value, key, index, 1)
            .map(|value| settings.flow_eval_max_reduce_bytes = Some(value as usize)),
        _ => return None,
    };
    Some(result)
}

/// `flow_worker_slots = provider=capacity,provider=capacity`。
///
/// provider 只允许作为状态/日志标识的简单字符；重复 provider 明确拒绝，
/// 避免后一项静默覆盖前一项。空值表示所有 provider 都用默认槽数。
fn parse_worker_slots(
    value: &str,
    key: &str,
    index: usize,
) -> Result<BTreeMap<String, usize>, String> {
    let mut slots = BTreeMap::new();
    for item in value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let (provider, capacity) = item.split_once('=').ok_or_else(|| {
            format!(
                "line {}: invalid {key} {value:?} (expected provider=capacity,...)",
                index + 1
            )
        })?;
        let provider = provider.trim();
        if provider.is_empty()
            || provider.chars().any(|character| {
                !(character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | ':'))
            })
        {
            return Err(format!(
                "line {}: invalid {key} provider {provider:?}",
                index + 1
            ));
        }
        let capacity: usize = capacity.trim().parse().map_err(|_| {
            format!(
                "line {}: invalid {key} capacity for {provider:?}",
                index + 1
            )
        })?;
        if !(1..=1024).contains(&capacity) {
            return Err(format!(
                "line {}: {key} capacity for {provider:?} must be 1..1024",
                index + 1
            ));
        }
        if slots.insert(provider.to_string(), capacity).is_some() {
            return Err(format!(
                "line {}: duplicate {key} provider {provider:?}",
                index + 1
            ));
        }
    }
    Ok(slots)
}
