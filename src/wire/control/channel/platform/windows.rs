//! Windows control channel: a byte-mode named pipe.
//!
//! The pipe is created on demand, one instance per accepted connection. A byte
//! mode pipe opened without `FILE_FLAG_OVERLAPPED` has no read timeout, so the
//! stream peeks before every read; that is what keeps the deadline and the
//! disconnect token observable.

use std::ffi::OsStr;
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::{self, BufReader, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, RawHandle};
use std::path::Path;
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::CreateFileW;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PeekNamedPipe, WaitNamedPipeW,
};

use crate::platform::host::acl::Acl;
use crate::platform::host::wake::Wake;
use crate::wire::control::channel::{
    ControlChannel, ControlListener, ControlStream, Endpoint, PendingCall, Reply,
};
use crate::wire::message::ipc;
use crate::wire::message::rpc;

const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
const PIPE_WAIT: u32 = 0x0000_0000;
const PIPE_UNLIMITED_INSTANCES: u32 = 255;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OPEN_EXISTING: u32 = 3;
const ERROR_FILE_NOT_FOUND: u32 = 2;
const ERROR_BROKEN_PIPE: u32 = 109;
const ERROR_PIPE_BUSY: u32 = 231;
/// How long a client waits for the control pipe to exist or free up. The
/// Windows accept loop only keeps an instance alive while it waits for a
/// connection, so a missing pipe is a stopped daemon *or* the gap between two
/// connections; a short grace separates the two without making every probe of a
/// stopped daemon pay the old fixed second (#505).
const CONNECT_WAIT: Duration = Duration::from_millis(100);
/// Re-check period for a missing pipe. `WaitNamedPipeW` handles the busy case.
const CONNECT_POLL: Duration = Duration::from_millis(10);
/// How long one `WaitNamedPipeW` waits for a busy instance to free up.
const BUSY_WAIT_MS: u32 = 50;
const ERROR_PIPE_CONNECTED: u32 = 535;
const ERROR_PIPE_NOT_CONNECTED: u32 = 233;

pub(crate) struct Platform;

pub(crate) struct Listener {
    name: Vec<u16>,
    acl: Arc<Acl>,
}

pub(crate) struct Stream(File);

pub(crate) struct Incoming {
    name: Vec<u16>,
    acl: Arc<Acl>,
}

/// The thread-per-connection fallback owns the accept loop. It is started by
/// [`Platform::into_server`] and the value itself is only a marker the
/// composition root hands to the driver that owns the HTTP loop.
pub(crate) struct ControlBinding;

/// The wake pipe has no Windows counterpart in this channel: the supervisor's
/// reply is picked up by the thread that owns the connection. A caller-owned
/// latch is still useful for a reply that arrives on a worker (the flow step
/// control queue, #636).
#[derive(Clone)]
pub(crate) struct Notify(Option<Arc<dyn Fn() + Send + Sync>>);

impl Notify {
    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub(crate) fn from_fn(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Notify(Some(wake))
    }

    pub(crate) fn wake(&self) {
        if let Some(wake) = &self.0 {
            wake();
        }
    }
}

impl Listener {
    pub(crate) fn bind(config: &Path, endpoint: Endpoint) -> io::Result<Self> {
        let name = wide(&pipe_name(config, endpoint));
        if pipe_exists(&name) {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "svcd control pipe is already in use",
            ));
        }
        let acl = Arc::new(endpoint_acl(endpoint)?);
        Ok(Listener { name, acl })
    }
}

/// Which DACL a newly bound endpoint gets. The install mode decides, not the
/// config path: a system install may live outside `%ProgramData%` (#460).
///
/// Both endpoints share one DACL: local authority is not split by endpoint
/// (ADR-0043). The endpoint a request travels on still decides dispatch and the
/// daemon still refuses an admin method on the user endpoint, but who may
/// connect is the same local-user rule everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AclKind {
    Private,
    Shared,
}

fn acl_kind(user_mode: bool, _endpoint: Endpoint) -> AclKind {
    if user_mode {
        AclKind::Private
    } else {
        AclKind::Shared
    }
}

fn endpoint_acl(endpoint: Endpoint) -> io::Result<Acl> {
    match acl_kind(crate::platform::paths::user_mode(), endpoint) {
        AclKind::Private => Acl::private(false),
        AclKind::Shared => Acl::shared(false),
    }
}

impl ControlListener for Listener {
    type Stream = Stream;

