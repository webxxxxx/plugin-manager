//! `svc install` / `svc uninstall`: packages of either domain.
//!
//! A `.spk` declares its own domain (`kind: core` routes into `data/cores`),
//! so the install verb does not ask for one. Uninstall uses the generic
//! `svc.uninstall` method, which removes plugin packages and host-managed core
//! packages but never a `services.d` definition.

use std::path::{Path, PathBuf};

use serde_json::json;

use crate::cli::client::{self, EXIT_DAEMON_UNREACHABLE, EXIT_OK, EXIT_SERVICE_ERROR};
use crate::platform::config::Config;
use crate::wire::control::channel;

pub(super) fn install(
    config: &Config,
    path: &Path,
    strategy: &str,
    allow_hooks: bool,
    root: Option<&Path>,
) -> i32 {
    // The daemon verifies the package; the client only makes sure the path it
    // hands over is the one the operator meant.
    let path: PathBuf = match std::fs::canonicalize(path) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("svc: cannot read {}: {}", path.display(), error);
            return EXIT_SERVICE_ERROR;
        }
    };
    match client::request(
        config,
        "svc.install",
        json!({
            "path": path.to_string_lossy(),
            "strategy": strategy,
            "allowHooks": allow_hooks,
            "root": root.map(|root| root.to_string_lossy().into_owned()),
        }),
        "svc",
    ) {
        Ok(status) => client::print_status(status, false, "svc"),
        Err(code) => {
            if code == EXIT_DAEMON_UNREACHABLE {
                super::explain_unreachable(config, "svc");
            }
            code
        }
    }
}

pub(super) fn uninstall(config: &Config, id: &str, purge: bool, force: bool) -> i32 {
    match channel::request(
        config.paths.control_dir(),
        "svc.uninstall",
        json!({ "id": id, "purge": purge, "force": force }),
    ) {
        Ok(response) => match response.error {
            Some(error) => {
                client::report_error("svc", &error);
                EXIT_SERVICE_ERROR
            }
            None => {
                println!("{} uninstalled", id);
                EXIT_OK
            }
        },
        Err(error) => {
            eprintln!("svc: svcd unreachable: {}", error);
            super::explain_unreachable(config, "svc");
            EXIT_DAEMON_UNREACHABLE
        }
    }
}
