#![cfg(test)]
//! Evaluation tests against 488's semantics table. Public seam only:
//! `evaluate` 与带 run 级预算的 `evaluate_in`，都跑在解析后的 AST 上。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use super::*;
use crate::orchestrate::check::{budget::Budget, expr::parse as parse_expr, scope};

/// 把测试里的步骤表包成求值用的查找闭包（生产侧由 `ActiveRun` 提供）。
fn lookup_views<'v, 's: 'v>(
    steps: &'v BTreeMap<String, StepView<'s>>,
) -> impl Fn(&str) -> Option<StepView<'v>> + 'v {
    move |id| {
        steps.get(id).map(|view| StepView {
            state: view.state,
            class: view.class,
            output: view.output,
        })
    }
}

fn expression(
    value: Value,
    consts: &BTreeMap<String, Value>,
    ancestors: &BTreeSet<String>,
    reply: bool,
    item: bool,
) -> Expr {
    let scope = scope::Scope {
        steps: ancestors,
        consts,
        reply,
        item,
        acc: false,
        chunk: false,
        run: false,
    };
    let mut budget = Budget::expression();
    parse_expr(&value, &scope, &mut budget).expect("expression must parse")
}

fn evaluate_with(
    value: Value,
    input: &Value,
    consts: &BTreeMap<String, Value>,
    reply: Option<&Value>,
    item: Option<&Value>,
    index: Option<usize>,
) -> Result<Value, EvalError> {
    evaluate_parsed(value, input, consts, reply, item, index, None)
}

/// 带 run 级预算的求值（#604）。
fn evaluate_work(
    value: Value,
    input: &Value,
    work: &Cell<EvalWork>,
    caps: EvalCaps,
) -> Result<Value, EvalError> {
    let consts = BTreeMap::new();
    evaluate_parsed(value, input, &consts, None, None, None, Some((work, caps)))
}

fn evaluate_parsed(
    value: Value,
    input: &Value,
    consts: &BTreeMap<String, Value>,
    reply: Option<&Value>,
    item: Option<&Value>,
    index: Option<usize>,
    work: Option<(&Cell<EvalWork>, EvalCaps)>,
) -> Result<Value, EvalError> {
    let ancestors = BTreeSet::new();
    let parsed = expression(value, consts, &ancestors, reply.is_some(), item.is_some());
    let scope = Scope {
        input,
        consts,
        steps: &empty_step_lookup,
        run: None,
        reply,
        item,
        index,
        acc: None,
        chunk: None,
    };
    match work {
        Some((work, caps)) => evaluate_in(&parsed, &scope, work, caps),
        None => evaluate(&parsed, &scope),
    }
}

fn ok(value: Value) -> Value {
    let consts = BTreeMap::new();
    evaluate_with(value, &Value::Null, &consts, None, None, None).expect("evaluation")
}

fn with_input(value: Value, input: Value) -> Result<Value, EvalError> {
    let consts = BTreeMap::new();
    evaluate_with(value, &input, &consts, None, None, None)
}

fn err(value: Value) -> EvalError {
    let consts = BTreeMap::new();
    evaluate_with(value, &Value::Null, &consts, None, None, None).expect_err("evaluation must fail")
}

#[test]
fn literal_trees_construct_themselves_and_references_are_joined_in() {
    let input = json!({"x": 7, "list": [10, 20]});
    let value = with_input(
        json!({"a": [1, {"$from": "/input/x"}], "b": {"$from": "/input/list/1"}}),
        input,
    )
    .expect("eval");
    assert_eq!(value, json!({"a": [1, 7], "b": 20}));
}

#[test]
fn a_missing_path_is_hard_except_under_exists() {
    assert_eq!(
        err(json!({"$from": "/input/nope"})).kind,
        EvalErrorKind::MissingPath
    );
    assert_eq!(ok(json!({"$exists": "/input/nope"})), json!(false));
    assert_eq!(
        with_input(json!({"$exists": "/input/x"}), json!({"x": 1})).unwrap(),
        json!(true)
    );
    // A path through a scalar is "does not exist", not a type error.
    assert_eq!(
        with_input(json!({"$exists": "/input/x/y"}), json!({"x": 1})).unwrap(),
        json!(false)
    );
}

