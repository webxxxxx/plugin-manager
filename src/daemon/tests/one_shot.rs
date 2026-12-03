//! One-shot start tests (#159): a clean exit either settles the start or, with
//! `remain_after_exit`, leaves the service running. Split out of
//! `daemon/tests.rs` to keep that file inside its recorded size baseline.

use super::*;

#[test]
fn a_fire_and_forget_one_shot_still_settles_a_start() {
    // Regression for #159: an exec one-shot owes no channel, so a clean
    // exit right after spawn is a finished start.
    let (_sender, receiver) = mpsc::channel();
    let mut service = service("once", &[]);
    service.exec = Some(exit_zero_exec());
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.start",
        json!({"id": "once"}),
    );
    assert!(response.get("error").is_none(), "{response}");

    wait_for_stopped(&mut daemon, "once");
    let status = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.status",
        json!({"id": "once"}),
    );
    assert_eq!(status["result"]["summary"]["state"], "stopped", "{status}");
}

#[test]
fn a_remain_after_exit_one_shot_keeps_running_after_start() {
    // The other axis: "the effect is still there". The process exits, the
    // service stays running with no pid, and the start still succeeds.
    let (_sender, receiver) = mpsc::channel();
    let mut service = service("keep", &[]);
    service.exec = Some(exit_zero_exec());
    service.remain_after_exit = true;
    let mut daemon = Daemon::new(registry(vec![service]), receiver, None);

    let response = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.start",
        json!({"id": "keep"}),
    );
    assert!(response.get("error").is_none(), "{response}");

    wait_until_remaining(&mut daemon, "keep");
    let status = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "svc.status",
        json!({"id": "keep"}),
    );
    assert_eq!(status["result"]["summary"]["state"], "running", "{status}");
    assert!(status["result"]["summary"]["pid"].is_null(), "{status}");
}
