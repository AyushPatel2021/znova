use std::collections::BTreeMap;

use super::*;
use zn_sql::secret::{Listed, Page};

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|&a| a.to_owned()).collect()
}

fn code<T: std::fmt::Debug>(r: Result<T, CliError>) -> &'static str {
    match r {
        Err(e) => e.code(),
        Ok(v) => panic!("expected an error, got {v:?}"),
    }
}

#[test]
fn set_takes_a_host_a_name_and_comma_lists() -> Result<(), CliError> {
    let r = parse_set(&strings(&[
        "Acme.Example",
        "api",
        "--origins",
        "https://a.example, https://b.example,",
        "--uses=contacts,zn.call",
    ]))?;
    assert_eq!(
        r,
        SetRequest {
            host: "acme.example".into(),
            name: "api".into(),
            origins: vec!["https://a.example".into(), "https://b.example".into()],
            uses: vec!["contacts".into(), "zn.call".into()],
        }
    );
    assert_eq!(code(parse_set(&strings(&["acme.example"]))), "ZN-C701");
    assert_eq!(
        code(parse_set(&strings(&["acme.example", "api", "--uses", "x"]))),
        "ZN-C701",
        "--origins is required"
    );
    assert_eq!(
        code(parse_set(&strings(&[
            "acme.example",
            "api",
            "value",
            "--origins",
            "o",
            "--uses",
            "u"
        ]))),
        "ZN-C701",
        "a value on the command line is refused"
    );
    assert_eq!(
        code(parse_set(&strings(&[
            "bad host",
            "api",
            "--origins",
            "o",
            "--uses",
            "u"
        ]))),
        "ZN-C707"
    );
    Ok(())
}

#[test]
fn list_pages_within_bounds() -> Result<(), CliError> {
    let r = parse_list(&strings(&["acme.example"]))?;
    assert_eq!((r.after.as_str(), r.limit, r.json), ("", LIST_PAGE, false));
    let r = parse_list(&strings(&[
        "acme.example",
        "--after",
        "api",
        "--limit",
        "10000",
        "--json",
    ]))?;
    assert_eq!((r.after.as_str(), r.limit, r.json), ("api", 10_000, true));
    assert_eq!(
        parse_list(&strings(&["acme.example", "--limit", "1"]))?.limit,
        1
    );
    for bad in ["0", "10001", "x", "-1"] {
        assert_eq!(
            code(parse_list(&strings(&["acme.example", "--limit", bad]))),
            "ZN-C701",
            "{bad}"
        );
    }
    assert_eq!(code(parse_list(&strings(&[]))), "ZN-C701");
    Ok(())
}

#[test]
fn the_value_drops_one_newline_and_is_bounded() -> Result<(), CliError> {
    let read =
        |text: &[u8], max: usize| read_value(&mut &text[..], max).map(|p| p.expose().to_vec());
    assert_eq!(read(b"token\n", 10)?, b"token");
    assert_eq!(read(b"token\r\n", 10)?, b"token");
    assert_eq!(read(b"token\n\n", 10)?, b"token\n", "only one newline");
    assert_eq!(read(b"to ken", 10)?, b"to ken");
    assert_eq!(read(&[b'a'; 10], 10)?.len(), 10, "at the limit");
    let mut at_newline = vec![b'a'; 10];
    at_newline.extend_from_slice(b"\r\n");
    assert_eq!(
        read(&at_newline, 10)?.len(),
        10,
        "at the limit with its newline"
    );
    for bad in [&b""[..], b"\n", b"\r\n", &[b'a'; 11]] {
        match read(bad, 10) {
            Err(e) => assert_eq!(e.code(), "ZN-G855", "{bad:?}"),
            Ok(v) => panic!("{bad:?} gave {} bytes", v.len()),
        }
    }
    // A huge input is refused after reading only a little more than the limit.
    let mut endless = std::io::repeat(b'a');
    assert_eq!(
        read_value(&mut endless, 8192).err().map(|e| e.code()),
        Some("ZN-G855")
    );
    Ok(())
}

