use std::str::FromStr;

use super::*;

fn asked(mode: Option<&str>, root: Option<&str>) -> Asked {
    Asked {
        mode: mode.map(str::to_owned),
        root: root.map(str::to_owned),
    }
}

#[test]
fn pairs_lose_only_the_tls_settings() {
    let (rest, got) = split(
        "host=db.example port=5432 sslmode=verify-full user=zn_app sslrootcert='/etc/zn/ca dir/ca.pem'",
    )
    .unwrap();
    assert_eq!(rest, "host=db.example port=5432 user=zn_app");
    assert_eq!(
        got,
        asked(Some("verify-full"), Some("/etc/zn/ca dir/ca.pem"))
    );
    // Quoted values, escapes and blanks around `=` survive untouched.
    let (rest, got) =
        split("  options = '-c a=1'  sslmode = disable application_name=it\\'s ").unwrap();
    assert_eq!(rest, "options = '-c a=1' application_name=it\\'s");
    assert_eq!(got, asked(Some("disable"), None));
    assert_eq!(split("").unwrap(), (String::new(), Asked::default()));
    let (rest, got) = split("host=h sslrootcert=a\\ b").unwrap();
    assert_eq!(
        (rest.as_str(), got.root.as_deref()),
        ("host=h", Some("a b"))
    );
}

#[test]
fn urls_lose_only_the_tls_settings() {
    let (rest, got) = split(
        "postgresql://zn_app:pw@db.example:5432/zn?sslmode=verify-full&application_name=x&sslrootcert=%2Fetc%2Fca.pem",
    )
    .unwrap();
    assert_eq!(
        rest,
        "postgresql://zn_app:pw@db.example:5432/zn?application_name=x"
    );
    assert_eq!(got, asked(Some("verify-full"), Some("/etc/ca.pem")));
    let (rest, got) = split("postgres://h/zn?sslmode=disable").unwrap();
    assert_eq!(
        (rest.as_str(), got),
        ("postgres://h/zn", asked(Some("disable"), None))
    );
    let (rest, got) = split("postgres://h/zn").unwrap();
    assert_eq!((rest.as_str(), got), ("postgres://h/zn", Asked::default()));
    let (rest, _) = split("postgres://h/zn?&connect_timeout=3&").unwrap();
    assert_eq!(rest, "postgres://h/zn?connect_timeout=3");
}

#[test]
fn unreadable_tls_settings_are_refused_without_quoting_the_string() {
    for url in [
        "host=h sslmode=disable sslmode=verify-full",
        "postgres://h/zn?sslmode=disable&sslmode=disable",
        "host=h password='secret sslmode=disable",
        "host=h password=secret\\",
        "host=h password",
        "postgres://u:secret@h/zn?sslrootcert=%2",
        "postgres://u:secret@h/zn?sslrootcert=%zz",
        "postgres://u:secret@h/zn?sslrootcert=%ff",
    ] {
        let e = split(url).unwrap_err();
        assert_eq!(e.code(), "ZN-S373", "{url}: {e}");
        assert!(!e.to_string().contains("secret"), "{e}");
    }
}

fn config(text: &str) -> Config {
    Config::from_str(text).unwrap()
}

#[test]
fn only_this_machine_is_loopback() {
    for local in [
        "host=localhost",
        "host=LOCALHOST",
        "host=127.0.0.1",
        "host=127.8.9.10",
        "host=::1",
        "host=/var/run/postgresql",
        "host=localhost,/tmp",
        "user=a",
        "host=db.example hostaddr=127.0.0.1",
    ] {
        assert!(loopback(&config(local)), "{local}");
    }
    for remote in [
        "host=db.example",
        "host=10.0.0.5",
        "host=localhost,db.example",
        "host=localhost hostaddr=10.0.0.5",
        "host=::ffff:10.0.0.5",
    ] {
        assert!(!loopback(&config(remote)), "{remote}");
    }
}

#[test]
fn tls_is_verify_full_outside_this_machine_and_never_clear_text_there() {
    // Left out: off on this machine, verify-full elsewhere (required: no fallback to clear text).
    let mut local = config("host=localhost");
    assert!(matches!(
        settle(&Asked::default(), &mut local),
        Ok(Tls::Off)
    ));
    assert_eq!(local.get_ssl_mode(), SslMode::Disable);
    let mut remote = config("host=db.example");
    let on = settle(&Asked::default(), &mut remote).unwrap();
    assert_eq!(format!("{on:?}"), "On");
    assert_eq!(remote.get_ssl_mode(), SslMode::Require);
    // Asked for: verify-full anywhere, disable only on this machine.
    let mut local = config("host=127.0.0.1");
    assert!(matches!(
        settle(&asked(Some("verify-full"), Some("system")), &mut local),
        Ok(Tls::On(_))
    ));
    assert_eq!(local.get_ssl_mode(), SslMode::Require);
    let mut local = config("host=localhost");
    assert_eq!(
        format!("{:?}", settle(&asked(Some("disable"), None), &mut local)),
        "Ok(Off)"
    );
    let e = settle(
        &asked(Some("disable"), None),
        &mut config("host=db.example"),
    )
    .unwrap_err();
    assert_eq!(e, TlsError::Plaintext);
    assert_eq!(e.code(), "ZN-S370");
    assert!(e.to_string().contains("verify-full"), "{e}");
}

