//! 宿主自己的有界阻塞池（#551）。
//!
//! daemon 的事件循环只做状态机步进：管理命令里那些只碰文件、整包或 CPU 的
//! 活（日志 tail、配置文件读写、verify/bundle/export）交给这里的固定 worker。
//! 池有界：队列满时立刻拒绝，由调用方回一个 `conflict`，绝不把队列涨成内存
//! 里的事实。worker 常驻，空闲时停在 condvar 上（0 CPU）；池只在 daemon 关闭
//! 时整体销毁，不做空闲销毁。
//!
//! 不放进池里的是任何需要 `&mut Supervisor` / `&mut Engine` 的命令：状态只被
//! 事件循环碰，这是单线程状态机的前提。

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{json, Value};

use crate::face::control::Command;
use crate::kernel::call::CallId;
use crate::kernel::failure::{Class, Failure, Problem, ProblemError, Retry};
use crate::manage::ops::bundle::Options;
use crate::manage::ops::config::ConfigSource;
use crate::platform::config::Config;
use crate::platform::log::{self, Level};
use crate::supervise::ops::slot::HookTask;
use crate::wire::control::channel::Reply;
use crate::wire::message::rpc;

use super::install_bridge::BridgeWorker;
use super::pending::{Completion, VerifiedInstall};

/// 队列上限。和 server 的阻塞池同一个数量级：背压要能被调用方看见，而不是
/// 让长任务在内存里排队。
pub(super) const QUEUE_CAPACITY: usize = 64;

/// 池拒绝一个任务的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Busy {
    /// 有界队列已满。
    QueueFull,
    /// 池已经关闭（daemon 正在退出）。
    Closed,
}

/// 一段可以在 worker 上跑的纯活。构造时就带上了它需要的 `Arc<Config>`，
/// 不再借用 `Daemon`。
pub(super) enum Job {
    Logs {
        config: Arc<Config>,
        base: LogBase,
        service: Option<String>,
        lines: usize,
        level: Option<Level>,
    },
    ConfigRead {
        config: Arc<Config>,
        service: String,
    },
    ConfigWrite {
        config: Arc<Config>,
        service: String,
        candidate: ConfigSource,
        host_events: Arc<crate::kernel::events::HostEventBus>,
    },
    Export {
        config: Arc<Config>,
        service: String,
        config_only: bool,
        out: String,
    },
    Verify {
        config: Arc<Config>,
        path: String,
        pubkey: Option<String>,
    },
    Bundle {
        options: Box<Options>,
    },
}

/// 日志 tail 的来源：svcd/插件日志，或 flow 的 `flows.log`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LogBase {
    Svcd,
    /// 只在 `flow` feature 下产生；lean 构建保留变体但不用。
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    Flow,
}

impl Job {
    /// 把一个控制命令分流成阻塞任务。返回 `Err(command)` 表示它需要 daemon
    /// 状态，交给事件循环；返回 `Ok(job)` 表示可以整个搬到 worker 上。
    pub(super) fn from_command(
        command: Command,
        config: Arc<Config>,
        host_events: Arc<crate::kernel::events::HostEventBus>,
    ) -> Result<Job, Command> {        match command {
            Command::LogsRead {
                service,
                lines,
                level,
            } => Ok(Job::Logs {
                config,
                base: LogBase::Svcd,
                service,
                lines,
                level,
            }),
            #[cfg(feature = "flow")]
            Command::FlowLogs { lines, level } => Ok(Job::Logs {
                config,
                base: LogBase::Flow,
                service: None,
                lines,
                level,
            }),
            Command::ConfigRead { service } => Ok(Job::ConfigRead { config, service }),
            Command::ConfigWrite { service, candidate } => Ok(Job::ConfigWrite {
                config,
                service,
                candidate,
                host_events,
            }),
            Command::Export {
                service,
                config_only,
                out,
            } => Ok(Job::Export {
                config,
                service,
                config_only,
                out,
            }),
            Command::Verify { path, pubkey } => Ok(Job::Verify {
                config,
                path,
                pubkey,
            }),
            Command::Bundle(options) => Ok(Job::Bundle { options }),
            other => Err(other),
        }
    }