#[test]
fn the_operator_is_plain_text_and_never_required() -> Result<(), CliError> {
    let env = |user: Option<&str>| {
        let vars: BTreeMap<String, String> = user
            .map(|u| ("USER".to_owned(), u.to_owned()))
            .into_iter()
            .collect();
        Env::new(std::env::temp_dir(), vars)
    };
    let by = operator(&env(Some(" ops ")))?;
    assert!(by.starts_with("ops on "), "{by}");
    assert!(operator(&env(None))?.starts_with("unknown on "));
    assert!(operator(&env(Some("  ")))?.starts_with("unknown on "));
    assert_eq!(code(operator(&env(Some("ops\nforged")))), "ZN-C711");
    // Past the column's limit it is refused, never cut (review 2026-12-19b, rule 18).
    assert_eq!(code(operator(&env(Some(&"é".repeat(400))))), "ZN-G880");
    Ok(())
}

#[test]
fn a_page_prints_names_and_the_next_page_never_values() -> Result<(), CliError> {
    let page = Page {
        items: vec![Listed {
            name: "api".into(),
            origins: vec!["https://a.example:443".into()],
            uses: vec!["contacts".into()],
            set_at: "2026-12-18T10:00:00Z".into(),
            set_by: "ops on host\u{1b}".into(),
        }],
        more: true,
    };
    let request = ListRequest {
        host: "acme.example".into(),
        after: String::new(),
        limit: 1,
        json: false,
    };
    let mut out = Vec::new();
    write_page(&mut out, &request, &page)?;
    let text = String::from_utf8_lossy(&out);
    assert_eq!(
        text,
        "api  origins https://a.example:443  uses contacts  set 2026-12-18T10:00:00Z by ops on \
         host\\u{1b}\nmore: zn secret list acme.example --after api\n"
    );
    let mut out = Vec::new();
    write_page(
        &mut out,
        &ListRequest {
            json: true,
            ..request.clone()
        },
        &page,
    )?;
    let json: serde_json::Value =
        serde_json::from_slice(&out).map_err(|e| CliError::Io(e.to_string()))?;
    assert_eq!(json["next"], "api");
    assert_eq!(json["more"], true);
    assert_eq!(json["secrets"][0]["uses"][0], "contacts");
    let mut out = Vec::new();
    write_page(
        &mut out,
        &request,
        &Page {
            items: vec![],
            more: false,
        },
    )?;
    assert_eq!(
        String::from_utf8_lossy(&out),
        "no secrets for acme.example\n"
    );
    Ok(())
}

#[test]
fn keygen_writes_once_and_subcommands_are_checked() -> Result<(), CliError> {
    zn_sql::block_on(keygen_and_subcommands())?
}

