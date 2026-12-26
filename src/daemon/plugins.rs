use serde_json::{json, Value};

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::face::control;
use crate::kernel::call::CallId;
use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::projection::Status;
use crate::kernel::registry::Service;
use crate::manage as package;
use crate::manage as plugin;
use crate::manage::Strategy;
use crate::platform::clock::Clock;
use crate::platform::config::Config;
use crate::platform::paths::Paths;

use super::install_bridge::{cleanup_runtime, SyncHooks};
use super::Daemon;

/// The one install log line. Only two facts vary between the direct and staged
/// paths: whether a running process keeps the old files until its next start,
/// and whether the signature check was skipped. Both paths spell them here so
/// the text cannot drift apart (#245).
fn install_log_line(
    id: &str,
    version: &str,
    still_running: bool,
    signature_verified: bool,
) -> String {
    format!(
        "plugin {} {} installed ({}){}",
        id,
        version,
        if still_running {
            "running; next start uses"
        } else {
            "now"
        },
        if signature_verified {
            ""
        } else {
            "; signature was NOT verified (allow_insecure_install)"
        }
    )
}

impl Daemon {
    /// The same core-service guard on both install paths: a package may replace
    /// a plugin, never a service the daemon itself owns. It runs after the id is
    /// known and before anything is stopped or written.
    pub(super) fn reject_core_service(
        &self,
        domain: crate::manage::Domain,
        id: &str,
        display_name: Option<&str>,
    ) -> Result<(), ProblemError> {
        // A core package may replace the core it upgrades: that is the one
        // allowed overlap, and it is why the daemon owns this decision — only
        // the host knows which core is a host-managed package (ADR-0050).
        let upgrade = domain == crate::manage::Domain::Core && self.host_managed_core(id);
        match self.host.registry.core_conflict(id, display_name) {
            Some(message) if !upgrade => Err(ProblemError::new(Problem::Conflict, message)),
            _ => Ok(()),
        }
    }

    /// Whether `id` is a core package this host installed, rather than a
    /// `services.d` definition: a package tree lives under `<data>/cores`.
    fn host_managed_core(&self, id: &str) -> bool {
        self.host
            .registry
            .get(id)
            .and_then(|service| service.install_dir.as_deref())
            .is_some_and(|dir| Path::new(dir).starts_with(&self.config.paths.cores_dir))
    }

