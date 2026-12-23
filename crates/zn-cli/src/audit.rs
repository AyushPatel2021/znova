//! `zn audit verify [--tenant <host>] [--anchor <line> | --anchors <file>]`: checks the
//! hash-chained audit log (docs/decisions.md 7.7 "Verification", "Anchors").
//!
//! The tenants come from the control connection, by id in keyset pages of [`TENANT_PAGE`] (every
//! tenant, suspended and held ones too), or the one `--tenant` names (the host of a tenant of any
//! status), or the one an `--anchor` line names, or one per line of an `--anchors` file (what `zn
//! maintain` wrote to stdout), read a line at a time so a file of any size is checked in one
//! process. Each chain is verified as the application role under that
//! tenant's row-level security, in one `REPEATABLE READ` snapshot, by pages of
//! `ZN_AUDIT_VERIFY_PAGE` records each bounded by `ZN_AUDIT_VERIFY_STATEMENT_MS`, never capped
//! ([`zn_sql::audit::verify`]); no hashing happens here.
//!
//! One stdout line per tenant: `holds` with how many records it checked, or the first break with its
//! code, `seq` and time, or why it could not be read; a line of an `--anchors` file that is no anchor
//! reports its line number and `ZN-A575`. Never a body. A held or suspended tenant is
//! verified like any other: verification reads hashes and sequence numbers only, and a refusal would
//! hide tampering exactly where an operator looks (7.7 "As built"). Any tenant that does not verify
//! exits 1 (`ZN-C722`) after every tenant was checked.

use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use zn_sql::audit::{self, ANCHOR_LINE_MAX, Anchor, AnchorCheck, AuditError, Verified};
use zn_sql::query::TenantId;

use crate::args::{self, Opt};
use crate::database::{config, control, pool};
use crate::error::CliError;
use crate::{Env, Io};

const VERIFY_OPTS: &[Opt] = &[
    Opt::value("tenant"),
    Opt::value("anchor"),
    Opt::value("anchors"),
];

/// How many tenant ids one control read of the walk over every tenant takes.
pub const TENANT_PAGE: u32 = 500;

/// `zn audit <subcommand>`.
///
/// # Errors
/// `ZN-C701` for an unknown subcommand, and those of [`verify`].
pub async fn run(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    match rest.split_first() {
        Some((sub, rest)) if sub == "verify" => verify(rest, env, io).await,
        Some((other, _)) => Err(CliError::Usage(format!(
            "unknown subcommand zn audit {other:?}; zn audit takes verify"
        ))),
        None => Err(CliError::Usage(
            "zn audit needs a subcommand: verify; see zn audit --help".to_owned(),
        )),
    }
}

/// Which chains one run verifies.
enum Scope {
    One(TenantId),
    Every,
    /// Each line of an anchors file.
    File(PathBuf, BufReader<File>),
}

