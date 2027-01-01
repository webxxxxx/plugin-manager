//! Runtime settings loaded from the `svcd.conf` chosen by `install`.
//!
//! The file is a small `key = value` document. The install layer resolves
//! which file to use (explicit install path, program directory, config
//! directory, or a generated default); this module parses and rewrites it but
//! keeps no process-wide copy — the composition root derives [`Config`] from
//! one [`load`] and passes the value down.
//!
//! [`Config`]: crate::platform::config::Config
//!
//! Every key can be overridden by `SVCD_<KEY>` (the key upper-cased), applied
//! once when the document is loaded. The environment wins over the file; an
//! empty variable means "not set".

use std::collections::BTreeMap;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use crate::platform::profile::DeploymentProfile;
use crate::platform::resources::Workload;

mod parse;
mod write;

pub(crate) use self::parse::{discovered_conf, load};
pub use self::parse::{parse, update_value};
pub use self::write::upsert_block;

/// A removed path key that is still present in an old document.
///
/// The key is ignored; it is kept only so the bootstrap can explain which
/// path is actually used. See ADR-0023.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredPathKey {
    pub key: &'static str,
    pub value: PathBuf,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// HTTP listener address. Default: `127.0.0.1:8787`.
    pub bind: Option<SocketAddr>,
    /// Root for input: `svcd.conf`, `services.d` (core definitions), `trust.d`,
    /// `compat.conf`.
    pub config_dir: Option<PathBuf>,
    /// Root for runtime state: `plugins`, `flows`, `temp`, `run`.
    pub data_dir: Option<PathBuf>,
    /// Plugin roots, in priority order; a comma-separated list in the file.
    /// Empty means `<data_dir>/plugins`. A configured list may span volumes:
    /// the first root is the default install target, and every installed
    /// plugin records the root it lives on (`plugin-locations.json`,
    /// ADR-0030).
    pub plugins_dir: Vec<PathBuf>,
    pub auth_passwd: Option<String>,
    /// Removed path keys found in the document. They are never read as paths;
    /// the bootstrap warns about them and uses the derived value instead.
    pub ignored_path_keys: Vec<IgnoredPathKey>,
    /// Files under `data/temp` older than this are removed. Default: 2 hours.
    pub temp_retention_secs: Option<u64>,
    /// How often the supervisor scans `temp_dir`. `0` disables cleanup.
    pub temp_cleanup_interval_secs: Option<u64>,
    /// 调用统计的落盘周期（秒）；`0` 关闭统计且不产生 `stats.log`。默认 300。
    /// 见 ADR-0024。
    pub stats_interval_secs: Option<u64>,
    /// 完成后的调用作业保留多久（秒，默认 3600）。见 ADR-0070。
    pub job_ttl_secs: Option<u64>,
    /// 每个 owner 最多保留多少条已完成的调用作业（默认 128，至少 1）。
    /// 见 ADR-0070。
    pub job_max_per_owner: Option<usize>,
    /// 每个 owner 的持久化作业结果文件总字节上限（默认 64 MiB，至少 1）。
    /// 见 ADR-0070。
    pub job_result_bytes_per_owner: Option<u64>,
    /// How often the supervisor compares the `services.d` fingerprint and
    /// reconciles. Milliseconds; `0` disables the periodic rescan. Default:
    /// 5000.
    pub rescan_interval_ms: Option<u64>,
    pub boot_scan_wait_ms: Option<u64>,
    /// Global concurrent flow runs, 1..64 (#490). Requires a restart.
    pub flow_max_runs: Option<usize>,
    /// durable activity 的按 provider Worker 槽上限；`provider=capacity,...`。
    pub flow_worker_slots: Option<BTreeMap<String, usize>>,
    /// 每个服务同时在飞的调用上限（宿主背压闸门）。默认 64，夹在 1..=1024；
    /// 超过就回 busy。需要重启。
    pub max_in_flight: Option<usize>,
    /// 启动插件服务时注入的 `SVCD_PLUGIN_WORKERS`（夹 1..=64）。未设就不注入，
    /// 由插件 SDK 用默认值。需要重启。
    pub plugin_workers: Option<usize>,
    /// 启动插件服务时注入的 `SVCD_PLUGIN_QUEUE`（夹 1..=4096）。未设就不注入。
    pub plugin_queue: Option<usize>,
    /// journal 强制事件的落盘时机（`event` / `tick`，默认 tick，#691）。
    pub flow_journal_fsync: Option<JournalFsync>,
    /// 单 run 保留段的事件上限；0 = 不限（#691）。
    pub flow_journal_max_events: Option<u64>,
    /// 单 run 保留段的字节上限；0 = 不限（#691）。
    pub flow_journal_max_bytes: Option<u64>,
    /// 超过 journal 上限时的动作（compact / pause / fail，默认 pause，#691）。
    pub flow_journal_on_exceed: Option<JournalOnExceed>,
    /// 单条 journal 事件的序列化字节上限（#792）；默认 64 KiB。
    pub flow_journal_max_event_bytes: Option<u64>,
    /// 节点/run 输出内联进 journal 事件的字节上限（#798）；默认 8192，
    /// 0 = 一律写 blob，上限 1 MiB，部署档位再夹一次。
    pub flow_output_inline_bytes: Option<u64>,
    /// 输出保留总开关（#801，`flow_retention`）；默认 true。
    pub flow_retention: Option<bool>,
    /// 迭代边界（map/loop/recursion 帧）item output 的保留策略（#801）；
    /// 默认 failed（与 v1 一致）。
    pub flow_retention_loop_items: Option<LoopItems>,
    /// run 终态 node output 的保留策略（#801）；默认 keep。
    pub flow_retention_step_output: Option<StepOutput>,
    /// 一次表达式求值的步数上限（#792）；默认 100000。
    pub flow_eval_max_ops: Option<usize>,
    /// 集合算子一次最多处理的项数（#792）；默认 1000。
    pub flow_eval_max_collection_items: Option<usize>,
    /// `$reduce` 累加器的字节上限（#792）；默认 1 MiB。
    pub flow_eval_max_reduce_bytes: Option<usize>,
    pub file_roots: Option<Vec<PathBuf>>,
    pub script_allow: Option<Vec<PathBuf>>,
    /// Per-service log directory; empty uses the platform default.
    pub logs_dir: Option<PathBuf>,
    /// Optional read-only static site root. When set, the daemon serves files
    /// under this directory at `/static/`. Relative values resolve against the
    /// directory containing `svcd.conf`, like the other paths.
    pub static_root: Option<PathBuf>,
    /// Rotation threshold for one log file. Default is chosen by the workload
    /// shape (it does not scale with the memory budget).
    pub log_max_bytes: Option<u64>,
    /// Number of rotated files to keep (1 = only the current file).
    pub log_rotations: Option<usize>,
    /// `false` keeps logs on stderr/syslog only. Default: true.
    pub log_to_file: Option<bool>,
    pub log_level: Option<crate::platform::log::Level>,
    pub log: Option<bool>,
    /// Explicit thread stack sizes. The workload shape supplies the defaults.
    pub request_stack_bytes: Option<usize>,
    pub io_stack_bytes: Option<usize>,
    /// Worker threads for the blocking face pool. Default: 2, clamped 2..8.
    pub blocking_threads: Option<usize>,
    /// 宿主阻塞池的 worker 数（#551）：只跑不碰 Supervisor/Engine 的纯 I/O。
    /// 默认 tiny 1 条、其余 2 条，clamp 1..8；worker 空闲常驻，不做空闲销毁。
    pub host_blocking_threads: Option<usize>,
    /// 一个包同时最多跑几个 hook 进程（#624）：`concurrent: false` 的包固定
    /// 串行。默认 4，clamp 1..32；派生期越界会记一条 override 并回落到默认值。
    pub hook_parallel: Option<usize>,
    /// `concurrent: false` 的包最多能有多少个调用排队等轮到自己。默认 16，
    /// clamp 1..1024；串行包本身仍然一次只跑一个。
    pub hook_queue: Option<usize>,
    /// 看门狗采样线程（#551）：`on`/`off`。默认 tiny 关、其余开；关掉就
    /// 不 spawn 这条线程，事件循环的心跳照写，只是没人采样。
    pub watchdog: Option<bool>,
    /// Runtime overrides/caps for the HTTP surface. All values are bytes or
    /// counts; `limits` clamps them to a safe range.
    pub max_body_bytes: Option<u64>,
    pub max_json_body_bytes: Option<u64>,
    pub max_complete_body_bytes: Option<u64>,
    pub max_header_bytes: Option<usize>,
    pub max_streams: Option<usize>,
    pub stream_buffer_bytes: Option<usize>,
    pub max_connections: Option<usize>,
    pub max_connections_per_ip: Option<usize>,
    pub max_subscriptions: Option<usize>,
    pub max_subscribers_per_plugin: Option<usize>,
    pub http_idle_timeout_secs: Option<u64>,
    pub max_package_bytes: Option<u64>,
    pub transfer_timeout_secs: Option<u64>,
    /// Bound for one management route's control-channel round trip.
    /// Default: 30, clamped 1..300. Requires a daemon restart.
    pub control_timeout_secs: Option<u64>,
    /// 默认调用超时（毫秒）；0/缺失时由 limits 取默认值。
    pub default_timeout_ms: Option<u64>,
    /// 调用超时上限（毫秒）；必须 >= default_timeout。
    pub max_timeout_ms: Option<u64>,
    pub ws_max_message_bytes: Option<usize>,
    pub ws_inflight_bytes: Option<usize>,
    pub ws_inflight_requests: Option<usize>,
    pub ws_buffer_shrink_bytes: Option<usize>,
    pub ws_raw_enabled: Option<bool>,
    pub ws_raw_max_bytes: Option<usize>,
    pub ws_raw_queue: Option<usize>,
    /// Queued management requests between the server loop and the supervisor
    /// loop. Derived from the memory budget; clamped 8..4096.
    pub pending_queue: Option<usize>,
    /// Progress events queued between the reactor and one MCP stream. Derived
    /// from the memory budget; clamped 4..1024.
    pub progress_queue: Option<usize>,
    /// Whether an MCP client that accepts both JSON and SSE gets a stream.
    /// Default false: the one-JSON body is the cheaper path (no stream slot,
    /// no reactor hop), and a client that only accepts SSE still streams.
    pub mcp_streaming: Option<bool>,
    /// Jobs the blocking pool may queue before it answers 503 busy. Derived
    /// from the connection count (a queued job belongs to an admitted
    /// connection, so a larger queue can never be used); clamped to 1..1024.
    pub blocking_queue: Option<usize>,
    /// The share of this machine's CPU the daemon may use, 0..100. 0 (the
    /// default) means no cap. Above 0 the daemon installs the platform's hard
    /// cap when it can (a cgroup cpu.max on Linux) and always sheds new
    /// connections once its own CPU use stays above the target.
    pub cpu_budget_percent: Option<usize>,
    /// The peak memory this process may plan for, in bytes. `auto` (or absent)
    /// discounts the probed free memory; a number is taken as written and only
    /// clamped by the floor and the compile-time ceiling. See
    /// [`crate::platform::limits`].
    pub mem_budget_bytes: Option<u64>,
    /// The peak memory this process may plan for, as a percentage of the same
    /// probe `auto` uses (available memory). Mutually exclusive with
    /// `mem_budget_bytes`: the document asks for a size one way or the other.
    /// Resolved against the probe at startup and only clamped by the
    /// compile-time ceiling, like an explicit number.
    pub mem_budget_percent: Option<usize>,
    /// How the budget is spent. Absent derives the shape from the budget:
    /// below 512 MiB `tiny`, below 2 GiB `interactive`, otherwise `streaming`.
    pub workload: Option<Workload>,
    /// 部署档：`edge` / `pc` / `server`。未设（`auto`）时按内存预算推导；
    /// 显式设置只决定 flow 预算的档位上限，不改内存预算本身。
    pub profile: Option<DeploymentProfile>,
    /// Probe inputs stated by the document. Each one is taken as written and
    /// the matching OS read is skipped, which is how a container with an
    /// unhelpful `/proc` — or a reproduction of someone else's machine — states
    /// its resources without an environment override.
    pub probe_available_memory: Option<u64>,
    /// What the memory cgroup still allows (`memory.max - memory.current`).
    pub probe_cgroup_remaining: Option<u64>,
    pub probe_cpus: Option<usize>,
    pub probe_install_free_disk: Option<u64>,
    pub probe_temp_free_disk: Option<u64>,
    /// Relocated installation root for hosts whose `/usr` is read-only and
    /// whose writable tree is limited (SR6110: only `/etc` persists). When
    /// set, `--install` puts the binary, aliases and `svcd_daemon.sh` here;
    /// `data` and `logs` default to `<install_dir>/data` and `<install_dir>/logs`.
    pub install_dir: Option<PathBuf>,
    /// Allow installs to fall back to accepting a package whose signature
    /// cannot be verified. Default `false`: unsigned packages are rejected.
    pub allow_insecure_install: bool,
    /// Trust the vendor backend's own login for the console: `POST
    /// /vendor-login` mints a session from the device's :80 web root instead of
    /// `auth_passwd`. Off by default (ADR-0032).
    pub vendor_login: bool,
    /// 复合应用包组件隔离（ADR-0067）：默认 `false` 时安装身份 + 配置指纹相同的
    /// 实例/进程在多个主插件之间共享；`true` 时即使配置相同也按主插件各起独立
    /// 实例/进程。需要重启生效。
    pub app_component_isolation: bool,
    /// Ask which plugin root a package goes to (#299). Off means the host picks
    /// the smallest root with room, which is what it did before the switch
    /// existed. Unset counts as on: the console offers the choice.
    pub manual_install_root: Option<bool>,
    /// What closing a desktop window does. The client reads this at startup;
    /// the daemon only parses and documents it. Default is `tray` (option 1).
    pub close_action: Option<CloseAction>,
}

