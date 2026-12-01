//! Where each installed plugin actually lives: `<data_dir>/plugin-locations.json`.
//!
//! Plugin roots are a list, not one directory (ADR-0030). A plugin may sit on
//! any of them, so "which root holds plugin X" is a recorded fact, not a
//! guess from the list order: deleting, exporting or upgrading X has to use
//! the record, and the record has to survive the root disappearing from the
//! configuration.
//!
//! The disk stays the truth. The file is a hint that a scan rebuilds whenever
//! it disagrees with what is on the roots, with an atomic replace so a crash
//! mid-write cannot truncate it. A missing or unreadable file is not an error:
//! every lookup falls back to the default root, which is exactly the
//! single-root layout of ADR-0023.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::platform::paths::Paths;

const FILE: &str = "plugin-locations.json";
const VERSION: u64 = 1;

/// One installed plugin directory found on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub id: String,
    pub root: PathBuf,
}

/// What a scan over every root saw.
#[derive(Clone, Debug, Default)]
pub(crate) struct Discovery {
    /// One entry per id, in root order; the first root that has it wins.
    pub found: Vec<Found>,
    /// Ids that exist in more than one root. Nothing is deleted: the message
    /// names both paths so an operator can decide.
    pub conflicts: Vec<String>,
    /// Directories a root could not be read from.
    pub warnings: Vec<String>,
}

impl Discovery {
    /// The map written to the index: id -> root.
    pub fn map(&self) -> BTreeMap<String, PathBuf> {
        self.found
            .iter()
            .map(|found| (found.id.clone(), found.root.clone()))
            .collect()
    }
}

pub(crate) fn index_path(paths: &Paths) -> PathBuf {
    paths.data_dir.join(FILE)
}

/// The whole index as recorded.
pub(crate) fn load(paths: &Paths) -> BTreeMap<String, PathBuf> {
    read(&index_path(paths)).0
}

/// The recorded root of one plugin, if the index knows it.
pub(crate) fn root_of(paths: &Paths, id: &str) -> Option<PathBuf> {
    load(paths).remove(id)
}

/// The directory of one installed plugin. Falls back to the default root so a
/// missing index behaves like the single-root layout.
pub(crate) fn dir_of(paths: &Paths, id: &str) -> PathBuf {
    root_of(paths, id)
        .unwrap_or_else(|| paths.default_plugin_root().to_path_buf())
        .join(id)
}

// A test volume: while one is set on this thread, [`free_bytes`] answers from
// it instead of the disk.
//
// A space refusal is otherwise only reachable by filling a real volume, and
// what the install checks need is the number, not the disk. Thread-local so
// parallel tests each keep their own volume.
#[cfg(test)]
type TestFree = Box<dyn Fn(&Path) -> Option<u64>>;

#[cfg(test)]
thread_local! {
    static TEST_FREE: std::cell::RefCell<Option<TestFree>> = std::cell::RefCell::new(None);
}

/// Answer [`free_bytes`] from `free` until `body` returns.
#[cfg(test)]
pub(crate) fn with_free_bytes<R>(
    free: impl Fn(&Path) -> Option<u64> + 'static,
    body: impl FnOnce() -> R,
) -> R {
    TEST_FREE.with(|slot| *slot.borrow_mut() = Some(Box::new(free)));
    let out = body();
    TEST_FREE.with(|slot| *slot.borrow_mut() = None);
    out
}

/// Free bytes on the volume that holds `root`, or `None` when the root is not
/// there.
///
/// Walking up to an ancestor would answer with the space of whatever
/// filesystem the parent happens to be on, and a root on a volume that is not
/// mounted (a pulled card, its mount point still empty) would then look like it
/// has room — an install could land on the wrong disk. A root that does not
/// exist is unmeasurable, not empty. The daemon creates its default root at
/// boot, so a first install still has a measurable root.
pub(crate) fn free_bytes(root: &Path) -> Option<u64> {
    use crate::platform::resources::{Host, Machine};

    #[cfg(test)]
    if let Some(measured) = TEST_FREE.with(|slot| slot.borrow().as_ref().map(|free| free(root))) {
        return measured;
    }

    if !root.is_dir() {
        return None;
    }
    Host.free_disk(root)
}

