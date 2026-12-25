//! 插件配置：读模板、校验候选、原子替换与跨进程锁。

use std::fs::{self, OpenOptions};
use std::path::Path;
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::kernel::failure::{Problem, ProblemError};
use crate::manage as package;
use crate::manage::model::config_schema::{self, ConfigSchema};
use crate::manage::model::layout::{package_dir, package_version};
use crate::manage::ops::scan::read_manifest;
use crate::platform::paths::Paths;

pub fn lock_config(paths: &Paths, id: &str) -> Result<fs::File, ProblemError> {
    let directory = package_dir(paths, id)
        .ok_or_else(|| Problem::UnknownPlugin.error(format!("unknown plugin: {}", id)))?;
    lock_file(&directory.join("config.lock"))
}

/// Open and exclusively lock a config lock file (Unix `flock`; Windows relies
/// on the in-process mutex plus open handle).
pub(crate) fn lock_file(path: &Path) -> Result<fs::File, ProblemError> {
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(path)
        .map_err(|error| Problem::Internal.error(format!("open {}: {}", path.display(), error)))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: The handle/pointer is produced by the immediately preceding OS call and is valid for this call.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(Problem::Internal.error(format!(
                "lock {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            )));
        }
    }
    Ok(file)
}

pub fn write_config(path: &Path, data: &[u8]) -> Result<(), ProblemError> {
    fs::write(path, data)
        .map_err(|error| Problem::Internal.error(format!("write {}: {}", path.display(), error)))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o640)).map_err(|error| {
            Problem::Internal.error(format!("chmod {}: {}", path.display(), error))
        })?;
    }
    Ok(())
}

pub fn config_template(paths: &Paths, id: &str) -> Option<(Vec<u8>, package::Manifest)> {
    let (directory, version) = package_version(paths, id)?;
    let version_dir = directory.join(version);
    let manifest = read_manifest(&version_dir).ok()?;
    let config = manifest.config.as_deref().unwrap_or("config/config");
    let data = fs::read(version_dir.join(config)).ok()?;
    Some((data, manifest))
}

pub fn config_check(paths: &Paths, id: &str, candidate: &Path) -> Result<(), ProblemError> {
    let Some((directory, version)) = package_version(paths, id) else {
        return Err(Problem::UnknownPlugin.error(format!("unknown plugin: {}", id)));
    };
    let version_dir = directory.join(&version);
    let manifest = read_manifest(&version_dir)?;
    let Some(check) = manifest.config_check.as_ref() else {
        return Ok(());
    };
    crate::kernel::layout::check_path(&check.path)?;
    let program = version_dir.join(&check.path);
    if !program.is_file() {
        return Err(
            Problem::Conflict.error(format!("configCheck is missing: {}", program.display()))
        );
    }
    let mut command = check_command(&program);
    command
        .args(&check.args)
        .current_dir(&version_dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env(
            "SystemRoot",
            std::env::var_os("SystemRoot").unwrap_or_default(),
        )
        .env("WINDIR", std::env::var_os("WINDIR").unwrap_or_default())
        .env("SVCD_PLUGIN_ID", id)
        .env("SVCD_PLUGIN_VERSION", &version)
        // configCheck 与运行期一样看到插件安装目录，secret 组件定位才能一致。
        .env(
            "SVCD_PLUGIN_DIR",
            version_dir.parent().unwrap_or(version_dir.as_path()),
        )
        .env("SVCD_DATA_DIR", &paths.data_dir)
        .env("SVCD_CONFIG_DIR", &paths.config_dir)
        .env("SVCD_CONFIG", candidate)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| Problem::Conflict.error(format!("spawn configCheck: {}", error)))?;
    let _ = crate::platform::host::process::adopt(&child);
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let mut stderr = String::new();
                if let Some(mut handle) = child.stderr.take() {
                    use std::io::Read;
                    let _ = handle.read_to_string(&mut stderr);
                }
                let schema = schema_for(&version_dir, &manifest);
                return Err(Problem::Conflict.error(super::config_report::explain(
                    &stderr,
                    candidate,
                    schema.as_ref(),
                )));
            }
            Ok(None) => {}
            Err(error) => return Err(Problem::Conflict.error(format!("configCheck: {}", error))),
        }
        if started.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Problem::Conflict.error("配置校验超时：插件 10 秒内没有返回"));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The package own configSchema, when it ships one. Only used to put human
/// labels on a refusal: a schema that does not parse must never turn a config
/// write into a different failure, so every error means "no labels".
fn schema_for(version_dir: &Path, manifest: &package::Manifest) -> Option<ConfigSchema> {
    let path = config_schema::schema_path(manifest, |file| version_dir.join(file).is_file())?;
    let bytes = fs::read(version_dir.join(&path)).ok()?;
    config_schema::parse_schema(&bytes).ok()
}

