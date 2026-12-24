#![cfg(test)]
//! 调用队列：容量、busy、超时、取消、崩溃与协议违规。

use super::super::calls::{call_error_failure, CallError};
use super::*;
use crate::kernel::contract::EventKind;

#[test]
fn the_slot_handle_reports_degraded_health() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    slot.machine.mark_degraded("last call failed");
    slot.pump(0);
    assert_eq!(slot.handle().probe(), Settled::Degraded("degraded".into()));
}

#[test]
fn notifications_are_forwarded_to_the_face_sink() {
    let (tx, rx) = mpsc::channel();
    let mut slot = Slot::new(
        "slot-ui-test".into(),
        exec(),
        None,
        Restart::OnFailure,
        test_paths(),
        test_limits(),
    );
    slot.set_notifier(Arc::new(move |method: &str, params: &Value| {
        let _ = tx.send((method.to_string(), params.clone()));
    }));
    slot.handle_notification(
        "notifications/message",
        Some(&json!({"level": "info", "data": "hello"})),
    );
    let (method, params) = rx
        .recv_timeout(std::time::Duration::from_secs(1))
        .expect("notification");
    assert_eq!(method, "notifications/message");
    assert_eq!(params["data"], "hello");
}

#[test]
fn a_progress_notification_reaches_the_event_sink() {
    let mut slot = slot();
    let (tx, rx) = mpsc::channel();
    let events: EventSink = Box::new(move |event| {
        let _ = tx.send(event);
    });
    slot.pending.insert(
        9,
        PendingCall {
            capability: "echo".into(),
            started_at_ms: 0,
            deadline: u64::MAX,
            progress_token: Some("t1".into()),
            trace: None,
            cancel: crate::kernel::contract::CancelToken::default(),
            client: None,
            events: Some(events),
            sink: Box::new(|_| {}),
        },
    );
    let params = json!({"progressToken": "t1", "progress": 1, "total": 3});
    slot.handle_notification("notifications/progress", Some(&params));

    let event = rx.try_recv().expect("event");
    assert_eq!(event.kind, EventKind::Progress);
    assert_eq!(event.data, params);
}

#[test]
fn in_flight_calls_are_capped_at_sixty_four() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    for id in 0..MAX_IN_FLIGHT as u64 {
        let _ = queue(&mut slot, id + 1, u64::MAX);
    }
    let (tx, _rx) = mpsc::channel();

    let result = slot.request_capability(
        "echo",
        json!({}),
        Some(json!(500)),
        0,
        None,
        crate::wire::control::channel::Reply::plain(tx),
    );

    assert!(matches!(
        result,
        Err(CallError::Failed(failure)) if failure.class == Class::Busy
    ));
}

#[test]
fn a_full_call_queue_reports_busy() {
    let slot = slot();
    let handle = slot.handle();
    for _ in 0..CALL_QUEUE {
        handle
            .submit(
                Invocation::new("echo", json!({}), Duration::from_secs(1)),
                None,
                None,
                Box::new(|_: Result<Reply, Failure>| {}),
            )
            .unwrap_or_else(|_| panic!("the queue must accept a call"));
    }
    let (failure, _done) = match handle.submit(
        Invocation::new("echo", json!({}), Duration::from_secs(1)),
        None,
        None,
        Box::new(|_: Result<Reply, Failure>| {}),
    ) {
        Ok(()) => panic!("a full queue must report backpressure"),
        Err(pair) => pair,
    };
    assert_eq!(failure.class, Class::Busy);
}

#[test]
fn a_timed_out_completion_sink_is_called() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let (tx, rx) = mpsc::channel();
    slot.pending.insert(
        7,
        PendingCall {
            capability: "echo".into(),
            started_at_ms: 0,
            deadline: 10,
            progress_token: None,
            trace: Some("7".into()),
            cancel: crate::kernel::contract::CancelToken::default(),
            client: None,
            events: None,
            sink: Box::new(move |outcome| {
                let _ = tx.send(outcome);
            }),
        },
    );

    slot.expire_pending(10);

    match rx.try_recv().expect("completion") {
        Err(failure) => assert_eq!(failure.class, Class::Timeout),
        Ok(reply) => panic!("a timed out call must fail, got {reply:?}"),
    }
}

