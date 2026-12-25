//! The install worker and the daemon event loop talking while a package is
//! still inside its commit transaction.
//!
//! Script hooks run in the worker as before. A declarative post-install call
//! needs the installed service (and its component instances) running, which
//! belongs to the supervisor. The worker therefore asks the event loop to make
//! the service available, call the capability, and tear it down again if the
//! transaction is about to roll back. Because the worker blocks for each answer,
//! the installer's existing rollback (files, config, composite flows) still
//! runs inside the same install transaction.

use std::sync::mpsc::{Receiver, Sender};

use serde_json::Value;

use crate::daemon::blocking::BoundedPool;
use crate::daemon::job_api::projector_for;
use crate::daemon::jobs::{CallJobs, JobSpec};
use crate::kernel::contract::{CapabilityName, Invocation, ReplySink};
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::hook::{HookSpec, Hooks, PostInstallCall};
use crate::kernel::job::{JobOwner, JobState};
use crate::kernel::registry::Service;
use crate::platform::clock::Clock;
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::supervise::ops::host::Supervisor;
use crate::supervise::ops::invoke::{self, Outcome};

use super::blocking::HostTask;
use super::Daemon;

pub(crate) type BridgeReply = Result<(), ProblemError>;

pub(crate) enum BridgeRequest {
    /// Register and start the service for the following actions.
    Ready { service: Service },
    /// Invoke one capability on the service registered by `Ready`.
    Call {
        capability: String,
        arguments: Value,
    },
    /// Stop and forget the temporary runtime before the installer rolls back.
    Abort,
}

/// The daemon side of one in-flight install's bridge.
pub(crate) struct BridgeHost {
    pub(crate) requests: Receiver<BridgeRequest>,
    pub(crate) replies: Sender<BridgeReply>,
}

/// The worker side of one in-flight install's bridge.
pub(crate) struct BridgeWorker {
    requests: Sender<BridgeRequest>,
    replies: Receiver<BridgeReply>,
}

pub(crate) fn channels() -> (BridgeHost, BridgeWorker) {
    let (request_tx, request_rx) = std::sync::mpsc::channel();
    let (reply_tx, reply_rx) = std::sync::mpsc::channel();
    (
        BridgeHost {
            requests: request_rx,
            replies: reply_tx,
        },
        BridgeWorker {
            requests: request_tx,
            replies: reply_rx,
        },
    )
}

/// The install worker's `Hooks` implementation: scripts stay local, runtime
/// actions cross the bridge to the daemon event loop.
pub(crate) struct BridgeHooks<'a> {
    worker: &'a mut BridgeWorker,
    paths: &'a Paths,
    limits: &'a crate::platform::limits::Limits,
}

impl<'a> BridgeHooks<'a> {
    pub(crate) fn new(
        worker: &'a mut BridgeWorker,
        paths: &'a Paths,
        limits: &'a crate::platform::limits::Limits,
    ) -> Self {
        BridgeHooks {
            worker,
            paths,
            limits,
        }
    }

    fn ask(&mut self, request: BridgeRequest) -> Result<(), ProblemError> {
        self.worker
            .requests
            .send(request)
            .map_err(|_| Problem::Internal.error("install bridge closed"))?;
        self.worker
            .replies
            .recv()
            .map_err(|_| Problem::Internal.error("install bridge closed"))?
    }
}

impl Hooks for BridgeHooks<'_> {
    fn run(&mut self, spec: &HookSpec<'_>) -> Result<(), ProblemError> {
        let mut poll = || {};
        crate::supervise::ops::hook::run(spec, self.paths, self.limits, &mut poll)
    }

    fn begin_post_install(&mut self, service: &Service) -> Result<(), ProblemError> {
        self.ask(BridgeRequest::Ready {
            service: service.clone(),
        })
    }

    fn call(&mut self, spec: &PostInstallCall<'_>) -> Result<(), ProblemError> {
        self.ask(BridgeRequest::Call {
            capability: spec.capability.to_string(),
            arguments: spec.arguments.clone(),
        })
    }

    fn abort_post_install(&mut self, _id: &str) -> Result<(), ProblemError> {
        self.ask(BridgeRequest::Abort)
    }
}

/// The service definition and temporary runtime created for post-install
/// actions. `cleanup` stops the new service, forgets it, and restores the
/// previous registry entry; the installer still owns the files and rolls them
/// back after the bridge says so.
pub(crate) struct PostInstallRuntime {
    pub(crate) old_service: Option<Service>,
    pub(crate) new_service: Option<Service>,
}

