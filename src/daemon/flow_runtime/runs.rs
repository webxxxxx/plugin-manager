//! 按 flow 分拣 run（删定义级联用，#860）。

use std::collections::BTreeSet;

use crate::platform::log::{record, Level};

use super::FlowRuntime;

impl FlowRuntime {
    /// 按 flow 分拣 run：未终态（running/queued/paused）与终态。
    ///
    /// 读不出的 journal 无法归因到某条 flow，跳过并记 warn；删定义的调用方
    /// 据此决定是拒绝（有活动 run）还是继续清终态 run。
    pub fn runs_of_flow(&self, flow: &str) -> (Vec<String>, Vec<String>) {
        let mut active = Vec::new();
        let mut finished = Vec::new();
        let mut runs: BTreeSet<String> = self.runs.keys().cloned().collect();
        runs.extend(self.journal.list_runs());
        for run in runs {
            let Some(view) = self.view(&run) else {
                record(
                    Level::Warn,
                    &format!("flow run {run}: 删定义 {flow} 时重放失败，无法归因，跳过"),
                );
                continue;
            };
            if view.flow != flow {
                continue;
            }
            if view.status.is_terminal() {
                finished.push(run);
            } else {
                active.push(run);
            }
        }
        (active, finished)
    }
}
