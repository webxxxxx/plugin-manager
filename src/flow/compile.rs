//! Plan 的静态部分。P0 只做内容哈希；拓扑已由 `validate` 检查，运行期 Plan
//! 在 P1 加入。

use sha2::{Digest, Sha256};

use super::doc::FlowDoc;

/// 内容哈希：去掉 `layout`（编辑器坐标）与 `meta`（展示信息）后算。
pub fn content_hash(doc: &FlowDoc) -> String {
    let mut canonical = doc.clone();
    canonical.layout = None;
    canonical.meta = None;
    let bytes = serde_json::to_vec(&canonical).unwrap_or_default();
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(7 + digest.len() * 2);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flow::doc::Meta;
    use crate::flow::validate::parse;
    use serde_json::json;

    fn doc() -> FlowDoc {
        parse(json!({
            "ir": "flow/2.0",
            "id": "demo",
            "version": "1.0.0",
            "contract": {},
            "interface": {},
            "graph": {
                "nodes": [{"id": "only", "kind": "task", "uses": "http.get@1"}],
                "edges": []
            }
        }))
        .expect("doc")
    }

    #[test]
    fn layout_and_meta_do_not_change_the_hash() {
        let mut first = doc();
        first.layout = Some(json!({"schema": 1}));
        first.meta = Some(Meta {
            title: "one".into(),
            ..Default::default()
        });
        let mut second = doc();
        second.meta = Some(Meta {
            title: "two".into(),
            ..Default::default()
        });
        assert_eq!(content_hash(&first), content_hash(&second));
    }

    #[test]
    fn different_graphs_have_different_hashes() {
        let first = doc();
        let mut second = doc();
        second.version = "1.0.1".into();
        assert_ne!(content_hash(&first), content_hash(&second));
    }
}
