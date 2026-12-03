//! One node of the flow graph.

use super::expr::Expr;
use super::fanin::Join;

/// `"<service>.<capability>"` split at the first dot. A service id never
/// contains a dot, so the split is unambiguous (491 §2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub service: String,
    pub capability: String,
}

/// The serial array for-each attached to a step (488 §3).
///
/// The executor (#498) reads these fields; #497 only builds and validates them.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub struct Loop {
    /// Evaluated once after `needs` settle; must produce an array.
    pub over: Expr,
    /// Iteration budget, `1..=1000`; checked before any call is made.
    pub max: u32,
    /// Optional per-item predicate; `/item` and `/index` are visible here.
    pub filter: Option<Expr>,
}

/// One step. The executor (#498) reads every field; the skeleton builds them so
/// a reload can hand the same validated model to the scheduler.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub id: String,
    /// Explicit incoming edges; the empty vector means "no predecessors".
    pub needs: Vec<String>,
    pub target: Target,
    /// Mapping for the call arguments; the root is `/input`, `/const` and
    /// the ancestors' `/steps/<id>`.
    pub input: Expr,
    /// `None` means "return the target reply unchanged" (491 §5). `/reply` is
    /// only visible here.
    pub output: Option<Expr>,
    pub join: Join,
    pub when: Option<Expr>,
    #[allow(dead_code)]
    pub loop_: Option<Loop>,
    /// Per-call timeout in seconds, bounded by the platform `max_timeout`.
    pub timeout_secs: Option<u64>,
}
