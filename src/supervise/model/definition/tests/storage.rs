//! flow 存储双根（#619）：`services.d` 继续可读，`data/flows` 是唯一写目标。

use super::*;

#[test]
fn a_legacy_flow_still_loads_and_reports_a_migration_notice() {
    let dir = TempDir::new();
    write_definition(&dir, "digest", flow_definition("digest"));

    let loaded = load(&dir);

    assert!(loaded.issues.is_empty(), "{:?}", loaded.issues);
    assert!(loaded.registry.get("digest").is_some(), "legacy flow loads");
    let source = loaded.sources.get("digest").expect("source recorded");
    assert_eq!(source.directory, DefinitionDir::Services);
    assert_eq!(source.file, "digest.json");
    assert_eq!(loaded.notices.len(), 1, "{:?}", loaded.notices);
    assert!(
        loaded.notices[0].contains("flow migrate --apply"),
        "{}",
        loaded.notices[0]
    );
}

#[test]
fn a_flow_in_the_new_root_loads_without_a_notice() {
    let dir = TempDir::new();
    write_flows_definition(&dir, "digest", flow_definition("digest"));

    let loaded = load(&dir);

    assert!(loaded.issues.is_empty(), "{:?}", loaded.issues);
    assert!(loaded.registry.get("digest").is_some());
    assert_eq!(
        loaded.sources.get("digest").expect("source").directory,
        DefinitionDir::Flows
    );
    assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
}

/// #619's conflict rule: `data/flows` wins when both roots declare the same
/// flow, and the losing legacy file is still reported as a `LoadIssue`.
#[test]
fn the_new_root_wins_when_both_roots_declare_the_same_flow() {
    let dir = TempDir::new();
    let mut legacy = flow_definition("digest");
    legacy["version"] = json!("1.0.0");
    legacy["desc"] = json!("legacy copy");
    write_definition(&dir, "digest", legacy);
    let mut current = flow_definition("digest");
    current["version"] = json!("2.0.0");
    current["desc"] = json!("new copy");
    write_flows_definition(&dir, "digest", current);

    let loaded = load(&dir);

    let service = loaded.registry.get("digest").expect("digest loads");
    assert_eq!(service.version, "2.0.0", "the flows copy wins");
    assert_eq!(
        loaded.sources.get("digest").expect("source").directory,
        DefinitionDir::Flows
    );
    let issue = loaded
        .issues
        .iter()
        .find(|issue| issue.id == "digest")
        .unwrap_or_else(|| panic!("no conflict issue: {:?}", loaded.issues));
    assert_eq!(issue.directory, DefinitionDir::Services);
    assert_eq!(issue.file.as_deref(), Some("digest.json"));
    assert!(
        issue.reason.contains("flows/digest.json wins"),
        "{}",
        issue.reason
    );
    // The winner is the only source left, so it is not a legacy notice.
    assert!(loaded.notices.is_empty(), "{:?}", loaded.notices);
}

/// A flow file cannot take an id a core definition owns.
#[test]
fn a_flow_cannot_shadow_a_core_definition() {
    let dir = TempDir::new();
    write_definition(&dir, "proc", definition("proc"));
    write_flows_definition(&dir, "proc", flow_definition("proc"));

    let loaded = load(&dir);

    let service = loaded.registry.get("proc").expect("core still loads");
    assert!(service.exec.is_some(), "the core definition keeps its id");
    let issue = loaded
        .issues
        .iter()
        .find(|issue| issue.directory == DefinitionDir::Flows)
        .unwrap_or_else(|| panic!("no flows issue: {:?}", loaded.issues));
    assert!(
        issue.reason.contains("cannot replace it"),
        "{}",
        issue.reason
    );
}

#[test]
fn a_core_definition_in_the_new_root_is_rejected() {
    let dir = TempDir::new();
    write_flows_definition(&dir, "proc", definition("proc"));

    let loaded = load(&dir);

    assert!(loaded.registry.get("proc").is_none());
    let issue = loaded
        .issues
        .iter()
        .find(|issue| issue.directory == DefinitionDir::Flows)
        .unwrap_or_else(|| panic!("no flows issue: {:?}", loaded.issues));
    assert!(
        issue.reason.contains("only holds flow definitions"),
        "{}",
        issue.reason
    );
}

#[test]
fn the_new_root_reads_its_own_disabled_marker() {
    let dir = TempDir::new();
    write_flows_definition(&dir, "digest", flow_definition("digest"));
    fs::write(flows_dir(&dir).join("digest.disabled"), "").expect("disabled marker");

    let loaded = load(&dir);

    let service = loaded.registry.get("digest").expect("digest loads");
    assert!(!service.enabled, "the flows marker disables it");
}
