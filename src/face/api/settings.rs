//! Settings screen endpoints (#263): read the whole documented surface with
//! its provenance, and write the subset the console may edit.
//!
//! `GET` reports, per key, what the file says, whether an environment override
//! wins, what the daemon actually runs with, and the metadata the console shows
//! in the tooltip. `PUT` validates against a throw-away `Settings`, writes the
//! document in one read-modify-write (comments and untouched keys survive), and
//! asks the daemon to restart.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use super::*;

// `settings` is this module; the parser lives in the platform layer.
use crate::platform::config_edit as conf;
use crate::platform::settings;

impl ApiFace {
    pub(super) fn settings(&self, _call: &ApiCall<'_>) -> Response {
        self.settings_rpc()
    }

    pub(super) fn settings_put(&self, call: &ApiCall<'_>) -> Response {
        self.apply_settings_rpc(call.budget(), call.body())
    }

    fn settings_rpc(&self) -> Response {
        let path = self.config.settings_path.as_deref();
        let text = path
            .and_then(|path| fs::read_to_string(path).ok())
            .unwrap_or_default();
        let file = conf::file_values(&text);
        let bind = self
            .lan
            .lock()
            .ok()
            .map(|state| state.status().bind.to_string());
        let keys: Vec<Value> =
            crate::platform::config_doc::visible_keys(crate::platform::features::is_enabled)
                .map(|entry| {
                    let env = self.config.env.get(entry.key).cloned();
                    let source = if env.is_some() {
                        "env"
                    } else if file.contains_key(entry.key) {
                        "file"
                    } else {
                        "derived"
                    };
                    let value = env.or_else(|| file.get(entry.key).cloned());
                    let mut row = json!({
                        "key": entry.key,
                        "label": entry.label,
                        "group": entry.group.title(),
                        "kind": entry.kind.code(),
                        "default": entry.default,
                        "doc": entry.doc,
                        "recommend": entry.recommend,
                        "editable": entry.editable_in_console,
                        "needsRestart": entry.needs_restart,
                        "source": source,
                        "value": value,
                        "effective": effective(&self.config, entry.key, bind.as_deref()),
                    });
                    if entry.key == "plugins_dir" {
                        // The row editor needs facts about every root, not just the
                        // list: which one is the default and which ones already hold
                        // plugins (#298).
                        row["roots"] = json!(plugin_root_rows(&self.config.paths));
                    }
                    if entry.kind == crate::platform::config_doc::Kind::Enum {
                        row["options"] =
                            json!(crate::platform::config_doc::enum_options(entry.key));
                    }
                    row
                })
                .collect();
        Response::json(
            200,
            &json!({
                "path": path.map(|path| path.to_string_lossy()),
                "keys": keys,
            }),
        )
    }

