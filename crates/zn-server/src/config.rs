//! Server configuration from environment variables. Every setting has a safe default except the three
//! database URLs and the module path; `Debug` never prints a URL (they may hold passwords).

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::time::Duration;

use zn_sql::Ident;
use zn_sql::ddl::AppRole;

/// `ZN-H430`: a setting is missing or malformed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub var: &'static str,
    pub reason: String,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ZN-H430: {}: {}", self.var, self.reason)
    }
}

impl std::error::Error for ConfigError {}

#[derive(Clone, PartialEq, Eq)]
pub struct Config {
    /// `ZN_LISTEN`: address and port, `127.0.0.1:8080` by default.
    pub listen: SocketAddr,
    /// `ZN_DATABASE_URL`: the application role (no superuser, no `BYPASSRLS`) that serves requests.
    pub database_url: String,
    /// `ZN_ADMIN_DATABASE_URL`: the owner, for framework migrations and module installs (DDL) only.
    pub admin_database_url: String,
    /// `ZN_CONTROL_DATABASE_URL`: the control role, for host lookups, tenants and readiness.
    pub control_database_url: String,
    /// `ZN_CONTROL_ROLE`: the role the control tables are granted to, `zn_control` by default; never
    /// the application role.
    pub control_role: AppRole,
    /// `ZN_APP_ROLE`: the role framework migrations grant table access to, `zn_app` by default.
    pub app_role: AppRole,
    /// `ZN_MODULE_PATH`: folders holding built module folders, `:`-separated (the layout `zn-build`
    /// reads). Startup installs or upgrades what they hold through the install executor.
    pub module_path: Vec<PathBuf>,
    /// `ZN_DB_READERS` (2) and `ZN_DB_WRITERS` (4): connections of the request pool.
    pub readers: usize,
    pub writers: usize,
    /// `ZN_REQUEST_TIMEOUT_MS`: 10 s by default; a request still running then gets `ZN-H419`.
    pub request_timeout: Duration,
    /// `ZN_BODY_LIMIT_BYTES`: 1 MiB by default; a larger body gets `ZN-H413`.
    pub body_limit: usize,
    /// `ZN_TENANT_CACHE_SECONDS`: how long a resolved host is trusted, 30 s by default.
    pub tenant_cache: Duration,
    /// `ZN_LOG`: `error`, `warn`, `info` (default), `debug` or `trace`.
    pub log: String,
    /// `ZN_JOBS`: `on` (default) runs the job worker and schedules in this process, `off` leaves
    /// them to another process.
    pub jobs: bool,
    /// `ZN_JOBS_WRITERS`: connections of the job worker's own pool, 2 by default; it is also the
    /// worker's batch (jobs run concurrently up to this many), and jobs never take the request
    /// pool's connections.
    pub jobs_writers: usize,
    /// `ZN_JOBS_GRACE`: seconds jobs still running at shutdown may take to finish, 10 by default;
    /// those still running then are dropped and run again once their lease runs out.
    pub jobs_grace: Duration,
}

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("listen", &self.listen)
            .field("database_url", &"<set>")
            .field("admin_database_url", &"<set>")
            .field("control_database_url", &"<set>")
            .field("app_role", &self.app_role)
            .field("control_role", &self.control_role)
            .field("module_path", &self.module_path)
            .field("readers", &self.readers)
            .field("writers", &self.writers)
            .field("request_timeout", &self.request_timeout)
            .field("body_limit", &self.body_limit)
            .field("tenant_cache", &self.tenant_cache)
            .field("log", &self.log)
            .field("jobs", &self.jobs)
            .field("jobs_writers", &self.jobs_writers)
            .field("jobs_grace", &self.jobs_grace)
            .finish()
    }
}

fn err(var: &'static str, reason: impl Into<String>) -> ConfigError {
    ConfigError {
        var,
        reason: reason.into(),
    }
}

/// A number from `var`, `default` when unset; must lie in `min..=max`.
fn number(
    get: &impl Fn(&str) -> Option<String>,
    var: &'static str,
    default: u64,
    min: u64,
    max: u64,
) -> Result<u64, ConfigError> {
    let Some(text) = get(var) else {
        return Ok(default);
    };
    match text.trim().parse::<u64>() {
        Ok(n) if (min..=max).contains(&n) => Ok(n),
        _ => Err(err(
            var,
            format!("expected a whole number from {min} to {max}"),
        )),
    }
}