/// An opaque id for the volume that holds `root`, or `None` when the root is
/// not there.
///
/// Two paths with the same id share one filesystem. That is the fact a
/// pre-flight needs and `free_bytes` cannot give: a package downloaded on one
/// volume and copied onto another competes for space twice, while the same
/// package moved within one volume competes once.
#[cfg_attr(not(feature = "http"), allow(dead_code))]
pub(crate) fn volume_id(root: &Path) -> Option<String> {
    if !root.is_dir() {
        return None;
    }
    volume_of(root)
}

#[cfg(unix)]
#[cfg_attr(not(feature = "http"), allow(dead_code))]
fn volume_of(path: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt;

    fs::metadata(path)
        .ok()
        .map(|metadata| metadata.dev().to_string())
}

#[cfg(windows)]
#[cfg_attr(not(feature = "http"), allow(dead_code))]
fn volume_of(path: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, OPEN_EXISTING,
    };

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);
    // A directory needs BACKUP_SEMANTICS, and only its attributes are read: the
    // volume serial number of that handle is the id.
    // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            FILE_READ_ATTRIBUTES,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
    let ok = unsafe { GetFileInformationByHandle(handle, &mut info) } != 0;
    // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
    unsafe { CloseHandle(handle) };
    ok.then(|| info.dwVolumeSerialNumber.to_string())
}

#[cfg(not(any(unix, windows)))]
#[cfg_attr(not(feature = "http"), allow(dead_code))]
fn volume_of(path: &Path) -> Option<String> {
    let _ = path;
    None
}

/// Whether a root can be read right now. A root on a volume that was pulled
/// out looks absent, not empty: that difference is what keeps its index
/// entries instead of discarding them (see [`rebuild`]).
pub(crate) fn available(root: &Path) -> bool {
    root.is_dir()
}

/// Plugins the index records on roots that are not available right now.
///
/// They are not errors: the volume may be a card that is out of its slot, and
/// the plugin comes back when it returns. Naming them is what lets an operator
/// tell "hidden because the volume is gone" from "uninstalled".
pub(crate) fn hidden(paths: &Paths) -> Vec<(String, PathBuf)> {
    let mut hidden: Vec<(String, PathBuf)> = load(paths)
        .into_iter()
        .filter(|(_, root)| !available(root))
        .collect();
    hidden.sort();
    hidden
}

/// The index after a scan: what the roots show, plus the entries whose root is
/// not available right now. Deleting those would forget a plugin that still
/// exists on a card somebody unplugged, so a rebuild only ever adds or
/// corrects.
pub(crate) fn rebuild(
    discovery: &Discovery,
    recorded: BTreeMap<String, PathBuf>,
) -> BTreeMap<String, PathBuf> {
    let mut map = discovery.map();
    for (id, root) in recorded {
        if map.contains_key(&id) {
            continue;
        }
        if !available(&root) {
            map.insert(id, root);
        }
    }
    map
}

/// Drop one plugin's record without touching any volume (`uninstall --force`
/// when its root is not available).
pub(crate) fn forget(paths: &Paths, id: &str) -> Result<(), String> {
    let mut map = load(paths);
    if map.remove(id).is_none() {
        return Ok(());
    }
    save(paths, &map)
}

/// Every plugin id under one root: a directory with a `current` pointer. The
/// pointer is what makes it an installed plugin rather than a leftover
/// directory, a staging tree or the operator's notes.
pub(crate) fn installed_in(root: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false))
        .filter(|entry| entry.path().join("current").is_file())
        .map(|entry| entry.file_name().to_string_lossy().to_string())
        .filter(|id| !id.starts_with('.'))
        .collect();
    ids.sort();
    ids
}

