use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::json;

use super::*;
use crate::kernel::contract::{CancelToken, Contract, EventSink, Instance, Invocation, ReplySink};
use crate::kernel::failure::Class;
use crate::kernel::registry::Service;
use crate::orchestrate::model::run::{RunState, Trigger};
use crate::orchestrate::ops::calls::{CallError, StepCalls, TargetFacts};
use crate::orchestrate::ops::engine::Engine;
use crate::platform::clock::{Clock, Now};
use crate::platform::config::Config;
use crate::platform::paths::Paths;
use crate::platform::settings::Settings;
use crate::platform::test_support::TempDir;
use crate::supervise::ops::builtin_adapter::BuiltinWire;

use super::super::test_loopback as server;

#[test]
fn a_stream_call_returns_before_the_stream_finishes() {
    let loopback = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        server::wait_for_close(socket);
    });
    let port = loopback.port;
    let service = Service::builtin_url(&crate::platform::limits::test_default());
    let contract = service.contract.clone();
    let mut instance = Instance::new(
        contract.clone(),
        Box::new(BuiltinWire::from_ref_with_paths(
            &contract,
            service.impl_ref.as_ref().expect("spec"),
            None,
        )),
    )
    .expect("instance");
    let (sender, receiver) = mpsc::channel();
    let started = Instant::now();
    instance
        .call(
            Invocation::new(
                "sse",
                json!({
                    "url": format!("http://127.0.0.1:{port}/"),
                    "timeout_ms": 200
                }),
                Duration::from_secs(2),
            ),
            None,
            Box::new(move |outcome| {
                let _ = sender.send(outcome);
            }),
        )
        .expect("dispatch");
    let returned = started.elapsed();
    let outcome = receiver
        .recv_timeout(Duration::from_secs(2))
        .expect("stream completion");
    let finished = started.elapsed();
    loopback.join();
    assert!(
        returned < Duration::from_millis(500),
        "call blocked for {returned:?}"
    );
    assert!(
        finished >= Duration::from_millis(150),
        "call completed before the 200 ms stream budget: {finished:?}"
    );
    match outcome {
        Err(failure) => assert_eq!(failure.class, Class::Timeout),
        Ok(_) => panic!("the silent stream must time out"),
    }
}

