#!/usr/bin/env python3
"""Fetch the core packages a release ships.

The core package catalog lives in **webxxxxx/plugins**: `docs/core.json` is the
generated catalog, and every `kind: "core"` row pins one signed package for one
target (`platform`). The release job runs this once per matrix row, and the
downloaded files go to `tools/package_release.py --core-dir`, which lays them
under `core/` in the archive (ADR-0050, #640/#639).

This script owns selection, download, the catalog's `size` check and the
package's own `kind` declaration. The publisher signature is verified by the
release job with the binary it just built (`plugin verify <file> --pubkey
docs/signing.pub`), so no crypto lives here. A target with no catalog row is
not an error: that archive ships no `core/` directory (for example macOS or the
gnu variant no package targets).

The `kind` check is what keeps `core/` and the host in agreement: the host
routes `kind: core` packages into `data/cores` and refuses a plugin there, so a
release must not ship a package the host would refuse (ADR-0050 revision).

Which cores ship is explicit: `PACKAGE_CORE_LIST` (comma-separated ids, e.g.
`mcp,store`) selects them. It is deliberately not derived from the binary's
features—a `flow` build ships the same cores as a lean one unless the list says
otherwise. Unset keeps the historical behaviour (every `kind: core` row for the
target); an empty value ships none.

Usage:
    python3 tools/core_packages.py \\
        --catalog https://raw.githubusercontent.com/webxxxxx/plugins/main/docs/core.json \\
        --target x86_64-unknown-linux-musl \\
        --outdir incoming/core
    python3 tools/core_packages.py --selftest

Exit codes: 0 = ok (including "no package for this target"), 1 = the catalog
or a download does not match what the release expects, 2 = bad usage.
"""

import argparse
import json
import os
import sys
import tarfile
import tempfile
import urllib.request

CATALOG_KIND = "core"
CORE_LIST_ENV = "PACKAGE_CORE_LIST"
FILE_NAME = "files.txt"
CHUNK = 1 << 20


def fail(message):
    print("error: " + message, file=sys.stderr)
    return 2


def load_catalog(source):
    """Read the catalog from a URL or a local path."""
    if source.startswith(("http://", "https://")):
        with urllib.request.urlopen(source, timeout=120) as response:
            return json.load(response)
    with open(source, "r", encoding="utf-8") as handle:
        return json.load(handle)


def core_list_from_env(environ=None):
    """`PACKAGE_CORE_LIST` as a list of ids: `None` means every core."""
    raw = (environ if environ is not None else os.environ).get(CORE_LIST_ENV)
    if raw is None:
        return None
    return [part.strip() for part in raw.split(",") if part.strip()]


def matching_rows(catalog, target, wanted=None):
    """The `kind: "core"` rows for one target, sorted by package id.

    `wanted` is the explicit `PACKAGE_CORE_LIST`: `None` keeps every row, a list
    keeps only those ids. An id the catalog never mentions is a typo, not an
    empty target, so it fails instead of silently shipping nothing.
    """
    packages = catalog.get("packages")
    if not isinstance(packages, list):
        raise ValueError("catalog has no packages array")
    known = {
        str(row.get("id") or row.get("plugin"))
        for row in packages
        if isinstance(row, dict) and row.get("kind") == CATALOG_KIND
    }
    if wanted is not None:
        missing = [package_id for package_id in wanted if package_id not in known]
        if missing:
            raise ValueError(
                "{} names unknown core package(s): {}".format(CORE_LIST_ENV, ", ".join(missing))
            )
    rows = [
        row
        for row in packages
        if isinstance(row, dict)
        and row.get("kind") == CATALOG_KIND
        and row.get("platform") == target
        and (wanted is None or str(row.get("id") or row.get("plugin")) in wanted)
    ]
    return sorted(rows, key=lambda row: str(row.get("id") or row.get("plugin")))


def safe_file(name):
    """A catalog `file` must be a bare `.spk` basename, never a path."""
    return (
        isinstance(name, str)
        and name == os.path.basename(name)
        and name not in ("", ".", "..")
        and "/" not in name
        and "\\" not in name
        and name.lower().endswith(".spk")
    )


