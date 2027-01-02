//! Help text of every command (`zn help`, `zn <command> --help`). `docs/structure.md` section 7 lists
//! the same commands; change both together.

/// `zn` without a command, `zn help`, `zn --help`.
pub const MAIN: &str = "\
zn: the znova command line

Usage: zn <command> [arguments] [options]

Modules
  new module <name> [--depends a,b]   scaffold a module folder (module.ts, models/)
  new model <module>:<entity>         a model file and its logic test stub
  build [dir...] [zn-build options]   build modules with the SDK's zn-build (manifest, logic, lockfile)
  check [dir...] [--json]             zn check, plus the logic bundle loaded in the real engine
  test [dir] [--json]                 the module's logic tests, run in the real engine on its bundle

Database
  plan [--json]                       what migrate would change, with risk levels and the plan SHA-256
  migrate [--confirm-risk SHA] [--contract] [--downgrade] [--mark-dev] [--page-rows N]
          [--all-tenants] [--compute-ms N] [--page-budget-ms N] [--lock-wait-ms N]
          [--cascade-wait-ms N] [--json]
                                      framework migrations, then install or upgrade the modules
  tenant create <name> --host <host> --admin <login>
                                      a tenant, its host, its modules and its first administrator
  tenant token <host> --admin <login> --reset-password
                                      a new sign-in token for an administrator who lost theirs
  tenant release <host> --reason <text>
                                      release the tenant's install hold (audited), so a fixed
                                      release can reach it
  serve                               run the HTTP server
  maintain                            partitions made ahead and dropped past their retention
                                      (schedule it: a CronJob, a systemd timer)

Secrets
  secret keygen <path>                write a new master key file (ZN_KEY_FILE)
  secret set <host> <name> --origins O,.. --uses U,..
                                      store a tenant secret; the value comes on stdin
  secret list <host> [--after NAME] [--limit N] [--json]
                                      a page of the tenant's secrets, never their values
  secret delete <host> <name>         delete a tenant secret

Audit
  audit verify [--tenant <host>] [--anchor <line> | --anchors <file>]
                                      check every tenant's hash-chained audit log, or one, and
                                      that it passes through an anchor zn maintain wrote

Passwords
  passwords build --from <dir|file> --out <file> [--min-count N] [--shard-entries N]
                                      build the breached-password list (ZN_BREACHED_FILE)
  passwords check <file>              verify a breached-password list and print its count and age

Jobs
  jobs requeue <host> (--id N | --kind K [--after N]) [--dry-run] [--json]
                                      make dead jobs of the tenant ready again (audited per page)

Run `zn <command> --help` for the options of one command.
Database commands read ZN_DATABASE_URL, ZN_CONTROL_DATABASE_URL and ZN_MODULE_PATH, and the
optional settings of zn-server, from the environment; serve also ZN_BREACHED_FILE (a list or off,
ZN-A623 unset); migrate, plan, tenant create, tenant
release and maintain also ZN_ADMIN_DATABASE_URL, the database owner (ZN-C720 without it), which serve refuses
unless ZN_MIGRATE_ON_START=on (ZN-H503).
";

pub const NEW: &str = "\
zn new module <name> [--depends a,b] [--dir <parent>]
zn new model <module>:<entity> [--dir <module folder>]

new module: creates <parent>/<name>/ (the current folder by default) with module.ts declaring the
  module (version 0.1.0, the dependencies given) and an empty models/ folder. Build it with zn build
  once it has a model; zn-build writes schema.lock.json and dist/.