/// `zn audit verify`.
///
/// # Errors
/// `ZN-C701` (also for `--anchors` beside `--tenant` or `--anchor`), `ZN-A575` for an anchor line
/// that is not one `zn maintain` writes, `ZN-C710` for an anchors file that cannot be read,
/// `ZN-M152` for `ZN_AUDIT_KEEP_MONTHS`, `ZN-H430`, `ZN-C707` for a host of no tenant, the control
/// connection's and the pool's start checks, `ZN-S320`/`ZN-S321` reading the tenants, and
/// `ZN-C722` when any chain does not verify.
pub async fn verify(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    let a = args::parse(rest, VERIFY_OPTS, "audit verify")?;
    a.at_most(0, "audit verify")?;
    // Everything that can be refused is, before anything connects.
    let anchors = a.value("anchors");
    if anchors.is_some() && (a.value("tenant").is_some() || a.value("anchor").is_some()) {
        return Err(CliError::Usage(
            "zn audit verify takes --anchors alone, without --tenant or --anchor".to_owned(),
        ));
    }
    let anchor = a.value("anchor").map(Anchor::parse).transpose()?;
    let file = anchors
        .map(|name| open(&env.cwd().join(name)))
        .transpose()?;
    let keep = audit::KEEP.from_vars(|v| env.var(v))?;
    let config = config(env)?;
    let control = control(&config).await?;
    let scope = match (a.value("tenant"), &anchor, file) {
        (_, _, Some((path, reader))) => Scope::File(path, reader),
        (Some(host), _, None) => match control.tenant_for_host_any_status(host).await? {
            Some(tenant) => Scope::One(tenant),
            None => return Err(CliError::Tenant(format!("no tenant has the host {host}"))),
        },
        (None, Some(anchor), None) => Scope::One(anchor.tenant),
        (None, None, None) => Scope::Every,
    };
    let db = pool(&config).await?;
    zn_server::startup::check_pool(&db, &config.app_role).await?;
    let (page, statement) = (config.audit.verify_page, config.audit.verify_statement);
    let mut tally = Tally::default();
    match scope {
        Scope::One(tenant) => {
            let found = audit::verify(&db, tenant, page, statement, keep, anchor.as_ref()).await;
            tally.report(io.out, tenant, &found)?;
        }
        Scope::Every => {
            let mut after = 0;
            loop {
                let tenants = control.tenant_page(after, TENANT_PAGE).await?;
                for &tenant in &tenants {
                    let found = audit::verify(&db, tenant, page, statement, keep, None).await;
                    tally.report(io.out, tenant, &found)?;
                }
                match tenants.last() {
                    Some(last) if tenants.len() == TENANT_PAGE as usize => after = last.0,
                    _ => break,
                }
            }
        }
        Scope::File(path, mut reader) => {
            let mut buf = Vec::with_capacity(ANCHOR_LINE_MAX + 1);
            let mut number = 0_u64;
            while let Some(read) =
                next_line(&mut reader, &mut buf).map_err(|e| CliError::io(&path, &e))?
            {
                number += 1;
                let parsed = match read {
                    Line::Blank => continue,
                    Line::Bad(why) => Err(AuditError::AnchorLine(why.to_owned())),
                    Line::Text(text) => Anchor::parse(text),
                };
                match parsed {
                    Ok(anchor) => {
                        let found =
                            audit::verify(&db, anchor.tenant, page, statement, keep, Some(&anchor))
                                .await;
                        tally.report(io.out, anchor.tenant, &found)?;
                    }
                    Err(e) => tally.refused(io.out, number, &e)?,
                }
            }
        }
    }
    tally.end(io.out)
}

/// How many tenants were checked and how many did not verify.
#[derive(Debug, Default)]
struct Tally {
    checked: u64,
    failed: u64,
}

impl Tally {
    /// Writes `tenant`'s line and counts it.
    fn report(
        &mut self,
        out: &mut dyn Write,
        tenant: TenantId,
        found: &Result<Verified, AuditError>,
    ) -> Result<(), CliError> {
        self.checked += 1;
        let line = line(tenant, found);
        if !matches!(found, Ok(v) if v.broken.is_none()) {
            self.failed += 1;
        }
        writeln!(out, "{line}")?;
        Ok(())
    }

    /// Writes the line of an anchors file that is no anchor and counts it as not verified.
    fn refused(
        &mut self,
        out: &mut dyn Write,
        number: u64,
        e: &AuditError,
    ) -> Result<(), CliError> {
        self.checked += 1;
        self.failed += 1;
        writeln!(out, "line {number}: {e}")?;
        Ok(())
    }

    /// `Ok(0)` when every chain holds, else `ZN-C722` counting those that do not.
    fn end(&self, out: &mut dyn Write) -> Result<u8, CliError> {
        if self.checked == 0 {
            writeln!(out, "no tenant to verify")?;
        }
        if self.failed > 0 {
            return Err(CliError::Unverified(format!(
                "{} of {} tenant chain(s) did not verify, each reported above",
                self.failed, self.checked
            )));
        }
        Ok(0)
    }
}

/// One tenant's line: how its chain holds (and what the anchor check found), its first break, or
/// why it could not be read. Codes, sequence numbers and times only, never a body.
#[must_use]
pub fn line(tenant: TenantId, found: &Result<Verified, AuditError>) -> String {
    let v = match found {
        Err(e) => return format!("tenant {}: {e}", tenant.0),
        Ok(v) => v,
    };
    if let Some(broken) = &v.broken {
        return format!("tenant {}: {broken}", tenant.0);
    }
    // A chain that holds starts at seq 1 (`ZN-A578` otherwise), or has no record yet.
    let mut out = match v.first {
        None => format!("tenant {}: holds: no record yet", tenant.0),
        Some(first) => format!(
            "tenant {}: holds: {} record(s), seq {first} to {}",
            tenant.0, v.records, v.head.seq
        ),
    };
    match v.anchor {
        Some(AnchorCheck::Passed) => out.push_str("; passes through the anchor"),
        Some(AnchorCheck::Retired) => {
            out.push_str("; the anchor is retired (its records are past retention)");
        }
        None => {}
    }
    out
}

