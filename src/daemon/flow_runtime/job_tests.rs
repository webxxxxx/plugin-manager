//! flow 的 `svcd.job_*` 步骤：owner 是 run，节点 deadline 是调用方等待预算。

use std::time::{Duration, Instant};

use serde_json::json;

use super::tests::{svcd, task_doc, Harness};
use crate::flow::run::RunStatus;
use crate::kernel::contract::Reply;
use crate::kernel::job::JobOwner;

#[test]
fn a_job_management_step_is_owned_by_its_run() {
    let mut harness = Harness::new();
    let mut doc = task_doc("jobs", "job_list@0");
    doc["graph"]["nodes"][0]["policy"] = json!({"timeout_secs": 1});
    let run = harness.start(doc, svcd("job_list@0"));
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut calls = harness
            .runtime
            .pump(&mut harness.host, &harness.blocking, &harness.jobs);
        if let Some(call) = calls.pop() {
            assert_eq!(call.method, "svcd.job_list");
            assert_eq!(call.owner, Some(JobOwner::Flow(run.clone())));
            assert!(
                call.wait_budget_ms.is_some_and(|budget| budget <= 1_000),
                "the node deadline is the caller wait budget"
            );
            (call.done)(Ok(Reply::Value(json!({"jobs": []}))));
            break;
        }
        assert!(Instant::now() < deadline, "the job_list step never arrived");
        std::thread::sleep(Duration::from_millis(2));
    }
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Succeeded);
    // flow 派发的 job_* 调用也要在同一份审计里，带 flow/run 定位。
    let entries = crate::daemon::permissions::audit_entries(&harness.config.paths);
    assert!(entries.iter().any(|entry| {
        entry["tool"] == "svcd.job_list"
            && entry["allowed"] == json!(true)
            && entry["reason"] == "flow_allowed"
            && entry["flow"] == "jobs"
            && entry["run"] == run
    }), "flow job call must be audited: {entries:?}");
}
