//! One desktop client per user.
//!
//! The first `svc ui` creates a private lock file, binds a loopback listener and
//! writes a private state file (port + random token). A later invocation waits
//! briefly for that state, forwards "show" or "open <plugin>", and exits;
//! double-clicking a second shortcut must focus the existing window instead of
//! growing a second tray.
//!
//! The lock file is the arbiter: `create_new` is atomic, so two simultaneous
//! first runs cannot both become the owner. A lock older than [`STALE_LOCK`]
//! is treated as a crash leftover and replaced.
//!
//! This is user-scoped, not machine-scoped: `svcd` stays the single machine
//! daemon, while each logged-in user may keep their own tray client.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::kernel::registry::valid_id;

const CONNECT_RETRIES: usize = 3;
const CONNECT_RETRY_DELAY: Duration = Duration::from_millis(40);
const FORWARD_WAIT: Duration = Duration::from_secs(2);
const FORWARD_POLL: Duration = Duration::from_millis(80);
const IO_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_LINE: u64 = 4096;
const STALE_LOCK: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CaptureRequest {
    pub url: String,
    pub width: u32,
    pub height: u32,
    pub out: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Request {
    Show,
    Open(String),
    Capture(CaptureRequest),
}

/// The result of trying to become the one client for this user.
pub(crate) enum Claim {
    /// An existing client accepted the request; exit without starting.
    Forwarded,
    /// `create_new` won the lock; this process starts the listener and UI.
    Owner(Lock),
    /// Another process holds a fresh lock but did not answer.
    Busy(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    token: String,
    cmd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    out: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct State {
    port: u16,
    token: String,
    pid: u32,
}

#[derive(Serialize, Deserialize)]
struct Reply {
    ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<serde_json::Value>,
}

/// Claim the per-user client slot, forwarding to an existing client when one
/// answers. The caller must keep the returned [`Lock`] until [`start`] runs.
pub(crate) fn claim(request: &Request, state_dir: &Path) -> Claim {
    let lock_path = state_dir.join("instance.lock");
    for _ in 0..2 {
        match acquire(&lock_path) {
            Ok(lock) => return Claim::Owner(lock),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                if forward_wait(request, state_dir) {
                    return Claim::Forwarded;
                }
                if lock_is_stale(&lock_path) {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                return Claim::Busy("another svc ui is starting; retry in a moment".to_string());
            }
            Err(error) => {
                return Claim::Busy(format!("cannot create {}: {error}", lock_path.display()))
            }
        }
    }
    Claim::Busy("another svc ui is starting; retry in a moment".to_string())
}

/// A held `instance.lock`; dropping it removes the file.
pub(crate) struct Lock {
    path: PathBuf,
    removed: bool,
}

impl Lock {
    fn remove(&mut self) {
        if !self.removed {
            let _ = fs::remove_file(&self.path);
            self.removed = true;
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        self.remove();
    }
}

/// Start the per-user listener and publish its address in `instance.json`.
///
/// On any failure the lock is released (via `Drop`) and the partially-written
/// state file is removed.
pub(crate) fn start(
    mut lock: Lock,
    state_dir: &Path,
    handler: impl Fn(Request) -> Result<Option<serde_json::Value>, String> + Send + Sync + 'static,
) -> Result<Guard, String> {
    let state_path = state_dir.join("instance.json");
    if let Err(error) = super::paths::create_private_dir(state_dir) {
        return Err(format!("cannot create {}: {error}", state_dir.display()));
    }
    let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
        .map_err(|error| format!("cannot bind the instance listener: {error}"))?;
    let port = listener
        .local_addr()
        .map_err(|error| format!("cannot read the instance port: {error}"))?
        .port();
    let token = random_token();
    let state = State {
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    let encoded = serde_json::to_vec(&state)
        .map_err(|error| format!("cannot encode instance state: {error}"))?;
    if let Err(error) = super::paths::replace_file(&state_path, &encoded) {
        lock.remove();
        return Err(format!("cannot write {}: {error}", state_path.display()));
    }

    let handler = Arc::new(handler);
    let thread_token = token.clone();
    if let Err(error) = std::thread::Builder::new()
        .name("svcd-ui-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    continue;
                };
                let _ = handle_connection(stream, &thread_token, handler.as_ref());
            }
        })
    {
        let _ = fs::remove_file(&state_path);
        lock.remove();
        return Err(format!("cannot start the instance listener: {error}"));
    }
    Ok(Guard {
        state_path,
        token,
        pid: state.pid,
        port,
        lock,
    })
}

/// Removes the state file and lock on a clean shutdown; a crash leaves them for
/// the next start's stale check.
pub(crate) struct Guard {
    state_path: PathBuf,
    token: String,
    pid: u32,
    port: u16,
    lock: Lock,
}

impl Guard {
    /// 把本地截图发现信息写到插件可读的临时目录（#958）。只写 port 与 token。
    pub(crate) fn write_discovery(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            super::paths::create_private_dir(parent)
                .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
        }
        let body = serde_json::to_vec(&serde_json::json!({
            "port": self.port,
            "token": self.token,
        }))
        .map_err(|error| format!("cannot encode capture discovery: {error}"))?;
        super::paths::replace_file(path, &body)
            .map_err(|error| format!("cannot write {}: {error}", path.display()))
    }

    pub(crate) fn cleanup(&mut self) {
        if let Ok(text) = fs::read_to_string(&self.state_path) {
            if let Ok(state) = serde_json::from_str::<State>(&text) {
                if state.token == self.token && state.pid == self.pid {
                    let _ = fs::remove_file(&self.state_path);
                }
            }
        }
        self.lock.remove();
    }
}

fn acquire(path: &Path) -> std::io::Result<Lock> {
    if let Some(parent) = path.parent() {
        super::paths::create_private_dir(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options.open(path)?;
    writeln!(file, "{}", std::process::id())?;
    file.sync_all()?;
    Ok(Lock {
        path: path.to_path_buf(),
        removed: false,
    })
}

fn lock_is_stale(path: &Path) -> bool {
    let Ok(metadata) = fs::metadata(path) else {
        return true;
    };
    let old = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .map(|age| age > STALE_LOCK)
        .unwrap_or(true);
    if !old {
        return false;
    }
    // mtime alone cannot tell a long-lived client from a crash: a live pid
    // keeps the lock even when it is hours old.
    !matches!(read_lock_pid(path), Some(pid) if super::native::process_alive(pid))
}

fn read_lock_pid(path: &Path) -> Option<u32> {
    fs::read_to_string(path)
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

fn forward_wait(request: &Request, state_dir: &Path) -> bool {
    let deadline = Instant::now() + FORWARD_WAIT;
    loop {
        if forward_at(request, state_dir) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(FORWARD_POLL);
    }
}

fn forward_at(request: &Request, state_dir: &Path) -> bool {
    let Ok(state) = read_state(state_dir) else {
        return false;
    };
    let line = match encode(&state.token, request) {
        Ok(line) => line,
        Err(_) => return false,
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, state.port));
    for attempt in 0..CONNECT_RETRIES {
        if let Ok(mut stream) = TcpStream::connect_timeout(&addr, IO_TIMEOUT) {
            let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
            let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
            if stream.write_all(line.as_bytes()).is_ok() {
                let mut reader = BufReader::new(stream);
                let mut reply = String::new();
                if reader.read_line(&mut reply).is_ok() {
                    if let Ok(reply) = serde_json::from_str::<Reply>(reply.trim()) {
                        if reply.ok {
                            return true;
                        }
                    }
                }
            }
        }
        if attempt + 1 < CONNECT_RETRIES {
            std::thread::sleep(CONNECT_RETRY_DELAY);
        }
    }
    false
}

fn handle_connection(
    mut stream: TcpStream,
    token: &str,
    handler: &(impl Fn(Request) -> Result<Option<serde_json::Value>, String> + ?Sized),
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.by_ref().take(MAX_LINE).read_line(&mut line)?;
    let reply = match decode(&line, token) {
        Ok(request) => match handler(request) {
            Ok(result) => Reply {
                ok: true,
                error: None,
                result,
            },
            Err(error) => Reply {
                ok: false,
                error: Some(error),
                result: None,
            },
        },
        Err(error) => Reply {
            ok: false,
            error: Some(error),
            result: None,
        },
    };
    let mut encoded = serde_json::to_vec(&reply).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    encoded.push(b'\n');
    stream.write_all(&encoded)?;
    Ok(())
}

fn encode(token: &str, request: &Request) -> Result<String, serde_json::Error> {
    let empty = || Envelope {
        token: token.to_string(),
        cmd: String::new(),
        plugin: None,
        url: None,
        width: None,
        height: None,
        out: None,
    };
    let envelope = match request {
        Request::Show => Envelope {
            cmd: "show".into(),
            ..empty()
        },
        Request::Open(plugin) => Envelope {
            cmd: "open".into(),
            plugin: Some(plugin.clone()),
            ..empty()
        },
        Request::Capture(capture) => Envelope {
            cmd: "capture".into(),
            url: Some(capture.url.clone()),
            width: Some(capture.width),
            height: Some(capture.height),
            out: Some(capture.out.to_string_lossy().into_owned()),
            ..empty()
        },
    };
    let mut line = serde_json::to_string(&envelope)?;
    line.push('\n');
    Ok(line)
}

fn decode(line: &str, expected_token: &str) -> Result<Request, String> {
    if line.trim().is_empty() {
        return Err("empty request".into());
    }
    let envelope: Envelope =
        serde_json::from_str(line).map_err(|_| "invalid request".to_string())?;
    if envelope.token != expected_token {
        return Err("bad token".into());
    }
    match envelope.cmd.as_str() {
        "show" => Ok(Request::Show),
        "open" => {
            let plugin = envelope.plugin.unwrap_or_default();
            if valid_id(&plugin) {
                Ok(Request::Open(plugin))
            } else {
                Err("invalid plugin id".into())
            }
        }
        "capture" => {
            let url = envelope
                .url
                .ok_or_else(|| "capture needs url".to_string())?;
            let out = envelope
                .out
                .ok_or_else(|| "capture needs out".to_string())?;
            Ok(Request::Capture(CaptureRequest {
                url,
                width: envelope.width.unwrap_or(1280),
                height: envelope.height.unwrap_or(800),
                out: PathBuf::from(out),
            }))
        }
        _ => Err("unknown command".into()),
    }
}

fn read_state(state_dir: &Path) -> Result<State, ()> {
    let text = fs::read_to_string(state_dir.join("instance.json")).map_err(|_| ())?;
    serde_json::from_str(&text).map_err(|_| ())
}

fn random_token() -> String {
    let mut bytes = [0u8; 16];
    // A getrandom failure is exceptional; the OS RNG is the only source here,
    // and a predictable token would let another local user drive the tray.
    if getrandom::getrandom(&mut bytes).is_err() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|value| value.as_nanos())
            .unwrap_or(0);
        bytes[..16].copy_from_slice(&nonce.to_le_bytes()[..16]);
    }
    let mut token = String::with_capacity(32);
    for byte in bytes {
        token.push_str(&format!("{byte:02x}"));
    }
    token
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> crate::platform::test_support::TempDir {
        crate::platform::test_support::TempDir::with_prefix(&format!("svcd-instance-{name}"))
    }

    #[test]
    fn a_second_invocation_reaches_the_first_client_and_the_state_is_removed() {
        let scratch = scratch("forward");
        let dir = scratch.path();
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = received.clone();
        let Claim::Owner(lock) = claim(&Request::Show, dir) else {
            panic!("first claim must own");
        };
        let mut guard = start(lock, dir, move |request| {
            sink.lock().expect("lock").push(request);
            Ok(None)
        })
        .expect("instance");
        guard
            .write_discovery(&dir.join("capture.json"))
            .expect("discovery");
        let discovery: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.join("capture.json")).expect("read"))
                .expect("discovery json");
        assert_eq!(discovery["port"].as_u64().is_some(), true);
        assert_eq!(discovery["token"].as_str().map(str::len), Some(32));

        assert!(matches!(
            claim(&Request::Open("demo".into()), dir),
            Claim::Forwarded
        ));
        assert!(matches!(claim(&Request::Show, dir), Claim::Forwarded));
        assert_eq!(
            received.lock().expect("lock").as_slice(),
            &[Request::Open("demo".into()), Request::Show]
        );
        guard.cleanup();
        assert!(!dir.join("instance.json").exists());
        assert!(!dir.join("instance.lock").exists());
    }

    #[test]
    fn a_held_lock_is_not_acquired_twice() {
        let scratch = scratch("lock");
        let dir = scratch.path();
        let first = claim(&Request::Show, dir);
        let Claim::Owner(lock) = first else {
            panic!("first claim must own");
        };
        // The second claim may not become the owner while the first is fresh.
        assert!(matches!(claim(&Request::Show, dir), Claim::Busy(_)));
        drop(lock);
        assert!(matches!(claim(&Request::Show, dir), Claim::Owner(_)));
    }

    #[test]
    fn a_lock_records_its_pid_and_liveness_is_visible() {
        let scratch = scratch("pid");
        let path = scratch.path().join("instance.lock");
        let lock = acquire(&path).expect("lock");
        assert_eq!(read_lock_pid(&path), Some(std::process::id()));
        assert!(crate::desktop::native::process_alive(std::process::id()));
        drop(lock);
        assert!(!path.exists());
    }

    #[test]
    fn an_old_lock_with_a_live_pid_is_not_stale() {
        let scratch = scratch("stale");
        let path = scratch.path().join("instance.lock");
        let old = std::time::SystemTime::now() - Duration::from_secs(60);
        let stamp = |path: &Path| {
            let file = fs::OpenOptions::new().write(true).open(path).expect("open");
            file.set_times(
                std::fs::FileTimes::new()
                    .set_accessed(old)
                    .set_modified(old),
            )
            .expect("times");
        };
        fs::write(&path, format!("{}", std::process::id())).expect("live pid");
        stamp(&path);
        assert!(!lock_is_stale(&path), "a live client is not stale");
        fs::write(&path, format!("{}", u32::MAX)).expect("dead pid");
        stamp(&path);
        assert!(lock_is_stale(&path), "a dead pid with an old lock is stale");
    }

    #[test]
    fn a_valid_open_request_round_trips() {
        let line = encode("t0ken", &Request::Open("demo".into())).expect("encode");
        assert_eq!(
            decode(&line, "t0ken").expect("decode"),
            Request::Open("demo".into())
        );
    }

    #[test]
    fn show_round_trips() {
        let line = encode("t0ken", &Request::Show).expect("encode");
        assert_eq!(decode(&line, "t0ken").expect("decode"), Request::Show);
    }

    #[test]
    fn a_wrong_token_unknown_command_or_invalid_id_is_rejected() {
        let line = encode("t0ken", &Request::Show).expect("encode");
        assert_eq!(decode(&line, "other").expect_err("token"), "bad token");

        let bad_command = r#"{"token":"t0ken","cmd":"rm -rf"}"#;
        assert_eq!(
            decode(bad_command, "t0ken").expect_err("cmd"),
            "unknown command"
        );

        let bad_id = r#"{"token":"t0ken","cmd":"open","plugin":"../x"}"#;
        assert_eq!(
            decode(bad_id, "t0ken").expect_err("id"),
            "invalid plugin id"
        );
    }

    #[test]
    fn capture_command_round_trips() {
        let request = Request::Capture(CaptureRequest {
            url: "http://127.0.0.1:8787/plugin-ui/webxui/x/p/home/".into(),
            width: 1280,
            height: 800,
            out: PathBuf::from("D:/tmp/capture.png"),
        });
        let line = encode("t0ken", &request).expect("encode");
        assert_eq!(decode(&line, "t0ken").expect("decode"), request);
    }

    #[test]
    fn empty_input_is_an_error_not_an_open() {
        assert!(decode("", "t0ken").is_err());
        assert!(decode("  ", "t0ken").is_err());
    }

    #[test]
    fn tokens_are_hex_and_not_repeated() {
        let first = random_token();
        let second = random_token();
        assert_eq!(first.len(), 32);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }
}
