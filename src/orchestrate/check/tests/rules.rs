#![cfg(test)]
//! 触发器、store 与流的校验测试：从 `parse.rs` 再拆一块，保持 700 行上限。

use super::*;
#[test]
fn triggers_parse_interval_and_cron() {
    let value = json!({
        "steps": [step("ping", "svc.version")],
        "triggers": [
            {"id": "every-minute", "kind": "interval", "every_secs": 60},
            {"id": "nightly", "kind": "cron", "expr": "0 0 2 * * *", "tz": "+08:00"}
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
        json!({"id": "t", "kind": "cron", "expr": "* * * * *"}),
        json!({"id": "t", "kind": "cron", "expr": "* * * * * * *"}),
        json!({"id": "t", "kind": "cron", "expr": "60 * * * * *"}),
        json!({"id": "t", "kind": "cron", "expr": "* 60 * * * *"}),
        json!({"id": "t", "kind": "cron", "expr": "* * 24 * * *"}),
        json!({"id": "t", "kind": "cron", "expr": "0 0 0 30 2 *"}),
        json!({"id": "t", "kind": "cron", "expr": "0 0 2 * * *", "tz": "+15:00"}),
        json!({"id": "t", "kind": "cron", "expr": "0 0 2 * * *", "tz": "Asia/Shanghai"}),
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
fn a_five_field_or_unknown_macro_is_a_trigger_error() {
    for expr in ["0 0 * * *", "@reboot"] {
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
