//! 槽内的调用统计（ADR-0024）。
//!
//! 指标记在槽上：只有槽自己的事件循环写这些字段，状态投影与发线读的是同一份
//! 数据，因此不需要原子，也没有第二个计数器。内置 `svc` 不走槽（`exec: None`），
//! 它的同步应答不出现任何统计里。
//!
//! 耗时口径：从槽把 `tools/call` 帧写给服务那一刻起，到完成/超时/失败；**不含**
//! 控制通道里的排队时间（那段时间今天不可观测）。
//!
//! 能力名来自插件 manifest，是外部输入：只保留调用次数最多的
//! [`CAPABILITY_BUCKETS`] 个，其余进 `other`；工作集有硬上限，名字长度也有上限，
//! 再多的能力也不会撑大内存。

use std::collections::BTreeMap;

use crate::kernel::failure::{Class, Failure};
use crate::kernel::registry::valid_capability_name;

use super::Slot;

/// 发线时按调用次数保留的能力个数；其余进 `other` 桶。
const CAPABILITY_BUCKETS: usize = 32;
/// 插桶时允许暂时多留一倍：后来变热的能力要先有位置进来，下一次发线再收敛到
/// [`CAPABILITY_BUCKETS`]。这个上限就是「再多的能力也撑不爆内存」的硬边界。
const CAPABILITY_WORKING_SET: usize = CAPABILITY_BUCKETS * 2;
/// 能力名的字节上限。manifest 校验只管字符集、不管长度（`valid_capability_name`），
/// 而统计是内存里的常驻结构，所以这里再压一条长度上限；超长名字进 `other`。
const MAX_CAPABILITY_NAME_BYTES: usize = 64;

/// 一个槽的累计调用指标。
pub(super) struct CallStats {
    /// 计数窗口的起点（单调毫秒）：第一次调用尝试（发出或在发线前被拒）时确定。
    /// `None` 表示还没有调用，`age_s` 记为 0。
    since_ms: Option<u64>,
    /// 按内核失败类别分桶的错误数；键是 `Class` 本身，不是它的名字（#886）。
    errors: BTreeMap<Class, u64>,
    /// 所有已完成调用的耗时总和（毫秒）。发线前被拒的调用不累计耗时。
    duration_sum_ms: u64,
    /// 最长的一次调用耗时（毫秒）。发线前被拒的调用不参与。
    duration_max_ms: u64,
    /// 最后一次调用尝试（发出或在发线前被拒）的时刻（单调毫秒）。
    last_at_ms: Option<u64>,
    /// 按能力的调用次数，最多 [`CAPABILITY_WORKING_SET`] 个键。
    capabilities: BTreeMap<String, u64>,
    /// 归并桶：被挤出的能力名与不合法名字的调用次数。
    other_calls: u64,
}

impl CallStats {
    pub(super) fn new() -> Self {
        CallStats {
            since_ms: None,
            errors: BTreeMap::new(),
            duration_sum_ms: 0,
            duration_max_ms: 0,
            last_at_ms: None,
            capabilities: BTreeMap::new(),
            other_calls: 0,
        }
    }

    /// 一次调用帧成功写给服务。计数从这一刻起算，`last_at` 也在这里更新。
    pub(super) fn dispatched(&mut self, capability: &str, now_ms: u64) {
        if self.since_ms.is_none() {
            self.since_ms = Some(now_ms);
        }
        self.last_at_ms = Some(now_ms);
        self.bucket(capability);
    }

