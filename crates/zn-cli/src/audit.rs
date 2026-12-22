//! `zn audit verify [--tenant <host>] [--anchor <line>]`: checks the hash-chained audit log
//! (docs/decisions.md 7.7 "Verification", "Anchors").
//!
//! The tenants come from the control connection, by id in keyset pages of [`TENANT_PAGE`] (every
//! tenant, suspended and held ones too), or the one `--tenant` names (an active tenant's host), or
//! the one an `--anchor` line names. Each chain is verified as the application role under that
//! tenant's row-level security, in one `REPEATABLE READ` snapshot, by pages of
//! `ZN_AUDIT_VERIFY_PAGE` records each bounded by `ZN_AUDIT_VERIFY_STATEMENT_MS`, never capped
//! ([`zn_sql::audit::verify`]); no hashing happens here.
//!
//! One stdout line per tenant: `holds` with how many records it checked, or the first break with its
//! code, `seq` and time, or why it could not be read. Never a body. A held or suspended tenant is
//! verified like any other: verification reads hashes and sequence numbers only, and a refusal would
//! hide tampering exactly where an operator looks (7.7 "As built"). Any tenant that does not verify
//! exits 1 (`ZN-C722`) after every tenant was checked.

use std::io::Write;

use zn_sql::audit::{self, Anchor, AnchorCheck, AuditError, Verified};
use zn_sql::query::TenantId;

use crate::args::{self, Opt};
use crate::database::{config, control, pool};
use crate::error::CliError;
use crate::{Env, Io};

const VERIFY_OPTS: &[Opt] = &[Opt::value("tenant"), Opt::value("anchor")];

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
}

/// `zn audit verify`.
///
/// # Errors
/// `ZN-C701`, `ZN-A575` for an anchor line that is not one `zn maintain` writes, `ZN-H430`,
/// `ZN-C707` for a host without an active tenant, the control connection's and the pool's start
/// checks, `ZN-S320`/`ZN-S321` reading the tenants, and `ZN-C722` when any chain does not verify.
pub async fn verify(rest: &[String], env: &Env, io: &mut Io<'_>) -> Result<u8, CliError> {
    let a = args::parse(rest, VERIFY_OPTS, "audit verify")?;
    a.at_most(0, "audit verify")?;
    // Everything that can be refused is, before anything connects.
    let anchor = a.value("anchor").map(Anchor::parse).transpose()?;
    let config = config(env)?;
    let control = control(&config).await?;
    let scope = match (a.value("tenant"), anchor) {
        (Some(host), _) => match control.tenant_for_host(host).await? {
            Some(tenant) => Scope::One(tenant),
            None => {
                return Err(CliError::Tenant(format!(
                    "no active tenant has the host {host}"
                )));
            }
        },
        (None, Some(anchor)) => Scope::One(anchor.tenant),
        (None, None) => Scope::Every,
    };
    let db = pool(&config).await?;
    zn_server::startup::check_pool(&db, &config.app_role).await?;
    let settings = (config.audit.verify_page, config.audit.verify_statement);
    let mut tally = Tally::default();
    match scope {
        Scope::One(tenant) => {
            let found = audit::verify(&db, tenant, settings.0, settings.1, anchor.as_ref()).await;
            tally.report(io.out, tenant, &found)?;
        }
        Scope::Every => {
            let mut after = 0;
            loop {
                let page = control.tenant_page(after, TENANT_PAGE).await?;
                for &tenant in &page {
                    let found = audit::verify(&db, tenant, settings.0, settings.1, None).await;
                    tally.report(io.out, tenant, &found)?;
                }
                match page.last() {
                    Some(last) if page.len() == TENANT_PAGE as usize => after = last.0,
                    _ => break,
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
    let mut out = match v.first {
        None if v.head.seq == 0 => format!("tenant {}: holds: no record yet", tenant.0),
        None => format!(
            "tenant {}: holds: no record kept, {} past retention",
            tenant.0, v.head.seq
        ),
        Some(first) => format!(
            "tenant {}: holds: {} record(s), seq {first} to {}",
            tenant.0, v.records, v.head.seq
        ),
    };
    if v.first.is_some_and(|f| f > 1) {
        out.push_str(" (the earlier ones past retention)");
    }
    match v.anchor {
        Some(AnchorCheck::Passed) => out.push_str("; passes through the anchor"),
        Some(AnchorCheck::Retired) => {
            out.push_str("; the anchor is retired (its records are past retention)");
        }
        None => {}
    }
    out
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
        assert_eq!(
            line(t, &Ok(verified(2, Some(9), 10))),
            "tenant 4: holds: 2 record(s), seq 9 to 10 (the earlier ones past retention)"
        );
        assert_eq!(
            line(t, &Ok(verified(0, None, 12))),
            "tenant 4: holds: no record kept, 12 past retention"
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
}
