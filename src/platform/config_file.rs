//! Materializing the directory roots into `svcd.conf`.
//!
//! ADR-0023 makes the file, not the runtime, the single source of defaults.
//! This module fills missing roots once, generates a complete document when
//! none exists, and reports the writes that could not be persisted. It never
//! reads the environment: the caller decides whether this is the ordinary
//! bootstrap or the installer's clean boot environment.

use std::path::{Path, PathBuf};

use crate::platform::host::dirs;
use crate::platform::settings::{self, Settings};

/// Fill the three roots that are absent. `install_dir` is folded in here and
/// nowhere else: it supplies `<install_dir>/{config,data,logs}`, so a prefixed
/// install is self-contained. Explicit roots still win.
///
/// Returns the keys that were filled, in document order. The caller writes
/// exactly those keys back; explicit roots are never rewritten.
pub fn fill_missing(settings: &mut Settings) -> Vec<&'static str> {
    let (config, data, logs) = match settings.install_dir.as_ref() {
        Some(prefix) => (
            prefix.join("config"),
            prefix.join("data"),
            prefix.join("logs"),
        ),
        None => (
            dirs::default_config_dir(),
            dirs::default_data_dir(),
            dirs::default_logs_dir(),
        ),
    };
    fill_missing_with(settings, config, data, logs)
}

/// The same fill with the caller's already-resolved defaults.
///
/// The daemon passes the `SVCD_*`-aware [`crate::platform::paths::Paths`]
/// roots here: an environment override is the actual root and must be written
/// into the generated document, not replaced by a platform default.
pub fn fill_missing_with(
    settings: &mut Settings,
    config_default: PathBuf,
    data_default: PathBuf,
    logs_default: PathBuf,
) -> Vec<&'static str> {
    let mut filled = Vec::new();
    if settings.config_dir.is_none() {
        settings.config_dir = Some(config_default);
        filled.push("config_dir");
    }
    if settings.data_dir.is_none() {
        settings.data_dir = Some(data_default);
        filled.push("data_dir");
    }
    if settings.logs_dir.is_none() {
        settings.logs_dir = Some(logs_default);
        filled.push("logs_dir");
    }
    filled
}

/// The defaults a caller should pass to [`fill_missing_with`].
///
/// The already-resolved paths carry the `SVCD_*` overrides; a variable that is
/// set is the actual root. Otherwise `install_dir` supplies the missing
/// config/data/logs defaults, and finally the path resolver's default.
pub fn defaults_from_paths(
    settings: &Settings,
    paths: &crate::platform::paths::Paths,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> (PathBuf, PathBuf, PathBuf) {
    let config = if env("SVCD_CONFIG_DIR").is_some() {
        paths.config_dir.clone()
    } else {
        settings
            .install_dir
            .as_ref()
            .filter(|_| settings.config_dir.is_none())
            .map(|prefix| prefix.join("config"))
            .unwrap_or_else(|| paths.config_dir.clone())
    };
    let data = if env("SVCD_DATA_DIR").is_some() {
        paths.data_dir.clone()
    } else {
        settings
            .install_dir
            .as_ref()
            .filter(|_| settings.data_dir.is_none())
            .map(|prefix| prefix.join("data"))
            .unwrap_or_else(|| paths.data_dir.clone())
    };
    let logs = if env("SVCD_LOG_DIR").is_some() {
        paths.logs_dir.clone()
    } else {
        settings
            .install_dir
            .as_ref()
            .filter(|_| settings.logs_dir.is_none())
            .map(|prefix| prefix.join("logs"))
            .unwrap_or_else(|| paths.logs_dir.clone())
    };
    (config, data, logs)
}

/// Write the filled roots back to an existing document, preserving comments
/// and every key the operator wrote. A failed write is a warning: the in-memory
/// value still drives this run, and the next start retries.
pub fn update_filled(path: &Path, settings: &Settings, filled: &[&'static str]) -> Vec<String> {
    let mut warnings = Vec::new();
    for key in filled {
        let value = match *key {
            "config_dir" => settings.config_dir.as_ref(),
            "data_dir" => settings.data_dir.as_ref(),
            _ => settings.logs_dir.as_ref(),
        };
        let Some(value) = value else {
            continue;
        };
        if let Err(error) = settings::update_value(path, key, &value.display().to_string()) {
            warnings.push(format!(
                "cannot materialize {} in {}: {}; this run uses {}",
                key,
                path.display(),
                error,
                value.display()
            ));
        }
    }
    warnings
}

/// Which of the three roots the document on disk does not name.
///
/// Environment overrides are intentionally invisible here: a root set only in
/// the environment is still missing from the file, so the bootstrap writes the
/// resolved value once and the next boot without that variable stays put.
pub fn missing_roots(path: &Path) -> Vec<&'static str> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(_) => return vec!["config_dir", "data_dir", "logs_dir"],
    };
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut found = [false; 3];
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, _)) = line.split_once('=') else {
            continue;
        };
        match key.trim() {
            "config_dir" => found[0] = true,
            "data_dir" => found[1] = true,
            "logs_dir" => found[2] = true,
            _ => {}
        }
    }
    ["config_dir", "data_dir", "logs_dir"]
        .into_iter()
        .zip(found)
        .filter_map(|(key, present)| (!present).then_some(key))
        .collect()
}

