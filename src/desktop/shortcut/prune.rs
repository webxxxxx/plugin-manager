//! Reconcile the per-user shortcut index with the daemon's service list.
//!
//! Only records this client wrote are touched; a file the index does not know
//! is never deleted. The daemon cannot do this for the same reason it cannot
//! write a shortcut: it runs as root/System, the desktop is one user's.

use std::fs;
use std::path::Path;

use crate::desktop::base;

use super::format::{remove_path, DeleteOutcome};
use super::{fetch_services, index_path, Failure, Index, ServiceSummary, Services};
use crate::desktop::paths::ClientPaths;

/// What the path a record names turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Probe {
    /// Nothing at the recorded path.
    Missing,
    /// The file carries a marker naming this plugin.
    Ours,
    /// The file carries a marker naming something else: never delete it.
    SomeoneElses,
    /// No readable marker (`.lnk`) or none in the format; the record is the
    /// evidence that this client created the file.
    Unmarked,
}

/// Why a stale record was dropped without deleting a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ForgetReason {
    Missing,
    NotOurs,
}

/// One reconciliation step: built by [`plan_prune`], executed by [`apply_plan`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum PruneAction {
    Delete {
        id: String,
        file: String,
    },
    Forget {
        id: String,
        file: String,
        reason: ForgetReason,
    },
}

#[derive(Debug, Default, PartialEq, Eq)]
struct PrunePlan {
    actions: Vec<PruneAction>,
}

/// What [`apply_plan`] did, so the caller can save the index and report.
#[derive(Debug, Default, PartialEq, Eq)]
struct Applied {
    removed: usize,
    forgotten: usize,
    notes: Vec<String>,
    failed: Vec<String>,
    changed: bool,
}

/// Reconcile the per-user index with the daemon's service list.
///
/// Only records this client wrote are touched; a file the index does not know
/// is never deleted. The daemon cannot do this for the same reason it cannot
/// write the shortcut: it runs as root/System, the desktop is one user's.
pub(super) fn prune(
    config: &crate::platform::config::Config,
    client: &ClientPaths,
) -> Result<(), Failure> {
    let base =
        base::Base::discover(config).map_err(|error| Failure::Unreachable(error.to_string()))?;
    let services = fetch_services(&base, client)?;
    let dir = client.desktop_dir().map_err(Failure::Failed)?;
    let index_path = index_path(client);
    let mut index = Index::load(&index_path).map_err(Failure::Failed)?;
    refuse_empty(&services, &index)?;
    let plan = plan_prune(dir, &index, &services.services, probe);
    let applied = apply_plan(&mut index, dir, &plan, remove_path);
    if applied.changed {
        index.save(&index_path).map_err(Failure::Failed)?;
    }
    for note in &applied.notes {
        println!("{note}");
    }
    if !applied.failed.is_empty() {
        return Err(Failure::Failed(format!(
            "{} shortcut(s) could not be removed: {}",
            applied.failed.len(),
            applied.failed.join("; ")
        )));
    }
    if applied.changed {
        println!(
            "pruned {} shortcut(s), forgot {} stale record(s)",
            applied.removed, applied.forgotten
        );
    } else {
        println!("no stale shortcuts");
    }
    Ok(())
}

/// An empty list while records exist is the one shape where "every plugin was
/// removed" and "the daemon has not scanned yet" look identical. Refusing is
/// cheap; wiping every shortcut is not, even though `add --all` would rebuild
/// them.
fn refuse_empty(services: &Services, index: &Index) -> Result<(), Failure> {
    if services.services.is_empty() && !index.shortcuts.is_empty() {
        return Err(Failure::Failed(format!(
            "the daemon reports no services while {} shortcut(s) are recorded; refusing to prune \
             (check that svcd is up and has scanned its plugin roots)",
            index.shortcuts.len()
        )));
    }
    Ok(())
}

/// A record is stale when its service is gone, the service lost its UI, or the
/// file the record names is no longer there.
///
/// Pure: the filesystem probe is a parameter, so every branch is testable
/// without a desktop.
fn plan_prune(
    dir: &Path,
    index: &Index,
    services: &[ServiceSummary],
    probe: impl Fn(&Path, &str) -> Probe,
) -> PrunePlan {
    let mut plan = PrunePlan::default();
    for (id, record) in &index.shortcuts {
        let stale = services
            .iter()
            .find(|service| service.id == *id)
            .map(|service| !service.has_ui)
            .unwrap_or(true);
        if !stale {
            continue;
        }
        let path = dir.join(&record.file);
        let action = match probe(&path, id) {
            Probe::Missing => PruneAction::Forget {
                id: id.clone(),
                file: record.file.clone(),
                reason: ForgetReason::Missing,
            },
            Probe::SomeoneElses => PruneAction::Forget {
                id: id.clone(),
                file: record.file.clone(),
                reason: ForgetReason::NotOurs,
            },
            Probe::Ours | Probe::Unmarked => PruneAction::Delete {
                id: id.clone(),
                file: record.file.clone(),
            },
        };
        plan.actions.push(action);
    }
    plan
}

