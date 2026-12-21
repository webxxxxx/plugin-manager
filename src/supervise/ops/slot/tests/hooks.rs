#![cfg(test)]
//! 能力 hook 调用（`#342`）：stdout 即结果、超时、取消与并发上限。

use super::*;

/// A hook script under this slot's temp dir, with the body for each host: `unix`
/// is sh, `windows` is cmd. Both platforms really run it — a hook is one code
/// path with two launchers, and testing only one host tests half of it.
fn hook_script(slot: &Slot, unix: &str, windows: &str) -> Hook {
    let _ = (unix, windows);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::fs::create_dir_all(&slot.paths.temp_dir).expect("temp dir");
    #[cfg(unix)]
    {
        let path = slot.paths.temp_dir.join(format!("hook-{}.sh", nanos));
        std::fs::write(&path, format!("#!/bin/sh\n{unix}\n")).expect("hook script");
        Hook {
            path: path.to_string_lossy().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout_ms: 5_000,
            interpreter: Some(Interpreter {
                path: "/bin/sh".into(),
                args: Vec::new(),
            }),
        }
    }
    #[cfg(not(unix))]
    {
        let path = slot.paths.temp_dir.join(format!("hook-{}.cmd", nanos));
        std::fs::write(
            &path,
            format!("@echo off\r\n{}\r\n", windows.replace('\n', "\r\n")),
        )
        .expect("hook script");
        // No interpreter: `command_for_parts` wraps a `.cmd` in COMSPEC itself,
        // which is the path a real plugin takes on Windows.
        Hook {
            path: path.to_string_lossy().to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            timeout_ms: 5_000,
            interpreter: None,
        }
    }
}

/// A hook that reads its arguments to EOF, records that it started, then blocks
/// until `flag` appears. Reading stdin first is what makes the busy test's
/// release safe: the parent's write has finished before the hook can be let go,
/// so an early exit cannot race the write (#349).
fn blocking_hook(slot: &Slot, flag: &std::path::Path, started: &std::path::Path) -> Hook {
    hook_script(
        slot,
        &format!(
            "cat >/dev/null; printf x >> '{}'; while [ ! -f '{}' ]; do sleep 0.02; done",
            started.display(),
            flag.display()
        ),
        &format!(
            "more >NUL\necho x>>\"{}\"\n:wait\nif exist \"{}\" goto done\ngoto wait\n:done",
            started.display(),
            flag.display()
        ),
    )
}

/// A hook that never exits on its own: only the host can end it.
fn endless_hook(slot: &Slot) -> Hook {
    hook_script(slot, "while :; do sleep 0.05; done", ":spin\ngoto spin")
}

/// A `HookCall` for the tests that drive `run` directly, so they can assert the
/// failure class instead of the text a sink happens to carry.
fn call_for(
    slot: &Slot,
    hook: Hook,
    cancel: crate::kernel::contract::CancelToken,
    max_result: usize,
) -> call_hook::HookCall {
    call_hook::HookCall {
        id: slot.id.clone(),
        hook,
        trace: Some("7".into()),
        capability: "echo".into(),
        arguments: serde_json::json!({}),
        timeout: Duration::from_secs(5),
        deadline: Instant::now() + Duration::from_secs(5),
        cancel,
        paths: slot.paths.clone(),
        plugin_dir: None,
        self_bind: None,
        token: None,
        limits: slot.limits.clone(),
        max_result,
    }
}

/// A capability with a hook answers the call with the hook's stdout, and the
/// arguments arrive on its stdin (#342).
#[test]
fn a_capability_hook_answers_the_call_with_its_stdout() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let hook = hook_script(&slot, "cat", "set /p line=\necho %line%");
    slot.set_capability_hooks(BTreeMap::from([("echo".to_string(), hook)]));

    let (tx, rx) = mpsc::channel();
    slot.request_capability(
        "echo",
        json!({"mode": "tproxy"}),
        Some(json!(100)),
        0,
        None,
        crate::wire::control::channel::Reply::plain(tx),
    )
    .expect("hook call is accepted");

    let started = Instant::now();
    let response = wait_response(&mut slot, &rx, &started);
    let result = response.result.expect("hook result");
    let text = result["content"][0]["text"].as_str().expect("text result");
    let echoed: serde_json::Value =
        serde_json::from_str(text).expect("the hook echoes its arguments");
    assert_eq!(echoed["mode"], "tproxy");
    assert_eq!(result["isError"], false);
    // No channel frame was ever allocated: the hook path owns no pending call.
    assert!(slot.pending.is_empty());
    assert_eq!(slot.hook_calls.load(Ordering::SeqCst), 0);
}

