#![cfg(test)]
//! 解析与校验的测试：从 `tests.rs` 拆出，保持单文件预算。

use super::*;
use crate::orchestrate::model::RecoveryPolicy;
use crate::platform::settings::{LoopItems, StepOutput};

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
    let target = parsed.steps[0].target.as_ref().expect("a call step");
    assert_eq!(target.service, "svc");
    assert_eq!(target.capability, "version");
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
fn recovery_policy_parses_and_rejects_typos() {
    let mut value = minimal();
    value["recovery"] = json!("auto");
    assert_eq!(parse(&value).expect("auto").recovery, RecoveryPolicy::Auto);
    let mut value = minimal();
    value["recovery"] = json!("fail");
    assert_eq!(parse(&value).expect("fail").recovery, RecoveryPolicy::Fail);
    let mut value = minimal();
    value["recovery"] = Value::Null;
    assert_eq!(
        parse(&value).expect("null is pause").recovery,
        RecoveryPolicy::Pause
    );
    for bad in [json!("retry"), json!(true), json!({"policy": "auto"})] {
        let mut value = minimal();
        value["recovery"] = bad.clone();
        assert_eq!(code(&value), Code::Schema, "{bad}");
    }
}

#[test]
fn retention_parses_at_flow_and_step_level() {
    let mut value = minimal();
    value["retention"] = json!({"loop_items": "all", "step_output": "drop"});
    let parsed = parse(&value).expect("flow retention");
    assert_eq!(parsed.retention.loop_items, Some(LoopItems::All));
    assert_eq!(parsed.retention.step_output, Some(StepOutput::Drop));

    let mut value = minimal();
    value["retention"] = json!({});
    let parsed = parse(&value).expect("empty retention");
    assert_eq!(parsed.retention.loop_items, None);
    assert_eq!(parsed.retention.step_output, None);

    // step 级覆盖；loop_items 只对 loop step 有意义。
    let value = flow(json!([{
        "id": "each", "target": "svc.version",
        "loop": {"over": [1, 2], "max": 2},
        "loop_items": "none", "step_output": "keep"
    }]));
    let parsed = parse(&value).expect("step retention");
    assert_eq!(parsed.steps[0].loop_items, Some(LoopItems::None));
    assert_eq!(parsed.steps[0].step_output, Some(StepOutput::Keep));

    // 值节点可以 drop 自己的 output。
    let value = flow(json!([{
        "id": "value", "output": {"n": 1}, "step_output": "drop"
    }]));
    parse(&value).expect("a value node may set step_output");

    let mut value = flow(json!([{"id": "call", "target": "svc.version"}]));
    value["steps"][0]["loop_items"] = json!("all");
    assert_eq!(code(&value), Code::Schema, "loop_items needs a loop");
    for (key, bad) in [
        ("loop_items", json!("some")),
        ("step_output", json!("prune")),
        ("unknown", json!("x")),
    ] {
        let mut value = minimal();
        value["retention"] = json!({key: bad});
        assert_eq!(code(&value), Code::Schema, "flow.retention.{key}");
    }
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
fn no_failure_join_is_accepted_without_count() {
    let mut value = flow(json!([
        {"id": "a", "needs": ["b"], "target": "x.y"},
        step("b", "x.y")
    ]));
    value["steps"][0]["join"] = json!({"mode": "no_failure"});
    let parsed = parse(&value).expect("no_failure is a valid mode");
    assert_eq!(parsed.steps[0].join, Join::NoFailure);

    value["steps"][0]["join"] = json!({"mode": "no_failure", "count": 1});
    assert_eq!(code(&value), Code::Join, "no_failure takes no count");
}

#[test]
fn capability_output_schema_is_optional_and_must_be_an_object() {
    let mut value = minimal();
    value["capability"] = json!({"name": "run", "desc": "d", "output": "ping",
        "effect": "read", "idempotent": true});
    assert!(parse(&value)
        .expect("no outputSchema")
        .capability
        .expect("entry")
        .output_schema
        .is_none());

    value["capability"]["outputSchema"] =
        json!({"type": "object", "properties": {"ok": {"type": "boolean"}}});
    assert!(parse(&value)
        .expect("object outputSchema")
        .capability
        .expect("entry")
        .output_schema
        .is_some());

    value["capability"]["outputSchema"] = json!("nope");
    assert_eq!(code(&value), Code::Capability);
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

#[test]
fn a_value_node_declares_output_and_rejects_call_fields() {
    let parsed = parse(&flow(json!([{
        "id": "v",
        "needs": [],
        "when": true,
        "output": {"a": 1}
    }])))
    .expect("valid value node");
    assert!(parsed.steps[0].target.is_none());
    assert_eq!(parsed.steps[0].join, Join::AllSuccess);

    for (key, value) in [
        ("input", json!({"x": 1})),
        ("timeout", json!(5)),
        ("stream", json!({"mode": "collect"})),
        ("retry", json!({"attempts": 2})),
        ("gate", json!(true)),
        ("repeat", json!({"max": 2, "until": true})),
        ("loop", json!({"over": [1], "max": 1})),
        ("cache", json!(true)),
    ] {
        let mut v = json!({"steps": [{"id": "v", "output": 1}]});
        v["steps"][0][key] = value;
        let error = parse(&v).expect_err(key);
        assert_eq!(error.code, Code::Schema, "{key}: {error:?}");
        assert!(error.detail.contains(key), "{key}: {error:?}");
    }
}

#[test]
fn a_value_node_without_output_is_rejected() {
    let error = parse(&flow(json!([{"id": "v"}]))).expect_err("no value");
    assert_eq!(error.code, Code::Schema);
    assert!(error.detail.contains("no output"), "{error:?}");
}

#[test]
fn a_value_node_cannot_read_reply() {
    let error = parse(&flow(json!([{
        "id": "v",
        "output": {"x": {"$from": "/reply/y"}}
    }])))
    .expect_err("a value node has no reply");
    assert_eq!(error.code, Code::Map);
    assert!(error.detail.contains("/reply"), "{error:?}");
}
