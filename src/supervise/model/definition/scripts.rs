//! Drop-in script definitions (`<id>.sh` / `.cmd` / `.ps1`).
//!
//! Split from `definition.rs` to keep that file under the source budget; the
//! script shape is a process definition, unrelated to the flow branch.

use super::*;

/// Drop-in scripts live next to the JSON definitions: `<id>.sh` on Unix;
/// `<id>.bat`, `<id>.cmd` or `<id>.ps1` on Windows. The script receives the
/// action as its first argument and is treated as a supervised core service.
pub(super) fn load_scripts(
    dir: &Path,
    registry: &mut Registry,
    issues: &mut Vec<LoadIssue>,
    sources: &BTreeMap<String, DefinitionOrigin>,
    limits: &crate::platform::limits::Limits,
) {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // A missing input root is normal (a fresh host has nothing to scan);
        // only an unreadable existing directory is an issue.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => {
            issues.push(LoadIssue {
                file: None,
                directory: DefinitionDir::Services,
                id: String::new(),
                reason: format!("cannot read scripts: {}", error),
            });
            return;
        }
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| {
                    crate::kernel::script::extension_supported(&extension.to_ascii_lowercase())
                })
                .unwrap_or(false)
        })
        .collect();
    files.sort();

    for path in files {
        let file = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_string);
        let fail = |id: &str, reason: String| LoadIssue {
            file: file.clone(),
            directory: DefinitionDir::Services,
            id: id.to_string(),
            reason,
        };
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) => {
                issues.push(fail("", format!("cannot read script: {}", error)));
                continue;
            }
        };
        if metadata.file_type().is_symlink() {
            let stem = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            issues.push(fail(&stem, "script must not be a symlink".into()));
            continue;
        }
        if !metadata.is_file() {
            continue;
        }
        let id = match path.file_stem().and_then(|stem| stem.to_str()) {
            Some(stem) => stem.to_string(),
            None => continue,
        };
        if crate::kernel::registry::is_reserved_id(&id) {
            issues.push(fail(&id, format!("id \"{}\" is reserved", id)));
            continue;
        }
        if !valid_id(&id) {
            issues.push(fail(
                &id,
                format!(
                    "id \"{}\" is invalid; expected [a-z0-9][a-z0-9_-]{{0,63}}",
                    id
                ),
            ));
            continue;
        }
        if let Some(source) = sources.get(&id) {
            issues.push(fail(&id, format!("id already defined by {}", source)));
            continue;
        }
        if registry.get(&id).is_some() {
            issues.push(fail(&id, "id already defined by another service".into()));
            continue;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o111 == 0 {
                issues.push(fail(&id, "script must be executable".into()));
                continue;
            }
        }

        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let contents = match fs::read(&path) {
            Ok(contents) => contents,
            Err(error) => {
                issues.push(fail(&id, format!("cannot read script: {}", error)));
                continue;
            }
        };
        let declarations = crate::kernel::script::declared_actions(
            &String::from_utf8_lossy(&contents),
            &extension,
        );
        let restart = crate::kernel::script::declared_restart(
            &String::from_utf8_lossy(&contents),
            &extension,
        );
        // Shell convention: anything that is not `RESTART=always` treats a
        // clean exit as "done" and keeps reporting running (RemainAfterExit).
        let remain_after_exit = restart != Restart::Always;

        let path_text = path.to_string_lossy().to_string();
        let hook = |action: &str, timeout_ms: u64| Hook {
            path: path_text.clone(),
            args: vec![action.to_string()],
            env: BTreeMap::new(),
            timeout_ms,
            interpreter: None,
        };
        // A script's start action is not a preparation step: it is the process
        // itself, so it becomes the `exec` arguments (#323). `stop` runs after
        // that process is gone.
        let lifecycle = if declarations.stop || declarations.status {
            Some(Lifecycle {
                start: None,
                started: None,
                stop: declarations.stop.then(|| hook("stop", 10_000)),
                status: declarations.status.then(|| hook("status", 5_000)),
            })
        } else {
            None
        };
        let enabled = !dir.join(format!("{}.disabled", id)).exists();
        let contract = crate::kernel::registry::contract_for(
            &id,
            "1.0.0",
            Vec::new(),
            crate::kernel::registry::Carrier::Slot,
            limits,
        );
        let service = Service {
            category: None,
            id: id.clone(),
            kind: Kind::Core,
            version: "1.0.0".into(),
            protocol: 1,
            desc: format!("script service: {}", file.clone().unwrap_or_default()),
            display_name: None,
            deps: Vec::new(),
            contract,
            impl_ref: None,
            exec: Some(Exec {
                modes: Default::default(),
                path: path_text.clone(),
                // Only an implemented start is called with the action argument;
                // otherwise svcd executes the script from the top.
                args: if declarations.start {
                    vec!["start".into()]
                } else {
                    Vec::new()
                },
                env: BTreeMap::new(),
                ready: Ready::Exec,
                interpreter: None,
            }),
            lifecycle,
            capability_hooks: Default::default(),
            enabled,
            restart,
            remain_after_exit,
            compat: None,
            state: State::Stopped,
            pid: None,
            since: None,
            ready_since: None,
            next_at: None,
            failures: 0,
            last_exit: None,
            config: None,
            install_dir: None,
        };
        if let Err(reason) = registry.insert(service) {
            issues.push(fail(&id, reason));
        }
    }
}
