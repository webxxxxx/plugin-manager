//! worker 释放/唤起 seam（DEP-2 / DEP-3，#746）。
//!
//! 平台可以在空闲时释放执行 run 的进程，按需再唤起一个。v4 的 run 状态本来
//! 就以 journal 为权威（ADR-0055），暂停态（gate / wait_input / wait /
//! interrupted）跨进程可恢复（ADR-0061），所以**唤起不需要新状态机**：打开
//! journal、从暂停或未决处继续，就是现有的恢复路径。释放只缺一条判定：现在
//! 杀进程会不会丢掉在飞的工作。
//!
//! 本模块只做接口与判定，不含平台代理、网络调用或空闲计时器：
//!
//! - [`release`]：给一组 run 视图，判定能否安全释放；能，就问 [`WorkerHost`]
//!   要不要先把状态外化（hosted 模式的平台状态不在本地）。
//! - [`wake`]：唤起后通知 host，返回要恢复的 run；恢复本身仍由调用方用现有
//!   `engine::recover` / `drive` 完成。
//! - [`Standalone`]：本仓库提供的唯一 host 实现——状态就在本地 journal，
//!   断网、无账号也能释放与唤起。
//!
//! **不在这里做的事**：停接新 run、等在飞结算、flush journal——它们分别属于
//! 准入队列、调度器与 `RunLog::commit`，调用方按现有路径做；seam 只回答
//! 「现在能不能杀」与「起来之后恢复什么」。因此离线证明是结构性的：本模块
//! 没有网络/平台代码，`Standalone` 的两个方法只返回 `Ok(())`，单机路径上
//! 除了本地 journal 不触碰任何东西。
//!
//! 单实现 seam 的例外说明与 P4 接线要求见
//! [ADR-0064](../../docs/adr/0064-worker-release-wake-seam.md)。

use super::run::{RunStatus, RunView};

/// 平台侧的 worker 生命周期钩子；本仓库不实现任何平台代理。
pub trait WorkerHost {
    /// 进程被杀之前：把本地 journal 之外的状态外化。返回 `Err` 表示平台侧
    /// 没准备好，释放必须放弃。
    fn before_release(&mut self, runs: &[RunView]) -> Result<(), String>;
    /// 进程起来之后：从平台状态恢复（本地 journal 仍是权威）。
    fn after_wake(&mut self) -> Result<(), String>;
}

/// 单机部署：状态就在本地 journal，释放与唤起都不需要外部动作。
pub struct Standalone;

impl WorkerHost for Standalone {
    fn before_release(&mut self, _runs: &[RunView]) -> Result<(), String> {
        Ok(())
    }

    fn after_wake(&mut self) -> Result<(), String> {
        Ok(())
    }
}

/// 一次释放请求的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseReport {
    /// 交给 host 接管、可以杀进程的 run。
    pub released: Vec<String>,
    /// 不安全的 run；非空时 `released` 一定为空（释放是整体判定）。
    pub blocked: Vec<Blocked>,
}

impl ReleaseReport {
    pub fn safe(&self) -> bool {
        self.blocked.is_empty()
    }
}

/// 一个挡住释放的 run。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    pub run: String,
    pub status: RunStatus,
    pub detail: String,
}

/// 判定这组 run 能不能释放，能就交给 host 外化状态。
///
/// 安全集合是「终态 + 暂停」：暂停的 run 状态在 journal 里，唤起后可以继续；
/// `running` / `queued` 不安全——在飞调用的裁决是恢复策略（ADR-0061 的
/// effect/idempotent 分流）的事，释放不替它裁决，也不静默丢。
pub fn release<H: WorkerHost + ?Sized>(host: &mut H, runs: &[RunView]) -> ReleaseReport {
    let blocked: Vec<Blocked> = runs.iter().filter_map(blocked_run).collect();
    if !blocked.is_empty() {
        return ReleaseReport {
            released: Vec::new(),
            blocked,
        };
    }
    match host.before_release(runs) {
        Ok(()) => ReleaseReport {
            released: runs.iter().map(|run| run.run_id.clone()).collect(),
            blocked: Vec::new(),
        },
        Err(detail) => ReleaseReport {
            released: Vec::new(),
            blocked: runs
                .iter()
                .map(|run| Blocked {
                    run: run.run_id.clone(),
                    status: run.status,
                    detail: format!("host 拒绝释放：{detail}"),
                })
                .collect(),
        },
    }
}

fn blocked_run(run: &RunView) -> Option<Blocked> {
    if run.status.is_terminal() || matches!(run.status, RunStatus::Paused | RunStatus::Parked) {
        return None;
    }
    let detail = match run.status {
        RunStatus::Queued => "排队中：先 cancel 或等它开始".to_string(),
        RunStatus::Running => {
            "在飞：先等它结算或 cancel；cancel 会把它落到终态，之后可释放。被中断节点的 \
             effect/idempotent 裁决发生在唤起后的恢复路径（ADR-0061），释放不替它裁决"
                .to_string()
        }
        // 终态与暂停已在上面排除。
        RunStatus::Paused
        | RunStatus::Parked
        | RunStatus::Succeeded
        | RunStatus::Failed
        | RunStatus::Cancelled => return None,
    };
    Some(Blocked {
        run: run.run_id.clone(),
        status: run.status,
        detail,
    })
}

/// 唤起后要恢复哪些 run：非终态的全部返回；终态的留档不动。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeReport {
    pub resume: Vec<String>,
    pub keep: Vec<String>,
}

