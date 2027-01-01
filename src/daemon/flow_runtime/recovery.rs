//! daemon 重启恢复（#820）：只接根 run，子 run 交给父 run / 孤儿收口。
//!
//! 父子关系按可信度依次取或（本票之前的旧 journal 只有最后一条可用）：
//! 1. `run.queued.parent`（新 journal 的权威来源）；
//! 2. `<run>.parent` 旁注（与文档快照同写，compact 折叠 `run.queued` 后仍在）；
//! 3. run id 父前缀（旧 journal 没有前两者；规则见 `engine::subflow::child_run_id`）。
//!
//! 子 run **不单独起 worker**：父 run 还活着就交给父 run 的引擎打开并驱动；
//! 父 run 已结束或不存在时落 `parent_gone`——否则这条子 run 永远 queued/running，
//! `clear` 也清不掉。in-flight subflow 的 reattach 在引擎侧（ADR-0055 §5）。

use std::collections::{BTreeMap, BTreeSet};

use crate::flow::event::{EventKind, NodeFailed, RunFailed, RunRetried};
use crate::flow::journal::{JournalRead, JournalStore};
use crate::flow::policy::{Clock, SystemClock};
use crate::flow::run::{NodeState, PauseReason, RunError, RunStatus, RunView};
use crate::flow::runlog::{LogError, RunLog};
use crate::platform::log::{record, Level};

use super::{compile, FlowRuntime, Pause};

impl FlowRuntime {
    /// 进程重启后把未结束的 run 接上：重放 journal、读回起跑时的文档快照。
    ///
    /// 只接**根 run**：子 run 由父 run 恢复时打开并驱动；父 run 不在了的子 run
    /// 落 `parent_gone` 收口，不再让恢复路径误杀或漏掉它们。
    pub fn recover(&mut self) {
        let catalog = self.flows.catalog();
        let known: BTreeSet<String> = self.journal.list_runs().into_iter().collect();
        let mut statuses: BTreeMap<String, RunStatus> = BTreeMap::new();
        let mut resumable = Vec::new();
        for run_id in &known {
            let read = match self.journal.read(run_id) {
                Ok(read) => read,
                Err(error) => {
                    record(
                        Level::Warn,
                        &format!("flow run {run_id}: 读取失败，跳过：{error}"),
                    );
                    self.log.line(
                        Level::Warn,
                        &format!("run {run_id}: 恢复跳过（journal 读不出）：{error}"),
                    );
                    continue;
                }
            };
            let view = match crate::flow::runlog::project_read(&read) {
                Ok(view) => view,
                Err(error) => {
                    record(
                        Level::Warn,
                        &format!("flow run {run_id}: 重放失败，跳过：{error}"),
                    );
                    self.log.line(
                        Level::Warn,
                        &format!("run {run_id}: 恢复跳过（重放失败）：{error}"),
                    );
                    continue;
                }
            };
            statuses.insert(run_id.clone(), view.status);
            if view.status.is_terminal() {
                continue;
            }
            if let Some(parent) = self.parent_run(&read, run_id, &known) {
                match statuses.get(&parent) {
                    // 父 run 还活着：由它驱动，子 run 不起 worker。
                    Some(status) if !status.is_terminal() => {}
                    Some(_) => self.fail_orphan(
                        run_id,
                        "parent_gone",
                        &format!("父 run {parent} 已结束，遗留子 run"),
                    ),
                    None => self.fail_orphan(
                        run_id,
                        "parent_gone",
                        &format!("父 run {parent} 不存在，遗留子 run"),
                    ),
                }
                continue;
            }
            let doc = match self.journal.get_doc(run_id) {
                Ok(Some(doc)) => doc,
                Ok(None) => {
                    self.fail_orphan(run_id, "flow_missing", "run 的文档快照不见了，无法恢复");
                    continue;
                }
                // 损坏的文档快照必须 fail closed：不能当成「没有快照」换一份
                // 当前定义去跑（ADR-0065 §3）。
                Err(error) => {
                    self.fail_orphan(
                        run_id,
                        "invalid",
                        &format!("run 的文档快照损坏，无法恢复：{error}"),
                    );
                    continue;
                }
            };
            let plan = match compile::compile(&doc) {
                Ok(plan) => plan,
                Err(issues) => {
                    self.fail_orphan(
                        run_id,
                        "invalid",
                        &format!("恢复时文档校验失败：{issues:?}"),
                    );
                    continue;
                }
            };
            let log = match RunLog::open(&self.journal, run_id) {
                Ok(log) => log,
                Err(error) => {
                    record(
                        Level::Warn,
                        &format!("flow run {run_id}: 打开失败，跳过：{error}"),
                    );
                    self.log.line(
                        Level::Warn,
                        &format!("run {run_id}: 恢复跳过（journal 打不开）：{error}"),
                    );
                    continue;
                }
            };
            if view.status == RunStatus::Parked {
                if !log.work().parked_ready(view.parked_work_unit_id.as_deref()) {
                    // 等待 Worker/Request 的 parked run 不占图线程；重启后仍以
                    // journal 为准，等 finish 或 Request 回答再起恢复线程。
                    continue;
                }
            }
            resumable.push((run_id.clone(), view, doc, plan, log));
        }
        // 唤起通知先于恢复：平台侧的状态外化在 journal 之前，恢复本身仍以
        // journal 为权威（DEP-2 / ADR-0064）。
        let views: Vec<RunView> = resumable.iter().map(|item| item.1.clone()).collect();
        let mut host = crate::flow::worker::Standalone;
        match crate::flow::worker::wake(&mut host, &views) {
            Ok(report) if !report.resume.is_empty() => record(
                Level::Info,
                &format!("flow: 唤起后恢复 {} 条 run", report.resume.len()),
            ),
            Ok(_) => {}
            Err(detail) => record(
                Level::Warn,
                &format!("flow: 唤起通知失败（继续用本地 journal）：{detail}"),
            ),
        }
        for (run_id, view, doc, plan, log) in resumable {
            // `paused(manual)` 的暂停令牌只在进程内：重启后按 journal 的暂停
            // 状态重新武装，等操作员 `continue`，不能自动继续。
            let pause = Pause::new();
            if view.status == RunStatus::Paused && view.pause_reason == Some(PauseReason::Manual) {
                pause.pause();
            }
            self.log.line(
                Level::Info,
                &format!(
                    "flow {}@{} 恢复 run {run_id}（status: {:?}）",
                    doc.id, doc.version, view.status
                ),
            );
            self.spawn(run_id, doc, plan, catalog.clone(), log, pause);
        }
        self.rebuild_request_deadlines();
    }