impl Settings {
    /// The probe inputs this document states; every other item is probed.
    pub fn probe_overrides(&self) -> crate::platform::resources::ProbeOverrides {
        crate::platform::resources::ProbeOverrides {
            available_memory: self.probe_available_memory,
            cgroup_remaining: self.probe_cgroup_remaining,
            cpus: self.probe_cpus,
            install_free_disk: self.probe_install_free_disk,
            temp_free_disk: self.probe_temp_free_disk,
        }
    }
    /// 宿主阻塞池的 worker 数：默认 tiny 1 条、其余 2 条，clamp 1..8。
    ///
    /// 形状参数必须传进来：默认值跟 mini 设备省一条常驻线程，而 shape
    /// 只在派生阶段才知道（`Resources::workload`）。
    pub fn host_blocking_threads(&self, workload: Workload) -> usize {
        let default = match workload {
            Workload::Tiny => 1,
            Workload::Interactive | Workload::Streaming => 2,
        };
        self.host_blocking_threads.unwrap_or(default).clamp(1, 8)
    }

    /// 看门狗采样线程是否启动：tiny 默认关（小设备上那条 200 ms 的采样线程
    /// 换不来诊断价值），其余形状默认开；显式的 `watchdog = on|off` 一律优先。
    pub fn watchdog_enabled(&self, workload: Workload) -> bool {
        self.watchdog.unwrap_or(workload != Workload::Tiny)
    }

