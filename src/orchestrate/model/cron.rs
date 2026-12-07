//! 6 段 cron 解析器与自带的公历换算。
//!
//! 字段顺序固定为 `秒 分 时 日 月 周`，秒段是新增的最小粒度。v1 仍然没有 IANA 时区与
//! DST：触发器只带固定 offset（`+HH:MM` / `-HH:MM`，默认 UTC），所以“下一次触发”是
//! epoch 秒的纯函数。解析器在八年窗口内找下一个匹配秒；加载期触发器校验会拒绝窗口内
//! 永不匹配的表达式（例如 2 月 30 日），而不是让它无限挂着。
//!
//! 不引入依赖：字段解析与公历换算都和它们服务的调度放在一起。

/// 一条解析并校验过的 6 段 cron 表达式，附带固定 UTC offset。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cron {
    seconds: Vec<u32>,
    minutes: Vec<u32>,
    hours: Vec<u32>,
    days: Vec<u32>,
    months: Vec<u32>,
    weekdays: Vec<u32>,
    /// Vixie's star flags: true when the field starts with "*" (including
    /// "*/2"). When either flag is set the two day fields are ANDed; only two
    /// non-star fields fall back to POSIX's "or". A stepped field still selects
    /// its values, so "*/2" keeps filtering the days.
    dom_star: bool,
    dow_star: bool,
    /// Seconds east of UTC, in -12:00..=+14:00.
    offset_secs: i32,
}

impl Cron {
    /// The wire name of this trigger kind.
    pub fn kind(&self) -> &'static str {
        "cron"
    }

    /// 严格晚于 `from_epoch_secs` 的下一个匹配秒（epoch 秒）；八年内没有匹配则返回
    /// None。
    pub fn next_after(&self, from_epoch_secs: u64) -> Option<u64> {
        // 在本地墙钟秒里计算。候选从“输入 + 1 秒”开始，所以在匹配秒上武装也不会
        // 立刻触发。
        let local_from = i64::try_from(from_epoch_secs)
            .ok()?
            .checked_add(i64::from(self.offset_secs))?;
        let start = local_from.checked_add(1)?;
        let start_day = start.div_euclid(86_400);
        let start_sod = start.rem_euclid(86_400);
        // 八年覆盖所有会重复出现的公历组合；窗口内一次都不出现的匹配按定义就是
        // 不可能的日期。
        for delta in 0..=(366 * 8 + 1) {
            let day = start_day + delta;
            let (_, month, day_of_month) = civil_from_days(day);
            if !self.months.contains(&month) {
                continue;
            }
            if !self.day_matches(day_of_month, weekday(day)) {
                continue;
            }
            let earliest = if delta == 0 { start_sod } else { 0 };
            for &hour in &self.hours {
                for &minute in &self.minutes {
                    for &second in &self.seconds {
                        let sod =
                            i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
                        if sod < earliest {
                            continue;
                        }
                        let epoch = i128::from(day) * 86_400 + i128::from(sod)
                            - i128::from(self.offset_secs);
                        return u64::try_from(epoch).ok();
                    }
                }
            }
        }
        None
    }

    fn day_matches(&self, day: u32, weekday: u32) -> bool {
        let dom = self.days.contains(&day);
        let dow = self.weekdays.contains(&weekday);
        if self.dom_star || self.dow_star {
            // A starred field is "every value" only after its step is applied;
            // ANDing keeps "*/2" or "1" in force (Vixie cron's rule, which also
            // makes two starred fields mean every day).
            dom && dow
        } else {
            dom || dow
        }
    }
}

/// 解析一条表达式。`tz` 为 None（UTC）或固定偏移 `+HH:MM` / `-HH:MM`。
pub fn parse(expr: &str, tz: Option<&str>) -> Result<Cron, String> {
    let offset_secs = parse_offset(tz)?;
    let expr = expr.trim();
    let expanded = macro_expand(expr)?;
    let fields: Vec<&str> = expanded.split_whitespace().collect();
    if fields.len() != 6 {
        return Err(format!(
            "cron expression must have 6 fields (second minute hour dom month dow), got {}",
            fields.len()
        ));
    }
    let (seconds, _) = parse_field(fields[0], 0, 59, None, "second")?;
    let (minutes, _) = parse_field(fields[1], 0, 59, None, "minute")?;
    let (hours, _) = parse_field(fields[2], 0, 23, None, "hour")?;
    let (days, dom_star) = parse_field(fields[3], 1, 31, None, "day of month")?;
    let (months, _) = parse_field(fields[4], 1, 12, Some(MONTHS), "month")?;
    let (weekdays, dow_star) = parse_field(fields[5], 0, 7, Some(WEEKDAYS), "day of week")?;
    if seconds.is_empty()
        || minutes.is_empty()
        || hours.is_empty()
        || days.is_empty()
        || months.is_empty()
        || weekdays.is_empty()
    {
        return Err("cron field selects no value".into());
    }
    let mut weekdays = weekdays;
    // POSIX 同时接受 0 和 7 表示周日。
    for value in &mut weekdays {
        if *value == 7 {
            *value = 0;
        }
    }
    weekdays.sort_unstable();
    weekdays.dedup();
    Ok(Cron {
        seconds,
        minutes,
        hours,
        days,
        months,
        weekdays,
        dom_star,
        dow_star,
        offset_secs,
    })
}