    fn incoming(&self) -> impl Iterator<Item = io::Result<Stream>> + '_ {
        Incoming {
            name: self.name.clone(),
            acl: Arc::clone(&self.acl),
        }
    }
}

fn pipe_exists(name: &[u16]) -> bool {
    // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle != INVALID_HANDLE_VALUE {
        // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
        unsafe { CloseHandle(handle) };
        return true;
    }
    // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
    unsafe { GetLastError() == ERROR_PIPE_BUSY }
}

impl Iterator for Incoming {
    type Item = io::Result<Stream>;

    fn next(&mut self) -> Option<Self::Item> {
        let attributes = self.acl.attributes();
        // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
        let handle = unsafe {
            CreateNamedPipeW(
                self.name.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_UNLIMITED_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                &attributes,
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Some(Err(io::Error::last_os_error()));
        }
        // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
        let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };
        if connected == 0 {
            // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
            let error = unsafe { GetLastError() };
            if error != ERROR_PIPE_CONNECTED {
                // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
                unsafe { CloseHandle(handle) };
                return Some(Err(io::Error::from_raw_os_error(error as i32)));
            }
        }
        // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
        let file = unsafe { File::from_raw_handle(handle as RawHandle) };
        Some(Ok(Stream(file)))
    }
}

impl ControlStream for Stream {
    /// Wait until the pipe has bytes (or the timeout expires).
    ///
    /// A byte-mode pipe opened without `FILE_FLAG_OVERLAPPED` has no read
    /// timeout: a plain `ReadFile` would block until the supervisor answers.
    /// Peeking first makes the blocking read safe: it only runs when at least
    /// one byte is already available, so the loop can check its deadline and
    /// the disconnect token between peeks.
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        let mut available = 0u32;
        // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
        let peeked = unsafe {
            PeekNamedPipe(
                self.0.as_raw_handle() as _,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut available,
                std::ptr::null_mut(),
            )
        };
        if peeked != 0 {
            if available > 0 {
                return Ok(true);
            }
            std::thread::sleep(timeout);
            return Ok(false);
        }
        // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
        let error = unsafe { GetLastError() };
        if error == ERROR_BROKEN_PIPE || error == ERROR_PIPE_NOT_CONNECTED {
            // Report readable so the following read observes EOF.
            return Ok(true);
        }
        Err(io::Error::from_raw_os_error(error as i32))
    }
}

impl Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

impl Write for Stream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl ControlChannel for Platform {
    type Stream = Stream;
    type Listener = Listener;
    type Server = ControlBinding;

    fn bind(config: &Path, endpoint: Endpoint) -> io::Result<Self::Listener> {
        Listener::bind(config, endpoint)
    }

    fn into_server(
        user: Self::Listener,
        admin: Self::Listener,
        pending: SyncSender<PendingCall>,
        wake: Arc<Wake>,
        io_stack: usize,
    ) -> io::Result<Self::Server> {
        spawn_accept(
            user,
            Endpoint::User,
            pending.clone(),
            wake.clone(),
            io_stack,
        )?;
        spawn_accept(admin, Endpoint::Admin, pending, wake, io_stack)?;
        Ok(ControlBinding)
    }