    /// `{"values": {"<key>": "<value>" | null}}`; `null` (or `""`) removes the
    /// key from the document, which is how a field returns to its default.
    fn apply_settings_rpc(&self, budget: &CallBudget, body: &[u8]) -> Response {
        let Some(path) = self.config.settings_path.clone() else {
            return error_response(500, "internal", "svcd.conf path is unavailable");
        };
        let Ok(value) = serde_json::from_slice::<Value>(body) else {
            return error_response(400, "bad_request", "body must be a JSON object");
        };
        let Some(values) = value.get("values").and_then(Value::as_object) else {
            return error_response(
                400,
                "bad_request",
                "body must look like {\"values\": {\"key\": \"value\"}}",
            );
        };
        let base = path.parent().unwrap_or(Path::new("."));
        let mut set = BTreeMap::new();
        let mut unset = Vec::new();
        let mut saved = BTreeSet::new();
        for (key, value) in values {
            let Some(entry) =
                crate::platform::config_doc::conf_keys().find(|entry| entry.key == key)
            else {
                return error_response(400, "bad_request", &format!("unknown key: {}", key));
            };
            if !entry.editable_in_console {
                return error_response(
                    400,
                    "bad_request",
                    &format!("{} is read-only in the console", key),
                );
            }
            let text = match value {
                Value::Null => None,
                Value::String(text) if text.is_empty() => None,
                Value::String(text) => Some(text.clone()),
                _ => {
                    return error_response(
                        400,
                        "bad_request",
                        &format!("{} must be a string or null", key),
                    )
                }
            };
            match text {
                None => {
                    if key == "plugins_dir" {
                        // Clearing the key falls back to the single default
                        // root, which drops every configured root: same rule.
                        let next = [self.config.paths.default_plugin_root().to_path_buf()];
                        if let Some(problem) = removed_with_plugins(&self.config.paths, &next) {
                            return error_response(409, "conflict", &problem);
                        }
                    }
                    unset.push(key.clone())
                }
                Some(text) if key == "auth_passwd" => {
                    // The console sends the plaintext over the loopback API; the
                    // document only ever holds the pbkdf2 hash.
                    match crate::platform::auth::hash_password(&text) {
                        Ok(hash) => {
                            set.insert(key.clone(), hash);
                        }
                        Err(error) => {
                            return error_response(
                                400,
                                "bad_request",
                                &format!("password: {}", error),
                            )
                        }
                    }
                }
                Some(text) => {
                    // A value is one document line; a newline would smuggle a
                    // second assignment (including a read-only key) past the
                    // per-key validation below.
                    if text.contains(['\n', '\r', '\0']) {
                        return error_response(
                            400,
                            "bad_request",
                            &format!("{} must be a single line", key),
                        );
                    }
                    // A byte field takes the human form (`32 MiB`) and stores
                    // the canonical digits, so the document has one shape
                    // whichever way the value arrived (#290).
                    let text = if entry.kind == crate::platform::config_doc::Kind::Bytes {
                        match settings::parse_byte_size(&text) {
                            Some(bytes) => bytes.to_string(),
                            None => {
                                return error_response(
                                    400,
                                    "bad_request",
                                    &format!(
                                        "{} must be a byte size such as 33554432 or 32 MiB",
                                        key
                                    ),
                                )
                            }
                        }
                    } else {
                        text
                    };
                    let parsed = match settings::parse(&format!("{} = {}", key, text), base) {
                        Ok(parsed) => parsed,
                        Err(error) => return error_response(400, "bad_request", &error),
                    };
                    if key == "plugins_dir" {
                        if let Some(problem) =
                            removed_with_plugins(&self.config.paths, &parsed.plugins_dir)
                        {
                            return error_response(409, "conflict", &problem);
                        }
                    }
                    set.insert(key.clone(), text);
                }
            }
            saved.insert(key.clone());
        }
        if saved.is_empty() {
            return Response::json(200, &json!({"saved": [], "restarting": false}));
        }
        // Validate the merged document, not just the submitted lines: the
        // mutually exclusive budget keys may already be half-set on disk.
        let mut merged = conf::file_values(&fs::read_to_string(&path).unwrap_or_default());
        for key in &unset {
            merged.remove(key);
        }
        for (key, value) in &set {
            merged.insert(key.clone(), value.clone());
        }
        if merged.contains_key("mem_budget_bytes") && merged.contains_key("mem_budget_percent") {
            return error_response(
                400,
                "bad_request",
                "mem_budget_bytes and mem_budget_percent are mutually exclusive; clear one first",
            );
        }
        // Build the next document before writing it: only the named keys may
        // change, and the result must still parse as the same document.
        let current = fs::read_to_string(&path).unwrap_or_default();
        let next = conf::rewrite_text(&current, &set, &unset);
        if let Err(error) = settings::parse(&next, base) {
            return error_response(400, "bad_request", &error);
        }
        let before = conf::file_values(&current);
        let after = conf::file_values(&next);
        let only_named = before.iter().all(|(key, value)| {
            if unset.iter().any(|candidate| candidate == key) {
                !after.contains_key(key)
            } else if set.contains_key(key) {
                true
            } else {
                after.get(key) == Some(value)
            }
        }) && after
            .keys()
            .all(|key| before.contains_key(key) || set.contains_key(key));
        if !only_named {
            return error_response(
                400,
                "bad_request",
                "the edit would change a key the request did not name",
            );
        }
        if let Err(error) = fs::write(&path, &next) {
            return error_response(
                500,
                "internal",
                &format!("write {}: {}", path.display(), error),
            );
        }
        let saved: Vec<&String> = saved.iter().collect();
        // Every file-backed change needs a restart (nothing is hot except
        // `svc lan passwd`, which does not go through this route).
        match self.rpc(budget, "svcd.restart", json!({})) {
            Ok(restart) => {
                let mut response = json!({
                    "saved": saved,
                    "restarting": restart.get("restarting").and_then(Value::as_bool).unwrap_or(false),
                });
                if let Some(hint) = restart.get("hint") {
                    response["hint"] = hint.clone();
                }
                Response::json(200, &response)
            }
            Err(_) => Response::json(
                200,
                &json!({
                    "saved": saved,
                    "restarting": false,
                    "hint": "saved; restart the daemon for this to take effect",
                }),
            ),
        }
    }
}

