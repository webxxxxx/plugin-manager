//! `svcd.conf` 的解析与加载：从 `settings.rs` 拆出，保持单文件预算。

use super::*;
/// Load the document this process runs with.
///
/// One call resolves the file *and* parses it, so the composition root
/// ([`crate::platform::config::Config::bootstrap`]) gets both values from a single read.
/// Precedence: an explicit `--conf` (which must exist), then
/// `SVCD_CONFIG_DIR`, then `<program dir>/config/svcd.conf`, then
/// `<program dir>/svcd.conf`, then the platform config directory. A
/// missing file in a discovered location is an empty document, not an error; a
/// broken one is an error. There is no process cache: every caller decides once
/// and passes the value down.
pub(crate) fn load(conf: Option<&Path>) -> Result<(Settings, Option<PathBuf>), String> {
    if let Some(path) = conf {
        if !path.is_file() {
            return Err(format!("config not found: {}", path.display()));
        }
        return Ok((load_from(path)?, Some(path.to_path_buf())));
    }
    let path = discovered_conf();
    Ok((load_from(&path)?, Some(path)))
}

/// The document a process without `--conf` resolves to.
///
/// Discovery is separate from parsing so a caller that reads the document
/// without the environment overrides (the installer, which reports the file as
/// the daemon will read it) names the same path.
pub(crate) fn discovered_conf() -> PathBuf {
    if let Some(dir) = std::env::var_os("SVCD_CONFIG_DIR") {
        return PathBuf::from(dir).join("svcd.conf");
    }
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
    {
        for path in [dir.join("config").join("svcd.conf"), dir.join("svcd.conf")] {
            if path.is_file() {
                return path;
            }
        }
    }
    crate::platform::host::dirs::default_config_dir().join("svcd.conf")
}

fn load_from(path: &Path) -> Result<Settings, String> {
    let mut text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("read {}: {}", path.display(), error)),
    };
    let env = environment_document(|name| std::env::var(name).ok())?;
    if !env.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&env);
    }
    parse(&text, path.parent().unwrap_or(Path::new(".")))
        .map_err(|error| format!("{}: {}", path.display(), error))
}