async fn keygen_and_subcommands() -> Result<(), CliError> {
    let dir = std::env::temp_dir().join(format!("zn-cli-secret-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let env = Env::new(dir.clone(), BTreeMap::new());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut io = Io {
        out: &mut out,
        err: &mut err,
    };
    let mut none = std::io::empty();
    assert_eq!(
        run(&strings(&["keygen", "k.key"]), &env, &mut io, &mut none).await?,
        0
    );
    assert_eq!(std::fs::metadata(dir.join("k.key"))?.len(), 32);
    let again = run(&strings(&["keygen", "k.key"]), &env, &mut io, &mut none).await;
    assert_eq!(code(again), "ZN-G857");
    assert_eq!(
        code(run(&strings(&["keygen"]), &env, &mut io, &mut none).await),
        "ZN-C701"
    );
    assert_eq!(
        code(run(&strings(&["show", "x"]), &env, &mut io, &mut none).await),
        "ZN-C701"
    );
    assert_eq!(code(run(&[], &env, &mut io, &mut none).await), "ZN-C701");
    assert_eq!(
        code(
            run(
                &strings(&["delete", "acme.example"]),
                &env,
                &mut io,
                &mut none
            )
            .await
        ),
        "ZN-C701"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let printed = String::from_utf8_lossy(&out);
    assert!(printed.starts_with("key file written: "), "{printed}");
    Ok(())
}

#[test]
fn set_refuses_a_terminal_before_it_reads_or_connects() -> Result<(), CliError> {
    zn_sql::block_on(terminal())?
}

async fn terminal() -> Result<(), CliError> {
    let dir = std::env::temp_dir().join(format!("zn-secret-tty-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    // No configuration at all: a refusal that read or connected would fail otherwise.
    let env = Env::new(dir.clone(), BTreeMap::new());
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut io = Io {
        out: &mut out,
        err: &mut err,
    };
    let mut typed: &[u8] = b"typed-value";
    let set = strings(&[
        "set",
        "acme.example",
        "api",
        "--origins",
        "https://a.example",
    ]);
    let refused = run_on(&set, &env, &mut io, &mut typed, true).await;
    assert_eq!(code(refused), "ZN-G863");
    assert_eq!(typed, b"typed-value", "nothing was read");
    // Piped, the same command goes on (here to the missing configuration's refusal).
    let piped = run_on(&set, &env, &mut io, &mut typed, false).await;
    assert_ne!(code(piped), "ZN-G863");
    // Keygen reads nothing and runs on a terminal.
    let mut none = std::io::empty();
    let keygen = strings(&["keygen", "k.key"]);
    assert_eq!(run_on(&keygen, &env, &mut io, &mut none, true).await?, 0);
    let _ = std::fs::remove_dir_all(&dir);
    let message = zn_secret::SecretError::Terminal.to_string();
    assert!(message.contains("pipe it in"), "{message}");
    Ok(())
}

// ── set_by refused, never cut | review 2026-12-19b ──

/// `set_by` is kept whole up to the column's limit and refused one byte past it (`ZN-G880`), never
/// cut; a multi-byte character counts its bytes.
#[test]
fn the_operator_record_is_refused_past_the_column_limit() -> Result<(), CliError> {
    let max = usize::try_from(zn_sql::secret::SET_BY_BYTES_MAX).unwrap_or(usize::MAX);
    // " on h" is five bytes.
    let at = "u".repeat(max - 5);
    assert_eq!(set_by(format!("{at} on h"))?.len(), max);
    assert_eq!(set_by(format!("{at} on h"))?, format!("{at} on h"));
    let past = "u".repeat(max - 4);
    let e = set_by(format!("{past} on h")).err();
    assert!(
        e.as_ref().is_some_and(
            |e| e.code() == "ZN-G880" && e.to_string().contains(&format!("{} bytes", max + 1))
        ),
        "{e:?}"
    );
    let wide = format!("{}é", "u".repeat(max - 6));
    assert_eq!(
        code(set_by(format!("{wide} on h"))),
        "ZN-G880",
        "é is two bytes"
    );
    Ok(())
}

/// `zn secret set` refuses the long operator before it connects: the URLs here point at a port that
/// refuses, so a connection would answer `ZN-S320` instead.
#[test]
fn set_refuses_a_long_operator_before_it_connects() -> Result<(), CliError> {
    zn_sql::block_on(long_operator())?
}

async fn long_operator() -> Result<(), CliError> {
    let url =
        |user: &str| format!("host=127.0.0.1 port=1 user={user} dbname=none connect_timeout=2");
    let vars = [
        ("ZN_DATABASE_URL", url("zn_app")),
        ("ZN_CONTROL_DATABASE_URL", url("zn_control")),
        ("ZN_MODULE_PATH", "/nonexistent".to_owned()),
        ("USER", "u".repeat(600)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect();
    let env = Env::new(std::env::temp_dir(), vars);
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let mut io = Io {
        out: &mut out,
        err: &mut err,
    };
    let mut value: &[u8] = b"v";
    let set = strings(&[
        "set",
        "acme.example",
        "api",
        "--origins",
        "https://a.example",
        "--uses",
        "contacts",
    ]);
    assert_eq!(
        code(run_on(&set, &env, &mut io, &mut value, false).await),
        "ZN-G880"
    );
    Ok(())
}