    /// 在 worker 上执行；错误码与同步路径保持逐字一致。
    pub(super) fn run(self, id: Option<Value>) -> rpc::Response {
        match self {
            Job::Logs {
                config,
                base,
                service,
                lines,
                level,
            } => {
                let file_base = match base {
                    LogBase::Svcd => service.as_deref(),
                    LogBase::Flow => Some("flows"),
                };
                if base == LogBase::Svcd {
                    if let Some(service_id) = file_base {
                        match crate::manage::ops::component::tail_app_logs(
                            &config, service_id, lines, level,
                        ) {
                            Ok(Some(text)) => return rpc::ok(id, json!({ "text": text })),
                            Ok(None) => {}
                            Err(error) => {
                                return rpc::err_data(
                                    id,
                                    -32000,
                                    &format!("cannot read log: {}", error),
                                    Problem::Internal.error_data(),
                                )
                            }
                        }
                    }
                }
                match log::tail_log(&config.paths.logs_dir, file_base, lines, level) {
                    Ok(text) => rpc::ok(id, json!({ "text": text })),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        if base == LogBase::Flow {
                            rpc::ok(id, json!({ "text": "" }))
                        } else {
                            rpc::err_data(
                                id,
                                -32001,
                                &format!(
                                    "no log for {}",
                                    service.as_deref().unwrap_or("any service")
                                ),
                                Problem::UnknownService.error_data(),
                            )
                        }
                    }
                    Err(error) => rpc::err_data(
                        id,
                        -32000,
                        &format!(
                            "cannot {}: {error}",
                            match base {
                                LogBase::Svcd => "read logs",
                                LogBase::Flow => "read flows.log",
                            }
                        ),
                        Problem::Internal.error_data(),
                    ),
                }
            }
            Job::ConfigRead { config, service } => {
                match super::plugins::read_config_text(&config, &service) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => super::driver::problem_response(id, -32015, error),
                }
            }
            Job::ConfigWrite {
                config,
                service,
                candidate,
                host_events,
            } => match super::plugins::write_config_text(&config, &service, candidate) {
                Ok((value, changed)) => {
                    if changed {
                        if let Err(error) =
                            host_events.publish_service_config_changed(&service)
                        {
                            warn!(
                                "cannot publish service.config_changed for {service}: {error:?}"
                            );
                        }
                    }
                    rpc::ok(id, value)
                }
                Err(error) => super::driver::problem_response(id, -32016, error),
            },
            Job::Export {
                config,
                service,
                config_only,
                out,
            } => match super::plugins::export_plugin(&config, &service, config_only, &out) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => super::driver::problem_response(id, -32017, error),
            },
            Job::Verify {
                config,
                path,
                pubkey,
            } => match super::plugins::verify_package(&config, &path, pubkey.as_deref()) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => super::driver::problem_response(id, -32019, error),
            },
            Job::Bundle { options } => match super::plugins::bundle_plugin(&options) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => super::driver::problem_response(id, -32018, error),
            },
        }
    }
}

/// 一次提交：任务本身、回包通道和请求编号。队列满时整个 Work 退回给调用方，
/// 回包通道还在，能立刻回一个 `conflict`。
pub(super) struct Work {
    pub(super) job: Job,
    pub(super) reply: Reply,
    pub(super) call: CallId,
    pub(super) id: Option<Value>,
}

struct Queue<T> {
    items: VecDeque<T>,
    closed: bool,
}

/// 固定 worker + 有界 FIFO 的通用池。worker 常驻；空闲时停在 condvar 上，
/// 不占 CPU，也不做空闲销毁：两个线程的常驻成本远小于反复起停带来的竞态与
/// 唤醒延迟。
pub(super) struct BoundedPool<T: Send + 'static> {
    shared: Arc<(Mutex<Queue<T>>, Condvar)>,
    workers: Vec<JoinHandle<()>>,
    capacity: usize,
    closed: AtomicBool,
}

