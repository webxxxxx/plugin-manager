//! 调用统计的发线（ADR-0024）：监督循环按 `stats_interval_secs` 判到期，把每个
//! 槽的累计指标写成一行，落进独立的 `stats.log`。
//!
//! 写侧只借 `LogSink` 与 ADR-0022 的行契约，不经过 `LogWriter` 的 `log_level`
//! 过滤：统计是时序指标，不是诊断日志，`log_level = warn` 不应该让它静默消失。
//! `log` 总开关、`log_max_bytes` 与 `log_rotations` 仍然生效（同一个汇、同一套
//! 轮转预算，不新增尺寸键）。`stats_interval_secs = 0` 时连文件都不打开。

use std::time::Duration;

use crate::platform::clock::Clock;
use crate::platform::limits::Limits;
use crate::platform::log::{self, Level, LogSink};
use crate::platform::paths::Paths;

/// 一个进程一个 `stats.log` 写入器：周期判定、轮转与行格式化都在这里。
pub(crate) struct StatsLog {
    /// 落盘周期（毫秒）；0 表示关闭。
    interval_ms: u64,
    /// 下一个到期时刻（单调毫秒）。
    next_ms: u64,
    /// `None` 表示关闭（周期为 0，或文件打不开）：既不写文件也不占定时器。
    sink: Option<LogSink>,
    clock: Clock,
}

impl StatsLog {
    /// 按组合根派生的 `limits` 打开 `stats.log`；`interval_secs` 为 0 时不建文件。
    pub(crate) fn open(paths: &Paths, limits: &Limits, interval_secs: u64, clock: Clock) -> Self {
        let interval_ms = interval_secs.saturating_mul(1000);
        let sink = if interval_ms == 0 {
            None
        } else {
            match LogSink::open(&paths.logs_dir, "stats", limits) {
                Ok(sink) => Some(sink),
                Err(error) => {
                    // 一个打不开的统计文件不该拖垮监督循环：报一次，然后当作关闭。
                    warn!("stats: cannot open stats.log: {}", error);
                    None
                }
            }
        };
        StatsLog {
            interval_ms,
            next_ms: interval_ms,
            sink,
            clock,
        }
    }

    /// 到点了吗？到点就推进到下一个周期，并返回 `true`。
    ///
    /// 循环被卡住跨过多个周期时只补一次，下一次从 `now` 重新起算（与 rescan
    /// 定时器同一个口径）。
    pub(crate) fn due(&mut self, now_ms: u64) -> bool {
        if self.sink.is_none() || self.interval_ms == 0 || now_ms < self.next_ms {
            return false;
        }
        self.next_ms = now_ms.saturating_add(self.interval_ms);
        true
    }

    /// 下一个到期时刻还有多久；关闭时返回 `None`，让监督循环不必为它醒来。
    pub(crate) fn next_wait(&self, now_ms: u64) -> Option<Duration> {
        self.sink
            .as_ref()
            .map(|_| Duration::from_millis(self.next_ms.saturating_sub(now_ms)))
    }