pub fn replace_config(
    paths: &Paths,
    id: &str,
    candidate: &[u8],
    check: bool,
) -> Result<(), ProblemError> {
    let Some(directory) = package_dir(paths, id) else {
        return Err(Problem::UnknownPlugin.error(format!("unknown plugin: {}", id)));
    };
    if !directory.is_dir() {
        return Err(Problem::UnknownPlugin.error(format!("unknown plugin: {}", id)));
    }
    if candidate.len() > 1024 * 1024 {
        return Err(Problem::TooLarge.error("config exceeds 1 MiB"));
    }
    let target = directory.join("config");
    let temporary = directory.join(format!("config.tmp.{}", std::process::id()));
    write_config(&temporary, candidate)?;
    if check {
        if let Err(error) = config_check(paths, id, &temporary) {
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
    }
    if target.exists() {
        fs::copy(&target, directory.join("config.last-good"))
            .map_err(|error| Problem::Internal.error(format!("save last-good: {}", error)))?;
    }
    fs::rename(&temporary, &target)
        .map_err(|error| Problem::Internal.error(format!("replace config: {}", error)))?;
    Ok(())
}

/// Put a previously captured config back after a failed restart.
///
/// Unlike [`replace_config`], this does not copy the current file into
/// `config.last-good`: the document being replaced is the one that just failed
/// to start, and promoting it to last-good would leave the operator with a
/// broken fallback. It also skips `configCheck` — the bytes were active before.
#[cfg(any(feature = "http", test))]
pub fn restore_config(paths: &Paths, id: &str, data: &[u8]) -> Result<(), ProblemError> {
    let Some(directory) = package_dir(paths, id) else {
        return Err(Problem::UnknownPlugin.error(format!("unknown plugin: {}", id)));
    };
    if data.len() > 1024 * 1024 {
        return Err(Problem::TooLarge.error("config exceeds 1 MiB"));
    }
    let _guard = config_lock();
    let _lock = lock_config(paths, id)?;
    let target = directory.join("config");
    let temporary = directory.join(format!("config.restore.{}", std::process::id()));
    write_config(&temporary, data)?;
    fs::rename(&temporary, &target)
        .map_err(|error| Problem::Internal.error(format!("restore config: {}", error)))
}

/// The one source a config write chose. The CLI, the HTTP PUT and the control
/// method all resolve to this before taking the locks (#430).
#[derive(Debug)]
pub enum ConfigSource {
    /// Bytes from the request body or an inline value.
    Text(Vec<u8>),
    /// Bytes from a local file.
    File(std::path::PathBuf),
    /// The packaged template.
    Reset,
}

/// Resolve one candidate and replace the active config under both locks.
/// Returns the bytes that were written.
pub fn replace_config_from(
    paths: &Paths,
    id: &str,
    source: ConfigSource,
) -> Result<Vec<u8>, ProblemError> {
    let data = match source {
        ConfigSource::Reset => config_template(paths, id)
            .map(|(data, _)| data)
            .ok_or_else(|| {
                Problem::UnknownPlugin.error(format!("plugin {} has no config template", id))
            })?,
        ConfigSource::File(path) => read_candidate(&path)?,
        ConfigSource::Text(text) => text,
    };
    let _guard = config_lock();
    let _lock = lock_config(paths, id)?;
    replace_config(paths, id, &data, true)?;
    Ok(data)
}

/// Read a candidate file with the same 1 MiB ceiling the writer enforces.
fn read_candidate(path: &Path) -> Result<Vec<u8>, ProblemError> {
    const MAX_CONFIG: u64 = 1024 * 1024;
    let metadata = fs::metadata(path).map_err(|error| {
        Problem::Invalid.error(format!("cannot read {}: {}", path.display(), error))
    })?;
    if metadata.len() > MAX_CONFIG {
        return Err(Problem::TooLarge.error("config exceeds 1 MiB"));
    }
    fs::read(path).map_err(|error| {
        Problem::Invalid.error(format!("cannot read {}: {}", path.display(), error))
    })
}

pub(crate) fn write_hash(path: &Path, hash: &str) -> Result<(), ProblemError> {
    fs::write(path, hash)
        .map_err(|error| Problem::Internal.error(format!("write {}: {}", path.display(), error)))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o640));
    }
    Ok(())
}

#[cfg(windows)]
fn check_command(program: &Path) -> Command {
    let extension = program
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if extension == "cmd" || extension == "bat" {
        let shell = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
        let mut command = Command::new(shell);
        command.arg("/C").arg(program);
        return command;
    }
    Command::new(program)
}

#[cfg(not(windows))]
fn check_command(program: &Path) -> Command {
    Command::new(program)
}

/// Serialise config writes inside this process. The on-disk `config.lock`
/// covers other processes on Unix; this mutex also covers Windows, where
/// `flock` is a no-op, and keeps two threads from sharing the same
/// `config.tmp.<pid>` path.
pub(crate) static CONFIG_WRITES: Mutex<()> = Mutex::new(());

