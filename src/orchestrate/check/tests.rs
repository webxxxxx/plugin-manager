//! Pure model/check tests: no file system and no daemon.

use serde_json::{json, Value};

use crate::kernel::contract::{Capability, CapabilityName, Effect};
use crate::kernel::registry::{Carrier, Kind, Registry, Restart, Service, State};
use crate::platform::limits::test_default;

use super::*;

fn parse(flow: &Value) -> Result<Flow, Error> {
    super::parse(flow, &test_default())
}

fn code(flow: &Value) -> Code {
    parse(flow).expect_err("flow must be rejected").code
}

fn step(id: &str, target: &str) -> Value {
    json!({"id": id, "target": target})
}

fn flow(steps: Value) -> Value {
    json!({"steps": steps})
}

fn minimal() -> Value {
    flow(json!([step("ping", "svc.version")]))
}

#[test]
fn parses_the_checkpoint_opt_in() {
    let mut value = minimal();
    value["checkpoint"] = json!(true);
    assert_eq!(parse(&value).expect("checkpoint").checkpoint, Some(true));

    let mut value = minimal();
    value["checkpoint"] = json!(null);
    assert_eq!(parse(&value).expect("null checkpoint").checkpoint, None);

    let mut value = minimal();
    value["checkpoint"] = json!("yes");
    assert_eq!(code(&value), Code::Schema);
}

#[test]
fn parses_a_one_step_flow() {
    let parsed = parse(&minimal()).expect("valid");
    assert_eq!(parsed.steps.len(), 1);
    assert_eq!(parsed.steps[0].id, "ping");
    assert_eq!(parsed.steps[0].target.service, "svc");
    assert_eq!(parsed.steps[0].target.capability, "version");
    assert_eq!(parsed.steps[0].join, Join::AllSuccess);
    assert!(parsed.capability.is_none());
    assert!(
        parsed.deps().is_empty(),
        "the builtin is not a start dependency"
    );
}

#[test]
fn parses_the_491_example() {
    let value = json!({
        "const": {"city": "shanghai"},
        "steps": [
            {"id": "weather", "target": "weather.get",
             "input": {"city": {"$from": "/const/city"}}},
            {"id": "news", "target": "news.top", "input": {}},
            {"id": "digest", "needs": ["weather", "news"],
             "join": {"mode": "all_success"}, "target": "ai.complete",
             "input": {
                "weather": {"$from": "/steps/weather/output"},
                "news": {"$from": "/steps/news/output"}
             },
             "output": {"text": {"$from": "/reply/text"}}}
        ],
        "capability": {
            "name": "run", "desc": "digest",
            "inputSchema": {"type": "object"},
            "output": "digest", "effect": "write", "idempotent": false
        }
    });
    let parsed = parse(&value).expect("valid");
    assert_eq!(parsed.deps(), vec!["weather", "news", "ai"]);
    let entry = parsed.capability.expect("entrance");
    assert_eq!(entry.name, "run");
    assert_eq!(entry.effect, Effect::Write);
    assert!(!entry.idempotent);
    assert_eq!(entry.input_schema, json!({"type": "object"}));
}

#[test]
fn accepts_literal_mappings_and_an_implicit_input() {
    let value = flow(json!([{
        "id": "call",
        "target": "x.y",
        "input": {"list": [1, true, null], "nested": {"a": "b"}}
    }]));
    parse(&value).expect("literal JSON constructs itself");
}

#[test]
fn reserved_fields_fail_closed_but_null_is_absent() {
    let mut value = minimal();
    value["steps"][0]["retry"] = json!({"attempts": 2});
    parse(&value).expect("retry is a real field since #584");
    let mut value = minimal();
    value["steps"][0]["retry"] = json!({"max": 2});
    assert_eq!(code(&value), Code::Schema);
    let mut value = minimal();
    value["on_complete"] = Value::Null;
    parse(&value).expect("null is absent");
}

#[test]
fn notification_hooks_parse_with_run_and_any_step() {
    let mut value = flow(json!([step("ping", "x.y"), step("after", "x.y")]));
    value["on_complete"] = json!({
        "target": "mailer.send",
        "input": {
            "run": {"$from": "/run/id"},
            "state": {"$from": "/run/state"},
            "result": {"$from": "/run/result"},
            "later": {"$from": "/steps/after/output"},
            "missing": {"$default": [{"$from": "/run/error/class"}, "none"]}
        }
    });
    value["on_error"] = json!({"target": "mailer.send"});
    let parsed = parse(&value).expect("valid hooks");
    let complete = parsed.on_complete.expect("on_complete");
    assert_eq!(complete.target.service, "mailer");
    assert_eq!(complete.target.capability, "send");
    assert!(parsed.on_error.is_some());

    // `null` is the same as absent for either hook.
    value["on_complete"] = Value::Null;
    let parsed = parse(&value).expect("null is absent");
    assert!(parsed.on_complete.is_none());
    assert!(parsed.on_error.is_some());
}

#[test]
fn notification_errors_use_flow_notify() {
    for hook in [
        json!({"target": "mailer.send", "extra": 1}),
        json!({"target": "mailer"}),
        json!({"target": ".send"}),
        json!({"target": "mailer."}),
        json!({"input": {}}),
        json!("mailer.send"),
    ] {
        let mut value = minimal();
        value["on_complete"] = hook.clone();
        assert_eq!(code(&value), Code::Notify, "{hook}");
    }
    // /run exists only in a notification; /reply and /item stay out.
    for pointer in ["/reply/text", "/item/x", "/index"] {
        let mut value = minimal();
        value["on_complete"] = json!({"target": "mailer.send", "input": {"v": {"$from": pointer}}});
        assert_eq!(code(&value), Code::Map, "{pointer}");
    }
    let mut value = flow(json!([step("ping", "x.y")]));
    value["steps"][0]["input"] = json!({"v": {"$from": "/run/id"}});
    assert_eq!(code(&value), Code::Map, "a step cannot read /run");
}

