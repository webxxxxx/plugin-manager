//! v4 控制面运行时（P4，#726）：run 注册表、恢复与宿主桥的接线。
//!
//! 分工：
//! - **daemon 事件循环**（[`FlowRuntime::pump`]）独占 `Supervisor`，只做「把
//!   worker 的请求派发掉」，从不阻塞；
//! - **每条 run 一个线程**（`worker`）持有 `RunLog`，同步推进引擎，等控制动作；
//! - **HTTP/CLI** 经控制方法读写这里；读走内存投影，写在控制方法里先做
//!   快照校验再投递。
//!
//! run 是 journal，不是内存对象：进程重启后 [`FlowRuntime::recover`] 逐条重放，
//! 未结束的重新起线程继续跑（引擎自己会把崩溃中的在飞调用写成 paused）。

mod control;
mod host;
mod log;
mod worker;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{json, Value};

use crate::daemon::blocking::{BoundedPool, HostTask};
use crate::flow::binding::{self, BindRequest, Bindings};
use crate::flow::catalog::Catalog;
use crate::flow::compile::{self, Plan};
use crate::flow::config;
use crate::flow::doc::FlowDoc;
use crate::flow::engine::{Cancel, Pause};
use crate::flow::event::{EventKind, RunFailed, RunQueued};
use crate::flow::expr::Limits;
use crate::flow::feed::Hub;
use crate::flow::journal::{JournalConfig, JournalStore};
use crate::flow::loader;
use crate::flow::policy::{Clock, SystemClock};
use crate::flow::run::{PauseReason, RunError, RunStatus, RunView, VIEW_PREVIEW_BUDGET_BYTES};
use crate::flow::runlog::{LogError, RunLog};
use crate::flow::store::{FlowStore, StoreError};
use crate::flow::trigger::{self, TriggerPlan};
use crate::flow::validate::describe_issues;
use crate::kernel::contract::CapabilityName;
use crate::kernel::registry::Registry;
use crate::platform::config::Config;
use crate::platform::host::wake::Wake;
use crate::platform::log::{record, Level};
use crate::platform::profile::DeploymentCaps;
use crate::supervise::ops::host::Supervisor;

use host::HostRequest;
use worker::{Command, RunSpec};

pub(in crate::daemon) use control::{ControlCall, ControlWaiter};

/// `GET /api/v1/runs` 默认一页多少条。
pub const RUNS_PAGE: usize = 50;

/// 定义重扫周期：每 30 秒重读一遍 flows 目录，拾取没经过控制面保存的变化，
/// 并跳过停机期间错过的触发。
const TRIGGER_SCAN_MS: u64 = 30_000;

/// 起一条 run 的原始请求：HTTP 层与触发器都只填这里，校验与解析全部在
/// [`FlowRuntime::start_doc`] 里做，两个入口不会各自漏掉一步。
pub struct StartRequest {
    /// 目标 flow id；`start_doc` 以文档为准，`start` 用它读文档。
    pub flow: String,
    /// 调用方读到的版本；给了就必须与起跑用的文档一致（版本 pin）。
    pub version: Option<String>,
    pub input: Option<Value>,
    /// 调用方给的原参数；缺省全部用 `contract.params` 的默认值。
    pub params: Option<Value>,
    /// 原始 `uses → provider` JSON；触发器由 registry 唯一确定后序列化进来。
    pub bindings: Value,
    pub trigger: Option<Value>,
}

pub struct FlowRuntime {
    journal: JournalStore,
    flows: FlowStore,
    /// flows 目录：旁路配置（`<id>.config.json`）与定义同目录。
    flows_dir: PathBuf,
    /// 编排日志 `flows.log`；打开失败是 fail-open（写入端为空）。
    log: log::FlowLog,
    hub: Arc<Hub>,
    requests: mpsc::Receiver<HostRequest>,
    worker_requests: mpsc::Sender<HostRequest>,
    wake: Arc<Wake>,
    runs: BTreeMap<String, ActiveRun>,
    next_id: AtomicU64,
    /// 同时推进的 run 上限（`flow_max_runs`）。到顶后起 run 直接 409，
    /// 不排队：排队会让「已接受」这个答复变成未定。
    max_runs: usize,
    /// 调度器当前武装的触发：(flow id, version, trigger id) → 下一次触发
    /// （epoch 毫秒）。重扫定义时整体替换；停机期间错过的不补跑。
    triggers: BTreeMap<(String, String, String), u64>,
    /// 上一次重扫时每条触发的计划；定义没变就保留已武装的时刻（interval 的
    /// 周期不能因为每 30 秒重扫被不断推后），变了就立刻按新计划重新武装。
    trigger_plans: BTreeMap<(String, String, String), TriggerPlan>,
    /// 上一次重扫定义的时刻；`None` 表示需要重扫（启动或定义保存/删除）。
    triggers_scan_at_ms: Option<u64>,
    /// 加载期已经按这份部署档校验过定义；触发起 run 时用同一份上限，
    /// 不在调度器里另造一套口径。
    deployment: DeploymentCaps,
    /// 表达式求值上限（`flow_eval_*`）；每条 run 的 worker 都拿这一份。
    eval: Limits,
}

struct ActiveRun {
    view: Arc<Mutex<RunView>>,
    commands: mpsc::Sender<Command>,
    done: mpsc::Receiver<()>,
    handle: JoinHandle<()>,
    cancel: Cancel,
    /// 操作员暂停令牌；worker 在派发边界检查它。
    pause: Pause,
}