/// End to end: a real url.sse worker's data event reaches the run record.
#[test]
fn a_real_sse_step_records_its_events() {
    struct Calls {
        contract: Contract,
        instance: Instance,
    }

    impl StepCalls for Calls {
        fn target(&self, _service: &str, capability: &str) -> Option<TargetFacts> {
            let capability = self
                .contract
                .capability(&crate::kernel::contract::CapabilityName::new(capability))?;
            Some(TargetFacts {
                effect: capability.effect,
                idempotent: capability.idempotent,
                default_timeout: Duration::from_secs(30),
            })
        }

        fn binding(&self, _service: &str) -> Option<Value> {
            Some(json!({}))
        }

        #[allow(clippy::too_many_arguments)]
        fn invoke(
            &mut self,
            _flow: &str,
            _service: &str,
            capability: &str,
            arguments: Value,
            timeout: Duration,
            events: Option<EventSink>,
            _parent: Option<crate::kernel::contract::ParentRef>,
            _idempotency: Option<&str>,
            done: ReplySink,
        ) -> Result<CancelToken, CallError> {
            let invocation = Invocation::new(capability, arguments, timeout);
            let token = invocation.cancel.clone();
            self.instance
                .call(invocation, events, done)
                .map_err(CallError::Rejected)?;
            Ok(token)
        }
    }

    let loopback = server::serve(1, |_index, socket, _request| {
        server::write_head(
            socket,
            "200 OK",
            &[
                ("Content-Type", "text/event-stream"),
                ("Transfer-Encoding", "chunked"),
            ],
        );
        server::write_chunk(socket, b"data: hi\n\n");
        server::end_chunks(socket);
    });
    let port = loopback.port;
    let service = Service::builtin_url(&crate::platform::limits::test_default());
    let contract = service.contract.clone();
    let instance = Instance::new(
        contract.clone(),
        Box::new(BuiltinWire::from_ref_with_paths(
            &contract,
            service.impl_ref.as_ref().expect("spec"),
            None,
        )),
    )
    .expect("instance");
    let mut calls = Calls { contract, instance };

    let dir = TempDir::new();
    let config = Config::with_paths(Settings::default(), None, Paths::under(&dir.0));
    let boot = 1_700_000_000_000u64;
    let mut engine = Engine::new(&config, boot);
    let clock = Clock::fixed(boot);
    let now = Now::at(0, boot / 1000);
    let flow = json!({
        "steps": [{
            "id": "listen",
            "target": "url.sse",
            "input": {"url": format!("http://127.0.0.1:{port}/"), "timeout_ms": 1000},
            "timeout": 5
        }],
        "capability": {"name": "run", "desc": "d", "output": "listen",
                       "effect": "read", "idempotent": true}
    });
    let flow = crate::orchestrate::check::parse(&flow, &crate::platform::limits::test_default())
        .expect("valid flow");
    let id = engine
        .submit(
            "sse".into(),
            flow,
            json!({}),
            Value::Null,
            Trigger::Manual {
                source: "test".into(),
            },
            None,
            &clock,
        )
        .expect("admitted");
    for _ in 0..200 {
        engine.tick(now, &clock, &mut calls);
        let record = engine.get(&id).expect("record");
        if record.state.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let record = engine.get(&id).expect("record");
    loopback.join();
    assert_eq!(record.state, RunState::Succeeded);
    let step = &record.steps[0];
    assert_eq!(step.events.len(), 1, "one data event");
    assert_eq!(step.events[0].kind, "data");
    assert!(
        step.events[0].data.contains("hi"),
        "{}",
        step.events[0].data
    );
}

#[test]
fn plain_ws_is_accepted_off_loopback() {
    target(
        &json!({"url": "ws://api.example.com/socket"}),
        Scheme::WebSocket,
    )
    .expect("ws");
    target(
        &json!({"url": "wss://api.example.com/socket"}),
        Scheme::WebSocket,
    )
    .expect("wss");
    let error = target(
        &json!({"url": "ws://api.example.com/socket"}),
        Scheme::Https,
    )
    .expect_err("ws 不属于 sse 的 scheme 家族");
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn plain_http_is_accepted_off_loopback() {
    target(&json!({"url": "http://api.example.com"}), Scheme::Https).expect("http");
    let error = target(&json!({"url": "http://api.example.com"}), Scheme::WebSocket)
        .expect_err("http 不属于 ws 的 scheme 家族");
    assert_eq!(error.class, Class::ImplementationError);
}

/// svcd 自己的插件 UI 是明文 HTTP/WS；loopback 一直可用，凭据仍然拒绝。
#[test]
fn loopback_stream_targets_may_stay_plaintext() {
    for url in [
        "http://127.0.0.1:8787/events",
        "http://127.0.0.2:8787/events",
        "http://[::1]:8787/events",
        "http://localhost:8787/events",
    ] {
        target(&json!({"url": url}), Scheme::Https).expect(url);
    }
    for url in [
        "ws://127.0.0.1:8787/ws",
        "ws://[::1]:8787/ws",
        "ws://localhost:8787/ws",
    ] {
        target(&json!({"url": url}), Scheme::WebSocket).expect(url);
    }
}

#[test]
fn loopback_targets_still_refuse_credentials() {
    let error = target(
        &json!({"url": "http://user:pass@127.0.0.1:8787/events"}),
        Scheme::Https,
    )
    .expect_err("credentials");
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn credentials_are_refused() {
    let error = target(
        &json!({"url": "https://user:pass@api.example.com"}),
        Scheme::Https,
    )
    .expect_err("credentials");
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn the_budget_is_the_smallest_of_argument_timeout_and_ceiling() {
    let limits = Limits::default();
    assert_eq!(
        budget(
            &json!({"timeout_ms": 1000}),
            Duration::from_secs(2),
            &limits
        ),
        Duration::from_secs(1)
    );
    assert_eq!(
        budget(&json!({}), Duration::from_millis(250), &limits),
        Duration::from_millis(250)
    );
    let capped = Limits {
        max_timeout: Duration::from_millis(500),
        ..limits
    };
    assert_eq!(
        budget(
            &json!({"timeout_ms": 10_000}),
            Duration::from_secs(2),
            &capped
        ),
        Duration::from_millis(500)
    );
}

#[test]
fn a_response_head_is_parsed_case_insensitively() {
    let head =
        parse_head(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nX-Test:  one \r\n\r\n")
            .expect("head");
    assert_eq!(head.status, 200);
    assert_eq!(head.header("content-type"), Some("text/event-stream"));
    assert_eq!(head.header("X-TEST"), Some("one"));
    assert!(parse_head(b"NOT HTTP\r\n\r\n").is_err());
}