/// A hook whose stdout is not JSON still answers: the text is the result, the
/// host does not validate it (#342).
#[test]
fn a_hook_answers_with_whatever_text_it_printed() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let hook = hook_script(&slot, "printf 'off: 12'", "echo off: 12");
    slot.set_capability_hooks(BTreeMap::from([("mode".to_string(), hook)]));

    let (tx, rx) = mpsc::channel();
    slot.request_capability(
        "mode",
        json!({}),
        Some(json!(104)),
        0,
        None,
        crate::wire::control::channel::Reply::plain(tx),
    )
    .expect("hook call is accepted");

    let started = Instant::now();
    let response = wait_response(&mut slot, &rx, &started);
    let result = response.result.expect("hook result");
    assert_eq!(result["content"][0]["text"], "off: 12");
    assert_eq!(result["isError"], false);
}

#[test]
fn a_hook_that_exits_non_zero_fails_the_call() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let hook = hook_script(&slot, "echo boom >&2; exit 3", "echo boom 1>&2\nexit /b 3");
    slot.set_capability_hooks(BTreeMap::from([("mode".to_string(), hook)]));

    let (tx, rx) = mpsc::channel();
    slot.request_capability(
        "mode",
        json!({}),
        Some(json!(101)),
        0,
        None,
        crate::wire::control::channel::Reply::plain(tx),
    )
    .expect("hook call is accepted");

    let started = Instant::now();
    let response = wait_response(&mut slot, &rx, &started);
    let result = response.result.expect("a failed call still answers");
    assert_eq!(result["isError"], true);
    let text = result["content"][0]["text"].as_str().unwrap_or_default();
    assert!(text.contains("exited"), "{result}");
    assert!(
        text.contains("boom"),
        "失败消息要带上 hook 的 stderr —— 插件只能用它说原因，只回一句 exit code 1 等于没说: {result}"
    );
    assert_eq!(slot.hook_calls.load(Ordering::SeqCst), 0);
}

/// A hook that prints the `$blobPath` object answers with a materialized blob,
/// the same shape the channel path produces. A dual-mode plugin can therefore
/// fall back to its hook and still hand the page a `$blob`.
#[test]
fn a_hook_blob_result_is_materialized() {
    let slot = slot();
    let incoming = slot.paths.temp_dir.join("incoming");
    std::fs::create_dir_all(&incoming).expect("incoming");
    let source = incoming.join("report.txt");
    std::fs::write(&source, b"blob body").expect("source");
    let output = serde_json::json!({
        "$blobPath": source.to_string_lossy(),
        "name": "report.txt",
        "mimeType": "text/plain",
    })
    .to_string();
    let result = call_hook::hook_result(&slot.paths, &output).expect("materialized");
    assert_eq!(result["isError"], false);
    assert!(result["structuredContent"]["$blob"]
        .as_str()
        .expect("blob id")
        .starts_with("sha256:"));
    assert_eq!(result["content"][1]["type"], "resource_link");
    assert!(!source.exists());
}

/// A failure carries a class, not just text: the face projects the class, so a
/// non-zero exit must not be spelled as a timeout (#342).
#[test]
fn a_non_zero_exit_is_an_implementation_error_not_a_timeout() {
    let slot = slot();
    let hook = hook_script(&slot, "echo boom >&2; exit 3", "echo boom 1>&2\nexit /b 3");
    let call = call_for(
        &slot,
        hook,
        crate::kernel::contract::CancelToken::default(),
        crate::wire::message::ipc::CALL_FRAME_MAX,
    );
    let failure = call_hook::run(&call).expect_err("a non-zero exit is a failed call");
    assert_eq!(failure.class, Class::ImplementationError);
    assert!(failure.detail.contains("exited"), "{}", failure.detail);
}

/// A hook may legitimately never read stdin. The write then races the hook's
/// exit; EPIPE is that race's result, not a failed delivery, and the call still
/// answers with the hook's own stdout (#349). The arguments are larger than a
/// pipe buffer, so the write cannot finish before the hook is gone: the race is
/// deterministic instead of load-dependent.
#[test]
fn a_hook_that_never_reads_stdin_still_answers_with_its_stdout() {
    let slot = slot();
    let hook = hook_script(&slot, "printf done", "echo done");
    let call = call_for_arguments(
        &slot,
        hook,
        crate::kernel::contract::CancelToken::default(),
        crate::wire::message::ipc::CALL_FRAME_MAX,
        json!({"payload": "x".repeat(1 << 20)}),
    );
    let result = call_hook::run(&call).expect("a hook that ignores stdin still answers");
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"][0]["text"], "done");
}

