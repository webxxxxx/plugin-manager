//! Checking for and applying a release upgrade (#264).
//!
//! The daemon has no TLS and no HTTP client, so the download lives in the
//! `store` core package; this module is the orchestration around it: ask the
//! store for the latest release, fetch the archive and `SHA256SUMS` through two
//! single-blob calls, verify the hash, unpack with the platform `tar`, swap the
//! binaries and ask for a restart.
//!
//! Nothing here checks a signature: the trust decision is "the release channel
//! produced this archive", and the hash only proves it arrived intact.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::{json, Value};

use super::plan::executable_names;
use crate::platform::config::Config;
#[cfg(feature = "http")]
use crate::platform::paths::Paths;
use crate::wire::control::channel;
use crate::wire::message::tool::{tools_call_result, ToolReply};

pub(super) mod swap;

pub(crate) use self::swap::cleanup_old_files;

/// The plugin that owns the network half of an upgrade.
pub const STORE_ID: &str = "store";
/// The release stream this host follows: its own. The store keeps the stream
/// explicit so `kind=core` can name the core package catalog (ADR-0050).
const RELEASE_NAME: &str = "svcd";
const STORE_SEARCH: &str = "store.search";
#[cfg(feature = "http")]
const STORE_DOWNLOAD: &str = "store.download";
/// One control round trip may legitimately include a download over a slow link.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(300);

/// What an update check found. `store == false` means the plugin is missing, so
/// nothing else is meaningful.
#[derive(Debug, Clone)]
pub struct Check {
    pub store: bool,
    pub current: String,
    pub latest: Option<String>,
    pub asset: Option<String>,
    pub sums_asset: Option<String>,
    pub newer: bool,
}

impl Check {
    pub fn to_json(&self) -> Value {
        json!({
            "store": self.store,
            "current": self.current,
            "latest": self.latest,
            "asset": self.asset,
            "sumsAsset": self.sums_asset,
            "newer": self.newer,
            "prerelease": self.latest.as_deref().map(is_prerelease).unwrap_or(false),
        })
    }
}

/// What an apply produced.
#[derive(Debug, Clone)]
pub struct Applied {
    pub version: String,
    pub binary: PathBuf,
    pub restarting: bool,
    pub hint: Option<String>,
}

impl Applied {
    pub fn to_json(&self) -> Value {
        let mut value = json!({
            "applied": true,
            "version": self.version,
            "binary": self.binary.to_string_lossy(),
            "restarting": self.restarting,
        });
        if let Some(hint) = &self.hint {
            value["hint"] = json!(hint);
        }
        value
    }
}

/// `svcd <version> (<target>, protocol <n>, features <names>)`.
///
/// The feature list is what this binary was compiled with, not what the Cargo
/// invocation asked for; a lean build says `features none` instead of looking
/// identical to the default one.
pub fn version_line() -> String {
    format!(
        "svcd {} ({}, protocol {}, features {})",
        env!("CARGO_PKG_VERSION"),
        crate::platform::target(),
        crate::kernel::schema::MAX_PROTOCOL,
        crate::platform::features::enabled_list()
    )
}

pub fn current_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// The request the store's `search(kind=release, name=svcd)` receives.
///
/// `core` used to mean this query, but it now names the host-managed core
/// package catalog (ADR-0050), so the release stream is asked for by name.
/// `refresh` decides whether the store may answer from its fresh release cache
/// or has to revalidate the listing.
fn search_arguments(refresh: bool) -> Value {
    json!({ "kind": "release", "name": RELEASE_NAME, "refresh": refresh })
}

/// Ask the store which release this host should run.
///
/// `refresh` asks the store to skip its fresh-cache shortcut and revalidate the
/// release listing against the ETag. Self-upgrade passes `true`: a release
/// published a moment ago must not be hidden by `release_cache_minutes`.
pub fn check(config: &Config, refresh: bool) -> Result<Check, String> {
    if !store_installed(config)? {
        return Ok(Check {
            store: false,
            current: current_version(),
            latest: None,
            asset: None,
            sums_asset: None,
            newer: false,
        });
    }
    start_store(config)?;
    let result = tool_call(config, STORE_SEARCH, search_arguments(refresh))?;
    let listing = payload(&result).ok_or_else(|| {
        format!(
            "{}: search(kind=release, name=svcd) returned no JSON listing (is the store up to date?)",
            STORE_SEARCH
        )
    })?;
    let latest = listing
        .get("version")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("{}: the listing carries no version", STORE_SEARCH))?;
    let asset = pick_asset(&listing, &latest).ok_or_else(|| {
        format!(
            "release {} has no archive for {}",
            latest,
            crate::platform::target()
        )
    })?;
    let sums_asset = listing
        .get("sumsAsset")
        .and_then(Value::as_str)
        .map(str::to_string);
    let newer = update_available(&latest, &current_version());
    Ok(Check {
        store: true,
        current: current_version(),
        latest: Some(latest),
        asset: Some(asset),
        sums_asset,
        newer,
    })
}