    pub fn temp_retention(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.temp_retention_secs.unwrap_or(2 * 60 * 60))
    }

    pub fn temp_cleanup_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.temp_cleanup_interval_secs.unwrap_or(5 * 60))
    }

    /// The supervisor's periodic rescan cadence. `0` means "never rescan".
    pub fn rescan_interval_ms(&self) -> u64 {
        self.rescan_interval_ms.unwrap_or(5_000)
    }

    /// 调用统计的落盘周期（秒）。`0` 表示关闭：监督循环不建 `stats.log`，
    /// 也不为它安排定时器（ADR-0024）。
    pub fn stats_interval_secs(&self) -> u64 {
        self.stats_interval_secs.unwrap_or(300)
    }

    /// 完成后的调用作业保留时长（ADR-0070）：默认 1 小时。
    pub fn job_ttl(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.job_ttl_secs.unwrap_or(60 * 60))
    }

    /// 每个 owner 最多保留的已完成调用作业数（ADR-0070）：默认 128。
    pub fn job_max_per_owner(&self) -> usize {
        self.job_max_per_owner.unwrap_or(128).max(1)
    }

    /// 每个 owner 的持久化作业结果文件总字节上限（ADR-0070）：默认 64 MiB。
    pub fn job_result_bytes_per_owner(&self) -> u64 {
        self.job_result_bytes_per_owner
            .unwrap_or(64 * 1024 * 1024)
            .max(1)
    }
}

