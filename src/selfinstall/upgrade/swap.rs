//! Installing the archive's binaries: staging, the Windows self-replace, and the
//! images an earlier self-replace moved aside (#264, #440).
//!
//! `install_files` is the only entry point. A running image cannot be
//! overwritten but can be renamed, so the swap is "move the old file aside,
//! then move the new one in" on Windows and a plain rename everywhere else;
//! that rule lives here once, next to the leftovers it can create.

use std::fs;
use std::path::Path;
#[cfg(windows)]
use std::path::PathBuf;

#[cfg(not(windows))]
use super::super::execute::install_alias;
use crate::selfinstall::plan::executable_names;

pub(super) fn install_files(dir: &Path, unpacked: &Path) -> Result<(), String> {
    let names = executable_names();
    let binary = &names[0];
    let source = unpacked.join(binary);
    if !source.is_file() {
        return Err(format!("{} is missing from the archive", binary));
    }
    let target = dir.join(binary);
    // Stage the main binary once and let the aliases share it: staging all four
    // names cost four binaries — 5.7 MB of a 30 MB `/data` (#304).
    let staged = dir.join(format!("{}.new", binary));
    stage_main(&source, &staged)?;
    replace_file(&staged, &target, binary)?;
    if !target.is_file() {
        return Err(format!("{} did not land at {}", binary, target.display()));
    }
    for name in &names[1..] {
        let path = dir.join(name);
        let from = unpacked.join(name);
        // A release ships the aliases as hard links to `svcd`; an archive that
        // expanded them carries independent files, installed as they are. An
        // archive with no alias still installs, every alias a link to `svcd`.
        let shipped = (from.is_file() && !shares_inode_with(&from, &source)).then_some(from);
        install_one(dir, &path, name, shipped.as_deref().unwrap_or(&target))?;
        if !path.is_file() {
            return Err(format!("{} did not land at {}", name, path.display()));
        }
    }
    Ok(())
}

/// Install one alias name.
///
/// Unix links it to the main binary, so one copy serves all four names (#304).
/// Windows copies, and stages the copy the way the main binary is staged: a
/// running alias is then moved aside instead of the upgrade dying on "cannot
/// remove" (#440).
#[cfg(not(windows))]
fn install_one(_dir: &Path, path: &Path, _name: &str, source: &Path) -> Result<(), String> {
    install_alias(source, path)
        .map_err(|error| format!("cannot install {}: {}", path.display(), error))
}

#[cfg(windows)]
fn install_one(dir: &Path, path: &Path, name: &str, source: &Path) -> Result<(), String> {
    let staged = dir.join(format!("{}.new", name));
    stage_file(source, &staged)?;
    replace_file(&staged, path, name)
}

/// The main binary can move beside the target when both live on the data
/// filesystem: a device with a few megabytes free cannot afford a second copy
/// (#923). The aliases keep using [`stage_file`], because on Windows a rename
/// would turn an alias into a hard link to the main binary; the installed
/// aliases must stay independent copies there.
fn stage_main(from: &Path, staged: &Path) -> Result<(), String> {
    let _ = fs::remove_file(staged);
    if fs::rename(from, staged).is_ok() {
        return Ok(());
    }
    stage_file(from, staged)
}

/// Copy `from` to a sibling that [`replace_file`] can rename into place.
fn stage_file(from: &Path, staged: &Path) -> Result<(), String> {
    fs::copy(from, staged).map_err(|error| format!("stage {}: {}", staged.display(), error))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(staged, fs::Permissions::from_mode(0o755));
    }
    Ok(())
}

/// Whether `tar` restored `alias` as a hard link to `main`, which is how the
/// release archive ships the three names.
#[cfg(unix)]
fn shares_inode_with(alias: &Path, main: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (fs::metadata(alias), fs::metadata(main)) {
        (Ok(alias), Ok(main)) => alias.dev() == main.dev() && alias.ino() == main.ino(),
        _ => false,
    }
}

/// Windows keeps the aliases as separate files and `install_alias` copies
/// there, so what the archive shipped is what gets installed.
#[cfg(not(unix))]
fn shares_inode_with(_alias: &Path, _main: &Path) -> bool {
    false
}

