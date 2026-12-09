//! 构建期特性（Cargo features）的运行时视图。
//!
//! 这是唯一一份「这个二进制带了哪些可选特性」的表：`svcd version` 打印它，
//! 设置页按它丢掉属于未编译特性的分组。`Group::feature()` 用这里的常量而不是
//! 字符串字面量，新增 feature 时只改 `Cargo.toml` 与本文件。

/// `gui`：桌面 WebView 壳、托盘与桌面快捷方式。
pub const GUI: &str = "gui";
/// `http`：HTTP 管理 API、嵌入式控制台、插件 web UI、LAN 鉴权与 MCP HTTP。
pub const HTTP: &str = "http";
/// `flow`（编排）：`flow` 服务的解析、校验与执行。
pub const FLOW: &str = "flow";
/// `hooks`：安装带生命周期钩子的包时默认放行（桌面构建）；嵌入式/lean 构建
/// 不编这个特性，装这类包必须显式 `--allow-hooks`（#43）。
pub const HOOKS: &str = "hooks";

/// 一个可选特性，顺序即 `svcd version` 的打印顺序。
pub struct Feature {
    pub name: &'static str,
    pub enabled: bool,
}

/// `Cargo.toml` 里的全部可选特性（`default` 本身不算），按名字排序。
pub const FEATURES: &[Feature] = &[
    Feature {
        name: FLOW,
        enabled: cfg!(feature = "flow"),
    },
    Feature {
        name: GUI,
        enabled: cfg!(feature = "gui"),
    },
    Feature {
        name: HOOKS,
        enabled: cfg!(feature = "hooks"),
    },
    Feature {
        name: HTTP,
        enabled: cfg!(feature = "http"),
    },
];

/// 这个二进制带上的特性名，按 [`FEATURES`] 的顺序。
pub fn enabled() -> impl Iterator<Item = &'static str> {
    FEATURES
        .iter()
        .filter(|feature| feature.enabled)
        .map(|feature| feature.name)
}

/// 构建里是否带了这个特性；未知名字返回 `false`。
// 只有 http 面的设置接口读它；lean / flow-only 构建里没人调用，
// 所以警告只在这个边界上关掉，不把整个模块涂成 allow。
#[cfg_attr(not(feature = "http"), allow(dead_code))]
pub fn is_enabled(name: &str) -> bool {
    FEATURES
        .iter()
        .any(|feature| feature.name == name && feature.enabled)
}

/// 一行用的逗号列表；一个都没有时给 `none`，让 lean 构建也说清楚。
pub fn enabled_list() -> String {
    let names: Vec<&str> = enabled().collect();
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `Cargo.toml` 的 `[features]` 键（`default` 是默认集合，不是可选特性）。
    fn declared_in_cargo() -> Vec<&'static str> {
        let mut cursor = false;
        let mut names = Vec::new();
        for line in include_str!("../../Cargo.toml").lines() {
            let line = line.trim();
            if line.starts_with('[') {
                cursor = line == "[features]";
                continue;
            }
            if !cursor || line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((name, _)) = line.split_once('=') else {
                continue;
            };
            let name = name.trim();
            if name != "default" {
                names.push(name);
            }
        }
        names
    }

    #[test]
    fn the_table_lists_every_optional_feature_in_cargo_toml() {
        let mut declared = declared_in_cargo();
        declared.sort_unstable();
        assert_eq!(
            declared,
            [FLOW, GUI, HOOKS, HTTP],
            "Cargo.toml [features] 变了"
        );
        let listed: Vec<&str> = FEATURES.iter().map(|feature| feature.name).collect();
        assert!(
            listed.windows(2).all(|pair| pair[0] < pair[1]),
            "FEATURES 按名字排序，svcd version 的输出才稳定: {listed:?}"
        );
    }

    #[test]
    fn the_runtime_view_matches_the_compiled_features() {
        assert_eq!(is_enabled(GUI), cfg!(feature = "gui"));
        assert_eq!(is_enabled(HTTP), cfg!(feature = "http"));
        assert_eq!(is_enabled(FLOW), cfg!(feature = "flow"));
        assert_eq!(is_enabled(HOOKS), cfg!(feature = "hooks"));
        assert!(!is_enabled("no-such-feature"));
    }

    #[test]
    fn the_line_names_the_enabled_ones_or_none() {
        let names: Vec<&str> = enabled().collect();
        let expected = if names.is_empty() {
            "none".to_string()
        } else {
            names.join(",")
        };
        assert_eq!(enabled_list(), expected);
        assert!(!enabled_list().contains(' '), "一行里不要空格");
    }
}
