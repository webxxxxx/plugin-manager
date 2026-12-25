//! Manifest parsing and field validation: schema, protocol, compat, lifecycle,
//! hooks and the paths they point at.

use super::*;

use super::capability::{check_capability_delivery, check_capability_names, check_modes};
use super::tray::check_tray;
use crate::kernel::registry::{valid_id, Ready};
use crate::manage::model::manifest::PostInstall;

/// Icon ceilings: one file per format, and the whole icon set stays small
/// enough that it never competes with the payload budget.
pub(crate) const MAX_ICON_BYTES: u64 = 1024 * 1024;
pub(crate) const MAX_ICONS_TOTAL_BYTES: u64 = 2 * 1024 * 1024;

pub fn parse_manifest(bytes: &[u8]) -> Result<Manifest, ProblemError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|error| Problem::Invalid.error(error.to_string()))?;
    preflight(&value)?;
    let m: Manifest = serde_json::from_value(value).map_err(|error| {
        // A data error (unknown field, wrong shape) is also what a manifest
        // written for a newer svcd looks like to this build; adding the hint
        // here keeps the original serde detail first (#462).
        let hint = if error.classify() == serde_json::error::Category::Data {
            " — if this package was built for a newer svcd, upgrade svcd first"
        } else {
            ""
        };
        Problem::Invalid.error(format!("{error}{hint}"))
    })?;
    check_schema(&m)?;
    check_identity(&m)?;
    if m.protocol == 0 || m.protocol > MAX_PROTOCOL {
        return Err(Problem::Invalid.error(format!("unsupported protocol {}", m.protocol)));
    }
    if !m.platform.contains('-') {
        return Err(Problem::UnsupportedPlatform.error("platform must be a target triple"));
    }
    check_version(&m.version)?;
    check_attribution(&m)?;
    check_category(&m)?;
    check_modes(&m)?;
    if !m.is_composite() && m.exec.is_none() {
        return Err(Problem::Invalid.error(
            "manifest is missing exec.path; a single plugin needs one, a composite app declares components[]",
        ));
    }
    check_components(&m)?;
    Ok(m)
}

/// 复合包的组件引用锁（#952/#954 共用）；单插件清单的 components 为空。
pub(super) fn check_components(manifest: &Manifest) -> Result<(), ProblemError> {
    let mut seen = BTreeSet::new();
    for reference in &manifest.components {
        let identity = crate::manage::model::component::ComponentIdentity::from_ref(reference);
        identity.validate().map_err(|error| {
            Problem::Invalid.error(format!("components[{}]: {}", reference.id, error.detail()))
        })?;
        if !seen.insert(reference.id.as_str()) {
            return Err(Problem::Invalid.error(format!("duplicate component id: {}", reference.id)));
        }
        if reference.platform != manifest.platform {
            return Err(Problem::UnsupportedPlatform.error(format!(
                "component {} is for {}, app is for {}",
                reference.id, reference.platform, manifest.platform
            )));
        }
    }
    Ok(())
}

/// 展示分类（#513）：形态只由 `kernel::category` 判，插件清单与服务/flow 定义
/// 共用同一条规则，两个加载器不会漂移。错误点名 `category` 与值。
fn check_category(manifest: &Manifest) -> Result<(), ProblemError> {
    match manifest.category.as_deref() {
        Some(category) => crate::kernel::category::shape_problem(category)
            .map_or(Ok(()), |reason| {
                Err(Problem::Invalid.error(format!("category {reason}")))
            }),
        None => Ok(()),
    }
}

/// The compatibility contract (#462): read the fields that decide whether this
/// daemon can understand the manifest **before** deserializing it, so a newer
/// schema or a higher `minSvcd` reports "upgrade svcd" instead of the serde
/// error for the first field this build cannot parse.
fn preflight(value: &serde_json::Value) -> Result<(), ProblemError> {
    if let Some(schema) = value.get("schema").and_then(serde_json::Value::as_u64) {
        if schema > u64::from(MAX_SCHEMA) {
            return Err(Problem::Invalid.error(format!(
                "plugin manifest schema {schema} needs a newer svcd; this daemon reads schema \
                 {MAX_SCHEMA} — upgrade svcd first"
            )));
        }
    }
    let Some(min) = value.get("minSvcd").and_then(serde_json::Value::as_str) else {
        return Ok(());
    };
    if !valid_version(min) {
        return Err(Problem::Invalid.error(format!("minSvcd is not semver: {min}")));
    }
    if compare_versions(min, env!("CARGO_PKG_VERSION")) > 0 {
        return Err(Problem::Invalid.error(format!(
            "plugin requires svcd >= {min}; this daemon is {} — upgrade svcd first",
            env!("CARGO_PKG_VERSION")
        )));
    }
    Ok(())
}