/// Download, verify, unpack, install and restart. Refuses when the release is
/// already the running one; a downgrade is allowed (the caller prints the
/// comparison).
///
/// Only the full build can do this: the download arrives as a plugin blob, and
/// blob materialization is part of the HTTP face.
#[cfg(feature = "http")]
pub fn apply_remote(config: &Config) -> Result<Applied, String> {
    let check = check(config, true)?;
    if !check.store {
        return Err(format!(
            "{} is not installed: install the store component from 设置 → 系统组件, or upgrade offline with `svcd upgrade --file <archive>`",
            STORE_ID
        ));
    }
    let latest = check.latest.clone().unwrap_or_default();
    if !check.newer && latest == check.current {
        return Err(format!("already at the latest version ({})", check.current));
    }
    let asset = check.asset.clone().ok_or("no asset to download")?;
    let archive = download(config, &asset)?;
    let sums_asset = check
        .sums_asset
        .clone()
        .ok_or("the release has no SHA256SUMS asset; refusing to upgrade untrusted bytes")?;
    let sums = download(config, &sums_asset)?;
    let released = install_downloaded(config, &asset, archive, sums)?;
    report_release(&released);
    let binary = installed_binary(config)?;
    let (restarting, hint) = restart(&binary);
    Ok(Applied {
        version: latest,
        binary,
        restarting,
        hint,
    })
}

/// The lean build has no blob store, so the in-daemon download path is closed.
#[cfg(not(feature = "http"))]
pub fn apply_remote(_config: &Config) -> Result<Applied, String> {
    Err(
        "this build has no HTTP face: upgrade offline with `svcd upgrade --file <archive>`"
            .to_string(),
    )
}

/// Offline path: a local archive, optionally with its `SHA256SUMS`.
pub fn apply_file(config: &Config, archive: &Path, sums: Option<&Path>) -> Result<Applied, String> {
    let bytes =
        fs::read(archive).map_err(|error| format!("read {}: {}", archive.display(), error))?;
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("archive name: {}", archive.display()))?;
    if let Some(sums) = sums {
        let text = fs::read_to_string(sums)
            .map_err(|error| format!("read {}: {}", sums.display(), error))?;
        verify_archive(&bytes, &text, name)?;
    }
    let version = version_from_archive(name).unwrap_or_else(current_version);
    report_release(&install_archive(config, &bytes, name)?);
    let binary = installed_binary(config)?;
    let (restarting, hint) = restart(&binary);
    Ok(Applied {
        version,
        binary,
        restarting,
        hint,
    })
}

/// Anywhere under a cargo `target/` tree is a development build: replacing the
/// binaries there would overwrite the test/build outputs the process runs from.
fn is_development_tree(dir: &Path) -> bool {
    dir.components()
        .any(|part| part.as_os_str().to_string_lossy() == "target")
}

/// Where `svcd` lives after an install: a recorded `install_dir` wins, because
/// that is the tree `svcd --install` wrote and the one the aliases point into.
fn install_dir(config: &Config) -> Result<PathBuf, String> {
    if let Some(dir) = &config.settings.install_dir {
        return Ok(dir.clone());
    }
    let exe = std::env::current_exe().map_err(|error| format!("current executable: {}", error))?;
    let dir = exe
        .parent()
        .ok_or_else(|| format!("executable has no directory: {}", exe.display()))?;
    Ok(dir.to_path_buf())
}

fn installed_binary(config: &Config) -> Result<PathBuf, String> {
    Ok(install_dir(config)?.join(executable_names()[0].clone()))
}

/// Ask the store to look at the latest release and return the archive for this
/// target. `download` must name one asset; the host materializes one blob per
/// call, so the archive and `SHA256SUMS` are two calls (plugins#13).
fn tool_call(config: &Config, tool: &str, arguments: Value) -> Result<Value, String> {
    let response = channel::request_stream(
        config.paths.control_dir(),
        "registry.call",
        json!({ "name": tool, "arguments": arguments }),
        Some(CONTROL_TIMEOUT),
        || false,
        |_notification| {},
    )
    .map_err(|error| format!("svcd control request: {}", error))?;
    if let Some(error) = response.error {
        return Err(format!("{}: {}", tool, error.message));
    }
    let result = response
        .result
        .ok_or_else(|| format!("{} returned no result", tool))?;
    if let ToolReply::Error(detail) = tools_call_result(&result) {
        return Err(format!(
            "{}: {}",
            tool,
            detail.unwrap_or_else(|| "the plugin reported an error".into())
        ));
    }
    Ok(result)
}

fn control(config: &Config, method: &str, params: Value) -> Result<Value, String> {
    let response = channel::request_stream(
        config.paths.control_dir(),
        method,
        params,
        Some(CONTROL_TIMEOUT),
        || false,
        |_notification| {},
    )
    .map_err(|error| format!("svcd control request: {}", error))?;
    if let Some(error) = response.error {
        return Err(format!("{}: {}", method, error.message));
    }
    Ok(response.result.unwrap_or(Value::Null))
}

fn store_installed(config: &Config) -> Result<bool, String> {
    match control(
        config,
        "svc.status",
        json!({ "id": STORE_ID, "probe": false }),
    ) {
        Ok(_) => Ok(true),
        // `svc.status` answers an unknown service as a structured problem; the
        // message is the only stable signal the control face gives here.
        Err(error) if error.contains("unknown service") => Ok(false),
        Err(error) => Err(error),
    }
}

/// A store service the host can call without starting it: a plugin that is
/// already running, or a host-managed core that has no start/stop lifecycle.
pub(crate) fn store_ready(status: &Value) -> bool {
    status.pointer("/summary/state").and_then(Value::as_str) == Some("running")
        || status.pointer("/summary/kind").and_then(Value::as_str) == Some("core")
}

