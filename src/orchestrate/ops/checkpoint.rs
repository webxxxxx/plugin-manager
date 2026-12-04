//! Checkpoint store for flow runs (#518).
//!
//! One run's durable state lives under <data>/flow-checkpoints/<flow>/<run>/:
//! a `meta.json` with the flow binding, the run input and the resume marker,
//! plus one `<step>.json` per persisted step (resolved input, mapped output,
//! state and error). Files are owner-only and written with the same
//! temp-then-rename pattern the run store uses.
//!
//! The store is best-effort at the caller's boundary, like the run store: a
//! failed checkpoint write is logged and never fails a run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::orchestrate::model::run::{LoopRecord, RunError, StepState};
use crate::platform::clock::iso8601;

use super::store::StoreLimits;

const DAY_MS: u64 = 86_400_000;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// One run's resume marker.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointMeta {
    pub schema: u32,
    pub run: String,
    pub flow: String,
    /// The flow section as it was when the run started; resume compares it with
    /// the current binding and refuses a definition that changed.
    pub binding: Value,
    /// The run input, for audit and for re-running inherited steps.
    pub input: Value,
    /// `each` when checkpoint was on (every step), `failure` when off (only
    /// the failed step and the completed outputs).
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resumed_step: Option<String>,
    #[serde(default)]
    pub resumed_force: bool,
    pub queued_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

/// One persisted step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StepCheckpoint {
    pub id: String,
    pub state: StepState,
    /// The mapped argument tree, before `$blob` resolution; a `$blob` ref is
    /// durable, an absolute path is not.
    pub input: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RunError>,
    #[serde(default, rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_: Option<LoopRecord>,
}

/// One run's checkpoint as read back.
#[derive(Clone, Debug, PartialEq)]
pub struct Checkpoint {
    pub meta: CheckpointMeta,
    pub steps: BTreeMap<String, StepCheckpoint>,
}

pub struct CheckpointStore {
    root: PathBuf,
    limits: StoreLimits,
}

impl CheckpointStore {
    pub fn new(data_dir: &Path, limits: StoreLimits) -> CheckpointStore {
        CheckpointStore {
            root: data_dir.join("flow-checkpoints"),
            limits,
        }
    }