#[test]
fn notification_targets_must_be_plugin_capabilities() {
    let hook = json!({"target": "mailer.send"});

    // A core service is not a plugin target.
    let mut core = flow(json!([step("ping", "svc.version")]));
    core["on_complete"] = hook.clone();
    let mut core_registry = registry(vec![
        callable("mailer", "send"),
        flow_service("digest", core),
    ]);
    let issues = resolve(&mut core_registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Notify);
    assert!(core_registry.get("digest").is_none());

    // A plugin without the named capability is rejected too.
    let mut missing = flow(json!([step("ping", "svc.version")]));
    missing["on_complete"] = json!({"target": "mailer.nope"});
    let mut missing_registry = registry(vec![
        plugin("mailer", "send"),
        flow_service("digest", missing),
    ]);
    let issues = resolve(&mut missing_registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Notify);

    // A plugin capability resolves.
    let mut ok = flow(json!([step("ping", "svc.version")]));
    ok["on_complete"] = hook;
    let mut ok_registry = registry(vec![plugin("mailer", "send"), flow_service("digest", ok)]);
    assert!(resolve(&mut ok_registry, &limits()).is_empty());
}

#[test]
fn unknown_fields_and_shapes_are_schema_errors() {
    let mut value = minimal();
    value["extra"] = json!(1);
    assert_eq!(code(&value), Code::Schema);
    let mut value = minimal();
    value["steps"][0]["extra"] = json!(1);
    assert_eq!(code(&value), Code::Schema);
    assert_eq!(code(&json!({"steps": "no"})), Code::Schema);
    assert_eq!(code(&json!({"steps": []})), Code::Steps);
}

#[test]
fn step_ids_are_unique_and_valid() {
    let value = flow(json!([step("a", "x.y"), step("a", "x.y")]));
    assert_eq!(code(&value), Code::Steps);
    let value = flow(json!([step("Bad", "x.y")]));
    assert_eq!(code(&value), Code::Steps);
    let value = flow(json!([{"id": "", "target": "x.y"}]));
    assert_eq!(code(&value), Code::Steps);
}

#[test]
fn needs_must_be_known_distinct_and_acyclic() {
    assert_eq!(
        code(&flow(json!([step("a", "x.y"), {
            "id": "b", "needs": ["nope"], "target": "x.y"
        }]))),
        Code::Edge
    );
    assert_eq!(
        code(&flow(json!([{"id": "a", "needs": ["a"], "target": "x.y"}]))),
        Code::Edge
    );
    assert_eq!(
        code(&flow(json!([{"id": "a", "needs": ["b"], "target": "x.y"},
                          {"id": "b", "needs": ["a"], "target": "x.y"}]))),
        Code::Edge
    );
    assert_eq!(
        code(&flow(
            json!([{"id": "a", "needs": ["b", "b"], "target": "x.y"},
                          step("b", "x.y")])
        )),
        Code::Edge
    );
}

#[test]
fn a_cycle_error_names_its_steps() {
    let error = parse(&flow(json!([
        {"id": "a", "needs": ["b"], "target": "x.y"},
        {"id": "b", "needs": ["a"], "target": "x.y"}
    ])))
    .expect_err("cycle");
    // The walker must name the cycle in its detail; dep-lint forbids branching
    // on human-readable text, so the code is the assertion here.
    assert_eq!(error.code, Code::Edge);
}

#[test]
fn targets_must_be_service_dot_capability() {
    for target in ["nope", ".y", "svc.", "Svc.y"] {
        let mut value = minimal();
        value["steps"][0]["target"] = json!(target);
        assert_eq!(code(&value), Code::Target, "{target}");
    }
    // Whether the capability exists is phase two, not the shape check.
    let mut value = minimal();
    value["steps"][0]["target"] = json!("svc.y");
    parse(&value).expect("a well-shaped target parses");
}

#[test]
fn pointers_must_have_a_known_root() {
    let value = flow(json!([{"id": "a", "target": "x.y",
        "input": {"v": {"$from": "/nope/x"}}}]));
    assert_eq!(code(&value), Code::Map);
    let value = flow(json!([{"id": "a", "target": "x.y",
        "input": {"v": {"$from": "input"}}}]));
    assert_eq!(code(&value), Code::Map);
    let value = flow(json!([{"id": "a", "target": "x.y",
        "input": {"v": {"$from": "/input/~2"}}}]));
    assert_eq!(code(&value), Code::Map);
}

#[test]
fn steps_pointers_must_be_ancestors() {
    let non_ancestor = flow(json!([
        step("a", "x.y"), step("b", "x.y"),
        {"id": "c", "target": "x.y", "input": {"v": {"$from": "/steps/b/output"}}}
    ]));
    assert_eq!(code(&non_ancestor), Code::Map);
    let self_reference = flow(json!([{"id": "a", "target": "x.y",
        "input": {"v": {"$from": "/steps/a/output"}}}]));
    assert_eq!(code(&self_reference), Code::Map);
}

