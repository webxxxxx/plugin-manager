//! `svc stats`: 把 `stats.log` 的最近快照按服务汇总（ADR-0024）。
//!
//! 读取路径与 `svc logs stats` 相同（`platform::log::tail_log` 读
//! `<logs>/stats.log`），行的解析走 `platform::stats_line`，这里只做展示，
//! 不重写格式。每个服务取文件里最后一行：那是最新一批累计指标。
//! `--json` 的字段名与日志键一致，脚本可以直接用。

use std::collections::BTreeMap;

use crate::cli::client::{EXIT_OK, EXIT_SERVICE_ERROR};
use crate::platform::config::Config;
use crate::platform::log;
use crate::platform::stats_line::{self, Snapshot};

/// 文本表格的固定列：服务 id 之后依次是 ADR-0024 的六列与最后调用时间。
const HEADER: [&str; 8] = [
    "SERVICE",
    "CALLS",
    "ERRORS",
    "IN_FLIGHT",
    "SUM_MS",
    "MAX_MS",
    "LAST_S_AGO",
    "AGE_S",
];

/// `svc stats [--json]`。
pub(super) fn show_stats(config: &Config, json: bool) -> i32 {
    let path = log::log_file(&config.paths.logs_dir, stats_line::SOURCE);
    let text = match log::tail_log(
        &config.paths.logs_dir,
        Some(stats_line::SOURCE),
        log::MAX_TAIL_LINES,
        None,
    ) {
        Ok(text) => text,
        // 统计从没开过或还没到第一个周期：不是错误，按空视图处理。
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => {
            eprintln!("svc: cannot read {}: {}", path.display(), error);
            return EXIT_SERVICE_ERROR;
        }
    };
    let snapshots = summarize(&text);
    if json {
        let rows: Vec<serde_json::Value> = snapshots.iter().map(Snapshot::json).collect();
        match serde_json::to_string_pretty(&rows) {
            Ok(text) => println!("{}", text),
            Err(error) => {
                eprintln!("svc: cannot encode call statistics: {}", error);
                return EXIT_SERVICE_ERROR;
            }
        }
        return EXIT_OK;
    }
    if snapshots.is_empty() {
        print!(
            "{}",
            empty_hint(config, config.settings.stats_interval_secs)
        );
    } else {
        print!("{}", render(&snapshots));
    }
    EXIT_OK
}

/// 每个服务只留最后一行（文件按时间追加，后出现的覆盖先出现的），按服务 id
/// 排序，输出因此是确定的。
fn summarize(text: &str) -> Vec<Snapshot> {
    let mut latest: BTreeMap<String, Snapshot> = BTreeMap::new();
    for line in text.lines() {
        if let Some(snapshot) = stats_line::parse(line) {
            latest.insert(snapshot.service.clone(), snapshot);
        }
    }
    latest.into_values().collect()
}

/// 空视图的提示：只说「没有」帮不上忙，得告诉运维去哪里找、为什么可能没有（#885）。
///
/// 三种常见原因分别对应「配置目录不对」「daemon 还是旧构建」「还没到第一个
/// 周期」，消息里给出实际路径与可执行的下一步。
fn empty_hint(config: &Config, interval: Option<u64>) -> String {
    let log_path = log::log_file(&config.paths.logs_dir, stats_line::SOURCE);
    let conf = config.paths.config_dir.join("svcd.conf");
    let cadence = match interval {
        Some(0) => "stats are disabled (stats_interval_secs = 0)".to_string(),
        Some(secs) => format!("stats are written every {secs}s after traffic"),
        None => "stats are written every stats_interval_secs after traffic".to_string(),
    };
    format!(
        "svc: no call statistics in {}\n     config: {}\n     {cadence}; a daemon built before the stats release, or one started with a different config, writes elsewhere\n",
        log_path.display(),
        conf.display()
    )
}

