use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::flow::work::{RequestKind, RequestState};
use crate::kernel::failure::ProblemError;

use crate::daemon::permissions::Principal;

use super::{
    alias_string, conflict, group_state, invalid, not_found, object, provider_allowed,
    provider_forbidden, request_kind, request_state, required_alias, run_status, string_arg,
    FlowRuntime, RequestRow,
};

const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 1000;

#[derive(Serialize, Deserialize)]
struct Cursor {
    deadline_ms: Option<u64>,
    run_id: String,
    request_id: String,
}

enum DeadlineFilter {
    Exact(u64),
    Has(bool),
}

fn parse_kind(value: &str) -> Result<RequestKind, ProblemError> {
    match value {
        "question" => Ok(RequestKind::Question),
        "approval" => Ok(RequestKind::Approval),
        "gate" => Ok(RequestKind::Gate),
        "recovery" => Ok(RequestKind::Recovery),
        _ => Err(invalid(format!(
            "kind must be question, approval, gate or recovery; got {value:?}"
        ))),
    }
}

fn parse_status(value: &str) -> Result<Option<RequestState>, ProblemError> {
    match value {
        "all" => Ok(None),
        "pending" | "open" => Ok(Some(RequestState::Pending)),
        "resolved" => Ok(Some(RequestState::Resolved)),
        "cancelled" | "closed" => Ok(Some(RequestState::Cancelled)),
        _ => Err(invalid(format!(
            "status must be pending, resolved, cancelled or all; got {value:?}"
        ))),
    }
}

fn deadline_filter(
    args: &Map<String, Value>,
    method: &str,
) -> Result<Option<DeadlineFilter>, ProblemError> {
    match args.get("deadline") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(has)) => Ok(Some(DeadlineFilter::Has(*has))),
        Some(value) => value
            .as_u64()
            .map(|deadline| Some(DeadlineFilter::Exact(deadline)))
            .ok_or_else(|| {
                invalid(format!(
                    "{method} deadline must be a non-negative integer or boolean"
                ))
            }),
    }
}

fn limit_arg(args: &Map<String, Value>, method: &str) -> Result<usize, ProblemError> {
    match args.get("limit") {
        None | Some(Value::Null) => Ok(DEFAULT_LIMIT),
        Some(value) => value
            .as_u64()
            .filter(|limit| (1..=MAX_LIMIT as u64).contains(limit))
            .map(|limit| limit as usize)
            .ok_or_else(|| invalid(format!("{method} limit must be between 1 and {MAX_LIMIT}"))),
    }
}

fn cursor_arg(args: &Map<String, Value>, method: &str) -> Result<Option<String>, ProblemError> {
    string_arg(args, "cursor", method)
}

impl FlowRuntime {
    pub(super) fn list_requests(
        &self,
        principal: &Principal,
        arguments: &Value,
    ) -> Result<Value, ProblemError> {
        let method = "flow.requests.list";
        let args = object(arguments, method)?;
        let run_filter = alias_string(args, &["run", "run_id"], method)?;
        let flow_filter = string_arg(args, "flow", method)?;
        let provider_filter = string_arg(args, "provider", method)?;
        let work_unit_filter = alias_string(args, &["work_unit_id", "work_unit"], method)?;
        let kind_filter = match string_arg(args, "kind", method)? {
            Some(value) => Some(parse_kind(&value)?),
            None => None,
        };
        let status_filter = match string_arg(args, "status", method)? {
            Some(value) => parse_status(&value)?,
            None => None,
        };
        let deadline = deadline_filter(args, method)?;
        let cursor = cursor_arg(args, method)?;
        let limit = limit_arg(args, method)?;

        let runs = self.load_work_runs();
        let mut rows: Vec<RequestRow> = self
            .rows(&runs)
            .into_iter()
            .filter(|row| provider_allowed(principal, &row.provider))
            .filter(|row| run_filter.as_ref().is_none_or(|run| run == &row.run_id))
            .filter(|row| flow_filter.as_ref().is_none_or(|flow| flow == &row.flow))
            .filter(|row| {
                provider_filter
                    .as_ref()
                    .is_none_or(|provider| provider == &row.provider)
            })
            .filter(|row| {
                work_unit_filter
                    .as_ref()
                    .is_none_or(|unit| unit == &row.request.work_unit_id)
            })
            .filter(|row| kind_filter.is_none_or(|kind| kind == row.request.kind))
            .filter(|row| status_filter.is_none_or(|state| state == row.request.state))
            .filter(|row| match &deadline {
                None => true,
                Some(DeadlineFilter::Exact(deadline)) => row.deadline_ms == Some(*deadline),
                Some(DeadlineFilter::Has(has)) => row.deadline_ms.is_some() == *has,
            })
            .collect();
        rows.sort_by(|left, right| {
            (
                left.deadline_ms.unwrap_or(u64::MAX),
                &left.run_id,
                &left.request.id,
            )
                .cmp(&(
                    right.deadline_ms.unwrap_or(u64::MAX),
                    &right.run_id,
                    &right.request.id,
                ))
        });
        if let Some(cursor) = cursor {
            let cursor = decode_cursor(&cursor)?;
            rows.retain(|row| {
                (
                    row.deadline_ms.unwrap_or(u64::MAX),
                    row.run_id.as_str(),
                    row.request.id.as_str(),
                ) > (
                    cursor.deadline_ms.unwrap_or(u64::MAX),
                    cursor.run_id.as_str(),
                    cursor.request_id.as_str(),
                )
            });
        }
        let mut page: Vec<RequestRow> = rows.into_iter().take(limit + 1).collect();
        let next = if page.len() > limit {
            page.truncate(limit);
            page.last().map(encode_cursor)
        } else {
            None
        };
        let requests: Vec<Value> = page.iter().map(request_json).collect();
        let mut result = json!({ "requests": requests });
        if let Some(next) = next {
            result["next"] = json!(next);
        }
        Ok(result)
    }