    /// The tail both install paths share once they hold the final `Service`:
    /// commit it to the supervisor, invalidate the tool catalog, write the one
    /// install line, then project the status the caller returns. Keeping these
    /// four steps here is what makes the direct and staged paths end the same
    /// way (#245).
    // One more argument than clippy likes: the call number joined the two
    // paths' facts. A struct would only rename them, the way the slot's
    // `adopt` keeps its own allow.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_install(
        &mut self,
        call: CallId,
        id: &str,
        version: &str,
        signature_verified: bool,
        service: Service,
        still_running: bool,
        was_running: bool,
        defer_start: bool,
        prestarted: bool,
        clock: &Clock,
    ) -> Result<(Status, Option<crate::supervise::ops::lifecycle::StartPlan>), ProblemError> {
        let enabled = service.enabled;
        let core = service.kind == crate::kernel::registry::Kind::Core;
        // A tool-only package has no supervised slot, so there is nothing to
        // start even when it lands as a core (#624/#919). Asking anyway turns
        // every install into a "could not start it again" warning.
        let tool_only = service.is_tool_only();
        if prestarted {
            // Refresh the committed definition (notably its real `enabled`
            // switch) without rebuilding the slot the bridge started.
            self.host.install(service.clone(), true)?;
        } else {
            self.host.install(service, still_running)?;
        }
        // A system component has no start/stop surface: a fresh install must
        // start it or the settings row would show "stopped" and every
        // `mcp.*` call would fail. A plugin keeps the old rule — only a
        // service that was running before the upgrade is restarted, so an
        // operator-stopped plugin stays stopped.
        let should_start = !tool_only && !still_running && (was_running || (core && enabled));
        if prestarted {
            // The post-install runtime was started only so actions could see
            // the service. A package that would normally land stopped must not
            // be left running because of an install hook.
            if !should_start && self.host.is_running(id) {
                if let Err(error) = self.host.stop_service(id, clock) {
                    warn!(
                        "call={} plugin {}: installed, but could not stop its temporary runtime: {}",
                        call, id, error
                    );
                }
            }
        } else if !defer_start && should_start {
            self.restart_after_install(call, id, clock);
        }
        self.bump_catalog();
        #[cfg(feature = "flow")]
        self.flow.flows_changed();
        info!(
            "call={} {}",
            call,
            install_log_line(id, version, still_running, signature_verified,)
        );
        let status = self.host.status_for_id(id, clock.now()).ok_or_else(|| {
            ProblemError::new(Problem::UnknownPlugin, format!("unknown plugin: {}", id))
        })?;
        let plan = if !prestarted && defer_start && should_start {
            match self.host.start_service_begin(id, clock) {
                Ok(plan) => Some(plan),
                Err(error) => {
                    warn!(
                        "call={} plugin {}: installed, but could not start it again: {}",
                        call, id, error
                    );
                    None
                }
            }
        } else {
            None
        };
        Ok((status, plan))
    }

    /// Put a plugin back the way the operator had it. A replace install stops
    /// the process to swap the files, so the same plugin has to be running when
    /// the upgrade returns: autostart (`enabled`) only covers daemon boot, and
    /// without this the plugin stays stopped until someone starts it by hand
    /// (#477).
    ///
    /// A system component is always started here: it has no start surface.
    ///
    /// A failed start is a warning, not a failed install: the new files are
    /// committed, and the returned status reports the plugin's real state.
    fn restart_after_install(&mut self, call: CallId, id: &str, clock: &Clock) {
        match self.host.start_service(id, clock) {
            Ok(_) => info!("call={} {}: started after install", call, id),
            Err(error) => warn!(
                "call={} plugin {}: installed, but could not start it: {}",
                call, id, error
            ),
        }
    }

    /// Install one package the caller staged on disk.
    ///
    pub(super) fn install_staged(
        &mut self,
        install: control::Install,
        call: CallId,
        clock: &Clock,
    ) -> Result<Status, ProblemError> {
        let path = install.path.as_str();
        let allow_hooks = install.allow_hooks;

        let staging = Path::new(path).canonicalize().map_err(|error| {
            ProblemError::new(
                Problem::Internal,
                format!("staging path {}: {}", path, error),
            )
        })?;
        // A staged tree may be in any plugin root (ADR-0030); what matters is
        // that it is a `.staging-*` directory inside one of them, so the
        // commit's rename stays on one filesystem.
        let mut inside_a_root = false;
        for root in &self.config.paths.plugin_roots {
            let root = root.canonicalize().unwrap_or_else(|_| root.clone());
            if staging.starts_with(&root) {
                inside_a_root = true;
                break;
            }
        }
        if !inside_a_root
            || !staging
                .file_name()
                .map(|name| name.to_string_lossy().starts_with(".staging-"))
                .unwrap_or(false)
        {
            return Err(ProblemError::new(
                Problem::Internal,
                "staging path is outside the plugin staging area",
            ));
        }

        // Load from the path as the caller spelled it, not the canonicalized
        // one: the canonical form is only the containment check, and its
        // Windows `\\?\` spelling would be recorded as the plugin's root.
        let staged = package::load_staged(
            Path::new(path),
            self.config.settings.allow_insecure_install,
            &self.config.paths.trust_dir,
        )?;
        // The request may name the identity it expects; both commit paths owe it
        // the same answer, so the check lives above the route.
        if let Some(requested) = install.expected_id.as_deref() {
            if requested != staged.manifest.id() {
                return Err(ProblemError::new(
                    Problem::Internal,
                    "staged id does not match the request",
                ));
            }
        }
        if let Some(requested) = install.expected_version.as_deref() {
            if requested != staged.manifest.version {
                return Err(ProblemError::new(
                    Problem::Internal,
                    "staged version does not match the request",
                ));
            }
        }
        // A package that declares itself a system component commits through the
        // core transaction, whichever door it came in by (ADR-0050 revision):
        // landing it in a plugin root would make the console show it as a
        // plugin and the core half refuse its id forever.
        if staged.manifest.kind == crate::kernel::registry::Kind::Core {
            return self.commit_routed_core(staged, install, call, clock);
        }
        let host_interpreter = plugin::prepare_staged(&staged, allow_hooks)?;
        let mut resolver = PreloadedComponents {
            packages: preloaded_components(&self.config.paths, &install.components)?,
        };
        self.commit_staged_install(
            staged,
            host_interpreter,
            &install,
            call,
            clock,
            &mut resolver,
        )
    }

    /// Commit a staged package that routed into the core domain.
    ///
    /// The streaming path stages inside a plugin root, so the tree is read back
    /// into the one writer of a core version directory (`install_package`).
    /// `allow_insecure_install` is the one host-level opt-in for unsigned or
    /// unverified packages, whichever door the core package arrived through.
    fn commit_routed_core(
        &mut self,
        staged: package::StagedPackage,
        install: control::Install,
        call: CallId,
        clock: &Clock,
    ) -> Result<Status, ProblemError> {
        let id = staged.manifest.id().to_string();
        let version = staged.manifest.version.clone();
        let name = staged.manifest.name.clone();
        let signature_verified = staged.signature_verified;
        if !signature_verified && !self.config.settings.allow_insecure_install {
            return Err(ProblemError::new(
                Problem::Invalid,
                package::unsigned_package_message(None),
            ));
        }
        let core = package::package_from_staged(&staged)?;
        // Same preflight the plugin half runs: hooks policy, staged payload and
        // the interpreter a script core needs — a routed core is not a shortcut
        // past any of them (ADR-0050 revision).
        let host_interpreter = plugin::prepare_staged(&staged, install.allow_hooks)?;
        self.reject_core_service(crate::manage::Domain::Core, &id, Some(&name))?;

        let was_running = self.host.is_running(&id);
        let has_post_install = core.manifest.has_post_install();
        if was_running && (install.strategy == Strategy::Replace || has_post_install) {
            self.host.stop_service(&id, clock)?;
        }
        let still_running = self.host.is_running(&id);
        let config = self.config.clone();
        let mut hooks = SyncHooks::new(self, clock);
        let installed = {
            plugin::install_package(
                &config.paths,
                &config.limits,
                &core,
                install.strategy,
                install.allow_hooks,
                host_interpreter,
                None,
                crate::manage::Domain::Core,
                &mut hooks,
            )
            .map_err(crate::manage::InstallFailure::into_problem)
        };
        let runtime = hooks.into_runtime();
        let service = match installed {
            Ok(service) => service,
            Err(error) => {
                if let Some(mut runtime) = runtime {
                    cleanup_runtime(&mut self.host, &mut runtime, clock);
                    self.bump_catalog();
                }
                return Err(error);
            }
        };
        // The staged tree was the transfer buffer: the core writer copied what
        // it needs, so it goes away once the commit succeeded. A failed commit
        // leaves it to the upload face, which removes staging on every error.
        let _ = fs::remove_dir_all(&staged.root);
        self.finish_install(
            call,
            &id,
            &version,
            signature_verified,
            service,
            still_running,
            was_running,
            false,
            runtime.is_some(),
            clock,
        )
        .map(|(status, _)| status)
    }

    /// 池里已经完成 verify + 解包的那一段（#554）：解释器与暂存树都就绪，
    /// 这里只做 commit 与 stop/start。
    /// 两类入口（同步的 install_staged 与异步 install）共用的 State 段。
    fn commit_staged_install(
        &mut self,
        staged: package::StagedPackage,
        host_interpreter: Option<crate::kernel::registry::Interpreter>,
        install: &control::Install,
        call: CallId,
        clock: &Clock,
        downloader: &mut dyn crate::manage::ops::component::ComponentDownloader,
    ) -> Result<Status, ProblemError> {
        let id = staged.manifest.id().to_string();
        let version = staged.manifest.version.clone();
        self.reject_core_service(
            crate::manage::Domain::Plugin,
            &id,
            Some(&staged.manifest.name),
        )?;
        let signature_verified = staged.signature_verified;
        // 升级事务会删掉新版本不再声明的 flow 定义；定义消失后由下面按
        // 删除 flow 的同一套逻辑清它们的运行数据（含未结束的 run）。
        #[cfg(feature = "flow")]
        let stale_flows = self.stale_app_flows(&id, &staged.manifest);

        // Read before the stop: a replace install has to put a running plugin
        // back on its feet once the files are swapped (#477).
        let was_running = self.host.is_running(&id);
        let has_post_install = staged.manifest.has_post_install();
        if was_running && (install.strategy == Strategy::Replace || has_post_install) {
            self.host.stop_service(&id, clock)?;
        }
        let still_running = self.host.is_running(&id);
        let config = self.config.clone();
        let mut hooks = SyncHooks::new(self, clock);
        let installed = {
            plugin::install_staged_with(
                &config.paths,
                &config.limits,
                staged,
                install.strategy,
                install.allow_hooks,
                host_interpreter,
                &mut hooks,
                Some(downloader),
                config.settings.allow_insecure_install,
            )
        };
        let runtime = hooks.into_runtime();
        let service = match installed {
            Ok(service) => service,
            Err(error) => {
                if let Some(mut runtime) = runtime {
                    cleanup_runtime(&mut self.host, &mut runtime, clock);
                    self.bump_catalog();
                }
                return Err(error);
            }
        };
        #[cfg(feature = "flow")]
        self.clear_flows_after_removal(&stale_flows);
        self.finish_install(
            call,
            &id,
            &version,
            signature_verified,
            service,
            still_running,
            was_running,
            false,
            runtime.is_some(),
            clock,
        )
        .map(|(status, _)| status)
    }

    /// `plugin where`: the root the index recorded and whether that volume is
    /// there right now. An unknown id is an answer (`installed: false`), not an
    /// error: the usual reason to ask is a plugin that is *not* loaded.
    pub(super) fn plugin_where(&self, id: &str) -> Result<Value, ProblemError> {
        if !crate::kernel::registry::valid_id(id) {
            return Err(Problem::Invalid.error(format!("invalid plugin id: {}", id)));
        }
        let location = plugin::locate(&self.config.paths, id);
        if location.root.is_none() {
            return Err(Problem::UnknownPlugin.error(format!("unknown plugin: {}", id)));
        }
        Ok(location.to_json())
    }

    /// `plugin.manifest`: the installed manifest view (including dependencies),
    /// used by publish assembly instead of the browser fetching it.
    pub(super) fn plugin_manifest(&self, id: &str) -> Result<Value, ProblemError> {
        if !crate::kernel::registry::valid_id(id) {
            return Err(Problem::Invalid.error(format!("invalid plugin id: {id}")));
        }
        match crate::manage::manifest_view_with_agent_extensions(&self.config.paths, id, None) {
            Some(view) => Ok(view),
            None => Err(Problem::UnknownPlugin
                .error(format!("plugin {id} has no readable manifest"))),
        }
    }
}

