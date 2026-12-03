//! What one value tree may reference.
//!
//! The scope is fixed while a step is parsed: ancestors are the transitive
//! `needs` closure, `/reply` exists only in an output mapping, and
//! `/item`/`/index` exist only inside a loop's per-item expressions (488 §2).

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    pub(crate) ancestors: &'a BTreeSet<String>,
    pub(crate) consts: &'a BTreeMap<String, Value>,
    pub(crate) reply: bool,
    pub(crate) item: bool,
}