pub(crate) fn config_lock() -> MutexGuard<'static, ()> {
    CONFIG_WRITES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::failure::Problem;
    use crate::kernel::layout::plugin_dir;
    use crate::manage::model::layout::active_config;
    use crate::manage::test_support::*;

    #[test]
    fn restore_config_keeps_the_failed_document_out_of_last_good() {
        make_plugin("restore", "old", false);
        replace_config(paths(), "restore", b"good", false).expect("good");
        replace_config(paths(), "restore", b"failed", false).expect("failed");
        let directory = plugin_dir(paths(), "restore");
        assert_eq!(
            std::fs::read(directory.join("config.last-good")).expect("last good"),
            b"good"
        );
        restore_config(paths(), "restore", b"good").expect("restore");
        assert_eq!(
            std::fs::read(active_config(paths(), "restore").expect("active")).expect("read"),
            b"good"
        );
        assert_eq!(
            std::fs::read(directory.join("config.last-good")).expect("last good"),
            b"good",
            "restore must not promote the document that failed to start"
        );
    }

    #[test]
    fn a_core_package_config_resolves_under_the_cores_domain() {
        make_core_package("core-cfg", "{}", false);
        let active = active_config(paths(), "core-cfg").expect("core config");
        assert!(
            active.starts_with(&paths().cores_dir),
            "config must live beside the core package: {}",
            active.display()
        );
        replace_config_from(
            paths(),
            "core-cfg",
            ConfigSource::Text(b"{\"servers\":[]}".to_vec()),
        )
        .expect("write core config");
        assert_eq!(
            std::fs::read(active_config(paths(), "core-cfg").expect("config")).expect("read"),
            b"{\"servers\":[]}"
        );
        assert_eq!(
            config_template(paths(), "core-cfg").expect("template").0,
            b"{}"
        );
    }

    #[test]
    fn a_core_package_config_check_runs_from_the_cores_domain() {
        make_core_package("core-checked", "good", true);
        replace_config_from(
            paths(),
            "core-checked",
            ConfigSource::Text(b"good".to_vec()),
        )
        .expect("good core config");
        let error =
            replace_config_from(paths(), "core-checked", ConfigSource::Text(b"bad".to_vec()))
                .expect_err("bad core config");
        assert!(error.detail().contains("配置校验未通过"), "{error}");
        assert_eq!(
            std::fs::read(active_config(paths(), "core-checked").expect("active")).expect("read"),
            b"good"
        );
    }

    #[test]
    fn replace_config_writes_last_good_and_checks_candidates() {
        make_plugin("plain", "old", false);
        let active = active_config(paths(), "plain").expect("active");
        assert_eq!(std::fs::read(&active).expect("read"), b"old");
        replace_config(paths(), "plain", b"new", false).expect("replace");
        assert_eq!(std::fs::read(&active).expect("read"), b"new");
        assert_eq!(
            std::fs::read(plugin_dir(paths(), "plain").join("config.last-good"))
                .expect("last-good"),
            b"old"
        );
    }

    #[test]
    fn config_check_rejects_a_bad_candidate_and_keeps_the_active_one() {
        make_plugin("checked", "old", true);
        replace_config(paths(), "checked", b"good config", true).expect("good");
        let error = replace_config(paths(), "checked", b"bad config", true).expect_err("bad");
        assert!(error.detail().contains("配置校验未通过"), "{error}");
        assert_eq!(error.problem, Problem::Conflict);
        assert_eq!(
            std::fs::read(active_config(paths(), "checked").expect("active")).expect("read"),
            b"good config"
        );
    }

    #[test]
    fn replace_config_from_resolves_text_file_and_reset() {
        make_plugin("sources", "templated", false);
        let active = active_config(paths(), "sources").expect("active");

        let written =
            replace_config_from(paths(), "sources", ConfigSource::Text(b"inline".to_vec()))
                .expect("text");
        assert_eq!(written, b"inline");
        assert_eq!(std::fs::read(&active).expect("read"), b"inline");

        std::fs::create_dir_all(&paths().temp_dir).expect("temp dir");
        let source = paths().temp_dir.join("config-source");
        std::fs::write(&source, b"from file").expect("write source");
        replace_config_from(paths(), "sources", ConfigSource::File(source)).expect("file");
        assert_eq!(std::fs::read(&active).expect("read"), b"from file");

        replace_config_from(paths(), "sources", ConfigSource::Reset).expect("reset");
        assert_eq!(std::fs::read(&active).expect("read"), b"templated");
    }

    #[test]
    fn a_config_refusal_carries_its_status_family() {
        make_plugin("families", "old", false);

        let error =
            replace_config(paths(), "no-such-plugin", b"x", false).expect_err("unknown plugin");
        assert_eq!(error.problem, Problem::UnknownPlugin);

        let oversized = vec![b'x'; 1024 * 1024 + 1];
        let error = replace_config(paths(), "families", &oversized, false).expect_err("too large");
        assert_eq!(error.problem, Problem::TooLarge);
    }
}