/// The complete document written when no `svcd.conf` exists.
///
/// The roots are absolute; derived directories appear only in comments, so a
/// reader can answer "where does this process write?" without reading code.
pub fn generated(settings: &Settings) -> String {
    let config_dir = settings
        .config_dir
        .as_ref()
        .expect("generated config needs a config root");
    let data_dir = settings
        .data_dir
        .as_ref()
        .expect("generated config needs a data root");
    let logs_dir = settings
        .logs_dir
        .as_ref()
        .expect("generated config needs a logs root");
    let install = settings
        .install_dir
        .as_ref()
        .map(|prefix| format!("install_dir = {}\n", prefix.display()))
        .unwrap_or_default();
    format!(
        "# Generated by svcd. Edit and restart the service to apply.\n\
         # Relative paths resolve against the directory containing this file.\n\
         # Every key can be overridden by SVCD_<KEY> in the environment.\n\
         # The roots below are the only configurable directories.\n\
         # Everything else derives from them; those names are not keys.\n\
         bind = 127.0.0.1:8787\n\
         allow_insecure_install = false\n\
         # 复合应用的子插件实例默认按「安装身份 + 配置指纹」共享；设为 true 时\n\
         # 即使配置相同也每个主插件各起独立实例/进程（ADR-0067）。重启生效。\n\
         # app_component_isolation = false\n\
         config_dir = {config_dir}\n\
         data_dir = {data_dir}\n\
         logs_dir = {logs_dir}\n\
         {install}\
         # Optional read-only static site under /static/ (GET/HEAD only):\n\
         # static_root = /srv/www/public\n\
         temp_retention_secs = 7200\n\
         temp_cleanup_interval_secs = 300\n\
         # v4 运行时（#726）：并发根 run 数（1..64；子流产生的子 run 不计入）。\n\
         # v4 只认这 13 个 flow 键；v1 的 19 个旧键已删除，旧配置会被拒绝（不迁移）。\n\
         # flow_max_runs = 4\n\
         # journal（#691）：强制事件何时落盘（tick 同一 tick 一次 commit，event\n\
         # 每条立即 fsync）；上限两个阈值先到先触发（0 = 不限，字节只算 journal\n\
         # segments）；超限动作 pause（默认，停在安全边界等\n\
         # flow.runs.compact）/ compact / fail（class=limit，保留现场）。\n\
         # flow_journal_fsync = tick\n\
         # flow_journal_max_events = 50000\n\
         # flow_journal_max_bytes = 67108864\n\
         # flow_journal_on_exceed = pause\n\
         # flow_journal_max_event_bytes = 65536\n\
         # 大对象走 blob 数据面（#798）：node 输入与 node/run 输出序列化超过这个字节数就写\n\
         # <journal-root>/<run>/blobs/<sha256>，事件只留引用 + 8 KiB preview。\n\
         # flow_output_inline_bytes = 8192\n\
         # 输出保留/prune（#801/#816）：迭代构造（map/loop/recursion 帧）到边界\n\
         # 按 loop_items 释放 item 输出，run 终态按 step_output 释放 node 输出\n\
         # （run 最终输出永远保留），只删 blob 并写 output.pruned 审计；失败/中止\n\
         # 的构造不 prune，off 时完全不 prune。\n\
         # flow_retention = on\n\
         # flow_retention_loop_items = failed\n\
         # flow_retention_step_output = keep\n\
         # 表达式求值上限（#792）；默认值与旧常量一致，按档位再夹一次。\n\
         # flow_eval_max_ops = 100000\n\
         # flow_eval_max_collection_items = 1000\n\
         # flow_eval_max_reduce_bytes = 1048576\n\
         # Derived, read-only layout:\n\
         #   services.d = {services}\n\
         #   flows      = {flows}   (flow definitions; writes land here)\n\
         #   trust.d    = {trust}\n\
         #   plugins    = {plugins}   (default plugin root)\n\
         #   temp       = {temp}\n\
         #   run        = {run}\n\
         # More plugin roots go in a comma-separated list; the first one is the\n\
         # default install root, and each installed plugin records its own root\n\
         # in {locations}:\n\
         # plugins_dir = {plugins},/mnt/sd/svcd/plugins\n\
         # Ask which root a package goes to (on) or let the host pick the\n\
         # smallest root with room (off). Upload and the plugin store share it.\n\
         # manual_install_root = on\n\
         # Desktop close-window behaviour: tray/1 keeps the tray entry, hide/2\n\
         # removes it, quit/3 also ends the process behind the window. A main\n\
         # window closed while a plugin window is open keeps that window and\n\
         # its process; quit/3 stops svcd once the last window closes.\n\
         # close_action = tray\n\
         # Optional resource limits. On every start svcd derives a memory\n\
         # budget from this machine (free memory, the cgroup v2 limit, CPU\n\
         # count) and spends it according to a workload shape. MEM_LEVEL\n\
         # (low|middle|high, default high) is the ceiling the budget can never\n\
         # exceed: 128 MiB / 512 MiB / 8 GiB. Values below are comments only;\n\
         # uncomment to override. Expected values at each shape's reference\n\
         # budget (tiny@128MiB, interactive@512MiB, streaming@2GiB):\n\
         # log_max_bytes = 65536 / 65536 / 65536\n\
         # log_rotations = 3 / 3 / 3\n\
         # log_to_file = on\n\
         # log_level = error | warn | info | debug | trace (default info;\n\
         #   lower levels are dropped before they reach a file)\n\
         # log = on | off (master switch: off writes no file and no stderr)\n\
         # 调用统计（ADR-0024）：每 stats_interval_secs 秒给每个服务往 stats.log\n\
         # 写一行（次数、失败分桶、在飞、耗时总和/最大、累计秒数）；耗时从帧\n\
         # 写给服务起算，不含控制通道排队。0 关闭且不产生文件。\n\
         # 读取用 svc stats（汇总）或 svc logs stats（原始/跟随）。\n\
         # stats_interval_secs = 300\n\
         # mem_budget_bytes = auto (25% of free memory, capped by MEM_LEVEL)\n\
         # mem_budget_percent = 1..100 (the same, as a share of free memory;\n\
         #   mutually exclusive with mem_budget_bytes)\n\
         # workload = tiny | interactive | streaming (default: from the budget,\n\
         #   below 512 MiB of budget is tiny). `tiny` is the edge shape only:\n\
         #   on pc/server it derives as interactive and logs a `workload-mode`\n\
         #   override. pc/server default to interactive: which of the two modes\n\
         #   fits cannot be read from memory.\n\
         # profile = edge | pc | server (default: from the budget, below\n\
         #   256 MiB is edge and below 2 GiB is pc). MEM_LEVEL only caps edge;\n\
         #   pc/server may plan for available memory minus a reserve.\n\
         # Every probe input may be stated instead of read; a stated item wins\n\
         # and the matching OS read is skipped (0 means unknown):\n\
         # probe_available_memory / probe_cgroup_remaining / probe_cpus /\n\
         # probe_install_free_disk / probe_temp_free_disk\n\
         # request_stack_bytes = 131072 / 196608 / 262144\n\
         # io_stack_bytes = 65536 / 98304 / 131072\n\
         # blocking_threads = 4 / 8 / 16 on edge, the core count on pc/server\n\
         # (clamped 2..32). The blocking pool\n\
         # blocking_queue = min(max_connections, 256); a queued job belongs\n\
         # to an admitted connection, so a larger queue can never fill.\n\
         # runs face handlers that cannot run on the server loop; a full\n\
         # queue answers 503 busy. The default topology is four daemon\n\
         # threads on both hosts: the supervisor loop (which also polls\n\
         # plugin stdio), the server loop and these two workers. Raising the\n\
         # value is an operator choice.\n\
         # max_in_flight = 64 (per-service in-flight calls before the host\n\
         #   answers busy; clamped 1..=1024).\n\
         # plugin_workers / plugin_queue = unset (exported to plugin services\n\
         #   as SVCD_PLUGIN_WORKERS 1..64 / SVCD_PLUGIN_QUEUE 1..4096).\n\
         # hook_parallel = 4 (per-package one-shot hook processes, clamped\n\
         #   1..32; a `concurrent: false` package runs one at a time and\n\
         #   queues the rest up to `hook_queue`).\n\
         # hook_queue = 16 (how many calls may wait behind one serial\n\
         #   hook; clamped 1..1024; a full queue answers busy).\n\
         # watchdog = on | off (default: off at the tiny shape, on otherwise).\n\
         # The sampler reads the loop heartbeat every 200 ms and logs the stuck\n\
         # phase after 1 s without a beat; off removes that thread entirely.\n\
         # max_body_bytes = 8388608 / 67108864 / 536870912\n\
         # max_json_body_bytes = 65536 / 262144 / 1048576\n\
         # max_complete_body_bytes = 65536 / 1048576 / 2097152 on edge; pc/server\n\
         # pin it inside the 80 KiB per-connection floor (73728 / 65536)\n\
         # max_header_bytes = 8192 / 16384 / 65536\n\
         # max_streams = 24 / 48 / 96\n\
         # stream_buffer_bytes = 8192 / 32768 / 131072 on edge; 8192 / 16384 on\n\
         # pc/server (interactive / streaming)\n\
         # max_connections = solved from the budget (one slot costs the\n\
         # resident body plus the stream buffer, not a share of it)\n\
         # max_connections_per_ip = max_connections unless set explicitly\n\
         # max_subscriptions = 64 / 128 / 256\n\
         # max_subscribers_per_plugin = 16 / 32 / 64\n\
         # cpu_budget_percent = 0 (default; 0..100). 0 disables the governor.\n\
         # Above 0 the daemon installs a kernel CPU cap when the host allows\n\
         # it (Linux cgroup cpu.max, Windows job object CPU rate) and always\n\
         # refuses new connections while its own measured use stays above\n\
         # the target, so a small budget cannot starve the host. 90% is not\n\
         # 90% of capacity: queueing delay there is about nine times idle.\n\
         # http_idle_timeout_secs = 30 / 60 / 120 on edge; 60 / 120 on pc/server\n\
         # max_package_bytes = auto (90% of the free space at install time)\n\
         # transfer_timeout_secs = 120 / 120 / 120\n\
         # control_timeout_secs = 30 (clamped 1..300). A management route's\n\
         # control round trip returns 504 when the supervisor does not answer\n\
         # in time; 503 still means only that the blocking queue is full.\n\
         # Requires a daemon restart.\n\
         # default_timeout = 30000 / 30000 / 30000\n\
         # job_ttl_secs = 3600, job_max_per_owner = 128,\n\
         # job_result_bytes_per_owner = 67108864 (completed call-job retention,\n\
         #   per-owner count and result-byte caps; ADR-0070). Only non-internal\n\
         #   jobs submitted via the svcd.job_* API persist under <data>/run/jobs.\n\
         # max_timeout = 600000 / 600000 / 600000\n\
         # ws_max_message_bytes = 1048576 / 1048576 / 1048576\n\
         # ws_inflight_bytes = 2097152 / 8388608 / 67108864\n\
         # ws_inflight_requests = 4 / 16 / 128\n\
         # ws_buffer_shrink_bytes = 65536\n\
         # ws_raw_enabled = on\n\
         # mcp_streaming = off (default). on: an MCP client that accepts both\n\
         # JSON and SSE gets a stream; off answers with one JSON body, which\n\
         # skips a stream slot and a reactor hop. An SSE-only client always\n\
         # streams.\n\
         # ws_raw_max_bytes = 1048576\n\
         # ws_raw_queue = 8 / 32 / 128\n\
         # pending_queue = 32 / 128 / 512 (management requests queued between\n\
         #   the server loop and the supervisor loop)\n\
         # progress_queue = 16 / 64 / 256 (progress events queued for one MCP\n\
         #   stream)\n\
         # A value outside [absolute floor, min(share x budget, absolute\n\
         # ceiling)] is rewritten and logged as an override; the worst case is\n\
         # checked against the budget before serving, and a configuration that\n\
         # cannot fit refuses to start. `svc config tune` prints the\n\
         # configuration this machine suggests; `svc status --resources` shows\n\
         # what the last start ran with.\n\
         # ws_raw_* gate the protocol-3 raw transport; on Windows /raw answers\n\
         # 501 not_supported. See svcd.conf.example for the full semantics.\n\
         # On Windows the HTTP fallback keeps one thread per admitted\n\
         # connection, so max_connections is its thread cap; the final Unix\n\
         # four-thread default budget does not apply there.\n\
         # max_streams caps long-lived and transfer streams; one-shot plugin UI\n\
         # static assets are exempt, so a page with more assets still loads.\n\
         # stream_buffer_bytes bounds one handler's output buffer.\n\
         # Set the web/API password with: svc lan passwd <password>\n\
         # auth_passwd = pbkdf2-sha256$...\n\
         # Builtin capability allowlists. Callers already get their data\n\
         # directory and <data>/temp; this adds extra roots or programs.\n\
         # file_roots = /srv/svcd/files\n\
         # script_allow = /usr/local/bin/flow-tools\n",
        config_dir = config_dir.display(),
        data_dir = data_dir.display(),
        logs_dir = logs_dir.display(),
        install = install,
        services = config_dir.join("services.d").display(),
        flows = data_dir.join("flows").display(),
        trust = config_dir.join("trust.d").display(),
        plugins = data_dir.join("plugins").display(),
        locations = data_dir.join("plugin-locations.json").display(),
        temp = data_dir.join("temp").display(),
        run = data_dir.join("run").display(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::settings::Settings;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = crate::platform::test_support::temp_dir().join(format!(
            "svcd-config-file-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            name
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn fill_uses_the_install_prefix_for_all_three_roots() {
        let mut settings = Settings {
            install_dir: Some(std::path::PathBuf::from("/srv/svcd")),
            ..Settings::default()
        };
        let filled = fill_missing(&mut settings);
        assert_eq!(filled, vec!["config_dir", "data_dir", "logs_dir"]);
        assert_eq!(
            settings.config_dir,
            Some(std::path::PathBuf::from("/srv/svcd/config"))
        );
        assert_eq!(
            settings.data_dir,
            Some(std::path::PathBuf::from("/srv/svcd/data"))
        );
        assert_eq!(
            settings.logs_dir,
            Some(std::path::PathBuf::from("/srv/svcd/logs"))
        );
    }

    #[test]
    fn defaults_from_paths_maps_the_install_prefix_until_a_root_is_explicit() {
        let settings = Settings {
            install_dir: Some(std::path::PathBuf::from("/srv/svcd")),
            ..Settings::default()
        };
        let paths = crate::platform::paths::Paths::resolve_with(&settings, |_| None);
        let (config, data, logs) = defaults_from_paths(&settings, &paths, |_| None);
        assert_eq!(config, std::path::PathBuf::from("/srv/svcd/config"));
        assert_eq!(data, std::path::PathBuf::from("/srv/svcd/data"));
        assert_eq!(logs, std::path::PathBuf::from("/srv/svcd/logs"));

        let explicit = Settings {
            config_dir: Some(std::path::PathBuf::from("/etc/svcd")),
            data_dir: Some(std::path::PathBuf::from("/var/lib/svcd")),
            logs_dir: Some(std::path::PathBuf::from("/var/log/svcd")),
            install_dir: Some(std::path::PathBuf::from("/srv/svcd")),
            ..Settings::default()
        };
        let paths = crate::platform::paths::Paths::resolve_with(&explicit, |_| None);
        let (config, data, logs) = defaults_from_paths(&explicit, &paths, |_| None);
        assert_eq!(config, std::path::PathBuf::from("/etc/svcd"));
        assert_eq!(data, std::path::PathBuf::from("/var/lib/svcd"));
        assert_eq!(logs, std::path::PathBuf::from("/var/log/svcd"));
    }

    #[test]
    fn fill_keeps_explicit_roots_and_reports_only_the_gaps() {
        let mut settings = Settings {
            config_dir: Some(std::path::PathBuf::from("/conf")),
            data_dir: Some(std::path::PathBuf::from("/data")),
            ..Settings::default()
        };
        let filled = fill_missing(&mut settings);
        assert_eq!(filled, vec!["logs_dir"]);
        assert_eq!(settings.config_dir, Some(std::path::PathBuf::from("/conf")));
        assert_eq!(settings.data_dir, Some(std::path::PathBuf::from("/data")));
    }

    #[test]
    fn update_writes_only_the_filled_roots_and_keeps_comments() {
        let dir = temp("update");
        let path = dir.join("svcd.conf");
        std::fs::write(&path, "# keep me\nbind = 127.0.0.1:1\n").expect("write");
        let config = dir.join("config");
        let data = dir.join("data");
        let logs = dir.join("logs");
        let mut settings = Settings::default();
        let filled = fill_missing_with(&mut settings, config.clone(), data.clone(), logs.clone());
        assert_eq!(filled, vec!["config_dir", "data_dir", "logs_dir"]);
        assert!(update_filled(&path, &settings, &filled).is_empty());
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.starts_with("# keep me\n"), "{text}");
        assert!(
            text.contains(&format!("config_dir = {}\n", config.display())),
            "{text}"
        );
        assert!(
            text.contains(&format!("data_dir = {}\n", data.display())),
            "{text}"
        );
        assert!(
            text.contains(&format!("logs_dir = {}\n", logs.display())),
            "{text}"
        );
        assert!(text.contains("bind = 127.0.0.1:1\n"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn generated_writes_roots_and_derives_the_rest_in_comments() {
        let config = std::path::PathBuf::from("conf");
        let data = std::path::PathBuf::from("data");
        let logs = std::path::PathBuf::from("logs");
        let prefix = std::path::PathBuf::from("prefix");
        let settings = Settings {
            config_dir: Some(config.clone()),
            data_dir: Some(data.clone()),
            logs_dir: Some(logs.clone()),
            install_dir: Some(prefix.clone()),
            ..Settings::default()
        };
        let text = generated(&settings);
        assert!(text.contains("# app_component_isolation = false"), "{text}");
        assert!(
            text.contains(&format!("config_dir = {}\n", config.display())),
            "{text}"
        );
        assert!(
            text.contains(&format!("data_dir = {}\n", data.display())),
            "{text}"
        );
        assert!(
            text.contains(&format!("logs_dir = {}\n", logs.display())),
            "{text}"
        );
        assert!(
            text.contains(&format!("install_dir = {}\n", prefix.display())),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "#   services.d = {}",
                config.join("services.d").display()
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "#   flows      = {}",
                data.join("flows").display()
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!(
                "#   plugins    = {}",
                data.join("plugins").display()
            )),
            "{text}"
        );
        assert!(
            text.contains(&format!("#   run        = {}", data.join("run").display())),
            "{text}"
        );
        assert!(!text.contains("\nplugins_dir = "), "{text}");
        assert!(!text.contains("\nservices_dir = "), "{text}");
        assert!(!text.contains("\ntemp_dir = "), "{text}");
    }
}
