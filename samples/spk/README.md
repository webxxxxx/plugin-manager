# .spk build output

This directory is the single output location for generated `.spk` files
(plus build staging/extract directories, which are ignored by git). Sources
live under `samples/<name>/`; this README is kept in git, generated packages
are not.

- `samples/wireguard/` — manifest without `files[]`, payload/config/hooks.
  It is `schema: 2` and declares
  `interpreter: {"name": "python3", "version": ">=3.8"}` because the payload
  is a Python script. The package targets `x86_64-unknown-linux-musl`.
- `samples/clock/` — a Windows `.cmd` service used by both the core drop-in
  README and the schema-2 plugin sample. Its `lifecycle.stop` is generated from
  the script's declared `:stop` action.

```sh
node tools/gen_sample_key.mjs          # once; writes samples/keys/sample-2026.*
node tools/build_spk.mjs wireguard     # writes samples/spk/wireguard-1.0.0-<target-triple>.spk
node tools/check_spk.mjs samples/spk/wireguard-1.0.0-x86_64-unknown-linux-musl.spk
```

Windows clock sample:

```powershell
plugin bundle samples\clock --from-core --interpreter cmd --interpreter-arg /C `
  --key samples\keys\sample-2026.key --version 0.1.0 `
  -o samples\spk
# -> samples\spk\clock-0.1.0-x86_64-pc-windows-msvc.spk
```

The wireguard sample targets `x86_64-unknown-linux-musl`; the package will be
rejected on other platforms by the normal platform check.

A package built with `--compat` appends the first device id to the default
name, e.g. `meow-1.0.0-aarch64-unknown-linux-musl-sr6110.spk`; the signed
manifest still lists every id, and that list is what the daemon enforces.

To try a package locally, trust its signing key once (as Administrator):

```powershell
svc trust add samples\keys\sample-2026.pub
```

or upload `samples\keys\sample-2026.pub` with the web console's 上传公钥 button.
`svc trust list` shows the trusted ids and `svc trust remove sample-2026`
revokes one. The trust root is deliberately never inside the `.spk`.

Then install the `.spk` through `plugin install` or the web console.

## WSL smoke packages

`samples/spk-tests/` holds six packages that exercise dependencies, MCP,
WebSocket, SSE and the combined stream package on WSL. Build them with a Linux
`plugin bundle` so the manifest `platform` matches the daemon that will install
them:

```sh
CARGO_TARGET_DIR=/tmp/svcd-target cargo build
python3 tools/spk_smoke.py --binary /tmp/svcd-target/debug/svcd
```

The harness writes `dep-base-*.spk`, `dep-app-*.spk`, `mcp-echo-*.spk`,
`ws-panel-*.spk`, `sse-panel-*.spk` and `stream-panel-*.spk` here, installs
them into a throwaway tree, runs the checks and prints the web UI URLs. Use
`--serve` to keep them running for the browser; see `samples/spk-tests/README.md`.

A `.spk` in this directory is build output, not a fixture. Bundles made before
the plugin UI path carried its token target `/plugin-ui/{id}/ws`; the daemon
answers that with a 3xx, which a browser cannot follow for a WebSocket
handshake, so the page reports `WebSocket error` and closes with code 1006.
The token path is `/plugin-ui/{id}/{token}/ws` now, and current bundles are
named with the full target triple, so they never overwrite an older
`<name>-<version>-<arch>.spk`. Rebuild instead of reusing an older file — the
harness above rebuilds on every run.

The legacy `samples/out/` directory is kept ignored for older builds.
