//! SIGTERM and Ctrl-C end the server binary with status 0 from its first line to its last (#1004):
//! while it waits for `zn migrate`, in a step of the start after that wait, in a start that never
//! waited, and while it serves, where the request in flight still gets its answer.
//!
//! Each server is a process of its own, since a signal to the test process would reach every test.
//! No test asserts a duration: [`Server::ended`] gives up after bounded attempts.

mod common;

use common::serve::{
    Scratch, answer, config, connect, database, free_port, scratch, until, vars, zn_migrate,
};
use common::{ACME, Result, app_role, control_url};

use std::process::{Command, Stdio};
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use zn_sql::admin::Admin;
use zn_sql::control::{Control, MIGRATION_LOCK};
use zn_testkit::TestDb;

/// Attempts of a poll, [`PAUSE`] apart: a minute for what takes milliseconds.
const ATTEMPTS: usize = 1200;
const PAUSE: Duration = Duration::from_millis(50);

/// The server binary in a process of its own, killed when the test ends before it did. What it logs
/// goes to a file, so it never waits for a reader.
struct Server {
    process: std::process::Child,
    log: std::path::PathBuf,
    _dir: Scratch,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Server {
    /// Started on `port` over `db`, with `extra` as [`config`] takes it.
    fn start(db: &TestDb, path: &Scratch, port: u16, extra: &[(&str, &str)]) -> Result<Self> {
        let dir = scratch()?;
        let log = dir.0.join("stderr");
        let process = Command::new(env!("CARGO_BIN_EXE_zn-server"))
            .env_clear()
            .envs(vars(db, path, port, extra)?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(std::fs::File::create(&log)?)
            .spawn()?;
        Ok(Self {
            process,
            log,
            _dir: dir,
        })
    }

    fn logged(&self) -> Result<String> {
        Ok(std::fs::read_to_string(&self.log)?)
    }

    /// Waits until it logged `text`.
    async fn logs(&self, text: &str) -> Result {
        for _ in 0..ATTEMPTS {
            if self.logged()?.contains(text) {
                return Ok(());
            }
            tokio::time::sleep(PAUSE).await;
        }
        Err(format!("never logged {text:?}: {}", self.logged()?).into())
    }

    fn signal(&self, name: &str) -> Result {
        let sent = Command::new("sh")
            .args(["-c", "kill -s \"$1\" \"$2\"", "sh", name])
            .arg(self.process.id().to_string())
            .status()?;
        if sent.success() {
            Ok(())
        } else {
            Err(format!("kill -s {name}: {sent}: {}", self.logged()?).into())
        }
    }

    /// Waits until the process ended: its status, `None` when a signal killed it.
    async fn ended(&mut self) -> Result<Option<i32>> {
        for _ in 0..ATTEMPTS {
            if let Some(status) = self.process.try_wait()? {
                return Ok(status.code());
            }
            tokio::time::sleep(PAUSE).await;
        }
        Err(format!("still running: {}", self.logged()?).into())
    }

    /// Ended with status 0 before it served.
    async fn stopped_during_the_start(&mut self) -> Result {
        let code = self.ended().await?;
        let log = self.logged()?;
        assert_eq!(code, Some(0), "{log}");
        assert!(log.contains("stopped during the start"), "{log}");
        Ok(())
    }
}

/// A database server that takes connections and never says a word: the start's request pool waits for
/// its first connection, after the schema check, for as long as the test holds it there.
struct Mute {
    listener: tokio::net::TcpListener,
    url: String,
}

impl Mute {
    async fn new() -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!(
            "host=127.0.0.1 port={} user={} dbname=none connect_timeout=600",
            listener.local_addr()?.port(),
            app_role()?.ident().as_str()
        );
        Ok(Self { listener, url })
    }

    /// The pool's first connection, still waiting for an answer: the start is held there until it is
    /// dropped.
    async fn reached(&self, server: &Server) -> Result<tokio::net::TcpStream> {
        let patience = PAUSE * u32::try_from(ATTEMPTS)?;
        match tokio::time::timeout(patience, self.listener.accept()).await {
            Ok(accepted) => Ok(accepted?.0),
            Err(_) => Err(format!("the start never opened its pool: {}", server.logged()?).into()),
        }
    }
}

#[test]
fn a_server_waiting_for_zn_migrate_stops_clean() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let (path, port) = (scratch()?, free_port()?);
        let mut server = Server::start(&db, &path, port, &[])?;
        let waiting = until(port, "/health/ready", 503).await?;
        assert!(waiting.contains("\"code\":\"ZN-H495\""), "{waiting}");
        server.signal("TERM")?;
        server.stopped_during_the_start().await
    })?
}

