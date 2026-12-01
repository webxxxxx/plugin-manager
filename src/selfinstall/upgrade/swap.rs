//! Installing the archive's binaries: staging, the Windows self-replace, and the
//! images an earlier self-replace moved aside (#264, #440).
//!
//! `install_files` is the only entry point. A running image cannot be
//! overwritten but can be renamed, so the swap is "move the old file aside,
//! then move the new one in" on Windows and a plain rename everywhere else;
//! that rule lives here once, next to the leftovers it can create.

use std::fs;
use std::path::Path;

use super::super::execute::install_alias;
use super::executable_names;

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
    stage_file(&source, &staged)?;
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
        if from.is_file() && !shares_inode_with(&from, &source) {
            let staged = dir.join(format!("{}.new", name));
            stage_file(&from, &staged)?;
            replace_file(&staged, &path, name)?;
        } else {
            install_alias(&target, &path)
                .map_err(|error| format!("cannot install {}: {}", path.display(), error))?;
        }
        if !path.is_file() {
            return Err(format!("{} did not land at {}", name, path.display()));
        }
    }
    Ok(())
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

#[cfg(windows)]
fn replace_file(staged: &Path, target: &Path, name: &str) -> Result<(), String> {
    // A running image cannot be overwritten but can be renamed; a `.old` file
    // left from an earlier run is removed by `cleanup_old_files` on next start.
    let old = target.with_file_name(format!("{}.old", name));
    let _ = fs::remove_file(&old);
    if target.exists() {
        fs::rename(target, &old).map_err(|error| {
            format!(
                "cannot move the running {} aside: {} (a system service must stop first)",
                name, error
            )
        })?;
    }
    fs::rename(staged, target).map_err(|error| {
        let _ = fs::rename(&old, target);
        format!("cannot install {}: {}", name, error)
    })
}

#[cfg(not(windows))]
fn replace_file(staged: &Path, target: &Path, _name: &str) -> Result<(), String> {
    fs::rename(staged, target)
        .map_err(|error| format!("cannot install {}: {}", target.display(), error))
}

/// Remove `.old` files a previous Windows self-replace left behind. Called once
/// at startup; a lock means the old process is somehow still alive, and the next
/// start tries again.
pub(crate) fn cleanup_old_files() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    for name in executable_names() {
        let _ = fs::remove_file(dir.join(format!("{}.old", name)));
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
    use std::path::Path;

    use super::super::executable_names;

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
}