impl<T: Send + 'static> BoundedPool<T> {
    pub(super) fn new(
        threads: usize,
        capacity: usize,
        runner: impl Fn(T) + Send + Sync + 'static,
    ) -> BoundedPool<T> {
        let shared = Arc::new((
            Mutex::new(Queue {
                items: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let runner: Arc<dyn Fn(T) + Send + Sync> = Arc::new(runner);
        let mut workers = Vec::with_capacity(threads.max(1));
        for index in 0..threads.max(1) {
            let shared = shared.clone();
            let runner = runner.clone();
            let handle = thread::Builder::new()
                .name(format!("svcd-host-blocking-{index}"))
                .spawn(move || worker(shared, runner))
                .expect("spawn host blocking worker");
            workers.push(handle);
        }
        BoundedPool {
            shared,
            workers,
            capacity: capacity.max(1),
            closed: AtomicBool::new(false),
        }
    }

    /// 非阻塞提交。队列满/池关闭时把任务原样退回，调用方仍能回包。
    pub(super) fn submit(&self, item: T) -> Result<(), (Busy, T)> {
        enqueue(&self.shared, self.capacity, item)
    }

    /// 给活过 `Daemon` 借用期的 worker 一个只提交的视图：per-service hook lane
    /// 持有它，事件循环走开之后仍能继续投递。池关闭通过队列可见。
    pub(super) fn handle(&self) -> PoolHandle<T> {
        PoolHandle {
            shared: self.shared.clone(),
            capacity: self.capacity,
        }
    }

    /// daemon 退出时关闭入口并等 worker 收尾：排队的任务继续跑完，之后 worker
    /// 退出。正在跑的长任务会拖慢关闭，但不会丢下线程。
    pub(super) fn shutdown(&mut self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        {
            let (lock, cvar) = &*self.shared;
            let mut queue = lock.lock().expect("host blocking queue");
            queue.closed = true;
            cvar.notify_all();
        }
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl<T: Send + 'static> Drop for BoundedPool<T> {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn worker<T: Send + 'static>(
    shared: Arc<(Mutex<Queue<T>>, Condvar)>,
    runner: Arc<dyn Fn(T) + Send + Sync>,
) {
    loop {
        let item = {
            let (lock, cvar) = &*shared;
            let mut queue = lock.lock().expect("host blocking queue");
            while queue.items.is_empty() && !queue.closed {
                queue = cvar.wait(queue).expect("host blocking queue wait");
            }
            match queue.items.pop_front() {
                Some(item) => item,
                None => return,
            }
        };
        // 一个坏任务不能让整个池死掉：panic 只终止这一个任务。
        let _ = catch_unwind(AssertUnwindSafe(|| (runner)(item)));
    }
}

/// [`BoundedPool`] 的可克隆提交侧：调用方留不住池本身时（per-service hook lane）
/// 用它继续投递。
pub(super) struct PoolHandle<T: Send + 'static> {
    shared: Arc<(Mutex<Queue<T>>, Condvar)>,
    capacity: usize,
}

impl<T: Send + 'static> PoolHandle<T> {
    pub(super) fn submit(&self, item: T) -> Result<(), (Busy, T)> {
        enqueue(&self.shared, self.capacity, item)
    }
}

/// 两个提交入口共用的一次入队：先看关闭，再看容量，最后推进 FIFO 并唤醒一个 worker。
fn enqueue<T: Send + 'static>(
    shared: &Arc<(Mutex<Queue<T>>, Condvar)>,
    capacity: usize,
    item: T,
) -> Result<(), (Busy, T)> {
    let (lock, cvar) = &**shared;
    let mut queue = lock.lock().expect("host blocking queue");
    if queue.closed {
        return Err((Busy::Closed, item));
    }
    if queue.items.len() >= capacity {
        return Err((Busy::QueueFull, item));
    }
    queue.items.push_back(item);
    cvar.notify_one();
    Ok(())
}

/// 池任务：纯 I/O 命令直接回包；异步命令的一段把结果送回事件循环。
#[allow(clippy::large_enum_variant)] // 每个 in-flight 安装才有一条，大变体只在 worker 上走一次；boxing 只会给每次提交多一次分配。
pub(super) enum HostTask {
    Reply(Work),
    InstallVerify {
        call: CallId,
        config: Arc<Config>,
        install: crate::face::control::Install,
    },
    InstallCommit {
        call: CallId,
        config: Arc<Config>,
        install: crate::face::control::Install,
        verified: VerifiedInstall,
        still_running: bool,
        bridge: BridgeWorker,
    },
    UninstallRemove {
        call: CallId,
        config: Arc<Config>,
        id: String,
        purge: bool,
        force: bool,
    },
    /// One tool-only capability hook (#624). It runs a process and waits on
    /// it, exactly like the other install/remove hook jobs: the daemon event
    /// loop only submits it and the worker answers the caller's completion
    /// sink.
    Hook(HookTask),
}

/// 宿主池：固定队列上限，任务分派到 `run_host`。
pub(super) fn pool(threads: usize, completions: SyncSender<Completion>) -> BoundedPool<HostTask> {
    let completions = Arc::new(Mutex::new(completions));
    BoundedPool::new(threads, QUEUE_CAPACITY, move |task| {
        run_host(task, &completions)
    })
}

fn run_host(task: HostTask, completions: &Mutex<SyncSender<Completion>>) {
    match task {
        HostTask::Reply(work) => run_work(work),
        HostTask::Hook(task) => task.run(),
        HostTask::InstallVerify {
            call,
            config,
            install,
        } => {
            let outcome = catch_unwind(AssertUnwindSafe(|| verify_install(&config, &install)))
                .unwrap_or_else(
                    |_| Err(Problem::Internal.error("the install verify job panicked")),
                );
            send_completion(completions, Completion::InstallVerified { call, outcome });
        }
        HostTask::UninstallRemove {
            call,
            config,
            id,
            purge,
            force,
        } => {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                let mut poll = || {};
                let mut hooks = crate::supervise::ops::hook::Runner::new(
                    &config.paths,
                    &config.limits,
                    &mut poll,
                );
                crate::manage::uninstall(&config.paths, &id, purge, force, &mut hooks)
            }))
            .unwrap_or_else(|_| Err(Problem::Internal.error("the uninstall job panicked")));
            send_completion(completions, Completion::UninstallRemoved { call, outcome });
        }
        HostTask::InstallCommit {
            call,
            config,
            install,
            verified,
            still_running,
            bridge,
        } => {
            let outcome = catch_unwind(AssertUnwindSafe(|| {
                commit_install(&config, &install, verified, still_running, bridge)
            }))
            .unwrap_or_else(|_| Err(Problem::Internal.error("the install commit job panicked")));
            send_completion(completions, Completion::InstallCommitted { call, outcome });
        }
    }
}