#[test]
fn equality_normalizes_numbers_and_walks_containers() {
    let cases = [
        (json!({"$eq": [1, 1.0]}), true),
        (
            json!({"$eq": [{"a": 1, "b": [2]}, {"b": [2], "a": 1.0}]}),
            true,
        ),
        (json!({"$ne": [1, 2]}), true),
        (json!({"$eq": [null, null]}), true),
        (json!({"$eq": ["1", 1]}), false),
    ];
    for (expression, want) in cases {
        assert_eq!(ok(expression.clone()), json!(want), "{expression}");
    }
}

#[test]
fn ordering_accepts_numbers_or_strings_but_not_a_mix() {
    assert_eq!(ok(json!({"$lt": [1, 2]})), json!(true));
    assert_eq!(ok(json!({"$ge": ["b", "a"]})), json!(true));
    let input = json!({"n": 1, "s": "a"});
    let error = with_input(
        json!({"$gt": [{"$from": "/input/n"}, {"$from": "/input/s"}]}),
        input,
    )
    .expect_err("mixed types");
    assert_eq!(error.kind, EvalErrorKind::TypeMismatch);
}

#[test]
fn membership_follows_the_488_order_and_types() {
    assert_eq!(ok(json!({"$in": [2, [1, 2, 3]]})), json!(true));
    assert_eq!(ok(json!({"$in": ["ell", "hello"]})), json!(true));
    assert_eq!(ok(json!({"$contains": [[1, 2], 2]})), json!(true));
    assert_eq!(ok(json!({"$contains": ["hello", "ell"]})), json!(true));
    assert_eq!(ok(json!({"$starts_with": ["hello", "he"]})), json!(true));
    assert_eq!(ok(json!({"$ends_with": ["hello", "lo"]})), json!(true));
    let input = json!({"n": 1, "text": "hello"});
    assert_eq!(
        with_input(
            json!({"$contains": [{"$from": "/input/text"}, {"$from": "/input/n"}]}),
            input.clone()
        )
        .expect_err("string needle")
        .kind,
        EvalErrorKind::TypeMismatch
    );
    assert_eq!(
        with_input(json!({"$starts_with": [{"$from": "/input/n"}, "1"]}), input)
            .expect_err("number haystack")
            .kind,
        EvalErrorKind::TypeMismatch
    );
}

#[test]
fn len_counts_unicode_scalars_and_array_items() {
    let input = json!({"text": "héllo", "emoji": "😀", "list": [1, 2, 3], "n": 3});
    let value = with_input(
        json!({
            "text": {"$len": {"$from": "/input/text"}},
            "emoji": {"$len": {"$from": "/input/emoji"}},
            "list": {"$len": {"$from": "/input/list"}}
        }),
        input.clone(),
    )
    .expect("eval");
    assert_eq!(value, json!({"text": 5, "emoji": 1, "list": 3}));
    assert_eq!(
        with_input(json!({"$len": {"$from": "/input/n"}}), input)
            .expect_err("number length")
            .kind,
        EvalErrorKind::TypeMismatch
    );
}

#[test]
fn and_or_short_circuit_but_still_require_booleans() {
    assert_eq!(
        ok(json!({"$or": [true, {"$from": "/input/missing"}]})),
        json!(true)
    );
    assert_eq!(
        ok(json!({"$and": [false, {"$from": "/input/missing"}]})),
        json!(false)
    );
    assert_eq!(ok(json!({"$not": true})), json!(false));
    let input = json!({"n": 1});
    assert_eq!(
        with_input(json!({"$not": {"$from": "/input/n"}}), input.clone())
            .expect_err("number not")
            .kind,
        EvalErrorKind::TypeMismatch
    );
    assert_eq!(
        with_input(json!({"$and": [true, {"$from": "/input/n"}]}), input)
            .expect_err("number and")
            .kind,
        EvalErrorKind::TypeMismatch
    );
}