    pub(super) fn get_request(
        &self,
        principal: &Principal,
        arguments: &Value,
    ) -> Result<Value, ProblemError> {
        let method = "flow.requests.get";
        let args = object(arguments, method)?;
        let request_id = required_alias(args, &["id", "request_id"], method)?;
        let run_filter = alias_string(args, &["run", "run_id"], method)?;
        let runs = self.load_work_runs();
        let mut matches: Vec<&RequestRow> = Vec::new();
        let rows: Vec<RequestRow> = self.rows(&runs);
        for row in &rows {
            if run_filter.as_ref().is_some_and(|run| run != &row.run_id) {
                continue;
            }
            if row.request.id == request_id {
                matches.push(row);
            }
        }
        if matches.is_empty() {
            return Err(not_found(format!("没有 request {request_id}")));
        }
        if matches.len() > 1 {
            let visible: Vec<&RequestRow> = matches
                .iter()
                .copied()
                .filter(|row| provider_allowed(principal, &row.provider))
                .collect();
            if visible.len() == 1 {
                return Ok(request_json(visible[0]));
            }
            if visible.is_empty() {
                return Err(provider_forbidden(
                    matches
                        .first()
                        .map(|row| row.provider.as_str())
                        .unwrap_or(""),
                ));
            }
            return Err(conflict(
                "ambiguous_request",
                format!("request {request_id} 出现在多个 run；请带 run 过滤"),
            ));
        }
        let row = matches[0];
        if !provider_allowed(principal, &row.provider) {
            return Err(provider_forbidden(&row.provider));
        }
        Ok(request_json(row))
    }
}

fn request_json(row: &RequestRow) -> Value {
    let request = &row.request;
    let state = request_state(request.state);
    json!({
        "id": request.id,
        "group_id": row.group_id,
        "run": row.run_id,
        "run_id": row.run_id,
        "flow": row.flow,
        "flow_version": row.flow_version,
        "run_status": run_status(row.run_status),
        "work_unit_id": request.work_unit_id,
        "node": row.node,
        "provider": row.provider,
        "kind": request_kind(request.kind),
        "title": request.title,
        "description": request.description,
        "schema": request.schema,
        "owner": request.owner,
        "role": request.role,
        "status": state,
        "state": state,
        "answer": request.answer,
        "attempt_id": request.attempt_id,
        "group_kind": request_kind(row.group_kind),
        "group_state": group_state(row.group_state),
        "submission_id": row.submission_id,
        "deadline": row.deadline_ms,
        "deadline_ms": row.deadline_ms,
    })
}

fn encode_cursor(row: &RequestRow) -> String {
    let cursor = Cursor {
        deadline_ms: row.deadline_ms,
        run_id: row.run_id.clone(),
        request_id: row.request.id.clone(),
    };
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).expect("cursor serializes"))
}

fn decode_cursor(text: &str) -> Result<Cursor, ProblemError> {
    let bytes = URL_SAFE_NO_PAD
        .decode(text)
        .map_err(|_| invalid("invalid request cursor"))?;
    serde_json::from_slice(&bytes).map_err(|_| invalid("invalid request cursor"))
}
