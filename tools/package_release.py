#!/usr/bin/env python3
"""Package one release target.

The core ships as a single multicall binary: `svcd` plus the `svc`, `plugin`
and `mcp` entry names dispatch on argv[0]. A release archive holds it together
with the licence and the config example, under a single top-level directory.

Archives are deterministic (fixed entry metadata, no build timestamp) so the
same binary produces the same bytes on every run.

Unix targets are tar.gz with the aliases stored as hard links: one copy of the
binary serves four names, which is what fits a small `/data` (#304).

The Windows zip ships `svcd.exe` once (#427). A zip cannot express hard links,
so an alias would be a second full copy of the same image; `svcd.exe --install`
creates `svc.exe` / `plugin.exe` / `mcp.exe` in the install tree instead, and
the upgrade path accepts an archive that carries no alias
(`src/selfinstall/upgrade.rs`).

Usage:
    python3 tools/package_release.py --binary target/.../svcd --target <triple> \\
        --version 0.1.0 --extra LICENSE --outdir dist
    python3 tools/package_release.py --check-archive dist --target <triple>
    python3 tools/package_release.py --selftest

Exit codes: 0 = ok, 1 = the archive does not match the target's layout,
2 = bad input or I/O error.
"""
import argparse
import contextlib
import gzip
import hashlib
import io
import os
import re
import shutil
import sys
import tarfile
import tempfile
import zipfile

EPOCH = 315532800  # 1980-01-01T00:00:00Z; zip cannot store an earlier mtime.
TARGET_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]*$")
VERSION_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.+-]*$")
ALIASES = ("svc", "plugin", "mcp")


def fail(message):
    print("error: " + message, file=sys.stderr)
    return 2


def chmod(path, mode):
    try:
        os.chmod(path, mode)
    except OSError:
        pass  # Windows only tracks the read-only bit; the archive carries the mode.


def stage(root, binary, extras, exe):
    """Lay the archive tree out and return the executable entry names."""
    entry = "svcd" + exe
    staged = os.path.join(root, entry)
    shutil.copyfile(binary, staged)
    chmod(staged, 0o755)
    # A zip has no hard links, so a Windows alias would be another full copy of
    # the binary; `svcd.exe --install` creates those names itself (#427).
    aliases = [] if exe else [alias + exe for alias in ALIASES]
    for alias in aliases:
        target = os.path.join(root, alias)
        try:
            os.link(staged, target)
        except OSError:
            shutil.copyfile(staged, target)
        chmod(target, 0o755)
    for path in extras:
        copy = os.path.join(root, os.path.basename(path))
        shutil.copyfile(path, copy)
        chmod(copy, 0o644)
    return {entry, *aliases}


def ordered_names(root, exe):
    """The canonical `svcd` entry first, then the aliases and extras sorted."""
    canonical = "svcd" + exe
    return [canonical] + [name for name in sorted(os.listdir(root)) if name != canonical]


def write_tar(root, archive, top, exec_names, exe):
    def normalize(info):
        info.uid = 0
        info.gid = 0
        info.uname = ""
        info.gname = ""
        info.mtime = EPOCH
        info.mode = 0o755 if os.path.basename(info.name) in exec_names else 0o644
        return info

    with open(archive, "wb") as raw:
        with gzip.GzipFile(fileobj=raw, mode="wb", compresslevel=9, mtime=0, filename="") as gz:
            with tarfile.open(fileobj=gz, mode="w", format=tarfile.GNU_FORMAT) as tar:
                head = tarfile.TarInfo(top)
                head.type = tarfile.DIRTYPE
                head.mode = 0o755
                head.mtime = EPOCH
                head.uid = head.gid = 0
                head.uname = head.gname = ""
                tar.addfile(head)
                for name in ordered_names(root, exe):
                    tar.add(
                        os.path.join(root, name),
                        arcname=top + "/" + name,
                        recursive=False,
                        filter=normalize,
                    )


