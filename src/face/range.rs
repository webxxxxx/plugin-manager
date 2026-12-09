//! `Range` 头（RFC 9110 §14.1.2）的单段解析（#864/#886/#887）。
//!
//! 两个调用点的解析规则相同，只在「坏区间怎么处理」上分叉，所以策略由调用点
//! 以 [`Policy`] 传入：
//!
//! - [`Policy::Blob`]：内容寻址的输出 blob 下载（`face::asset::json_blob`）。
//!   多段、`bytes=` 之后语法非法、数字非法与显式 `end >= total` 一律 416——
//!   客户端把单段字节当成 `multipart/byteranges`，或把截短的一段当成完整响应，
//!   都比直接回 416 更糟。
//! - [`Policy::Static`]：静态下载（`face::blob`）。多段与语法非法退回 200 全量，
//!   显式 `end >= total` 截到 `total - 1`：面对浏览器/播放器时 RFC 允许的宽松
//!   口径更兼容（#886 记录了两边的取舍）。
//!
//! 解析结果只有三种：[`RangeRequest::Full`]（忽略 `Range`，回 200 全量）、
//! [`RangeRequest::Partial`]（单段命中，回 206）与
//! [`RangeRequest::Unsatisfiable`]（`bytes` 单位成立但区间不可满足，回 416）。

/// `Range` 头的判定结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeRequest {
    /// 不是可解析的 `bytes` 区间：忽略 `Range`，回 200 全量。
    Full,
    /// 单段命中；`start`/`end` 是闭区间，且 `end < total`。
    Partial { start: u64, end: u64 },
    /// `bytes` 单段区间不可满足（越界/反序），调用方回 416。
    Unsatisfiable,
}

/// 两个调用点对「坏区间」的处理策略；解析规则共用，差异只在这里。
#[derive(Debug, Clone, Copy)]
pub(crate) enum Policy {
    /// 输出 blob：严格拒绝（416），显式 `end` 越界也不截断。
    Blob,
    /// 静态下载：宽松回 200 全量，显式 `end` 越界截到 `total - 1`。
    Static,
}

impl Policy {
    /// 坏区间（多段 / 语法非法 / 数字非法）的结果。
    fn malformed(self) -> RangeRequest {
        match self {
            Policy::Blob => RangeRequest::Unsatisfiable,
            Policy::Static => RangeRequest::Full,
        }
    }
}

/// 取 `bytes=` 之后的唯一一段。
///
/// 两个调用点的历史口径有一处不同：输出 blob 认为任何逗号（含尾逗号）都是多段
/// 并拒绝；静态下载先丢掉空段，`bytes=0-1,` 仍算单段。这里按 `policy` 保留，
/// 行为不变优先。
fn spec(rest: &str, policy: Policy) -> Option<&str> {
    let specs: Vec<&str> = rest.split(',').map(str::trim).collect();
    match policy {
        // 多段（含尾逗号）：拒绝，避免 multipart/byteranges 的歧义。
        Policy::Blob if specs.len() != 1 => None,
        Policy::Blob => specs.first().copied(),
        Policy::Static => {
            let mut kept = specs.into_iter().filter(|item| !item.is_empty());
            let spec = kept.next()?;
            kept.next().is_none().then_some(spec)
        }
    }
}

/// 解析一条 `Range` 头，`total` 是表示的总字节数。
///
/// 只接受 RFC 9110 §14.1.2 的三种单段形式；不认识的 range-unit（不是 `bytes`）
/// 按 RFC 9110 §14.2 忽略，回 200 全量。suffix 形式（`bytes=-N`）的 `end` 是
/// 推导出来的，`N` 超过总长仍按 RFC 取整份，不受「显式 `end` 越界」策略影响。
pub(crate) fn parse(value: &str, total: u64, policy: Policy) -> RangeRequest {
    let value = value.trim();
    let rest = match policy {
        // RFC 9110 的 range-unit 不区分大小写；输出 blob 一直按这个口径。
        Policy::Blob => match value.get(..6) {
            Some(prefix) if prefix.eq_ignore_ascii_case("bytes=") => &value[6..],
            _ => return RangeRequest::Full,
        },
        // 静态下载历史上只认小写；这里不动它的行为（#887）。
        Policy::Static => match value.strip_prefix("bytes=") {
            Some(rest) => rest,
            None => return RangeRequest::Full,
        },
    };
    let Some(spec) = spec(rest, policy) else {
        return policy.malformed();
    };
    let Some((first, last)) = spec.split_once('-') else {
        return policy.malformed();
    };
    if first.is_empty() {
        let Ok(suffix) = last.parse::<u64>() else {
            return policy.malformed();
        };
        if suffix == 0 || total == 0 {
            return RangeRequest::Unsatisfiable;
        }
        return RangeRequest::Partial {
            start: total.saturating_sub(suffix),
            end: total - 1,
        };
    }
    let Ok(start) = first.parse::<u64>() else {
        return policy.malformed();
    };
    if start >= total {
        return RangeRequest::Unsatisfiable;
    }
    let end = if last.is_empty() {
        total - 1
    } else {
        match last.parse::<u64>() {
            Ok(end) if end < total => end,
            // 显式 `end` 越界：blob 拒绝（不静默截断），静态下载截到最后一字节。
            Ok(_) => match policy {
                Policy::Blob => return RangeRequest::Unsatisfiable,
                Policy::Static => total - 1,
            },
            Err(_) => return policy.malformed(),
        }
    };
    if end < start {
        return RangeRequest::Unsatisfiable;
    }
    RangeRequest::Partial { start, end }
}