fn start_store(config: &Config) -> Result<(), String> {
    if let Ok(status) = control(
        config,
        "svc.status",
        json!({ "id": STORE_ID, "probe": false }),
    ) {
        if store_ready(&status) {
            return Ok(());
        }
    }
    control(config, "svc.start", json!({ "id": STORE_ID }))
        .map(|_| ())
        .map_err(|error| format!("cannot start {}: {}", STORE_ID, error))
}

#[cfg(feature = "http")]
fn download(config: &Config, asset: &str) -> Result<Handover, String> {
    let result = tool_call(
        config,
        STORE_DOWNLOAD,
        json!({ "kind": "release", "name": RELEASE_NAME, "asset": asset }),
    )?;
    let id = result
        .pointer("/structuredContent/$blob")
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{} returned no blob for {}", STORE_DOWNLOAD, asset))?;
    take(&config.paths, id)
}

/// The archive (or `SHA256SUMS`) the store handed over for this attempt.
///
/// The host materializes one temp blob per `download` call and nothing
/// else references it, so the entry lives exactly as long as this guard.
/// Dropping it — a verified install, a hash mismatch, a `tar` that cannot
/// unpack, a target the process may not write — removes it from the temp store
/// instead of leaving it to `temp_retention_secs` (two hours by default), which
/// is how a failed upgrade pinned 15 MB on a 30 MB `/data` (#302).
#[cfg(feature = "http")]
struct Handover {
    paths: Paths,
    id: String,
    bytes: Vec<u8>,
}

#[cfg(feature = "http")]
impl Drop for Handover {
    fn drop(&mut self) {
        crate::platform::storage::release_id(&self.paths, &self.id);
    }
}

/// Read one handover and arm its release.
///
/// The guard exists before the read, so a blob that cannot be read is still
/// removed on the way out. A missing blob is not a leak, and a failed attempt
/// stays retryable: the store downloads the archive again.
#[cfg(feature = "http")]
fn take(paths: &Paths, id: &str) -> Result<Handover, String> {
    let mut handover = Handover {
        paths: paths.clone(),
        id: id.to_string(),
        bytes: Vec::new(),
    };
    let path = crate::platform::storage::locate(paths, id)
        .map_err(|error| format!("locate blob {}: {}", id, error))?;
    handover.bytes =
        fs::read(&path).map_err(|error| format!("read blob {}: {}", path.display(), error))?;
    Ok(handover)
}

/// Verify and install one handed-over archive.
///
/// Both guards are owned here, so every exit path releases the blobs: the
/// archive once it is unpacked, both after any error.
#[cfg(feature = "http")]
fn install_downloaded(
    config: &Config,
    asset: &str,
    archive: Handover,
    sums: Handover,
) -> Result<crate::manage::ops::core_release::Unpacked, String> {
    verify_archive(&archive.bytes, &String::from_utf8_lossy(&sums.bytes), asset)?;
    install_archive(config, &archive.bytes, asset)
}

/// The release archive's `core/` directory: log what the upgrade did with the
/// system components. `eprintln!` keeps `svcd upgrade --json` parseable; in the
/// daemon (the console's upgrade route) it is the service log.
fn report_release(unpacked: &crate::manage::ops::core_release::Unpacked) {
    for line in unpacked.notes() {
        eprintln!("svcd: {}", line);
    }
    for line in unpacked.problems() {
        eprintln!("svcd: warning: {}", line);
    }
}

/// The capability's JSON payload.
///
/// `store` answers through the MCP content block: its `search` result
/// is `{"content":[{"type":"text","text":"<json>"}],"isError":false}`,
/// so the listing lives in `content[0].text`. A protocol-2 stand-in (and any
/// future plugin that predates the wrapper) hands the payload back as the raw
/// result instead; both shapes are accepted. The envelope decode is shared
/// (#620), but this face still requires exactly one text block and leaves
/// blob / structured results to the caller.
fn payload(result: &Value) -> Option<Value> {
    if result.pointer("/structuredContent/$blob").is_some() {
        return None;
    }
    if result.get("content").is_some() {
        let blocks = result.get("content").and_then(Value::as_array)?;
        if blocks.len() != 1 || blocks[0].get("type").and_then(Value::as_str) != Some("text") {
            return None;
        }
    }
    match tools_call_result(result) {
        ToolReply::Value(value) if !value.is_string() && !value.is_null() => Some(value),
        ToolReply::Raw => Some(result.clone()),
        _ => None,
    }
}

fn pick_asset(listing: &Value, version: &str) -> Option<String> {
    let target = crate::platform::target();
    let wanted = [format!("-{}.zip", target), format!("-{}.tar.gz", target)];
    let names: Vec<String> = listing
        .get("assets")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|item| {
            item.as_str()
                .map(str::to_string)
                .or_else(|| item.get("name").and_then(Value::as_str).map(str::to_string))
        })
        .collect();
    for suffix in wanted {
        let candidate = names
            .iter()
            .find(|name| name.ends_with(&suffix) && name.contains(version));
        if let Some(name) = candidate {
            return Some(name.clone());
        }
    }
    names
        .iter()
        .find(|name| name.starts_with("svcd-") && name.contains(version))
        .cloned()
}

