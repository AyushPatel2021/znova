//! The audit role's start check against Postgres 18 (docs/decisions.md 7.7 "Writer definers"), read
//! as `zn_app` as the server reads it:
//!
//! 1. a missing role, a fit one, and each property that makes one unfit (`ZN-H665`);
//! 2. a member of the audit role refuses it, directly, through another role, and with `NOINHERIT` or
//!    `SET FALSE` alike, while a superuser as a member passes; the database owner as a member
//!    passes, but a role granted the owner is a member all the same;
//! 3. the exact set of rights passes and one right outside it refuses (a `DELETE` on `zn_tenant`, an
//!    `UPDATE` of `name`, `PUBLIC`'s `SELECT` on a module table, a right on `zn_tenant__id__seq`,
//!    `EXECUTE` on another definer through `PUBLIC`, `CREATE` on a schema, and any grant to it on
//!    an object initdb made: a catalog table (a shared one too, `pg_authid`) or one of its columns,
//!    a built-in function, type or language, `CREATE` on `pg_catalog`; `USAGE` on a schema passes); with that set the role
//!    inserts a tenant by its name and sets its trial afterwards, never inserting a state column;
//! 4. a writer the ledger names must be in place (`ZN-H666`): missing, owned by another role, not
//!    `SECURITY DEFINER`, another search path, another language, another result, `PUBLIC`'s
//!    `EXECUTE` or a third role's each refuses, while its holders' passes (the application role and
//!    the owner; the operator role on its writers only once named, and never on the application's);
//!    a body replaced in place passes; a writer missing while a newer release migrated is tolerated
//!    and named;
//! 5. any other object the role owns refuses, a definer added by a newer release (the current
//!    schema, the fixed search path) is tolerated and named only while the schema is newer, and
//!    with another search path is refused again; the check is one statement.
//!
//! Each test makes its own roles, named after its database (roles are cluster-wide: a shared one
//! would race the parallel tests), and drops them at the end.
use std::error::Error;

use tokio_postgres::{Client, NoTls};
use zn_sql::Ident;
use zn_sql::admin::Admin;
use zn_sql::audit_role::{AuditRole, AuditUnfit, WriterProblem};
use zn_sql::ddl::AUDIT_LOG_MIGRATION;
use zn_testkit::{Budget, TestDb, measure};

type Result<T = ()> = std::result::Result<T, Box<dyn Error>>;

/// The tables the audit role's rights name, shaped like the framework's where it matters (the
/// tenant's identity sequence and state columns), and a module table.
const SETUP: &str = "\
CREATE TABLE zn_audit (tenant_id int8 NOT NULL, seq int8 NOT NULL, body bytea NOT NULL);
CREATE TABLE zn_audit_head (tenant_id int8 PRIMARY KEY, seq int8 NOT NULL, hash bytea NOT NULL);
CREATE TABLE zn_control_audit (seq int8 NOT NULL, body bytea NOT NULL);
CREATE TABLE zn_control_audit_head (id int4 PRIMARY KEY, seq int8 NOT NULL);
CREATE TABLE zn_tenant (
  id int8 GENERATED ALWAYS AS IDENTITY (SEQUENCE NAME zn_tenant__id__seq) PRIMARY KEY,
  name text NOT NULL,
  status text NOT NULL DEFAULT 'active',
  status_at timestamptz,
  trial_ends_at timestamptz,
  closed_at timestamptz,
  delete_after timestamptz,
  closed_from text
);
CREATE TABLE zn_tenant_host (tenant_id int8 NOT NULL, host text NOT NULL);
CREATE TABLE zn_tenant_change (tenant_id int8 NOT NULL, at timestamptz NOT NULL DEFAULT now());
CREATE TABLE zn_t_items (id int8);";

