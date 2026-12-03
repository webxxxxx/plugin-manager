//! Fan-in: how a step treats the settle states of its `needs`.

/// The four v1 join modes (491 §4). `Quorum` carries its threshold; the other
/// modes reject a `count` at load time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Join {
    /// Every predecessor succeeded.
    #[default]
    AllSuccess,
    /// At least one predecessor succeeded; the rest may fail.
    AnySuccess,
    /// At least `count` predecessors succeeded; `1..=needs.len()`.
    Quorum(u32),
    /// Run once every predecessor settled, failures included.
    BestEffort,
}

impl Join {
    /// The wire name; the executor (#498) records it in run steps.
    #[allow(dead_code)]
    pub fn mode(self) -> &'static str {
        match self {
            Join::AllSuccess => "all_success",
            Join::AnySuccess => "any_success",
            Join::Quorum(_) => "quorum",
            Join::BestEffort => "best_effort",
        }
    }
}