new model: creates models/<entity>.ts (model(\"<module>:<entity>\") with a required name field)
  and tests/models/<entity>.test.ts (a test stub zn test and node:test both run) in the module
  folder: --dir, else ./<module> when it exists, else the current folder when its module.ts is <module>.

Names are snake_case (a lowercase letter, then lowercase letters, digits and single underscores).
Nothing is overwritten: an existing file stops the command (ZN-C706).
";

pub const BUILD: &str = "\
zn build [dir...] [zn-build options]

Builds the module in dir (the current folder by default) with the SDK's compiler, zn-build:
dist/manifest.json, dist/logic.js and schema.lock.json. Several folders build in one run, in
dependency order (ZN-M120 for a folder or module twice or a cycle, ZN-M121 for a dependency neither
given nor built on the module path). Every argument after the first dir goes to zn-build unchanged:
  --rename A=B      keep a field's or model's stable id under a new name (crm:lead.fee=amount)
  --retire K        retire a model or field softly
  --frozen          fail instead of changing schema.lock.json (CI)
  --rebuild         build every module, also those the build cache would reuse
  --module-path D   where the dependencies and owners of extended models are (relative to each
                    module folder)

A module whose inputs are all as at its last build (its folder but dist/, the SDK, Node, the limits,
and the built files of the modules it reads), and whose files are what that build wrote, is not
evaluated again and prints \"unchanged\" instead of \"wrote\". The record of the last build lives
outside the repository in ZN_BUILD_CACHE (default $XDG_CACHE_HOME/znova/zn-build, else
~/.cache/znova/zn-build; off for none; an absolute path); a problem with it is the warning ZN-M123
and the module is built. Its compile/ folder holds Node's compile cache of the SDK sources, which
the sandbox only reads.

The SDK is the one next to zn (above the zn binary, or the repository zn was built in:
packages/sdk, or node_modules/@znova/sdk), never one in the module folder. Runs Node.js of the
version pinned in the .nvmrc above the SDK: ZN_NODE when set, else `node` on PATH when it is that
version, else $NVM_DIR/versions/node/v<version>/bin/node ($NVM_DIR defaults to ~/.nvm). Node.js
sees only PATH, HOME, NVM_DIR, ZN_NODE, ZN_LOG, ZN_MODULE_PATH, TMPDIR, XDG_CACHE_HOME, zn-build's
limits on each definition, ZN_BUILD_DEFINITION_DEPTH (default 64 levels, at most 1000) and
ZN_BUILD_DEFINITION_NODES (default 100000 values), and its own settings: ZN_BUILD_SANDBOXES
(sandboxes at once, default the processors, at most 4; 1 to 64), ZN_BUILD_CHECK_BATCH_FOLDERS
(default 16, 1 to 64), ZN_BUILD_CHECK_BATCH_BYTES (default 33554432, 1 to 268435456),
ZN_BUILD_COPY_BYTES (definitions per module folder, default 33554432, 1 to 1073741824; data/ and
demo/ are not copied or counted), ZN_BUILD_SANDBOX_MS (default 60000, 1000 to 3600000),
ZN_BUILD_SANDBOX_HEAP_MB (default 256, 64 to 4096), ZN_BUILD_RESULT_BYTES (default 16777216,
1048576 to 268435456), ZN_BUILD_CHECK_MS (the parser's time per folder, default 30000, 1000 to
3600000), ZN_BUILD_CHECK_REQUEST_MS (its wait for each compiler answer, default 10000, 100 to
3600000), ZN_BUILD_VIEW_MS (Vue's parse of one view file, default 10000, 100 to 3600000),
ZN_BUILD_VIEW_HEAP_MB (that parse's heap, default 256, 64 to 4096), ZN_BUILD_DATA_ROWS (rows per
request of the data check's logic constraints, default 10000, 1 to 10000000), ZN_BUILD_DATA_BYTES
(bytes of values per such request, default 8388608, 1 to 268435456), ZN_BUILD_CHECK_MEMORY_MB (the
memory the parser and its compiler may use, each, in MiB, default 5120, 1024 to 132096; batches are
cut to fit under it, and a folder that needs more on its own is ZN-M036; the host needs about twice
it free), ZN_BUILD_CHECK_FILE_MS (the time each source file adds to the parser's time and to its wait
for the syntax trees, default 20, 0 to 60000), ZN_BUILD_CHECK_MB_MS (the time each MB of source adds
to both and, per MB of that file, to each file's request, default 15000, 0 to 3600000),
ZN_BUILD_CHECK_ANSWER_BYTES (the base of the parser's answer per folder, default 4194304, 0 to
1073741824, 0 for the folder's share alone; each folder adds 1024 per file and 32 per byte of its file
names and source, up to V8's longest string, about 512 MiB, for one answer) and ZN_BUILD_CACHE (a
value out of range is ZN-M122). Exits with zn-build's status.

After the build, zn-build checks the shipped records of each folder (data/*.json, demo/*.json)
against its manifest without a database: file layout, fields and values, keys and references,
unique and logic constraints (the logic ones in sandboxes, a module's rows over as many requests as
they take). Each finding is one \"zn-build: <file>: <problem>\" line on stderr, and any finding
makes the exit status 1. Install checks the same again (ZN-M088).

zn-build's output passes through: its warnings (ZN-M111, a get compute that is only decimal
arithmetic and could be a formula that runs in SQL) on stderr; they change neither the manifest
nor the exit status.
";

pub const CHECK: &str = "\
zn check [dir...] [--json]

Checks the built modules in each dir (the current folder by default) as one installation, together
with the modules they depend on, found in each dir's parent folder and then on ZN_MODULE_PATH:
  - zn check of the engine over every manifest (codes ZN-E, ZN-F);
  - the logic bundle: its SHA-256 against the manifest, compiled and loaded in QuickJS (the engine
    logic runs in; the build evaluated it in V8 only), its exports against the manifest (ZN-M072 to
    ZN-M075).
Every finding has a code, a severity, the file and line it points at (the TypeScript source when it
can be found, else dist/manifest.json), the manifest pointer, the message and a fix.
--json prints one JSON array of findings instead of text.
Exits 1 when any finding is an error, 0 otherwise (warnings only).
";

pub const TEST: &str = "\
zn test [dir] [--json]

Runs the tests of the built module in dir (the current folder by default): tests/lib/*.test.ts,
tests/models/*.test.ts and tests/logic/*.test.ts, inside QuickJS, the engine production runs logic
in, against the module's built bundle (dist/logic.js; rebuild with zn build first). The SDK turns the
tests into one engine module (types stripped, line and column kept); they import node:test (test,
describe, it), node:assert/strict, SDK libraries (@znova/sdk/decimal, @znova/sdk/date,
@znova/sdk/testing), and what any models/, lib/ or logic/ file exports (../../models/<entity>.ts,
../../lib/<file>.ts). Failures show the test file and line.
tests/ mirrors the module folder: the test of <path>.ts is tests/<path>.test.ts. The tests of other
folders need files the bundle does not hold, so they run under node --test only and are listed after
the results. A test outside tests/, a folder of tests/ that mirrors none and a file there that is not
a *.test.ts are refused (ZN-C709).
--json prints {module, passed, failed, skipped, tests: [{file, name, ok, skip, message, at}],
node: [file]} (message and at are null when there is none; node: the files only node --test runs).
Node.js and the SDK are found as for zn build.
The compile limits come from ZN_LOGIC_COMPILE_MS, ZN_LOGIC_COMPILE_SLOTS and ZN_LOGIC_COMPILE_BYTES
(docs/structure.md section 7); a value outside its range refuses with ZN-H430 before any module is
read.
Exits 1 when a test fails.
";

pub const PLAN: &str = "\
zn plan [--json]

Shows what zn migrate would do to the database, changing nothing: the framework migrations still to
apply, then the schema plan from the installed modules to the ones on ZN_MODULE_PATH, step by step
with its risk (R0 metadata only, R1 scans or index builds; R2 and R3 need a human), the phase
(expand now, contract at the next release), the warnings and the plan's SHA-256, which
zn migrate --confirm-risk takes when the risk is above R1.
A release whose contract is still pending is shown first, with the steps the next release or zn
migrate --contract runs: as it recorded them, or planned again, with the reason; or why no run of
this zn can run them. --json: pending_contract {release, steps, planned_again, refused}, null when
none is pending.
When an install migration is still to apply on a database that has releases, what is installed and
the pending contract are unknown until zn migrate has applied it: no plan then. --json: unknown
holds the reason (null otherwise), and every other key but framework_pending, framework_unknown,
refused and downgrade_refused is null.
On a database a newer zn migrated, the framework migrations this zn does not know come first
(--json: framework_unknown). When zn migrate without a flag would plan nothing because the modules
serve as they are, that is said instead of a plan (--json: serves, installed or release_before);
when it would refuse, its refusal comes before the plan --downgrade starts from (--json: refused).
When --downgrade is refused too, that is said and no plan is shown (--json: downgrade_refused, and
steps is empty).
Reads the configuration zn migrate reads (ZN_DATABASE_URL, ZN_ADMIN_DATABASE_URL,
ZN_CONTROL_DATABASE_URL, ZN_MODULE_PATH): the migration ledger over ZN_ADMIN_DATABASE_URL, the
installed release over ZN_DATABASE_URL. Writes nothing.
";

pub const MIGRATE: &str = "\
zn migrate [--confirm-risk <plan sha256>] [--contract] [--downgrade] [--mark-dev] [--page-rows N]
           [--all-tenants] [--compute-ms N] [--page-budget-ms N] [--lock-wait-ms N]
           [--cascade-wait-ms N] [--json]

The production runner (a Kubernetes Job before the rollout): applies the framework migrations, then
installs or upgrades the modules on ZN_MODULE_PATH for every tenant through the install executor.
Servers do not migrate (unless ZN_MIGRATE_ON_START=on): they wait, not ready with ZN-H495, until
this ran. Needs ZN_ADMIN_DATABASE_URL, the database owner (ZN-C720 without it):
  --json              print one object at the end instead of the lines: {framework_applied,
                      dev_flagged, older, one_behind, framework_unknown, release, steps_planned,
                      steps_ran, contracted, tenants, held, holds, skipped, cascade_waited_ms,
                      cascade_refused, statements, round_trips}; the last two count every
                      statement and round trip of the whole run (the upgrade gate compares them)
  --confirm-risk SHA  approve exactly the plan with this SHA-256 (from zn plan) when its risk is
                      above R1
  --contract          also run the contract steps now (no older release is still serving): after
                      it, servers of the release before cannot start on this database any more
                      (said before it runs, on stderr with --json); refused with ZN-M091, nothing
                      changed, while a tenant of the run has a delete job checking or deleting its
                      records, and with ZN-M114 on a database a newer zn migrated
  --downgrade         accept a target that removes installed modules or lowers their version. The
                      release directly before the installed one still only serves, nothing planned:
                      to go back to it for good, run zn migrate --contract with the installed
                      release and its zn first, then this
  --mark-dev          flag the database as a dev database first, the only kind a dev build (files
                      switched off in module.ts) is applied to; never do this in production
  --page-rows N       rows per recompute page for this run, 1 to 10000 (default
                      ZN_INSTALL_PAGE_ROWS, else 2000; out of range is ZN-M110, and the variable
                      is checked even when this overrides it): one transaction per page, each
                      holding its rows locked until it commits (ZN_INSTALL_PAGE_LOCK_MS, 500 or
                      a quarter of ZN_DB_LOCK_TIMEOUT_MS if shorter, is how long a page waits for
                      a row another transaction holds; ZN-M112). A user's edit of a locked row
                      waits that plus the page's compute and write, so pages near 10000 rows
                      can make it answer 409 after ZN_DB_LOCK_TIMEOUT_MS (2000)
  --all-tenants       move every tenant, also the ones already up to date (their last finished
                      target is this one): after an older binary or a restore wrote install
                      state, or to repair records changed by hand
  --lock-wait-ms N    how long to wait for the framework migration lock another process holds,
                      1000 to 86400000 ms (default ZN_MIGRATION_LOCK_WAIT_MS, else 600000; out of
                      range is ZN-S396, and the variable is checked even when this overrides it):
                      past it the run stops with ZN-S395 instead of waiting on
  --cascade-wait-ms N how long to wait for delete jobs too big for one request, per wait point, 0 to
                      86400000 ms (default ZN_INSTALL_CASCADE_WAIT_MS, else 900000; 0 refuses at
                      once; out of range is ZN-M102, and the variable is checked even when this
                      overrides it):
                      a plan adding a foreign key into a table a live delete job may delete from
                      waits for the job, refusing new ones meanwhile, and a tenant's data steps
                      wait for its jobs checking or deleting records; past it the run stops with
                      ZN-M096, naming the tenants (a held tenant's job that deleted nothing yet is
                      refused instead, and one past that point stops the run at once); a tenant
                      whose jobs are checking or deleting is passed over and tried again after the
                      others, in one wait for the run; every contract waits for a job moving into
                      its checking phase; the pending release's contract that a run of a new
                      target runs first also waits, up to this limit, while a tenant of the run
                      has a job checking or deleting its records; past it, or at once for
                      --contract or when every job found is blocked, the run stops with ZN-M091;
                      the time waited and the jobs refused are printed, and in --json as
                      cascade_waited_ms and cascade_refused (a refusal's text says the time
                      waited)
  --compute-ms N      how long one recompute page's compute call may run for this run, 1 to 30000
                      ms (default ZN_INSTALL_COMPUTE_MS, else 1000; out of range is ZN-M131, and
                      the variable is checked even when this overrides it): a page past it is
                      tried again at half its rows, a page of one row gets one more try, and a
                      row still past it holds its tenant (ZN-M130); a call out of its memory
                      limit (ZN-L602) is treated the same way
  --page-budget-ms N  how long one recompute page may hold its rows locked, from its read to its
                      commit, for this run, 1 to 60000 ms (default ZN_INSTALL_PAGE_BUDGET_MS,
                      else 500 or a quarter of ZN_DB_LOCK_TIMEOUT_MS if shorter; out of range is
                      ZN-M145, and the variable is checked even when this overrides it): a page
                      past it keeps what it did and the pages after it take half its rows,
                      doubling back after four pages within half of it, so once the pages fit
                      the budget a user's edit of a row a page holds stays inside
                      ZN_DB_LOCK_TIMEOUT_MS; each statement of a page of more than one row
                      stops at the page lock wait plus this (below ZN_DB_LOCK_TIMEOUT_MS), and
                      the page is then tried at half its rows
Until its contract runs, a release keeps the one before it servable: those modules plan nothing here
and serve. Modules older than that are refused (ZN-M085). On a database a newer zn migrated, this zn
serves the installed modules and the release before them, plans nothing for either and names the
framework migrations it does not know; other modules are refused (ZN-M114) unless --downgrade, which
needs the pending contract run by the newer zn first, never contracts and keeps the path indexes it
does not know; framework migrations of its own still to apply are refused too.
Prints the release recorded, the steps run and what each tenant's data steps did (with its recompute
pages: how many, the longest page and compute call, the lock retries, the halvings of a page whose
compute ran past the logic deadline or memory limit, the second tries of a page of one row, the
pages over the page budget, the times the rows grew back and the pages cancelled by their statement
bound, and the settle pages of its shipped data tried again at half their ids), the totals it keeps
as stored because their rows are in two currencies, with their first records (ZN-H871), each
tenant held (its shipped data failed, ZN-M089/ZN-M090, the database refused its computed values,
ZN-M160, or one row alone ran a compute past that
deadline or memory limit, ZN-M130) with the install error, and how many tenants were already up to
date and skipped (their last finished target is this one). While a tenant is held, a new target that
would first contract the pending release is refused (ZN-M091); when only that target fixes the
tenant, release its hold first with zn tenant release. So is such a target while a tenant of the
run has a delete job checking or deleting its records: without --contract once --cascade-wait-ms
ran out (at once when every job found is blocked), with --contract at once; nothing changed, the
pending release stays expanded and serves; run again once the job ends.
A step that cannot run in a transaction (a concurrent index build or drop, a concurrent detach)
waits for its locks up to ZN_INSTALL_CONCURRENT_LOCK_MS (600000, 1000 to 86400000, ZN-S397), not
the 3000 ms of the other DDL steps: it waits for every older transaction, a long read included,
holding only locks readers and writers pass. It is tried twice at most, so a transaction stuck
past the wait holds the run at worst twice the setting before it fails with 55P03.
A release that makes columns nullable (a required field made optional or retired) records them
first and waits ZN_RELAX_WAIT_MS (30000, 1000 to 3600000, ZN-H536, ZN-H535), or the wait the last
run stored when that is longer, on the database's clock (ZN-M163), before dropping NOT NULL, so
servers of the release before read those columns as nullable first; with --contract it does not
wait. It is refused (ZN-M162) while the newest release was recorded by a framework without that
view, or while servers of such a framework are connected: run zn migrate with this framework and
the modules installed now first, roll every server onto it, then run the release.
";

pub const SERVE: &str = "\
zn serve

Runs the HTTP server (zn-server) with its configuration from the environment: ZN_DATABASE_URL,
ZN_CONTROL_DATABASE_URL, ZN_MODULE_PATH, and optionally ZN_LISTEN, ZN_APP_ROLE, ZN_CONTROL_ROLE,
ZN_DB_READERS, ZN_DB_WRITERS, ZN_REQUEST_TIMEOUT_MS, ZN_BODY_LIMIT_BYTES, ZN_TENANT_CACHE_SECONDS,
ZN_LOG, ZN_LOG_FORMAT (text or json), ZN_LOG_QUEUE, ZN_LOG_QUEUE_BYTES (logged like the server
binary, through its queue, flushed at exit), ZN_JOBS (on or off: the job worker and schedules),
ZN_JOBS_WRITERS, ZN_JOBS_GRACE,
ZN_MIGRATE_ON_START, ZN_SCHEMA_CHECK_MAX_MS, ZN_HOLDS_REFRESH_MS (how often held tenants are read
again while serving, 5000). Stops on SIGTERM or Ctrl-C after the requests in flight finish, giving
running jobs ZN_JOBS_GRACE seconds.
By default (ZN_MIGRATE_ON_START=off) it holds no owner credentials and never migrates: run
zn migrate first, and keep ZN_ADMIN_DATABASE_URL out of its environment (a set one refuses the
start, ZN-H503). On a schema older than it needs, or while a migration run holds the lock, it
listens, answers /health/live 200 and every other path 503 ZN-H495, and checks again (1 s, doubling
up to ZN_SCHEMA_CHECK_MAX_MS, 30000) until zn migrate is done. ZN_MIGRATE_ON_START=on (development)
migrates at start with ZN_ADMIN_DATABASE_URL (required, ZN-H500), refused while another server
instance is connected (ZN-H496), then drops the URL and every owner connection before serving; the
URL stays in the process environment, so off is the protection against code escaping the sandbox
(one machine: zn migrate && exec env -u ZN_ADMIN_DATABASE_URL zn serve).
";

pub const TENANT: &str = "\
zn tenant create <name> --host <host> --admin <login> [options]
zn tenant token <host> --admin <login> --reset-password [--role <role id>]
zn tenant release <host> --reason <text>

create: a tenant and its first administrator, on the installed release only (run zn migrate first;
an older release on ZN_MODULE_PATH is refused, ZN-C708). It applies no framework migration: one still
to apply is refused (ZN-C708), and so are a release that is not finished (ZN-C708: finish it with zn
migrate first) and a database a newer zn migrated (ZN-M114), before anything is written:
  1. the tenant and its host together (ZN-C707 when the host is taken or not a host name);
  2. the modules synced for it (zn migrate's executor, this tenant only: roles, shipped data);
  3. through the record API, as that administrator: a company (the model the principal's companies
     point at), then the user (the principal model) with the role, the company and the login;
  4. a sign-in token, printed once and never logged.
A run that stopped part way is resumed by running it again: a host whose tenant has no user yet is
reused, and its company is found by name (the --company text, else the tenant name), so a company
of that name is reused rather than made twice. A host whose tenant has users is refused (ZN-C707).

token: a new token for the administrator with that login on the tenant of that host. It REPLACES
their password with a random one nobody sees and ENDS EVERY SESSION of theirs, so it refuses
without --reset-password (ZN-C708), and it logs a warning with the user, the tenant, $USER and the
machine (never the token); the tenant's audit log records the reset (password.reset). It needs only the installed users (the principal on ZN_MODULE_PATH as
installed), not the whole release, so it works during a broken upgrade.

The token is a full administrator session that ends when the password is set; 60 minutes if unused,
but once used it lasts like any session (8 h idle, 7 days at most): set the password first, with
the token as the session cookie, from stdin so the password is never on a command line:
  curl https://<host>/api/v1/models/<user model>/records/<id>/password \\
    -H 'Cookie: __Host-zn_session=<token>' -H 'Content-Type: application/json' \\
    -H 'Sec-Fetch-Site: same-origin' --data-binary @-
There is no default password.

release: an operator's release of the install hold of the tenant of that host (ZN-M089, ZN-M090,
ZN-M130 or ZN-M160: its data could not be moved to the target), for when only a new release fixes it and that
release would be refused while the tenant is held (ZN-M091). The tenant STAYS REFUSED on every
channel (ZN-H426) until the next install run moves it (zn migrate with the fix, or a start with
ZN_MIGRATE_ON_START=on); the release only lets that run past ZN-M091. It writes an audit record (the hold's code,
text and time, the reason, $USER on this machine or unknown, the database role and when) in the same
transaction, and logs a warning. It runs only between install runs (ZN-M134 while one holds the
migration lock: try again once it ends; ZN-M134 too before zn migrate has applied the migration
that records releases) and refuses a tenant that is not held or whose hold is already released
(ZN-M132) and a reason that is unset, empty or over 500 characters, or an operator over 500
(ZN-M133). Needs
ZN_DATABASE_URL, ZN_ADMIN_DATABASE_URL (the migration lock and ledger only) and
ZN_CONTROL_DATABASE_URL.

Options
  --host <host>             the host name the tenant is served on (lowercase ASCII, no port)
  --admin <login>           the administrator's login, trimmed and lower-cased as sign-in
                            does (ZN-A510 for one sign-in refuses)
  --admin-name <text>       the user's display field when it is not the login (default: the login)
  --company <text>          the company's display field (default: the tenant name)
  --company-values <json>   more values of the company, in the record API's create form; a
                            reference takes a record id or a shipped record,
                            '{\"currency\": {\"$key\": \"base.eur\"}}'
  --role <role id>          the administrator role (default: <principal module>:admin)
  --reset-password          (token) consent to replacing the user's password
  --reason <text>           (release) why the hold is released, kept in the audit record
";

pub const MAINTAIN: &str = "\
zn maintain

A one-shot command the operator schedules (a Kubernetes CronJob, a systemd timer or a compose
service; daily is plenty). On the owner connection (ZN_ADMIN_DATABASE_URL, ZN-C720 without it) it
waits for the framework migration lock like zn migrate (ZN_MIGRATION_LOCK_WAIT_MS, 600000; then
ZN-S395), then:
  1. makes the partitions of the current month and the next ZN_PARTITIONS_AHEAD months (3, 1 to
     24; every install run makes them too) of every time-partitioned framework table, without
     blocking writers;
  2. for each table, finishes a detach a lock wait or a crash left pending, makes missing indexes
     (an index on the parent waits at most ZN_INSTALL_PAGE_LOCK_MS per try, four tries), and
     detaches the partitions wholly past the table's retention setting and drops them with any
     detached table past it, oldest first and one at a time (the audit log keeps
     ZN_AUDIT_KEEP_MONTHS, 84, 1 to 1200; before one of its months goes, every tenant with records
     in it gets a drop record in its chain naming the last one dropped, so the chain still
     verifies). Install runs drop nothing; only zn maintain does;
  3. writes every tenant's audit anchor to stdout, one JSON line each
     ({\"anchor\":\"zn-audit/1\",\"at\":...,\"hash\":...,\"seq\":...,\"tenant\":...}): the head
     of its hash chain, read under that tenant's row-level security, 500 tenants a page. Ship them
     off the database host; zn audit verify --anchor <line> (or --anchors <file> for this output
     whole) checks the chain still passes through each.
Every statement but a concurrent index build stops at ZN_PARTITION_STATEMENT_MS (60000, 1000 to
3600000, ZN-M156). The concurrent steps wait for their locks up to ZN_INSTALL_CONCURRENT_LOCK_MS
(600000, 1000 to 86400000, ZN-S397): the index build that long (then 55P03), a detach, its finish
and the drop of an invalid index only as long as the lesser of the two settings (at the defaults
60 s, then 57014). A failed step does not stop the others. What it did goes to stderr, one line per
object (\"partitions: up to date\" when nothing was needed; \"recorded the drop of <partition> in N
audit chain(s)\" before an audit month goes), then a \"failed:\" line per failed step
and a \"short:\" line per table without this or next month's partition, then \"anchors: N
written\"; stdout holds the anchors only. Exits 1 after any failed step (ZN-C721 naming the first
and its ZN-M15x code) or when the anchors could not all be written (ZN-C723); running it again
goes on from there. While a table lacks this or next month's partition, the
server reports readiness degraded and zn_partition_headroom_seconds alerts.
";

/// `zn audit --help`.
pub const AUDIT: &str = "\
zn audit verify [--tenant <host>] [--anchor <line> | --anchors <file>]

Checks the hash-chained audit log of admin actions (docs/decisions.md 7.7): every tenant's, by id
(suspended and held tenants too), or the tenant of --tenant (any status; ZN-C707 for a host of no
tenant), or the tenant an --anchor names, or the tenant of each line of --anchors. Each chain is read as the application role under that tenant's row-level security, in one
snapshot, so actions written meanwhile cause no false break: every record's hash recomputes from
its fields, its columns match its body, the first is seq 1 (ZN-A578: the start was removed), each
links to the one before, seq rises by one and the last record is the tenant's head. ZN_AUDIT_VERIFY_PAGE (10000, 100 to 100000, ZN-A566) records a
statement, each stopped at ZN_AUDIT_VERIFY_STATEMENT_MS (60000, 1000 to 3600000, ZN-A567); a
chain of any length is read to its end.

--anchor <line>   a line zn maintain wrote to stdout (ZN-A575 for anything else): the chain must
                  still pass through it, so a rewritten tail is caught (ZN-A574). An anchor whose
                  records are gone is retired only when its time is before the oldest month
                  ZN_AUDIT_KEEP_MONTHS (84, 1 to 1200, ZN-M152) keeps; otherwise it is a break.
--anchors <file>  every line of a file of zn maintain's stdout, a line at a time (blank lines
                  skipped; a line that is no anchor is reported as \"line N: ZN-A575: ...\" and
                  counts as not verified). Not with --tenant or --anchor (ZN-C701).

One stdout line per tenant: \"tenant N: holds: ...\", or the first break with its code
(ZN-A568 to ZN-A574, ZN-A578), seq and time, or why it could not be read (ZN-A561 no head, ZN-A576).
Never a record's body. Exits 1 (ZN-C722) when any tenant does not verify, after checking every
one. Reads ZN_DATABASE_URL and ZN_CONTROL_DATABASE_URL like zn serve; no owner connection.
";

/// `zn secret --help`.
pub const SECRET: &str = "\
zn secret keygen <path>
zn secret set <host> <name> --origins <origin,...> --uses <use,...>   (the value on stdin)
zn secret list <host> [--after <name>] [--limit <n>] [--json]
zn secret delete <host> <name>

Stored secrets (docs/decisions.md 7.6): API tokens, AI provider keys and mail passwords of a tenant,
sealed with AES-256-GCM-SIV under the tenant's data key, itself wrapped by the deployment's master
key. A value is bound to its tenant, name, origins and uses: a copy elsewhere, or origins or uses
edited in the database, never opens. Values are write-only: nothing prints one.

keygen: writes a new key file at <path>: 32 random bytes, mode 0600, never over an existing file
(ZN-G857). Set ZN_KEY_FILE to it (an absolute path) and back it up apart from the database: losing
it loses every stored secret. Every instance needs the same file. The server refuses a key file
owned by another user (ZN-G843), so write it as the user the server runs as:
  sudo -u <service user> zn secret keygen /etc/znova/master.key

set: stores the secret <name> (a-z, 0-9, '_', '.', '-'; at most ZN_SECRET_NAME_BYTES, 128) of the
tenant on <host>, replacing one of that name whole. The value is read from standard input, never
from the arguments, without one trailing newline, at most ZN_SECRET_MAX_BYTES (8192) bytes; a
terminal is refused (ZN-G863), so pipe the value in:
  zn secret set acme.example billing-api --origins https://api.example.com --uses zn.call < token.txt
--origins: where it may be sent, comma-separated, 1 to ZN_SECRET_ORIGINS (16): scheme://host[:port]
  with https, smtp, smtps, imap or imaps (ZN-G851, ZN-G852).
--uses: the modules or call kinds that may name it, comma-separated, 1 to ZN_SECRET_USES (64)
  (ZN-G853, ZN-G854).
$USER on this machine (unknown when unset) is recorded as who set it, in the secret and in its
audit record
(secret.set: the name, origins and uses, never the value; docs/decisions.md 7.7).

list: one page by name (--limit, 100 by default, 1 to 10000): name, origins, uses, when and by whom;
a last line names the --after of the next page when there is one. --json prints one object
{\"secrets\": [...], \"more\": bool, \"next\": name or null}.

delete: removes the secret <name> (ZN-G859 when there is none, with no record), with its audit
record (secret.delete, $USER in it).

set, list and delete need ZN_KEY_FILE (ZN-G840 without it; ZN-G846 when it is not the key this
ZN_KEY_VERSION was first used with; ZN-G841 to ZN-G845 for an unusable file), checked against the
key check the server's start stores, never storing one: start the server once with the
deployment's key file first (ZN-G864 until then), ZN_DATABASE_URL,
ZN_CONTROL_DATABASE_URL and ZN_MODULE_PATH, like zn serve. The host's tenant must be active
(ZN-C707) and not held (ZN-H426). They write as the application role, under row-level security.
A set or delete whose audit record is refused does nothing (ZN-A561 a tenant no install run went
over yet, ZN-A563 a record over ZN_AUDIT_BODY_BYTES).
";

/// `zn passwords --help`.
pub const PASSWORDS: &str = "\
zn passwords build --from <dir|file> --out <file> [--min-count <n>] [--shard-entries <n>]
                   [--source <text>]
zn passwords check <file>

The offline breached-password list (docs/decisions.md 7.9): a password whose SHA-1 is in it is
refused when it is set (ZN-A620), and a sign-in with one marks the session so the client asks for a
change. Nothing leaves the server. The server reads the file ZN_BREACHED_FILE names; it has no
default (the start refuses unset, ZN-A623) and off turns the check off on purpose.

build: reads lines of SHA1HEX:COUNT (40 hex digits, a colon, a count; at most 128 bytes a line;
CRLF endings accepted) from <file>, or from every file of <dir> in name order, rising strictly by
hash across the whole input. A line that is not one is ZN-A624 with its file and line, never
skipped. Writes a binary fuse filter (16-bit fingerprints, about 18 bits an entry, about 1 false
positive in 40,000) to a new <file>.tmp beside the target (one that exists is refused: another
build may be writing it) and renames it in only when whole, then syncs the folder, so a running
server switches to it once its body checks out. A link in <dir> is followed to its file. At most
1048576 shards, what a server reads; raise --shard-entries past that.
--min-count: keep only hashes seen at least n times (1 by default: all), for a smaller file.
--shard-entries: the most entries one shard holds (4194304 by default, 1 to 67108864); the build
  holds one shard in memory, about 42 bytes an entry.
--source: a note stored in the header (at most 1024 bytes; by default the --from path).
Other failures (an unreadable input, a failed write, a bad option) are ZN-A627.

check: verifies the header and the body's SHA-256, under the limits the server holds a file to:
ZN_BREACHED_MAX_BYTES (68719476736, 1024 to 1099511627776) and ZN_BREACHED_MAX_SHARDS (65536, 1 to
1048576; ZN-H430 out of range), then prints the entries, shards, size, age and source. A file that
fails is ZN-A622 with the reason, as the server would refuse it. Build monthly from a fresh download and check before renaming in.
";

pub const JOBS: &str = "\
zn jobs requeue <host> (--id <job id> | --kind <kind> [--after <job id>]) [--dry-run] [--json]

requeue: makes dead jobs of the tenant of that host ready again, in place: attempts restart at 0,
the job runs as soon as a worker polls, and its id, payload, principal and idempotency key stay (so
an enqueue of the same key still adds nothing, and an effect job's effect keys are the same on the
rerun). Only a dead job buried inside the keep period (ZN_JOBS_KEEP_DEAD_H) is taken; older ones
are the purge's.
  --id      that one job (ZN-J840 when the tenant has no such dead job inside the keep period:
            missing, another tenant's, not dead or past the keep period all answer alike).
  --kind    every dead job of that kind, in pages of ZN_JOBS_REQUEUE_PAGE (500 by default, 1 to
            1000) by id, page after page until a page comes back short; --after starts after
            that id, so a stopped run resumes with the cursor its last page printed.
Refused before any page: a kind no handler of this release runs (ZN-J841), a page whose largest
audit record would be over ZN_AUDIT_BODY_BYTES or a page setting out of range (ZN-J844), a held or
suspended tenant (the admission's code), and a ZN_MODULE_PATH that is not the installed release
(ZN-C708). A job whose principal does not fit its kind stays dead (ZN-J842: by --id refused, by
--kind listed under its page while the rest is taken). A page that meets a lock wait or a deadlock
is rolled back whole and tried again 3 times with jitter, then ZN-J843 names the --after to resume
from; the pages before it stay done.

Each page is one transaction of the tenant, as the application role under row-level security, on
the request writers' bounds (ZN_DB_STATEMENT_TIMEOUT_MS, ZN_DB_LOCK_TIMEOUT_MS), with one
job.requeue audit record naming its ids ($USER on this machine as the operator). One line per page:
  page N: requeued C (ids A..B), left L, next --after B, audit record S
each left job under it with its code and why, then the totals. A job's payload, key and last error
are never printed.

Options
  --dry-run   pick and report what would be taken and left, change nothing, write no record
  --json      each page as one JSON line (taken, left, next, more, record, kind, retries), then
              the totals
Needs ZN_DATABASE_URL, ZN_CONTROL_DATABASE_URL and ZN_MODULE_PATH, never ZN_ADMIN_DATABASE_URL: the
installed release is read on the control role as zn serve reads it, and the pages run as the
application role.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_command_is_in_the_overview() {
        for command in [
            "new module",
            "new model",
            "build",
            "check",
            "test",
            "plan",
            "migrate",
            "tenant create",
            "tenant token",
            "tenant release",
            "serve",
            "maintain",
            "secret keygen",
            "secret set",
            "secret list",
            "secret delete",
            "audit verify",
            "jobs requeue",
        ] {
            assert!(MAIN.contains(&format!("  {command}")), "{command}");
        }
        for text in [
            NEW, BUILD, CHECK, TEST, PLAN, MIGRATE, SERVE, TENANT, MAINTAIN, SECRET, AUDIT,
            PASSWORDS, JOBS,
        ] {
            assert!(text.starts_with("zn "), "{text}");
            assert!(text.ends_with('\n'));
        }
    }
}