/// The audit role's exact set on the tables of [`SETUP`] (7.7 "The audit role's rights, exactly").
fn exact(role: &str) -> String {
    format!(
        "GRANT INSERT ON zn_audit TO \"{role}\"; \
         GRANT SELECT, UPDATE ON zn_audit_head TO \"{role}\"; \
         GRANT INSERT ON zn_control_audit TO \"{role}\"; \
         GRANT SELECT, UPDATE ON zn_control_audit_head TO \"{role}\"; \
         GRANT SELECT, INSERT (name), UPDATE (status, status_at, trial_ends_at, closed_at, \
         delete_after, closed_from) ON zn_tenant TO \"{role}\"; \
         GRANT SELECT, INSERT ON zn_tenant_host TO \"{role}\"; \
         GRANT INSERT ON zn_tenant_change TO \"{role}\""
    )
}

/// `zn_audit_append(bytea)` as its entry says, owned by `role`.
fn writer(role: &str) -> String {
    format!(
        "CREATE FUNCTION zn_audit_append(body bytea) RETURNS int8 LANGUAGE plpgsql VOLATILE \
         SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $f$BEGIN RETURN 1; END$f$; \
         REVOKE ALL ON FUNCTION zn_audit_append(bytea) FROM PUBLIC; \
         GRANT EXECUTE ON FUNCTION zn_audit_append(bytea) TO zn_app; \
         ALTER FUNCTION zn_audit_append(bytea) OWNER TO \"{role}\""
    )
}

struct Case {
    t: TestDb,
    owner: Admin,
    /// The audit role, `NOLOGIN` and otherwise fit.
    audit: String,
}

impl Case {
    async fn new() -> Result<Self> {
        let t = TestDb::new("sql", SETUP).await?;
        let owner = Admin::connect(t.owner_url()).await?;
        let audit = format!("{}_au", t.name());
        owner
            .script(&format!("CREATE ROLE \"{audit}\" NOLOGIN"))
            .await?;
        Ok(Self { t, owner, audit })
    }

    /// The check as the server sends it, with `zn_control` as the control role and no operator
    /// role named.
    async fn check(&self, role: &str, due: &[&str], newer: bool) -> Result<AuditRole> {
        self.check_with(role, None, due, newer).await
    }

    /// The check with `operator` as the operator role.
    async fn check_with(
        &self,
        role: &str,
        operator: Option<&str>,
        due: &[&str],
        newer: bool,
    ) -> Result<AuditRole> {
        let due: Vec<String> = due.iter().map(|&d| d.to_owned()).collect();
        let operator = operator.map(Ident::new).transpose()?;
        Ok(self
            .t
            .db()
            .audit_role(
                &Ident::new(role)?,
                &Ident::new("zn_control")?,
                operator.as_ref(),
                &due,
                newer,
            )
            .await?)
    }

    async fn audit(&self, due: &[&str], newer: bool) -> Result<AuditRole> {
        self.check(&self.audit, due, newer).await
    }

    /// Drops `roles` and the audit role, with what they own and were granted here.
    async fn end(&self, roles: &[&str]) -> Result {
        let mut all: Vec<String> = roles.iter().map(|r| format!("\"{r}\"")).collect();
        all.push(format!("\"{}\"", self.audit));
        let list = all.join(", ");
        self.owner
            .script(&format!("DROP OWNED BY {list}; DROP ROLE {list}"))
            .await?;
        Ok(())
    }
}

async fn raw(url: &str) -> Result<Client> {
    let (client, conn) = tokio_postgres::connect(url, NoTls).await?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(client)
}

fn unfit(u: AuditUnfit) -> AuditRole {
    AuditRole::Unfit(u)
}

#[tokio::test]
async fn a_missing_role_a_fit_one_and_each_property_that_unfits_it() -> Result {
    let c = Case::new().await?;
    let result = properties(&c).await;
    c.end(&[]).await?;
    result
}