#[test]
fn arithmetic_is_strict_numbers_and_refuses_division_by_zero() {
    assert_eq!(ok(json!({"$add": [1, 2]})), json!(3));
    assert_eq!(ok(json!({"$sub": [1, 2]})), json!(-1));
    assert_eq!(ok(json!({"$mul": [2, 3]})), json!(6));
    assert_eq!(ok(json!({"$div": [6, 2]})), json!(3));
    assert_eq!(ok(json!({"$mod": [7, 2]})), json!(1));
    let input = json!({"s": "a"});
    assert_eq!(
        with_input(json!({"$add": [{"$from": "/input/s"}, 1]}), input)
            .expect_err("string add")
            .kind,
        EvalErrorKind::TypeMismatch
    );
    assert_eq!(err(json!({"$div": [1, 0]})).kind, EvalErrorKind::Evaluation);
    assert_eq!(err(json!({"$mod": [1, 0]})).kind, EvalErrorKind::Evaluation);
}

#[test]
fn if_and_default_are_lazy() {
    assert_eq!(
        ok(json!({"$if": [true, 1, {"$from": "/input/missing"}]})),
        json!(1)
    );
    assert_eq!(
        ok(json!({"$if": [false, {"$from": "/input/missing"}, 2]})),
        json!(2)
    );
    assert_eq!(
        ok(json!({"$default": [{"$from": "/input/missing"}, 9]})),
        json!(9)
    );
    // $default only catches a missing path; a type error still escapes.
    let input = json!({"s": "a"});
    assert_eq!(
        with_input(
            json!({"$default": [{"$add": [{"$from": "/input/s"}, 1]}, 9]}),
            input
        )
        .expect_err("type error escapes default")
        .kind,
        EvalErrorKind::TypeMismatch
    );
}

#[test]
fn steps_expose_status_class_and_output_by_state() {
    let consts = BTreeMap::new();
    let ancestors: BTreeSet<String> = ["ok", "bad", "skipped"]
        .into_iter()
        .map(str::to_string)
        .collect();
    let ok_output = json!({"text": "hi"});
    let mut steps: BTreeMap<String, StepView> = BTreeMap::new();
    steps.insert(
        "ok".to_string(),
        StepView {
            state: StepState::Succeeded,
            class: None,
            output: Some(&ok_output),
        },
    );
    steps.insert(
        "bad".to_string(),
        StepView {
            state: StepState::Failed,
            class: Some("timeout"),
            output: None,
        },
    );
    steps.insert(
        "skipped".to_string(),
        StepView {
            state: StepState::Skipped,
            class: None,
            output: None,
        },
    );
    let input = Value::Null;
    let lookup = lookup_views(&steps);
    let scope = Scope {
        input: &input,
        consts: &consts,
        steps: &lookup,
        run: None,
        reply: None,
        item: None,
        index: None,
        acc: None,
        chunk: None,
    };
    let evaluate = |value: Value| {
        let parsed = expression(value, &consts, &ancestors, false, false);
        super::evaluate(&parsed, &scope)
    };
    assert_eq!(
        evaluate(json!({"$from": "/steps/ok/status"})).unwrap(),
        json!("succeeded")
    );
    assert_eq!(
        evaluate(json!({"$from": "/steps/ok/output/text"})).unwrap(),
        json!("hi")
    );
    assert_eq!(
        evaluate(json!({"$from": "/steps/bad/class"})).unwrap(),
        json!("timeout")
    );
    assert_eq!(
        evaluate(json!({"$exists": "/steps/bad/output"})).unwrap(),
        json!(false)
    );
    assert_eq!(
        evaluate(json!({"$from": "/steps/skipped/status"})).unwrap(),
        json!("skipped")
    );
    assert_eq!(
        evaluate(json!({"$from": "/steps/ok/class"}))
            .unwrap_err()
            .kind,
        EvalErrorKind::MissingPath
    );
}