/// A start that waited for a migration run, then is held in the step after that wait: `signal` ends
/// it there, while the step still waits.
async fn stopped_after_the_wait(signal: &str) -> Result {
    let db = database().await?;
    let (path, port) = (scratch()?, free_port()?);
    zn_migrate(&db, &config(&db, &path, port, &[])?).await?;
    let runner = Admin::connect(db.owner_url()).await?;
    runner
        .script(&format!("SELECT pg_advisory_lock({MIGRATION_LOCK})"))
        .await?;
    let mute = Mute::new().await?;
    let mut server = Server::start(&db, &path, port, &[("ZN_DATABASE_URL", &mute.url)])?;
    until(port, "/health/ready", 503).await?;
    runner
        .script(&format!("SELECT pg_advisory_unlock({MIGRATION_LOCK})"))
        .await?;
    let held = mute.reached(&server).await?;
    server.signal(signal)?;
    server.stopped_during_the_start().await?;
    drop(held);
    Ok(())
}

#[test]
fn a_start_that_waited_stops_clean_in_the_step_after_the_wait() -> Result {
    zn_sql::block_on(stopped_after_the_wait("TERM"))?
}

#[test]
fn ctrl_c_stops_a_start_that_waited_too() -> Result {
    zn_sql::block_on(stopped_after_the_wait("INT"))?
}

/// The signal's default action would kill this one: status `None`.
#[test]
fn a_start_that_never_waited_stops_clean() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let (path, port) = (scratch()?, free_port()?);
        zn_migrate(&db, &config(&db, &path, port, &[])?).await?;
        let mute = Mute::new().await?;
        let mut server = Server::start(&db, &path, port, &[("ZN_DATABASE_URL", &mute.url)])?;
        let held = mute.reached(&server).await?;
        server.signal("TERM")?;
        server.stopped_during_the_start().await?;
        drop(held);
        Ok(())
    })?
}

/// A sign-in whose body the server waits for (it asked for it, `100 Continue`) when the signal
/// comes: it is answered, then the process ends.
#[test]
fn a_request_in_flight_is_answered_before_a_serving_server_ends() -> Result {
    zn_sql::block_on(async {
        let db = database().await?;
        let (path, port) = (scratch()?, free_port()?);
        zn_migrate(&db, &config(&db, &path, port, &[])?).await?;
        Control::connect(&control_url(&db)?)
            .await?
            .create_tenant_with_host("acme", ACME)
            .await?;
        let mut server = Server::start(&db, &path, port, &[])?;
        until(port, "/health/ready", 200).await?;

        let body = r#"{"login": 5}"#;
        let mut stream = connect(port).await?;
        stream
            .write_all(
                format!(
                    "POST /api/v1/auth/login HTTP/1.1\r\nHost: {ACME}\r\n\
                     Content-Type: application/json\r\nContent-Length: {}\r\n\
                     Expect: 100-continue\r\n\r\n",
                    body.len()
                )
                .as_bytes(),
            )
            .await?;
        let go_on = b"HTTP/1.1 100 Continue\r\n\r\n";
        let mut asked = vec![0; go_on.len()];
        stream.read_exact(&mut asked).await?;
        assert_eq!(
            asked,
            go_on,
            "{}: {}",
            String::from_utf8_lossy(&asked),
            server.logged()?
        );

        server.signal("TERM")?;
        server.logs("finishing requests in flight").await?;
        stream.write_all(body.as_bytes()).await?;
        // The route's own answer to this body: it read the rest of it after the signal.
        let answered = answer(&mut stream).await?;
        assert!(answered.1.contains("\"/login\""), "{answered:?}");
        assert_eq!(server.ended().await?, Some(0), "{}", server.logged()?);
        Ok(())
    })?
}

