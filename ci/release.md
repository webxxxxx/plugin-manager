# Release builds

Publishing is tag-driven: pushing `v<version>` runs `.github/workflows/release.yml`,
which calls `.github/workflows/build.yml` (the same workflow that runs on pull
requests and main), then creates a GitHub release from the built archives.

`build.yml` is the single source of truth for the matrix: PR CI and a release
always build exactly the same targets with the same toolchain pins.

## Matrix

| Platform | Target | Linked | Features | Archive |
| --- | --- | --- | --- | --- |
| Linux embedded | `x86_64-unknown-linux-musl` | static (static-pie) | `http` + `flow` (default) | `.tar.gz` |
| Linux embedded | `aarch64-unknown-linux-musl` | static ET_EXEC | `http` only (`--no-default-features`) | `.tar.gz` |
| Linux embedded | `armv7-unknown-linux-musleabihf` | static ET_EXEC | `http` only (`--no-default-features`) | `.tar.gz` |
| Linux desktop | `x86_64-unknown-linux-gnu` | dynamic, glibc 2.35 floor | `http` + `flow` + `gui` | `.tar.gz` |
| Linux desktop | `aarch64-unknown-linux-gnu` | dynamic, glibc 2.35 floor | `http` + `flow` | `.tar.gz` |
| Windows | `x86_64-pc-windows-msvc` | MSVC | `http` + `flow` + `gui` | `.zip` |
| macOS | `universal2-apple-darwin` (arm64 + x86_64) | SDK 11.0 | `http` + `flow` + `gui` | `.tar.gz` |

Pins are deliberate; bump them together after testing:

- Rust **1.99.1** (`dtolnay/rust-toolchain@1.99.1`)
- cargo-zigbuild **0.24.1** (must stay ≥ 0.23 on Rust ≥ 1.98)
- Zig **0.17.1**
- Runners: `ubuntu-24.04`, `windows-2025`, `macos-26` (never `-latest`)

The gnu targets pass `--target <triple>.2.35` to cargo-zigbuild and the job
asserts with `readelf` that no `GLIBC_*` symbol above 2.35 is required. Ubuntu
22.04 ships glibc 2.35, so these binaries are the desktop baseline.

## Features

`gui` is not a default feature (ADR-0036): it pulls in wry/tao/tray-icon, so only
the desktop packages opt in. Three rows ship it:

- `x86_64-pc-windows-msvc` — WebView2 is a system component reached through COM,
  so the archive gains no load-time dependency and the usage smoke test still
  runs on a bare runner.
- `universal2-apple-darwin` — WKWebView is part of the system, same reason. Both
  slices are built with `gui` before `lipo`.
- `x86_64-unknown-linux-gnu` — the only row that links against external system
  libraries (`libwebkit2gtk-4.1`, GTK3, the Ayatana appindicator), so the job
  installs their `-dev` packages first. They are runtime dependencies of the
  shipped binary too, which is why this row runs the usage smoke test: it proves
  the archive's `DT_NEEDED` set resolves on a clean host. The glibc floor
  assertion still covers this row — it checks the libc symbols our binary
  imports, while the WebKitGTK/GTK symbols are resolved from the user's distro.

`aarch64-unknown-linux-gnu` is desktop-capable but still ships without the shell:
cross-linking WebKitGTK for arm64 from an x86_64 runner needs an arm64 sysroot
that does not exist yet. It stays headless (and asserts it), so the shell cannot
leak into a row that has not been proven.

`flow` is in the default feature set, so every row above except the two ARM
embedded rows builds with it. Those two pass
`--no-default-features --features http` and the job asserts the binary has no
flow marker: their archives ship the HTTP/MCP face without orchestration.

"`--features gui` was on the command line" is not evidence the shell is in the
file, so every row asserts the binary itself. `tools/check_features.py` greps for
the headless notice that only the non-gui `svc ui` branch prints: the gui rows
must not contain it, and the embedded rows must still contain it — that is what
keeps the shell out of the embedded builds. The checker's `--selftest` (run by
`build.yml`'s preflight) proves it rejects both wrong builds, and the notice's
wording is pinned by an integration test so a reword cannot silently pass.

The desktop size gate measures these gui builds, not the default one: the 30 MB
budget applies to the binary the archive actually ships. `ci/size-baseline.json`
records the gui measurement; a drift warning there means the baseline is stale,
not that the gate failed.

## Router targets

The two musl ARM builds are for routers whose firmware already runs static
ELFs. CI asserts the exact shape, not just "it compiled":

