//! 表达式求值的单元测试。

use super::*;
use serde_json::json;

static NO_PARAMS: Value = Value::Null;
static NO_CONSTS: BTreeMap<String, Value> = BTreeMap::new();

fn scope<'a>(
    input: &'a Value,
    nodes: &'a BTreeMap<String, Value>,
    reply: Option<&'a Value>,
) -> Scope<'a> {
    Scope {
        run_id: None,
        input,
        params: &NO_PARAMS,
        consts: &NO_CONSTS,
        nodes,
        reply,
        item: None,
        index: None,
        state: None,
        frame: None,
        result: None,
        child: None,
        acc: None,
        chunk: None,
    }
}

fn run(value: Value, input: &Value) -> Result<Value, EvalError> {
    let nodes = BTreeMap::new();
    let expr = Expr::parse(&value).expect("expr");
    eval(&expr, &scope(input, &nodes, None))
}

#[test]
fn scalars_arrays_and_objects_evaluate_structurally() {
    assert_eq!(
        run(json!({"a": [1, {"b": true}]}), &json!({})),
        Ok(json!({"a": [1, {"b": true}]}))
    );
}

#[test]
fn from_reads_input_and_nodes_out() {
    let nodes = BTreeMap::from([(
        "fetch".to_string(),
        serde_json::json!({"out": {"body": "ok"}}),
    )]);
    let input = json!({"url": "https://example"});
    let expr = Expr::parse(
        &json!({"u": {"$from": "/input/url"}, "b": {"$from": "/nodes/fetch/out/body"}}),
    )
    .expect("expr");
    let value = eval(&expr, &scope(&input, &nodes, None)).expect("value");
    assert_eq!(value, json!({"u": "https://example", "b": "ok"}));
}

#[test]
fn reply_is_only_visible_when_in_scope() {
    let input = json!({});
    let nodes = BTreeMap::new();
    let expr = Expr::parse(&json!({"$from": "/reply/body"})).expect("expr");
    assert!(eval(&expr, &scope(&input, &nodes, None)).is_err());
    let reply = json!({"body": "ok"});
    let value = eval(&expr, &scope(&input, &nodes, Some(&reply))).expect("value");
    assert_eq!(value, json!("ok"));
}

#[test]
fn exist_and_default_catch_missing_paths() {
    assert_eq!(
        run(json!({"$exists": "/input/missing"}), &json!({})),
        Ok(json!(false))
    );
    assert_eq!(
        run(
            json!({"$default": [{"$from": "/input/missing"}, "fb"]}),
            &json!({})
        ),
        Ok(json!("fb"))
    );
    assert_eq!(
        run(
            json!({"$default": [{"$from": "/input/x"}, "fb"]}),
            &json!({"x": 1})
        ),
        Ok(json!(1))
    );
}

#[test]
fn comparison_and_logic_are_strict() {
    assert_eq!(run(json!({"$eq": [1, 1.0]}), &json!({})), Ok(json!(true)));
    assert_eq!(
        run(
            json!({"$and": [{"$eq": [1, 1]}, {"$gt": ["b", "a"]}]}),
            &json!({})
        ),
        Ok(json!(true))
    );
    assert!(run(json!({"$and": [true, 1]}), &json!({})).is_err());
    assert!(run(json!({"$gt": [1, "a"]}), &json!({})).is_err());
}

#[test]
fn if_is_lazy_and_needs_a_boolean_condition() {
    assert_eq!(
        run(
            json!({"$if": [true, 1, {"$from": "/input/none"}]}),
            &json!({})
        ),
        Ok(json!(1))
    );
    assert!(run(json!({"$if": [1, 1, 2]}), &json!({})).is_err());
}

#[test]
fn arithmetic_and_len_work_on_their_types() {
    assert_eq!(run(json!({"$add": [1, 2]}), &json!({})), Ok(json!(3)));
    assert!(run(json!({"$div": [1, 0]}), &json!({})).is_err());
    assert_eq!(run(json!({"$len": [1, 2, 3]}), &json!({})), Ok(json!(3)));
    assert_eq!(run(json!({"$len": "abc"}), &json!({})), Ok(json!(3)));
}

#[test]
fn pointers_unescape_json_pointer_tokens() {
    let input = json!({"a/b": {"~x": 1}});
    assert_eq!(
        run(json!({"$from": "/input/a~1b/~0x"}), &input),
        Ok(json!(1))
    );
}

#[test]
fn collection_operators_cover_the_v1_shapes() {
    let input = json!({"items": [{"n": 1}, {"n": 2}, {"n": 3}]});
    assert_eq!(
        run(
            json!({"$map": [{"$from": "/input/items"}, {"$from": "/item/n"}]}),
            &input
        ),
        Ok(json!([1, 2, 3]))
    );
    assert_eq!(
        run(
            json!({"$filter": [{"$from": "/input/items"}, {"$gt": [{"$from": "/item/n"}, 1]}]}),
            &input
        ),
        Ok(json!([{"n": 2}, {"n": 3}]))
    );
    assert_eq!(
        run(
            json!({"$reduce": [{"$from": "/input/items"}, 0,
                {"$add": [{"$from": "/acc"}, {"$from": "/item/n"}]}]}),
            &input
        ),
        Ok(json!(6))
    );
    assert_eq!(
        run(json!({"$map": [[10, 20], {"$from": "/index"}]}), &json!({})),
        Ok(json!([0, 1]))
    );
    assert_eq!(
        run(json!({"$flatten": [[1, 2], [3]]}), &json!({})),
        Ok(json!([1, 2, 3]))
    );
    assert_eq!(
        run(json!({"$join": [["a", "b"], "-"]}), &json!({})),
        Ok(json!("a-b"))
    );
    assert_eq!(
        run(json!({"$concat": ["a", "b"]}), &json!({})),
        Ok(json!("ab"))
    );
    assert!(run(json!({"$filter": [[1], 1]}), &json!({})).is_err());
    assert!(run(json!({"$map": [1, {"$from": "/item"}]}), &json!({})).is_err());
}

