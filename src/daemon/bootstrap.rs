use std::fs;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::Arc;

use crate::face::uichannel::EventBus;
use crate::manage as plugin;
use crate::platform::clock::Clock;
use crate::platform::config::Config;
use crate::platform::host::wake::Wake;
use crate::platform::log;
use crate::supervise::model::definition;
use crate::wire::contract::reactor::Reactor;
use crate::wire::control::channel;

#[cfg(feature = "http")]
use super::assembly::spawn_http;
#[cfg(not(feature = "http"))]
use super::Api;
use super::Daemon;

pub fn run(conf: Option<PathBuf>) -> i32 {
    // The directory set has to exist before `ensure_conf` can report the path
    // it settled on. Read the explicit document once when it exists; the
    // bootstrap below reuses that value instead of parsing the same file twice.
    // A missing `--conf` falls through to the normal discovery, exactly as
    // `ensure_conf` does.
    let explicit = conf.as_deref().filter(|path| path.is_file());
    let preloaded = match Config::bootstrap(explicit) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("svcd: invalid config: {}", error);
            return 1;
        }
    };
    let initial_paths = preloaded.paths.clone();
    if let Err(error) = fs::create_dir_all(&initial_paths.config_dir) {
        eprintln!(
            "svcd: cannot create config directory {}: {}",
            initial_paths.config_dir.display(),
            error
        );
        return 1;
    }

    let mut settings = (*preloaded.settings).clone();
    let config_path =
        match crate::selfinstall::ensure_conf(conf.as_deref(), &mut settings, &initial_paths) {
            Ok(path) => path,
            Err(error) => {
                eprintln!("svcd: {}", error);
                return 1;
            }
        };
    // The generated or filled document is this start's document. Rebuilding
    // from the value `ensure_conf` just materialized keeps the first start on
    // the same roots as every later start (ADR-0023).
    let config = Arc::new(preloaded.rebind(settings, Some(config_path.clone())));
    // #490: the database backend is a config value and an enum branch only.
    // Refuse it at startup instead of quietly writing files under a `db` value.
    if config.settings.flow().store == crate::platform::settings::FlowStore::Db {
        eprintln!("svcd: flow_runs_store = db is not implemented in this version; use file");
        return 1;
    }
    // One clock for the whole run: the log writer keeps a copy for its time
    // column, the supervisor loop keeps the `Now` pairs (ADR-0022).
    let clock = Clock::boot();
    if let Err(error) = log::init_svcd(&config.limits, &config.paths.logs_dir, clock) {
        eprintln!("svcd: cannot open log directory: {}", error);
    }
    info!("starting");
    for warning in &config.warnings {
        warn!("warning: {}", warning);
    }
    // Runtime state no longer lives in the config tree: Unix sockets and the
    // HTTP port file need data/run to exist before the channel binds.
    for dir in [&config.paths.run_dir, &config.paths.temp_dir] {
        if let Err(error) = fs::create_dir_all(dir) {
            error!("cannot create {}: {}", dir.display(), error);
        }
    }
    info!(
        "config: {}",
        config
            .settings_path
            .as_deref()
            .unwrap_or(config_path.as_path())
            .display()
    );
    // The derivation report comes after the log is open: the budget, the shape
    // and every rewritten value are the first thing a support engineer needs.
    // `lines()` already renders the override list, so it is not printed twice.
    for line in config.resources.lines() {
        info!("{}", line);
    }
    let stated = config.settings.probe_overrides().stated_names();
    info!(
        "probe inputs stated by svcd.conf: {}",
        if stated.is_empty() {
            "none".to_string()
        } else {
            stated.join(", ")
        }
    );
    match crate::platform::limits::write_snapshot(&config.paths, &config.resources) {
        Ok(()) => {}
        Err(error) => warn!("cannot write the resource snapshot: {}", error),
    }
    // An explicit --conf may set config_dir to a different directory.
    let config_dir = &config.paths.config_dir;
    if config_dir != &initial_paths.config_dir {
        if let Err(error) = fs::create_dir_all(config_dir) {
            eprintln!(
                "svcd: cannot create config directory {}: {}",
                config_dir.display(),
                error
            );
            return 1;
        }
    }
    crate::manage::cleanup_staging(&config.paths);
    // The channel no longer uses a token: authorization is the endpoint ACL.
    // Remove whatever the previous version left behind so nothing keeps reading
    // a stale secret.
    let legacy_token = config_dir.join("svcd.token");
    if legacy_token.exists() {
        let _ = fs::remove_file(&legacy_token);
        info!("removed the legacy control token (endpoint ACLs authorize now)");
    }
    #[cfg(windows)]
    if crate::platform::host::acl::is_machine_wide(config_dir) {
        if let Err(error) = crate::platform::host::acl::harden_directories(&config.paths) {
            eprintln!("svcd: cannot protect the install directories: {}", error);
            return 1;
        }
    }
    if let Err(error) = crate::platform::host::process::init() {
        warn!("parent-death protection unavailable: {}", error);
    }

    // The boot wait for a late-mounted `services.d` was removed: it stalled
    // every fresh start for the full budget, and a late mount is reconciled by
    // the periodic rescan (`svc reload` for an immediate pass). The key is
    // still parsed so an old document boots, but it has no effect.
    if config.settings.boot_scan_wait_ms.is_some() {
        warn!("boot_scan_wait_ms is ignored: services.d is scanned at boot without waiting");
    }

    let mut loaded = definition::load_services(
        &config.paths.services_dir,
        &config.paths.flows_dir,
        &config.limits,
    );
    for issue in &loaded.issues {
        warn!("warning: {}", issue);
    }
    for notice in &loaded.notices {
        warn!("{}", notice);
    }

    // The default plugin root is created here so its volume can be measured
    // before the first install. A configured root on a volume that is not
    // mounted stays missing on purpose: an unmeasurable root must not borrow
    // the free space of whatever filesystem its parent is on.
    let default_root = config.paths.default_plugin_root().to_path_buf();
    if let Err(error) = std::fs::create_dir_all(&default_root) {
        warn!(
            "plugin root {}: cannot create it: {}",
            default_root.display(),
            error
        );
    }

    // Core packages are released by the host installer, not here: `svcd
    // --install` / `svcd upgrade` unpack the release's `core/` directory into
    // `data/cores` once, before the daemon starts (ADR-0050). A restart must not
    // resurrect a component the operator removed.
    let (plugins, warnings) = plugin::scan(&config.paths, &config.limits);
    for warning in warnings {
        warn!("plugin: {}", warning);
    }
    for service in plugins {
        if loaded.registry.get(&service.id).is_some() {
            warn!(
                "plugin {} conflicts with an existing service; skipped",
                service.id
            );
            continue;
        }
        if let Err(error) = loaded.registry.insert(service) {
            warn!("plugin: {}", error);
        }
    }

    // Second phase for flow definitions: targets may live in a plugin that was
    // only just scanned, and a flow cycle is only visible once every file (and
    // plugin) is in the registry. Rejected flows are dropped individually.
    let flow_issues =
        definition::resolve_flow_services(&mut loaded.registry, &loaded.sources, &config.limits);
    for issue in &flow_issues {
        warn!("warning: {}", issue);
    }

    // The supervisor's pending management queue depth is derived with the rest
    // of the backpressure limits, so a full queue is the same visible busy
    // signal on every budget.
    let (tx, rx) = mpsc::sync_channel(config.limits.pending_queue);
    let wake = Arc::new(Wake::new());
    // One path on every host: the channel binds the endpoint and either hands
    // the listener to the server loop (Unix) or starts its own accept thread
    // (Windows). The composition root only sees the resulting server.
    let control = match channel::bind_server(
        config.paths.control_dir(),
        tx,
        wake.clone(),
        crate::platform::host::threads::io_stack(&config.limits),
    ) {
        Ok(control) => control,
        Err(error) => {
            error!("cannot bind control channel: {}", error);
            return 1;
        }
    };
    #[cfg(feature = "http")]
    let raw_hub = crate::wire::contract::rawhub::RawHub::new(config.limits.clone());
    // The driver picks itself inside `server::http::entry`; the composition
    // root only hands over the control plumbing it owns.
    let bus = Arc::new(EventBus::new());
    let console = Arc::new(crate::face::console_events::ConsoleHub::new());
    // 流事件环：worker 写、SSE 读，两个面必须拿同一个 Arc。
    #[cfg(feature = "flow")]
    let flow = crate::daemon::FlowWiring {
        hub: Some(Arc::new(crate::flow::feed::Hub::new())),
    };
    #[cfg(not(feature = "flow"))]
    let flow = crate::daemon::FlowWiring::default();
    #[cfg(feature = "http")]
    let stream_budget = crate::server::http::budget::StreamBudget::new();
    #[cfg(feature = "http")]
    let api = match spawn_http(
        config.clone(),
        raw_hub.clone(),
        control,
        bus.clone(),
        console.clone(),
        flow.clone(),
        stream_budget,
    ) {
        Ok(api) => Some(api),
        Err(error) => {
            #[cfg(unix)]
            {
                // The server loop now owns the control channel; failing to
                // start it is fatal, not an HTTP-only degradation.
                error!("cannot start server loop: {}", error);
                return 1;
            }
            #[cfg(not(unix))]
            {
                warn!("HTTP API disabled: {}", error);
                None
            }
        }
    };
    #[cfg(all(unix, not(feature = "http")))]
    let control_loop =
        match crate::server::control::spawn_control_only(control, config.limits.clone()) {
            Ok(handle) => handle,
            Err(error) => {
                error!("cannot start server loop: {}", error);
                return 1;
            }
        };
    // A host whose control loop already started (Windows) has nothing left to
    // hand over: the accept thread owns the server from `bind_server` on.
    #[cfg(all(not(unix), not(feature = "http")))]
    drop(control);
    #[cfg(not(feature = "http"))]
    let raw_hub = crate::wire::contract::rawhub::RawHub::new(config.limits.clone());
    #[cfg(not(feature = "http"))]
    let api: Option<Arc<Api>> = None;
    crate::platform::host::notify::systemd("READY=1");

    let mut daemon = Daemon::new_with_raw(
        loaded.registry,
        rx,
        api.clone(),
        raw_hub.clone(),
        config.clone(),
        bus,
        console,
        wake,
        flow,
        clock.epoch_ms(),
    );
    daemon.host.set_raw_hub(raw_hub.clone());
    #[cfg(feature = "flow")]
    daemon.host.set_definition_origins(loaded.sources);
    {
        let reactor = match Reactor::start() {
            Ok(reactor) => Some(reactor),
            Err(error) => {
                warn!(
                    "reactor unavailable; using per-plugin reader threads: {}",
                    error
                );
                None
            }
        };
        if let Some(reactor) = &reactor {
            raw_hub.set_reactor(reactor);
        }
        daemon.host.set_reactor(reactor);
    }
    daemon.host.adopt_runtime(clock.now());
    daemon.host.sweep_runtime_records();
    // Repair interrupted run files and seed the management ring before the
    // loop starts (`queued`/`running` files cannot be resumed, #490).
    #[cfg(feature = "flow")]
    {
        // journal 是权威：先按 journal 恢复 run，再装 triggers（#692）。
        let source = crate::supervise::ops::flow::PlanSource { host: &daemon.host };
        daemon.engine.restore(&clock, &source);
    }
    crate::platform::host::signal::install();
    daemon.host.start_enabled(&clock);
    // v4 run 以 journal 为权威：服务起来之后重放未结束的 run，把线程接回去。
    #[cfg(feature = "flow")]
    daemon.flow.recover();
    // Composite services have no slot, so the supervisor's boot-start pass
    // skips them; the flow engine installs their triggers and marks them
    // Running here.
    #[cfg(feature = "flow")]
    crate::supervise::ops::flow::sync(&mut daemon.host, &mut daemon.engine, &clock);
    daemon.event_loop(&clock);
    // The supervisor loop has returned and no reply can arrive after this
    // point. The server loop drains queued control replies before the process
    // exits, so the shutdown response is not lost.
    #[cfg(feature = "http")]
    if let Some(api) = &api {
        api.shutdown();
    }
    #[cfg(all(unix, not(feature = "http")))]
    control_loop.shutdown();
    #[cfg(feature = "http")]
    info!("raw stats: {}", raw_hub.stats.summary());
    crate::platform::host::notify::systemd("STOPPING=1");
    channel::remove_socket(config.paths.control_dir());
    0
}