/// 纯 I/O：读一个插件当前生效的配置文本。宿主阻塞池直接调它（#551）。
/// 上传面预先下载到宿主临时目录的组件路径；只接受 temp_dir 里的文件。
fn preloaded_components(
    paths: &Paths,
    components: &[control::ComponentPackage],
) -> Result<BTreeMap<crate::manage::model::component::ComponentIdentity, PathBuf>, ProblemError> {
    let temp = paths
        .temp_dir
        .canonicalize()
        .unwrap_or_else(|_| paths.temp_dir.clone());
    let mut map = BTreeMap::new();
    for component in components {
        let identity = crate::manage::model::component::ComponentIdentity {
            id: component.id.clone(),
            version: component.version.clone(),
            platform: component.platform.clone(),
            sha256: component.sha256.clone(),
        };
        identity.validate()?;
        let path = PathBuf::from(&component.path)
            .canonicalize()
            .map_err(|error| {
                Problem::MissingDependency.error(format!(
                    "downloaded component {} {} path {}: {}",
                    component.id, component.version, component.path, error
                ))
            })?;
        if !path.starts_with(&temp) {
            return Err(Problem::Invalid.error(format!(
                "downloaded component {} {} is outside host temp",
                component.id, component.version
            )));
        }
        map.insert(identity, path);
    }
    Ok(map)
}

