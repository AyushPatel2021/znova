//! TLS to Postgres (docs/decisions.md "Database TLS"): rustls with the aws-lc-rs provider, the only
//! TLS stack, behind this crate like the driver itself.
//!
//! Two settings of the connection string decide it, in either form (`key=value` or a
//! `postgresql://` URL's query):
//!
//! - `sslmode`: `verify-full` (TLS, the certificate chain verified and valid for the host name) or
//!   `disable`. Left out, a database on a loopback address (`localhost`, `127.0.0.0/8`, `::1`) or a
//!   Unix socket gets `disable` and every other host `verify-full`. `disable` for any other host is
//!   refused (`ZN-S370`), so a deployment cannot send passwords and rows in clear text by accident.
//!   `allow`, `prefer`, `require` and `verify-ca` are refused (`ZN-S371`): the first two fall back to
//!   clear text, the last two accept a certificate for another host.
//!   With TLS on, every server must be named by a TCP host name (`ZN-S375`): Postgres has no TLS on
//!   a Unix socket, and a `hostaddr` alone gives no name to verify the certificate for.
//! - `sslrootcert`: the CA certificates (PEM) the server's certificate must chain to, or `system`
//!   (the default) for the system's root certificates.
//!
//! ponytail: no channel binding yet (`SCRAM-SHA-256-PLUS`); verify-full already rules out a
//! man in the middle that has no certificate from a trusted CA for the host.

use std::future::Future;
use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use rustls::client::WebPkiServerVerifier;
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, InvalidDnsNameError, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::config::{Host, SslMode};
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_postgres::{Config, Socket};

use crate::error::TlsError;

/// The two settings this module reads, taken out of the connection string.
const KEYS: [&str; 2] = ["sslmode", "sslrootcert"];

/// `sslmode` and `sslrootcert` as the connection string gave them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Asked {
    pub(crate) mode: Option<String>,
    pub(crate) root: Option<String>,
}

impl Asked {
    fn set(&mut self, key: &str, value: String) -> Result<(), TlsError> {
        let slot = if key == "sslmode" {
            &mut self.mode
        } else {
            &mut self.root
        };
        if slot.is_some() {
            return Err(TlsError::Malformed("a TLS setting is given twice"));
        }
        *slot = Some(value);
        Ok(())
    }
}

/// `url` without `sslmode` and `sslrootcert`, and those two settings.
///
/// # Errors
/// `ZN-S373` when a setting is given twice, a quote is not closed or a URL escape is broken. The
/// message never quotes the connection string (it may hold a password).
pub(crate) fn split(url: &str) -> Result<(String, Asked), TlsError> {
    if url.starts_with("postgresql://") || url.starts_with("postgres://") {
        split_url(url)
    } else {
        split_pairs(url)
    }
}

fn split_url(url: &str) -> Result<(String, Asked), TlsError> {
    let mut asked = Asked::default();
    let Some((base, query)) = url.split_once('?') else {
        return Ok((url.to_owned(), asked));
    };
    let mut kept = Vec::new();
    for part in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        let key = decode(key)?;
        if KEYS.contains(&key.as_str()) {
            asked.set(&key, decode(value)?)?;
        } else {
            kept.push(part);
        }
    }
    let rest = if kept.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{}", kept.join("&"))
    };
    Ok((rest, asked))
}

/// A URL component with its `%XX` escapes decoded.
fn decode(text: &str) -> Result<String, TlsError> {
    let broken = || TlsError::Malformed("a URL escape is broken");
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3).ok_or_else(broken)?;
            out.push(u8::from_str_radix(hex, 16).map_err(|_| broken())?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| broken())
}

/// `key = value` pairs as libpq reads them: a value is a run of non-blank characters or a single
/// quoted string, and a backslash escapes the next character in either.
fn split_pairs(url: &str) -> Result<(String, Asked), TlsError> {
    let mut asked = Asked::default();
    let mut kept: Vec<&str> = Vec::new();
    let mut chars = url.char_indices().peekable();
    let blank = |c: char| c.is_ascii_whitespace();
    loop {
        while chars.next_if(|&(_, c)| blank(c)).is_some() {}
        let Some(&(start, _)) = chars.peek() else {
            break;
        };
        let mut key = String::new();
        while let Some((_, c)) = chars.next_if(|&(_, c)| c != '=' && !blank(c)) {
            key.push(c);
        }
        while chars.next_if(|&(_, c)| blank(c)).is_some() {}
        if chars.next_if(|&(_, c)| c == '=').is_none() {
            return Err(TlsError::Malformed("a setting has no value"));
        }
        while chars.next_if(|&(_, c)| blank(c)).is_some() {}
        let mut value = String::new();
        let quoted = chars.next_if(|&(_, c)| c == '\'').is_some();
        let mut closed = !quoted;
        while let Some((_, c)) = chars.next_if(|&(_, c)| quoted || !blank(c)) {
            match c {
                '\\' => {
                    let (_, next) = chars
                        .next()
                        .ok_or(TlsError::Malformed("a backslash ends the text"))?;
                    value.push(next);
                }
                '\'' if quoted => {
                    closed = true;
                    break;
                }
                c => value.push(c),
            }
        }
        if !closed {
            return Err(TlsError::Malformed("a quote is not closed"));
        }
        let end = chars.peek().map_or(url.len(), |&(i, _)| i);
        if KEYS.contains(&key.as_str()) {
            asked.set(&key, value)?;
        } else {
            kept.push(url[start..end].trim_end());
        }
    }
    Ok((kept.join(" "), asked))
}