#[test]
fn a_cancelled_pending_call_answers_cancelled_and_drops_a_late_reply() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let cancel = crate::kernel::contract::CancelToken::default();
    let (tx, rx) = mpsc::channel();
    slot.pending.insert(
        11,
        PendingCall {
            capability: "echo".into(),
            started_at_ms: 0,
            deadline: u64::MAX,
            progress_token: None,
            trace: None,
            cancel: cancel.clone(),
            client: None,
            events: None,
            sink: Box::new(move |outcome| {
                let _ = tx.send(outcome);
            }),
        },
    );
    cancel.cancel();
    slot.expire_pending(0);
    let failure = rx
        .try_recv()
        .expect("the cancelled call answers")
        .expect_err("a cancelled call must not succeed");
    assert_eq!(failure.class, Class::Cancelled);
    assert!(slot.pending.is_empty());
    // 迟到响应不属于任何在途调用：丢弃，不再调用一次 sink。
    slot.complete_pending(
        11,
        serde_json::json!({"result": {"content": [{"type": "text", "text": "late"}]}})
            .as_object()
            .expect("message"),
        0,
    );
    assert!(rx.try_recv().is_err(), "a late reply must be dropped");
}

#[test]
fn dropping_a_slot_fails_a_queued_call() {
    let slot = slot();
    let handle = slot.handle();
    let (tx, rx) = mpsc::channel();
    handle
        .submit(
            Invocation::new("echo", json!({}), Duration::from_secs(1)),
            None,
            None,
            Box::new(move |outcome| {
                let _ = tx.send(outcome);
            }),
        )
        .unwrap_or_else(|_| panic!("the queue must accept a call"));

    drop(slot);

    match rx.try_recv().expect("completion") {
        Err(failure) => assert_eq!(failure.class, Class::NotRunning),
        Ok(reply) => panic!("a dropped slot must not report success: {reply:?}"),
    }
}

#[test]
fn a_timed_out_call_sends_a_cancellation_then_a_tool_error() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let rx = queue(&mut slot, 7, 10);

    slot.expire_pending(10);

    let line = rx.try_recv().expect("timeout response");
    let response: rpc::Response = serde_json::from_str(&line).expect("json");
    assert_eq!(response.id, Some(json!(107)));
    assert!(response.error.is_none());
    let result = response.result.expect("tool result");
    assert_eq!(result["isError"], true);
    assert!(result["content"][0]["text"]
        .as_str()
        .expect("text")
        .contains("timed out"));
    assert!(slot.pending.is_empty());
}

/// 执行预算到期（槽自己的 deadline）计 `err.timeout`；显式取消令牌计
/// `err.cancelled`。二者不能混成一个终态（ADR-0024）。
#[test]
fn an_expired_deadline_counts_timeout_and_an_explicit_cancel_counts_cancelled() {
    let mut timeout_slot = slot();
    timeout_slot.machine.state = State::Running;
    let _ = queue(&mut timeout_slot, 1, 10);
    timeout_slot.expire_pending(10);
    let line = timeout_slot.stats_line(10);
    assert!(line.contains("err.timeout=1"), "{line}");
    assert!(!line.contains("err.cancelled"), "{line}");

    let mut cancel_slot = slot();
    cancel_slot.machine.state = State::Running;
    cancel_slot.note_dispatched("echo", 0);
    let cancel = crate::kernel::contract::CancelToken::default();
    cancel_slot.pending.insert(
        2,
        PendingCall {
            capability: "echo".into(),
            started_at_ms: 0,
            deadline: u64::MAX,
            progress_token: None,
            trace: None,
            cancel: cancel.clone(),
            client: None,
            events: None,
            sink: Box::new(|_| {}),
        },
    );
    cancel.cancel();
    cancel_slot.expire_pending(0);
    let line = cancel_slot.stats_line(0);
    assert!(line.contains("err.cancelled=1"), "{line}");
    assert!(!line.contains("err.timeout"), "{line}");
}

