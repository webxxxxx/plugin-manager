//! subflow 的文档解析与子 run 打开（#820）。
//!
//! 子 run 的文档在起跑时冻结：恢复优先用 `<journal-root>/<run>.flow.json`
//! 快照，快照不在（旧数据 / 被手工删）才回退到 catalog 里的当前定义。定义在
//! 起跑后被改/删不影响本次派发。
//!
//! `open_child_log` 只在**新建**子 run 时写快照；重开已有子 run 不覆盖。

use std::collections::BTreeMap;

use crate::flow::binding::ResolvedBinding;
use crate::flow::compile::{compile, Plan};
use crate::flow::doc::{FlowDoc, Node, SubflowNode};
use crate::flow::event::{EventKind, RunBound, RunQueued};
use crate::flow::journal::{Error as JournalError, JournalStore};
use crate::flow::run::RunStatus;
use crate::flow::runlog::{LogError, RunLog};

use super::{find_node, logical_node_id, run_id_component, EngineError, FlowCatalog, RunError};

/// 父 run 暂停在子 run 上的时候，找到父文档里对应的 subflow 节点。
fn subflow_of_pause<'a>(
    doc: &'a FlowDoc,
    pause_node: &str,
) -> Result<&'a SubflowNode, EngineError> {
    match find_node(doc, logical_node_id(pause_node)) {
        Some(Node::Subflow(subflow)) => Ok(subflow),
        _ => Err(EngineError::Invalid(format!(
            "暂停节点 {pause_node} 不是 subflow"
        ))),
    }
}

/// 按 catalog 解析一个 subflow 的目标文档（子 run 没有文档快照时的回退）。
pub(super) fn resolve_child(
    subflow: &SubflowNode,
    catalog: Option<&dyn FlowCatalog>,
) -> Result<FlowDoc, EngineError> {
    let Some(catalog) = catalog else {
        return Err(EngineError::Unsupported(
            "子 run 暂停需要 FlowCatalog；P4 接控制面".into(),
        ));
    };
    catalog
        .resolve(&subflow.flow, subflow.version.as_deref())
        .ok_or_else(|| {
            EngineError::Rejected(RunError {
                class: "subflow_not_found".into(),
                detail: format!("找不到 flow {}", subflow.flow),
            })
        })
}

/// 解析子 run 要执行的文档：优先起跑冻结的 `<run>.flow.json` 快照，缺失才按
/// catalog 的当前定义解析；快照存在但损坏时 fail closed（`Corrupt`），不能当
/// 「没有快照」静默换成另一份定义（ADR-0065 §3）。
///
/// `exec_subflow` 与暂停/routing 路径共用这一份「快照优先」逻辑。
pub(super) fn child_doc_for_run(
    store: &JournalStore,
    run_id: &str,
    subflow: &SubflowNode,
    catalog: Option<&dyn FlowCatalog>,
) -> Result<FlowDoc, EngineError> {
    match store.get_doc(run_id) {
        Ok(Some(doc)) => Ok(doc),
        Ok(None) => resolve_child(subflow, catalog),
        Err(error) => Err(EngineError::Corrupt(format!(
            "子 run {run_id} 的文档快照读不出：{error}"
        ))),
    }
}

/// 解析并编译一个子 run 的文档：优先用它起跑时冻结的快照，缺失才按 catalog
/// 里的当前定义解析；损坏 fail closed。
fn child_document_for(
    store: &JournalStore,
    run_id: &str,
    subflow: &SubflowNode,
    catalog: Option<&dyn FlowCatalog>,
) -> Result<(FlowDoc, Plan), EngineError> {
    let child = child_doc_for_run(store, run_id, subflow, catalog)?;
    let plan = compile(&child).map_err(|issues| {
        EngineError::Rejected(RunError {
            class: "subflow_invalid".into(),
            detail: format!("子流 {} 校验失败（{} 个 issue）", child.id, issues.len()),
        })
    })?;
    Ok((child, plan))
}

/// 根据父 run 的暂停节点解析子 flow，并编译它的 Plan。
pub(super) fn child_document(
    store: &JournalStore,
    doc: &FlowDoc,
    pause_node: &str,
    run_id: &str,
    catalog: Option<&dyn FlowCatalog>,
) -> Result<(FlowDoc, Plan), EngineError> {
    child_document_for(store, run_id, subflow_of_pause(doc, pause_node)?, catalog)
}