def download(url, destination):
    with urllib.request.urlopen(url, timeout=300) as response, open(destination, "wb") as handle:
        while True:
            chunk = response.read(CHUNK)
            if not chunk:
                break
            handle.write(chunk)


def declared_kind(path):
    """The `kind` a package's manifest declares, from its first tar entry.

    A `.spk` is an uncompressed tar whose first entry is `manifest.json`; the
    release job only reads the declaration, so a `core/` package cannot ride a
    mis-signed catalog row (the host would route it by the same field).
    """
    try:
        with tarfile.open(path, "r:") as archive:
            entry = archive.next()
            if entry is None or entry.name != "manifest.json":
                raise ValueError("manifest.json must be the first entry")
            data = archive.extractfile(entry)
            if data is None:
                raise ValueError("manifest.json must be a regular file")
            return json.load(data).get("kind")
    except tarfile.TarError as error:
        raise ValueError("not a tar package: {}".format(error))


def fetch(catalog_source, target, outdir, wanted=None):
    """Download the selected core packages for `target`; return the files in order."""
    rows = matching_rows(load_catalog(catalog_source), target, wanted)
    os.makedirs(outdir, exist_ok=True)
    seen = set()
    files = []
    for row in rows:
        package_id = row.get("id") or row.get("plugin")
        version = row.get("version")
        name = row.get("file")
        if not safe_file(name):
            raise ValueError("unsafe package file: {!r}".format(name))
        if package_id in seen:
            raise ValueError("duplicate package for {} on {}".format(package_id, target))
        seen.add(package_id)
        url = row.get("url")
        if not isinstance(url, str) or not url.startswith(("http://", "https://")):
            raise ValueError("{}: catalog entry has no url".format(package_id))
        destination = os.path.join(outdir, name)
        download(url, destination)
        expected = row.get("size")
        if not isinstance(expected, int):
            raise ValueError("{}: catalog entry has no size".format(name))
        actual = os.path.getsize(destination)
        if actual != expected:
            raise ValueError(
                "{}: downloaded {} bytes, the catalog says {}".format(name, actual, expected)
            )
        kind = declared_kind(destination)
        if kind != CATALOG_KIND:
            raise ValueError(
                "{}: manifest kind is {!r}, but the catalog lists it as a {} package "
                "(the plugins release must bundle it with `--kind core` / CORE_LIST)".format(
                    name, kind, CATALOG_KIND
                )
            )
        files.append(destination)
        print("core: {} {} -> {}".format(package_id, version, destination))
    with open(os.path.join(outdir, FILE_NAME), "w", encoding="utf-8") as handle:
        for path in files:
            handle.write(path + "\n")
    if not files:
        print("core: no package for {}".format(target))
    return files


