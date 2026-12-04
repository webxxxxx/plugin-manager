//! What one value tree may reference.
//!
//! The scope is fixed while a step or notification is parsed: `steps` is the
//! set of readable step ids (the `needs` closure for a step, every step for a
//! notification), `/run` exists only in a notification mapping, `/reply`
//! exists only in an output mapping, and `/item`/`/index` exist only inside a
//! loop's per-item expressions (488 §2).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    /// The step ids this tree may read through `/steps/<id>`.
    pub(crate) steps: &'a BTreeSet<String>,
    pub(crate) consts: &'a BTreeMap<String, Value>,
    pub(crate) reply: bool,
    pub(crate) item: bool,
    /// `/acc` is only visible inside a fold's `acc`/`chunk` expression.
    pub(crate) acc: bool,
    /// `/chunk` is only visible inside a fold's `acc`/`chunk` expression.
    pub(crate) chunk: bool,
    /// `/run` is only visible to a completion notification.
    pub(crate) run: bool,
}