/// The plugin ids that live in `root`: what is on disk now plus what the index
/// remembers.
///
/// The index is the only witness for a volume that is not mounted, and a root
/// that holds a plugin must not look empty just because the card is out — that
/// is what keeps it undeletable in the settings screen (#298).
#[cfg_attr(not(feature = "http"), allow(dead_code))]
pub(crate) fn ids_in(paths: &Paths, root: &Path) -> Vec<String> {
    let mut ids = installed_in(root);
    for (id, recorded) in load(paths) {
        if recorded == root && !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids.sort();
    ids
}

/// Read the index, then reconcile it with the roots: the disk wins.
///
/// Returns the map the index should hold, whether it differs from the file,
/// and the warnings a caller should log. Every root is listed in priority
/// order; an id in two roots is kept at its first root and reported.
pub(crate) fn discover(roots: &[PathBuf]) -> Discovery {
    let mut discovery = Discovery::default();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
    for root in roots {
        if !root.is_dir() {
            // A root may live on a volume that is not mounted right now. Its
            // plugins keep their index entries; nothing here deletes them.
            if root.exists() {
                discovery
                    .warnings
                    .push(format!("plugin root {} is not a directory", root.display()));
            }
            continue;
        }
        for id in installed_in(root) {
            if let Some(first) = seen.get(&id) {
                if first != root {
                    discovery.conflicts.push(format!(
                        "plugin {} is installed in both {} and {}; using {}",
                        id,
                        first.display(),
                        root.display(),
                        first.display()
                    ));
                }
                continue;
            }
            seen.insert(id.clone(), root.clone());
            discovery.found.push(Found {
                id,
                root: root.clone(),
            });
        }
    }
    discovery
}

/// Write the whole index atomically: a crash leaves either the old file or
/// the new one, never a truncated one. `id -> root` is stored as absolute
/// paths (the resolver always produces them).
pub(crate) fn save(paths: &Paths, map: &BTreeMap<String, PathBuf>) -> Result<(), String> {
    let path = index_path(paths);
    let plugins: Value = map
        .iter()
        .map(|(id, root)| (id.clone(), json!(root.to_string_lossy())))
        .collect::<serde_json::Map<String, Value>>()
        .into();
    let body = json!({ "version": VERSION, "plugins": plugins });
    let body = serde_json::to_vec_pretty(&body).map_err(|error| error.to_string())?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("create {}: {}", parent.display(), error))?;
    }
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temporary, &body)
        .map_err(|error| format!("write {}: {}", temporary.display(), error))?;
    fs::rename(&temporary, &path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        format!("replace {}: {}", path.display(), error)
    })
}

/// Record one plugin's root without losing the other entries. A read failure
/// rebuilds nothing: the entry is added to whatever could be read.
pub(crate) fn record(paths: &Paths, id: &str, root: &Path) -> Result<(), String> {
    let mut map = read(&index_path(paths)).0;
    map.insert(id.to_string(), root.to_path_buf());
    save(paths, &map)
}