struct PreloadedComponents {
    packages: BTreeMap<crate::manage::model::component::ComponentIdentity, PathBuf>,
}

impl crate::manage::ops::component::ComponentDownloader for PreloadedComponents {
    fn download(
        &mut self,
        reference: &crate::manage::model::component::ComponentRef,
    ) -> Result<PathBuf, ProblemError> {
        let identity = crate::manage::model::component::ComponentIdentity::from_ref(reference);
        self.packages.get(&identity).cloned().ok_or_else(|| {
            Problem::MissingDependency.error(format!(
                "component {} {} was not downloaded by the uploader",
                reference.id, reference.version
            ))
        })
    }
}

pub(super) fn read_config_text(config: &Config, id: &str) -> Result<Value, ProblemError> {
    let Some(path) = plugin::active_config(&config.paths, id) else {
        return Err(Problem::UnknownPlugin.error(format!("plugin {} has no config", id)));
    };
    let data = fs::read(&path)
        .map_err(|error| Problem::Internal.error(format!("read {}: {}", path.display(), error)))?;
    let text = String::from_utf8(data)
        .map_err(|_| Problem::Invalid.error(format!("plugin {} config is not UTF-8", id)))?;
    Ok(json!({ "id": id, "text": text }))
}

/// 纯 I/O：替换一个插件当前生效的配置（与 HTTP config PUT 同一把锁）。
/// 返回响应值和配置内容是否真的变化，供调用方决定是否发布宿主事件。
pub(super) fn write_config_text(
    config: &Config,
    id: &str,
    source: plugin::ConfigSource,
) -> Result<(Value, bool), ProblemError> {
    let previous = plugin::active_config(&config.paths, id).and_then(|path| fs::read(path).ok());
    let data = plugin::replace_config_from(&config.paths, id, source)?;
    let changed = previous.as_deref() != Some(data.as_slice());
    Ok((
        json!({ "ok": true, "id": id, "bytes": data.len() }),
        changed,
    ))
}

