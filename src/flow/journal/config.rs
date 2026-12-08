//! journal 的配置词汇（#691）：fsync 时机、保留上限与安全边界动作。
//!
//! `svcd.conf` 用扁平键：`flow_journal_fsync`、`flow_journal_max_events`、
//! `flow_journal_max_bytes`、`flow_journal_on_exceed`。这里与
//! [`crate::platform::settings::JournalSettings`] 一一对应，store 只认这份解析
//! 后的配置。

// 配置词汇由 platform::settings 拥有（`FlowSettings.journal` 的类型）；store
// 只借用同一组枚举，避免两套 `tick/pause` 变体各写一份。
pub use crate::platform::settings::{JournalFsync as FsyncMode, JournalOnExceed as OnExceed};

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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JournalConfig {
    pub fsync: FsyncMode,
    pub limit: JournalLimit,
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
        }
    }
}

/// 先触发的那一个阈值。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LimitCause {
    Events,
    Bytes,
}

/// 超限现场。`events`/`bytes` 是触发时的计数，用来说明为什么停。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    }
}