/// What a probe row reports. These keys are read-only facts on the settings
/// screen: the document may state one (a container with a wrong `/proc`, or a
/// reproduction of another machine), otherwise the value is what this process
/// measured at startup. `null` means the probe could not read it at all, which
/// the screen shows as `-`.
pub(super) fn probe_reported(stated: Option<u64>, observed: Option<u64>) -> Value {
    match stated.or(observed) {
        Some(value) => json!(value),
        None => Value::Null,
    }
}

/// What the running daemon actually uses for one key. `null` means "this key is
/// not a derived runtime value" (paths, the password hash).
pub(super) fn effective(
    config: &crate::platform::config::Config,
    key: &str,
    bind: Option<&str>,
) -> Value {
    let limits = &config.limits;
    let settings = &config.settings;
    let paths = &config.paths;
    match key {
        "mem_budget_bytes" => json!(config.resources.budget_bytes()),
        "workload" => json!(config.resources.workload.as_str()),
        "mem_budget_percent" => json!(settings.mem_budget_percent),
        "cpu_budget_percent" => json!(limits.cpu_budget_percent),
        "request_stack_bytes" => json!(limits.request_stack_bytes),
        "io_stack_bytes" => json!(limits.io_stack_bytes),
        "blocking_threads" => json!(limits.blocking_threads),
        "host_blocking_threads" => json!(settings.host_blocking_threads(config.resources.workload)),
        "watchdog" => json!(settings.watchdog_enabled(config.resources.workload)),
        "blocking_queue" => json!(limits.blocking_queue),
        "max_body_bytes" => json!(limits.max_body),
        "max_json_body_bytes" => json!(limits.max_json_body),
        "max_complete_body_bytes" => json!(limits.max_complete_body),
        "max_header_bytes" => json!(limits.max_header),
        "max_streams" => json!(limits.max_streams),
        "stream_buffer_bytes" => json!(limits.stream_buffer),
        "max_connections" => json!(limits.max_connections),
        "max_connections_per_ip" => json!(limits.max_connections_per_ip),
        "max_subscriptions" => json!(limits.max_subscriptions),
        "max_subscribers_per_plugin" => json!(limits.max_subscribers_per_plugin),
        "pending_queue" => json!(limits.pending_queue),
        "progress_queue" => json!(limits.progress_queue),
        "max_package_bytes" => json!(limits.max_package_bytes),
        "http_idle_timeout_secs" => json!(limits.idle_timeout.as_secs()),
        "transfer_timeout_secs" => json!(limits.transfer_timeout.as_secs()),
        "control_timeout_secs" => json!(limits.control_timeout.as_secs()),
        "default_timeout" => json!(limits.default_timeout.as_millis() as u64),
        "max_timeout" => json!(limits.max_timeout.as_millis() as u64),
        "ws_max_message_bytes" => json!(limits.ws_max_message_bytes),
        "ws_inflight_bytes" => json!(limits.ws_inflight_bytes),
        "ws_inflight_requests" => json!(limits.ws_inflight_requests),
        "ws_buffer_shrink_bytes" => json!(limits.ws_buffer_shrink_bytes),
        "ws_raw_enabled" => json!(limits.ws_raw_enabled),
        "ws_raw_max_bytes" => json!(limits.ws_raw_max_bytes),
        "ws_raw_queue" => json!(limits.ws_raw_queue),
        "log_max_bytes" => json!(limits.log_max_bytes),
        "log_rotations" => json!(limits.log_rotations),
        "log_to_file" => json!(limits.log_to_file),
        "log" => json!(limits.log_enabled),
        // `as_str` is the padded log column ("INFO "); the screen shows the name.
        // `as_str` is the padded, upper-case log column ("INFO "); the screen
        // shows the name the document uses.
        "log_level" => json!(limits.log_level.as_str().trim().to_ascii_lowercase()),
        "rescan_interval_ms" => json!(settings.rescan_interval_ms()),
        "flow_max_runs" => json!(settings.flow().max_runs),
        "flow_queue" => json!(settings.flow().queue),
        "flow_runs_per_flow" => json!(settings.flow().runs_per_flow),
        "flow_parallel_steps" => json!(settings.flow().parallel_steps),
        "flow_runs_store" => json!(match settings.flow().store {
            crate::platform::settings::FlowStore::File => "file",
            crate::platform::settings::FlowStore::Db => "db",
        }),
        "flow_runs_max" => json!(settings.flow().runs_max),
        "flow_runs_keep_days" => json!(settings.flow().runs_keep_days),
        "flow_checkpoint" => json!(settings.flow().checkpoint),
        "flow_checkpoint_max" => json!(settings.flow().checkpoint_max),
        "flow_checkpoint_keep_days" => json!(settings.flow().checkpoint_keep_days),
        "flow_journal_fsync" => json!(match settings.flow().journal.fsync {
            crate::platform::settings::JournalFsync::Event => "event",
            crate::platform::settings::JournalFsync::Tick => "tick",
        }),
        "flow_journal_max_events" => json!(settings.flow().journal.max_events),
        "flow_journal_max_bytes" => json!(settings.flow().journal.max_bytes),
        "flow_journal_on_exceed" => json!(match settings.flow().journal.on_exceed {
            crate::platform::settings::JournalOnExceed::Compact => "compact",
            crate::platform::settings::JournalOnExceed::Pause => "pause",
            crate::platform::settings::JournalOnExceed::Fail => "fail",
        }),
        "flow_loop_items" => json!(match settings.flow().loop_items {
            crate::platform::settings::LoopItems::All => "all",
            crate::platform::settings::LoopItems::Failed => "failed",
            crate::platform::settings::LoopItems::None => "none",
        }),
        "flow_step_output" => json!(match settings.flow().step_output {
            crate::platform::settings::StepOutput::Keep => "keep",
            crate::platform::settings::StepOutput::Drop => "drop",
        }),
        "flow_prune" => json!(settings.flow().prune),
        "flow_max_steps_per_run" => json!(settings.flow().max_steps_per_run),
        "flow_max_bytes_per_run" => json!(settings.flow().max_bytes_per_run),
        "flow_max_run_secs" => json!(settings.flow().max_run_secs),
        "flow_retry_attempts" => json!(settings.flow().retry_attempts),
        "flow_retry_backoff_max_ms" => json!(settings.flow().retry_backoff_max_ms),
        "flow_pause_timeout_secs" => json!(settings.flow().pause_timeout_secs),
        "flow_cache_max" => json!(settings.flow().cache_max),
        "flow_target_concurrency" => json!(settings
            .flow()
            .target_concurrency
            .iter()
            .map(|(service, count)| format!("{service}:{count}"))
            .collect::<Vec<_>>()
            .join(",")),
        "temp_retention_secs" => json!(settings.temp_retention().as_secs()),
        "temp_cleanup_interval_secs" => json!(settings.temp_cleanup_interval().as_secs()),
        "bind" => json!(bind),
        "mcp_streaming" => json!(settings.mcp_streaming.unwrap_or(false)),
        "allow_insecure_install" => json!(settings.allow_insecure_install),
        "vendor_login" => json!(settings.vendor_login),
        "manual_install_root" => json!(settings.manual_install_root.unwrap_or(true)),
        "auth_passwd" => json!(settings.auth_passwd.is_some()),
        "config_dir" => json!(paths.config_dir.to_string_lossy()),
        "data_dir" => json!(paths.data_dir.to_string_lossy()),
        "logs_dir" => json!(paths.logs_dir.to_string_lossy()),
        "plugins_dir" => json!(config
            .paths
            .plugin_roots
            .iter()
            .map(|root| root.to_string_lossy())
            .collect::<Vec<_>>()
            .join(", ")),
        "static_root" => json!(settings
            .static_root
            .as_ref()
            .map(|path| path.to_string_lossy())),
        "install_dir" => json!(settings
            .install_dir
            .as_ref()
            .map(|path| path.to_string_lossy())),
        "probe_available_memory" => probe_reported(
            settings.probe_available_memory,
            config.resources.profile.available_memory,
        ),
        "probe_cgroup_remaining" => probe_reported(
            settings.probe_cgroup_remaining,
            config.resources.profile.cgroup_remaining,
        ),
        "probe_cpus" => probe_reported(
            settings.probe_cpus.map(|cpus| cpus as u64),
            config.resources.profile.cpus.map(|cpus| cpus as u64),
        ),
        "probe_install_free_disk" => probe_reported(
            settings.probe_install_free_disk,
            config.resources.profile.install_free_disk,
        ),
        "probe_temp_free_disk" => probe_reported(
            settings.probe_temp_free_disk,
            config.resources.profile.temp_free_disk,
        ),
        _ => Value::Null,
    }
}

