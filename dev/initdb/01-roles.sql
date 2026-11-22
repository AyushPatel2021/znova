-- Runs once when the development volume is first created (re-apply by hand on an existing volume).
-- `znova` (from POSTGRES_USER) is the superuser that owns schemas and creates test databases. Superusers
-- bypass row-level security even with FORCE, so the application and every isolation test connect as
-- `zn_app`: no superuser, no BYPASSRLS, cannot create roles or databases. `zn_control`: the server's
-- control connection (host lookups, tenants), granted the control tables and nothing else.
DO $$
BEGIN
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'zn_app') THEN
    CREATE ROLE zn_app LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOINHERIT;
  END IF;
  IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = 'zn_control') THEN
    CREATE ROLE zn_control LOGIN NOSUPERUSER NOBYPASSRLS NOCREATEDB NOCREATEROLE NOINHERIT;
  END IF;
END
$$;