#[test]
fn reply_item_and_index_are_scoped_values() {
    let input = Value::Null;
    let consts = BTreeMap::new();
    let reply = json!({"x": 3});
    let item = json!({"id": "a"});
    let scope = Scope {
        input: &input,
        consts: &consts,
        steps: &empty_step_lookup,
        run: None,
        reply: Some(&reply),
        item: Some(&item),
        index: Some(4),
        acc: None,
        chunk: None,
    };
    let evaluate = |value: Value| {
        let parsed = expression(value, &consts, &BTreeSet::new(), true, true);
        super::evaluate(&parsed, &scope)
    };
    assert_eq!(evaluate(json!({"$from": "/reply/x"})).unwrap(), json!(3));
    assert_eq!(evaluate(json!({"$from": "/item/id"})).unwrap(), json!("a"));
    assert_eq!(evaluate(json!({"$from": "/index"})).unwrap(), json!(4));
    assert_eq!(evaluate(json!({"$exists": "/item"})).unwrap(), json!(true));
}

#[test]
fn array_indexes_follow_rfc_6901() {
    let input = json!({"list": [10, 20]});
    assert_eq!(
        with_input(json!({"$from": "/input/list/0"}), input.clone()).unwrap(),
        json!(10)
    );
    assert_eq!(
        with_input(json!({"$from": "/input/list/01"}), input.clone())
            .unwrap_err()
            .kind,
        EvalErrorKind::MissingPath
    );
    assert_eq!(
        with_input(json!({"$from": "/input/list/2"}), input)
            .unwrap_err()
            .kind,
        EvalErrorKind::MissingPath
    );
}

#[test]
fn constants_are_literal_values_reachable_by_pointer() {
    let mut consts = BTreeMap::new();
    consts.insert("city".to_string(), json!("shanghai"));
    consts.insert("items".to_string(), json!([1, 2]));
    let value = evaluate_with(
        json!({"a": {"$from": "/const/city"}, "b": {"$from": "/const/items/1"}}),
        &Value::Null,
        &consts,
        None,
        None,
        None,
    )
    .expect("eval");
    assert_eq!(value, json!({"a": "shanghai", "b": 2}));
}

#[test]
fn a_notification_scope_reads_run_and_guards_missing_paths() {
    let consts = BTreeMap::new();
    let ids = BTreeSet::new();
    let parse_scope = scope::Scope {
        steps: &ids,
        consts: &consts,
        reply: false,
        item: false,
        acc: false,
        chunk: false,
        run: true,
    };
    let run = json!({"id": "r-1", "state": "failed", "error": {"class": "timeout"}});
    let value = json!({
        "id": {"$from": "/run/id"},
        "class": {"$default": [{"$from": "/run/error/class"}, "none"]},
        "missing_detail": {"$default": [{"$from": "/run/error/detail"}, "none"]},
        "has_error": {"$exists": "/run/error"}
    });
    let mut budget = Budget::mapping();
    let expr = parse_expr(&value, &parse_scope, &mut budget).expect("mapping");
    let evaluated = evaluate(
        &expr,
        &Scope {
            input: &Value::Null,
            consts: &consts,
            steps: &empty_step_lookup,
            run: Some(&run),
            reply: None,
            item: None,
            index: None,
            acc: None,
            chunk: None,
        },
    )
    .expect("eval");
    assert_eq!(
        evaluated,
        json!({
            "id": "r-1",
            "class": "timeout",
            "missing_detail": "none",
            "has_error": true
        })
    );

    // Outside a notification /run is not a readable root.
    let mut budget = Budget::mapping();
    assert!(parse_expr(
        &json!({"v": {"$from": "/run/id"}}),
        &scope::Scope {
            steps: &ids,
            consts: &consts,
            reply: false,
            item: false,
            acc: false,
            chunk: false,
            run: false,
        },
        &mut budget,
    )
    .is_err());
}