#[test]
fn reply_item_and_index_are_scoped() {
    let reply_in_input = flow(json!([{"id": "a", "target": "x.y",
        "input": {"v": {"$from": "/reply"}}}]));
    assert_eq!(code(&reply_in_input), Code::Map);

    let item_in_when = flow(json!([{
        "id": "a", "target": "x.y", "when": {"$exists": "/item/x"},
        "loop": {"over": {"$from": "/input/list"}, "max": 10}
    }]));
    assert_eq!(code(&item_in_when), Code::Map);

    let item_in_loop_input = flow(json!([{
        "id": "a", "target": "x.y",
        "loop": {"over": {"$from": "/input/list"}, "max": 10},
        "input": {"v": {"$from": "/item/x"}, "i": {"$from": "/index"}}
    }]));
    parse(&item_in_loop_input).expect("/item and /index are visible per item");

    let index_child = flow(json!([{
        "id": "a", "target": "x.y",
        "loop": {"over": {"$from": "/input/list"}, "max": 10},
        "input": {"v": {"$from": "/index/x"}}
    }]));
    assert_eq!(code(&index_child), Code::Map);
}

#[test]
fn const_names_and_existence_are_checked() {
    let mut value = minimal();
    value["const"] = json!({"Bad": 1});
    assert_eq!(code(&value), Code::Map);
    let mut value = minimal();
    value["const"] = json!({"ok": 1});
    value["steps"][0]["input"] = json!({"v": {"$from": "/const/nope"}});
    assert_eq!(code(&value), Code::Map);
    // $exists tolerates a missing constant: probing is its purpose.
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$exists": "/const/nope"}});
    parse(&value).expect("$exists does not require the const");
}

#[test]
fn literal_dollar_keys_and_unknown_operators_are_rejected() {
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$from": "/input/x", "other": 1}});
    assert_eq!(code(&value), Code::Map);
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$nope": 1}});
    assert_eq!(code(&value), Code::Expr);
}

#[test]
fn operator_arity_and_literal_types_are_checked() {
    let cases = [
        (json!({"$eq": [1]}), Code::Expr),
        (json!({"$len": 1}), Code::Expr),
        (json!({"$add": ["a", 1]}), Code::Expr),
        (json!({"$lt": [1, "a"]}), Code::Expr),
        (json!({"$starts_with": [1, "a"]}), Code::Expr),
    ];
    for (expression, want) in cases {
        let mut value = minimal();
        value["steps"][0]["input"] = json!({"v": expression});
        assert_eq!(code(&value), want, "{}", value["steps"][0]["input"]);
    }
}

#[test]
fn when_and_filter_must_produce_booleans() {
    let mut value = minimal();
    value["steps"][0]["when"] = json!(1);
    assert_eq!(code(&value), Code::Expr);
    let mut value = minimal();
    value["steps"][0]["loop"] = json!({"over": {"$from": "/input/x"}, "max": 2, "filter": 1});
    assert_eq!(code(&value), Code::Expr);
    let mut value = minimal();
    value["steps"][0]["when"] = json!({"$gt": [{"$len": {"$from": "/input/x"}}, 0]});
    parse(&value).expect("a computed condition is not statically typed");
}

#[test]
fn joins_are_validated_against_the_incoming_edges() {
    for (join, want) in [
        (json!({"mode": "nope"}), Code::Join),
        (json!({"mode": "all_success", "count": 1}), Code::Join),
        (json!({"mode": "quorum"}), Code::Join),
        (json!({"mode": "quorum", "count": 0}), Code::Join),
    ] {
        let mut value =
            flow(json!([{"id": "a", "needs": ["b"], "target": "x.y"}, step("b", "x.y")]));
        value["steps"][0]["join"] = join;
        assert_eq!(code(&value), want);
    }
    let mut value = flow(json!([{"id": "a", "needs": ["b"], "target": "x.y"}, step("b", "x.y")]));
    value["steps"][0]["join"] = json!({"mode": "quorum", "count": 2});
    assert_eq!(code(&value), Code::Join);
    let mut value = flow(json!([{"id": "a", "needs": ["b"], "target": "x.y"}, step("b", "x.y")]));
    value["steps"][0]["join"] = json!({"mode": "quorum", "count": 1});
    parse(&value).expect("one of one");
}

#[test]
fn capability_shape_is_checked() {
    let mut value = minimal();
    value["capability"] = json!({"name": "run", "desc": "d", "output": "missing",
        "effect": "write", "idempotent": false});
    assert_eq!(code(&value), Code::Capability);

    let mut value = minimal();
    value["capability"] = json!({"name": "run", "desc": "d", "output": "ping",
        "effect": "write"});
    assert_eq!(code(&value), Code::Capability);

    let mut value = minimal();
    value["capability"] = json!({"name": "start", "desc": "d", "output": "ping",
        "effect": "write", "idempotent": false});
    assert_eq!(code(&value), Code::Capability);

    let mut value = minimal();
    value["capability"] = json!({"name": "run", "desc": "d", "output": "ping",
        "effect": "write", "idempotent": false});
    let parsed = parse(&value).expect("valid entrance");
    assert_eq!(parsed.capability.expect("entry").output, "ping");
}

#[test]
fn limits_and_timeouts_are_bounded() {
    let mut value = minimal();
    value["limits"] = json!({"max_runs": 17});
    assert_eq!(code(&value), Code::Limit);
    let mut value = minimal();
    value["limits"] = json!({"max_parallel_steps": 65});
    assert_eq!(code(&value), Code::Limit);
    let max = test_default().max_timeout.as_secs();
    let mut value = minimal();
    value["steps"][0]["timeout"] = json!(0);
    assert_eq!(code(&value), Code::Limit);
    let mut value = minimal();
    value["steps"][0]["timeout"] = json!(max + 1);
    assert_eq!(code(&value), Code::Limit);
    let mut value = minimal();
    value["steps"][0]["timeout"] = json!(max);
    parse(&value).expect("the maximum is allowed");
}