def selftest():
    """Prove the checker rejects bad catalogs, not just accepts a good one."""
    import contextlib
    import functools
    import http.server
    import io
    import threading

    failed = []

    def expect(name, condition):
        if not condition:
            failed.append(name)

    def quiet(call):
        out, err = io.StringIO(), io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            try:
                call()
                return 0
            except (ValueError, OSError):
                return 1

    class Quiet(http.server.SimpleHTTPRequestHandler):
        def log_message(self, *args):
            pass

    with tempfile.TemporaryDirectory(prefix="svcd-core-packages-") as temp:
        # The real path downloads over HTTP; the self-test serves the temp tree
        # from a loopback server instead of mocking the download away.
        handler = functools.partial(Quiet, directory=temp)
        server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
        threading.Thread(target=server.serve_forever, daemon=True).start()
        base = "http://127.0.0.1:{}".format(server.server_address[1])
        target = "x86_64-unknown-linux-musl"
        other = "aarch64-unknown-linux-musl"
        name = "demo-1.0.0-x86_64-unknown-linux-musl.spk"
        package = os.path.join(temp, name)

        def write_package(kind):
            """A minimal .spk: `manifest.json` is the first tar entry."""
            manifest = {"schema": 1, "id": "demo", "version": "1.0.0", "platform": target}
            if kind is not None:
                manifest["kind"] = kind
            data = json.dumps(manifest).encode("utf-8")
            with tarfile.open(package, "w") as archive:
                info = tarfile.TarInfo("manifest.json")
                info.size = len(data)
                archive.addfile(info, io.BytesIO(data))

        try:
            write_package("core")

            def catalog(rows):
                path = os.path.join(temp, "core.json")
                with open(path, "w", encoding="utf-8") as handle:
                    json.dump({"schema": 1, "packages": rows}, handle)
                return path

            def row(**overrides):
                value = {
                    "kind": "core",
                    "id": "demo",
                    "plugin": "demo",
                    "version": "1.0.0",
                    "platform": target,
                    "file": name,
                    "url": base + "/" + name,
                    "size": os.path.getsize(package),
                }
                value.update(overrides)
                return value

            out = os.path.join(temp, "out")
            good = catalog([row(), row(platform=other)])
            files = fetch(good, target, out)
            listing = os.path.join(out, FILE_NAME)
            with open(listing, encoding="utf-8") as handle:
                listed = handle.read().splitlines()
            expect("the matching row is downloaded", files == [os.path.join(out, name)])
            expect("files.txt lists it", listed == files)
            expect("the other target's row is ignored", len(files) == 1)

            empty = fetch(catalog([row(platform=other)]), target, out)
            expect("a target with no row downloads nothing", empty == [])

            # Selection is the explicit `PACKAGE_CORE_LIST`, never a feature
            # probe of the binary that will ship these packages.
            selected = fetch(catalog([row(), row(id="other")]), target, out, wanted=["demo"])
            expect(
                "PACKAGE_CORE_LIST selects only the named package",
                selected == [os.path.join(out, name)],
            )
            expect(
                "an unknown package id fails",
                quiet(lambda: fetch(catalog([row()]), target, out, wanted=["missing"])) == 1,
            )
            expect(
                "an empty list ships no core",
                fetch(catalog([row()]), target, out, wanted=[]) == [],
            )
            expect(
                "the env list trims ids",
                core_list_from_env({"PACKAGE_CORE_LIST": " mcp, store ,"}) == ["mcp", "store"],
            )
            expect("an unset env list means every core", core_list_from_env({}) is None)
            expect(
                "an empty env list means no core",
                core_list_from_env({"PACKAGE_CORE_LIST": ""}) == [],
            )

            # The host routes on the declaration, so a release must not ship a
            # package that never declared itself a system component.
            write_package(None)
            expect(
                "a package without the core declaration must fail",
                quiet(lambda: fetch(catalog([row()]), target, out)) == 1,
            )
            write_package("plugin")
            expect(
                "a package declared as a plugin must fail",
                quiet(lambda: fetch(catalog([row()]), target, out)) == 1,
            )
            write_package("core")

            expect(
                "a size mismatch must fail",
                quiet(lambda: fetch(catalog([row(size=1)]), target, out)) == 1,
            )
            expect(
                "a row without size must fail",
                quiet(lambda: fetch(catalog([row(size=None)]), target, out)) == 1,
            )
            expect(
                "an unsafe file name must fail",
                quiet(lambda: fetch(catalog([row(file="../demo.spk")]), target, out)) == 1,
            )
            expect(
                "two rows for one id must fail",
                quiet(lambda: fetch(catalog([row(), row()]), target, out)) == 1,
            )
            malformed = os.path.join(temp, "malformed.json")
            with open(malformed, "w", encoding="utf-8") as handle:
                json.dump({"schema": 1, "packages": "nope"}, handle)
            expect(
                "a catalog without a packages array must fail",
                quiet(lambda: fetch(malformed, target, out)) == 1,
            )
        finally:
            server.shutdown()
            server.server_close()

    if failed:
        print("self-test FAILED: " + ", ".join(failed))
        return 1
    print("self-test: ok (17 cases)")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(description="Fetch the release's core packages.")
    parser.add_argument("--catalog", help="catalog URL or path (docs/core.json)")
    parser.add_argument("--target", help="target triple to select rows for")
    parser.add_argument("--outdir", help="directory for the downloaded .spk files")
    parser.add_argument("--selftest", action="store_true", help="assert this tool's own checks and exit")
    args = parser.parse_args(argv)

    if args.selftest:
        return selftest()
    for name in ("catalog", "target", "outdir"):
        if not getattr(args, name):
            return fail("--{} is required".format(name))
    try:
        fetch(args.catalog, args.target, args.outdir, core_list_from_env())
    except (ValueError, OSError) as error:
        print("error: " + str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
