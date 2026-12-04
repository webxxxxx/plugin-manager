//! One step's stream policy: collect every data event or fold it (#524).
//!
//! The accumulator lives beside the call, not in the engine's record queue: a
//! collect may accept far more events than the run record keeps, and a fold
//! evaluates its two expressions on the carrier's thread as events arrive. The
//! engine only takes the result at settle.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::orchestrate::model::{Stream, StreamMode};
use crate::orchestrate::ops::eval::{evaluate, Scope};

use super::*;

/// A fold's accumulator is one value; the inline limit keeps a concatenating
/// fold from growing without a ceiling.
const MAX_STREAM_VALUE_BYTES: usize = 1024 * 1024;

/// Per-attempt accumulator shared between the event sink and the run.
#[derive(Clone)]
pub(crate) struct StreamState {
    inner: Arc<Mutex<StreamInner>>,
}

struct StreamInner {
    policy: Stream,
    closed: bool,
    items: Vec<Value>,
    bytes: usize,
    /// `None` until the first fold event; `/acc` is absent then, so `$default`
    /// can supply the fold's initial value.
    acc: Option<Value>,
    failure: Option<Failure>,
}

impl StreamState {
    pub(super) fn new(policy: &Stream) -> StreamState {
        StreamState {
            inner: Arc::new(Mutex::new(StreamInner {
                policy: policy.clone(),
                closed: false,
                items: Vec::new(),
                bytes: 0,
                acc: None,
                failure: None,
            })),
        }
    }

    /// Accept one data event. A closed or already-failed accumulator ignores
    /// it; nothing here can fail the call by itself — the failure is reported
    /// at settle.
    pub(super) fn push(&self, data: Value) {
        let mut inner = self.inner.lock().expect("stream accumulator lock");
        if inner.closed || inner.failure.is_some() {
            return;
        }
        match inner.policy.mode {
            StreamMode::Collect => {
                let bytes = serde_json::to_vec(&data)
                    .map(|bytes| bytes.len())
                    .unwrap_or(usize::MAX);
                // The JSON array adds two brackets and one comma per item
                // already stored, so the framed size is what must fit.
                let framed = inner
                    .bytes
                    .saturating_add(bytes)
                    .saturating_add(inner.items.len())
                    .saturating_add(2);
                if inner.items.len() >= inner.policy.max_events as usize
                    || framed > inner.policy.max_bytes
                {
                    inner.failure = Some(exceeded(&inner.policy));
                    return;
                }
                inner.bytes = inner.bytes.saturating_add(bytes);
                inner.items.push(data);
            }
            StreamMode::Fold => {
                let fold = inner
                    .policy
                    .fold
                    .as_ref()
                    .expect("fold mode always carries expressions");
                let empty_consts: BTreeMap<String, Value> = BTreeMap::new();
                let empty_steps: BTreeMap<String, crate::orchestrate::ops::eval::StepView> =
                    BTreeMap::new();
                let null = Value::Null;
                let base = Scope {
                    input: &null,
                    consts: &empty_consts,
                    steps: &empty_steps,
                    run: None,
                    reply: None,
                    item: None,
                    index: None,
                    acc: None,
                    chunk: None,
                };
                let chunk_scope = Scope {
                    acc: inner.acc.as_ref(),
                    chunk: Some(&data),
                    ..base
                };
                let chunk = match evaluate(&fold.chunk, &chunk_scope) {
                    Ok(value) => value,
                    Err(error) => {
                        inner.failure = Some(fold_failure(&error));
                        return;
                    }
                };
                let acc_scope = Scope {
                    acc: inner.acc.as_ref(),
                    chunk: Some(&chunk),
                    ..base
                };
                let next = match evaluate(&fold.acc, &acc_scope) {
                    Ok(value) => value,
                    Err(error) => {
                        inner.failure = Some(fold_failure(&error));
                        return;
                    }
                };
                let bytes = serde_json::to_vec(&next)
                    .map(|bytes| bytes.len())
                    .unwrap_or(usize::MAX);
                if bytes > MAX_STREAM_VALUE_BYTES {
                    inner.failure = Some(Failure::new(
                        Class::ImplementationError,
                        Retry::Never,
                        format!("stream.fold accumulator exceeded {MAX_STREAM_VALUE_BYTES} bytes"),
                    ));
                    return;
                }
                inner.acc = Some(next);
            }
        }
    }

    /// Close the accumulator and return the step's stream value. The first
    /// error wins; a collect that overflowed never silently truncates.
    pub(super) fn finish(self) -> Result<Value, Failure> {
        let mut inner = self.inner.lock().expect("stream accumulator lock");
        inner.closed = true;
        if let Some(failure) = inner.failure.take() {
            return Err(failure);
        }
        Ok(match inner.policy.mode {
            StreamMode::Collect => Value::Array(std::mem::take(&mut inner.items)),
            StreamMode::Fold => inner.acc.clone().unwrap_or(Value::Null),
        })
    }
}

fn exceeded(policy: &Stream) -> Failure {
    Failure::new(
        Class::ImplementationError,
        Retry::Never,
        format!(
            "stream.collect exceeded {} events or {} bytes",
            policy.max_events, policy.max_bytes
        ),
    )
}

fn fold_failure(error: &crate::orchestrate::ops::eval::EvalError) -> Failure {
    Failure::new(
        Class::ImplementationError,
        Retry::Never,
        format!("stream.fold expression failed: {}", error.detail),
    )
}

impl ActiveRun {
    /// Take the settled attempt's accumulator, if the step declared a stream.
    pub(super) fn take_stream_value(&mut self, id: &str) -> Option<Result<Value, Failure>> {
        self.steps
            .get_mut(id)?
            .stream
            .take()
            .map(StreamState::finish)
    }
}
