//! TLS to Postgres (docs/decisions.md 7.3) against the dev database, which runs without TLS: a local
//! proxy answers the client's TLS request, terminates TLS with a certificate for `localhost` from a
//! CA made at test time, and forwards the plain protocol to the database. A query through it proves
//! the connection was TLS from end to end (the proxy speaks nothing else); every way the
//! certificate can fail to verify is refused, and so is a server that answers without TLS. The
//! proxy reaches the database through `zn-egress` (CLAUDE.md rule 12), as an operator endpoint.
//! A server that accepts the socket and then never answers, with TLS or without, times out. Point
//! lookups, prepared once per reader, run over TLS like any other read.
#![allow(clippy::unwrap_used)]
mod common;

use std::error::Error;
use std::str::FromStr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{col, items, setup, text};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_postgres::config::Host;
use tokio_rustls::TlsAcceptor;
use zn_egress::{Destination, Egress, Operator};
use zn_sql::query::{CmpOp, Cond, Value};
use zn_sql::{Db, DbConfig, DbError};
use zn_testkit::TestDb;

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The protocol's `SSLRequest`: length 8, code 80877103.
const SSL_REQUEST: [u8; 8] = [0, 0, 0, 8, 4, 210, 22, 47];

type Ca = (
    rcgen::Issuer<'static, rcgen::KeyPair>,
    CertificateDer<'static>,
);

fn ca(name: &str) -> Result<Ca> {
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new())?;
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    let key = rcgen::KeyPair::generate()?;
    let cert = params.self_signed(&key)?;
    Ok((rcgen::Issuer::new(params, key), cert.der().clone()))
}

/// `der` as one PEM `CERTIFICATE` block (rcgen is built without its PEM feature).
fn pem(der: &[u8]) -> Vec<u8> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = Vec::new();
    for chunk in der.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                b64.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]);
            } else {
                b64.push(b'=');
            }
        }
    }
    let mut out = b"-----BEGIN CERTIFICATE-----\n".to_vec();
    for line in b64.chunks(64) {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    out.extend_from_slice(b"-----END CERTIFICATE-----\n");
    out
}

/// A file of this test run in the temporary directory, removed when dropped. It is created new:
/// a file already there (another run's, or planted) fails the test instead of being trusted.
struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(name: &str, body: &[u8]) -> Result<Self> {
        let path =
            std::env::temp_dir().join(format!("zn-sql-tls-it-{}-{name}", std::process::id()));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let file_guard = Self(path);
        std::io::Write::write_all(&mut file, body)?;
        Ok(file_guard)
    }

    fn path(&self) -> String {
        self.0.display().to_string()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// The TLS-terminating proxy in front of the dev database, and the CA files to trust.
struct Proxy {
    port: u16,
    /// The CA that signed the proxy's certificate.
    ca: TempFile,
    /// A CA that signed nothing here.
    other_ca: TempFile,
    task: JoinHandle<()>,
    /// Where the proxy forwards to, and the role and database of the test.
    upstream: tokio_postgres::Config,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Proxy {
    /// A connection string to the database through the proxy at `host`, verified with `root`.
    fn url(&self, host: &str, root: &str) -> String {
        format!(
            "host={host} port={} user={} dbname={} sslmode=verify-full sslrootcert='{root}'",
            self.port,
            self.upstream.get_user().unwrap_or_default(),
            self.upstream.get_dbname().unwrap_or_default(),
        )
    }
}

/// Starts the proxy for the database of `t`, with a certificate valid for `localhost` only.
async fn proxy(t: &TestDb, tag: &str) -> Result<Proxy> {
    let upstream = tokio_postgres::Config::from_str(t.app_url())?;
    let host = match upstream.get_hosts().first() {
        Some(Host::Tcp(h)) => h.clone(),
        _ => return Err("the test database is reached over TCP".into()),
    };
    let port = upstream.get_ports().first().copied().unwrap_or(5432);
    let (issuer, ca_der) = ca("zn-sql test CA")?;
    let (_, other_der) = ca("zn-sql other CA")?;
    let leaf_key = rcgen::KeyPair::generate()?;
    let leaf = rcgen::CertificateParams::new(vec!["localhost".to_owned()])?
        .signed_by(&leaf_key, &issuer)?;
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()?
    .with_no_client_auth()
    .with_single_cert(vec![leaf.der().clone()], key)?;
    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let local = listener.local_addr()?.port();
    let egress = Arc::new(Egress::new()?);
    let database = Arc::new(Destination::Operator(Operator::new(&format!(
        "https://{host}:{port}"
    ))?));
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let to = Upstream {
                egress: egress.clone(),
                database: database.clone(),
                host: host.clone(),
                port,
            };
            tokio::spawn(async move {
                let _ = forward(acceptor, stream, to).await;
            });
        }
    });
    Ok(Proxy {
        port: local,
        ca: TempFile::new(&format!("{tag}-ca.pem"), &pem(&ca_der))?,
        other_ca: TempFile::new(&format!("{tag}-other.pem"), &pem(&other_der))?,
        task,
        upstream,
    })
}

/// Where the proxy forwards to, through zn-egress.
struct Upstream {
    egress: Arc<Egress>,
    database: Arc<Destination>,
    host: String,
    port: u16,
}

