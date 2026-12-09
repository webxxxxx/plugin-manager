# Size gate

The core binary has a hard budget: **2,455,560 B embedded** (anchored on the measured
aarch64 musl http-only build, #883), **30,000,000 B desktop**
(2026-11-12, from the volume-budget ticket). This directory holds the gate
configuration; the workflow is .github/workflows/size.yml.

## Core packages in the release

The core package list lives in the **webxxxxx/plugins** repository:
`docs/core.json` is the generated catalog, and every `kind: "core"` row is one
signed package for one target:

    {
      "plugin": "mcp", "id": "mcp", "version": "0.1.1", "kind": "core",
      "platform": "x86_64-unknown-linux-musl",
      "file": "mcp-0.1.1-x86_64-unknown-linux-musl.spk",
      "url": "https://github.com/webxxxxx/plugins/releases/download/mcp-v0.1.1/…",
      "publisher": { "keyId": "signing" }
    }

- Each package job runs, before `package_release.py`:
  1. `python3 tools/core_packages.py --catalog <raw core.json> --target <target>
     --outdir incoming/core` — downloads the rows named by `PACKAGE_CORE_LIST`
     (`mcp,store` by default; unset means every core, an empty value ships
     none), checks the catalog's `size`, asserts the package's own manifest
     declares `"kind": "core"`, and writes `incoming/core/files.txt` (empty when
     the target has no row);
  2. `plugin verify <file> --pubkey src/assets/signing.pub` for every listed
     file, with the binary the job just built (cross rows run it under qemu). A
     signature or platform mismatch fails the job and names the file. The trust
     anchor is this repository's publisher key, not a key fetched from the
     plugins repo: a rewritten catalog and key together must not self-verify;
  3. `python3 tools/package_release.py … --core-dir incoming/core` puts the
     files under `core/`; an empty directory is legal and ships no `core/`.
  The Rust build does not read the catalog and the binary carries no packages.
- The `kind` assertion is what keeps the archive and the host in agreement: the
  plugins release CI writes `"kind": "core"` into the manifest from its
  `CORE_LIST` variable (`mcp,store,...`), and the host routes a package by that
  field — a `core/` package without it would be refused as a plugin at install
  time, so the job fails instead of shipping it (ADR-0050 revision).
- `svcd --install` and `svcd upgrade` install `<exe dir>/core/*.spk` into
  `data/cores/<id>/` once, at install time, through the same transaction as
  `plugin install --core` (`Strategy::Replace`, signature check against
  `trust.d`, `enabled` for a fresh component, config template); the daemon
  never touches the directory at boot.
- A target with no row ships no `core/` directory; those packages are installed
  from 设置 → 系统组件 (the list shows「未安装」rows with an install button) or
  by `plugin install --core`.
- The signature check happens twice: the release job verifies the downloaded
  package with this repository's publisher key, and the host repeats the same
  `verify` when `svcd --install` / `svcd upgrade` runs the core install
  transaction (the publisher key is seeded into `trust.d` by `--install`). See
  `docs/mcp.md`.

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
| size > 2,455,560 B (embedded) | **fail** the job |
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
      --target x86_64-unknown-linux-musl --limit 2455560

Offline builds work when the crates are cached: add --offline.

Release builds (the platform matrix, archive layout and how to cut a tag):
see release.md in this directory.