async fn properties(c: &Case) -> Result {
    let gone = format!("{}_none", c.t.name());
    assert_eq!(c.check(&gone, &[], false).await?, AuditRole::Missing);
    assert_eq!(
        c.check(&gone, &[AUDIT_LOG_MIGRATION], false).await?,
        AuditRole::Missing,
        "the start, not the check, refuses a missing role once a writer is due"
    );
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit);
    let a = &c.audit;
    for (alter, undo, expected) in [
        ("LOGIN", "NOLOGIN", AuditUnfit::Login),
        ("SUPERUSER", "NOSUPERUSER", AuditUnfit::Superuser),
        ("BYPASSRLS", "NOBYPASSRLS", AuditUnfit::BypassRls),
        ("CREATEROLE", "NOCREATEROLE", AuditUnfit::CreateRole),
        ("CREATEDB", "NOCREATEDB", AuditUnfit::CreateDb),
        ("REPLICATION", "NOREPLICATION", AuditUnfit::Replication),
    ] {
        c.owner
            .script(&format!("ALTER ROLE \"{a}\" {alter}"))
            .await?;
        assert_eq!(c.audit(&[], false).await?, unfit(expected), "{alter}");
        c.owner
            .script(&format!("ALTER ROLE \"{a}\" {undo}"))
            .await?;
    }
    let as_control =
        c.t.db()
            .audit_role(&Ident::new(a)?, &Ident::new(a)?, None, &[], false)
            .await?;
    assert_eq!(as_control, unfit(AuditUnfit::IsControl));
    // The application role logs in, which is named first.
    assert_eq!(
        c.check("zn_app", &[], false).await?,
        unfit(AuditUnfit::Login)
    );
    c.owner
        .script(&format!(
            "CREATE TABLE zn_t_owned (id int8); ALTER TABLE zn_t_owned OWNER TO \"{a}\""
        ))
        .await?;
    assert_eq!(
        c.audit(&[], false).await?,
        unfit(AuditUnfit::Owns("relation zn_t_owned".to_owned()))
    );
    c.owner.script("DROP TABLE zn_t_owned").await?;
    let schema = format!("{}_s", c.t.name());
    c.owner
        .script(&format!("CREATE SCHEMA \"{schema}\" AUTHORIZATION \"{a}\""))
        .await?;
    assert_eq!(
        c.audit(&[], false).await?,
        unfit(AuditUnfit::Owns(format!("schema {schema}")))
    );
    c.owner.script(&format!("DROP SCHEMA \"{schema}\"")).await?;
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit);
    Ok(())
}

#[tokio::test]
async fn a_member_of_the_audit_role_refuses_it_by_any_path() -> Result {
    let c = Case::new().await?;
    let name = c.t.name().to_owned();
    let (x, y, sup) = (
        format!("{name}_x"),
        format!("{name}_y"),
        format!("{name}_sup"),
    );
    c.owner
        .script(&format!(
            "CREATE ROLE \"{x}\" NOLOGIN; CREATE ROLE \"{y}\" NOLOGIN; \
             CREATE ROLE \"{sup}\" NOLOGIN SUPERUSER"
        ))
        .await?;
    let result = members(&c, &x, &y, &sup).await;
    c.end(&[&x, &y, &sup]).await?;
    result
}

async fn members(c: &Case, x: &str, y: &str, sup: &str) -> Result {
    let a = &c.audit;
    let member = |r: &str| unfit(AuditUnfit::Member(r.to_owned()));
    for options in [
        "",
        " WITH INHERIT FALSE",
        " WITH SET FALSE",
        " WITH INHERIT FALSE, SET FALSE",
    ] {
        c.owner
            .script(&format!("GRANT \"{a}\" TO \"{x}\"{options}"))
            .await?;
        assert_eq!(c.audit(&[], false).await?, member(x), "{options:?}");
        c.owner
            .script(&format!("REVOKE \"{a}\" FROM \"{x}\""))
            .await?;
    }
    // A superuser member passes; a role through it is a member all the same.
    c.owner
        .script(&format!("GRANT \"{a}\" TO \"{sup}\""))
        .await?;
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit);
    c.owner
        .script(&format!("GRANT \"{sup}\" TO \"{y}\" WITH INHERIT FALSE"))
        .await?;
    assert_eq!(
        c.audit(&[], false).await?,
        member(y),
        "through another role"
    );
    c.owner
        .script(&format!(
            "REVOKE \"{sup}\" FROM \"{y}\"; REVOKE \"{a}\" FROM \"{sup}\""
        ))
        .await?;
    // The audit role a member of another role.
    c.owner.script(&format!("GRANT \"{x}\" TO \"{a}\"")).await?;
    assert_eq!(
        c.audit(&[], false).await?,
        unfit(AuditUnfit::MemberOf(x.to_owned()))
    );
    c.owner
        .script(&format!("REVOKE \"{x}\" FROM \"{a}\""))
        .await?;
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit);
    Ok(())
}