pub fn parse(text: &str, base: &Path) -> Result<Settings, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut settings = Settings::default();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("line {}: expected key = value", index + 1))?;
        let key = key.trim();
        let value = strip_comment(value.trim());
        if key.is_empty() {
            return Err(format!("line {}: empty key", index + 1));
        }
        if value.is_empty() {
            return Err(format!("line {}: empty value for {}", index + 1, key));
        }
        // When adding or removing a key here, update ENV_KEYS above; that list
        // is the whole environment-override surface.
        match key {
            "bind" => {
                settings.bind = Some(
                    value
                        .parse::<SocketAddr>()
                        .map_err(|_| format!("line {}: invalid bind {:?}", index + 1, value))?,
                );
            }
            "manual_install_root" => {
                settings.manual_install_root = Some(parse_bool(value).ok_or_else(|| {
                    format!("line {}: manual_install_root must be on or off", index)
                })?)
            }
            "close_action" => {
                settings.close_action = Some(CloseAction::parse(value).ok_or_else(|| {
                    let names: Vec<&str> = CloseAction::ALL
                        .iter()
                        .map(|action| action.as_str())
                        .collect();
                    format!(
                        "line {}: invalid close_action {:?} ({} | 1 | 2 | 3)",
                        index + 1,
                        value,
                        names.join("|")
                    )
                })?)
            }
            "allow_insecure_install" => {
                settings.allow_insecure_install = parse_bool(value).ok_or_else(|| {
                    format!(
                        "line {}: invalid allow_insecure_install {:?}",
                        index + 1,
                        value
                    )
                })?;
            }
            "vendor_login" => {
                settings.vendor_login = parse_bool(value).ok_or_else(|| {
                    format!("line {}: invalid vendor_login {:?}", index + 1, value)
                })?;
            }
            "app_component_isolation" => {
                settings.app_component_isolation = parse_bool(value).ok_or_else(|| {
                    format!(
                        "line {}: invalid app_component_isolation {:?}",
                        index + 1,
                        value
                    )
                })?;
            }
            "config_dir" => settings.config_dir = Some(resolve(base, value)),
            "data_dir" => settings.data_dir = Some(resolve(base, value)),
            "static_root" => settings.static_root = Some(resolve(base, value)),
            "install_dir" => settings.install_dir = Some(resolve(base, value)),
            "auth_passwd" => settings.auth_passwd = Some(value.to_string()),
            // One or more plugin roots, comma-separated, in priority order
            // (ADR-0030). The first root is where a new plugin goes by default.
            "plugins_dir" => {
                settings.plugins_dir = parse_plugin_roots(base, value, index)?;
            }
            // Removed in ADR-0023. Parsing them lets an old document boot; the
            // resolver ignores the value and the bootstrap warns with the
            // derived path. A syntax error in the line is still an error.
            "services_dir" | "temp_dir" => settings.ignored_path_keys.push(IgnoredPathKey {
                key: if key == "services_dir" {
                    "services_dir"
                } else {
                    "temp_dir"
                },
                value: resolve(base, value),
            }),
            "temp_retention_secs" => {
                let seconds = value.parse::<u64>().map_err(|_| {
                    format!(
                        "line {}: invalid temp_retention_secs {:?}",
                        index + 1,
                        value
                    )
                })?;
                if seconds == 0 {
                    return Err(format!(
                        "line {}: temp_retention_secs must be greater than zero",
                        index + 1
                    ));
                }
                settings.temp_retention_secs = Some(seconds);
            }
            "temp_cleanup_interval_secs" => {
                settings.temp_cleanup_interval_secs = Some(value.parse::<u64>().map_err(|_| {
                    format!(
                        "line {}: invalid temp_cleanup_interval_secs {:?}",
                        index + 1,
                        value
                    )
                })?);
            }
            "stats_interval_secs" => {
                settings.stats_interval_secs = Some(parse_u64(value, "stats_interval_secs", index)?)
            }
            "job_ttl_secs" => {
                let seconds = parse_u64(value, "job_ttl_secs", index)?;
                if seconds == 0 {
                    return Err(format!(
                        "line {}: job_ttl_secs must be greater than zero",
                        index + 1
                    ));
                }
                settings.job_ttl_secs = Some(seconds);
            }
            "job_max_per_owner" => {
                let max = parse_usize(value, "job_max_per_owner", index)?;
                if max == 0 {
                    return Err(format!(
                        "line {}: job_max_per_owner must be greater than zero",
                        index + 1
                    ));
                }
                settings.job_max_per_owner = Some(max);
            }
            "job_result_bytes_per_owner" => {
                let max = parse_u64(value, "job_result_bytes_per_owner", index)?;
                if max == 0 {
                    return Err(format!(
                        "line {}: job_result_bytes_per_owner must be greater than zero",
                        index + 1
                    ));
                }
                settings.job_result_bytes_per_owner = Some(max);
            }
            "rescan_interval_ms" => {
                settings.rescan_interval_ms = Some(parse_u64(value, "rescan_interval_ms", index)?)
            }
            "boot_scan_wait_ms" => {
                // Removed from behavior (ADR-0005 amendment); parsing it keeps
                // an old document bootable. The bootstrap warns and ignores it.
                settings.boot_scan_wait_ms = Some(parse_u64(value, "boot_scan_wait_ms", index)?)
            }
            _ if builtin::is_key(key) => builtin::parse(&mut settings, key, value, index)
                .expect("builtin::is_key guarantees a builtin parse arm")?,
            _ if flow::is_key(key) => flow::parse(&mut settings, key, value, index)
                .expect("flow::is_key guarantees a flow parse arm")?,
            "logs_dir" => settings.logs_dir = Some(resolve(base, value)),
            "log_max_bytes" => {
                settings.log_max_bytes = Some(parse_u64(value, "log_max_bytes", index)?)
            }
            "log_rotations" => {
                settings.log_rotations = Some(parse_usize(value, "log_rotations", index)?)
            }
            "log_to_file" => {
                settings.log_to_file = Some(parse_bool(value).ok_or_else(|| {
                    format!("line {}: invalid log_to_file {:?}", index + 1, value)
                })?)
            }
            "log_level" => {
                settings.log_level =
                    Some(crate::platform::log::Level::parse(value).ok_or_else(|| {
                        let names: Vec<&str> = crate::platform::log::Level::ALL
                            .iter()
                            .map(|level| level.as_str().trim())
                            .collect();
                        format!(
                            "line {}: invalid log_level {:?} ({})",
                            index + 1,
                            value,
                            names.join("|")
                        )
                    })?)
            }
            "log" => {
                settings.log = Some(parse_bool(value).ok_or_else(|| {
                    format!("line {}: log must be on or off, got {:?}", index + 1, value)
                })?)
            }
            "request_stack_bytes" => {
                settings.request_stack_bytes =
                    Some(parse_usize(value, "request_stack_bytes", index)?)
            }
            "io_stack_bytes" => {
                settings.io_stack_bytes = Some(parse_usize(value, "io_stack_bytes", index)?)
            }
            "blocking_threads" => {
                settings.blocking_threads = Some(parse_usize(value, "blocking_threads", index)?)
            }
            "host_blocking_threads" => {
                let threads = parse_usize(value, "host_blocking_threads", index)?;
                // 与 README / 示例一致：超出 1..8 的值被 clamp，而不是拒绝启动。
                settings.host_blocking_threads = Some(threads.clamp(1, 8));
            }
            "hook_parallel" => {
                settings.hook_parallel = Some(parse_usize(value, "hook_parallel", index)?)
            }
            "hook_queue" => settings.hook_queue = Some(parse_usize(value, "hook_queue", index)?),
            "max_in_flight" => {
                settings.max_in_flight = Some(parse_usize(value, "max_in_flight", index)?)
            }
            "plugin_workers" => {
                settings.plugin_workers = Some(parse_usize(value, "plugin_workers", index)?)
            }
            "plugin_queue" => {
                settings.plugin_queue = Some(parse_usize(value, "plugin_queue", index)?)
            }
            "watchdog" => {
                settings.watchdog = Some(parse_bool(value).ok_or_else(|| {
                    format!(
                        "line {}: watchdog must be on or off, got {:?}",
                        index + 1,
                        value
                    )
                })?)
            }
            "mcp_streaming" => {
                settings.mcp_streaming =
                    Some(parse_bool(value).ok_or_else(|| {
                        format!("line {}: mcp_streaming must be on or off", index)
                    })?)
            }
            "blocking_queue" => {
                settings.blocking_queue = Some(parse_usize(value, "blocking_queue", index)?)
            }
            "max_body_bytes" => {
                settings.max_body_bytes = Some(parse_u64(value, "max_body_bytes", index)?)
            }
            "max_json_body_bytes" => {
                settings.max_json_body_bytes = Some(parse_u64(value, "max_json_body_bytes", index)?)
            }
            "max_complete_body_bytes" => {
                settings.max_complete_body_bytes =
                    Some(parse_u64(value, "max_complete_body_bytes", index)?)
            }
            "max_header_bytes" => {
                settings.max_header_bytes = Some(parse_usize(value, "max_header_bytes", index)?)
            }
            "max_streams" => settings.max_streams = Some(parse_usize(value, "max_streams", index)?),
            "stream_buffer_bytes" => {
                settings.stream_buffer_bytes =
                    Some(parse_usize(value, "stream_buffer_bytes", index)?)
            }
            "max_connections" => {
                settings.max_connections = Some(parse_usize(value, "max_connections", index)?)
            }
            "max_connections_per_ip" => {
                settings.max_connections_per_ip =
                    Some(parse_usize(value, "max_connections_per_ip", index)?)
            }
            "max_subscriptions" => {
                settings.max_subscriptions = Some(parse_usize(value, "max_subscriptions", index)?)
            }
            "max_subscribers_per_plugin" => {
                settings.max_subscribers_per_plugin =
                    Some(parse_usize(value, "max_subscribers_per_plugin", index)?)
            }
            "http_idle_timeout_secs" => {
                settings.http_idle_timeout_secs =
                    Some(parse_u64(value, "http_idle_timeout_secs", index)?)
            }
            "max_package_bytes" => {
                settings.max_package_bytes = Some(parse_u64(value, "max_package_bytes", index)?)
            }
            "transfer_timeout_secs" => {
                settings.transfer_timeout_secs =
                    Some(parse_u64(value, "transfer_timeout_secs", index)?)
            }
            "control_timeout_secs" => {
                settings.control_timeout_secs =
                    Some(parse_u64(value, "control_timeout_secs", index)?)
            }
            "default_timeout" => {
                settings.default_timeout_ms = Some(parse_u64(value, "default_timeout", index)?)
            }
            "max_timeout" => {
                settings.max_timeout_ms = Some(parse_u64(value, "max_timeout", index)?)
            }
            "ws_max_message_bytes" => {
                settings.ws_max_message_bytes =
                    Some(parse_usize(value, "ws_max_message_bytes", index)?)
            }
            "ws_inflight_bytes" => {
                settings.ws_inflight_bytes = Some(parse_usize(value, "ws_inflight_bytes", index)?)
            }
            "ws_inflight_requests" => {
                settings.ws_inflight_requests =
                    Some(parse_usize(value, "ws_inflight_requests", index)?)
            }
            "ws_buffer_shrink_bytes" => {
                settings.ws_buffer_shrink_bytes =
                    Some(parse_usize(value, "ws_buffer_shrink_bytes", index)?)
            }
            "ws_raw_enabled" => {
                settings.ws_raw_enabled = Some(parse_bool(value).ok_or_else(|| {
                    format!("line {}: invalid ws_raw_enabled {:?}", index + 1, value)
                })?)
            }
            "ws_raw_max_bytes" => {
                settings.ws_raw_max_bytes = Some(parse_usize(value, "ws_raw_max_bytes", index)?)
            }
            "ws_raw_queue" => {
                settings.ws_raw_queue = Some(parse_usize(value, "ws_raw_queue", index)?)
            }
            "pending_queue" => {
                settings.pending_queue = Some(parse_usize(value, "pending_queue", index)?)
            }
            "cpu_budget_percent" => {
                settings.cpu_budget_percent = Some(parse_usize(value, "cpu_budget_percent", index)?)
            }
            "progress_queue" => {
                settings.progress_queue = Some(parse_usize(value, "progress_queue", index)?)
            }
            "mem_budget_bytes" => {
                settings.mem_budget_bytes = match value {
                    "auto" => None,
                    _ => Some(parse_u64(value, "mem_budget_bytes", index)?),
                }
            }
            "mem_budget_percent" => {
                let percent = parse_usize(value, "mem_budget_percent", index)?;
                if !(1..=100).contains(&percent) {
                    return Err(format!(
                        "line {}: mem_budget_percent must be 1..=100, got {percent}",
                        index + 1
                    ));
                }
                settings.mem_budget_percent = Some(percent);
            }
            "probe_available_memory" => {
                settings.probe_available_memory =
                    Some(parse_u64(value, "probe_available_memory", index)?)
            }
            "probe_cgroup_remaining" => {
                settings.probe_cgroup_remaining =
                    Some(parse_u64(value, "probe_cgroup_remaining", index)?)
            }
            "probe_cpus" => settings.probe_cpus = Some(parse_usize(value, "probe_cpus", index)?),
            "probe_install_free_disk" => {
                settings.probe_install_free_disk =
                    Some(parse_u64(value, "probe_install_free_disk", index)?)
            }
            "probe_temp_free_disk" => {
                settings.probe_temp_free_disk =
                    Some(parse_u64(value, "probe_temp_free_disk", index)?)
            }
            "profile" => {
                settings.profile = if value == "auto" {
                    None
                } else {
                    Some(DeploymentProfile::parse(value).ok_or_else(|| {
                        format!(
                            "line {}: invalid profile {:?} (edge|pc|server|auto)",
                            index + 1,
                            value
                        )
                    })?)
                }
            }
            "workload" => {
                settings.workload = Some(Workload::parse(value).ok_or_else(|| {
                    format!(
                        "line {}: invalid workload {:?} ({})",
                        index + 1,
                        value,
                        Workload::ALL.map(Workload::as_str).join("|")
                    )
                })?)
            }
            other => {
                // v1 执行器的键在 P4 删除：给出「已删除」，而不是把旧文档
                // 误报成拼错的 unknown key。
                if flow::removed(other) {
                    return Err(format!(
                        "line {}: {other} 已在 P4 删除；v4 只保留 flow_max_runs、flow_worker_slots、journal、输出保留与 flow_eval_* 键",
                        index + 1
                    ));
                }
                return Err(format!("line {}: unknown key {:?}", index + 1, other));
            }
        }
    }
    // One size, stated one way. Both keys in one document is ambiguous — the
    // percentage would silently lose to the number, or the other way round.
    if settings.mem_budget_bytes.is_some() && settings.mem_budget_percent.is_some() {
        return Err(
            "mem_budget_bytes and mem_budget_percent are mutually exclusive; keep one".to_string(),
        );
    }
    Ok(settings)
}