/// 子 run 已存在就接着写；新建时先冻结文档快照，再补 `run.bound` /
/// `run.started`。
pub(super) fn open_child_log(
    store: &JournalStore,
    run_id: &str,
    child_doc: &FlowDoc,
    queued: RunQueued,
    resolved: &BTreeMap<String, ResolvedBinding>,
    epoch_ms: u64,
) -> Result<RunLog, EngineError> {
    match store.read(run_id) {
        Ok(_) => {
            let mut log = RunLog::open(store, run_id)?;
            if log.view().status == RunStatus::Queued {
                log.append(
                    EventKind::RunBound(RunBound {
                        bindings: resolved.clone(),
                    }),
                    epoch_ms,
                )?;
                log.append(EventKind::RunStarted, epoch_ms)?;
                log.commit()?;
            }
            Ok(log)
        }
        Err(JournalError::NotFound(_)) => {
            // 快照先于子 run 的 journal 落盘：死在两者之间只会留下一个没有
            // journal 的文档文件（启动清扫会删），反过来会留下一条没有快照、
            // 无法恢复的子 run。父 run 旁注与快照一起写，compact 后仍可判定父子。
            let parent = queued.parent.clone();
            store
                .put_doc(run_id, child_doc, parent.as_deref())
                .map_err(|error| EngineError::Log(LogError::from(error)))?;
            let mut log = RunLog::create(store, run_id, queued, epoch_ms)?;
            log.append(
                EventKind::RunBound(RunBound {
                    bindings: resolved.clone(),
                }),
                epoch_ms,
            )?;
            log.append(EventKind::RunStarted, epoch_ms)?;
            log.commit()?;
            Ok(log)
        }
        Err(error) => Err(EngineError::Log(LogError::from(error))),
    }
}

/// 子 run id：`<父 run>.<父节点事件 id>.<attempt>.<子 flow id>`。
///
/// 父节点事件 id 含帧坐标（帧里的同一 subflow 节点每项/每轮都是不同的
/// child），进文件名前先编码。子 flow id 用 `subflow.flow`：catalog 以文档 id
/// 为键，恢复时定义可能已经不在，不能等解析出文档再算 id。
///
/// 这个拼装规则与恢复时的判定强耦合：`FlowRuntime::recover` 的
/// `parent_by_run_id`（id 前缀反推，只服务没有 `run.queued.parent`、也没有
/// `<run>.parent` 旁注的旧 journal）与 reattach 探测都假定子 run id 以父 run id
/// 加 `.` 开头。改格式必须同时改那两处。
pub(super) fn child_run_id(
    parent_run: &str,
    parent_event: &str,
    attempt: u32,
    child_flow: &str,
) -> String {
    format!(
        "{parent_run}.{}.{attempt}.{child_flow}",
        run_id_component(parent_event)
    )
}

/// `Started` 的 subflow 节点在恢复时能否 reattach 到已存在的 child run。
///
/// 子 run id 由 `child_run_id` 唯一确定（含父节点帧坐标与 attempt）；journal
/// 读得到就算「child 还活着」——终态由 `drive` 直接按 reply 结算，非终态继续
/// 驱动。读不到（缺失 / 损坏 / 旧数据）返回 `None`，父 run 退回
/// `paused(interrupted)` 等操作员裁决（ADR-0055 §5）。
pub(super) fn reattached_child(
    store: &JournalStore,
    parent_run: &str,
    parent_event: &str,
    attempt: u32,
    child_flow: &str,
) -> Option<String> {
    let run_id = child_run_id(parent_run, parent_event, attempt, child_flow);
    store.read(&run_id).ok().map(|_| run_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::journal::{FsyncMode, JournalConfig, JournalLimit, OnExceed};
    use crate::flow::validate;
    use crate::platform::test_support::TempDir;
    use serde_json::json;

    fn config() -> JournalConfig {
        JournalConfig {
            fsync: FsyncMode::Tick,
            limit: JournalLimit {
                max_events: 0,
                max_bytes: 0,
                on_exceed: OnExceed::Pause,
            },
            ..JournalConfig::default()
        }
    }

    fn doc(n: u32) -> FlowDoc {
        validate::parse(json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {"nodes": [{"id": "v", "kind": "value", "out": {"n": n}}], "edges": []}
        }))
        .expect("doc")
    }

    /// 子 run 起跑时冻结文档；重开已存在的子 run（`open_child_log` 的已存在
    /// 分支）不覆盖快照。定义在起跑后被改过也不影响恢复。
    #[test]
    fn reopening_a_child_run_keeps_the_document_frozen_at_dispatch() {
        let dir = TempDir::new();
        let store = JournalStore::new(&dir.0, config());
        let (first, second) = (doc(1), doc(2));
        let queued = || RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: None,
            params: None,
            trigger: None,
            bindings: None,
            parent: Some("r-1".into()),
        };
        let resolved = BTreeMap::new();
        let run = "r-1.s.1.demo";
        drop(open_child_log(&store, run, &first, queued(), &resolved, 1).expect("create child"));
        drop(open_child_log(&store, run, &second, queued(), &resolved, 1).expect("reopen child"));
        assert_eq!(
            store
                .get_doc(run)
                .expect("读快照")
                .expect("pinned child doc"),
            first,
            "重开已有子 run 不能覆盖起跑时冻结的文档"
        );
        assert_eq!(
            store.parent(run).as_deref(),
            Some("r-1"),
            "父 run 旁注随快照写"
        );
    }
}
