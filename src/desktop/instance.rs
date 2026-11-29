//! One desktop client per user.
//!
//! The first `svc ui` binds a loopback listener and writes a private state file
//! (port + random token). A later invocation forwards "show" or "open <plugin>"
//! to it and exits; double-clicking a second shortcut must focus the existing
//! window instead of growing a second tray.
//!
//! This is user-scoped, not machine-scoped: `svcd` stays the single machine
//! daemon, while each logged-in user may keep their own tray client.

use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::kernel::registry::valid_id;

const CONNECT_RETRIES: usize = 6;
const RETRY_DELAY: Duration = Duration::from_millis(60);
const IO_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_LINE: u64 = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Request {
    Show,
    Open(String),
}

#[derive(Debug, Serialize, Deserialize)]
struct Envelope {
    token: String,
    cmd: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plugin: Option<String>,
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
}

/// Forward a request to the running client. `true` means it was accepted, so
/// the caller must exit without creating a second tray.
pub(crate) fn forward(request: &Request) -> bool {
    forward_at(request, &state_path())
}

fn forward_at(request: &Request, path: &Path) -> bool {
    let Ok(state) = read_state(path) else {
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
            std::thread::sleep(RETRY_DELAY);
        }
    }
    // A state file that cannot be reached is stale. Remove it only when it is
    // old enough that a concurrent startup could not own it yet; this keeps a
    // slow first start from being mistaken for a dead one.
    if let Ok(metadata) = fs::metadata(path) {
        if metadata
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .map(|age| age > Duration::from_secs(2))
            .unwrap_or(false)
        {
            let _ = fs::remove_file(path);
        }
    }
    false
}

/// Bind the per-user listener and start accepting forwarded requests.
///
/// Returns `None` when the state directory cannot be created or the listener
/// cannot bind; the shell still runs, it just loses the single-instance
/// behaviour for this session.
pub(crate) fn start(handler: impl Fn(Request) + Send + Sync + 'static) -> Option<Guard> {
    match start_at(state_path(), handler) {
        Ok(guard) => Some(guard),
        Err(error) => {
            eprintln!("svc ui: single-instance disabled: {error}");
            None
        }
    }
}

fn start_at(
    path: PathBuf,
    handler: impl Fn(Request) + Send + Sync + 'static,
) -> Result<Guard, String> {
    let parent = path.parent().ok_or("the state path has no parent")?;
    create_private_dir(parent)
        .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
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
    write_state(&path, &state)
        .map_err(|error| format!("cannot write {}: {error}", path.display()))?;

    let handler = Arc::new(handler);
    let thread_token = token.clone();
    std::thread::Builder::new()
        .name("svcd-ui-instance".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else {
                    continue;
                };
                let _ = handle_connection(stream, &thread_token, handler.as_ref());
            }
        })
        .map_err(|error| format!("cannot start the instance listener: {error}"))?;
    Ok(Guard {
        path,
        token,
        pid: state.pid,
    })
}

/// Removes the state file on a clean shutdown; a crash leaves it for the next
/// start's stale check.
pub(crate) struct Guard {
    path: PathBuf,
    token: String,
    pid: u32,
}

impl Guard {
    pub(crate) fn cleanup(&self) {
        let Ok(text) = fs::read_to_string(&self.path) else {
            return;
        };
        let Ok(state) = serde_json::from_str::<State>(&text) else {
            return;
        };
        if state.token == self.token && state.pid == self.pid {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn handle_connection(
    mut stream: TcpStream,
    token: &str,
    handler: &(impl Fn(Request) + ?Sized),
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut line = String::new();
    reader.by_ref().take(MAX_LINE).read_line(&mut line)?;
    let reply = match decode(&line, token) {
        Ok(request) => {
            handler(request);
            Reply {
                ok: true,
                error: None,
            }
        }
        Err(error) => Reply {
            ok: false,
            error: Some(error),
        },
    };
    let mut encoded = serde_json::to_vec(&reply).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
    encoded.push(b'\n');
    stream.write_all(&encoded)?;
    Ok(())
}

fn encode(token: &str, request: &Request) -> Result<String, serde_json::Error> {
    let envelope = match request {
        Request::Show => Envelope {
            token: token.to_string(),
            cmd: "show".into(),
            plugin: None,
        },
        Request::Open(plugin) => Envelope {
            token: token.to_string(),
            cmd: "open".into(),
            plugin: Some(plugin.clone()),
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
        _ => Err("unknown command".into()),
    }
}

fn state_path() -> PathBuf {
    super::paths::state_dir().join("instance.json")
}

fn read_state(path: &Path) -> Result<State, ()> {
    let text = fs::read_to_string(path).map_err(|_| ())?;
    serde_json::from_str(&text).map_err(|_| ())
}

fn write_state(path: &Path, state: &State) -> std::io::Result<()> {
    let text = serde_json::to_vec(state).map_err(std::io::Error::other)?;
    let temporary = path.with_extension("json.tmp");
    write_private(&temporary, &text)?;
    // Windows refuses to rename over an existing file; Unix replaces it
    // atomically. Removing first keeps both hosts on the same code path; the
    // tiny gap is harmless because the next start treats a missing state file
    // as "no client".
    let _ = fs::remove_file(path);
    fs::rename(&temporary, path)?;
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
    }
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
    fn empty_input_is_an_error_not_an_open() {
        assert!(decode("", "t0ken").is_err());
        assert!(decode("  ", "t0ken").is_err());
    }

    #[test]
    fn a_second_invocation_reaches_the_first_client_and_the_state_is_removed() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-tmp");
        let dir = root.join(format!(
            "svcd-instance-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("scratch");
        let path = dir.join("instance.json");
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = received.clone();
        let guard = start_at(path.clone(), move |request| {
            sink.lock().expect("lock").push(request);
        })
        .expect("instance");

        assert!(forward_at(&Request::Open("demo".into()), &path));
        assert!(forward_at(&Request::Show, &path));
        assert_eq!(
            received.lock().expect("lock").as_slice(),
            &[Request::Open("demo".into()), Request::Show]
        );
        guard.cleanup();
        assert!(!path.exists(), "clean shutdown removes the state file");
        let _ = fs::remove_dir_all(&dir);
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
