//! map 区域的子 run 与派发上下文用例（从 `frame_tests.rs` 拆出，#900）。

use crate::flow::engine::Drive;
use crate::flow::event::RunQueued;
use crate::flow::journal::JournalStore;
use crate::flow::policy::CallCache;
use crate::flow::provider::ProviderSet;
use crate::flow::run::RunStatus;
use crate::flow::runlog::RunLog;
use crate::platform::test_support::TempDir;

use serde_json::json;

use crate::flow::engine::drive;

use super::frame_tests::{catalog_with, config, doc, FakeClock, AT};
#[test]
fn a_subflow_inside_a_map_body_gets_one_child_per_item() {
    let (child, _) = doc(
        json!([{
            "id": "echo",
            "kind": "value",
            "out": {"v": {"$from": "/input/v"}}
        }]),
        json!([]),
    );
    let catalog = catalog_with("child", child);
    let (parent, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {
                "nodes": [{
                    "id": "s",
                    "kind": "subflow",
                    "flow": "child",
                    "in": {"v": {"$from": "/item"}},
                    "out": {"v": {"$from": "/reply/v"}}
                }],
                "edges": []
            }
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = RunLog::create(
        &store,
        "r-4",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: Some(json!({"items": [1, 2]})),
            params: None,
            trigger: None,
            bindings: None,
            parent: None,
        },
        AT,
    )
    .expect("run log");
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);
    env.catalog = Some(&catalog);

    let view = drive(&mut log, &parent, &plan, &mut set, &mut env).expect("run");
    assert_eq!(view.status, RunStatus::Succeeded);
    assert_eq!(view.output, Some(json!([{"v": 1}, {"v": 2}])));
    for (prefix, expected) in [("m#1", 1), ("m#2", 2)] {
        let run_id = format!("r-4.{prefix}%2Fs.1.child");
        let child = crate::flow::runlog::replay(&store, &run_id).expect(&run_id);
        assert_eq!(child.status, RunStatus::Succeeded);
        assert_eq!(child.output, Some(json!({"v": expected})));
    }
}

/// 派发上下文进 journal（#913）：map 里的 value 节点要记下 `/item` 与 `/index`，
/// 根层节点什么都不记——运行图的输入页靠它显示真实值，而不是显示时现推。
#[test]
fn a_value_node_inside_a_map_records_its_dispatch_context() {
    let (parent, plan) = doc(
        json!([{
            "id": "m",
            "kind": "region",
            "mode": "map",
            "over": {"$from": "/input/items"},
            "body": {
                "nodes": [{"id": "v", "kind": "value", "out": {"v": {"$from": "/item"}}}],
                "edges": []
            }
        }]),
        json!([]),
    );
    let dir = TempDir::new();
    let store = JournalStore::new(&dir.0, config());
    let mut log = RunLog::create(
        &store,
        "r-ctx",
        RunQueued {
            flow: "demo".into(),
            version: "1.0.0".into(),
            input: Some(json!({"items": ["a", "b"]})),
            params: None,
            trigger: None,
            bindings: None,
            parent: None,
        },
        AT,
    )
    .expect("run log");
    let mut set = ProviderSet::new();
    let mut clock = FakeClock::new(AT);
    let mut cache = CallCache::new();
    let mut env = Drive::new(&mut clock, &mut cache);

    drive(&mut log, &parent, &plan, &mut set, &mut env).expect("run");
    let view = crate::flow::runlog::replay(&store, "r-ctx").expect("view");
    // `/index` 是表达式里那个 0 起的序号（与 map 的语义一致），帧号另算。
    for (node, item, index) in [("m#1/v", "a", 0), ("m#2/v", "b", 1)] {
        let seen = view.nodes.get(node).expect(node);
        assert_eq!(
            seen.frame,
            Some(json!({"item": item, "index": index})),
            "{node} 的派发上下文"
        );
    }
    // 根层的区域节点自身没有上下文：不写空对象。
    assert!(view.nodes["m"].frame.is_none());
}