mod builtin;
mod close_action;
mod env;
mod flow;
mod values;

pub use close_action::CloseAction;
#[cfg_attr(not(feature = "flow"), allow(unused_imports))]
pub use flow::{
    EvalSettings, FlowSettings, JournalFsync, JournalOnExceed, JournalSettings, LoopItems,
    RetentionSettings, StepOutput, EVAL_MAX_COLLECTION_ITEMS_DEFAULT, EVAL_MAX_OPS_DEFAULT,
    EVAL_MAX_REDUCE_BYTES_DEFAULT, OUTPUT_INLINE_BYTES_DEFAULT,
};

#[cfg(any(test, feature = "http"))]
pub use values::parse_byte_size;
use values::{parse_bool, parse_u64, parse_usize, strip_comment};

pub(crate) use env::ENV_KEYS;

/// Build a document from the environment and append it after the file, so the
/// normal parser sees the override last and every validation rule stays in one
/// place. Empty values mean "not set"; a multi-line value cannot be a config
/// line and is rejected instead of being silently truncated.
fn environment_document(env: impl Fn(&str) -> Option<String>) -> Result<String, String> {
    let mut text = String::new();
    for key in ENV_KEYS {
        let name = format!("SVCD_{}", key.to_ascii_uppercase());
        let Some(value) = env(&name) else {
            continue;
        };
        if value.is_empty() {
            continue;
        }
        if value.contains(['\n', '\r']) {
            return Err(format!("{} must not contain a newline", name));
        }
        text.push_str(key);
        text.push_str(" = ");
        text.push_str(&value);
        text.push('\n');
    }
    Ok(text)
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_byte_size_accepts_digits_and_binary_suffixes() {
        assert_eq!(parse_byte_size("33554432"), Some(33_554_432));
        assert_eq!(parse_byte_size("32 MiB"), Some(33_554_432));
        assert_eq!(parse_byte_size("32mib"), Some(33_554_432));
        assert_eq!(parse_byte_size("512 KiB"), Some(524_288));
        assert_eq!(parse_byte_size("1G"), Some(1024 * 1024 * 1024));
        assert_eq!(parse_byte_size(" 16 M "), Some(16 * 1024 * 1024));
        for rejected in [
            "",
            "MiB",
            "12 apples",
            "1.5 MiB",
            "-1 MiB",
            "18446744073709551616",
        ] {
            assert_eq!(parse_byte_size(rejected), None, "{rejected:?}");
        }
    }
    use super::*;

    #[test]
    fn environment_document_uses_svcd_prefixed_keys() {
        let doc = environment_document(|name| match name {
            "SVCD_BIND" => Some("127.0.0.1:9".into()),
            "SVCD_MAX_STREAMS" => Some("7".into()),
            "SVCD_DATA_DIR" => Some("/env/data".into()),
            "SVCD_ALLOW_INSECURE_INSTALL" => Some("on".into()),
            _ => None,
        })
        .expect("env document");
        let settings = parse(&doc, Path::new("/etc/svcd")).expect("parse env");
        assert_eq!(
            settings.bind,
            Some("127.0.0.1:9".parse::<SocketAddr>().expect("bind"))
        );
        assert_eq!(settings.max_streams, Some(7));
        assert_eq!(settings.data_dir, Some(PathBuf::from("/env/data")));
        assert!(settings.allow_insecure_install);
    }

    #[test]
    fn environment_document_wins_over_the_file() {
        let file = parse("bind = 127.0.0.1:1\nmax_streams = 1\n", Path::new("/etc")).expect("file");
        let env = environment_document(|name| match name {
            "SVCD_BIND" => Some("127.0.0.1:2".into()),
            "SVCD_MAX_STREAMS" => Some("3".into()),
            _ => None,
        })
        .expect("env");
        let combined = format!("bind = 127.0.0.1:1\nmax_streams = 1\n{}", env);
        let settings = parse(&combined, Path::new("/etc")).expect("combined");
        assert_eq!(
            settings.bind,
            Some("127.0.0.1:2".parse::<SocketAddr>().expect("bind"))
        );
        assert_eq!(settings.max_streams, Some(3));
        assert_eq!(file.max_streams, Some(1));
    }

    #[test]
    fn environment_override_rejects_a_multiline_value() {
        let error = environment_document(|name| {
            (name == "SVCD_AUTH_PASSWD").then(|| "one\ntwo".to_string())
        })
        .expect_err("newline");
        assert!(error.contains("SVCD_AUTH_PASSWD"), "{error}");
    }

    #[test]
    fn an_empty_environment_value_is_not_an_override() {
        let doc =
            environment_document(|name| (name == "SVCD_BIND").then(String::new)).expect("empty");
        assert!(doc.is_empty(), "{doc}");
    }

    #[test]
    fn parses_all_keys_and_resolves_relative_paths() {
        let settings = parse(
            "\u{feff}# svcd runtime\nbind = 0.0.0.0:8787\nallow_insecure_install = on\napp_component_isolation = on\nconfig_dir = /srv/svcd\ndata_dir = state\nlogs_dir = logs\nstatic_root = public\ninstall_dir = /etc/sr/svcd\nauth_passwd = pbkdf2-sha256$10000$c2FsdA$aGFzaA\nplugins_dir = plugins\nservices_dir = /var/lib/svcd/services.d\ntemp_dir = /var/tmp/svcd\ntemp_retention_secs = 3600\ntemp_cleanup_interval_secs = 60\nstats_interval_secs = 120\nrescan_interval_ms = 250\nboot_scan_wait_ms = 0\n",
            Path::new("/etc/svcd"),
        )
        .expect("parse");
        assert_eq!(
            settings.bind,
            Some("0.0.0.0:8787".parse::<SocketAddr>().expect("bind"))
        );
        assert!(settings.allow_insecure_install);
        assert!(settings.app_component_isolation);
        assert_eq!(settings.config_dir, Some(PathBuf::from("/srv/svcd")));
        assert_eq!(settings.data_dir, Some(PathBuf::from("/etc/svcd/state")));
        assert_eq!(settings.logs_dir, Some(PathBuf::from("/etc/svcd/logs")));
        assert_eq!(
            settings.static_root,
            Some(PathBuf::from("/etc/svcd/public"))
        );
        assert_eq!(settings.install_dir, Some(PathBuf::from("/etc/sr/svcd")));
        assert_eq!(
            settings.auth_passwd.as_deref(),
            Some("pbkdf2-sha256$10000$c2FsdA$aGFzaA")
        );
        // `plugins_dir` is live again (ADR-0030); a relative entry resolves
        // against the document's directory like every other path key.
        assert_eq!(
            settings.plugins_dir,
            vec![PathBuf::from("/etc/svcd/plugins")]
        );
        assert_eq!(
            settings
                .ignored_path_keys
                .iter()
                .map(|ignored| ignored.key)
                .collect::<Vec<_>>(),
            vec!["services_dir", "temp_dir"]
        );
        assert_eq!(settings.temp_retention_secs, Some(3600));
        assert_eq!(settings.temp_cleanup_interval_secs, Some(60));
        assert_eq!(settings.stats_interval_secs, Some(120));
        assert_eq!(settings.rescan_interval_ms, Some(250));
        // Removed from behavior but still accepted so an old document boots.
        assert_eq!(settings.boot_scan_wait_ms, Some(0));
        assert_eq!(settings.rescan_interval_ms(), 250);
        assert_eq!(settings.temp_retention().as_secs(), 3600);
        assert_eq!(settings.temp_cleanup_interval().as_secs(), 60);
        assert_eq!(settings.stats_interval_secs(), 120);
    }

    #[test]
    fn a_plugin_root_list_keeps_order_drops_duplicates_and_rejects_empty_entries() {
        let settings = parse(
            "plugins_dir = /mnt/sd/svcd/plugins, plugins, /mnt/sd/svcd/plugins\n",
            Path::new("/etc/svcd"),
        )
        .expect("parse");
        assert_eq!(
            settings.plugins_dir,
            vec![
                PathBuf::from("/mnt/sd/svcd/plugins"),
                PathBuf::from("/etc/svcd/plugins"),
            ]
        );

        // An empty entry is a typo that would silently widen the list, so it
        // is refused instead of skipped.
        let error =
            parse("plugins_dir = /one,,/two\n", Path::new("/etc/svcd")).expect_err("empty entry");
        assert!(error.contains("empty entry"), "{error}");
    }

    #[test]
    fn blank_lines_and_duplicate_keys_are_tolerated() {
        let settings = parse(
            "bind = 127.0.0.1:1\n\n   \n# comment\nbind = 127.0.0.1:2\n",
            Path::new("/etc/svcd"),
        )
        .expect("parse");
        assert_eq!(
            settings.bind,
            Some("127.0.0.1:2".parse::<SocketAddr>().expect("bind")),
            "the last declaration wins"
        );
    }

    #[test]
    fn update_value_collapses_duplicate_keys() {
        let directory = crate::platform::test_support::temp_dir()
            .join(format!("svcd-settings-{}", std::process::id()));
        fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("svcd.conf");
        fs::write(
            &path,
            "bind = 127.0.0.1:1\n\nbind = 127.0.0.1:2\nallow_insecure_install = yes\n",
        )
        .expect("write conf");
        update_value(&path, "bind", "127.0.0.1:3").expect("update");
        let text = fs::read_to_string(&path).expect("read conf");
        assert_eq!(text.matches("bind").count(), 1, "{text}");
        assert!(text.contains("bind = 127.0.0.1:3"), "{text}");
        assert!(text.contains("allow_insecure_install = yes"), "{text}");
        let _ = fs::remove_dir_all(&directory);
    }
    #[test]
    fn host_blocking_threads_is_one_on_tiny_and_clamped() {
        let base = Path::new("/etc/svcd");
        let default = Settings::default();
        assert_eq!(default.host_blocking_threads(Workload::Tiny), 1);
        assert_eq!(default.host_blocking_threads(Workload::Interactive), 2);
        assert_eq!(default.host_blocking_threads(Workload::Streaming), 2);

        let low = parse("host_blocking_threads = 0\n", base).expect("zero parses");
        assert_eq!(low.host_blocking_threads(Workload::Tiny), 1);
        let high = parse("host_blocking_threads = 9\n", base).expect("nine parses");
        assert_eq!(high.host_blocking_threads(Workload::Streaming), 8);
        let explicit = parse("host_blocking_threads = 4\n", base).expect("four parses");
        assert_eq!(explicit.host_blocking_threads(Workload::Tiny), 4);
    }

    #[test]
    fn the_watchdog_is_off_on_tiny_and_on_everywhere_else_unless_stated() {
        let base = Path::new("/etc/svcd");
        let default = Settings::default();
        assert!(!default.watchdog_enabled(Workload::Tiny));
        assert!(default.watchdog_enabled(Workload::Interactive));
        assert!(default.watchdog_enabled(Workload::Streaming));

        let on = parse("watchdog = on\n", base).expect("on parses");
        assert!(on.watchdog_enabled(Workload::Tiny));
        let off = parse("watchdog = off\n", base).expect("off parses");
        assert!(!off.watchdog_enabled(Workload::Streaming));

        let error = parse("watchdog = maybe\n", base).expect_err("maybe is refused");
        assert!(error.contains("watchdog"), "{error}");
    }

    #[test]
    fn parses_runtime_limit_and_log_keys() {
        let settings = parse(
            "logs_dir = logs\n\
             log_max_bytes = 65536\n\
             log_rotations = 2\n\
             log_to_file = off\n\
             log_level = warn\n\
             log = off\n\
             request_stack_bytes = 131072\n\
             io_stack_bytes = 65536\n\
             blocking_threads = 4\n\
             max_connections = 32\n\
             max_connections_per_ip = 8\n\
             max_subscriptions = 4\n\
             max_subscribers_per_plugin = 4\n\
             http_idle_timeout_secs = 30\n\
             max_body_bytes = 8388608\n\
             max_json_body_bytes = 65536\n\
             max_complete_body_bytes = 131072\n\
             max_header_bytes = 8192\n\
             max_streams = 8\n\
             stream_buffer_bytes = 16384\n\
             max_package_bytes = 8388608\n\
             transfer_timeout_secs = 120\n\
             control_timeout_secs = 30\n\
             default_timeout = 45000\n\
             max_timeout = 450000\nhost_blocking_threads = 4\nhook_parallel = 3\nhook_queue = 7\n",
            Path::new("/etc/svcd"),
        )
        .expect("parse");
        assert_eq!(settings.logs_dir, Some(PathBuf::from("/etc/svcd/logs")));
        assert_eq!(settings.log_max_bytes, Some(65536));
        assert_eq!(settings.log_rotations, Some(2));
        assert_eq!(settings.log_to_file, Some(false));
        assert_eq!(settings.log_level, Some(crate::platform::log::Level::Warn));
        assert_eq!(settings.log, Some(false));
        assert_eq!(settings.request_stack_bytes, Some(131072));
        assert_eq!(settings.io_stack_bytes, Some(65536));
        assert_eq!(settings.blocking_threads, Some(4));
        assert_eq!(settings.host_blocking_threads, Some(4));
        assert_eq!(settings.host_blocking_threads(Workload::Tiny), 4);
        assert_eq!(settings.hook_parallel, Some(3));
        assert_eq!(settings.hook_queue, Some(7));
        assert_eq!(settings.max_connections, Some(32));
        assert_eq!(settings.max_connections_per_ip, Some(8));
        assert_eq!(settings.max_subscriptions, Some(4));
        assert_eq!(settings.max_subscribers_per_plugin, Some(4));
        assert_eq!(settings.http_idle_timeout_secs, Some(30));
        assert_eq!(settings.max_body_bytes, Some(8 * 1024 * 1024));
        assert_eq!(settings.max_json_body_bytes, Some(65536));
        assert_eq!(settings.max_complete_body_bytes, Some(131072));
        assert_eq!(settings.max_header_bytes, Some(8192));
        assert_eq!(settings.max_streams, Some(8));
        assert_eq!(settings.stream_buffer_bytes, Some(16384));
        assert_eq!(settings.max_package_bytes, Some(8 * 1024 * 1024));
        assert_eq!(settings.transfer_timeout_secs, Some(120));
        assert_eq!(settings.control_timeout_secs, Some(30));
        assert_eq!(settings.default_timeout_ms, Some(45_000));
        assert_eq!(settings.max_timeout_ms, Some(450_000));
    }

    #[test]
    fn close_action_accepts_names_and_the_documented_numbers() {
        for (value, expected) in [
            ("tray", CloseAction::Tray),
            ("1", CloseAction::Tray),
            ("hide", CloseAction::Hide),
            ("2", CloseAction::Hide),
            ("quit", CloseAction::Quit),
            ("3", CloseAction::Quit),
        ] {
            let settings =
                parse(&format!("close_action = {value}\n"), Path::new("/etc/svcd")).expect("parse");
            assert_eq!(settings.close_action, Some(expected), "{value}");
        }
        let error = parse("close_action = nope\n", Path::new("/etc/svcd")).expect_err("invalid");
        assert!(error.contains("tray|hide|quit"), "{error}");
    }

    #[test]
    fn temp_defaults_are_two_hours_and_five_minutes() {
        let settings = Settings::default();
        assert_eq!(settings.temp_retention().as_secs(), 2 * 60 * 60);
        assert_eq!(settings.temp_cleanup_interval().as_secs(), 5 * 60);
        assert!(!settings.allow_insecure_install);
    }

    #[test]
    fn the_rescan_cadence_defaults_to_five_seconds() {
        let settings = Settings::default();
        assert_eq!(settings.rescan_interval_ms(), 5_000);
        // The boot wait was removed (ADR-0005 amendment): no default exists.
        assert_eq!(settings.boot_scan_wait_ms, None);
    }

    /// Without an env override the document value survives the bootstrap pass;
    /// the override path itself is covered end to end by the tests that start a
    /// daemon with `SVCD_RESCAN_INTERVAL_MS`.
    #[test]
    fn a_configured_path_keeps_its_separators_on_other_hosts() {
        let settings = parse("install_dir = /opt/svcd\n", Path::new("/etc/svcd")).expect("parse");
        assert_eq!(settings.install_dir, Some(PathBuf::from("/opt/svcd")));
    }

    #[cfg(windows)]
    #[test]
    fn a_windows_path_is_stored_with_backslashes() {
        let settings = parse(
            "install_dir = d:/svcd\nplugins_dir = d:/a/plugins,d:/b/plugins\n",
            Path::new("C:\\config"),
        )
        .expect("parse");
        assert_eq!(settings.install_dir, Some(PathBuf::from(r"d:\svcd")));
        assert_eq!(
            settings.plugins_dir,
            vec![
                PathBuf::from(r"d:\a\plugins"),
                PathBuf::from(r"d:\b\plugins")
            ]
        );
    }

    #[test]
    fn relative_install_dir_resolves_against_the_conf_directory() {
        let settings = parse("install_dir = sr/svcd\n", Path::new("/etc/svcd")).expect("parse");
        assert_eq!(
            settings.install_dir,
            Some(PathBuf::from("/etc/svcd/sr/svcd"))
        );
    }

    #[test]
    fn update_value_replaces_or_appends_one_key() {
        let directory = crate::platform::test_support::temp_dir().join(format!(
            "svcd-settings-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("svcd.conf");
        fs::write(&path, "# keep\nbind = 127.0.0.1:8787\nauth_passwd = old\n").expect("write conf");

        update_value(&path, "auth_passwd", "new$hash").expect("replace");
        let text = fs::read_to_string(&path).expect("read");
        assert_eq!(
            text,
            "# keep\nbind = 127.0.0.1:8787\nauth_passwd = new$hash\n"
        );

        update_value(&path, "bind", "0.0.0.0:8787").expect("append");
        let text = fs::read_to_string(&path).expect("read");
        assert!(text.contains("auth_passwd = new$hash"));
        assert!(text.contains("bind = 0.0.0.0:8787"), "{text}");

        let _ = fs::remove_dir_all(&directory);
    }
    #[test]
    fn false_spellings_are_false() {
        for value in ["false", "0", "off", "no", "FALSE"] {
            let settings = parse(
                &format!("allow_insecure_install = {value}\n"),
                Path::new("/etc/svcd"),
            )
            .expect("parse");
            assert!(!settings.allow_insecure_install, "{value}");
        }
    }

    #[test]
    fn job_result_byte_cap_parses_and_rejects_zero() {
        let settings = parse(
            "job_result_bytes_per_owner = 1234\n",
            Path::new("/etc/svcd"),
        )
        .expect("parse");
        assert_eq!(settings.job_result_bytes_per_owner, Some(1234));
        assert_eq!(settings.job_result_bytes_per_owner(), 1234);
        assert_eq!(
            Settings::default().job_result_bytes_per_owner(),
            64 * 1024 * 1024
        );
        for key in ["job_max_per_owner", "job_result_bytes_per_owner"] {
            let text = format!("{key} = 0\n");
            assert!(parse(&text, Path::new("/etc/svcd")).is_err(), "{key}");
        }
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        let settings = parse(
            "\n# comment\n   \nbind = 127.0.0.1:0\n",
            Path::new("/etc/svcd"),
        )
        .expect("parse");
        assert_eq!(
            settings.bind,
            Some("127.0.0.1:0".parse::<SocketAddr>().expect("bind"))
        );
    }

    #[test]
    fn rejects_unknown_keys_and_bad_values() {
        for text in [
            "unknown = 1\n",
            "bind = 70000\n",
            "bind = nope\n",
            "bind = 127.0.0.1\n",
            "allow_insecure_install = maybe\n",
            "log_level = loud\n",
            "log = maybe\n",
            "bind 127.0.0.1:8787\n",
            "= 1\n",
        ] {
            assert!(parse(text, Path::new("/etc/svcd")).is_err(), "{text:?}");
        }
    }
    #[cfg(windows)]
    #[test]
    fn windows_absolute_paths_are_not_joined_again() {
        let settings =
            parse("data_dir = C:\\svcd\\data\n", Path::new("C:\\config")).expect("parse");
        assert_eq!(settings.data_dir, Some(PathBuf::from(r"C:\svcd\data")));
    }
}

#[cfg(test)]
mod document_tests;

#[cfg(test)]
mod builtin_tests;

#[cfg(test)]
mod flow_tests;
