//! 展示分类（#513）：作者给插件或流声明的单个 slug。
//!
//! 分类只用于商城与编辑器的分组/筛选，不参与任何调用判定，所以宿主**不闭集合**：
//! 新增一个分类是编辑决策，不该等一个宿主版本。宿主只守形态，并保留 `builtin`
//! 给内置能力——否则一个插件可以声明自己是内置，分组就会撒谎。
//!
//! 声明位置跟着产物走：插件在清单顶层，服务/flow 在定义文档顶层（与 `desc` 同级），
//! 这样离线包、目录行与编辑器看到的是同一个值。

/// 内置能力（`file` / `script` / `url` / `svc`）的分类：宿主自己声明，不读清单。
pub const BUILTIN: &str = "builtin";

/// 未声明分类的插件/流落到这里。投影永远不返回 null，三处出口共用这一条口径。
pub const OTHER: &str = "other";

/// Slug 上限：够放 `network-automation` 这类组合词，又不至于把表格撑坏。
pub const MAX_CHARS: usize = 32;

/// 作者声明的分类是否可用；`Some(原因)` 就是拒绝。
///
/// 规则只有三条：上限、保留值、slug 形态（`a-z` 开头，其后 `a-z0-9-`）。
/// 不校验词表本身——那是目录与编辑器的数据。返回的原因**不含字段名**：
/// 清单侧加 `category `、定义侧加 `flow.category: `，两个调用方各自给语境。
pub fn shape_problem(value: &str) -> Option<String> {
    if value.chars().count() > MAX_CHARS {
        return Some(format!("\"{value}\" is longer than {MAX_CHARS} characters"));
    }
    if value == BUILTIN {
        return Some(format!(
            "\"{BUILTIN}\" is reserved for built-in capabilities"
        ));
    }
    let mut chars = value.chars();
    if !chars.next().is_some_and(|first| first.is_ascii_lowercase())
        || !chars.all(|rest| rest.is_ascii_lowercase() || rest.is_ascii_digit() || rest == '-')
    {
        return Some(format!(
            "\"{value}\" must be a lowercase slug (a-z, 0-9, -)"
        ));
    }
    None
}

/// 投影口径的唯一入口：声明值，否则 `other`。
///
/// 内置能力的 `builtin` 由 [`crate::kernel::registry::Service::category_label`]
/// 先判载体；插件详情视图没有 `Service`，直接用这个函数。
pub fn label(value: Option<&str>) -> &str {
    value.unwrap_or(OTHER)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lowercase_slug_is_accepted() {
        for value in ["network", "storage", "dev-tools", "mcp", "a", "x2"] {
            assert_eq!(shape_problem(value), None, "{value}");
        }
    }

    #[test]
    fn shape_rules_reject_what_consumers_cannot_key_on() {
        for value in [
            "", "Network", "net work", "net_work", "-net", "net.", "1net",
        ] {
            let reason = shape_problem(value).unwrap_or_else(|| panic!("{value}"));
            assert!(reason.contains("lowercase slug"), "{value}: {reason}");
        }
    }

    #[test]
    fn the_builtin_bucket_is_reserved_for_the_host() {
        let reason = shape_problem(BUILTIN).expect("reserved");
        assert!(reason.contains("reserved for built-in"), "{reason}");
    }

    #[test]
    fn the_length_ceiling_counts_characters() {
        assert_eq!(shape_problem(&"a".repeat(MAX_CHARS)), None);
        let reason = shape_problem(&"a".repeat(MAX_CHARS + 1)).expect("too long");
        assert!(reason.contains("longer than"), "{reason}");
    }

    #[test]
    fn the_label_falls_back_to_other() {
        assert_eq!(label(Some("storage")), "storage");
        assert_eq!(label(None), OTHER);
    }
}