#[cfg(test)]
mod tests {
    use super::{parse, Policy, RangeRequest};

    const POLICIES: [Policy; 2] = [Policy::Blob, Policy::Static];

    fn partial(text: &str, total: u64, policy: Policy) -> Option<(u64, u64)> {
        match parse(text, total, policy) {
            RangeRequest::Partial { start, end } => Some((start, end)),
            _ => None,
        }
    }

    /// 单段 range 的三种形式与 suffix 的整份回落（RFC 9110 §14.1.2），两边一致。
    #[test]
    fn both_policies_agree_on_the_single_range_forms() {
        for policy in POLICIES {
            assert_eq!(partial("bytes=2-5", 10, policy), Some((2, 5)), "{policy:?}");
            assert_eq!(partial("bytes=2-", 10, policy), Some((2, 9)), "{policy:?}");
            assert_eq!(partial("bytes=-3", 10, policy), Some((7, 9)), "{policy:?}");
            assert_eq!(partial("bytes=-30", 10, policy), Some((0, 9)), "{policy:?}");
            // 显式覆盖全量仍是 206（Range 命中），由调用方保持状态码。
            assert_eq!(partial("bytes=0-9", 10, policy), Some((0, 9)), "{policy:?}");
        }
    }

    /// 单元不是 `bytes`（含认不出的写法）与两边都不认识的形式：忽略 Range。
    #[test]
    fn an_unknown_range_unit_is_ignored_by_both_policies() {
        for policy in POLICIES {
            assert_eq!(
                parse("items=0-1", 10, policy),
                RangeRequest::Full,
                "{policy:?}"
            );
            assert_eq!(parse("", 10, policy), RangeRequest::Full, "{policy:?}");
        }
    }

    /// `bytes` 单位成立但区间不可满足：两边都回 416。
    #[test]
    fn an_unsatisfiable_single_range_is_rejected_by_both_policies() {
        for policy in POLICIES {
            for text in ["bytes=10-", "bytes=99-100", "bytes=5-2", "bytes=-0"] {
                assert_eq!(
                    parse(text, 10, policy),
                    RangeRequest::Unsatisfiable,
                    "{text:?} {policy:?}"
                );
            }
            // 总长为 0 时任何单段都不可满足。
            assert_eq!(
                parse("bytes=0-", 0, policy),
                RangeRequest::Unsatisfiable,
                "{policy:?}"
            );
            assert_eq!(
                parse("bytes=-1", 0, policy),
                RangeRequest::Unsatisfiable,
                "{policy:?}"
            );
        }
    }

    /// 两个调用点的分叉点（#887）：坏的写法，blob 416，静态下载退回 200 全量。
    #[test]
    fn the_blob_policy_rejects_what_the_static_policy_ignores() {
        for text in ["bytes=0-1,4-5", "bytes=abc", "bytes=", "bytes=8-x"] {
            assert_eq!(
                parse(text, 10, Policy::Blob),
                RangeRequest::Unsatisfiable,
                "{text:?}"
            );
            assert_eq!(
                parse(text, 10, Policy::Static),
                RangeRequest::Full,
                "{text:?}"
            );
        }
        // 尾逗号：blob 视为多段 416；静态下载丢掉空段后仍是单段 206（旧行为）。
        assert_eq!(
            parse("bytes=0-1,", 10, Policy::Blob),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(partial("bytes=0-1,", 10, Policy::Static), Some((0, 1)));
    }

    /// 显式 `end` 越界：blob 拒绝，静态下载按 RFC 允许的截断。
    #[test]
    fn an_explicit_end_past_the_last_byte_is_rejected_or_clamped_by_policy() {
        assert_eq!(
            parse("bytes=4-999", 10, Policy::Blob),
            RangeRequest::Unsatisfiable
        );
        assert_eq!(partial("bytes=4-999", 10, Policy::Static), Some((4, 9)));
        // suffix 的 end 是推导出来的，两边都不受这条影响。
        for policy in POLICIES {
            assert_eq!(partial("bytes=-30", 10, policy), Some((0, 9)), "{policy:?}");
        }
    }

    /// range-unit 的大小写口径保留调用点差异（行为不变优先，见 `spec` 的注释）。
    #[test]
    fn the_range_unit_case_differs_by_call_site() {
        assert_eq!(partial("BYTES=1-2", 10, Policy::Blob), Some((1, 2)));
        assert_eq!(parse("BYTES=1-2", 10, Policy::Static), RangeRequest::Full);
    }
}