    /// 一次调用在把帧写给服务之前就被拒绝（#886 / #180）：算一次调用、按失败
    /// 类别记一个错误，但**不**累计耗时——没有发出的调用没有「从写帧到完成」
    /// 的耗时（ADR-0024 的耗时口径）。
    pub(super) fn rejected(&mut self, capability: &str, class: Class, now_ms: u64) {
        if self.since_ms.is_none() {
            self.since_ms = Some(now_ms);
        }
        self.last_at_ms = Some(now_ms);
        self.bucket(capability);
        let count = self.errors.entry(class).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// 一次调用结束（成功、失败或超时）：累计耗时，失败时按类别记一次。
    ///
    /// `error` 是失败类别；`None` 表示成功。
    pub(super) fn completed(&mut self, started_at_ms: u64, now_ms: u64, error: Option<Class>) {
        let elapsed = now_ms.saturating_sub(started_at_ms);
        self.duration_sum_ms = self.duration_sum_ms.saturating_add(elapsed);
        self.duration_max_ms = self.duration_max_ms.max(elapsed);
        if let Some(class) = error {
            let count = self.errors.entry(class).or_insert(0);
            *count = count.saturating_add(1);
        }
    }

    /// 调用总数。能力桶是唯一来源：归并桶与各能力之和恒等于总次数。
    fn calls(&self) -> u64 {
        self.capabilities
            .values()
            .fold(self.other_calls, |total, count| {
                total.saturating_add(*count)
            })
    }

    fn errors_total(&self) -> u64 {
        self.errors
            .values()
            .fold(0u64, |total, count| total.saturating_add(*count))
    }

    /// 记一次能力调用。名字不合法或超长进归并桶；工作集满了先收敛到前 32。
    fn bucket(&mut self, capability: &str) {
        if capability.len() > MAX_CAPABILITY_NAME_BYTES || !valid_capability_name(capability) {
            self.other_calls = self.other_calls.saturating_add(1);
            return;
        }
        if let Some(count) = self.capabilities.get_mut(capability) {
            *count = count.saturating_add(1);
            return;
        }
        if self.capabilities.len() >= CAPABILITY_WORKING_SET {
            self.compact();
        }
        self.capabilities.insert(capability.to_string(), 1);
    }

    /// 只留调用次数最多的 [`CAPABILITY_BUCKETS`] 个能力，其余次数进归并桶。
    /// 次数相同按名字排序，发线输出因此是确定的。
    fn compact(&mut self) {
        if self.capabilities.len() <= CAPABILITY_BUCKETS {
            return;
        }
        let mut buckets: Vec<(String, u64)> =
            std::mem::take(&mut self.capabilities).into_iter().collect();
        buckets.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(&right.0)));
        for (index, (name, count)) in buckets.into_iter().enumerate() {
            if index < CAPABILITY_BUCKETS {
                self.capabilities.insert(name, count);
            } else {
                self.other_calls = self.other_calls.saturating_add(count);
            }
        }
    }

    /// 一行统计的消息体：`<id> calls=... errors=... ...`。
    ///
    /// `in_flight` 由发线现读 `pending` 表，不在这里另存计数器。键的顺序固定：
    /// ADR-0024 的六列（计数、错误、在飞、总和、最大、累计秒数），然后是
    /// `last_s_ago`，再按固定顺序列出非零的错误分桶与能力分桶。
    pub(super) fn message(&mut self, id: &str, now_ms: u64, in_flight: usize) -> String {
        self.compact();
        let calls = self.calls();
        let errors = self.errors_total();
        let age_s = self
            .since_ms
            .map(|since| now_ms.saturating_sub(since) / 1000)
            .unwrap_or(0);
        let last_s_ago = match self.last_at_ms {
            Some(at) => (now_ms.saturating_sub(at) / 1000).to_string(),
            None => "-".to_string(),
        };
        let mut message = format!(
            "{} calls={} errors={} in_flight={} sum_ms={} max_ms={} age_s={} last_s_ago={}",
            id,
            calls,
            errors,
            in_flight,
            self.duration_sum_ms,
            self.duration_max_ms,
            age_s,
            last_s_ago,
        );
        // 错误桶按 `Class::ALL` 的固定顺序输出（与内核类别表同源）。
        let mut known = 0u64;
        for class in Class::ALL {
            let count = self.errors.get(&class).copied().unwrap_or(0);
            if count > 0 {
                known = known.saturating_add(count);
                message.push_str(&format!(" err.{}={}", class.as_str(), count));
            }
        }
        // 兜底只为将来往 `Class` 里加类别、却忘了同步 `Class::ALL` 的构建
        // （生产路径今天不可达）：不能让发线因为一个没见过的类别失败。
        let unknown = errors.saturating_sub(known);
        if unknown > 0 {
            message.push_str(&format!(" err_other={}", unknown));
        }
        // 能力桶按调用次数从多到少输出：第一项就是被调得最多的能力。
        let mut buckets: Vec<(&str, u64)> = self
            .capabilities
            .iter()
            .filter(|(_, count)| **count > 0)
            .map(|(name, count)| (name.as_str(), *count))
            .collect();
        buckets.sort_by(|left, right| right.1.cmp(&left.1).then_with(|| left.0.cmp(right.0)));
        for (name, count) in buckets {
            message.push_str(&format!(" cap.{}={}", name, count));
        }
        if self.other_calls > 0 {
            message.push_str(&format!(" cap_other={}", self.other_calls));
        }
        message
    }
}

impl Slot {
    /// 一行统计的消息体（服务 id 打头）。在飞数在这里现读 `pending` 表，
    /// 不另存计数器（ADR-0024）。
    pub(crate) fn stats_line(&mut self, now_ms: u64) -> String {
        self.stats.message(&self.id, now_ms, self.pending.len())
    }