/// 通知 host 进程已唤起，并给出恢复清单。
///
/// 恢复本身不在这里做：调用方用现有 `RunLog::open` + `engine::recover` /
/// `drive` 继续，和 daemon 重启走同一条路。
pub fn wake<H: WorkerHost + ?Sized>(host: &mut H, runs: &[RunView]) -> Result<WakeReport, String> {
    host.after_wake()?;
    let mut report = WakeReport {
        resume: Vec::new(),
        keep: Vec::new(),
    };
    for run in runs {
        if run.status.is_terminal() {
            report.keep.push(run.run_id.clone());
        } else {
            report.resume.push(run.run_id.clone());
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::run::PauseReason;

    /// 记录调用次数的 host；平台侧行为在测试里显式写出来。
    #[derive(Default)]
    struct Recorder {
        released: usize,
        woken: usize,
        refuse: bool,
    }

    impl WorkerHost for Recorder {
        fn before_release(&mut self, _runs: &[RunView]) -> Result<(), String> {
            self.released += 1;
            if self.refuse {
                Err("外部状态不可写".into())
            } else {
                Ok(())
            }
        }

        fn after_wake(&mut self) -> Result<(), String> {
            self.woken += 1;
            if self.refuse {
                Err("外部状态不可读".into())
            } else {
                Ok(())
            }
        }
    }

    /// 只要被调用就失败：证明某条路径没有平台回调。
    struct Forbidden;

    impl WorkerHost for Forbidden {
        fn before_release(&mut self, _runs: &[RunView]) -> Result<(), String> {
            panic!("释放判定不该在有不安全 run 时咨询 host");
        }

        fn after_wake(&mut self) -> Result<(), String> {
            panic!("测试路径不该唤起 host");
        }
    }

    fn view(id: &str, status: RunStatus) -> RunView {
        serde_json::from_value(serde_json::json!({
            "run_id": id,
            "flow": "f",
            "version": "1.0.0",
            "status": status,
            "nodes": {},
            "last_seq": 0
        }))
        .expect("run view")
    }

    fn paused(id: &str, reason: PauseReason) -> RunView {
        let mut view = view(id, RunStatus::Paused);
        view.pause_reason = Some(reason);
        view
    }

    #[test]
    fn an_idle_worker_releases_and_tells_the_host() {
        let mut host = Recorder::default();
        let report = release(&mut host, &[]);
        assert!(report.safe());
        assert!(report.released.is_empty());
        assert_eq!(host.released, 1);
    }

    #[test]
    fn terminal_and_paused_runs_are_safe_to_release() {
        let runs = [
            view("done", RunStatus::Succeeded),
            view("failed", RunStatus::Failed),
            paused("gate", PauseReason::Gate),
            paused("input", PauseReason::WaitInput),
            paused("wait", PauseReason::Wait),
            paused("interrupted", PauseReason::Interrupted),
            view("parked", RunStatus::Parked),
        ];
        let mut host = Recorder::default();
        let report = release(&mut host, &runs);
        assert!(report.safe(), "{:?}", report.blocked);
        assert_eq!(report.released.len(), 7);
        assert_eq!(host.released, 1);
    }

    #[test]
    fn a_running_run_blocks_release_without_asking_the_host() {
        let runs = [
            view("live", RunStatus::Running),
            view("done", RunStatus::Succeeded),
        ];
        let mut host = Forbidden;
        let report = release(&mut host, &runs);
        assert!(!report.safe());
        assert!(report.released.is_empty());
        assert_eq!(report.blocked.len(), 1);
        assert_eq!(report.blocked[0].run, "live");
        assert_eq!(report.blocked[0].status, RunStatus::Running);
        assert!(report.blocked[0].detail.contains("ADR-0061"));
    }

    #[test]
    fn a_queued_run_blocks_release() {
        let mut host = Forbidden;
        let report = release(&mut host, &[view("waiting", RunStatus::Queued)]);
        assert!(!report.safe());
        assert_eq!(report.blocked[0].run, "waiting");
    }

    #[test]
    fn a_host_refusal_blocks_the_whole_release() {
        let runs = [view("done", RunStatus::Succeeded)];
        let mut host = Recorder {
            refuse: true,
            ..Recorder::default()
        };
        let report = release(&mut host, &runs);
        assert!(!report.safe());
        assert!(report.released.is_empty());
        assert!(report.blocked[0].detail.contains("外部状态不可写"));
    }

    #[test]
    fn wake_resumes_non_terminal_runs_and_keeps_the_rest() {
        let runs = [
            view("done", RunStatus::Succeeded),
            paused("gate", PauseReason::Gate),
            view("live", RunStatus::Running),
            view("parked", RunStatus::Parked),
        ];
        let mut host = Recorder::default();
        let report = wake(&mut host, &runs).expect("wake");
        assert_eq!(report.resume, ["gate", "live", "parked"]);
        assert_eq!(report.keep, ["done"]);
        assert_eq!(host.woken, 1);
    }

    #[test]
    fn a_host_refusal_fails_the_wake() {
        let mut host = Recorder {
            refuse: true,
            ..Recorder::default()
        };
        let error = wake(&mut host, &[]).expect_err("wake refuses");
        assert!(error.contains("外部状态不可读"));
    }

    #[test]
    fn the_standalone_deployment_needs_no_platform_at_all() {
        // 断网、无账号、无平台配置：释放与唤起都只碰本地 journal。
        let mut host = Standalone;
        let runs = [paused("gate", PauseReason::Gate)];
        let release = release(&mut host, &runs);
        assert!(release.safe());
        let wake = wake(&mut host, &runs).expect("standalone wake");
        assert_eq!(wake.resume, ["gate"]);
    }
}
