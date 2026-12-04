use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::json;
use url::Url;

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

fn allow(host: &str) -> Vec<String> {
    vec![host.to_string()]
}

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
    let mut service = Service::builtin_url(&crate::platform::limits::test_default());
    if let Some(spec) = service.impl_ref.as_mut() {
        spec.binding = json!({"hosts": [format!("127.0.0.1:{port}")]});
    }
    let contract = service.contract.clone();
    let mut instance = Instance::new(
        contract.clone(),
        Box::new(BuiltinWire::from_ref(
            &contract,
            service.impl_ref.as_ref().expect("spec"),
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

        fn invoke(
            &mut self,
            _service: &str,
            capability: &str,
            arguments: Value,
            timeout: Duration,
            events: Option<EventSink>,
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
    let mut service = Service::builtin_url(&crate::platform::limits::test_default());
    if let Some(spec) = service.impl_ref.as_mut() {
        spec.binding = json!({"hosts": [format!("127.0.0.1:{port}")]});
    }
    let contract = service.contract.clone();
    let instance = Instance::new(
        contract.clone(),
        Box::new(BuiltinWire::from_ref(
            &contract,
            service.impl_ref.as_ref().expect("spec"),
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
fn an_empty_allowlist_is_a_missing_dependency() {
    let error = target(
        &[],
        &json!({"url": "https://api.example.com"}),
        Scheme::Https,
    )
    .expect_err("disabled");
    assert_eq!(error.class, Class::MissingDependency);
}

#[test]
fn a_stream_target_must_be_wss_outside_the_loopback_seam() {
    let error = target(
        &allow("api.example.com"),
        &json!({"url": "ws://api.example.com/socket"}),
        Scheme::WebSocket,
    )
    .expect_err("ws");
    assert_eq!(error.class, Class::ImplementationError);
    target(
        &allow("api.example.com"),
        &json!({"url": "wss://api.example.com/socket"}),
        Scheme::WebSocket,
    )
    .expect("wss");
}

#[test]
fn https_is_the_only_stream_scheme() {
    let error = target(
        &allow("api.example.com"),
        &json!({"url": "http://api.example.com"}),
        Scheme::Https,
    )
    .expect_err("http");
    assert_eq!(error.class, Class::ImplementationError);
}

#[test]
fn credentials_and_unknown_hosts_are_refused() {
    let error = target(
        &allow("api.example.com"),
        &json!({"url": "https://user:pass@api.example.com"}),
        Scheme::Https,
    )
    .expect_err("credentials");
    assert_eq!(error.class, Class::ImplementationError);

    let error = target(
        &allow("api.example.com"),
        &json!({"url": "https://other.example.com"}),
        Scheme::Https,
    )
    .expect_err("host");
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

#[test]
fn check_url_accepts_a_port_specific_allowlist_entry() {
    let url = Url::parse("https://api.example.com:8443/x").expect("url");
    check_url(&url, &allow("api.example.com:8443"), Scheme::Https).expect("port match");
    assert!(check_url(&url, &allow("api.example.com:9443"), Scheme::Https).is_err());
}