fn compare_versions(left: &str, right: &str) -> i8 {
    for (left, right) in left.split('.').zip(right.split('.')) {
        let (Ok(a), Ok(b)) = (left.parse::<u64>(), right.parse::<u64>()) else {
            return 0;
        };
        if a != b {
            return if a > b { 1 } else { -1 };
        }
    }
    0
}

fn check_min_svcd(manifest: &Manifest) -> Result<(), ProblemError> {
    if let Some(min) = &manifest.min_svcd {
        if !valid_version(min) {
            return Err(Problem::Invalid.error(format!("minSvcd is not semver: {min}")));
        }
    }
    Ok(())
}

/// Attribution fields the store displays. They are optional, but a present
/// value has to be safe to render and small enough to stay a manifest detail:
/// a URL that is not http(s) becomes a `javascript:` link in the store, and an
/// unbounded string turns a 5 KiB manifest into a payload.
///
/// `detailUrl` is https-only on purpose: it is fetched by the store, so an
/// `http://` address would either be a plaintext dependency or a feature the
/// store silently refuses to use. `homepage` and `author.url` are only opened
/// in a browser tab and may use http.
const MAX_URL_CHARS: usize = 2048;
const MAX_AUTHOR_CHARS: usize = 128;
const MAX_LICENSE_CHARS: usize = 64;

fn check_attribution(manifest: &Manifest) -> Result<(), ProblemError> {
    if let Some(author) = &manifest.author {
        let name = author.name.trim();
        if name.is_empty() || name.chars().count() > MAX_AUTHOR_CHARS {
            return Err(Problem::Invalid.error(format!(
                "author.name must be 1..={MAX_AUTHOR_CHARS} characters"
            )));
        }
        if name.chars().any(char::is_control) {
            return Err(Problem::Invalid.error("author.name must not contain control characters"));
        }
        if let Some(url) = &author.url {
            check_url("author.url", url, false)?;
        }
    }
    if let Some(homepage) = &manifest.homepage {
        check_url("homepage", homepage, false)?;
    }
    if let Some(detail) = &manifest.detail_url {
        check_url("detailUrl", detail, true)?;
    }
    if let Some(license) = &manifest.license {
        let license = license.trim();
        if license.is_empty() || license.chars().count() > MAX_LICENSE_CHARS {
            return Err(Problem::Invalid.error(format!(
                "license must be 1..={MAX_LICENSE_CHARS} characters"
            )));
        }
        if license.chars().any(char::is_control) {
            return Err(Problem::Invalid.error("license must not contain control characters"));
        }
    }
    Ok(())
}

/// An absolute http(s) URL with a host. Not a full RFC parser: the store does
/// the strict parsing and private-address checks before it fetches anything;
/// this only keeps a manifest from carrying a scheme that must never become a
/// link.
fn check_url(field: &str, value: &str, https_only: bool) -> Result<(), ProblemError> {
    let value = value.trim();
    if value.chars().count() > MAX_URL_CHARS {
        return Err(Problem::Invalid.error(format!("{field} exceeds {MAX_URL_CHARS} characters")));
    }
    if value.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(
            Problem::Invalid.error(format!("{field} contains whitespace or control characters"))
        );
    }
    let https = value.strip_prefix("https://");
    let http = value.strip_prefix("http://");
    let rest = match (https, http) {
        (Some(rest), _) => rest,
        (None, Some(rest)) if !https_only => rest,
        (None, Some(_)) => {
            return Err(Problem::Invalid.error(format!(
                "{field} must use https (the store only fetches https)"
            )))
        }
        (None, None) => {
            return Err(Problem::Invalid.error(format!("{field} must be an absolute http(s) URL")))
        }
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if host.is_empty() || host.contains('@') {
        return Err(Problem::Invalid.error(format!("{field} has no host or carries credentials")));
    }
    Ok(())
}

/// `id` is the plugin identity and `name` is only a display name. A package
/// without `id` predates schema 1 or was hand-assembled; either way the fix is
/// the bundler, so the error says so instead of guessing an id.
fn check_identity(manifest: &Manifest) -> Result<(), ProblemError> {
    let Some(id) = manifest.id.as_deref() else {
        return Err(Problem::Invalid
            .error("schema 1 requires an id; repack with `plugin bundle --id <id>`"));
    };
    if !valid_id(id) {
        return Err(Problem::Invalid.error(format!(
            "invalid plugin id: {} (expected [a-z0-9][a-z0-9_-]{{0,63}})",
            id
        )));
    }
    if crate::kernel::registry::is_reserved_id(id) {
        return Err(Problem::Invalid.error(format!(
            "id \"{}\" is reserved by the daemon and cannot be used as a plugin id",
            id
        )));
    }
    if !valid_display_name(&manifest.name) {
        return Err(Problem::Invalid.error(
            "name is the display name: it must be non-empty, at most 128 characters and free of \
             control characters",
        ));
    }
    Ok(())
}