fn send_completion(completions: &Mutex<SyncSender<Completion>>, completion: Completion) {
    // 队列满说明循环长期没抽完成；这一条会由 pending deadline 回 timeout。
    match completions
        .lock()
        .expect("completion sender")
        .try_send(completion)
    {
        Ok(()) | Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {}
    }
}

/// install 第一段：签名、文件表、平台、hooks 策略与解释器。没有任何副作用，
/// 整包读进内存后交给第二段，第二段不再读盘。
fn verify_install(
    config: &Config,
    install: &crate::face::control::Install,
) -> Result<VerifiedInstall, ProblemError> {
    let verified = crate::manage::verify(
        &config.paths,
        std::path::Path::new(&install.path),
        install.domain,
        config.settings.allow_insecure_install,
        install.allow_hooks,
    )?;
    Ok(VerifiedInstall {
        package: verified.package,
        signature_verified: verified.signature_verified,
        interpreter: verified.interpreter,
        domain: verified.domain,
    })
}

/// install 第二段：落盘与 post-install hooks。保留旧同步路径的空间检查与
/// keep-old → replace 回退，所以换到 worker 不改变小卷上的行为。
fn commit_install(
    config: &Config,
    install: &crate::face::control::Install,
    verified: VerifiedInstall,
    still_running: bool,
    mut bridge: BridgeWorker,
) -> Result<crate::kernel::registry::Service, ProblemError> {
    let paths = &config.paths;
    let limits = &config.limits;
    // A package that routed into the core half ignores the root the caller
    // picked: that root belongs to the domain it asked for, while a core only
    // installs into `data/cores` (ADR-0050 revision).
    let requested_root = match install.root.as_deref() {
        Some(root) if verified.domain == install.domain => Some(std::path::Path::new(root)),
        _ => None,
    };
    let mut hooks = super::install_bridge::BridgeHooks::new(&mut bridge, paths, limits);
    let mut downloader = crate::manage::ops::component::store::StoreComponentDownloader::new(
        config,
        crate::selfinstall::upgrade::STORE_ID,
        None,
    );
    let allow_insecure = config.settings.allow_insecure_install;
    let result = crate::manage::install_package_with(
        paths,
        limits,
        &verified.package,
        install.strategy,
        install.allow_hooks,
        verified.interpreter.clone(),
        requested_root,
        verified.domain,
        &mut hooks,
        Some(&mut downloader),
        allow_insecure,
    );
    match result {
        Ok(service) => Ok(service),
        Err(crate::manage::InstallFailure::OutOfSpace(_error))
            if install.strategy == crate::manage::Strategy::KeepOld && !still_running =>
        {
            // The package fits only after the old versions go: same fallback
            // the synchronous path has always had (#432).
            crate::manage::install_package_with(
                paths,
                limits,
                &verified.package,
                crate::manage::Strategy::Replace,
                install.allow_hooks,
                verified.interpreter,
                requested_root,
                verified.domain,
                &mut hooks,
                Some(&mut downloader),
                allow_insecure,
            )
            .map_err(crate::manage::InstallFailure::into_problem)
        }
        Err(failure) => Err(failure.into_problem()),
    }
}

