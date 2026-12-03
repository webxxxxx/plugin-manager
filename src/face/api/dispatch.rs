//! Handler and console-asset lookup, split out of `api.rs` so that file stays
//! inside its size budget. Most route tables sit next to the macro that builds
//! them; the orchestration rows keep theirs beside their handlers.

use super::{
    console, error_response, http, orchestrate, HandlerKind, Request, Response, API_CLAIM_HANDLERS,
    API_JSON_HANDLERS, API_QUIET_HANDLERS,
};

pub(super) fn handler_for(name: &str) -> Option<HandlerKind> {
    API_CLAIM_HANDLERS
        .iter()
        .chain(API_JSON_HANDLERS)
        .chain(API_QUIET_HANDLERS)
        .chain(orchestrate::HANDLERS)
        .find(|(candidate, _)| *candidate == name)
        .map(|(_, handler)| *handler)
}

/// The console page and its tab icon share one embedded-asset table.
pub(super) fn console_response(request: &Request) -> Response {
    match console::find(request.path_only()) {
        Some(asset) => console::response(asset, http::header(&request.headers, "if-none-match")),
        None => error_response(404, "not_found", "console asset not found"),
    }
}
