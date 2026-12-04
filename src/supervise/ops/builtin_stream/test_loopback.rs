//! Loopback servers for the builtin stream tests (#521).
//!
//! Plain TCP is enough for most cases; the TLS helper exists so the rustls
//! handshake and chunked SSE body are exercised end to end, not mocked.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::kernel::contract::{Event, EventSink};

const READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Capture the call event sink for assertions.
pub(crate) fn capture() -> (EventSink, mpsc::Receiver<Event>) {
    let (sender, receiver) = mpsc::channel();
    let sink: EventSink = Box::new(move |event| {
        let _ = sender.send(event);
    });
    (sink, receiver)
}

pub(crate) fn drain(receiver: &mpsc::Receiver<Event>) -> Vec<Event> {
    receiver.try_iter().collect()
}

pub(crate) fn allow(port: u16) -> Vec<String> {
    vec![format!("127.0.0.1:{port}")]
}

#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
}

impl Request {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub(crate) struct Server {
    pub port: u16,
    handle: JoinHandle<()>,
}

impl Server {
    pub(crate) fn join(self) {
        self.handle.join().expect("test server");
    }
}

/// Accept exactly the requested number of connections in order. The handler
/// runs on the server thread; a panic fails the test at join.
pub(crate) fn serve<F>(connections: usize, handler: F) -> Server
where
    F: Fn(usize, &mut TcpStream, Request) + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").expect("listener");
    let port = listener.local_addr().expect("addr").port();
    let handle = thread::spawn(move || {
        for index in 0..connections {
            let Ok((mut socket, _)) = listener.accept() else {
                return;
            };
            let _ = socket.set_read_timeout(Some(READ_TIMEOUT));
            let _ = socket.set_write_timeout(Some(READ_TIMEOUT));
            let request = read_head(&mut socket).expect("request head");
            handler(index, &mut socket, request);
        }
    });
    Server { port, handle }
}

pub(crate) fn read_head<R: Read>(reader: &mut R) -> std::io::Result<Request> {
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = reader.read(&mut chunk)?;
        if read == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request closed before the head",
            ));
        }
        bytes.extend_from_slice(&chunk[..read]);
        if find(&bytes, b"\r\n\r\n").is_some() {
            break;
        }
        if bytes.len() > 16 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request head too large",
            ));
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines = text.split("\r\n");
    let request = lines
        .next()
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "empty request"))?;
    let mut parts = request.split(' ');
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_ascii_lowercase(), value.trim().to_string()));
        }
    }
    Ok(Request {
        method,
        path,
        headers,
    })
}

pub(crate) fn write_head<W: Write>(writer: &mut W, status: &str, headers: &[(&str, &str)]) {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    for (name, value) in headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes()).expect("write head");
    writer.flush().expect("flush head");
}

pub(crate) fn write_chunk<W: Write>(writer: &mut W, payload: &[u8]) {
    write!(writer, "{:x}\r\n", payload.len()).expect("chunk size");
    writer.write_all(payload).expect("chunk");
    writer.write_all(b"\r\n").expect("chunk end");
    writer.flush().expect("flush chunk");
}

/// Encode one HTTP chunk without writing it, so a test can put every chunk
/// in a single write and avoid racing the client's close.
pub(crate) fn chunk_bytes(payload: &[u8]) -> Vec<u8> {
    let mut bytes = format!("{:x}\r\n", payload.len()).into_bytes();
    bytes.extend_from_slice(payload);
    bytes.extend_from_slice(b"\r\n");
    bytes
}

/// Wait until the client closes, so the handler exits without racing the test.
pub(crate) fn wait_for_close(socket: &mut TcpStream) {
    let _ = socket.set_read_timeout(Some(READ_TIMEOUT));
    let mut byte = [0u8; 1];
    while let Ok(read) = socket.read(&mut byte) {
        if read == 0 {
            break;
        }
    }
}

pub(crate) fn end_chunks<W: Write>(writer: &mut W) {
    writer.write_all(b"0\r\n\r\n").expect("last chunk");
    writer.flush().expect("flush last chunk");
}