/// The same race with a non-zero exit: the call still fails, but it reports the
/// hook's own exit status instead of a broken pipe (#349).
#[test]
fn a_non_zero_hook_that_never_reads_stdin_reports_its_exit() {
    let slot = slot();
    let hook = hook_script(&slot, "echo boom >&2; exit 3", "echo boom 1>&2\nexit /b 3");
    let call = call_for_arguments(
        &slot,
        hook,
        crate::kernel::contract::CancelToken::default(),
        crate::wire::message::ipc::CALL_FRAME_MAX,
        json!({"payload": "x".repeat(1 << 20)}),
    );
    let failure = call_hook::run(&call).expect_err("a non-zero exit is a failed call");
    assert_eq!(failure.class, Class::ImplementationError);
    assert!(failure.detail.contains("exited"), "{}", failure.detail);
    assert!(
        !failure.detail.contains("cannot send"),
        "{}",
        failure.detail
    );
}

/// EPIPE does not prove the hook is gone: it may have closed stdin and kept
/// running. The call must still go through the bounded wait, never an unbounded
/// one (#349).
#[test]
fn an_epipe_from_a_hook_that_kept_running_still_times_out() {
    let slot = slot();
    let hook = test_binary_hook("hook_fixture_closes_stdin_then_sleeps");
    let mut call = call_for_arguments(
        &slot,
        hook,
        crate::kernel::contract::CancelToken::default(),
        crate::wire::message::ipc::CALL_FRAME_MAX,
        json!({"payload": "x".repeat(1 << 20)}),
    );
    call.timeout = Duration::from_millis(300);
    let started = Instant::now();
    let failure = call_hook::run(&call).expect_err("the hook never leaves on its own");
    assert_eq!(failure.class, Class::Timeout);
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the wait must be bounded"
    );
}

/// Run one of this test binary's fixtures as the hook process: the fixture
/// closes stdin and then sleeps, so the write loses its reader while the child
/// is still alive.
fn test_binary_hook(test: &str) -> Hook {
    Hook {
        path: std::env::current_exe()
            .expect("test executable")
            .to_string_lossy()
            .into_owned(),
        args: vec![test.into()],
        env: BTreeMap::from([("SVCD_HOOK_FIXTURE".to_string(), "1".to_string())]),
        timeout_ms: 5_000,
        interpreter: None,
    }
}

fn call_for_arguments(
    slot: &Slot,
    hook: Hook,
    cancel: crate::kernel::contract::CancelToken,
    max_result: usize,
    arguments: serde_json::Value,
) -> call_hook::HookCall {
    let mut call = call_for(slot, hook, cancel, max_result);
    call.arguments = arguments;
    call
}

fn wait_for_started(path: &std::path::Path, want: u64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let started = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        if started >= want {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the released hooks must have started first"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_hook_that_overruns_its_timeout_fails_the_call() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let mut hook = endless_hook(&slot);
    hook.timeout_ms = 200;
    slot.set_capability_hooks(BTreeMap::from([("slow".to_string(), hook)]));

    let (tx, rx) = mpsc::channel();
    slot.request_capability(
        "slow",
        json!({}),
        Some(json!(102)),
        0,
        None,
        crate::wire::control::channel::Reply::plain(tx),
    )
    .expect("hook call is accepted");

    let started = Instant::now();
    let response = wait_response(&mut slot, &rx, &started);
    let result = response.result.expect("a timed-out call still answers");
    assert_eq!(result["isError"], true);
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .contains("timed out"),
        "{result}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
}

/// A caller that goes away stops the hook instead of waiting for it: the whole
/// point of the cancel token on this path.
#[test]
fn a_cancelled_call_does_not_wait_for_the_hook() {
    let slot = slot();
    let hook = endless_hook(&slot);
    let token = crate::kernel::contract::CancelToken::default();
    token.cancel();
    let call = call_for(
        &slot,
        hook,
        token,
        crate::wire::message::ipc::CALL_FRAME_MAX,
    );

    let started = Instant::now();
    let failure = call_hook::run(&call).expect_err("a cancelled call has no result");
    assert_eq!(failure.class, Class::Cancelled);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "the hook was waited for after the caller left"
    );
}

/// A result over the contract's inline limit is refused, not truncated into a
/// shorter answer that reads like a real one.
#[test]
fn a_result_over_the_inline_limit_is_refused() {
    let slot = slot();
    let hook = hook_script(
        &slot,
        "head -c 400 /dev/zero | tr '\\0' x",
        "for /l %%i in (1,1,10) do @echo 0123456789012345678901234567890123456789",
    );
    let call = call_for(
        &slot,
        hook,
        crate::kernel::contract::CancelToken::default(),
        64,
    );
    let failure = call_hook::run(&call).expect_err("an oversized result is a failed call");
    assert_eq!(failure.class, Class::FrameTooLarge);
    assert!(failure.detail.contains("64"), "{}", failure.detail);
}

