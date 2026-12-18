//! TLS of the connections that sqlx doesn't make (Redis, MongoDB, ClickHouse): rustls with ring,
//! set up here so the TLS modes, CA file and client certificate of the settings behave as for the
//! SQL databases. None of them negotiates TLS (a TLS port only speaks TLS): "off" and "if
//! available" connect without it, the other modes with it.

use std::sync::Arc;

use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

use crate::config::{ConnectionConfig, SslMode};
use crate::db::{client_certificate_error, client_identity, ssl_ca};
use crate::error::{Error, Result};

/// Makes ring the process's default rustls provider. sqlx builds its certificate verifier with the
/// default provider, and rustls only picks one by itself when a single backend is compiled in: the
/// MongoDB driver brings aws-lc-rs next to ring, so a Postgres or MySQL connection checking the
/// server's certificate against a CA file panicked. Called before each SQL connection; only the
/// first call installs it.
pub fn install_default_provider() {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// A client certificate refused during the handshake reads like for the SQL databases.
pub fn tls_failure(detail: &str) -> Error {
    client_certificate_error(detail).unwrap_or_else(|| Error::msg(detail.to_owned()))
}

/// The rustls client of the settings, `None` without TLS. The host name the certificate must
/// match is given per connection (`server_name`): the one of the settings, even through an SSH
/// tunnel (the server is the same), which the SQL drivers can't do.
pub fn client_config(cfg: &ConnectionConfig) -> Result<Option<Arc<ClientConfig>>> {
    client_config_for(cfg, None)
}

/// As `client_config`, the certificate checked against `name` whatever name the connection uses:
/// for clients that connect by URL (ClickHouse's HTTP client goes to the tunnel's local port).
pub fn client_config_for(
    cfg: &ConnectionConfig,
    name: Option<ServerName<'static>>,
) -> Result<Option<Arc<ClientConfig>>> {
    let verify = match cfg.ssl_mode {
        SslMode::Disable | SslMode::Prefer => return Ok(None),
        SslMode::Require => None,
        SslMode::VerifyCa => Some(false),
        SslMode::VerifyFull => Some(true),
    };
    // ring, as for sqlx and russh (aws-lc-rs needs cmake / nasm to build on Windows). rustls
    // deprecates it for lacking post-quantum key exchange; the SQL connections share that limit.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| Error::msg(e.to_string()))?;
    let verifier: Arc<dyn ServerCertVerifier> = match verify {
        None => Arc::new(AnyCertificate(provider.clone())),
        Some(full) => {
            let webpki = WebPkiServerVerifier::builder_with_provider(Arc::new(roots(cfg)?), provider)
                .build()
                .map_err(|e| Error::msg(e.to_string()))?;
            if full { webpki } else { Arc::new(ChainOnly(webpki)) }
        }
    };
    let verifier: Arc<dyn ServerCertVerifier> = match name {
        Some(name) => Arc::new(FixedName { inner: verifier, name }),
        None => verifier,
    };
    let builder = builder.dangerous().with_custom_certificate_verifier(verifier);
    let config = match client_identity(cfg)? {
        Some(id) => {
            let certs = CertificateDer::pem_slice_iter(&id.cert)
                .collect::<std::result::Result<Vec<_>, _>>()
                .map_err(|e| Error::msg(format!("Can't read the client certificate: {e}")))?;
            let key = PrivateKeyDer::from_pem_slice(&id.key)
                .map_err(|_| Error::msg("The client key's type isn't supported (use RSA, ECDSA or Ed25519)"))?;
            builder.with_client_auth_cert(certs, key).map_err(|e| tls_failure(&format!("{e:?}")))?
        }
        None => builder.with_no_client_auth(),
    };
    Ok(Some(Arc::new(config)))
}

/// The name the server's certificate is checked against.
pub fn server_name(host: &str) -> Result<ServerName<'static>> {
    ServerName::try_from(host.to_owned()).map_err(|_| Error::msg(format!("\"{host}\" isn't a valid host name")))
}

/// The CA file of the settings, or else the public roots (webpki-roots, as sqlx uses).
fn roots(cfg: &ConnectionConfig) -> Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    match ssl_ca(cfg) {
        Some(path) => {
            let pem =
                std::fs::read(path).map_err(|e| Error::msg(format!("Can't read the CA certificate {path}: {e}")))?;
            let certs: Vec<_> = CertificateDer::pem_slice_iter(&pem).filter_map(|c| c.ok()).collect();
            if certs.is_empty() {
                return Err(Error::msg(format!("{path} isn't a PEM certificate (-----BEGIN CERTIFICATE-----)")));
            }
            for c in certs {
                store.add(c).map_err(|e| Error::msg(format!("Invalid CA certificate {path}: {e}")))?;
            }
        }
        None => store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned()),
    }
    Ok(store)
}

/// "Required (certificate not checked)": encrypts, accepts any certificate. The handshake's
/// signatures are still checked, so the server must hold the key of the certificate it sent.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// "Verify certificate": the chain must lead to a trusted CA; the host name isn't checked.
#[derive(Debug)]
struct ChainOnly(Arc<WebPkiServerVerifier>);

impl ServerCertVerifier for ChainOnly {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self.0.verify_server_cert(end_entity, intermediates, server_name, ocsp, now) {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::NotValidForName | CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            other => other,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

/// Checks the certificate against a fixed name instead of the one the connection used.
#[derive(Debug)]
struct FixedName {
    inner: Arc<dyn ServerCertVerifier>,
    name: ServerName<'static>,
}

impl ServerCertVerifier for FixedName {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        self.inner.verify_server_cert(end_entity, intermediates, &self.name, ocsp, now)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}