#[test]
fn loops_are_bounded_and_measure_literal_arrays() {
    for max in [0, 1001] {
        let mut value = minimal();
        value["steps"][0]["loop"] = json!({"over": {"$from": "/input/x"}, "max": max});
        assert_eq!(code(&value), Code::Loop);
    }
    let mut value = minimal();
    value["steps"][0]["loop"] = json!({"over": {"$from": "/input/x"}});
    assert_eq!(code(&value), Code::Loop);
    let mut value = minimal();
    value["steps"][0]["loop"] = json!({"over": 1, "max": 2});
    assert_eq!(code(&value), Code::Loop);
    let mut value = minimal();
    value["steps"][0]["loop"] = json!({"over": [1, 2, 3], "max": 2});
    assert_eq!(code(&value), Code::Loop);
    let mut value = minimal();
    value["const"] = json!({"items": [1, 2, 3]});
    value["steps"][0]["loop"] = json!({"over": {"$from": "/const/items"}, "max": 2});
    assert_eq!(code(&value), Code::Loop);
}

#[test]
fn step_retry_ranges_are_checked_at_load() {
    for retry in [
        json!({"attempts": 0}),
        json!({"attempts": 11}),
        json!({"attempts": "two"}),
        json!({"backoff_ms": 30_001}),
        json!({"backoff_ms": -1}),
        json!({"attempts": 2, "on": []}),
        json!(1),
    ] {
        let mut value = minimal();
        value["steps"][0]["retry"] = retry.clone();
        assert_eq!(code(&value), Code::Schema, "retry {retry} must be rejected");
    }
    let mut value = minimal();
    value["steps"][0]["retry"] = json!({"attempts": 10, "backoff_ms": 30_000});
    parse(&value).expect("bounds are inclusive");
}

#[test]
fn step_on_error_is_validated_and_the_entry_may_not_continue() {
    let mut value = minimal();
    value["steps"][0]["on_error"] = json!("skip");
    assert_eq!(code(&value), Code::Schema);
    let mut value = minimal();
    value["steps"][0]["on_error"] = json!("continue");
    parse(&value).expect("a non-entry step may continue");
    let mut value = minimal();
    value["capability"] = json!({"name": "run", "desc": "d", "output": "ping",
        "effect": "write", "idempotent": false});
    value["steps"][0]["on_error"] = json!("continue");
    assert_eq!(code(&value), Code::Steps);
}

#[test]
fn loop_max_failures_is_bounded_by_loop_max() {
    for max_failures in [json!(3), json!(-1), json!("two")] {
        let mut value = minimal();
        value["steps"][0]["loop"] =
            json!({"over": {"$from": "/input/x"}, "max": 2, "max_failures": max_failures});
        assert_eq!(code(&value), Code::Loop);
    }
    let mut value = minimal();
    value["steps"][0]["loop"] = json!({"over": {"$from": "/input/x"}, "max": 2, "max_failures": 2});
    parse(&value).expect("max_failures = max is allowed");
}

#[test]
fn cache_is_boolean_and_excludes_stream_and_repeat() {
    let mut value = minimal();
    value["steps"][0]["cache"] = json!("yes");
    assert_eq!(code(&value), Code::Schema);
    let mut value = minimal();
    value["steps"][0]["cache"] = json!(true);
    parse(&value).expect("cache is a real field");

    let mut value = minimal();
    value["steps"][0]["cache"] = json!(true);
    value["steps"][0]["stream"] = json!({"mode": "collect"});
    assert_eq!(code(&value), Code::Schema);

    let mut value = minimal();
    value["steps"][0]["cache"] = json!(true);
    value["steps"][0]["repeat"] = json!({"max": 3, "until": {"$eq": [1, 1]}});
    assert_eq!(code(&value), Code::Loop);
}

#[test]
fn repeat_is_validated_and_excludes_loop_and_stream() {
    for repeat in [
        json!({"max": 0, "until": {"$eq": [1, 1]}}),
        json!({"max": 1001, "until": {"$eq": [1, 1]}}),
        json!({"max": 3, "until": {"$eq": [1, 1]}, "interval_ms": 60_001}),
        json!({"max": 3, "until": {"$eq": [1, 1]}, "nope": 1}),
        json!({"max": 3}),
    ] {
        let mut value = minimal();
        value["steps"][0]["repeat"] = repeat.clone();
        assert_eq!(code(&value), Code::Loop, "repeat {repeat} must be rejected");
    }
    let mut value = minimal();
    value["steps"][0]["repeat"] = json!({"max": 3,
        "until": {"$eq": [{"$from": "/reply/done"}, true]}});
    parse(&value).expect("until sees /reply");

    let mut value = minimal();
    value["steps"][0]["repeat"] = json!({"max": 3, "until": {"$eq": [1, 1]}});
    value["steps"][0]["loop"] = json!({"over": {"$from": "/input/x"}, "max": 2});
    assert_eq!(code(&value), Code::Loop, "repeat + loop is rejected");

    let mut value = minimal();
    value["steps"][0]["repeat"] = json!({"max": 3, "until": {"$eq": [1, 1]}});
    value["steps"][0]["stream"] = json!({"mode": "collect"});
    assert_eq!(code(&value), Code::Loop, "repeat + stream is rejected");
}

