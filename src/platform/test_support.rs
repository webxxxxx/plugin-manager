//! Platform-owned test values that need the platform layer.
//!
//! Keeping these here (rather than in a crate-root helper) means a platform
//! module never reaches above its own layer just to find a temp directory.

/// A writable root for tests that write files.
///
/// Unit tests run from `target/<profile>/deps`; a sibling `target/<profile>/tmp`
/// is always writable, while a restricted Windows `%TEMP%` ACL is not. Unix
/// keeps the short system temp because control-channel tests bind Unix domain
/// sockets, whose paths have a hard length limit.
pub(crate) fn temp_dir() -> std::path::PathBuf {
    if !cfg!(windows) {
        return std::env::temp_dir();
    }
    let base = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent()?.parent().map(|dir| dir.join("tmp")))
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&base);
    base
}

/// A unique name under [`temp_dir`] for `prefix`.
///
/// The process id separates two test binaries, the clock separates runs, and
/// the counter separates two tests that start in the same nanosecond — the
/// last one is what keeps parallel tests off each other's files.
pub(crate) fn temp_name(prefix: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    temp_dir().join(format!(
        "svcd-{}-{}-{}-{}",
        prefix,
        std::process::id(),
        nanos,
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

/// A leader in its own process group with one child that has already left that
/// group with `setsid`, plus the snapshot that found it.
///
/// The child writes a readiness file after its own `setsid` and before it
/// execs the long sleep. Waiting for that file is the point: a snapshot taken
/// after this call returns can no longer catch the child between `fork` and
/// `setsid`, where the leader's group signal would kill it as if it had never
/// left (#507). The marker is removed before returning; a failed wait tears the
/// leader and its child down before panicking.
#[cfg(target_os = "linux")]
#[allow(
    clippy::zombie_processes,
    reason = "the child is returned to the caller, which waits it; the failure paths reap it through tear_down"
)]
pub(crate) fn escaped_leader() -> (
    std::process::Child,
    Vec<crate::platform::host::process::Descendant>,
) {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let ready = temp_name("setsid-ready");
    // Capture the leader's stderr in a file rather than a pipe: the pipe is
    // only read on failure, and the stdio seam owns pipes (#523 unblocks the
    // dep-lint V5 check that #507 regressed).
    let stderr_path = temp_name("setsid-stderr");
    let stderr_file = std::fs::File::create(&stderr_path).expect("stderr file");
    let mut leader = Command::new("sh")
        .arg("-c")
        .arg(
            "setsid sh -c 'echo ready > \"$SVCD_TEST_READY\"; exec sleep 30' \
             >/dev/null 2>&1 & wait",
        )
        // Its own group, like a supervised service: the group signal has to
        // reach the leader and miss the child that left that group.
        .process_group(0)
        .env("SVCD_TEST_READY", &ready)
        .stdout(Stdio::null())
        .stderr(Stdio::from(stderr_file))
        .spawn()
        .expect("spawn the leader");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !ready.exists() {
        if std::time::Instant::now() >= deadline {
            let stderr = tear_down(&mut leader, &ready, &stderr_path);
            panic!("the escaped child never left the leader group: {stderr}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let _ = std::fs::remove_file(&ready);
    let pid = leader.id();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        let snapshot = crate::platform::host::process::descendants(pid);
        if !snapshot.is_empty() {
            let _ = std::fs::remove_file(&stderr_path);
            return (leader, snapshot);
        }
        if std::time::Instant::now() >= deadline {
            let stderr = tear_down(&mut leader, &ready, &stderr_path);
            panic!("the escaped child is not under the leader: {stderr}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// Best-effort cleanup for a failed [`escaped_leader`]: kill the leader's group
/// and any child still under it, reap it, drop the marker, and return what the
/// leader wrote to stderr.
#[cfg(target_os = "linux")]
fn tear_down(
    leader: &mut std::process::Child,
    ready: &std::path::Path,
    stderr_path: &std::path::Path,
) -> String {
    use std::io::Read;

    let snapshot = crate::platform::host::process::descendants(leader.id());
    crate::platform::host::process::kill_now(leader);
    crate::platform::host::process::kill_descendants(&snapshot);
    let _ = leader.wait();
    let _ = std::fs::remove_file(ready);
    let mut stderr = String::new();
    if let Ok(mut file) = std::fs::File::open(stderr_path) {
        let _ = file.read_to_string(&mut stderr);
    }
    let _ = std::fs::remove_file(stderr_path);
    let stderr = stderr.trim();
    if stderr.is_empty() {
        "no stderr".to_string()
    } else {
        stderr.to_string()
    }
}

/// A directory set under `root` whose plugin roots are exactly `roots`.
///
/// `Paths::under` derives the other names; creating `data_dir` is what the
/// install and location tests need before they can write an index (#326).
pub(crate) fn paths_with_roots(
    root: &std::path::Path,
    roots: Vec<std::path::PathBuf>,
) -> crate::platform::paths::Paths {
    let mut paths = crate::platform::paths::Paths::under(root);
    paths.plugin_roots = roots;
    std::fs::create_dir_all(&paths.data_dir).expect("data dir");
    paths
}

/// A `Config` on a fresh tree named with `tag`, using default settings.
///
/// The tree is deliberately not created: the tests that need files create the
/// directories they touch, and nothing here reads the process environment.
pub(crate) fn config(tag: &str) -> std::sync::Arc<crate::platform::config::Config> {
    let root = temp_name(tag);
    std::sync::Arc::new(crate::platform::config::Config::with_paths(
        crate::platform::settings::Settings::default(),
        None,
        crate::platform::paths::Paths::under(&root),
    ))
}

/// A unique directory removed on drop. `prefix` names the test module so a
/// leaked directory still tells you where it came from.
pub(crate) struct TempDir(pub(crate) std::path::PathBuf);

impl TempDir {
    pub(crate) fn new() -> Self {
        Self::with_prefix("test")
    }

    pub(crate) fn with_prefix(prefix: &str) -> Self {
        let path = temp_name(prefix);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir(path)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The one test `Limits` value: every module's wrapper delegates here so a
/// change to the test profile cannot drift between suites.
pub(crate) fn limits() -> std::sync::Arc<crate::platform::limits::Limits> {
    std::sync::Arc::new(crate::platform::limits::test_default())
}

/// A unique directory set for one test module. `prefix` keeps concurrent test
/// binaries from sharing a tree under the same temp root.
pub(crate) fn paths(prefix: &str) -> crate::platform::paths::Paths {
    crate::platform::paths::Paths::under(&temp_name(prefix))
}