/// The plugin-root editor's rows, in priority order.
///
/// The first row is the default install root — `plugin_roots[0]`, which is
/// exactly `<data_dir>/plugins` when the document leaves `plugins_dir` unset —
/// and the console locks it: dropping or moving it would change where the host
/// installs by default.
///
/// `plugins` counts what lives on the root now plus what the location index
/// remembers, so a root whose volume is not mounted still shows up as occupied
/// and stays undeletable (#298).
pub(super) fn plugin_root_rows(paths: &crate::platform::paths::Paths) -> Vec<Value> {
    let default_root = paths.default_plugin_root();
    paths
        .plugin_roots
        .iter()
        .map(|root| {
            let ids = crate::platform::locations::ids_in(paths, root);
            json!({
                "path": root.to_string_lossy(),
                "default": root == default_root,
                "plugins": ids.len(),
                "pluginIds": ids,
            })
        })
        .collect()
}

/// Why a new `plugins_dir` list is refused: every root the running daemon
/// serves that the list drops, and that still holds plugins, is where those
/// plugins live.
///
/// Removing it would leave them undiscovered without moving anything, so the
/// console cannot do it by accident; moving or uninstalling them comes first.
pub(super) fn removed_with_plugins(
    paths: &crate::platform::paths::Paths,
    next: &[PathBuf],
) -> Option<String> {
    for root in &paths.plugin_roots {
        if next.contains(root) {
            continue;
        }
        let ids = crate::platform::locations::ids_in(paths, root);
        if ids.is_empty() {
            continue;
        }
        return Some(format!(
            "{} still holds {} plugin(s): {}; move or uninstall them before dropping the root",
            root.display(),
            ids.len(),
            ids.join(", ")
        ));
    }
    None
}
