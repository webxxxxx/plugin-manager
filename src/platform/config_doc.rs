//! `svcd.conf` 配置项的单一元数据表。
//!
//! 同一份信息今天有三个消费者：README 的配置项表、控制台设置表单（#263）的悬浮说明，
//! 以及「这个键还能不能写」。三处各写一份必然漂移，所以只在这里写一次：
//! 默认值、作用、推荐怎么设、能不能在控制台改、改完要不要重启。
//!
//! 表格与 `Settings` 的 live 键、`svcd.conf.example` 的文档键由本文件的
//! 测试双向守住（见 `mod tests`）。
//!
//! `default` 写的是**派生规则**而不是写死数字：预算是运行期算出来的，
//! 表格里给的是「参照预算下的期望值」（tiny@128 MiB / interactive@512 MiB /
//! streaming@2 GiB），与 `limits/specs.rs` 的标定值一致。

#![cfg_attr(not(feature = "http"), allow(dead_code))]
// `face/api/settings.rs` reads this table on the HTTP surface; the minimal build
// compiles the table but no endpoint reads it, so the allow stays scoped to
// `not(feature = "http")` instead of becoming crate-wide.

mod builtin;
mod flow;
mod keys;
mod model;

#[cfg_attr(not(feature = "http"), allow(unused_imports))]
pub use model::{enum_options, ConfKey, Group, Kind};

/// 全部键表（从 `keys.rs` 重导出，保持 `config_doc::CONF_KEYS` 的公开路径）。
pub use self::keys::CONF_KEYS;

/// Every row, in README order: the main table, the builtin capability rows,
/// then the orchestration rows.
pub fn conf_keys() -> impl Iterator<Item = &'static ConfKey> {
    CONF_KEYS
        .iter()
        .chain(builtin::BUILTIN_KEYS.iter())
        .chain(flow::FLOW_KEYS.iter())
}