#[test]
fn split_cuts_text_on_a_non_empty_separator() {
    assert_eq!(
        run(json!({"$split": ["a\nb\n", "\n"]}), &json!({})),
        Ok(json!(["a", "b", ""]))
    );
    assert_eq!(
        run(
            json!({"$split": [{"$from": "/input/text"}, ","]}),
            &json!({"text": "1,2,3"})
        ),
        Ok(json!(["1", "2", "3"]))
    );
    assert!(run(json!({"$split": ["abc", ""]}), &json!({})).is_err());
    assert!(run(json!({"$split": [1, ","]}), &json!({})).is_err());
    assert!(run(json!({"$split": ["abc", 1]}), &json!({})).is_err());
    assert!(Expr::parse(&json!({"$split": ["a"]})).is_err());
}

#[test]
fn number_passes_numbers_and_parses_numeric_text() {
    assert_eq!(run(json!({"$number": "12"}), &json!({})), Ok(json!(12)));
    assert_eq!(run(json!({"$number": " -3 "}), &json!({})), Ok(json!(-3)));
    assert_eq!(run(json!({"$number": "3.5"}), &json!({})), Ok(json!(3.5)));
    assert_eq!(run(json!({"$number": 7}), &json!({})), Ok(json!(7)));
    assert!(run(json!({"$number": "abc"}), &json!({})).is_err());
    assert!(run(json!({"$number": "1x"}), &json!({})).is_err());
    assert!(run(json!({"$number": "NaN"}), &json!({})).is_err());
    assert!(run(json!({"$number": true}), &json!({})).is_err());
}

#[test]
fn limits_come_from_the_caller_defaulting_to_the_documented_values() {
    let input = json!({});
    let nodes = BTreeMap::new();
    let scope = scope(&input, &nodes, None);
    assert_eq!(
        Limits::default(),
        Limits {
            max_ops: 100_000,
            max_collection_items: 1000,
            max_reduce_bytes: 1024 * 1024,
        }
    );
    // 默认值与 settings 是同一份常量：改一处不会让两边分叉。
    assert_eq!(
        Limits::default(),
        crate::platform::settings::EvalSettings::default().into()
    );

    // 集合上限：默认 1000 项挡住 1001 项的 $map，调高后放行。
    let items: Vec<Value> = (0..1001).map(Value::from).collect();
    let expression = Expr::parse(&json!({"$map": [items, {"$from": "/item"}]})).expect("expr");
    let error = eval_with_limits(&expression, &scope, &Limits::default()).expect_err("limit");
    assert_eq!(error.kind, EvalErrorKind::Limit);
    let wide = Limits {
        max_collection_items: 2000,
        ..Limits::default()
    };
    assert_eq!(
        eval_with_limits(&expression, &scope, &wide).expect("wide")[1000],
        json!(1000)
    );

    // $split 的结果项数也受同一个集合上限约束。
    let split = Expr::parse(&json!({"$split": ["a,b", ","]})).expect("expr");
    let narrow = Limits {
        max_collection_items: 1,
        ..Limits::default()
    };
    let error = eval_with_limits(&split, &scope, &narrow).expect_err("split limit");
    assert_eq!(error.kind, EvalErrorKind::Limit);

    // 步数上限：默认放行的小表达式在 max_ops=3 下超限。
    let eager = Expr::parse(&json!({"$map": [[0, 1, 2], {"$add": [{"$from": "/item"}, 1]}]}))
        .expect("expr");
    let tiny = Limits {
        max_ops: 3,
        ..Limits::default()
    };
    let error = eval_with_limits(&eager, &scope, &tiny).expect_err("ops limit");
    assert_eq!(error.kind, EvalErrorKind::Limit);

    // $reduce 累加器字节上限：默认 1 MiB 放行，收紧到 4 字节后失败。
    let reduce = Expr::parse(&json!({"$reduce": [[1], "seed",
        {"$concat": [{"$from": "/acc"}, "xxxxxxxx"]}]}))
    .expect("expr");
    assert!(eval_with_limits(&reduce, &scope, &Limits::default()).is_ok());
    let narrow = Limits {
        max_reduce_bytes: 4,
        ..Limits::default()
    };
    let error = eval_with_limits(&reduce, &scope, &narrow).expect_err("reduce limit");
    assert_eq!(error.kind, EvalErrorKind::Limit);
}

#[test]
fn split_stops_at_the_limit_without_collecting_every_slice() {
    // 超长文本 + 很小的集合上限：实现必须在切到第 max+1 项时就失败，而不是
    // 先 collect 全部切片（这里会有 40 万项）再判断。
    let text = "1,".repeat(400_000);
    let expression = Expr::parse(&json!({"$split": [text, ","]})).expect("expr");
    let input = json!({});
    let nodes = BTreeMap::new();
    let scope = scope(&input, &nodes, None);
    let narrow = Limits {
        max_collection_items: 10,
        ..Limits::default()
    };
    let error = eval_with_limits(&expression, &scope, &narrow).expect_err("split limit");
    assert_eq!(error.kind, EvalErrorKind::Limit);
}

#[test]
fn unknown_operators_are_rejected_at_parse_time() {
    assert!(Expr::parse(&json!({"$nope": [1]}))
        .expect_err("unknown")
        .detail
        .contains("未知算子"));
    assert!(Expr::parse(&json!({"$from": "input/x"})).is_err());
}