/// Server side of one frame: returns (fin, opcode, payload). A masked client
/// frame is unmasked; an unmasked one is returned as-is.
pub(crate) fn read_frame<R: Read>(reader: &mut R) -> Option<(bool, u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head).ok()?;
    let fin = head[0] & 0x80 != 0;
    let opcode = head[0] & 0x0f;
    let masked = head[1] & 0x80 != 0;
    let mut length = (head[1] & 0x7f) as u64;
    if length == 126 {
        let mut wide = [0u8; 2];
        reader.read_exact(&mut wide).ok()?;
        length = u16::from_be_bytes(wide) as u64;
    } else if length == 127 {
        let mut wide = [0u8; 8];
        reader.read_exact(&mut wide).ok()?;
        length = u64::from_be_bytes(wide);
    }
    let mut key = [0u8; 4];
    if masked {
        reader.read_exact(&mut key).ok()?;
    }
    let mut payload = vec![0u8; length as usize];
    reader.read_exact(&mut payload).ok()?;
    if masked {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= key[index % 4];
        }
    }
    Some((fin, opcode, payload))
}

/// Server frames are never masked.
pub(crate) fn write_frame<W: Write>(writer: &mut W, opcode: u8, payload: &[u8], fin: bool) {
    let mut frame = vec![if fin { 0x80 | opcode } else { opcode }];
    let length = payload.len();
    if length <= 125 {
        frame.push(length as u8);
    } else if length <= u16::MAX as usize {
        frame.push(126);
        frame.extend_from_slice(&(length as u16).to_be_bytes());
    } else {
        frame.push(127);
        frame.extend_from_slice(&(length as u64).to_be_bytes());
    }
    frame.extend_from_slice(payload);
    writer.write_all(&frame).expect("frame");
    writer.flush().expect("flush frame");
}

pub(crate) fn accept_for(key: &str) -> String {
    use base64::Engine as _;
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(key.as_bytes());
    hasher.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    base64::engine::general_purpose::STANDARD.encode(hasher.finalize())
}

/// Perform the server handshake on an accepted socket.
pub(crate) fn accept_websocket(socket: &mut TcpStream, request: &Request) -> bool {
    let Some(key) = request.header("sec-websocket-key") else {
        return false;
    };
    let accept = accept_for(key);
    write_head(
        socket,
        "101 Switching Protocols",
        &[
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Accept", &accept),
        ],
    );
    true
}

pub(crate) struct TlsServer {
    pub port: u16,
    pub certificate: CertificateDer<'static>,
    handle: JoinHandle<()>,
}

impl TlsServer {
    pub(crate) fn join(self) {
        self.handle.join().expect("tls test server");
    }
}

/// Accept one TLS connection with a throwaway certificate for localhost; the
/// caller registers the returned certificate through http::trust_for_test.
pub(crate) fn serve_tls<F>(handler: F) -> TlsServer
where
    F: Fn(&mut rustls::StreamOwned<rustls::ServerConnection, TcpStream>, Request) + Send + 'static,
{
    let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
        .expect("self-signed certificate");
    let certificate = generated.cert.der().clone();
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(generated.key_pair.serialize_der()));
    let config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(vec![certificate.clone()], key)
        .expect("server config");
    let listener = TcpListener::bind("127.0.0.1:0").expect("tls listener");
    let port = listener.local_addr().expect("addr").port();
    let handle = thread::spawn(move || {
        let Ok((socket, _)) = listener.accept() else {
            return;
        };
        let _ = socket.set_read_timeout(Some(READ_TIMEOUT));
        let _ = socket.set_write_timeout(Some(READ_TIMEOUT));
        let connection = rustls::ServerConnection::new(Arc::new(config)).expect("server tls");
        let mut stream = rustls::StreamOwned::new(connection, socket);
        let request = read_head(&mut stream).expect("tls request head");
        handler(&mut stream, request);
    });
    TlsServer {
        port,
        certificate,
        handle,
    }
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