#[test]
fn flatten_joins_one_level_and_keeps_order() {
    let value = json!({
        "flat": {"$flatten": [["a", "b"], [], ["c"]]},
        "dynamic": {"$flatten": [{"$from": "/input/a"}, {"$from": "/input/b"}]}
    });
    let input = json!({"a": [1, 2], "b": [3]});
    assert_eq!(
        with_input(value, input).expect("flatten"),
        json!({"flat": ["a", "b", "c"], "dynamic": [1, 2, 3]})
    );
}

#[test]
fn flatten_rejects_non_arrays_and_non_array_elements() {
    assert_eq!(
        with_input(json!({"$flatten": {"$from": "/input/x"}}), json!({"x": 3}))
            .expect_err("non-array operand")
            .kind,
        EvalErrorKind::TypeMismatch
    );
    assert_eq!(
        with_input(
            json!({"$flatten": [{"$from": "/input/x"}]}),
            json!({"x": 1})
        )
        .expect_err("non-array element")
        .kind,
        EvalErrorKind::TypeMismatch
    );
}

#[test]
fn flatten_caps_the_result() {
    let inner: Vec<Value> = (0..1001).map(|n| json!(n)).collect();
    let error = with_input(
        json!({"$flatten": [{"$from": "/input/x"}]}),
        json!({"x": inner}),
    )
    .expect_err("above the collection cap");
    assert_eq!(error.kind, EvalErrorKind::Evaluation);
}

#[test]
fn flatten_composes_with_map_and_filter() {
    // `$map`/`$filter` 的产物是「数组的数组」，`$flatten` 正好把它们摊开。
    let value = json!({
        "mapped": {"$flatten": {"$map": [
            [[1, 2], [3]],
            {"$from": "/item"}
        ]}},
        "filtered": {"$flatten": {"$filter": [
            [[1], [2, 3], []],
            {"$gt": [{"$len": {"$from": "/item"}}, 0]}
        ]}}
    });
    assert_eq!(
        ok(value),
        json!({"mapped": [1, 2, 3], "filtered": [1, 2, 3]})
    );
}

#[test]
fn map_projects_and_filter_keeps_matches() {
    let value = json!({
        "names": {"$map": [
            {"$filter": [
                [{"name": "a", "on": true}, {"name": "b", "on": false}, {"name": "c", "on": true}],
                {"$from": "/item/on"}
            ]},
            {"$from": "/item/name"}
        ]}
    });
    assert_eq!(ok(value), json!({"names": ["a", "c"]}));
}

#[test]
fn nested_maps_shadow_the_outer_item_and_map_binds_index() {
    let value = json!({
        "pairs": {"$map": [
            [[1, 2], [3]],
            {"$map": [{"$from": "/item"}, {"$add": [{"$from": "/item"}, 10]}]}
        ]},
        "indexes": {"$map": [[10, 20], {"$from": "/index"}]}
    });
    assert_eq!(
        ok(value),
        json!({"pairs": [[11, 12], [13]], "indexes": [0, 1]})
    );
}

#[test]
fn map_and_filter_reject_non_arrays_and_non_bool_predicates() {
    assert_eq!(
        with_input(
            json!({"$map": [{"$from": "/input/x"}, {"$from": "/item"}]}),
            json!({"x": 3})
        )
        .expect_err("non-array operand")
        .kind,
        EvalErrorKind::TypeMismatch
    );
    assert_eq!(
        with_input(
            json!({"$filter": [{"$from": "/input/x"}, {"$from": "/item"}]}),
            json!({"x": [1]})
        )
        .expect_err("non-bool predicate")
        .kind,
        EvalErrorKind::TypeMismatch
    );
}