/// 纯 I/O：把一个插件导出成 `.spkb`（或只导出配置文本）。
pub(super) fn export_plugin(
    config: &Config,
    id: &str,
    config_only: bool,
    out: &str,
) -> Result<Value, ProblemError> {
    let path = PathBuf::from(out);
    if !path.is_absolute() {
        return Err(Problem::Invalid.error("out must be an absolute path"));
    }
    let (version, data) = if config_only {
        plugin::export_config(&config.paths, id)?
    } else {
        plugin::export_spkb(&config.paths, id, config.settings.allow_insecure_install)?
    };
    plugin::write_private(&path, &data)?;
    Ok(json!({
        "id": id,
        "version": version,
        "path": path.to_string_lossy(),
        "bytes": data.len(),
        "configOnly": config_only,
    }))
}

/// 纯 I/O：按本机信任根校验一个包文件。
pub(super) fn verify_package(
    config: &Config,
    path: &str,
    pubkey: Option<&str>,
) -> Result<Value, ProblemError> {
    let path = Path::new(path);
    let (bytes, inspection) = package::inspect_file(&config.paths, path, pubkey.map(Path::new))?;
    let host = package::verify_host(&config.paths, &inspection);
    let file = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    Ok(package::verify_json(&file, &bytes, &inspection, &host))
}

/// 纯 I/O：把一个目录打包成签名 `.spk`。
pub(super) fn bundle_plugin(
    options: &crate::manage::ops::bundle::Options,
) -> Result<Value, ProblemError> {
    let path = crate::manage::ops::bundle::bundle(options)?;
    let bytes = fs::metadata(&path)
        .map_err(|error| Problem::Internal.error(format!("stat {}: {}", path.display(), error)))?
        .len();
    Ok(json!({ "path": path.to_string_lossy(), "bytes": bytes }))
}