/// 文本视图：一行一个服务；错误与能力的细目缩进列在表后，没有就不占行。
/// 空视图返回空串：提示由 `show_stats` 的 `empty_hint` 负责（它知道路径与配置）。
fn render(snapshots: &[Snapshot]) -> String {
    if snapshots.is_empty() {
        return String::new();
    }
    let width = snapshots
        .iter()
        .map(|snapshot| snapshot.service.len())
        .max()
        .unwrap_or(0)
        .max(HEADER[0].len());
    let mut out = String::new();
    out.push_str(&row(
        width,
        [
            HEADER[0], HEADER[1], HEADER[2], HEADER[3], HEADER[4], HEADER[5], HEADER[6], HEADER[7],
        ],
    ));
    for snapshot in snapshots {
        let last = match snapshot.last_s_ago {
            Some(seconds) => format!("{}s", seconds),
            None => "-".to_string(),
        };
        out.push_str(&row(
            width,
            [
                &snapshot.service,
                &snapshot.calls.to_string(),
                &snapshot.errors.to_string(),
                &snapshot.in_flight.to_string(),
                &snapshot.sum_ms.to_string(),
                &snapshot.max_ms.to_string(),
                &last,
                &snapshot.age_s.to_string(),
            ],
        ));
    }
    for snapshot in snapshots {
        let groups = [
            ("errors", bucket_list(&snapshot.buckets, Bucket::Error)),
            (
                "capabilities",
                bucket_list(&snapshot.buckets, Bucket::Capability),
            ),
            ("other", bucket_list(&snapshot.buckets, Bucket::Other)),
        ];
        for (label, values) in groups {
            if !values.is_empty() {
                out.push_str(&format!(
                    "  {} {}: {}\n",
                    snapshot.service,
                    label,
                    values.join(" ")
                ));
            }
        }
    }
    out
}

/// 固定列的一套宽度；服务名变长时整张表跟着变宽。
fn row(width: usize, values: [&str; 8]) -> String {
    format!(
        "{:<width$} {:>7} {:>6} {:>9} {:>9} {:>8} {:>11} {:>7}\n",
        values[0], values[1], values[2], values[3], values[4], values[5], values[6], values[7],
    )
}

#[derive(Clone, Copy)]
enum Bucket {
    Error,
    Capability,
    Other,
}

