//! Tray menu validation (#449).
//!
//! A tray entry is display text plus a menu: either the legacy single shell
//! command or a flat list of items. Every value is shown verbatim by the
//! desktop client, so keep it bounded and free of control characters; every
//! item must resolve to exactly one delivery, and a `call` must name a declared
//! capability so a click cannot fail on a typo at runtime.

use std::collections::{BTreeMap, BTreeSet};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage::model::manifest::{Manifest, TrayAction, TrayDelivery, TrayItem};

/// A flat menu, and item arguments that stay a detail rather than a second
/// payload channel.
const MAX_TRAY_ITEMS: usize = 16;
const MAX_TRAY_ARGS_BYTES: usize = 4096;

pub(super) fn check_tray(manifest: &Manifest) -> Result<(), ProblemError> {
    let Some(tray) = &manifest.tray else {
        return Ok(());
    };
    check_tray_text(&tray.name, "tray.name", 64)?;
    if tray.items.is_empty() {
        if tray.state.is_some() {
            return Err(Problem::Invalid
                .error("tray.state needs tray.items with at least one grouped item"));
        }
        let command = tray
            .command
            .as_deref()
            .ok_or_else(|| Problem::Invalid.error("tray.command must not be empty"))?;
        check_tray_command(command, "tray.command")?;
        if let Some(default) = &tray.default {
            check_tray_command(default, "tray.default")?;
        }
        return Ok(());
    }
    if tray.command.is_some() {
        return Err(Problem::Invalid
            .error("tray.command is the single-item form; drop it when tray.items is used"));
    }
    if tray.items.len() > MAX_TRAY_ITEMS {
        return Err(Problem::Invalid.error(format!(
            "tray.items has {} entries; the ceiling is {}",
            tray.items.len(),
            MAX_TRAY_ITEMS
        )));
    }
    let mut ids = BTreeSet::new();
    for item in &tray.items {
        check_tray_item(manifest, item)?;
        if !ids.insert(item.id.as_str()) {
            return Err(Problem::Invalid.error(format!("duplicate tray item id: {}", item.id)));
        }
    }
    if let Some(default) = &tray.default {
        if !ids.contains(default.as_str()) {
            return Err(
                Problem::Invalid.error(format!("tray.default names no tray item: {}", default))
            );
        }
    }
    let mut checked = BTreeMap::new();
    for item in &tray.items {
        if item.checked != Some(true) {
            continue;
        }
        let Some(group) = &item.group else {
            continue;
        };
        if let Some(first) = checked.insert(group.as_str(), item.id.as_str()) {
            return Err(Problem::Invalid.error(format!(
                "tray group {} has more than one checked item: {} and {}",
                group, first, item.id
            )));
        }
    }
    if let Some(state) = &tray.state {
        if !manifest
            .capabilities
            .iter()
            .any(|capability| &capability.name == state)
        {
            return Err(Problem::Invalid.error(format!(
                "tray.state calls an undeclared capability: {}",
                state
            )));
        }
        if !tray.items.iter().any(|item| item.group.is_some()) {
            return Err(Problem::Invalid.error("tray.state needs at least one grouped item"));
        }
    }
    Ok(())
}