/// Per-process aside names to try when the plain `.old` is still mapped.
#[cfg(windows)]
const SPARE_ASIDES: u32 = 4;
#[cfg(windows)]
const RENAME_ATTEMPTS: u32 = 3;
#[cfg(windows)]
const RENAME_BACKOFF_MS: u64 = 100;

/// 把 `staged` 放到 `target` 上；Windows 上运行中的映像先改名让开。
///
/// 自升级（#440）和 `--install` 覆盖安装（#899）共用这一份：两边都面对「目标
/// 可能正在被跑」，两套写法迟早会分叉。
#[cfg(windows)]
pub(in crate::selfinstall) fn replace_file(
    staged: &Path,
    target: &Path,
    name: &str,
) -> Result<(), String> {
    if !target.exists() {
        return fs::rename(staged, target)
            .map_err(|error| format!("cannot install {}: {}", name, error));
    }
    // A running image cannot be overwritten but can be renamed. The slot it
    // moves into has to be free: Windows refuses to rename onto a mapped image,
    // and the previous upgrade's image is still mapped by whatever process was
    // running back then — the desktop window, after its daemon restarted (#440).
    let aside = aside(target, name);
    rename_with_retry(target, &aside).map_err(|error| {
        format!(
            "cannot move the running {} aside to {}: {} (close every running svcd window \
             and stop the service, then retry; if it still fails, check the install \
             directory's permissions)",
            name,
            aside.display(),
            error
        )
    })?;
    fs::rename(staged, target).map_err(|error| {
        let _ = fs::rename(&aside, target);
        format!("cannot install {}: {}", name, error)
    })
}

/// A neighbouring name the running image can be renamed into.
///
/// The plain `{name}.old` is preferred, so upgrades do not pile up slots. It is
/// only usable when nothing is mapped there; otherwise a per-process name is
/// used, and [`cleanup_old_files`] sweeps both shapes on a later start.
#[cfg(windows)]
fn aside(target: &Path, name: &str) -> PathBuf {
    let plain = target.with_file_name(format!("{}.old", name));
    let pid = std::process::id();
    let spare = (0..SPARE_ASIDES).map(|slot| {
        target.with_file_name(match slot {
            0 => format!("{}.old-{}", name, pid),
            slot => format!("{}.old-{}-{}", name, pid, slot),
        })
    });
    for candidate in std::iter::once(plain.clone()).chain(spare) {
        // A removal that fails means the file is still there, mapped or held
        // open: renaming onto it would fail the same way.
        if !candidate.exists() || fs::remove_file(&candidate).is_ok() {
            return candidate;
        }
    }
    // Every slot is taken; the rename reports the plain one, with a real path.
    plain
}

/// Windows locks are often transient (the antivirus scanning the new binary,
/// the indexer): a few short retries finish the upgrade instead of reporting a
/// lock the operator cannot see.
#[cfg(windows)]
fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last = None;
    for attempt in 0..RENAME_ATTEMPTS {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = Some(error);
                let backoff = RENAME_BACKOFF_MS * u64::from(attempt + 1);
                std::thread::sleep(std::time::Duration::from_millis(backoff));
            }
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("rename did not run")))
}

#[cfg(not(windows))]
pub(in crate::selfinstall) fn replace_file(
    staged: &Path,
    target: &Path,
    _name: &str,
) -> Result<(), String> {
    fs::rename(staged, target)
        .map_err(|error| format!("cannot install {}: {}", target.display(), error))
}

/// Remove the images a previous Windows self-replace moved aside. Called once
/// at startup; a slot that is still mapped cannot be deleted, so it is left for
/// a later start and never turns into an error. The `.old` names are a Windows
/// artifact, so the sweep is compiled there only.
pub(crate) fn cleanup_old_files() {
    #[cfg(windows)]
    {
        let Ok(exe) = std::env::current_exe() else {
            return;
        };
        let Some(dir) = exe.parent() else {
            return;
        };
        sweep_old_files(dir);
    }
}