/// How a parsed connection string's connections are secured.
#[derive(Clone)]
pub(crate) enum Tls {
    /// Clear text, only to a loopback address or a Unix socket.
    Off,
    /// TLS, the certificate verified for the host name.
    On(Connector),
}

impl std::fmt::Debug for Tls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Off => "Off",
            Self::On(_) => "On",
        })
    }
}

/// Settles `asked` for `config`, setting its `ssl_mode`: TLS is required whenever it is on, so a
/// server that answers without it is refused, never used in clear text.
///
/// # Errors
/// `ZN-S370`, `ZN-S371`, `ZN-S372`, `ZN-S374` or `ZN-S375` (see [`TlsError`]).
pub(crate) fn settle(asked: &Asked, config: &mut Config) -> Result<Tls, TlsError> {
    let local = loopback(config);
    let verify = match asked.mode.as_deref() {
        None => !local,
        Some("verify-full") => true,
        Some("disable") if local => false,
        Some("disable") => return Err(TlsError::Plaintext),
        Some(other) => {
            let shown: String = other.chars().take(20).collect();
            return Err(TlsError::Unsupported(shown));
        }
    };
    if verify {
        if !named(config) {
            return Err(TlsError::NoHostName);
        }
        config.ssl_mode(SslMode::Require);
        Ok(Tls::On(Connector(client_config(asked.root.as_deref())?)))
    } else {
        config.ssl_mode(SslMode::Disable);
        Ok(Tls::Off)
    }
}

/// Whether every server `config` may connect to is on this machine: each `hostaddr` (which is
/// where the connection goes when given) or else each host is a loopback address, `localhost` or a
/// Unix socket. No host at all is the local socket.
pub(crate) fn loopback(config: &Config) -> bool {
    let addrs = config.get_hostaddrs();
    if !addrs.is_empty() {
        return addrs.iter().all(IpAddr::is_loopback);
    }
    config.get_hosts().iter().all(|h| match h {
        Host::Tcp(name) => {
            name.eq_ignore_ascii_case("localhost")
                || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
        }
        #[cfg(unix)]
        Host::Unix(_) => true,
    })
}

/// Whether `config` names every server by a TCP host name, which the certificate is verified for:
/// at least one host and no Unix socket (a `hostaddr` alone gives no name).
fn named(config: &Config) -> bool {
    let hosts = config.get_hosts();
    !hosts.is_empty() && hosts.iter().all(|h| matches!(h, Host::Tcp(_)))
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}

/// The client configuration: the CA certificates in the file `root`, or the system's roots when
/// `root` is `None` or `system`.
fn client_config(root: Option<&str>) -> Result<Arc<ClientConfig>, TlsError> {
    let setup = |e: rustls::Error| TlsError::Setup(e.to_string());
    let provider = provider();
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(setup)?
        .dangerous();
    let builder = match root {
        None | Some("system") => {
            let verifier = rustls_platform_verifier::Verifier::new(provider).map_err(setup)?;
            builder.with_custom_certificate_verifier(Arc::new(verifier))
        }
        Some(path) => {
            let pem =
                std::fs::read(path).map_err(|e| TlsError::RootCert(format!("{path}: {e}")))?;
            let verifier = WebPkiServerVerifier::builder_with_provider(
                Arc::new(roots(&pem).map_err(|e| TlsError::RootCert(format!("{path}: {e}")))?),
                provider,
            )
            .build()
            .map_err(|e| TlsError::Setup(e.to_string()))?;
            builder.with_custom_certificate_verifier(verifier)
        }
    };
    Ok(Arc::new(builder.with_no_client_auth()))
}

/// The certificates of the `CERTIFICATE` blocks in `pem`: at least one.
fn roots(pem: &[u8]) -> Result<RootCertStore, String> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(pem) {
        let cert = cert.map_err(|e| e.to_string())?;
        roots.add(cert).map_err(|e| e.to_string())?;
    }
    if roots.is_empty() {
        return Err("no CA certificate in the file".to_owned());
    }
    Ok(roots)
}

/// Makes the TLS connection for each host the driver connects to.
#[derive(Clone)]
pub(crate) struct Connector(Arc<ClientConfig>);

impl MakeTlsConnect<Socket> for Connector {
    type Stream = Stream;
    type TlsConnect = Connect;
    type Error = InvalidDnsNameError;

    /// `domain` is the host name (or address literal) the certificate must be valid for.
    fn make_tls_connect(&mut self, domain: &str) -> Result<Connect, InvalidDnsNameError> {
        Ok(Connect {
            config: self.0.clone(),
            name: ServerName::try_from(domain.to_owned())?,
        })
    }
}

/// One TLS handshake, for one host.
pub(crate) struct Connect {
    config: Arc<ClientConfig>,
    name: ServerName<'static>,
}

impl TlsConnect<Socket> for Connect {
    type Stream = Stream;
    type Error = io::Error;
    type Future = Pin<Box<dyn Future<Output = io::Result<Stream>> + Send>>;

    fn connect(self, socket: Socket) -> Self::Future {
        Box::pin(async move {
            tokio_rustls::TlsConnector::from(self.config)
                .connect(self.name, socket)
                .await
                .map(Stream)
        })
    }
}

/// An established TLS connection to the server.
pub(crate) struct Stream(tokio_rustls::client::TlsStream<Socket>);

impl TlsStream for Stream {
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests;