/// 成功、超时、失败三条完成路径各记一次；在飞数在完成前后各读一次。
///
/// 平台中立：pending 表直接入队，不依赖真实子进程。
#[test]
fn calls_are_counted_on_the_success_timeout_and_failure_paths() {
    let mut slot = slot();
    slot.machine.state = State::Running;

    // 成功：1000 发出，1250 完成。
    let _ = queue_at(&mut slot, 1, u64::MAX, 1_000);
    let pending = slot.pending.remove(1).expect("successful call");
    assert!(slot.stats_line(1_100).contains("in_flight=0"));
    slot.finish_pending(pending, Ok(json!({"ok": true})), 1_250);

    // 超时：2000 发出，2100 到期；完成前后各读一次在飞数。
    let _ = queue_at(&mut slot, 2, 2_100, 2_000);
    assert!(slot.stats_line(2_100).contains("in_flight=1"));
    slot.expire_pending(2_100);
    assert!(slot.stats_line(2_100).contains("in_flight=0"));

    // 失败：3000 发出，3100 以实现错误结束。
    let _ = queue_at(&mut slot, 3, u64::MAX, 3_000);
    let pending = slot.pending.remove(3).expect("failing call");
    slot.finish_pending(
        pending,
        Err(Failure::new(
            Class::ImplementationError,
            Retry::Never,
            "boom",
        )),
        3_100,
    );

    let line = slot.stats_line(3_100);
    assert!(line.contains("calls=3"), "{line}");
    assert!(line.contains("errors=2"), "{line}");
    assert!(line.contains("in_flight=0"), "{line}");
    assert!(line.contains("sum_ms=450"), "{line}");
    assert!(line.contains("max_ms=250"), "{line}");
    assert!(line.contains("age_s=2"), "{line}");
    assert!(line.contains("last_s_ago=0"), "{line}");
    assert!(line.contains("err.timeout=1"), "{line}");
    assert!(line.contains("err.implementation_error=1"), "{line}");
    assert!(line.contains("cap.echo=3"), "{line}");
}

/// 一次在发线前被拒绝的调用，返回它在回复里会投影成的失败类别。
fn refused_class(slot: &mut Slot, capability: &str, arguments: Value, now: u64) -> Class {
    let (tx, _rx) = mpsc::channel();
    let error = slot
        .request_capability(
            capability,
            arguments,
            None,
            now,
            None,
            crate::wire::control::channel::Reply::plain(tx),
        )
        .expect_err("call must be refused before dispatch");
    call_error_failure(error).class
}

/// #886 / #180：派发前就失败的调用也要进统计。用真实槽路径逐一覆盖早退点
/// （未知能力、服务未运行、帧过大、写失败、在途满），类别按内核 `Class` 记；
/// 这些调用都没有发出，耗时必须是 0。
#[test]
fn refused_calls_are_counted_by_their_real_class() {
    let mut slot = slot();
    slot.contract = Some(crate::kernel::conformance::sample_contract(
        crate::kernel::contract::Limits {
            max_inline: 8,
            ..crate::kernel::contract::Limits::default()
        },
    ));
    slot.machine.state = State::Running;

    assert_eq!(
        refused_class(&mut slot, "nope", json!({}), 1_000),
        Class::ImplementationError
    );

    slot.machine.state = State::Stopped;
    assert_eq!(
        refused_class(&mut slot, "status", json!({}), 2_000),
        Class::NotRunning
    );

    slot.machine.state = State::Running;
    assert_eq!(
        refused_class(&mut slot, "status", json!({"payload": "0123456789"}), 3_000),
        Class::FrameTooLarge
    );

    // 写失败：槽在跑，但 stdin 已经关掉（服务正在死）。
    slot.contract = None;
    slot.stdin = None;
    assert_eq!(
        refused_class(&mut slot, "echo", json!({}), 4_000),
        Class::WriteFailed
    );

    // 在途满：busy 也发生在发线前，不能只记一次完成。
    for id in 0..MAX_IN_FLIGHT as u64 {
        slot.pending.insert(
            id,
            PendingCall {
                capability: "echo".into(),
                started_at_ms: 0,
                deadline: u64::MAX,
                progress_token: None,
                trace: None,
                cancel: crate::kernel::contract::CancelToken::default(),
                client: None,
                events: None,
                sink: Box::new(|_| {}),
            },
        );
    }
    assert_eq!(
        refused_class(&mut slot, "echo", json!({}), 5_000),
        Class::Busy
    );

    let line = slot.stats_line(5_000);
    assert!(line.contains("calls=5"), "{line}");
    assert!(line.contains("errors=5"), "{line}");
    assert!(line.contains("sum_ms=0"), "{line}");
    assert!(line.contains("max_ms=0"), "{line}");
    for bucket in [
        "err.busy=1",
        "err.frame_too_large=1",
        "err.implementation_error=1",
        "err.not_running=1",
        "err.write_failed=1",
    ] {
        assert!(line.contains(bucket), "{line}");
    }
    assert!(line.contains("cap.echo=2"), "{line}");
    assert!(line.contains("cap.nope=1"), "{line}");
    assert!(line.contains("cap.status=2"), "{line}");
}

