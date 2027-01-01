use crate::flow::event::{EventKind, WorkUnitChanged};
use crate::flow::journal::JournalStore;

use super::{blob_kind, serialize, Envelope, LogError};

/// `workunit.changed(completed)` 的显式输出沿用节点输出预算：放不下就写
/// blob，事件里保留引用与 preview。
pub(super) fn project(
    mut changed: WorkUnitChanged,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    view_remaining: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    let Some(output) = changed.output.take() else {
        return Ok(EventKind::WorkUnitChanged(changed));
    };
    let bytes = serialize(&output.value)?;
    if inline_limit != 0 && bytes.len() <= inline_limit.min(view_remaining) {
        changed.output = Some(output.clone());
        let kind = EventKind::WorkUnitChanged(changed.clone());
        if envelope.fits(&kind) {
            return Ok(kind);
        }
    }
    blob_kind(store, run, &bytes, envelope, |blob, preview| {
        let mut candidate = changed.clone();
        let mut projected = output.clone();
        projected.value = serde_json::Value::Null;
        projected.blob = Some(blob.clone());
        projected.preview = preview.map(str::to_string);
        candidate.output = Some(projected);
        EventKind::WorkUnitChanged(candidate)
    })
}
