#!/usr/bin/env python3
"""Package one release target.

The core ships as a single multicall binary: `svcd` plus the `svc`, `plugin`
and `mcp` entry names dispatch on argv[0]. A release archive holds it together
with the licence and the config example, under a single top-level directory.

Archives are deterministic (fixed entry metadata, no build timestamp) so the
same binary produces the same bytes on every run.

Every platform packs the same root entries: the binary (`svcd`, or `svcd.exe`
on Windows), `svcd.conf.example` and `LICENSE` (#428). The alias names are
created in the install tree by `svcd --install` — hard links on Unix, copies on
Windows — so no archive carries them, and none carries four copies of the same
image (#304). The upgrade path accepts an archive without aliases
(`src/selfinstall/upgrade.rs`).

Host-managed core packages (`--core-dir DIR`) ship as `core/<id>-<version>.spk`
next to the binary. `svcd --install` / `svcd upgrade` unpack them into
`data/cores` once (ADR-0050); the daemon never reads `core/` at boot.

Usage:
    python3 tools/package_release.py --binary target/.../svcd --target <triple> \\
        --version 0.1.0 --extra LICENSE --core-dir incoming/cores --outdir dist
    python3 tools/package_release.py --check-archive dist --target <triple>
    python3 tools/package_release.py --selftest

Exit codes: 0 = ok, 1 = the archive does not match the target's layout,
2 = bad input or I/O error.
"""
import argparse
import contextlib
import glob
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


CORE_DIR = "core"


def stage(root, binary, extras, exe, shipped=None):
    """Lay the archive tree out and return the executable entry names.

    Every platform ships the binary once (#428): `svc`, `plugin` and `mcp` are
    created in the install tree by `svcd --install`, never in the archive.
    `shipped` are the `.spk` files that go under `core/` (ADR-0050).
    """
    entry = "svcd" + exe
    staged = os.path.join(root, entry)
    shutil.copyfile(binary, staged)
    chmod(staged, 0o755)
    for path in extras:
        copy = os.path.join(root, os.path.basename(path))
        shutil.copyfile(path, copy)
        chmod(copy, 0o644)
    if shipped:
        core = os.path.join(root, CORE_DIR)
        os.makedirs(core)
        for path in shipped:
            copy = os.path.join(core, os.path.basename(path))
            shutil.copyfile(path, copy)
            chmod(copy, 0o644)
    return {entry}


def ordered_names(root, exe):
    """The canonical `svcd` entry first, then the rest sorted.

    `core/` is walked one level deep so its `.spk` files sort deterministically
    (`core/a.spk` before `core/b.spk`, the directory entry before both).
    """
    canonical = "svcd" + exe
    names = []
    for name in sorted(os.listdir(root)):
        if name == canonical:
            continue
        path = os.path.join(root, name)
        if os.path.isdir(path):
            names.append(name)
            for child in sorted(os.listdir(path)):
                names.append(name + "/" + child)
        else:
            names.append(name)
    return [canonical] + names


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
                    path = os.path.join(root, name)
                    if os.path.isdir(path):
                        info = tarfile.TarInfo(top + "/" + name)
                        info.type = tarfile.DIRTYPE
                        info.mode = 0o755
                        info.mtime = EPOCH
                        info.uid = info.gid = 0
                        info.uname = info.gname = ""
                        tar.addfile(info)
                        continue
                    tar.add(
                        path,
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
            path = os.path.join(root, name)
            info = zipfile.ZipInfo(
                top + "/" + (name + "/" if os.path.isdir(path) else name),
                date_time=stamp,
            )
            info.create_system = 3
            if os.path.isdir(path):
                info.external_attr = 0o040755 << 16
                zf.writestr(info, b"")
                continue
            info.compress_type = zipfile.ZIP_DEFLATED
            info.external_attr = (0o100755 if name in exec_names else 0o100644) << 16
            with open(path, "rb") as handle:
                zf.writestr(info, handle.read())


def sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(1 << 20), b""):
            digest.update(chunk)
    return digest.hexdigest()


