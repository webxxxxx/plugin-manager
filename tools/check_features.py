#!/usr/bin/env python3
"""Assert whether a built svcd binary carries the optional desktop shell.

`gui` is opt-in (ADR-0036): the Windows and macOS release archives are built with
`--features gui`, while every embedded/musl row must never resolve wry/tao. The
cargo invocation is not evidence of what ended up in the file, so this reads the
binary itself. The non-gui `svc ui` branch prints MESSAGE; a build where the
desktop shell replaced that branch does not contain it. The message is pinned by
an integration test in `tests/cli.rs`, so rewording it cannot silently turn this
check green.

Usage:
    python3 tools/check_features.py --binary target/release/svcd --expect gui
    python3 tools/check_features.py --binary target/release/svcd --expect no-gui
    python3 tools/check_features.py --selftest

Exit codes: 0 = the build matches the expectation, 1 = it does not, 2 = bad
usage or an unreadable binary.
"""
import argparse
import os
import sys
import tempfile

# Keep in sync with the non-gui branch of `svc ui` (`src/cli/svc/ui.rs`) and with
# the integration test that pins its wording
# (`svc_ui_without_the_desktop_shell_prints_the_marker` in `tests/cli.rs`).
MARKER = b"this build has no desktop UI"

EXPECTATIONS = ("gui", "no-gui")


def has_desktop_shell(data):
    """A build has the shell exactly when the headless notice was not compiled in."""
    return MARKER not in data


def evaluate(binary, expect):
    if expect not in EXPECTATIONS:
        print("::error::--expect must be one of " + "|".join(EXPECTATIONS) + ", got " + repr(expect))
        return 2
    if not os.path.isfile(binary):
        print("::error::binary not found: " + binary)
        return 2
    with open(binary, "rb") as handle:
        data = handle.read()
    shell = has_desktop_shell(data)
    print("binary: " + binary)
    print("desktop shell: " + ("yes" if shell else "no"))
    print("expected:     " + expect)
    if expect == "gui" and not shell:
        print(
            "::error file={}::{} has no desktop shell: build it with --features gui".format(
                binary, binary
            )
        )
        return 1
    if expect == "no-gui" and shell:
        print(
            "::error file={}::{} resolved the desktop shell, but this row must stay gui-free".format(
                binary, binary
            )
        )
        return 1
    return 0


def selftest():
    """Prove the checker goes red on both wrong builds, not just green on a right one."""
    cases = []
    with tempfile.TemporaryDirectory() as tmp:
        shell = os.path.join(tmp, "gui.bin")
        headless = os.path.join(tmp, "headless.bin")
        with open(shell, "wb") as handle:
            handle.write(b"\x7fELF\x00\x00wry tao tray shortcut add\x00")
        with open(headless, "wb") as handle:
            handle.write(b"\x7fELF\x00\x00" + MARKER + b"; rebuild with --features gui\x00")
        cases = [
            ("shell build passes a gui row", shell, "gui", 0),
            ("shell build fails a headless row", shell, "no-gui", 1),
            ("headless build passes a headless row", headless, "no-gui", 0),
            ("headless build fails a gui row", headless, "gui", 1),
            ("missing binary is a usage error", os.path.join(tmp, "absent.bin"), "gui", 2),
            ("unknown expectation is a usage error", headless, "maybe", 2),
        ]
        failed = 0
        for name, binary, expect, want in cases:
            got = evaluate(binary, expect)
            ok = got == want
            print(("ok   " if ok else "FAIL ") + name + ": exit " + str(got) + " (want " + str(want) + ")")
            if not ok:
                failed += 1
    if failed:
        print("self-test FAILED: " + str(failed) + " case(s)")
        return 1
    print("self-test: ok (" + str(len(cases)) + " cases)")
    return 0


def main():
    ap = argparse.ArgumentParser(description="Assert the desktop shell in a built svcd binary.")
    ap.add_argument("--binary", help="path to the built svcd / svcd.exe")
    ap.add_argument("--expect", help="gui or no-gui")
    ap.add_argument("--selftest", action="store_true", help="run the injection test only")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    if not args.binary or not args.expect:
        print("usage: check_features.py --binary <path> --expect gui|no-gui  (or --selftest)")
        return 2
    return evaluate(args.binary, args.expect)


if __name__ == "__main__":
    sys.exit(main())
