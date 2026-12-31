//! The connection to Postgres over TLS (src/postgres.rs), against the tests' own Postgres, which has no TLS: a
//! proxy made here stands in front of it and answers as a Postgres with a certificate does, so what is tested is
//! this server's side of it, whole: the asking, the handshake, the checks on the certificate, and queries after.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use diesel_async::RunQueryDsl;
use rcgen::{BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, KeyPair, KeyUsagePurpose};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use switchboard::db;
use switchboard::postgres::Tls;
use switchboard::testing::TestServer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A Postgres with TLS, as far as a client can tell: it takes the request for TLS, says yes, makes the handshake with
/// a certificate for `localhost`, and passes everything after to the Postgres at `to`.
struct Proxy {
    port: u16,
    /// How many connections got as far as a finished handshake.
    handshakes: Arc<AtomicUsize>,
    /// The authority that signed its certificate, as a PEM file.
    ca: tempfile::NamedTempFile,
}

/// What a client sends first to ask for TLS: a length of 8, and the code 80877103.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];

async fn proxy(to: SocketAddr) -> Proxy {
    let day = time::Duration::days(1);
    let now = time::OffsetDateTime::now_utc();

    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::new()).unwrap();
    ca.distinguished_name.push(DnType::CommonName, "The test's own authority");
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    (ca.not_before, ca.not_after) = (now - day, now + day);
    let ca = ca.self_signed(&ca_key).unwrap();

    let key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.distinguished_name.push(DnType::CommonName, "localhost");
    leaf.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    (leaf.not_before, leaf.not_after) = (now - day, now + day);
    let leaf = leaf.signed_by(&key, &ca, &ca_key).unwrap();

    let mut file = tempfile::NamedTempFile::new().unwrap();
    std::io::Write::write_all(&mut file, ca.pem().as_bytes()).unwrap();

    let config = rustls::ServerConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![leaf.der().clone()], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())))
        .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let handshakes = Arc::new(AtomicUsize::new(0));
    // `localhost` is both addresses on some computers, and the last one tried is the one whose failure is told.
    let second = tokio::net::TcpListener::bind(("::1", port)).await.ok();
    for listener in std::iter::once(listener).chain(second) {
        tokio::spawn(answer(listener, acceptor.clone(), handshakes.clone(), to));
    }
    Proxy { port, handshakes, ca: file }
}

async fn answer(
    listener: tokio::net::TcpListener,
    acceptor: tokio_rustls::TlsAcceptor,
    counted: Arc<AtomicUsize>,
    to: SocketAddr,
) {
    while let Ok((mut client, _)) = listener.accept().await {
        let (acceptor, counted) = (acceptor.clone(), counted.clone());
        tokio::spawn(async move {
            let mut first = [0; 8];
            if client.read_exact(&mut first).await.is_err() || first != SSL_REQUEST {
                return;
            }
            if client.write_all(b"S").await.is_err() {
                return;
            }
            // A client that does not like the certificate ends it here.
            let Ok(mut client) = acceptor.accept(client).await else { return };
            counted.fetch_add(1, Ordering::SeqCst);
            let Ok(mut postgres) = tokio::net::TcpStream::connect(to).await else { return };
            let _ = tokio::io::copy_bidirectional(&mut client, &mut postgres).await;
        });
    }
}

/// The address of a test server's database, taken apart: `postgres://user:password@`, `host:port`, `/database`.
fn parts(url: &str) -> (&str, SocketAddr, &str) {
    let (before, after) = url.split_once('@').unwrap();
    let (at, database) = after.split_once('/').unwrap();
    (before, at.parse().expect("the tests' Postgres is named by an address and a port"), database)
}

#[derive(diesel::QueryableByName)]
struct Count {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    n: i64,
}

async fn migrations(pool: &db::Pool) -> anyhow::Result<i64> {
    let mut c = pool.get().await?;
    Ok(diesel::sql_query("SELECT count(*) AS n FROM _migration").get_result::<Count>(&mut c).await?.n)
}

#[tokio::test]
async fn postgres_is_reached_over_tls_when_its_authority_is_trusted() {
    let server = TestServer::start().await;
    let (user, postgres, database) = parts(server.database_url());
    let proxy = proxy(postgres).await;
    let tls = Tls::trusting(proxy.ca.path()).unwrap();

    // Every mode that asks for TLS, and the one that only prefers it.
    for mode in ["?sslmode=require", "?sslmode=verify-full", "?sslmode=verify-ca", "?sslmode=prefer", ""] {
        let before = proxy.handshakes.load(Ordering::SeqCst);
        let url = format!("{user}@localhost:{}/{database}{mode}", proxy.port);
        db::migrate(&url, &tls).await.unwrap_or_else(|e| panic!("{mode}: {e:#}"));
        let pool = db::pool(&url, &tls, 2).unwrap();
        assert!(migrations(&pool).await.unwrap_or_else(|e| panic!("{mode}: {e:#}")) > 0, "{mode}");
        assert!(proxy.handshakes.load(Ordering::SeqCst) >= before + 2, "{mode}: each connection made a handshake");
    }
}

#[tokio::test]
async fn a_certificate_from_an_authority_nobody_named_is_refused() {
    let server = TestServer::start().await;
    let (user, postgres, database) = parts(server.database_url());
    let proxy = proxy(postgres).await;

    // Asked for or only preferred: a certificate that fails the check ends the connection. It does not go on in
    // the clear.
    for mode in ["?sslmode=require", ""] {
        let url = format!("{user}@localhost:{}/{database}{mode}", proxy.port);
        let refused = db::migrate(&url, &Tls::system()).await.expect_err("a certificate nobody vouches for");
        assert!(format!("{refused:#}").contains("TLS"), "{refused:#}");
        assert!(migrations(&db::pool(&url, &Tls::system(), 2).unwrap()).await.is_err(), "{mode}");
    }
    assert_eq!(proxy.handshakes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_certificate_for_another_name_is_refused() {
    let server = TestServer::start().await;
    let (user, postgres, database) = parts(server.database_url());
    let proxy = proxy(postgres).await;
    let tls = Tls::trusting(proxy.ca.path()).unwrap();

    // The certificate is for `localhost`, and this address names the same machine another way.
    let url = format!("{user}@127.0.0.1:{}/{database}?sslmode=require", proxy.port);
    let refused = db::migrate(&url, &tls).await.expect_err("a certificate for another name");
    assert!(format!("{refused:#}").contains("TLS"), "{refused:#}");
    assert_eq!(proxy.handshakes.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_postgres_without_tls_is_refused_where_tls_is_required_and_used_where_it_is_not() {
    let server = TestServer::start().await;
    let url = server.database_url();

    let refused = db::migrate(&format!("{url}?sslmode=require"), &Tls::system()).await.expect_err("no TLS to be had");
    assert!(format!("{refused:#}").contains("TLS"), "{refused:#}");

    // Left to prefer it, this server goes on without, and says so when asked.
    let pool = db::pool(url, &Tls::system(), 2).unwrap();
    assert!(migrations(&pool).await.unwrap() > 0);
    assert!(!db::over_tls(&pool).await.unwrap());
}

#[test]
fn a_file_with_no_certificate_in_it_is_refused() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let Err(refused) = Tls::trusting(file.path()) else { panic!("an empty file was taken") };
    assert!(format!("{refused:#}").contains("holds no certificate"), "{refused:#}");
    let Err(refused) = Tls::trusting("/nowhere/at/all.pem".as_ref()) else {
        panic!("a file that is not there was taken")
    };
    assert!(format!("{refused:#}").contains("/nowhere/at/all.pem"), "{refused:#}");
}
