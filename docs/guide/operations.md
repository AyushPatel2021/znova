# Operations guide

What an operator does to run znova safely. Every setting named here, with its default and bounds, is listed
in CLAUDE.md "Commands"; the reasons sit in the `docs/decisions.md` section given with each item. Each pull
request that adds something an operator has to do adds it here in the same change.

## 1. Database roles and migrations

- Three login roles, which must differ: the application role (`ZN_APP_ROLE`, `zn_app`), the control role
  (`ZN_CONTROL_ROLE`, `zn_control`) and the owner, used only by the planner, the install executor and
  `zn maintain` (CLAUDE.md rule 19). The cross-tenant functions are owned by a fourth role,
  `ZN_ACROSS_ROLE` (`zn_across`), which must be `NOLOGIN`; the server refuses to start unless it is fit
  (`ZN-H497`, decisions 7.1).
- The server and every `zn` command check both login roles before they read anything (decisions 7.1 "The
  control connection runs as the control role alone"). `ZN_CONTROL_DATABASE_URL` must run as the control
  role alone: logged in as `ZN_CONTROL_ROLE` itself (no `options=-c role=`), neither superuser nor
  `BYPASSRLS`, owning no table or database, a member of no role that is one of those or of
  `ZN_APP_ROLE`, and holding no right on anything but the control relations; anything else is refused
  (`ZN-H520`). The
  request pool (`ZN_DATABASE_URL`) must run as `ZN_APP_ROLE` itself, never switch roles, never be superuser
  or `BYPASSRLS`, and own no table nor be a member of an owning role (`ZN-H435`). Both roles are also
  refused with `REPLICATION`, as members of `pg_read_server_files`, `pg_write_server_files` or
  `pg_execute_server_program`, or when they may `CREATE` in any schema or the database. Grant each role only
  what the migrations grant it.
- Some tables only ever grow: the tenants' wrapped data keys and the audit record of released holds for
  `ZN_APP_ROLE`, the stored key check for `ZN_CONTROL_ROLE`. The migrations revoke `UPDATE` and `DELETE` on
  them, and the server and the `zn` commands that connect as those roles (`zn migrate`, `zn secret set`,
  `list` and `delete`, `zn tenant create`, `token` and `release`) refuse to start when the role, a role it is
  a member of, or `PUBLIC` may `UPDATE`, `DELETE`, `TRUNCATE` or `MAINTAIN` one of them again (`ZN-H521`,
  naming the role and the table; membership of `pg_write_all_data` or `pg_maintain` counts).
  A broad `GRANT ... ON ALL TABLES IN SCHEMA` gives those rights back: after one, revoke `UPDATE`, `DELETE`,
  `TRUNCATE` and `MAINTAIN` on the named table (decisions 7.1 "Append-only tables stay append-only"). For
  the same reason `ZN_APP_ROLE` must hold `TRUNCATE` or `MAINTAIN` on no tenant table (row-level security
  applies to neither: one would empty the table for every tenant, the other rewrite it under a lock every
  tenant waits on); one found refuses the start and those commands (`ZN-H522`). `MAINTAIN` on a control
  table, also through `pg_maintain`, counts as reaching it (`ZN-H434`), and so does a membership of a role
  that reaches one, even an `ADMIN`-only one (it may grant itself `SET` on that role).
- Each role may hold rights only inside its own set (decisions 7.1 "Own sets, not lists of what is refused"
  and "Own sets read from the catalog"). `ZN_CONTROL_ROLE`: the control relations the migrations grant it.
  `ZN_APP_ROLE`: the tables under the tenant policy with row-level security forced, the sequences they own,
  and the framework's own functions. The migrations mark the control tables and the framework's functions with
  a comment (`znova control table`, `znova framework function`), so an instance of the previous release still
  starts against a newer schema during a rolling deploy; leave those comments alone. They count only while the
  database holds a migration the starting release does not know, never on an object either role owns. A right
  on anything else you made, in any schema (`information_schema` and `pg_catalog` included), a large object
  (even one the application role made itself; remove it with `lo_unlink`), `SET` or `ALTER SYSTEM` on a
  configuration parameter, `USAGE` on a foreign server or foreign-data wrapper, or any role membership refuses
  the start and the same commands (`ZN-H434` for the application role, `ZN-H520` for the control role), naming
  the object: a view, materialized view, `SECURITY DEFINER` function or aggregate over one you made (each runs
  with its owner's rights and reads every tenant's rows), a sequence, another table, granted to the role, to a
  role it is a member of in any way or to `PUBLIC`; so does a tenant table with another permissive policy for
  the role or `PUBLIC`, a rule or a trigger of your own. Give reporting or tooling roles of your own those
  objects, never these two roles, and make the two roles members of no role (not even `pg_signal_backend` or
  `pg_monitor`); the rights the `pg_stat_statements` extension's script gave `PUBLIC` on its two views and
  `PUBLIC`'s default `EXECUTE` on ordinary functions pass. Revoke the named right or membership from each of
  them.
- Neither role may hold `TRIGGER` on any table (`ZN-H523`, naming the role and the table, for the same
  commands): a trigger it attached, with a function in its own temporary schema, would run in every later
  statement on that table, `zn migrate`'s and the install's too, with their rights. Revoke `TRIGGER` and drop
  any trigger the role attached (decisions 7.1 "No trigger right on any table").
- No default privilege may hand either role, a role it is a member of, or `PUBLIC` `TRIGGER`, `TRUNCATE` or
  `MAINTAIN` on tables made later, nor `UPDATE` or `DELETE` to a role other than itself, nor the control
  role any right on later tables or sequences or `EXECUTE` on later functions (`ZN-H524`, for the same
  commands): `zn migrate` checks the roles before it creates the module tables. The message ends with
  the `ALTER DEFAULT PRIVILEGES ... REVOKE` statement that undoes the first one found; run it and start
  again.
- In production keep `ZN_MIGRATE_ON_START` off and leave `ZN_ADMIN_DATABASE_URL` out of the server's
  environment (a server started with both is refused, `ZN-H503`). Run `zn migrate` with
  `ZN_ADMIN_DATABASE_URL` as a release step before the new servers roll out. Until it has run, the servers
  answer not ready (`503 ZN-H495`) instead of serving an old schema (decisions 5 "Migrations run outside
  server startup").
- A rolling deploy of a release that makes a required field optional (or retires one) needs the servers
  of the release before to read that column as nullable before `NOT NULL` goes (decisions 3 "A field made
  optional during a rolling deploy"). The first time, deploy the framework alone: run `zn migrate` with the
  modules installed now (it plans nothing and marks the release), roll every server onto that framework,
  then run the release. `zn migrate` refuses the release until then (`ZN-M162`), also while a server of the
  older framework is still connected. An expand an older framework stopped part way is finished by that
  framework, or, once no older release serves, by this release with `--contract`. `ZN_RELAX_WAIT_MS` does
  not have to match everywhere: each run stores its value, servers trust no more than the stored one and
  a run waits at least it, measured on the database's clock, so a pooler in between is covered. Watch
  `zn_relaxed_refresh_failing` (alert above zero: `ZN-H538`, pages fail closed and get slower) and
  `zn_relaxed_pages_total{statement="refused"}` (pages the database refused to trust, normally zero). A
  `zn_relaxed_short_trusts_total` that grows (`ZN-H660`) means a server trusts the view for less than three
  refreshes and a fifth, usually a stored `ZN_RELAX_WAIT_MS` below its own: safe, pages go closed, but slower.
  Connect `zn migrate` to the database directly or through a pooler in session mode: its migration lock
  keeps a second run out only on the one backend that holds it. Every run checks, right after taking the
  lock and at each look of a relax, that the backend answering holds it, and stops (`ZN-M166`, nothing
  dropped) when it does not; a transaction pooler that hands back the same backend can pass that check, so
  it is a tripwire, not a guarantee. Servers may use any pooler.

## 2. The master key file (stored secrets)

Tenant secrets (API tokens, AI provider keys, mail passwords) are sealed under per-tenant data keys, which
are wrapped by the deployment's master key (decisions 7.6).

- Make it with `zn secret keygen <path>`, run as the user the server runs as (`sudo -u <service user> zn
  secret keygen /etc/znova/master.key`); it never writes over an existing file (`ZN-G857`). Never write a
  key file by hand. Point `ZN_KEY_FILE` at it with an
  absolute path, and give every instance the same file. `ZN_KEY_VERSION` (1) names its version.
- The file must belong to the server's user (or root). Its group may read it, as secret mounts need, but
  never write it, and others get no permission at all; anything else refuses the start (`ZN-G841` to
  `ZN-G845`). Without `ZN_KEY_FILE` the server starts and refuses every secret use (`ZN-G840`). With the
  wrong key it starts and refuses every use (`ZN-G846`). Alert on the gauge `zn_secret_key{state="wrong"}`
  (or `absent` where secrets are expected) on the operator listener.
- **Back the key file up apart from the database.** Losing it loses every stored secret. A database backup
  together with the key file opens every secret in it.
- There is no `zn` command to delete a tenant yet. When it comes, deleting a tenant deletes its data keys,
  which makes its secrets unreadable in the live database. Copies of those secrets in older backups stay
  readable until the master key is rotated, so rotate it after deleting a tenant whose secrets must be gone
  from backups too. Rotation comes with stored secrets slice
  3; until then, destroy or age out the backups that hold such a tenant.
- Turn core dumps off for the server (systemd: `LimitCORE=0`) and use encrypted swap. Opened values are
  dropped right after use, but copies in HTTP header buffers and TLS buffers cannot be wiped, so a core
  file or a swapped page could hold one.
- `zn secret set` reads the value from standard input and refuses a terminal (`ZN-G863`): pipe it from a
  file or a secret manager, so it never lands in the shell's history.
- Every `zn secret` command but `keygen` needs `ZN_KEY_FILE` set to the same file on the machine where it
  runs, as the server uses it.
- The first server start with `ZN_KEY_FILE` stores the key's check value; that start fixes which key is the
  deployment's. The `zn secret` commands only compare their key file with it and never store one, so
  start the server once with the deployment's key file before the first `zn secret set` (until then they
  refuse with `ZN-G864`). A command run with another key file is refused with `ZN-G846`.

## 3. Behind a load balancer

- List your proxies, and only them, in `ZN_TRUSTED_PROXIES` (decisions 8 "Trusted proxies"). A listed
  address can claim any client address, so never list whole workload networks. A network wider than an IPv4
  /8 or an IPv6 /16 refuses the start.
- Each listed proxy must append the address it saw to `X-Forwarded-For` or replace the header. It must never
  pass a client's header through untouched, or a client could name its own address and dodge the sign-in
  limiter.
- Without a trusted proxy the socket peer is the client. Behind a balancer that is not listed, every
  sign-in of every tenant would count against the balancer's address.

## 4. The operator listener

- `ZN_METRICS_ADDR` opens a second listener for `GET /metrics` only (unset: none). Off loopback it needs
  `ZN_METRICS_TOKEN_FILE`, a file holding the bearer token the scraper sends (decisions 8 "Observability as
  built"). Keep that listener off the public network.
- Jobs and module logic there (decisions 8 "Job and sandbox metrics"): per job kind `zn_jobs_total{kind,outcome}`,
  `zn_job_retries_total`, `zn_job_run_seconds`, `zn_job_queue_wait_seconds` and the logic time of jobs that
  called logic; per route `zn_http_request_sandbox_seconds` and `zn_http_request_sandbox_wait_seconds`. Kinds
  past `ZN_JOBS_METRIC_KINDS` (32, 1 to 64) count as `other`. The queue depth `zn_job_queue{state}` is read
  every `ZN_JOBS_DEPTH_MS` (15 s, 1,000 to 3,600,000 ms), each count up to `ZN_JOBS_DEPTH_CAP` (10,000, 1 to
  100,000); `zn_job_queue_capped` says a count reached it. A rising `zn_job_queue_wait_seconds` means jobs wait for slots: raise `ZN_JOBS_WRITERS`
  or look at the kinds whose run time grew.
- Stored secrets there: `zn_secret_key{state}` (1 for `absent`, `wrong` or `ready`), and, once the server
  makes outbound calls, `zn_secret_opens_total` and `zn_secret_refusals_total{reason}`. A rising
  `off_origin` or `off_redirect` count means calls or redirects aim a secret at an origin it is not bound to.

## 5. Shutdown

- Set the orchestrator's stop timeout above `ZN_SHUTDOWN_GRACE_MS` (15 s), so requests in flight finish
  before the process is killed.

## 6. Raising request limits

- Protection limits are settings, never fixed in code (CLAUDE.md rule 18). When one is raised, check what
  else bounds the same request. For example, a caller filter at `ZN_FILTER_NODES` 10,000 and
  `ZN_FILTER_VALUES` 30,000 with seven-digit numbers is 480 KB of JSON, inside the default
  `ZN_BODY_LIMIT_BYTES` (1 MiB); with long text values in its lists it can pass it, and then the body
  limit has to grow too (decisions 3).

## 7. Partition maintenance

Framework tables that grow by time (the audit log first, when it lands) are split into one partition per
calendar month in UTC (decisions 7.7); no framework table is partitioned yet, so today `zn maintain` has
nothing to make or drop, but schedule it now. Rows of a month with no partition have nowhere to go, so the
partitions are made ahead.

- Schedule `zn maintain` (a Kubernetes CronJob, a systemd timer or a compose service). Daily is plenty: every
  run makes the current month and the next `ZN_PARTITIONS_AHEAD` (3) months, so a missed day or week costs
  nothing. It runs on the owner connection (`ZN_ADMIN_DATABASE_URL`, `ZN-C720` without it) and waits for
  the framework migration lock like `zn migrate` (`ZN_MIGRATION_LOCK_WAIT_MS`). Its statements stop at
  `ZN_PARTITION_STATEMENT_MS` (60 s), concurrent index builds aside. Its concurrent steps wait for every
  older transaction, a long report included: an index build up to `ZN_INSTALL_CONCURRENT_LOCK_MS` (10
  minutes, then `55P03`), like every migration's; a detach, its finish and the drop of an invalid index
  up to the lesser of that and `ZN_PARTITION_STATEMENT_MS` (60 s at the defaults, then `57014`). While
  they wait they hold only `SHARE UPDATE EXCLUSIVE`, which readers and writers pass; at its end a detach
  takes `ACCESS EXCLUSIVE` on the expired partition alone. A step that failed is tried again by the next
  run.
- It reports on stderr, one line per object, a `failed:` line per step that failed and a `short:` line per
  table without this or next month's partition, and exits 1 (`ZN-C721`) after any failed step. A failed
  step does not stop the others, and the next run tries it again, so alert on repeated failures rather
  than a single one.
- Retention: only `zn maintain` drops old partitions, those wholly past each table's retention setting
  (the audit log brings the first, with its own setting), oldest first. An install run makes the months
  ahead and drops nothing. Only tables znova made as partitions are ever dropped.
- The server reads the partition headroom every `ZN_PARTITION_CHECK_MS` (60 s). While a table lacks the
  partition of this or next month, readiness answers `200` with `"status": "degraded"` (it stays in
  rotation: a shortage hits every instance at once) and the gauge `zn_partition_headroom_seconds{table}`
  shows the time left to the end of the newest partition. Alert when it falls under 28 days: a table that
  has next month's partition never goes below that (February is the shortest month). Then run
  `zn maintain` (or `zn migrate`) to make the missing months.
- An install run fails only when it cannot make the partition of the current or the next month; any other
  partition step that fails is written to stderr by `zn migrate` and left for the next run, so maintenance
  never blocks a deploy.

## 8. Readiness probes and suspended tenants

- `GET /health/ready` needs no sign-in, so its answer is generic: `{"status": "ready"}`, `{"status":
  "degraded"}` (it stays in rotation; section 7) or `503` with `ZN-H420` and "not ready". Why it is not
  ready (a database error, a view of held or suspended tenants that could not be read, an unsafe pool) is
  in the server's log, never in the answer (decisions 8 "Readiness is cheap").
- Probe as often as the orchestrator likes: every probe within `ZN_READY_CACHE_MS` (1 s) of the last check
  reads its verdict, good or failed, so a flood of probes costs at most one ping of each connection per
  interval; the first probe after that interval waits for the new check, and probes arriving meanwhile wait
  with it. A check that does not answer within `ZN_READY_PING_MS` counts as failed: by default the
  point statement timeout plus 1 s (3 s), since the ping waits behind point reads that may each take that
  long. Set the orchestrator's probe timeout above it (or lower both together), or a probe gives up on an
  instance that was about to answer ready.
- A tenant suspended in the control table is refused on every channel within about
  `ZN_SUSPENDED_REFRESH_MS` (2 s; at worst 1.2 times it plus `ZN_SUSPENDED_READ_MS`, the deadline of
  each read, which must stay below 10.8 times the refresh) and served again as soon after it is made
  active (decisions 7.1 "Suspended tenants listed while serving"). Its callers get the answer of an address nobody serves. `zn_tenants_suspended` counts them;
  alert on `zn_suspended_refresh_failing` staying above zero, which means the control connection cannot
  read the tenants (`ZN-H512` in the log).

## 9. Backups and point-in-time recovery

Decisions 7.13 "Point-in-time recovery" and 7.8 "Backup and restore" give the reasons. What follows is what an
operator can do today with plain Postgres tools. Steps that need a `zn` command not built yet say so and are
marked "lands with its build"; until then, skip them and read the notes after the restore steps.

### What is backed up, and what is rebuilt

- Postgres is the only store of facts (CLAUDE.md rule 6): records, the trash, history, jobs and schedules,
  sessions, request keys, file metadata, audit records, the tenants' wrapped data keys and the control tables.
  A database backup is the backup of the system. Back up every database the deployment uses, the roles aside
  (see "Roles" below).
- Everything else is a projection or a cache, and is not backed up: the in-process caches (restart every
  instance), Valkey (caches and counters; lose it and nothing is lost), NATS (carries nothing durable), the
  search index and the analytics projection (rebuilt from the database; one kept inside Postgres comes back
  with the restore). Do not spend backup space on them.
- Two things live outside Postgres on purpose and are backed up apart: the master key file (section 2) and
  the file store (immutable objects named by database ids). Effects already sent (mail, webhooks, calls to
  other systems) cannot be taken back by any restore.

### WAL archiving

- Set `wal_level = replica` (the default), `archive_mode = on` and an `archive_command` that ships every
  finished segment off the database host, never to the same disk. The command must fail (non-zero) rather than
  overwrite a file that is there, and must not leave a half-written file under its final name. Set
  `archive_timeout` (60 s is a fair start) so a quiet database still closes a segment, which bounds the time
  you can lose. Changing `archive_mode` needs a server restart; `archive_command` only a reload.
- A tested example, a copy to a mounted directory with the final name made by a rename, encrypted with the
  key file of section "Encryption" below:

  ```
  archive_command = 'test ! -f /archive/%f.enc && openssl enc -aes-256-cbc -pbkdf2 -pass file:/keys/backup.key -in %p -out /archive/%f.enc.tmp && mv /archive/%f.enc.tmp /archive/%f.enc'
  ```

  Without encryption use `test ! -f /archive/%f && cp %p /archive/%f.tmp && mv /archive/%f.tmp /archive/%f`.
  The command runs as the Postgres operating system user: it must read the key file and write the archive.
  For a remote target, replace the `cp` with your transfer tool; keep the three properties (no overwrite, no
  partial file, non-zero on any failure). `archive_library` (a loadable module instead of a shell command) is
  the other choice Postgres offers; the same three properties apply.
- Alert on the archiver, never on the log alone: `SELECT failed_count, last_archived_wal, last_archived_time,
  last_failed_wal, last_failed_time FROM pg_stat_archiver`. Alert when `last_failed_time` is later than
  `last_archived_time`, and when `last_archived_time` is older than a few times `archive_timeout` on a
  database that takes writes. `failed_count` only ever grows, so it is not a state. A failing archive command
  is tried again until it works (a wrong permission on the key directory was seen and mended in a drill; the
  queued segments shipped by themselves), but while it fails the segments pile up in `pg_wal` and fill the
  disk.

### Base backups

- Take a base backup at least daily with `pg_basebackup`, from a role with `REPLICATION` (a role of your own,
  never `ZN_APP_ROLE` or `ZN_CONTROL_ROLE`, which are refused with it; section 1). Verified form, one tar
  stream with the WAL it needs, encrypted on the way to disk:

  ```
  pg_basebackup -h <host> -U <backup role> -D - -Ft -X fetch --checkpoint=fast \
    | openssl enc -aes-256-cbc -pbkdf2 -pass file:/keys/backup.key -out base-<date>.tar.enc
  ```

  Check a backup the day it is made, not the day it is needed: decrypt and extract it to a scratch folder and
  run `pg_verifybackup <folder>` (it checks the manifest the backup carries; it prints `backup successfully
  verified`). A plain-format backup (`-Fp`, no tar) can be verified in place.
- Take the database backup before the copy of the file store, never the other way round (decisions 7.8).
- Retention: keep every base backup and every WAL segment after it for the retention period you promise, and
  delete a base backup only together with the segments older than the oldest base backup you keep. The file
  store's delete delay (decisions 7.8) must be at least this retention, or a restore to the oldest point would
  name objects the store already removed; the setting lands with the file store's build.

### Encryption and keys

- A backup holds every tenant's data and the sealed secrets (section 2). Encrypt base backups and WAL before
  they leave the host, as above, or use the target's encryption at rest with keys the storage account does
  not hold. `openssl enc` is unauthenticated: it hides the content but does not detect a changed file, so
  pair it with `pg_verifybackup` (which checks the files against the manifest) and keep the archive in storage
  that cannot be rewritten by the host that writes it. An authenticated tool you already run is better.
- Keep the backup key in a secret manager or a separate store, never in the same place as the backup (CLAUDE.md
  rule 11): a backup with its key next to it is a backup with no lock. The master key file of section 2 is
  backed up apart from both, and so is the backup key. Keep every version of each key that any retained backup
  still needs, and test that the backup key from its own store opens a backup, as part of the drill.

### Roles

- A restored cluster holds the roles of the old one only if you restore the whole cluster (as a base backup
  does). Restoring into a different cluster (`pg_dump` and the like) does not bring the roles: create them
  first, with the rights the migrations expect (`zn_app`, `zn_control` and `zn_across` and their login,
  `NOLOGIN` and no-superuser settings, section 1; `dev/initdb/01-roles.sql` is the shape for a development
  database). Start the server only after `ZN_APP_ROLE`, `ZN_CONTROL_ROLE` and `ZN_ACROSS_ROLE` pass its checks.
  The audit role (`ZN_AUDIT_ROLE`) has to exist too once the audit log lands.

### Restoring to a point in time

Stop every instance first, so nothing writes while you choose the target. Let T be the time to recover to,
written with its time zone, and take the base backup that finished before T.

1. Make an empty data directory owned by the Postgres user with mode 0700. Decrypt and extract the base backup
   into it, then verify it: `pg_verifybackup <data directory>`.
2. Create the file `recovery.signal` in it, and add to `postgresql.auto.conf` the way back to the archive and
   the target:

   ```
   restore_command = 'openssl enc -d -aes-256-cbc -pbkdf2 -pass file:/keys/backup.key -in /archive/%f.enc -out %p'
   recovery_target_time = '2026-12-22 19:50:05.094531+00'
   recovery_target_action = 'promote'
   ```

   Without encryption the restore command is `cp /archive/%f %p`. Do not turn archiving on yet.
3. Start Postgres. The log says `starting point-in-time recovery to ...`, `recovery stopping before commit of
   transaction ...` and `archive recovery complete`, and the database accepts connections once promoted.
   `openssl` or `cp` errors about a `.history` file that does not exist are normal: Postgres looks for the
   timeline files first.
4. Check the target: `SELECT pg_is_in_recovery()` answers `f`, and the last record you expect before T is
   there and the first one after it is not. If the stop came too early or too late, stop Postgres, put the
   base backup back and repeat with another time; a promoted database cannot be rolled forward again.
5. Switch archiving on for the restored database (a new timeline starts, and the archive keeps its history
   files), and take a new base backup before serving. Until then the restored database is not recoverable.

Then, before any traffic, in this order:

1. Restart every instance, which drops all in-process caches. Every user signs in again after a restore: the
   next step, which lands with its build, ends every session on purpose. Until it exists a session ended after
   T is live again, so keep the restored database away from users, or accept that, and say so in the incident
   notes.
2. `zn maintain restored --lines FILE` (lands with its build): bumps the restore epoch, moves the identity
   sequences past the ids the lost writes used, ends every session and replays the security events shipped
   after T (a revoked key, a removed role, a changed password, a tenant's state). Postgres restores a sequence
   to the value it had at T, so until this exists an id handed out between T and the failure, which mail or an
   outside system may hold, can be issued again for another record. Ship the revocation lines off the host with
   the audit anchors, often: an event after the last shipped line cannot be replayed.
3. Restore the file store from its copy taken after the base backup, or leave the store as it is (it holds
   every object a restored row names, since it deletes only after its delay). Then `zn maintain
   files-restored`, `zn files verify` and `zn files reconcile` (all land with the file store's build).
4. `zn privacy replay --from FILE` for the erasures shipped after T, and the tenant deletion lines (land with
   their builds): a person erased after T is back in the restored rows until these run.
5. Rebuild the projections: start Valkey empty, let the search index and the analytics projection rebuild
   from the restored database (the restore epoch, once built, tells every consumer to rebuild), and start the
   instances.
6. When it exists, run `zn audit verify`: the chains of the restored audit log must verify, and anchors shipped
   after T count as beyond the chain's end, which is expected after a restore, never a break.

### What a restore loses

- Every write after T: a user's work, restores from the trash, reverts. They are not hidden somewhere; they are
  gone from this timeline.
- Effect jobs that ran after T (a mail, a webhook, a call) run again, because the restored database says they
  never ran. A receiver that keeps the job's request key drops the repeat; a mail may go twice.
- Sessions: one a user or an administrator ended after T is live again in the restored rows until
  `zn maintain restored` ends every session (step 2 above).
- Secrets: the restored rows hold the data keys wrapped by the master key version of T. Keep that version of
  the key file while any backup that needs it exists (section 2). A tenant deleted after T is back, with its
  data keys, until its deletion line is replayed.
- The recovery point is the gap between T and the newest archived segment (about `archive_timeout` plus the
  shipping delay); the recovery time is how long steps 1 to 5 took. Measure both in the drill.

### The restore drill

Run it quarterly and before the first customer (routine RO7 in `docs/status.md`), on a scratch machine or
containers you remove afterwards, never on the production database or its archive directory (mount the archive
read only).

1. Write a canary row into a scratch table on the live database, switch the segment (`SELECT pg_switch_wal()`),
   read the time T, wait a few seconds, write a second canary row and switch the segment again.
2. Restore the newest base backup and the archive to T as above, with the backup key read from its own store.
3. Check: the first canary is there and the second is not; the roles exist; `pg_verifybackup` passed; the
   server starts against it and its readiness answers ready.
4. When they exist, also run the post-restore steps and check that a session opened before T no longer works,
   a key revoked after T (a canary line) is revoked again, a secret opens, `zn files verify` finds every
   object, `zn audit verify` passes, and a fresh sign-in works.
5. Record the recovery time and the recovery point in `docs/status.md` "Routines", then remove the scratch
   machine, its volumes and its copy of the keys.
