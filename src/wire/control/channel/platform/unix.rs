//! Unix control channel: a Unix domain socket plus POSIX file modes.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::sync::mpsc::SyncSender;
use std::sync::Arc;
use std::time::Duration;

use crate::platform::host::wake::Wake;
use crate::platform::host::wake_pipe::Writer as WakeWriter;
use crate::wire::control::channel::{
    ControlChannel, ControlListener, ControlStream, Endpoint, PendingCall,
};

pub(crate) struct Platform;

pub(crate) struct Listener(UnixListener);

pub(crate) struct Stream(UnixStream);

/// The bound server half. Unix hands the listener to the server loop; nothing
/// is accepted off-thread.
pub(crate) struct ControlBinding {
    user: Listener,
    admin: Listener,
    pending: SyncSender<PendingCall>,
    wake: Arc<Wake>,
}

impl ControlBinding {
    /// Split the server into both listeners and the plumbing its loop owns.
    /// Called by `server::control` (Unix-only), so the raw socket type does not
    /// leak into `daemon.rs`.
    pub(crate) fn into_parts(
        self,
    ) -> (
        UnixListener,
        UnixListener,
        SyncSender<PendingCall>,
        Arc<Wake>,
    ) {
        (self.user.0, self.admin.0, self.pending, self.wake)
    }
}

/// Wake pipe shared with `Reply::with_notify`: the supervisor writes one byte
/// after queueing a reply so the server loop can write it immediately.
#[derive(Clone)]
pub(crate) struct Notify(NotifyInner);

#[derive(Clone)]
enum NotifyInner {
    Writer(Arc<WakeWriter>),
    /// A daemon-owned wake latch (for example a flow step's completion): the
    /// reply path calls this after queueing the line, so the event loop does
    /// not have to poll a private `Receiver`.
    Fn(Arc<dyn Fn() + Send + Sync>),
}

impl Notify {
    pub(crate) fn new(stream: Arc<WakeWriter>) -> Self {
        Notify(NotifyInner::Writer(stream))
    }

    #[cfg_attr(not(feature = "flow"), allow(dead_code))]
    pub(crate) fn from_fn(wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        Notify(NotifyInner::Fn(wake))
    }

    pub(crate) fn wake(&self) {
        match &self.0 {
            NotifyInner::Writer(stream) => stream.notify(),
            NotifyInner::Fn(wake) => wake(),
        }
    }
}

impl Listener {
    pub(crate) fn bind(config: &Path, endpoint: Endpoint) -> io::Result<Self> {
        let path = config.join(endpoint.socket_name());
        if path.exists() {
            if UnixStream::connect(&path).is_ok() {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "svcd control socket is already in use",
                ));
            }
            let _ = fs::remove_file(&path);
        }
        let listener = UnixListener::bind(&path)?;
        // The socket's mode is the authorization: every local user may drive
        // the user endpoint, only root may open the admin one (#455).
        fs::set_permissions(&path, fs::Permissions::from_mode(endpoint.mode()))?;
        Ok(Listener(listener))
    }
}

impl Endpoint {
    fn socket_name(self) -> &'static str {
        match self {
            Endpoint::User => "svcd.sock",
            Endpoint::Admin => "svcd-admin.sock",
        }
    }

    /// 0666 on both endpoints: local authority is not split by endpoint
    /// (ADR-0043), so the socket a client picks cannot change which methods it
    /// may run. The daemon still refuses an admin method on the user endpoint.
    fn mode(self) -> u32 {
        0o666
    }
}

impl ControlListener for Listener {
    type Stream = Stream;

    fn incoming(&self) -> impl Iterator<Item = io::Result<Stream>> + '_ {
        self.0.incoming().map(|stream| stream.map(Stream))
    }
}

impl ControlStream for Stream {
    /// Wait until the socket is readable (or the timeout expires).
    ///
    /// The pooled stream keeps its blocking mode: poll decides when a read is
    /// safe, so a deadline never has to mutate the socket that the next request
    /// will reuse.
    fn wait_readable(&self, timeout: Duration) -> io::Result<bool> {
        let mut descriptor = libc::pollfd {
            fd: self.0.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: The pipe handle is owned by the listener or stream and stays valid for the duration of the call.
        let ready = unsafe { libc::poll(&mut descriptor, 1, millis) };
        if ready < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                return Ok(false);
            }
            return Err(error);
        }
        Ok(ready > 0)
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
        _io_stack: usize,
    ) -> io::Result<Self::Server> {
        Ok(ControlBinding {
            user,
            admin,
            pending,
            wake,
        })
    }

    fn connect(config: &Path, endpoint: Endpoint) -> io::Result<Self::Stream> {
        UnixStream::connect(config.join(endpoint.socket_name())).map(Stream)
    }

    fn remove_socket(config: &Path) {
        let _ = fs::remove_file(config.join(Endpoint::User.socket_name()));
        let _ = fs::remove_file(config.join(Endpoint::Admin.socket_name()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn config_dir(tag: &str) -> std::path::PathBuf {
        let directory = crate::platform::test_support::temp_dir().join(format!(
            "svcd-channel-mode-{}-{}-{}",
            tag,
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&directory).expect("config dir");
        directory
    }

    /// Both endpoints are local-user visible: the mode is the same, so a client
    /// cannot gain or lose methods by choosing a socket (ADR-0043).
    #[test]
    fn both_endpoints_get_the_same_mode() {
        let config = config_dir("socket");
        let user = Platform::bind(&config, Endpoint::User).expect("bind user");
        let admin = Platform::bind(&config, Endpoint::Admin).expect("bind admin");
        for (name, expected) in [("svcd.sock", 0o666), ("svcd-admin.sock", 0o666)] {
            let path = config.join(name);
            let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
            assert_eq!(mode, expected, "{name} mode: {mode:o}");
        }
        drop(user);
        drop(admin);
        let _ = fs::remove_dir_all(&config);
    }
}