    fn connect(config: &Path, endpoint: Endpoint) -> io::Result<Self::Stream> {
        let name = wide(&pipe_name(config, endpoint));
        let started = Instant::now();
        loop {
            // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
            let handle = unsafe {
                CreateFileW(
                    name.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if handle != INVALID_HANDLE_VALUE {
                // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
                let file = unsafe { File::from_raw_handle(handle as RawHandle) };
                return Ok(Stream(file));
            }
            // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
            let error = unsafe { GetLastError() };
            match error {
                // The pipe name only exists while an instance waits for a
                // connection, and the accept thread recreates it between
                // connections. A missing pipe is therefore either a stopped
                // daemon or that momentary gap: give it a short grace, not the
                // old fixed second that every probe of a stopped daemon paid
                // (#505).
                ERROR_FILE_NOT_FOUND | ERROR_PIPE_BUSY => {
                    let busy = error == ERROR_PIPE_BUSY;
                    if started.elapsed() >= CONNECT_WAIT {
                        return Err(if busy {
                            io::Error::new(io::ErrorKind::TimedOut, "svcd control pipe is busy")
                        } else {
                            io::Error::new(
                                io::ErrorKind::NotFound,
                                "svcd is not running: its control pipe does not exist",
                            )
                        });
                    }
                    if busy {
                        // A pipe exists and every instance is busy: wait for
                        // one to free up instead of polling blindly.
                        // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
                        unsafe { WaitNamedPipeW(name.as_ptr(), BUSY_WAIT_MS) };
                    } else {
                        std::thread::sleep(CONNECT_POLL);
                    }
                }
                other => return Err(io::Error::from_raw_os_error(other as i32)),
            }
        }
    }

    fn remove_socket(_config: &Path) {
        // A named pipe disappears with its last handle; there is no filesystem
        // entry to unlink.
    }
}

/// One thread per control connection, exactly like the old fallback.
/// One accept thread per endpoint: the thread owns the endpoint's tier, so a
/// connection can never be mislabelled.
fn spawn_accept(
    listener: Listener,
    endpoint: Endpoint,
    pending: SyncSender<PendingCall>,
    wake: Arc<Wake>,
    io_stack: usize,
) -> io::Result<()> {
    std::thread::Builder::new()
        .name(match endpoint {
            Endpoint::User => "svcd-channel".into(),
            Endpoint::Admin => "svcd-channel-admin".into(),
        })
        .stack_size(io_stack)
        .spawn(move || {
            for incoming in listener.incoming() {
                let stream = match incoming {
                    Ok(stream) => stream,
                    Err(error) => {
                        eprintln!("svcd: channel accept failed: {}", error);
                        continue;
                    }
                };
                let pending = pending.clone();
                let wake = wake.clone();
                let _ = std::thread::Builder::new()
                    .name("svcd-channel-conn".into())
                    .stack_size(io_stack)
                    .spawn(move || serve_connection(stream, pending, wake, endpoint));
            }
        })
        .map(|_| ())
}

fn serve_connection(
    stream: Stream,
    tx: SyncSender<PendingCall>,
    wake: Arc<Wake>,
    endpoint: Endpoint,
) {
    let mut reader = BufReader::new(stream);
    loop {
        let line = match ipc::read_frame_limit(&mut reader, ipc::LOCAL_FRAME_MAX) {
            Ok(Some(line)) => line,
            Ok(None) => return,
            Err(error) => {
                let response = rpc::err(None, -32700, &format!("invalid frame: {}", error));
                let _ = ipc::write_frame_limit(
                    reader.get_mut(),
                    &rpc::to_line(&response),
                    ipc::LOCAL_FRAME_MAX,
                );
                return;
            }
        };
        let (reply_tx, reply_rx) = std::sync::mpsc::channel();
        // The supervisor queue is bounded (`limits.pending_queue`). Windows has
        // one thread per control connection, so a full queue blocks that
        // connection's thread here: that is the fallback's backpressure, with
        // no unbounded growth. Unix answers the same condition with -32000 on
        // the server loop (see `server::control::listener`).
        if tx
            .send(PendingCall {
                line,
                reply: Reply::plain(reply_tx),
                endpoint,
            })
            .is_err()
        {
            return;
        }
        wake.notify();
        loop {
            let Ok(response) = reply_rx.recv() else {
                return;
            };
            let final_frame = serde_json::from_str::<serde_json::Value>(&response)
                .ok()
                .and_then(|value| value.get("id").cloned())
                .is_some();
            if ipc::write_frame_limit(reader.get_mut(), &response, ipc::LOCAL_FRAME_MAX).is_err() {
                return;
            }
            if final_frame {
                break;
            }
        }
    }
}

fn pipe_name(config: &Path, endpoint: Endpoint) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    config.to_string_lossy().hash(&mut hasher);
    let suffix = match endpoint {
        Endpoint::User => "svcd",
        Endpoint::Admin => "svcd-admin",
    };
    format!(r"\\.\pipe\{}-{:016x}", suffix, hasher.finish())
}

fn wide(value: &str) -> Vec<u16> {
    OsStr::new(value).encode_wide().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_install_mode_decides_the_acl_not_the_config_path() {
        // A system install with a custom prefix (`d:\svcd\config`) shares both
        // endpoints with local users; only a user-mode daemon is private (#460,
        // ADR-0043).
        assert_eq!(acl_kind(false, Endpoint::User), AclKind::Shared);
        assert_eq!(acl_kind(false, Endpoint::Admin), AclKind::Shared);
        assert_eq!(acl_kind(true, Endpoint::User), AclKind::Private);
        assert_eq!(acl_kind(true, Endpoint::Admin), AclKind::Private);
    }
}
