//! TLS client configuration: rustls with the aws-lc-rs provider, TLS 1.2 and 1.3, HTTP/1.1 by ALPN.
//! Public requests verify against the system's root certificates (rustls-platform-verifier); an
//! operator endpoint may instead trust only the CA certificates the deployment gives it.

use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::error::EgressError;
use crate::target::{Host, Origin};

fn provider() -> Arc<CryptoProvider> {
    Arc::new(aws_lc_rs::default_provider())
}

fn finish(
    builder: rustls::ConfigBuilder<ClientConfig, rustls::client::WantsClientCert>,
) -> Arc<ClientConfig> {
    let mut config = builder.with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Arc::new(config)
}

/// The configuration for public requests: the system's root certificates, verified with `WebPKI`.
pub(crate) fn system() -> Result<Arc<ClientConfig>, EgressError> {
    let setup = |e: rustls::Error| EgressError::TlsSetup(e.to_string());
    let provider = provider();
    let verifier = rustls_platform_verifier::Verifier::new(provider.clone()).map_err(setup)?;
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(setup)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(verifier));
    Ok(finish(builder))
}

/// A configuration that trusts only the CA certificates in `pem` (one or more `CERTIFICATE` blocks).
pub(crate) fn only(pem: &[u8]) -> Result<Arc<ClientConfig>, EgressError> {
    let mut roots = RootCertStore::empty();
    for cert in CertificateDer::pem_slice_iter(pem) {
        let cert = cert.map_err(|e| EgressError::TlsSetup(format!("CA certificate: {e}")))?;
        roots
            .add(cert)
            .map_err(|e| EgressError::TlsSetup(format!("CA certificate: {e}")))?;
    }
    if roots.is_empty() {
        return Err(EgressError::TlsSetup(
            "no CA certificate in the PEM text".to_owned(),
        ));
    }
    let provider = provider();
    let verifier = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider.clone())
        .build()
        .map_err(|e| EgressError::TlsSetup(e.to_string()))?;
    let builder = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| EgressError::TlsSetup(e.to_string()))?
        .dangerous()
        .with_custom_certificate_verifier(verifier);
    Ok(finish(builder))
}

/// The name the certificate must be valid for, also sent as SNI (an address literal sends no SNI and
/// must appear in the certificate's IP addresses).
pub(crate) fn server_name(host: &Host) -> Result<ServerName<'static>, EgressError> {
    match host {
        Host::Ip(ip) => Ok(ServerName::IpAddress((*ip).into())),
        Host::Name(name) => ServerName::try_from(name.clone())
            .map_err(|_| EgressError::ServerName { host: name.clone() }),
    }
}

/// Runs the TLS handshake over a connected socket, verifying the certificate for the origin's host.
pub(crate) async fn handshake(
    config: Arc<ClientConfig>,
    origin: &Origin,
    tcp: TcpStream,
) -> Result<TlsStream<TcpStream>, EgressError> {
    let name = server_name(&origin.host)?;
    TlsConnector::from(config)
        .connect(name, tcp)
        .await
        .map_err(|e| EgressError::Tls {
            origin: origin.to_string(),
            detail: e.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_roots_load() {
        let config = system().unwrap();
        assert_eq!(config.alpn_protocols, [b"http/1.1".to_vec()]);
    }

    #[test]
    fn only_refuses_empty_and_broken_pem() {
        for pem in [
            &b""[..],
            b"not pem",
            b"-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n",
        ] {
            let e = only(pem).err().unwrap();
            assert_eq!(e.code(), "ZN-G820", "{e}");
        }
        // Valid base64 that is not a certificate.
        let e = only(b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n")
            .err()
            .unwrap();
        assert_eq!(e.code(), "ZN-G820", "{e}");
    }

    #[test]
    fn server_names_for_names_and_addresses() {
        assert!(matches!(
            server_name(&Host::Name("api.example.com".to_owned())),
            Ok(ServerName::DnsName(_))
        ));
        assert!(matches!(
            server_name(&Host::Ip([127, 0, 0, 1].into())),
            Ok(ServerName::IpAddress(_))
        ));
        let e = server_name(&Host::Name("-bad.example".to_owned()));
        assert!(matches!(e, Err(EgressError::ServerName { .. })), "{e:?}");
    }
}