/// Parse the file. A broken document is treated as absent: the scan rebuilds
/// it from the roots, and a daemon that refuses to boot because a cache file
/// is corrupt would be worse than the stale cache.
fn read(path: &Path) -> (BTreeMap<String, PathBuf>, Vec<String>) {
    let mut map = BTreeMap::new();
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return (map, Vec::new()),
        Err(error) => {
            return (
                map,
                vec![format!("cannot read {}: {}", path.display(), error)],
            )
        }
    };
    let document: Value = match serde_json::from_str(&text) {
        Ok(document) => document,
        Err(error) => {
            return (
                map,
                vec![format!(
                    "{} is not valid JSON: {}; rebuilding",
                    path.display(),
                    error
                )],
            )
        }
    };
    let version = document.get("version").and_then(Value::as_u64);
    if version != Some(VERSION) {
        return (
            map,
            vec![format!(
                "{} has version {:?}, expected {}; rebuilding",
                path.display(),
                version,
                VERSION
            )],
        );
    }
    if let Some(plugins) = document.get("plugins").and_then(Value::as_object) {
        for (id, root) in plugins {
            if let Some(root) = root.as_str() {
                map.insert(id.clone(), PathBuf::from(root));
            }
        }
    }
    (map, Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    fn plugin_dir(root: &Path, id: &str) -> PathBuf {
        let directory = root.join(id);
        fs::create_dir_all(directory.join("1.0.0")).expect("version");
        fs::write(directory.join("current"), "1.0.0").expect("current");
        directory
    }

    #[test]
    fn discovery_walks_every_root_and_keeps_root_order() {
        let root = TempDir::new();
        let first = root.0.join("internal/plugins");
        let second = root.0.join("sd/plugins");
        plugin_dir(&first, "alpha");
        plugin_dir(&second, "beta");

        let discovery = discover(&[first.clone(), second.clone()]);
        assert_eq!(discovery.conflicts, Vec::<String>::new());
        assert_eq!(
            discovery.found,
            vec![
                Found {
                    id: "alpha".into(),
                    root: first
                },
                Found {
                    id: "beta".into(),
                    root: second
                },
            ]
        );
        assert_eq!(discovery.map().len(), 2);
    }

    #[test]
    fn two_directories_on_one_volume_share_their_id_and_an_absent_one_has_none() {
        let root = TempDir::new();
        let first = root.0.join("internal");
        let second = root.0.join("sd");
        fs::create_dir_all(&first).expect("first");
        fs::create_dir_all(&second).expect("second");

        let volume = volume_id(&first).expect("a directory lives on a volume");
        assert_eq!(
            volume_id(&second).as_deref(),
            Some(volume.as_str()),
            "paths on one filesystem must answer with one id"
        );
        assert_eq!(volume_id(&root.0.join("absent")), None);
    }

    #[test]
    fn an_id_in_two_roots_is_a_conflict_and_the_first_root_wins() {
        let root = TempDir::new();
        let first = root.0.join("internal/plugins");
        let second = root.0.join("sd/plugins");
        plugin_dir(&first, "alpha");
        plugin_dir(&second, "alpha");

        let discovery = discover(&[first.clone(), second.clone()]);
        assert_eq!(discovery.found.len(), 1);
        assert_eq!(discovery.found[0].root, first);
        let conflict = discovery.conflicts.first().expect("conflict");
        assert!(conflict.contains("alpha"), "{conflict}");
        assert!(
            conflict.contains(&first.display().to_string())
                && conflict.contains(&second.display().to_string()),
            "the conflict must name both roots: {conflict}"
        );
    }

    #[test]
    fn a_directory_without_a_current_pointer_is_not_an_installed_plugin() {
        let root = TempDir::new();
        let plugins = root.0.join("plugins");
        fs::create_dir_all(plugins.join("notes")).expect("dir");
        plugin_dir(&plugins, "alpha");
        assert_eq!(installed_in(&plugins), vec!["alpha".to_string()]);
    }

    #[test]
    fn the_index_round_trips_and_a_second_root_survives_a_record() {
        let root = TempDir::new();
        let paths = crate::platform::test_support::paths_with_roots(
            &root.0,
            vec![root.0.join("a"), root.0.join("b")],
        );
        record(&paths, "alpha", &root.0.join("b")).expect("record");
        record(&paths, "beta", &root.0.join("a")).expect("record");

        assert_eq!(root_of(&paths, "alpha"), Some(root.0.join("b")));
        assert_eq!(dir_of(&paths, "alpha"), root.0.join("b/alpha"));
        assert_eq!(dir_of(&paths, "gamma"), root.0.join("a/gamma"));
        assert_eq!(root_of(&paths, "gamma"), None);
    }

    #[test]
    fn a_corrupt_index_reads_as_empty_instead_of_failing_the_process() {
        let root = TempDir::new();
        let paths =
            crate::platform::test_support::paths_with_roots(&root.0, vec![root.0.join("a")]);
        fs::write(index_path(&paths), b"{not json").expect("write");
        assert_eq!(root_of(&paths, "alpha"), None);
        let (map, warnings) = read(&index_path(&paths));
        assert!(map.is_empty());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
    }

    /// An index written by a newer daemon is not silently reinterpreted.
    #[test]
    fn a_future_index_version_is_rebuilt_rather_than_trusted() {
        let root = TempDir::new();
        let paths =
            crate::platform::test_support::paths_with_roots(&root.0, vec![root.0.join("a")]);
        fs::write(
            index_path(&paths),
            br#"{"version": 99, "plugins": {"alpha": "/elsewhere"}}"#,
        )
        .expect("write");
        let (map, warnings) = read(&index_path(&paths));
        assert!(map.is_empty(), "{map:?}");
        assert!(warnings[0].contains("99"), "{warnings:?}");
    }

    #[test]
    fn a_root_that_is_not_mounted_is_a_warning_not_a_deleted_entry() {
        let root = TempDir::new();
        let missing = root.0.join("not-mounted/plugins");
        let discovery = discover(&[missing]);
        assert!(discovery.found.is_empty());
        assert_eq!(
            discovery.warnings,
            Vec::<String>::new(),
            "a missing root is not an error"
        );
    }
    /// #298: "does this root hold a plugin" has to count the index too, or a
    /// root whose volume is out would look empty and be deletable.
    #[test]
    fn a_root_holds_its_plugins_on_disk_or_in_the_index() {
        let temp = TempDir::new();
        let internal = temp.0.join("internal/plugins");
        let card = temp.0.join("card/plugins");
        let paths = crate::platform::test_support::paths_with_roots(
            &temp.0,
            vec![internal.clone(), card.clone()],
        );
        plugin_dir(&internal, "demo");
        record(&paths, "weather", &card).expect("record");

        assert_eq!(ids_in(&paths, &internal), vec!["demo".to_string()]);
        assert_eq!(
            ids_in(&paths, &card),
            vec!["weather".to_string()],
            "a root that is not mounted keeps its plugins"
        );
        assert!(ids_in(&paths, &temp.0.join("elsewhere")).is_empty());
    }

    /// A pulled card must not uninstall its plugins: the rebuild keeps the
    /// entries of roots it cannot read, and `hidden` names them.
    #[test]
    fn a_rebuild_keeps_entries_whose_root_is_not_available() {
        let root = TempDir::new();
        let available = root.0.join("internal/plugins");
        let pulled = root.0.join("sd/plugins");
        plugin_dir(&available, "alpha");
        let paths = crate::platform::test_support::paths_with_roots(
            &root.0,
            vec![available.clone(), pulled.clone()],
        );
        record(&paths, "alpha", &available).expect("record alpha");
        record(&paths, "beta", &pulled).expect("record beta");

        let discovery = discover(&paths.plugin_roots);
        let rebuilt = rebuild(&discovery, load(&paths));
        assert_eq!(rebuilt.get("alpha"), Some(&available));
        assert_eq!(
            rebuilt.get("beta"),
            Some(&pulled),
            "an entry on a root that is not there stays"
        );
        assert_eq!(hidden(&paths), vec![("beta".to_string(), pulled.clone())]);
    }

    /// The disk still wins for a root that is readable: a plugin directory that
    /// was deleted without an uninstall leaves no record behind.
    #[test]
    fn a_rebuild_drops_an_entry_whose_readable_root_no_longer_has_it() {
        let root = TempDir::new();
        let available = root.0.join("internal/plugins");
        plugin_dir(&available, "alpha");
        let paths =
            crate::platform::test_support::paths_with_roots(&root.0, vec![available.clone()]);
        record(&paths, "alpha", &available).expect("record alpha");
        record(&paths, "ghost", &available).expect("record ghost");

        let rebuilt = rebuild(&discover(&paths.plugin_roots), load(&paths));
        assert_eq!(rebuilt.get("alpha"), Some(&available));
        assert_eq!(rebuilt.get("ghost"), None);
        assert!(hidden(&paths).is_empty());
    }

    #[test]
    fn forget_drops_one_record_and_keeps_the_rest() {
        let root = TempDir::new();
        let paths =
            crate::platform::test_support::paths_with_roots(&root.0, vec![root.0.join("a")]);
        record(&paths, "alpha", &root.0.join("a")).expect("record");
        record(&paths, "beta", &root.0.join("a")).expect("record");
        forget(&paths, "alpha").expect("forget");
        assert_eq!(root_of(&paths, "alpha"), None);
        assert_eq!(root_of(&paths, "beta"), Some(root.0.join("a")));
        forget(&paths, "alpha").expect("a second forget is a no-op");
    }
}
