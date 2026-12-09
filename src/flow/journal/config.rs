//! journal 的配置词汇（#691）：fsync 时机、保留上限、单事件上限与安全边界动作。
//!
//! `svcd.conf` 用扁平键：`flow_journal_fsync`、`flow_journal_max_events`、
//! `flow_journal_max_bytes`、`flow_journal_on_exceed`、
//! `flow_journal_max_event_bytes`，加上输出内联上限
//! `flow_output_inline_bytes` 与输出保留三键 `flow_retention*`（#798 / #801，
//! 与 journal 配置同一份 `FlowSettings`）。这里与
//! [`crate::platform::settings::JournalSettings`] 一一对应，store 只认这份
//! 解析后的配置。

// 配置词汇由 platform::settings 拥有（`FlowSettings` 的类型）；store 只借用
// 同一组枚举，避免两套 `tick/pause` 变体各写一份。
pub use crate::platform::settings::{
    JournalFsync as FsyncMode, JournalOnExceed as OnExceed, RetentionSettings,
};

use crate::flow::event::MAX_EVENT_BYTES;

/// 保留上限。0 表示不限；`max_bytes` 只算 journal segments，不算 blob。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalLimit {
    pub max_events: u64,
    pub max_bytes: u64,
    pub on_exceed: OnExceed,
}

impl Default for JournalLimit {
    fn default() -> JournalLimit {
        let settings = crate::platform::settings::JournalSettings::default();
        JournalLimit {
            max_events: settings.max_events,
            max_bytes: settings.max_bytes,
            on_exceed: settings.on_exceed,
        }
    }
}

/// journal 的完整配置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalConfig {
    pub fsync: FsyncMode,
    pub limit: JournalLimit,
    /// 单条事件的序列化上限（#792）。journal 的 run 创建时写进 meta，之后
    /// 读写两端都以 meta 为准；改配置只影响新 run。
    pub max_event_bytes: usize,
    /// 节点/run 输出内联进事件的字节上限（#798）。超过它就把完整值写成 run
    /// 的 blob、事件只留引用 + preview；0 = 一律写 blob。
    ///
    /// 它不是事件放得下的保证：`RunLog` 还会拿 writer 的 `max_event_bytes`
    /// 检查真实序列化后的事件，放不下就改走 blob（并压缩 preview），避免两个
    /// 配置互相独立时写出 writer 拒绝的事件。
    pub output_inline_bytes: usize,
    /// 输出保留策略（#801）：迭代边界（map/loop/recursion 帧）与 run 终态
    /// 释放哪些输出 blob。
    /// 放在这里是因为引擎每条路径都能从 `RunLog::store()` 拿到同一份配置，
    /// 子 run 也继承同一个 store；它不写进 `journal.meta`，改配置只影响新写入。
    pub retention: RetentionSettings,
}

impl Default for JournalConfig {
    fn default() -> JournalConfig {
        JournalConfig {
            fsync: FsyncMode::default(),
            limit: JournalLimit::default(),
            max_event_bytes: MAX_EVENT_BYTES,
            output_inline_bytes: crate::platform::settings::OUTPUT_INLINE_BYTES_DEFAULT as usize,
            retention: RetentionSettings::default(),
        }
    }
}

impl JournalConfig {
    /// 从 daemon 的有效配置取：journal 键 + 同一份 `FlowSettings` 里的
    /// 输出内联上限与保留策略（两者都不写进 `journal.meta`，按当前配置生效）。
    pub fn from_flow(flow: &crate::platform::settings::FlowSettings) -> JournalConfig {
        let mut config = JournalConfig::from(flow.journal);
        config.output_inline_bytes = flow.output_inline_bytes;
        config.retention = flow.retention;
        config
    }
}

impl From<crate::platform::settings::JournalSettings> for JournalConfig {
    fn from(settings: crate::platform::settings::JournalSettings) -> JournalConfig {
        JournalConfig {
            fsync: settings.fsync,
            limit: JournalLimit {
                max_events: settings.max_events,
                max_bytes: settings.max_bytes,
                on_exceed: settings.on_exceed,
            },
            max_event_bytes: settings.max_event_bytes as usize,
            output_inline_bytes: crate::platform::settings::OUTPUT_INLINE_BYTES_DEFAULT as usize,
            retention: RetentionSettings::default(),
        }
    }
}

/// 先触发的那一个阈值。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitCause {
    Events,
    Bytes,
}

impl LimitCause {
    /// 稳定的机器可读拼写；与 serde 的 `snake_case` 一致，日志与视图共用。
    pub fn as_str(self) -> &'static str {
        match self {
            LimitCause::Events => "events",
            LimitCause::Bytes => "bytes",
        }
    }
}

/// 超限现场。`events`/`bytes` 是触发时的计数，用来说明为什么停。
///
/// 它原样进 `run.paused(journal_limit)` 的 payload 与 `RunView`：控制台报
/// 「为什么停」只用 store 给的计数，不在引擎里另算一份（#800）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LimitHit {
    pub events: u64,
    pub bytes: u64,
    pub cause: LimitCause,
}

/// 安全边界的判定结果。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Boundary {
    Continue,
    /// 停在边界等操作员；writer 仍然可用，但要先处理上限。
    Paused(LimitHit),
    /// 已 compact；`from..=to` 是被删掉并写进 `journal.truncated` 的区间。
    Compacted {
        from: u64,
        to: u64,
    },
    /// 按 `on_exceed = fail` 终态失败；journal 现场保留。
    Failed(LimitHit),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_modes_round_trip_their_documented_spellings() {
        assert_eq!(FsyncMode::parse("event"), Some(FsyncMode::Event));
        assert_eq!(FsyncMode::parse(" TICK "), Some(FsyncMode::Tick));
        assert_eq!(FsyncMode::parse("always"), None);
        assert_eq!(OnExceed::parse("compact"), Some(OnExceed::Compact));
        assert_eq!(OnExceed::parse("pause"), Some(OnExceed::Pause));
        assert_eq!(OnExceed::parse("fail"), Some(OnExceed::Fail));
        assert_eq!(OnExceed::parse("drop"), None);
        assert_eq!(FsyncMode::default(), FsyncMode::Tick);
        assert_eq!(OnExceed::default(), OnExceed::Pause);
        assert_eq!(JournalConfig::default().limit.max_events, 50_000);
        assert_eq!(JournalConfig::default().limit.max_bytes, 64 * 1024 * 1024);
        assert_eq!(
            JournalConfig::default().max_event_bytes,
            crate::flow::event::MAX_EVENT_BYTES
        );
        assert_eq!(
            JournalConfig::default().output_inline_bytes,
            crate::platform::settings::OUTPUT_INLINE_BYTES_DEFAULT as usize
        );
    }
}
