//! Read one stored flow definition (#536).
//!
//! The console's definition editor needs the whole document, not the roster's
//! projection. The write side stays in [`super::flow_admin`]: this module only
//! finds the same file the upsert would replace and returns it unchanged, so
//! what the editor shows is exactly what a reload parsed.

use serde_json::{json, Value};

use crate::kernel::failure::{Problem, ProblemError};

use super::flow_admin::{definition_revision, display_name, find_flow, is_flow_document};
use super::host::Supervisor;

/// One stored definition. `file` is the display name the upsert conflict
/// messages already use, not a host path.
pub(crate) fn definition(host: &Supervisor, id: &str) -> Result<Value, ProblemError> {
    let Some(found) = find_flow(&host.config.paths, id).map_err(|error| {
        Problem::Internal.error(format!("cannot scan the definition roots: {error}"))
    })?
    else {
        return Err(Problem::UnknownService.error(format!("no definition file for flow \"{id}\"")));
    };
    if !is_flow_document(&found.document) {
        return Err(Problem::Conflict.error(format!(
            "{} is not a flow definition",
            display_name(&found.path)
        )));
    }
    Ok(json!({
        "id": id,
        "file": display_name(&found.path),
        "source": found.directory.as_str(),
        "revision": definition_revision(&found.document),
        "definition": found.document,
    }))
}