fn check_tray_item(manifest: &Manifest, item: &TrayItem) -> Result<(), ProblemError> {
    if !valid_tray_id(&item.id) {
        return Err(Problem::Invalid.error(format!(
            "tray item id must match [a-z][a-z0-9_-]{{0,31}}: {}",
            item.id
        )));
    }
    check_tray_text(&item.label, &format!("tray item {} label", item.id), 64)?;
    let Some(delivery) = item.delivery() else {
        return Err(Problem::Invalid.error(format!(
            "tray item {} needs exactly one of call, action or command",
            item.id
        )));
    };
    match delivery {
        TrayDelivery::Call {
            capability, args, ..
        } => {
            if !manifest
                .capabilities
                .iter()
                .any(|declared| declared.name == capability)
            {
                return Err(Problem::Invalid.error(format!(
                    "tray item {} calls an undeclared capability: {}",
                    item.id, capability
                )));
            }
            if let Some(args) = args {
                if !args.is_object() {
                    return Err(Problem::Invalid
                        .error(format!("tray item {} args must be a JSON object", item.id)));
                }
                let size = serde_json::to_vec(args)
                    .map(|bytes| bytes.len())
                    .unwrap_or(usize::MAX);
                if size > MAX_TRAY_ARGS_BYTES {
                    return Err(Problem::Invalid.error(format!(
                        "tray item {} args is larger than {} bytes",
                        item.id, MAX_TRAY_ARGS_BYTES
                    )));
                }
            }
        }
        TrayDelivery::Action(_) | TrayDelivery::Command(_) => {
            if item.args.is_some() {
                return Err(Problem::Invalid.error(format!(
                    "tray item {} args is only valid with call",
                    item.id
                )));
            }
            if item.start.is_some() {
                return Err(Problem::Invalid.error(format!(
                    "tray item {} start is only valid with call",
                    item.id
                )));
            }
        }
    }
    if item.action == Some(TrayAction::Open) && manifest.ui.is_none() {
        return Err(Problem::Invalid.error(format!(
            "tray item {} action open needs manifest.ui",
            item.id
        )));
    }
    if let Some(group) = &item.group {
        if !valid_tray_id(group) {
            return Err(Problem::Invalid.error(format!(
                "tray item {} group must match [a-z][a-z0-9_-]{{0,31}}: {}",
                item.id, group
            )));
        }
        if item.action.is_some() {
            return Err(Problem::Invalid.error(format!(
                "tray item {}: a built-in action cannot join a radio group",
                item.id
            )));
        }
    } else if item.checked.is_some() {
        return Err(Problem::Invalid.error(format!("tray item {} checked needs a group", item.id)));
    }
    if let Some(command) = &item.command {
        check_tray_command(command, &format!("tray item {} command", item.id))?;
    }
    Ok(())
}

/// One-line display text: trimmed non-empty, at most `max` characters, and no
/// control characters (the desktop client renders it verbatim).
fn check_tray_text(value: &str, field: &str, max: usize) -> Result<(), ProblemError> {
    if value.trim().is_empty() {
        return Err(Problem::Invalid.error(format!("{field} must not be empty")));
    }
    if value.chars().count() > max {
        return Err(Problem::Invalid.error(format!("{field} is longer than {max} characters")));
    }
    if value.chars().any(char::is_control) {
        return Err(Problem::Invalid.error(format!("{field} must not contain control characters")));
    }
    Ok(())
}

/// A shell command line for the legacy item or the `command` escape hatch.
fn check_tray_command(value: &str, field: &str) -> Result<(), ProblemError> {
    if value.trim().is_empty() {
        return Err(Problem::Invalid.error(format!("{field} must not be empty")));
    }
    if value.chars().count() > 2048 {
        return Err(Problem::Invalid.error(format!("{field} is longer than 2048 characters")));
    }
    if value.contains('\0') {
        return Err(Problem::Invalid.error(format!("{field} must not contain NUL")));
    }
    Ok(())
}