fn usize_of(n: u64, var: &'static str) -> Result<usize, ConfigError> {
    usize::try_from(n).map_err(|_| err(var, "too large for this platform"))
}

impl Config {
    /// Reads the process environment.
    ///
    /// # Errors
    /// `ZN-H430` naming the first bad variable.
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_vars(|k| std::env::var(k).ok())
    }

    /// Reads settings through `get` (the environment, or a map in tests).
    ///
    /// # Errors
    /// `ZN-H430` naming the first bad variable.
    pub fn from_vars(get: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let required = |var: &'static str| {
            get(var)
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| err(var, "is required"))
        };
        let listen = get("ZN_LISTEN")
            .unwrap_or_else(|| "127.0.0.1:8080".to_owned())
            .parse()
            .map_err(|_| {
                err(
                    "ZN_LISTEN",
                    "expected an address and port, e.g. 127.0.0.1:8080",
                )
            })?;
        let role = |var: &'static str, default: &str| {
            let name = get(var).unwrap_or_else(|| default.to_owned());
            Ident::new(&name)
                .map_err(|e| err(var, e.to_string()))
                .and_then(|i| AppRole::new(i).map_err(|e| err(var, e.to_string())))
        };
        let app_role = role("ZN_APP_ROLE", "zn_app")?;
        let control_role = role("ZN_CONTROL_ROLE", "zn_control")?;
        if control_role == app_role {
            return Err(err(
                "ZN_CONTROL_ROLE",
                "must differ from ZN_APP_ROLE: requests must never reach the tenant list",
            ));
        }
        let log = get("ZN_LOG").unwrap_or_else(|| "info".to_owned());
        if !matches!(log.as_str(), "error" | "warn" | "info" | "debug" | "trace") {
            return Err(err("ZN_LOG", "expected error, warn, info, debug or trace"));
        }
        let jobs = match get("ZN_JOBS").as_deref().map(str::trim) {
            None | Some("on") => true,
            Some("off") => false,
            Some(_) => return Err(err("ZN_JOBS", "expected on or off")),
        };
        Ok(Self {
            jobs,
            jobs_writers: usize_of(
                number(&get, "ZN_JOBS_WRITERS", 2, 1, 64)?,
                "ZN_JOBS_WRITERS",
            )?,
            jobs_grace: Duration::from_secs(number(&get, "ZN_JOBS_GRACE", 10, 0, 600)?),
            listen,
            database_url: required("ZN_DATABASE_URL")?,
            admin_database_url: required("ZN_ADMIN_DATABASE_URL")?,
            control_database_url: required("ZN_CONTROL_DATABASE_URL")?,
            app_role,
            control_role,
            module_path: required("ZN_MODULE_PATH")?
                .split(':')
                .filter(|p| !p.trim().is_empty())
                .map(PathBuf::from)
                .collect(),
            readers: usize_of(number(&get, "ZN_DB_READERS", 2, 1, 64)?, "ZN_DB_READERS")?,
            writers: usize_of(number(&get, "ZN_DB_WRITERS", 4, 1, 256)?, "ZN_DB_WRITERS")?,
            request_timeout: Duration::from_millis(number(
                &get,
                "ZN_REQUEST_TIMEOUT_MS",
                10_000,
                100,
                600_000,
            )?),
            body_limit: usize_of(
                number(&get, "ZN_BODY_LIMIT_BYTES", 1 << 20, 1024, 64 << 20)?,
                "ZN_BODY_LIMIT_BYTES",
            )?,
            tenant_cache: Duration::from_secs(number(
                &get,
                "ZN_TENANT_CACHE_SECONDS",
                30,
                0,
                3600,
            )?),
            log,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn with(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let mut vars: HashMap<String, String> = [
            ("ZN_DATABASE_URL", "host=h user=zn_app dbname=url_marker"),
            (
                "ZN_ADMIN_DATABASE_URL",
                "host=h user=owner dbname=url_marker",
            ),
            (
                "ZN_CONTROL_DATABASE_URL",
                "host=h user=zn_control dbname=url_marker",
            ),
            ("ZN_MODULE_PATH", "/srv/modules:/srv/extra"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        for (k, v) in pairs {
            if v.is_empty() {
                vars.remove(*k);
            } else {
                vars.insert((*k).to_owned(), (*v).to_owned());
            }
        }
        Config::from_vars(|k| vars.get(k).cloned())
    }

    #[test]
    fn defaults_apply_and_debug_hides_urls() {
        let c = with(&[]).map_err(|e| e.to_string());
        let Ok(c) = c else {
            panic!("{c:?}");
        };
        assert_eq!(c.listen.to_string(), "127.0.0.1:8080");
        assert_eq!((c.readers, c.writers, c.body_limit), (2, 4, 1 << 20));
        assert_eq!(c.request_timeout, Duration::from_secs(10));
        assert_eq!(c.tenant_cache, Duration::from_secs(30));
        assert_eq!(c.app_role.ident().as_str(), "zn_app");
        assert_eq!(c.control_role.ident().as_str(), "zn_control");
        assert_eq!(c.log, "info");
        assert!(c.jobs, "the worker runs unless switched off");
        assert_eq!((c.jobs_writers, c.jobs_grace), (2, Duration::from_secs(10)));
        assert_eq!(
            c.module_path,
            [PathBuf::from("/srv/modules"), PathBuf::from("/srv/extra")]
        );
        let shown = format!("{c:?}");
        assert!(!shown.contains("url_marker"), "{shown}");
    }

    #[test]
    fn settings_are_read_and_checked() {
        let c = with(&[
            ("ZN_LISTEN", "0.0.0.0:9000"),
            ("ZN_DB_WRITERS", "8"),
            ("ZN_APP_ROLE", "app_role"),
            ("ZN_LOG", "debug"),
            ("ZN_TENANT_CACHE_SECONDS", "0"),
        ])
        .map_err(|e| e.to_string());
        assert_eq!(
            c.map(|c| (c.listen.port(), c.writers, c.log, c.tenant_cache)),
            Ok((9000, 8, "debug".to_owned(), Duration::ZERO))
        );
        let off = with(&[("ZN_JOBS", "off")]).map(|c| c.jobs);
        assert_eq!(off, Ok(false));
        let jobs = with(&[("ZN_JOBS_WRITERS", "3"), ("ZN_JOBS_GRACE", "0")])
            .map(|c| (c.jobs_writers, c.jobs_grace));
        assert_eq!(jobs, Ok((3, Duration::ZERO)));
        let cases = [
            (
                "ZN_DATABASE_URL",
                "",
                "ZN-H430: ZN_DATABASE_URL: is required",
            ),
            (
                "ZN_MODULE_PATH",
                " ",
                "ZN-H430: ZN_MODULE_PATH: is required",
            ),
            (
                "ZN_CONTROL_DATABASE_URL",
                "",
                "ZN-H430: ZN_CONTROL_DATABASE_URL: is required",
            ),
            (
                "ZN_CONTROL_ROLE",
                "zn_app",
                "ZN-H430: ZN_CONTROL_ROLE: must differ",
            ),
            (
                "ZN_CONTROL_ROLE",
                "public",
                "ZN-H430: ZN_CONTROL_ROLE: ZN-S340",
            ),
            ("ZN_LISTEN", "nowhere", "ZN-H430: ZN_LISTEN"),
            ("ZN_DB_READERS", "0", "ZN-H430: ZN_DB_READERS"),
            ("ZN_DB_WRITERS", "x", "ZN-H430: ZN_DB_WRITERS"),
            (
                "ZN_REQUEST_TIMEOUT_MS",
                "5",
                "ZN-H430: ZN_REQUEST_TIMEOUT_MS",
            ),
            ("ZN_APP_ROLE", "public", "ZN-H430: ZN_APP_ROLE: ZN-S340"),
            ("ZN_APP_ROLE", "Bad-Role", "ZN-H430: ZN_APP_ROLE"),
            ("ZN_LOG", "loud", "ZN-H430: ZN_LOG"),
            ("ZN_JOBS", "maybe", "ZN-H430: ZN_JOBS: expected on or off"),
            ("ZN_JOBS_WRITERS", "0", "ZN-H430: ZN_JOBS_WRITERS"),
            ("ZN_JOBS_GRACE", "601", "ZN-H430: ZN_JOBS_GRACE"),
        ];
        for (var, value, expected) in cases {
            let got = with(&[(var, value)]).map(|_| ()).map_err(|e| e.to_string());
            assert!(
                got.as_ref().is_err_and(|e| e.starts_with(expected)),
                "{var}={value}: {got:?}"
            );
        }
    }
}
