//! `node.started` 的载荷投影：输入与派发上下文（#913）。

use serde_json::Value;

use crate::flow::event::preview_text_within;

use super::super::event::{BlobRef, EventKind, NodeStarted};
use super::super::journal::JournalStore;
use super::{serialize, Envelope, LogError, PREVIEW_BYTES};

pub(super) fn project(
    mut started: NodeStarted,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    view_remaining: usize,
    envelope: &Envelope<'_>,
) -> Result<EventKind, LogError> {
    // 输入（task/subflow/recursion 的 `in`）与派发上下文（没有 `in` 的节点读到的
    // `/frame`、`/item`、`/index`）各自一份内联预算，共享同一个事件上限。
    let input = started.input.take();
    let frame = started.frame.take();
    let mut budget = view_remaining;
    started.input = fit_inline(
        input.clone(),
        store,
        run,
        inline_limit,
        &mut budget,
        &mut started.input_blob,
        &mut started.input_preview,
    )?;
    started.frame = fit_inline(
        frame.clone(),
        store,
        run,
        inline_limit,
        &mut budget,
        &mut started.frame_blob,
        &mut started.frame_preview,
    )?;
    let kind = EventKind::NodeStarted(started.clone());
    if envelope.fits(&kind) {
        return Ok(kind);
    }
    // 内联放不下：两份都按 blob 重做（预算 0 = 一律写 blob），再看预览能不能塞进去。
    let mut started = started;
    let mut budget = 0;
    started.input = fit_inline(
        input,
        store,
        run,
        0,
        &mut budget,
        &mut started.input_blob,
        &mut started.input_preview,
    )?;
    started.frame = fit_inline(
        frame,
        store,
        run,
        0,
        &mut budget,
        &mut started.frame_blob,
        &mut started.frame_preview,
    )?;
    let kind = EventKind::NodeStarted(started.clone());
    if envelope.fits(&kind) {
        return Ok(kind);
    }
    // 预览也放不下：只留 blob 引用。
    started.input_preview = None;
    started.frame_preview = None;
    Ok(EventKind::NodeStarted(started))
}

/// 把一段载荷装进事件：放得下内联就内联，否则写 blob 并只留引用 + 预览。
fn fit_inline(
    value: Option<Value>,
    store: &JournalStore,
    run: &str,
    inline_limit: usize,
    budget: &mut usize,
    blob: &mut Option<BlobRef>,
    preview: &mut Option<String>,
) -> Result<Option<Value>, LogError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let bytes = serialize(&value)?;
    if inline_limit != 0 && bytes.len() <= inline_limit.min(*budget) {
        *budget = budget.saturating_sub(bytes.len());
        return Ok(Some(value));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|error| LogError::Corrupt(format!("载荷不是 UTF-8 JSON: {error}")))?;
    let id = store.put_blob(run, &bytes)?;
    *blob = Some(BlobRef {
        id,
        bytes: bytes.len(),
    });
    let mut end = PREVIEW_BYTES.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    *preview = (end > 0).then(|| preview_text_within(text, end));
    Ok(None)
}
