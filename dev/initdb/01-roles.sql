-- Runs once when the development volume is first created (re-apply by hand on an existing volume).
-- `znova` (from POSTGRES_USER) is the superuser that owns schemas and creates test databases. Superusers
-- bypass row-level security even with FORCE, so the application and every isolation test connect as
-- `zn_app`: no superuser, no BYPASSRLS, cannot create roles or databases. `zn_control`: the server's
-- control connection (host lookups, tenants), granted the control tables and nothing else.
-- `zn_across` (ZN_ACROSS_ROLE): owns the cross-tenant listing functions (docs/decisions.md 7.1); it
-- cannot log in, nobody may SET ROLE to it but the owner, and the server refuses to start (ZN-H497)
-- when it can log in, is a superuser, has BYPASSRLS, is a member of a role, may create in a schema,
-- or the application role is its member. A non-superuser owner needs `GRANT zn_across TO <owner>` to
-- hand the functions over (here the owner is a superuser).
-- `zn_audit` (ZN_AUDIT_ROLE): owns the writer definers such as `zn_audit_append` (docs/decisions.md 7.7
-- "Writer definers"); it cannot log in and the server refuses to start (ZN-H665) when it is unfit or
-- has a member other than the owner and superusers.
DO $$
BEGIN
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'zn_app') THEN
    CREATE ROLE zn_app LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOINHERIT;
  END IF;
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'zn_control') THEN
    CREATE ROLE zn_control LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOINHERIT;
  END IF;
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'zn_across') THEN
    CREATE ROLE zn_across NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOINHERIT;
  END IF;
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'zn_audit') THEN
    CREATE ROLE zn_audit NOLOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOINHERIT;
  END IF;
END
$$;