const MONTHS: &[(&str, u32)] = &[
    ("JAN", 1),
    ("FEB", 2),
    ("MAR", 3),
    ("APR", 4),
    ("MAY", 5),
    ("JUN", 6),
    ("JUL", 7),
    ("AUG", 8),
    ("SEP", 9),
    ("OCT", 10),
    ("NOV", 11),
    ("DEC", 12),
];

const WEEKDAYS: &[(&str, u32)] = &[
    ("SUN", 0),
    ("MON", 1),
    ("TUE", 2),
    ("WED", 3),
    ("THU", 4),
    ("FRI", 5),
    ("SAT", 6),
];

fn macro_expand(expr: &str) -> Result<String, String> {
    let lower = expr.to_ascii_lowercase();
    let replacement = match lower.as_str() {
        "@hourly" => "0 0 * * * *",
        "@daily" => "0 0 0 * * *",
        "@weekly" => "0 0 0 * * 0",
        "@monthly" => "0 0 0 1 * *",
        "@yearly" => "0 0 0 1 1 *",
        _ if lower.starts_with('@') => return Err(format!("unknown cron macro \"{expr}\"")),
        _ => return Ok(expr.to_string()),
    };
    Ok(replacement.to_string())
}

fn parse_offset(tz: Option<&str>) -> Result<i32, String> {
    let Some(tz) = tz else {
        return Ok(0);
    };
    if tz == "UTC" || tz == "Z" || tz == "+00:00" || tz == "-00:00" {
        return Ok(0);
    }
    let bytes = tz.as_bytes();
    if bytes.len() != 6 || (bytes[0] != b'+' && bytes[0] != b'-') || bytes[3] != b':' {
        return Err(format!(
            "time zone \"{tz}\" must be UTC or a fixed offset like +08:00"
        ));
    }
    let hour: i32 = tz[1..3]
        .parse()
        .map_err(|_| format!("time zone \"{tz}\" has an invalid hour"))?;
    let minute: i32 = tz[4..6]
        .parse()
        .map_err(|_| format!("time zone \"{tz}\" has an invalid minute"))?;
    if minute > 59 {
        return Err(format!("time zone \"{tz}\" has an invalid minute"));
    }
    let seconds = hour * 3600 + minute * 60;
    let seconds = if bytes[0] == b'-' { -seconds } else { seconds };
    if !(-12 * 3600..=14 * 3600).contains(&seconds) {
        return Err(format!(
            "time zone \"{tz}\" is outside the fixed offset range -12:00..+14:00"
        ));
    }
    Ok(seconds)
}

fn parse_field(
    text: &str,
    min: u32,
    max: u32,
    names: Option<&[(&str, u32)]>,
    what: &str,
) -> Result<(Vec<u32>, bool), String> {
    let star = text.starts_with('*');
    let mut values = Vec::new();
    for item in text.split(',') {
        if item.is_empty() {
            return Err(format!("cron {what} field has an empty list item"));
        }
        let (base, step, has_step) = match item.split_once('/') {
            Some((base, step)) => {
                let step: u32 = step
                    .parse()
                    .map_err(|_| format!("cron {what} field has an invalid step"))?;
                if step == 0 {
                    return Err(format!("cron {what} field step must be at least 1"));
                }
                (base, step, true)
            }
            None => (item, 1, false),
        };
        let (start, end) = if base == "*" {
            (min, max)
        } else if let Some((left, right)) = base.split_once('-') {
            let start = field_value(left, names, what)?;
            let end = field_value(right, names, what)?;
            if start > end {
                return Err(format!("cron {what} field range goes backwards"));
            }
            (start, end)
        } else {
            let start = field_value(base, names, what)?;
            // A bare value selects one value; a bare value with a step means
            // "from this value to the field maximum", the POSIX shorthand.
            (start, if has_step { max } else { start })
        };
        if start < min || end > max {
            return Err(format!("cron {what} field value is outside {min}..={max}"));
        }
        let mut value = start;
        while value <= end {
            values.push(value);
            match value.checked_add(step) {
                Some(next) => value = next,
                None => break,
            }
        }
    }
    values.sort_unstable();
    values.dedup();
    Ok((values, star))
}