/// run 起点失败；HTTP 层按变体投影成 `Problem`，触发器只记日志后跳过。
#[derive(Debug)]
pub enum StartError {
    /// 没有这条 flow。
    UnknownFlow(String),
    /// 请求本身不合法：文档无效、bindings/params 不合法或绑定预检不过。
    Invalid(String),
    /// 版本 pin 不符：调用方读到的版本已经不是起跑要用的版本。
    Conflict(String),
    /// 连续生成的 run id 都已被占用。
    Exhausted,
    /// 同时推进的 run 已达上限。
    Busy(usize),
    Io(String),
}

impl std::fmt::Display for StartError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StartError::UnknownFlow(id) => write!(formatter, "flow {id} 不存在"),
            StartError::Invalid(detail) => formatter.write_str(detail),
            StartError::Conflict(detail) => formatter.write_str(detail),
            StartError::Exhausted => formatter.write_str("连续生成的 run id 都已被占用"),
            StartError::Busy(max) => {
                write!(formatter, "同时推进的 run 已达上限 {max}（flow_max_runs）")
            }
            StartError::Io(detail) => formatter.write_str(detail),
        }
    }
}

/// `flow.runs.clear` 的结果：删掉了哪些、被跳过哪些（运行中/读不出来）。
#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct ClearReport {
    pub deleted: Vec<String>,
    pub skipped: Vec<String>,
}

/// 控制动作被运行时拒绝的原因；HTTP/CLI 按它投影状态码。
#[derive(Debug, PartialEq, Eq)]
pub enum ControlError {
    /// 没有这条 run。
    UnknownRun(String),
    /// 有 journal，但当前没有线程在推进它。
    NotActive(String),
    /// run 已经结束；控制动作没有意义。
    Finished(String),
    /// run 不在暂停态（还在跑或还没开始）。
    NotPaused(String),
    /// run 不在运行态（排队或已暂停），不能暂停。
    NotRunning(String),
    /// run 不是操作员暂停（manual），`flow.runs.continue` 没有对象。
    NotManualPaused(String),
    /// `wait_id` 不对：重复提交或过期令牌。
    StaleWait(String),
    /// 运行中的 run 不能删除。
    Busy(String),
    /// 读写 journal 本身失败。
    Io(String),
}

impl FlowRuntime {
    pub fn new(config: &Config, wake: Arc<Wake>, hub: Arc<Hub>) -> FlowRuntime {
        let journal = JournalStore::new(
            &config.paths.flow_runs_dir(),
            JournalConfig::from_flow(&config.flow),
        );
        let flows_dir = config.paths.flows_dir.clone();
        let flows = FlowStore::new(flows_dir.clone());
        // 编排日志打开失败只告警，不阻断启动（与 v1 同一条 fail-open 口径）。
        let log = log::FlowLog::open(&config.paths.logs_dir, &config.limits);
        // 启动清扫：没有 journal 文件的 run 目录（旧删除顺序/掉电留下的
        // blob 孤儿）再也无法被引用。此时还没有 active run。
        let swept = journal.sweep_orphan_run_dirs(&std::collections::BTreeSet::new());
        if !swept.is_empty() {
            record(
                Level::Warn,
                &format!(
                    "flow: 启动清扫 {} 个没有 journal 的孤儿 run 目录",
                    swept.len()
                ),
            );
        }
        let (worker_requests, requests) = mpsc::channel();
        FlowRuntime {
            journal,
            flows,
            flows_dir,
            log,
            hub,
            requests,
            worker_requests,
            wake,
            runs: BTreeMap::new(),
            next_id: AtomicU64::new(0),
            max_runs: config.flow.max_runs,
            triggers: BTreeMap::new(),
            trigger_plans: BTreeMap::new(),
            triggers_scan_at_ms: None,
            deployment: config.deployment,
            eval: config.flow.eval.into(),
        }
    }

    /// 起一条 run：按 id 读文档，然后走 [`FlowRuntime::start_doc`]。
    /// 读完就交给同一条起跑路径，HTTP 层与调度器不会各有一份校验。
    pub fn start(
        &mut self,
        host: &Supervisor,
        request: StartRequest,
    ) -> Result<String, StartError> {
        let stored = self
            .flows
            .read(&request.flow)
            .map_err(|error| match &error {
                StoreError::NotFound(_) => StartError::UnknownFlow(request.flow.clone()),
                // 文件在但读不成合法定义（id 不合法或不是 JSON）：和校验失败
                // 一样归请求错误，不把它说成 daemon 故障。
                StoreError::InvalidId(_) | StoreError::Corrupt { .. } => {
                    StartError::Invalid(error.to_string())
                }
                _ => StartError::Io(error.to_string()),
            })?;
        let doc = stored
            .doc
            .map_err(|issues| StartError::Invalid(describe_issues(&issues)))?;
        self.start_doc(host, doc, request)
    }

