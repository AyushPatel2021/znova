//! Typed errors of the `zn` CLI, each with a stable code (`docs/error-codes.md`): its own `ZN-C7xx`
//! codes, and the codes of the libraries it calls (`ZN-M` install, `ZN-S` database, `ZN-H` server,
//! `ZN-A` sign-in), which it passes through unchanged.

use std::fmt;

use zn_auth::AuthError;
use zn_install::InstallError;
use zn_server::StartError;
use zn_server::admission::Refused;
use zn_server::config::ConfigError;
use zn_server::migrate::MigrateError;
use zn_sql::DbError;

/// A failed command.
#[derive(Debug)]
pub enum CliError {
    /// `ZN-C701`: unknown command or option, a missing or extra argument.
    Usage(String),
    /// `ZN-C702`: a folder is not a built module, or a module cannot be read.
    Module(String),
    /// `ZN-C703`: a module a checked module depends on is on no searched folder, or the modules depend
    /// on each other in a cycle.
    Depends(String),
    /// `ZN-C704`: no Node.js of the pinned version, or no SDK, was found.
    Node(String),
    /// `ZN-C705`: a child process could not be started or was ended by a signal.
    Spawn(String),
    /// `ZN-C706`: `zn new` refused: a bad name or a file that exists already.
    Scaffold(String),
    /// `ZN-C707`: `zn tenant create` refused the tenant or its host (taken, or not a host name).
    Tenant(String),
    /// `ZN-C708`: the first user of a tenant could not be created: no module declares the principal,
    /// the role is unknown, or the record API refused a record (its answer is quoted).
    Bootstrap(String),
    /// `ZN-C709`: the logic tests could not be built or loaded into the engine.
    Tests(String),
    /// `ZN-C710`: writing the output or a file failed.
    Io(String),
    /// The configuration from the environment, with its own `ZN-H430`.
    Config(ConfigError),
    /// Framework migrations, with their own `ZN-H431`.
    Migrate(MigrateError),
    /// The install executor, with its own `ZN-M` code.
    Install(InstallError),
    /// A database error, with its own `ZN-S` code.
    Db(DbError),
    /// The server's start, with its own `ZN-H` code.
    Start(StartError),
    /// Sign-in machinery, with its own `ZN-A` code.
    Auth(AuthError),
    /// The tenant is not admitted on any channel, with the server's own code (`ZN-H426`, held).
    Refused(Refused),
    /// `ZN-C711`: a text `zn` writes into an audit record (the operator `$USER`, a release reason)
    /// holds a control or invisible character.
    Control(String),
    /// `ZN-C720`: a command that changes the schema or a tenant's install state (`zn migrate`, `zn
    /// plan`, `zn tenant create`, `zn tenant release`) runs without `ZN_ADMIN_DATABASE_URL`, the
    /// database owner; the server no longer needs it, these do (docs/decisions.md section 5).
    Owner(String),
    /// A partition setting or step, with its own `ZN-M15x` code (docs/decisions.md 7.7).
    Partitions(zn_sql::partition::PartitionError),
    /// `ZN-C721`: `zn maintain` stopped at a failed partition step (the partition error is named);
    /// the steps before it stay done.
    Maintain(String),
    /// Stored secrets, with their own `ZN-G` code (`zn secret`; docs/decisions.md 7.6).
    Secret(zn_secret::SecretError),
    /// `ZN-G880`: `zn secret set` refused an operator record (`$USER on <host name>`) longer than
    /// the stored secret's `set_by` keeps, before anything connects (rule 18: never cut).
    Operator(String),
    /// The audit log (an anchor line, a setting, a chain that cannot be read), with its own
    /// `ZN-A5xx` code (docs/decisions.md 7.7).
    Audit(zn_sql::audit::AuditError),
    /// `ZN-C722`: `zn audit verify` found a tenant's chain broken, without a head or unreadable
    /// (each tenant reported on stdout above it).
    Unverified(String),
    /// `ZN-C723`: `zn maintain` could not write every tenant's audit anchor (the partition steps
    /// reported stay done).
    Anchors(String),
    /// The requeue of dead jobs, with its own `ZN-J84x` code (`zn jobs requeue`; docs/decisions.md
    /// 2.3 "Requeue of a dead job").
    Requeue(zn_jobs::RequeueError),
}