/// The hook fan-out is bounded: each call forks a process, so a full set of
/// in-flight hooks is backpressure, not a queue. The hooks really block, so the
/// counter is saturated by running work, not by writing the number in.
#[test]
fn a_full_set_of_hook_calls_reports_busy() {
    let mut slot = slot();
    slot.machine.state = State::Running;
    let flag = slot.paths.temp_dir.join("go");
    let started_file = slot.paths.temp_dir.join("started");
    let hook = blocking_hook(&slot, &flag, &started_file);
    slot.set_capability_hooks(BTreeMap::from([("echo".to_string(), hook)]));
    let cap = slot.limits.hook_parallel;

    let mut replies = Vec::new();
    let started = Instant::now();
    for index in 0..cap {
        let (tx, rx) = mpsc::channel();
        slot.request_capability(
            "echo",
            json!({}),
            Some(json!(200 + index)),
            0,
            None,
            crate::wire::control::channel::Reply::plain(tx),
        )
        .expect("a call inside the cap is accepted");
        replies.push(rx);
    }
    assert_eq!(
        slot.hook_calls.load(Ordering::SeqCst),
        cap,
        "the accepted calls are in flight"
    );

    let (tx, rx) = mpsc::channel();
    slot.request_capability(
        "echo",
        json!({}),
        Some(json!(203)),
        0,
        None,
        crate::wire::control::channel::Reply::plain(tx),
    )
    .expect("the request is accepted, then refused as busy");
    let line = rx
        .recv_timeout(Duration::from_secs(5))
        .expect("a busy reply");
    assert!(line.contains("in-flight"), "{line}");

    // All of them have read their arguments and are blocked: only now may they
    // be released. Releasing earlier could let one exit mid-write.
    wait_for_started(&started_file, cap as u64);
    // The budget comes back when the blocked hooks are let go.
    std::fs::write(&flag, b"go").expect("release the hooks");
    for rx in &replies {
        let response = wait_response(&mut slot, rx, &started);
        let result = response.result.expect("a hook result");
        assert_eq!(result["isError"], false, "{result}");
    }
    assert_eq!(slot.hook_calls.load(Ordering::SeqCst), 0);
}

/// The budget is back before the caller can see a reply: a caller that gets a
/// result and immediately issues the next call must not be refused as busy
/// (#362).
#[test]
fn a_reply_is_visible_only_after_its_slot_is_back() {
    let counter = Arc::new(std::sync::atomic::AtomicUsize::new(1));
    let seen = Arc::new(Mutex::new(None));
    let sink_seen = seen.clone();
    let sink_counter = counter.clone();
    let sink: crate::kernel::contract::ReplySink = Box::new(move |outcome| {
        assert!(outcome.is_ok(), "the worker hands over the hook's outcome");
        *sink_seen.lock().expect("sink") = Some(sink_counter.load(Ordering::SeqCst));
    });
    let mut answer = call_hook::Answer::new(sink, counter.clone());
    answer.reply(Ok(crate::kernel::contract::Reply::Value(json!(null))));
    assert_eq!(
        *seen.lock().expect("sink"),
        Some(0),
        "the unit is back before the reply runs"
    );
    drop(answer);
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "the unit is released exactly once"
    );
}

/// A worker that never starts still answers its caller and gives the slot back.
/// Both properties live in one `Drop`, so this pins the pair: a decrement
/// without the reply (or twice) is what the previous shape got wrong.
#[test]
fn a_worker_that_never_starts_answers_and_releases_its_slot() {
    let slot = slot();
    let counter = slot.hook_calls.clone();
    counter.fetch_add(1, Ordering::SeqCst);
    let seen = Arc::new(Mutex::new(None));
    let sink_seen = seen.clone();
    let sink_counter = counter.clone();
    let sink: crate::kernel::contract::ReplySink = Box::new(move |outcome| {
        if let Err(failure) = outcome {
            *sink_seen.lock().expect("sink") =
                Some((failure.class, sink_counter.load(Ordering::SeqCst)));
        }
    });
    drop(call_hook::Answer::new(sink, counter.clone()));
    assert_eq!(
        *seen.lock().expect("sink"),
        Some((Class::Busy, 0)),
        "the slot is back before the caller gets the retry"
    );
    assert_eq!(
        counter.load(Ordering::SeqCst),
        0,
        "the slot is released once"
    );
}
