#![cfg(test)]
//! 运行时的帧预算与档位边界（#833 从 `tests.rs` 拆出）：本机管理帧内联上限、
//! edge 档按实际节点数拒绝文档、edge 档钳制递归深度。共同的 `Harness` 脚手架由
//! `tests.rs` 以 `pub(super)` 提供。

use serde_json::json;

use crate::flow::run::RunStatus;
use crate::platform::settings::Settings;

use super::tests::Harness;

/// #814：128 个节点各带 15 KiB 输出时，run 视图不能超过本机管理帧。
///
/// 内联输出是视图的一部分；pc 档允许的内联上限 × 节点数会远超 1 MiB。
/// 投影按总预算把超出的输出转成 blob，视图因此有界，值仍能从 blob 读回。
#[test]
fn a_big_run_view_stays_inside_the_local_frame() {
    use crate::wire::message::ipc::LOCAL_FRAME_MAX;

    // 编译期不变量：内联输出与 preview 的预算之和必须留在本机管理帧内。
    // 放在 const 里求值，避免运行时断言恒为真被 clippy 判成常量断言。
    const _: () = assert!(
        crate::flow::run::VIEW_INLINE_BUDGET_BYTES + crate::flow::run::VIEW_PREVIEW_BUDGET_BYTES
            < LOCAL_FRAME_MAX
    );

    let mut harness = Harness::with_settings(Settings {
        // pc 档的上限正好是 128 个节点（#815 起加载期按实际节点数强制）。
        profile: Some(crate::platform::profile::DeploymentProfile::Pc),
        flow_output_inline_bytes: Some(16 * 1024),
        ..Settings::default()
    });
    let nodes: Vec<serde_json::Value> = (0..128)
        .map(|i| {
            json!({
                "id": format!("n{i}"),
                "kind": "value",
                "out": {"i": i, "pad": "x".repeat(15 * 1024)},
            })
        })
        .collect();
    let edges: Vec<serde_json::Value> = (1..128)
        .map(|i| json!({"from": format!("n{}", i - 1), "to": format!("n{i}")}))
        .collect();
    let doc = json!({
        "ir": "flow/2.0",
        "id": "big-view",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": nodes, "edges": edges},
    });

    let run = harness.start(doc, json!({}));
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Succeeded, "{view:?}");

    let bytes = serde_json::to_vec(&view).expect("视图可序列化");
    assert!(
        bytes.len() <= LOCAL_FRAME_MAX,
        "run 视图 {} 字节，超过本机管理帧 {} 字节",
        bytes.len(),
        LOCAL_FRAME_MAX
    );
    assert!(
        view.nodes.values().any(|node| node.blob.is_some()),
        "超出总预算的内联输出应转成 blob"
    );
    // 裁剪不能丢数据：每个节点的输出都能读回完整值。
    for (id, node) in &view.nodes {
        let resolved =
            crate::flow::runlog::resolved_node_output(&harness.runtime.journal, &run, node)
                .unwrap_or_else(|error| panic!("节点 {id} 的输出读不回来：{error}"));
        assert_eq!(
            resolved.get("i").and_then(serde_json::Value::as_u64),
            id.strip_prefix('n').and_then(|n| n.parse::<u64>().ok()),
            "节点 {id} 的输出内容不对"
        );
    }

    // 列表是 roster：不带节点表、输入与输出，整页留在管理帧内。
    let rows = harness.runtime.runs(None, 50);
    let row = rows
        .iter()
        .find(|row| row.run_id == run)
        .expect("run 应在列表里");
    assert!(row.nodes.is_empty(), "列表投影不应带节点表");
    assert!(row.input.is_none(), "列表投影不应带输入");
    assert!(row.params.is_none(), "列表投影不应带参数");
    assert!(
        serde_json::to_vec(&rows).expect("列表可序列化").len() <= LOCAL_FRAME_MAX,
        "列表投影超过本机管理帧"
    );
}

/// #815：edge 档按实际节点数拒绝文档，不看它有没有声明 limits。
#[test]
fn the_edge_profile_rejects_a_document_over_the_node_cap() {
    let mut harness = Harness::with_settings(Settings {
        profile: Some(crate::platform::profile::DeploymentProfile::Edge),
        ..Settings::default()
    });
    let nodes: Vec<serde_json::Value> = (0..65)
        .map(|i| json!({"id": format!("n{i}"), "kind": "value", "out": {}}))
        .collect();
    let doc = json!({
        "ir": "flow/2.0",
        "id": "too-big",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {"nodes": nodes, "edges": []}
    });
    let error = harness
        .start_result(doc, json!({}))
        .expect_err("65 个节点在 edge 档应被拒绝");
    let detail = error.to_string();
    assert!(detail.contains("flow.limit.nodes"), "{detail}");
    assert!(detail.contains("65") && detail.contains("64"), "{detail}");
}

/// #815：edge 档把递归深度夹到 8，文档声明的 32 不生效。
#[test]
fn the_edge_profile_clamps_recursion_depth() {
    let mut harness = Harness::with_settings(Settings {
        profile: Some(crate::platform::profile::DeploymentProfile::Edge),
        ..Settings::default()
    });
    let doc = json!({
        "ir": "flow/2.0",
        "id": "deep",
        "version": "1.0.0",
        "contract": {},
        "interface": {},
        "graph": {
            "nodes": [{
                "id": "sum",
                "kind": "recursion",
                "mode": "recurse",
                "in": {"n": 12},
                "base": {"$le": [{"$from": "/frame/input/n"}, 0]},
                "base_out": {"$from": "/frame/input/n"},
                "next": {"n": {"$add": [{"$from": "/frame/input/n"}, -1]}},
                "combine": {"$add": [{"$from": "/frame/input/n"}, {"$from": "/child/out"}]},
                "measure": {"$from": "/frame/input/n"},
                "max_depth": 32,
                "max_calls": 1000,
                "body": {"nodes": [{"id": "hold", "kind": "value", "out": {}}], "edges": []}
            }],
            "edges": [{"from": "sum", "to": "sum"}]
        }
    });
    let run = harness.start(doc, json!({}));
    let view = harness.terminal(&run);
    assert_eq!(view.status, RunStatus::Failed, "{view:?}");
    let error = view.error.expect("失败要有 error");
    assert_eq!(error.class, "limit");
    assert!(
        error.detail.contains("max_depth=8"),
        "深度要夹到 edge 的 8：{}",
        error.detail
    );
}