#[tokio::test]
async fn the_exact_rights_pass_and_one_more_refuses() -> Result {
    let c = Case::new().await?;
    let result = rights(&c).await;
    c.end(&[]).await?;
    result
}

async fn rights(c: &Case) -> Result {
    let a = &c.audit;
    c.owner.script(&exact(a)).await?;
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit, "the exact set");
    for (grant, revoke, held) in [
        (
            format!("GRANT DELETE ON zn_tenant TO \"{a}\""),
            format!("REVOKE DELETE ON zn_tenant FROM \"{a}\""),
            "DELETE on zn_tenant",
        ),
        (
            format!("GRANT UPDATE (name) ON zn_tenant TO \"{a}\""),
            format!("REVOKE UPDATE (name) ON zn_tenant FROM \"{a}\""),
            "UPDATE (name) on zn_tenant",
        ),
        (
            format!("GRANT INSERT (status) ON zn_tenant TO \"{a}\""),
            format!("REVOKE INSERT (status) ON zn_tenant FROM \"{a}\""),
            "INSERT (status) on zn_tenant",
        ),
        (
            "GRANT SELECT ON zn_t_items TO PUBLIC".to_owned(),
            "REVOKE SELECT ON zn_t_items FROM PUBLIC".to_owned(),
            "SELECT on zn_t_items",
        ),
        (
            format!("GRANT USAGE ON SEQUENCE zn_tenant__id__seq TO \"{a}\""),
            format!("REVOKE USAGE ON SEQUENCE zn_tenant__id__seq FROM \"{a}\""),
            "USAGE on zn_tenant__id__seq",
        ),
        (
            format!("GRANT DELETE ON zn_audit TO \"{a}\""),
            format!("REVOKE DELETE ON zn_audit FROM \"{a}\""),
            "DELETE on zn_audit",
        ),
        (
            format!("GRANT CREATE ON SCHEMA public TO \"{a}\""),
            format!("REVOKE CREATE ON SCHEMA public FROM \"{a}\""),
            "CREATE on schema public",
        ),
        (
            "CREATE FUNCTION zn_t_def() RETURNS int4 LANGUAGE sql SECURITY DEFINER \
             AS 'SELECT 1'"
                .to_owned(),
            "DROP FUNCTION zn_t_def()".to_owned(),
            "function zn_t_def()",
        ),
        // The objects initdb made: a grant to the role itself is outside the set, no exception.
        (
            format!("GRANT SELECT ON pg_statistic TO \"{a}\""),
            format!("REVOKE SELECT ON pg_statistic FROM \"{a}\""),
            "SELECT on pg_statistic",
        ),
        (
            format!("GRANT SELECT (stanullfrac) ON pg_statistic TO \"{a}\""),
            format!("REVOKE SELECT (stanullfrac) ON pg_statistic FROM \"{a}\""),
            "SELECT (stanullfrac) on pg_statistic",
        ),
        (
            format!("GRANT EXECUTE ON FUNCTION pg_read_file(text) TO \"{a}\""),
            format!("REVOKE EXECUTE ON FUNCTION pg_read_file(text) FROM \"{a}\""),
            "function pg_read_file(text)",
        ),
        (
            format!("GRANT USAGE ON TYPE int4 TO \"{a}\""),
            format!("REVOKE USAGE ON TYPE int4 FROM \"{a}\""),
            "USAGE on type integer",
        ),
        (
            format!("GRANT USAGE ON LANGUAGE plpgsql TO \"{a}\""),
            format!("REVOKE USAGE ON LANGUAGE plpgsql FROM \"{a}\""),
            "USAGE on language plpgsql",
        ),
        (
            format!("GRANT CREATE ON SCHEMA pg_catalog TO \"{a}\""),
            format!("REVOKE CREATE ON SCHEMA pg_catalog FROM \"{a}\""),
            "CREATE on schema pg_catalog",
        ),
    ] {
        c.owner.script(&grant).await?;
        assert_eq!(
            c.audit(&[], false).await?,
            unfit(AuditUnfit::Right(held.to_owned())),
            "{grant}"
        );
        c.owner.script(&revoke).await?;
    }
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit);
    // USAGE on a schema gives nothing by itself, on a system one too.
    c.owner
        .script(&format!("GRANT USAGE ON SCHEMA pg_catalog TO \"{a}\""))
        .await?;
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit, "USAGE");
    c.owner
        .script(&format!("REVOKE USAGE ON SCHEMA pg_catalog FROM \"{a}\""))
        .await?;
    a_shared_catalog_grant(c).await?;
    trial_without_inserting_a_state_column(c).await
}