    /// 一次 `tools/call` 帧成功写给服务；耗时从这里起算。
    pub(super) fn note_dispatched(&mut self, capability: &str, now_ms: u64) {
        self.stats.dispatched(capability, now_ms);
    }

    /// 一次调用在发线前被拒（#886）：计一次调用与一个错误桶，耗时记 0。
    pub(super) fn note_rejected(&mut self, capability: &str, class: Class, now_ms: u64) {
        self.stats.rejected(capability, class, now_ms);
    }

    /// 一次调用结束；`failure` 为 `None` 表示成功。
    pub(super) fn note_completed(
        &mut self,
        started_at_ms: u64,
        now_ms: u64,
        failure: Option<&Failure>,
    ) {
        self.stats
            .completed(started_at_ms, now_ms, failure.map(|failure| failure.class));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats() -> CallStats {
        CallStats::new()
    }

    #[test]
    fn a_successful_call_counts_once_and_takes_its_duration() {
        let mut stats = stats();
        stats.dispatched("echo", 1_000);
        stats.completed(1_000, 1_250, None);

        assert_eq!(stats.calls(), 1);
        assert_eq!(stats.errors_total(), 0);
        assert_eq!(stats.duration_sum_ms, 250);
        assert_eq!(stats.duration_max_ms, 250);
        assert_eq!(stats.last_at_ms, Some(1_000));
        assert_eq!(
            stats.message("demo", 3_000, 0),
            "demo calls=1 errors=0 in_flight=0 sum_ms=250 max_ms=250 age_s=2 last_s_ago=2 cap.echo=1"
        );
    }

    #[test]
    fn a_failed_call_adds_its_class_bucket_and_its_duration() {
        let mut stats = stats();
        stats.dispatched("echo", 1_000);
        stats.completed(1_000, 1_400, Some(Class::ImplementationError));
        stats.dispatched("echo", 2_000);
        stats.completed(2_000, 2_050, Some(Class::Timeout));

        assert_eq!(stats.calls(), 2);
        assert_eq!(stats.errors_total(), 2);
        assert_eq!(stats.duration_sum_ms, 450);
        assert_eq!(stats.duration_max_ms, 400);
        assert_eq!(
            stats.message("demo", 3_000, 1),
            "demo calls=2 errors=2 in_flight=1 sum_ms=450 max_ms=400 age_s=2 last_s_ago=1 \
             err.timeout=1 err.implementation_error=1 cap.echo=2"
        );
    }

    /// #886 / #180：发线前被拒的调用也算一次调用与一个错误桶，但耗时记 0——
    /// 没有发出的调用没有「从写帧到完成」的耗时。
    #[test]
    fn a_refused_call_counts_once_and_adds_no_duration() {
        let mut stats = stats();
        stats.rejected("ghost", Class::ImplementationError, 1_000);
        stats.rejected("echo", Class::NotRunning, 1_100);

        assert_eq!(stats.calls(), 2);
        assert_eq!(stats.errors_total(), 2);
        assert_eq!(stats.duration_sum_ms, 0);
        assert_eq!(stats.duration_max_ms, 0);
        assert_eq!(stats.last_at_ms, Some(1_100));
        let line = stats.message("demo", 2_000, 0);
        assert!(line.contains("err.implementation_error=1"), "{line}");
        assert!(line.contains("err.not_running=1"), "{line}");
        assert!(line.contains("cap.ghost=1"), "{line}");
        assert!(line.contains("cap.echo=1"), "{line}");
    }

    /// 写侧与 `svc stats` 的读侧用同一个解析器回读：整行经过日志契约的
    /// 格式列之后仍能还原成同一份指标，键名没有第二套。
    #[test]
    fn the_reader_parses_back_the_line_the_writer_emits() {
        let mut stats = stats();
        stats.dispatched("echo", 1_000);
        stats.completed(1_000, 1_250, Some(Class::Timeout));
        stats.dispatched("echo", 2_000);
        stats.completed(2_000, 2_050, None);
        let message = stats.message("demo", 2_100, 1);
        let line = crate::platform::log::format_line(
            1_700_000_000_000,
            crate::platform::log::Level::Info,
            crate::platform::stats_line::SOURCE,
            &message,
        );

        let parsed =
            crate::platform::stats_line::parse(&line).expect("the writer's own line must parse");
        assert_eq!(parsed.service, "demo");
        assert_eq!(parsed.calls, 2);
        assert_eq!(parsed.errors, 1);
        assert_eq!(parsed.in_flight, 1);
        assert_eq!(parsed.sum_ms, 300);
        assert_eq!(parsed.max_ms, 250);
        assert_eq!(parsed.age_s, 1);
        assert_eq!(parsed.last_s_ago, Some(0));
        assert_eq!(parsed.buckets["err.timeout"], 1);
        assert_eq!(parsed.buckets["cap.echo"], 2);
    }

    #[test]
    fn in_flight_is_part_of_the_line_and_zero_before_the_first_call() {
        let mut stats = stats();
        assert_eq!(
            stats.message("demo", 0, 0),
            "demo calls=0 errors=0 in_flight=0 sum_ms=0 max_ms=0 age_s=0 last_s_ago=-"
        );
        stats.dispatched("echo", 0);
        assert!(stats.message("demo", 0, 2).contains("in_flight=2"));
    }

    #[test]
    fn more_than_thirty_two_capabilities_keep_the_hottest_and_fold_the_rest() {
        let mut stats = stats();
        // 一个热能力 + 39 个各调用一次的能力：共 40 个名字，工作集内不提前收敛。
        for _ in 0..40 {
            stats.dispatched("hot", 0);
        }
        for index in 0..39 {
            stats.dispatched(&format!("cap_{}", index), 0);
        }
        assert_eq!(stats.calls(), 79);

        let line = stats.message("demo", 0, 0);
        let named = line.matches(" cap.").count();
        assert_eq!(named, CAPABILITY_BUCKETS, "{line}");
        assert!(line.contains("cap.hot=40"), "{line}");
        assert!(line.contains("cap_other=8"), "{line}");
        // 最热的那个排在第一项。
        let first = line
            .split(" cap.")
            .nth(1)
            .expect("at least one capability bucket");
        assert!(first.starts_with("hot=40"), "{line}");
    }

    /// 恰好比上限多一个：前 32 个留下，第 33 个进 `other`。这是「32 + other」
    /// 的边界，比 40 个的用例更贴近上限。
    #[test]
    fn exactly_one_capability_over_the_limit_goes_to_other() {
        let mut stats = stats();
        for index in 0..32 {
            stats.dispatched(&format!("cap_{:02}", index), 0);
            stats.dispatched(&format!("cap_{:02}", index), 0);
        }
        stats.dispatched("last", 0);

        assert_eq!(stats.calls(), 65);
        let line = stats.message("demo", 0, 0);
        assert_eq!(line.matches(" cap.").count(), CAPABILITY_BUCKETS, "{line}");
        assert!(line.contains("cap_other=1"), "{line}");
        assert!(!line.contains("cap.last"), "{line}");
    }

    /// ADR-0024 的耗时口径：从帧写给服务那一刻起算，**不含**控制通道里的排队。
    /// 这里的调用在通道里排了 5 秒才发出，只记发出后的 100 毫秒。
    #[test]
    fn queue_time_before_the_frame_is_written_is_not_counted() {
        let mut stats = stats();
        stats.dispatched("echo", 5_000);
        stats.completed(5_000, 5_100, None);

        assert_eq!(stats.duration_sum_ms, 100);
        assert_eq!(stats.duration_max_ms, 100);
        // 累计窗口也从发出那一刻起算，不把排队时间算进 age_s。
        let line = stats.message("demo", 5_100, 0);
        assert!(line.contains("sum_ms=100"), "{line}");
        assert!(line.contains("max_ms=100"), "{line}");
        assert!(line.contains("age_s=0"), "{line}");
    }

    #[test]
    fn a_working_set_never_grows_past_the_hard_bound() {
        let mut stats = stats();
        for index in 0..500 {
            stats.dispatched(&format!("capability_{}", index), 0);
        }
        assert_eq!(stats.calls(), 500);
        assert!(
            stats.capabilities.len() <= CAPABILITY_WORKING_SET,
            "the working set must stay bounded: {}",
            stats.capabilities.len()
        );
        let line = stats.message("demo", 0, 0);
        assert_eq!(line.matches(" cap.").count(), CAPABILITY_BUCKETS, "{line}");
    }

    #[test]
    fn a_capability_name_that_is_not_a_bare_word_folds_into_other() {
        let mut stats = stats();
        for name in ["a b", "", "Ping", "svc.foo", &"x".repeat(80)] {
            stats.dispatched(name, 0);
        }
        assert_eq!(stats.calls(), 5);
        let line = stats.message("demo", 0, 0);
        assert!(line.contains("cap_other=5"), "{line}");
        assert_eq!(line.matches(" cap.").count(), 0, "{line}");
    }
}