/// Execute a plan against the index. `remove` is a parameter so a test can make
/// one removal fail and prove the record survives it.
fn apply_plan(
    index: &mut Index,
    dir: &Path,
    plan: &PrunePlan,
    mut remove: impl FnMut(&Path) -> DeleteOutcome,
) -> Applied {
    let mut applied = Applied::default();
    for action in &plan.actions {
        match action {
            PruneAction::Delete { id, file } => {
                let path = dir.join(file);
                match remove(&path) {
                    DeleteOutcome::Deleted | DeleteOutcome::Missing => {
                        index.shortcuts.remove(id);
                        applied.removed += 1;
                        applied.changed = true;
                        applied
                            .notes
                            .push(format!("pruned {id}\t{}", path.display()));
                    }
                    DeleteOutcome::Failed(error) => {
                        applied.failed.push(format!("{id}: {error}"));
                    }
                }
            }
            PruneAction::Forget { id, file, reason } => {
                index.shortcuts.remove(id);
                applied.forgotten += 1;
                applied.changed = true;
                let why = match reason {
                    ForgetReason::Missing => "already gone",
                    ForgetReason::NotOurs => "file is not ours, left in place",
                };
                applied.notes.push(format!(
                    "forgot {id}\t{}\t({why})",
                    dir.join(file).display()
                ));
            }
        }
    }
    applied
}

/// The real probe: existence plus the in-file ownership marker.
fn probe(path: &Path, id: &str) -> Probe {
    if !path.exists() {
        return Probe::Missing;
    }
    match marker(path, id) {
        Some(true) => Probe::Ours,
        Some(false) => Probe::SomeoneElses,
        None => Probe::Unmarked,
    }
}