// Measurement only, never merged: signal to exit with a large breached list.

fn read_so_far(pid: u32) -> Result<u64> {
    let io = std::fs::read_to_string(format!("/proc/{pid}/io"))?;
    let line = io.lines().next().ok_or("no io")?;
    Ok(line.trim_start_matches("rchar: ").parse()?)
}

async fn measured(
    db: &TestDb,
    list: &str,
    warm: &str,
    mark: &str,
    signal: &str,
) -> Result<(u128, u64, String)> {
    let (path, port) = (scratch()?, free_port()?);
    let extra = [
        ("ZN_BREACHED_FILE", list),
        ("ZN_TENANT_CACHE_WARM_MS", warm),
    ];
    let mut server = Server::start(db, &path, port, &extra)?;
    server.logs(mark).await?;
    let pid = server.process.id();
    let mut read = 0;
    if list != "off" {
        let base = read_so_far(pid)?;
        for _ in 0..20_000 {
            read = read_so_far(pid)? - base;
            if read > 8 << 20 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    }
    let at = std::time::Instant::now();
    server.signal(signal)?;
    let status = loop {
        if let Some(status) = server.process.try_wait()? {
            break status;
        }
        if at.elapsed() > Duration::from_secs(120) {
            return Err(format!("still running: {}", server.logged()?).into());
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    };
    let took = at.elapsed().as_millis();
    let log = server.logged()?;
    let said = format!(
        "{status}, check finished {}, check told to stop {}, during the start {}",
        log.contains("list verified"),
        log.contains("list check stopped"),
        log.contains("stopped during the start"),
    );
    Ok((took, read >> 20, said))
}

#[test]
fn measure_the_stop_with_a_large_list() -> Result {
    use std::io::Write as _;
    zn_sql::block_on(async {
        const LINES: u64 = 30_000_000;
        let mut out = String::from("\n");
        let db = database().await?;
        let (path, port) = (scratch()?, free_port()?);
        zn_migrate(&db, &config(&db, &path, port, &[])?).await?;
        let (from, to) = (path.0.join("../measure-in"), path.0.join("../measure-list"));
        let mut file = std::io::BufWriter::new(std::fs::File::create(&from)?);
        for i in 0..LINES {
            writeln!(file, "{:016X}{:024}:3", i * (u64::MAX / LINES), 0)?;
        }
        file.flush()?;
        drop(file);
        let began = std::time::Instant::now();
        let built =
            zn_auth::breached::build(&from, &to, &zn_auth::breached::BuildOptions::default())?;
        out += &format!("{built:?} in {:?}\n", began.elapsed());
        std::fs::remove_file(&from)?;
        let began = std::time::Instant::now();
        zn_auth::breached::check(&to, &zn_auth::breached::Settings::default())?;
        out += &format!("one whole check: {:?}\n", began.elapsed());
        let list = to.display().to_string();
        for (name, list, warm, mark) in [
            ("start", list.as_str(), "600000", "time zone table read"),
            ("serving", list.as_str(), "0", "body check goes on past"),
            ("serving, no list", "off", "5000", "serving"),
        ] {
            for signal in ["TERM", "INT"] {
                for _ in 0..5 {
                    match measured(&db, list, warm, mark, signal).await {
                        Ok((ms, read, said)) => {
                            out += &format!("{name} {signal}: {ms} ms, {read} MiB read, {said}\n");
                        }
                        Err(e) => out += &format!("{name} {signal}: ERROR {e}\n"),
                    }
                }
            }
        }
        std::fs::remove_file(&to)?;
        Err(out.into())
    })?
}
