//! TLS for the builtin url streams (#521).
//!
//! rustls with the same ring provider and webpki-roots bundle ureq uses. The
//! socket carries short read/write timeouts, so the handshake loop checks the
//! call deadline and the cancel token between retries.

use std::net::TcpStream;
use std::sync::{Arc, OnceLock};

use url::Url;

use crate::kernel::contract::CancelToken;

use super::http::{retryable, Deadline, NetError};

pub(crate) fn handshake(
    url: &Url,
    mut socket: TcpStream,
    deadline: Deadline,
    cancel: &CancelToken,
) -> Result<rustls::StreamOwned<rustls::ClientConnection, TcpStream>, NetError> {
    let host = url
        .host_str()
        .ok_or_else(|| NetError::Protocol("url has no host".into()))?;
    let name = rustls::pki_types::ServerName::try_from(host.to_string())
        .map_err(|error| NetError::Protocol(format!("invalid TLS name: {error}")))?;
    let config = tls_config()?;
    let mut connection = rustls::ClientConnection::new(config, name)
        .map_err(|error| NetError::Protocol(format!("TLS setup failed: {error}")))?;
    loop {
        if cancel.is_cancelled() {
            return Err(NetError::Cancelled);
        }
        if deadline.expired() {
            return Err(NetError::Timeout);
        }
        match connection.complete_io(&mut socket) {
            Ok(_) if !connection.is_handshaking() => {
                return Ok(rustls::StreamOwned::new(connection, socket));
            }
            Ok(_) => continue,
            Err(error) if retryable(&error) => continue,
            Err(error) => return Err(NetError::Io(format!("TLS handshake failed: {error}"))),
        }
    }
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, NetError> {
    #[cfg(test)]
    {
        let extra = test_roots();
        if !extra.is_empty() {
            return build_tls_config(extra);
        }
    }
    static CONFIG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    CONFIG
        .get_or_init(|| build_tls_config(Vec::new()).map_err(|error| error.to_string()))
        .clone()
        .map_err(NetError::Io)
}

fn build_tls_config(
    extra: Vec<rustls::pki_types::CertificateDer<'static>>,
) -> Result<Arc<rustls::ClientConfig>, NetError> {
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for certificate in extra {
        roots
            .add(certificate)
            .map_err(|error| NetError::Io(format!("test root rejected: {error}")))?;
    }
    // The same provider ureq uses. rustls 0.23 deprecated the ring provider
    // because it has no post-quantum key exchange; v1 keeps the dependency and
    // footprint of the existing HTTPS path instead of adding aws-lc-rs.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|error| NetError::Io(format!("TLS versions unavailable: {error}")))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

// Test-only trust override. The connection is opened on the test thread, so a
// thread-local keeps one test's self-signed root out of every other test.
#[cfg(test)]
thread_local! {
    static EXTRA_ROOTS: std::cell::RefCell<Vec<rustls::pki_types::CertificateDer<'static>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn trust_for_test(certificate: rustls::pki_types::CertificateDer<'static>) {
    EXTRA_ROOTS.with(|roots| roots.borrow_mut().push(certificate));
}

#[cfg(test)]
fn test_roots() -> Vec<rustls::pki_types::CertificateDer<'static>> {
    EXTRA_ROOTS.with(|roots| roots.borrow().clone())
}
