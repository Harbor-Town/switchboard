//! How Postgres is reached: over TLS whenever it offers it, with its certificate checked as any server's is.
//!
//! `sslmode` in the address says how far that goes, as it does for every Postgres client:
//!
//!   - `disable`: no TLS;
//!   - not given, or `prefer`: TLS if Postgres offers it, and none if it says it has none, as one on this machine
//!     or in a container beside this server usually does;
//!   - `require`, `verify-ca`, `verify-full`: TLS, or no connection.
//!
//! Whenever TLS is made the certificate is checked, whatever the mode: it must be for the name in the address, in
//! date, and from an authority this server trusts. Those are the system's, and the ones in the file `SB_DATABASE_CA`
//! names. A managed Postgres is usually signed by its cloud's own authority, which no system trusts until told to:
//! for RDS that file is https://truststore.pki.rds.amazonaws.com/global/global-bundle.pem. There is no mode that
//! encrypts without checking, since whoever can read the network can as easily answer in the database's place.
//!
//! The settings are the ones every connection out is made with (harbor_sdk::tls), so the key exchange offers the
//! post-quantum hybrid first here too.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context as Task, Poll};

use anyhow::Context;
use diesel::ConnectionError;
use diesel_async::AsyncPgConnection;
use rustls::ClientConfig;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, InvalidDnsNameError, ServerName};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_postgres::Socket;
use tokio_postgres::tls::{ChannelBinding, MakeTlsConnect, TlsConnect, TlsStream};
use tokio_rustls::TlsConnector;

/// Whose certificates are believed when Postgres shows one.
#[derive(Clone)]
pub struct Tls(Arc<ClientConfig>);

impl Tls {
    /// The authorities the system trusts.
    pub fn system() -> Self {
        Self(harbor_sdk::tls::config())
    }

    /// The system's, and those in this file as well: certificates as PEM, one after another.
    pub fn trusting(file: &Path) -> anyhow::Result<Self> {
        let certificates = CertificateDer::pem_file_iter(file)
            .and_then(Iterator::collect::<Result<Vec<_>, _>>)
            .with_context(|| format!("reading the certificates in {}", file.display()))?;
        anyhow::ensure!(!certificates.is_empty(), "{} holds no certificate", file.display());
        Ok(Self(harbor_sdk::tls::config_trusting(certificates).context("the certificates the system trusts")?))
    }
}

/// The address as tokio-postgres reads it. It knows no mode past `require`; the two beyond it ask for the checks
/// this server makes on every TLS connection, so they are `require` here.
/// Only the setting itself is rewritten: the same letters in a password or in another setting's value are left.
fn address(url: &str) -> String {
    url.split_inclusive(['?', '&', ' '])
        .map(|piece| {
            let setting = piece.trim_end_matches(['?', '&', ' ']);
            match setting {
                "sslmode=verify-full" | "sslmode=verify-ca" => format!("sslmode=require{}", &piece[setting.len()..]),
                _ => piece.to_owned(),
            }
        })
        .collect()
}

/// Everything an error says, down to its cause: tokio-postgres's own line stops at "error performing TLS handshake".
fn whole(e: &dyn std::error::Error) -> String {
    let mut said = e.to_string();
    let mut cause = e.source();
    while let Some(e) = cause {
        said.push_str(": ");
        said.push_str(&e.to_string());
        cause = e.source();
    }
    said
}

/// A connection to the Postgres at this address.
pub async fn connect(url: &str, tls: &Tls) -> diesel::ConnectionResult<AsyncPgConnection> {
    let mut config: tokio_postgres::Config =
        address(url).parse().map_err(|e: tokio_postgres::Error| ConnectionError::BadConnection(whole(&e)))?;
    // A connection that dies without a word, as when a load balancer drops it or the database fails over, is found
    // out in under a minute. The system's own wait is about two hours.
    config
        .keepalives_idle(std::time::Duration::from_secs(30))
        .keepalives_interval(std::time::Duration::from_secs(10))
        .keepalives_retries(3);
    let (client, connection) =
        config.connect(tls.clone()).await.map_err(|e| ConnectionError::BadConnection(whole(&e)))?;
    AsyncPgConnection::try_from_client_and_connection(client, connection).await
}

