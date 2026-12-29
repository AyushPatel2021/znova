# Status history

This file is history, not the current state. It holds what `docs/status.md` used to carry and no longer needs at
every session start: the finished phase tables, the done items of the Next list, notes of closed batches and the
older system review rows, moved verbatim and in their original order. It is not injected at session start; read
it only when you need the background of a finished piece of work (search it with grep). `docs/status.md` is the
current state: the plan, the open items and the standing preferences. Move a block here, unchanged, when it is done.

## Phase

**Phase 0 batch A: done 2026-11-21. Batch B: done 2026-11-22.** Every piece below is on `main`, reviewed and
green in CI. Batch C has merged (private #12, #14, #18 to #24); what is left of it is in Next. Merged since: private #40,
#43 to #48 and #50 (rows below). Pull request numbers: work merged before the repository went public (2026-12-14) has
its number in the earlier private repository (private #1 to #67, each row with its commit hash); public numbers
restarted at #1, so a row that cites a commit hash is the way to tell the two apart.

| Piece | State |
|---|---|
| Repo foundation, gates, CI (Rust, TS, cargo-deny), agents, skills, `zn_app` role | done |
| Contracts: manifest, filter AST, physical names (incl. PK and sequence), catalog keys | done |
| `zn-sql` renderer, params, decode, `Db`/`Tx`, `admin` feature + `zn-testkit` | merged (62cf9d8) |
| `zn-engine` registry, `zn check`, filter/access/order compiler | merged (7a7150a) |
| `@znova/sdk`, `spec/`, contract test | merged (#1, 436dc26) |
| `zn-sql::ddl` + `zn-schema` planner, grants, `AppRole` | merged (#2, b256568) |
| `znova.in` coming-soon page (`deploy/landing/`), VM cleaned of old deploys | done |
| Batch B: `zn-runtime` | merged (#3); follow-ups merged (#7, 3ce5e9d); json_cost charges 3x the text for the parser scratch buffer (#9). Follow-up: ban serde_json `preserve_order`, `arbitrary_precision` and `float_roundtrip` in deny.toml (they change what json_cost bounds) |
| Batch B: `zn-auth` | merged (#4): passwords, sessions, lockout per client network plus backstop, limiter, axum routes, `protect`, Fetch Metadata guard, tests as `zn_app`; the 3 security must-fixes re-checked before merge. Follow-ups: the `failure_floor` does not cover `ZN-A505` (a locked account never hashes, so under a saturated hash pool an unknown login can answer A505 where a locked one answers A501); a DB error ending the previous cookie session after a successful sign-in leaves the new session row unused until it expires |
| Batch B: `zn-server` (`zn-sql` `DeleteLinks`, `DdlOp::CreateControlTable`, `ddl::FrameworkMigration`, `zn_sql::control` with `migrator`; config, migration runner, tenant layer, record API, hardening, health, shutdown) | merged (#6, 10c1aaa); review follow-ups in background item 1 |
| Batch C started: module logic contract (decisions 2.1, 2.2, 7.1) | merged (#12, reviewed twice): manifest `logic`, `principal`, `default_function`, model `actions`, constraint kind `logic`; `zn_engine::encoding`; registry and `zn check` codes `ZN-E176`-`ZN-E183`; SDK `bundle.ts` (logic bundle built in the sandbox), `logic.ts` (`action`, `logic`, principal), `logic-types.ts`, build codes `ZN-M038`-`ZN-M040`; examples: base declares the principal, sales has logic |
| Contract: `module.ts` `disabled` (owner-approved debugging switch, decisions 5) | merged (#14, fe46833): SDK skips listed `models/`/`logic/` files, keeps their lockfile entries, `ZN-M041`/`ZN-M042`; manifest `module.disabled`; `zn check` `ZN-E184`-`ZN-E186`; planner keeps disabled models and extension fields with warning `ZN-M011` (first producer of `Plan.warnings`); `Plan::has_disabled`, `Registry::has_disabled` and `zn_schema::installed_after` for the install executor, which refuses a dev build on a non-dev database |
| Contract Step 0: write-set `tmp` labels, action `params`, `@znova/sdk/decimal`, scanner import check | merged (private #18, 9900ee4; branch `contract/write-sets-action-params`, decisions 2.1/2.2): `zn_runtime` `IdRef`, `WriteSet::labels`/`Labels::id`, string ids in write sets; manifest `actions[].params` (registry `Param`, `zn check` `ZN-E187`); SDK `action({ params })`, `Params.args`, `TmpRef`; `@znova/sdk/decimal` inlined by zn-build (`logic.files` entry `@znova/sdk/decimal`); `import()` found with the TypeScript scanner; sales example gains `cancel` (`reason`) and uses the library. HTTP `children` nested creates specified, not built |
| Tooling: generated code map (`tools/code_map.py`), rust-analyzer LSP; CI on GitHub-hosted runners | merged (#11, e72e5e9); CI moved off the VM runner 2026-11-22 |
| Decisions: views are structure plus templates, reports (Typst) and mail, no fixed line limit | merged (#13, b0fb008) |
| Batch C: install/upgrade executor (`zn-install`) | merged (#19, 94aeaa7, reviewed three times): `crates/zn-install` (decisions 5 "The install executor", 7.1 install tables and role records): modules from `ZN_MODULE_PATH` (replaces `ZN_MANIFESTS`), bundle checks, the schema planned once per database (`zn_schema_release`, dev flag in `zn_flag`), per tenant role records, recomputes and `zn_module`; zn-server startup installs only through it, `load_registry` logs warnings and refuses a dev build (`ZN-H436`); `ZN-M070`-`ZN-M083`; the migration lock now polls (a blocking wait deadlocked with `CREATE INDEX CONCURRENTLY`); `installed_after` follows owner renames by stable key (Rust and SDK); removal and downgrade need `Options::downgrade` (`ZN-M084`/`M085`), a release is recorded `expanding` first and resumes only toward its own target (`ZN-M086`), dependent stored computes recompute in dependency order |
| Batch C: module `base` (`modules/base`) | merged (#20, 01c65e9): models user (the principal; admin-only writes), role, company, currency, country, language, unit, unit_category, user_preference (language, and dock, widgets, windows, panes as json; each user edits their own); roles `base:user`, `base:admin`; users read the companies they belong to (`id in $ctx companies`) and colleagues sharing one; logic constraints (ISO code formats, decimals 0-6, BCP 47 tags, unit factor above zero, the user's company among their companies) and the `currentUser` default, tested under node:test; shipped data (`data/*.json`, decisions 5 "Shipped data", regenerated by `tools/base_data.py`, sources and licences in DEPENDENCIES.md "Data sources"): 155 currencies, 249 countries, 50 languages (English active), 6 unit categories, 29 units (time based on the second); `modules/data_check.ts` with negative fixtures in `modules/data.test.ts`; CI: `pnpm build:modules --frozen` with no diff, `zn check` over modules/ and base's compiled access per role and operation in `crates/zn-engine/tests/modules.rs` |
| Batch C: logic wiring | merged (#22, 8251ed1; reviewed): `zn_runtime::SourceMap` maps stack frames through `logic.files` (an inlined library's first line shifted by its binding); `ColumnType::F64` documented as datetimes only; `zn_auth::Principal.tz`, `zn_auth::credential::{rename, remove}` (in the write's transaction), the server's principal reader (`principal.rs`) and time-zone cache (`zones.rs`, `Db::zone_offset`); `check_pool` refuses a role that owns or can `SET ROLE` to an owner, superuser or `BYPASSRLS` role (`PoolRole::escalation`); session-tenant probe tested; `ref_many` error pointers keep the sent positions. `crates/zn-logic` (owner-approved home of logic execution; batch load, values and calendar moved from `zn-install`, plus logic JSON, the runtime holder, `plan`, `prepare`, `effects`). Server write path on `zn-logic` (`records/apply.rs` Writer: defaults, computes, insert, logic constraints `ZN-H422`, credential sync), nested `children` creates; action endpoint `POST /api/v1/models/{model}/actions/{name}` (`action.rs`, `args.rs`, `ops.rs`), password route (`password.rs`), `serve` compiles the logic and reads principals from the declaration (`ZN-H437`). Tests on the spec examples (`tests/common/shop.rs`, `tests/logic.rs`). `tests/actions.rs` and `tests/principal.rs` (a spec-example user signs in and reads records; the credential follows login changes, deactivation and deletion). |
| Batch C: the `zn` CLI (`crates/zn-cli`) | merged (#28, 103925d; unit tests for every command, SDK node:test for `tests.ts`/`test-engine.ts`/`zn-test.ts`; on Postgres `tests/database.rs` (plan, migrate) and `tests/tenant.rs` (tenant create with the real base and `{"$key": "base.eur"}`: refused before `zn migrate`, a failed run resumed on the same tenant, the token sets the password once and ends, `zn tenant token` reissues); `tests/modules.rs` runs `zn check` and `zn test` over modules/ in CI (the rust job has the pinned Node); `zn_server::local` (the in-process router for tools) and `zn_server::logging` keep axum and tracing-subscriber behind zn-server; `Control::create_tenant_with_host`): `zn new module\|model`, `build`, `check` (engine checks plus the bundle loaded in QuickJS, findings with file and line), `test` (logic tests in QuickJS against the bundle), `plan`, `migrate`, `serve`, `tenant create` (only on the installed release; resumes a run that stopped before the user), `tenant token`; codes `ZN-C701`-`ZN-C710` |
| Batch C: shipped-data loader and executor follow-ups | merged (#27, 523e9cb; tests against Postgres 18: base reference data per tenant once, upgrade keeps tenant edits and deletions (a deleted record whose key is still shipped is skipped, never recreated), `ref_many` links follow a release unless the tenant changed them, a field left out of a shipment keeps its baseline, `$key` to no record refused before anything applies, busy table lock retried until free): `zn_install::shipped` (read, check like `modules/data_check.ts`, load per tenant through `zn-logic`, `zn_module_data`, `record_id`), recompute on `zn_logic::Plan` and the runtime holder, `40P01` retried like `55P03` (executor and framework-migration runner), `ZN-M088`-`ZN-M090` |
| Batch C: per-tenant failure isolation and data-step retries | merged (#32, 9443d7f; tests against Postgres 18: two tenants, one holding a unique value the release ships, the other upgrades and serves while the held one gets `503 ZN-H426`, the fix and rerun release it; every tenant held on a broken logic constraint; a locked shipped row (`55P03`) fails with one try and loads with retries): a tenant whose shipped data fails (`ZN-M089`/`M090`) is held in `zn_tenant_hold` (`install-0004-hold`, `zn_install::hold`) and the run carries on with the others; the server refuses only the held tenant's requests (`ZN-H426`) through `zn_server::admission::tenant_admission`, the one check every channel calls (holds a required `AppState` argument, in a swappable cell); every tenant held refuses the start (`ZN-H439`) and fails readiness; a hold holds back the contract, and a new target while tenants are held is refused (`ZN-M091`); each module's data load, the role records and each recompute page are retried after `40P01`/`55P03` (`zn_install::retrying`, a new `Load` per try) Follow-up: the contract gate reads holds only for the tenants of the run while the contract is database-wide; read every tenant's hold (a control-side listing) before contracting or moving to a new target. |
| Contract: `Ctx.user` is `Option<i64>` (runs as a role, for zn-jobs) | merged (#31, f6fa3c7): with no user every condition on `$ctx user` keeps rows out under any operator and negation (decisions 4 "Filters", 7.1); `crates/zn-engine/tests/no_user.rs` (per operator and shape, trees, record rules, errors, a property check that no user never matches more than any user); callers: zn-server `caller.rs` (`Some(principal.user)`), `zn check` type-checks with no user. Review fixes: `Compiler::denying_filter` (flipped polarity) for `immutable_when`, `Ctx::role_run` as the one role-run constructor (`None` without companies), no stand-in value bound, `not` of a constant folded, `Registry::load` proven to refuse every broken-segment shape (`findings.rs`, `disabled.rs`); `Ctx` sealed (private fields, accessors, constructors `for_user` and `role_run` only; `Caller::new` returns `Option`) |
| Batch D: jobs and schedules (`zn-jobs`) | merged (#26, 31f5b34; decisions 2.3). Contract done: manifest `schedules` (`defineSchedule` in `schedules.ts`, `zn_engine::cron`, registry `Schedule`, `zn check` `ZN-E188`-`ZN-E191`), sales example `expire_quotations`. `zn_sql::queue` (queue statements and tables) and `zn_auth::sweep` done. `crates/zn-jobs` done and green against Postgres 18 (enqueue with keys, leases of handled kinds only, retry with backoff, dead letter, lease loss rolls back, a run never outlives its lease (deadline before the lease end, statement timeout, dropped transaction), panic left to its lease, a failing tick never holds back due jobs, schedule tick once per due slot, framework kinds as the framework only, purge; `ZN-J701`-`ZN-J707`); PR #26 review fixes in. Worker and schedule runner in zn-server merged (#30, 5f0027d): queue migration at startup, `zn:sweep` with the sign-in machinery's own settings, module schedules a page at a time as their role on `Ctx::role_run` (no user; SDK `Params.user: string | null`, base `currentUser` refuses a null one), the first update or delete of each page record re-checks the page filter (later writes and records off the page go through the scope only), failures judged by code (a schedule whose model is not installed is buried), firings skipped while their kind is pending, suspended tenants framework work only (`Control::tenant_activity`, `zn_jobs::Admit`), its own pool (`ZN_JOBS_WRITERS`), a shutdown grace (`ZN_JOBS_GRACE`), built before the listener binds (`ZN-H440`), `ZN_JOBS=on|off`; every tenant goes through `zn_server::admission::tenant_admission` (a held tenant, like a suspended one, gets its sweep but no module schedule tick or lease until admitted; decisions 2.3 "Held tenants"). Next: review item E follow-ups |
| Batch D R1 (egress half): `zn-egress` | merged (#36, 4ee683b; decisions 7.2 "Egress", 10): `Egress::send` to `Destination::Public` (https only, DNS once, every answer checked against the blocked ranges incl. mapped, SIIT, NAT64 and 6to4 forms, pinned connect, certificate for the name) or `Destination::Operator` (a deployment origin, may be private, own CA); redirects by hand (at most 3, re-checked, sensitive and credential headers dropped across origins); `Limits` (connect, read, total, body cap, content types); reserved headers; `connect_checked` for SMTP; logs by origin only; 48 unit tests plus integration tests against a local HTTP/HTTPS server with a run-time test CA, no external network (`tests/http.rs`: operator reaches it, public never does, resolver answers checked, redirects, caps, timeouts, `connect_checked`; `tests/tls.rs`: own-CA trust, unverifiable certificates, handshake inside the connect timeout; `tests/logs.rs`: no path, query, header or body in the logs); `Limits::any_content_type` also accepts a response without one; `ZN-G801`-`ZN-G820`; deny.toml wrappers (hyper, hyper-util, rustls, tokio-rustls, rustls-platform-verifier, aws-lc-rs, rcgen; socket2 only under tokio and tokio-postgres; reqwest, ureq, isahc, curl, attohttpc, surf and hickory-resolver banned); `Debug` of requests, hops and URLs shows origins only and the check_repo rule 12 gate. No longer waiting on the owner: the master key is a key file (owner, 2026-11-25; decisions 4 "Platform choices"), so the zn-secret slice is buildable (queued), and rule 12's gate covers every outbound socket, not only HTTP clients. Follow-ups: secret-reference header values once zn-secret exists; per-address connect budgets (Happy Eyeballs); a connection pool keyed by checked address and HTTP/2 when a measured caller needs them; the hardened image must carry the system CA bundle |
| Fix: insert `RETURNING` order | merged (#37, d22725e): Postgres does not document the order of `RETURNING` rows, so `zn_sql::render::insert` with `returning` and more than one row is a `MERGE ... ON FALSE` (Postgres 17 or later) over a numbered `VALUES` list returning each row's number first (one row stays a plain `INSERT` returning `1`), and `Tx::insert` puts the rows back in insert order by number (`ZN-S322` when they do not match); the record API create and the shipped-data loader rely on that order. Tests: renderer shapes, the matching on shuffled rows, 600 rows against Postgres 18, unique, reference and check errors keep their SQLSTATE and constraint |
| Security fixes 1 (audit 4.1, 4.3, 4.4) | merged (#39, 56b8c58): (1) sign-in limiter: networks counted at /32 and /24 (IPv4) and /64, /56, /48 (IPv6), all or nothing, a full map evicts its least recently used bucket instead of refusing everyone, logins kept as keyed 16-byte digests, refilled buckets dropped a few per attempt, `limiter_capacity` at least 4 (`zn_auth` limiter; flood of one /48 at the defaults leaves other networks signing in); (2) a caller's filter or sort naming a secret field or a relation into an unreadable model (incl. sorting on a `ref_many`/`children` into one) gets byte for byte the `ZN-F201` of a missing field, fix lists only what the caller may use (`crates/zn-engine/tests/access.rs`); (3) Postgres TLS in `zn-sql` (decisions 7.3): `sslmode` `verify-full` (default off this machine) or `disable` (only on it, `ZN-S370`), `sslrootcert` file or `system`, rustls connector, verify-full needs a TCP host name (`ZN-S375`), `ZN-S370`-`ZN-S375`; opening a connection is bounded as a whole by `connect_timeout` per host (`ZN-S320` "timed out"); `tests/tls.rs` through a TLS proxy (test-time CA, upstream through zn-egress) to the dev Postgres: verify-full reaches it; another CA, the system roots, a name not in the certificate and a server without TLS are refused; a server that accepts and stays silent (with TLS or without) times out. Follow-ups: channel binding, client certificates, a CI Postgres with TLS on; make reads consistent with errors: read and search return `"orders": []` for a `children`/`ref_many` field into a model the caller cannot read, while a filter or sort on it says the field does not exist (decisions 7 "Unreadable looks missing in errors") |
| C3: per-lane limits, writer wait, cancel on drop | merged (#44, 6e0a06e; branch `feat/db-limits`; decisions 8 "Limits per lane"): zn-sql `db/limits.rs` (`Limits` as startup options for every lane, read back once per connection with `server_version_num`: other values `ZN-S326`, a server older than 18 `ZN-S328`; `Waits`, `Opening` in the `BEGIN` text with no statement more; `DbConfig::requests|jobs|install|check|check_requests|check_jobs`, the decisions 8 defaults as named constants) and `db/lane.rs` (point readers shared and never cancelled, range reads on leased scanners, writers; waits bounded by `Waits::connection` with a per-tenant share, `ZN-S327`; a dropped `Tx` or range read aborts its connection's driver so the socket closes with the statement in flight and the backend stops within the client check; single-flight reader reopen, 100 ms to 5 s full-jitter backoff, `ZN-S320` fail-fast; `Db::lanes` metrics); `DbError::Ended` (`25P03`/`25P04`/lost inside a transaction); `Control::connect_with`, `Admin::connect_with` (`Admin::connect` stays unbounded for test setup). zn-server: the `ZN_DB_*` settings, request, job and install pools (13 connections per process, owner question 3), `check_requests` against `ZN_REQUEST_TIMEOUT_MS` at start, `ApiError::db` answers `503 ZN-H452`/`ZN-H453`, `409 ZN-H454` with `Retry-After`, `503 ZN-H419` for an ended transaction, each API request in a span with its route; the job batch is the tenant's share. zn-cli pools on the install bounds; zn-install retries with jitter, DDL `lock_timeout` 3 s with five retries (zn-schema `LOCK_TIMEOUT_MS`). Gate: `tools/check_repo.py` limits check. Tests: unit (limits text, every `check` refusal at and past its limit, `Opening` text, readback mismatch, version 179999 vs 180000, the fair gate, backoff, mapping rows), live `crates/zn-sql/tests/limits.rs` (each lane's settings as applied, a 3 s point read ends at 2 s with the reader answering right after, a dropped range read and a dropped transaction stop on the server within 1.5 s, a held row fails a write in 2 s, every writer leased refuses after 1 s, a tenant at its share waits while another gets the last writer, scanners shared per tenant, an opening for one transaction, idle and overlong transactions ended, five callers on a closed reader reopen once) and `crates/zn-server/tests/limits.rs` (a held-up search never delays a form read, open loop; `409 ZN-H454`, `503 ZN-H452`, `503 ZN-H453` with `Retry-After`); `roundtrips.rs` budgets unchanged. Next: F1 job fairness on `Opening` and `DbConfig::jobs` (one statement fewer per job). Review fixes (rev44): a census per leased lane bounds refills and lazy opens to the lane size; a returned connection wakes only its tenant's waiters; concurrent failed opens double the backoff once; the `Migrator` opens on the owner bounds (statement bound off) and closes its socket on drop; a read's `55P03` is `DbError::ReadLocked` (`503 ZN-H452`), a connection lost at `ROLLBACK` `DbError::Ended` (`503 ZN-H419`), a server of 16 or older `ZN-S328`; every retry runner sleeps the jittered `Retry::wait`; zn-auth answers `Retry-After` from `DbError::retry_after`; the zn-testkit pool has 3 scanners (7 connections, `max_connections 300` in CI and `dev/compose.yaml`); the gate catches aliases, raw opens and early test modules. Review fixes (rev44b): a connection lost at `COMMIT` is `DbError::CommitUnknown` (`ZN-S329`, `503 ZN-H455` with no `Retry-After`: read before repeating; owner question 4, idempotency keys, comes later), a `COMMIT` the server refuses keeps its connection, a `BEGIN` on a dead idle writer drops it before opening a new one (live: a full 1-writer lane recovers), a lease's wait and open share the connect bound, `LaneStat.open` is real for the readers, `ApiError` carries `Retry-After` from `DbError::retry_after`; the limits gate matches paths not calls (function references, `r#`, `<T>::`, `type` and cross-file aliases), blanks nested comments, fails closed on a test module that never closes and refuses tokio-postgres's own connect outside `db.rs`; CI checks `max_connections` is 300 after the restart. Review fixes (rev44c): merged main (#43, #46); the `COMMIT` runs in its own task so a cancelled caller never cuts it short, and a request past its deadline after its `COMMIT` was sent answers `503 ZN-H455` (`CommitWatch`; live in zn-sql and through the API); the gate catches `<path::DbConfig as Trait>::` and generic `type` aliases. **Release note:** the DDL lock text in every plan script changed (`SET lock_timeout = '2000ms'` to `'3000ms'`), so every plan SHA changes: approvals of R2/R3 plans (`--confirm-risk <sha>`) issued before this upgrade must be issued again. |
| Contract C1a: formula `Expr` in the query model | merged (#43, f2ebdba; branch `feat/formula-expr`; unit tests in `render/tests/expr.rs`, live tests in `tests/formula.rs`): `zn_sql::query` `Rounding`, `Expr`, `Related`, `Rows`, `Sum`, `Recompute`; `Insert` gains `alias` and `computed`, `Update` gains `computed` (every literal in the workspace passes empty lists); `render/expr.rs` renders exact decimal arithmetic (division by `div`/`mod`, never `/`; `half_up` as `round`, `down` as `trunc`, the other modes and every division in `OFFSET 0`-fenced subqueries), same-row formulas inside the `INSERT`/`UPDATE` that writes their inputs, and `render::recompute` / `Tx::recompute` (one statement per owner model and formula group, unchanged rows not written, `version` untouched); `Expr::Col` carries the column's declared type (`Stored`) so a same-row formula reads a new value as stored; `MAX_EXPR_NODES`, `MAX_EXPR_FENCES`, `MAX_STATEMENT_NODES`, `MAX_LITERAL_DIGITS`; `ZN-S311`-`ZN-S313`. C1b fills `Stored` from the field kind. Not wired into the server yet (C1b, C4). Open item for C4c: `Recompute` with `rows` TRUE stays allowed in zn-sql (it recomputes every row of the tenant); the 10,000-row fan-out cap of decisions 4 sends a larger recompute to a job |
| Contract C1b part 1: formula rounding `mode`, SDK, shared vectors | merged (#50, b5abe19; branch `feat/formula-sdk`): manifest `mode` (`half_up` default, written only when not the default) on `mul` with a scale, `div` and `round`, refused elsewhere by the schema and by `zn check` (`ZN-E272`, also an explicit `half_up`); formula scale at most 255 (`MAX_FORMULA_SCALE`, zn-engine `MAX_SCALE`); zn-engine `OpNode.mode: Option<Rounding>`; SDK `times(x, scale, mode)`, `div(x, scale, mode)`, `round(scale, mode)`, a wrong argument count refused (`ZN-M047`), the bundle's evaluator cuts by the mode. `spec/vectors/formula.json` (3,040 ops, 320 formulas; scales up to 255) generated by `tools/formula_vectors.py` (Python `decimal`, checked against exact fractions inside the generator), gated by `tools/check_repo.py` (byte for byte) and passed by `@znova/sdk/decimal` and the bundle's evaluator (`packages/sdk/test/formula-vectors.test.ts`). The Rust and SQL consumers are `formula-engine`'s (C1b part 2) |
| C1b part 2: formula scale checks, engine compile, Rust evaluator, SQL on the vectors, delta recompute | merged (#56 in the earlier private repository; with the 2026-12-05 scale amendment; decisions 4 "Formula scale checks, compile and the Rust evaluator" and "Delta recompute"): `zn_logic::decimal` (`Dec`, `Big`: own exact decimal, base-10^9 limbs, Knuth division, the six cuts, Postgres `numeric`'s range) and `zn_logic::formula` (`eval`, `eval_into`, `RowSource`, `Fault`) pass every `ops` and `formulas` vector, and `zn-sql/tests/formula.rs` renders and runs every vector on Postgres 18 as `zn_app` (the hand-built table is gone); `zn check` refuses a formula whose result scale does not fit its field (`ZN-E270`, `ResultScale`, `Formula::scale`), one over 32 literals, 256 rendered nodes or 32 fences with the same-row formulas it reads inlined (`ZN-E271`), a node scale above 255 (`ZN-E273`, was `ZN-E230`), and formula cycles (`ZN-E275`); the checks live in `check/formula.rs`; `Compiler::formula` (`compile/formula.rs`: `Stored` from the field kind, `Related` hops, `Sum` over children and links, non-stored formulas inlined) and `Plan::formulas` (compiled once, dependency order, nothing sent). Delta recompute: `zn_logic::formula::delta`, `zn_sql::query::Adjust` / `Tx::adjust` (one statement per 10,000 owners), the warning `ZN-E296` (a stored sum reading through a ref), and a 1,000-step property test against a full `Recompute` (`zn-logic/tests/delta.rs`). Nothing in zn-server calls `Compiler::formula`, `eval` or `Adjust` yet (C4c, C4d) |
| Authoring contract: one file per model, typed conditions, sandboxed build | merged (#40, c542d73; decisions 4 "Module authoring"; details in background item 5): SDK `model()` / `extend()` with sections, typed model ids, conditions interpreted from source (no module code runs while recording), actions with `when` (row-locked) and `writes`, access `follow`, `ZN-E230`-`ZN-E236`, `ZN-M047`-`ZN-M055`, `ZN-M092`-`ZN-M094`, `ZN-H427`; modules/base and the spec examples moved to it |
| Build hint: a `get` compute that is only arithmetic | merged (#6, 2319507; decisions 4 "Module authoring"; review rev6 fixed): `zn-build` warns `ZN-M111` with the formula that would run in SQL; `packages/sdk/src/arithmetic.ts` is an allowlist over the TypeScript syntax tree of the ZN-M092 parse (no new parser; only top-level `export const` `model()`/`extend()`; only the `@znova/sdk/decimal` helpers, no operators), confirmed against the manifest (`decimal`/`money` columns, the formula records through `recordFormulaSource` and fits the field's scale like ZN-E270); bounded (`MAX_HINTS` 50 per folder, `MAX_HINT_FORMULA_CHARS` 500, `MAX_HINT_DEPTH` 32; line numbers by a table), the parser's hint list checked entry by entry; the first warning channel of the SDK build (`BuildWarning` in `errors.ts`, `BuildResult.warnings`, printed by `cli/build.ts` on stderr, no change to the manifest or the exit status); tests `packages/sdk/test/arithmetic.test.ts` |
| C5a: answer budget | merged (#45, 67c0d5c; decisions 3 "Answer budget"): cells counted before sending (`Read::cells`, `ZN-S332`), `related_limit`, no `ref_many` in the default selection; its refusals (`ZN-H450` for a big read, `ZN-H402` for a large `limit`) were replaced by pages in #48 |
| Fix: pin-project-lite | merged (#46, 4b11949): 0.2.19, every older version was yanked |
| Docs: owner's scale decisions | merged (#47, 4c1e4af): cell id ranges, partitioning, cross-tenant functions, migrations out of startup, routing, realtime, and no data caps (decisions 2.3, 3, 5, 7.1, 8, 11, 12; rule 18) |
| No data caps: pages, keyset cursors, show more | merged (#48, 44690e4; decisions 3 "No data caps", 7.1; details in background item 11): pages cut to the answer budget with `next`/`after` cursors (`ZN-H457`), related lists paged per field, company sets of any size, operator settings `ZN_ANSWER_CELLS`, `ZN_PAGE_MAX`, `ZN_RELATED_PAGE_MAX`, `ZN_COMPANIES_INLINE`, `ZN_CURSOR_MAX_BYTES` |
| F1: job fairness across tenants | merged (#54 in the earlier private repository, 72c5b83; decisions 2.3, 8, 12): `crates/zn-fair` (fair semaphore: a cap per key, a key at its cap never holds up another, grows before acquires); zn-jobs slots on it (one per job writer, `ZN_JOBS_PER_TENANT`, `ZN-J708`), the loop in `serve.rs` (due tenants through `zn_due_tenants`, three resume markers moved only past tenants served and never past a half's own answer, a tenant at its share counted served for the job halves, no batch wait, the tick and the lease bounded but never the commit, `ZN-J709`/`ZN-J718`, jobs cut at shutdown released, `ZN-J710`); overdue rows bounded (ticks wait at most 2 s for a lock, failed ticks deferred, crons with no next firing parked, unknown schedules deferred, owed ticks settled by the ending job even when it panics, the window sized or `ZN-J720`); schedule state written by the install executor; missed firings of a held or suspended tenant run once on admission; the lease read once from two index-ordered branches (`jobs-0002-lease`; fixes the `deadline.rs` flake); spread firings (`ZN-J719`); 64-bit tick lock; full jitter; logs with code and digest only. Gates added: `crates/zn-jobs/tests/budget.rs` (a visit 10 statements, each job 5) and the plan gate `crates/zn-sql/tests/queue_plans.rs` (1,000,000 ready jobs: a lease of another kind and the busy check under 100 buffers; it found the busy check scanning the whole backlog, now `LATERAL ... LIMIT 1` probes). Server poll budget in `crates/zn-server/tests/jobs.rs` (idle 1 statement at 1 and with 1,000 more tenants, a page with a due tenant 2; `zn_server::jobs::due_listing`). `ZN_JOBS_DUE_PAGE` (100) and `ZN_JOBS_VISIT_MS` (10 s) are settings (`ZN-J721`, `ZN-H430`; decisions 2.3 records why the other constants stay). Among 1,000 tenants a due job runs within 2 polls (`crates/zn-jobs/tests/window.rs`). The tick enqueues its firings in one statement and writes its states in one (`queue::enqueue_all`, `queue::set_schedules`): 6 statements for new schedules, 8 for due ones, the same for 1 and 50 schedules (`budget.rs`). An owed tick runs when the at-share tenant's job ends or panics (`fairness.rs`; gauge `Worker::owed_ticks`); the bound of a schedule page full of at-share tenants is recorded in decisions 2.3. Next: merge #54. |
| Gates: zn-egress before its first caller (audit2 E1-E4, E6) | merged (#60, 85814cf; branch `feat/egress-gates`; decisions 7.2 "One answer for an unreachable public address", "Shared bounds", "Cross-origin redirects", "Operator blocked ranges", 12): a public destination that is blocked, unknown, refusing or silent answers one `ZN-G821` naming nothing (cause in the warn log); required `Caller` (Operator | Tenant) in `Request::new/get/post`, `connect_checked_for` (own `Tenant(i64)`); `Settings` (every limit named, ranged, tested at each edge): resolver slots 32 / 8 per tenant with a slot held until the lookup really ends (`resolve_hold` 30 s; `ZN-G822`), failed-name cache (60 s, 4,096 names, public only), requests 256 / 32 per tenant / 64 per origin / 16 per tenant and origin, 8 per origin reserved for the operator (`ZN-G824`), body bytes in flight 512 / 256 MiB reserved before reading with trusted-length allocation (`ZN-G823`), breaker per caller and origin (5 caller-independent failures, connect timeouts above 1 s only, 30 s + jitter, `ZN-G825`); a total timeout while connecting is `ZN-G821` too; cross-origin body resends and operator redirects off-origin refused unless allowed (`ZN-G826`); `Egress::with_blocked` (`ZN-G827`); `Egress::stats`; `tests/budgets.rs` (byte-identical answers, 1,000 sends against a 10 s resolver use 32 slots and the rest fail fast, a tenant at its share does not delay another, a cache hit costs no lookup, shares at the limit, 16 x 8 MiB downloads through 16 MiB with resident memory measured, breaker open, refuse, trial) and the log canary extended. E5 (connection reuse) stays with AI egress (ai-design 7.3). Next step: expose `zn_egress::Settings` as `ZN_EGRESS_*` server settings (range-checked, CLAUDE.md, decisions 8) when the first caller (mail, webhooks, AI, files) builds an `Egress` |
| Mail M0-C1: effect jobs | merged (#58, 726985e; branch `feat/effect-jobs`; decisions 2.3 "Effect jobs", 12): `zn_jobs::EffectHandler` (claim in its own transaction on a writer slot, perform with no transaction on an effect slot, record always, even after a lost lease), `Finish::Done`/`Later` (`zn_sql::queue::later`: no attempt spent, at most a week, `ZN-J713`), `OutcomeSink`, `EffectKeys` (a stable key per unit for the receiver's deduplication; at least once), record tried 3 times then `ZN-J714`, `ZN_JOBS_EFFECTS` 64 and `ZN_JOBS_EFFECTS_PER_TENANT` (`ZN-J715`, `ZN-H430`, `Worker::effects`), caller-carrying `zn.*` kinds (`enqueue_caller` host only, `ZN-J716` on the module path, the user reloaded through `Callers`, `ZN-J717`; the server's reader is the sign-in principal reader, `zn_server::jobs::enqueue_for`), held or suspended tenants run no effect or caller kind. Review fixes on #58: effect keys from the unit's own identity (never its claim position), every effect phase holding a writer slot pays the owed tick, a claim with no writer slot or connection within its bound is put back with its attempt given back, the record's slot wait inside its visit bound, record panics caught, `MIN_LATER` (1 s), last-attempt units stay the handler's (documented), the effect lease pipelined with the plain one (11 statements in 8 for an idle visit with both kinds), the caller reload budgeted (3 in 1). Tests `crates/zn-jobs/tests/effects.rs`; effect budget in `tests/budget.rs` (20 statements in 16 round trips, the same at 1 and 100 units). The record's finish rides its `COMMIT` since MR-5 (the claim keeps its own `COMMIT`: its statements are the handler's). Next: mail M0-C2 (partitions), M0-C3 (egress TLS and DoH), M0-C4 (TypeScript manifest and SDK). |
| Gates: fair shares and bounds in zn-auth and zn-runtime | merged (#61 in the earlier private repository, a548b23; audit2 C1, C3, C4; audit 2.3, 3.4 partly, 4.8; decisions 2.1, 7.1, 8, 12): the principal cache sharded per tenant (a forget of one tenant never discards another's put; `forget_tenant` empties one shard, `forget_user` scans one) and bounded in bytes and entries (`ZN_AUTH_CACHE_BYTES` 256 MiB, `ZN_AUTH_CACHE_TENANT_BYTES` 32 MiB, `ZN_AUTH_CACHE_TENANT_ENTRIES` 12,500; a tenant at a budget evicts its own least recently used through an ordered index, an entry too large is only not cached, never refused; a prune never removes a shard a put or forget holds); sessions touched once 10 % of the idle window has passed (`ZN_AUTH_TOUCH_PERCENT`; a read inside it writes nothing, cached or not); the hash pool on `zn-fair` with a share per tenant (`ZN_AUTH_HASH_PER_TENANT`, `ZN-A532`), locked logins pass the same admission, and `failure_floor` covers `ZN-A505`/`ZN-A532` (closes the batch B follow-up); `/auth/me` lists `ZN_COMPANIES_INLINE` companies with `companies_count`, `companies_more` and the keyset cursor `companies_after`; sandbox calls carry the caller's deadline (`ZN_LOGIC_DEADLINE_MS`; `ZN-L609` expired in the queue, `ZN-L611` late at submit), a call whose caller is gone never runs, a tenant queues at most `ZN_LOGIC_QUEUE_PER_TENANT` calls per engine thread (`ZN-L610`), a running call gets `min(its CPU limit, deadline - now)`, and a request's logic calls take the request's deadline when earlier (`zn_logic::runtime::within`); `Pool::stats`, `Auth::cache_stats`, `Auth::hash_stats`; `zn_testkit::fairness`. NQ 2's company caps dropped (owner: no cap). |
| R1 + R3: recompute page size setting and the page row lock | merged (#4; decisions 5 "Recompute pages", 12): `zn_install::PageRows` (`crates/zn-install/src/pages.rs`), `ZN_INSTALL_PAGE_ROWS` (2,000 by default, chosen by the benchmark; 1 to 10,000, `ZN-M110`) read by the server's start, `zn migrate` (`--page-rows` overrides it) and `zn tenant create`; a recompute page locks its rows as it reads them (`FOR NO KEY UPDATE`, id order) and waits for a held row at most `ZN_INSTALL_PAGE_LOCK_MS` (`zn_install::PageLock`, 500 ms or a quarter of `ZN_DB_LOCK_TIMEOUT_MS`, below it, `ZN-M112`), then rolls back and is retried with the same total patience, so a user's edit of a row it holds gets no `409` while the page's compute and write stay under about 1.5 s (pages near 10,000 rows weaken this: 1.1 to 1.5 s measured); it splits its write when its values pass 65,535 bind parameters; each tenant reports its pages, longest page and compute call and lock retries (`Paging`, logged and printed by `zn migrate`); the benchmark `crates/zn-install/examples/recompute_pages.rs` (1,000,000 rows, page sizes, with and without the lock, longest compute per page size). Tests: limits of both settings in zn-install, zn-server and zn-cli; a page waits for an edit in flight and computes from it; an edit of a row a waiting page holds gets no lock timeout; statements per page the same at 1 row and a full page, one more per extra write part (`zn_sql::meter`); a page past the 1 s compute deadline (wall time) stops the run with `ZN-M081` and the next run resumes there (since replaced: halve the page, then hold only the tenant, row "Recompute deadline"). Follow-ups: pages sized by work (200 to 500 ms) instead of rows, proposed in the PR; one statement less per page if zn-logic builds a batch from rows already read; the runtime's docs still call its wall-time deadline a CPU deadline (decisions 2.1, the `ZN-L601` row) |
| R2 + RT-8: skip tenants already up to date, a one-thread install pool | merged (#8, 9aa462b; branch `feat/startup-skip-unchanged`; decisions 5 "Tenants already up to date", "The data half's engine pool"): the control table `zn_tenant_sync` (owner only, migration `install-0005-sync`, `crates/zn-sql/src/control/migrator/sync.rs`) holds the key of the target each tenant last finished (`crates/zn-install/src/sync.rs`: code version with the SHA-256 of the data half's own sources, demo flag, sweep schedule, every manifest SHA-256, every shipped file a run loads); a run finds the tenants already up to date in one statement, reads holds only for the others, forgets their targets before moving them and records the ones moved in one statement at the end; `Outcome::holds` and `Outcome::skipped` (server start and `zn tenant create` use the run's holds; `zn migrate` prints the skipped count; `zn migrate --all-tenants` moves every tenant after an older binary or a restore; the ZN-H434 start check covers `zn_tenant_sync`); the data half's engine pool has one thread and the bundle checks run off the async thread. Measured (`crates/zn-install/examples/start_tenants.rs`, 1,000 tenants): nothing to do 22,006 statements and about 5 s before, 7 (one more per 10,000 tenants) and 21 ms after; a full walk 3 statements more; peak threads 6 before, 5 moving every tenant, 4 with nothing to do. Tests: `crates/zn-install/tests/skip.rs` (nothing to do: the same 7 statements at 1 and 4 tenants; n tenants moved: 9 plus 22 per tenant, `--all-tenants` one less; manifest, logic only, module added, new tenant, another key, a run stopped part way), shipped data (a changed data file, demo files, a held tenant never skipped), the key's unit tests. Follow-ups: bounded parallel tenants under the migration lock (R5, proposed in the PR) |
| Recompute deadline: halve the page, then hold only the tenant (option B) | merged (#19, fc2c35f; branch `feat/recompute-halve-hold`; decisions 5 "Recompute pages", "A page past the deadline"): a recompute page whose compute call runs past the logic deadline (`ZN-L601`) is rolled back and tried again at half its rows on a fresh runtime (`zn_install::recompute::halve`), the size staying halved for the rest of that compute group's pass over the tenant, so a pass meets the deadline at most log2(page rows) + 1 times; a page that held one row on its first try gets one more try on a fresh runtime (`Paging::second_tries`); a page of one row still past it holds only that tenant (`ZN-M130`, through `zn_tenant_hold`: refused with `ZN-H426` on every channel) and the run moves the others; a later run that moves it releases it (same target: resumes at the row; fixed module: recomputes from the start). `Paging::halvings` per tenant (logged, printed by `zn migrate` with each hold; a held tenant's pages are logged with its hold); the deadline is the operator setting `ZN_INSTALL_COMPUTE_MS` (`zn_install::ComputeDeadline`, 1,000 ms, 1 to 30,000, `ZN-M131`; `zn migrate --compute-ms`, the server's start, `zn tenant create`); the held-tenant messages of zn-server now say "could not move its data". Round trips: a page that fits unchanged, a try past the deadline 5 statements in 4 round trips (BEGIN, locked read, batch read, ROLLBACK), counted exactly with `zn_sql::meter`. Tests: `crates/zn-install/tests/deadline.rs` (halving 8 to 4 to 2 kept for the pass and not for the next tenant; one row held while the next tenant moves in the same run, held again by the same target, resumed and released after the row is fixed; released by a fixed module; the budget; a one-row page's second try sends what a halved page sends; all at a 200 ms deadline), unit tests of the halving bound, the error mapping, the hold decision and the `zn migrate` lines. Follow-ups: the P1 hold-drop command, halve on `logic.memory` (both in the next row). |
| Releasing a hold; a page out of memory halves | done (#21; decisions 5 "Releasing a hold", "A page past the deadline"): `zn tenant release <host> --reason <text>` (`zn_install::Executor::release_hold`, `crates/zn-cli/src/tenant/release.rs`) marks the tenant's hold released (`zn_tenant_hold.released_at`) and writes the audit record (`zn_tenant_hold_release`, append-only for the application role through the new `DdlOp::AppendOnly`: code, message, held at, reason, `$USER` on the machine, the `session_user` role through the new `DefaultExpr::SessionUser`, the database's time) in one transaction as the application role, taking the migration lock with one try (`Migrator::try_lock`, new) and refusing before the migration is applied; the tenant stays refused on every channel until the next run moves it, but its hold no longer holds back the contract (`ZN-M091`), so a fixed module reaches it; a run that holds it again clears the release. Framework migration `install-0006-hold-release` (R0). Refusals `ZN-M132` (not held, or already released), `ZN-M133` (reason or operator empty or over 2,000 characters), `ZN-M134` (an install run holds the lock, or the migration is not applied yet). `logic.memory` (`ZN-L602`) on a recompute page now halves, second-tries and holds like `ZN-L601` (`InstallError::PageLimit`, `PastLimit`). Round trips counted exactly (`RELEASE` in `crates/zn-install/tests/release.rs`). Tests: `tests/release.rs` (with the upgrade from `install-0005` and the append-only grants), a memory case in `tests/deadline.rs`, the CLI round in `crates/zn-cli/tests/tenant.rs`, `Migrator::try_lock` in `crates/zn-sql/tests/control.rs`, unit tests of the text bounds, messages and the migration. Since: a control or invisible character (control characters, U+2028/U+2029, format characters) in `$USER` or the reason is refused before anything connects (`ZN-C711`), so no line of the audit record or the output can be forged; a hold's message (which can quote a module) is printed with those characters escaped by `zn tenant release` and `zn migrate`, and `zn tenant token` escapes `$USER` and the login in its log line. |
| RT-3: one install per module version, one runtime per tenant | merged (#22, b17decc; branch `perf/runtime-build-once`; decisions 2.1 "One install per module version, one runtime per tenant"): `zn_runtime::Pool` installs a module for every tenant (the registry holds one version per module: it grows with modules, never with tenants), an install of the loaded version and bytecode runs no trial and installs at the same time share one trial (`crates/zn-runtime/src/pool/flight.rs`); `zn_logic::Runtime` installs a bundle at the first call into its module from any tenant, one load at a time and each caller only until its own deadline, answers a failed load from memory for a window of 1 s doubling up to `ZN_LOGIC_LOAD_BACKOFF_MS` (30 s; `loads_expired` counts loads a caller stopped waiting for; only `logic.load` for good, never `logic.memory`; a runtime the host cannot allocate is `logic.unavailable`), and no longer reads the registry per call; each tenant still gets its own runtime, built from the shared bytecode on its thread; a runtime that hit a limit is still discarded and rebuilt (`ZN-L601`). `PoolStats::builds`, `trials`, `trials_shared`, exported as `zn_logic_loads_total{kind}`. Builds for N tenants of M modules: 2·N·M plus a trial per concurrent first call before, N·M + M after; tests count 1 trial and 1 runtime for 16 concurrent first calls, and one registry entry per module for 1,000 tenants. |
| RT-1: runtime cache by memory | merged (#30, 7f72f09; branch `perf/runtime-cache-by-memory`; decisions 2.1 "Runtime cache by memory", 12): kept runtimes accounted by measured memory (`LogicInstance::memory_held`) against one budget for the whole pool (`crates/zn-runtime/src/pool/cache.rs`; `ZN_LOGIC_MEMORY`, 4 GiB), least recently used idle runtimes of any thread evicted (other threads' through an inbox), a share per tenant (`ZN_LOGIC_MEMORY_PER_TENANT`, an eighth) whose own runtimes go first, growth too fast to measure caught by a re-measure once a tick, `ZN_LOGIC_THREADS` (cores up to what the budget holds) and `ZN_LOGIC_IDLE_MS`; `PoolConfig::max_per_thread` removed; gauges `zn_logic_runtimes`, `zn_logic_runtime_bytes`, `zn_logic_runtime_bytes_unfreed` and `zn_logic_evictions_total{reason}`; bench `zn-runtime/pool_call` (baseline seeded from the PR's first CI perf run: 24,298 instructions and 10 heap blocks a call). 100 tenants round robin: 1.00 builds a call and p50 0.89 ms before, 0.10 a call (10 rounds) and p50 77 us after; 1,000 tenants the same |
| MR-7: recompute page time budget | merged (#33, 767fba8; branch `perf/recompute-page-budget`; decisions 5 "Recompute pages", "Page budget"): `zn_install::PageBudget` (`ZN_INSTALL_PAGE_BUDGET_MS`, 500 ms or a quarter of `ZN_DB_LOCK_TIMEOUT_MS` if shorter, 1 to 60,000, `ZN-M145`; `zn migrate --page-budget-ms`, the server's start, `zn tenant create`): a page timed from its locking read to its commit past the budget commits what it did and the next pages take half the rows it held, four calm pages (within half the budget) double them back up to the ceiling the compute limits left, a page of one row only counts; each statement of a page of more than one row runs under the page lock wait plus the budget, at most `ZN_DB_LOCK_TIMEOUT_MS` less 1 ms (in the `BEGIN` text), a cancel (57014) halves, a page of one row keeps the install bound (`Paging::overruns`, `growths`, `cancels`, logged and printed). No statement more per page. `zn_server::config::Config::install_options` builds the executor's options for the start, `zn tenant create` and `zn migrate`. Tests: `crates/zn-install/tests/budget.rs` with a scripted clock (`PageClock::Holds`, feature `test-clock`, gated by check_repo as a test-only switch; no elapsed-time assertion) and a sleeping trigger for the statement bound, unit tests of the pacer, the bound, the clocks and each setting at its limits (zn-install, zn-server config, `zn migrate`). |
| MR-5: one lease statement per visit | merged (#51, 5c27137; branch `perf/one-lease`; decisions 2.3 "Leases", "Effect jobs", *Round trips*): `zn_sql::queue::LEASE` buries the expired last attempts and leases the plain and the effect kinds, each set with its own limit, in one statement (`queue::Ask`, `queue::Leases`, `queue::lease_item` sent with the `BEGIN` through `Db::open`); a job's completion rides its `COMMIT` (`queue::complete_held`, `ZNV01` through `zn_guard` on a lost lease, so the `COMMIT` rolls back), an effect record's finish too (`queue::release_item`, unguarded), and a release or put-back is one `Db::write`. Measured with `zn_sql::meter`: an idle visit 9 statements in 6 round trips (10 in 8 before, 11 in 8 with effect kinds), a job 5 in 3 (5 in 4), an effect job 19 in 13 (20 in 16), a release 4 in 1 (4 in 3). The budget test was flaky (4 failures in 50 runs under load in the 2026-12-16 review: the two pipelined leases took a round trip more when the second went out after the first answer); `crates/zn-jobs/tests/budget.rs` now holds the new exact counts, and its two-job visit runs on one thread with both jobs gated in step (19 statements in 9 round trips exactly; on a pool of threads a preempted task read a whole round trip in one poll, 1 failure in 20 under load). A wave is in flight in `zn_sql::meter` itself and in the observability context (`meter::hold`, `zn_obs::db::hold`, per wave), and `Tx::commit` gives the tenant's share back before it answers (decisions 8 "Round-trip budgets as built"); every route budget of `crates/zn-server/tests/roundtrips.rs` unchanged. The budget binary passed 20 of 20 runs idle and 200 of 200 under load (three busy loops on two cores; 7 of 150 failed before the fixes). `fairness.rs` proves order by counters and gates, no elapsed-time bound. The plan gate measures the backlog kind in either set. No bench covers the path (`tools/bench-baselines.json`: zn-obs, zn-runtime, zn-server host, layer, line, listener; none sends SQL). Also fixed on the way: the zn-obs line queue test reported its refused late line as a drop about 1 run in 5 (the drain thread was still in its last round); it now joins the thread first. Follow-up: `crates/zn-sql/tests/queue_lease.rs` runs `LEASE` itself with a kind in both sets (ready jobs, a plain limit below the shared kind, expired leases): every job once, one attempt each; with the `NOT IN` guard taken out the answers are the same on Postgres 18 (`f` never returns a row `p` locked in the same statement), so the guard is a second line of defence, kept. |



## Next, in order: done items (moved from the Next list; numbers kept)

1. **R1 and R3: recompute page size and the page row lock** (merged, #4). The page size becomes a named
   setting with a benchmarked default; a page now locks its rows, or writes only where the inputs still hold what
   was read, so a concurrent change is never overwritten.
2. **T1: a build hint when a `get` is only arithmetic** (merged, #6). Arithmetic belongs in a `formula`, which
   runs in SQL with no sandbox call; the build says so.
3. **R2: skip tenants that are already up to date** (owner approved the migration, 2026-12-15; merged, #8, 9aa462b, with RT-8, a
   one-thread install pool) at start and at deploy, with one statement instead of one per
   tenant. Bounded parallel tenants under the migration lock is a proposal inside the same pull request (fair
   share, load cap).
6. **Runtime, first group** (RT-1, RT-3, RT-2): RT-1 sizes the runtime cache from measured memory, not the worst
   case limit, with eviction counters (merged, #30, branch `perf/runtime-cache-by-memory`; row above); RT-3 builds a module runtime once per module version and not twice per
   first call (merged, #22, branch `perf/runtime-build-once`; row above); RT-2 makes the logic queue fair
   in run time, not only in queue places (merged, #44, branch `perf/logic-turns`; decisions 2.1 "Turns by
   run time": a queue per tenant on each engine thread, turns by start-time fair queueing on run time).
8. **SDK, first group, beside the Rust work** (SDK-1, SDK-2, with T2): build many modules in one process (one
   probe, one parser) and in dependency order, so a module never reads a stale manifest of its dependency.
   **SDK-2 merged** (#9): `zn-build` takes many folders, evaluates them all,
   then writes them in dependency order (`buildMany`; `ZN-M120` a folder or module twice or a cycle, `ZN-M121` a
   dependency neither given nor built on the module path, both before anything is written; `ZN-M121` also refuses
   a single folder whose build would not read the dependency, deliberately); a dependency built in the run is read
   from its own folder before the module path, and a differing copy on the dependent's module path is `ZN-M120`;
   `pnpm build:modules` and `pnpm build:examples` are one process each, `zn build` takes many folders; no
   committed `dist/` changed. **SDK-1 merged** (#11, branch `perf/sdk-build-many`):
   one parser process reads a batch of folders (`readFolders`: at most 16 folders and 32 MB of source per batch,
   hints and answer size still per folder) and the startup probe runs beside the copies and their check; each
   folder keeps a sandbox of its own. The 5 examples: 25 processes on
   `main`, 17 with SDK-2, 9 with SDK-1; wall time 8.5 s, 6.2 s, 4.4 s (medians, numbers in the PR). Both follow-ups
   done in the T2 PR (branch `perf/sdk-build-skip`): a batch's folders are read only when the batch is sent (the
   parent holds one batch of sources at a time), and the batch bounds are the settings
   `ZN_BUILD_CHECK_BATCH_FOLDERS` / `ZN_BUILD_CHECK_BATCH_BYTES` (`ZN-M122`).
10. **T2: skip modules whose sources are unchanged and build independent modules in parallel**, keeping
    `pnpm build:modules --frozen` exact (a skipped module is still proven equal to its committed `dist/`).
    **Merged** (#17, 93a2ec7; branch `perf/sdk-build-skip`; decisions 4 "Build cache and parallel sandboxes"): up to
    `ZN_BUILD_SANDBOXES` sandboxes at once (`inTurn`, first failure in order wins); a module whose inputs (folder,
    SDK and its `spec/` schemas, Node, TypeScript, limits, the manifests and lockfiles of what it reads) and
    outputs match its stamp is reused and printed `unchanged`; stamps live in `ZN_BUILD_CACHE` outside the
    repository, a folder per stamp format, pruned only where a `CACHEDIR.TAG` marks it as ours, and a folder
    another user could write to is not used; CI sets the cache `off`, so it always builds and proves the bytes;
    `--rebuild`; `ZN-M122` (settings), `ZN-M123` (cache warning); `zn build` passes the `ZN_BUILD_*` settings
    and `XDG_CACHE_HOME` through; sandboxes default to the processors, at most 4. Review rev17 fixed in the PR.
26. **SQL-14: `id` and the nulls of an all-descending order** (design: decisions 3 "Tie-break and nulls of a
    descending order"). The appended `id` turns descending when every term
    is descending, and such an order of never-null terms sorts `NULLS FIRST` on every term: the exact reverse of
    its ascending twin, so a backward scan of an ascending index serves it with the row comparison. Measured on
    1,000,000 rows: a caller's `-d` went from 7,272 buffers and 191 ms (a sort of the whole tenant) to 8 buffers
    and 0.16 ms; a page deep in a 50,000-row tie group from 229 buffers to 4. Old cursors of orders whose appended
    `id` flips answer `ZN-H457`; no shipped index changes. Done, merged (#133; decisions 3 "Tie-break and nulls
    of a descending order", *As built*): `registry::never_null` shared by the compiler, `paths` and the cursors;
    measured again on 1,000,000 rows, `-id` 15,400 buffers and 484 ms to 8 and 0.10 ms, `-d` 15,400 and 339 ms to
    54 and 0.11 ms; statement counts unchanged.
39. **RUSTSEC-2026-0709** (2026-12-21; `main` red on cargo-deny and the daily scan). rquickjs-sys 0.14.0 vendored
    QuickJS-ng `3a50dc5`, without six upstream memory-safety fixes; two (use-after-frees in `Map`/`Set`
    `clear` and `FinalizationRegistry.prototype.unregister`) are reachable from plain JavaScript and are a full
    escape from tier 1. Fix: rquickjs, rquickjs-core and rquickjs-sys 0.15.0 (published 2026-11-27, past the
    cooldown); the vendored `quickjs.c` was checked to carry both fixes.
    - `tests/conformance/advisories.rs`: the upstream regression shapes of `b15a5f1` (`Map`/`Set` `clear` with
      a pinned deleted record, repeated so freed records are reused), and `FinalizationRegistry` and `WeakRef`
      absent, as globals and as a property of any global. The other four fixes need direct `eval` (absent) or
      generator and atom internals, covered by the bump alone.
    - 0.15's `CString` is WTF-8 with a safe `as_bytes`, so `raw::cstring_bytes` and its unsafe block went
      (decisions 2.1 "Unsafe": two blocks now).
    - Limits re-checked against 0.15's source: memory limit and interrupt handler unchanged (the interrupt
      counter moved to the context, still every 10,000 ticks; one context per runtime); `set_max_stack_size`
      reads above 16 MiB as 0 (also in 0.14), so `Limits::validate` now refuses a stack limit over
      `Limits::MAX_STACK_BYTES`. `Promise::finish` now rethrows a failed job instead of dropping it (a module's
      load evaluates no jobs before its promise settles). No new crate feature.
    - Engine change: QuickJS-ng now makes every `InternalError`, "out of memory" included, uncatchable, so
      logic can no longer catch running out of memory; the conformance case is now
      `out_of_memory_is_not_catchable` (`logic.memory`, runtime retired; decisions 2.1 "Codes").
    - Bench baselines from CI's measured numbers (the engine moved them): `zn-runtime/instantiate` 279 to 280 heap
      blocks and 20,739,681 to 20,184,953 instructions per iteration; `zn-runtime/pool_call` 25,829 to 26,279
      instructions (+1.7%). The extra block comes with 0.15 (same code path, engine only): rquickjs-core 0.15
      boxes one `ContextOpaque` per context (`context/owner.rs`), which 0.14 did not have, and each runtime
      has one context. Merged (#160).
    - Follow-up (review of #160): an uncatchable error skips the logic's `finally` blocks, so a call that met
      one anywhere now retires its runtime whatever its code (`errors::classify` and `errors::discard_pending`
      set the call's flag, checked after each read of an error, since a later getter's throw replaces a pending
      uncatchable one); every engine message starting "out of memory" is `logic.memory`, and an `Error` logic
      throws with such a message stays `logic.error`. Conformance: `string_too_long_retires_the_runtime` (a rope
      doubled past 2^30 - 1 characters, `logic.error` with about 1 MiB held) and
      `regexp_out_of_memory_retires_the_runtime` (`replace` of a backtracking regexp under 16 MiB, "out of memory
      in regexp execution"), both failing before the fix; `stack_overflow_at_the_maximum_limit` (deep recursion
      at `Limits::MAX_STACK_BYTES` on a 48 MiB thread is the catchable `logic.error`);
      `internal_error_stays_unreachable` (`InternalError` unreachable, also through a load-time job, whose
      uncatchable error runs neither `finally` nor a rejection handler while the load succeeds and the runtime
      is kept: no call data exists yet). Merged (#356).

## Decisions made during batch A reviews (recorded or to record on merge)

- Access is monotonic: adding a role never removes rows (engine branch records it in decisions.md).
- Filters are two-valued: `not`, `!=`, `not_in` keep empty values; In [] is false, NOT IN [] is true.
- Reserved SQL words are allowed as field names (identifiers are always quoted).
- `pii` is required on string-like, json, file, date and datetime fields.
- Primary keys and identity sequences get names from `physical::object_name`; `__` is banned in entity and
  field names.
- Own vocabulary: people and organisations are `contacts:contact`.

## Findings that shape the next code

- The RLS tenant setting cannot share an implicit transaction with the statement through the Postgres
  client's public API: every call sends its own Sync. Reads use a single statement that sets the tenant
  in a subquery; writes use a short explicit transaction (they need one for the outbox row anyway).
  Proved as `zn_app` in `crates/zn-sql/tests/rls.rs` (also 400 pipelined reads for two tenants on one
  connection) and `tests/plans.rs` (thousands of rows, planner settings toggled, plan shape checked).
- Measured 2026-11-21 on the dev laptop under load (`cargo run -p zn-sql --release --example measure`):
  bare round trip 94-130 us; scoped read (one statement) 340-590 us sequential, 125-175 us/op at 32
  concurrent tasks; the same read as BEGIN/SELECT/COMMIT 465-740 us and 140-230 us/op; a write
  transaction with one insert 1.3-2.1 ms sequential (commit flush), 0.45-0.65 ms/op concurrent. Server
  time of the read is about 0.11 ms warm (0.075 ms planning), so a per-connection statement cache and
  a client-side profile are the next speed levers. Cloning a 20k-row test database: WAL_LOG 76-246 ms,
  FILE_COPY 87-387 ms; the testkit uses WAL_LOG.
- `set_config` is parallel-unsafe, so scoped reads never get a parallel plan; large reports may want
  the transaction path instead.
- Tests in other crates use `zn_testkit::TestDb` inside one `zn_sql::block_on` around the test body,
  so they need no tokio dependency.
- The development database role is a superuser, which bypasses RLS: isolation tests must run as a
  non-superuser role.
- Cargo honours the 7-day cooldown only on the pinned toolchain; build inside the repo.
- The engine backslash-escapes `%`, `_` and `\` in `contains`/`icontains`/`starts_with` patterns, and the
  `zn-sql` renderer emits `ESCAPE '\'` on every `LIKE`. `not_in` always compiles to `NOT IN ... OR IS NULL`
  (two-valued, and safe while a column is being made required).
- `physical::Catalog` has no iterator, so the planner cannot see tables of models, or columns of fields,
  retired in earlier releases; reusing such a name is caught only by Postgres at apply time.


## System reviews: older rows (moved from the System reviews table)

| Date | Kind | Areas | Result |
|---|---|---|---|
| 2026-12-14 | read-only code review (nothing built or run) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI, docs and security | about 55 findings ranked P1 to P3; the P1 items are in Next above |
| 2026-12-16 | measured (a scratch database of 50 tenants, one with 2 million rows, dropped after; runtime, jobs and server load; clippy and 1648 tests over the workspace; CI timings) | SQL and install at scale, runtime jobs and server, everything built and tested, re-check of the 2026-12-14 items (14 fixed, 3 in pull requests, the rest open) | 39 findings (34 measured, 5 new from the re-check); the P1 items are Next item 17 |
| 2026-12-17 | read-only code review (nothing built or run) | six areas: SQL and engine, runtime and jobs, server and auth, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-14 and 2026-12-16 items | about 70 findings ranked P1 to P3; seven P1 (Next 19), CI ones fixed in the review's CI pull request |
| 2026-12-18 | measured (scratch databases of 1,000,000 job and keyset rows and 100,000 tenants, dropped after; clippy and 1,914 tests over the workspace, all passing; CI timings over 30 runs; bundle sizes and test times) | six areas: SQL and engine, runtime and jobs, server and auth, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-17 items | closed: COMMIT counted once, stale status rows, the CI test step rebuild; P1 in Next item 21 (holds refreshed while serving, `Debug` of secrets, the `ZN-M051` scan, the row-comparison keyset, the tenant cache on suspend); about 20 P2 |
| 2026-12-18b | read-only code review (nothing built or run; `check_repo`, `guard` and the TypeScript tests read only) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-18 items (holds, `Debug`, tenant cache, filter limits, trusted proxies done; readiness, the request-key meter, rule 20 metrics, SDK-5, SQL-13 open) | 51 findings, none ranked P1 by a reviewer; the lead ranked six P1 (Next item 22); the flaky headroom test that turned `main` red fixed in #76 |
| 2026-12-19 | measured (scratch databases of 100,000 tenants, 1,000,000 records and 100,000 companies, a fresh `zn migrate` with two tenants for isolation, a scratch HTTP server for the write window, all removed after; workspace clippy clean; the workspace tests are CI's full run on the same commit, green; CI timings over 30 runs) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-18b items (reserved names, append-only keys, the isolation list, the `Debug` gate, job permissions, readiness, suspended admission, the data checker's links done; SDK-5, SQL-13, AUDIT-1, the status-row gate, rule 20 metrics open) | 43 findings; tenant isolation measured clean on every role; five P1, two ranked by the lead (Next item 23); the CI run of #90's merge was red on a GitHub network error and passed on a rerun |

## Waiting on the owner: decided by the lead (moved from the Waiting on the owner section)

Decided by the lead under autopilot rule 2 (2026-12-17), no longer waiting: SV-12(a) (decisions 8 "Per tenant
without tenant labels"); SDK-12, the base module gaps (company parent cycle check, case-insensitive login
uniqueness, one base unit per category, a user without companies reads themselves), Next item 20.

No longer asked (lead, 2026-12-28, after SE1's measurements in #457): Search SE6's second exception to rule 8
(decisions 7.21 part 4). SE6 is a pre-scan of tenant-led sign vectors, so every index stays led by `tenant_id`; the
question comes back only if a one-tenant HNSW index is ever built.

## Next list and background: longer summaries (moved from status.md 2026-12-22)

Verbatim, before the item summaries were cut to one to three lines.

## Next, in order (resume here)

**The improvement queue comes first (owner, 2026-12-14: "whatever is best for speed and good in design").** Each
item is its own pull request in the standard flow, with its docs in the same commit. One compiling Rust builder at
a time, a TypeScript builder beside it. Speed findings are measured before and after (statement counts, bench gate
numbers, memory); a cache or a rewrite is never built on a guess. What waits on the owner is listed once, in
"Waiting on the owner" below. Migrations and module version bumps no longer wait (owner, 2026-12-15; CLAUDE.md
"Autopilot mode").

Order of work (items 1, 2, 3, 6, 8 and 10 are done, in `docs/status-history.md`; numbers kept, others cite them):

4. **CI-1, CI-2, CI-3**: Merged (#7, CI-7 2026-12-17). Open: what the CI test step rebuilds (cache, build and run
   split). (detail: Next 4)

5. **Server, first group**: Merged (#15, #16, #18, #35). Open: a schedule-page scope refusal test, a `host` bench, tenant cache
   invalidation on hold or suspend. (detail: Next 5)

7. **SQL-5: an index for every declared path**: Merged (#25). Next: framework lengths for email, phone and url; stop
   an order at a required unique term and drop duplicate order indexes; nullable split scan. (detail: Next 7)

9. **R4: the per-request compile of filters, order and access rules.** Measure it first with benches in the bench
   gate; only if it is a real share of a request, compile per model and role set into a cached template. No cache
   on a guess.
11. **C1: source file and line in the manifest**, so check, install and API errors say `models/order.ts:42`. A
    contract change, made alone, after R2 and T1.
12. **Second and third groups by lane**: Mostly built (formula speed, bundles, prepared statements, gates). Remaining
   follow-up: item 18 (frozen realm). (detail: Next 12)

13. **Design notes the owner reads before anything is built:** D1 native column-wise decimal functions for the
    sandbox (decide after T1 shows what authors still write as `get`), still open; D2 built-in Rust features for
    heavy set-based work such as stock reservation, waiting for the Inventory app. D3 and D4 are decided (owner,
    2026-12-15, recommended answers; contract PR #14) and move to items 14 and 15.
14. **D3: external calls in a business flow**: Decided; contract, egress half of the secrets and gates built. Open:
   the later build steps and gate G1 (`ZN-G877` to `G879`). (detail: Next 14)

15. **D4: the OpenAPI document**: Decided (decisions 7.1). Open: the prerequisites, the generator, `GET
   /api/v1/openapi.json`, `zn openapi`, golden documents and the bench. (detail: Next 15)

16. **Formula bench in QuickJS**: Open: a zn-runtime `[[bench]]` for formula computes in QuickJS, baseline in
   `tools/bench-baselines.json`. (detail: Next 16)

17. **P1 of the measured review of 2026-12-16**: Mostly merged (#25, #29, #33, #35, #51). Open: MR-4 (action ops one record at a time, rule 17),
   waits for the owner; due-tenant discovery from the oldest due jobs. (detail: Next 17)

18. **P1: freeze the logic realm's intrinsics**: Merged (#34, #38, #39, #40). Open: three residues of the realm freeze
   (decisions 4 "Module code cannot replace what the bundle's libraries call"). (detail: Next 18)

19. **P1 of the code review of 2026-12-17**: Mostly fixed. Open: MR-4 (waits for the owner); `zn_install::fit` bound
   to N-1 together with the executor's rule; P2 queue (readiness rate limit or slot, audit record for password and
   session admin actions; zone lookup single flight merged (#135)). (detail: Next 19)

20. **SDK-12: base module gaps**: Built (#50, base 0.2.0). Open: company parent cycle check for a Rust builder
   (contract change first); zn-schema skips the reference index when a unique constraint leads with that column
   (`base_of`). (detail: Next 20)

21. **P1 of the measured review of 2026-12-18**: Mostly merged. Open: readiness protection, AUDIT-1 slice 2, zn-secret
   slices, SDK-4 (rule 20 sandbox and job metrics merged (#126)), per-compute source hash, side-by-side job visits, trusted-proxy
   walk bench, three unlimited reads (`principal.rs`, `records/read.rs`, `records/apply.rs`), CI test binaries in
   parallel, `build.test.ts` split, batched shipped and `existing` reads. (detail: Next 21)

22. **P1 of the code review of 2026-12-18b**: Fixed. Open: `UPDATE` alone takes `ACCESS EXCLUSIVE` on a tenant table;
   role allowlists merged (#138); P2: scan age in Routines, partitioned tables led by `tenant_id` and AUDIT-1 (audit
   records of `zn secret`, token reset, `zn maintain` drops), a test that every path structure.md marks exists,
   trusted proxies proven for sign-in limiter and unknown-token allowance, a typed limit the renderer demands, one
   index for indexed plus unique, SDK-4, job visits side by side, shipped records batched, per-compute source hash.
   (detail: Next 22)

23. **P1 of the measured review of 2026-12-19**: Merged. Open P2 and P3: write window across pipelined answers, an
   evicted connection whose unflushed tail stalls accepting, bounded recompute walk back, `tenant_ids` paged at start,
   job visits side by side, one `existing` read less per compute group with a statement budget, shipped store read
   paged, effect key fallback hashed (metrics merged, #126). (detail: Next 23)

24. **Follow-ups of the role run "every company" form**: Items 1, 2, 3 and 5 merged or done (#106, #104, #107, #116). Open: 4 (rule 17 gaps:
   creates in a write set), 6 (a run's write can wait on a row its read did not lock; measure first, deadlock risk).
   (detail: Next 24)

25. **P1 of the code review of 2026-12-19b**: Items 1, 2 and 3 done (#116, #115, #126). Open: the P2 queue (per-page install record,
   migration lock for the schema half only, `ZN-E192` and `E193` filter reads, CPU deadline on `compile()`, effect key
   tenant id hashed, job visits side by side, shipped store read paged, reship's exists batched, one `existing` read
   less per compute group, the evicted connection stalling accepting, audit records of `zn secret` and `zn tenant
   token --reset-password`, AUDIT-1). (detail: Next 25)

26. **SQL-14: id and the nulls of an all-descending order**: Built (#133). Follow-ups are in item 27 and decisions 3
   "Tie-break and nulls of a descending order". (detail: Next 26)

27. **P1 of the measured review of 2026-12-20**: Open: (1) `-id` alone sorts the whole tenant; (2) merged (#130);
   (3) role checks as allowlists, done, merged (#138); (4) keyset page under a nullable first term: done, merged
   (#137); (5) a field made optional read as never null by an old instance (the rolling-deploy nullable view):
   done, merged (#141), decisions 3 *As built, a field made optional during a rolling deploy*. Tests that changed a
   shared role's memberships now use a fresh role per test database: `errors.rs`, merged (#144), and the across
   role cases of `startup.rs`, merged (#146).
   P2 queue: time zone cache (done, merged (#135)), per-page install record, statement budget for a job round
   over N tenants, CPU deadline on `compile()`, every start reading all tenant ids (a held tenant: three round trips),
   a create's checks in one wave, CI test step split into build and run, escalation check counting owned functions,
   types, operators, role checks on the session probe, `control_table()` revoking from the app role, AUDIT-1, effect
   key hashed, the keyset split's large shallow pages (a page of 10,000 about twice the nested form), the pool
   and across role checks' system schemas by oid, not name. (detail: Next 27)

28. **Filestore** (owner's platform brief, 2026-12-20): design merged (#139; decisions 7.8), built in eleven
   pull requests: step 1 egress streaming merged (#143; source bodies, streamed responses, `ZN-G828`, `ZN-G829`);
   step 2, file fields as references, merged (#162); next step 3, `zn-files` and the upload route. Open: a bench
   for the source body and chunk path (`SourceBody`, `Chunks`) with its baseline from a machine with valgrind,
   never a null one. (detail: Next 28)

29. **API keys, session control and password rules**: design merged (#140; decisions 7.9). Next: the six build PRs
   in its order, strength rules and the offline breached list first. (detail: Next 29)

30. **Tenant lifecycle and feature flags** (owner's backend milestone): design merged (#142; decisions 7.10), build
   next in nine pull requests: W0 (the readers of writer definers, a release of its own before AUDIT-1), then
   after AUDIT-1 the control audit record with the operator role, and the lifecycle readers. Writer definers and
   the control role reading only designed 2026-12-22 (decisions 7.7 "Writer definers", 7.10 "Who writes the
   control tables"; codes `ZN-H665`-`ZN-H679`). (detail: Next 30)

31. **Import and export** (owner's backend milestone): design merged (#145; decisions 3.1), build next in thirteen pull
   requests, the query model's update contract first, then the import hints contract and `zn-formats`. (detail: Next 31)

32. **Personal data in imports and exports**: an erasure of a record's personal data must also reach the import
   ledger's old values, the rows file, the upload and the error file (decisions 3.1 "Undo"). Designed with item 34
   (decisions 7.11 "Copies an erasure reaches"): `before` rewritten, the files dropped, a canary test; built as its
   PV3. (detail: Next 32)

33. **P1 of the code review of 2026-12-21**: (a) the compute purity check visits a method's computed name inside its
   parameter scope, so `{ [f](f) {} }` hides the outer `f` from the allowlist: done, merged (#149); (b) the relax wait counts older
   servers once, before the wait, never again before the expand; (c) decisions 7.7 and 7.10 put the audit writers'
   definers, owned by the audit role, where the across role's start check (`ZN-H497`) refuses them, so an older
   server would not start during a rolling deploy: design fixed, merged (#148), with the server's control role
   reading only and an operator role for the writes; (d) AUDIT-1, next, built on #148's writers. P2 queue in the
   detail; its CI and gates part (the raised-nowhere code gate, the status number gate, the test step split, the
   scan cron) merged (#150). (detail: Next 33)

34. **Privacy tools** (owner's backend milestone): designed 2026-12-22 (decisions 7.11): personal and sensitive
   fields, sealed values with an equality hash under a per-tenant field key, erasure or anonymisation of one person
   across models and every copy, retention by `zn maintain`, the AI mask; codes `ZN-H680`-`ZN-H699` and
   `ZN-E260`-`ZN-E269`. Build next in seven pull requests, the manifest contract first, then record ids from id
   blocks so every seal binds its record. (detail: Next 34)

**Follow-ups from merged work**: Small follow-ups: mail `ZN-E309` test and the Unicode `Cf` test, streamed reads of
   deferred values, recompute deadline follow-ups, observability (`EgressShares`, waves metrics), `ZN_LOG_QUEUE`
   alignment. (detail: Next follow-ups)

### Background by area (older list; cited elsewhere as "background item N")

The numbered list below is the background of what was built and what remains in each area; where it
disagrees with the order above, the order above wins.

1. **Batch B and module base follow-ups**: Batch B done (#4, #6, #7, #8, #9, #10, #11, #12, numbered
   before the repository went public; the later #7, #10 and #12 are other work). Open: base follow-ups (trial-load
   test over `modules/*` with
   base's logic, self-service company and time zone switch limited to the caller's row, tenant default language,
   field-level read of a colleague's login). (detail: Background 1)

2. **Server follow-ups from the PR #6 review**: Open: the uncounted `count` pulling 10,000 ids; deep `offset` paging;
   `rich_text` sanitising and `email` and `url` validation; a cap on `ref_many` links per page; `created_by` and
   `updated_by` as refs; the `physical::Catalog` iterator; bundling the manifest schema; the sign-in limiter on
   Valkey; zeroizing password buffers. (detail: Background 2)

3. **Batch C: module base, install and upgrade**: Open: executor follow-ups (retired field keeps its index, stale
   stored computes, held tenants in `zn migrate` output, `zn migrate --abandon`, downgrade then re-add, manifest SHA);
   logic wiring (`ai: confirm`, `children` through the parent, action `reads` past one level; zone lookups single
   flight merged (#135)); bootstrap session cap and setup-only scope; `zn docs`, `zn import`, `zn mcp`; base (data checks into `zn
   check`, trial-load test over `modules/*`, recipient and default language, self-service company and time zone,
   `login` read); typed `order` and `Path` on system columns. (detail: Background 3)

4. **Batch D: platform**: Egress merged (#36). Open: mail N1 (the server applies `send_mail`, limits as settings, bounded
   `at`, host re-checks, untrusted flag on inbound mailbox writes); files, PDF, sequences, money and i18n, audit and
   history, webhooks, search, AI and MCP. (detail: Background 4)

5. **Authoring contract**: Merged (#40). Open (decisions 11): the 1M-row fan-out benchmark with recompute above 10,000
   rows as a job, the authored benchmark as a CI gate, computes inside actions, `writes` for creates, formulas in SQL
   (`Expr`), the shipped-data cycle fix. (detail: Background 5)

6. **Round trips (rule 17)**: Reads and answer budget merged (#38, #45). Open: a write's answer reads `related_limit` 1,000;
   `ZN-H450` after the commit allows a retried create; generic `ZN-S332` mapping (a 500 today); `ZN-H450` per route;
   `Select` and `Aggregate` not budgeted; unbounded `limit: None` callers (detail); SDK client types for `ref_many`.
   (detail: Background 6)

7. Design prototype (alongside backend work, branch `design/desktop-prototype`, no PR yet): the home is built per docs/design.md (owner photo, liquid glass, minimal clock, desktop-style dock, light/dark sheets); the launcher overview, tab redesign and motion pass are done; next the owner's launcher list (screen shrink/grow overview, focus model, result-card alignment) and the audit. Reports/mail are recorded in decisions (owner, 2026-11-22).
8. Frontend phase after the backend milestone: design in Open Design from `docs/design.md`, then the
   client, then `zn ui`; then the held UI-realtime functions.
9. **Scale (audit 3)**: Owner decisions recorded. Open: `jobs-fair` (four paths still leave schedule rows overdue: a
   tenant at its share, a failed tick, a cron with no next firing, more than `scan` rows due); briefs `cells`,
   `partitions`, `migrate-out`, `change-log`, `scale-out`, `realtime` as listed in the detail. (detail: Background 9)

10. **Required, not optional** (owner, 2026-12-05: "dynamic at any cost"): per-currency rounding. Money
    formulas use a fixed decimal scale for now; the decimal places must come from the record's currency
    (decisions 4, the currency declaration R3) and replace the fixed scale.
11. **Data is never capped (rule 18)**: Merged (#48). Open: logic `params.companies` contract PR, actions over 1,000
   ids as a job, `MAX_IDS` and `MAX_HOPS` as settings, principal reader loading companies whole, page and `ZN-H450`
   metrics, `ZN_ANSWER_CELLS` ceiling, split scan for a nullable leading key, SDK client types for `next`, `after`,
   `more`. (detail: Background 11)

12. **Open work of 2026-12-08**: Open: waves C4b to C4d (array writes, version verdicts, id blocks, route wiring),
   `EgressShares`, latency ceilings, spans and logic, egress and job metrics (observability PR 2), per-row unique
   conflicts for multi-row UPDATE, request keys for `ai: confirm` and MCP calls, a write rate limiter. (detail: Background 12)

## System reviews: rows 2026-12-19b and 2026-12-20 (moved from the System reviews table)

| Date | Kind | Areas | Result |
|---|---|---|---|
| 2026-12-19b | read-only code review (nothing built or run; `check_repo` and `guard` self-tests run only) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-19 items (holds, every company, concurrent DDL, unsynced count, control role, `zn serve` logging, the secret check, the request-key meter, the checkout retry done; SQL-13, rule 20 job metrics, AUDIT-1, the status-row gate open) | 46 findings, two ranked P1 by a reviewer; the lead ranked three P1 (Next item 25), two of them races in #106's write runs; the CI job timeouts below the checkout retry fixed in #112 |
| 2026-12-20 | measured (scratch databases of 1,000,000 records with 100,000 more tenants, a fresh `zn migrate` with two tenants for isolation and the role checks, two-session lock and race tests, all dropped after; workspace clippy and tests are CI's full runs on main, green on each merge; CI timings over 30 runs; `check_repo` 6.0 s; the TypeScript suite 321 tests in 396 s; bundle sizes) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-19b items (the write-run races reproduced and fixed, the control role, the SDK record ids, the job metrics, the tool self-test gates done; the listener eviction, the effect key, the CPU deadline on compile, the duplicate indexes, AUDIT-1 open) | about 55 findings; tenant isolation measured clean; four P1 ranked by the lead (Next item 27), three of them in the start's role checks; one report finding rejected (a stale-dist guess that was a test expectation) |

## Routines: full last-done text (moved from the Routines table 2026-12-22)

| Routine | How often | Last done | Next due |
|---|---|---|---|
| RO1 Dependency and advisory scan (CI schedule, and every push to `main` since 2026-12-18) | daily | 2026-12-15 (started: `.github/workflows/scan.yml`, `cargo deny check` and `pnpm audit`; first scheduled run 2026-12-16 05:17 UTC; the cron moved to 02:23 UTC, off peak, after a run 7.8 h late on 2026-12-21) | daily; read a failed run the same day. GitHub disables a scheduled workflow after 60 days without repository activity: re-enable it if that happens |
| RO8 Action and crate update pass (7-day cooldown) | weekly | 2026-12-20 (pnpm 12.20.0 to 12.29.0, released 2026-12-10, both lockfiles' 17 hashes equal; actions/checkout v7.0.1, actions/cache v6.1.0 and actions/setup-node v7.2.0 current; crates: `cargo update --dry-run` now takes 44 semver-compatible updates past the cooldown, landing as their own pull request since the lock change rebuilds and lints the whole workspace) | by 2026-12-27 |
| RO2 Upgrade test gate, previous release to current, with data; a second run changes nothing | every pull request touching manifests, migrations, install | not yet (queued) | when the gate lands |
| RO3 VM housekeeping (disk, scratch databases, worktrees, branches) | weekly | 2026-12-19 (disk 63 % to 39 %, 119 GB free: build variants and incremental caches in `target/debug` untouched for over a day removed, 71 GB to 24 GB, a check build afterwards fine; six merged local branches deleted; no worktree left; no headless browser or profile directory; only the testkit's 36 template databases (294 MB), kept as rebuildable caches) | by 2026-12-26 |
| RO4 Autopilot usage report; owner questions open over 7 days and pull requests over 3 days; the last scheduled scan (RO1) older than 36 h | weekly | 2026-12-19 (11 windows since 2026-12-17, 14 limit events: soft-limit wind-downs and two hard stops, one when automatic work was switched off and one at 96 %; idle nudges at 72 to 81 % came while two Rust builders filled the slots and the lead waited on reviews and CI; no owner question open over 7 days, three answered ones closed; no pull request open over 3 days) | by 2026-12-26 |
| RO5 Security review by the strongest model | monthly, and before the first customer | not yet | by 2027-01-14, or before the first customer |
| RO6 Lessons become gates in `tools/guard.sh` or `tools/check_repo.py` | whenever a lesson repeats | 2026-12-15 (first instance: `check_private_paths` in `tools/check_repo.py`, no tracked file names a path in the private notes folder); 2026-12-16 (CI-5, pull request #27, branch `ci/rule7-rule11-gates`: `check_sql_text` in `tools/check_repo.py` for rule 7, no SQL text outside `zn-sql` and no Postgres client crate in another member; a secret scan in `tools/guard.sh` for rule 11; none found on `main`); 2026-12-17 (`.githooks/pre-push` with `tools/push_crates.py`: clippy over the changed members and their direct dependents before every push, after two red CI runs from pushing before clippy); 2026-12-18 (#79: the pre-commit hook and `check_repo.py --self-test` clear git's repository variables, `GIT_REPO_VARS`, after a self-test's temporary repositories committed over a branch and set `core.bare`; #84: the secrets-in-Debug gate covers key material, URLs and tuple structs); 2026-12-19 (CI checks each member's library alone, after #71's `tokio::join!` built only through feature unification; measured 152 s warm and 223 s cold on 2 cores, all 15 members pass); 2026-12-20 (`.githooks/pre-commit` rebuilds the dists when SDK or module sources are staged and fails on an unstaged dist change: a stale dist was pushed twice; the guard's rule 5 refuses a leftover temporary debug mark in a comment, after one reached a pushed commit); 2026-12-24 (#348: tokio `test-util` in any manifest, a `Cargo.lock` that does not name each member's declared dependencies, two rows for one error code) | next time a lesson repeats; start by listing the lessons a script could catch |
| RO7 Restore drill | quarterly, and before the first customer | not yet | before the first customer |

## Work queue: finished in-flight lines (moved from status.md)

Done 2026-12-25: #166 closed by #582 and #616; `session.revoke` and the audit writes metric moved to #618.
VK8 merged in #611.

In flight (2026-12-24): #166 AUDIT-1's user writers (`user.create`, `user.roles`, `user.disable` and `user.enable`
in the record write's commit wave, decisions 7.7 "As built (AUDIT-1, the user writers)"), after its read model
(decisions 7.7 "As built (AUDIT-1, the read model)"); `session.revoke` waits for a caller of `revoke_sessions`.

View kinds (decisions 4.2), one issue per part: VK8 the layout store contract in base (`modules/base/lib/layout.ts`,
base 0.4.0; decisions 4.2 part 8 "As built (#607)").

Done 2026-12-25: #573 merged in #589.

In flight (2026-12-24): #573, the unique index of a field installed numbered before SQ1, built by the next
install run (`zn_schema_release.numbered_indexes`, `install-0008-numbered`), repeated numbers stopped with
`ZN-H819` (decisions 7.17).

## System reviews: hardening notes (moved 2026-12-25)

Hardening of 2026-12-24, one pull request: sign-in answers a failure count it cannot write like a wrong password
(`zn_auth::SignInStats`), a panic prints only its location and answers `500 ZN-H499`, sensitive fields take only the
operators decisions 7.11 allows (`ZN-H687`), and secret files open through one checked open (`zn_secret::checked`). A joined task that panicked is worded by `zn_sql::task::stopped`.
Tests: `zn-server/tests/panics.rs`, `zn-engine/tests/sensitive.rs`.

## Stray files in `models/` (#647, 2026-12-25)

zn-build refuses anything in `models/` but `snake_case.ts` files and their `.test.ts` (`ZN-M038`), on the sandbox's
copy and on the real folder; such a file used to drop out of the build quietly and have its lockfile entry retired.
Tests: `packages/sdk/test/model-folder.test.ts`.

## SDK and module follow-ups (#677, 2026-12-25)

A stored layout keeps up to 256 sort terms, the largest `ZN_ORDER_TERMS` (base 0.4.2); the live limit stays the
read's `ZN-H412`. The SDK refuses a secret field of another kind, indexed or defaulted, at definition
(`packages/sdk/test/secret.test.ts`), and `check_repo.py` wants a test beside every module logic file and every
model file with functions.

## System reviews: finished-work notes (moved 2026-12-25, review 2026-12-25g)

Hardening, third pass (2026-12-25, #638): effect keys are `zn-` and a keyed digest under a key derived from the master
key (`zn_secret::keyed`, decisions 7.6 "Derived keys"; the server's worker sets it from a ready master key, `ZN-J713`
without one). Every blocking file step holds a permit of `ZN_FILES_STORE_STEPS` and its tenant's share until its thread
is done (`zn_files::Steps`, `503 ZN-F250`), and the blocking pool is `ZN_BLOCKING_THREADS`, file work at most half of
it. A signed-in user sets at most `ZN_AUTH_PASSWORD_SETS_PER_MINUTE` passwords (`zn_auth::actors`, `429 ZN-A504`,
counted in `zn_auth_password_set_refusals_total`). Tests: `zn-secret` `keyed` (a known answer),
`zn-jobs/tests/effects.rs`, `zn-files` `steps` and `store/tests.rs`, `zn-server/tests/passwords.rs`, `secrets.rs`.

Hardening, third pass, second pull request (2026-12-25, #641): a numbered field's index refused for repeated numbers
logs each tenant to fix with its count; holding those tenants so the rest of the fleet goes on is the next entry
(decisions 7.17 part 4). Test: `zn-install/tests/numbered.rs`.

Hardening, third pass, holds for repeated numbers (2026-12-25, #655): each tenant whose numbers repeat is held with
`ZN-H819` (a tenant held for another reason keeps that hold), the release is finished without the index and the rest
of the fleet upgrades; while the numbers still repeat a run of the same target counts them and records no release, and
once none repeats it builds the index and moves and releases the held tenants (decisions 7.17 part 4 (2)). Tests:
`zn-install/tests/numbered.rs`, `zn-sql/tests/control.rs`.

Job lease and kinds no worker runs (2026-12-25, #598): the lease's expired branch is one range per kind and the burial
reads only last attempts (`jobs-0004-lease-kinds`, two partial indexes), both walked only once a lease ran out, so a
backlog of expired jobs of foreign kinds no longer slows a lease (244 ms to 2.2 ms beside 50,000) and a busy tenant's
lease stays as before (626 buffers over 200 kinds); a job of a kind no handler runs is buried after
`ZN_JOBS_UNHANDLED_GRACE_H` (`ZN-J820`, `zn_jobs_unhandled_total`), and until then the loop skips a tenant whose last
visit found nothing for one poll, never one short of effect slots (`zn_jobs_visits_skipped_total`; decisions 2.3
"Leases"). Requeueing a dead job: #660. The planned call and run-as
key migrations move to `jobs-0005-call-user` and `jobs-0006-run-as-key`. Tests: `zn-jobs/tests/unhandled.rs`,
`barren.rs`, `zn-sql/tests/queue_plans.rs`.

Hardening, fourth pass (2026-12-25): a job runs as a user only when its kind carries its caller and loads the user
again (module path `ZN-J707` / `ZN-J716`, the worker buries the rest with `ZN-J707`); a held or suspended tenant leases
framework upkeep only, decided by each kind's registration (`Handlers::with_tenant_work`, every module schedule so
registered), for the lease and the tick; `Worker::pass` exists only in test builds (zn-jobs' `test-pass`, a test-only
switch). Decisions 2.3 "Admission". Tests: `zn-jobs/tests/admission.rs`, `zn-server/tests/jobs.rs`.

Prepared job lease (2026-12-25, #661): each writer connection prepares the job lease once and runs it on a generic plan
(`zn-sql/src/db/generic.rs`; the plan mode set for the opening wave's transaction only, a stale statement resent once),
so a lease skips its 2.1 to 2.3 ms of planning (decisions 2.3 "Leases", *Prepared lease*; `zn_db_wave_prepares_total`).
Proved by `zn-sql/tests/lease_prepared.rs` (one prepare per connection, the stale resend) and `zn-jobs/tests/barren.rs`
(a visit whose lease timed out is never skipped).

Hardening, sixth pass (2026-12-25): zn-build writes each output whole (a new temporary file beside it, flushed, then
renamed into place), the lockfile and bundle before the manifest, removals last, and only into a real module folder and
`dist/` over regular files (`ZN-E525`, looked at for every folder before any is evaluated; `packages/sdk/src/outputs.ts`);
zn-types writes `.gen/models.d.ts` the same way. Leftover temporary files are ignored by git and left out of the copy
and the build cache's hash (decisions 4, the build sandbox). Test: `packages/sdk/test/outputs.test.ts`.

Hardening, fifth pass (2026-12-25, #692): the query model's `Bump` raises a counter in SQL in one wave statement
(decisions 8 "Waves", *Bumps*; `zn-sql/src/render/bump.rs`, `tests/wave.rs`); turning a user off ends their sessions in
the same commit, the bump right after the draw and before every audit append (decisions 7.7 "Ending sessions";
`zn-server/tests/user_disable.rs`); one account administrator rule for every account-wide gate, user creates, deletes
and changes of roles, companies, the active marker or the login need it (`ZN-A630`, a user made as another record's
child too), `zn check` warns at a record rule writing user records (`ZN-E520`) and refuses a reference on the user
model through which a cascade or an erasure would delete or rewrite users (`ZN-E521`) and a computed `login`, `active`, `roles` or `companies` (`ZN-E183`; decisions 7.9 "Account
administration"; `zn-server/tests/account_admin.rs`); the principal cache follows every model a write touched, the
company model included, after every commit attempt, and a replay of a keyed write (decisions 7.1 "Principal cache";
`zn-server/tests/principal_cache.rs`).

## Jobs given back by token, and the tick in two round trips (#663, #664, 2026-12-25)

A leased job a worker cut at shutdown, or one whose lease's `COMMIT` answer was lost, is given back by its lease token
with its attempt not counted, in one statement per tenant (`zn-sql/src/queue/give_back.rs`; proved by
`zn-jobs/src/worker/give_back_tests.rs`); a schedule tick is two
waves, the busy check folded into the firings' insert (`zn-sql/src/queue/tick.rs`, its plan in
`zn-sql/tests/queue_plans.rs`). Decisions 2.3 "Leases", "No pile-up, suspended tenants, shutdown" and "Round trips".

Hardening, seventh pass (2026-12-25, #705): write allowances per principal. Every write route and upload takes a token of
the signed-in user's interactive allowance before its handler reads anything (`429 ZN-H443` with `Retry-After`, the
same answer whatever the target, before the request key's claim), and every `ZN_WRITE_ROWS_PER_TOKEN` rows a write
answers cost one more, settled when the request's bill drops; a job lane with its page cost waits for the first user-run record kind
(schedule pages are exempt). Buckets in memory per process, staff and portal maps per tenant under one global bound with a debt ledger, so nothing is refused
for room and no tenant can refuse another's principals, 173 bytes an entry measured (decisions 8 "Writes per principal";
`zn-auth/src/allowance.rs`, `zn-server/src/writes.rs`, `zn-server/tests/write_allowance.rs`,
`zn-auth/tests/allowance_memory.rs`).

## Requeue of a dead job (#660, 2026-12-25)

`zn jobs requeue` makes dead jobs `ready` again in place, by id or by kind, one keyset page per
transaction with its `job.requeue` audit record, as decisions 2.3 "Requeue of a dead job" designs it:
the page in `crates/zn-sql/src/queue/requeue.rs`, the run in `crates/zn-jobs/src/requeue.rs`, the
dead-kind index `jobs-0007-dead-kind`, and the purge's repeated conditions. The pages are proved against
Postgres in `crates/zn-jobs/tests/requeue.rs` (counts, refusals, records, the key race, the next runs).
The page's own statements are proved in `crates/zn-sql/tests/requeue.rs` (a pick waits on a held row,
the guarded update raises on another count, the purge keeps a row a requeue made ready while it waited)
and its plan in `crates/zn-sql/tests/queue_plans.rs` (a page reads in proportion to the page beside
200,000 dead jobs).
`zn jobs requeue <host> (--id N | --kind K [--after N]) [--dry-run] [--json]` is in `crates/zn-cli/src/jobs.rs`,
proved in `crates/zn-cli/tests/jobs.rs` (pages with their cursor, refusals before any page, held and
suspended tenants, the page setting at 1 and 1,000, no payload printed); the page default of 500 was
measured beside 100,000 dead jobs (decisions 2.3 *Limits*).

## A plain handler's wait (#703, 2026-12-25)

A plain job handler returns `Failure::Later(wait)` to wait for a spent shared budget: its work rolls back and
the job is `ready` again after the wait with its attempt given back (`Worker::release_later` in
`crates/zn-jobs/src/worker.rs`, the bounds shared with effect jobs in `later_delay`). Proved in
`crates/zn-jobs/tests/queue.rs` (one attempt, six waits, a wait past a week buried with `ZN-J713`) and
`crates/zn-jobs/tests/budget.rs` (a waiting job costs what a failed one does). Decisions 2.3 "Effect jobs",
*A plain handler waits too*.

Hardening, eighth pass (2026-12-25): a delete's walk is one statement over every edge (`zn_sql::query::Reach`,
`render/reach.rs`): a CTE per tag in level order, one join per edge, when no tag reaches itself, else `WITH RECURSIVE`
with `UNION`; each reached row once (a diamond once, a cycle in the data ends). It runs behind a cursor of the
transaction declared together with its first page of `ZN_CASCADE_INLINE` rows (one round trip, one evaluation), is
noted page by page (`zn_logic::effects::Effects::deleting`), and then parked, its close riding in the next walk's
declare (at most one finished walk open per transaction, no round trip to close it), so no more than a page
of the walk's ids is held at a time and nothing is left out at any size; it replaces the per-edge, per-level walk, at
about its speed (decisions 2.2 "On the write path, as built", with the measured table; every delete one statement
more in the same round trips; `zn-sql/tests/reach.rs`; `zn-server/tests/delete_walk.rs`: a page one row larger
than the walk sends what the default sends, a full or overflowing first page reads on, every row reached
is recomputed at every page size, rows a cascade deletes two levels down make owners due through a `children`
relation and a `ref_many` link, and a write set of deletes on several models closes each walk with the next).

## Views in the manifest: the contract (#600 PR 1, 2026-12-26)

The manifest's `views` (decisions 4.2 part 11.3): `crates/zn-engine/src/manifest/view.rs` holds `View`, `GroupTerm`
and VK1's limits, mirrored in `packages/sdk/src/manifest.ts` and `packages/sdk/src/view-limits.ts` and described in
`spec/manifest.schema.json` (parity in `crates/zn-engine/tests/contract.rs`). `ZN-E185` accepts a disabled
`views/<name>.vue` and refuses a manifest that still holds that view. The layout's screen keys run to 134
characters (base 0.5.0, an edge test at 134 and 135), and `ZN-E517` to `E519` are named for the later pull
requests. The TypeScript half (the build reading `views/`) and the Rust half (`zn check`, the view types
registry) follow.

## A HEAD is a read; a record written then deleted in one set (#715, #702, 2026-12-26)

`writes::class` takes a `HEAD` as its `GET`, as `observe::route_id` does, so a `HEAD` on a record path spends no
write token and still answers at a spent allowance (`crates/zn-server/src/writes/tests.rs`). A write set that
creates or updates a record and then deletes it checks that record's scope before the first delete of its run, as it stands
then, instead of after the write, when it is gone and was counted out of scope (`403 ZN-H403` for any model):
`records/ops.rs` `Checks` and `check_before_delete`. A create or update that left the caller's scope still answers
`ZN-H403` in op order, and a delete after an update out of the delete scope answers as a missing record. Hardening of
the write-then-delete check: a scope that reads a stored compute keeps its check for after the write
(`reads_stored`, `Plan::stored_columns`), and so does every check of a delete whose own scope reads one; the
statement counts are pinned. Tests in
`actions.rs`, `audit_users.rs` and `write_runs.rs`; decisions 2.3 "Writes in runs", *A record written then deleted
in one set*.

## The bench profile without LTO (#688, 2026-12-26)

The perf job's bench binaries build in a `[profile.bench]` with no LTO and 16 code generation units instead of the
release profile's thin LTO and single unit, and its cargo cache key moved to `cargo-perf-nolto-...` so main saves
dependencies built that way. The counts moved with the profile and `tools/bench-baselines.json` holds the mean of
two `bench-measure.yml` runs (noise at most 0.6 %). Cold, with every dependency built, the measure step took 315 s
and 455 s against 397 s warm on main; on main, with its saved cache, `tools/bench.py check` took 281 s against 392 s
before, and the perf job (5 min 32 s) is no longer a run's slowest job (decisions 8 "The bench profile").

## Views read by zn-build: the TypeScript half (#600 PR 2, 2026-12-26)

zn-build reads a module's `views/` folder into the manifest (`packages/sdk/src/view-files.ts`): each view is a Vue
single file whose root element names its kind, model and settings, parsed by `@vue/compiler-dom` behind
`packages/sdk/src/view-parse.ts`, the only file that imports Vue (an exception in `DEPENDENCIES.md` until Vue 3.6.0, at
most 2027-03-31). The parse runs in a worker with a deadline and a heap limit (`ZN_BUILD_VIEW_MS`,
`ZN_BUILD_VIEW_HEAP_MB`, passed by `zn build` too); refusals are `ZN-E517` to `ZN-E519`, and `tools/guard.sh` refuses
the same attribute forms in module views. The sales example and the upgrade gate's fixture ship views
(decisions 4.2 part 11.1).

## Views against the registry: the Rust half (#600 PR 3, 2026-12-26)

The view types registry (`crates/zn-engine/src/view_types.rs`, decisions 4.2 part 11.4), the views and what each
model offers in the registry (`crates/zn-engine/src/registry/views.rs`), the group route's groupable rule moved into
`crates/zn-engine/src/compile/group.rs` and shared with zn-server's `records/group.rs`, and `zn check`'s refusals
`ZN-E517` to `ZN-E519` (`crates/zn-engine/src/check/views.rs`, 11.5), proved in `crates/zn-engine/tests/views.rs` over
`crates/zn-engine/tests/fixtures/views.json` (a view of a kind not built is never offered:
`crates/zn-engine/src/registry/views/tests.rs`); `zn check` points a view's finding at its `views/<name>.vue`.

## Jobs: the running-kind index and the barren back-off (#717, #718, 2026-12-26)

Both from the measured review of 2026-12-26. #717: framework migration `jobs-0008-running-kind` adds
`zn_job__running_kind__ix (tenant_id, kind) WHERE state = 'running'` (`zn_sql::queue::running_kind_index`), which the
running branch of the busy check and of a tick's firings probes; the plan gate holds a running backlog
(`zn-sql/tests/queue_plans.rs`: 4 to 6 buffers per busy check, 4,188 in a sequential scan without the index).
#718: a barren tenant's skip doubles from one poll up to `ZN_JOBS_BARREN_MAX_MS` (60,000 by default), ends early when
the due listing shows more due jobs than the fewest seen since the barren visit or a visit finds work, and never backs
off at the listing's count cap (`zn-jobs/src/serve.rs`, unit
tests in `serve/tests.rs`, `tests/barren.rs`). Decisions 2.3 "Leases" (*Back-off*) and the busy check's
*Running jobs by kind*.

## The sandbox's process seal as an allowlist (2026-12-27)

Both build sandboxes (the definitions sandbox and the data check's) now seal `process` by an allowlist
(`packages/sdk/src/seal.ts` `sealProcess`): `PROCESS_ALLOWED` names each member left working with its reason (Node's
own event, tick, warning and uncaught-error paths, console's streams, `hrtime`, facts about the running Node), its
functions and the facts Node never writes (`PROCESS_PINNED`, `domain` as null among them) pinned so module code cannot
swap them, and every other member becomes a `ZN-M034` thrower. `PROCESS_LOCKED` names the members reviewed and locked
(`title` among them: a write renames the process). The sandbox's own `uncaughtException` and `unhandledRejection`
handlers are checked before success (`sandboxHandlers`): a removed handler, or such an event that went by without
ending the run, fails it. `packages/sdk/test/seal.test.ts` enumerates the live `process` of a process started with the
sandbox's flags on the pinned Node and fails on a member in neither list, so a Node release that adds one is reviewed
first. Decisions 4 "Modules" (the sandbox).

## The sandbox's globals seal as an allowlist (2026-12-27)

Both build sandboxes now seal the globals by an allowlist too (`packages/sdk/src/seal.ts` `sealGlobals`):
`GLOBALS_ALLOWED` names each global left working with its reason, `GLOBALS_LOCKED` the ones reviewed and locked
(the timers, `MessageChannel`, `MessagePort`, `BroadcastChannel`, `FinalizationRegistry`, `PerformanceObserver`,
`WebAssembly`, `fetch`, `WebSocket`, web storage), and every global neither names becomes a `ZN-M034` thrower.
`MEMBERS_LOCKED` locks `AbortSignal.timeout`, `Atomics.waitAsync` and `Atomics.wait`, so module code can no longer
wait on the clock or keep the event loop alive. `structuredClone` refuses a transfer list. The console streams'
chain (a socket and its pipe handle) is sealed by `STDIO_ALLOWED` (`sealStdio`): the write path stays, the socket's
timer, constructor, `connect`, `ref` and reading side and the handle's `bind`, `listen`, `open`, `readStart` and `ref`
are locked. `packages/sdk/test/seal-globals.test.ts` enumerates the globals of the sandbox on the pinned Node and
fails on one in neither list; `seal-stdio.test.ts` does the same for the console streams' chain and fails when a
timer class is reachable from anything module code holds. Decisions 4 "Modules" (the sandbox).

## The sandbox children run with a core limit of 0 (2026-12-27)

Every spawn of `packages/sdk/src/sandbox.ts` (the definitions sandbox, the data sandbox, the startup probe and the
compile cache warm-up) is `prlimit` with the whole argument list from `prlimitArgs`: the address space as before, and a
core limit of 0, soft and hard. A test runs a child as the sandbox runs it and reads its core limit as 0, and fails on
any other spawn in the file. Decisions 4 "Modules" (the sandbox).

## Parameters declared with the type of their cast (2026-12-27)

Every value still travels as text beside its cast, and the Bind now declares each parameter with the type of
that cast (`zn_sql::param::declared`, `CASTS`), so a custom plan folds a day in a zone, a list of dates or ids
and a partition key into constants: a day filter's custom plan went from 0.95 to 2.4 s to 90 to 184 ms on the
measured-review database, generic plans about twice as fast, partition pruning at plan time. Anything the scan
cannot read with certainty stays `text`, as before. Prepared reads and the prepared lease are prepared with the
types, so a hit scans nothing; the scan unprepared statements pay has its bench (`zn-sql/declare`). Decisions 3
"Values travel as text parameters with declared types" (#824).

## Filter and cursor values Postgres would refuse are refused first (2026-12-27)

A filter string or list item holding a NUL character, a decimal past `numeric`'s limits (131,072 integer
digits, 16,383 fraction digits) and an instant whose offset is past 15:59 are refused with `ZN-F204` at their
pointer before any statement, on every read route; the same bounds hold for writes and hand-made cursors
(`ZN-H457`). A class 22 error that still reaches a read answers `400 ZN-F204` with generic text, logged at warn,
instead of `500 ZN-H499` at error level. Decisions 4 "Filters" (#844).

## A contract never runs past a tenant behind its release (2026-12-28)

The pending release's contract, asked for with `--contract` or run first by a new target, now refuses with
`ZN-M091` (`InstallError::ContractBehind`, the release and the tenants named, nothing changed) while any tenant of
the database, held or not, in the run or not, has not finished that release's data steps: its `zn_tenant_sync` row
missing, or written before the release's row for another target than the release's (the release now records its
target's key, migration `install-0009-release-sync`, so a release made with the target unchanged never leaves every
tenant behind). Before, a tenant a run left unmoved (`ZN-M096`) whose delete job had ended since was not seen, so the
next deploy contracted past it, and a run for some tenants never saw the others. The tenants come from a sixth
reviewed cross-tenant listing, `zn_behind_tenants` (tenant ids only, `sql-0020-behind-tenants`, one statement per
10,000 tenants of the database); a tenant the holds' own rule names (an unreleased hold of another code than
repeated numbers) is named by it alone. A tenant held for repeated numbers keeps its finished target with a key no
target has (`held:numbers`), stamped when its data moves, instead of losing the row, so a moved one never holds back
the build's contract and one never moved does; while one is behind, a run whose only change is the numbered build
plans without it so its walk can move the tenant (`SYNC_VERSION` 2). The way out is the installed release run
again, which moves them. With it: the walk
names its `ZN-M096` tenants in the run's order again, a planner test also checks a fresh install's keys are made in
the foreign key stage, and two doc wordings. Decisions 5 "A contract waits for every tenant of its release" (#849).

## A write's recompute check and a delete run no longer scan the registry (2026-12-29)

The plan indexes each watch under the owner and target it makes due, with the groups whose writes set it off
(`Plan::watchers`, built once with the plan), so `Effects::may_recompute` (the money re-fit's check, per record and
money field) walks only what can reach the group (`Plan::upstream`) instead of every watch of the registry for each
group reached. The watch build searches only the owner's own watches at the end of the watched model's list, so
it is linear in the registry instead of quadratic in the watches of a model every owner watches. Benches `zn-logic/watch_reach` and
`zn-logic/plan_build` on a registry of 2,000 models of 30 fields. A delete run's check of the tables it changes
(`run_deletes`) reads the fields pointing at the models it reaches from the plan (`Plan::referring`) instead of
every field of the registry per model reached. Decisions 2.2 "On the write path, as built" and 2.3 "Writes in
runs" (#929, #942).