    /// 父 run 判定：`run.queued.parent` > `<run>.parent` 旁注 > run id 前缀。
    ///
    /// 旧 journal（没有 parent 字段也没有旁注）只有前缀可用；根 run id 不含点，
    /// 不会误判。前缀这条与 `engine::subflow::child_run_id` 的格式强耦合。
    fn parent_run(
        &self,
        read: &JournalRead,
        run: &str,
        known: &BTreeSet<String>,
    ) -> Option<String> {
        if let Some(Some(parent)) = crate::flow::runlog::queued_parent(read) {
            return Some(parent);
        }
        if let Some(parent) = self.journal.parent(run) {
            return Some(parent);
        }
        crate::flow::runlog::parent_by_run_id(run, known).map(str::to_string)
    }

    /// 恢复不了的 run 落一个终态，别让它永远挂在 queued/running 上。
    fn fail_orphan(&mut self, run: &str, class: &str, detail: &str) {
        self.log.line(
            Level::Warn,
            &format!("run {run}: 恢复跳过（{class}）：{detail}"),
        );
        if let Err(error) = fail_run(&self.journal, run, class, detail) {
            let message = format!("run {run}: 恢复失败后落 {class} 也失败：{error}");
            record(Level::Warn, &message);
            self.log.line(Level::Warn, &message);
        }
    }