/// One client: accept its TLS request, terminate TLS, forward the rest to the database in clear.
async fn forward(acceptor: TlsAcceptor, mut stream: TcpStream, to: Upstream) -> Result {
    let mut request = [0u8; 8];
    stream.read_exact(&mut request).await?;
    if request != SSL_REQUEST {
        return Err("the client did not ask for TLS".into());
    }
    stream.write_all(b"S").await?;
    let mut tls = acceptor.accept(stream).await?;
    let mut database = to
        .egress
        .connect_checked(&to.database, &to.host, to.port, Duration::from_secs(5))
        .await?
        .into_stream();
    tokio::io::copy_bidirectional(&mut tls, &mut database).await?;
    Ok(())
}

async fn connect(url: String) -> std::result::Result<Db, DbError> {
    let mut config = DbConfig::new(url);
    config.readers = 1;
    config.writers = 1;
    Db::connect(&config).await
}

/// The connect error's text, which must be a `ZN-S320` connection failure.
fn refused(result: std::result::Result<Db, DbError>) -> String {
    match result {
        Err(e @ DbError::Connect(_)) => e.to_string(),
        Err(e) => panic!("expected a connection failure, got {e}"),
        Ok(_) => panic!("connected"),
    }
}

#[tokio::test]
async fn verify_full_through_tls_reaches_the_database() -> Result {
    let t = TestDb::new("tls", "").await?;
    let p = proxy(&t, "ok").await?;
    let db = connect(p.url("localhost", &p.ca.path())).await?;
    db.ping().await?;
    let role = db.role().await?;
    assert_eq!(
        Some(role.name.as_str()),
        p.upstream.get_user(),
        "the test's own role"
    );
    Ok(())
}

#[tokio::test]
async fn a_certificate_that_does_not_verify_is_refused() -> Result {
    let t = TestDb::new("tls", "").await?;
    let p = proxy(&t, "bad").await?;
    let other = refused(connect(p.url("localhost", &p.other_ca.path())).await);
    assert!(other.contains("certificate"), "another CA: {other}");
    let system = refused(connect(p.url("localhost", "system")).await);
    assert!(system.contains("certificate"), "system roots: {system}");
    // The certificate holds `localhost`, not the address.
    let name = refused(connect(p.url("127.0.0.1", &p.ca.path())).await);
    assert!(name.contains("certificate"), "another name: {name}");
    Ok(())
}

#[tokio::test]
async fn a_server_that_answers_without_tls_is_refused() -> Result {
    let t = TestDb::new("tls", "").await?;
    let url = format!("{} sslmode=verify-full", t.app_url());
    let plain = refused(connect(url).await);
    assert!(plain.contains("does not support TLS"), "{plain}");
    Ok(())
}

/// A server on a loopback port that accepts every socket, reads the client's first message (the
/// TLS request, or the start of the startup message) and never answers, keeping the socket open.
async fn silent() -> Result<(u16, JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    let task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut first = [0u8; 8];
            let _ = stream.read_exact(&mut first).await;
            held.push(stream);
        }
    });
    Ok((port, task))
}

/// Connects to a [`silent`] server with `connect_timeout=1` and the TLS settings `tls`: the refusal
/// must say it timed out, and come within about the one second.
async fn times_out(tls: &str) -> Result {
    let (port, task) = silent().await?;
    let url = format!("host=127.0.0.1 port={port} user=u dbname=d connect_timeout=1 {tls}");
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(10), connect(url)).await;
    let elapsed = started.elapsed();
    task.abort();
    let e = refused(result.map_err(|_| "Db::connect hung past 10 s")?);
    assert!(e.starts_with("ZN-S320: ") && e.contains("timed out"), "{e}");
    assert!(
        elapsed >= Duration::from_millis(900) && elapsed < Duration::from_millis(2500),
        "{elapsed:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_server_that_stalls_the_tls_handshake_times_out() -> Result {
    let (_, ca_der) = ca("zn-sql stalled CA")?;
    let root = TempFile::new("stalled-ca.pem", &pem(&ca_der))?;
    times_out(&format!(
        "sslmode=verify-full sslrootcert='{}'",
        root.path()
    ))
    .await
}

#[tokio::test]
async fn a_server_that_stalls_the_sign_in_times_out() -> Result {
    times_out("sslmode=disable").await
}

/// A point lookup (rows by id) is prepared on the reader over TLS and served from the prepared
/// statement the next time, for another id too, under the tenant's row-level security.
#[tokio::test]
async fn point_lookups_are_prepared_over_tls() -> Result {
    let t = TestDb::new("tls", &setup()).await?;
    let p = proxy(&t, "point").await?;
    let db = connect(p.url("localhost", &p.ca.path())).await?;
    let by_id = |tenant: i64, id: i64| {
        items(
            tenant,
            &["name"],
            Cond::Cmp {
                col: col("l", "id"),
                op: CmpOp::Eq,
                value: Value::Int(id),
            },
        )
    };
    assert_eq!(db.select(&by_id(1, 1)).await?, vec![vec![text("ada")]]);
    assert_eq!(db.prepared(), 1);
    assert_eq!(db.select(&by_id(1, 2)).await?, vec![vec![text("bob")]]);
    assert_eq!(db.select(&by_id(2, 4)).await?, vec![vec![text("cyd")]]);
    assert_eq!(
        db.select(&by_id(2, 1)).await?,
        Vec::<Vec<_>>::new(),
        "another tenant's row"
    );
    assert_eq!(db.prepared(), 1, "one shape, prepared once");
    Ok(())
}