/// The sweep itself, on a directory so a test can point it at a temp tree.
#[cfg(windows)]
fn sweep_old_files(dir: &Path) {
    for name in executable_names() {
        let plain = format!("{}.old", name);
        let spare = format!("{}-", plain);
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(file) = file.to_str() else {
                continue;
            };
            if file == plain || file.starts_with(&spare) {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}
/// The release archive's own shape: three names hard-linked to the binary
/// (`tools/package_release.py`), falling back to a copy where links are not
/// available — the fixture both test modules build their archives from.
#[cfg(test)]
pub(super) fn link_or_copy(from: &Path, to: &Path) {
    if fs::hard_link(from, to).is_err() {
        fs::copy(from, to).expect("copy alias");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::selfinstall::plan::executable_names;

    /// #304: the archive ships the aliases as hard links, and an upgrade must
    /// land that shape. Copying every name left four independent binaries
    /// (~5.7 MB on the device's 30 MB `/data`) and no relationship to the
    /// archive at all.
    #[test]
    fn an_upgrade_keeps_the_aliases_sharing_the_binary() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-upgrade");
        let unpacked = temp.path().join("unpacked");
        let dir = temp.path().join("install");
        fs::create_dir_all(&unpacked).expect("unpacked");
        fs::create_dir_all(&dir).expect("install dir");
        let names = executable_names();
        let main = unpacked.join(&names[0]);
        fs::write(&main, b"binary").expect("archive binary");
        for name in &names[1..] {
            link_or_copy(&main, &unpacked.join(name));
        }
        // The tree the previous (copying) upgrade left behind: four names,
        // four copies.
        for name in &names {
            fs::write(dir.join(name), b"old binary").expect("previous install");
        }

        install_files(&dir, &unpacked).expect("install");

        for name in &names {
            let path = dir.join(name);
            assert!(path.is_file(), "{} is missing", path.display());
        }
        // Content written through the main binary shows through an alias only
        // when the two share an inode. Unix links; Windows copies, because a
        // running image cannot lose its last hard link.
        fs::write(dir.join(&names[0]), b"binary+marker").expect("marker");
        let through_alias = fs::read(dir.join(&names[1])).expect("read alias");
        #[cfg(unix)]
        assert_eq!(
            through_alias, b"binary+marker",
            "the alias is a second copy of the binary"
        );
        #[cfg(not(unix))]
        assert_eq!(
            through_alias, b"binary",
            "a copy must not follow the main binary"
        );
    }

    /// Some `tar` implementations expand the archive's hard links. The alias
    /// then carries its own bytes and is installed as shipped — never linked to
    /// a binary it may not match.
    #[test]
    fn an_alias_the_archive_left_unlinked_is_installed_as_shipped() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-upgrade");
        let unpacked = temp.path().join("unpacked");
        let dir = temp.path().join("install");
        fs::create_dir_all(&unpacked).expect("unpacked");
        fs::create_dir_all(&dir).expect("install dir");
        let names = executable_names();
        fs::write(unpacked.join(&names[0]), b"main").expect("archive binary");
        fs::write(unpacked.join(&names[1]), b"own bytes").expect("expanded alias");

        install_files(&dir, &unpacked).expect("install");

        let alias = fs::read(dir.join(&names[1])).expect("read alias");
        assert_eq!(alias, b"own bytes");
        let main = fs::read(dir.join(&names[0])).expect("read main");
        assert_eq!(main, b"main");
    }

    /// The Windows zip ships the binary once and no alias (#427): a zip
    /// cannot carry hard links, so `svcd.exe --install` makes those names
    /// instead. The upgrade path has to accept that archive shape.
    #[test]
    fn an_archive_without_aliases_installs_every_entry_name() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-upgrade");
        let unpacked = temp.path().join("unpacked");
        let dir = temp.path().join("install");
        fs::create_dir_all(&unpacked).expect("unpacked");
        fs::create_dir_all(&dir).expect("install dir");
        let names = executable_names();
        fs::write(unpacked.join(&names[0]), b"binary").expect("archive binary");

        install_files(&dir, &unpacked).expect("install");

        for name in &names {
            let path = dir.join(name);
            assert!(path.is_file(), "{} is missing", path.display());
            assert_eq!(fs::read(&path).expect("read entry"), b"binary");
        }
    }

    /// #440: the second upgrade failed because the first one moved the running
    /// image to `svcd.exe.old`, a desktop window kept that image mapped, and
    /// Windows refuses to rename onto (or delete) a mapped image. The swap has
    /// to find another slot instead of failing the upgrade.
    #[cfg(windows)]
    #[test]
    fn an_aside_slot_a_running_image_still_holds_does_not_block_the_swap() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-swap");
        let dir = temp.path().join("install");
        fs::create_dir_all(&dir).expect("install dir");
        let names = executable_names();
        let target = dir.join(&names[0]);
        fs::write(&target, b"installed").expect("installed binary");
        let taken = dir.join(format!("{}.old", names[0]));
        fs::write(&taken, b"mapped image").expect("aside");
        let _mapped = hold_without_delete(&taken);
        let staged = dir.join(format!("{}.new", names[0]));
        fs::write(&staged, b"new binary").expect("stage");

        replace_file(&staged, &target, &names[0]).expect("a held aside must not fail the upgrade");

        assert_eq!(fs::read(&target).expect("read target"), b"new binary");
        assert_eq!(
            fs::read(&taken).expect("read aside"),
            b"mapped image",
            "the running image is left alone"
        );
        let spare = dir.join(format!("{}.old-{}", names[0], std::process::id()));
        assert!(
            spare.is_file(),
            "the old binary moved to a free slot: {}",
            spare.display()
        );
    }

    /// The plain slot is free again once the process that mapped it is gone:
    /// reusing it is what keeps one upgrade from leaving one slot behind.
    #[cfg(windows)]
    #[test]
    fn a_free_aside_slot_is_reused() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-swap");
        let dir = temp.path().join("install");
        fs::create_dir_all(&dir).expect("install dir");
        let names = executable_names();
        let target = dir.join(&names[0]);
        fs::write(&target, b"installed").expect("installed binary");
        let staged = dir.join(format!("{}.new", names[0]));
        fs::write(&staged, b"new binary").expect("stage");

        replace_file(&staged, &target, &names[0]).expect("swap");

        assert_eq!(fs::read(&target).expect("read target"), b"new binary");
        assert_eq!(
            fs::read(dir.join(format!("{}.old", names[0]))).expect("read aside"),
            b"installed",
            "the replaced binary is kept under the plain name"
        );
        assert!(
            !dir.join(format!("{}.old-{}", names[0], std::process::id()))
                .exists(),
            "a free plain slot is preferred over a per-process one"
        );
    }

    /// Both shapes are the same leftover, and the sweep must not touch the live
    /// binary it sits next to.
    #[cfg(windows)]
    #[test]
    fn the_startup_sweep_removes_every_aside_name() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-swap");
        let dir = temp.path().join("install");
        fs::create_dir_all(&dir).expect("install dir");
        let names = executable_names();
        let plain = dir.join(format!("{}.old", names[0]));
        let spare = dir.join(format!("{}.old-{}-1", names[0], 4242));
        let live = dir.join(&names[0]);
        fs::write(&plain, b"old").expect("plain aside");
        fs::write(&spare, b"old").expect("per-process aside");
        fs::write(&live, b"live").expect("live binary");

        sweep_old_files(&dir);

        assert!(!plain.exists(), "the plain slot is swept");
        assert!(!spare.exists(), "the per-process slot is swept");
        assert!(live.is_file(), "the live binary is never swept");
    }

    /// Hold `path` the way a mapped image is held: readable without
    /// `FILE_SHARE_DELETE`, so Windows refuses to delete or replace it.
    #[cfg(windows)]
    fn hold_without_delete(path: &Path) -> HeldHandle {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, OPEN_EXISTING,
        };

        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        // SAFETY: The pointer is a NUL-terminated string that outlives the call
        // and the remaining arguments are the documented constants.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_READ,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(handle, INVALID_HANDLE_VALUE, "open {}", path.display());
        HeldHandle(handle)
    }

    /// Closes the test's stand-in for a mapped image.
    #[cfg(windows)]
    struct HeldHandle(windows_sys::Win32::Foundation::HANDLE);

    #[cfg(windows)]
    impl Drop for HeldHandle {
        fn drop(&mut self) {
            // SAFETY: The handle was opened by `hold_without_delete` and is
            // closed exactly once, here.
            unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
        }
    }
}
