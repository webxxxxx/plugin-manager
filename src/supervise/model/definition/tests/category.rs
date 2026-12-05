//! flow 定义顶层 `category` 的加载期规则（#513）。
//!
//! 从 `definition/tests.rs` 拆出来：那个文件已贴着 1,200 行的总预算，而这一组
//! 规则与解析器其余测试相对独立。

use super::*;

use crate::platform::test_support::TempDir;
use serde_json::json;

/// 分类是 flow 定义顶层的作者声明（#513）：与清单同一条 slug 规则，
/// 加载后随 Service 进注册表；没声明落到 `other`。
#[test]
fn a_flow_category_is_an_optional_lowercase_slug() {
    let dir = TempDir::new();
    let mut definition = flow_definition("digest");
    definition["category"] = json!("operations");
    write_definition(&dir, "digest", definition);
    let loaded = load_services(
        &services_dir(&dir),
        &crate::platform::limits::test_default(),
    );
    assert!(loaded.issues.is_empty(), "{:?}", loaded.issues);
    assert_eq!(
        loaded
            .registry
            .get("digest")
            .expect("service")
            .category_label(),
        "operations"
    );

    let undeclared = TempDir::new();
    write_definition(&undeclared, "digest", flow_definition("digest"));
    let loaded = load_services(
        &services_dir(&undeclared),
        &crate::platform::limits::test_default(),
    );
    assert_eq!(
        loaded
            .registry
            .get("digest")
            .expect("service")
            .category_label(),
        crate::kernel::category::OTHER
    );
}

#[test]
fn a_flow_category_with_the_wrong_shape_is_rejected() {
    for category in [
        json!("Operations"),
        json!("a_flow"),
        json!("builtin"),
        json!("a".repeat(33)),
    ] {
        let dir = TempDir::new();
        let mut definition = flow_definition("digest");
        definition["category"] = category.clone();
        write_definition(&dir, "digest", definition);
        let loaded = load_services(
            &services_dir(&dir),
            &crate::platform::limits::test_default(),
        );
        assert!(loaded.registry.get("digest").is_none(), "{category}");
        assert!(
            loaded.issues[0].reason.starts_with("flow.category: "),
            "{:?}",
            loaded.issues
        );
    }
}
