//! The orchestration executor's settings (#490): types, defaults and parsing.

use std::collections::BTreeMap;

use super::values::{parse_bool, parse_range};
use super::Settings;

/// Where finished run records live. `Db` is parsed so a config that asks for it
/// is rejected at startup instead of silently falling back; #490 leaves the
/// database backend to a later ticket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlowStore {
    #[default]
    File,
    Db,
}

impl FlowStore {
    pub fn parse(value: &str) -> Option<FlowStore> {
        match value.trim().to_ascii_lowercase().as_str() {
            "file" => Some(FlowStore::File),
            "db" => Some(FlowStore::Db),
            _ => None,
        }
    }
}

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

/// loop 边界 item output 的保留策略（ADR-0055 §8，#694）。
///
/// - `all`：全部保留；
/// - `failed`（默认）：只留失败/被容忍失败项的结算事件，成功项释放；
/// - `none`：同样释放成功项（失败项没有 mapped output），显式选择才这么写。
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

/// run 终态 step output 的保留策略（ADR-0055 §8，#694）。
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

/// journal 的 fsync 与上限（#691）。`max_events`/`max_bytes` 为 0 表示不限；
/// `max_bytes` 只算 journal segments，不算 blob。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalSettings {
    pub fsync: JournalFsync,
    pub max_events: u64,
    pub max_bytes: u64,
    pub on_exceed: JournalOnExceed,
}

impl Default for JournalSettings {
    fn default() -> JournalSettings {
        JournalSettings {
            fsync: JournalFsync::Tick,
            max_events: 50_000,
            max_bytes: 64 * 1024 * 1024,
            on_exceed: JournalOnExceed::Pause,
        }
    }
}

/// The resolved executor bounds plus the per-flow defaults (#490 section 1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowSettings {
    /// 并发根 run 数的硬顶；子流产生的子 run 不计入（#590）。
    pub max_runs: usize,
    /// Global queued runs; a full queue answers Busy.
    pub queue: usize,
    /// Default per-flow concurrent runs; a flow's limits.max_runs overrides.
    pub runs_per_flow: u32,
    /// Default steps in flight per run; a flow's limits override.
    pub parallel_steps: u32,
    pub store: FlowStore,
    /// Finished run files kept on disk.
    pub runs_max: usize,
    /// Finished run files older than this are removed.
    pub runs_keep_days: u32,
    /// Global default for flows that do not set \`checkpoint\`.
    pub checkpoint: bool,
    /// Checkpointed runs kept on disk.
    pub checkpoint_max: usize,
    /// Checkpoint directories older than this are removed.
    pub checkpoint_keep_days: u32,
    /// journal 的 fsync 与上限（#691）。
    pub journal: JournalSettings,
    /// loop 边界 item output 的默认保留策略；流/step 可覆盖（#694）。
    pub loop_items: LoopItems,
    /// run 终态 step output 的默认保留策略；流/step 可覆盖（#694）。
    pub step_output: StepOutput,
    /// 关闭 prune 的调试开关；off 时 loop 边界与终态都不删 output（#694）。
    pub prune: bool,
    /// Steps one run may dispatch before it fails (default 1024, #578).
    pub max_steps_per_run: u32,
    /// Output bytes one run may accumulate (default 8 MiB, #578).
    pub max_bytes_per_run: usize,
    /// Wall-clock limit for one run; 0 = no limit (#578).
    pub max_run_secs: u32,
    /// 单条 run 的表达式求值上限（#604）：节点、`$reduce` 尺寸检查走过的字节、
    /// 数组元素扫描。逐项上限不等于总量上限，这三条才是总量的契约。
    pub max_eval_nodes: usize,
    pub max_eval_walked_bytes: usize,
    pub max_eval_scans: usize,
    /// Attempts per step when the step does not override them (#584). Stream
    /// steps default to 1 regardless.
    pub retry_attempts: u32,
    /// Hard cap on a retry backoff in milliseconds (#584).
    pub retry_backoff_max_ms: u64,
    /// Per-target in-flight limits, process-wide (#585); empty = unlimited.
    pub target_concurrency: BTreeMap<String, u32>,
    /// 人工闸门最多等多久；0 = 不限（#591）。
    pub pause_timeout_secs: u32,
    /// 步骤缓存条目上限（#594）。
    pub cache_max: usize,
}