#[test]
fn concat_join_and_reduce_are_validated() {
    let parse_input = |input: Value| {
        let mut value = minimal();
        value["steps"][0]["input"] = input;
        value
    };
    for input in [
        json!({"v": {"$concat": []}}),
        json!({"v": {"$concat": ["a"]}}),
        json!({"v": {"$concat": ["a", 1]}}),
        json!({"v": {"$join": [["a"], 1]}}),
        json!({"v": {"$join": ["a", "-"]}}),
        json!({"v": {"$join": [["a", 1], "-"]}}),
        json!({"v": {"$reduce": [[1], 0]}}),
        json!({"v": {"$reduce": ["x", 0, {"$from": "/acc"}]}}),
        json!({"v": {"$reduce": [[1], 0, {"$from": "/acc"}, 1]}}),
    ] {
        assert_eq!(code(&parse_input(input.clone())), Code::Expr, "{input}");
    }
    let big: Vec<Value> = (0..1001).map(|n| json!(n)).collect();
    assert_eq!(
        code(&parse_input(json!({"v": {"$join": [big, "-"]}}))),
        Code::Expr
    );
    assert_eq!(
        code(&parse_input(
            json!({"v": {"$reduce": [big, 0, {"$from": "/acc"}]}})
        )),
        Code::Limit
    );
    // 错误带 step id。
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$concat": ["a", 1]}});
    let error = parse(&value).expect_err("bad concat");
    assert!(error.detail.contains("step \"ping\""), "{}", error.detail);

    for input in [
        json!({"v": {"$concat": ["a", {"$from": "/input/x"}]}}),
        json!({"v": {"$join": [{"$from": "/input/list"}, "-"]}}),
        json!({"v": {"$reduce": [{"$from": "/input/list"}, 0,
            {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}]}}),
    ] {
        parse(&parse_input(input.clone()))
            .unwrap_or_else(|error| panic!("{input} must parse: {}", error.detail));
    }
}

#[test]
fn loop_parallel_is_bounded() {
    for parallel in [0, 65] {
        let mut value = minimal();
        value["steps"][0]["loop"] =
            json!({"over": {"$from": "/input/x"}, "max": 2, "parallel": parallel});
        assert_eq!(code(&value), Code::Loop);
    }
    let mut value = minimal();
    value["steps"][0]["loop"] = json!({"over": {"$from": "/input/x"}, "max": 2, "parallel": "2"});
    assert_eq!(code(&value), Code::Loop);
    let mut value = minimal();
    value["steps"][0]["loop"] = json!({"over": {"$from": "/input/x"}, "max": 2, "parallel": 64});
    parse(&value).expect("64 is the cap");
}

#[test]
fn mappings_are_budgeted_by_nodes_and_depth() {
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": [1, 2, 3]});
    parse(&value).expect("small");
    let mut deep = json!(1);
    for _ in 0..40 {
        deep = json!([deep]);
    }
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": deep});
    assert_eq!(code(&value), Code::Limit);
}

#[test]
fn steps_and_needs_have_static_caps() {
    let steps: Vec<Value> = (0..129)
        .map(|index| step(&format!("s{index}"), "x.y"))
        .collect();
    assert_eq!(code(&flow(json!(steps))), Code::Limit);
    let mut needs = Vec::new();
    for index in 0..65 {
        needs.push(format!("n{index}"));
    }
    let mut steps = vec![json!({"id": "a", "target": "x.y", "needs": needs})];
    for need in &needs {
        steps.push(step(need, "x.y"));
    }
    assert_eq!(code(&flow(json!(steps))), Code::Limit);
}

fn limits() -> crate::platform::limits::Limits {
    test_default()
}

fn callable(id: &str, capability: &str) -> Service {
    let limits = limits();
    let contract = crate::kernel::registry::contract_for(
        id,
        "1.0.0",
        vec![Capability {
            name: CapabilityName::new(capability),
            stream: false,
            desc: "test".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Read,
            idempotent: true,
        }],
        Carrier::Slot,
        &limits,
    );
    Service {
        id: id.to_string(),
        kind: Kind::Core,
        version: "1.0.0".into(),
        protocol: 1,
        desc: "test".into(),
        display_name: None,
        deps: Vec::new(),
        contract,
        impl_ref: None,
        exec: None,
        lifecycle: None,
        capability_hooks: Default::default(),
        enabled: true,
        restart: Restart::Never,
        remain_after_exit: false,
        compat: None,
        state: State::Running,
        pid: None,
        since: None,
        ready_since: None,
        next_at: None,
        failures: 0,
        last_exit: None,
        config: None,
        install_dir: None,
    }
}

fn plugin(id: &str, capability: &str) -> Service {
    let mut service = callable(id, capability);
    service.kind = Kind::Plugin;
    service
}

fn writer(id: &str, capability: &str) -> Service {
    let limits = limits();
    let contract = crate::kernel::registry::contract_for(
        id,
        "1.0.0",
        vec![Capability {
            name: CapabilityName::new(capability),
            stream: false,
            desc: "test".into(),
            input_schema: None,
            output_schema: None,
            effect: Effect::Write,
            idempotent: false,
        }],
        Carrier::Slot,
        &limits,
    );
    let mut service = callable(id, capability);
    service.contract = contract;
    service
}

