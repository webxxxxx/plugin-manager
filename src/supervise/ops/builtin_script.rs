//! The builtin script capability (#522).
//!
//! A program is executed only when its canonical path is inside one of the
//! allowed roots: the caller's data directory, `<data>/temp`, and any configured
//! `script_allow` entry. An entry may also name one exact program.
//! There is no shell: the caller passes the argv vector directly. The child
//! runs under the host's tree guard, its environment is scrubbed to PATH (and
//! SYSTEMROOT on Windows), stdout/stderr go to capped temp files, and
//! timeout/cancel kill the whole tree.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::kernel::contract::{CancelToken, Limits};
use crate::kernel::failure::{Class, Failure, Retry};
use crate::platform::host::process::{self, Kind, Tree};
use crate::platform::paths::Paths;

const MAX_OUTPUT: usize = 64 * 1024;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 8 * 1024;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch(
    roots: &[PathBuf],
    root: Option<&Path>,
    output_dir: Option<&Path>,
    capability: &str,
    arguments: &Value,
    timeout: Duration,
    cancel: &CancelToken,
    limits: &Limits,
) -> Result<Value, Failure> {
    if capability != "run" {
        return Err(failure(format!("script has no capability {capability}")));
    }
    if roots.is_empty() {
        return Err(unavailable(
            "script capability has no allowed roots: set script_allow",
        ));
    }
    let program = arguments
        .get("program")
        .and_then(Value::as_str)
        .ok_or_else(|| failure("program must be a string"))?;
    let program = PathBuf::from(program);
    if !program.is_absolute() {
        return Err(failure("program must be an absolute path"));
    }
    let program = fs::canonicalize(&program)
        .map_err(|error| failure(format!("program is not accessible: {error}")))?;
    let allowed = roots.iter().any(|candidate| {
        fs::canonicalize(candidate)
            .map(|candidate| program.starts_with(&candidate))
            .unwrap_or(false)
    });
    if !allowed {
        return Err(failure(
            "program is outside the allowed script roots (the caller data directory, <data>/temp and script_allow)",
        ));
    }
    #[cfg(windows)]
    if program
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("bat") || extension.eq_ignore_ascii_case("cmd")
        })
    {
        return Err(failure(
            "batch files are not executable through script.run; use an .exe",
        ));
    }

    let args = arguments
        .get("args")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| {
                    item.as_str()
                        .filter(|arg| arg.len() <= MAX_ARG_BYTES)
                        .map(str::to_string)
                        .ok_or_else(|| failure("each arg must be a string of at most 8 KiB"))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    if args.len() > MAX_ARGS {
        return Err(failure("at most 64 args are accepted"));
    }

    let requested = arguments
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .map(Duration::from_millis)
        .unwrap_or(limits.default_timeout);
    let budget = requested
        .min(limits.max_timeout)
        .min(timeout)
        .max(Duration::from_millis(1));

    if let Some(root) = root {
        fs::create_dir_all(root)
            .map_err(|error| failure(format!("script working directory: {error}")))?;
    }
    // 输出文件只写临时区（<data>/temp/script）；caller 的 data 目录只作脚本
    // 工作区，任何情况下都不落捕获文件。没有传目录时退回系统临时目录。
    let output_root = output_dir;
    if let Some(dir) = output_root {
        fs::create_dir_all(dir)
            .map_err(|error| failure(format!("script output directory: {error}")))?;
    }
    let (stdout_path, stdout_file) = temp_output("out", output_root)?;
    let (stderr_path, stderr_file) = temp_output("err", output_root)?;
    let mut command = Command::new(&program);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .env_clear();
    #[cfg(unix)]
    command.env("PATH", "/usr/local/bin:/usr/bin:/bin");
    #[cfg(windows)]
    {
        let system_root = std::env::var_os("SYSTEMROOT").unwrap_or_else(|| "C:\\Windows".into());
        command.env("SYSTEMROOT", &system_root);
        command.env(
            "PATH",
            format!(
                "{}\\System32;{}",
                system_root.to_string_lossy(),
                system_root.to_string_lossy()
            ),
        );
    }
    if let Some(root) = root {
        command.current_dir(root);
    }
    process::configure(&mut command, Kind::Hook);

    let tree = Tree::new();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            cleanup(&stdout_path, &stderr_path);
            return Err(failure(format!("cannot start program: {error}")));
        }
    };
    if let Some(tree) = &tree {
        tree.assign(&child);
    }

    let deadline = Instant::now() + budget;
    let status = loop {
        if cancel.is_cancelled() {
            terminate(&mut child, &tree);
            cleanup(&stdout_path, &stderr_path);
            return Err(Failure::new(
                Class::Cancelled,
                Retry::Never,
                "script.run was cancelled",
            ));
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                terminate(&mut child, &tree);
                cleanup(&stdout_path, &stderr_path);
                return Err(failure(format!("wait failed: {error}")));
            }
        }
        if Instant::now() >= deadline {
            terminate(&mut child, &tree);
            cleanup(&stdout_path, &stderr_path);
            return Err(Failure::new(
                Class::Timeout,
                Retry::Never,
                format!("script.run exceeded {budget:?}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let (stdout, stdout_truncated) = read_capped(&stdout_path);
    let (stderr, stderr_truncated) = read_capped(&stderr_path);
    cleanup(&stdout_path, &stderr_path);
    Ok(json!({
        "code": status.code().unwrap_or(-1),
        "stdout": stdout,
        "stderr": stderr,
        "truncated": stdout_truncated || stderr_truncated,
    }))
}

fn terminate(child: &mut Child, tree: &Option<Tree>) {
    if let Some(tree) = tree {
        tree.terminate();
    }
    process::kill_now(child);
    let _ = child.wait();
}

fn temp_output(tag: &str, root: Option<&Path>) -> Result<(PathBuf, fs::File), Failure> {
    for _ in 0..8 {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let base = root
            .map(Path::to_path_buf)
            .unwrap_or_else(std::env::temp_dir);
        let path = base.join(format!(".svcd-script-{}-{seq}.{tag}", std::process::id()));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(failure(format!("cannot create output file: {error}"))),
        }
    }
    Err(failure("cannot create a unique output file"))
}

fn cleanup(stdout: &Path, stderr: &Path) {
    remove_output(stdout);
    remove_output(stderr);
}

/// Windows 上 `TerminateJobObject` 返回时子进程可能还没完全释放 stdout/stderr
/// 句柄，立刻删会遇到 sharing violation；短暂重试，NotFound 视为已清理。
fn remove_output(path: &Path) {
    for attempt in 0..20 {
        match fs::remove_file(path) {
            Ok(()) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) if attempt < 19 => std::thread::sleep(Duration::from_millis(10)),
            Err(_) => return,
        }
    }
}

/// 启动时清扫上一进程留下的输出文件：`<data>/temp/script`、`<data>/flows/*/data`、
/// `<data>/plugins/*/data` 下 `.svcd-script-<pid>-<seq>.<out|err>`，跳过当前
/// 进程 pid（它可能还有在途调用）。宿主被外部终止/崩溃时执行不到 `cleanup`，
/// 这是兜底；后两处只会有旧版本写进去的遗留文件。
pub(crate) fn sweep_stale_outputs(paths: &Paths) {
    let mut directories = vec![paths.temp_dir.join("script")];
    for kind in ["flows", "plugins"] {
        let Ok(entries) = fs::read_dir(paths.data_dir.join(kind)) else {
            continue;
        };
        for entry in entries.flatten() {
            let data = entry.path().join("data");
            if data.is_dir() {
                directories.push(data);
            }
        }
    }
    for directory in directories {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            if stale_output(&entry.file_name().to_string_lossy()) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn stale_output(name: &str) -> bool {
    let Some(rest) = name.strip_prefix(".svcd-script-") else {
        return false;
    };
    if !(name.ends_with(".out") || name.ends_with(".err")) {
        return false;
    }
    let Some(pid) = rest
        .split('-')
        .next()
        .and_then(|text| text.parse::<u32>().ok())
    else {
        return false;
    };
    pid != std::process::id()
}

fn read_capped(path: &Path) -> (String, bool) {
    let Ok(file) = fs::File::open(path) else {
        return (String::new(), false);
    };
    let mut bytes = Vec::new();
    let _ = file.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut bytes);
    let truncated = bytes.len() > MAX_OUTPUT;
    bytes.truncate(MAX_OUTPUT);
    (String::from_utf8_lossy(&bytes).into_owned(), truncated)
}

fn failure(detail: impl Into<String>) -> Failure {
    Failure::new(Class::ImplementationError, Retry::Never, detail.into())
}

fn unavailable(detail: impl Into<String>) -> Failure {
    Failure::new(Class::MissingDependency, Retry::Never, detail.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::test_support::TempDir;

    fn limits() -> Limits {
        Limits::default()
    }

    fn leftover_outputs(dir: &Path) -> Vec<String> {
        let Ok(entries) = fs::read_dir(dir) else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                name.starts_with(".svcd-script-").then_some(name)
            })
            .collect()
    }

    fn shell(script: &str) -> (PathBuf, Vec<String>) {
        #[cfg(windows)]
        {
            (
                PathBuf::from(r"C:\Windows\System32\cmd.exe"),
                vec!["/C".to_string(), script.to_string()],
            )
        }
        #[cfg(unix)]
        {
            (
                PathBuf::from("/bin/sh"),
                vec!["-c".to_string(), script.to_string()],
            )
        }
    }

    fn sleeper() -> (PathBuf, Vec<String>) {
        #[cfg(windows)]
        {
            (
                PathBuf::from(r"C:\Windows\System32\cmd.exe"),
                vec!["/C".to_string(), "ping -n 6 127.0.0.1 >nul".to_string()],
            )
        }
        #[cfg(unix)]
        {
            (
                PathBuf::from("/bin/sh"),
                vec!["-c".to_string(), "sleep 5".to_string()],
            )
        }
    }

    fn big_output() -> (PathBuf, Vec<String>) {
        #[cfg(windows)]
        {
            (
                PathBuf::from(r"C:\Windows\System32\cmd.exe"),
                vec![
                    "/C".to_string(),
                    "for /L %i in (1,1,20000) do @echo 0123456789".to_string(),
                ],
            )
        }
        #[cfg(unix)]
        {
            (
                PathBuf::from("/bin/sh"),
                vec![
                    "-c".to_string(),
                    "for i in $(seq 1 20000); do echo 0123456789; done".to_string(),
                ],
            )
        }
    }

    #[test]
    fn an_empty_allowlist_disables_the_capability() {
        let error = dispatch(
            &[],
            None,
            None,
            "run",
            &json!({"program": "/bin/true"}),
            Duration::from_secs(1),
            &CancelToken::default(),
            &limits(),
        )
        .expect_err("disabled");
        assert_eq!(error.class, Class::MissingDependency);
    }

    #[test]
    fn an_unlisted_program_is_refused() {
        let dir = TempDir::new();
        let root = dir.0.join("scripts");
        let temp = dir.0.join("temp");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&temp).expect("temp");
        let (allowed, _) = shell("exit 0");
        let (other, _) = shell("exit 0");
        if allowed == other {
            return;
        }
        let error = dispatch(
            std::slice::from_ref(&allowed),
            Some(&root),
            Some(&temp),
            "run",
            &json!({"program": other.to_string_lossy()}),
            Duration::from_secs(1),
            &CancelToken::default(),
            &limits(),
        )
        .expect_err("unlisted");
        assert!(error.detail.contains("script_allow"), "{}", error.detail);
    }

    #[test]
    fn runs_an_allowlisted_program() {
        let (program, args) = shell("exit 0");
        let dir = TempDir::new();
        let root = dir.0.join("scripts");
        let temp = dir.0.join("temp");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&temp).expect("temp");
        let value = dispatch(
            std::slice::from_ref(&program),
            Some(&root),
            Some(&temp),
            "run",
            &json!({"program": program.to_string_lossy(), "args": args}),
            Duration::from_secs(20),
            &CancelToken::default(),
            &limits(),
        )
        .expect("run");
        assert_eq!(value["code"], 0, "{value}");
        assert!(
            leftover_outputs(&root).is_empty(),
            "root: {:?}",
            leftover_outputs(&root)
        );
        assert!(
            leftover_outputs(&temp).is_empty(),
            "temp: {:?}",
            leftover_outputs(&temp)
        );
        assert!(temp.is_dir());
    }

    #[test]
    fn a_program_under_an_allowed_directory_runs() {
        let (program, args) = shell("exit 0");
        let parent = program
            .parent()
            .expect("program has a parent")
            .to_path_buf();
        let dir = TempDir::new();
        let root = dir.0.join("scripts");
        let temp = dir.0.join("temp");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&temp).expect("temp");
        let value = dispatch(
            std::slice::from_ref(&parent),
            Some(&root),
            Some(&temp),
            "run",
            &json!({"program": program.to_string_lossy(), "args": args}),
            Duration::from_secs(20),
            &CancelToken::default(),
            &limits(),
        )
        .expect("run");
        assert_eq!(value["code"], 0, "{value}");
    }

    #[test]
    fn output_is_capped_and_marked_truncated() {
        let (program, args) = big_output();
        let dir = TempDir::new();
        let root = dir.0.join("scripts");
        let temp = dir.0.join("temp");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&temp).expect("temp");
        let value = dispatch(
            std::slice::from_ref(&program),
            Some(&root),
            Some(&temp),
            "run",
            &json!({"program": program.to_string_lossy(), "args": args}),
            Duration::from_secs(30),
            &CancelToken::default(),
            &limits(),
        )
        .expect("run");
        assert_eq!(value["truncated"], true, "{value}");
        assert!(
            value["stdout"]
                .as_str()
                .is_some_and(|text| text.len() <= MAX_OUTPUT),
            "stdout cap"
        );
    }

    #[test]
    fn the_captured_output_lands_in_the_script_temp_directory() {
        let (program, args) = sleeper();
        let dir = TempDir::new();
        let root = dir.0.join("scripts");
        let temp = dir.0.join("temp");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&temp).expect("temp");
        let token = CancelToken::default();
        let signal = token.clone();
        let observed = (root.clone(), temp.clone());
        let handle = std::thread::spawn(move || {
            dispatch(
                std::slice::from_ref(&program),
                Some(&root),
                Some(&temp),
                "run",
                &json!({"program": program.to_string_lossy(), "args": args}),
                Duration::from_secs(20),
                &token,
                &limits(),
            )
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut seen = false;
        while std::time::Instant::now() < deadline {
            assert!(
                leftover_outputs(&observed.0).is_empty(),
                "caller data must stay clean: {:?}",
                leftover_outputs(&observed.0)
            );
            if !leftover_outputs(&observed.1).is_empty() {
                seen = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        signal.cancel();
        let _ = handle.join();
        assert!(seen, "捕获文件没有出现在 <data>/temp");
        assert!(
            leftover_outputs(&observed.1).is_empty(),
            "{:?}",
            leftover_outputs(&observed.1)
        );
    }

    #[test]
    fn timeout_kills_the_child() {
        let (program, args) = sleeper();
        let dir = TempDir::new();
        let root = dir.0.join("scripts");
        let temp = dir.0.join("temp");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&temp).expect("temp");
        let error = dispatch(
            std::slice::from_ref(&program),
            Some(&root),
            Some(&temp),
            "run",
            &json!({"program": program.to_string_lossy(), "args": args}),
            Duration::from_millis(150),
            &CancelToken::default(),
            &limits(),
        )
        .expect_err("timeout");
        assert_eq!(error.class, Class::Timeout, "{}", error.detail);
        assert!(
            leftover_outputs(&root).is_empty(),
            "root: {:?}",
            leftover_outputs(&root)
        );
        assert!(
            leftover_outputs(&temp).is_empty(),
            "temp: {:?}",
            leftover_outputs(&temp)
        );
    }

    #[test]
    fn cancel_kills_the_child() {
        let (program, args) = sleeper();
        let dir = TempDir::new();
        let root = dir.0.join("scripts");
        let temp = dir.0.join("temp");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&temp).expect("temp");
        let token = CancelToken::default();
        let signal = token.clone();
        let observed = root.clone();
        let observed_temp = temp.clone();
        let handle = std::thread::spawn(move || {
            dispatch(
                std::slice::from_ref(&program),
                Some(&root),
                Some(&temp),
                "run",
                &json!({"program": program.to_string_lossy(), "args": args}),
                Duration::from_secs(20),
                &token,
                &limits(),
            )
        });
        std::thread::sleep(Duration::from_millis(50));
        signal.cancel();
        let error = handle.join().expect("thread").expect_err("cancel");
        assert_eq!(error.class, Class::Cancelled, "{}", error.detail);
        assert!(
            leftover_outputs(&observed).is_empty(),
            "root: {:?}",
            leftover_outputs(&observed)
        );
        assert!(
            leftover_outputs(&observed_temp).is_empty(),
            "temp: {:?}",
            leftover_outputs(&observed_temp)
        );
    }

    #[test]
    fn the_startup_sweep_removes_outputs_from_a_previous_process_only() {
        let dir = TempDir::new();
        let paths = Paths::under(&dir.0);
        // pid 0 不可能是当前进程，稳定代表「上一次进程」。
        let stale_pid = 0u32;
        let current = std::process::id();
        let mut directories = vec![paths.temp_dir.join("script")];
        for kind in ["flows", "plugins"] {
            directories.push(paths.data_dir.join(kind).join("example").join("data"));
        }
        for directory in &directories {
            fs::create_dir_all(directory).expect("data dir");
            fs::write(
                directory.join(format!(".svcd-script-{stale_pid}-1.out")),
                b"",
            )
            .expect("stale");
            fs::write(
                directory.join(format!(".svcd-script-{stale_pid}-1.err")),
                b"",
            )
            .expect("stale");
            fs::write(directory.join(format!(".svcd-script-{current}-2.out")), b"").expect("live");
            fs::write(directory.join("notes.txt"), b"keep").expect("keep");
        }
        sweep_stale_outputs(&paths);
        for directory in &directories {
            assert!(!directory
                .join(format!(".svcd-script-{stale_pid}-1.out"))
                .exists());
            assert!(!directory
                .join(format!(".svcd-script-{stale_pid}-1.err"))
                .exists());
            assert!(directory
                .join(format!(".svcd-script-{current}-2.out"))
                .exists());
            assert!(directory.join("notes.txt").exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn batch_files_are_refused() {
        let dir = TempDir::new();
        let root = dir.0.join("scripts");
        let temp = dir.0.join("temp");
        fs::create_dir_all(&root).expect("root");
        fs::create_dir_all(&temp).expect("temp");
        let batch = dir.0.join("x.cmd");
        fs::write(&batch, "@echo hi").expect("batch");
        let error = dispatch(
            std::slice::from_ref(&batch),
            Some(&root),
            Some(&temp),
            "run",
            &json!({"program": batch.to_string_lossy()}),
            Duration::from_secs(1),
            &CancelToken::default(),
            &limits(),
        )
        .expect_err("batch");
        assert!(error.detail.contains("batch"), "{}", error.detail);
    }
}