| Artifact | Expected `file` output |
| --- | --- |
| `aarch64-unknown-linux-musl` | `ELF 64-bit LSB executable, ARM aarch64, version 1 (SYSV), statically linked, ... stripped` |
| `armv7-unknown-linux-musleabihf` | `ELF 32-bit LSB executable, ARM, EABI5 version 1 (SYSV), statically linked, ... stripped` |

Both must be **ET_EXEC** ("statically linked"), not static-pie: rustc enables
static-pie for `x86_64-unknown-linux-musl`, but not for these two targets, and
the router firmware format is the ET_EXEC one. The job also checks the machine
string and that the binary is stripped, then runs the binary under
`qemu-aarch64-static` / `qemu-arm-static` (`qemu-user-static`) and expects the
multicall usage exit code 64. That catches an ABI/CPU-feature regression before
a router ever sees the file.

`armv7-unknown-linux-musleabihf` needs an ARMv7-A CPU with VFP/EABI5 hard-float;
the target is built for `+v7,+thumb2,+vfp3d16`. Static musl does not depend on
the router's libc, only on the Linux kernel (Rust's stated minimum is 3.2).

Note that `file` cannot distinguish ARMv5 / ARMv6 / ARMv7 or hard vs soft float:
the ARM ELF `e_flags` only carries EABI5. On the router, check `uname -m`
(`armv7l` vs `armv6l`) and `grep -m1 Features /proc/cpuinfo` for `vfp`; if the
router is ARMv6/ARMv5 or soft-float, the armv7 hard-float artifact will SIGILL
and a separate target has to be added.

## Archive layout

