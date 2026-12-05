//! `svcd.*` management tools as flow targets (#636).

#![cfg(feature = "flow")]

use super::*;

#[test]
fn flow_validate_accepts_a_management_tool() {
    let (mut daemon, _dir) = builtin_daemon();

    let managed = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.validate",
        json!({"definition": definition("digest", "svcd.services")}),
    );
    assert_eq!(managed["result"]["ok"], true, "{managed}");
    assert_eq!(managed["result"]["issues"], json!([]), "{managed}");

    let unknown_managed = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.validate",
        json!({"definition": definition("digest", "svcd.not_a_tool")}),
    );
    assert_eq!(unknown_managed["result"]["ok"], false, "{unknown_managed}");
    assert_eq!(
        unknown_managed["result"]["issues"][0]["code"], "flow.target",
        "{unknown_managed}"
    );
}

/// Drive the engine and the daemon's control pump until one run settles.
///
/// This mirrors the real event loop, including the post-tick control dispatch;
/// the engine itself never calls a management tool inline.
fn tick_until_finished(
    daemon: &mut Daemon,
    run_id: &str,
) -> crate::orchestrate::model::run::RunRecord {
    let clock = clock();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        {
            let mut calls = crate::daemon::flow::HostCalls {
                host: &mut daemon.host,
                paths: &daemon.config.paths,
                blocking: &daemon.blocking,
                control: Vec::new(),
            };
            daemon.engine.tick(clock.now(), &clock, &mut calls);
            let control = calls.take_control();
            drop(calls);
            daemon.dispatch_control(&clock, control);
        }
        daemon.pump_control();
        // Async control commands (install / start) advance through the
        // pending table and the host blocking pool; a test loop that only
        // ticked the engine could never observe their reply.
        daemon.drain_completions(&clock);
        daemon.advance_lifecycles(&clock);
        let record = daemon.engine.get(run_id).expect("run record").clone();
        if record.state.is_finished() {
            return record;
        }
        assert!(
            Instant::now() < deadline,
            "management step did not finish: {record:?}"
        );
        // Wait on the same latch the daemon loop uses; a control reply from a
        // blocking worker wakes it instead of relying on a fixed sleep.
        daemon.host.wait_for_work(Duration::from_millis(10));
    }
}

fn run_management_step(
    target: &str,
    input: serde_json::Value,
) -> crate::orchestrate::model::run::RunRecord {
    let flow = flow_service(
        "digest",
        json!({
            "steps": [{"id": "call", "target": target, "input": input}]
        }),
    );
    let (mut daemon, _dir) = daemon_with_settings(registry(vec![flow]), Default::default());
    let created = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.trigger",
        json!({"flow": "digest"}),
    );
    assert!(created.get("error").is_none(), "{created}");
    let run_id = created["result"]["run_id"]
        .as_str()
        .expect("run id")
        .to_string();
    tick_until_finished(&mut daemon, &run_id)
}

#[test]
fn a_flow_step_can_call_a_management_read_tool() {
    let record = run_management_step("svcd.services", json!({}));
    assert_eq!(
        record.state,
        crate::orchestrate::model::run::RunState::Succeeded
    );
    let step = record
        .steps
        .iter()
        .find(|step| step.id == "call")
        .expect("step record");
    assert_eq!(
        step.state,
        crate::orchestrate::model::run::StepState::Succeeded
    );
    assert!(
        step.output_preview
            .as_deref()
            .is_some_and(|text| text.contains("services")),
        "the management reply did not become the step output: {step:?}"
    );
}

#[test]
fn a_flow_step_can_call_a_management_write_tool() {
    let record = run_management_step("svcd.logs_clear", json!({}));
    assert_eq!(
        record.state,
        crate::orchestrate::model::run::RunState::Succeeded
    );
    let step = record
        .steps
        .iter()
        .find(|step| step.id == "call")
        .expect("step record");
    assert_eq!(
        step.state,
        crate::orchestrate::model::run::StepState::Succeeded
    );
    assert!(
        step.output_preview
            .as_deref()
            .is_some_and(|text| text.contains("cleared")),
        "the write tool's own reply must reach the step: {step:?}"
    );
}

/// `svcd.install` goes through the pending table and the blocking pool, not a
/// synchronous control dispatch. A missing path must still answer the step.
#[test]
fn an_async_management_tool_reports_its_error() {
    let record = run_management_step("svcd.install", json!({"path": "definitely-missing.spk"}));
    assert_eq!(
        record.state,
        crate::orchestrate::model::run::RunState::Failed
    );
    let step = record
        .steps
        .iter()
        .find(|step| step.id == "call")
        .expect("step record");
    assert_eq!(
        step.state,
        crate::orchestrate::model::run::StepState::Failed
    );
    assert!(
        step.detail
            .as_deref()
            .is_some_and(|detail| !detail.is_empty()),
        "the async control error must reach the step detail: {step:?}"
    );
}

/// `plugin.verify` runs on the host blocking pool, not in the engine tick:
/// this covers the worker reply, the wake path and the error projection.
#[test]
fn a_blocking_management_tool_reports_its_error() {
    let record = run_management_step("svcd.verify", json!({"path": "definitely-missing.spk"}));
    assert_eq!(
        record.state,
        crate::orchestrate::model::run::RunState::Failed
    );
    let step = record
        .steps
        .iter()
        .find(|step| step.id == "call")
        .expect("step record");
    assert_eq!(
        step.state,
        crate::orchestrate::model::run::StepState::Failed
    );
    assert!(
        step.detail
            .as_deref()
            .is_some_and(|detail| !detail.is_empty()),
        "the control error must reach the step detail: {step:?}"
    );
}
