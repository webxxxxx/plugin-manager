//! The executor side of orchestration: value evaluation, run records, the
//! scheduler and the composite carrier (#498).
//!
//! Everything here depends on `kernel` and `platform` only. Step calls go
//! through the `StepCalls` seam, whose implementation lives in `daemon` so the
//! orchestrate domain never imports supervise (no module cycle).

use crate::platform::log::{format_line, Level, LogSink};

#[cfg(test)]
mod bench;
pub mod cache;
pub mod calls;
pub mod checkpoint;
pub mod engine;
pub mod eval;
pub mod journal;
mod notify;
pub mod resume;
pub mod run;
pub mod store;

/// One `flows.log` line: the shared `<stamp> <LEVEL> <source> <message>` shape
/// (ADR-0022) with source `flows`. Steps, the engine and completion
/// notifications share this spelling, so `GET /api/v1/flows/logs?level=...`
/// filters this file the same way it filters `svcd.log`. The line still goes
/// straight to the sink: `flows.log` is a run journal, so a configured
/// `log_level` must not drop run events from it.
/// 记录内联预览的上限（8 KiB）；step 输出、事件与 run 输入预览共用。
pub(crate) const PREVIEW_BYTES: usize = 8 * 1024;

/// JSON 序列化后的字节数：只数不落盘。
///
/// 预算检查（run 字节、`$reduce` acc、stream 值）只关心大小；用计数 sink
/// 走 `to_writer`，避免为每次检查分配一个完整的 `Vec<u8>`。
pub(crate) fn json_bytes(value: &serde_json::Value) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(buf.len());
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    match serde_json::to_writer(&mut count, value) {
        Ok(()) => count.0,
        Err(_) => usize::MAX,
    }
}

pub(super) fn log_line(log: &mut Option<LogSink>, epoch_ms: u64, level: Level, message: &str) {
    if let Some(sink) = log.as_mut() {
        let _ = sink.line(&format_line(epoch_ms, level, "flows", message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    /// `flows.log` must use ADR-0022's line shape, otherwise the reader sees
    /// an "old" line and the console's level filter passes everything (#559).
    #[test]
    fn log_lines_carry_a_level_the_reader_can_filter() {
        let dir = TempDir::new();
        let mut log =
            Some(LogSink::open_with(&dir.0, "flows", 64 * 1024, 3, true).expect("open flows log"));
        log_line(&mut log, 1_700_000_000_000, Level::Info, "run r-1 started");
        log_line(&mut log, 1_700_000_000_001, Level::Error, "run r-1 failed");
        let all = crate::platform::log::tail_log(&dir.0, Some("flows"), 10, None).expect("tail");
        assert!(all.contains(" INFO  flows run r-1 started"), "{all}");
        assert!(all.contains(" ERROR flows run r-1 failed"), "{all}");
        let errors = crate::platform::log::tail_log(&dir.0, Some("flows"), 10, Some(Level::Error))
            .expect("tail");
        assert_eq!(errors.lines().count(), 1, "{errors}");
        assert!(errors.contains("run r-1 failed"), "{errors}");
    }
}