pub(super) fn cleanup_temp_payload(paths: &Paths, source: &Path) {
    let Ok(temp) = fs::canonicalize(&paths.temp_dir) else {
        // No temp area yet: nothing of ours can be in it.
        return;
    };
    let Ok(source) = fs::canonicalize(source) else {
        // Already gone (the CLI removes its own import, then calls here).
        return;
    };
    let Some(entry) = temp_entry(&temp, &source) else {
        return;
    };
    let result = match fs::symlink_metadata(&entry) {
        Ok(metadata) if metadata.is_dir() => fs::remove_dir_all(&entry),
        Ok(_) => fs::remove_file(&entry),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(error) => Err(error),
    };
    if let Err(error) = result {
        warn!(
            "temp payload {} not removed after install: {}",
            entry.display(),
            error
        );
    }
}

/// Which temp entry a source path belongs to.
///
/// `files/<id>/...` and `uploads/<id>/...` are bundles: the whole id directory
/// is the unit, or a deleted part would leave the manifest behind. Everything
/// else in temp is a single file (a content-addressed blob) or one
/// `incoming/` result.
fn temp_entry(temp: &Path, source: &Path) -> Option<PathBuf> {
    let relative = source.strip_prefix(temp).ok()?;
    let mut parts = relative.components();
    let Component::Normal(first) = parts.next()? else {
        return None;
    };
    if first == "files" || first == "uploads" {
        let Component::Normal(id) = parts.next()? else {
            // The store directory itself is not a payload.
            return None;
        };
        return Some(temp.join(first).join(id));
    }
    if first == "incoming" {
        let Component::Normal(file) = parts.next()? else {
            return None;
        };
        return Some(temp.join("incoming").join(file));
    }
    Some(temp.join(first))
}

#[cfg(test)]
mod tests {
    use super::{install_log_line, preloaded_components};
    use crate::face::control;
    use crate::platform::paths::Paths;
    use crate::platform::test_support::TempDir;
    use std::fs;
    use std::path::Path;

    #[test]
    fn preloaded_components_accept_only_host_temp_packages() {
        let root = TempDir::new();
        let paths = Paths::under(&root.path().join("data"));
        fs::create_dir_all(&paths.temp_dir).expect("create temp dir");
        let sha256 = "a".repeat(64);
        let outside = root.path().join("outside.spk");
        fs::write(&outside, b"outside").expect("write outside");
        let package = |path: &Path| control::ComponentPackage {
            id: "dep-a".to_string(),
            version: "1.0.0".to_string(),
            platform: crate::platform::target().to_string(),
            sha256: sha256.clone(),
            path: path.display().to_string(),
        };
        let error = preloaded_components(&paths, &[package(&outside)])
            .expect_err("outside path must be refused");
        assert!(error.detail().contains("outside host temp"), "{error}");

        let inside = paths.temp_dir.join("dep-a.spk");
        fs::write(&inside, b"inside").expect("write inside");
        let map = preloaded_components(&paths, &[package(&inside)]).expect("inside path");
        assert_eq!(map.len(), 1);
    }

    #[test]
    fn the_install_log_line_pins_every_running_and_signature_combination() {
        for (still_running, signature_verified, expected) in [
            (
                true,
                true,
                "plugin demo 1.0.0 installed (running; next start uses)",
            ),
            (
                true,
                false,
                "plugin demo 1.0.0 installed (running; next start uses); signature was NOT verified (allow_insecure_install)",
            ),
            (false, true, "plugin demo 1.0.0 installed (now)"),
            (
                false,
                false,
                "plugin demo 1.0.0 installed (now); signature was NOT verified (allow_insecure_install)",
            ),
        ] {
            assert_eq!(
                install_log_line("demo", "1.0.0", still_running, signature_verified),
                expected,
                "still_running={still_running} signature_verified={signature_verified}"
            );
        }
    }
}