    /// 起一条 run 的唯一路径：文档已经读好（HTTP 从 store 读，触发器从重扫
    /// 的文档读），之后一律是版本 pin → 校验 → 绑定 → 参数 → 编译 → 并发
    /// 准入 → `run.queued` → 文档快照 → 线程。
    ///
    /// 所有拒绝都发生在写 `run.queued` 之前：不会留下一条永远 queued 的 run，
    /// 也不会先写事件再报客户端错误。
    pub(in crate::daemon) fn start_doc(
        &mut self,
        host: &Supervisor,
        doc: FlowDoc,
        request: StartRequest,
    ) -> Result<String, StartError> {
        // 版本 pin：调用方读到的版本必须就是这次起跑用的版本。
        if let Some(version) = request.version.as_deref() {
            if version != doc.version {
                return Err(StartError::Conflict(format!(
                    "flow {} 的版本是 {}，不是 {version}",
                    doc.id, doc.version
                )));
            }
        }
        let catalog = self.flows.catalog();
        let issues = loader::validate_with_catalog(&doc, &catalog, &self.deployment);
        if !issues.is_empty() {
            return Err(StartError::Invalid(describe_issues(&issues)));
        }
        let bindings = Bindings::parse(&request.bindings)
            .map_err(|error| StartError::Invalid(format!("bindings 不合法：{}", error.detail)))?;
        let requirements = binding::requirements(&doc);
        // 显式绑定：每条 `uses` 都必须有 provider，不猜默认。空对象只在文档
        // 没有任何外部调用（例如纯 human 流程）时成立。
        let missing: Vec<String> = requirements
            .iter()
            .filter(|uses| !bindings.0.contains_key(*uses))
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(StartError::Invalid(format!(
                "缺少绑定：{}",
                missing.join(", ")
            )));
        }
        // 未注册 / 契约不符在写事件之前就拒绝：和 worker 的 `resolve` 同一条
        // 规则，不能等 worker 启动后才先写 `run.queued` 再写 `run.failed`。
        for uses in &requirements {
            host::resolve(host, uses, &bindings)
                .map_err(|error| StartError::Invalid(error.detail))?;
        }
        // 参数在起跑前解析：缺值/类型不符是请求错误，不落 run。
        let params = crate::flow::params::resolve(&doc, request.params.as_ref())
            .map_err(|error| StartError::Invalid(error.detail))?;
        let plan = compile::compile(&doc)
            .map_err(|issues| StartError::Invalid(describe_issues(&issues)))?;
        let active = self.active_runs();
        if active >= self.max_runs {
            return Err(StartError::Busy(self.max_runs));
        }
        let (run_id, log) = self.create_run(&doc, &params, &request)?;
        if let Err(error) = self.pin_doc(&run_id, &doc) {
            self.discard(&run_id);
            return Err(StartError::Io(error));
        }
        let flow_id = doc.id.clone();
        let flow_version = doc.version.clone();
        if !self.spawn(run_id.clone(), doc, plan, catalog, log, Pause::new()) {
            return Err(StartError::Io("run 线程起不来".to_string()));
        }
        // 起点的三要素（flow / run / trigger）都进编排日志：触发器起的 run
        // 与手动起 run 在 `flows.log` 里能直接分开。
        let trigger = match &request.trigger {
            Some(trigger) => trigger.to_string(),
            None => "manual".to_string(),
        };
        self.log.line(
            Level::Info,
            &format!("flow {flow_id}@{flow_version} 起 run {run_id}（trigger: {trigger}）"),
        );
        Ok(run_id)
    }

    /// 进程重启后把未结束的 run 接上：重放 journal、读回起跑时的文档快照。
    pub fn recover(&mut self) {
        let catalog = self.flows.catalog();
        let mut resumable = Vec::new();
        for run_id in self.journal.list_runs() {
            let view = match crate::flow::runlog::replay(&self.journal, &run_id) {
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
            if view.status.is_terminal() {
                continue;
            }
            let doc = match self.pinned_doc(&run_id) {
                Some(doc) => doc,
                None => {
                    self.fail_orphan(&run_id, "flow_missing", "run 的文档快照不见了，无法恢复");
                    continue;
                }
            };
            let plan = match compile::compile(&doc) {
                Ok(plan) => plan,
                Err(issues) => {
                    self.fail_orphan(
                        &run_id,
                        "invalid",
                        &format!("恢复时文档校验失败：{issues:?}"),
                    );
                    continue;
                }
            };
            let log = match RunLog::open(&self.journal, &run_id) {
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
            resumable.push((run_id, view, doc, plan, log));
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
    }

    /// 事件循环每轮调用：派发 worker 的宿主请求。管理调用排进 `control`，
    /// 由 `Daemon::dispatch_control` 注入控制面（和 CLI/MCP 同一条路径）。
    pub fn pump(
        &mut self,
        host: &mut Supervisor,
        blocking: &BoundedPool<HostTask>,
    ) -> Vec<ControlCall> {
        let mut control = Vec::new();
        while let Ok(request) = self.requests.try_recv() {
            host::dispatch(host, blocking, request, &mut control);
        }
        control
    }

    /// 定义保存/删除后调用：下一轮 `tick` 重扫触发器并重新武装。
    pub fn flows_changed(&mut self) {
        self.triggers_scan_at_ms = None;
    }

    /// 写一条 flow 的触发器开关（`<flows>/<id>.config.json`），并让调度器
    /// 下一轮重扫：停用后已武装的触发随整体替换被移除，启用后重新按 `now`
    /// 武装。手动 `POST /runs` 不读这个开关。
    pub fn arm(&mut self, flow: &str, armed: bool) -> Result<(), config::ConfigError> {
        config::set_armed(&self.flows_dir, flow, armed)?;
        self.flows_changed();
        self.log.line(
            Level::Info,
            &format!(
                "flow {flow}: 触发器已{}（armed: {armed}）",
                if armed { "启用" } else { "停用" }
            ),
        );
        Ok(())
    }

    /// 清空 `flows.log` 与轮转文件，返回删掉的文件数。
    pub fn clear_logs(&mut self) -> std::io::Result<usize> {
        self.log.clear()
    }

    /// 事件循环每轮调用：回收结束的 run 并驱动到点的触发器。
    pub fn tick(&mut self, host: &Supervisor) {
        self.tick_at(host, SystemClock.now_ms());
    }

    /// 测试注入时钟的 [`FlowRuntime::tick`]；生产固定走 [`SystemClock`]。
    pub fn tick_at(&mut self, host: &Supervisor, now_ms: u64) {
        self.reap();
        self.scan_triggers(now_ms);
        self.fire_triggers(host, now_ms);
    }

    /// 下一次需要唤醒的等待时长（按 epoch 毫秒算），并入 daemon 事件循环的
    /// wait：整秒触发不会被心跳粒度拖后。定义待重扫或触发到点时返回 0。
    pub fn next_wait(&self, now_ms: u64) -> Duration {
        let mut next = match self.triggers_scan_at_ms {
            None => return Duration::ZERO,
            Some(scanned) => scanned.saturating_add(TRIGGER_SCAN_MS),
        };
        for fire in self.triggers.values() {
            next = next.min(*fire);
        }
        Duration::from_millis(next.saturating_sub(now_ms))
    }

    /// 回收已经结束的 run 线程；控制方法只需读 journal，不必再持有线程。
    fn reap(&mut self) {
        let finished: Vec<String> = self
            .runs
            .iter()
            .filter(|(_, active)| active.done.try_recv().is_ok())
            .map(|(run, _)| run.clone())
            .collect();
        for run in finished {
            if let Some(active) = self.runs.remove(&run) {
                let _ = active.handle.join();
            }
        }
    }

    /// 每 [`TRIGGER_SCAN_MS`] 或定义变更后重扫 `flows`，为每条触发器算下一次
    /// 开火时间。计划没变就保留已武装的时刻（interval 的周期不能被重扫推后）；
    /// 计划变了或从未武装过才 `next_after(now)`。停机期间错过的不补跑：启动时
    /// 没有旧状态，全部按 `now` 重新武装。
    ///
    /// `armed = false` 的 flow 整条跳过：不武装、已武装的也随整体替换被移除。
    /// 手动 `POST /runs` 不走这里，停用触发器不影响它。
    fn scan_triggers(&mut self, now_ms: u64) {
        if let Some(scanned) = self.triggers_scan_at_ms {
            if now_ms.saturating_sub(scanned) < TRIGGER_SCAN_MS {
                return;
            }
        }
        let mut triggers = BTreeMap::new();
        let mut plans = BTreeMap::new();
        for (flow, doc) in self.flows.documents() {
            if !config::read(&self.flows_dir, &flow).triggers_armed {
                continue;
            }
            for schedule in trigger::plan(&doc) {
                let key = (flow.clone(), doc.version.clone(), schedule.id.clone());
                let next = match (self.trigger_plans.get(&key), self.triggers.get(&key)) {
                    (Some(previous), Some(&existing)) if *previous == schedule => existing,
                    _ => match schedule.next_after(now_ms) {
                        Some(next) => next,
                        None => continue,
                    },
                };
                triggers.insert(key.clone(), next);
                plans.insert(key, schedule);
            }
        }
        self.triggers = triggers;
        self.trigger_plans = plans;
        self.triggers_scan_at_ms = Some(now_ms);
    }

    /// 到点的逐条触发；先决定该开火，再重新武装，最后起 run。
    fn fire_triggers(&mut self, host: &Supervisor, now_ms: u64) {
        let due: Vec<(String, String, String)> = self
            .triggers
            .iter()
            .filter(|(_, next)| **next <= now_ms)
            .map(|(key, _)| key.clone())
            .collect();
        for (flow, version, trigger_id) in due {
            self.fire_trigger(host, &flow, &version, &trigger_id, now_ms);
        }
    }

    /// 记一条触发跳过：审计线（`record`）与控制台可读的 `flows.log` 各一行。
    /// 跳过不等于摘掉武装项——起跑失败/绑定歧义下一轮还可以再试。
    fn skip_trigger(&mut self, flow: &str, trigger_id: &str, level: Level, detail: &str) {
        let message = format!("flow {flow} 的触发器 {trigger_id} 跳过：{detail}");
        record(level, &message);
        self.log.line(level, &message);
    }

    /// 跳过并摘掉已经无效的武装项（定义删了、版本对不上、触发器没了）。
    fn disarm_trigger(&mut self, key: &(String, String, String), detail: &str) {
        let (flow, _, trigger_id) = key;
        self.skip_trigger(flow, trigger_id, Level::Warn, detail);
        self.triggers.remove(key);
    }

    fn fire_trigger(
        &mut self,
        host: &Supervisor,
        flow: &str,
        version: &str,
        trigger_id: &str,
        now_ms: u64,
    ) {
        let key = (
            flow.to_string(),
            version.to_string(),
            trigger_id.to_string(),
        );
        let doc = match self.flows.read(flow) {
            Ok(stored) => match stored.doc {
                Ok(doc) if doc.version == version => doc,
                Ok(doc) => {
                    let detail = format!("当前定义版本是 {}，等重扫", doc.version);
                    self.disarm_trigger(&key, &detail);
                    return;
                }
                Err(issues) => {
                    let detail = format!("定义不合法 {}", describe_issues(&issues));
                    self.disarm_trigger(&key, &detail);
                    return;
                }
            },
            Err(error) => {
                let detail = format!("定义读不出来：{error}");
                self.disarm_trigger(&key, &detail);
                return;
            }
        };
        let Some(schedule) = trigger::plan(&doc)
            .into_iter()
            .find(|schedule| schedule.id == trigger_id)
        else {
            self.disarm_trigger(&key, "定义里已经没有这条触发器");
            return;
        };
        // 先重新武装再起 run：起跑失败不该让同一条触发在下一轮重复开火。
        match schedule.next_after(now_ms) {
            Some(next) => {
                self.triggers.insert(key, next);
            }
            None => {
                self.triggers.remove(&key);
            }
        }
        self.start_trigger(host, &doc, &schedule);
    }

    /// 触发一次 run：把无人调用方确定的 bindings 包成 [`StartRequest`]，交给
    /// [`FlowRuntime::start_doc`]——与 `POST /runs` 同一条校验/起跑路径。
    /// 并发到顶、绑定歧义、文档失效都只记一条 warn 并跳过本次触发。
    fn start_trigger(&mut self, host: &Supervisor, doc: &FlowDoc, schedule: &TriggerPlan) {
        let bindings = match bindings_for_trigger(&host.registry, doc) {
            Ok(bindings) => bindings,
            Err(detail) => {
                self.skip_trigger(&doc.id, &schedule.id, Level::Warn, &detail);
                return;
            }
        };
        let bindings = match serde_json::to_value(&bindings) {
            Ok(value) => value,
            Err(error) => {
                let detail = format!("bindings 序列化失败：{error}");
                self.skip_trigger(&doc.id, &schedule.id, Level::Warn, &detail);
                return;
            }
        };
        let request = StartRequest {
            flow: doc.id.clone(),
            version: Some(doc.version.clone()),
            input: None,
            params: None,
            bindings,
            trigger: Some(json!({"id": schedule.id, "kind": schedule.kind()})),
        };
        match self.start_doc(host, doc.clone(), request) {
            Ok(run) => {
                record(
                    Level::Info,
                    &format!("flow {} 的触发器 {} 起了 run {run}", doc.id, schedule.id),
                );
                self.log.line(
                    Level::Info,
                    &format!("flow {} 的触发器 {} 起了 run {run}", doc.id, schedule.id),
                );
            }
            Err(error) => {
                let detail = format!("{error}");
                self.skip_trigger(&doc.id, &schedule.id, Level::Warn, &detail);
            }
        }
    }

    /// 还没到终态的 run 数；`flow_max_runs` 与触发跳过都读这一份。
    fn active_runs(&self) -> usize {
        self.runs
            .values()
            .filter(|active| !lock(&active.view).status.is_terminal())
            .count()
    }

    /// active 优先；已结束的从 journal 重放。
    pub fn view(&self, run: &str) -> Option<RunView> {
        let mut view = match self.runs.get(run) {
            Some(active) => lock(&active.view).clone(),
            None => crate::flow::runlog::replay(&self.journal, run).ok()?,
        };
        // 本机管理帧预算：节点 preview 合计不能把整份视图推出 1 MiB。
        view.trim_previews(VIEW_PREVIEW_BUDGET_BYTES);
        Some(view)
    }

    /// `flow.runs.input`：起跑时留下的完整输入（`run.queued` 的原样投影）。
    /// 未知 run 返回 `None`，由 HTTP 层投影成 404。
    pub fn input(&self, run: &str) -> Option<Value> {
        let view = self.view(run)?;
        Some(json!({
            "run_id": view.run_id,
            "flow": view.flow,
            "version": view.version,
            "input": view.input,
            "params": view.params,
            "bindings": view.bindings,
            "requested_bindings": view.requested_bindings,
            "trigger": view.trigger,
        }))
    }

    /// roster：active + 已结束，按 run id 倒序（id 以毫秒时间戳开头）。
    pub fn runs(&self, flow: Option<&str>, limit: usize) -> Vec<RunView> {
        let mut rows: Vec<RunView> = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for (run, active) in self.runs.iter().rev() {
            let mut view = lock(&active.view).clone();
            if matches!(flow, Some(flow) if view.flow != flow) {
                continue;
            }
            view.trim_previews(VIEW_PREVIEW_BUDGET_BYTES);
            seen.insert(run.clone());
            rows.push(view);
        }
        for run in self.journal.list_runs().into_iter().rev() {
            if rows.len() >= limit {
                break;
            }
            if seen.contains(&run) {
                continue;
            }
            let Ok(mut view) = crate::flow::runlog::replay(&self.journal, &run) else {
                continue;
            };
            if matches!(flow, Some(flow) if view.flow != flow) {
                continue;
            }
            view.trim_previews(VIEW_PREVIEW_BUDGET_BYTES);
            rows.push(view);
        }
        rows.truncate(limit);
        rows
    }

    pub fn submit(&mut self, run: &str, wait_id: &str, values: Value) -> Result<(), ControlError> {
        self.deliver(
            run,
            |view| awaiting(view, run, wait_id),
            Command::Submit {
                wait_id: wait_id.to_string(),
                values,
            },
        )
    }

    pub fn approve(&mut self, run: &str, wait_id: &str) -> Result<(), ControlError> {
        self.deliver(
            run,
            |view| awaiting(view, run, wait_id),
            Command::Approve {
                wait_id: wait_id.to_string(),
            },
        )
    }

    pub fn signal(
        &mut self,
        run: &str,
        wait_id: &str,
        payload: Option<Value>,
    ) -> Result<(), ControlError> {
        self.deliver(
            run,
            |view| awaiting(view, run, wait_id),
            Command::Signal {
                wait_id: wait_id.to_string(),
                payload,
            },
        )
    }

    pub fn recover_node(
        &mut self,
        run: &str,
        node: &str,
        action: crate::flow::event::RecoveryAction,
        output: Option<Value>,
        note: Option<String>,
    ) -> Result<(), ControlError> {
        let action_label = format!("{action:?}");
        self.deliver(
            run,
            |view| {
                if view.status != RunStatus::Paused
                    || view.pause_reason != Some(PauseReason::Interrupted)
                {
                    return Err(ControlError::NotPaused(run.to_string()));
                }
                Ok(())
            },
            Command::Recover {
                node: node.to_string(),
                action,
                output,
                note,
            },
        )?;
        self.log.line(
            Level::Info,
            &format!("run {run}: 节点 {node} 的恢复动作 {action_label} 已接受"),
        );
        Ok(())
    }

    pub fn cancel(&mut self, run: &str, reason: Option<String>) -> Result<(), ControlError> {
        let Some(active) = self.runs.get(run) else {
            return Err(self.inactive(run));
        };
        if lock(&active.view).status.is_terminal() {
            return Err(ControlError::Finished(run.to_string()));
        }
        let reason_label = reason.clone().unwrap_or_default();
        // 取消优先于暂停：清掉暂停令牌，免得 worker 在取消之前又停成 manual。
        active.pause.resume();
        active.cancel.cancel();
        active
            .commands
            .send(Command::Cancel { reason })
            .map_err(|_| ControlError::NotActive(run.to_string()))?;
        self.log.line(
            Level::Info,
            &format!("run {run}: 取消已接受（reason: {reason_label:?}）"),
        );
        Ok(())
    }

    /// 操作员暂停：只对 `running` 的 run 有效（其它状态 409）。
    ///
    /// 只置位共享令牌，不直接改 journal：worker 在下一个派发边界写
    /// `run.paused(manual)` 并停下，已经派发的调用继续收尾。命令同时投递给
    /// worker，是为了让等待中的线程也走一遍 `drive` 的入口检查。
    pub fn pause(&mut self, run: &str) -> Result<(), ControlError> {
        let Some(active) = self.runs.get(run) else {
            return Err(self.inactive(run));
        };
        {
            let view = lock(&active.view);
            match view.status {
                RunStatus::Running => {}
                RunStatus::Queued | RunStatus::Paused => {
                    return Err(ControlError::NotRunning(run.to_string()))
                }
                RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => {
                    return Err(ControlError::Finished(run.to_string()))
                }
            }
        }
        active.pause.pause();
        active
            .commands
            .send(Command::Pause)
            .map_err(|_| ControlError::NotActive(run.to_string()))?;
        self.log
            .line(Level::Info, &format!("run {run}: 操作员暂停已接受"));
        Ok(())
    }

    /// 操作员继续：只对 `paused(manual)` 的 run 有效（其它状态 409）。
    ///
    /// 先清令牌再投递 [`Command::Continue`]；worker 收到后重走 `engine::drive`，
    /// 写 `run.resumed` 并从暂停处继续派发，不重跑已完成节点。
    pub fn continue_run(&mut self, run: &str) -> Result<(), ControlError> {
        let Some(active) = self.runs.get(run) else {
            return Err(self.inactive(run));
        };
        {
            let view = lock(&active.view);
            match view.status {
                RunStatus::Paused if view.pause_reason == Some(PauseReason::Manual) => {}
                RunStatus::Paused | RunStatus::Running | RunStatus::Queued => {
                    return Err(ControlError::NotManualPaused(run.to_string()))
                }
                RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => {
                    return Err(ControlError::Finished(run.to_string()))
                }
            }
        }
        active.pause.resume();
        active
            .commands
            .send(Command::Continue)
            .map_err(|_| ControlError::NotActive(run.to_string()))?;
        self.log
            .line(Level::Info, &format!("run {run}: 操作员继续已接受"));
        Ok(())
    }

    /// 没有推进线程时的错误：journal 里有记录但线程不在（恢复/关闭中）→
    /// `NotActive`；已结束 → `Finished`；完全没有这条 run → `UnknownRun`。
    fn inactive(&self, run: &str) -> ControlError {
        match self.view(run) {
            None => ControlError::UnknownRun(run.to_string()),
            Some(view) if view.status.is_terminal() => ControlError::Finished(run.to_string()),
            Some(_) => ControlError::NotActive(run.to_string()),
        }
    }

    /// 删除一条已结束 run 的 journal 与文档快照；运行中的拒绝。
    pub fn delete(&mut self, run: &str) -> Result<(), ControlError> {
        if let Some(active) = self.runs.get(run) {
            if !lock(&active.view).status.is_terminal() {
                return Err(ControlError::Busy(run.to_string()));
            }
        }
        if let Some(active) = self.runs.remove(run) {
            let _ = active.handle.join();
        }
        let removed = match self.journal.remove(run) {
            Ok(removed) => removed,
            Err(error) => {
                let detail =
                    format!("run {run}: 删除运行数据失败，保留 journal 与文档快照：{error}");
                record(Level::Warn, &detail);
                self.log.line(Level::Warn, &detail);
                return Err(ControlError::Io(error.to_string()));
            }
        };
        let _ = std::fs::remove_file(self.pinned_path(run));
        self.hub.forget(run);
        if !removed {
            return Err(ControlError::UnknownRun(run.to_string()));
        }
        Ok(())
    }

    /// 清空已结束 run 的运行数据：journal 与 `<run>.flow.json` 文档快照。
    ///
    /// `running / queued / paused` 的 run 保留并计入 `skipped`——正在推进的
    /// journal 删不得。`flow` 过滤只影响本流的 run，别的流既不删也不报。
    /// 终态但文件删不掉的也计入 `skipped`，并留一条编排日志（Windows 上
    /// 句柄未释放是典型原因）。
    pub fn clear_finished(&mut self, flow: Option<&str>) -> ClearReport {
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
                report.skipped.push(run);
                continue;
            }
            // 终态 run 的线程可能还没被回收；先 join 再删文件，Windows 上才
            // 不会因为写端句柄未释放而删不掉。
            if let Some(active) = self.runs.remove(&run) {
                let _ = active.handle.join();
            }
            match self.journal.remove(&run) {
                Ok(_) => {
                    let _ = std::fs::remove_file(self.pinned_path(&run));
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

    /// daemon 关停：能退出的线程等它退出；卡在 provider 调用上的线程无法中断，
    /// 进程退出会带走它（journal 已经落盘，下次启动照常恢复）。
    ///
    /// 关停就是一次「释放」请求：先问 seam 现在能不能杀；running/queued 的 run
    /// 会被它标成 blocked——那不是错误，daemon 仍会退出，只是这些 run 的恢复
    /// 走崩溃路径（ADR-0061 的 effect/idempotent 分流）。
    pub fn shutdown(&mut self) {
        let views: Vec<RunView> = self
            .runs
            .values()
            .map(|active| lock(&active.view).clone())
            .collect();
        let mut host = crate::flow::worker::Standalone;
        let report = crate::flow::worker::release(&mut host, &views);
        if !report.safe() {
            let first = report
                .blocked
                .first()
                .map(|blocked| format!("{}（{:?}）", blocked.run, blocked.status))
                .unwrap_or_default();
            record(
                Level::Warn,
                &format!(
                    "flow: {} 条 run 不能安全释放，按崩溃恢复处理；首个：{first}",
                    report.blocked.len()
                ),
            );
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        let runs = std::mem::take(&mut self.runs);
        for (_, active) in runs {
            active.cancel.cancel();
            let _ = active.commands.send(Command::Shutdown);
            let remaining = deadline.saturating_duration_since(Instant::now());
            if active.done.recv_timeout(remaining).is_ok() {
                let _ = active.handle.join();
            }
        }
    }

    fn deliver(
        &mut self,
        run: &str,
        check: impl FnOnce(&RunView) -> Result<(), ControlError>,
        command: Command,
    ) -> Result<(), ControlError> {
        let Some(active) = self.runs.get(run) else {
            return Err(self.inactive(run));
        };
        check(&lock(&active.view))?;
        active
            .commands
            .send(command)
            .map_err(|_| ControlError::NotActive(run.to_string()))
    }

    /// 写 `run.queued`：`params` 是已经解析好的 `/params`（默认值 + 给定值），
    /// `bindings` 保留调用方给的原始 JSON，恢复时原样写回。
    fn create_run(
        &mut self,
        doc: &FlowDoc,
        params: &Value,
        request: &StartRequest,
    ) -> Result<(String, RunLog), StartError> {
        let queued = RunQueued {
            flow: doc.id.clone(),
            version: doc.version.clone(),
            input: request.input.clone(),
            params: Some(params.clone()),
            trigger: request.trigger.clone(),
            bindings: Some(request.bindings.clone()),
        };
        for _ in 0..8 {
            let run_id = self.next_run_id();
            match RunLog::create(&self.journal, &run_id, queued.clone(), SystemClock.now_ms()) {
                Ok(mut log) => {
                    // `run.queued` 没落盘就不能对外承认这条 run。
                    log.commit()
                        .map_err(|error| StartError::Io(error.to_string()))?;
                    return Ok((run_id, log));
                }
                Err(LogError::Corrupt(_)) => continue,
                Err(error) => return Err(StartError::Io(error.to_string())),
            }
        }
        Err(StartError::Exhausted)
    }

    fn next_run_id(&self) -> String {
        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("run-{}-{seq}", SystemClock.now_ms())
    }

    fn spawn(
        &mut self,
        run_id: String,
        doc: FlowDoc,
        plan: Plan,
        catalog: Catalog,
        log: RunLog,
        pause: Pause,
    ) -> bool {
        let view = Arc::new(Mutex::new(log.view().clone()));
        let cancel = Cancel::new();
        let (commands, command_rx) = mpsc::channel();
        let (done, done_rx) = mpsc::channel();
        let spec = RunSpec {
            run_id: run_id.clone(),
            flow: doc.id.clone(),
            doc,
            plan,
            catalog,
            log,
            view: view.clone(),
            hub: self.hub.clone(),
            cancel: cancel.clone(),
            pause: pause.clone(),
            eval: self.eval,
            requests: self.worker_requests.clone(),
            wake: self.wake.clone(),
            commands: command_rx,
            done,
        };
        match worker::spawn(spec) {
            Ok(handle) => {
                self.runs.insert(
                    run_id,
                    ActiveRun {
                        view,
                        commands,
                        done: done_rx,
                        handle,
                        cancel,
                        pause,
                    },
                );
                true
            }
            Err(error) => {
                record(
                    Level::Error,
                    &format!("flow run {run_id}: 线程起不来：{error}"),
                );
                self.log.line(
                    Level::Error,
                    &format!("run {run_id}: worker 线程起不来：{error}"),
                );
                self.discard(&run_id);
                false
            }
        }
    }

    /// 起跑失败时把刚建的 journal 清掉，不留一条永远 queued 的 run。
    fn discard(&mut self, run: &str) {
        if let Err(error) = self.journal.remove(run) {
            let detail = format!("run {run}: 起跑失败后清理运行数据失败：{error}");
            record(Level::Warn, &detail);
            self.log.line(Level::Warn, &detail);
        }
        let _ = std::fs::remove_file(self.pinned_path(run));
    }

    fn pinned_path(&self, run: &str) -> PathBuf {
        self.journal.root().join(format!("{run}.flow.json"))
    }

    /// run 起跑时把文档冻结在 journal 目录旁边：恢复用的是这份快照，
    /// 不是「当前目录里同 id 的那份」（后者可能已经被改过）。
    fn pin_doc(&self, run: &str, doc: &FlowDoc) -> Result<(), String> {
        std::fs::create_dir_all(self.journal.root()).map_err(|error| error.to_string())?;
        let bytes = serde_json::to_vec_pretty(doc).map_err(|error| error.to_string())?;
        let path = self.pinned_path(run);
        let mut file = std::fs::File::create(&path).map_err(|error| error.to_string())?;
        file.write_all(&bytes).map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())
    }

    fn pinned_doc(&self, run: &str) -> Option<FlowDoc> {
        let bytes = std::fs::read(self.pinned_path(run)).ok()?;
        let value: Value = serde_json::from_slice(&bytes).ok()?;
        crate::flow::validate::parse(value).ok()
    }

    /// 恢复不了的 run 落一个终态，别让它永远挂在 queued/running 上。
    fn fail_orphan(&mut self, run: &str, class: &str, detail: &str) {
        self.log.line(
            Level::Warn,
            &format!("run {run}: 恢复跳过（{class}）：{detail}"),
        );
        let Ok(mut log) = RunLog::open(&self.journal, run) else {
            return;
        };
        let _ = log.append(
            EventKind::RunFailed(RunFailed {
                error: RunError {
                    class: class.to_string(),
                    detail: detail.to_string(),
                },
            }),
            SystemClock.now_ms(),
        );
        let _ = log.commit();
    }
}

/// 无人调用方的绑定解析（ADR-0065）：逐条 `uses` 找候选 provider——registry
/// 里声明了该能力且契约主版本匹配的 service，加上宿主自身的 `svcd`（管理工具
/// 不参与版本匹配）；恰好 1 个才绑，0 个或多个都拒绝。
/// 没有调用方可以问「用哪个 provider」时，也绝不猜一个默认。
///
/// 「契约主版本匹配」只有 [`host::major_matches`] 一份实现，这里与 run 起点的
/// `host::resolve` 共用，不各写一套比较。
fn bindings_for_trigger(registry: &Registry, doc: &FlowDoc) -> Result<Bindings, String> {
    let mut bindings = BTreeMap::new();
    for uses in binding::requirements(doc) {
        let Some((capability, _major)) = uses.rsplit_once('@') else {
            return Err(format!("uses {uses:?} 必须是 <capability>@<major>"));
        };
        let mut candidates: Vec<&str> = registry
            .values()
            .filter(|service| {
                service
                    .contract
                    .capability(&CapabilityName::new(capability))
                    .is_some()
                    && host::major_matches(&uses, &service.contract.version)
            })
            .map(|service| service.id.as_str())
            .collect();
        // 管理工具是宿主自己的能力，不在 registry 里；名字命中时把它算作
        // 一个候选，和插件能力同名时仍然算歧义。
        if crate::wire::control::management::find(capability).is_some() {
            candidates.push(crate::wire::control::management::SERVICE);
        }
        match candidates.as_slice() {
            [provider] => {
                bindings.insert(
                    uses,
                    BindRequest {
                        provider: provider.to_string(),
                    },
                );
            }
            [] => {
                let wanted = host::declared_major(&uses).unwrap_or(u64::MAX);
                return Err(format!(
                    "{uses} 没有任何 provider 声明该能力（契约主版本 {wanted}）"
                ));
            }
            providers => {
                return Err(format!(
                    "{uses} 有 {} 个候选 provider：{}",
                    providers.len(),
                    providers.join(", ")
                ))
            }
        }
    }
    Ok(Bindings(bindings))
}

fn awaiting(view: &RunView, run: &str, wait_id: &str) -> Result<(), ControlError> {
    match view.status {
        RunStatus::Paused if view.wait_id.as_deref() == Some(wait_id) => Ok(()),
        RunStatus::Paused => Err(ControlError::StaleWait(run.to_string())),
        RunStatus::Succeeded | RunStatus::Failed | RunStatus::Cancelled => {
            Err(ControlError::Finished(run.to_string()))
        }
        _ => Err(ControlError::NotPaused(run.to_string())),
    }
}

fn lock(view: &Mutex<RunView>) -> std::sync::MutexGuard<'_, RunView> {
    view.lock().unwrap_or_else(|error| error.into_inner())
}

#[cfg(test)]
mod tests;