#[test]
fn a_strict_plugin_rejects_non_protocol_stdout() {
    let mut slot = slot();
    slot.set_protocol_only(true);
    slot.machine.state = State::Running;
    let rx = queue(&mut slot, 5, u64::MAX);

    slot.handle_frame("hello from stdout", 0);

    let line = rx.try_recv().expect("failure response");
    let response: rpc::Response = serde_json::from_str(&line).expect("json");
    let result = response.result.expect("tool result");
    assert_eq!(result["isError"], true);
    assert!(slot.pending.is_empty());
}

#[test]
fn a_protocol_violation_fails_pending_calls() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let rx = queue(&mut slot, 5, u64::MAX);

    slot.protocol_violation("frame exceeds 1 MiB", 0);

    let line = rx.try_recv().expect("failure response");
    let response: rpc::Response = serde_json::from_str(&line).expect("json");
    let result = response.result.expect("tool result");
    assert_eq!(result["isError"], true);
    assert!(slot.pending.is_empty());
}

#[test]
fn a_crashed_service_marks_pending_calls_as_tool_errors() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let rx = queue(&mut slot, 3, u64::MAX);

    slot.fail_pending("service exited", Some(0));

    let line = rx.try_recv().expect("failure response");
    let response: rpc::Response = serde_json::from_str(&line).expect("json");
    let result = response.result.expect("tool result");
    assert_eq!(result["isError"], true);
    assert_eq!(result["content"][0]["text"], "service exited");
}

#[cfg(unix)]
#[test]
fn a_plugin_serves_ping_and_tool_calls_then_loses_its_pending_call_on_crash() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let root = crate::platform::test_support::temp_dir().join(format!(
        "svcd-ipc-unit-{}-{}",
        std::process::id(),
        nanos
    ));
    let paths = Arc::new(Paths::under(&root));
    fs::create_dir_all(&paths.logs_dir).expect("logs");

    let script = root.join("agent.sh");
    fs::write(
        &script,
        r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
*svcd.ping*) printf '{"jsonrpc":"2.0","id":1,"result":{"ok":true}}
' ;;
*'"name":"echo"'*) printf '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"pong"}],"isError":false}}
' ;;
*'"name":"fail"'*) printf '{"jsonrpc":"2.0","id":3,"error":{"code":-32000,"message":"boom"}}
' ;;
*'"name":"hang"'*) ;;
*'"name":"crash"'*) exit 0 ;;
  esac