    /// 写一行统计。`message` 是槽给的键值对消息体（服务 id 打头），时间列、
    /// 级别列与来源列由行契约补上。写失败按其它日志汇的惯例静默丢弃。
    pub(crate) fn write(&mut self, message: &str) {
        let Some(sink) = self.sink.as_mut() else {
            return;
        };
        let line = log::format_line(
            self.clock.epoch_ms(),
            Level::Info,
            crate::platform::stats_line::SOURCE,
            message,
        );
        let _ = sink.line(&line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::{self, TempDir};

    fn open(dir: &TempDir, interval_secs: u64, epoch_ms: u64) -> (Paths, StatsLog) {
        let paths = Paths::under(&dir.0);
        let log = StatsLog::open(
            &paths,
            &test_support::limits(),
            interval_secs,
            Clock::fixed(epoch_ms),
        );
        (paths, log)
    }

    #[test]
    fn an_interval_of_zero_never_opens_the_file() {
        let dir = TempDir::new();
        let (paths, mut log) = open(&dir, 0, 1_700_000_000_000);

        for now in [0, 1, 300_000, u64::MAX] {
            assert!(!log.due(now), "the closed interval must never be due");
            assert_eq!(log.next_wait(now), None);
        }
        log.write("demo calls=1");
        assert!(
            !log::log_file(&paths.logs_dir, "stats").exists(),
            "0 must produce no stats.log at all"
        );
    }

    #[test]
    fn the_flush_is_due_once_per_interval_and_writes_one_contract_line() {
        let dir = TempDir::new();
        let (paths, mut log) = open(&dir, 300, 1_700_000_000_123);

        assert!(!log.due(299_999), "not due one millisecond early");
        assert!(log.due(300_000), "the first line lands one interval in");
        log.write("demo calls=1 errors=0 in_flight=0 sum_ms=100 max_ms=100 age_s=0 last_s_ago=0 cap.echo=1");
        assert!(!log.due(300_000), "one flush per interval");
        assert!(!log.due(599_999));
        assert!(log.due(600_000));

        let text =
            std::fs::read_to_string(log::log_file(&paths.logs_dir, "stats")).expect("stats.log");
        assert_eq!(
            text,
            "2023-11-14T22:13:20.123Z INFO  stats demo calls=1 errors=0 in_flight=0 \
             sum_ms=100 max_ms=100 age_s=0 last_s_ago=0 cap.echo=1\n"
        );
    }

    #[test]
    fn next_wait_points_at_the_next_flush_and_never_exceeds_one_interval() {
        let dir = TempDir::new();
        let (_, log) = open(&dir, 300, 0);
        assert_eq!(log.next_wait(0), Some(Duration::from_millis(300_000)));
        assert_eq!(log.next_wait(299_000), Some(Duration::from_millis(1_000)));
    }

    #[test]
    fn lines_are_written_with_the_stats_source_and_info_level() {
        let dir = TempDir::new();
        let (paths, mut log) = open(&dir, 1, 1_700_000_000_000);
        assert!(log.due(1_000));
        log.write("demo calls=2");
        let text =
            std::fs::read_to_string(log::log_file(&paths.logs_dir, "stats")).expect("stats.log");
        let line = text.lines().next().expect("one line");
        assert_eq!(log::parse_level(line), Some(Level::Info), "{line}");
        assert!(line.contains(" stats demo calls=2"), "{line}");
    }

    /// 统计文件独立于运维日志，尺寸与份数沿用 `log_max_bytes` / `log_rotations`
    /// （ADR-0024：不新增尺寸键）。
    #[test]
    fn the_stats_file_is_separate_and_uses_the_shared_rotation_limit() {
        let dir = TempDir::new();
        let paths = Paths::under(&dir.0);
        let mut limits = crate::platform::limits::test_default();
        limits.log_max_bytes = 1024;
        limits.log_rotations = 2;
        let mut log = StatsLog::open(&paths, &limits, 1, Clock::fixed(1_700_000_000_000));

        assert!(log.due(1_000));
        let message = format!("demo calls=1 {}", "x".repeat(600));
        for _ in 0..4 {
            log.write(&message);
        }

        assert!(
            log::log_file(&paths.logs_dir, "stats").is_file(),
            "the stats sink writes its own file"
        );
        assert!(
            paths.logs_dir.join("stats.log.1").is_file(),
            "the shared log_max_bytes forces a rotation"
        );
        assert!(
            !paths.logs_dir.join("stats.log.2").exists(),
            "the shared log_rotations caps the generations"
        );
        assert!(
            !paths.logs_dir.join("svcd.log").exists(),
            "statistics must not land in svcd.log"
        );
        assert!(
            !paths.logs_dir.join("demo.log").exists(),
            "statistics must not land in a service log"
        );
    }
}
