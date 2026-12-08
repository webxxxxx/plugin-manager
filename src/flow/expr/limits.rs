//! 表达式求值的上限词汇（#792）：默认值与 daemon 配置的映射。

/// 一次求值的上限，防止恶意文档用巨大数组把执行拖住。
///
/// 默认值与历史写死常量一致；daemon 用 `flow_eval_max_ops` /
/// `flow_eval_max_collection_items` / `flow_eval_max_reduce_bytes` 配置调高
/// （例如把 1 MB 数字文件拆成十几万项再聚合）。`stream.fold` 始终用默认值，
/// 不走 daemon 配置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// 一次求值允许的表达式节点步数。
    pub max_ops: usize,
    /// 集合算子一次最多处理的项数。
    pub max_collection_items: usize,
    /// `$reduce` 累加器的序列化字节上限。
    pub max_reduce_bytes: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_ops: 100_000,
            max_collection_items: 1_000,
            max_reduce_bytes: 1024 * 1024,
        }
    }
}

impl From<crate::platform::settings::EvalSettings> for Limits {
    fn from(settings: crate::platform::settings::EvalSettings) -> Limits {
        Limits {
            max_ops: settings.max_ops,
            max_collection_items: settings.max_collection_items,
            max_reduce_bytes: settings.max_reduce_bytes,
        }
    }
}