def write_zip(root, archive, top, exec_names, exe):
    stamp = (1980, 1, 1, 0, 0, 0)
    with zipfile.ZipFile(archive, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        head = zipfile.ZipInfo(top + "/", date_time=stamp)
        head.create_system = 3
        head.external_attr = 0o040755 << 16
        zf.writestr(head, b"")
        for name in ordered_names(root, exe):
            info = zipfile.ZipInfo(top + "/" + name, date_time=stamp)
            info.compress_type = zipfile.ZIP_DEFLATED
            info.create_system = 3
            info.external_attr = (0o100755 if name in exec_names else 0o100644) << 16
            with open(os.path.join(root, name), "rb") as handle:
                zf.writestr(info, handle.read())


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build(binary, target, version, extras, outdir):
    """Write one archive and return its path. `extras` are validated paths."""
    windows = "windows" in target
    exe = ".exe" if windows else ""
    stem = "svcd-{}-{}".format(version, target)
    suffix = ".zip" if windows else ".tar.gz"
    os.makedirs(outdir, exist_ok=True)
    archive = os.path.join(outdir, stem + suffix)
    if os.path.exists(archive):
        os.remove(archive)

    with tempfile.TemporaryDirectory(prefix="svcd-package-") as staging:
        root = os.path.join(staging, stem)
        os.makedirs(root)
        exec_names = stage(root, binary, extras, exe)
        if windows:
            write_zip(root, archive, stem, exec_names, exe)
        else:
            write_tar(root, archive, stem, exec_names, exe)
    return archive


def find_archive(path):
    """The single archive at `path`, which may be a file or a directory."""
    if os.path.isfile(path):
        return path
    if os.path.isdir(path):
        found = [name for name in sorted(os.listdir(path)) if name.endswith((".zip", ".tar.gz"))]
        if len(found) == 1:
            return os.path.join(path, found[0])
    return None


def archive_entries(path):
    """The archive's file entries as [(basename, is_hard_link)]."""
    if path.endswith(".zip"):
        with zipfile.ZipFile(path) as handle:
            return [
                (os.path.basename(info.filename), False)
                for info in handle.infolist()
                if not info.is_dir()
            ]
    with tarfile.open(path, "r:gz") as handle:
        return [
            (os.path.basename(member.name), member.islnk())
            for member in handle.getmembers()
            if not member.isdir()
        ]


def executable_entries(target):
    """The executable entry names a release archive of `target` must hold."""
    if "windows" in target:
        return ["svcd.exe"]
    return ["svcd"] + list(ALIASES)


def layout_problems(entries, target):
    """Why `entries` cannot be a release archive for `target` (empty = it can)."""
    exe = ".exe" if "windows" in target else ""
    names = [name for name, _ in entries]
    linked = dict(entries)
    problems = []
    for name in executable_entries(target):
        if name not in names:
            problems.append("missing entry: " + name)
    for alias in ALIASES:
        name = alias + exe
        if name not in names:
            continue
        if exe:
            problems.append(
                "{} is packed although the Windows archive ships one binary; "
                "`svcd.exe --install` creates it".format(name)
            )
        elif not linked[name]:
            problems.append("{} is not a hard link to svcd".format(name))
    return problems


def verify(archive, target):
    """0 = the archive matches the layout, 1 = it does not, 2 = bad input."""
    found = find_archive(archive)
    if found is None:
        print("error: expected one archive at " + archive, file=sys.stderr)
        return 2
    entries = archive_entries(found)
    print("archive: " + found)
    print("entries: " + ", ".join(name for name, _ in entries))
    problems = layout_problems(entries, target)
    for problem in problems:
        print("error: " + problem, file=sys.stderr)
    if problems:
        print("layout:  wrong for " + target)
        return 1
    print("layout:  ok for " + target)
    return 0


def selftest():
    """Prove the layout rules and that the checker rejects a wrong archive.

    Run by `build.yml`'s preflight, the same place the feature-marker checker
    proves itself: a green package job alone is not evidence that the archive
    shape is right.
    """
    cases = []
    failed = 0
    with tempfile.TemporaryDirectory(prefix="svcd-package-selftest-") as temp:
        binary = os.path.join(temp, "svcd.exe")
        with open(binary, "wb") as handle:
            handle.write(b"MZstub\x00")
        licence = os.path.join(temp, "LICENSE")
        with open(licence, "w", encoding="utf-8") as handle:
            handle.write("MIT\n")

        windows = build(binary, "x86_64-pc-windows-msvc", "0.0.0", [licence], os.path.join(temp, "win"))
        again = build(binary, "x86_64-pc-windows-msvc", "0.0.0", [licence], os.path.join(temp, "again"))
        unix = build(binary, "x86_64-unknown-linux-musl", "0.0.0", [licence], os.path.join(temp, "unix"))

        # `verify` must reject both shapes it exists to catch, not just accept
        # the right one: an alias copy inside the Windows zip, and an alias
        # that is a copy instead of a hard link in the tar.
        alias_copy = os.path.join(temp, "alias-copy.zip")
        with zipfile.ZipFile(alias_copy, "w") as zip_handle:
            for name in ("svcd.exe", "svc.exe"):
                zip_handle.writestr("svcd-0.0.0-x86_64-pc-windows-msvc/" + name, b"MZ")
        expanded = os.path.join(temp, "expanded.tar.gz")
        with tarfile.open(expanded, "w:gz") as tar_handle:
            for name in executable_entries("x86_64-unknown-linux-musl"):
                info = tarfile.TarInfo("svcd-0.0.0-x86_64-unknown-linux-musl/" + name)
                info.size = 2
                tar_handle.addfile(info, io.BytesIO(b"hi"))

        cases = [
            ("windows zip passes the Windows layout", windows, "x86_64-pc-windows-msvc", 0),
            ("unix tar passes the Unix layout", unix, "x86_64-unknown-linux-musl", 0),
            ("windows zip fails the Unix layout", windows, "x86_64-unknown-linux-musl", 1),
            ("unix tar fails the Windows layout", unix, "x86_64-pc-windows-msvc", 1),
            ("a copied alias fails the Unix layout", expanded, "x86_64-unknown-linux-musl", 1),
            ("an alias inside the Windows zip fails", alias_copy, "x86_64-pc-windows-msvc", 1),
            ("a missing archive is a usage error", os.path.join(temp, "absent.zip"), "x86_64-pc-windows-msvc", 2),
        ]
        for name, archive, target, want in cases:
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                got = verify(archive, target)
            ok = got == want
            print(("ok   " if ok else "FAIL ") + name + ": exit " + str(got) + " (want " + str(want) + ")")
            if not ok:
                failed += 1

        same = sha256(windows) == sha256(again)
        print(("ok   " if same else "FAIL ") + "two runs produce the same bytes")
        if not same:
            failed += 1

    if failed:
        print("self-test FAILED: " + str(failed) + " case(s)")
        return 1
    print("self-test: ok (" + str(len(cases) + 1) + " cases)")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="Package one svcd release target.")
    parser.add_argument("--binary", help="path to the stripped release binary")
    parser.add_argument("--target", help="target triple or label, e.g. x86_64-unknown-linux-musl")
    parser.add_argument("--version", help="crate version without the v prefix")
    parser.add_argument("--outdir", default="dist", help="archive output directory (default: dist)")
    parser.add_argument("--extra", action="append", default=[], help="additional file to put at the archive root; repeatable")
    parser.add_argument(
        "--check-archive",
        metavar="PATH",
        help="verify the layout of a built archive: a file, or a directory holding exactly one",
    )
    parser.add_argument("--selftest", action="store_true", help="assert this tool's own layout rules and exit")
    args = parser.parse_args(argv)

    if args.selftest:
        return selftest()
    if args.check_archive:
        if not args.target:
            return fail("--check-archive needs --target")
        return verify(args.check_archive, args.target)

    for name in ("binary", "target", "version"):
        if not getattr(args, name):
            return fail("--{} is required".format(name))
    if not TARGET_RE.match(args.target):
        return fail("invalid --target: " + args.target)
    if not VERSION_RE.match(args.version):
        return fail("invalid --version: " + args.version)
    if not os.path.isfile(args.binary):
        return fail("binary not found: " + args.binary)

    exe = ".exe" if "windows" in args.target else ""
    reserved = {"svcd" + exe, "SHA256SUMS", *(alias + exe for alias in ALIASES)}
    extra_paths = []
    seen = set()
    for path in args.extra:
        name = os.path.basename(path)
        if not os.path.isfile(path):
            return fail("extra file not found: " + path)
        if name in reserved:
            return fail("extra file collides with a release entry: " + name)
        if name in seen:
            return fail("duplicate extra file: " + name)
        seen.add(name)
        extra_paths.append(path)

    archive = build(args.binary, args.target, args.version, extra_paths, args.outdir)
    print("archive: " + archive)
    print("entries: " + ", ".join(sorted(name for name, _ in archive_entries(archive))))
    print("size:    {:,} B".format(os.path.getsize(archive)))
    print("sha256:  " + sha256(archive))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except OSError as error:
        print("error: " + str(error), file=sys.stderr)
        sys.exit(2)
