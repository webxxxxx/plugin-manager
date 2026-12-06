# Size gate

The core binary has a hard budget: **2,000,000 B embedded**, **30,000,000 B desktop**
(2026-11-12, from the volume-budget ticket). This directory holds the gate
configuration; the workflow is .github/workflows/size.yml.

## Core packages in the release

`ci/core-packages.json` lists the host-managed core packages a release ships
(ADR-0050). Each entry pins one package for one target:

    {
      "packages": [
        { "id": "mcp", "version": "0.1.0", "platform": "x86_64-unknown-linux-musl",
          "asset": "mcp-0.1.0-x86_64-unknown-linux-musl.spk", "release": "mcp-v0.1.0" }
      ]
    }

- The release job downloads the `asset` from webxxxxx/plugins (`release` names
  the tag; #639 wires it), verifies it, and puts the file under `core/` next to
  the `svcd` binary in the release archive. The Rust build does not read this
  list and the binary carries no packages.
- `svcd --install` and `svcd upgrade` release `<exe dir>/core/*.spk` into
  `data/cores/<id>/` once, at install time, with `enabled` and the config
  template; the daemon never unpacks them at boot. A package listed here but
  missing from `core/` is a release-job failure, not a build failure.
- A target with no entry ships no `core/` directory; those packages are
  installed from 设置 → 系统组件 (the list shows「未安装」rows with an install
  button) or by `plugin install --core`.
- The signature check happens in the release job, not at install time: the
  archive is trusted the same way the binary is. See `docs/mcp.md`.

## What is measured

- The single multicall binary (the three entry points are hardlinks to one file).
- Stripped, uncompressed, decimal bytes via stat / os.path.getsize.
- Compiled-in resources count; installed unit/config files and plugins do not.
- Core packages in the release archive's `core/` directory are data files, not
  compiled-in resources; they do not count against this budget.
- A hardlink is one inode, so it is counted once.
- Desktop rows measure the `--features gui` build, because that is the binary the
  release archive ships (ADR-0036, #412). Measuring the default build would put
  the 30 MB budget on a binary nobody downloads.

## Thresholds and failure

| Check | Semantics |
| --- | --- |
| size > 2,000,000 B (embedded) | **fail** the job |
| size > 30,000,000 B (desktop) | **fail** the job |
| size > baseline x 1.02 | warning annotation (does not block) |

The baseline lives in ci/size-baseline.json. Update it deliberately when growth
is intended:

    python tools/measure_size.py <binary> --target <triple> --update-baseline

## Where and when

- **PR / push to main**: ubuntu builds x86_64/aarch64/armv7 musl (cargo-zigbuild
  0.24.1 + Zig 0.17.1), windows builds x86_64-msvc with `--features gui`.
- **Nightly**: adds aarch64-apple-darwin with `--features gui`.
- Artifacts are kept 14 days.

## Local run

    cargo build --release --target x86_64-unknown-linux-musl
    python tools/measure_size.py target/x86_64-unknown-linux-musl/release/svcd \
      --target x86_64-unknown-linux-musl --limit 2000000

Offline builds work when the crates are cached: add --offline.

Release builds (the platform matrix, archive layout and how to cut a tag):
see release.md in this directory.