/// Read the ownership marker the writer put inside the file.
///
/// `Some(true)`/`Some(false)` only when a marker was found and read; `None`
/// when the format carries none (Windows `.lnk`) or it cannot be read. A marker
/// that disagrees means the file is not ours any more: the record goes, the
/// file stays.
fn marker(path: &Path, id: &str) -> Option<bool> {
    match path.extension().and_then(|value| value.to_str()) {
        Some("desktop") => {
            let text = fs::read_to_string(path).ok()?;
            let value = text
                .lines()
                .find_map(|line| line.strip_prefix("X-Svcd-Plugin-Id="))?;
            Some(value.trim().trim_matches('"') == id)
        }
        Some("app") => {
            let text = fs::read_to_string(path.join("Contents").join("Info.plist")).ok()?;
            const KEY: &str = "<key>CFBundleIdentifier</key><string>";
            let line = text.lines().find(|line| line.contains(KEY))?;
            let start = line.find(KEY)? + KEY.len();
            let rest = &line[start..];
            let end = rest.find("</string>")?;
            Some(rest[..end] == format!("com.webxxxxx.svcd.plugin.{id}"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{format::macos_plist, Record, Target};
    use super::*;

    fn target(name: &str, id: &str) -> Target {
        Target {
            id: id.into(),
            name: name.into(),
            app: false,
        }
    }

    fn summary(id: &str, has_ui: bool) -> ServiceSummary {
        ServiceSummary {
            id: id.into(),
            display_name: None,
            has_ui,
        }
    }

    fn recorded(file: &str) -> Record {
        Record {
            file: file.into(),
            name: "Demo".into(),
        }
    }

    fn plan_for(index: &Index, services: &[ServiceSummary], probe: Probe) -> PrunePlan {
        plan_prune(Path::new("."), index, services, move |_, _| probe)
    }

    #[test]
    fn a_stale_record_takes_its_file_with_it() {
        let mut index = Index::default();
        index.shortcuts.insert("gone".into(), recorded("Gone.lnk"));
        let plan = plan_for(&index, &[], Probe::Unmarked);
        let mut removed = Vec::new();
        let applied = apply_plan(&mut index, Path::new("."), &plan, |path| {
            removed.push(path.to_path_buf());
            DeleteOutcome::Deleted
        });
        assert_eq!(applied.removed, 1);
        assert_eq!(applied.forgotten, 0);
        assert!(applied.failed.is_empty());
        assert!(index.shortcuts.is_empty());
        assert_eq!(removed.len(), 1);
        assert!(removed[0].ends_with("Gone.lnk"));
    }

    #[test]
    fn a_service_without_ui_is_stale_and_a_live_one_is_not() {
        let mut index = Index::default();
        index.shortcuts.insert("ui".into(), recorded("Ui.lnk"));
        index
            .shortcuts
            .insert("plain".into(), recorded("Plain.lnk"));
        let services = vec![summary("ui", true), summary("plain", false)];
        let plan = plan_for(&index, &services, Probe::Unmarked);
        assert_eq!(
            plan.actions,
            vec![PruneAction::Delete {
                id: "plain".into(),
                file: "Plain.lnk".into(),
            }]
        );
    }

    #[test]
    fn a_record_whose_file_is_gone_is_only_forgotten() {
        let mut index = Index::default();
        index.shortcuts.insert("gone".into(), recorded("Gone.lnk"));
        let plan = plan_for(&index, &[], Probe::Missing);
        assert_eq!(
            plan.actions,
            vec![PruneAction::Forget {
                id: "gone".into(),
                file: "Gone.lnk".into(),
                reason: ForgetReason::Missing,
            }]
        );
        let mut touched = Vec::new();
        let applied = apply_plan(&mut index, Path::new("."), &plan, |path| {
            touched.push(path.to_path_buf());
            DeleteOutcome::Deleted
        });
        assert_eq!(applied.forgotten, 1);
        assert!(touched.is_empty(), "a missing file must not be deleted");
        assert!(index.shortcuts.is_empty());
    }

    #[test]
    fn a_file_that_is_not_ours_is_left_in_place() {
        let mut index = Index::default();
        index.shortcuts.insert("demo".into(), recorded("Demo.lnk"));
        let plan = plan_for(&index, &[], Probe::SomeoneElses);
        let mut touched = Vec::new();
        let applied = apply_plan(&mut index, Path::new("."), &plan, |path| {
            touched.push(path.to_path_buf());
            DeleteOutcome::Deleted
        });
        assert_eq!(applied.forgotten, 1);
        assert!(touched.is_empty(), "someone else's file must survive");
        assert!(index.shortcuts.is_empty());
    }

    #[test]
    fn a_failed_removal_keeps_the_record() {
        let mut index = Index::default();
        index.shortcuts.insert("gone".into(), recorded("Gone.lnk"));
        let plan = plan_for(&index, &[], Probe::Unmarked);
        let applied = apply_plan(&mut index, Path::new("."), &plan, |_| {
            DeleteOutcome::Failed("busy".into())
        });
        assert_eq!(applied.removed, 0);
        assert_eq!(applied.failed.len(), 1);
        assert!(!applied.changed, "a failed removal must not save the index");
        assert!(index.shortcuts.contains_key("gone"));
    }

    #[test]
    fn an_empty_service_list_is_refused_when_records_exist() {
        let mut index = Index::default();
        let empty = Services { services: vec![] };
        assert!(refuse_empty(&empty, &index).is_ok(), "no records, no risk");
        index.shortcuts.insert("demo".into(), recorded("Demo.lnk"));
        assert!(refuse_empty(&empty, &index).is_err());
        let services = Services {
            services: vec![summary("demo", true)],
        };
        assert!(refuse_empty(&services, &index).is_ok());
    }

    #[test]
    fn a_file_the_index_never_recorded_is_never_touched() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-stray");
        let stray = scratch.path().join("Someone Elses.lnk");
        fs::write(&stray, "x").expect("write");
        let index = Index::default();
        let plan = plan_prune(scratch.path(), &index, &[], probe);
        assert!(plan.actions.is_empty());
        assert!(stray.exists(), "a file outside the index is not ours");
    }

    #[test]
    fn the_desktop_marker_names_the_plugin() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-marker");
        let path = scratch.path().join("Demo.desktop");
        fs::write(&path, "[Desktop Entry]\nX-Svcd-Plugin-Id=demo\n").expect("write");
        assert_eq!(marker(&path, "demo"), Some(true));
        assert_eq!(marker(&path, "other"), Some(false));
        fs::write(&path, "[Desktop Entry]\nName=Demo\n").expect("write");
        assert_eq!(marker(&path, "demo"), None);
        assert_eq!(probe(&path, "demo"), Probe::Unmarked);
    }

    #[test]
    fn the_macos_bundle_marker_names_the_plugin() {
        let scratch = crate::platform::test_support::TempDir::with_prefix("svcd-shortcut-bundle");
        let bundle = scratch.path().join("Demo.app");
        let contents = bundle.join("Contents");
        fs::create_dir_all(&contents).expect("dirs");
        fs::write(
            contents.join("Info.plist"),
            macos_plist(&target("Demo", "demo"), None),
        )
        .expect("write");
        assert_eq!(marker(&bundle, "demo"), Some(true));
        assert_eq!(marker(&bundle, "other"), Some(false));
        assert_eq!(probe(&bundle, "demo"), Probe::Ours);
    }

    #[test]
    fn pruning_never_touches_the_client_shortcut() {
        let mut index = Index {
            app: Some(recorded("svcd 服务.lnk")),
            ..Default::default()
        };
        let plan = plan_prune(Path::new("."), &index, &[], probe);
        assert!(
            plan.actions.is_empty(),
            "the client shortcut is not a plugin record"
        );
        let applied = apply_plan(&mut index, Path::new("."), &plan, |_| {
            DeleteOutcome::Deleted
        });
        assert!(!applied.changed, "nothing to reconcile");
        assert!(index.app.is_some(), "the client record survives");
    }

    #[test]
    fn an_empty_service_list_is_not_refused_for_the_client_shortcut_alone() {
        let index = Index {
            app: Some(recorded("svcd 服务.lnk")),
            ..Default::default()
        };
        let empty = Services { services: vec![] };
        assert!(refuse_empty(&empty, &index).is_ok());
    }
}