fn run_work(work: Work) {
    let Work {
        job,
        reply,
        call,
        id,
    } = work;
    let id_for_error = id.clone();
    let outcome = catch_unwind(AssertUnwindSafe(|| job.run(id)));
    let response = match outcome {
        Ok(response) => response,
        Err(_) => rpc::err_data(
            id_for_error,
            -32000,
            "the host blocking job panicked",
            Problem::Internal.error_data(),
        ),
    };
    reply.send(rpc::to_line(&super::driver::stamp_call(response, call)));
}

/// 把一笔 hook 任务投进池的 launcher；hook lane 第一次创建时拿它当“在哪跑”的
/// 决策。池满/关闭时把任务原样退回并答复调用方，不丢 sink。
pub(super) fn hook_lane_launcher(
    pool: PoolHandle<HostTask>,
) -> impl Fn(crate::supervise::ops::slot::HookTask) + Send + Sync + 'static {
    move |task| match pool.submit(HostTask::Hook(task)) {
        Ok(()) => {}
        Err((busy, HostTask::Hook(task))) => task.answer(hook_busy(busy)),
        // 这里只投 `Hook`；别的变体出现就是 bug，丢掉也没有调用方可答复。
        Err((_, _)) => {}
    }
}

/// 把任务交给 lane；lane 满了才答复 `Busy`，否则由 lane 负责排队/启动。
pub(super) fn submit_to_hook_lane(
    lane: &Arc<crate::supervise::ops::hook_lane::HookLane>,
    task: Box<crate::supervise::ops::slot::HookTask>,
) {
    if let Err((_, task)) = lane.submit(*task) {
        task.answer(hook_busy(Busy::QueueFull));
    }
}

/// The refusal text shared by a control-channel reply and a hook completion:
/// one wording, so the two carriers cannot describe the same bound differently.
fn busy_detail(busy: Busy) -> &'static str {
    match busy {
        Busy::QueueFull => "busy: the host blocking queue is full",
        Busy::Closed => "busy: the host blocking pool is closing",
    }
}

/// 队列满时的统一回包。
pub(super) fn busy_response(busy: Busy, id: Option<Value>) -> rpc::Response {
    rpc::err_data(
        id,
        -32000,
        busy_detail(busy),
        Problem::Conflict.error_data(),
    )
}

