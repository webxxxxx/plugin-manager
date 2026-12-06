//! journal 的配置词汇（#691）：fsync 时机、保留上限与安全边界动作。
//!
//! `svcd.conf` 用扁平键：`flow_journal_fsync`、`flow_journal_max_events`、
//! `flow_journal_max_bytes`、`flow_journal_on_exceed`。这里与
//! [`crate::platform::settings::JournalSettings`] 一一对应，store 只认这份解析
//! 后的配置。

/// 强制事件的落盘时机（ADR-0055 §4）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FsyncMode {
    /// 每条强制事件 append 后立即 fsync。
    Event,
    /// 同一 tick 的强制事件 append 后由 `commit` 一次 fsync；默认。
    #[default]
    Tick,
}

impl FsyncMode {
    pub fn parse(value: &str) -> Option<FsyncMode> {
        match value.trim().to_ascii_lowercase().as_str() {
            "event" => Some(FsyncMode::Event),
            "tick" => Some(FsyncMode::Tick),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            FsyncMode::Event => "event",
            FsyncMode::Tick => "tick",
        }
    }
}

/// 超过上限时的动作；默认 pause，不悄悄丢审计。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnExceed {
    /// 在安全边界写 snapshot、切段、删旧段。
    Compact,
    /// 停在安全边界，等操作员 compact 或提额；默认。
    #[default]
    Pause,
    /// 终态失败，保留现场。
    Fail,
}

impl OnExceed {
    pub fn parse(value: &str) -> Option<OnExceed> {
        match value.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(OnExceed::Compact),
            "pause" => Some(OnExceed::Pause),
            "fail" => Some(OnExceed::Fail),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            OnExceed::Compact => "compact",
            OnExceed::Pause => "pause",
            OnExceed::Fail => "fail",
        }
    }
}

/// 保留上限。0 表示不限；`max_bytes` 只算 journal segments，不算 blob。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalLimit {
    pub max_events: u64,
    pub max_bytes: u64,
    pub on_exceed: OnExceed,
}

impl Default for JournalLimit {
    fn default() -> JournalLimit {
        JournalLimit {
            max_events: 50_000,
            max_bytes: 64 * 1024 * 1024,
            on_exceed: OnExceed::Pause,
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
            fsync: match settings.fsync {
                crate::platform::settings::JournalFsync::Event => FsyncMode::Event,
                crate::platform::settings::JournalFsync::Tick => FsyncMode::Tick,
            },
            limit: JournalLimit {
                max_events: settings.max_events,
                max_bytes: settings.max_bytes,
                on_exceed: match settings.on_exceed {
                    crate::platform::settings::JournalOnExceed::Compact => OnExceed::Compact,
                    crate::platform::settings::JournalOnExceed::Pause => OnExceed::Pause,
                    crate::platform::settings::JournalOnExceed::Fail => OnExceed::Fail,
                },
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
        assert_eq!(FsyncMode::Event.as_str(), "event");
        assert_eq!(FsyncMode::Tick.as_str(), "tick");
        assert_eq!(OnExceed::Compact.as_str(), "compact");
        assert_eq!(OnExceed::Pause.as_str(), "pause");
        assert_eq!(OnExceed::Fail.as_str(), "fail");
        assert_eq!(JournalConfig::default().limit.max_events, 50_000);
        assert_eq!(JournalConfig::default().limit.max_bytes, 64 * 1024 * 1024);
    }
}