/// With exactly its set, the role inserts a tenant by its name and sets its trial afterwards (as
/// `zn_tenant_create` with `trial_days` does), and can neither insert a state column nor change a
/// name.
async fn trial_without_inserting_a_state_column(c: &Case) -> Result {
    let a = &c.audit;
    let s = raw(c.t.owner_url()).await?;
    s.batch_execute(&format!("SET ROLE \"{a}\"")).await?;
    let id: i64 = s
        .query_one(
            "INSERT INTO zn_tenant (name) VALUES ('acme') RETURNING id",
            &[],
        )
        .await?
        .get(0);
    let moved = s
        .execute(
            "UPDATE zn_tenant SET status = 'trial', status_at = now(), \
             trial_ends_at = now() + interval '14 days' WHERE id = $1",
            &[&id],
        )
        .await?;
    assert_eq!(moved, 1);
    for refused in [
        "INSERT INTO zn_tenant (name, status) VALUES ('b', 'trial')",
        "UPDATE zn_tenant SET name = 'other'",
        "DELETE FROM zn_tenant",
        "SELECT nextval('zn_tenant__id__seq')",
    ] {
        let code = s
            .batch_execute(refused)
            .await
            .err()
            .and_then(|e| e.code().map(|c| c.code().to_owned()));
        assert_eq!(code.as_deref(), Some("42501"), "{refused}");
    }
    Ok(())
}

#[tokio::test]
async fn a_writer_the_ledger_names_must_be_in_place() -> Result {
    let c = Case::new().await?;
    let other = format!("{}_o", c.t.name());
    c.owner
        .script(&format!("CREATE ROLE \"{other}\" NOLOGIN"))
        .await?;
    let result = writers(&c, &other).await;
    c.end(&[&other]).await?;
    result
}