/// Opens an anchors file.
fn open(path: &Path) -> Result<(PathBuf, BufReader<File>), CliError> {
    let file = File::open(path).map_err(|e| CliError::io(path, &e))?;
    Ok((path.to_path_buf(), BufReader::new(file)))
}

/// One line of an anchors file.
#[derive(Debug, PartialEq, Eq)]
enum Line<'b> {
    /// Its text, trimmed.
    Text(&'b str),
    /// Only white space: skipped.
    Blank,
    /// Why it cannot be an anchor.
    Bad(&'static str),
}

/// The next line of `reader` (`None` at the end), read into `buf` but never more than
/// [`ANCHOR_LINE_MAX`] bytes of it (the rest of a longer line is skipped and the line is bad), so a
/// file of any size or shape costs one line of memory.
fn next_line<'b>(
    reader: &mut impl BufRead,
    buf: &'b mut Vec<u8>,
) -> std::io::Result<Option<Line<'b>>> {
    buf.clear();
    let limit = u64::try_from(ANCHOR_LINE_MAX + 1).unwrap_or(u64::MAX);
    let read = std::io::Read::take(&mut *reader, limit).read_until(b'\n', buf)?;
    if read == 0 {
        return Ok(None);
    }
    if buf.last() != Some(&b'\n') && buf.len() > ANCHOR_LINE_MAX {
        skip_line(reader)?;
        return Ok(Some(Line::Bad("it is longer than an anchor")));
    }
    Ok(Some(match std::str::from_utf8(buf).map(str::trim) {
        Ok("") => Line::Blank,
        Ok(text) => Line::Text(text),
        Err(_) => Line::Bad("it is not UTF-8"),
    }))
}