fn verify_archive(bytes: &[u8], sums: &str, asset: &str) -> Result<(), String> {
    let expected = sums.lines().find_map(|line| {
        let mut parts = line.split_whitespace();
        let hash = parts.next()?;
        let name = parts.next()?.trim_start_matches('*');
        (name == asset).then(|| hash.to_ascii_lowercase())
    });
    let expected = expected.ok_or_else(|| format!("{} is not listed in SHA256SUMS", asset))?;
    let actual = crate::manage::hex_sha256(bytes);
    if actual != expected {
        return Err(format!(
            "sha256 mismatch for {}: expected {}, got {}",
            asset, expected, actual
        ));
    }
    Ok(())
}

/// Whether a stage/copy failure is the disk being full. `fs::copy` keeps the
/// OS text, which is localized; the numeric errno is the stable half.
fn no_space(error: &str) -> bool {
    error.contains("No space left on device") || error.contains("os error 28")
}

/// Below this much free space the full release tree plus a staged binary
/// will not fit; install only the host binary. 12 MiB is the aarch64-musl
/// tree (~5.9 MiB), the staged binary (~2.5 MiB) and a working margin.
const FULL_TREE_MIN_FREE: u64 = 12 * 1024 * 1024;

#[cfg(unix)]
fn free_bytes(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `path` is a valid NUL-terminated C string and `stat` points at
    // writable storage for the duration of the call.
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: the same two arguments are valid for statvfs.
    if unsafe { libc::statvfs(path.as_ptr(), &mut stat) } != 0 {
        return None;
    }
    Some(stat.f_bavail as u64 * stat.f_frsize as u64)
}

#[cfg(not(unix))]
fn free_bytes(_path: &Path) -> Option<u64> {
    None
}

fn low_space(dir: &Path, temp: &Path) -> bool {
    [dir, temp]
        .iter()
        .filter_map(|path| free_bytes(path))
        .min()
        .is_some_and(|free| free < FULL_TREE_MIN_FREE)
}

/// Write only the release's `svcd` member to `dest`.
///
/// The last-resort path for a full disk: the stream is decompressed and the
/// tar headers walked in memory, so no unpacked tree and no `core/` copies
/// land on `/data`. `swap` recreates the aliases from the installed binary.
fn extract_svcd(bytes: &[u8], dest: &Path) -> Result<(), String> {
    let decoder = flate2::read::GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    let entries = archive
        .entries()
        .map_err(|error| format!("read the release tar: {error}"))?;
    for entry in entries {
        let mut entry = entry.map_err(|error| format!("read a release member: {error}"))?;
        let path = entry
            .path()
            .map_err(|error| format!("read a release member path: {error}"))?;
        if path.file_name().and_then(|name| name.to_str()) != Some("svcd") {
            continue;
        }
        if !entry.header().entry_type().is_file() {
            continue;
        }
        entry
            .unpack(dest)
            .map_err(|error| format!("write {}: {error}", dest.display()))?;
        return Ok(());
    }
    Err(format!("{} is not in the release archive", dest.display()))
}

/// Unpack with the platform `tar` (GNU tar auto-detects gzip, Windows' bsdtar
/// reads both tar.gz and zip). The archive was hash-verified first; the unpack
/// is only about laying the files out without a new decoder dependency.
fn install_archive(
    config: &Config,
    bytes: &[u8],
    asset: &str,
) -> Result<crate::manage::ops::core_release::Unpacked, String> {
    let dir = install_dir(config)?;
    let dir = dir.as_path();
    if config.settings.install_dir.is_none() && is_development_tree(dir) {
        return Err(
            "refusing to upgrade a development build (started from target/): install with `svcd --install` or run the release archive"
                .to_string(),
        );
    }
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let work = config
        .paths
        .temp_dir
        .join(format!("upgrade-{}-{}", std::process::id(), stamp));
    let unpacked_dir = work.join("unpacked");
    fs::create_dir_all(&unpacked_dir)
        .map_err(|error| format!("create {}: {}", unpacked_dir.display(), error))?;
    // A device with 6.4 MB free cannot hold the compressed archive plus the
    // whole unpacked release plus a staged binary (>11 MB): stream tar.gz
    // from stdin, unpack the tree once, and let `swap` rename the main binary
    // into place instead of copying it. Peak use is the unpacked tree (~5.9 MB
    // for aarch64 musl). Core packages travel beside the binary; if installing
    // them runs out of space, that is reported as skipped, not a failed
    // host upgrade (#923).
    // On a small /data the full tree plus the staged binary does not fit.
    // The host binary is the upgrade; write just that member and leave the
    // core packages to their own catalog. Peak is one binary, not a tree.
    if bytes.starts_with(&[0x1f, 0x8b]) && low_space(dir, &config.paths.temp_dir) {
        let only = work.join("only");
        fs::create_dir_all(&only)
            .map_err(|error| format!("create {}: {}", only.display(), error))?;
        if let Err(error) = extract_svcd(bytes, &only.join("svcd")) {
            let _ = fs::remove_dir_all(&work);
            return Err(error);
        }
        eprintln!("svcd: low space on /data; installing the host binary only");
        let outcome = swap::install_files(dir, &only);
        let _ = fs::remove_dir_all(&work);
        outcome?;
        return Ok(crate::manage::ops::core_release::Unpacked::default());
    }
    let stream = streams_from_stdin(bytes);
    let archive = work.join(asset);
    if !stream {
        fs::write(&archive, bytes)
            .map_err(|error| format!("write {}: {}", archive.display(), error))?;
    }
    if let Err(error) = run_tar(bytes, &archive, &unpacked_dir) {
        let _ = fs::remove_dir_all(&work);
        return Err(error);
    }
    fs::create_dir_all(dir).map_err(|error| format!("create {}: {}", dir.display(), error))?;
    let root = unpack_root(&unpacked_dir)?;
    let mut outcome = swap::install_files(dir, &root);
    // The release tree carries the core packages next to the binary. On a
    // 30 MB /data the unpacked tree plus the staged binary can still hit
    // ENOSPC at the stage step; the binary is the upgrade, the cores are
    // already installed. Retry once without the shipped cores instead of
    // leaving the device on the old host (#923 follow-up). A normal upgrade
    // keeps installing them.
    let mut core_skipped = false;
    if let Err(error) = &outcome {
        if no_space(error) {
            let shipped = root.join(crate::manage::ops::core_release::SHIPPED_DIR);
            if shipped.is_dir() && fs::remove_dir_all(&shipped).is_ok() {
                core_skipped = true;
                eprintln!(
                    "svcd: no space for the release's core packages; installing the host only"
                );
                outcome = swap::install_files(dir, &root);
            }
        }
    }
    // Still no room: drop the unpacked tree entirely and write only the
    // `svcd` member to a staging file. Peak is one binary instead of the
    // whole release tree plus a staged copy.
    if let Err(error) = &outcome {
        if no_space(error) && bytes.starts_with(&[0x1f, 0x8b]) {
            let only = work.join("only");
            let _ = fs::remove_dir_all(&unpacked_dir);
            if fs::create_dir_all(&only).is_ok() {
                if extract_svcd(bytes, &only.join("svcd")).is_ok() {
                    core_skipped = true;
                    eprintln!("svcd: writing only the host binary to fit /data");
                    outcome = swap::install_files(dir, &only);
                }
            }
        }
    }
    // A failed swap installs nothing. Empty `core/` (or a skipped one) means
    // no cores to install; the daemon never reads them at boot.
    let unpacked = match (&outcome, core_skipped) {
        (Ok(()), false) => crate::manage::ops::core_release::unpack_from(
            &root.join(crate::manage::ops::core_release::SHIPPED_DIR),
            config,
        ),
        _ => crate::manage::ops::core_release::Unpacked::default(),
    };
    let _ = fs::remove_dir_all(&work);
    outcome?;
    Ok(unpacked)
}