Every archive extracts to `svcd-<version>-<target>/` and holds the same root
entries (#428), plus an optional `core/` directory:

    svcd[.exe]          the multicall binary
    svcd.conf.example
    LICENSE
    core/*.spk          optional host-managed core packages (ADR-0050)

`core/` is only present when the release job passes `--core-dir`.
`tools/core_packages.py` downloads the rows named by `PACKAGE_CORE_LIST`
(`mcp,store` by default; the repository variable overrides it) from the plugins
catalog (`docs/core.json`). Selection is explicit and never probes the binary's
features: a `flow` build and a lean build ship the same cores. An id the
catalog does not know, or one with no build for the target, fails the job
instead of silently shrinking the archive. In CI an empty repository variable
falls back to `mcp,store`; set it to `,` to ship no cores. `plugin verify
--pubkey src/assets/signing.pub` checks each
signature with the job's own binary (under qemu for cross rows; the key is the
publisher key inside this repository, not one fetched from the plugins repo),
and `package_release.py --core-dir incoming/core` packages them. On the host,
`svcd --install` / `svcd upgrade` run the same core install transaction as
`plugin install --core` (`verify` + `install_package(Replace)`), so the package
is verified again against `trust.d`, then unpacked into `data/cores` once; the
daemon never reads the directory at boot (#639, #640). A target with no catalog
row ships no `core/` directory.

The `svc` / `plugin` / `mcp` entry names are **not** in the archive. `svcd
--install` creates them in the install tree — hard links on Unix, copies on
Windows — so an install still ends up with all four names while the download
carries one copy of the binary (2.2 MB instead of 8.7 MB for the 4.3 MB
Windows binary). A bare unpack directory therefore has just `svcd`
(`svcd.exe` on Windows) until it is installed.

`LICENSE` stays in the archive on purpose: the crates are Apache-2.0, and
§4(a) requires a copy of the licence to travel with the binary.

`python3 tools/package_release.py --check-archive dist --target <target>`
asserts that shape: all three package jobs run it after packaging, and the
`--selftest` run by `build.yml`'s preflight proves the checker rejects an
archive that still carries an alias (either platform) and an archive whose
`core/` holds a non-`.spk` entry.

The tag release also publishes `SHA256SUMS` over every archive. Archives are
deterministic: `tools/package_release.py` fixes entry metadata (mtime, uid/gid,
modes) so rebuilding the same binary produces the same bytes. The tarballs use
only plain entries, so GNU tar, bsdtar and BusyBox tar (OpenWrt's `tar`) all
extract them and the archive unpacks directly on the routers. They are **not**
code-signed; Windows/macOS signing and notarization are part of #42.

The layout does not change with `gui`: the console page, the icons and the tray
assets are compiled into the binary, so a desktop archive holds the same
entries as an embedded one (three, on every platform). What differs is the
runtime prerequisite — Windows needs the Evergreen WebView2 runtime and macOS
uses the system WKWebView (both are reached at window-open time, not at load
time), while the Linux shell, when #42 lands it, links against
`libwebkit2gtk-4.1-0` and must declare that dependency in the package metadata.

## Cutting a release

1. Bump `version` in `Cargo.toml` (and `Cargo.lock` via `cargo check`).
2. Open a PR and merge to `main`; `build` runs the full matrix.
3. Push the tag:

        git tag v0.2.0
        git push origin v0.2.0

4. `release.yml` fails if the tag is not `v` + the version in `Cargo.toml`
   (pre-release versions such as `v0.2.0-rc.1` work when `Cargo.toml` carries the
   same pre-release version, and are published as GitHub pre-releases), then
   publishes.

Re-running a failed publish job is safe: an existing release gets its assets
re-uploaded with `--clobber`. To dry-run the matrix without tagging, run the
**build** workflow from the Actions tab (`workflow_dispatch`); it uploads the
archives as run artifacts but does not create a release.

If the publish job is denied, the repository's default workflow token is
read-only; the job already requests `contents: write`, so check that org/repo
policy does not cap it.

### Releasing without macOS

The macOS row is the slowest in the matrix (two `--features gui` builds
plus `lipo`). To publish a release without it, set the repository variable
`BUILD_MACOS` to `false` — Settings > Secrets and variables > Actions >
Variables — before pushing the tag, then set it back:

- `release.yml` passes it to `build.yml` as the `build_macos` input, and
  the `macos` job is skipped;
- `publish` then expects **6** archives (5 Linux + 1 Windows) instead of 7,
  so a macOS archive that slipped into the artifact set still fails the
  release instead of publishing something the variable says should not
  exist;
- only tag runs read the variable. Pull requests and `main` keep building
  the macOS row, so the target stays verified; `build.yml`'s manual dispatch
  has the same switch as a `build_macos` input.

Every value except the exact `false` builds macOS. A release cut this way has
no `svcd-<version>-universal2-apple-darwin.tar.gz`: `SHA256SUMS` covers the
six archives that were built, and re-running `publish` only replaces the
assets it uploads, so an archive left by an earlier attempt has to be
deleted by hand.

## Building one target locally

    cargo zigbuild --release --target x86_64-unknown-linux-musl
    python3 tools/package_release.py \
      --binary target/x86_64-unknown-linux-musl/release/svcd \
      --target x86_64-unknown-linux-musl \
      --version 0.1.0 \
      --extra LICENSE --extra svcd.conf.example \
      --outdir dist

The two ARM embedded rows build lean:

    cargo zigbuild --release --target aarch64-unknown-linux-musl \
      --no-default-features --features http

On Windows use `cargo build --release --target x86_64-pc-windows-msvc --features gui`
and `python`, on macOS build `aarch64-apple-darwin` + `x86_64-apple-darwin` with
`--features gui` and `lipo -create` them first. `tools/package_release.py` picks
`.zip` whenever the target name contains `windows`, `.tar.gz` otherwise.

After building a desktop row, check what actually landed in the binary:

    python3 tools/check_features.py --binary <path to svcd> --expect gui

Use `--expect no-gui` for the embedded rows, and `--expect no-flow` for the two
ARM embedded rows; the `--selftest` mode proves the checker rejects both wrong
builds.

## Directory migration (0.2.x)

ADR-0023 reduces the path surface to three roots. The old keys and variables
are still parsed, warned about at startup, and ignored:

| Removed input | Replacement |
| --- | --- |
| `plugins_dir` | `data_dir` (plugins derive as `<data_dir>/plugins`) |
| `services_dir` | `config_dir` (services derive as `<config_dir>/services.d`) |
| `temp_dir` | `data_dir` (temp derives as `<data_dir>/temp`) |
| `SVCD_TEMP_DIR` | `SVCD_DATA_DIR` |
| `SVCD_RUN_DIR` | `SVCD_DATA_DIR` (run derives as `<data_dir>/run`) |
| `SVCD_TRUST_DIR` | `SVCD_CONFIG_DIR` (trust derives as `<config_dir>/trust.d`) |

A document with `config_dir`, `data_dir` or `logs_dir` missing is filled once
and written back; the same run uses the filled value. A generated default is
used for the current start, not only the next one. On Unix the control socket
and `http.port` move to `<data>/run`, and upload staging moves to
`<data>/temp`; `config_dir` can be mounted read-only. Windows named pipes keep
their config-directory-derived names.

## Deliberately out of scope

- **Installers and signing** (deb/rpm, MSI, pkg + notarization) belong to #42.
- **The aarch64 Linux desktop shell** — `--features gui` there needs an arm64
  WebKitGTK sysroot on an x86_64 runner — is part of #42 as well; until it
  exists the row ships headless and says so.
- **Windows arm64** is not built; there is no mainstream server/desktop target
  for it yet and the MSVC ARM64 toolchain is not guaranteed on the runner.
- **Embedded ipk/apk** belongs to #43.
