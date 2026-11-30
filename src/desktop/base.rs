//! Where the desktop shell finds the local daemon.
//!
//! The daemon writes the *effective* loopback address to `<run>/http.port`
//! whenever it binds (including port 0). A configured `bind` is the fallback for
//! the window before the file exists. Connecting to loopback is intentional:
//! even a LAN bind keeps a loopback listener on the same port.

use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use crate::platform::config::Config;

const DEFAULT_BIND: &str = "127.0.0.1:8787";
const CONNECT_TIMEOUT: Duration = Duration::from_millis(400);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Base {
    pub(crate) addr: SocketAddr,
}

impl Base {
    /// Resolve and prove a reachable daemon. The returned error names every
    /// candidate so a stale `http.port` is actionable instead of a blank window.
    pub(crate) fn discover(config: &Config) -> Result<Base, String> {
        let port_file = config.paths.run_dir.join("http.port");
        let file_text = fs::read_to_string(&port_file).ok();
        let configured = config
            .settings
            .bind
            .map(|bind| SocketAddr::from(([127, 0, 0, 1], bind.port())));
        let candidates = candidates(file_text.as_deref(), configured);
        if candidates.is_empty() {
            return Err(format!(
                "svcd HTTP port is not known: {} is missing and the configured bind has port 0",
                port_file.display()
            ));
        }
        let mut tried = Vec::new();
        for addr in candidates {
            match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
                Ok(stream) => {
                    drop(stream);
                    return Ok(Base { addr });
                }
                Err(error) => tried.push(format!("{addr}: {error}")),
            }
        }
        Err(format!("svcd is not reachable; tried {}", tried.join(", ")))
    }

    pub(crate) fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    /// The console page. The desktop window is not a second, smaller UI: it
    /// loads the same `/` the browser does.
    pub(crate) fn page_url(&self) -> String {
        self.url("/")
    }
}

/// Candidate loopback addresses in priority order, deduplicated. Tests pass
/// strings instead of touching the filesystem.
fn candidates(file_text: Option<&str>, configured: Option<SocketAddr>) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    if let Some(text) = file_text {
        if let Ok(addr) = text.trim().parse::<SocketAddr>() {
            if addr.ip().is_loopback() && addr.port() != 0 {
                out.push(addr);
            }
        }
    }
    let configured = configured
        .or_else(|| DEFAULT_BIND.parse::<SocketAddr>().ok())
        .filter(|addr| addr.port() != 0);
    if let Some(addr) = configured {
        if !out.contains(&addr) {
            out.push(addr);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_port_file_wins_and_is_deduplicated() {
        let configured = "127.0.0.1:8787".parse().expect("addr");
        assert_eq!(
            candidates(Some("127.0.0.1:9000\n"), Some(configured)),
            vec!["127.0.0.1:9000".parse().expect("addr"), configured]
        );
        assert_eq!(
            candidates(Some("127.0.0.1:8787"), Some(configured)),
            vec![configured]
        );
    }

    #[test]
    fn a_stale_or_foreign_port_file_falls_back_to_the_configured_bind() {
        let configured = "127.0.0.1:8787".parse().expect("addr");
        for text in [None, Some("garbage"), Some("0.0.0.0:9000"), Some(""), None] {
            assert_eq!(
                candidates(text, Some(configured)),
                vec![configured],
                "{text:?}"
            );
        }
    }

    #[test]
    fn a_zero_configured_port_has_no_candidate() {
        let zero = "127.0.0.1:0".parse().expect("addr");
        assert!(candidates(None, Some(zero)).is_empty());
    }

    #[test]
    fn urls_are_loopback_and_keep_the_path() {
        let base = Base {
            addr: "127.0.0.1:8787".parse().expect("addr"),
        };
        assert_eq!(
            base.url("/api/v1/services"),
            "http://127.0.0.1:8787/api/v1/services"
        );
        assert_eq!(base.page_url(), "http://127.0.0.1:8787/");
    }
}