impl CliError {
    /// The stable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Usage(_) => "ZN-C701",
            Self::Module(_) => "ZN-C702",
            Self::Depends(_) => "ZN-C703",
            Self::Node(_) => "ZN-C704",
            Self::Spawn(_) => "ZN-C705",
            Self::Scaffold(_) => "ZN-C706",
            Self::Tenant(_) => "ZN-C707",
            Self::Bootstrap(_) => "ZN-C708",
            Self::Tests(_) => "ZN-C709",
            Self::Io(_) => "ZN-C710",
            Self::Config(_) => "ZN-H430",
            Self::Migrate(e) => e.code(),
            Self::Install(e) => e.code(),
            Self::Db(e) => e.code(),
            Self::Start(e) => start_code(e),
            Self::Auth(e) => e.code(),
            Self::Refused(e) => e.code(),
            Self::Control(_) => "ZN-C711",
            Self::Owner(_) => "ZN-C720",
            Self::Partitions(e) => e.code(),
            Self::Maintain(_) => "ZN-C721",
            Self::Secret(e) => e.code(),
            Self::Operator(_) => "ZN-G880",
            Self::Audit(e) => e.code(),
            Self::Unverified(_) => "ZN-C722",
            Self::Anchors(_) => "ZN-C723",
            Self::Requeue(e) => e.code(),
        }
    }

    /// The exit status: 2 for a usage error, 1 for everything else.
    #[must_use]
    pub fn status(&self) -> u8 {
        if matches!(self, Self::Usage(_)) { 2 } else { 1 }
    }

    /// `ZN-C710` for `e` on `path`, naming the path.
    #[must_use]
    pub fn io(path: &std::path::Path, e: &std::io::Error) -> Self {
        Self::Io(format!("{}: {e}", path.display()))
    }
}

/// The code of a server start failure (its text starts with it too).
fn start_code(e: &StartError) -> &'static str {
    match e {
        StartError::Config(_) => "ZN-H430",
        StartError::Migrate(e) => e.code(),
        StartError::Manifests(_) => "ZN-H432",
        StartError::Serve(_) => "ZN-H433",
        StartError::Exposed { .. } => "ZN-H434",
        StartError::PoolRole(_) => "ZN-H435",
        StartError::DevBuild(_) => "ZN-H436",
        StartError::Logic(_) => "ZN-H437",
        StartError::Jobs(_) => "ZN-H440",
        StartError::Auth(e) => e.code(),
        StartError::Install(e) => e.code(),
        StartError::Db(e) => e.code(),
        StartError::AllHeld { .. } => "ZN-H439",
        StartError::Across { .. } => "ZN-H497",
        StartError::Secret(e) => e.code(),
        StartError::Suspended(_) => "ZN-H512",
        StartError::ControlRole(_) => "ZN-H520",
        StartError::AppendOnly { .. } => "ZN-H521",
        StartError::TenantTruncate { .. } => "ZN-H522",
        StartError::Trigger { .. } => "ZN-H523",
        StartError::DefaultGrant { .. } => "ZN-H524",
        StartError::Audit { .. } => "ZN-H665",
        StartError::Writers { .. } => "ZN-H666",
        StartError::Egress(e) => e.code(),
    }
}

