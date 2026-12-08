//! 命令分发与 auth/status：从 `driver.rs` 拆出。

use super::*;

#[cfg(feature = "flow")]
use std::sync::Arc;
#[cfg(feature = "flow")]
use std::time::Duration;

#[cfg(feature = "flow")]
use crate::kernel::contract::Reply;
#[cfg(feature = "flow")]
use crate::kernel::failure::{Class, Failure, Problem, Retry};
#[cfg(feature = "flow")]
use crate::wire::control::channel;

impl Daemon {
    pub(crate) fn dispatch(
        &mut self,
        clock: &Clock,
        call: CallId,
        id: Option<Value>,
        command: control::Command,
    ) -> rpc::Response {
        let now = clock.now();
        match command {
            control::Command::Ping => rpc::ok(id, json!({"ok": true})),
            control::Command::Compat => rpc::ok(
                id,
                serde_json::to_value(compat::detect(&self.config.paths, MAX_SCHEMA, MAX_PROTOCOL))
                    .unwrap_or(Value::Null),
            ),
            control::Command::Shutdown => {
                self.shutdown = true;
                rpc::ok(id, json!({"ok": true}))
            }
            control::Command::ToolsPage { cursor, limit } => {
                match self.tools_page(cursor.as_deref(), limit, now) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32602, error),
                }
            }
            control::Command::Version => rpc::ok(id, json!({ "version": self.catalog.version() })),
            control::Command::List => {
                // Only the flow overlay mutates the list; the lean build reads it
                // and answers.
                #[cfg_attr(not(feature = "flow"), allow(unused_mut))]
                let mut statuses = self.host.statuses(now);
                #[cfg(feature = "flow")]
                for status in &mut statuses {
                    crate::supervise::ops::flow::overlay(&self.engine, status, now);
                }
                rpc::ok(id, json!({"services": statuses}))
            }
            control::Command::Status { service, probe } => {
                match self.host.status_for_id(&service, now) {
                    Some(mut status) => {
                        if probe {
                            self.host.probe_status(&service, &mut status);
                        }
                        #[cfg(feature = "flow")]
                        crate::supervise::ops::flow::overlay(&self.engine, &mut status, now);
                        rpc::ok(id, status_json(status))
                    }
                    None => rpc::err_data(
                        id,
                        -32001,
                        &format!("unknown service: {}", service),
                        Problem::UnknownService.error_data(),
                    ),
                }
            }
            control::Command::Enable { service } => {
                status_response(id, -32005, self.host.set_enabled(&service, true, clock))
            }
            control::Command::Disable { service } => {
                status_response(id, -32005, self.host.set_enabled(&service, false, clock))
            }
            #[cfg(feature = "flow")]
            control::Command::FlowV4(command) => match self.flow_command(*command) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32023, error),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowList => rpc::ok(
                id,
                crate::supervise::ops::flow::list(&self.host, &self.engine, clock.now()),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowGet { flow } => {
                match crate::supervise::ops::flow_definition::definition(&self.host, &flow) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowRuns { flow, state, limit } => rpc::ok(
                id,
                crate::supervise::ops::flow_admin::runs(
                    &self.engine,
                    flow.as_deref(),
                    state.as_deref(),
                    limit,
                ),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowValidate { definition } => rpc::ok(
                id,
                crate::supervise::ops::flow_admin::validation_json(
                    &crate::supervise::ops::flow_admin::validate(&self.host, &definition),
                ),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowEstimate { definition } => rpc::ok(
                id,
                crate::supervise::ops::flow_estimate::estimate(&self.host, &definition),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowTargets { service } => rpc::ok(
                id,
                crate::supervise::ops::flow_admin::targets(&self.host, service.as_deref()),
            ),
            #[cfg(feature = "flow")]
            #[cfg(feature = "flow")]
            control::Command::FlowLogs { lines, level } => blocking::Job::Logs {
                config: self.config.clone(),
                base: blocking::LogBase::Flow,
                service: None,
                lines,
                level,
            }
            .run(id),
            #[cfg(feature = "flow")]
            control::Command::FlowLogsClear => match self.engine.clear_log(clock) {
                Ok(files) => rpc::ok(id, json!({ "cleared": "flows", "files": files })),
                Err(error) => problem_response(
                    id,
                    -32013,
                    Problem::Internal.error(format!("clear flows.log: {}", error)),
                ),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowApprove { run, note } => {
                match self.engine.approve(&run, note, now, clock) {
                    Some(value) => rpc::ok(id, value),
                    None => problem_response(
                        id,
                        -32023,
                        Problem::Conflict.error("run is not paused at a gate"),
                    ),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowRecover {
                run,
                step,
                item,
                action,
                output,
                note,
            } => match self.engine.recover(
                &run,
                step.as_deref(),
                item,
                action,
                output,
                note,
                now,
                clock,
            ) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32023, error),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowReplay { run, verify } => {
                match crate::supervise::ops::flow_admin::replay(
                    &self.host,
                    &self.engine,
                    &run,
                    verify,
                    clock,
                ) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowJournalCompact { run } => {
                match self.engine.compact_journal(&run, clock) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowResume { run, from, force } => {
                match crate::supervise::ops::flow_admin::resume(
                    &mut self.host,
                    &mut self.engine,
                    clock,
                    &run,
                    from.as_deref(),
                    force,
                ) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowRun { run } => match self.engine.get(&run) {
                Some(record) => {
                    let mut value = json!(record);
                    value["retry"] = crate::supervise::ops::flow_admin::retry_projection(
                        &self.host,
                        &self.engine,
                        &run,
                    );
                    rpc::ok(id, value)
                }
                None => rpc::err_data(
                    id,
                    -32001,
                    &format!("unknown run: {}", run),
                    Problem::UnknownService.error_data(),
                ),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowStats { flow, since_secs } => {
                let filter = crate::supervise::ops::flow_stats::Filter { flow, since_secs };
                rpc::ok(
                    id,
                    crate::supervise::ops::flow_stats::aggregate(
                        &self.engine.history(),
                        &filter,
                        clock.epoch_ms(),
                    ),
                )
            }
            #[cfg(feature = "flow")]
            control::Command::FlowRunInput { run } => match self.engine.read_run_input(&run) {
                Ok(input) => rpc::ok(id, json!({ "run": run, "input": input })),
                Err(crate::orchestrate::ops::engine::RunInputError::UnknownRun) => rpc::err_data(
                    id,
                    -32001,
                    &format!("unknown run: {}", run),
                    Problem::UnknownService.error_data(),
                ),
                Err(crate::orchestrate::ops::engine::RunInputError::Unavailable) => rpc::err_data(
                    id,
                    -32002,
                    &format!("run input is not available: {}", run),
                    Problem::Internal.error_data(),
                ),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowRunDelete { run } => {
                match crate::supervise::ops::flow_admin::delete_run(&mut self.engine, &run) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowRunsClear { flow } => {
                match crate::supervise::ops::flow_admin::clear_runs(&mut self.engine, &flow) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowRunsClearAll => {
                match crate::supervise::ops::flow_admin::clear_all_runs(&mut self.engine) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowPause { run } => {
                if self.engine.pause_run(&run, now, clock) {
                    rpc::ok(id, json!({ "paused": true }))
                } else {
                    rpc::err_data(
                        id,
                        -32001,
                        &format!("run cannot be paused (not running): {run}"),
                        Problem::Conflict.error_data(),
                    )
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowContinue { run } => {
                if self.engine.continue_run(&run, now, clock) {
                    rpc::ok(id, json!({ "continued": true }))
                } else {
                    rpc::err_data(
                        id,
                        -32001,
                        &format!("run cannot be continued (not paused by operator): {run}"),
                        Problem::Conflict.error_data(),
                    )
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowCancel { run } => {
                if self.engine.cancel(&run, clock) {
                    rpc::ok(id, json!({ "cancelled": true }))
                } else {
                    rpc::err_data(
                        id,
                        -32001,
                        &format!("unknown run: {}", run),
                        Problem::UnknownService.error_data(),
                    )
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowTrigger { flow, input } => {
                match crate::supervise::ops::flow::trigger(
                    &mut self.host,
                    &mut self.engine,
                    &flow,
                    input,
                    clock,
                ) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32003, error),
                }
            }
            #[cfg(feature = "flow")]
            control::Command::FlowMigrate(apply) => {
                match crate::supervise::ops::flow_migrate::migrate(&mut self.host, apply) {
                    Ok(value) => rpc::ok(id, value),
                    Err(error) => problem_response(id, -32023, error),
                }
            }
            control::Command::InstallStaged(install) => {
                match self.install_staged(install, call, clock) {
                    Ok(status) => rpc::ok(id, status_json(status)),
                    Err(error) => {
                        warn!("call={} install failed: {}", call, error.detail());
                        problem_response(id, -32006, error)
                    }
                }
            }
            control::Command::AuthStatus => match self.auth_status() {
                Ok(status) => rpc::ok(id, auth_json(&status)),
                Err(error) => problem_response(id, -32008, error),
            },
            control::Command::RestartDaemon => match self.restart_daemon() {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32013, error),
            },
            control::Command::LogsClear { service } => match self.clear_logs(service) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32013, error),
            },
            control::Command::LogsRead {
                service,
                lines,
                level,
            } => blocking::Job::Logs {
                config: self.config.clone(),
                base: blocking::LogBase::Svcd,
                service,
                lines,
                level,
            }
            .run(id),
            control::Command::Location { service } => match self.plugin_where(&service) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32014, error),
            },
            control::Command::ConfigRead { service } => blocking::Job::ConfigRead {
                config: self.config.clone(),
                service,
            }
            .run(id),
            control::Command::ConfigWrite { service, candidate } => blocking::Job::ConfigWrite {
                config: self.config.clone(),
                service,
                candidate,
            }
            .run(id),
            control::Command::Export {
                service,
                config_only,
                out,
            } => blocking::Job::Export {
                config: self.config.clone(),
                service,
                config_only,
                out,
            }
            .run(id),
            control::Command::Verify { path, pubkey } => blocking::Job::Verify {
                config: self.config.clone(),
                path,
                pubkey,
            }
            .run(id),
            control::Command::Bundle(options) => blocking::Job::Bundle { options }.run(id),
            control::Command::AuthPasswd { password } => match self.auth_passwd(&password) {
                Ok(status) => rpc::ok(id, auth_json(&status)),
                Err(error) => problem_response(id, -32008, error),
            },
            // handle() routes streaming tool calls to the reply sink; a direct
            // caller has no sink, so refuse instead of dropping the call.
            control::Command::ToolCall(_) => rpc::err_data(
                id,
                -32603,
                "tools/call needs a control reply sink",
                Problem::Internal.error_data(),
            ),
            // 状态类命令在 handle 里已被 pending 拦截；直调 dispatch 时
            // 说明接线漏了，明确报错而不是给出错误的状态。
            _command => problem_response(
                id,
                -32000,
                Problem::Internal.error("command was not routed by handle"),
            ),
        }
    }

    /// Restart the daemon after a settings save.
    ///
    /// The route is the one `svcd restart` and an upgrade take (#317): a user
    /// daemon is replaced by a detached helper, a service daemon is handed to
    /// the init system that will respawn it, and a host with neither gets the
    /// command to run by hand. The save already happened, so a helper that
    /// cannot start is a hint, not a failed request.
    pub(crate) fn restart_daemon(&mut self) -> Result<serde_json::Value, ProblemError> {
        let restarted = crate::selfinstall::restart_now(None);
        if let Some(helper) = restarted.helper {
            // The helper stops this daemon itself, after a short grace period
            // that lets the HTTP response carrying `restarting: true` flush.
            // Shutting down here could kill the process before the reply
            // reaches the browser.
            return Ok(json!({"restarting": true, "helper": helper}));
        }
        let hint = restarted
            .hint
            .unwrap_or_else(crate::selfinstall::manual_hint);
        Ok(json!({"restarting": false, "hint": format!("saved; {}", hint)}))
    }

    /// Clear the daemon log or one plugin's logs. The daemon log goes through
    /// its writer because that writer holds the open handle; a plugin's service
    /// log goes through the slot for the same reason, and its hooks log is
    /// removed directly (no hook writer outlives the hook).
    pub(crate) fn clear_logs(
        &mut self,
        service: Option<String>,
    ) -> Result<serde_json::Value, ProblemError> {
        let Some(id) = service else {
            let files = log::reset_svcd()
                .map_err(|error| Problem::Internal.error(format!("clear svcd.log: {}", error)))?;
            log::record(
                log::Level::Info,
                &format!("logs cleared: svcd ({} files)", files),
            );
            return Ok(json!({"cleared": "svcd", "files": files}));
        };
        if self.host.service(&id).is_none() {
            return Err(Problem::UnknownPlugin.error(format!("unknown plugin: {}", id)));
        }
        let files = self
            .host
            .clear_logs(&id)
            .map_err(|error| Problem::Internal.error(format!("clear {} logs: {}", id, error)))?;
        Ok(json!({"cleared": id, "files": files}))
    }

    #[cfg(feature = "http")]
    pub(crate) fn auth_status(&self) -> Result<LanStatus, ProblemError> {
        self.api
            .as_ref()
            .ok_or_else(|| ProblemError::new(Problem::Internal, "HTTP API is not running"))?
            .status()
            .map_err(|detail| ProblemError::new(Problem::Internal, detail))
    }

    #[cfg(not(feature = "http"))]
    pub(crate) fn auth_status(&self) -> Result<LanStatus, ProblemError> {
        Err(ProblemError::new(
            Problem::Internal,
            "HTTP API is disabled in this build",
        ))
    }

    #[cfg(feature = "http")]
    pub(crate) fn auth_passwd(&self, password: &str) -> Result<LanStatus, ProblemError> {
        if password.is_empty() {
            return Err(ProblemError::new(
                Problem::Internal,
                "password must not be empty",
            ));
        }
        let path =
            self.config.settings_path.as_deref().ok_or_else(|| {
                ProblemError::new(Problem::Internal, "svcd.conf path is unavailable")
            })?;
        let hash = crate::platform::auth::hash_password(password)
            .map_err(|detail| ProblemError::new(Problem::Internal, detail))?;
        settings::update_value(path, "auth_passwd", &hash)
            .map_err(|detail| ProblemError::new(Problem::Internal, detail))?;
        self.api
            .as_ref()
            .ok_or_else(|| ProblemError::new(Problem::Internal, "HTTP API is not running"))?
            .set_password(hash)
            .map_err(|detail| ProblemError::new(Problem::Internal, detail))
    }

    #[cfg(not(feature = "http"))]
    pub(crate) fn auth_passwd(&self, _password: &str) -> Result<LanStatus, ProblemError> {
        Err(ProblemError::new(
            Problem::Internal,
            "HTTP API is disabled in this build",
        ))
    }
}

/// The most `svcd.*` step calls allowed to wait for a control reply at once.
/// Flow concurrency already bounds this; the cap keeps a bug or a burst of runs
/// from growing the waiter vector without bound.
#[cfg(feature = "flow")]
const MAX_CONTROL_WAITERS: usize = 256;

#[cfg(feature = "flow")]
impl Daemon {
    /// Hand this engine tick's `svcd.*` calls to the one control-surface path.
    ///
    /// The calls are injected as ordinary `PendingCall`s, so the tier check,
    /// command parser and async install/start machinery are exactly the ones a
    /// CLI or MCP caller uses. The reply goes to a local `Receiver<String>` that
    /// `pump_control` polls from the event loop.
    pub(in crate::daemon) fn dispatch_control(
        &mut self,
        clock: &Clock,
        calls: Vec<crate::daemon::flow::ControlCall>,
    ) {
        for call in calls {
            // A synchronous command may already have queued its reply for an
            // earlier waiter in this same tick. Drain those before counting:
            // otherwise a burst larger than the cap reports a false `Busy`
            // even though none of those calls is still waiting.
            self.pump_control();
            if self.control_waiters.len() >= MAX_CONTROL_WAITERS {
                (call.done)(Err(Failure::new(
                    Class::Busy,
                    Retry::After(Duration::from_millis(100)),
                    "too many management calls are waiting for a control reply",
                )));
                continue;
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let endpoint = channel::Endpoint::for_method(call.method);
            // A blocking control command answers from a worker. Wake the event
            // loop with the supervisor's latch so `pump_control` runs without a
            // polling tick; the control connection server uses the same
            // mechanism for its own wake pipe.
            let wake = Arc::new({
                let wake = self.host.wake.clone();
                move || wake.notify()
            });
            self.control_waiters
                .push(crate::daemon::flow::ControlWaiter {
                    rx,
                    done: Some(call.done),
                    cancel: call.cancel,
                });
            self.handle(
                clock,
                channel::PendingCall {
                    line: channel::request_line(call.method, call.params),
                    reply: channel::Reply::with_notify(tx, channel::Notify::from_fn(wake)),
                    endpoint,
                },
            );
        }
        self.pump_control();
    }

    /// Complete every management call whose reply (or cancellation) is ready.
    pub(in crate::daemon) fn pump_control(&mut self) {
        let mut ready: Vec<(usize, Result<Reply, Failure>)> = Vec::new();
        for (index, waiter) in self.control_waiters.iter().enumerate() {
            if waiter.cancel.is_cancelled() {
                ready.push((
                    index,
                    Err(Failure::new(
                        Class::Cancelled,
                        Retry::Never,
                        "the flow step was cancelled before the management call answered",
                    )),
                ));
                continue;
            }
            match waiter.rx.try_recv() {
                Ok(line) => ready.push((index, control_outcome(&line))),
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(std::sync::mpsc::TryRecvError::Disconnected) => ready.push((
                    index,
                    Err(Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        "the control reply channel closed before the management call answered",
                    )),
                )),
            }
        }
        for (index, outcome) in ready.into_iter().rev() {
            let mut waiter = self.control_waiters.remove(index);
            if let Some(done) = waiter.done.take() {
                done(outcome);
            }
        }
    }
}

/// Project one control JSON-RPC reply into a step outcome.
#[cfg(feature = "flow")]
fn control_outcome(line: &str) -> Result<Reply, Failure> {
    let response = match serde_json::from_str::<rpc::Response>(line) {
        Ok(response) => response,
        Err(error) => {
            return Err(Failure::new(
                Class::ImplementationError,
                Retry::Never,
                format!("cannot decode the management reply: {error}"),
            ))
        }
    };
    if let Some(error) = response.error {
        let class = Problem::from_error_data(error.data.as_ref())
            .map(problem_class)
            .unwrap_or(Class::ImplementationError);
        return Err(Failure::new(class, class.default_retry(), error.message));
    }
    match response.result {
        Some(value) => Ok(Reply::Value(value)),
        None => Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            "the management reply carried neither a result nor an error",
        )),
    }
}

/// Map the management `Problem` vocabulary onto the eight step failure classes.
///
/// Only the four classes a flow can act on get a dedicated mapping. An unknown
/// service is a permanent authoring/typo error, not `not_running`, so it stays
/// an implementation error like the other management categories.
#[cfg(feature = "flow")]
fn problem_class(problem: Problem) -> Class {
    match problem {
        Problem::Timeout => Class::Timeout,
        Problem::TooLarge => Class::FrameTooLarge,
        Problem::MissingDependency => Class::MissingDependency,
        Problem::Conflict => Class::Busy,
        Problem::UnknownService
        | Problem::UnknownPlugin
        | Problem::UnknownStrategy
        | Problem::CoreService
        | Problem::NotAPlugin
        | Problem::NotAService
        | Problem::Invalid
        | Problem::UnsupportedPlatform
        | Problem::InsufficientSpace
        | Problem::Internal => Class::ImplementationError,
    }
}

#[cfg(all(test, feature = "flow"))]
mod tests {
    use super::*;
    use crate::daemon::flow::ControlWaiter;
    use crate::kernel::contract::CancelToken;
    use crate::kernel::registry::Registry;
    use serde_json::json;

    fn daemon() -> Daemon {
        let (_tx, rx) = std::sync::mpsc::channel();
        Daemon::new(Registry::new(), rx, None)
    }

    #[test]
    fn control_errors_map_to_the_step_classes() {
        for (problem, class) in [
            (Problem::Timeout, Class::Timeout),
            (Problem::TooLarge, Class::FrameTooLarge),
            (Problem::MissingDependency, Class::MissingDependency),
            (Problem::Conflict, Class::Busy),
            (Problem::UnknownService, Class::ImplementationError),
            (Problem::Invalid, Class::ImplementationError),
            (Problem::Internal, Class::ImplementationError),
        ] {
            let line = rpc::to_line(&rpc::err_data(
                None,
                -32000,
                "management failed",
                problem.error_data(),
            ));
            let failure = control_outcome(&line).expect_err("error reply");
            assert_eq!(failure.class, class, "{problem:?}");
        }
    }

    #[test]
    fn a_control_result_becomes_the_step_value() {
        let line = rpc::to_line(&rpc::ok(None, json!({"services": []})));
        assert_eq!(
            control_outcome(&line).expect("result"),
            Reply::Value(json!({"services": []}))
        );
    }

    #[test]
    fn a_cancelled_waiter_completes_with_cancelled() {
        let mut daemon = daemon();
        let (_tx, rx) = std::sync::mpsc::channel();
        let cancel = CancelToken::default();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        daemon.control_waiters.push(ControlWaiter {
            rx,
            done: Some(Box::new(move |outcome| {
                done_tx.send(outcome).ok();
            })),
            cancel: cancel.clone(),
        });
        cancel.cancel();
        daemon.pump_control();
        let failure = done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("cancelled waiter answered")
            .expect_err("cancelled is a failure");
        assert_eq!(failure.class, Class::Cancelled);
    }

    #[test]
    fn a_disconnected_reply_completes_with_implementation_error() {
        let mut daemon = daemon();
        let (tx, rx) = std::sync::mpsc::channel();
        drop(tx);
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        daemon.control_waiters.push(ControlWaiter {
            rx,
            done: Some(Box::new(move |outcome| {
                done_tx.send(outcome).ok();
            })),
            cancel: CancelToken::default(),
        });
        daemon.pump_control();
        let failure = done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("waiter answered")
            .expect_err("disconnected is a failure");
        assert_eq!(failure.class, Class::ImplementationError);
    }

    #[test]
    fn a_full_waiter_queue_refuses_with_busy() {
        let mut daemon = daemon();
        let mut senders = Vec::new();
        for _ in 0..MAX_CONTROL_WAITERS {
            let (tx, rx) = std::sync::mpsc::channel();
            senders.push(tx);
            daemon.control_waiters.push(ControlWaiter {
                rx,
                done: None,
                cancel: CancelToken::default(),
            });
        }
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        daemon.dispatch_control(
            &crate::platform::clock::Clock::boot(),
            vec![crate::daemon::flow::ControlCall {
                method: "svc.list",
                params: json!({}),
                done: Box::new(move |outcome| {
                    done_tx.send(outcome).ok();
                }),
                cancel: CancelToken::default(),
            }],
        );
        let failure = done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("refused call answered")
            .expect_err("a full queue is a failure");
        assert_eq!(failure.class, Class::Busy);
        drop(senders);
    }

    /// A waiter whose synchronous reply is already queued is not still
    /// occupying the cap. The old dispatch loop counted it and could report
    /// `Busy` for a burst that had already been answered.
    #[test]
    fn answered_waiters_do_not_count_against_the_cap() {
        let mut daemon = daemon();
        let mut senders = Vec::new();
        for _ in 0..MAX_CONTROL_WAITERS {
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#.to_string())
                .expect("queued reply");
            senders.push(tx);
            daemon.control_waiters.push(ControlWaiter {
                rx,
                done: None,
                cancel: CancelToken::default(),
            });
        }
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        daemon.dispatch_control(
            &crate::platform::clock::Clock::boot(),
            vec![crate::daemon::flow::ControlCall {
                method: "svc.list",
                params: json!({}),
                done: Box::new(move |outcome| {
                    done_tx.send(outcome).ok();
                }),
                cancel: CancelToken::default(),
            }],
        );
        let outcome = done_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("call answered");
        assert!(outcome.is_ok(), "the answered waiters must free the cap");
        assert!(daemon.control_waiters.is_empty());
        drop(senders);
    }
}
