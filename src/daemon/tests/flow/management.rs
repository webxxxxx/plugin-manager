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

#[test]
fn a_flow_step_can_call_a_management_tool() {
    let flow = flow_service(
        "digest",
        json!({
            "steps": [{"id": "list", "target": "svcd.services", "input": {}}]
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

    let clock = clock();
    let deadline = Instant::now() + Duration::from_secs(10);
    let record = loop {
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
        let record = daemon.engine.get(&run_id).expect("run record").clone();
        if record.state.is_finished() {
            break record;
        }
        assert!(
            Instant::now() < deadline,
            "management step did not finish: {record:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    };

    assert_eq!(
        record.state,
        crate::orchestrate::model::run::RunState::Succeeded
    );
    let step = record
        .steps
        .iter()
        .find(|step| step.id == "list")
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