/// The same refusal as [`busy_response`], shaped as a call failure so a hook
/// caller completes its sink instead of hanging on a control-channel reply
/// (#624).
pub(super) fn hook_busy(busy: Busy) -> Failure {
    Failure::new(
        Class::Busy,
        Retry::After(Duration::from_millis(100)),
        busy_detail(busy),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;

    type TestTask = Box<dyn FnOnce() + Send + 'static>;

    /// 池满/关闭时 hook 仍要答复调用方（#624）；只给测试用，不进生产代码。
    fn submit_hook(pool: &BoundedPool<HostTask>, task: Box<HookTask>) {
        match pool.submit(HostTask::Hook(*task)) {
            Ok(()) => {}
            Err((busy, HostTask::Hook(task))) => task.answer(hook_busy(busy)),
            Err((_, _)) => {}
        }
    }

    fn accept<T>(result: Result<(), (Busy, T)>) {
        match result {
            Ok(()) => {}
            Err((busy, _)) => panic!("unexpected refusal: {busy:?}"),
        }
    }

    #[test]
    fn a_full_queue_refuses_the_work_and_returns_it() {
        let mut pool = BoundedPool::new(1, 1, |task: TestTask| task());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();

        accept(pool.submit(Box::new(move || {
            entered_tx.send(()).ok();
            let _ = release_rx.recv();
        }) as TestTask));
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker entered the first task");

        accept(pool.submit(Box::new(|| {}) as TestTask));

        match pool.submit(Box::new(|| {}) as TestTask) {
            Err((Busy::QueueFull, _)) => {}
            Err((other, _)) => panic!("unexpected refusal: {other:?}"),
            Ok(()) => panic!("a third task must be refused while the queue is full"),
        }

        release_tx.send(()).expect("release");
        pool.shutdown();
    }

    /// #624: a hook refused by the full pool still answers its caller. The
    /// refusal becomes a classified `Busy` failure; the sink is never dropped.
    #[test]
    fn a_refused_hook_is_answered_busy() {
        let failure = hook_busy(Busy::QueueFull);
        assert_eq!(failure.class, Class::Busy);
        assert!(failure.detail.contains("full"), "{}", failure.detail);
        let closed = hook_busy(Busy::Closed);
        assert_eq!(closed.class, Class::Busy);
    }

    /// One hook task whose completion sink reports through `tx`. The hook is
    /// never run in the pool tests: the task is only submitted so the pool can
    /// accept or refuse it.
    fn hook_task(
        tx: mpsc::Sender<Result<crate::kernel::contract::Reply, Failure>>,
    ) -> Box<HookTask> {
        let invocation =
            crate::kernel::contract::Invocation::new("echo", json!({}), Duration::from_secs(5));
        let hook = crate::kernel::registry::Hook {
            path: "unused".into(),
            args: Vec::new(),
            env: Default::default(),
            timeout_ms: 5_000,
            interpreter: None,
        };
        let paths = Arc::new(crate::platform::paths::Paths::under(
            &crate::platform::test_support::temp_dir(),
        ));
        let limits = Arc::new(crate::platform::limits::test_default());
        let call = crate::supervise::ops::slot::HookCall::new(
            "test",
            hook,
            invocation,
            Duration::from_secs(5),
            paths,
            None,
            None,
            None,
            limits,
            1024,
        );
        Box::new(HookTask::new(
            call,
            Box::new(move |outcome| {
                let _ = tx.send(outcome);
            }),
        ))
    }

    /// #632: the real pool (not just `hook_busy`) refuses a hook when the queue
    /// is full and still answers its sink with `Busy`; a closing pool does the
    /// same. The sink is never dropped and the queue never grows past its bound.
    #[test]
    fn a_full_pool_refuses_a_hook_and_answers_its_sink() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let entered = std::sync::Mutex::new(Some(entered_tx));
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = std::sync::Mutex::new(release_rx);
        let mut pool = BoundedPool::new(1, 1, move |task: HostTask| {
            if let Some(entered) = entered.lock().expect("entered").take() {
                entered.send(()).ok();
                let _ = release_rx.lock().expect("release").recv();
            }
            drop(task);
        });

        // Occupy the only worker ...
        let (first_tx, first_rx) = mpsc::channel();
        accept(pool.submit(HostTask::Hook(*hook_task(first_tx))));
        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("worker took the first hook");
        // ... and the one queue slot ...
        let (second_tx, second_rx) = mpsc::channel();
        accept(pool.submit(HostTask::Hook(*hook_task(second_tx))));

        // ... so the next hook is refused, and the refusal reaches its caller.
        let (tx, rx) = mpsc::channel();
        submit_hook(&pool, hook_task(tx));
        let failure = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the refused hook answered its sink")
            .expect_err("a full pool must fail the hook");
        assert_eq!(failure.class, Class::Busy);
        assert!(failure.detail.contains("full"), "{}", failure.detail);

        // Releasing the worker lets the queued hook run and the pool close; the
        // two accepted tasks were dropped by the test runner, so their sinks
        // answer on drop rather than hanging.
        release_tx.send(()).expect("release");
        pool.shutdown();
        drop((first_rx, second_rx));

        let (tx, rx) = mpsc::channel();
        submit_hook(&pool, hook_task(tx));
        let failure = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the closed pool answered the hook")
            .expect_err("a closed pool must fail the hook");
        assert_eq!(failure.class, Class::Busy);
        assert!(failure.detail.contains("closing"), "{}", failure.detail);
    }

    #[test]
    fn a_panicking_task_does_not_kill_the_worker() {
        let (done_tx, done_rx) = mpsc::channel();
        let mut pool = BoundedPool::new(1, 4, move |task: TestTask| task());
        accept(pool.submit(Box::new(|| -> () { panic!("boom") }) as TestTask));
        let done_tx = std::sync::Mutex::new(done_tx);
        accept(pool.submit(Box::new(move || {
            done_tx.lock().unwrap().send(()).ok();
        }) as TestTask));
        done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("the worker survived the panic and ran the next task");
        pool.shutdown();
    }
}
