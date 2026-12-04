//! Builtin url streams (#521): the SSE and WebSocket clients that turn a
//! long-lived HTTP connection into call events, plus the blocking HTTP/TLS
//! client they share.
//!
//! Both capabilities are bounded at the call seam: the result is a summary
//! value, the events are observations, and the call deadline is the outer
//! bound. Neither capability follows redirects.

pub(crate) mod http;
pub(crate) mod sse;
pub(crate) mod tls;
pub(crate) mod ws;

#[cfg(test)]
mod test_loopback;