def build(binary, target, version, extras, outdir, shipped=None):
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
        exec_names = stage(root, binary, extras, exe, shipped)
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
    """The archive's file entry names, relative to the archive's top directory."""
    if path.endswith(".zip"):
        with zipfile.ZipFile(path) as handle:
            names = [info.filename for info in handle.infolist() if not info.is_dir()]
    else:
        with tarfile.open(path, "r:gz") as handle:
            names = [member.name for member in handle.getmembers() if not member.isdir()]
    return [strip_top(name) for name in names]


def strip_top(name):
    """`svcd-0.0.0-x86_64/svcd` -> `svcd`; `…/core/demo.spk` -> `core/demo.spk`."""
    name = name.replace("\\", "/").strip("/")
    return name.split("/", 1)[1] if "/" in name else name


def executable_entries(target):
    """The executable entry a release archive of `target` must hold."""
    return ["svcd.exe" if "windows" in target else "svcd"]


def layout_problems(entries, target):
    """Why `entries` cannot be a release archive for `target` (empty = it can)."""
    problems = []
    for name in executable_entries(target):
        if name not in entries:
            problems.append("missing entry: " + name)
    for alias in ALIASES:
        for name in (alias, alias + ".exe"):
            if name in entries:
                problems.append(
                    "{} is packed although the archive ships the binary once; "
                    "`svcd --install` creates it".format(name)
                )
    for name in entries:
        if not name.startswith(CORE_DIR + "/"):
            continue
        rest = name[len(CORE_DIR) + 1 :]
        if not rest or "/" in rest:
            problems.append("nested path under core/: " + name)
        elif not rest.lower().endswith(".spk"):
            problems.append("core/ must hold only .spk packages: " + name)
    return problems