/// 设置面能显示的键：属于未编译特性的分组整组消失，所以控制台不会画出
/// 一个改了也不生效的 tab。`enabled` 由 [`crate::platform::features::is_enabled`]
/// 提供；单测用注入的谓词覆盖两种构建。
pub fn visible_keys(enabled: impl Fn(&str) -> bool) -> impl Iterator<Item = &'static ConfKey> {
    conf_keys().filter(move |entry| entry.group.feature().is_none_or(&enabled))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use super::*;

    /// 已从行为里删除、但解析器仍然接受（启动时告警）的键。
    ///
    /// 它们不进 README 表，也不许被重新加回 `CONF_KEYS`：出现在旧文档里时
    /// 只解释「现在实际用哪条路径」，不改任何行为。
    const REMOVED_KEYS: &[&str] = &["boot_scan_wait_ms"];

    /// 已删除的旧路径键：解析器只把它们收集成 `IgnoredPathKey` 警告。
    const REMOVED_PATH_KEYS: &[&str] = &["services_dir", "temp_dir"];

    const EXAMPLE: &str = include_str!("../../svcd.conf.example");
    const README: &str = include_str!("../../README.md");

    fn table_keys() -> BTreeSet<&'static str> {
        conf_keys().map(|entry| entry.key).collect()
    }

    /// Every key the example file documents, commented out or not: a line whose
    /// left-hand side is a bare key name.
    fn example_keys() -> BTreeSet<String> {
        EXAMPLE
            .lines()
            .filter_map(|line| {
                let line = line.trim().trim_start_matches('#').trim_start();
                let (key, _) = line.split_once('=')?;
                let key = key.trim();
                key.chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_')
                    .then(|| key.to_string())
            })
            .collect()
    }

    /// A value the parser accepts for every key of this shape; the two enum keys
    /// name their members explicitly.
    fn sample(key: &str, kind: Kind) -> &'static str {
        match (key, kind) {
            ("workload", _) => "interactive",
            ("profile", _) => "auto",
            ("log_level", _) => "info",
            ("close_action", _) => "tray",
            ("flow_runs_store", _) => "file",
            ("flow_journal_fsync", _) => "tick",
            ("flow_journal_on_exceed", _) => "pause",
            ("flow_retention_loop_items", _) => "failed",
            ("flow_retention_step_output", _) => "keep",
            ("flow_retention", _) => "on",
            ("host_blocking_threads", _) => "2",
            ("flow_retry_attempts", _) => "3",
            ("flow_target_concurrency", _) => "svc:4",
            (_, Kind::Enum) => unreachable!("every enum key is listed above"),
            (_, Kind::Bytes) => "1048576",
            (_, Kind::Seconds) => "60",
            (_, Kind::Count) => "16",
            (_, Kind::Bool) => "on",
            (_, Kind::SocketAddr) => "127.0.0.1:8787",
            (_, Kind::Path) => {
                if cfg!(windows) {
                    "C:\\svcd-config-doc"
                } else {
                    "/tmp/svcd-config-doc"
                }
            }
            (_, Kind::PasswordHash) => "pbkdf2-sha256$10000$c2FsdA==$aGFzaA==",
            (_, Kind::Text) => "text",
        }
    }

    fn parse_one(key: &str, kind: Kind) -> Result<crate::platform::settings::Settings, String> {
        let text = format!("{} = {}\n", key, sample(key, kind));
        crate::platform::settings::parse(&text, Path::new("."))
    }

    #[test]
    fn the_table_matches_the_live_settings_keys() {
        let mut live: BTreeSet<&str> = crate::platform::settings::ENV_KEYS
            .iter()
            .copied()
            .filter(|key| !REMOVED_KEYS.contains(key))
            .collect();
        let table = table_keys();

        let missing: Vec<&&str> = live.difference(&table).collect();
        let extra: Vec<&&str> = table.difference(&live).collect();
        assert!(
            missing.is_empty(),
            "these live keys have no ConfKey row: {missing:?}"
        );
        assert!(
            extra.is_empty(),
            "these ConfKey rows name keys the parser does not have: {extra:?}"
        );
        live.clear();
    }

    #[test]
    fn derived_detail_keys_are_read_only() {
        // #263: budget-derived detail (max_*, queue sizes, stacks, raw in-flight
        // budgets) is shown in the settings screen but never editable there.
        for entry in conf_keys() {
            // `max_package_bytes` is a policy cap the operator may raise (a
            // package over it can never be installed), not detail derived from
            // the memory budget (#290).
            // Two policy caps are operator choices, not budget-derived detail:
            // a package over `max_package_bytes` can never be installed (#290),
            // and `flow_queue` is the orchestration queue bound (#490).
            let policy_cap = matches!(entry.key, "max_package_bytes" | "flow_queue");
            let derived = (entry.key.starts_with("max_") && !policy_cap)
                || (entry.key.ends_with("_queue") && !policy_cap)
                || entry.key.ends_with("_stack_bytes")
                || entry.key.starts_with("ws_inflight_");
            if derived {
                assert!(
                    !entry.editable_in_console,
                    "{} is derived and must stay read-only",
                    entry.key
                );
            }
        }
    }

    #[test]
    fn the_retry_backoff_label_says_upper_bound() {
        let entry = conf_keys()
            .find(|entry| entry.key == "flow_retry_backoff_max_ms")
            .expect("flow_retry_backoff_max_ms");
        assert_eq!(entry.label, "重试退避上限");
    }

    #[test]
    fn every_key_has_a_unique_chinese_label() {
        let mut labels = BTreeSet::new();
        for entry in conf_keys() {
            assert!(
                !entry.label.trim().is_empty(),
                "{} has no console label",
                entry.key
            );
            assert!(
                entry
                    .label
                    .chars()
                    .any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)),
                "{} label is not Chinese: {}",
                entry.key,
                entry.label
            );
            assert!(
                labels.insert(entry.label),
                "{} reuses the label {}",
                entry.key,
                entry.label
            );
        }
    }

    #[test]
    fn every_tabled_key_parses() {
        for entry in conf_keys() {
            parse_one(entry.key, entry.kind)
                .unwrap_or_else(|error| panic!("{} = ... does not parse: {error}", entry.key));
        }
    }

    #[test]
    fn every_enum_key_has_options() {
        for entry in conf_keys() {
            if entry.kind != Kind::Enum {
                continue;
            }
            assert!(
                !enum_options(entry.key).is_empty(),
                "{} is an enum with no console options",
                entry.key
            );
        }
        assert_eq!(enum_options("flow_runs_store"), &["file"]);
    }

    #[test]
    fn the_example_documents_every_key_and_nothing_else() {
        let mut documented = example_keys();
        // The example still lists the removed path keys so an operator can map
        // an old document to the derived path; they are not live keys.
        for removed in REMOVED_PATH_KEYS {
            documented.remove(*removed);
        }
        let table = table_keys();
        let missing: Vec<&str> = table
            .iter()
            .copied()
            .filter(|key| !documented.contains(*key))
            .collect();
        let extra: Vec<&str> = documented
            .iter()
            .map(String::as_str)
            .filter(|key| !table.contains(*key))
            .collect();
        assert!(
            missing.is_empty(),
            "svcd.conf.example does not document: {missing:?}"
        );
        assert!(
            extra.is_empty(),
            "svcd.conf.example documents keys that are not live: {extra:?}"
        );
    }

    #[test]
    fn removed_keys_stay_out_of_the_table_but_keep_parsing() {
        for key in REMOVED_KEYS.iter().chain(REMOVED_PATH_KEYS) {
            assert!(!table_keys().contains(*key), "{key} is removed but tabled");
            crate::platform::settings::parse(&format!("{key} = 0\n"), Path::new("."))
                .unwrap_or_else(|error| {
                    panic!("an old document with {key} must still parse: {error}")
                });
        }
    }

    /// A path key is a root the installer records (read-only: editing it would
    /// point the daemon at a tree nothing prepared) or one the operator owns.
    /// `static_root` only names where `/static/` reads from (#301), and
    /// `plugins_dir` is a list the operator maintains — the console refuses to
    /// drop a root that still holds plugins instead of hiding the key (#298).
    #[test]
    fn path_keys_are_roots_and_only_the_operator_owned_roots_are_editable() {
        let roots = [
            "config_dir",
            "plugins_dir",
            "data_dir",
            "logs_dir",
            "static_root",
            "install_dir",
            "file_roots",
            "script_allow",
        ];
        let editable_roots = ["plugins_dir", "static_root", "file_roots", "script_allow"];
        for entry in conf_keys() {
            if entry.kind == Kind::Path {
                assert!(
                    roots.contains(&entry.key),
                    "{} is a path but not a root",
                    entry.key
                );
                assert_eq!(
                    entry.editable_in_console,
                    editable_roots.contains(&entry.key),
                    "{} has the wrong console editability",
                    entry.key
                );
            }
            if roots.contains(&entry.key) {
                assert_eq!(entry.kind, Kind::Path, "{} must be Kind::Path", entry.key);
            }
        }
    }

    #[test]
    fn the_readme_table_lists_exactly_the_tabled_keys() {
        let section = README
            .split_once("### `svcd.conf` 配置项")
            .expect("README has a svcd.conf key table")
            .1;
        let section = section
            .split_once("\n## ")
            .map(|(body, _)| body)
            .unwrap_or(section);
        let rows: BTreeSet<&str> = section
            .lines()
            .filter_map(|line| {
                let rest = line.trim_start().strip_prefix("| `")?;
                let (key, _) = rest.split_once('`')?;
                Some(key)
            })
            .collect();
        let table = table_keys();
        let missing: Vec<&&str> = table.difference(&rows).collect();
        let extra: Vec<&&str> = rows.iter().filter(|key| !table.contains(**key)).collect();
        assert!(missing.is_empty(), "README table is missing: {missing:?}");
        assert!(extra.is_empty(), "README table has unknown keys: {extra:?}");
    }

    /// The console shows the close-window choices as labels, never as the
    /// legacy `tray/1`, `hide/2`, `quit/3` codes; the `?` tip must not drag
    /// those numbers back in (#467).
    #[test]
    fn the_close_window_tip_has_no_legacy_numbers() {
        let entry = CONF_KEYS
            .iter()
            .find(|entry| entry.key == "close_action")
            .expect("close_action stays in the table");
        for text in [entry.default, entry.doc, entry.recommend] {
            for code in ["tray", "hide", "quit"] {
                assert!(
                    !text.contains(&format!("{code}/")),
                    "{text:?} still spells the legacy value {code}/…"
                );
            }
            assert!(
                !text.chars().any(|character| character.is_ascii_digit()),
                "{text:?} still carries a number"
            );
        }
    }

    /// 设置面按特性收窄：注入的谓词恒 true 时一行不少；恒 false 时只掉
    /// 属于可选特性的分组，其余分组原样保留。
    #[test]
    fn a_group_drops_with_the_feature_it_belongs_to() {
        let all: Vec<&str> = conf_keys().map(|entry| entry.key).collect();
        let every: Vec<&str> = visible_keys(|_| true).map(|entry| entry.key).collect();
        assert_eq!(every, all, "带全部特性的构建一行不少");

        let optional: Vec<&str> = conf_keys()
            .filter(|entry| entry.group.feature().is_some())
            .map(|entry| entry.key)
            .collect();
        assert_eq!(
            optional.len(),
            flow::FLOW_KEYS.len() + 1,
            "只有编排与桌面整组挂在特性上"
        );

        let none: Vec<&str> = visible_keys(|_| false).map(|entry| entry.key).collect();
        assert_eq!(none.len(), all.len() - optional.len());
        for key in optional {
            assert!(!none.contains(&key), "{key} 属于未开启的特性，不该出现");
        }
    }

    /// 真实构建里，可见分组与 `Cargo.toml` 的特性一一对应：http-only 构建
    /// 没有「编排」，非 gui 构建没有「桌面」。
    #[test]
    fn the_build_shows_only_groups_it_compiles() {
        let flow = visible_keys(crate::platform::features::is_enabled)
            .any(|entry| entry.group == Group::Flow);
        let desktop = visible_keys(crate::platform::features::is_enabled)
            .any(|entry| entry.group == Group::Desktop);
        assert_eq!(flow, cfg!(feature = "flow"));
        assert_eq!(desktop, cfg!(feature = "gui"));
    }
}