/// 一个分组的键值对，保持日志里的原键名（`err.timeout=2`、`cap_other=1`）。
fn bucket_list(buckets: &BTreeMap<String, u64>, kind: Bucket) -> Vec<String> {
    let is_error = |key: &str| key.starts_with("err.") || key == "err_other";
    let is_capability = |key: &str| key.starts_with("cap.") || key == "cap_other";
    buckets
        .iter()
        .filter(|(key, _)| {
            let key = key.as_str();
            match kind {
                Bucket::Error => is_error(key),
                Bucket::Capability => is_capability(key),
                Bucket::Other => !is_error(key) && !is_capability(key),
            }
        })
        .map(|(key, value)| format!("{}={}", key, value))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEMO_OLDER: &str = "2023-11-14T22:13:20.123Z INFO  stats demo calls=1 errors=0 in_flight=0 sum_ms=10 max_ms=10 age_s=300 last_s_ago=100 cap.echo=1";
    const ALPHA: &str = "2023-11-14T22:13:25.123Z INFO  stats alpha calls=2 errors=1 in_flight=1 sum_ms=20 max_ms=15 age_s=300 last_s_ago=5 err.timeout=1 cap.echo=2";
    const PLAIN: &str = "2023-11-14T22:13:22.123Z INFO  stats plain calls=0 errors=0 in_flight=0 sum_ms=0 max_ms=0 age_s=0 last_s_ago=-";
    const DEMO_NEWER: &str = "2023-11-14T22:13:30.123Z INFO  stats demo calls=5 errors=2 in_flight=0 sum_ms=90 max_ms=40 age_s=600 last_s_ago=0 err.timeout=1 err_other=1 cap.echo=4 cap_other=1";

    fn snapshots() -> Vec<Snapshot> {
        summarize(&format!("{DEMO_OLDER}\n{ALPHA}\n{PLAIN}\n{DEMO_NEWER}\n"))
    }

    #[test]
    fn keeps_the_last_line_per_service_and_sorts_by_id() {
        let snapshots = snapshots();
        let service: Vec<&str> = snapshots
            .iter()
            .map(|snapshot| snapshot.service.as_str())
            .collect();
        assert_eq!(service, ["alpha", "demo", "plain"]);
        assert_eq!(snapshots[1].calls, 5, "the newer demo line wins");
        assert_eq!(snapshots[1].age_s, 600);
    }

    #[test]
    fn the_table_lists_every_column_and_the_buckets_below_it() {
        let text = render(&snapshots());
        assert!(text.contains("SERVICE"), "{text}");
        assert!(text.contains("LAST_S_AGO"), "{text}");
        assert!(text.contains("demo"), "{text}");
        assert!(
            text.contains("  demo errors: err.timeout=1 err_other=1"),
            "{text}"
        );
        assert!(
            text.contains("  demo capabilities: cap.echo=4 cap_other=1"),
            "{text}"
        );
        assert!(text.contains("  alpha errors: err.timeout=1"), "{text}");
        // 没有分桶的服务不额外占行。
        assert_eq!(text.matches("plain errors:").count(), 0, "{text}");
        assert_eq!(text.matches("plain capabilities:").count(), 0, "{text}");
    }

    #[test]
    fn an_empty_view_names_the_file_and_the_config_it_read() {
        // #885：空态必须告诉运维读的是哪个 stats.log、哪份配置，以及为什么可能没有。
        let config = crate::platform::config::Config::with_paths(
            crate::platform::settings::Settings::default(),
            None,
            crate::platform::paths::Paths::under(std::path::Path::new("/tmp/svcd-svc-stats")),
        );
        let text = empty_hint(&config, Some(300));
        assert!(text.contains("no call statistics in"), "{text}");
        assert!(text.contains("stats.log"), "{text}");
        assert!(text.contains("svcd.conf"), "{text}");
        assert!(text.contains("every 300s"), "{text}");
        assert!(!text.contains("SERVICE"), "{text}");
        assert!(
            empty_hint(&config, Some(0)).contains("disabled"),
            "0 means off"
        );
    }

    #[test]
    fn the_json_rows_use_the_log_keys() {
        let rows: Vec<serde_json::Value> = snapshots().iter().map(Snapshot::json).collect();
        let text = serde_json::to_string(&rows).expect("json");
        assert!(text.contains("\"service\":\"demo\""), "{text}");
        assert!(text.contains("\"calls\":5"), "{text}");
        assert!(text.contains("\"err.timeout\":1"), "{text}");
        assert!(text.contains("\"cap_other\":1"), "{text}");
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn lines_from_other_logs_are_skipped_without_a_header() {
        let text = summarize("random line\n2023-11-14T22:13:20.123Z INFO  svcd not stats\n");
        assert!(text.is_empty());
        assert!(render(&text).is_empty());
    }

    /// 动词与 `--json` 在顶层分派里解析；用例跟着统计模块走，给 `svc.rs`
    /// 的行数预算留空间。
    #[test]
    fn the_verb_and_its_json_flag_parse() {
        use crate::cli::svc::{parse, Command};

        let args = |values: &[&str]| {
            values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            parse(&args(&["stats"])).expect("stats"),
            Command::Stats { json: false }
        );
        assert_eq!(
            parse(&args(&["stats", "--json"])).expect("stats json"),
            Command::Stats { json: true }
        );
        assert!(parse(&args(&["stats", "demo"])).is_err());
        assert!(parse(&args(&["stats", "--json", "demo"])).is_err());
        assert!(parse(&args(&["stats", "--lines", "5"])).is_err());
    }
}