async fn writers(c: &Case, other: &str) -> Result {
    let a = &c.audit;
    let due = [AUDIT_LOG_MIGRATION];
    let sig = "zn_audit_append(bytea)";
    let missing = AuditRole::Writers(WriterProblem::Missing(sig.to_owned()));
    assert_eq!(c.audit(&due, false).await?, missing);
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit, "not due yet");
    assert_eq!(
        c.audit(&due, true).await?,
        AuditRole::Newer(vec![format!("{sig} (missing)")]),
        "a newer release replaced it"
    );
    c.owner.script(&writer(a)).await?;
    assert_eq!(c.audit(&due, false).await?, AuditRole::Fit);
    assert_eq!(
        c.audit(&[], false).await?,
        AuditRole::Fit,
        "in place before due"
    );
    let unlike = |why: &str| {
        AuditRole::Writers(WriterProblem::Unlike {
            writer: sig.to_owned(),
            why: why.to_owned(),
        })
    };
    let f = "FUNCTION zn_audit_append(bytea)";
    let stranger = format!("{other} may execute it, and is none of its holders");
    for (change, undo, why) in [
        (
            format!("ALTER {f} OWNER TO \"{other}\""),
            format!("ALTER {f} OWNER TO \"{a}\""),
            "another role owns it",
        ),
        (
            format!("GRANT EXECUTE ON {f} TO \"{other}\""),
            format!("REVOKE EXECUTE ON {f} FROM \"{other}\""),
            stranger.as_str(),
        ),
        (
            format!("ALTER {f} SECURITY INVOKER"),
            format!("ALTER {f} SECURITY DEFINER"),
            "it is not SECURITY DEFINER",
        ),
        (
            format!("ALTER {f} SET search_path = public"),
            format!("ALTER {f} SET search_path = pg_catalog, pg_temp"),
            "it runs with another search path",
        ),
        (
            format!("GRANT EXECUTE ON {f} TO PUBLIC"),
            format!("REVOKE EXECUTE ON {f} FROM PUBLIC"),
            "PUBLIC may execute it",
        ),
    ] {
        c.owner.script(&change).await?;
        assert_eq!(c.audit(&due, false).await?, unlike(why), "{change}");
        assert_eq!(
            c.audit(&due, true).await?,
            unlike(why),
            "never tolerated: {change}"
        );
        c.owner.script(&undo).await?;
    }
    // A body replaced in place, by the owner as a migration would, passes.
    c.owner
        .script(
            "CREATE OR REPLACE FUNCTION zn_audit_append(body bytea) RETURNS int8 \
             LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp \
             AS $f$BEGIN RETURN 2; END$f$",
        )
        .await?;
    assert_eq!(c.audit(&due, false).await?, AuditRole::Fit, "a new body");
    for (create, why) in [
        (
            "CREATE FUNCTION zn_audit_append(body bytea) RETURNS int4 LANGUAGE plpgsql \
             SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $f$BEGIN RETURN 1; END$f$",
            "it returns integer, not bigint",
        ),
        (
            "CREATE FUNCTION zn_audit_append(body bytea) RETURNS int8 LANGUAGE sql \
             SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS 'SELECT 1::int8'",
            "it is not plpgsql",
        ),
    ] {
        c.owner
            .script(&format!(
                "DROP {f}; {create}; REVOKE ALL ON {f} FROM PUBLIC; ALTER {f} OWNER TO \"{a}\""
            ))
            .await?;
        assert_eq!(c.audit(&due, false).await?, unlike(why), "{why}");
    }
    c.owner.script(&format!("DROP {f}; {}", writer(a))).await?;
    assert_eq!(c.audit(&due, false).await?, AuditRole::Fit);
    app_writer_holders(c, other).await
}

/// `zn_audit_append`'s holders may execute it: the application role (granted by [`writer`]) and the
/// database owner; the operator role, even once named, may not.
async fn app_writer_holders(c: &Case, other: &str) -> Result {
    let a = &c.audit;
    let due = [AUDIT_LOG_MIGRATION];
    let f = "FUNCTION zn_audit_append(bytea)";
    c.owner
        .script(&format!("GRANT EXECUTE ON {f} TO CURRENT_USER"))
        .await?;
    assert_eq!(
        c.audit(&due, false).await?,
        AuditRole::Fit,
        "the owner may execute it"
    );
    c.owner
        .script(&format!("REVOKE EXECUTE ON {f} FROM CURRENT_USER"))
        .await?;
    let unlike = AuditRole::Writers(WriterProblem::Unlike {
        writer: "zn_audit_append(bytea)".to_owned(),
        why: format!("{other} may execute it, and is none of its holders"),
    });
    c.owner
        .script(&format!("GRANT EXECUTE ON {f} TO \"{other}\""))
        .await?;
    assert_eq!(
        c.check_with(a, Some(other), &due, false).await?,
        unlike,
        "the operator does not hold the application's writer"
    );
    c.owner
        .script(&format!("REVOKE EXECUTE ON {f} FROM \"{other}\""))
        .await?;
    operator_writer(c, other).await
}