impl MakeTlsConnect<Socket> for Tls {
    type Stream = Stream;
    type TlsConnect = Connect;
    type Error = InvalidDnsNameError;

    /// A socket on this machine has no name, and tokio-postgres asks with an empty one before it makes any
    /// connection, whatever the mode. That is no error: such a connection is never offered TLS.
    fn make_tls_connect(&mut self, host: &str) -> Result<Connect, InvalidDnsNameError> {
        let name = if host.is_empty() { None } else { Some(ServerName::try_from(host.to_owned())?) };
        Ok(Connect(TlsConnector::from(self.0.clone()), name))
    }
}

pub struct Connect(TlsConnector, Option<ServerName<'static>>);

impl TlsConnect<Socket> for Connect {
    type Stream = Stream;
    type Error = std::io::Error;
    type Future = Pin<Box<dyn Future<Output = std::io::Result<Stream>> + Send>>;

    fn connect(self, socket: Socket) -> Self::Future {
        Box::pin(async move {
            let name =
                self.1.ok_or_else(|| std::io::Error::other("TLS needs the database's name, and a socket has none"))?;
            Ok(Stream(self.0.connect(name, socket).await?))
        })
    }
}

pub struct Stream(tokio_rustls::client::TlsStream<Socket>);

impl TlsStream for Stream {
    /// The password exchange is not tied to this TLS connection (SCRAM's channel binding). That would be a second
    /// defence against someone in the middle; the first, the certificate check, is always made.
    fn channel_binding(&self) -> ChannelBinding {
        ChannelBinding::none()
    }
}

impl AsyncRead for Stream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Task<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Task<'_>, buf: &[u8]) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.0).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Task<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;
    use rstest::rstest;

    use tokio_postgres::tls::MakeTlsConnect;

    use super::{Tls, address};

    #[rstest]
    #[case("postgres://u:p@db.example.com/sb?sslmode=verify-full", "postgres://u:p@db.example.com/sb?sslmode=require")]
    #[case("postgres://u:p@db.example.com/sb?sslmode=verify-ca", "postgres://u:p@db.example.com/sb?sslmode=require")]
    #[case("host=db.example.com sslmode=verify-full", "host=db.example.com sslmode=require")]
    #[case("postgres://u:p@db.example.com/sb?sslmode=disable", "postgres://u:p@db.example.com/sb?sslmode=disable")]
    #[case("postgres://u:p@db.example.com/sb", "postgres://u:p@db.example.com/sb")]
    #[case(
        "postgres://u:p@h/sb?sslmode=verify-ca&application_name=a",
        "postgres://u:p@h/sb?sslmode=require&application_name=a"
    )]
    #[case(
        "postgres://u:p@h/sb?application_name=sslmode=verify-full",
        "postgres://u:p@h/sb?application_name=sslmode=verify-full"
    )]
    #[case(
        "host=h password=sslmode=verify-full sslmode=verify-ca",
        "host=h password=sslmode=verify-full sslmode=require"
    )]
    fn the_modes_that_ask_for_a_checked_certificate_are_read_as_require(#[case] given: &str, #[case] read: &str) {
        assert_eq!(address(given), read);
    }

    /// tokio-postgres asks for a connector with no name at all when the address is a socket's folder.
    #[test]
    fn a_socket_on_this_machine_is_no_error_for_having_no_name() {
        let mut tls = Tls::system();
        assert!(MakeTlsConnect::<tokio_postgres::Socket>::make_tls_connect(&mut tls, "").is_ok());
        assert!(MakeTlsConnect::<tokio_postgres::Socket>::make_tls_connect(&mut tls, "db.example.com").is_ok());
    }
}