/// Item and group ids stay ASCII, short and colon-free: the desktop client
/// encodes `plugin-menu:<plugin>:<index>` and `tray.default` matches on the id.
fn valid_tray_id(id: &str) -> bool {
    let mut chars = id.chars();
    matches!(chars.next(), Some(first) if first.is_ascii_lowercase())
        && id.len() <= 32
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[cfg(test)]
mod tests {
    use super::super::{parse_manifest, validate_manifest};
    use super::*;
    use serde_json::{json, Value};

    fn manifest_with(extra: Value) -> Result<Manifest, ProblemError> {
        let mut manifest = json!({
            "schema": 1,
            "id": "demo",
            "name": "Demo",
            "version": "1.0.0",
            "desc": "a demo",
            "platform": "x86_64-unknown-linux-musl",
            "protocol": 2,
            "exec": {"path": "payload/bin/demo"},
            "files": [{"path": "payload/bin/demo", "size": 3, "sha256": "00", "mode": 493}]
        });
        manifest
            .as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        parse_manifest(&serde_json::to_vec(&manifest).expect("json"))
    }

    #[test]
    fn a_legacy_tray_entry_carries_a_name_and_a_command() {
        let parsed = manifest_with(json!({
            "tray": {"name": "打开面板", "command": "svc ui --plugin demo"}
        }))
        .expect("tray parses");
        let tray = parsed.tray.as_ref().expect("tray");
        assert_eq!(tray.name, "打开面板");
        assert_eq!(tray.command.as_deref(), Some("svc ui --plugin demo"));
        assert!(tray.items.is_empty());
        validate_manifest(&parsed).expect("valid tray");
    }

    #[test]
    fn a_tray_entry_rejects_empty_or_unbounded_fields() {
        for (tray, expected) in [
            (
                json!({"name": " ", "command": "svc ui"}),
                "name must not be empty",
            ),
            (
                json!({"name": "x", "command": " "}),
                "command must not be empty",
            ),
            (
                json!({"name": "x".repeat(65), "command": "svc ui"}),
                "longer than 64",
            ),
            (
                json!({"name": "x", "command": "a".repeat(2049)}),
                "longer than 2048",
            ),
            (
                json!({"name": "x", "command": "svc ui", "default": " "}),
                "default must not be empty",
            ),
        ] {
            let parsed = manifest_with(json!({"tray": tray})).expect("manifest parses");
            let error = validate_manifest(&parsed).expect_err("invalid tray");
            assert!(error.to_string().contains(expected), "{error}");
        }
        let unknown = manifest_with(json!({
            "tray": {"name": "x", "command": "y", "icon": "z"}
        }))
        .expect_err("unknown tray field");
        assert!(unknown.to_string().contains("unknown field"), "{unknown}");
    }

    #[test]
    fn a_tray_state_must_be_a_declared_capability_on_a_grouped_menu() {
        let valid = manifest_with(json!({
            "capabilities": [
                {"name": "mode", "desc": "d", "inputSchema": {}},
                {"name": "tray_state", "desc": "d", "inputSchema": {}}
            ],
            "tray": {
                "name": "WireGuard",
                "state": "tray_state",
                "items": [
                    {"id": "off", "label": "关闭", "call": "mode", "group": "mode"},
                    {"id": "tun", "label": "TUN", "call": "mode", "group": "mode"}
                ]
            }
        }))
        .expect("manifest parses");
        validate_manifest(&valid).expect("declared state capability");

        let undeclared = manifest_with(json!({
            "capabilities": [{"name": "mode", "desc": "d", "inputSchema": {}}],
            "tray": {
                "name": "WireGuard",
                "state": "tray_state",
                "items": [
                    {"id": "off", "label": "关闭", "call": "mode", "group": "mode"},
                    {"id": "tun", "label": "TUN", "call": "mode", "group": "mode"}
                ]
            }
        }))
        .expect("manifest parses");
        let error = validate_manifest(&undeclared).expect_err("undeclared state capability");
        assert!(
            error
                .to_string()
                .contains("tray.state calls an undeclared capability"),
            "{error}"
        );

        let ungrouped = manifest_with(json!({
            "capabilities": [
                {"name": "mode", "desc": "d", "inputSchema": {}},
                {"name": "tray_state", "desc": "d", "inputSchema": {}}
            ],
            "tray": {
                "name": "WireGuard",
                "state": "tray_state",
                "items": [{"id": "go", "label": "Go", "call": "mode"}]
            }
        }))
        .expect("manifest parses");
        let error = validate_manifest(&ungrouped).expect_err("state without a group");
        assert!(
            error
                .to_string()
                .contains("tray.state needs at least one grouped item"),
            "{error}"
        );

        let legacy = manifest_with(json!({
            "tray": {
                "name": "x",
                "command": "svc ui",
                "state": "tray_state"
            }
        }))
        .expect("manifest parses");
        let error = validate_manifest(&legacy).expect_err("state on the legacy entry");
        assert!(
            error.to_string().contains("tray.state needs tray.items"),
            "{error}"
        );
    }

    /// A tray menu with one declared capability, ready to take item overrides.
    fn menu(items: Value) -> Value {
        json!({
            "capabilities": [{"name": "mode", "desc": "选模式", "inputSchema": {}}],
            "tray": {"name": "WireGuard", "items": items}
        })
    }

    #[test]
    fn a_tray_menu_declares_flat_items_and_a_default() {
        let parsed = manifest_with(json!({
            "capabilities": [{"name": "mode", "desc": "选模式", "inputSchema": {}}],
            "tray": {
                "name": "WireGuard",
                "default": "tun",
                "items": [
                    {"id": "off", "label": "关闭", "call": "mode", "args": {"mode": "off"}},
                    {"id": "tun", "label": "TUN 模式", "call": "mode", "args": {"mode": "tun"}},
                    {"id": "quit", "label": "退出", "action": "stop"}
                ]
            }
        }))
        .expect("menu parses");
        let tray = parsed.tray.as_ref().expect("tray");
        assert_eq!(tray.items.len(), 3);
        assert_eq!(tray.items[1].id, "tun");
        assert_eq!(tray.items[1].call.as_deref(), Some("mode"));
        assert_eq!(tray.items[2].action, Some(TrayAction::Stop));
        assert_eq!(tray.default.as_deref(), Some("tun"));
        validate_manifest(&parsed).expect("valid menu");
    }

    #[test]
    fn a_tray_menu_item_needs_exactly_one_delivery() {
        for item in [
            json!({"id": "a", "label": "A"}),
            json!({"id": "a", "label": "A", "call": "mode", "command": "svc ui"}),
            json!({"id": "a", "label": "A", "action": "stop", "command": "svc ui"}),
        ] {
            let parsed = manifest_with(menu(json!([item]))).expect("manifest parses");
            let error = validate_manifest(&parsed).expect_err("ambiguous item");
            assert!(
                error
                    .to_string()
                    .contains("needs exactly one of call, action or command"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_tray_item_calls_a_declared_capability_with_object_arguments() {
        let undeclared = manifest_with(json!({
            "tray": {"name": "x", "items": [{"id": "a", "label": "A", "call": "mode"}]}
        }))
        .expect("manifest parses");
        let error = validate_manifest(&undeclared).expect_err("undeclared capability");
        assert!(
            error.to_string().contains("undeclared capability"),
            "{error}"
        );

        let array_args = manifest_with(menu(json!([
            {"id": "a", "label": "A", "call": "mode", "args": [1]}
        ])))
        .expect("manifest parses");
        let error = validate_manifest(&array_args).expect_err("array args");
        assert!(
            error.to_string().contains("args must be a JSON object"),
            "{error}"
        );

        let huge_args = manifest_with(menu(json!([
            {"id": "a", "label": "A", "call": "mode", "args": {"x": "a".repeat(4096)}}
        ])))
        .expect("manifest parses");
        let error = validate_manifest(&huge_args).expect_err("huge args");
        assert!(error.to_string().contains("args is larger than"), "{error}");

        for (item, expected) in [
            (
                json!({"id": "a", "label": "A", "action": "stop", "args": {}}),
                "args is only valid with call",
            ),
            (
                json!({"id": "a", "label": "A", "action": "stop", "start": true}),
                "start is only valid with call",
            ),
        ] {
            let parsed = manifest_with(menu(json!([item]))).expect("manifest parses");
            let error = validate_manifest(&parsed).expect_err("delivery-only field");
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn a_tray_menu_rejects_bad_ids_labels_and_defaults() {
        for (item, expected) in [
            (
                json!({"id": "A", "label": "A", "action": "stop"}),
                "tray item id must match",
            ),
            (
                json!({"id": "a:b", "label": "A", "action": "stop"}),
                "tray item id must match",
            ),
            (
                json!({"id": "a".repeat(33), "label": "A", "action": "stop"}),
                "tray item id must match",
            ),
            (
                json!({"id": "a", "label": " ", "action": "stop"}),
                "label must not be empty",
            ),
            (
                json!({"id": "a", "label": "x".repeat(65), "action": "stop"}),
                "label is longer than 64",
            ),
        ] {
            let parsed = manifest_with(menu(json!([item]))).expect("manifest parses");
            let error = validate_manifest(&parsed).expect_err("bad item");
            assert!(error.to_string().contains(expected), "{error}");
        }

        let duplicate = manifest_with(menu(json!([
            {"id": "a", "label": "A", "action": "stop"},
            {"id": "a", "label": "B", "action": "stop"}
        ])))
        .expect("manifest parses");
        let error = validate_manifest(&duplicate).expect_err("duplicate id");
        assert!(
            error.to_string().contains("duplicate tray item id: a"),
            "{error}"
        );

        let unknown_default = manifest_with(json!({
            "capabilities": [{"name": "mode", "desc": "d", "inputSchema": {}}],
            "tray": {
                "name": "x",
                "default": "nope",
                "items": [{"id": "a", "label": "A", "action": "stop"}]
            }
        }))
        .expect("manifest parses");
        let error = validate_manifest(&unknown_default).expect_err("unknown default");
        assert!(
            error
                .to_string()
                .contains("tray.default names no tray item"),
            "{error}"
        );
    }

    #[test]
    fn a_tray_menu_rejects_the_single_item_command_and_too_many_items() {
        let both = manifest_with(json!({
            "capabilities": [{"name": "mode", "desc": "d", "inputSchema": {}}],
            "tray": {
                "name": "x",
                "command": "svc ui",
                "items": [{"id": "a", "label": "A", "action": "stop"}]
            }
        }))
        .expect("manifest parses");
        let error = validate_manifest(&both).expect_err("command plus items");
        assert!(error.to_string().contains("single-item form"), "{error}");

        let items: Vec<Value> = (0..17)
            .map(|i| json!({"id": format!("i{i}"), "label": format!("I{i}"), "action": "stop"}))
            .collect();
        let many = manifest_with(menu(Value::Array(items))).expect("manifest parses");
        let error = validate_manifest(&many).expect_err("too many items");
        assert!(error.to_string().contains("ceiling is 16"), "{error}");
    }

    #[test]
    fn a_tray_action_open_needs_a_ui() {
        let parsed = manifest_with(menu(json!([
            {"id": "open", "label": "打开", "action": "open"}
        ])))
        .expect("manifest parses");
        let error = validate_manifest(&parsed).expect_err("open without ui");
        assert!(
            error.to_string().contains("action open needs manifest.ui"),
            "{error}"
        );
    }

    #[test]
    fn an_unknown_tray_action_is_a_parse_error() {
        let error = manifest_with(menu(json!([
            {"id": "a", "label": "A", "action": "reboot"}
        ])))
        .expect_err("unknown action");
        assert!(error.to_string().contains("unknown variant"), "{error}");
    }

    #[test]
    fn a_tray_group_holds_at_most_one_checked_item() {
        let one = manifest_with(menu(json!([
            {"id": "off", "label": "关闭", "call": "mode", "group": "mode", "checked": true},
            {"id": "tun", "label": "TUN", "call": "mode", "group": "mode"}
        ])))
        .expect("manifest parses");
        validate_manifest(&one).expect("one checked item");

        let twice = manifest_with(menu(json!([
            {"id": "off", "label": "关闭", "call": "mode", "group": "mode", "checked": true},
            {"id": "tun", "label": "TUN", "call": "mode", "group": "mode", "checked": true}
        ])))
        .expect("manifest parses");
        let error = validate_manifest(&twice).expect_err("two checked items");
        assert!(
            error.to_string().contains("more than one checked item"),
            "{error}"
        );

        for (item, expected) in [
            (
                json!({"id": "a", "label": "A", "call": "mode", "checked": true}),
                "checked needs a group",
            ),
            (
                json!({"id": "a", "label": "A", "call": "mode", "group": "M"}),
                "group must match",
            ),
            (
                json!({"id": "a", "label": "A", "action": "stop", "group": "mode"}),
                "a built-in action cannot join a radio group",
            ),
        ] {
            let parsed = manifest_with(menu(json!([item]))).expect("manifest parses");
            let error = validate_manifest(&parsed).expect_err("bad group");
            assert!(error.to_string().contains(expected), "{error}");
        }
    }
}