impl fmt::Display for CliError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(m)
            | Self::Module(m)
            | Self::Depends(m)
            | Self::Node(m)
            | Self::Spawn(m)
            | Self::Scaffold(m)
            | Self::Tenant(m)
            | Self::Bootstrap(m)
            | Self::Tests(m)
            | Self::Io(m)
            | Self::Control(m)
            | Self::Owner(m)
            | Self::Maintain(m)
            | Self::Unverified(m)
            | Self::Anchors(m)
            | Self::Operator(m) => write!(f, "{}: {m}", self.code()),
            Self::Partitions(e) => e.fmt(f),
            // These carry their own code in their text.
            Self::Config(e) => e.fmt(f),
            Self::Migrate(e) => e.fmt(f),
            Self::Install(e) => e.fmt(f),
            Self::Db(e) => e.fmt(f),
            Self::Start(e) => e.fmt(f),
            Self::Auth(e) => e.fmt(f),
            Self::Refused(e) => e.fmt(f),
            Self::Secret(e) => e.fmt(f),
            Self::Audit(e) => e.fmt(f),
            Self::Requeue(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for CliError {}

impl From<zn_sql::partition::PartitionError> for CliError {
    fn from(e: zn_sql::partition::PartitionError) -> Self {
        Self::Partitions(e)
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

impl From<InstallError> for CliError {
    fn from(e: InstallError) -> Self {
        Self::Install(e)
    }
}

impl From<DbError> for CliError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<MigrateError> for CliError {
    fn from(e: MigrateError) -> Self {
        Self::Migrate(e)
    }
}

impl From<ConfigError> for CliError {
    fn from(e: ConfigError) -> Self {
        Self::Config(e)
    }
}

impl From<StartError> for CliError {
    fn from(e: StartError) -> Self {
        Self::Start(e)
    }
}

impl From<AuthError> for CliError {
    fn from(e: AuthError) -> Self {
        Self::Auth(e)
    }
}

impl From<Refused> for CliError {
    fn from(e: Refused) -> Self {
        Self::Refused(e)
    }
}

impl From<zn_sql::audit::AuditError> for CliError {
    fn from(e: zn_sql::audit::AuditError) -> Self {
        Self::Audit(e)
    }
}

impl From<zn_secret::SecretError> for CliError {
    fn from(e: zn_secret::SecretError) -> Self {
        Self::Secret(e)
    }
}

impl From<zn_jobs::RequeueError> for CliError {
    fn from(e: zn_jobs::RequeueError) -> Self {
        Self::Requeue(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_errors_carry_their_code_and_status() {
        let cases = [
            (CliError::Usage("x".into()), "ZN-C701", 2),
            (CliError::Module("x".into()), "ZN-C702", 1),
            (CliError::Depends("x".into()), "ZN-C703", 1),
            (CliError::Node("x".into()), "ZN-C704", 1),
            (CliError::Spawn("x".into()), "ZN-C705", 1),
            (CliError::Scaffold("x".into()), "ZN-C706", 1),
            (CliError::Tenant("x".into()), "ZN-C707", 1),
            (CliError::Bootstrap("x".into()), "ZN-C708", 1),
            (CliError::Tests("x".into()), "ZN-C709", 1),
            (CliError::Io("x".into()), "ZN-C710", 1),
            (CliError::Control("x".into()), "ZN-C711", 1),
            (CliError::Owner("x".into()), "ZN-C720", 1),
            (CliError::Maintain("x".into()), "ZN-C721", 1),
            (CliError::Unverified("x".into()), "ZN-C722", 1),
            (CliError::Anchors("x".into()), "ZN-C723", 1),
            (CliError::Operator("x".into()), "ZN-G880", 1),
        ];
        for (e, code, status) in cases {
            assert_eq!((e.code(), e.status()), (code, status));
            assert_eq!(e.to_string(), format!("{code}: x"));
        }
    }

    #[test]
    fn wrapped_errors_keep_their_own_code() {
        let e = CliError::from(DbError::Connect("down".into()));
        assert_eq!(e.code(), "ZN-S320");
        assert!(e.to_string().contains("down"));
        let e = CliError::from(zn_sql::audit::AuditError::MissingHead);
        assert_eq!((e.code(), e.status()), ("ZN-A561", 1));
        assert!(
            e.to_string()
                .starts_with("ZN-A561: the tenant has no audit head")
        );
        let e = CliError::from(InstallError::Unfinished { release: 3 });
        assert_eq!(e.code(), "ZN-M086");
        let e = CliError::from(zn_sql::partition::PartitionError::Ahead { given: "x".into() });
        assert_eq!(e.code(), "ZN-M150");
        assert!(e.to_string().starts_with("ZN-M150: ZN_PARTITIONS_AHEAD"));
        let e = CliError::from(MigrateError::Build("x".into()));
        assert_eq!(e.code(), "ZN-H431");
        assert!(e.to_string().starts_with("ZN-H431"));
        let e = CliError::from(std::io::Error::other("closed"));
        assert_eq!(e.code(), "ZN-C710");
        let e = CliError::from(AuthError::NotSignedIn);
        assert_eq!(e.code(), "ZN-A502");
        let e = CliError::from(ConfigError {
            var: "ZN_DATABASE_URL",
            reason: "is required".into(),
        });
        assert_eq!(e.code(), "ZN-H430");
        let e = CliError::from(Refused::Held(zn_install::Hold {
            tenant: zn_sql::query::TenantId(4),
            code: "ZN-M090".into(),
            message: "m".into(),
        }));
        assert_eq!(e.code(), "ZN-H426");
        assert!(
            e.to_string().starts_with("ZN-H426: tenant 4 is held"),
            "{e}"
        );
        for (start, code) in [
            (StartError::Serve("x".into()), "ZN-H433"),
            (StartError::Manifests("x".into()), "ZN-H432"),
            (
                StartError::Exposed {
                    role: "x".into(),
                    object: "view v".into(),
                },
                "ZN-H434",
            ),
            (StartError::PoolRole("x".into()), "ZN-H435"),
            (StartError::ControlRole("x".into()), "ZN-H520"),
            (StartError::DevBuild(vec!["m".into()]), "ZN-H436"),
            (StartError::Logic("x".into()), "ZN-H437"),
            (
                StartError::AllHeld {
                    tenants: 2,
                    codes: vec!["ZN-M090".into()],
                },
                "ZN-H439",
            ),
            (StartError::Db(DbError::Connect("x".into())), "ZN-S320"),
            (StartError::Auth(AuthError::NotSignedIn), "ZN-A502"),
            (
                StartError::Install(InstallError::Unfinished { release: 1 }),
                "ZN-M086",
            ),
            (
                StartError::Migrate(MigrateError::Build("x".into())),
                "ZN-H431",
            ),
            (
                StartError::Config(ConfigError {
                    var: "ZN_LOG",
                    reason: "x".into(),
                }),
                "ZN-H430",
            ),
            (
                StartError::Across {
                    role: "zn_across".into(),
                    why: "it can log in".into(),
                },
                "ZN-H497",
            ),
            (
                StartError::Secret(zn_secret::SecretError::KeyFileMode {
                    path: "/k".into(),
                    mode: 0o644,
                }),
                "ZN-G844",
            ),
            (
                StartError::Suspended(zn_server::suspended::Failed::Timeout(
                    std::time::Duration::from_secs(5),
                )),
                "ZN-H512",
            ),
        ] {
            let e = CliError::from(start);
            assert_eq!(e.code(), code);
            assert!(e.to_string().starts_with(code), "{e}");
        }
    }

    /// The start's refusals of a role that may change an append-only table (`ZN-H521`) or truncate a
    /// tenant table (`ZN-H522`), of one holding `TRIGGER` on a table (`ZN-H523`), and of one a default
    /// privilege would give such a right on a later table (`ZN-H524`), keep their codes through the CLI.
    #[test]
    fn append_only_and_truncate_refusals_keep_their_codes() {
        for (start, code) in [
            (
                StartError::AppendOnly {
                    setting: "ZN_APP_ROLE",
                    role: "zn_app".into(),
                    table: "zn_tenant_key".into(),
                },
                "ZN-H521",
            ),
            (
                StartError::TenantTruncate {
                    role: "zn_app".into(),
                    table: "orders".into(),
                },
                "ZN-H522",
            ),
            (
                StartError::Trigger {
                    setting: "ZN_CONTROL_ROLE",
                    role: "zn_control".into(),
                    table: "zn_secret_check".into(),
                },
                "ZN-H523",
            ),
            (
                StartError::DefaultGrant {
                    setting: "ZN_APP_ROLE",
                    role: "zn_app".into(),
                    revoke: "x".into(),
                },
                "ZN-H524",
            ),
            (
                StartError::Audit {
                    role: "zn_audit".into(),
                    why: "x".into(),
                },
                "ZN-H665",
            ),
            (
                StartError::Writers {
                    role: "zn_audit".into(),
                    why: "x".into(),
                },
                "ZN-H666",
            ),
        ] {
            let e = CliError::from(start);
            assert_eq!(e.code(), code);
            assert!(e.to_string().starts_with(code), "{e}");
        }
    }
}
