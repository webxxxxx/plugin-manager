//! `svc ui`: the only CLI bridge into the optional desktop shell.
//!
//! Keeping the feature switch in its own file keeps `svc.rs` from growing for a
//! path most (embedded) builds never compile.

#[cfg(not(feature = "gui"))]
use crate::cli::client::EXIT_SERVICE_ERROR;
use crate::platform::config::Config;

pub(super) fn command(config: &Config, args: &[String]) -> i32 {
    #[cfg(feature = "gui")]
    {
        crate::desktop::run(config, args)
    }
    #[cfg(not(feature = "gui"))]
    {
        let _ = (config, args);
        eprintln!("svc: this build has no desktop UI; rebuild with --features gui");
        EXIT_SERVICE_ERROR
    }
}
