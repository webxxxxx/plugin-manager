//! `flow.get` is the read side the console definition editor uses (#536).
//!
//! Kept as a child of `flow` so the daemon flow helpers (`builtin_daemon`,
//! `definition`) stay private to the test module, and so `flow.rs` itself
//! stays within its line budget.

use super::*;

#[test]
fn flow_get_reads_the_stored_document_and_reports_an_unknown_id() {
    let (mut daemon, _dir) = builtin_daemon();
    let installed = send_on(
        &mut daemon,
        channel::Endpoint::Admin,
        "flow.upsert",
        json!({"definition": definition("digest", "svc.version")}),
    );
    assert!(installed.get("error").is_none(), "{installed}");

    let fetched = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.get",
        json!({"id": "digest"}),
    );
    let result = &fetched["result"];
    assert_eq!(result["id"], "digest", "{fetched}");
    assert_eq!(result["file"], "flows/digest.json", "{fetched}");
    assert_eq!(result["source"], "flows", "{fetched}");
    assert_eq!(result["definition"]["id"], "digest", "{fetched}");
    assert_eq!(
        result["definition"]["flow"]["steps"][0]["target"], "svc.version",
        "{fetched}"
    );

    let gone = send_on(
        &mut daemon,
        channel::Endpoint::User,
        "flow.get",
        json!({"id": "nope"}),
    );
    assert_error_kind(&gone, -32023, "unknown_service");
}