    #[cfg(test)]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn run_dir(&self, flow: &str, run: &str) -> io::Result<PathBuf> {
        valid_id(flow, "flow")?;
        valid_id(run, "run")?;
        Ok(self.root.join(flow).join(run))
    }

    fn meta_path(&self, flow: &str, run: &str) -> io::Result<PathBuf> {
        Ok(self.run_dir(flow, run)?.join("meta.json"))
    }

    fn step_path(&self, flow: &str, run: &str, step: &str) -> io::Result<PathBuf> {
        valid_id(step, "step")?;
        Ok(self.run_dir(flow, run)?.join(format!("{step}.json")))
    }

    pub fn save_meta(&self, meta: &CheckpointMeta) -> io::Result<()> {
        write_atomic(&self.meta_path(&meta.flow, &meta.run)?, meta)?;
        self.tighten_directories(&meta.flow, &meta.run);
        Ok(())
    }

    /// Unix: the store root, the flow dir and the run dir are owner-only too;
    /// create_dir_all only applies the umask to the two upper levels.
    fn tighten_directories(&self, flow: &str, run: &str) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for dir in [
                self.root.clone(),
                self.root.join(flow),
                self.root.join(flow).join(run),
            ] {
                let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
            }
        }
        #[cfg(not(unix))]
        let _ = (flow, run);
    }

    pub fn save_step(&self, flow: &str, run: &str, step: &StepCheckpoint) -> io::Result<()> {
        write_atomic(&self.step_path(flow, run, &step.id)?, step)?;
        self.tighten_directories(flow, run);
        Ok(())
    }

    /// Mark a run finished so the retention pass can age it out; best-effort.
    pub fn mark_finished(&self, flow: &str, run: &str, finished_at: &str) -> io::Result<()> {
        let path = self.meta_path(flow, run)?;
        let mut meta: CheckpointMeta = read_json(&path)?;
        meta.finished_at = Some(finished_at.to_string());
        write_atomic(&path, &meta)
    }

    pub fn load(&self, flow: &str, run: &str) -> io::Result<Checkpoint> {
        let dir = self.run_dir(flow, run)?;
        let meta: CheckpointMeta = read_json(&self.meta_path(flow, run)?)?;
        let mut steps = BTreeMap::new();
        for entry in fs::read_dir(&dir)? {
            let path = entry?.path();
            if path.file_name().and_then(|name| name.to_str()) == Some("meta.json") {
                continue;
            }
            if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
                continue;
            }
            let step: StepCheckpoint = read_json(&path)?;
            steps.insert(step.id.clone(), step);
        }
        Ok(Checkpoint { meta, steps })
    }

    pub fn remove_run(&self, flow: &str, run: &str) -> io::Result<()> {
        remove_dir(&self.run_dir(flow, run)?)
    }

    pub fn remove_flow(&self, flow: &str) -> io::Result<()> {
        valid_id(flow, "flow")?;
        remove_dir(&self.root.join(flow))
    }

    /// Every checkpoint meta, newest first.
    pub fn scan(&self) -> Vec<CheckpointMeta> {
        let mut metas = Vec::new();
        let Ok(flows) = fs::read_dir(&self.root) else {
            return metas;
        };
        for flow in flows.flatten() {
            let Ok(runs) = fs::read_dir(flow.path()) else {
                continue;
            };
            for run in runs.flatten() {
                let path = run.path().join("meta.json");
                if let Ok(meta) = read_json::<CheckpointMeta>(&path) {
                    metas.push(meta);
                }
            }
        }
        metas.sort_by(|left, right| right.queued_at.cmp(&left.queued_at));
        metas
    }

    /// Keep the newest `runs_max` finished checkpoints and drop finished ones
    /// older than `keep_days`. A run without `finished_at` (crash before the
    /// terminal write) is never aged by mtime; startup mark_interrupted gives it a terminal stamp.
    pub fn gc(&self, now_ms: u64) -> usize {
        let cutoff = iso8601(now_ms.saturating_sub(u64::from(self.limits.keep_days) * DAY_MS));
        let mut finished: Vec<(String, String, String)> = Vec::new();
        let mut removed = 0;
        for meta in self.scan() {
            match &meta.finished_at {
                Some(stamp) if *stamp < cutoff => {
                    removed += usize::from(self.remove_run(&meta.flow, &meta.run).is_ok());
                }
                Some(stamp) => finished.push((stamp.clone(), meta.flow, meta.run)),
                // No terminal write yet: an active run, or a crash the startup
                // mark_interrupted pass has not aged yet. Never age it by mtime:
                // a long looped step only bumps file mtimes.
                None => {}
            }
        }
        finished.sort_by(|left, right| left.0.cmp(&right.0));
        while finished.len() > self.limits.runs_max {
            let (_, flow, run) = finished.remove(0);
            removed += usize::from(self.remove_run(&flow, &run).is_ok());
        }
        removed
    }

    /// Startup repair: a checkpoint without finished_at belongs to a run the
    /// daemon did not settle (crash). Give it a terminal stamp so retention can
    /// age it; the run record's own mark_interrupted runs in the same pass.
    pub fn mark_interrupted(&self, finished_at: &str) -> usize {
        let mut repaired = 0;
        for meta in self.scan() {
            if meta.finished_at.is_some() {
                continue;
            }
            let Ok(path) = self.meta_path(&meta.flow, &meta.run) else {
                continue;
            };
            let Ok(mut meta) = read_json::<CheckpointMeta>(&path) else {
                continue;
            };
            meta.finished_at = Some(finished_at.to_string());
            if write_atomic(&path, &meta).is_ok() {
                repaired += 1;
            }
        }
        repaired
    }

    /// Drop checkpoints whose run file no longer exists in the run store.
    pub fn retain_runs(&self, kept: &BTreeSet<String>) -> usize {
        let mut removed = 0;
        for meta in self.scan() {
            if !kept.contains(&meta.run) {
                removed += usize::from(self.remove_run(&meta.flow, &meta.run).is_ok());
            }
        }
        removed
    }

    /// Manual cleanup: one flow or all, finished older than `older_than_days`
    /// (or everything finished when it is `None`). Active runs are kept.
    pub fn clean(&self, flow: Option<&str>, older_than_days: Option<u32>, now_ms: u64) -> usize {
        let cutoff =
            older_than_days.map(|days| iso8601(now_ms.saturating_sub(u64::from(days) * DAY_MS)));
        let mut removed = 0;
        for meta in self.scan() {
            if flow.is_some_and(|flow| flow != meta.flow) {
                continue;
            }
            let remove = match (&cutoff, &meta.finished_at) {
                (Some(cutoff), Some(stamp)) => stamp < cutoff,
                (Some(_), None) => false,
                (None, Some(_)) => true,
                (None, None) => false,
            };
            if remove {
                removed +=
                    usize::from(remove_dir(&self.root.join(&meta.flow).join(&meta.run)).is_ok());
            }
        }
        removed
    }
}

