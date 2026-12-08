//! `flow.targets` 的分类口径（#513）：声明值、内置 `builtin`、未声明 `other`。
//!
//! 从 `daemon/tests/flow.rs` 拆出来：那个文件是外置测试文件，整份都算生产行，
//! 已经贴着 700 行的预算。

#![cfg(feature = "flow")]

use super::*;

#[test]
fn flow_targets_lists_callable_capabilities() {
    // 声明了分类的插件与没声明的那条并排出现，投影口径一眼可比（#513）。
    let mut declared = plugin("stream", &["push", "status"]);
    declared.category = Some("network".into());
    let (mut daemon, _dir) = daemon_with_settings(
        registry(vec![declared, streaming_plugin("sse")]),
        Default::default(),
    );

    let listed = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.targets",
        json!({}),
    );
    let rows = listed["result"]["targets"].as_array().expect("targets");
    // #636: the listing also carries every `svcd.*` management tool; this test
    // is about the registry projection, so keep those rows out of the count.
    let rows: Vec<&Value> = rows.iter().filter(|row| row["service"] != "svcd").collect();
    assert_eq!(rows.len(), 3, "{listed}");
    let push = rows
        .iter()
        .find(|row| row["capability"] == "push")
        .expect("push");
    assert_eq!(push["service"], "stream");
    assert_eq!(push["kind"], "plugin");
    assert_eq!(push["effect"], "write");
    assert_eq!(push["idempotent"], false);
    assert_eq!(push["stream"], false);
    assert_eq!(push["category"], "network", "{push}");
    assert!(
        push["version"]
            .as_str()
            .is_some_and(|version| !version.is_empty()),
        "{push}"
    );
    assert!(
        push["major"].as_u64().is_some_and(|major| {
            push["version"]
                .as_str()
                .and_then(|version| version.split('.').next())
                .and_then(|part| part.parse::<u64>().ok())
                == Some(major)
        }),
        "{push}"
    );
    assert!(push["inputSchema"].is_object(), "{push}");

    let events = rows
        .iter()
        .find(|row| row["capability"] == "events")
        .expect("events");
    assert_eq!(events["service"], "sse");
    assert_eq!(events["category"], "other", "{events}");
    assert_eq!(events["stream"], true, "{events}");

    let filtered = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.targets",
        json!({"service": "stream"}),
    );
    assert_eq!(filtered["result"]["targets"].as_array().unwrap().len(), 2);
    let none = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.targets",
        json!({"service": "nope"}),
    );
    assert_eq!(none["result"]["targets"], json!([]));
}

#[test]
fn builtin_target_rows_are_categorized_as_builtin() {
    let registry =
        crate::kernel::registry::Registry::with_builtin(&crate::platform::limits::test_default());
    let (mut daemon, _dir) = daemon_with_settings(registry, Default::default());
    let listed = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.targets",
        json!({}),
    );
    let rows = listed["result"]["targets"].as_array().expect("targets");
    for service in ["file", "script", "url", "svc"] {
        let row = rows
            .iter()
            .find(|row| row["service"] == service)
            .unwrap_or_else(|| panic!("{service} rows: {listed}"));
        assert_eq!(row["category"], "builtin", "{service}: {row}");
    }
}
