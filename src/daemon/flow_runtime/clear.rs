//! 清空 run 的运行数据：终态直接删，勾选 `include_active` 时先取消未结束的
//! run 并等线程退出，再删 journal、文档快照与 blobs。

use std::time::{Duration, Instant};

use crate::flow::run::RunStatus;
use crate::platform::log::{record, Level};

use super::{ClearReport, FlowRuntime};

/// 强制清空时等待未结束 run 退出线程的总时限。取消令牌让暂停的 run 立刻
/// 收口；运行中的 run 在等宿主回包时也会被令牌唤醒。超过时限的留给重试，
/// 不在这条控制路径上久等。
const STOP_GRACE: Duration = Duration::from_secs(2);

impl FlowRuntime {
    /// 清空 run 的运行数据：journal 与 `<run>.flow.json` 文档快照。
    ///
    /// 终态 run 直接删；`running / queued / paused` 的 run 默认保留并计入
    /// `skipped`。`include_active` 为真时先取消这些 run 并等线程退出，再删
    /// 数据。`flow` 过滤只影响本流的 run，别的流既不删也不报。
    /// 终态但文件删不掉的也计入 `skipped`，并留一条编排日志（Windows 上
    /// 句柄未释放是典型原因）。
    pub fn clear_runs(&mut self, flow: Option<&str>, include_active: bool) -> ClearReport {
        let mut report = ClearReport::default();
        // 先取并集：刚结束但还没被 `reap` 的 run 仍在 `self.runs` 里。
        let mut runs: std::collections::BTreeSet<String> = self.runs.keys().cloned().collect();
        runs.extend(self.journal.list_runs());
        for run in runs {
            let Some(view) = self.view(&run) else {
                record(
                    Level::Warn,
                    &format!("flow run {run}: 清空时重放失败，跳过"),
                );
                report.skipped.push(run);
                continue;
            };
            if matches!(flow, Some(flow) if view.flow != flow) {
                continue;
            }
            if !view.status.is_terminal() {
                if !include_active {
                    report.skipped.push(run);
                    continue;
                }
                // 每条 run 各自计时：一条卡住的 run 不能吃掉后面 run 的等待预算。
                if !self.stop_for_clear(&run, Instant::now() + STOP_GRACE) {
                    let detail = format!("flow run {run}: 取消超时，运行数据未清空（可稍后重试）");
                    record(Level::Warn, &detail);
                    self.log.line(Level::Warn, &detail);
                    report.skipped.push(run);
                    continue;
                }
            }
            // 终态 run 的线程可能还没被回收；先 join 再删文件，Windows 上才
            // 不会因为写端句柄未释放而删不掉。
            if let Some(active) = self.runs.remove(&run) {
                let _ = active.handle.join();
            }
            self.workers.forget_run(&run);
            self.pending_resumes.remove(&run);
            self.request_deadlines.remove(&run);
            match self.journal.remove(&run) {
                Ok(_) => {
                    self.hub.forget(&run);
                    self.log.line(
                        Level::Info,
                        &format!("run {run}: 运行数据已清空（flow {}）", view.flow),
                    );
                    report.deleted.push(run);
                }
                Err(error) => {
                    record(
                        Level::Warn,
                        &format!("flow run {run}: journal 删不掉，保留：{error}"),
                    );
                    self.log.line(
                        Level::Warn,
                        &format!("run {run}: 运行数据删不掉，保留：{error}"),
                    );
                    report.skipped.push(run);
                }
            }
        }
        report
    }

    /// 强制清空时取消一条未结束的 run，并等它的线程退出。
    ///
    /// 取消令牌会让 worker 在等宿主回包时立刻放弃等待（见 worker 的宿主桥），
    /// 所以调用方即使占着事件循环，run 也能自行收口。超过时限仍没退出
    /// 的 run 返回 `false`，由调用方保留它的运行数据。
    fn stop_for_clear(&mut self, run: &str, deadline: Instant) -> bool {
        if self
            .view(run)
            .is_some_and(|view| view.status == RunStatus::Parked)
        {
            let _ = self.cancel(run, Some("清空运行数据".to_string()));
            return !self.runs.contains_key(run);
        }
        let Some(active) = self.runs.get(run) else {
            // 没有推进线程的 run（子 run 或孤儿 journal）没有可等的线程。
            return true;
        };
        let _ = self.request_cancel(run, Some("清空运行数据".to_string()));
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return active.done.try_recv().is_ok();
        }
        match active.done.recv_timeout(remaining) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => true,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => false,
        }
    }
}
