//! 命令分发与 auth/status：从 `driver.rs` 拆出。

use super::*;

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
            control::Command::FlowCheckpoints { flow } => rpc::ok(
                id,
                crate::supervise::ops::flow_admin::checkpoints(&self.host, flow.as_deref()),
            ),
            #[cfg(feature = "flow")]
            control::Command::FlowCheckpointClean {
                flow,
                older_than_days,
                all,
            } => match crate::supervise::ops::flow_admin::clean_checkpoints(
                &self.host,
                clock,
                flow.as_deref(),
                older_than_days,
                all,
            ) {
                Ok(value) => rpc::ok(id, value),
                Err(error) => problem_response(id, -32023, error),
            },
            #[cfg(feature = "flow")]
            control::Command::FlowRun { run } => match self.engine.get(&run) {
                Some(record) => {
                    // The console may offer a per-step retry only when the run
                    // kept a per-step checkpoint; expose the marker without
                    // changing the persisted RunRecord schema.
                    let checkpoint =
                        self.engine
                            .load_checkpoint(&record.flow, &record.id)
                            .map(|checkpoint| {
                                json!({
                                    "mode": checkpoint.meta.mode,
                                    "steps": checkpoint.steps.keys().cloned().collect::<Vec<_>>(),
                                })
                            });
                    let mut value = json!(record);
                    value["checkpoint"] = checkpoint.unwrap_or(Value::Null);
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
