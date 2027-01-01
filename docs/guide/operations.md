# Operations guide

What an operator does to run znova safely. Every setting named here, with its default and bounds, is listed
in CLAUDE.md "Commands"; the reasons sit in the `docs/decisions.md` section given with each item. Each pull
request that adds something an operator has to do adds it here in the same change.

## 1. Database roles and migrations

- Three login roles, which must differ: the application role (`ZN_APP_ROLE`, `zn_app`), the control role
  (`ZN_CONTROL_ROLE`, `zn_control`) and the owner, used only by the planner, the install executor and
  `zn maintain` (CLAUDE.md rule 19). The cross-tenant functions are owned by a fourth role,
  `ZN_ACROSS_ROLE` (`zn_across`), which must be `NOLOGIN`; the server refuses to start unless it is fit
  (`ZN-H497`, decisions 7.1). The audit log's writer is owned by a fifth, `ZN_AUDIT_ROLE` (`zn_audit`),
  also `NOLOGIN`, with no member but the database owner (which needs the membership to hand the writer
  over) and no right outside its own set; the server refuses to start otherwise (`ZN-H665`, `ZN-H666`,
  decisions 7.7). Create it once, like `zn_across`, before the `zn migrate` that brings the audit log.
  A database owner that is not a superuser needs that membership `WITH INHERIT`: with `SET` alone the
  migration that makes the writer applies, but the one that replaces it (`sql-0009-audit-drop-owner`)
  fails with "must be owner". This follows from Postgres's ownership rules and is not tested yet, because
  the test owner is a superuser.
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
- The release that adds framework migration `auth-0008-credential-setup` keeps every stored password and
  leaves it without the setup mark. The record password route lets a user set their own password only over
  the random one `zn tenant create` or `zn tenant token --reset-password` marked (otherwise `403
  ZN-A617`), so a sign-in token printed before that release, whose first password was never set, can no
  longer set it. Run `zn tenant token <host> --admin <login> --reset-password` for that administrator: its
  new token sets the first password (decisions 7.9, as built for the record password route).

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
  or look at the kinds whose run time grew. A job that works in pages (a bulk job, such as a large delete) counts
  its committed pages in `zn_job_bulk_pages_total{kind}` and the runs that gave the job back at a page boundary,
  to share the writers, in `zn_job_bulk_yields_total{kind}`: pages that stop rising while the job stays queued
  mean it is not getting a slot.
