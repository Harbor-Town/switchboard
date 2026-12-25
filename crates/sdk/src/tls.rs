//! Every connection a Harbor program makes out: one TLS setting for its HTTP calls and its WebSocket alike, so the two
//! trust the same certificates and make the same key exchange.
//!
//! The key exchange offers X25519MLKEM768 first (rustls on aws-lc-rs, with `prefer-post-quantum`): a hybrid of X25519
//! and ML-KEM, so what is recorded today cannot be read later by whoever breaks X25519 alone.
//!
//! The certificates trusted are the system's: the Keychain on a Mac or an iPhone, the Windows store, the CA bundle
//! on Linux. A company's own root, or a proxy that inspects TLS, then works as it does in a browser. A Linux machine
//! with no CA bundle (a bare container) gets the roots Mozilla publishes, built in, rather than no connections at all.

use std::sync::{Arc, LazyLock};

use rustls::ClientConfig;
use rustls_platform_verifier::ConfigVerifierExt;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream, tungstenite};

static CONFIG: LazyLock<Arc<ClientConfig>> = LazyLock::new(|| {
    Arc::new(ClientConfig::with_platform_verifier().unwrap_or_else(|_| {
        let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
        ClientConfig::builder().with_root_certificates(roots).with_no_client_auth()
    }))
});

/// The TLS setting every connection starts from.
pub fn config() -> Arc<ClientConfig> {
    CONFIG.clone()
}

/// The same setting, for a server whose certificate is from an authority the system does not know, such as a
/// company's own or a cloud database's: the system's certificates are trusted, and these as well.
pub fn config_trusting(
    more: Vec<rustls::pki_types::CertificateDer<'static>>,
) -> Result<Arc<ClientConfig>, rustls::Error> {
    let provider = config().crypto_provider().clone();
    let verifier = rustls_platform_verifier::Verifier::new_with_extra_roots(more, provider.clone())?;
    Ok(Arc::new(
        ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verifier))
            .with_no_client_auth(),
    ))
}

/// An HTTP client with this setting, to set more on before it is built (a timeout, redirects).
pub fn http() -> reqwest::ClientBuilder {
    reqwest::Client::builder().tls_backend_preconfigured((*config()).clone())
}

/// An HTTP client with this setting and nothing more.
pub fn client() -> reqwest::Client {
    http().build().expect("an HTTP client with a TLS setting already made")
}

/// A WebSocket, over TLS with this setting when the address is `wss:`.
pub async fn connect(
    req: impl IntoClientRequest + Unpin,
) -> Result<
    (WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>, tungstenite::handshake::client::Response),
    tungstenite::Error,
> {
    tokio_tungstenite::connect_async_tls_with_config(req, None, false, Some(Connector::Rustls(config()))).await
}

#[cfg(test)]
mod tests {
    use super::*;

    // The setting every connection is made with, not rustls's default: the hybrid is offered first.
    #[test]
    fn connections_offer_the_post_quantum_hybrid_first() {
        let groups: Vec<_> = config().crypto_provider().kx_groups.iter().map(|g| g.name()).collect();
        assert_eq!(groups.first(), Some(&rustls::NamedGroup::X25519MLKEM768), "{groups:?}");
    }

    // And an HTTP client can be made with it, as each program makes one at its start.
    #[test]
    fn an_http_client_is_made_with_it() {
        let _ = client();
    }
}