#[test]
fn concat_joins_strings_and_rejects_non_strings() {
    assert_eq!(
        with_input(
            json!({"$concat": ["a", {"$from": "/input/x"}]}),
            json!({"x": "b"})
        )
        .expect("eval"),
        json!("ab")
    );
    assert_eq!(
        with_input(
            json!({"$concat": ["a", {"$from": "/input/x"}]}),
            json!({"x": 1})
        )
        .expect_err("non-string operand")
        .kind,
        EvalErrorKind::TypeMismatch
    );
}

#[test]
fn join_uses_the_separator_and_handles_empty_arrays() {
    assert_eq!(
        with_input(
            json!({"$join": [{"$from": "/input/list"}, "-"]}),
            json!({"list": ["a", "b", "c"]})
        )
        .expect("eval"),
        json!("a-b-c")
    );
    assert_eq!(
        with_input(
            json!({"$join": [{"$from": "/input/list"}, ", "]}),
            json!({"list": []})
        )
        .expect("eval"),
        json!("")
    );
    assert_eq!(
        with_input(
            json!({"$join": [{"$from": "/input/list"}, "-"]}),
            json!({"list": ["a", 2]})
        )
        .expect_err("non-string element")
        .kind,
        EvalErrorKind::TypeMismatch
    );
}

#[test]
fn reduce_folds_with_acc_item_and_index() {
    assert_eq!(
        with_input(
            json!({"$reduce": [{"$from": "/input/list"}, 0,
                {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}]}),
            json!({"list": [1, 2, 3]})
        )
        .expect("eval"),
        json!(6)
    );
    assert_eq!(
        with_input(
            json!({"$reduce": [{"$from": "/input/list"}, "",
                {"$concat": [{"$from": "/acc"}, {"$from": "/item"}]}]}),
            json!({"list": ["a", "b"]})
        )
        .expect("eval"),
        json!("ab")
    );
    assert_eq!(
        with_input(
            json!({"$reduce": [{"$from": "/input/list"}, "init",
                {"$from": "/item"}]}),
            json!({"list": []})
        )
        .expect("eval"),
        json!("init")
    );
    // 嵌套：内层的 /acc /item /index 遮蔽外层。
    assert_eq!(
        with_input(
            json!({"$reduce": [{"$from": "/input/list"}, 0,
                {"$add": [{"$from": "/acc"},
                    {"$reduce": [{"$from": "/input/list"}, 0,
                        {"$add": [{"$from": "/acc"}, {"$from": "/index"}]}]}]}]}),
            json!({"list": [1, 2]})
        )
        .expect("eval"),
        json!(2)
    );
}

#[test]
fn nested_maps_stop_at_the_scan_budget() {
    let list: Vec<Value> = (0..1000).map(|n| json!(n)).collect();
    let error = with_input(
        json!({"$map": [{"$from": "/input/list"},
            {"$map": [{"$from": "/input/list"}, {"$from": "/item"}]}]}),
        json!({"list": list}),
    )
    .expect_err("nested fan-out exceeds the scan budget");
    assert_eq!(error.kind, EvalErrorKind::Evaluation);
    assert!(
        error.detail.contains("scanned more than"),
        "{}",
        error.detail
    );
}

#[test]
fn a_computed_reduce_over_above_1000_items_is_rejected_at_runtime() {
    let list: Vec<Value> = (0..1001).map(|n| json!(n)).collect();
    let error = with_input(
        json!({"$reduce": [{"$from": "/input/list"}, 0, {"$from": "/acc"}]}),
        json!({"list": list}),
    )
    .expect_err("oversized computed over");
    assert_eq!(error.kind, EvalErrorKind::Evaluation);
    assert!(error.detail.contains("1000"), "{}", error.detail);
}