/// Skips the rest of the current line of `reader`, one buffer at a time.
fn skip_line(reader: &mut impl BufRead) -> std::io::Result<()> {
    loop {
        let chunk = reader.fill_buf()?;
        if chunk.is_empty() {
            return Ok(());
        }
        if let Some(end) = chunk.iter().position(|b| *b == b'\n') {
            reader.consume(end + 1);
            return Ok(());
        }
        let len = chunk.len();
        reader.consume(len);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{Scratch, zn};
    use zn_sql::audit::{Break, Broken, Head};

    fn verified(records: u64, first: Option<i64>, seq: i64) -> Verified {
        Verified {
            tenant: TenantId(4),
            records,
            first,
            head: Head {
                seq,
                hash: [if seq == 0 { 0 } else { 7 }; 32],
            },
            broken: None,
            anchor: None,
        }
    }

    #[test]
    fn each_outcome_has_its_line() {
        let t = TenantId(4);
        assert_eq!(
            line(t, &Ok(verified(0, None, 0))),
            "tenant 4: holds: no record yet"
        );
        assert_eq!(
            line(t, &Ok(verified(3, Some(1), 3))),
            "tenant 4: holds: 3 record(s), seq 1 to 3"
        );
        let mut v = verified(3, Some(1), 3);
        v.anchor = Some(AnchorCheck::Passed);
        assert_eq!(
            line(t, &Ok(v.clone())),
            "tenant 4: holds: 3 record(s), seq 1 to 3; passes through the anchor"
        );
        v.anchor = Some(AnchorCheck::Retired);
        assert!(
            line(t, &Ok(v.clone()))
                .ends_with("; the anchor is retired (its records are past retention)")
        );
        v.broken = Some(Broken {
            seq: 2,
            at: Some("2026-12-01T00:00:00Z".into()),
            why: Break::Hash,
        });
        assert_eq!(
            line(t, &Ok(v)),
            "tenant 4: ZN-A568: broken at seq 2 (2026-12-01T00:00:00Z): the record's hash does \
             not recompute from its fields"
        );
        assert!(line(t, &Err(AuditError::MissingHead)).starts_with("tenant 4: ZN-A561: "));
    }

    #[test]
    fn the_tally_fails_on_any_tenant_that_does_not_verify() -> Result<(), CliError> {
        let mut out = Vec::new();
        assert_eq!(Tally::default().end(&mut out)?, 0);
        assert_eq!(String::from_utf8_lossy(&out), "no tenant to verify\n");
        let mut tally = Tally::default();
        let mut out = Vec::new();
        tally.report(&mut out, TenantId(1), &Ok(verified(1, Some(1), 1)))?;
        assert_eq!(tally.end(&mut out)?, 0);
        tally.report(&mut out, TenantId(2), &Err(AuditError::MissingHead))?;
        let e = tally.end(&mut out).err().map(|e| e.to_string());
        assert_eq!(
            e.as_deref(),
            Some("ZN-C722: 1 of 2 tenant chain(s) did not verify, each reported above")
        );
        Ok(())
    }

    #[test]
    fn verify_refuses_what_it_can_before_connecting() {
        let s = Scratch::new("auditargs");
        let (status, out, err) = zn(&["audit"], s.path(), &[]);
        assert_eq!((status, out.as_str()), (2, ""));
        assert!(
            err.starts_with("ZN-C701: zn audit needs a subcommand"),
            "{err}"
        );
        let (status, _, err) = zn(&["audit", "check"], s.path(), &[]);
        assert_eq!(status, 2);
        assert!(
            err.starts_with("ZN-C701: unknown subcommand zn audit \"check\""),
            "{err}"
        );
        let (status, _, err) = zn(&["audit", "verify", "x"], s.path(), &[]);
        assert_eq!(status, 2);
        assert!(
            err.starts_with("ZN-C701: zn audit verify takes at most 0"),
            "{err}"
        );
        let (status, _, err) = zn(&["audit", "verify", "--anchor", "{}"], s.path(), &[]);
        assert_eq!(status, 1);
        assert!(err.starts_with("ZN-A575: "), "{err}");
        let (status, _, err) = zn(&["audit", "verify"], s.path(), &[]);
        assert_eq!(status, 1);
        assert!(err.starts_with("ZN-H430: ZN_DATABASE_URL"), "{err}");
        let (status, out, _) = zn(&["audit", "--help"], s.path(), &[]);
        assert_eq!(status, 0);
        assert!(out.starts_with("zn audit verify"), "{out}");
    }

    #[test]
    fn an_anchors_file_is_read_a_bounded_line_at_a_time() -> std::io::Result<()> {
        let long = "x".repeat(ANCHOR_LINE_MAX + 10);
        let edge = "y".repeat(ANCHOR_LINE_MAX);
        let text = format!(" one \n\n  \n{long}\ntwo\n\u{ff}\n{edge}\nlast");
        let mut bytes = text.into_bytes();
        // A byte that is no UTF-8 on its own line.
        let at = bytes
            .windows(2)
            .position(|w| w == [0xc3, 0xbf])
            .unwrap_or(0);
        bytes.splice(at..at + 2, [0xff]);
        let mut reader = BufReader::with_capacity(16, bytes.as_slice());
        let mut buf = Vec::new();
        let mut lines = Vec::new();
        while let Some(line) = next_line(&mut reader, &mut buf)? {
            lines.push(match line {
                Line::Text(text) => format!("text {}", text.len().min(8)),
                other => format!("{other:?}"),
            });
        }
        assert_eq!(
            lines,
            [
                "text 3",
                "Blank",
                "Blank",
                "Bad(\"it is longer than an anchor\")",
                "text 3",
                "Bad(\"it is not UTF-8\")",
                "text 8",
                "text 4",
            ]
        );
        Ok(())
    }

    #[test]
    fn anchors_go_alone_and_their_file_must_be_readable() {
        let s = Scratch::new("auditfile");
        for extra in [["--tenant", "a.example"], ["--anchor", "{}"]] {
            let mut args = vec!["audit", "verify", "--anchors", "a.jsonl"];
            args.extend(extra);
            let (status, _, err) = zn(&args, s.path(), &[]);
            assert_eq!(status, 2);
            assert!(
                err.starts_with("ZN-C701: zn audit verify takes --anchors alone"),
                "{err}"
            );
        }
        let (status, _, err) = zn(
            &["audit", "verify", "--anchors", "missing.jsonl"],
            s.path(),
            &[],
        );
        assert_eq!(status, 1);
        assert!(
            err.starts_with("ZN-C710: ") && err.contains("missing.jsonl"),
            "{err}"
        );
        let (status, _, err) = zn(
            &["audit", "verify"],
            s.path(),
            &[("ZN_AUDIT_KEEP_MONTHS", "0")],
        );
        assert_eq!(status, 1);
        assert!(err.starts_with("ZN-M152: ZN_AUDIT_KEEP_MONTHS"), "{err}");
    }
}