    /// `flow.runs.retry`：从 failed run 的顶层失败节点继续同一条 run（#829）。
    ///
    /// failed 的 worker 看到终态就退出，所以这里不投递命令：重新打开 journal、
    /// 校验顶层失败节点、写 `run.retried`，再 spawn 推进线程。spawn 失败时补
    /// 一条 `run.failed`，不留下 running 却没人推进的 run。
    pub fn retry_node(
        &mut self,
        run: &str,
        node: &str,
    ) -> Result<(), super::control::ControlError> {
        self.reap();
        let read = self
            .journal
            .read(run)
            .map_err(|error| super::control::ControlError::Io(error.to_string()))?;
        let view = crate::flow::runlog::project_read(&read)
            .map_err(|error| super::control::ControlError::Io(error.to_string()))?;
        if view.status != RunStatus::Failed {
            return Err(super::control::ControlError::NotFailed(run.to_string()));
        }
        let doc = self
            .journal
            .get_doc(run)
            .map_err(|error| super::control::ControlError::Io(error.to_string()))?
            .ok_or_else(|| {
                super::control::ControlError::Io(format!("run {run} 的文档快照不见了"))
            })?;
        // 只接受顶层图里的节点：嵌套 loop/region 的 node 挂在 body 里（#829）。
        if !doc
            .graph
            .nodes
            .iter()
            .any(|candidate| candidate.id() == node)
        {
            return Err(super::control::ControlError::NodeNotRetryable(format!(
                "{run}: {node}"
            )));
        }
        let failed = view
            .nodes
            .get(node)
            .is_some_and(|entry| entry.state == NodeState::Failed);
        if !failed {
            return Err(super::control::ControlError::NodeNotRetryable(format!(
                "{run}: {node}"
            )));
        }
        let nodes = crate::flow::engine::downstream_nodes(&doc, node);
        let plan = compile::compile(&doc).map_err(|issues| {
            super::control::ControlError::Io(format!("run {run} 的文档校验失败：{issues:?}"))
        })?;
        let mut log = RunLog::open(&self.journal, run)
            .map_err(|error| super::control::ControlError::Io(error.to_string()))?;
        log.append(
            EventKind::RunRetried(RunRetried {
                node: node.to_string(),
                nodes,
            }),
            SystemClock.now_ms(),
        )
        .map_err(|error| super::control::ControlError::Io(error.to_string()))?;
        log.commit()
            .map_err(|error| super::control::ControlError::Io(error.to_string()))?;
        let catalog = self.flows.catalog();
        if !self.spawn(run.to_string(), doc, plan, catalog, log, Pause::new()) {
            // 已写成 running 但线程起不来：补一次失败收口，不留下无主 run。
            if let Ok(mut log) = RunLog::open(&self.journal, run) {
                let _ = log.append(
                    EventKind::RunFailed(RunFailed {
                        error: crate::flow::run::RunError {
                            class: "implementation_error".into(),
                            detail: "重试时 worker 线程起不来".into(),
                        },
                    }),
                    SystemClock.now_ms(),
                );
                let _ = log.commit();
            }
            return Err(super::control::ControlError::Io(
                "run 线程起不来".to_string(),
            ));
        }
        self.log
            .line(Level::Info, &format!("run {run}: 节点 {node} 的重试已接受"));
        Ok(())
    }
}

/// 把一条 run 关成 failed。
///
/// `paused` 的 run 先补 `run.resumed`，in-flight 节点逐个补 `node.failed`，最后
/// `run.failed`：投影拒绝「还有 in-flight 节点」的终态，不先收口节点的话
/// `fail_orphan` 会静默写不进去（子 run 就永远停不住）。
fn fail_run(store: &JournalStore, run: &str, class: &str, detail: &str) -> Result<(), LogError> {
    let now = SystemClock.now_ms();
    let mut log = RunLog::open(store, run)?;
    let started: Vec<(String, u32)> = log
        .view()
        .nodes
        .iter()
        .filter(|(_, node)| node.state == NodeState::Started)
        .map(|(id, node)| (id.clone(), node.attempts))
        .collect();
    if !started.is_empty() {
        if log.view().status == RunStatus::Paused {
            log.append(EventKind::RunResumed, now)?;
        }
        for (node, attempt) in started {
            log.append(
                EventKind::NodeFailed(NodeFailed {
                    node,
                    attempt,
                    error: RunError {
                        class: class.to_string(),
                        detail: detail.to_string(),
                    },
                }),
                now,
            )?;
        }
    }
    log.append(
        EventKind::RunFailed(RunFailed {
            error: RunError {
                class: class.to_string(),
                detail: detail.to_string(),
            },
        }),
        now,
    )?;
    log.commit()?;
    // prune 失败不改变 run 已经落终态的事实，只影响 blob 回收；记日志由调用方
    // 负责（与原来的 fail_orphan 同一条口径）。
    let _ = crate::flow::engine::prune_terminal(&mut log, now);
    Ok(())
}
