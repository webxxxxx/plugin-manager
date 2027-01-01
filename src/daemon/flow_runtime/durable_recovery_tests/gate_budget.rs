//! gate 等待/回答不消耗重试预算的补充测试（拆出以守住测试文件行数预算）。

use super::*;

fn gate_group(deadline_ms: Option<u64>) -> RequestGroupSpec {
    RequestGroupSpec {
        id: "g-1".into(),
        kind: RequestKind::Gate,
        requests: vec![RequestSpec {
            id: "gate-1".into(),
            kind: RequestKind::Gate,
            title: "人工确认".into(),
            description: None,
            schema: json!({"type": "string"}),
            owner: None,
            role: None,
        }],
        deadline_ms,
    }
}

#[test]
fn gate_needs_input_and_answer_do_not_consume_the_retry_budget() {
    let mut harness = harness();
    let run = start_parked(
        &mut harness,
        "gate-budget",
        "worker-a",
        Some(json!({"retry": {"attempts": 2}})),
    );
    let unit = unit_id(&harness, &run);
    let session = register(&mut harness.runtime, "worker-a");
    let first = claim_one(&mut harness.runtime, "worker-a", &session, "claim-1", 1_001);
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &first,
        "needs_input",
        None,
        None,
        Some(gate_group(None)),
        1_002,
    );
    let answered = harness
        .runtime
        .request_command(
            &Principal::Operator,
            "requests.answer",
            &json!({
                "run": run,
                "group_id": "g-1",
                "submission_id": "sub-gate",
                "answers": {"gate-1": "approve"}
            }),
            1_010,
        )
        .expect("gate answer");
    assert_eq!(answered["accepted"], true);
    let second = claim_one(&mut harness.runtime, "worker-a", &session, "claim-2", 1_011);
    assert_eq!(second["input"], json!({"answers": {"gate-1": "approve"}}));
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 2, "gate 等待/回答不创建重试 Attempt");
    assert_eq!(
        work.latest_attempt(&unit).expect("answer attempt").cause,
        AttemptCause::Answer
    );
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &second,
        "failed",
        None,
        Some(json!({"class": "transient", "detail": "after gate"})),
        None,
        1_012,
    );
    let work = replay_work(&harness.runtime.journal, &run).expect("work");
    assert_eq!(work.attempts.len(), 3);
    assert_eq!(
        work.latest_attempt(&unit).expect("retry attempt").cause,
        AttemptCause::Retry
    );
    let third = claim_one(&mut harness.runtime, "worker-a", &session, "claim-3", 1_013);
    assert_eq!(
        third["input"],
        json!({"answers": {"gate-1": "approve"}}),
        "失败重试继承 gate 回答 Attempt 的输入"
    );
    finish_ok(
        &mut harness.runtime,
        "worker-a",
        &session,
        &third,
        "completed",
        Some(json!({"done": true})),
        None,
        None,
        1_014,
    );
    assert_eq!(harness.terminal(&run).status, RunStatus::Succeeded);
}