def verify(archive, target):
    """0 = the archive matches the layout, 1 = it does not, 2 = bad input."""
    found = find_archive(archive)
    if found is None:
        print("error: expected one archive at " + archive, file=sys.stderr)
        return 2
    entries = archive_entries(found)
    print("archive: " + found)
    print("entries: " + ", ".join(entries))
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

        # #640: a release archive carries its core packages under `core/`.
        cores = os.path.join(temp, "incoming-cores")
        os.makedirs(cores)
        package = os.path.join(cores, "demo-1.0.0.spk")
        with open(package, "wb") as handle:
            handle.write(b"spk bytes")
        with_core = build(
            binary,
            "x86_64-pc-windows-msvc",
            "0.0.0",
            [licence],
            os.path.join(temp, "win-core"),
            [package],
        )
        with_core_again = build(
            binary,
            "x86_64-pc-windows-msvc",
            "0.0.0",
            [licence],
            os.path.join(temp, "win-core-again"),
            [package],
        )
        core_entries = archive_entries(with_core)

        # `verify` must reject the shape it exists to catch, not just accept the
        # right one: an archive that still carries an alias, on either platform.
        alias_zip = os.path.join(temp, "alias.zip")
        with zipfile.ZipFile(alias_zip, "w") as zip_handle:
            for name in ("svcd.exe", "svc.exe"):
                zip_handle.writestr("svcd-0.0.0-x86_64-pc-windows-msvc/" + name, b"MZ")
        alias_tar = os.path.join(temp, "alias.tar.gz")
        with tarfile.open(alias_tar, "w:gz") as tar_handle:
            for name in ("svcd", "svc"):
                info = tarfile.TarInfo("svcd-0.0.0-x86_64-unknown-linux-musl/" + name)
                info.size = 2
                tar_handle.addfile(info, io.BytesIO(b"hi"))

        # A non-.spk file under `core/` is a packaging mistake, not a package.
        bad_core = os.path.join(temp, "bad-core.zip")
        with zipfile.ZipFile(bad_core, "w") as zip_handle:
            zip_handle.writestr("svcd-0.0.0-x86_64-pc-windows-msvc/svcd.exe", b"MZ")
            zip_handle.writestr("svcd-0.0.0-x86_64-pc-windows-msvc/core/readme.txt", b"no")

        cases = [
            ("windows zip passes the Windows layout", windows, "x86_64-pc-windows-msvc", 0),
            ("unix tar passes the Unix layout", unix, "x86_64-unknown-linux-musl", 0),
            ("windows zip fails the Unix layout", windows, "x86_64-unknown-linux-musl", 1),
            ("unix tar fails the Windows layout", unix, "x86_64-pc-windows-msvc", 1),
            ("an alias inside the Windows zip fails", alias_zip, "x86_64-pc-windows-msvc", 1),
            ("an alias inside the Unix tar fails", alias_tar, "x86_64-unknown-linux-musl", 1),
            ("a zip with core/*.spk passes", with_core, "x86_64-pc-windows-msvc", 0),
            ("a non-.spk file under core/ fails", bad_core, "x86_64-pc-windows-msvc", 1),
            ("a missing archive is a usage error", os.path.join(temp, "absent.zip"), "x86_64-pc-windows-msvc", 2),
        ]
        for name, archive, target, want in cases:
            with contextlib.redirect_stdout(io.StringIO()), contextlib.redirect_stderr(io.StringIO()):
                got = verify(archive, target)
            ok = got == want
            print(("ok   " if ok else "FAIL ") + name + ": exit " + str(got) + " (want " + str(want) + ")")
            if not ok:
                failed += 1

        packed = "core/demo-1.0.0.spk" in core_entries
        print(("ok   " if packed else "FAIL ") + "core/demo-1.0.0.spk is in the archive: " + ", ".join(core_entries))
        if not packed:
            failed += 1

        same = sha256(windows) == sha256(again)
        print(("ok   " if same else "FAIL ") + "two runs produce the same bytes")
        if not same:
            failed += 1
        same_core = sha256(with_core) == sha256(with_core_again)
        print(("ok   " if same_core else "FAIL ") + "two runs with the same core packages produce the same bytes")
        if not same_core:
            failed += 1

    if failed:
        print("self-test FAILED: " + str(failed) + " case(s)")
        return 1
    print("self-test: ok (" + str(len(cases) + 3) + " cases)")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="Package one svcd release target.")
    parser.add_argument("--binary", help="path to the stripped release binary")
    parser.add_argument("--target", help="target triple or label, e.g. x86_64-unknown-linux-musl")
    parser.add_argument("--version", help="crate version without the v prefix")
    parser.add_argument("--outdir", default="dist", help="archive output directory (default: dist)")
    parser.add_argument("--extra", action="append", default=[], help="additional file to put at the archive root; repeatable")
    parser.add_argument(
        "--core-dir",
        help="directory of .spk core packages to put under core/ (ADR-0050); may be empty; repeatable",
        action="append",
        default=[],
    )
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

    shipped = []
    shipped_names = set()
    for directory in args.core_dir:
        if not os.path.isdir(directory):
            return fail("--core-dir is not a directory: " + directory)
        # An empty directory is legal: the target has no catalog row, so the
        # archive ships no `core/` (#639). The directory must exist, though, so
        # a typo is still an error.
        found = sorted(glob.glob(os.path.join(directory, "*.spk")))
        for path in found:
            name = os.path.basename(path)
            if name in shipped_names:
                return fail("duplicate core package: " + name)
            shipped_names.add(name)
            shipped.append(path)

    archive = build(args.binary, args.target, args.version, extra_paths, args.outdir, shipped)
    print("archive: " + archive)
    print("entries: " + ", ".join(sorted(archive_entries(archive))))
    print("size:    {:,} B".format(os.path.getsize(archive)))
    print("sha256:  " + sha256(archive))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except OSError as error:
        print("error: " + str(error), file=sys.stderr)
        sys.exit(2)
