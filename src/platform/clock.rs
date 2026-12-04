//! The clock seam (S8): one production source of "now".
//!
//! The supervisor runs on monotonic milliseconds; the runtime records, the
//! status projection and the adoption conversion all need epoch seconds. The
//! two are captured **together** once per tick into [`Now`], so every
//! conversion afterwards is a pure function of the same pair — no conversion
//! reads the wall clock a second time.
//!
//! [`Clock`] is constructed once at the composition root and passed by
//! reference to the paths that wait on time (the supervisor loop and its
//! blocking start/stop waits). It is not a field on `Daemon` and not a trait:
//! time is a parameter. See `docs/adr/0020-time-is-a-parameter-not-a-trait.md`.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// One instant in both domains, captured together by [`Clock::now`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Now {
    /// Milliseconds since the daemon started (the supervisor's timeline).
    pub mono_ms: u64,
    /// Whole epoch seconds at the same instant.
    pub epoch_secs: u64,
    /// 这个时刻的亚秒部分（0..1000）。
    ///
    /// 留着它，换算回单调时间线时才能**只除一次**：分别截断两个整秒半段会
    /// 让同一个时间戳在一秒内于 `T` 与 `T + 1` 之间摆动，而每个比较快照的
    /// 消费者都会把这种摆动读成一次变化（#561）。
    pub epoch_frac_ms: u16,
}

impl Now {
    /// A fixed pair, for tests and for callers that never had a clock.
    #[cfg(test)]
    pub(crate) fn at(mono_ms: u64, epoch_secs: u64) -> Self {
        Now {
            mono_ms,
            epoch_secs,
            epoch_frac_ms: 0,
        }
    }

    /// 把监督侧的单调时间戳换算成 epoch 秒。
    ///
    /// 减法在毫秒上做完再除一次：分别对两个整秒半段取整，正是让同一个值
    /// 在一秒内于 `T` 与 `T + 1` 之间交替的原因（#561）。
    pub(crate) fn epoch_of(&self, mono_ms: u64) -> u64 {
        let epoch_ms = self
            .epoch_secs
            .saturating_mul(1000)
            .saturating_add(u64::from(self.epoch_frac_ms));
        epoch_ms.saturating_sub(self.mono_ms.saturating_sub(mono_ms)) / 1000
    }

    /// The inverse of [`Now::epoch_of`]: epoch seconds back to a monotonic
    /// stamp.
    pub(crate) fn mono_of(&self, epoch_secs: u64) -> u64 {
        self.mono_ms.saturating_sub(
            self.epoch_secs
                .saturating_sub(epoch_secs)
                .saturating_mul(1000),
        )
    }
}

/// The daemon's single clock: one monotonic origin, read together with the wall
/// clock on every `now()`. Reading the wall clock per call keeps a system time
/// adjustment visible to the projection; capturing both fields once keeps the
/// two domains consistent for all conversions that follow.
///
/// `Clock` is `Copy`: the logger holds its own copy so a log line never needs
/// the supervisor's `Now` (ADR-0022). A fixed clock exists for tests that
/// assert the exact bytes of a log line.
#[derive(Clone, Copy)]
pub(crate) struct Clock {
    origin: Instant,
    fixed_epoch_ms: Option<u64>,
}

impl Clock {
    pub(crate) fn boot() -> Self {
        Clock {
            origin: Instant::now(),
            fixed_epoch_ms: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn fixed(epoch_ms: u64) -> Self {
        Clock {
            origin: Instant::now(),
            fixed_epoch_ms: Some(epoch_ms),
        }
    }

    pub(crate) fn now(&self) -> Now {
        let epoch_ms = self.epoch_ms();
        Now {
            mono_ms: self.origin.elapsed().as_millis() as u64,
            epoch_secs: epoch_ms / 1000,
            epoch_frac_ms: (epoch_ms % 1000) as u16,
        }
    }

    /// Wall-clock milliseconds since the Unix epoch.
    ///
    /// This is the log line's time column (ADR-0022). It is I/O metadata, not a
    /// state input, which is why it is a projection on the injected clock
    /// instead of another `Now` field every caller has to thread through.
    pub(crate) fn epoch_ms(&self) -> u64 {
        if let Some(fixed) = self.fixed_epoch_ms {
            return fixed;
        }
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0)
    }
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` from epoch milliseconds.
///
/// The log stamp, the HTTP date codec and the flow run records all need one
/// ISO-8601 spelling, so the formatter lives on the time seam.
pub(crate) fn iso8601(epoch_ms: u64) -> String {
    let seconds = epoch_ms / 1000;
    let millis = epoch_ms % 1000;
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        year,
        month,
        day,
        rest / 3600,
        (rest % 3600) / 60,
        rest % 60,
        millis
    )
}

/// Howard Hinnant's `civil_from_days`: days since 1970-01-01 to `(year, month, day)`.
///
/// The log stamp and the HTTP date codec need the same conversion, so it lives on
/// the time seam instead of once per writer (#325).
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = month_prime + if month_prime < 10 { 3 } else { -9 };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    use super::{Clock, Now};

    #[test]
    fn epoch_and_monotonic_round_trip_through_one_pair() {
        let now = Now::at(120_000, 1_700_000_000);

        // 90.5 秒前的时间戳落在 1_699_999_909 这一秒；1_699_999_910 那
        // 一秒从 now 前 90 秒（mono 30_000）开始。
        assert_eq!(now.epoch_of(29_500), 1_699_999_909);
        assert_eq!(now.mono_of(1_699_999_910), 30_000);

        // The current instant is itself in both domains.
        assert_eq!(now.epoch_of(now.mono_ms), now.epoch_secs);
        assert_eq!(now.mono_of(now.epoch_secs), now.mono_ms);
    }

    #[test]
    fn anchoring_a_stamp_does_not_jitter_at_second_boundaries() {
        // #561：同一个 (epoch_ms - mono_ms) 偏移下，同一个单调时间戳必须稳定
        // 换算成同一个 epoch 秒。旧实现分别对两半取整，会在一秒内给出 T 与
        // T+1，快照因此每 250 ms 都被判成「变了」。
        let since_ms = 9_300u64;
        let base_epoch_ms = 1_700_000_000_500u64;
        let base_mono_ms = 10_000u64;
        let mut seen = std::collections::BTreeSet::new();
        for step in 0..1_000u64 {
            let epoch_ms = base_epoch_ms + step;
            let now = Now {
                mono_ms: base_mono_ms + step,
                epoch_secs: epoch_ms / 1000,
                epoch_frac_ms: (epoch_ms % 1000) as u16,
            };
            seen.insert(now.epoch_of(since_ms));
        }
        assert_eq!(
            seen.len(),
            1,
            "epoch_of jitters within one second: {seen:?}"
        );
        assert_eq!(seen.into_iter().next(), Some(1_699_999_999));
    }

    #[test]
    fn conversions_never_underflow_on_a_clock_that_moved_backwards() {
        let now = Now::at(1_000, 10);

        // A stamp "after now" clamps instead of wrapping.
        assert_eq!(now.epoch_of(5_000), 10);
        // An epoch "after now" clamps instead of wrapping.
        assert_eq!(now.mono_of(20), 1_000);
    }

    #[test]
    fn a_booted_clock_moves_forward_and_keeps_epoch_seconds_sane() {
        let clock = Clock::boot();
        let first = clock.now();
        let second = clock.now();

        assert!(second.mono_ms >= first.mono_ms);
        assert!(second.epoch_secs >= first.epoch_secs);
        assert!(first.epoch_secs > 1_600_000_000, "wall clock is set");
    }
}
