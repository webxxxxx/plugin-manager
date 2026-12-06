//! 异步命令的 pending 表与完成队列（#554）。
//!
//! 重命令不再在事件循环里一次做完：循环登记一条 pending，把可以离开状态的
//! 阶段交给宿主阻塞池，池用 `Completion` 回到循环，再由 `tick` 推进下一段。
//! 生命周期类命令没有池阶段，只由 `advance` 在每次循环里检查状态机。
//!
//! 加一个新命令：在 [`Command`] 加一个变体、在 [`PendingCommands`] 里放它的
//! 状态、在 `Daemon::advance_lifecycles` / `drain_completions` 里写下一步。

use std::collections::BTreeMap;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::face::control;
use crate::kernel::call::CallId;
use crate::kernel::failure::ProblemError;
use crate::kernel::projection::Status;
use crate::kernel::registry::{Interpreter, Service};
use crate::manage::Package;
use crate::supervise::ops::lifecycle::{StartPlan, StopPlan};
use crate::wire::control::channel::Reply;

/// 池里完成、需要回到循环继续的那一段结果。
#[allow(clippy::large_enum_variant)] // 每个 in-flight 安装才有一条，值在通道里只走一次；boxing 只为每次完成多一次分配。
pub(super) enum Completion {
    /// install 的 verify：签名、文件表、平台、hooks 策略、解释器。
    InstallVerified {
        call: CallId,
        outcome: Result<VerifiedInstall, ProblemError>,
    },
    /// install 的落盘 + hooks：纯文件系统，不碰 Supervisor。
    InstallCommitted {
        call: CallId,
        outcome: Result<Service, ProblemError>,
    },
    /// uninstall 的 hooks + 删树：纯文件系统，不碰 Supervisor。
    UninstallRemoved {
        call: CallId,
        outcome: Result<(), ProblemError>,
    },
}

/// verify 通过后的包与解释器；整个包已在内存里，落盘阶段不再读盘。
pub(super) struct VerifiedInstall {
    pub(super) package: Package,
    pub(super) signature_verified: bool,
    pub(super) interpreter: Option<Interpreter>,
    /// 实际落盘的域：`kind: core` 的包会从插件入口路由到 core（ADR-0050 修订），
    /// 所以落盘和 core 服务检查都用这个，而不是调用方请求的那个。
    pub(super) domain: crate::manage::Domain,
}

/// install 第二段需要的、由第一段和循环决定的事实。
pub(super) struct InstallCommit {
    pub(super) version: String,
    pub(super) was_running: bool,
    pub(super) still_running: bool,
    pub(super) signature_verified: bool,
}

/// install 的 pending 状态。
pub(super) struct PendingInstall {
    pub(super) install: control::Install,
    /// 已经提交给池的第二段；`None` 表示还在 verify。
    pub(super) commit: Option<InstallCommit>,
}

/// uninstall 的两段。
pub(super) enum UninstallPhase {
    Stopping(StopPlan),
    Removing,
}

/// uninstall 的 pending 状态。
pub(super) struct PendingUninstall {
    pub(super) id: String,
    pub(super) purge: bool,
    pub(super) force: bool,
    pub(super) phase: UninstallPhase,
}

/// restart 的两段。
pub(super) struct PendingReload {
    pub(super) desired: BTreeMap<String, Service>,
    /// Where each desired definition came from; applied with the registry.
    #[cfg(feature = "flow")]
    pub(super) origins: BTreeMap<String, crate::supervise::model::definition::DefinitionOrigin>,
    pub(super) stops: Vec<String>,
    pub(super) stop: Option<StopPlan>,
    pub(super) removed: Vec<String>,
    pub(super) starts: Vec<String>,
    pub(super) start: Option<StartPlan>,
    pub(super) added: Vec<String>,
    pub(super) updated: Vec<String>,
    pub(super) applied: bool,
}

impl PendingReload {
    #[cfg(feature = "flow")]
    pub(super) fn from_plan(plan: crate::supervise::ops::rescan::ReloadPlan) -> PendingReload {
        PendingReload {
            desired: plan.desired,
            #[cfg(feature = "flow")]
            origins: plan.origins,
            stops: plan.stops,
            stop: None,
            removed: plan.removed,
            starts: Vec::new(),
            start: None,
            added: Vec::new(),
            updated: Vec::new(),
            applied: false,
        }
    }
}

#[cfg(feature = "flow")]
pub(super) enum FlowPhase {
    UpsertReload(
        PendingReload,
        crate::supervise::ops::flow_admin::PreparedUpsert,
    ),
    UpsertRollback(PendingReload, ProblemError),
    DeleteReload(PendingReload),
}

#[cfg(feature = "flow")]
pub(super) struct PendingFlow {
    pub(super) id: String,
    pub(super) phase: FlowPhase,
}

pub(super) enum RestartPhase {
    Stopping(StopPlan),
    Starting(StartPlan),
}

