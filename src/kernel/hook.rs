//! The hook port: manage asks, the supervise runner executes.
//!
//! A package install/remove may declare a signed executable to run. The
//! orchestration (which hook, in what order, what rollback) belongs to manage;
//! spawning, the timeout, the process group and log piping belong to supervise.
//! The port keeps that split without manage importing the runner.

use std::path::Path;

use crate::kernel::failure::{Problem, ProblemError};
use crate::kernel::registry::Service;
use serde_json::Value;

/// Both hook actions share the same 60-second budget.
pub const TIMEOUT_MS: u64 = 60_000;

/// One hook invocation. `action` is `post-install` or `pre-remove`.
#[derive(Debug, Clone, Copy)]
pub struct HookSpec<'a> {
    pub id: &'a str,
    pub version: &'a str,
    pub action: &'a str,
    pub version_dir: &'a Path,
    /// Package-relative path taken from the manifest.
    pub path: &'a str,
    pub timeout_ms: u64,
}

/// One declarative post-install capability call. The target is always a
/// capability of the service being installed; `capability` is its local name
/// (for a composite app: `<dep>.<cap>`).
#[derive(Debug, Clone)]
pub struct PostInstallCall<'a> {
    pub capability: &'a str,
    pub arguments: &'a Value,
}

/// The process side of a hook, supplied by the composition root.
///
/// `begin_post_install` lets a runtime-backed install make the service and its
/// components available before the ordered actions run; `abort_post_install`
/// tears that runtime down before the installer rolls the package back.
pub trait Hooks {
    fn run(&mut self, spec: &HookSpec<'_>) -> Result<(), ProblemError>;

    fn begin_post_install(&mut self, _service: &Service) -> Result<(), ProblemError> {
        Ok(())
    }

    fn call(&mut self, _spec: &PostInstallCall<'_>) -> Result<(), ProblemError> {
        Err(Problem::Invalid.error(
            "post-install capability calls need the daemon runtime",
        ))
    }

    fn abort_post_install(&mut self, _id: &str) -> Result<(), ProblemError> {
        Ok(())
    }
}