fn valid_id(id: &str, what: &str) -> io::Result<()> {
    if id.is_empty()
        || id.contains('/')
        || id.contains('\\')
        || id == "."
        || id == ".."
        || id.contains("..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {what} id \"{id}\""),
        ));
    }
    Ok(())
}

fn remove_dir(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let bytes = fs::read(path)?;
    serde_json::from_slice(&bytes).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: {error}", path.display()),
        )
    })
}

fn write_atomic<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent directory"))?;
    fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))?;
    }
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("checkpoint");
    let bytes = serde_json::to_vec_pretty(value)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let mut tmp = PathBuf::new();
    for _ in 0..8 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".{name}.{}-{seq}.tmp", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut file) => {
                let written = (|| -> io::Result<()> {
                    file.write_all(&bytes)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        file.set_permissions(fs::Permissions::from_mode(0o600))?;
                    }
                    file.sync_all()
                })();
                if let Err(error) = written {
                    drop(file);
                    let _ = fs::remove_file(&candidate);
                    return Err(error);
                }
                tmp = candidate;
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    if tmp.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "cannot create a unique checkpoint temp file",
        ));
    }
    #[cfg(windows)]
    if path.exists() {
        fs::remove_file(path)?;
    }
    match fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&tmp);
            Err(error)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;
    use serde_json::json;

    fn store(dir: &TempDir) -> CheckpointStore {
        CheckpointStore::new(
            &dir.0,
            StoreLimits {
                runs_max: 2,
                keep_days: 7,
            },
        )
    }

    fn meta(run: &str, queued_at: &str, finished_at: Option<&str>) -> CheckpointMeta {
        CheckpointMeta {
            schema: 1,
            run: run.into(),
            flow: "digest".into(),
            binding: json!({"steps": []}),
            input: json!({"x": 1}),
            mode: "each".into(),
            resumed_from: None,
            resumed_step: None,
            resumed_force: false,
            queued_at: queued_at.into(),
            finished_at: finished_at.map(str::to_string),
        }
    }

    fn step(id: &str) -> StepCheckpoint {
        StepCheckpoint {
            id: id.into(),
            state: StepState::Succeeded,
            input: json!({"a": 1}),
            output: Some(json!({"ok": true})),
            error: None,
            loop_: None,
        }
    }

    #[test]
    fn a_checkpoint_round_trips() {
        let dir = TempDir::new();
        let store = store(&dir);
        let meta = meta("r-1", "2026-12-04T00:00:00.000Z", None);
        store.save_meta(&meta).expect("meta");
        store
            .save_step("digest", "r-1", &step("fetch"))
            .expect("step");

        let loaded = store.load("digest", "r-1").expect("load");
        assert_eq!(loaded.meta, meta);
        assert_eq!(loaded.steps.get("fetch"), Some(&step("fetch")));

        store
            .mark_finished("digest", "r-1", "2026-12-04T00:01:00.000Z")
            .expect("finish");
        let loaded = store.load("digest", "r-1").expect("reload");
        assert_eq!(
            loaded.meta.finished_at.as_deref(),
            Some("2026-12-04T00:01:00.000Z")
        );
    }

    #[test]
    fn invalid_ids_are_rejected() {
        let dir = TempDir::new();
        let store = store(&dir);
        for (flow, run) in [("", "r"), ("a/b", "r"), ("a", "../r"), ("a", "..")] {
            assert!(store.load(flow, run).is_err(), "{flow}/{run}");
        }
        assert!(store.save_step("digest", "r-1", &step("../x")).is_err());
    }

    #[test]
    fn removing_a_flow_removes_its_runs() {
        let dir = TempDir::new();
        let store = store(&dir);
        store
            .save_meta(&meta("r-1", "2026-12-04T00:00:00.000Z", None))
            .expect("meta");
        store
            .save_step("digest", "r-1", &step("fetch"))
            .expect("step");
        store.remove_flow("digest").expect("remove flow");
        assert!(store.load("digest", "r-1").is_err());
        assert!(store.scan().is_empty());
        store.remove_flow("digest").expect("remove twice");
    }

    #[test]
    fn gc_keeps_the_newest_and_prunes_old() {
        let dir = TempDir::new();
        let store = store(&dir);
        for (run, queued) in [
            ("r-1", "2026-12-01T00:00:00.000Z"),
            ("r-2", "2026-12-02T00:00:00.000Z"),
            ("r-3", "2026-12-03T00:00:00.000Z"),
        ] {
            store
                .save_meta(&meta(run, queued, Some(queued)))
                .expect("meta");
        }
        // 2026-12-04: r-1 is 3 days old (within 7), so only the count prunes it.
        let now = 1_788_000_000_000u64; // 2026-08-28-ish; only used as a number here
        let removed = store.gc(now);
        assert_eq!(removed, 1);
        let runs: Vec<String> = store.scan().into_iter().map(|meta| meta.run).collect();
        assert_eq!(runs, vec!["r-3", "r-2"]);
    }

    #[test]
    fn gc_keeps_a_checkpoint_without_a_finished_stamp() {
        let dir = TempDir::new();
        let store = store(&dir);
        store
            .save_meta(&meta("r-1", "2026-01-01T00:00:00.000Z", None))
            .expect("meta");
        // Far past keep_days: an unfinished run must not be aged by mtime.
        assert_eq!(store.gc(1_900_000_000_000), 0);
        assert!(store.load("digest", "r-1").is_ok());
        assert_eq!(store.mark_interrupted("2026-12-04T00:00:00.000Z"), 1);
        let meta = store.load("digest", "r-1").expect("meta").meta;
        assert!(meta.finished_at.is_some());
    }

    #[test]
    fn retain_runs_drops_checkpoints_without_a_run_record() {
        let dir = TempDir::new();
        let store = store(&dir);
        store
            .save_meta(&meta(
                "r-1",
                "2026-12-04T00:00:00.000Z",
                Some("2026-12-04T00:00:00.000Z"),
            ))
            .expect("r-1");
        store
            .save_meta(&meta(
                "r-2",
                "2026-12-04T00:00:00.000Z",
                Some("2026-12-04T00:00:00.000Z"),
            ))
            .expect("r-2");
        let kept: BTreeSet<String> = ["r-2".to_string()].into_iter().collect();
        assert_eq!(store.retain_runs(&kept), 1);
        assert!(store.load("digest", "r-1").is_err());
        assert!(store.load("digest", "r-2").is_ok());
    }

    #[test]
    fn clean_filters_by_flow_and_age() {
        let dir = TempDir::new();
        let store = store(&dir);
        let mut other = meta(
            "r-2",
            "2026-12-01T00:00:00.000Z",
            Some("2026-12-01T00:00:00.000Z"),
        );
        other.flow = "other".into();
        store
            .save_meta(&meta(
                "r-1",
                "2026-12-03T00:00:00.000Z",
                Some("2026-12-03T00:00:00.000Z"),
            ))
            .expect("meta");
        store.save_meta(&other).expect("other");
        // A far-future now makes both older than one day.
        let now = 1_800_000_000_000u64;
        assert_eq!(store.clean(Some("digest"), Some(1), now), 1);
        let left: Vec<String> = store.scan().into_iter().map(|meta| meta.run).collect();
        assert_eq!(left, vec!["r-2"]);
        assert_eq!(store.clean(None, None, now), 1);
        assert!(store.scan().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn checkpoint_directories_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let store = store(&dir);
        store
            .save_meta(&meta("r-1", "2026-12-04T00:00:00.000Z", None))
            .expect("meta");
        for path in [
            store.root().to_path_buf(),
            store.root().join("digest"),
            store.root().join("digest").join("r-1"),
        ] {
            let mode = fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn checkpoint_files_are_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let store = store(&dir);
        store
            .save_meta(&meta("r-1", "2026-12-04T00:00:00.000Z", None))
            .expect("meta");
        let mode = fs::metadata(store.root().join("digest").join("r-1").join("meta.json"))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