/// Register and start the service (and, for a composite app, its component
/// instances) so the ordered post-install actions can run. The service is
/// always enabled for this temporary runtime, even when the package lands
/// disabled; the committed definition restores its real switch afterwards.
pub(crate) fn prepare_runtime(
    host: &mut Supervisor,
    service: Service,
    clock: &Clock,
) -> Result<PostInstallRuntime, ProblemError> {
    let id = service.id.clone();
    let old_service = host.registry.get(&id).cloned();
    let mut runtime = PostInstallRuntime {
        old_service,
        new_service: None,
    };
    if host.is_running(&id) {
        if let Err(error) = host.stop_service(&id, clock) {
            cleanup_runtime(host, &mut runtime, clock);
            return Err(error);
        }
    }
    let mut runtime_service = service;
    runtime_service.enabled = true;
    if let Err(error) = host.install(runtime_service.clone(), false) {
        cleanup_runtime(host, &mut runtime, clock);
        return Err(error);
    }
    runtime.new_service = Some(runtime_service.clone());
    let now = clock.now();
    host.tick(now);
    // The component fingerprint can already match if the event loop refreshed
    // while the install worker was committing the app tree. Load the new app's
    // bindings explicitly so the temporary runtime can route its calls.
    if crate::supervise::ops::component::is_component_app(&runtime_service) {
        host.load_components(now.mono_ms, true);
    }
    if !runtime_service.is_tool_only() {
        if let Err(error) = host.start_service(&id, clock) {
            cleanup_runtime(host, &mut runtime, clock);
            return Err(error);
        }
    }
    Ok(runtime)
}

pub(crate) fn cleanup_runtime(
    host: &mut Supervisor,
    runtime: &mut PostInstallRuntime,
    clock: &Clock,
) {
    let id = runtime
        .new_service
        .as_ref()
        .map(|service| service.id.clone());
    if let Some(new_service) = runtime.new_service.take() {
        if host.is_running(&new_service.id) {
            if let Err(error) = host.stop_service(&new_service.id, clock) {
                warn!(
                    "plugin {}: could not stop temporary runtime: {}",
                    new_service.id, error
                );
            }
        }
        host.forget(&new_service.id);
    }
    if let Some(old_service) = runtime.old_service.take() {
        if let Err(error) = host.install(old_service, false) {
            if let Some(id) = id {
                warn!(
                    "plugin {}: could not restore previous service: {}",
                    id, error
                );
            }
        }
    }
}

/// One install command's live bridge and the runtime it created.
pub(crate) struct InstallBridgeSession {
    pub(crate) host: BridgeHost,
    pub(crate) id: String,
    pub(crate) runtime: Option<PostInstallRuntime>,
}

impl InstallBridgeSession {
    pub(crate) fn new(host: BridgeHost, id: String) -> Self {
        InstallBridgeSession {
            host,
            id,
            runtime: None,
        }
    }
}

/// The hook sink for synchronous installs (the in-loop `install_staged` path
/// used by HTTP uploads). It borrows the daemon for the duration of the
/// install commit and hands the temporary runtime back when finished.
pub(crate) struct SyncHooks<'a> {
    daemon: &'a mut Daemon,
    clock: &'a Clock,
    runtime: Option<PostInstallRuntime>,
}

impl<'a> SyncHooks<'a> {
    pub(crate) fn new(daemon: &'a mut Daemon, clock: &'a Clock) -> Self {
        SyncHooks {
            daemon,
            clock,
            runtime: None,
        }
    }

    pub(crate) fn into_runtime(self) -> Option<PostInstallRuntime> {
        self.runtime
    }
}

