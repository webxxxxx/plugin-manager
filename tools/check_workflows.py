#!/usr/bin/env python3
"""Parse every GitHub workflow file so an unparseable one cannot sit on main.

GitHub reports a broken workflow as a red run with zero jobs, which is easy to
miss and impossible to attribute. `test.yml` stayed unparseable from #41 until
#413 for exactly that reason: nothing local ever read the file. This check runs
in the guardrails job and takes the same command locally.

Usage:
    python3 tools/check_workflows.py
    python3 tools/check_workflows.py --selftest

Exit codes: 0 = every workflow parses, 1 = at least one does not,
2 = bad usage, no workflows found, or PyYAML is missing.
"""

import argparse
import os
import sys
import tempfile
from pathlib import Path

try:
    import yaml
except ImportError:  # the exit-2 message below is the feature
    yaml = None

WORKFLOWS_DIR = Path(__file__).resolve().parent.parent / ".github" / "workflows"

SELFTEST_CASES = 4


def describe_parse_error(error):
    """A one-line YAML error with its position, or the raw error."""
    mark = getattr(error, "problem_mark", None)
    problem = getattr(error, "problem", None) or str(error).splitlines()[0]
    if mark is None:
        return problem
    return f"line {mark.line + 1}, column {mark.column + 1}: {problem}"


def load_workflow(path):
    """Return None when `path` is a workflow, or a failure message."""
    try:
        document = yaml.safe_load(path.read_text(encoding="utf-8"))
    except yaml.YAMLError as error:
        return describe_parse_error(error)
    if not isinstance(document, dict):
        return "the file is not a mapping"
    jobs = document.get("jobs")
    if not isinstance(jobs, dict) or not jobs:
        return "the workflow has no jobs"
    return None


def check(paths):
    """Return [(path, message)] for every file that is not a usable workflow."""
    failures = []
    for path in paths:
        problem = load_workflow(path)
        if problem is not None:
            failures.append((path, problem))
    return failures


def report(failures):
    for path, problem in failures:
        print(f"{path}: {problem}")
        if os.environ.get("GITHUB_ACTIONS") == "true":
            try:
                shown = path.relative_to(Path.cwd())
            except ValueError:
                shown = path
            print(f"::error file={shown}::{problem}")


def discover():
    if not WORKFLOWS_DIR.is_dir():
        return []
    return sorted(
        path
        for path in WORKFLOWS_DIR.iterdir()
        if path.is_file() and path.suffix in (".yml", ".yaml")
    )


def selftest():
    failed = []

    def expect(name, condition):
        if not condition:
            failed.append(name)

    with tempfile.TemporaryDirectory(prefix="svcd-workflows") as tmp:
        root = Path(tmp)
        # The exact shape that broke test.yml in #41: a plain scalar whose
        # value contains ": " terminates early and YAML reports a mapping.
        bad = root / "bad.yml"
        bad.write_text(
            "name: bad\n"
            "on: push\n"
            "jobs:\n"
            "  test:\n"
            "    runs-on: ubuntu-latest\n"
            "    steps:\n"
            "      - run: cargo test desktop:: -- --test-threads=1\n",
            encoding="utf-8",
        )
        good = root / "good.yml"
        good.write_text(
            "name: good\n"
            "on: push\n"
            "jobs:\n"
            "  test:\n"
            "    runs-on: ubuntu-latest\n"
            "    steps:\n"
            "      - run: cargo test\n",
            encoding="utf-8",
        )
        empty = root / "empty.yml"
        empty.write_text("name: empty\non: push\njobs: {}\n", encoding="utf-8")

        bad_failures = check([bad])
        expect("unquoted ': ' must fail", len(bad_failures) == 1)
        expect("the failure names a position", "line 7" in bad_failures[0][1])
        expect("a valid workflow must pass", check([good]) == [])
        expect("a workflow without jobs must fail", len(check([empty])) == 1)

    if failed:
        print("self-test FAILED: " + ", ".join(failed))
        return 1
    print(f"self-test: ok ({SELFTEST_CASES} cases)")
    return 0


def main():
    if yaml is None:
        print(
            "check_workflows: PyYAML is missing; install it with "
            "`python3 -m pip install pyyaml`",
            file=sys.stderr,
        )
        return 2

    parser = argparse.ArgumentParser(
        description="Parse the GitHub workflow files.",
    )
    parser.add_argument(
        "--selftest",
        action="store_true",
        help="run the injection test only (bad YAML must be rejected)",
    )
    args = parser.parse_args()
    if args.selftest:
        return selftest()

    paths = discover()
    if not paths:
        print(f"check_workflows: no workflow files under {WORKFLOWS_DIR}", file=sys.stderr)
        return 2

    failures = check(paths)
    report(failures)
    if failures:
        print(
            f"check_workflows: {len(failures)} of {len(paths)} workflow file(s) "
            "do not parse"
        )
        return 1
    print(f"check_workflows: ok ({len(paths)} workflow file(s))")
    return 0


if __name__ == "__main__":
    sys.exit(main())
