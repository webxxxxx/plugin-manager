//! The orchestration executor's settings (#490): types, defaults and parsing.

use std::path::PathBuf;

use super::values::{parse_bool, parse_range};
use super::Settings;

/// Where finished run records live. `Db` is parsed so a config that asks for it
/// is rejected at startup instead of silently falling back; #490 leaves the
/// database backend to a later ticket.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlowStore {
    #[default]
    File,
    Db,
}

impl FlowStore {
    pub fn parse(value: &str) -> Option<FlowStore> {
        match value.trim().to_ascii_lowercase().as_str() {
            "file" => Some(FlowStore::File),
            "db" => Some(FlowStore::Db),
            _ => None,
        }
    }
}

/// The resolved executor bounds plus the per-flow defaults (#490 section 1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlowSettings {
    /// Global concurrent runs (hard cap).
    pub max_runs: usize,
    /// Global queued runs; a full queue answers Busy.
    pub queue: usize,
    /// Default per-flow concurrent runs; a flow's limits.max_runs overrides.
    pub runs_per_flow: u32,
    /// Default steps in flight per run; a flow's limits override.
    pub parallel_steps: u32,
    pub store: FlowStore,
    /// Finished run files kept on disk.
    pub runs_max: usize,
    /// Finished run files older than this are removed.
    pub runs_keep_days: u32,
    /// Global default for flows that do not set \`checkpoint\`.
    pub checkpoint: bool,
    /// Checkpointed runs kept on disk.
    pub checkpoint_max: usize,
    /// Checkpoint directories older than this are removed.
    pub checkpoint_keep_days: u32,
}

impl Settings {
    /// The orchestration executor's bounds (#490). Parsing already rejected
    /// out-of-range values, so this only fills the defaults.
    pub fn flow(&self) -> FlowSettings {
        FlowSettings {
            max_runs: self.flow_max_runs.unwrap_or(4),
            queue: self.flow_queue.unwrap_or(64),
            runs_per_flow: self.flow_runs_per_flow.unwrap_or(1),
            parallel_steps: self.flow_parallel_steps.unwrap_or(8),
            store: self.flow_runs_store.unwrap_or(FlowStore::File),
            runs_max: self.flow_runs_max.unwrap_or(1_000),
            runs_keep_days: self.flow_runs_keep_days.unwrap_or(7),
            checkpoint: self.flow_checkpoint.unwrap_or(false),
            checkpoint_max: self.flow_checkpoint_max.unwrap_or(64),
            checkpoint_keep_days: self
                .flow_checkpoint_keep_days
                .unwrap_or_else(|| self.flow_runs_keep_days.unwrap_or(7)),
        }
    }
}

/// Whether the parser should hand this key to the flow parser.
pub(super) fn is_key(key: &str) -> bool {
    matches!(
        key,
        "flow_max_runs"
            | "flow_queue"
            | "flow_runs_per_flow"
            | "flow_parallel_steps"
            | "flow_runs_store"
            | "flow_runs_max"
            | "flow_runs_keep_days"
            | "flow_checkpoint"
            | "flow_checkpoint_max"
            | "flow_checkpoint_keep_days"
            | "flow_file_roots"
            | "flow_script_allow"
            | "flow_url_allow"
    )
}

/// Parse one flow key; `None` means "not mine". Every value is range-checked,
/// including the store name, so a typo is a startup error.
pub(super) fn parse(
    settings: &mut Settings,
    key: &str,
    value: &str,
    index: usize,
) -> Option<Result<(), String>> {
    let result: Result<(), String> = match key {
        "flow_max_runs" => parse_range(value, key, index, 1, 64)
            .map(|value| settings.flow_max_runs = Some(value as usize)),
        "flow_queue" => parse_range(value, key, index, 1, 1024)
            .map(|value| settings.flow_queue = Some(value as usize)),
        "flow_runs_per_flow" => parse_range(value, key, index, 1, 16)
            .map(|value| settings.flow_runs_per_flow = Some(value as u32)),
        "flow_parallel_steps" => parse_range(value, key, index, 1, 64)
            .map(|value| settings.flow_parallel_steps = Some(value as u32)),
        "flow_runs_store" => match FlowStore::parse(value) {
            Some(store) => {
                settings.flow_runs_store = Some(store);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_runs_store {:?} (file|db)",
                index + 1,
                value
            )),
        },
        "flow_runs_max" => parse_range(value, key, index, 1, 10_000)
            .map(|value| settings.flow_runs_max = Some(value as usize)),
        "flow_runs_keep_days" => parse_range(value, key, index, 1, 365)
            .map(|value| settings.flow_runs_keep_days = Some(value as u32)),
        "flow_checkpoint" => match parse_bool(value) {
            Some(value) => {
                settings.flow_checkpoint = Some(value);
                Ok(())
            }
            None => Err(format!(
                "line {}: invalid flow_checkpoint {:?} (on|off)",
                index + 1,
                value
            )),
        },
        "flow_checkpoint_max" => parse_range(value, key, index, 1, 10_000)
            .map(|value| settings.flow_checkpoint_max = Some(value as usize)),
        "flow_checkpoint_keep_days" => parse_range(value, key, index, 1, 365)
            .map(|value| settings.flow_checkpoint_keep_days = Some(value as u32)),
        "flow_file_roots" => {
            parse_paths(key, value, index).map(|roots| settings.flow_file_roots = Some(roots))
        }
        "flow_script_allow" => {
            parse_paths(key, value, index).map(|allow| settings.flow_script_allow = Some(allow))
        }
        "flow_url_allow" => {
            parse_hosts(key, value, index).map(|allow| settings.flow_url_allow = Some(allow))
        }
        _ => return None,
    };
    Some(result)
}

/// Comma/semicolon-separated absolute roots. An empty value means "no roots":
/// the file capability stays disabled rather than defaulting to a broad path.
fn parse_paths(key: &str, value: &str, index: usize) -> Result<Vec<PathBuf>, String> {
    let mut roots = Vec::new();
    for part in value.split([',', ';']) {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let root = PathBuf::from(part);
        if !root.is_absolute() {
            return Err(format!(
                "line {}: {key} entries must be absolute: {part}",
                index + 1
            ));
        }
        roots.push(root);
    }
    Ok(roots)
}

/// Hosts (optionally host:port) the builtin url capability may reach.
fn parse_hosts(key: &str, value: &str, index: usize) -> Result<Vec<String>, String> {
    let mut hosts = Vec::new();
    for part in value.split([',', ';']) {
        let part = part.trim().to_ascii_lowercase();
        if part.is_empty() {
            continue;
        }
        if part.contains('/')
            || part.contains('@')
            || part.contains(' ')
            || part.contains("://")
            || part.starts_with(':')
            || part.ends_with(':')
        {
            return Err(format!(
                "line {}: {key} entries must be host[:port], got {part}",
                index + 1
            ));
        }
        if let Some((host, port)) = part.rsplit_once(':') {
            if host.is_empty() || port.parse::<u16>().is_err() {
                return Err(format!(
                    "line {}: {key} port must be 1..65535, got {part}",
                    index + 1
                ));
            }
        }
        hosts.push(part);
    }
    Ok(hosts)
}