#[test]
fn reduce_checks_the_init_size_even_with_an_empty_array() {
    let big = "x".repeat(1024 * 1024 + 1);
    let error = with_input(
        json!({"$reduce": [{"$from": "/input/list"}, {"$from": "/input/big"},
            {"$from": "/acc"}]}),
        json!({"list": [], "big": big}),
    )
    .expect_err("oversized init");
    assert_eq!(error.kind, EvalErrorKind::Evaluation);
    assert!(error.detail.contains("init"), "{}", error.detail);
}

#[test]
fn reduce_reports_the_item_index_and_the_acc_ceiling() {
    let error = with_input(
        json!({"$reduce": [{"$from": "/input/list"}, 0,
            {"$add": [{"$from": "/acc"}, {"$from": "/item"}]}]}),
        json!({"list": [1, "boom"]}),
    )
    .expect_err("item error");
    assert!(error.detail.contains("item 1"), "{}", error.detail);

    let big = "x".repeat(1024 * 1024 + 1);
    let error = with_input(
        json!({"$reduce": [{"$from": "/input/list"}, "",
            {"$concat": [{"$from": "/acc"}, {"$from": "/input/big"}]}]}),
        json!({"list": [1], "big": big}),
    )
    .expect_err("acc ceiling");
    assert_eq!(error.kind, EvalErrorKind::Evaluation);
    assert!(error.detail.contains("accumulator"), "{}", error.detail);
}

#[test]
fn a_run_budget_accumulates_across_evaluations() {
    // 预算是 run 级的：同一条流的第二次求值接着第一次的账算（#604）。
    let work = Cell::new(EvalWork::default());
    let caps = EvalCaps {
        nodes: 10_000,
        walked_bytes: 10_000,
        scans: 10_000,
    };
    let input = json!({"list": ["aa", "bb"]});
    let reduce = || {
        json!({"$reduce": [{"$from": "/input/list"}, "",
               {"$concat": [{"$from": "/acc"}, {"$from": "/item"}]}]})
    };
    evaluate_work(reduce(), &input, &work, caps).expect("first evaluation");
    let first = work.get();
    assert!(first.nodes > 0, "node visits are charged");
    assert!(
        first.walked_bytes > 0,
        "the $reduce size check is charged as walked bytes"
    );

    evaluate_work(reduce(), &input, &work, caps).expect("second evaluation");
    let second = work.get();
    assert!(second.nodes > first.nodes);
    assert!(second.walked_bytes > first.walked_bytes);
}

#[test]
fn an_exhausted_node_budget_stops_the_next_evaluation() {
    let work = Cell::new(EvalWork::default());
    let caps = EvalCaps {
        nodes: 0,
        walked_bytes: 10_000,
        scans: 10_000,
    };
    let error = evaluate_work(
        json!({"$from": "/input/list"}),
        &json!({"list": [1]}),
        &work,
        caps,
    )
    .expect_err("the node budget is spent");
    assert!(error.detail.contains("expression nodes"), "{error:?}");
}

#[test]
fn an_exhausted_walk_budget_stops_the_next_reduce() {
    let work = Cell::new(EvalWork::default());
    let caps = EvalCaps {
        nodes: 10_000,
        walked_bytes: 1,
        scans: 10_000,
    };
    let error = evaluate_work(
        json!({"$reduce": [{"$from": "/input/list"}, "", {"$from": "/acc"}]}),
        &json!({"list": ["a"]}),
        &work,
        caps,
    )
    .expect_err("the walk budget is spent");
    assert!(error.detail.contains("$reduce size checks"), "{error:?}");
}

#[test]
fn an_exhausted_scan_budget_stops_the_next_evaluation() {
    let work = Cell::new(EvalWork::default());
    let caps = EvalCaps {
        nodes: 10_000,
        walked_bytes: 10_000,
        scans: 0,
    };
    let error = evaluate_work(
        json!({"$in": [1, {"$from": "/input/list"}]}),
        &json!({"list": [1]}),
        &work,
        caps,
    )
    .expect_err("the scan budget is spent");
    assert!(error.detail.contains("array items scanned"), "{error:?}");
}
