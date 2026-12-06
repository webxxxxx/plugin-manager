//! Flow orchestration (#497).
//!
//! A flow is the second way to declare a service in `<data>/flows/<id>.json`
//! (`services.d` still works for legacy flows): instead of an `exec` process
//! the file names a graph of steps whose targets are other services'
//! capabilities. The loader validates that graph once and registers it as a
//! `Core` service with a 0/1 capability entrance. Scheduling
//! and run records belong to #498; triggers land in #499 and completion
//! notifications in #500.
//!
//! The domain depends only on `kernel` (contract, failure classes, registry):
//! the executor will call `invoke::call` later, which stays in `supervise`.

pub mod check;
pub mod model;
pub mod ops;

pub use check::{parse, resolve};
