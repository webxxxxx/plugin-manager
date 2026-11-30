//! Bounded retry for the two file operations an upgrade still performs on the
//! installed tree: parking it aside when a version name is reused, and deleting
//! it when the plan needs its bytes back.
//!
//! A process that is still exiting keeps the directory open for a moment: on
//! Windows a tree whose executable is still mapped cannot be renamed or removed
//! (ERROR_ACCESS_DENIED, a sharing violation, or a lock violation), and on Unix
//! unlinking a running executable is refused with ETXTBSY. The stop protocol
//! waits for the process it spawned, not for every process the plugin spawned
//! in turn, so those milliseconds are a race the install has to absorb instead
//! of failing the upgrade the operator just asked for (#389).

use std::fs;
use std::io;
use std::path::Path;

/// How long one lock-sensitive operation waits before it gives up: five
/// attempts, about three quarters of a second in total.
const BACKOFF_MS: &[u64] = &[0, 50, 100, 200, 400];

/// Run `op`, retrying while the filesystem reports a transient lock.
pub(super) fn retry_locked<T>(mut op: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_with(BACKOFF_MS, &mut op)
}

/// Delete a tree a stopping process may still hold open; a tree that is already
/// gone counts as deleted.
pub(super) fn remove_locked(path: &Path) -> io::Result<()> {
    retry_locked(|| match fs::remove_dir_all(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    })
}

/// The retry loop with an injectable backoff, so tests do not sleep.
fn retry_with<T>(backoff_ms: &[u64], op: &mut dyn FnMut() -> io::Result<T>) -> io::Result<T> {
    debug_assert!(!backoff_ms.is_empty(), "a retry needs one attempt");
    let mut attempt = 0;
    loop {
        if backoff_ms[attempt] > 0 {
            std::thread::sleep(std::time::Duration::from_millis(backoff_ms[attempt]));
        }
        match op() {
            Ok(value) => return Ok(value),
            Err(error) if is_lock(&error) && attempt + 1 < backoff_ms.len() => attempt += 1,
            Err(error) => return Err(error),
        }
    }
}

/// Is this the error a process that is still exiting produces?
fn is_lock(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        // 5 ACCESS_DENIED (directory rename), 32 SHARING_VIOLATION (mapped
        // image), 33 LOCK_VIOLATION.
        matches!(error.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(unix)]
    {
        matches!(error.raw_os_error(), Some(libc::ETXTBSY))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = error;
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The raw error a stopping process produces on this platform.
    fn locked() -> io::Error {
        #[cfg(windows)]
        {
            io::Error::from_raw_os_error(32)
        }
        #[cfg(unix)]
        {
            io::Error::from_raw_os_error(libc::ETXTBSY)
        }
        #[cfg(not(any(unix, windows)))]
        {
            io::Error::new(io::ErrorKind::PermissionDenied, "locked")
        }
    }

    #[test]
    fn a_short_lock_is_retried_until_it_clears() {
        let mut attempts = 0;
        let value = retry_with(&[0, 0, 0, 0], &mut || {
            attempts += 1;
            if attempts < 3 {
                Err(locked())
            } else {
                Ok(7)
            }
        })
        .expect("the third attempt wins");
        assert_eq!(value, 7);
        assert_eq!(attempts, 3);
    }

    #[test]
    fn a_lock_that_never_clears_reports_the_last_error() {
        let mut attempts = 0;
        let error = retry_with::<()>(&[0, 0], &mut || {
            attempts += 1;
            Err(locked())
        })
        .expect_err("still locked after the last attempt");
        assert_eq!(attempts, 2);
        assert!(is_lock(&error));
    }

    #[test]
    fn any_other_error_is_not_retried() {
        let mut attempts = 0;
        let error = retry_with::<()>(&[0, 0, 0], &mut || {
            attempts += 1;
            Err(io::Error::new(io::ErrorKind::NotFound, "gone"))
        })
        .expect_err("not a lock");
        assert_eq!(attempts, 1);
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn a_directory_that_is_already_gone_counts_as_removed() {
        let root = crate::platform::test_support::temp_dir()
            .join(format!("svcd-remove-locked-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp dir");
        remove_locked(&root).expect("missing tree is not an error");
        assert!(!root.exists());
    }
}