impl Settings {
    /// The orchestration executor's bounds (#490). Parsing already rejected
    /// out-of-range values, so this only fills the defaults.
    pub fn flow(&self) -> FlowSettings {
        FlowSettings {
            max_runs: self.flow_max_runs.unwrap_or(4),
            queue: self.flow_queue.unwrap_or(64),
            runs_per_flow: self.flow_runs_per_flow.unwrap_or(1),
            parallel_steps: self.flow_parallel_steps.unwrap_or(8),
            store: self.flow_runs_store.unwrap_or(FlowStore::File),
            runs_max: self.flow_runs_max.unwrap_or(1_000),
            runs_keep_days: self.flow_runs_keep_days.unwrap_or(7),
            checkpoint: self.flow_checkpoint.unwrap_or(false),
            checkpoint_max: self.flow_checkpoint_max.unwrap_or(64),
            checkpoint_keep_days: self
                .flow_checkpoint_keep_days
                .unwrap_or_else(|| self.flow_runs_keep_days.unwrap_or(7)),
            journal: JournalSettings {
                fsync: self.flow_journal_fsync.unwrap_or_default(),
                max_events: self
                    .flow_journal_max_events
                    .unwrap_or(JournalSettings::default().max_events),
                max_bytes: self
                    .flow_journal_max_bytes
                    .unwrap_or(JournalSettings::default().max_bytes),
                on_exceed: self.flow_journal_on_exceed.unwrap_or_default(),
            },
            loop_items: self.flow_loop_items.unwrap_or_default(),
            step_output: self.flow_step_output.unwrap_or_default(),
            prune: self.flow_prune.unwrap_or(true),
            max_steps_per_run: self.flow_max_steps_per_run.unwrap_or(1024),
            max_bytes_per_run: self.flow_max_bytes_per_run.unwrap_or(8 * 1024 * 1024),
            max_run_secs: self.flow_max_run_secs.unwrap_or(0),
            max_eval_nodes: self.flow_max_eval_nodes.unwrap_or(8_000_000),
            max_eval_walked_bytes: self.flow_max_eval_walked_bytes.unwrap_or(128 * 1024 * 1024),
            max_eval_scans: self.flow_max_eval_scans.unwrap_or(8_000_000),
            retry_attempts: self.flow_retry_attempts.unwrap_or(3),
            retry_backoff_max_ms: u64::from(self.flow_retry_backoff_max_ms.unwrap_or(5000)),
            target_concurrency: self.flow_target_concurrency.clone().unwrap_or_default(),
            pause_timeout_secs: self.flow_pause_timeout_secs.unwrap_or(0),
            cache_max: self.flow_cache_max.unwrap_or(10_000) as usize,
        }
    }
}

/// Whether the parser should hand this key to the flow parser.
pub(super) fn is_key(key: &str) -> bool {
    matches!(
        key,
        "flow_max_runs"
            | "flow_queue"
            | "flow_runs_per_flow"
            | "flow_parallel_steps"
            | "flow_runs_store"
            | "flow_runs_max"
            | "flow_runs_keep_days"
            | "flow_checkpoint"
            | "flow_checkpoint_max"
            | "flow_checkpoint_keep_days"
            | "flow_journal_fsync"
            | "flow_journal_max_events"
            | "flow_journal_max_bytes"
            | "flow_journal_on_exceed"
            | "flow_loop_items"
            | "flow_step_output"
            | "flow_prune"
            | "flow_max_steps_per_run"
            | "flow_max_bytes_per_run"
            | "flow_max_run_secs"
            | "flow_max_eval_nodes"
            | "flow_max_eval_walked_bytes"
            | "flow_max_eval_scans"
            | "flow_retry_attempts"
            | "flow_retry_backoff_max_ms"
            | "flow_target_concurrency"
            | "flow_pause_timeout_secs"
            | "flow_cache_max"
    )
}

