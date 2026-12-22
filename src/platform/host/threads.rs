//! Explicit stack sizes for short-lived runtime threads. The OS default is
//! usually 2 MiB of reserve per thread; embedded targets care about both the
//! reserve and the pages touched, so keep request/control threads bounded.
//!
//! The values come from `limits` (the derived budget, workload shape and
//! optional `svcd.conf` overrides). They are read when a thread is created;
//! changing the config requires a daemon restart.

/// HTTP/WS request handlers that parse JSON and serve a response.
///
/// Only the connection loops and the blocking pool create these threads; a
/// Windows build without HTTP has neither.
#[cfg(any(unix, feature = "http"))]
pub(crate) fn request_stack(limits: &crate::platform::limits::Limits) -> usize {
    limits.request_stack_bytes
}

/// Control-channel, plugin stdout/stderr and other short I/O loops.
pub(crate) fn io_stack(limits: &crate::platform::limits::Limits) -> usize {
    limits.io_stack_bytes
}

/// Streaming package/asset handlers need more headroom than a plain I/O loop:
/// they parse tar/JSON, write through the HTTP layer, and may gzip a response
/// (the deflate encoder needs a few hundred KiB of stack in debug builds). Keep
/// a floor even in the low profile, where `request_stack` can be 128 KiB.
#[cfg(any(unix, feature = "http"))]
pub(crate) fn transfer_stack(limits: &crate::platform::limits::Limits) -> usize {
    request_stack(limits).max(512 * 1024)
}