fn field_value(text: &str, names: Option<&[(&str, u32)]>, what: &str) -> Result<u32, String> {
    if let Some(names) = names {
        let upper = text.to_ascii_uppercase();
        if let Some((_, value)) = names.iter().find(|(name, _)| *name == upper) {
            return Ok(*value);
        }
    }
    text.parse()
        .map_err(|_| format!("cron {what} field has an invalid value \"{text}\""))
}

fn weekday(days_since_epoch: i64) -> u32 {
    // 1970-01-01 was a Thursday; with 0 = Sunday that is 4.
    (days_since_epoch + 4).rem_euclid(7) as u32
}

#[cfg(test)]
fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

#[cfg(test)]
fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Howard Hinnant's civil_from_days (days since 1970-01-01).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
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
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = i64::from((month + 9) % 12);
    let day_of_year = (153 * month_prime + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(expr: &str) -> Cron {
        parse(expr, None).expect("valid cron")
    }

    /// 2024-01-01T00:00:00Z.
    const NEW_YEAR_2024: u64 = 1_704_067_200;

    #[test]
    fn every_second_starts_at_the_next_second() {
        let cron = utc("* * * * * *");
        assert_eq!(cron.next_after(NEW_YEAR_2024), Some(NEW_YEAR_2024 + 1));
        assert_eq!(cron.next_after(NEW_YEAR_2024 + 1), Some(NEW_YEAR_2024 + 2));
    }

    #[test]
    fn a_second_match_rolls_into_the_next_minute() {
        let cron = utc("59 * * * * *");
        assert_eq!(
            cron.next_after(NEW_YEAR_2024 + 58),
            Some(NEW_YEAR_2024 + 59)
        );
        assert_eq!(
            cron.next_after(NEW_YEAR_2024 + 59),
            Some(NEW_YEAR_2024 + 119)
        );
    }

    #[test]
    fn a_daily_schedule_fires_on_the_named_second() {
        let cron = utc("30 15 2 * * *");
        assert_eq!(
            cron.next_after(NEW_YEAR_2024),
            Some(NEW_YEAR_2024 + 2 * 3600 + 15 * 60 + 30)
        );
        // 在匹配秒上武装时等到明天，而不是立刻再触发一次。
        assert_eq!(
            cron.next_after(NEW_YEAR_2024 + 2 * 3600 + 15 * 60 + 30),
            Some(NEW_YEAR_2024 + 86_400 + 2 * 3600 + 15 * 60 + 30)
        );
    }

    #[test]
    fn month_names_and_steps_are_supported() {
        let cron = utc("0 0 0 1 JAN *");
        assert_eq!(cron.next_after(NEW_YEAR_2024), Some(1_735_689_600));
        let steps = utc("*/15 * * * * *");
        assert_eq!(
            steps.next_after(NEW_YEAR_2024 + 1),
            Some(NEW_YEAR_2024 + 15)
        );
    }

    #[test]
    fn a_leap_day_is_found_in_a_leap_year() {
        let cron = utc("0 0 0 29 2 *");
        // 2023-01-01T00:00:00Z -> 2024-02-29T00:00:00Z。
        let from = 1_672_531_200;
        let next = cron.next_after(from).expect("leap day");
        assert_eq!(next, 1_709_164_800);
        let (year, month, day) = civil_from_days((next / 86_400) as i64);
        assert_eq!((year, month, day), (2024, 2, 29));
    }

    #[test]
    fn month_end_and_impossible_dates_are_handled() {
        let thirty_first = utc("0 0 0 31 * *");
        assert!(thirty_first.next_after(NEW_YEAR_2024).is_some());
        assert_eq!(
            civil_from_days((NEW_YEAR_2024 / 86_400) as i64),
            (2024, 1, 1)
        );
        assert_eq!(days_in_month(2023, 2), 28);
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2023, 4), 30);
        // 2 月 30 日永远不存在。
        assert!(parse("0 0 0 30 2 *", None)
            .expect("syntactically valid")
            .next_after(0)
            .is_none());
        assert!(parse("0 0 0 31 4 *", None)
            .expect("syntactically valid")
            .next_after(0)
            .is_none());
    }

    #[test]
    fn dom_and_dow_are_ors_when_both_are_restricted() {
        // 每月 1 日或每个周日。
        let cron = utc("0 0 0 1 * 0");
        // 2024-01-01 是周一；2024-01-07 是第一个周日。
        assert_eq!(cron.next_after(NEW_YEAR_2024), Some(1_704_585_600));
        // DOM 是通配符时只看周日。
        let sundays = utc("0 0 0 * * 0");
        assert_eq!(sundays.next_after(NEW_YEAR_2024), Some(1_704_585_600));
        // DOW 是通配符时只看当月 1 日。
        let firsts = utc("0 0 0 1 * *");
        assert_eq!(firsts.next_after(NEW_YEAR_2024), Some(1_706_745_600));
    }

    #[test]
    fn a_stepped_day_of_month_still_filters_days() {
        // Vixie 对 "*/2" 仍保留 star 标记，所以两个日期字段 AND，步进筛出奇数日，
        // 而不是退化成“每天”。
        let cron = utc("0 0 0 */2 * *");
        // 2024-01-01 是奇数日，但它的 00:00 已过；下一次匹配是 2024-01-03。
        let first = cron.next_after(NEW_YEAR_2024).expect("odd day");
        assert_eq!(first, NEW_YEAR_2024 + 2 * 86_400);
        assert_eq!(cron.next_after(first), Some(first + 2 * 86_400));
    }

    #[test]
    fn a_stepped_day_of_week_still_filters_days() {
        // 从周日开始隔一个取一个：周日、周二、周四、周六。2024-01-02 是周二。
        let cron = utc("0 0 0 * * */2");
        assert_eq!(cron.next_after(NEW_YEAR_2024), Some(NEW_YEAR_2024 + 86_400));
    }

    #[test]
    fn a_stepped_dom_and_a_restricted_dow_are_anded() {
        // 同时是周一和奇数日：2024-01-15。
        let cron = utc("0 0 0 */2 * 1");
        assert_eq!(
            cron.next_after(NEW_YEAR_2024),
            Some(NEW_YEAR_2024 + 14 * 86_400)
        );
    }

    #[test]
    fn a_fixed_offset_shifts_the_wall_clock() {
        let cron = parse("0 0 9 * * *", Some("+08:00")).expect("offset");
        // 2024-01-01T01:00:00Z 是 +08:00 的 09:00:00。
        assert_eq!(cron.next_after(NEW_YEAR_2024), Some(NEW_YEAR_2024 + 3600));
        let with_seconds = parse("30 15 9 * * *", Some("+08:00")).expect("offset seconds");
        // 09:15:30 +08:00 是 01:15:30Z。
        assert_eq!(
            with_seconds.next_after(NEW_YEAR_2024),
            Some(NEW_YEAR_2024 + 3600 + 15 * 60 + 30)
        );
        let negative = parse("0 0 20 * * *", Some("-05:00")).expect("offset");
        // 2024-01-01T01:00:00Z 是 -05:00 的 2023-12-31T20:00:00；本地 19:00
        // 之后的下一个 20:00 在一小时后。
        assert_eq!(
            negative.next_after(NEW_YEAR_2024),
            Some(NEW_YEAR_2024 + 3600)
        );
    }

    #[test]
    fn macros_expand_to_their_six_field_equivalents() {
        assert_eq!(
            macro_expand("@hourly").expect("macro"),
            "0 0 * * * *".to_string()
        );
        assert_eq!(macro_expand("@DAILY").expect("macro"), "0 0 0 * * *");
        assert_eq!(macro_expand("@weekly").expect("macro"), "0 0 0 * * 0");
        assert_eq!(macro_expand("@monthly").expect("macro"), "0 0 0 1 * *");
        assert_eq!(macro_expand("@yearly").expect("macro"), "0 0 0 1 1 *");
        assert!(macro_expand("@reboot").is_err());
    }

    #[test]
    fn invalid_fields_and_five_or_seven_field_expressions_are_rejected() {
        for expr in [
            "* * * *",
            "* * * * *",
            "* * * * * * *",
            "60 * * * * *",
            "* 60 * * * *",
            "* * 24 * * *",
            "* * * 0 * *",
            "* * * * 13 *",
            "* * * * * 8",
            "*/0 * * * * *",
            "5-1 * * * * *",
            "@reboot",
        ] {
            assert!(parse(expr, None).is_err(), "{expr} must be rejected");
        }
        for tz in ["+15:00", "-13:00", "+08:60", "+8:00", "Asia/Shanghai"] {
            assert!(
                parse("0 0 0 * * *", Some(tz)).is_err(),
                "{tz} must be rejected"
            );
        }
    }

    #[test]
    fn seven_is_sunday_too() {
        let cron = utc("0 0 0 * * 7");
        assert_eq!(cron.next_after(NEW_YEAR_2024), Some(1_704_585_600));
    }

    #[test]
    fn the_date_helpers_round_trip() {
        for days in [-1, 0, 1, 19_000, 20_000] {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days);
        }
    }
}