/// 一条 in-flight 命令。
pub(super) enum Command {
    Install(PendingInstall),
    Start {
        plan: StartPlan,
    },
    Stop {
        plan: StopPlan,
    },
    Restart {
        service: String,
        phase: RestartPhase,
    },
    Uninstall(PendingUninstall),
    Reload(PendingReload),
    /// install 落盘后把旧版本再起回来（失败只告警）。
    InstallStart {
        id: String,
        plan: StartPlan,
        fallback: Status,
    },
    #[cfg(feature = "flow")]
    FlowUpsert(PendingFlow),
    #[cfg(feature = "flow")]
    FlowDelete(PendingFlow),
}

impl Command {
    /// 该命令失败时控制通道使用的错误码。
    pub(super) fn error_code(&self) -> i32 {
        match self {
            Command::Install(_) => -32006,
            Command::Start { .. } => -32003,
            Command::Stop { .. } => -32004,
            Command::Restart { .. } => -32010,
            Command::Uninstall(_) => -32007,
            Command::Reload(_) => -32009,
            Command::InstallStart { .. } => -32006,
            #[cfg(feature = "flow")]
            Command::FlowUpsert(_) | Command::FlowDelete(_) => -32023,
        }
    }
}

/// 一条等待完成的命令。
pub(super) struct PendingEntry {
    pub(super) reply: Reply,
    pub(super) id: Option<Value>,
    pub(super) deadline: Instant,
    pub(super) command: Command,
}

/// 所有 in-flight 命令。表很小，用 BTreeMap 保持确定性。
pub(super) struct PendingCommands {
    entries: BTreeMap<CallId, PendingEntry>,
    completions: Receiver<Completion>,
}

impl PendingCommands {
    pub(super) fn new(completions: Receiver<Completion>) -> PendingCommands {
        PendingCommands {
            entries: BTreeMap::new(),
            completions,
        }
    }

    pub(super) fn insert(&mut self, call: CallId, pending: PendingEntry) {
        self.entries.insert(call, pending);
    }

    pub(super) fn contains(&self, call: CallId) -> bool {
        self.entries.contains_key(&call)
    }

    pub(super) fn remove(&mut self, call: CallId) -> Option<PendingEntry> {
        self.entries.remove(&call)
    }

    pub(super) fn try_completion(&self) -> Option<Completion> {
        self.completions.try_recv().ok()
    }

    /// 还需要由 `advance_lifecycles` 检查的条目。
    pub(super) fn lifecycle_calls(&self) -> Vec<CallId> {
        self.entries
            .iter()
            .filter(|(_, entry)| !matches!(entry.command, Command::Install(_)))
            .map(|(call, _)| *call)
            .collect()
    }

    /// 超过 deadline 的条目（池阶段丢了或状态机一直不 settle）。
    pub(super) fn expire(&mut self, now: Instant) -> Vec<(CallId, PendingEntry)> {
        let expired: Vec<CallId> = self
            .entries
            .iter()
            .filter(|(_, pending)| pending.deadline <= now)
            .map(|(call, _)| *call)
            .collect();
        expired
            .into_iter()
            .filter_map(|call| self.entries.remove(&call).map(|pending| (call, pending)))
            .collect()
    }

    /// daemon 退出时把还没回包的都取出来；调用方逐个回失败，避免连接悬着。
    pub(super) fn drain(&mut self) -> Vec<(CallId, PendingEntry)> {
        std::mem::take(&mut self.entries).into_iter().collect()
    }
}

/// install 从提交到池完成的上限。与 HTTP 的 control timeout 分开：安装可以
/// 合理超过一个管理路由的预算，但不能无限挂着。
pub(super) const INSTALL_DEADLINE: Duration = Duration::from_secs(15 * 60);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manage::{Domain, Strategy};

    fn install(path: &str) -> control::Install {
        control::Install {
            path: path.to_string(),
            strategy: Strategy::Replace,
            allow_hooks: false,
            expected_id: None,
            expected_version: None,
            root: None,
            domain: Domain::Plugin,
        }
    }

    fn entry(deadline: Instant) -> PendingEntry {
        let (sender, _receiver) = std::sync::mpsc::channel();
        PendingEntry {
            reply: Reply::plain(sender),
            id: None,
            deadline,
            command: Command::Install(PendingInstall {
                install: install("demo.spk"),
                commit: None,
            }),
        }
    }

    #[test]
    fn expire_only_removes_entries_past_their_deadline() {
        let (_sender, receiver) = std::sync::mpsc::channel();
        let mut pending = PendingCommands::new(receiver);
        let now = Instant::now();
        pending.insert(CallId::FIRST, entry(now + Duration::from_secs(60)));
        pending.insert(CallId::FIRST.next(), entry(now - Duration::from_secs(1)));

        let expired = pending.expire(now);
        assert_eq!(expired.len(), 1);
        assert_eq!(expired[0].0, CallId::FIRST.next());
        assert!(pending.remove(CallId::FIRST).is_some());
        assert!(pending.remove(CallId::FIRST.next()).is_none());
    }

    #[test]
    fn drain_hands_every_pending_entry_back() {
        let (_sender, receiver) = std::sync::mpsc::channel();
        let mut pending = PendingCommands::new(receiver);
        let now = Instant::now();
        pending.insert(CallId::FIRST, entry(now));
        pending.insert(CallId::FIRST.next(), entry(now));
        assert_eq!(pending.drain().len(), 2);
        assert!(pending.drain().is_empty());
    }
}
