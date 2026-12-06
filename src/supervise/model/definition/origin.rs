//! Which root a definition file came from (ADR-0050).
//!
//! `services.d` is the input root for core definitions and still accepted for
//! legacy flows; `flows` is the only writable location for a flow.

use std::fmt;

/// The two definition roots.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DefinitionDir {
    Services,
    Flows,
}

impl DefinitionDir {
    pub fn as_str(self) -> &'static str {
        match self {
            DefinitionDir::Services => "services.d",
            DefinitionDir::Flows => "flows",
        }
    }
}

/// The file that declared an id, with the root it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DefinitionOrigin {
    pub directory: DefinitionDir,
    pub file: String,
}

impl fmt::Display for DefinitionOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.directory.as_str(), self.file)
    }
}