/// The flags that unpack these bytes.
///
/// BusyBox `tar` — the OpenWrt default — has no auto-detection: plain `-x` reads
/// a gzip stream as a tar header and dies with `invalid tar magic`, so a device
/// upgrade failed even though `tar` was installed and the archive was intact.
/// GNU tar and Windows' bsdtar both accept the explicit `-z`; the check is on
/// the content rather than the file name because `svcd upgrade --file` accepts
/// any local archive.
fn tar_mode(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0x1f, 0x8b]) {
        "-xzf"
    } else {
        "-xf"
    }
}

/// gzip and plain tar can be read as a stream; a Windows zip needs a seekable
/// file because its central directory sits at the end.
fn streams_from_stdin(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x1f, 0x8b]) || bytes.get(257..262).is_some_and(|magic| magic == b"ustar")
}

/// Run the platform `tar` into `dir`.
///
/// gzip/tar input is streamed through stdin, so the archive itself never lands
/// in the temp tree; a Windows zip needs the archive file written by the
/// caller. The caller may still extract the whole release: on a 6.4 MB /data
/// the compressed archive plus its unpacked tree is smaller than the old
/// archive-copy plus full-tree plus staged-binary sequence (#923).
fn run_tar(bytes: &[u8], archive: &Path, dir: &Path) -> Result<(), String> {
    let stream = streams_from_stdin(bytes);
    let mut command = Command::new("tar");
    command.arg(tar_mode(bytes));
    if stream {
        command.arg("-");
    } else {
        command.arg(archive);
    }
    command
        .arg("-C")
        .arg(dir)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    if stream {
        command.stdin(Stdio::piped());
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("run tar: {}", error))?;
    let write_error = if stream {
        let mut stdin = child.stdin.take().expect("tar stdin was piped");
        stdin.write_all(bytes).err()
    } else {
        None
    };
    let output = child
        .wait_with_output()
        .map_err(|error| format!("run tar: {}", error))?;
    if write_error.is_none() && !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        let detail = detail.trim();
        if detail.is_empty() {
            return Err("tar could not unpack the archive".to_string());
        }
        return Err(format!("tar could not unpack the archive: {detail}"));
    }
    if let Some(error) = write_error {
        return Err(format!("send the archive to tar: {error}"));
    }
    Ok(())
}

fn unpack_root(dir: &Path) -> Result<PathBuf, String> {
    let binary = executable_names()[0].clone();
    if dir.join(&binary).is_file() {
        return Ok(dir.to_path_buf());
    }
    let entries =
        fs::read_dir(dir).map_err(|error| format!("read {}: {}", dir.display(), error))?;
    for entry in entries.flatten() {
        if entry.path().join(&binary).is_file() {
            return Ok(entry.path());
        }
    }
    Err(format!("{} is not in the archive", binary))
}

/// Ask for the restart after the binaries were swapped.
///
/// The installed path is what the helper must run: this process may be the
/// renamed image on Windows, and its own path already points at the new file.
/// The route is the one every restart site takes (#317), so a host that cannot
/// restart itself gets the manual command instead of a failed upgrade.
fn restart(binary: &Path) -> (bool, Option<String>) {
    let restarted = crate::selfinstall::restart_now(Some(binary));
    (restarted.helper.is_some(), restarted.hint)
}