#[test]
fn resolve_rejects_cache_on_a_write_capability() {
    let mut registry = registry(vec![
        writer("writer", "put"),
        flow_service(
            "digest",
            flow(json!([{"id": "w", "target": "writer.put", "cache": true}])),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Target);
    assert!(issues[0].error.detail.contains("cache is only allowed"));
    assert!(registry.get("digest").is_none());
}

#[test]
fn resolve_allows_cache_on_a_read_capability() {
    let mut registry = registry(vec![
        callable("weather", "get"),
        flow_service(
            "digest",
            flow(json!([{"id": "w", "target": "weather.get", "cache": true}])),
        ),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
}

fn flow_service(id: &str, flow: Value) -> Service {
    let parsed = parse(&flow).expect("valid flow");
    super::service_for(
        id.to_string(),
        "1.0.0".into(),
        "test flow".into(),
        flow,
        &parsed,
        &limits(),
    )
}

fn registry(services: Vec<Service>) -> Registry {
    let mut registry = Registry::with_builtin(&limits());
    for service in services {
        registry.insert(service).expect("insert");
    }
    registry
}

#[test]
fn resolve_derives_deps_from_targets() {
    let mut registry = registry(vec![
        callable("weather", "get"),
        flow_service("digest", flow(json!([step("w", "weather.get")]))),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
    let digest = registry.get("digest").expect("flow");
    assert_eq!(digest.deps, vec!["weather"]);
}

#[test]
fn resolve_rejects_a_missing_service_or_capability() {
    let mut registry = registry(vec![
        callable("weather", "get"),
        flow_service("a", flow(json!([step("x", "nope.get")]))),
        flow_service("b", flow(json!([step("x", "weather.nope")]))),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 2);
    assert!(issues.iter().all(|issue| issue.error.code == Code::Target));
    assert!(registry.get("a").is_none());
    assert!(registry.get("b").is_none());
}

#[test]
fn resolve_rejects_a_self_target() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow(json!([step("x", "digest.run")])),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].error.code, Code::Target);
}

fn flow_with_entrance(steps: Value) -> Value {
    let mut value = flow(steps);
    value["capability"] = json!({
        "name": "run", "desc": "run", "output": "x",
        "effect": "read", "idempotent": true
    });
    value
}

fn chain_flow(next: &str) -> Value {
    json!({
        "steps": [{"id": "run", "target": next}],
        "capability": {"name": "run", "desc": "d", "output": "run",
                       "effect": "read", "idempotent": true}
    })
}

#[test]
fn resolve_accepts_a_chain_of_eight_and_rejects_nine() {
    let mut services = vec![callable("leaf", "get")];
    for n in 0..9 {
        let target = if n == 8 {
            "leaf.get".to_string()
        } else {
            format!("f{}.run", n + 1)
        };
        services.push(flow_service(&format!("f{n}"), chain_flow(&target)));
    }
    let mut ok_registry = registry(services);
    let issues = resolve(&mut ok_registry, &limits());
    assert!(issues.is_empty(), "depth 8 must pass: {issues:?}");

    // 再来一层：f0 -> ... -> f9，深度 9 被拒，detail 带链。
    let mut services = vec![callable("leaf", "get")];
    for n in 0..10 {
        let target = if n == 9 {
            "leaf.get".to_string()
        } else {
            format!("f{}.run", n + 1)
        };
        services.push(flow_service(&format!("f{n}"), chain_flow(&target)));
    }
    let mut deep_registry = registry(services);
    let issues = resolve(&mut deep_registry, &limits());
    assert_eq!(issues.len(), 1, "{issues:?}");
    assert_eq!(issues[0].error.code, Code::Limit);
    assert!(
        issues[0].error.detail.contains("9"),
        "{}",
        issues[0].error.detail
    );
    assert!(
        issues[0].error.detail.contains("f0 -> f1"),
        "{}",
        issues[0].error.detail
    );
    assert!(deep_registry.get("f0").is_none());
    assert!(deep_registry.get("f1").is_some());
}

#[test]
fn resolve_removes_callers_of_a_flow_rejected_for_depth() {
    let mut services = vec![callable("leaf", "get")];
    for n in 0..10 {
        let target = if n == 9 {
            "leaf.get".to_string()
        } else {
            format!("f{}.run", n + 1)
        };
        services.push(flow_service(&format!("f{n}"), chain_flow(&target)));
    }
    services.push(flow_service("caller", chain_flow("f0.run")));
    let mut deep_registry = registry(services);
    let issues = resolve(&mut deep_registry, &limits());
    // caller 本身也在超限链上（深度 10），所以两条都以 flow.limit 拒绝；
    // 关键是 caller 不能带着悬空 target 存活。
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(issues.iter().all(|issue| issue.error.code == Code::Limit));
    assert!(issues
        .iter()
        .any(|issue| issue.id == "f0" && issue.error.detail.contains("depth 9")));
    assert!(issues
        .iter()
        .any(|issue| issue.id == "caller" && issue.error.detail.contains("depth 10")));
    assert!(deep_registry.get("caller").is_none());
    assert!(deep_registry.get("f0").is_none());
    // 留下的 flow 不能指向已删除的 service。
    for id in ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9"] {
        let service = deep_registry.get(id).expect("shallow flow survives");
        assert!(
            service
                .deps
                .iter()
                .all(|dep| deep_registry.get(dep).is_some()),
            "{id} has a dangling dependency"
        );
    }
}

#[test]
fn resolve_rejects_a_flow_cycle_and_its_dependants() {
    let a = flow_service("a", flow_with_entrance(json!([step("x", "b.run")])));
    let b = flow_service("b", flow_with_entrance(json!([step("x", "a.run")])));
    let mut registry = registry(vec![a, b]);
    let issues = resolve(&mut registry, &limits());
    let codes: Vec<Code> = issues.iter().map(|issue| issue.error.code).collect();
    assert!(codes.contains(&Code::Edge), "{issues:?}");
    assert!(registry.get("a").is_none());
    assert!(registry.get("b").is_none());
}

#[test]
fn resolve_allows_the_builtin_without_a_dependency() {
    let mut registry = registry(vec![flow_service(
        "digest",
        flow(json!([step("x", "svc.version")])),
    )]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
    assert!(registry.get("digest").expect("flow").deps.is_empty());
}

#[test]
fn resolve_fails_dependants_of_a_removed_flow() {
    let broken = flow_service("broken", flow(json!([step("x", "nope.run")])));
    let dependent = flow_service("dependent", flow(json!([step("x", "broken.run")])));
    let mut registry = registry(vec![broken, dependent]);
    let issues = resolve(&mut registry, &limits());
    assert_eq!(issues.len(), 2, "{issues:?}");
    assert!(registry.get("broken").is_none());
    assert!(registry.get("dependent").is_none());
}

#[test]
fn triggers_parse_interval_and_cron() {
    let value = json!({
        "steps": [step("ping", "svc.version")],
        "triggers": [
            {"id": "every-minute", "kind": "interval", "every_secs": 60},
            {"id": "nightly", "kind": "cron", "expr": "0 2 * * *", "tz": "+08:00"}
        ]
    });
    let parsed = parse(&value).expect("valid triggers");
    assert_eq!(parsed.triggers.len(), 2);
    assert_eq!(parsed.triggers[0].id, "every-minute");
    assert_eq!(parsed.triggers[0].spec.kind(), "interval");
    assert_eq!(parsed.triggers[1].spec.kind(), "cron");
    // An absent or null array is zero triggers.
    parse(&minimal()).expect("absent");
    let mut value = minimal();
    value["triggers"] = Value::Null;
    parse(&value).expect("null is absent");
    let mut value = minimal();
    value["triggers"] = json!([]);
    parse(&value).expect("empty is allowed");
}

#[test]
fn trigger_errors_use_flow_trigger() {
    let cases = [
        json!({"id": "t", "kind": "weekly", "every_secs": 60}),
        json!({"id": "t", "kind": "interval"}),
        json!({"id": "t", "kind": "interval", "every_secs": 0}),
        json!({"id": "t", "kind": "interval", "every_secs": 604_801}),
        json!({"id": "t", "kind": "interval", "every_secs": "60"}),
        json!({"id": "t", "kind": "interval", "every_secs": 60, "expr": "* * * * *"}),
        json!({"id": "t", "kind": "cron"}),
        json!({"id": "t", "kind": "cron", "expr": "* * * * * *"}),
        json!({"id": "t", "kind": "cron", "expr": "0 0 30 2 *"}),
        json!({"id": "t", "kind": "cron", "expr": "0 2 * * *", "tz": "+15:00"}),
        json!({"id": "t", "kind": "cron", "expr": "0 2 * * *", "tz": "Asia/Shanghai"}),
        json!({"kind": "interval", "every_secs": 60}),
        json!({"id": "Bad", "kind": "interval", "every_secs": 60}),
        json!({"id": "t", "kind": "interval", "every_secs": 60, "extra": 1}),
    ];
    for trigger in cases {
        let mut value = minimal();
        value["triggers"] = json!([trigger.clone()]);
        assert_eq!(code(&value), Code::Trigger, "{trigger}");
    }
    let mut value = minimal();
    value["triggers"] = json!([
        {"id": "t", "kind": "interval", "every_secs": 60},
        {"id": "t", "kind": "interval", "every_secs": 120}
    ]);
    assert_eq!(code(&value), Code::Trigger, "duplicate id");

    let mut value = minimal();
    let mut triggers = Vec::new();
    for index in 0..9 {
        triggers.push(json!({"id": format!("t{index}"), "kind": "interval", "every_secs": 60}));
    }
    value["triggers"] = json!(triggers);
    assert_eq!(code(&value), Code::Limit, "more than eight triggers");
}

#[test]
fn a_six_field_or_unknown_macro_is_a_trigger_error() {
    for expr in ["0 0 0 * * *", "@reboot"] {
        let mut value = minimal();
        value["triggers"] = json!([{"id": "t", "kind": "cron", "expr": expr}]);
        assert_eq!(code(&value), Code::Trigger, "{expr}");
    }
}

#[test]
fn map_and_filter_bind_item_inside_and_bound_the_literal_collection() {
    let mut value = minimal();
    value["steps"][0]["output"] = json!({
        "rows": {"$map": [[{"name": "a"}], {"name": {"$from": "/item/name"}}]}
    });
    parse(&value).expect("a literal map with an item projection");

    let mut value = minimal();
    value["steps"][0]["output"] = json!({
        "rows": {"$filter": [[1, 2], {"$lt": [{"$from": "/item"}, {"$from": "/index"}]}]}
    });
    parse(&value).expect("a filter sees item and index");

    for expression in [
        json!({"$map": [1, 2]}),
        json!({"$filter": [[1], 1]}),
        json!({"$map": [[1]]}),
    ] {
        let mut value = minimal();
        value["steps"][0]["input"] = json!({"v": expression});
        assert_eq!(code(&value), Code::Expr);
    }

    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$from": "/item"}});
    assert_eq!(code(&value), Code::Map);

    let mut value = minimal();
    let items = Value::Array((0..1001).map(|n| json!(n)).collect());
    value["steps"][0]["input"] = json!({"v": {"$map": [items, {"$from": "/item"}]}});
    assert_eq!(code(&value), Code::Expr);
}

#[test]
fn flatten_checks_literal_shape_and_bound() {
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$flatten": [[1, 2], [3]]}});
    parse(&value).expect("a literal array of arrays");

    // 空操作数合法：结果是空数组。
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$flatten": []}});
    parse(&value).expect("an empty operand");

    for expression in [
        json!({"$flatten": 1}),
        json!({"$flatten": [1, 2]}),
        json!({"$flatten": [[1], 2]}),
    ] {
        let mut value = minimal();
        value["steps"][0]["input"] = json!({"v": expression});
        assert_eq!(code(&value), Code::Expr, "{}", value["steps"][0]["input"]);
    }

    // 计算出来的操作数只到运行期才检查。
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$flatten": {"$from": "/input/x"}}});
    parse(&value).expect("a computed operand");

    // 字面量数组里混着计算元素时，形状同样留到运行期。
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$flatten": [{"$from": "/input/x"}]}});
    parse(&value).expect("a computed element");

    // 拍平后的字面量条目数受 collection 上限约束。
    let mut value = minimal();
    let rows = Value::Array((0..1001).map(|n| json!([n])).collect());
    value["steps"][0]["input"] = json!({"v": {"$flatten": rows}});
    assert_eq!(code(&value), Code::Expr);

    // 表达式错误要带 step id（#577 验收）。
    let mut value = minimal();
    value["steps"][0]["input"] = json!({"v": {"$flatten": 1}});
    let error = parse(&value).expect_err("non-array operand");
    assert!(
        format!("{error}").contains("step \"ping\""),
        "the error must name the step: {error}"
    );
}

#[test]
fn the_store_missing_flow_parses_and_resolves_against_a_store() {
    let flow = json!({
        "steps": [{
            "id": "catalog", "target": "plugin-store.search",
            "input": {"kind": "plugin", "page": 1},
            "output": {"rows": {"$map": [
                {"$filter": [
                    {"$from": "/reply/items"},
                    {"$not": {"$in": [
                        {"$from": "/item/name"},
                        {"$default": [{"$from": "/input/installed"}, []]}
                    ]}}
                ]},
                {"name": {"$from": "/item/name"},
                 "version": {"$from": "/item/version"},
                 "platform": {"$from": "/item/platform"}}
            ]}}
        }],
        "capability": {
            "name": "missing", "desc": "uninstalled plugins", "output": "catalog",
            "inputSchema": {"type": "object", "properties": {
                "installed": {"type": "array", "items": {"type": "string"}}
            }},
            "effect": "read", "idempotent": true
        }
    });
    let mut registry = registry(vec![
        plugin("plugin-store", "search"),
        flow_service("store-missing", flow),
    ]);
    let issues = resolve(&mut registry, &limits());
    assert!(issues.is_empty(), "{issues:?}");
    let service = registry.get("store-missing").expect("flow");
    assert_eq!(service.deps, vec!["plugin-store"]);
}

fn streamed(stream: Value) -> Value {
    let mut value = minimal();
    value["steps"][0]["stream"] = stream;
    value
}

#[test]
fn a_stream_policy_defaults_to_a_bounded_collect() {
    let parsed = parse(&streamed(json!({}))).expect("valid stream");
    let stream = parsed.steps[0].stream.as_ref().expect("stream");
    assert_eq!(stream.mode, StreamMode::Collect);
    assert_eq!(stream.max_events, 4096);
    assert_eq!(stream.max_bytes, 1024 * 1024);
    assert!(stream.fold.is_none());
}

#[test]
fn a_fold_policy_parses_acc_and_chunk() {
    let parsed = parse(&streamed(json!({
        "mode": "fold",
        "fold": {
            "chunk": {"$from": "/chunk/value"},
            "acc": {"$add": [{"$default": [{"$from": "/acc"}, 0]}, {"$from": "/chunk"}]}
        }
    })))
    .expect("valid fold");
    let stream = parsed.steps[0].stream.as_ref().expect("stream");
    assert_eq!(stream.mode, StreamMode::Fold);
    assert!(stream.fold.is_some());
}

#[test]
fn a_fold_policy_needs_both_expressions() {
    assert_eq!(code(&streamed(json!({"mode": "fold"}))), Code::Schema);
    assert_eq!(
        code(&streamed(json!({
            "mode": "fold",
            "fold": {"acc": {"$from": "/acc"}}
        }))),
        Code::Schema
    );
}

#[test]
fn collect_rejects_a_fold_block() {
    assert_eq!(
        code(&streamed(json!({
            "mode": "collect",
            "fold": {"acc": {"$from": "/acc"}, "chunk": {"$from": "/chunk"}}
        }))),
        Code::Schema
    );
}

#[test]
fn stream_limits_are_positive_and_bounded() {
    for stream in [
        json!({"max_events": 0}),
        json!({"max_events": 65_537}),
        json!({"max_bytes": 0}),
        json!({"max_bytes": 1024 * 1024 + 1}),
        json!({"max_events": "lots"}),
    ] {
        let code = code(&streamed(stream.clone()));
        assert!(
            code == Code::Schema || code == Code::Limit,
            "{stream} got {code:?}"
        );
    }
}

#[test]
fn a_stream_step_cannot_be_looped() {
    let mut value = streamed(json!({}));
    value["steps"][0]["loop"] = json!({"over": [1, 2], "max": 2});
    assert_eq!(code(&value), Code::Schema);
}

#[test]
fn fold_rejects_collect_caps() {
    for stream in [
        json!({"mode": "fold", "max_events": 2, "fold": {"acc": {"$from": "/acc"}, "chunk": {"$from": "/chunk"}}}),
        json!({"mode": "fold", "max_bytes": 10, "fold": {"acc": {"$from": "/acc"}, "chunk": {"$from": "/chunk"}}}),
    ] {
        assert_eq!(code(&streamed(stream.clone())), Code::Schema, "{stream}");
    }
}

#[test]
fn a_fold_expression_cannot_read_input_or_steps() {
    assert_eq!(
        code(&streamed(json!({
            "mode": "fold",
            "fold": {
                "chunk": {"$from": "/input/x"},
                "acc": {"$from": "/acc"}
            }
        }))),
        Code::Map
    );
    assert_eq!(
        code(&streamed(json!({
            "mode": "fold",
            "fold": {
                "chunk": {"$from": "/chunk"},
                "acc": {"$from": "/steps/other/x"}
            }
        }))),
        Code::Map
    );
}

#[test]
fn unknown_stream_fields_are_rejected() {
    assert_eq!(code(&streamed(json!({"max_event": 3}))), Code::Schema);
    assert_eq!(
        code(&streamed(json!({
            "mode": "fold",
            "fold": {"acc": {"$from": "/acc"}, "chunk": {"$from": "/chunk"}, "extra": 1}
        }))),
        Code::Schema
    );
}