- Delete jobs there (decisions 2.2 "The delete job, part 1: the server"): `zn_cascade_pages_total{step}`,
  `zn_cascade_generations_total`, `zn_cascade_joiners_total`, `zn_cascade_escapees_total`,
  `zn_cascade_fence_wait_seconds_total`, `zn_cascade_adoptions_total`, `zn_cascade_wrong_release_total`,
  `zn_cascade_phase_waits_total{reason}` and `zn_cascade_jobs_total{outcome}`. Alert on
  `zn_cascade_phase_waits_total{reason="install"}` rising for more than a few minutes (an install holds the
  tenants' phase: delete jobs cannot move into `checking`) and on `zn_cascade_wrong_release_total` rising
  outside a rollout (Postgres holds other foreign keys than the release serving expects, for instance after
  hand-written DDL; new large deletes answer `503 ZN-H445` meanwhile).
- Stored secrets there: `zn_secret_key{state}` (1 for `absent`, `wrong` or `ready`), and, once the server
  makes outbound calls, `zn_secret_opens_total` and `zn_secret_refusals_total{reason}`. A rising
  `off_origin` or `off_redirect` count means calls or redirects aim a secret at an origin it is not bound to.

## 5. Shutdown

- Set the orchestrator's stop timeout above `ZN_SHUTDOWN_GRACE_MS` (15 s) plus `ZN_JOBS_GRACE` (10 s), 25 s
  by default, so requests in flight and running jobs finish before the process is killed. The job worker has
  its own bound: after its grace it records what its jobs finished and gives the rest back, in milliseconds
  on a healthy database and up to 50 s on a slow one. A job whose finished work was not recorded runs again,
  so allow a minute above `ZN_JOBS_GRACE` where a job must not run twice.
- A SIGTERM or Ctrl-C during the start, also while the server waits for `zn migrate`, ends the process with
  status 0 at once: nothing was served, so there is nothing to finish. With `ZN_MIGRATE_ON_START=on` it can
  take up to `ZN_INSTALL_COMPUTE_MS` while computed fields are recomputed, and the next run continues the
  migration.

## 6. Raising request limits

- Protection limits are settings, never fixed in code (CLAUDE.md rule 18). When one is raised, check what
  else bounds the same request. For example, a caller filter at `ZN_FILTER_NODES` 10,000 and
  `ZN_FILTER_VALUES` 30,000 with seven-digit numbers is 480 KB of JSON, inside the default
  `ZN_BODY_LIMIT_BYTES` (1 MiB); with long text values in its lists it can pass it, and then the body
  limit has to grow too (decisions 3).

## 7. Partition maintenance

Framework tables that grow by time (the audit log, `zn_audit`, today) are split into one partition per
calendar month in UTC (decisions 7.7). Rows of a month with no partition have nowhere to go (an admin action
is then refused with `ZN-A564`), so the partitions are made ahead.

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
  (the audit log's is `ZN_AUDIT_KEEP_MONTHS`, 84 months by default), oldest first. Before a month of the
  audit log goes, every tenant with records in it gets a drop record in its chain naming the last record
  dropped (stderr: `recorded the drop of zn_audit_pYYYYMM in N audit chain(s)`), so the chain still
  verifies; if that fails the month stays and the next run tries again. Run it logged in as the database
  owner itself (or a superuser): a member of the owning role is refused the drop record, which fails
  closed and keeps the month. An install run makes the months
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
operator can do today with plain Postgres tools and `openssl`. Steps that need a `zn` command not built yet say
so and are marked "lands with its build"; until then, skip them and read the notes after the restore steps.

### What is backed up, and what is rebuilt

- Postgres is the only store of facts (CLAUDE.md rule 6): records, the trash, history, jobs and schedules,
  sessions, request keys, file metadata, audit records, the tenants' wrapped data keys and the control tables.
  A database backup is the backup of the system. Back up every database the deployment uses. Roles come with a
  whole-cluster base backup only (see "Roles" below).
- Everything else is a projection or a cache, and is not backed up: the in-process caches (restart every
  instance), Valkey (caches and counters; lose it and nothing is lost), NATS (carries nothing durable), the
  search index and the analytics projection (rebuilt from the database; one kept inside Postgres comes back
  with the restore). Do not spend backup space on them.
- Two things live outside Postgres on purpose and are backed up apart: the master key file (section 2) and
  the file store (immutable objects named by database ids). Effects already sent (mail, webhooks, calls to
  other systems) cannot be taken back by any restore.

### Keys, encryption and tamper checks

A backup holds every tenant's data and the sealed secrets (section 2). Whoever reads the archive and its key
reads every tenant, so treat the keys as the most sensitive files of the deployment.

- Two keys, both random, never typed: an encryption key and a separate HMAC key. Make them as the Postgres
  operating system user, mode 0400, in a directory of mode 0700 that only that user can enter:

  ```
  umask 077
  openssl rand -base64 48 > /keys/backup.key     # encryption key (a file for -pass file:)
  openssl rand -hex 32 > /keys/hmac.key          # HMAC key
  chmod 0400 /keys/backup.key /keys/hmac.key; chmod 0700 /keys
  ```

  `openssl enc -pbkdf2` stretches a password; it is safe here only because the key is random. Never use a
  typed passphrase. Keep a copy of each key in a secret manager or a separate store, never in the same place
  as the backup (CLAUDE.md rule 11): a backup with its key next to it has no lock. Keep every key version any
  retained backup still needs, and prove in the drill that the copy from the secret store opens a backup. The
  master key file of section 2 is a third thing, also kept apart.
- `openssl enc` hides the content and does not detect a changed file. `pg_verifybackup` is not a defence
  against tampering either: its manifest travels inside the same tar, so whoever can rewrite the encrypted file
  can rewrite the manifest, and archived WAL segments are in no manifest at all. It finds damage and mistakes,
  not an attacker. For tampering, keep a list of HMACs apart from the archive: for every archived WAL file and
  every base tar, `openssl dgst -sha256 -r -mac HMAC -macopt hexkey:<hmac key> FILE`, one line or one small file
  per archived file, stored with the HMAC key and never in the place the archive is written. The restore checks
  each file against it before decrypting and refuses a mismatch. Also keep the archive in write-once or
  versioned storage the database host can add to but not rewrite.
- The HMAC key is given to `openssl` on its command line, so another user on the same host can see it in the
  process list while the command runs. Run these commands on a host nobody else logs in to.

### WAL archiving

- Set `wal_level = replica` (the default), `archive_mode = on` and an `archive_command` that ships every
  finished segment off the database host, never to the same disk. The command must fail (non-zero) rather than
  overwrite a different file, must not leave a half-written file under its final name, and must succeed when
  asked again for a segment already archived with the same content (Postgres asks again after a crash, and a
  plain `test ! -f` would then fail for ever). Set `archive_timeout` (60 s is a fair start) so a quiet
  database still closes a segment, which bounds the time you can lose. Changing `archive_mode` needs a server
  restart; `archive_command` only a reload. `archive_library` (a loadable module instead of a shell command)
  is the other choice Postgres offers; the same properties apply.
- A tested script, set as `archive_command = '/scripts/wal-archive.sh %p %f'`. It encrypts the segment, writes
  its HMAC to a separate directory (ship that to the separate store) and renames the encrypted file last, so
  an archived file always has its HMAC:

  ```
  #!/bin/sh
  set -eu
  src=$1
  name=$2
  dest=/archive/$name.enc
  mac_file=/hmac/$name.enc.hmac
  if [ -f "$dest" ]; then
    # A retry after a crash: succeed only when the archived copy is the same segment.
    openssl enc -d -aes-256-cbc -pbkdf2 -pass file:/keys/backup.key -in "$dest" | cmp -s - "$src"
    exit $?
  fi
  openssl enc -aes-256-cbc -pbkdf2 -pass file:/keys/backup.key -in "$src" -out "$dest.tmp"
  openssl dgst -sha256 -r -mac HMAC -macopt "hexkey:$(cat /keys/hmac.key)" "$dest.tmp" | cut -d' ' -f1 > "$mac_file.tmp"
  mv "$mac_file.tmp" "$mac_file"
  mv "$dest.tmp" "$dest"
  ```

  It runs as the Postgres operating system user, who must read the keys and write both directories. For a
  remote target, replace the two `mv` lines with your transfer tool and keep the properties above. A retry
  for a different segment content prints `error writing output file` (the compare stopped reading): harmless,
  the exit status is the answer.
- Alert on the archiver, never on the log alone: `SELECT failed_count, last_archived_wal, last_archived_time,
  last_failed_wal, last_failed_time FROM pg_stat_archiver`. Alert when `last_failed_time` is later than
  `last_archived_time`, and when `last_archived_time` is older than a few times `archive_timeout` on a
  database that takes writes. `failed_count` only ever grows, so it is not a state. A failing archive command
  is tried again until it works (in a drill a key directory the Postgres user could not read failed 21 times,
  and the queued segments shipped by themselves once it was mended), but while it fails the segments pile up in
  `pg_wal` and fill the disk.

### Base backups

- Prerequisites: a role with `REPLICATION` (a role of your own, never `ZN_APP_ROLE` or `ZN_CONTROL_ROLE`,
  which are refused with it; section 1), a `replication` line for it in `pg_hba.conf` (the word `all` in the
  database column does not match replication connections), and `max_wal_senders` of at least 1 (default 10).
  Streaming a tar to standard output (`-D - -Ft`) works only when the database has a single tablespace; with
  more, write to a directory instead.
- Take a base backup at least daily with `pg_basebackup`. Verified form, one tar stream with the WAL it needs,
  encrypted on the way to disk, with its HMAC written next to the segment HMACs:

  ```
  pg_basebackup -h <host> -U <backup role> -D - -Ft -X fetch --checkpoint=fast \
    | openssl enc -aes-256-cbc -pbkdf2 -pass file:/keys/backup.key -out /backup/base-<date>.tar.enc
  openssl dgst -sha256 -r -mac HMAC -macopt "hexkey:$(cat /keys/hmac.key)" /backup/base-<date>.tar.enc \
    | cut -d' ' -f1 > /hmac/base-<date>.tar.enc.hmac
  ```

  Check a backup the day it is made, not the day it is needed: check its HMAC, decrypt and extract it to a
  scratch folder and run `pg_verifybackup <folder>` (it prints `backup successfully verified`). That catches
  damage, not tampering (see above).
- Note the backup's end time. `pg_basebackup` with `-X fetch` archives a small `<segment>.<offset>.backup`
  file with the segment files; decrypted, its `STOP TIME:` line is the earliest point the backup can be
  restored to.
- Take the database backup before the copy of the file store, never the other way round (decisions 7.8).
- Retention: keep every base backup and every WAL segment after it for the retention period you promise, and
  delete a base backup only together with the segments older than the oldest base backup you keep. The file
  store's delete delay (decisions 7.8) must be at least this retention, or a restore to the oldest point would
  name objects the store already removed; the setting lands with the file store's build.

### Roles

- A restored cluster holds the roles of the old one only if you restore the whole cluster (as a base backup
  does). Restoring into a different cluster (`pg_dump` and the like) does not bring the roles: create them
  first, with the rights the migrations expect (`zn_app`, `zn_control` and `zn_across` and their login,
  `NOLOGIN` and no-superuser settings, section 1; `dev/initdb/01-roles.sql` is the shape for a development
  database). Start the server only after `ZN_APP_ROLE`, `ZN_CONTROL_ROLE` and `ZN_ACROSS_ROLE` pass its checks.
  The audit role (`ZN_AUDIT_ROLE`, `zn_audit`) has to exist too (section 1).

### Restoring to a point in time

Stop every instance first, so nothing writes while you choose the target. Let T be the time to recover to,
written with its time zone. T must be later than the `STOP TIME:` of the base backup you restore (the
`.backup` file above); take the newest base backup that finished before T.

1. Check the base tar's HMAC against the list kept with the HMAC key, and refuse it on a mismatch. Make an
   empty data directory owned by the Postgres user with mode 0700, decrypt and extract the tar into it, then
   run `pg_verifybackup <data directory>`.
2. Create the file `recovery.signal` in it, and add to `postgresql.auto.conf` the way back to the archive, the
   target, and `archive_mode = off`:

   ```
   restore_command = '/scripts/wal-restore.sh %f %p'
   recovery_target_time = '2026-12-22 19:55:58.502974+00'
   recovery_target_action = 'promote'
   archive_mode = off
   ```

   The line `archive_mode = off` is not optional. The base backup carries the old `postgresql.conf` with
   `archive_mode = on` and the production `archive_command`; a restored server that archives would push its
   new timeline into the production archive. `postgresql.auto.conf` overrides `postgresql.conf`. Mount the
   production archive read only on the restore machine. The restore script checks the HMAC of each segment
   before it decrypts it and refuses a mismatch:

   ```
   #!/bin/sh
   set -eu
   name=$1
   dest=$2
   enc=/archive/$name.enc
   [ -f "$enc" ] || exit 1
   want=$(cat "/hmac/$name.enc.hmac")
   have=$(openssl dgst -sha256 -r -mac HMAC -macopt "hexkey:$(cat /keys/hmac.key)" "$enc" | cut -d' ' -f1)
   if [ "$want" != "$have" ]; then
     echo "HMAC mismatch for $name: refused" >&2
     exit 1
   fi
   openssl enc -d -aes-256-cbc -pbkdf2 -pass file:/keys/backup.key -in "$enc" -out "$dest"
   ```

   Replay cannot pass a refused segment, so recovery does not reach T and the log says so (recovery ended
   before the configured target). Treat that as a failed restore, never promote by hand and serve it. A missing
   file (exit 1 on the first line) looks the same from outside, and is normal for the `.history` files
   Postgres looks for first.
3. Start Postgres. The log says `starting point-in-time recovery to ...`, `recovery stopping before commit of
   transaction ...` and `archive recovery complete`, and the database accepts connections once promoted.
4. Check the target: `SELECT pg_is_in_recovery()` answers `f`, `SHOW archive_mode` answers `off`, and the last
   record you expect before T is there and the first one after it is not. If the stop came too early or too
   late, stop Postgres, extract the base backup again and repeat with another time; a promoted database
   cannot be rolled forward again.
5. Give the restored database its own archive: a new location (never the old production archive) and a new
   HMAC list, `ALTER SYSTEM SET archive_mode = on` (a restart), an `archive_command` that points there, and
   `ALTER SYSTEM RESET` for `restore_command`, `recovery_target_time` and `recovery_target_action`. Take a new
   base backup before serving. Until then the restored database is not recoverable.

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
6. Run `zn audit verify` (section 10): the chains of the restored audit log must verify. Check them against an
   anchor shipped before T; one shipped after T names records past the restored chain's end and fails
   (`ZN-A574`), which is expected after a restore, never tampering. Once the restore epoch lands, anchors carry
   it and those of an earlier epoch are retired instead.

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
2. Tamper check: flip one byte in a copy of the newest base tar and of one segment; the HMAC check must refuse
   both, and the restore must run only on the untouched files.
3. Restore the newest base backup and the archive to T as above, with the keys read from their own store.
4. Check: the first canary is there and the second is not; the roles exist; `pg_verifybackup` passed; `SHOW
   archive_mode` answered `off` and the production archive gained no file; the server starts against it and
   its readiness answers ready.
5. When they exist, also run the post-restore steps and check that a session opened before T no longer works,
   a key revoked after T (a canary line) is revoked again, a secret opens, `zn files verify` finds every
   object, `zn audit verify` passes, and a fresh sign-in works.
6. Record the recovery time and the recovery point in `docs/status.md` "Routines", then remove the scratch
   machine, its volumes and its copy of the keys.

## 10. The audit log and its anchors

Admin actions leave a record in a hash-chained log per tenant (decisions 7.7): each record's hash covers the
one before it, so `zn audit verify` finds a record that was changed, removed or reordered afterwards. It reads
as the application role, a tenant at a time in one snapshot, and prints one line per tenant; any tenant that
does not verify exits 1 (`ZN-C722`). Run it on a schedule, and after a restore.

- A chain alone does not catch someone with the database owner's rights who rewrites a whole tail of it. So
  every `zn maintain` run writes each tenant's head to stdout as an anchor, one JSON line per tenant
  (`{"anchor":"zn-audit/1","at":...,"hash":...,"seq":...,"tenant":...}`, `at` the time of the head). Ship that output off the database host,
  somewhere its owner cannot write (an object store with retention lock, a log service, another account).
  The anchors hold a tenant id, a count and a hash, never a record.
- To check a chain against a shipped anchor: `zn audit verify --anchor '<line>'`, or a whole day's output at
  once: `zn audit verify --anchors <file>`. A tail rewritten after the anchor fails it (`ZN-A574`); between two
  anchors a rewrite is not caught, so ship them at least daily. An anchor whose records are gone is retired
  only when its time is older than `ZN_AUDIT_KEEP_MONTHS` keeps; inside that it is a break.
- A chain must start at its first record, or right after the last record a drop record says retention
  dropped: removing the oldest records any other way breaks it (`ZN-A578`).
- A break names its code (`ZN-A568` to `ZN-A574`, `ZN-A578`), the record's `seq` and time, never its content. Treat the
  log as tampered with from that record on, and compare with the last anchor that still passes.
- Limits: a record is at most `ZN_AUDIT_BODY_BYTES` (131,072) bytes, sized so the largest record a valid
  write makes fits; an action whose record would be larger is refused and rolled back (`ZN-A563`), never
  cut. A `zn secret set` record lists the secret's origins and uses: under the default secret limits it
  stays near 13 KB, so raise `ZN_AUDIT_BODY_BYTES` with `ZN_SECRET_ORIGINS` or `ZN_SECRET_USES` only far
  past them. Never lower it below 131,072: the largest role change of a user would be refused. Verification reads `ZN_AUDIT_VERIFY_PAGE` (10,000)
  records a statement, each bounded by `ZN_AUDIT_VERIFY_STATEMENT_MS` (60 s), and goes on to the end of
  every chain.
- What writes records today: `zn tenant release` (`tenant.hold_release`), `zn secret set` and `delete`
  (`secret.set`, `secret.delete`, the operator in `via`, never the value), every install run, one
  `module.install` record per module installed, upgraded or removed for a tenant, with its versions, and
  every password change: `password.set` when users set their own through the record API, `password.reset`
  when another user or `zn tenant create` and `zn tenant token` set it (the operator, `$USER` on the host,
  in `via`), never the login, the password or its hash. A tenant without its head cannot have a password
  set, so run `zn migrate` before anything else on a database from before the audit log.
- Every command names its operator the same way: `$USER` on this machine's name, `unknown` when `USER` is
  unset or empty. Run `zn` with `USER` set to the person's name, so the records say who it was.
- A new tenant gets its chain's head from the first install run that goes over it (`zn tenant create` runs
  one); until then its admin actions are refused with `ZN-A561`.