fn resolve(base: &Path, value: &str) -> PathBuf {
    let path = PathBuf::from(crate::platform::host::dirs::normalize_text(value));
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

/// A plugin-root list: comma-separated, relative entries resolved like every
/// other path, duplicates dropped, order kept. An empty entry is a typo that
/// would silently widen the list, so it is an error rather than a skip.
fn parse_plugin_roots(base: &Path, value: &str, index: usize) -> Result<Vec<PathBuf>, String> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for part in value.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!(
                "line {}: plugins_dir has an empty entry; expected a comma-separated list such as /mnt/sd/svcd/plugins,<data>/plugins",
                index + 1
            ));
        }
        let root = resolve(base, part);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    Ok(roots)
}

/// Replace one key in an existing conf, preserving comments and other keys.
/// Used by `svc lan passwd` to write `auth_passwd` without a restart.
pub fn update_value(path: &Path, key: &str, value: &str) -> Result<(), String> {
    let text =
        fs::read_to_string(path).map_err(|error| format!("read {}: {}", path.display(), error))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut output = String::with_capacity(text.len() + value.len() + 16);
    let mut replaced = false;
    for line in text.lines() {
        let trimmed = line.trim();
        let matches_key = !trimmed.starts_with('#')
            && trimmed
                .split_once('=')
                .map(|(left, _)| left.trim() == key)
                .unwrap_or(false);
        if matches_key {
            if !replaced {
                output.push_str(&format!("{} = {}\n", key, value));
                replaced = true;
            }
        } else {
            output.push_str(line);
            output.push('\n');
        }
    }
    if !replaced {
        if !output.is_empty() && !output.ends_with('\n') {
            output.push('\n');
        }
        output.push_str(&format!("{} = {}\n", key, value));
    }
    fs::write(path, output).map_err(|error| format!("write {}: {}", path.display(), error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
    }
    Ok(())
}