#[test]
fn modes_that_fall_back_or_skip_the_host_check_are_refused() {
    for mode in ["allow", "prefer", "require", "verify-ca", "VERIFY-FULL", ""] {
        let e = settle(&asked(Some(mode), None), &mut config("host=localhost")).unwrap_err();
        assert_eq!(e, TlsError::Unsupported(mode.to_owned()));
        assert_eq!(e.code(), "ZN-S371");
    }
    let long = "x".repeat(100);
    let e = settle(&asked(Some(&long), None), &mut config("host=h")).unwrap_err();
    assert_eq!(e, TlsError::Unsupported("x".repeat(20)), "clipped");
}

/// A self-signed CA certificate (PEM) made at test time.
fn ca_pem() -> Vec<u8> {
    let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
    let key = rcgen::KeyPair::generate().unwrap();
    pem(params.self_signed(&key).unwrap().der())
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

/// A file of the test's own in the temporary directory, removed when dropped.
struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(name: &str, body: &[u8]) -> Self {
        let path = std::env::temp_dir().join(format!("zn-sql-tls-{}-{name}", std::process::id()));
        std::fs::write(&path, body).unwrap();
        Self(path)
    }

    fn path(&self) -> &str {
        self.0.to_str().unwrap()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn the_ca_file_must_hold_a_certificate() {
    let good = TempFile::new("good.pem", &ca_pem());
    let mut c = config("host=db.example");
    assert!(matches!(
        settle(&asked(None, Some(good.path())), &mut c),
        Ok(Tls::On(_))
    ));
    let empty = TempFile::new("empty.pem", b"");
    let broken = TempFile::new(
        "broken.pem",
        b"-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    );
    let missing = std::env::temp_dir().join("zn-sql-tls-missing.pem");
    for path in [empty.path(), broken.path(), missing.to_str().unwrap()] {
        let e = settle(&asked(Some("verify-full"), Some(path)), &mut c).unwrap_err();
        assert_eq!(e.code(), "ZN-S372", "{e}");
        assert!(e.to_string().contains(path), "names the file: {e}");
    }
    // `disable` on this machine never reads it.
    assert!(matches!(
        settle(
            &asked(Some("disable"), Some(missing.to_str().unwrap())),
            &mut config("host=localhost")
        ),
        Ok(Tls::Off)
    ));
}

#[test]
fn the_host_name_must_be_a_name_or_an_address() {
    let mut on = settle(&Asked::default(), &mut config("host=db.example")).unwrap();
    let Tls::On(connector) = &mut on else {
        panic!("TLS is on");
    };
    assert!(MakeTlsConnect::<Socket>::make_tls_connect(connector, "db.example").is_ok());
    assert!(MakeTlsConnect::<Socket>::make_tls_connect(connector, "10.0.0.5").is_ok());
    assert!(MakeTlsConnect::<Socket>::make_tls_connect(connector, "-bad-.example!").is_err());
}

#[test]
fn errors_wrap_into_db_errors_with_their_codes() {
    for (e, code) in [
        (TlsError::Plaintext, "ZN-S370"),
        (TlsError::Unsupported("prefer".into()), "ZN-S371"),
        (TlsError::RootCert("f: gone".into()), "ZN-S372"),
        (TlsError::Malformed("m"), "ZN-S373"),
        (TlsError::Setup("s".into()), "ZN-S374"),
        (TlsError::NoHostName, "ZN-S375"),
    ] {
        let db = crate::DbError::from(e.clone());
        assert_eq!(db.code(), code);
        assert_eq!(db.to_string(), e.to_string());
        assert!(db.to_string().starts_with(&format!("{code}: ")), "{db}");
    }
    assert!(matches!(
        crate::db::parse_config("host=db.example sslmode=prefer"),
        Err(crate::DbError::Tls(TlsError::Unsupported(_)))
    ));
}

#[test]
fn verify_full_needs_a_tcp_host_name_for_every_server() {
    let full = asked(Some("verify-full"), Some("system"));
    for text in [
        "host=/var/run/postgresql",
        "host=db.example,/tmp",
        "hostaddr=10.0.0.5",
        "hostaddr=127.0.0.1",
        "user=a",
    ] {
        let mut c = config(text);
        let e = settle(&full, &mut c).unwrap_err();
        assert_eq!(e, TlsError::NoHostName, "{text}");
        assert_eq!(e.code(), "ZN-S375");
        assert!(e.to_string().contains("host name"), "{e}");
        assert_ne!(c.get_ssl_mode(), SslMode::Require, "{text}: left untouched");
    }
    for text in [
        "host=db.example",
        "host=db.example,10.0.0.5",
        "host=db.example hostaddr=10.0.0.5",
    ] {
        assert!(
            matches!(settle(&full, &mut config(text)), Ok(Tls::On(_))),
            "{text}"
        );
    }
    // Left out, a Unix socket or no host is on this machine: clear text, no name needed.
    assert!(matches!(
        settle(&Asked::default(), &mut config("host=/tmp")),
        Ok(Tls::Off)
    ));
    assert!(matches!(
        crate::db::parse_config("postgresql:///app?sslmode=verify-full"),
        Err(crate::DbError::Tls(TlsError::NoHostName))
    ));
}