/// A writer the operator role holds may be executed by it once a binary names it, and by no role
/// while none does (docs/decisions.md 7.10, L1).
async fn operator_writer(c: &Case, operator: &str) -> Result {
    let a = &c.audit;
    let g = "FUNCTION zn_control_audit_append(bytea[])";
    c.owner
        .script(&format!(
            "CREATE FUNCTION zn_control_audit_append(bodies bytea[]) RETURNS int8 \
             LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, pg_temp \
             AS $f$BEGIN RETURN 1; END$f$; REVOKE ALL ON {g} FROM PUBLIC; \
             GRANT EXECUTE ON {g} TO \"{operator}\", CURRENT_USER; ALTER {g} OWNER TO \"{a}\""
        ))
        .await?;
    let sig = "zn_control_audit_append(bytea[])";
    assert_eq!(
        c.check_with(a, Some(operator), &[], false).await?,
        AuditRole::Fit,
        "the operator and the owner hold it"
    );
    assert_eq!(
        c.audit(&[], false).await?,
        AuditRole::Writers(WriterProblem::Unlike {
            writer: sig.to_owned(),
            why: format!("{operator} may execute it, and is none of its holders"),
        }),
        "no operator role named: no role is that holder"
    );
    assert_eq!(
        c.check_with(a, Some(operator), &[], false).await?,
        AuditRole::Fit
    );
    c.owner
        .script(&format!(
            "GRANT EXECUTE ON {g} TO zn_app; GRANT EXECUTE ON FUNCTION zn_audit_append(bytea) \
             TO \"{operator}\""
        ))
        .await?;
    assert_eq!(
        c.check_with(a, Some(operator), &[], false).await?,
        AuditRole::Writers(WriterProblem::Unlike {
            writer: "zn_audit_append(bytea)".to_owned(),
            why: format!("{operator} may execute it, and is none of its holders"),
        }),
        "each writer's own holders: the first by name"
    );
    c.owner
        .script(&format!(
            "REVOKE EXECUTE ON FUNCTION zn_audit_append(bytea) FROM \"{operator}\""
        ))
        .await?;
    assert_eq!(
        c.check_with(a, Some(operator), &[], false).await?,
        AuditRole::Writers(WriterProblem::Unlike {
            writer: sig.to_owned(),
            why: "zn_app may execute it, and is none of its holders".to_owned(),
        }),
        "the application role does not hold the operator's writer"
    );
    c.owner.script(&format!("DROP {g}")).await?;
    Ok(())
}

#[tokio::test]
async fn another_object_refuses_unless_a_newer_release_added_it() -> Result {
    let c = Case::new().await?;
    let result = others(&c).await;
    c.end(&[]).await?;
    result
}

async fn others(c: &Case) -> Result {
    let a = &c.audit;
    c.owner.script(&writer(a)).await?;
    let next = "FUNCTION zn_t_next(bytea)";
    c.owner
        .script(&format!(
            "CREATE FUNCTION zn_t_next(body bytea) RETURNS int8 LANGUAGE plpgsql \
             SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $f$BEGIN RETURN 1; END$f$; \
             REVOKE ALL ON {next} FROM PUBLIC; ALTER {next} OWNER TO \"{a}\""
        ))
        .await?;
    let due = [AUDIT_LOG_MIGRATION];
    assert_eq!(
        c.audit(&due, false).await?,
        AuditRole::Writers(WriterProblem::Owns("function zn_t_next(bytea)".to_owned())),
        "not newer: refused"
    );
    assert_eq!(
        c.audit(&due, true).await?,
        AuditRole::Newer(vec!["public.zn_t_next(bytea)".to_owned()]),
        "a newer release's writer"
    );
    let (newer, sent) = measure(c.t.db().audit_role(
        &Ident::new(a)?,
        &Ident::new("zn_control")?,
        None,
        &[AUDIT_LOG_MIGRATION.to_owned()],
        true,
    ))
    .await;
    assert!(matches!(newer?, AuditRole::Newer(_)));
    Budget {
        statements: 1,
        round_trips: 1,
    }
    .check("audit_role", sent)?;
    c.owner
        .script(&format!("ALTER {next} SET search_path = public"))
        .await?;
    assert_eq!(
        c.audit(&due, true).await?,
        AuditRole::Writers(WriterProblem::Owns("function zn_t_next(bytea)".to_owned())),
        "another search path is refused again"
    );
    c.owner.script(&format!("DROP {next}")).await?;
    c.owner
        .script(&format!(
            "CREATE TYPE zn_t_kind AS ENUM ('a'); ALTER TYPE zn_t_kind OWNER TO \"{a}\""
        ))
        .await?;
    assert_eq!(
        c.audit(&due, true).await?,
        AuditRole::Writers(WriterProblem::Owns("type zn_t_kind".to_owned())),
        "a type is no definer: never tolerated"
    );
    c.owner.script("DROP TYPE zn_t_kind").await?;
    assert_eq!(c.audit(&due, false).await?, AuditRole::Fit);
    Ok(())
}

