//! The builtin script capability (#522).
//!
//! A program is executed only when its canonical path is in flow_script_allow.
//! There is no shell: the caller passes the argv vector directly. The child
//! runs under the host's tree guard, its environment is scrubbed to PATH (and
//! SYSTEMROOT on Windows), stdout/stderr are capped, and timeout/cancel kill
//! the whole tree.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::kernel::contract::CancelToken;
use crate::kernel::failure::{Class, Failure, Retry};
use crate::platform::host::process::{self, Kind, Tree};

const MAX_OUTPUT: usize = 64 * 1024;
const MAX_ARGS: usize = 64;
const MAX_ARG_BYTES: usize = 8 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const MAX_TIMEOUT_MS: u64 = 60_000;

pub(crate) fn dispatch(
    allow: &[PathBuf],
    root: Option<&Path>,
    capability: &str,
    arguments: &Value,
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<Value, Failure> {
    if capability != "run" {
        return Err(failure(format!("script has no capability {capability}")));
    }
    if allow.is_empty() {
        return Err(unavailable(
            "script capability is not configured: set flow_script_allow",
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
    let allowed = allow.iter().any(|candidate| {
        fs::canonicalize(candidate)
            .map(|candidate| candidate == program)
            .unwrap_or(false)
    });
    if !allowed {
        return Err(failure("program is not in flow_script_allow"));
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
        .map(|value| value.clamp(1, MAX_TIMEOUT_MS))
        .unwrap_or(DEFAULT_TIMEOUT_MS);
    let budget = Duration::from_millis(requested)
        .min(timeout)
        .max(Duration::from_millis(1));

    let mut command = Command::new(&program);
    command
        .args(&args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    #[cfg(windows)]
    if let Some(system_root) = std::env::var_os("SYSTEMROOT") {
        command.env("SYSTEMROOT", system_root);
    }
    if let Some(root) = root {
        fs::create_dir_all(root)
            .map_err(|error| failure(format!("script working directory: {error}")))?;
        command.current_dir(root);
    }
    process::configure(&mut command, Kind::Hook);

    let tree = Tree::new();
    let mut child = command
        .spawn()
        .map_err(|error| failure(format!("cannot start program: {error}")))?;
    if let Some(tree) = &tree {
        tree.assign(&child);
    }
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| failure("stdout pipe is missing"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| failure("stderr pipe is missing"))?;
    let stdout_reader = std::thread::spawn(move || read_capped(stdout));
    let stderr_reader = std::thread::spawn(move || read_capped(stderr));

    let deadline = Instant::now() + budget;
    let status = loop {
        if cancel.is_cancelled() {
            terminate(&mut child, &tree);
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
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
                let _ = stdout_reader.join();
                let _ = stderr_reader.join();
                return Err(failure(format!("wait failed: {error}")));
            }
        }
        if Instant::now() >= deadline {
            terminate(&mut child, &tree);
            let _ = stdout_reader.join();
            let _ = stderr_reader.join();
            return Err(Failure::new(
                Class::Timeout,
                Retry::Never,
                format!("script.run exceeded {budget:?}"),
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    };

    let (stdout, stdout_truncated) = stdout_reader.join().unwrap_or_default();
    let (stderr, stderr_truncated) = stderr_reader.join().unwrap_or_default();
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
    let _ = child.kill();
    let _ = child.wait();
}

fn read_capped(stream: impl Read) -> (String, bool) {
    let mut bytes = Vec::new();
    let _ = stream.take(MAX_OUTPUT as u64 + 1).read_to_end(&mut bytes);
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

    fn copy_test_binary(dir: &TempDir) -> PathBuf {
        let source = std::env::current_exe().expect("test binary");
        let name = if cfg!(windows) { "prog.exe" } else { "prog" };
        let target = dir.0.join(name);
        fs::copy(&source, &target).expect("copy test binary");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        target
    }

    #[test]
    fn an_empty_allowlist_disables_the_capability() {
        let error = dispatch(
            &[],
            None,
            "run",
            &json!({"program": "/bin/true"}),
            Duration::from_secs(1),
            &CancelToken::default(),
        )
        .expect_err("disabled");
        assert_eq!(error.class, Class::MissingDependency);
    }

    #[test]
    fn an_unlisted_program_is_refused() {
        let dir = TempDir::new();
        let allowed = copy_test_binary(&dir);
        let other = dir.0.join("other");
        fs::copy(&allowed, &other).expect("copy");
        let error = dispatch(
            &[allowed],
            Some(&dir.0),
            "run",
            &json!({"program": other.to_string_lossy()}),
            Duration::from_secs(1),
            &CancelToken::default(),
        )
        .expect_err("unlisted");
        assert!(
            error.detail.contains("flow_script_allow"),
            "{}",
            error.detail
        );
    }

    #[test]
    fn runs_an_allowlisted_program_without_a_shell() {
        #[cfg(windows)]
        let (program, args) = (
            PathBuf::from(r"C:\Windows\System32\cmd.exe"),
            vec!["/C", "exit 0"],
        );
        #[cfg(unix)]
        let (program, args) = (PathBuf::from("/bin/sh"), vec!["-c", "exit 0"]);
        let dir = TempDir::new();
        let value = dispatch(
            std::slice::from_ref(&program),
            Some(&dir.0),
            "run",
            &json!({"program": program.to_string_lossy(), "args": args}),
            Duration::from_secs(20),
            &CancelToken::default(),
        )
        .expect("run");
        assert_eq!(value["code"], 0);
    }

    #[cfg(windows)]
    #[test]
    fn batch_files_are_refused() {
        let dir = TempDir::new();
        let batch = dir.0.join("x.cmd");
        fs::write(&batch, "@echo hi").expect("batch");
        let error = dispatch(
            std::slice::from_ref(&batch),
            Some(&dir.0),
            "run",
            &json!({"program": batch.to_string_lossy()}),
            Duration::from_secs(1),
            &CancelToken::default(),
        )
        .expect_err("batch");
        assert!(error.detail.contains("batch"), "{}", error.detail);
    }
}
