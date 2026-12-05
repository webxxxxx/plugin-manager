//! The `flow` entry: every orchestration operation over the control surface.
//!
//! One subcommand maps to one control method (ADR-0038): the CLI parses
//! arguments and renders the reply, while the daemon owns every rule about
//! flows. `svc flow` is gone; the verbs live here, beside `svc` / `plugin` /
//! `mcp`.

#[cfg(feature = "flow")]
pub use orchestrated::run;

#[cfg(not(feature = "flow"))]
pub fn run(_args: Vec<String>) -> i32 {
    eprintln!("flow: this build has no orchestration; rebuild with the `orchestrate` feature");
    crate::cli::client::EXIT_USAGE
}

#[cfg(feature = "flow")]
mod orchestrated;