/// The display name may be any UTF-8 (Chinese included); only emptiness, the
/// length ceiling and control characters are rejected.
pub fn valid_display_name(s: &str) -> bool {
    !s.is_empty() && s.chars().count() <= 128 && !s.chars().any(char::is_control)
}

pub fn valid_version(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

fn check_version(value: &str) -> Result<(), ProblemError> {
    if !valid_version(value) {
        return Err(Problem::Invalid.error(format!("version is not semver: {}", value)));
    }
    Ok(())
}

/// Validate every cross-reference a manifest makes, including the hook and
/// capability rules the install path enforces separately. The bundler calls
/// this before writing so authoring mistakes fail early.
pub fn validate_manifest(manifest: &Manifest) -> Result<(), ProblemError> {
    check_schema(manifest)?;
    check_modes(manifest)?;
    super::composite::validate(manifest)?;
    check_min_svcd(manifest)?;
    check_attribution(manifest)?;
    let ready = check_ready(manifest)?;
    check_capabilities_with_exec(manifest)?;
    check_compat(manifest)?;
    if manifest.files.is_empty() {
        return Err(Problem::Invalid.error("package has no payload files"));
    }
    check_manifest_paths(manifest)?;
    check_icons(manifest)?;
    check_tray(manifest)?;
    check_hooks(manifest)?;
    check_lifecycle(manifest)?;
    check_remain_after_exit(manifest, ready)?;
    check_interpreter(manifest)?;
    if let Some(ui) = &manifest.ui {
        if ui.kind == "web" {
            let entry = ui.entry.as_deref().unwrap_or("index.html");
            let path = format!("payload/web/{}", entry);
            check_path(&path)?;
            if !manifest.files.iter().any(|file| file.path == path) {
                return Err(Problem::Invalid.error(format!("ui entry is not in files[]: {}", path)));
            }
        }
    }
    check_capability_names(manifest)?;
    Ok(())
}

fn check_schema(manifest: &Manifest) -> Result<(), ProblemError> {
    if manifest.schema != MAX_SCHEMA {
        return Err(Problem::Invalid.error(format!(
            "unsupported manifest schema {}: this daemon reads schema {} only (packages written \
             for the old 1/2/3 line also lack the required `id`); repack with `plugin bundle`",
            manifest.schema, MAX_SCHEMA
        )));
    }
    Ok(())
}

/// Package icons: `icons` names one payload file per format. The size ceilings
/// keep a package from smuggling a 100 MiB bitmap through the icon field; the
/// bytes themselves are magic-checked where the payload is available.
fn check_icons(manifest: &Manifest) -> Result<(), ProblemError> {
    let Some(icons) = &manifest.icons else {
        return Ok(());
    };
    if icons.entries().next().is_none() {
        return Err(
            Problem::Invalid.error("icons must declare at least one of png, ico, icns or svg")
        );
    }
    let mut total = 0u64;
    for (format, path) in icons.entries() {
        check_path(path)?;
        let entry = manifest
            .files
            .iter()
            .find(|file| file.path == path)
            .ok_or_else(|| {
                Problem::Invalid.error(format!("icons.{} is not in files[]: {}", format, path))
            })?;
        if entry.size > MAX_ICON_BYTES {
            return Err(Problem::TooLarge.error(format!(
                "icons.{} is {} bytes; the per-icon ceiling is {}",
                format, entry.size, MAX_ICON_BYTES
            )));
        }
        total += entry.size;
    }
    if total > MAX_ICONS_TOTAL_BYTES {
        return Err(Problem::TooLarge.error(format!(
            "icons total {} bytes; the ceiling is {}",
            total, MAX_ICONS_TOTAL_BYTES
        )));
    }
    Ok(())
}

fn check_compat(manifest: &Manifest) -> Result<(), ProblemError> {
    let kernel_module = manifest
        .files
        .iter()
        .any(|file| file.path.to_ascii_lowercase().ends_with(".ko"));
    match &manifest.compat {
        Some(spec) => {
            if spec.devices.is_empty() {
                return Err(Problem::Invalid.error(
                    "compat.devices must not be empty; omit compat for a universal package",
                ));
            }
            if spec.devices.len() > 64 {
                return Err(Problem::Invalid.error("compat.devices lists more than 64 ids"));
            }
            let mut seen = BTreeSet::new();
            for device in &spec.devices {
                crate::platform::compat::validate_device_id(device).map_err(|error| {
                    Problem::Invalid.error(format!("compat.devices: {}", error))
                })?;
                if !seen.insert(device) {
                    return Err(
                        Problem::Invalid.error(format!("duplicate compat device id: {}", device))
                    );
                }
            }
        }
        None => {
            if kernel_module {
                return Err(Problem::Invalid.error(
                    "the package contains a kernel module (.ko) but declares no compat.devices; \
                     kernel modules only run on the device generation they were built for",
                ));
            }
        }
    }
    Ok(())
}

fn check_ready(manifest: &Manifest) -> Result<Ready, ProblemError> {
    let Some(exec) = manifest.exec.as_ref() else {
        // 复合应用包没有单一 exec；子插件各自在自己的清单里声明 ready。
        return Ok(Ready::Exec);
    };
    crate::kernel::registry::ready_from(
        exec.ready.as_deref(),
        exec.port,
        exec.probe_addr.as_deref(),
    )
    .map_err(|error| Problem::Invalid.error(error.to_string()))
}

/// The delivery rule plus the parts only a package can be held to: the action
/// exists in `files[]`, its path is well formed, and its timeout is within the
/// host's bounds. The scan cannot check these — it reads an installed tree, not
/// a package — which is why they live beside the rule instead of inside it.
fn check_capabilities_with_exec(manifest: &Manifest) -> Result<(), ProblemError> {
    check_capability_delivery(manifest)?;
    for capability in &manifest.capabilities {
        let Some(hook) = capability.hook.as_ref() else {
            continue;
        };
        check_path(&hook.path)?;
        if !manifest.files.iter().any(|file| file.path == hook.path) {
            return Err(Problem::Invalid.error(format!(
                "capabilities[{}].hook is not in files[]: {}",
                capability.name, hook.path
            )));
        }
        if let Some(timeout) = hook.timeout {
            if timeout == 0 || timeout > 300 {
                return Err(Problem::Invalid.error(format!(
                    "capabilities[{}].hook.timeout must be between 1 and 300 seconds",
                    capability.name
                )));
            }
        }
    }
    Ok(())
}

fn check_lifecycle(manifest: &Manifest) -> Result<(), ProblemError> {
    let Some(lifecycle) = &manifest.lifecycle else {
        return Ok(());
    };
    let mut declared = false;
    for (name, hook, max_seconds) in [
        ("start", lifecycle.start.as_ref(), 300u64),
        ("started", lifecycle.started.as_ref(), 300u64),
        ("stop", lifecycle.stop.as_ref(), 300u64),
        ("status", lifecycle.status.as_ref(), 30u64),
    ] {
        let Some(hook) = hook else {
            continue;
        };
        declared = true;
        check_path(&hook.path)?;
        if !manifest.files.iter().any(|file| file.path == hook.path) {
            return Err(Problem::Invalid.error(format!(
                "lifecycle.{} is not in files[]: {}",
                name, hook.path
            )));
        }
        if let Some(timeout) = hook.timeout {
            if timeout == 0 || timeout > max_seconds {
                return Err(Problem::Invalid.error(format!(
                    "lifecycle.{}.timeout must be between 1 and {} seconds",
                    name, max_seconds
                )));
            }
        }
        for argument in &hook.args {
            check_argument("lifecycle", name, argument)?;
        }
        for (key, value) in &hook.env {
            check_argument("lifecycle", name, key)?;
            check_argument("lifecycle", name, value)?;
        }
    }
    if !declared {
        return Err(
            Problem::Invalid.error("lifecycle declares no start, started, stop or status action")
        );
    }
    Ok(())
}

/// One-shot plugins reuse ADR-0006 unchanged: a clean exit keeps the service
/// `Running` with no pid, and a non-zero exit still fails. The rejected pairings
/// live in [`crate::kernel::peer::one_shot_conflict`] — one rule shared with the
/// core definition loader, so the reason cannot drift between the two.
///
/// The installer's verify step and the boot-time scan both read a manifest, so
/// this rule lives here once (like [`check_capability_delivery`]); `ready` is
/// the value [`check_ready`] already parsed, not a second parse.
pub(crate) fn check_remain_after_exit(
    manifest: &Manifest,
    ready: Ready,
) -> Result<(), ProblemError> {
    if !manifest.remain_after_exit {
        return Ok(());
    }
    let started = manifest
        .lifecycle
        .as_ref()
        .is_some_and(|lifecycle| lifecycle.started.is_some());
    match crate::kernel::peer::one_shot_conflict(ready, manifest.protocol, started) {
        Some(reason) => Err(Problem::Invalid.error(reason)),
        None => Ok(()),
    }
}

fn check_interpreter(manifest: &Manifest) -> Result<(), ProblemError> {
    let Some(interpreter) = &manifest.interpreter else {
        return Ok(());
    };
    if !crate::manage::check::interpreter::valid_name(&interpreter.name) {
        return Err(Problem::Invalid.error(format!(
            "interpreter.name {:?} is not a bare name (no paths or spaces)",
            interpreter.name
        )));
    }
    if let Some(version) = &interpreter.version {
        crate::manage::check::interpreter::validate_constraint(version)
            .map_err(|error| Problem::Invalid.error(format!("interpreter.version: {}", error)))?;
    }
    for argument in &interpreter.args {
        check_argument("interpreter", &interpreter.name, argument)?;
    }
    Ok(())
}

fn check_argument(section: &str, name: &str, value: &str) -> Result<(), ProblemError> {
    if value.contains('\0') {
        return Err(Problem::Invalid.error(format!("{} {} contains a NUL byte", section, name)));
    }
    Ok(())
}

/// `true` when the manifest actually names at least one hook; an empty
/// `"hooks": {}` object is not an install-time hook package.
pub fn declares_hooks(manifest: &Manifest) -> bool {
    manifest
        .hooks
        .as_ref()
        .map(|hooks| !hooks.script_paths().is_empty())
        .unwrap_or(false)
}

/// Hooks are package-signed executables under `hooks/`; the manifest path is
/// resolved inside the installed version directory at run time. Capability
/// calls are declarative, so they are validated against the manifest's own
/// capability list and need no `allow_hooks` opt-in.
pub(crate) fn check_hooks(manifest: &Manifest) -> Result<(), ProblemError> {
    let Some(hooks) = manifest.hooks.as_ref() else {
        return Ok(());
    };
    if let Some(path) = hooks.pre_remove.as_deref() {
        check_hook_path(manifest, "preRemove", path)?;
    }
    match &hooks.post_install {
        None => {}
        Some(PostInstall::Script(path)) => check_hook_path(manifest, "postInstall", path)?,
        Some(PostInstall::Actions(actions)) => {
            if actions.is_empty() {
                return Err(Problem::Invalid
                    .error("hooks.postInstall actions must not be empty"));
            }
            for (index, action) in actions.iter().enumerate() {
                match (&action.script, &action.call) {
                    (Some(path), None) => {
                        if action.arguments.is_some() {
                            return Err(Problem::Invalid.error(format!(
                                "hooks.postInstall[{index}] script action cannot carry arguments"
                            )));
                        }
                        check_hook_path(manifest, "postInstall", path)?;
                    }
                    (None, Some(call)) => {
                        if call.trim().is_empty() || call != call.trim() {
                            return Err(Problem::Invalid.error(format!(
                                "hooks.postInstall[{index}].call must be a non-empty capability name"
                            )));
                        }
                        if call.starts_with("svc.") {
                            return Err(Problem::Invalid.error(format!(
                                "hooks.postInstall[{index}].call may not call host svc.*: {call}"
                            )));
                        }
                        if !manifest.capabilities.iter().any(|cap| cap.name == *call) {
                            return Err(Problem::Invalid.error(format!(
                                "hooks.postInstall[{index}].call is not declared by this package: {call}"
                            )));
                        }
                        if action
                            .arguments
                            .as_ref()
                            .is_some_and(|value| !value.is_object())
                        {
                            return Err(Problem::Invalid.error(format!(
                                "hooks.postInstall[{index}].arguments must be an object"
                            )));
                        }
                    }
                    _ => {
                        return Err(Problem::Invalid.error(format!(
                            "hooks.postInstall[{index}] must declare exactly one of script or call"
                        )));
                    }
                }
            }
        }
    }
    Ok(())
}

fn check_hook_path(manifest: &Manifest, name: &str, path: &str) -> Result<(), ProblemError> {
    check_path(path)?;
    if !path.starts_with("hooks/") {
        return Err(Problem::Invalid.error(format!(
            "{} must be under hooks/: {}",
            name, path
        )));
    }
    let file = manifest
        .files
        .iter()
        .find(|file| file.path == path)
        .ok_or_else(|| {
            Problem::Invalid.error(format!("{} is not in files[]: {}", name, path))
        })?;
    check_hook_executable(name, path, file.mode)?;
    Ok(())
}

fn check_hook_executable(name: &str, path: &str, mode: u32) -> Result<(), ProblemError> {
    #[cfg(unix)]
    {
        if mode & 0o111 == 0 {
            return Err(Problem::Invalid.error(format!("{} must be executable: {}", name, path)));
        }
    }
    #[cfg(not(unix))]
    {
        // Windows has no exec bit; the hook runner rejects a file that is not
        // .exe/.cmd/.bat when it actually runs it.
        let _ = (name, path, mode);
    }
    Ok(())
}

pub(crate) fn check_manifest_paths(manifest: &Manifest) -> Result<(), ProblemError> {
    if let Some(exec) = manifest.exec.as_ref() {
        check_path(&exec.path)?;
        if !manifest.files.iter().any(|file| file.path == exec.path) {
            return Err(
                Problem::Invalid.error(format!("exec.path is not in files[]: {}", exec.path))
            );
        }
    } else if !manifest.is_composite() {
        return Err(
            Problem::Invalid.error("manifest is missing exec.path; a single plugin needs one")
        );
    }
    if let Some(config) = &manifest.config {
        check_path(config)?;
        if !manifest.files.iter().any(|file| &file.path == config) {
            return Err(Problem::Invalid.error(format!("config is not in files[]: {}", config)));
        }
    }
    if let Some(check) = &manifest.config_check {
        check_path(&check.path)?;
        if !manifest.files.iter().any(|file| file.path == check.path) {
            return Err(Problem::Invalid.error(format!(
                "configCheck.path is not in files[]: {}",
                check.path
            )));
        }
        let config = manifest.config.as_deref().unwrap_or("config/config");
        if !manifest.files.iter().any(|file| file.path == config) {
            return Err(Problem::Invalid.error("configCheck is declared but config is missing"));
        }
    }
    if let Some(schema) = crate::manage::model::config_schema::schema_path(manifest, |path| {
        manifest.files.iter().any(|file| file.path == path)
    }) {
        check_path(&schema)?;
        if !manifest.files.iter().any(|file| file.path == schema) {
            return Err(
                Problem::Invalid.error(format!("configSchema is not in files[]: {}", schema))
            );
        }
        let config = manifest.config.as_deref().unwrap_or("config/config");
        if !manifest.files.iter().any(|file| file.path == config) {
            return Err(Problem::Invalid.error("configSchema is declared but config is missing"));
        }
        if schema == config {
            return Err(Problem::Invalid
                .error("configSchema must name a separate file, not the config template"));
        }
    }
    if let Some(ui) = &manifest.ui {
        if let Some(entry) = &ui.entry {
            check_path(entry)?;
        }
    }
    crate::manage::model::agent_extensions::check_pointer(manifest)?;
    Ok(())
}

/// The host-platform gate. `Inspect` deliberately skips it: a package built
/// for another target is still well-formed, and the caller gets
/// `host.matchesHost` as a fact.
pub(crate) fn check_platform(manifest: &Manifest) -> Result<(), ProblemError> {
    if manifest.platform != crate::platform::target() {
        return Err(Problem::UnsupportedPlatform.error(format!(
            "platform mismatch: package {}, host {}",
            manifest.platform,
            crate::platform::target()
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn manifest_with(extra: Value) -> Result<Manifest, ProblemError> {
        let mut manifest = json!({
            "schema": 1,
            "id": "demo",
            "name": "Demo",
            "version": "1.0.0",
            "desc": "a demo",
            "platform": "x86_64-unknown-linux-musl",
            "protocol": 2,
            "exec": {"path": "payload/bin/demo"},
            "files": [{"path": "payload/bin/demo", "size": 3, "sha256": "00", "mode": 493}]
        });
        manifest
            .as_object_mut()
            .expect("object")
            .extend(extra.as_object().expect("object").clone());
        parse_manifest(&serde_json::to_vec(&manifest).expect("json"))
    }

    /// #513: 分类是作者声明的单个 slug，宿主只校验形态；保留值与超长都要报错。
    #[test]
    fn a_category_is_an_optional_lowercase_slug() {
        let parsed = manifest_with(json!({"category": "network"})).expect("declared");
        assert_eq!(parsed.category.as_deref(), Some("network"));
        manifest_with(json!({})).expect("absent is legal");

        // 清单侧的错误必须点名 `category`，否则作者不知道是哪个字段被拒。
        for (value, reason) in [
            ("Network", "lowercase slug"),
            ("net_work", "lowercase slug"),
            ("builtin", "reserved for built-in"),
        ] {
            let error = manifest_with(json!({"category": value})).expect_err(value);
            let text = error.to_string();
            assert!(text.contains("category"), "{value}: {text}");
            assert!(text.contains(reason), "{value}: {text}");
        }
        let error = manifest_with(json!({"category": "a".repeat(33)})).expect_err("too long");
        assert!(error.to_string().contains("category"), "{error}");
        assert!(error.to_string().contains("longer than"), "{error}");
    }

    /// #1132：`agentExtensions` 固定指向 `payload/web/agent-extensions.json`，
    /// 该文件必须登记在 `files[]`；`kind` 仍是宿主路由字段，不参与扩展声明。
    #[test]
    fn agent_extensions_must_point_to_the_declared_web_manifest() {
        let valid = manifest_with(json!({
            "agentExtensions": "payload/web/agent-extensions.json",
            "files": [
                {"path": "payload/bin/demo", "size": 3, "sha256": "00", "mode": 493},
                {"path": "payload/web/agent-extensions.json", "size": 20, "sha256": "00", "mode": 420}
            ]
        }))
        .expect("valid pointer parses");
        validate_manifest(&valid).expect("valid pointer validates");

        for pointer in [
            "payload/agent-extensions.json",
            "payload/web/other.json",
            "payload/web/sub/agent-extensions.json",
        ] {
            let outside = manifest_with(json!({
                "agentExtensions": pointer,
                "files": [
                    {"path": "payload/bin/demo", "size": 3, "sha256": "00", "mode": 493},
                    {"path": pointer, "size": 20, "sha256": "00", "mode": 420}
                ]
            }))
            .expect("pointer parses before path validation");
            let error = validate_manifest(&outside).expect_err(pointer);
            assert!(
                error
                    .to_string()
                    .contains("payload/web/agent-extensions.json"),
                "{pointer}: {error}"
            );
        }

        let missing = manifest_with(json!({
            "agentExtensions": "payload/web/agent-extensions.json"
        }))
        .expect("missing file parses");
        let error = validate_manifest(&missing).expect_err("missing declaration");
        assert!(error.to_string().contains("not in files[]"), "{error}");
    }

    /// #462: a plugin written for a newer host says so in the manifest; the
    /// preflight must answer with the upgrade instruction, not a serde error.
    #[test]
    fn a_plugin_may_require_a_newer_host() {
        let error = manifest_with(json!({"minSvcd": "99.0.0"})).expect_err("newer host");
        assert!(error.to_string().contains("upgrade svcd first"), "{error}");

        let parsed = manifest_with(json!({"minSvcd": "0.0.1"})).expect("older requirement");
        assert_eq!(parsed.min_svcd.as_deref(), Some("0.0.1"));

        let parsed =
            manifest_with(json!({"minSvcd": env!("CARGO_PKG_VERSION")})).expect("current host");
        assert_eq!(parsed.min_svcd.as_deref(), Some(env!("CARGO_PKG_VERSION")));

        let error = manifest_with(json!({"minSvcd": "1.2"})).expect_err("bad format");
        assert!(error.to_string().contains("not semver"), "{error}");
    }

    /// A schema bump or an unknown manifest key means the package was written
    /// for a newer svcd; both paths must point at the host upgrade.
    #[test]
    fn a_newer_schema_and_an_unknown_field_tell_the_user_to_upgrade() {
        let error = manifest_with(json!({"schema": 2})).expect_err("newer schema");
        assert!(error.to_string().contains("upgrade svcd first"), "{error}");

        let error = manifest_with(json!({
            "tray": {"name": "x", "command": "y", "future": 1}
        }))
        .expect_err("unknown tray field");
        assert!(error.to_string().contains("unknown field"), "{error}");
        assert!(error.to_string().contains("upgrade svcd first"), "{error}");
    }

    #[test]
    fn config_schema_requires_a_config_template_and_its_own_file() {
        let schema_only = json!({
            "configSchema": "config/config.schema.json",
            "files": [
                {"path": "payload/bin/demo", "size": 3, "sha256": "00", "mode": 493},
                {"path": "config/config.schema.json", "size": 3, "sha256": "00", "mode": 420}
            ]
        });
        let parsed = manifest_with(schema_only).expect("manifest parses");
        let error = validate_manifest(&parsed).expect_err("schema without config");
        assert!(
            error
                .to_string()
                .contains("configSchema is declared but config is missing"),
            "{error}"
        );

        let same_file = json!({
            "config": "config/config",
            "configSchema": "config/config",
            "files": [
                {"path": "payload/bin/demo", "size": 3, "sha256": "00", "mode": 493},
                {"path": "config/config", "size": 3, "sha256": "00", "mode": 420}
            ]
        });
        let parsed = manifest_with(same_file).expect("manifest parses");
        let error = validate_manifest(&parsed).expect_err("schema equals config");
        assert!(error.to_string().contains("separate file"), "{error}");
    }

    #[test]
    fn attribution_fields_are_optional_and_accepted() {
        let parsed = manifest_with(json!({
            "author": {"name": "张三", "url": "https://example.com/zhang"},
            "homepage": "https://example.com/meow",
            "detailUrl": "https://example.com/meow/docs",
            "license": "MIT"
        }))
        .expect("attribution fields parse");
        assert_eq!(parsed.author.expect("author").name, "张三");
        assert_eq!(
            parsed.detail_url.as_deref(),
            Some("https://example.com/meow/docs")
        );
        assert_eq!(parsed.license.as_deref(), Some("MIT"));

        // No attribution at all is still a valid package.
        manifest_with(json!({})).expect("absent attribution parses");
    }

    #[test]
    fn detail_url_must_be_https() {
        let error = manifest_with(json!({"detailUrl": "http://example.com/meow.md"}))
            .expect_err("plain http detail is rejected");
        assert!(
            error.to_string().contains("detailUrl must use https"),
            "{error}"
        );

        let error = manifest_with(json!({"detailUrl": "example.com/meow.md"}))
            .expect_err("relative detail is rejected");
        assert!(
            error.to_string().contains("absolute http(s) URL"),
            "{error}"
        );
    }

    #[test]
    fn author_name_is_bounded_and_control_free() {
        let error = manifest_with(json!({"author": {"name": "   "}}))
            .expect_err("blank author is rejected");
        assert!(error.to_string().contains("author.name"), "{error}");

        let long = "x".repeat(MAX_AUTHOR_CHARS + 1);
        let error =
            manifest_with(json!({"author": {"name": long}})).expect_err("long author is rejected");
        assert!(error.to_string().contains("author.name"), "{error}");

        let error = manifest_with(json!({"author": {"name": "a\nb"}}))
            .expect_err("control characters are rejected");
        assert!(error.to_string().contains("control"), "{error}");
    }

    #[test]
    fn homepage_and_author_urls_must_be_absolute_http_s() {
        for field in ["homepage", "author"] {
            let extra = if field == "homepage" {
                json!({"homepage": "javascript:alert(1)"})
            } else {
                json!({"author": {"name": "a", "url": "javascript:alert(1)"}})
            };
            let error = manifest_with(extra).expect_err("javascript URL is rejected");
            assert!(
                error.to_string().contains("absolute http(s) URL"),
                "{error}"
            );
        }

        // http is allowed for links a browser only opens.
        manifest_with(json!({"homepage": "http://example.com/"}))
            .expect("http homepage is accepted");
    }

    #[test]
    fn license_is_bounded() {
        let error = manifest_with(json!({"license": "x".repeat(MAX_LICENSE_CHARS + 1)}))
            .expect_err("long license is rejected");
        assert!(error.to_string().contains("license"), "{error}");
        manifest_with(json!({"license": "Apache-2.0"})).expect("license parses");
    }

    #[test]
    fn an_svg_icon_is_a_valid_package_icon() {
        let parsed = manifest_with(json!({
            "icons": {"svg": "payload/web/icon.svg"},
            "files": [
                {"path": "payload/bin/demo", "size": 3, "sha256": "00", "mode": 493},
                {"path": "payload/web/icon.svg", "size": 3, "sha256": "00", "mode": 420}
            ]
        }))
        .expect("parse");
        validate_manifest(&parsed).expect("svg icon validates");
    }

    /// 样例插件是插件作者照抄的模板：每个能力都要带 `outputSchema`，否则编辑器
    /// 的插件节点只能给整块输出（#612）。样例源清单没有 `files[]`（打包器补），
    /// 这里按打包后会有的最小 `files[]` 补齐，再走 `validate_manifest`——也就是
    /// `plugin verify` 的同一套判定。schema 到 `flow.targets` 的投影由
    /// `a_plugin_capability_output_schema_reaches_the_targets_row` 钉住，
    /// manifest→contract 段由 `scan_builds_the_contract_from_manifest_capabilities`
    /// 覆盖。
    #[test]
    fn every_sample_capability_declares_an_output_schema() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("samples/spk-tests");
        let mut packages = 0;
        for entry in std::fs::read_dir(&root).expect("samples dir") {
            let dir = entry.expect("entry").path();
            let path = dir.join("manifest.json");
            if !path.is_file() {
                continue;
            }
            let bytes = std::fs::read(&path).expect("manifest bytes");
            let mut manifest = parse_manifest(&bytes)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            for capability in &manifest.capabilities {
                let schema = capability.output_schema.as_ref().unwrap_or_else(|| {
                    panic!(
                        "{} 的 {} 没有 outputSchema：样例插件是作者模板",
                        path.display(),
                        capability.name
                    )
                });
                assert!(
                    schema.is_object() && schema.get("type").is_some(),
                    "{} 的 {} 的 outputSchema 不是带 type 的 JSON Schema 对象",
                    path.display(),
                    capability.name
                );
            }
            let mut files = vec![FileEntry {
                path: manifest
                    .exec
                    .as_ref()
                    .expect("sample plugin has exec")
                    .path
                    .clone(),
                size: 1,
                sha256: "00".into(),
                mode: 0o755,
            }];
            if let Some(ui) = &manifest.ui {
                if ui.kind == "web" {
                    let entry = ui.entry.as_deref().unwrap_or("index.html");
                    files.push(FileEntry {
                        path: format!("payload/web/{entry}"),
                        size: 1,
                        sha256: "00".into(),
                        mode: 0o644,
                    });
                }
            }
            if let Some(icons) = &manifest.icons {
                for (_, icon) in icons.entries() {
                    files.push(FileEntry {
                        path: icon.to_string(),
                        size: 1,
                        sha256: "00".into(),
                        mode: 0o644,
                    });
                }
            }
            manifest.files = files;
            validate_manifest(&manifest)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            packages += 1;
        }
        assert!(packages >= 6, "samples/spk-tests 只找到 {packages} 个包");
    }
}