done
"#,
    )
    .expect("script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod");

    let exec = Exec {
        modes: Default::default(),
        path: "/bin/sh".into(),
        args: vec![script.to_string_lossy().to_string()],
        env: BTreeMap::new(),
        ready: Ready::Notify,
        interpreter: None,
    };
    let mut slot = Slot::new(
        "demo".into(),
        exec,
        None,
        Restart::OnFailure,
        paths,
        test_limits(),
    );
    slot.set_protocol_only(true);
    let started = Instant::now();
    slot.apply(Event::Start, 0);
    while slot.machine.state != State::Running {
        slot.pump(started.elapsed().as_millis() as u64);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "plugin did not become ready: {:?}",
            slot.machine.state
        );
        std::thread::sleep(Duration::from_millis(10));
    }

    let (tx, rx) = mpsc::channel();
    slot.request_capability(
        "echo",
        json!({}),
        Some(json!(100)),
        elapsed(&started),
        None,
        crate::wire::control::channel::Reply::plain(tx),
    )
    .expect("echo call");
    let response = wait_response(&mut slot, &rx, &started);
    assert_eq!(
        response.result.expect("echo result")["content"][0]["text"],
        "pong"
    );

    let (tx, rx) = mpsc::channel();
    slot.request_capability(
        "fail",
        json!({}),
        Some(json!(101)),
        elapsed(&started),
        None,
        crate::wire::control::channel::Reply::plain(tx),
    )
    .expect("fail call");
    let result = wait_response(&mut slot, &rx, &started)
        .result
        .expect("failure result");
    assert_eq!(result["isError"], true);
    assert_eq!(result["content"][0]["text"], "boom");

    let (tx, rx) = mpsc::channel();
    slot.request_capability(
        "hang",
        json!({}),
        Some(json!(102)),
        elapsed(&started),
        None,
        crate::wire::control::channel::Reply::plain(tx),
    )
    .expect("hang call");
    let (crash_tx, _crash_rx) = mpsc::channel();
    let _ = slot.request_capability(
        "crash",
        json!({}),
        Some(json!(103)),
        elapsed(&started),
        None,
        crate::wire::control::channel::Reply::plain(crash_tx),
    );

    let result = wait_response(&mut slot, &rx, &started)
        .result
        .expect("crash result");
    assert_eq!(result["isError"], true);
    assert!(slot.pending.is_empty());

    while slot.machine.state == State::Running && started.elapsed() < Duration::from_secs(5) {
        slot.pump(elapsed(&started));
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_ne!(slot.machine.state, State::Running);

    // 四条真实调用各记一次：echo 成功、fail 是实现错误、hang 与 crash 在进程退出
    // 时被判 not_running。内置 ping 不计入（它不是 tools/call）。
    let line = slot.stats_line(0);
    assert!(line.contains("calls=4"), "{line}");
    assert!(line.contains("errors=3"), "{line}");
    assert!(line.contains("err.implementation_error=1"), "{line}");
    assert!(line.contains("err.not_running=2"), "{line}");
    for capability in ["echo", "fail", "hang", "crash"] {
        assert!(line.contains(&format!("cap.{}=1", capability)), "{line}");
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_cancelled_call_never_reaches_the_slot() {
    let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = seen.clone();
    let mut wire = SlotWire::new(
        SlotHandle::scripted(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(json!({"ok": true}))
        }),
        None,
    );

    let invocation = Invocation::new("echo", json!({}), std::time::Duration::from_secs(1));
    invocation.cancel.cancel();
    let (tx, rx) = mpsc::channel();
    wire.call(
        invocation,
        None,
        Box::new(move |outcome| {
            let _ = tx.send(outcome);
        }),
    )
    .expect("dispatch");
    match rx
        .recv_timeout(Duration::from_secs(1))
        .expect("cancelled result")
    {
        Err(failure) => assert_eq!(failure.class, Class::Cancelled),
        Ok(reply) => panic!("a cancelled call must not return Ok: {reply:?}"),
    }
    assert_eq!(
        seen.load(Ordering::SeqCst),
        0,
        "the slot must not see a call that was already cancelled"
    );
}

#[test]
fn a_call_returns_before_the_slot_answers() {
    let (release_tx, release_rx) = mpsc::channel();
    let mut wire = SlotWire::new(
        SlotHandle::scripted(move |_| {
            let _ = release_rx.recv();
            Ok(json!({"ok": true}))
        }),
        None,
    );

    let (tx, rx) = mpsc::channel();
    let started = Instant::now();
    wire.call(
        Invocation::new("echo", json!({}), Duration::from_secs(1)),
        None,
        Box::new(move |outcome| {
            let _ = tx.send(outcome);
        }),
    )
    .expect("dispatch");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "submit must return without waiting for the slot"
    );
    assert!(
        rx.try_recv().is_err(),
        "the result must not be ready before the slot answers"
    );
    release_tx.send(()).expect("release the scripted slot");
    let outcome = rx.recv_timeout(Duration::from_secs(1)).expect("done");
    assert!(matches!(outcome, Ok(Reply::Value(value)) if value["ok"] == true));
}