/// Parse one flow key; `None` means "not mine". Every value is range-checked,
/// including the store name, so a typo is a startup error.
pub(super) fn parse(
    settings: &mut Settings,
    key: &str,
    value: &str,
    index: usize,
) -> Option<Result<(), String>> {
    let result: Result<(), String> = match key {
        "flow_max_runs" => parse_range(value, key, index, 1, 64)
            .map(|value| settings.flow_max_runs = Some(value as usize)),
        "flow_queue" => parse_range(value, key, index, 1, 1024)
            .map(|value| settings.flow_queue = Some(value as usize)),
        "flow_runs_per_flow" => parse_range(value, key, index, 1, 16)
            .map(|value| settings.flow_runs_per_flow = Some(value as u32)),
        "flow_parallel_steps" => parse_range(value, key, index, 1, 64)
            .map(|value| settings.flow_parallel_steps = Some(value as u32)),
        "flow_runs_store" => match FlowStore::parse(value) {
            Some(store) => {
                settings.flow_runs_store = Some(store);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_runs_store {:?} (file|db)",
                index + 1,
                value
            )),
        },
        "flow_runs_max" => parse_range(value, key, index, 1, 10_000)
            .map(|value| settings.flow_runs_max = Some(value as usize)),
        "flow_runs_keep_days" => parse_range(value, key, index, 1, 365)
            .map(|value| settings.flow_runs_keep_days = Some(value as u32)),
        "flow_checkpoint" => match parse_bool(value) {
            Some(value) => {
                settings.flow_checkpoint = Some(value);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_checkpoint {:?} (on|off)",
                index + 1,
                value
            )),
        },
        "flow_checkpoint_max" => parse_range(value, key, index, 1, 10_000)
            .map(|value| settings.flow_checkpoint_max = Some(value as usize)),
        "flow_checkpoint_keep_days" => parse_range(value, key, index, 1, 365)
            .map(|value| settings.flow_checkpoint_keep_days = Some(value as u32)),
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
        "flow_journal_max_events" => parse_range(value, key, index, 0, 10_000_000)
            .map(|value| settings.flow_journal_max_events = Some(value)),
        "flow_journal_max_bytes" => parse_range(value, key, index, 0, 1_073_741_824)
            .map(|value| settings.flow_journal_max_bytes = Some(value)),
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
        "flow_loop_items" => match LoopItems::parse(value) {
            Some(policy) => {
                settings.flow_loop_items = Some(policy);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_loop_items {:?} (all|failed|none)",
                index + 1,
                value
            )),
        },
        "flow_step_output" => match StepOutput::parse(value) {
            Some(policy) => {
                settings.flow_step_output = Some(policy);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_step_output {:?} (keep|drop)",
                index + 1,
                value
            )),
        },
        "flow_prune" => match parse_bool(value) {
            Some(value) => {
                settings.flow_prune = Some(value);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_prune {:?} (on|off)",
                index + 1,
                value
            )),
        },
        "flow_max_steps_per_run" => parse_range(value, key, index, 1, 100_000)
            .map(|value| settings.flow_max_steps_per_run = Some(value as u32)),
        "flow_max_bytes_per_run" => parse_range(value, key, index, 1, 1_073_741_824)
            .map(|value| settings.flow_max_bytes_per_run = Some(value as usize)),
        "flow_max_run_secs" => parse_range(value, key, index, 0, 86_400)
            .map(|value| settings.flow_max_run_secs = Some(value as u32)),
        "flow_max_eval_nodes" => parse_range(value, key, index, 1, 100_000_000)
            .map(|value| settings.flow_max_eval_nodes = Some(value as usize)),
        "flow_max_eval_walked_bytes" => parse_range(value, key, index, 1, 1_073_741_824)
            .map(|value| settings.flow_max_eval_walked_bytes = Some(value as usize)),
        "flow_max_eval_scans" => parse_range(value, key, index, 1, 100_000_000)
            .map(|value| settings.flow_max_eval_scans = Some(value as usize)),
        "flow_retry_attempts" => parse_range(value, key, index, 1, 10)
            .map(|value| settings.flow_retry_attempts = Some(value as u32)),
        "flow_retry_backoff_max_ms" => parse_range(value, key, index, 0, 30_000)
            .map(|value| settings.flow_retry_backoff_max_ms = Some(value as u32)),
        "flow_target_concurrency" => parse_target_concurrency(value, index)
            .map(|map| settings.flow_target_concurrency = Some(map)),
        "flow_pause_timeout_secs" => parse_range(value, key, index, 0, 86_400)
            .map(|value| settings.flow_pause_timeout_secs = Some(value as u32)),
        "flow_cache_max" => parse_range(value, key, index, 1, 1_000_000)
            .map(|value| settings.flow_cache_max = Some(value as u32)),
        _ => return None,
    };
    Some(result)
}

/// `svc:4,other:8` (#585). Empty means "no limits"; unknown services are
/// allowed so a config can land before the service is installed.
fn parse_target_concurrency(value: &str, index: usize) -> Result<BTreeMap<String, u32>, String> {
    let mut map = BTreeMap::new();
    let entries: Vec<&str> = value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .collect();
    // 显式写了键就必须有内容；「不限」用「不写这个键」表达。
    if entries.is_empty() {
        return Err(format!(
            "line {}: flow_target_concurrency needs at least one <service>:<count> entry",
            index + 1
        ));
    }
    if entries.len() > 64 {
        return Err(format!(
            "line {}: flow_target_concurrency accepts at most 64 entries, got {}",
            index + 1,
            entries.len()
        ));
    }
    for entry in entries {
        let Some((service, count)) = entry.split_once(':') else {
            return Err(format!(
                "line {}: flow_target_concurrency entry {:?} must be <service>:<count>",
                index + 1,
                entry
            ));
        };
        let service = service.trim();
        let count = count.trim();
        if !valid_service_id(service) {
            return Err(format!(
                "line {}: flow_target_concurrency has an invalid service id {:?}",
                index + 1,
                service
            ));
        }
        let count: u32 = count.parse().map_err(|_| {
            format!(
                "line {}: flow_target_concurrency entry {:?} needs a positive count",
                index + 1,
                entry
            )
        })?;
        if count == 0 {
            return Err(format!(
                "line {}: flow_target_concurrency entry {:?} needs a positive count",
                index + 1,
                entry
            ));
        }
        if map.insert(service.to_string(), count).is_some() {
            return Err(format!(
                "line {}: flow_target_concurrency lists {:?} twice",
                index + 1,
                service
            ));
        }
    }
    Ok(map)
}

/// 服务 id 的形状（与 `kernel::registry::valid_id` 同一规则）：platform 层不依赖
/// kernel，所以这里保留一份本地判定，只用于配置校验。
fn valid_service_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}