/// A tag with a `-` suffix (`0.2.0-rc1`) is a prerelease: the console never
/// offers it, and `svcd upgrade` does not pick it up on its own.
pub fn is_prerelease(version: &str) -> bool {
    version.contains('-')
}

fn update_available(latest: &str, current: &str) -> bool {
    !is_prerelease(latest) && compare_versions(latest, current) > 0
}

fn compare_versions(left: &str, right: &str) -> i8 {
    let parse = |value: &str| -> Vec<u64> {
        value
            .split('.')
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .collect()
    };
    let left = parse(left);
    let right = parse(right);
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        if a != b {
            return if a > b { 1 } else { -1 };
        }
    }
    0
}

/// `svcd-<version>-<target>.tar.gz` -> `<version>`.
fn version_from_archive(name: &str) -> Option<String> {
    let rest = name.strip_prefix("svcd-")?;
    let (version, _) = rest.split_once('-')?;
    Some(version.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_core_store_is_ready_without_a_start() {
        assert!(store_ready(&json!({ "summary": { "kind": "core" } })));
        assert!(store_ready(
            &json!({ "summary": { "state": "running", "kind": "plugin" } })
        ));
        assert!(!store_ready(
            &json!({ "summary": { "state": "stopped", "kind": "plugin" } })
        ));
    }

    /// The store answers through the MCP content block; reading `version` off
    /// the envelope is what broke "check for updates" in the field.
    #[test]
    fn the_listing_comes_out_of_the_content_block() {
        let listing = serde_json::json!({
            "tag": "v0.1.5",
            "version": "0.1.5",
            "assets": [{"name": "SHA256SUMS", "size": 7}],
            "sumsAsset": "SHA256SUMS"
        });
        let envelope = serde_json::json!({
            "content": [{"type": "text", "text": listing.to_string()}],
            "isError": false
        });
        assert_eq!(payload(&envelope).unwrap(), listing);

        // A protocol-2 stand-in returns the payload as the raw result.
        assert_eq!(payload(&listing).unwrap(), listing);

        // An envelope whose text is not JSON is a broken answer, not a listing.
        let broken = serde_json::json!({
            "content": [{"type": "text", "text": "ok"}],
            "isError": false
        });
        assert!(payload(&broken).is_none());

        // A blob result was already rewritten into structuredContent.
        let blob = serde_json::json!({
            "content": [{"type": "text", "text": "blob abc"}],
            "structuredContent": {"$blob": "abc", "size": 3}
        });
        assert!(payload(&blob).is_none());

        // structuredContent wins over the text block (the #612 rule).
        let structured = serde_json::json!({
            "content": [{"type": "text", "text": "ignored"}],
            "structuredContent": {"version": "0.2.0"}
        });
        assert_eq!(payload(&structured).unwrap()["version"], json!("0.2.0"));

        // A null structuredContent is not declared, so the text block still counts.
        let null_structured = serde_json::json!({
            "content": [{"type": "text", "text": listing.to_string()}],
            "structuredContent": null
        });
        assert_eq!(payload(&null_structured).unwrap(), listing);
    }

    #[test]
    fn a_refresh_is_forwarded_to_the_store() {
        assert_eq!(search_arguments(true)["kind"], "release");
        assert_eq!(search_arguments(true)["name"], "svcd");
        assert_eq!(search_arguments(true)["refresh"], serde_json::json!(true));
        // `apply_remote` and the CLI check pass true; the HTTP face defaults to
        // true as well, so a published release is never hidden by the cache.
        assert_eq!(search_arguments(false)["refresh"], serde_json::json!(false));
    }

    #[test]
    fn the_last_resort_extracts_only_svcd() {
        use flate2::write::GzEncoder;
        use flate2::Compression;
        use std::io::Write;

        let temp = crate::platform::test_support::TempDir::new();
        let dir = &temp.0;
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut gz);
            for (name, body) in [
                ("pkg/svcd", &b"host"[..]),
                ("pkg/core/mcp.spk", &b"core"[..]),
            ] {
                let mut header = tar::Header::new_gnu();
                header.set_path(name).expect("path");
                header.set_size(body.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                builder.append(&header, body).expect("append");
            }
        }
        let bytes = gz.finish().expect("finish");
        let dest = dir.join("svcd");
        extract_svcd(&bytes, &dest).expect("extract");
        assert_eq!(std::fs::read(&dest).expect("read"), b"host");
        assert!(!dir.join("core").exists());
    }

    #[test]
    fn a_full_disk_is_recognized_for_the_coreless_retry() {
        assert!(no_space(
            "stage /data/svcd/svcd.new: No space left on device (os error 28)"
        ));
        assert!(no_space("write failed: os error 28"));
        assert!(!no_space(
            "stage /data/svcd/svcd.new: Permission denied (os error 13)"
        ));
    }

    #[test]
    fn versions_compare_numerically() {
        assert_eq!(compare_versions("0.2.0", "0.1.9"), 1);
        assert_eq!(compare_versions("0.1.10", "0.1.9"), 1);
        assert_eq!(compare_versions("0.1.5", "0.1.5"), 0);
        assert_eq!(compare_versions("0.1.5", "0.2.0"), -1);
    }

    #[test]
    fn a_prerelease_is_never_an_update() {
        assert!(update_available("0.2.0", "0.1.9"));
        assert!(!update_available("0.2.0-rc1", "0.1.9"));
        assert!(!update_available("0.1.5", "0.1.5"));
        assert!(is_prerelease("0.2.0-rc1"));
        assert!(!is_prerelease("0.2.0"));
    }

    #[test]
    fn the_version_line_names_the_build() {
        let line = version_line();
        assert!(line.starts_with("svcd "));
        assert!(line.contains(env!("CARGO_PKG_VERSION")));
        assert!(line.contains(crate::platform::target()));
        let features = format!("features {})", crate::platform::features::enabled_list());
        assert!(line.ends_with(&features), "version line: {line}");
    }

    #[test]
    fn a_sums_line_must_name_the_archive() {
        let sums = "aa  other.zip\nbb  svcd-0.2.0-x86_64-unknown-linux-gnu.tar.gz\n";
        assert!(verify_archive(b"x", sums, "svcd-0.2.0-x86_64-unknown-linux-gnu.tar.gz").is_err());
        let good = crate::manage::hex_sha256(b"payload");
        let sums = format!("{}  svcd-0.2.0-x.tar.gz\n", good);
        assert!(verify_archive(b"payload", &sums, "svcd-0.2.0-x.tar.gz").is_ok());
        assert!(verify_archive(b"payload", &sums, "svcd-0.3.0-x.tar.gz").is_err());
    }

    /// A staged handover the way the store leaves one: the bytes are imported
    /// as a `sha256:` blob under `<temp>` and the caller only holds the id.
    #[cfg(feature = "http")]
    fn hand_over(config: &Config, bytes: &[u8]) -> (Handover, std::path::PathBuf) {
        let meta = crate::platform::storage::put(&config.paths, bytes).expect("put blob");
        let path = crate::platform::storage::locate(&config.paths, &meta.id).expect("blob path");
        let handover = take(&config.paths, &meta.id).expect("take blob");
        (handover, path)
    }

    /// A config that owns its whole tree and has a real install target, so
    /// `install_archive` gets past the development-build refusal.
    #[cfg(feature = "http")]
    fn upgrade_config(root: &std::path::Path) -> Config {
        let settings = crate::platform::settings::Settings {
            install_dir: Some(root.join("install")),
            ..Default::default()
        };
        let config = Config::with_paths(settings, None, Paths::under(root));
        // The core release runs the same `verify` as `plugin install --core`.
        crate::manage::test_support::install_test_trust(&config.paths.trust_dir);
        config
    }

    /// A signed core package, the way the release archive carries one.
    #[cfg(feature = "http")]
    fn signed_core_package() -> Vec<u8> {
        let payload = b"#!/bin/sh\n".to_vec();
        let config = b"model = \"x\"\n".to_vec();
        let manifest = crate::manage::test_support::core_manifest(
            "demo",
            "1.0.0",
            crate::platform::target(),
            &[
                ("payload/bin/demo", payload.clone(), 0o755),
                ("config/config", config.clone(), 0o644),
            ],
        );
        crate::manage::test_support::package_from(
            &crate::manage::test_support::test_signing_key(),
            "test",
            &manifest,
            &[
                ("payload/bin/demo", payload, 0o755),
                ("config/config", config, 0o644),
            ],
        )
    }

    /// #302: the handover is a one-shot input. It must not outlive the attempt,
    /// because the retention sweep runs hours later.
    #[cfg(feature = "http")]
    #[test]
    fn a_handover_is_released_when_it_ends() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-upgrade");
        let config = upgrade_config(temp.path());
        let (handover, path) = hand_over(&config, b"archive bytes");
        assert!(path.is_file());
        drop(handover);
        assert!(
            !path.exists(),
            "a consumed handover must not wait for the retention sweep"
        );
    }

    /// The reported failure: `tar could not unpack` left the 15 MB archive in
    /// `<temp>` for two hours.
    #[cfg(feature = "http")]
    #[test]
    fn an_unpack_that_fails_releases_the_archive() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-upgrade");
        let config = upgrade_config(temp.path());
        let asset = "svcd-0.9.0-x86_64-unknown-linux-gnu.tar.gz";
        let bytes = b"this is not a tar archive";
        let sums = format!("{}  {}\n", crate::manage::hex_sha256(bytes), asset);
        let (archive, archive_path) = hand_over(&config, bytes);
        let (sums, sums_path) = hand_over(&config, sums.as_bytes());
        let error = install_downloaded(&config, asset, archive, sums)
            .expect_err("tar cannot unpack a file that is not an archive");
        assert!(error.contains("tar could not unpack"), "{error}");
        assert!(!archive_path.exists(), "the archive stays in temp");
        assert!(!sums_path.exists(), "SHA256SUMS stays in temp");
    }

    /// A hash that does not match the archive ends the attempt before anything
    /// is written, and releases both handovers.
    #[cfg(feature = "http")]
    #[test]
    fn a_rejected_hash_releases_both_handovers() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-upgrade");
        let config = upgrade_config(temp.path());
        let asset = "svcd-0.9.0-x86_64-unknown-linux-gnu.tar.gz";
        let (archive, archive_path) = hand_over(&config, b"the archive");
        let wrong = format!("{}  {}\n", "0".repeat(64), asset);
        let (sums, sums_path) = hand_over(&config, wrong.as_bytes());
        let error = install_downloaded(&config, asset, archive, sums)
            .expect_err("a hash that does not match the archive is refused");
        assert!(error.contains("sha256 mismatch"), "{error}");
        assert!(!archive_path.exists());
        assert!(!sums_path.exists());
    }

    /// BusyBox `tar` answers `invalid tar magic` for a gzip stream read as a
    /// plain tar, which is what a device upgrade hit (#302).
    #[test]
    fn a_gzipped_archive_is_unpacked_with_explicit_gzip() {
        assert_eq!(tar_mode(&[0x1f, 0x8b, 0x08, 0x00]), "-xzf");
        assert_eq!(tar_mode(b"PK\x03\x04"), "-xf", "a Windows zip asset");
        assert_eq!(tar_mode(&[0u8; 512]), "-xf", "a plain tar");
        assert_eq!(tar_mode(b""), "-xf");
        assert!(streams_from_stdin(&[0x1f, 0x8b, 0x08, 0x00]));
        assert!(!streams_from_stdin(b"PK\x03\x04"));
        let mut tar = [0u8; 512];
        tar[257..262].copy_from_slice(b"ustar");
        assert!(streams_from_stdin(&tar));
    }

    /// The unpack path end to end: a real gzip archive, the platform `tar`, and
    /// an install tree that receives the binary.
    #[cfg(feature = "http")]
    #[test]
    fn a_gzipped_release_unpacks_and_installs() {
        let temp = crate::platform::test_support::TempDir::with_prefix("svcd-upgrade");
        let config = upgrade_config(temp.path());
        let asset = "svcd-0.9.0-x86_64-unknown-linux-gnu.tar.gz";
        let bytes = gzipped_release(&config);
        let (archive, archive_path) = hand_over(&config, &bytes);
        let sums = format!("{}  {}\n", crate::manage::hex_sha256(&bytes), asset);
        let (sums, sums_path) = hand_over(&config, sums.as_bytes());
        let released =
            install_downloaded(&config, asset, archive, sums).expect("a verified release installs");
        assert_eq!(released.installed, vec!["demo@1.0.0"], "{released:?}"); // The archive's `core/` directory is released into the data root by the
                                                                            // upgrade, not by the next daemon start (ADR-0050).
        let plugin = config.paths.cores_dir.join("demo");
        assert_eq!(
            fs::read_to_string(plugin.join("current")).expect("current"),
            "1.0.0"
        );
        assert!(plugin.join("enabled").is_file());
        assert!(plugin.join("1.0.0").join("payload/bin/demo").is_file());
        assert!(!archive_path.exists(), "the archive stays in temp");
        assert!(!sums_path.exists(), "SHA256SUMS stays in temp");
        let install_dir = config.settings.install_dir.clone().expect("install dir");
        let installed = install_dir.join(executable_names()[0].clone());
        assert!(installed.is_file(), "{} is missing", installed.display());
        for name in executable_names() {
            let path = install_dir.join(name);
            assert!(
                path.is_file(),
                "{} is missing after an upgrade",
                path.display()
            );
        }
        // #304: every installed name is one inode, the way the release archive
        // and `svcd --install` both leave them (`stat -c '%h %s'` shows
        // `<names> <size>`). The name list grows with new aliases, so the
        // expected link count comes from the same source the installer reads.
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let links = fs::metadata(&installed).expect("metadata");
            assert_eq!(
                links.nlink(),
                executable_names().len() as u64,
                "the archive's hard links did not survive"
            );
        }
        let work: Vec<_> = fs::read_dir(&config.paths.temp_dir)
            .expect("temp dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .filter(|name| name.starts_with("upgrade-"))
            .collect();
        assert!(work.is_empty(), "the unpack tree stays behind: {work:?}");
    }

    /// Build the archive the release workflow ships, with the same platform
    /// `tar` the upgrade path calls.
    #[cfg(feature = "http")]
    fn gzipped_release(config: &Config) -> Vec<u8> {
        let names = executable_names();
        let binary = names[0].clone();
        let staging = config.paths.temp_dir.join("staging");
        // The real release archive has a `svcd-<version>-<target>/` root; keep
        // that shape so a member name that only works for a flat archive cannot
        // pass this test.
        let release = staging.join("svcd-0.9.0-x86_64-unknown-linux-gnu");
        fs::create_dir_all(release.join("core")).expect("staging");
        fs::write(release.join(&binary), b"pretend binary").expect("binary");
        fs::write(
            release.join("core").join("demo-1.0.0.spk"),
            signed_core_package(),
        )
        .expect("core package");
        // The release ships the aliases as hard links to the binary
        // (`tools/package_release.py`), and `tar` restores them as links.
        for name in &names[1..] {
            super::swap::link_or_copy(&release.join(&binary), &release.join(name));
        }
        let archive = config.paths.temp_dir.join("release.tar.gz");
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&staging)
            .arg(release.file_name().expect("release name"))
            .status()
            .expect("run tar");
        assert!(status.success(), "tar could not create the archive");
        let bytes = fs::read(&archive).expect("read archive");
        let _ = fs::remove_dir_all(&staging);
        let _ = fs::remove_file(&archive);
        bytes
    }

    #[test]
    fn the_archive_name_carries_the_version() {
        assert_eq!(
            version_from_archive("svcd-0.2.0-x86_64-pc-windows-msvc.zip").as_deref(),
            Some("0.2.0")
        );
        assert_eq!(version_from_archive("weird.zip"), None);
    }
}