impl Hooks for SyncHooks<'_> {
    fn run(&mut self, spec: &HookSpec<'_>) -> Result<(), ProblemError> {
        let mut poll = self.daemon.host.hook_pump();
        let mut runner = crate::supervise::ops::hook::Runner::new(
            &self.daemon.config.paths,
            &self.daemon.config.limits,
            &mut poll,
        );
        runner.run(spec)
    }

    fn begin_post_install(&mut self, service: &Service) -> Result<(), ProblemError> {
        if self.runtime.is_some() {
            return Err(Problem::Internal.error("post-install runtime requested twice"));
        }
        self.runtime = Some(prepare_runtime(
            &mut self.daemon.host,
            service.clone(),
            self.clock,
        )?);
        Ok(())
    }

    fn call(&mut self, spec: &PostInstallCall<'_>) -> Result<(), ProblemError> {
        let service = self
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.new_service.clone())
            .ok_or_else(|| Problem::Internal.error("post-install service is not registered"))?;
        self.daemon.bump_catalog();
        call_capability(
            &mut self.daemon.host,
            &mut self.daemon.jobs,
            &self.daemon.blocking,
            &self.daemon.config,
            &service,
            spec.capability,
            spec.arguments.clone(),
            self.clock,
        )
    }

    fn abort_post_install(&mut self, _id: &str) -> Result<(), ProblemError> {
        if let Some(mut runtime) = self.runtime.take() {
            cleanup_runtime(&mut self.daemon.host, &mut runtime, self.clock);
            self.daemon.bump_catalog();
        }
        Ok(())
    }
}

/// Run one declarative post-install capability synchronously. The install
/// worker (or the in-loop staged install) is waiting for the answer, so the
/// supervisor pumps plugin I/O inside this loop until the job reaches a
/// terminal state.
#[allow(clippy::too_many_arguments)]
pub(crate) fn call_capability(
    host: &mut Supervisor,
    jobs: &mut CallJobs,
    blocking: &BoundedPool<HostTask>,
    config: &Config,
    service: &Service,
    capability: &str,
    mut arguments: Value,
    clock: &Clock,
) -> Result<(), ProblemError> {
    if service
        .contract
        .capability(&CapabilityName::new(capability))
        .is_none()
    {
        return Err(Problem::Invalid.error(format!(
            "post-install capability is not declared: {}",
            capability
        )));
    }
    crate::platform::storage::resolve_args(&config.paths, &mut arguments)
        .map_err(|error| Problem::Invalid.error(format!("post-install arguments: {}", error)))?;
    let mut invocation = Invocation::new(capability, arguments, config.limits.default_timeout);
    invocation.trace = Some("post-install".to_string());
    if let Err(rejection) = service.contract.prepare(&mut invocation) {
        return Err(Problem::Invalid.error(format!(
            "post-install call {} rejected: {}",
            capability,
            rejection.as_str()
        )));
    }
    let spec = JobSpec {
        owner: JobOwner::Operator,
        service: service.id.clone(),
        capability: invocation.capability.as_str().to_string(),
        purpose: Some("post-install".to_string()),
        timeout: invocation.timeout,
        persist: false,
        projector: projector_for(service),
    };
    let sink: ReplySink = Box::new(|_| {});
    let handle = jobs.start_sync(spec, sink);
    invocation.cancel = handle.cancel.clone();
    let done = jobs.track(&handle.id);
    match invoke::call(host, service, invocation, None, None, done) {
        Outcome::Started => {}
        Outcome::NoRuntime => {
            jobs.track(&handle.id)(Err(invoke::no_runtime_failure(format!(
                "service {} has no runtime",
                service.id
            ))));
        }
        Outcome::BuiltinFailed(failure)
        | Outcome::SlotFailed(failure)
        | Outcome::Disabled(failure) => {
            jobs.track(&handle.id)(Err(failure));
        }
        Outcome::ToolHook(hook) => {
            let launcher = crate::daemon::blocking::hook_lane_launcher(blocking.handle());
            let lane = host.hook_lane(&hook.id, hook.concurrent, launcher);
            crate::daemon::blocking::submit_to_hook_lane(&lane, hook.task);
        }
        Outcome::Rejected(rejection) => {
            jobs.reject(&handle.id, invoke::rejection_failure(rejection));
        }
    }
    loop {
        let view = jobs
            .get(&JobOwner::Operator, &handle.id)
            .map_err(|error| error)?;
        if view.is_terminal() {
            return match view.state {
                JobState::Completed => Ok(()),
                _ => {
                    let detail = view
                        .failure
                        .map(|failure| failure.detail)
                        .unwrap_or_else(|| format!("post-install call ended as {:?}", view.state));
                    Err(Problem::Internal.error(format!(
                        "post-install call {} failed: {}",
                        capability, detail
                    )))
                }
            };
        }
        let now = clock.now();
        host.tick(now);
        jobs.tick();
        host.wait_for_work(std::time::Duration::from_millis(20));
    }
}
