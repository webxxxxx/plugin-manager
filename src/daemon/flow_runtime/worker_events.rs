//! Worker 控制面结果回灌到 parked 恢复队列，以及 tick 驱动的租约/超时结算。

use serde_json::Value;

use crate::kernel::failure::ProblemError;
use crate::platform::log::{record, Level};

use super::{FlowRuntime, Principal};

impl FlowRuntime {
    /// daemon 桥接层调用前刷新 provider 当前契约版本；claim 只领取版本匹配的
    /// WorkUnit，不匹配时保留排队而不是切换 provider。
    pub(in crate::daemon) fn observe_provider_version(
        &mut self,
        provider: &str,
        version: Option<String>,
    ) {
        self.workers.observe_provider_version(provider, version);
    }

    /// `svcd.call` 的 `flow` 服务里的 `worker.*` 控制面。
    pub(in crate::daemon) fn worker_command(
        &mut self,
        principal: &Principal,
        capability: &str,
        arguments: &Value,
        now_ms: u64,
    ) -> Result<Value, ProblemError> {
        let finish = capability == "worker.finish";
        let result = self
            .workers
            .command(principal, capability, arguments, now_ms);
        let dirty = self.workers.take_dirty_runs();
        let finished_run = if finish {
            result
                .as_ref()
                .ok()
                .and_then(|value| value.get("run_id"))
                .and_then(Value::as_str)
                .map(str::to_string)
        } else {
            None
        };
        if !dirty.is_empty() || finished_run.is_some() {
            for run in dirty {
                self.pending_resumes.insert(run.clone());
                self.refresh_request_deadline(&run);
            }
            if let Some(run) = finished_run {
                self.pending_resumes.insert(run.clone());
                self.refresh_request_deadline(&run);
            }
            // finish 已经 commit；旧图线程若还没发 done，交给下一次 tick 继续。
            self.reap();
            self.resume_pending_parked();
        }
        result
    }

    /// tick 里结算到期的租约与活动超时；失败只记日志，不让事件循环停摆。
    pub(super) fn expire_worker_leases(&mut self, now_ms: u64) {
        if let Err(error) = self.workers.expire_leases(now_ms) {
            record(
                Level::Warn,
                &format!("flow worker: 结算过期租约失败：{}", error.detail),
            );
        }
        let dirty = self.workers.take_dirty_runs();
        if dirty.is_empty() {
            return;
        }
        for run in dirty {
            self.pending_resumes.insert(run.clone());
            self.refresh_request_deadline(&run);
        }
    }
}