/// The database owner may be a member of the audit role (it makes the writers), but the walk over
/// the members never stops at it: a role granted the owner is a member of the audit role all the
/// same, so a chain through the owner cannot hide one.
#[tokio::test]
async fn a_role_through_the_database_owner_is_a_member_all_the_same() -> Result {
    let c = Case::new().await?;
    let name = c.t.name().to_owned();
    let (dbo, x) = (format!("{name}_dbo"), format!("{name}_x"));
    c.owner
        .script(&format!(
            "CREATE ROLE \"{dbo}\" NOLOGIN; CREATE ROLE \"{x}\" NOLOGIN"
        ))
        .await?;
    let before: String = raw(c.t.owner_url())
        .await?
        .query_one(
            "SELECT pg_get_userbyid(datdba)::text FROM pg_database \
             WHERE datname = current_database()",
            &[],
        )
        .await?
        .get(0);
    let result = through_owner(&c, &name, &dbo, &x).await;
    c.owner
        .script(&format!("ALTER DATABASE \"{name}\" OWNER TO \"{before}\""))
        .await?;
    c.end(&[&dbo, &x]).await?;
    result
}

async fn through_owner(c: &Case, db: &str, dbo: &str, x: &str) -> Result {
    let a = &c.audit;
    c.owner
        .script(&format!(
            "ALTER DATABASE \"{db}\" OWNER TO \"{dbo}\"; GRANT \"{a}\" TO \"{dbo}\""
        ))
        .await?;
    assert_eq!(
        c.audit(&[], false).await?,
        AuditRole::Fit,
        "the owner itself is the one member allowed"
    );
    for options in ["", " WITH INHERIT FALSE, SET FALSE"] {
        c.owner
            .script(&format!("GRANT \"{dbo}\" TO \"{x}\"{options}"))
            .await?;
        assert_eq!(
            c.audit(&[], false).await?,
            unfit(AuditUnfit::Member(x.to_owned())),
            "through the owner{options}"
        );
        c.owner
            .script(&format!("REVOKE \"{dbo}\" FROM \"{x}\""))
            .await?;
    }
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit);
    Ok(())
}

/// A shared catalog's rights live in each database's own `pg_class` row (a grant made in another
/// database gives nothing here), so the grant made in this database is the one that counts, and it
/// is read like any grant on an object initdb made.
async fn a_shared_catalog_grant(c: &Case) -> Result {
    let a = &c.audit;
    c.owner
        .script(&format!("GRANT SELECT ON pg_authid TO \"{a}\""))
        .await?;
    let found = c.audit(&[], false).await?;
    c.owner
        .script(&format!("REVOKE SELECT ON pg_authid FROM \"{a}\""))
        .await?;
    assert_eq!(
        found,
        unfit(AuditUnfit::Right("SELECT on pg_authid".to_owned()))
    );
    assert_eq!(c.audit(&[], false).await?, AuditRole::Fit);
    Ok(())
}
