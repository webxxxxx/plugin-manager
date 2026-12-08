//! 编排日志 `flows.log`（P4，#726）：ADR-0022 的行格式，source 固定 `flows`。
//!
//! 这是 v1 引擎删除后 `flows.log` 的唯一写入端。行格式必须与 ADR-0022 一致
//! （`<stamp> <LEVEL> <source> <message>`），因为 `daemon/blocking.rs` 的
//! `LogBase::Flow` tail 与 `GET /api/v1/flows/logs?level=` 直接按这份文件过滤。
//!
//! 打开失败是 fail-open：编排日志停写，daemon 照常启动，平台日志里写明原因
//! （和 v1 一样）。写失败只记一条平台 warn，不把控制动作连带失败。

use std::io;
use std::path::{Path, PathBuf};

use crate::flow::policy::{Clock, SystemClock};
use crate::platform::limits::Limits;
use crate::platform::log::{self, format_line, Level, LogSink};

/// `flows.log` 的写入端。`None` 的 sink 表示打开失败：`line` 静默丢弃，
/// `clear` 退回直接删文件，daemon 不会因为编排日志不可用而失败。
pub(in crate::daemon) struct FlowLog {
    sink: Option<LogSink>,
    dir: PathBuf,
    rotations: usize,
}

impl FlowLog {
    pub fn open(dir: &Path, limits: &Limits) -> FlowLog {
        match LogSink::open(dir, "flows", limits) {
            Ok(sink) => FlowLog {
                sink: Some(sink),
                dir: dir.to_path_buf(),
                rotations: limits.log_rotations,
            },
            Err(error) => {
                log::record(
                    Level::Warn,
                    &format!(
                        "flows.log 打不开（{}），编排日志本次停写：{error}",
                        dir.display()
                    ),
                );
                FlowLog {
                    sink: None,
                    dir: dir.to_path_buf(),
                    rotations: limits.log_rotations,
                }
            }
        }
    }

    /// 写一行：`<stamp> <LEVEL> flows <message>`。时间取系统时钟。
    pub fn line(&mut self, level: Level, message: &str) {
        let Some(sink) = self.sink.as_mut() else {
            return;
        };
        let line = format_line(SystemClock.now_ms(), level, "flows", message);
        if let Err(error) = sink.line(&line) {
            log::record(Level::Warn, &format!("flows.log 写入失败：{error}"));
        }
    }

    /// 清空 `flows.log` 与轮转文件。走 `LogSink::reset` 同一条路径：先关句柄
    /// 再删文件，Windows 上才不会出现「删了但进程还往里写」（#262）。
    /// 打开失败时退回直接删文件，清空操作本身仍然有效。
    pub fn clear(&mut self) -> io::Result<usize> {
        match self.sink.as_mut() {
            Some(sink) => sink.reset(),
            None => crate::platform::log::remove_log_files(&self.dir, "flows", self.rotations),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    fn flow_log(dir: &Path) -> FlowLog {
        FlowLog {
            sink: Some(LogSink::open_with(dir, "flows", 64 * 1024, 3, true).expect("open")),
            dir: dir.to_path_buf(),
            rotations: 3,
        }
    }

    /// `flows.log` 必须是 ADR-0022 的行格式，否则 tail 的 level 过滤读不出
    /// 级别、控制台会把它当旧格式全量放行。
    #[test]
    fn lines_carry_the_shared_stamp_level_and_source_columns() {
        let dir = TempDir::new();
        let mut log = flow_log(&dir.0);
        log.line(Level::Info, "flow demo@1.0.0 起 run run-1");
        log.line(Level::Error, "run run-1 失败");

        let all = crate::platform::log::tail_log(&dir.0, Some("flows"), 10, None).expect("tail");
        assert!(
            all.contains(" INFO  flows flow demo@1.0.0 起 run run-1"),
            "{all}"
        );
        assert!(all.contains(" ERROR flows run run-1 失败"), "{all}");

        let errors = crate::platform::log::tail_log(&dir.0, Some("flows"), 10, Some(Level::Error))
            .expect("tail");
        assert_eq!(errors.lines().count(), 1, "{errors}");
        assert!(errors.contains("run run-1 失败"), "{errors}");
    }

    /// clear 之后 sink 仍然可写：清空不是关掉日志，下一行落进新文件。
    #[test]
    fn clear_truncates_the_file_and_keeps_the_sink_writable() {
        let dir = TempDir::new();
        let mut log = flow_log(&dir.0);
        log.line(Level::Info, "before clear");
        assert!(log.clear().expect("clear") >= 1);
        let empty = crate::platform::log::tail_log(&dir.0, Some("flows"), 10, None).expect("tail");
        assert_eq!(empty, "");

        log.line(Level::Info, "after clear");
        let after = crate::platform::log::tail_log(&dir.0, Some("flows"), 10, None).expect("tail");
        assert!(after.contains(" INFO  flows after clear"), "{after}");
    }
}
