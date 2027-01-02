# Structure

How the repository, the framework and every module are laid out, now and as the module catalogue grows.
`docs/decisions.md` says *what* was chosen; this file says *where things go*. Rules here are enforced by
`zn check` and CI as each piece lands; a rule without a gate is a bug in this file.

## 1. Three layers, one direction

```
framework   crates/ + packages/      knows nothing about any module
   ▲
base        modules/base             ships with the framework; every module depends on it
   ▲
modules     modules/<name>           first-party apps, country packs, integrations
   ▲
external    any path on ZN_MODULE_PATH   third-party modules, same layout, sandboxed
```

- Framework code never imports a module, not even `base`. Modules talk to the framework only through
  `@znova/sdk` (definitions and logic) and `@znova/client` (UI registries; planned, with the client).
- A module may use another module only if it lists it in `depends`, and only through that module's public
  surface: its model ids (`crm:lead`), named view nodes, registered widgets and exported logic in
  `module.ts`. Reaching into another module's files is a check error.
- The dependency graph is acyclic. A cycle fails the build.

## 2. Repository tree

`●` exists from the first framework phase, `○` arrives with the phase that needs it. Nothing is created
empty "for later".

```
znova/
  Cargo.toml  Cargo.lock  rust-toolchain.toml            ● Rust workspace, pinned toolchain
  package.json  pnpm-workspace.yaml  pnpm-lock.yaml       ● TS workspace (tooling + packages)
  deny.toml  clippy.toml  .cargo/config.toml  .nvmrc  .npmrc ● cargo-deny, clippy, the 7-day cooldown, Node, pnpm
  CLAUDE.md  README.md  SECURITY.md  LICENSE  DEPENDENCIES.md  ● rules, readme, security policy, licence, dependency register
  LICENSING.md  packages/sdk/LICENSE+NOTICE  spec/LICENSE+NOTICE ● which part is under which licence: core commercial, SDK and spec Apache-2.0
  justfile  mise.toml  mise.lock  lefthook.yml            ○ one entry point, pinned tools (not adopted yet)
  rustfmt.toml  typos.toml  stylelint.config.js             ○ with the client
  .oxlintrc.json                                          ● TypeScript lint rules (`pnpm lint`)
  CHANGELOG.md                                            ○ with the first release
  config/banned-terms.b64                                 ● guard pattern (encoded)
  tools/guard.sh                                          ● repository guard (hooks + CI)
  tools/code_map.py                                       ● generated code map (docs/generated/code-map.md)
  tools/base_data.py                                      ● regenerates modules/base/data/*.json
  tools/formula_vectors.py                                ● regenerates spec/vectors/formula.json (check_repo)
  tools/generate_vectors.py                               ● regenerates spec/vectors/generate.json (check_repo)
  tools/bench.py  tools/bench-baselines.json              ● instruction and allocation gates (valgrind, CI perf job and bench-measure.yml)
  tools/push_crates.py                                    ● the crates the pre-push hook lints (RO6)
  tools/test_timings.py                                   ● each TypeScript test file's time, slowest first; --counts: every declared test reported (CI)
  tools/branch_check.py                                   ● clippy and named crates' tests for a branch on a hosted runner, no PR (branch-check.yml)
  tools/pnpm/                                             ● the pnpm CI installs (npm ci; lockfile pins every tarball)
  .githooks/  .github/workflows/                          ● hooks; ci, scan (daily advisories); ○ nightly, release
  dev/compose.yaml                                        ● local Postgres 18, Valkey, NATS
  dev/scenarios/                                          ○ zn generate scenarios: ci.json (run in CI), review.json (decisions 7.26)
  spec/vectors/generate.json                              ● shared vectors of the generators' value function, Rust + TS (decisions 7.26)
  spec/vectors/sequence.json                              ● shared vectors of numbered fields' formats and keys, Rust + TS (decisions 7.17)
  spec/vectors/views.json                                 ● shared cases of the views pipeline: sources, entries, expected findings (decisions 4.4 part 3)
  spec/vectors/url.json                                   ● static link cases of zn_template::url's mail and app modes (decisions 4.4 part 5)
  spec/vectors/grammars.json                              ● names the view policy's grammars take and refuse, Rust + TS; patterns outside the subset (decisions 4.4 part 3)
  spec/vectors/conditions.json                            ● what a condition means: rows, filters and the rows each matches, run by the server (decisions 4 "Filters")
  spec/vectors/view-options.json                          ● values each type of view option takes and refuses, read by the SDK, by zn-engine from PR 3 (decisions 4.2 part 12)
  spec/vectors/checks.json                                ● caller checks: refusals with their findings and the meaning per caller kind, Rust + TS + server (decisions 2.2)

  crates/                       Rust. Split only where a boundary pays (compile time, unsafe, a heavy dep)
    zn-server/                  ● HTTP wiring only, no business logic: config from env (`config/egress.rs`:
                                  `ZN_EGRESS_*`, the limits of the one `zn_egress::Egress` the state
                                  holds from the start, `AppState::egress`), the framework-
                                  migration runner (control + auth + install + jobs lists), module install at startup through
                                  `zn-install` (`ZN_MODULE_PATH`), startup checks (control
                                  isolation, pool role) and the background session probe,
                                  tenant layer, zn-auth wiring (`/api/v1/auth`), record API with
                                  module logic on its write path (`zn-logic`), nested `children`
                                  creates, the action endpoint and the password route, the principal
                                  reader and users' time zones, hardening, health, the admission
                                  layer (`admission.rs`: the one tenant admission check of every channel, `503 ZN-H426` for a held tenant,
                                  `404 ZN-H404` like an unknown host for a suspended one);
                                  `suspended.rs`: the suspended tenants read at start and again
                                  every `ZN_SUSPENDED_REFRESH_MS` on the control connection, one
                                  statement through `zn_tenant__suspended__ix` (decisions 7.1
                                  "Suspended tenants listed while serving", `ZN-H512`);
                                  `tests/suspended.rs`; `relaxed.rs`: the columns install runs
                                  made nullable, read at start and every
                                  `ZN_RELAXED_REFRESH_MS` on the control connection, one statement
                                  a page of 10,000 with the mark, a view trusted on the database's
                                  clock the lesser of its G and the stored G, less the range
                                  statement timeout and 1 s, after its read; each trusted page
                                  carries that instant into its statement (decisions 3 "A field
                                  made optional during a rolling deploy", `ZN-H538`);
                                  `tests/relaxed.rs`; `health.rs`: readiness, one ping pair per
                                  `ZN_READY_CACHE_MS` shared by every probe, within
                                  `ZN_READY_PING_MS`, generic bodies;
                                  `holds.rs`: the held tenants read at start and again every
                                  `ZN_HOLDS_REFRESH_MS` while serving, one statement through
                                  `zn_held_tenants` (decisions 7.1), a failed read keeping the
                                  last view (`ZN-H505`); `tests/holds.rs`;
                                  `tenant/changes.rs`: the host change log read every
                                  `ZN_TENANT_REFRESH_MS` on the control connection, expiring
                                  the cached hosts it names (decisions 7.1 "Host changes",
                                  `ZN-H507`); `tests/tenant_changes.rs`;
                                  `local`: the router driven in-process for tools (`zn tenant create`, tests),
                                  as a fixed principal or behind the auth layer, no axum types in
                                  its surface; `logging`: the binaries' stderr logs (`zn-server`,
                                  `zn`), the only `tracing-subscriber` setup;
                                  `writes`: writes per principal (decisions 8 "Writes per
                                  principal"): a class for every route, the layer that takes a
                                  token before a write's handler (`429 ZN-H443`), the bill and its
                                  row meter settled on drop, the job lane's page, the
                                  `ZN_WRITE*` settings and the `test-clock` feature's hand-moved
                                  clock; `writes/tests.rs`, `tests/write_allowance.rs`;
                                  the job worker (`jobs`: the framework sweep and module schedules, a
                                  page at a time as their role through `records::schedule`, `ZN_JOBS`);
                                  the delete job (`cascade/`, decisions 2.2 "The delete job, part 1: the
                                  server"): `edges.rs` what a job of each root model relies on (tables,
                                  expected foreign keys, walk edges, digest), `start.rs` the start
                                  (`503 ZN-H445`, `ZN-H528`), `job.rs` the bulk kind's handler and its
                                  counts, `route.rs` `GET /api/v1/jobs/{id}` (`404 ZN-H518`);
                                  `tests/cascade_job.rs`;
                                  no data caps on reads (decisions 3): pages cut to the answer
                                  budget (`records/page.rs`, the `ZN_*` read settings `Reads`),
                                  keyset cursors `next`/`after` and `more` (`records/cursor.rs`),
                                  one related list paged on its own (`records/related.rs`,
                                  `.../records/{id}/related/{field}`), paged groups
                                  (`records/group.rs`, groupable by zn-engine's `compile::group::term`,
                                  the rule `zn check` applies to a view's default grouping), each
                                  group with its first records (`records/grouped.rs`, the `records`
                                  part; `tests/grouped.rs`);
                                  `tests/answers.rs`;
                                  answers written in one pass into bytes that own their
                                  answer memory until freed (`records/json.rs`; decisions 3
                                  "Bytes and memory in flight"), deferred values `null` and
                                  listed in a `deferred` side table; `tests/memory.rs` (resident
                                  memory of concurrent maximal answers, its own binary); `Idempotency-Key` on
                                  the four write routes (`records/key.rs`, the `ZN_IDEMPOTENCY_*`
                                  settings `Idempotency`, decisions 3 "Request keys") and per-row
                                  unique conflicts (`records/changes.rs` `conflicts`);
                                  `tests/idempotency.rs`; the password route (`records/password.rs`)
                                  and the attach guard on `file` fields (`records/attach.rs`,
                                  decisions 7.8 "As built, step 3b"); gapless numbering on the
                                  write paths (`records/sequence.rs`, the draw and the
                                  `sequence.explicit` record in `records/key.rs`' commit, decisions
                                  7.17, the draws' meter `SequenceMeter` read by `metrics.rs`
                                  `Sequences`), `tests/sequence.rs`; caller checks on the write path
                                  (`records/callers.rs`: which checks a written row runs, judged in
                                  the write's transaction, `422 ZN-H950`; decisions 2.2), unit tests
                                  in `records/callers/tests.rs`, live in `tests/callers.rs`; what
                                  a condition means (`spec/vectors/conditions.json`) in
                                  `tests/conditions.rs`;
                                  the audit log's read model (`records/audit.rs`, `POST
                                  /audit/search` and `/audit/count`, decisions 7.7 "Reading";
                                  `tests/audit_read.rs`); the audit records of writes to user
                                  records (`records/user_audit.rs`, appended in `records/key.rs`'
                                  commit, decisions 7.7 "As built (AUDIT-1, the user writers)"),
                                  `tests/audit_users.rs`; a user turned off loses every session in
                                  the same commit (decisions 7.7 "Ending sessions",
                                  `tests/user_disable.rs`); writes only an account administrator
                                  makes (`caller.rs` `account_admin`, `records/apply.rs`
                                  `account_gate`, decisions 7.9 "Account administration",
                                  `tests/account_admin.rs`); the principal cache told about every
                                  model a write touched (`tests/principal_cache.rs`); the screen an
                                  action's answer opens (`records/open.rs`, judged in `records/ops.rs`
                                  `apply` before the first op, decisions 2.2; `tests/actions.rs`);
                                  `observe`: a `zn_obs` scope per request, HTTP metrics by route and
                                  class, the request line, `zn-request-id` and `"request"` in error
                                  answers (`tests/observe.rs`; the password route's own lines in
                                  `tests/password_log.rs`); `metrics`: the operator listener
                                  (`ZN_METRICS_ADDR`, `GET /metrics`, bearer token, rate, one scrape
                                  at a time) and every `stats()` read at scrape; `logging` also
                                  `start` (JSON or text through the log queue), `request` and
                                  `panic_hook` (a panic logs `ZN-H499`, its thread and location,
                                  never its message; both binaries install it); `harden::caught`
                                  (a panicking handler answers `500 ZN-H499`, or `503 ZN-H455`
                                  after its `COMMIT` was sent, `harden::panicked`;
                                  `tests/panics.rs`, its own binary for the process-wide hook); benches
                                  `line` (the request line) and `layer` (observation around a stub
                                  router) for `tools/bench.py`; `listener`: both listeners' accept
                                  loop on hyper's HTTP/1 server connection (connection slots, the
                                  head and idle timeouts, shutdown; decisions 8 "Listener limits");
                                  `inflight`: the record requests in flight per tenant behind the
                                  auth layer (`503 ZN-H441`); `tests/listener.rs`;
                                  `migrate`: the one framework-migration runner (`zn migrate`, or a
                                  start with `ZN_MIGRATE_ON_START=on`); `schema`: a start that does
                                  not migrate reads the installed version and waits not ready
                                  (`ZN-H495`); `startup`: the isolation check, the application
                                  role's own set (`ZN-H434`),
                                  the pool role; the master key loaded and checked at start in
                                  `lib.rs` (decisions 7.6);
                                  `proxy`: the client address behind `ZN_TRUSTED_PROXIES`
                                  (decisions 8 "Trusted proxies"; `proxy/tests.rs`); `partitions`:
                                  the partition headroom read every `ZN_PARTITION_CHECK_MS` for
                                  readiness and `zn_partition_headroom_seconds` (decisions 7.7);
                                  `zones`: users' time zones
    zn-cli/                     ● `zn`: new, build, check, test, plan, migrate, tenant create|token|release,
                                  secret keygen|set|list|delete, serve, maintain (planned:
                                  docs, import, mcp; migration tests in `zn test`)
    zn-engine/                  ● registry, manifest loader, access compiler, filter AST, capabilities,
                                  logic contract checks and `encoding` (how values cross into logic);
                                  `compile/order.rs`: sort orders, the terms a keyset cursor carries
                                  (zn-sql `keyset.rs` renders the rows after it, nested or split by
                                  runs); `registry/held.rs`: the index keys of `paths::planned` (the
                                  one list zn-schema's `path_index.rs` builds from) per
                                  model and `Model::held`, the leading order terms one holds (the
                                  runs a continued search page is split on);
                                  `compile/flip.rs`: `!=`, `not_in` and `= null` through references as
                                  `not` of their positive twin, read by `paths` too;
                                  `compile/formula.rs`: a formula compute to `zn_sql::query::Expr`
                                  (`Compiler::formula`, `Compiler::for_formulas`), its result scale
                                  and size checked by `zn check` in `check/formula.rs` (`ZN-E270`,
                                  `E271`, cycles `E275`, the delta warning `E296`);
                                  `check/accounts.rs`: the warning at a record rule writing user
                                  records (`ZN-E520`, decisions 7.9 "Account administration");
                                  `tests/fixtures/formulas.json` holds the models of the formula
                                  vectors; mail definitions, mailboxes, action `sends` and timeline
                                  roles: `manifest/mail.rs`, `registry/mail.rs` (ids, shape, expiry,
                                  model and roles: `ZN-E301`-`E303`), `check/mail.rs` (paths,
                                  subject slots, sends, mailboxes: `E300`, `E303`-`E306`),
                                  `tests/mail.rs`; `paths.rs`: declared filter, sort, login and
                                  view grouping paths (`paths/grouped.rs`) and the index that covers
                                  each (`paths/tests.rs`), read by
                                  `check/indexes.rs` (warnings `ZN-E330`, `E331`) and the planner
                                  (`check/models.rs` `unplanned`, run by `check()` only: `ZN-E335` for a `where` check the
                                  planner refuses, `ZN-M060`; `manifest` exports `CHECK_UNPLANNED_FIX` and
                                  `Constraint::planner_renders`, which the planner calls too); privacy
                                  declarations (decisions 7.11): `manifest/privacy.rs` (`Subject`,
                                  `Retention`, what each kind allows), `registry/privacy.rs` (the person
                                  graph: `Registry::erasures`, `reached_by`, `Model::analytics_fields`,
                                  `ZN-E265`; `registry/privacy/tests.rs` counts its steps at scale),
                                  `check/privacy.rs` (`ZN-E260`-`E269`; `check/privacy/erased.rs`: check
                                  constraints against the erase values), `tests/privacy.rs`,
                                  `tests/privacy_graph.rs`; sequences (decisions 7.17):
                                  `manifest/sequence.rs` (`Sequence`, the format parser and renderer,
                                  `Reset::period`, `Date`; unit tests in `manifest/sequence/tests.rs`),
                                  `check/sequence.rs` (`ZN-E430`-`E437`, `E439`), `tests/sequence.rs`
                                  (the findings and `spec/vectors/sequence.json`); views (decisions
                                  4.2 part 11): `manifest/view.rs` (`View`, `GroupTerm`, `Bucket`,
                                  `Axis` and VK1's limits, which the SDK copies in `view-limits.ts`;
                                  unit tests in `manifest/view/tests.rs`), and the views pipeline's
                                  contract (decisions 4.4): `manifest/view/template.rs` (`Node`,
                                  `Element`, `Directive`: a view's `template`), `manifest/view/patch.rs`
                                  (`ViewPatch`, `Op`, `OpKind`, `Place`: `Manifest.view_patches`),
                                  `manifest/view/policy.rs` (`ViewPolicy`, the typed reader of the SDK's
                                  `view-policy.json`), `manifest/view/grammar.rs` (`Grammar`: the
                                  policy's name grammars, a regular expression subset matched by a
                                  Thompson automaton, its input bounded by `MAX_MATCH_BYTES`), each with its `tests.rs` beside it; a disabled
                                  `views/<name>.vue`, a view or a patch file, accepted by
                                  `check/local.rs` (`ZN-E185`),
                                  `view_types.rs` (the view types registry: `ViewTypes`, `ViewKind`
                                  and the framework's kinds, 11.4), `registry/views.rs` (the views,
                                  `Registry::view`, `Registry::offered` with the generated views;
                                  `ZN-E519`; `registry/views/tests.rs`), `check/views.rs` (kinds and keys `ZN-E517`, the default
                                  grouping `E518`, generated names `E519`), `compile/group.rs` (the
                                  group route's groupable rule, `group::term`, which zn-server's
                                  `records/group.rs` calls), `tests/views.rs` with
                                  `tests/fixtures/views.json` (the golden table of kinds); the views
                                  pipeline's checks (decisions 4.4): `view_components.rs` (the
                                  framework's components and widgets), `views/ids.rs` (element ids),
                                  `views/policy.rs` (the element policy of part 5), `views/merge.rs`
                                  (the merge of part 6: stand-ins, the gone map, slots, each module's
                                  perspective), each with its `tests.rs` beside it,
                                  `check/view_tree.rs` (each file's tree, `ZN-E519`, `E530`-`E533`),
                                  `check/view_patches.rs` (patch files and the merged trees,
                                  `E532`-`E538`), `tests/view_tree.rs`, `tests/view_patches.rs`,
                                  `tests/view_vectors.rs` (`spec/vectors/views.json`),
                                  `benches/views_merge.rs`,
                                  `check/callers.rs` (caller checks, decisions 2.2: `ZN-E540`-`E543`)
                                  and `tests/callers.rs` with `spec/vectors/checks.json`,
                                  money and languages (decisions 7.20): `registry/currency.rs` (the
                                  currency model, `Registry::currency`), the principal's language in
                                  `registry/principal.rs` (`ZN-E478`), `check/money.rs` (`ZN-E470`,
                                  `E472`-`E474`, `E479`; `E471` in `check/formula.rs`), `money.rs`
                                  (`fits`: the money a write fits, `ZN-H872`, `ZN-H873`; unit tests
                                  in `money/tests.rs`), `tests/money.rs`,
                                  action targets (decisions 4.5): `targets.rs` (the table `TARGETS`
                                  and the checked set `Targets`; its test reads the SDK's mirror
                                  `targets.ts`), `check/targets.rs` (`ZN-E564`, `E565`, run while the
                                  registry is built), `tests/targets.rs` (with the actions an extension
                                  adds, `registry/actions.rs`), view options (decisions 4.2 part 12):
                                  `view_options.rs` (`ViewOptions`, the typed reader of the SDK's
                                  `view-options.json`; its rules in `view_options/tests.rs`),
                                  `manifest/view/option.rs` (`OptionValue`: a view's `options` as
                                  written), `check/view_options.rs` (`ZN-E571`-`E574`, called by
                                  `check/views.rs`), `ViewKind::options` in `view_types.rs`;
                                  `rights.rs`: which fields a caller reads (`Registry::rights`,
                                  decisions 7 "One answer for a field"), asked by every channel
                                  (`rights/tests.rs`; its routes in zn-server
                                  `tests/field_rights.rs`)
    zn-sql/                     ● the ONLY crate that builds SQL or holds a Postgres client: query model,
                                  renderer, DDL, `Db` (tenant-scoped reads, write transactions; `Db::read` /
                                  `Tx::read`: a screen's read as one statement, `query::Read` rendered in
                                  `render/read.rs` (a continued page split by runs as a chain of
                                  parts, `keyset::split`; walked live in `tests/keyset.rs`),
                                  nested `record[]` decoded in `decode/records.rs`,
                                  the answer typed in `db/read.rs`; each group with its first
                                  records, `query::GroupedRead` rendered in `render/grouped.rs` and
                                  decoded in `db/read/grouped.rs` (`Db::grouped`, `tests/grouped.rs`);
                                  columns shown on some rows only, `query::Mask` rendered in
                                  `render/masks.rs` (unit tests in `render/tests/masked.rs`, live
                                  in `tests/masks.rs`), named in the answers by zn-server's
                                  `records/graph.rs` (`records/graph/tests.rs`);
                                  of each table's listed ids those its filter passes,
                                  `query::Listed` rendered in `render/listed.rs` and sent by
                                  `Db::listed` (unit tests in `render/tests/listed.rs`, live
                                  in `tests/listed.rs`);
                                  `render/adjust.rs`: `Adjust`, a
                                  stored sum moved by its owners' deltas; `render/failing.rs`:
                                  `query::Failing`, the first failing row of each caller check in
                                  one statement, read by `Tx::failing` (unit tests in
                                  `render/tests/failing.rs`); `render/links.rs`:
                                  `InsertLinks`, the links of many records of one `ref_many` field in
                                  one statement (two arrays); point lookups prepared per reader
                                  in `db/prepared.rs`, and the job lease once per writer
                                  connection on a generic plan in `db/generic.rs` (proved by
                                  `tests/lease_prepared.rs`); every parameter sent as text and declared
                                  with the type of its cast in `param.rs` (`tests/typed_params.rs`,
                                  the scan's bench `benches/declare.rs`); three lanes, point readers, leased range
                                  scanners and writers, each with its server-side bounds as startup
                                  options in `db/limits.rs` (`Limits`, `Waits`, `Opening`,
                                  `DbConfig::requests|jobs|install|check`), the per-tenant share,
                                  reconnect backoff and lane metrics in `db/lane.rs`), `control`
                                  (tenants, hosts; `control::migrator`: ledger, lock, the schema release, the tenants'
                                  finished targets in `migrator/sync.rs`, the numbers a numbered
                                  field's unique index refuses counted per tenant in
                                  `migrator/numbered.rs`, the relaxed columns and
                                  their mark in `migrator/relaxed.rs` with `Db::read_trusting`
                                  sending a trusted page only on a leased scanner before an
                                  instant, `tests/relaxed.rs`; `control::changes`: the
                                  host change log, its triggers and the page after a snapshot
                                  mark, `tests/host_changes.rs`), `admin`, `queue`
                                  (the job queue's fixed statements and tables: leases with `SKIP
                                  LOCKED`, idempotent enqueue, the tick lock, purge), `meter`
                                  (statements, syncs and round trips per task; feature `meter`, tests only),
                                  `tls` (rustls connector; `sslmode`, `sslrootcert`, decisions 7.3);
                                  `task` (`task::stopped`: the fixed text of a joined task that
                                  panicked or was cancelled, used by every crate that joins one, so
                                  a panic's payload never reaches an error or a log line; here
                                  beside `block_on`, as the one runtime helper every such crate
                                  already depends on);
                                  formula computes (`query::Expr`, `Recompute`, `computed` on
                                  `Insert`/`Update`) rendered in `render/expr.rs`, unit tests in
                                  `render/tests/expr.rs`, live digits and tenant isolation in
                                  `tests/formula.rs` (fixture `tests/common/formula.rs`);
                                  `budget` (the answer budget: `Read::cells` over `DbConfig::answer_cells`
                                  refused first in `Db::read` / `Tx::read`, `ZN-S332`, decisions 3);
                                  answers read row by row within `DbConfig::answer_bytes` (`db/read.rs`:
                                  `Sink`, `Decoder`, pages cut early, a first row fitted with
                                  deferred values; `db/read/size.rs`: each row counted as the JSON
                                  the server writes, keys, cursors and side tables included) and
                                  the answer memory per pool, a tenant at most
                                  half (`db/memory.rs`, `ZN-S335`), live in `tests/stream.rs`;
                                  `db/aggregate.rs` (the aggregate share: a `zn_fair` slot per
                                  `query::Whole` statement, a group or an exact count, before answer
                                  memory and the scanner, `ZN-S337`; decisions 8 "Aggregate share"),
                                  live in `tests/aggregate.rs`;
                                  `db/bounded.rs` (`ReadBudget`, `Tx::select_within`: the reads of
                                  one logic batch under one byte budget, counted in the caller's
                                  measure as rows decode, decisions 2.1 "Input budget"), live in
                                  `tests/bounded.rs`;
                                  `ddl/function.rs` (`DdlOp::Function`: framework functions, the
                                  reviewed definer list `DEFINERS`, the writer definers `WRITERS`
                                  with their reserved migrations and `Function::writer`,
                                  `ZN-S389`/`ZN-S391`; decisions 7.7) and
                                  `DdlOp::CreatePartialIndex`; `across` (the cross-tenant listings
                                  `Db::due_tenants`, `Db::queue_depth`, the across role read for the
                                  start check, migration `sql-0001-across`; decisions 7.1), live in
                                  `tests/across.rs`; `audit_role.rs` (the audit role's start check
                                  `Db::audit_role`, its exact rights `AUDIT_RIGHTS`; decisions 7.7
                                  "Writer definers"; unit tests in `audit_role/tests.rs`), live in
                                  `tests/audit_role.rs`; waves (decisions 8 "Waves"): `db/wave.rs`
                                  (`Wave`, `Item`, `End`, `Answers`, `WaveError`, `Outcome`,
                                  `Db::write|open|waves`, `Tx::send|finish`, the ordered join and
                                  the commit rule; unit tests in `db/wave/tests.rs`),
                                  `render/guard.rs` (`Guard` and `Lock` texts, unit tests in
                                  `render/tests/guard.rs`), `wave` (the `zn_guard` function and
                                  migration `sql-0002-guard`), live in `tests/wave.rs`;
                                  write runs (decisions 2.3 "Writes in runs"): `db/savepoint.rs`
                                  (`Tx::savepoint_then_select_skip_locked` in a `query::RowLock`
                                  mode, at most `db::SAVEPOINTS` per transaction,
                                  `Tx::rollback_to_savepoint`,
                                  `Tx::rollback_to_savepoint_then_select`), `Tx::lock_cap`,
                                  `render::select_for_update_skip_locked`,
                                  `render::select_skip_locked` and
                                  `render::update_rows_max` (the bind limit), live in
                                  `tests/writes.rs`;
                                  `request_key` (`zn_request_key`, migration
                                  `sql-0003-request-keys`: claim, guarded finish, look-up, sweep;
                                  wave item `Item::Fixed`) and `collisions` (unique conflicts per
                                  row in one statement, `render/collisions.rs`), live in
                                  `tests/request_key.rs`; `sequence` (`zn_sequence_counter`,
                                  migration `sql-0010-sequence-counter`: the key builder, the
                                  renderer, the draw, the date fills, `Numbering` with a
                                  create's numbering and its `sequence.explicit` record;
                                  decisions 7.17), unit tests in `sequence/tests.rs`, live in
                                  `tests/sequence.rs`, the render benches `benches/sequence_draw.rs`,
                                  `benches/sequence_draw_page.rs` and `benches/sequence_format.rs`
                                  (#557); `cascade` (the delete jobs' tables
                                  `zn_cascade` and `zn_cascade_work`, migration
                                  `sql-0011-cascade`, the checks `frozen_row`, `free_row`,
                                  `frozen_targets` and `free_targets` every write composes in;
                                  decisions 2.2 "Deletes too big for one request"; the
                                  check-pass values' encoding `encode`, `vals` and the hiding
                                  states `HIDING` in `cascade/encode.rs` and `cascade.rs`; the
                                  job terms, `overlay_select` and `Tx::overlay_select` in
                                  `render/cascade.rs`, decisions 2.2 "The query model of the
                                  delete job"), unit tests in `cascade/tests.rs`,
                                  `cascade/encode/tests.rs` and `render/cascade/tests.rs`, live
                                  in zn-sql's own `tests/cascade.rs` and zn-server's
                                  `tests/cascade.rs`; the delete job's statements (decisions 2.2
                                  "The delete job's statements (part 3b step 5a)"): the typed
                                  cursor `cascade/cursor.rs`, the start `cascade/start.rs`, the
                                  edge gate `cascade/edges.rs`, a page's statements
                                  `cascade/job.rs`, the route's read `cascade/route.rs`, migration
                                  `sql-0023-cascade-walk` (`walk_migrations`), unit tests in
                                  `cascade/cursor/tests.rs` and `cascade/job/tests.rs`, live in
                                  `tests/cascade_job.rs`; the held queue guards
                                  `queue/held.rs` (`release_held`, `lease_held`,
                                  `ENQUEUE_COLUMNS`);
                                  `principal` (the principal read: a
                                  session or a user with its companies and roles in one
                                  statement, `Db::principal`, text in `render/principal.rs`,
                                  unit tests in `principal/tests.rs`; decisions 7.1); `secret`
                                  (`zn_tenant_key`, `zn_secret` and the control table
                                  `zn_secret_check`, migration `sql-0005-secrets`: the data key
                                  ensure, set, delete, the keyset list without values, the batch
                                  fetch; migration `sql-0006-secret-keys-append-only`
                                  (`keys_append_only`: data keys append-only for the application
                                  role); migration `sql-0007-secret-check-append-only`
                                  (`check_append_only`: the check append-only for the control
                                  role); `Control::secret_check` (the start stores the check) and
                                  `Control::stored_secret_check` (read only, the `zn secret`
                                  commands) in `control/secret_check.rs`; decisions 7.6), unit
                                  tests in `secret/tests.rs`, live in zn-secret's
                                  `tests/store.rs`; `control/isolation.rs` (`CONTROL_RELATIONS`,
                                  the control tables and sequences the start's isolation check
                                  covers, and `control_relations`, those a list of ops creates;
                                  the own sets of both role checks: `functions`, `granted`,
                                  `outside`, and the marks the renderer writes, `CONTROL_MARK`
                                  and `FUNCTION_MARK`; unit tests there compare both over zn-sql's
                                  lists, zn-server's `migrate.rs` over every list; decisions 7.1
                                  "Own sets, not lists of what is refused" and "Own sets read
                                  from the catalog");
                                  `control/role.rs` (`ControlRole`: the control connection's
                                  one role statement, the pool role's facts plus membership of
                                  the application role and the first object outside its own
                                  set it reaches,
                                  judged at start as `ZN-H520`, #115; decisions 7.1 "The
                                  control connection runs as the control role alone");
                                  `partition` (time partitions, decisions 7.7: the declared
                                  `TABLES`, `Month`, the settings `Ahead`, `Keep`, `CheckEvery`
                                  and `StatementLimit`, the partition mark, the parent and
                                  partition DDL, `Db::partition_heads`; unit tests in
                                  `partition/tests.rs`) and `control/migrator/partitions.rs`
                                  (`Migrator::partitions`: make ahead for every table, then per
                                  table finish a pending detach, indexes, expire, past failures),
                                  live in `tests/partitions.rs`; `audit` (the audit log,
                                  decisions 7.7: `audit/body.rs` the records and the append,
                                  `audit/verify.rs` verification and anchors, `audit/read.rs` the
                                  read model `Db::audit_page` and `Db::audit_count`; unit tests in
                                  `audit/tests.rs` and `audit/read/tests.rs`), live in
                                  `tests/audit.rs`; `files` (`zn_blob`, `zn_file`,
                                  `zn_file_derived`, `zn_blob_trash`, migration
                                  `files-0001-tables`, listed by zn-install; decisions 7.8), unit
                                  tests in `files/tests.rs`, live in zn-schema's `tests/files.rs`,
                                  and the read's file join `query::FileJoin` (`render/read.rs`,
                                  decoded as `db::FileMeta`); `append_only` (`APPEND_ONLY`,
                                  every table append-only, the role it is for and whether it is
                                  read only, `revoked`, those a list of ops makes append-only,
                                  `listed`, the list the check binds, and the column the pool and
                                  control role statements add: the first one, or partition at any
                                  depth, the role may `UPDATE`, `DELETE`, `TRUNCATE` or
                                  `MAINTAIN`, or `INSERT` into when read only; unit tests in
                                  `append_only/tests.rs`, zn-server's `migrate.rs` over every
                                  list, live in zn-server's `tests/startup.rs`; decisions 7.1);
                                  `render/bucket.rs`: a local time in a zone, `Cond::Local` as
                                  `timezone($zone, $local)` (a date's midnight in its own offset,
                                  decisions 7.1, #810; VK2's date buckets grow here), against
                                  Postgres in `tests/local_time.rs`; `money` (decisions 7.20: the six
                                  money functions and migration `sql-0018-money`, `MAX_DECIMALS`,
                                  the one decimals writer `money::decimals`, `MoneyState`; unit
                                  tests in `money/tests.rs`), the currency cut `Expr::Money` in
                                  `render/expr.rs`, the write check, the re-fit and the stored
                                  values' re-cut page (`Fit`, `RecutPage`, `Tx::recut`) in
                                  `render/money.rs` (unit tests in `render/tests/money.rs`), live
                                  in `tests/money.rs` and the vectors in `tests/formula.rs`, the
                                  cut's render bench `benches/currency_cut.rs`;
                                  `bulk` (decisions 7.26 part 6, DD3: `Bulk`, `BulkModel`,
                                  `Parent`, `RunsInto`, `IdRun`, `MAX_PAGE_BYTES`,
                                  `Tx::bulk_insert`; unit tests in `bulk/tests.rs`) and
                                  `render/bulk.rs` (one page's tree in one statement, a `MERGE`
                                  over `unnest` per model, unit tests in `render/tests/bulk.rs`),
                                  live in `tests/bulk.rs`, the render bench `benches/bulk_insert.rs`
                                  and the measurement `examples/bulk_measure.rs`;
                                  `ids` (decisions 7.1 "Record ids are the framework's", #754: migration
                                  `sql-0021-ids-always`, then `sql-0022-ids-always-jobs` for the
                                  jobs' two tables, every framework identity `GENERATED ALWAYS`
                                  bounded by `ddl::ID_MAX`, 2^53 - 1; `DdlOp::IdentityAlways`), live
                                  in `tests/ids.rs`
    zn-schema/                  ● schema planner: manifest diff to ordered, lock-safe DDL with risk levels;
                                  `path_index.rs`: the `(tenant_id, column, id)` index of every declared
                                  filter nothing else covers, `(tenant_id, column, <default order>, id)` for
                                  a carried rule's `=` condition (zn-engine `paths/listed.rs`) and one `(tenant_id, t1, ..., id)` index
                                  per default order, each term in its direction (`tests/paths.rs`)
    zn-runtime/                 ● QuickJS logic bridge + runtime pool (only crate allowed `unsafe`, only in `src/quickjs/raw.rs`); engine conformance suite in `tests/conformance/`; the pool's caller deadline, abandoned-call skip and per-tenant queue share (`pool.rs` on `zn-fair`, scripted-engine tests in `pool/tests.rs`); one trial load per module bytecode, shared by installs at the same time (`pool/flight.rs`); the kept runtimes accounted by measured memory in one budget with a share per tenant (`pool/cache.rs`); the many-tenant cache probe (`examples/cache.rs`) the cached pool call bench (`benches/pool_call.rs`) and the runtime build bench (`benches/instantiate.rs`, a runtime from bytecode with its realm frozen); the realm freeze every runtime runs before the bundle (`src/quickjs/realm.js`, compiled once by `realm.rs`; conformance `tests/conformance/realm.rs`); turns between tenants by run time on each engine thread (`pool/turns.rs`, the thread's `Lane` in `pool.rs`); each call's `Timing` (when its thread took it, how long it ran) through `Reply::send_timed`, and `Reply::taken` at the take, so a caller that stopped waiting still splits wait from run time (rule 20)
    zn-testkit/                 ● template databases, `TestDb` clone per test, `measure` + `Budget` for the
                                  round-trip budget tests, `fairness` (probes that assert their own
                                  admission while another tenant floods a shared resource; times
                                  nothing) (dev-dependency only)
    zn-install/                 ● module install/upgrade executor: modules from `ZN_MODULE_PATH`, bundle
                                  checks (SHA-256, trial load, exports), the schema plan applied once per
                                  database (`zn_schema_release`, `zn_flag`), its steps recorded with
                                  the release and run from there (`steps.rs`, `install-0013-steps`,
                                  `tests/steps.rs`), what a target gets against the recorded releases,
                                  for the executor and a server's start alike (`stand.rs`, `fit.rs`),
                                  also on a database a newer `zn` migrated (`newer.rs`, `ZN-M114`,
                                  `tests/newer.rs`), per tenant role records,
                                  shipped data (`src/shipped/`: read, check, load, store, value; the
                                  `zn_module_data` table), recomputes and `zn_module` records; each of
                                  these transactions retried after a lost deadlock (`retrying.rs`); a
                                  tenant whose shipped data fails, or whose recompute page of one row
                                  runs past the logic deadline or memory limit (a bigger page is
                                  halved first, `recompute.rs`), held in `zn_tenant_hold`, and an
                                  operator's audited release of a hold (`zn_tenant_hold_release`;
                                  `hold.rs`); each tenant's job schedule states written where they
                                  are born (`tenant.rs`, `zn_sql::queue::schedule_state`); the
                                  recompute page settings, rows, lock wait and compute deadline
                                  (`pages.rs`); the key of a run's target, so tenants already up to
                                  date are skipped (`sync.rs`); the columns a plan makes nullable
                                  recorded and waited for before `NOT NULL` goes (`apply.rs`,
                                  `install-0007-relaxed`, `tests/relaxed.rs`); the unique index of a
                                  field installed numbered before SQ1 built once, repeated numbers
                                  refused with `ZN-H819` (`apply.rs`, `install-0008-numbered`,
                                  `tests/numbered.rs`); both halves' waits for delete jobs
                                  (`cascade.rs`, `ZN-M096`; decisions 5 "The install waits for delete
                                  jobs"; `tests/cascade_hold.rs`) and the check of the references the install's logic sets
                                  (`recompute.rs`, `shipped/load.rs`; decisions 2.2 "The install's
                                  own references"; `tests/cascade_refs.rs`); the stored-values step
                                  that re-cuts money stored before the fit check (`money.rs`; decisions
                                  7.20 part 15; `tests/money.rs`)
    zn-logic/                   ● module logic against stored records, shared by the server's write path
                                  and `zn-install`: batch loading (`Loader`: trusted, or cut to the
                                  caller's reads, within the logic input limit while it reads), values between the database, columns and logic JSON, the
                                  runtime holder (bundles compiled once, loaded per tenant), call
                                  grouping and watches (`plan`; the reverse watch index,
                                  `Plan::watchers` and `Plan::upstream`, and the fields pointing at
                                  each model, `Plan::referring`, #929, #942), function defaults and computes before
                                  an insert (`prepare`), recomputes and logic constraints after a write
                                  (`effects`); stored formulas compiled once per plan
                                  (`Plan::formulas`, not read by the write path yet, #938); `decimal` (own exact decimal, `Dec`, `Big`) and
                                  `formula` (the Rust formula evaluator, `eval`, `RowSource`,
                                  `eval_money` with its `Money` context for a cut to the currency
                                  and the mix check of a sum of children's money, and `delta`, a
                                  child write's change to a stored sum, `delta_money` for children's
                                  money with its currencies), `money` (`fit`: an action's money
                                  argument fitted to its currency), tested on every group of
                                  `spec/vectors/formula.json`; the bench `benches/currency_cut.rs`
                                  (one record's cut to the currency), and `benches/watch_reach.rs`
                                  (`Plan::upstream`) and `benches/plan_build.rs` (`Plan::new`) on the
                                  scale registry of 2,000 models of `benches/common/scale.rs`, which
                                  the plan's tests include too; `tests/delta.rs` proves the delta
                                  equals a full recompute over 1,000 random child writes, with
                                  currencies too; `hide` (the hiding terms an outside write's loads
                                  ride while a delete job deletes, `Loader::hidden`,
                                  `Effects::meets_jobs`; decisions 2.2 part 3b)
    zn-jobs/                    ● background jobs and schedules: `enqueue` (idempotency keys), the
                                  `Worker` (lease with SKIP LOCKED, one transaction per job with its
                                  completion, retry with backoff, dead letter, timeout, panic left to
                                  its lease), schedule `tick` (a firing skipped while its kind is pending),
                                  admission per tenant (`Admit`: a suspended or held one, or any on a
                                  view that could not be read, gets framework work only; a firing
                                  refused on an old view is put off, not missed), a shutdown grace, the queue migration, the framework sweep
                                  (`sweep.rs`: `SweepConfig`, `Swept`, `sweep_parts`, `purge_page`); all SQL in `zn_sql::queue`; job slots on `zn-fair`
                                  (one per writer, a share per tenant), the continuous loop in
                                  `serve.rs` (`Due` listing, round robin, visit bounds, jobs cut at
                                  shutdown given back by token, one write per tenant), spread firings (`tick_spread`, `offset`), the
                                  lease index migration `jobs-0002-lease`, the purge's index
                                  migration `jobs-0003-purge`; effect jobs (`handler.rs`
                                  `EffectHandler`, `Finish`, `Callers`; `effect.rs` the three-phase
                                  runner: claim on a writer slot, perform on an effect slot with no
                                  transaction, record always, `OutcomeSink`, `EffectKeys` keyed by
                                  the host's `EffectKeyer` (`Handlers::with_effect_keys`);
                                  `tests/effects.rs`), caller-carrying `zn.*` kinds
                                  (`enqueue_caller`, the principal reloaded at run);
                                  `metrics.rs` (rule 20: outcomes, retries, run time, queue wait and
                                  module logic time per kind, a registry of the worker's own, the
                                  kind label capped with `other`; the queue depth;
                                  `tests/metrics.rs`); bulk jobs (`bulk.rs`: `BulkHandler`,
                                  `Step`, `Pace`, pages committed one by one inside one lease;
                                  `Handlers::with_bulk`; decisions 2.3 "Bulk jobs";
                                  `tests/bulk.rs`)
    zn-egress/                  ● the only outbound network path: `Egress::send` to a `Destination`
                                  (`Public`: https only, DNS once, every answer checked against the
                                  blocked ranges in `ranges.rs`, pinned connect, certificate for the
                                  name; `Operator`: a deployment endpoint, may be private), redirects
                                  re-checked by hand, `Limits` (timeouts, body cap, content types),
                                  `connect_checked` for SMTP, logs by origin only; the only crate with
                                  hyper's client, rustls and the DNS lookup (deny.toml, check_repo);
                                  shared bounds from `settings.rs` (`Settings`): resolver slots with a
                                  share per `Tenant` in `resolve.rs`, the failed-name cache in
                                  `negative.rs`, requests per tenant and origin and body bytes in
                                  flight in `budget.rs` (on `zn-fair`), the breaker per origin in
                                  `breaker.rs`; operator blocked ranges in `ranges.rs`
                                  (`with_blocked`); one `ZN-G821` for an unreachable public address;
                                  `Egress::stats`; stored secrets in `secret.rs` (the `Secret` trait,
                                  `HeaderValue::secret`, opened per hop right before the connection and
                                  only for a bound origin, a redirect included, `SecretStats`;
                                  `tests/secrets.rs`, the log canary `tests/secret_logs.rs`);
                                  streaming (decisions 7.8): `source.rs` (`BodySource`, a request
                                  body read as it is sent, its length checked, `Request::body_from`),
                                  `stream.rs` (`Egress::stream` and `Streamed`, a body by chunk in one
                                  window of the body budget, `Limits::exact_length`;
                                  `tests/streaming.rs`)
    zn-fair/                    ● the fair semaphore: `Fair` (a global bound with a cap per key, a key at
                                  its cap never holds up another key, `Share` released on drop, `grow`,
                                  `Busy::Total|Key`, `stats`); job slots and egress's shares now, later
                                  answer memory and the hash pool (tokio only)
    zn-obs/                     ● observability, a leaf crate (tokio only; decisions 8 "Observability"):
                                  `ids` (trace and span ids, strict `traceparent`), `context` (`scope`
                                  of one unit of work with its ids, channel, route, tenant, user,
                                  company and `Stats`; `snapshot`, `carry`; `Sandbox`, the module
                                  logic calls, wait and run time of the unit, added by `sandbox` and
                                  read in `Finished.sandbox`), `db` (the hook zn-sql's
                                  meter calls per request; process counters per channel), `registry`
                                  (counters, gauges, histograms with closed label sets, `MAX_SERIES`,
                                  `MAX_LABEL_VALUES`, `ZN-V902`), `source` (values read at scrape;
                                  `Source::registry`, a registry of a source's own, such as the job
                                  worker's, rendered with the process's),
                                  `text` (Prometheus text), `queue` (`LineQueue`, the bounded log
                                  writer, `ZN-V904` notices), `process` (`/proc/self`); benches
                                  `request` and `render` for `tools/bench.py`
    zn-auth/                    ● Principal, passwords (Argon2id), sessions, lockout per client network
                                  plus backstop, sign-in limiter, `zn_credential`/`zn_session`/
                                  `zn_login_failure` migrations (`zn_credential.setup`: the
                                  operator's setup password, the only one a user may replace
                                  through the record route, `auth-0008-credential-setup`),
                                  `http` (the only module with
                                  axum: login/logout/me routes, `protect`, Fetch Metadata check), the
                                  principal cache (`cache.rs`: a shard per tenant, byte budgets, the
                                  shared `Signed` principal and grants, one refresh in flight per
                                  token; unit tests in `cache/tests.rs`), the hash pool's per-tenant share on
                                  `zn-fair` (`password.rs`; `tests/fairness.rs`), the write
                                  allowances (`allowance.rs`: token buckets per principal and
                                  lane, staff and portal maps per tenant under one bound with a
                                  debt ledger; `allowance/tests.rs`, `tests/allowance_memory.rs`); later passkeys,
                                  OAuth 2.1 server, API keys
    zn-secret/                  ● stored secrets (decisions 7.6): `checked` (the one checked open of a
                                  file holding a secret: regular file or a link to one, a nonblocking
                                  open, owner and mode checked on the open file; `ZN_KEY_FILE` and
                                  zn-server's `ZN_METRICS_TOKEN_FILE`), `keys` (the key file `ZN_KEY_FILE`
                                  checked on the open file, `keygen`, the `Wrapper` trait, data keys),
                                  `keyed` (derived keys, one per `Purpose`, and their HMAC-SHA256
                                  `Keyed::digest`), `cipher` (AES-256-GCM-SIV through aws-lc-rs, the format, `wipe`,
                                  `Plain`), `binding` (labelled length-prefixed associated data),
                                  `rules` (names, canonical origins and uses), `limits`
                                  (`ZN_KEY_VERSION`, `ZN_SECRET_*`), `store` (`Keys` and the start's
                                  key check, set, list, delete, open; SQL in `zn_sql::secret`),
                                  `attach` (the call claim's fetch, `Batch` and `Attached`, egress's
                                  `Secret`; `tests/attach.rs`); the only crate using aws-lc-rs for this
    zn-files/                   ● the filestore (decisions 7.8): `settings` (`ZN_FILES_*`, ranges and
                                  the cross checks), `store` (the `Driver` interface, `Local` on disk
                                  under `t/<tenant>/<blob>` by hard link from the spool, `Store` with
                                  `ZN_FILES_STORE_TIMEOUT_MS`), `spool` (a private directory per
                                  instance; `Held`: a file with its slot and bytes, all given back
                                  by one removal step on the blocking pool), `upload` (`Slot`, `Upload` hashed
                                  as it is written, `Spooled`), `pace` (the minimum rate and total
                                  time), `rates` (uploads and bytes per tenant per minute), `sniff`
                                  (the type from the bytes, capped), `types` (the extension table,
                                  the field's `mime`, image sides), `name` (NFC and the name rules),
                                  `commit` (one round trip for known bytes, two for new ones; SQL in
                                  `zn_sql::files::blobs`), `steps` (`Steps`: every blocking file step
                                  under a permit held until its thread is done; `Turns`: one step at a
                                  time on a spool file, the removal last); upload slots, spool
                                  bytes and file steps on `zn-fair`;
                                  `tests/commit.rs` against Postgres; the route is zn-server's
                                  `files.rs`
    zn-template/                ● the template language (decisions 7.24), no dependency: `markup` (the
                                  strict reader: well formed, five named entities, comments dropped,
                                  `MAX_TEMPLATE_BYTES`, nodes and depth), `expr` (the closed expression
                                  grammar, the fixed function list, `MAX_EXPR_NODES`), `tree` (the
                                  allowlist checker over the syntax tree: elements and attributes per
                                  output kind, conditions, loops, `z-limit` and `z-more`, blocks),
                                  `css` (a mail stylesheet by an allowlist over its parsed rules),
                                  `slots` (subjects and file names with `{path}` slots), `url` (the
                                  static link check), `patch` (block patches, applied in dependency
                                  order), `types` (typed checks against the manifest through the
                                  `Schema` trait), `set` (every template of an installation at once,
                                  what `zn check` calls) and `limits` (the contract constants); codes
                                  `ZN-E495`-`ZN-E499`; the evaluator and writers come with TP2
    zn-mail/  zn-sanitize/  zn-report/  zn-i18n/  zn-money/  zn-seq/  zn-hooks/  zn-search/
    zn-ai/  zn-formats/   ○

  packages/                     TypeScript
    sdk/                        ● @znova/sdk: defineModule, model()/extend() sections (define.ts), caller
                                  checks (caller.ts, decisions 2.2), field
                                  chains (chain.ts), conditions, formulas, roles, the filter AST, logic
                                  bundle and generated glue (`zn-build`, bundle.ts, glue.ts; its outputs
                                  written whole into real folders only, outputs.ts; the licence notice of
                                  the SDK code in a bundle, notice.ts), the records
                                  runtime (records.ts, also `ctx.after.mail` and the `send_mail` op),
                                  mail definitions (mail.ts, the `mail/` layout in mail-files.ts),
                                  reports (report.ts), volume generators (decisions 7.26: `generator` and
                                  `extendGenerator` in generator.ts, with `readGenerators`, zn-build's check
                                  of what the sandbox reports before it writes dist/generators.json, the
                                  recipe kinds and `recipe.*` in generate-recipe.ts, the fake catalogue in
                                  generate-catalogue.ts, the counter-based generator in
                                  generate-counter.ts, the value function and
                                  the `generators` helper for `fn` recipes in generate-value.ts) and the template files zn-build writes into the
                                  manifest (template-files.ts; the contract limits it shares with
                                  zn-template in template-limits.ts), the views zn-build reads into the
                                  manifest (view-files.ts: the folder, the blocks, the root, the group-by
                                  grammar, `withViews`; each view's template tree and its element policy,
                                  grammars, static URLs and explicit ids in view-tree.ts, the policy
                                  read from view-policy.json in view-policy.ts, the view patches
                                  written into `view_patches` in view-patch.ts, decisions 4.4;
                                  parsed by Vue's template parser in view-parse.ts,
                                  the only importer of Vue, in the build's parent only, inside a worker
                                  thread of its own with a deadline and a heap limit
                                  (`ZN_BUILD_VIEW_MS`, `ZN_BUILD_VIEW_HEAP_MB`; its start
                                  under its own `VIEW_START_MS`); the contract
                                  limits it shares with zn-engine's `manifest/view.rs` in
                                  view-limits.ts; decisions 4.2 part 11; the options of each view kind
                                  and the device classes, view-options.json, read in view-options.ts and
                                  by zn-engine, and view-resolve.ts, which resolves them for the client
                                  (`resolveOption`, `resolveOptions`, `deviceOf`; no import of Node),
                                  decisions 4.2 part 12; the element policy both sides
                                  read, view-policy.json, and the template and patch types in
                                  manifest.ts, decisions 4.4), and
                                  mailboxes (mailbox.ts), the action targets (targets.ts, `TARGET_NAMES`
                                  and `Target`, no imports so the client reads it too; zn-engine's
                                  `targets.rs` is the contract, decisions 4.5), the typed registry (`zn-types`, registry.ts),
                                  the source positions of the declarations (positions.ts, read in the
                                  check's parser child; joined to the manifest and written to
                                  dist/sources.json by sources.ts, decisions 4 "Source positions");
                                  `@znova/sdk/decimal` (exact decimal arithmetic on text or parsed values, inlined into bundles),
                                  `@znova/sdk/testing` (model test helpers, inlined into test modules;
                                  the sequence format twin and `sequenceOf`, decisions 7.17, which
                                  `chain.ts` `.sequence({...})` uses to check a format),
                                  `@znova/sdk/api` (the record API's request and answer envelopes for
                                  clients, types only: api.ts; decisions 3 "No data caps"; and the view
                                  options' reader, its one run-time code);
                                  schema/: byte copies of spec/'s JSON schemas, which zn-build checks every
                                  manifest against (template.ts `SCHEMAS`), exported as
                                  `@znova/sdk/manifest.schema.json` (decisions 4 "Modules", #340), and
                                  sources.schema.json, which it checks dist/sources.json against,
                                  exported as `@znova/sdk/sources.schema.json`
    client/                     ○ @znova/client: shell, renderers, record store, registries, tokens
    vite-plugin/                ○ compiles the merged .vue templates (patches applied by zn-engine, decisions 4.4) with Vue
    ui-driver/                  ○ `zn ui`: our own Chrome DevTools driver for screenshots and UI checks

  modules/                      ● first-party modules (anatomy in section 3, catalogue in section 5): base;
                                tsconfig.json (type checks every module), data.test.ts (facts about
                                base's shipped data; the data itself is checked by zn-build, section 7)
  spec/                         ● manifest.schema.json, filter-ast.schema.json, sources.schema.json (dist/sources.json) (the SDK ships byte copies in its
                                  schema/), vectors/ shared by Rust + TS tests
                                  (formula.json: the formula specification, generated by tools/formula_vectors.py,
                                  groups ops, formulas, currency, fit and recut;
                                  generate.json: the generators' values, generated by tools/generate_vectors.py);
                                  examples/ modules built by the SDK, read by zn-engine's contract test;
                                  upgrade/ the upgrade gate's seed and fixture module, one folder per
                                  version, each type checked alone by `pnpm typecheck` (`tsconfig.fixture.json`);
                                ○ openapi/: golden OpenAPI documents (decisions 7.1 "The OpenAPI document")
  recipes/                      ○ framework-upgrade codemods, one folder per release
  e2e/                          ○ end-to-end journeys driven by `zn ui`
  evals/                        ○ AI authoring and agent evals
  docs/                         decisions.md, structure.md, sandbox-threats.md (the sandbox threat list,
                                decisions 2.1), guide/ (hand-written: operations.md),
                                generated/ (ignored: code-map.md, rebuilt at session start)
  deploy/                       ● landing/ (the znova.in coming-soon page); ○ Containerfile, self-host compose, cluster manifests
```

## 3. Anatomy of a module

Every module, first-party or external, has exactly this shape. Only the folders it needs exist.
One file per model holds its fields and its behaviour in named sections (decisions 4 "Module authoring");
tests sit beside what they test. `security.ts` is retired and refused (#400); `logic/` still builds function
files a schedule names (the upgrade fixture's history versions use it).

```
modules/<name>/
  module.ts                 defineModule({ name, version, framework, depends, capabilities, public,
                            disabled }); disabled: files switched off while debugging, e.g.
                            ["models/order_line.ts", "views/order_board.vue"]: not loaded (a view not
                            built into the manifest), tables and data kept, a dev build (decisions 5)
  roles.ts                  defineRoles({ user: { label, help }, manager: { ..., implies: ["user"] } }):
                            the module's roles, ids <name>:<role>
  models/                   only snake_case .ts files and their .test.ts, directly here (ZN-M038, decisions 4)
    <entity>.ts             export const Order = model("<name>:<entity>", { label, help, display, order,
                            fields (one chain per field), capabilities, computes, defaults, checks,
                            suggest, actions, principal, access: { can, rules, follow } })
    <module>_<entity>.ts    extend("<module>:<entity>", { fields, computes, defaults, checks: { x: false },
                            access }): another module's model
    <entity>.test.ts        calls the model's sections (`@znova/sdk/testing`: checkOf, computeOf,
                            defaultOf, ctxOf; sequenceOf under `pnpm test` only); runs in the engine
                            via `zn test` and in Node via `pnpm test`; never bundled
  lib/
    <file>.ts               helpers model files import (`../lib/<file>.ts`); plain functions, types only
                            from @znova/sdk
    <file>.server.ts        helpers that run only on the server: checks and actions may use them,
                            computes may not (they also run in the browser, ZN-M051)
    <file>.test.ts          tests of the helpers, beside them
  .gen/                     never committed; only in the folder that holds modules: models.d.ts, the
                            typed registry `zn-types` writes from the built manifests (`pnpm typecheck`)
  views/
    <name>.vue              a view: root <kind-view model="<module>:<entity>" name? label? group-by?
                            kind keys?> (kinds and keys: decisions 4.2 part 11), our components + free
                            HTML + Vue syntax; one <template>, small <script setup lang="ts">/<style
                            scoped> inline, large ones in <name>.ts / <name>.css beside it; nothing
                            else in views/ (ZN-E519); <name> snake_case of at most 63 bytes (70 for a
                            generated view's name, <entity>_list/_form/_search); at most 512 views.
                            zn-build reads each with Vue's template parser and writes its root
                            declaration and its tree into the manifest's `views` (VK1; decisions 4.4)
    <name>.vue              or a patch: <patch view="<module>:<view>"> with add/swap/remove/set/move/
                            wrap on element ids, written into the manifest's `view_patches` (decisions
                            4.4 part 6; refusals ZN-E535); at most 512 patches, one per view
  menus.ts                  navigation entries; also feed the command registry
  sequences.ts  schedules.ts  hooks.ts                    only when used; a schedule names an
                                                          exported function of a model or lib file
  reports/<report>/
    <report>.html           layout in the template language (decisions 7.24), written into the
                            manifest by zn-build
    <report>.ts             export const Invoice = report("<module>:<name>", { label, help, model, roles,
                            records, language, filename, reads, data, customize, ai }): exactly one
                            per folder (ZN-E499)
    <report>.test.ts        optional
    assets/                 images only (PNG, JPEG, SVG, lowercase names); the names are listed in the
                            manifest, the bytes checked when the worker embeds them (TP1)
  partials/<name>.html      <z-partial of="<model>" public="true">: a block other templates include
                            (decisions 7.24; ZN-E497)
  patches/<name>.html       <z-patch template="<id>"> with <z-add place="above|below|start|end"|z-swap|
                            z-remove block="<name>">: block patches of another module's mail or report
                            (decisions 7.24; ZN-E498)
  mail/<name>/
    <name>.ts               export const QuoteSent = mail("<module>:<name>", { label, help, model,
                            records, stream, to, roles, subject, customize, ai, ... }): exactly one per
                            folder; an action lists it in `sends` and calls ctx.after.mail(...)
    <name>.html  <name>.css the body (z-block, z-field) and its styles, CSS inlined at send (the
                            template language: decisions 7.24)
    <name>.txt              optional: the text part written by hand (template elements only)
    <name>.test.ts          optional
  mailboxes.ts              export const Support = mailbox("<module>:<name>", { model, role, create,
                            writes, ... }): inbound handlers; the functions are exports of a model or
                            lib file
  calls/<name>/
    <name>.ts               export const RegisterInvoice = call("<module>:<name>", { label, help, model,
                            records, roles, to, method, dedupe, reads, request, reply, failed, writes,
                            ai, ... }): exactly one per folder; an action lists it in `calls` and calls
                            ctx.after.call(...) (decisions 4 "Call definitions"; planned)
    <name>.test.ts          optional
  i18n/
    en.json                 generated source catalogue (committed)
    <lang>.json             translations
  data/                     shipped records with stable keys (installed always; format below)
  demo/                     sample records, loaded only into tenants with the demo mark, in pages
                            (decisions 7.26; today: only with the executor's demo option)
  generators/<entity>.ts    exports one generator("<module>:<entity>", { fields, children, trashed }):
                            volume recipes; generators/<module>_<entity>.ts exports one
                            extendGenerator(...) for a model the module extends, and each file the
                            functions its fn recipes name (decisions 7.26)
  migrations/
    <version>_<what>.ts     defineMigration + its required test
  import-maps/              saved column mappings for data imports (spreadsheet column -> field)
  web/                      custom UI that views cannot express (most modules have none)
    index.ts                registry calls only
    components/<name>.vue                     (large script/style in <name>.ts / <name>.css beside it)
    fields/<name>.vue                         widgets
    views/<name>.vue                          new view types
    services/<name>.ts                        plain TypeScript
    tests/<name>.test.ts
  schema.lock.json          generated + committed: stable ids for models and fields
  NOTICE                    third-party licence notices for shipped data (only when needed)
  dist/                     generated by zn-build: manifest.json, and logic.js (the logic bundle: the
                            SDK libraries it uses, the records runtime, lib/ and the model files as
                            written, then the generated glue, one batch function per section entry
                            named <module>$<entity>$<section>$<name>; the manifest records its
                            SHA-256, exports and source lines); committed for the
                            spec examples and for modules/ (CI rebuilds them `--frozen` and refuses a
                            diff); generators.json when the module has generators/ (one entry per
                            definition, sorted by file), outside the manifest and the logic bundle,
                            and generators.js with the fn functions (DD5, planned) (decisions 7.26);
                            sources.json when a declaration has a source position: each manifest
                            JSON pointer to its module file, line and column (spec/sources.schema.json),
                            outside the manifest, never part of its identity (decisions 4 "Source
                            positions"); NOTICE when logic.js holds SDK code: the SDK's licence
                            notice, for that code only (decisions 9)
```

**Shipped data** (`data/`, and `demo/` in the same format; agreed with the install executor,
decisions 5 "Shipped data"). `data/<entity>.json` holds records of the module's own model
`<module>:<entity>`, one model per file; never records of another module's model:

```
{
  "format": 1,
  "model": "base:country",
  "records": [
    {"key": "be", "values": {"code": "BE", "name": "Belgium", "currency": {"$key": "base.eur"}}}
  ]
}
```

- `key` is `snake_case`, unique per (module, model): (module, model, key) is the record's stable
  external key. Shipped keys are permanent: never re-key a record (a new key is a new record, and
  the old key is retired, its record kept). One record per line, exactly as `renderDataFile` in `packages/sdk/src/data-check.ts` writes
  it, so a change is a one-line diff.
- `values` use the record API's create encoding (decimals as strings, ISO dates, enum keys); unknown,
  system, computed, secret, `file` and `children` fields are refused, and every required field
  without a default is given; a required field is never `null`.
- A `ref` value is `{"$key": "<module>.<key>"}` (the target model is the field's target, the module
  this one or one in `depends`), a `ref_many` value a list of them. Within a file a reference points
  at an earlier record; files load after the files they reference, so a cycle between files is an
  error. `data/` may reference `data/`; `demo/` may reference `data/` and `demo/`. Records of the
  principal model and its role model are refused (users come from tenant bootstrap, role records
  from the install step).
- `zn-build`'s data check (`packages/sdk/src/data-check.ts`, `checkData`) checks all of this after every
  build, over the folders of the run, plus unique constraints (defaults included), the module's logic
  constraints run on the records in the data sandbox (`data-logic.ts`; a constraint whose `depends` it
  cannot build a batch for is a finding, never skipped), and that each `dist/logic.js` matches its
  manifest's `sha256`; any finding fails the build. `packages/sdk/test/data-check.test.ts` runs it over bad
  fixtures.
- Module `base`'s reference data is regenerated with `tools/base_data.py` (sources and licences in
  `DEPENDENCIES.md`, "Data sources").

The smallest valid module is `module.ts` plus one file in `models/`: default list, form and search views,
API, permissions scaffold and MCP tools are derived from it.

## 4. Naming

| Thing | Rule | Example |
|---|---|---|
| Module | `snake_case`, singular domain noun or app name | `crm`, `sales`, `country_be` |
| Model id | `<module>:<entity>`, entity `snake_case` singular | `sales:order`, `sales:order_line` |
| Table | `<module>_<entity>` (generated, never written by hand) | `sales_order_line` |
| Column | the field's name; a `file` field's reference column is `<field>__file` (the `__` keeps it apart from every authored name; recorded by `Catalog::column`, planned with decisions 7.8, build step 2) | `contract`, `scan__file` |
| Field | `snake_case`; references end in the target's name, not `_id` | `customer`, `order_lines` |
| File | the entity or feature it holds, `snake_case` | `models/order_line.ts` |
| Extension file | `<target module>_<target entity>.ts` | `models/contacts_contact.ts` |
| View node | `snake_case`, unique within its view | `customer`, `totals_group` |
| Widget / component folder | `snake_case`, files share the folder name | `fields/money_input/money_input.ts` |
| Error code | `ZN-<area><number>`, never reused | `ZN-M010` |
| Design token | `--z-<group>-<name>` | `--z-color-surface`, `--z-space-3` |

## 5. Module catalogue and dependency layers

A module sits on the lowest layer its dependencies allow. Lower layers never depend on higher ones.

```
L0  base            users, roles, companies, currencies, countries, languages, units of measure,
                    user preferences (dock, widgets, window and pane layouts), the company brand and
                    the public partials base:address and base:signature; built: modules/base.
                    Planned (owner, 2026-12-31): contacts and addresses (#1049), states and country
                    groups (#1050), bank accounts and currency rates (#1051)
L1  master data     product · portal · signup · working_hours
L2  apps            crm · sales · purchase · invoicing · accounting · inventory · project · hr · ...
L3  bridges         sales_inventory · sales_invoicing · purchase_inventory · inventory_accounting · ...
L4  country packs   country_<cc>: charts of accounts, taxes, e-invoice formats, payroll rules
L5  integrations    payment_<provider> · shipping_<carrier> · bank_<feed> · ...
```

**Bridges** keep apps independent. `sales` knows nothing about stock; `sales_inventory` adds deliveries to
orders. A bridge declares `bridge: true` and installs automatically when all of its dependencies are
installed, so users never pick one by hand.

### Build order

After base, the first industry decides the order (owner, 2026-12-31); the table shows what each module proves.

| Phase | Modules | What it proves |
|---|---|---|
| 1 | base (with contacts), product | models, references, default views, security, import |
| 2 | crm | board, activities, timeline, AI search on records |
| 3 | sales, invoicing, sales_invoicing | sequences, money, taxes, PDF reports, mail, bridges |
| 4 | accounting, inventory_accounting | double entry, immutability, period locks, scale of journal lines |
| 5 | inventory, sales_inventory, purchase, purchase_inventory | stock moves, valuation, high write volume |
| 6 | first country pack, first payment provider | country layer, egress, webhooks |

### Later modules (order decided by demand)

project · timesheets · hr · payroll (per country) · point_of_sale · storefront · subscriptions ·
helpdesk · manufacturing · quality · maintenance · fleet · field_service · approvals · documents ·
knowledge · marketing · surveys · events · bi (pivots and dashboards over the analytics projection).

Each one follows section 3 and the rules below; none needs framework changes unless it brings a new
capability, which then lands in the framework first, for every module.

## 6. Rules every module follows

1. One model per file; files split by feature (no fixed line limit).
2. Every field has `help`; every string-like, json, file, date and datetime field declares `pii` (other
   kinds are not personal unless `.pii()` says so); every action declares `ai`. `writes` is optional: an
   action on records without it gets the `zn check` warning `ZN-E235` (its writes are then found only by
   running it); when given it lists at least one field (an empty list is refused, `ZN-M047`).
3. No SQL, no network, no filesystem in module code: data goes through the reader the engine passes in;
   outbound calls through declared capabilities.
4. Logic reads only its declared `uses` (in the manifest `depends` / `reads`), prefetched per batch; a
   read of another field of the model fails (ZN-M052), in tests and at run time; a query inside a compute is a check error, and so is a
   compute reaching `lib/*.server.ts` (ZN-M051).
5. Extend other modules only through `extend()`, `<patch>` on element ids, registries and declared
   hooks. Never by copying or patching their files.
6. Every migration has a test; every model file with behaviour and every lib and logic file has a test file beside
   it. `check_repo.py` gates them (and that every test file runs).
7. Translations: user-facing text only through message keys; `en.json` is generated.
8. Custom UI as `.vue` components in `web/`, styled with tokens only.
9. `version` is semver; `framework` is a compatible range; a breaking change bumps major and ships a
   migration.
10. `zn check` is clean before a commit, and CI runs it on every module: the TypeScript job rebuilds
    every module with `pnpm build:modules --frozen` and refuses a diff, and the Rust job's
    `crates/zn-engine/tests/modules.rs` runs `zn check` over all of them in dependency order
    and `crates/zn-cli/tests/modules.rs` runs `zn check` and `zn test` (the tests of `models/`, `lib/`
    and `logic/` inside the engine) on every module; `pnpm test` runs the same tests under `node:test`.

## 7. Adding a module

```
zn new module <name> [--depends a,b] [--dir P]  scaffold module.ts and models/
zn new model <module>:<entity> [--dir M]        models/<entity>.ts (model()) and models/<entity>.test.ts
zn build [dir...] [zn-build options]            the SDK's zn-build: manifest, logic bundle, lockfile;
                                                many folders build in dependency order; then the
                                                shipped data of each is checked (fails on a finding)
zn check [dir...] [--json]                      engine checks plus the bundle loaded in QuickJS:
                                                every finding with code, file, line, fix
zn test [dir] [--json]                          model, lib and logic tests in QuickJS against the
                                                built bundle
zn plan [--json]                                schema plan of ZN_MODULE_PATH, risk levels, SHA-256,
                                                and the contract a release still waits for
                                                (pending_contract in --json); no plan while an
                                                install migration is pending (unknown in --json);
                                                the framework migrations a newer zn applied
                                                (framework_unknown), and whether zn migrate would
                                                serve as it is or refuse (serves, refused;
                                                downgrade_refused: --downgrade too, no plan)
zn migrate [--confirm-risk SHA] [--contract] [--downgrade] [--mark-dev] [--page-rows N]
           [--all-tenants] [--compute-ms N]     the production runner (a Job before the
           [--page-budget-ms N] [--lock-wait-ms N]
           [--cascade-wait-ms N]
           [--json]                             rollout): framework migrations, then install
                                                or upgrade; needs ZN_ADMIN_DATABASE_URL
                                                (ZN-C720, as plan and tenant create|release);
                                                --contract: the release before cannot start any
                                                more after it, said before it runs; --downgrade:
                                                the release before only serves until then; on a
                                                newer zn's database only what serves as it is or
                                                a contracted downgrade, else ZN-M114 (one_behind,
                                                framework_unknown in --json);
                                                --page-rows: rows per recompute page, 1 to
                                                10000 (ZN_INSTALL_PAGE_ROWS, 2000; ZN-M110);
                                                --compute-ms: a page's compute deadline, 1 to
                                                30000 (ZN_INSTALL_COMPUTE_MS, 1000; ZN-M131);
                                                --page-budget-ms: how long a page may hold
                                                its rows before the next pages are halved, 1
                                                to 60000 (ZN_INSTALL_PAGE_BUDGET_MS, 500 or
                                                a quarter of ZN_DB_LOCK_TIMEOUT_MS; ZN-M145);
                                                --lock-wait-ms: how long to wait for the
                                                migration lock another process holds, 1000
                                                to 86400000 (ZN_MIGRATION_LOCK_WAIT_MS,
                                                600000; ZN-S396; past it ZN-S395);
                                                --cascade-wait-ms: how long to wait for
                                                delete jobs too big for one request, per
                                                wait point, 0 to 86400000
                                                (ZN_INSTALL_CASCADE_WAIT_MS, 900000;
                                                ZN-M102; past it ZN-M096);
                                                concurrent index builds and drops wait for
                                                their locks up to
                                                ZN_INSTALL_CONCURRENT_LOCK_MS (600000;
                                                ZN-S397; tried twice at most, so at worst
                                                twice that), the other DDL steps 3000 ms;
                                                --all-tenants: move the tenants already up to
                                                date too (after an older binary or a restore);
                                                prints each tenant's recompute pages, longest
                                                page and compute call, lock retries,
                                                halvings (a page past the logic deadline or
                                                memory limit) and
                                                second tries (a page of one row), pages
                                                over the page budget, its shipped data's
                                                settle halvings (decisions 2.2 "Settle
                                                pages"),
                                                the totals kept as stored because their rows
                                                are in two currencies, with their first records
                                                (ZN-H871; --json: mixed_totals per tenant;
                                                after a stopped run only the records of the
                                                pages this run read, the rest in the log of
                                                the run before),
                                                each tenant held with its install error, and
                                                how many tenants were already up to date,
                                                and the time waited for delete jobs and the
                                                held tenants' jobs refused (--json:
                                                cascade_waited_ms, cascade_refused);
                                                a release making columns nullable records
                                                them, then waits the larger of ZN_RELAX_WAIT_MS
                                                and the stored G on the database's clock (not
                                                with --contract; ZN-M163) before dropping NOT
                                                NULL, and is refused (ZN-M162) after a run of a
                                                framework without the relaxed-column view or
                                                while one of its servers is connected
zn tenant create <name> --host H --admin LOGIN [--admin-name N] [--company N]
         [--company-values JSON] [--role R]     tenant, host, modules, company, first administrator
                                                and a sign-in token (installed release only;
                                                applies no framework migration: ZN-C708 while
                                                one is pending, ZN-M114 on a newer database)
zn tenant token <host> --admin LOGIN --reset-password [--role R]
                                                a new sign-in token; replaces the password;
                                                both take LOGIN trimmed and lower-cased as
                                                sign-in does (ZN-A510 when it refuses it)
zn tenant release <host> --reason TEXT          release the tenant's install hold (audited:
                                                zn_tenant_hold_release and the audit log
                                                record tenant.hold_release in the same
                                                transaction); the tenant stays
                                                refused until the next install run moves it,
                                                which may then pass ZN-M091; ZN-M132 not held
                                                or already released, ZN-M133 reason empty or
                                                reason or operator over 500 characters (an
                                                unset $USER is unknown), ZN-M134 a run
                                                is under way (never waits) or zn migrate has
                                                not applied install-0006-hold-release
zn secret keygen <path>                         a new master key file (32 random bytes,
                                                mode 0600, never over a file; ZN-G857)
zn secret set <host> <name> --origins O,.. --uses U,..
                                                store a tenant secret, the value on stdin
                                                (one trailing newline dropped; ZN-G850 to
                                                ZN-G855), set_by $USER on this machine,
                                                with its secret.set audit record
zn secret list <host> [--after N] [--limit N] [--json]
                                                a keyset page by name (100, 1 to 10000):
                                                origins, uses, when, by whom, never a value
zn secret delete <host> <name>                  delete one with its secret.delete audit
                                                record (ZN-G859 when absent); set, list
                                                and delete need ZN_KEY_FILE (ZN-G840,
                                                ZN-G846 a wrong key; checked against the
                                                check the server's start stored, never
                                                storing one, ZN-G864 until a start did)
                                                and an active tenant not held (ZN-C707,
                                                ZN-H426)
zn serve                                        the HTTP server (zn-server); by default no
                                                owner and no migrating: not ready, 503
                                                ZN-H495, until zn migrate ran and while a
                                                run holds the migration lock; an owner URL
                                                refuses the start (ZN-H503);
                                                ZN_MIGRATE_ON_START=on migrates first
                                                (development; ZN-H496 beside another
                                                instance, ZN-H500 without the owner URL);
                                                held tenants read again every
                                                ZN_HOLDS_REFRESH_MS (5000; ZN-H504); the
                                                partition headroom every
                                                ZN_PARTITION_CHECK_MS (60000; ZN-M159):
                                                readiness 200 "degraded" while a table lacks
                                                this or next month's partition; logs like
                                                the zn-server binary (ZN_LOG_FORMAT, the
                                                log queue, flushed at exit)
zn maintain                                     time partitions (decisions 7.7): the current
                                                month and ZN_PARTITIONS_AHEAD (3, 1..24;
                                                ZN-M150) months made, then per table a
                                                pending detach finished, indexes made and
                                                partitions past its retention detached and
                                                dropped, oldest first (an audit month first
                                                recorded in each chain it holds records of:
                                                a drop record, 2 round trips per 500
                                                tenants, 3 when any tenant of the page has
                                                records in that month); owner connection,
                                                waits ZN_MIGRATION_LOCK_WAIT_MS, statements
                                                bounded by ZN_PARTITION_STATEMENT_MS (60000;
                                                ZN-M156), the index build's lock wait by
                                                ZN_INSTALL_CONCURRENT_LOCK_MS (600000;
                                                ZN-S397), a detach's, its finish's and an
                                                invalid index drop's by the lesser of the
                                                two (60 s at the defaults, then 57014);
                                                report on stderr (failed: and
                                                short: lines too, then anchors: N written);
                                                then every tenant's audit anchor on stdout,
                                                one JSON line each (500 tenants a round
                                                trip, each head under its tenant's RLS):
                                                ship them off the host; exit 1 after any
                                                failed step (ZN-C721) or anchor read
                                                (ZN-C723); schedule it
zn audit verify [--tenant H] [--anchor LINE | --anchors FILE]
                                                the hash-chained audit log (decisions 7.7):
                                                every tenant's (by id, 500 a control read,
                                                held and suspended ones too), or one (a
                                                host of any status, ZN-C707), or each line
                                                of an anchors file (a line at a time); as
                                                the application role in one snapshot,
                                                ZN_AUDIT_VERIFY_PAGE records a statement,
                                                each bounded by
                                                ZN_AUDIT_VERIFY_STATEMENT_MS; one stdout
                                                line per tenant (holds, or the first break
                                                ZN-A568..ZN-A574 or ZN-A578 with seq and
                                                time, never a body); --anchor(s): the chain
                                                must pass through a line zn maintain wrote
                                                (ZN-A574, ZN-A575; retired only when its
                                                time is past ZN_AUDIT_KEEP_MONTHS); exit 1
                                                when any tenant fails (ZN-C722)
zn passwords build --from <dir|file> --out <file> [--min-count N] [--shard-entries N] [--source T]
                                                the breached password list (decisions 7.9)
                                                from SHA1HEX:COUNT lines (a file, or a
                                                folder's files in name order; hashes rising;
                                                a bad line ZN-A624 with its file and line):
                                                a sharded binary fuse filter, written to
                                                a new <file>.tmp then renamed (an existing
                                                one refused), at most 1,048,576 shards,
                                                links in <dir> followed; --min-count (1)
                                                keeps hashes seen at least N times,
                                                --shard-entries (4194304, 1..67108864) the
                                                most keys of one shard held in memory,
                                                --source a header note (1,024 bytes; the
                                                --from path by default);
                                                prints the lines, hashes kept, entries,
                                                shards and bytes; ZN-A627 on I/O
zn passwords check <file>                       verifies a list as the server does (header,
                                                length, body SHA-256; ZN_BREACHED_MAX_BYTES
                                                and ZN_BREACHED_MAX_SHARDS apply; ZN-A622)
                                                and prints its entries, shards, bytes, build
                                                time, age and source
zn jobs requeue <host> (--id N | --kind K [--after N]) [--dry-run] [--json]
                                                dead jobs made ready again in place
                                                (decisions 2.3 "Requeue of a dead job"):
                                                attempts 0, run_at now, id, payload,
                                                principal and key kept; only rows buried
                                                inside ZN_JOBS_KEEP_DEAD_H; by kind in
                                                keyset pages of ZN_JOBS_REQUEUE_PAGE (500,
                                                1..1000) until a short page, each its own
                                                transaction as the application role with a
                                                job.requeue record (the release read on the
                                                control role, never the owner), 6 statements in 2 round
                                                trips (4 in 2 when nothing is taken), on
                                                ZN_DB_STATEMENT_TIMEOUT_MS and
                                                ZN_DB_LOCK_TIMEOUT_MS; one stdout line per
                                                page with its --after cursor (--json: the
                                                route's answer), never a payload; refused
                                                before any page: ZN-J841 unknown kind,
                                                ZN-J844 page setting or record size,
                                                ZN-C708 not the installed release, ZN-C707
                                                and ZN-H426 for a host not active or held;
                                                ZN-J840 no such dead job, ZN-J842 wrong
                                                principal shape (left, or by --id refused),
                                                ZN-J843 a lock or deadlock after 3 retries
                                                (the cursor named), ZN-J845 a broken count
zn openapi [--roles R,R] [--module M]           planned: the OpenAPI document for a role set from
                                                ZN_MODULE_PATH, as the route serves it (decisions
                                                7.1 "The OpenAPI document")
zn-build <dir>... [--rename A=B] [--retire K] [--frozen] [--rebuild] [--module-path D]
                                                @znova/sdk: manifest, logic bundle, lockfile,
                                                dist/generators.json when generators/ holds
                                                recipes, dist/sources.json (where each declaration
                                                was written; ZN-M205 a table it cannot trust); an
                                                unchanged module is reused ("unchanged")
```

`zn` is `crates/zn-cli` (help text in `src/help.rs`, `zn help` and `zn <command> --help`; errors
`ZN-C701`-`ZN-C711`, `ZN-C720`-`ZN-C723`, and the library codes it passes through, such as `ZN-J840`-`ZN-J845`
of `zn jobs requeue`). Database commands read `ZN_DATABASE_URL`,
`ZN_CONTROL_DATABASE_URL` and `ZN_MODULE_PATH` like zn-server (`zn serve` also needs `ZN_BREACHED_FILE`, a
list or `off`: unset refuses the start with `ZN-A623`); `zn migrate`, `zn plan`, `zn tenant
create`, `zn tenant release` and `zn maintain` also `ZN_ADMIN_DATABASE_URL` (`ZN-C720` without it), which `zn
serve` takes only with `ZN_MIGRATE_ON_START=on` and refuses otherwise (`ZN-H503`). The framework migration lists are built once, in
`zn_server::migrate::lists`. `zn build` and `zn test` run the SDK
next to `zn` (above its binary, or in the repository it was built in; never one in the module folder)
on the Node.js pinned in the `.nvmrc` above it (`ZN_NODE`, else `node` on PATH at that version, else
`$NVM_DIR`'s, `~/.nvm` by default), passing it only `PATH`, `HOME`, `NVM_DIR`, `ZN_NODE`, `ZN_LOG`,
`ZN_MODULE_PATH`, `TMPDIR`, `XDG_CACHE_HOME`, `ZN_BUILD_DEFINITION_DEPTH`, `ZN_BUILD_DEFINITION_NODES`,
`ZN_BUILD_SANDBOXES`, `ZN_BUILD_CHECK_BATCH_FOLDERS`, `ZN_BUILD_CHECK_BATCH_BYTES`, `ZN_BUILD_COPY_BYTES`, `ZN_BUILD_SANDBOX_MS`, `ZN_BUILD_SANDBOX_HEAP_MB`, `ZN_BUILD_RESULT_BYTES`, `ZN_BUILD_CACHE`, `ZN_BUILD_CHECK_MS`, `ZN_BUILD_CHECK_REQUEST_MS`, `ZN_BUILD_VIEW_MS`, `ZN_BUILD_VIEW_HEAP_MB`, `ZN_BUILD_DATA_ROWS`, `ZN_BUILD_DATA_BYTES`, `ZN_BUILD_CHECK_MEMORY_MB`, `ZN_BUILD_CHECK_FILE_MS`, `ZN_BUILD_CHECK_MB_MS` and `ZN_BUILD_CHECK_ANSWER_BYTES` (as
`zn help build` lists them); `zn check` runs no Node.js. `zn check` points each finding at the source file and line
(`check/locate.rs`: the model, security or principal file, a view's `views/<name>.vue` at its root attribute, a
template or patch pointer's `views/<name>.vue` at the deepest line the manifest records, else the line in
`dist/manifest.json`).
`zn test` checks the bundle as an install does, has the SDK build a test module (`tests.ts`: the bundle,
a `node:test`/`node:assert/strict` stand-in from `test-engine.ts`, each test file), and runs each case
in QuickJS under the engine's limits, a fresh runtime after a case that hit one; frames map back to the
test, model, lib or logic file. `zn check` points a finding at its source: roles at `roles.ts`, access
and rules at the `access` section of the model's file, a generated function name at its section entry. `zn tenant create` (decisions 7.1 "First user of a tenant") checks the principal
declaration, that every framework migration is applied and none is a newer `zn`'s, and that the installed release is
the one on `ZN_MODULE_PATH` (`zn migrate` first),
creates the tenant and host in one statement, syncs the modules for that tenant, and creates the
company (`{"$key": "<module>.<key>"}` values resolved to shipped records) and the administrator
through the record API as user 0 with the administrator role (`tenant/bootstrap.rs`); a rerun resumes
a tenant without users. The printed token is a full administrator session from a random password
nobody sees: it ends when the password is set; 60 minutes if unused, but once used it lasts like any
session (8 h idle, 7 days at most), so the output says to set the password first. `zn tenant token`
replaces a lost token the same way: it replaces the user's password and ends every session of
theirs, so it needs `--reset-password` and logs a warning (user, tenant, `$USER`, machine; never the
token); it checks only that the installed users are the ones on `ZN_MODULE_PATH`. Both refuse a
held tenant (`ZN-H426`, its hold read from the database) through `zn_server::admission`. `zn
tenant release` (`tenant/release.rs`, decisions 5 "Releasing a hold") is the operator's way out of
`ZN-M091` when only a new release fixes a held tenant: through the install executor it tries the
migration lock once on `ZN_ADMIN_DATABASE_URL` and reads the ledger there (`ZN-M134` before `zn
migrate` applied `install-0006-hold-release`), then, as the application role in one transaction of
the tenant, writes the audit record (the hold's code, text and time, `--reason`, `$USER` on the
machine, the database role, when; append-only for the application role) and marks its hold
released; it needs no `ZN_MODULE_PATH` modules.

`zn-build` is the SDK's compiler (`packages/sdk/src/cli/build.ts`, help text there); `zn build` calls
it. Given several module folders (`pnpm build:modules` and `pnpm build:examples` pass them all), it
evaluates every one first, then writes them in dependency order, each after the folders of the modules
it depends on, so no module reads a stale `dist/manifest.json` or `schema.lock.json` of a dependency
built in the same run; a folder given twice, one module twice or a cycle is `ZN-M120`, a dependency
neither among the folders nor built on the module path `ZN-M121`, both before anything is written, and
`--rename` / `--retire` take one folder. Up to `ZN_BUILD_SANDBOXES` folders are evaluated at once
(default: the processors Node may use, at most 4). A module whose inputs are all as at its last build
(its folder but `dist/`, the SDK, the SDK's `schema/` copies, Node, TypeScript, the view parser's packages (every
package of `@vue/compiler-dom`'s resolved closure, by manifest hash and real path), the definition limits, and the
manifests and lockfiles of the modules it reads) and whose files are what that build wrote is reused and printed as `unchanged`
(`packages/sdk/src/stamp.ts`, decisions 4 "Build cache and parallel sandboxes"); the record of the last
build lives in `ZN_BUILD_CACHE` (default `$XDG_CACHE_HOME/znova/zn-build`, else
`~/.cache/znova/zn-build`; `off` for none; a stamp folder per format, `v4/` since the stamp covers
`dist/NOTICE` (`v3/` covered `dist/sources.json`, `v2/` `dist/generators.json`), which also holds the data check's last clean check per set of folders
(`data-<hash>.json`, #779), and `compile/`, Node's compile cache of the SDK sources, a folder per checkout that
the sandbox only reads, pruned after 30 idle days: decisions 4
"The compile cache"), never in the
repository, and CI sets it `off`, so CI always builds; a cache folder another user could write to is not
used; `zn build` passes `ZN_BUILD_CACHE`, `ZN_BUILD_SANDBOXES`, `ZN_BUILD_CHECK_BATCH_FOLDERS`,
`ZN_BUILD_CHECK_BATCH_BYTES`, `ZN_BUILD_COPY_BYTES`, `ZN_BUILD_SANDBOX_MS`, `ZN_BUILD_SANDBOX_HEAP_MB`, `ZN_BUILD_RESULT_BYTES`, `ZN_BUILD_CHECK_MS`, `ZN_BUILD_CHECK_REQUEST_MS`, `ZN_BUILD_VIEW_MS`, `ZN_BUILD_VIEW_HEAP_MB`, `ZN_BUILD_DATA_ROWS`, `ZN_BUILD_DATA_BYTES`, `ZN_BUILD_CHECK_MEMORY_MB`, `ZN_BUILD_CHECK_FILE_MS`, `ZN_BUILD_CHECK_MB_MS`, `ZN_BUILD_CHECK_ANSWER_BYTES` and `XDG_CACHE_HOME` through to it; the private copy leaves out `node_modules`, `dist`, `.git` and the top-level `data/` and `demo/` (shipped records, read by install from the folder, never copied, hashed or capped); `--rebuild` builds everything; a cache problem is the warning
`ZN-M123`, a setting out of range `ZN-M122`. `--rename crm:lead.fee=amount` keeps a field's id and data, `--rename crm:lead=crm:deal` a model's,
`--retire` drops softly, `--frozen` fails instead of changing the lockfile (CI). Definitions run from a
private copy of the folder in a sandboxed Node process (needs `prlimit`, util-linux): before it starts,
every `.ts` file of the copy but tests is stripped by Node and read with TypeScript's own parser, in a
bounded child process (`shadow-parse.ts`, which takes its request as one line and ends itself and its compiler when the
build is gone, `shadow-request.ts`, under `prlimit` with a core limit of 0 and a memory limit (the kernel's data limit) of `ZN_BUILD_CHECK_MEMORY_MB` for it and its compiler each, with an address space 16 GiB above it, V8's heap at half of it and the compiler's `GOMEMLIMIT` at 85 % of it (batches are cut to fit under it at 1 GiB plus 128 bytes per byte of their source; a folder that needs more on its own, or a parser that runs out of it, is `ZN-M036`), `prlimit.ts`, one per batch of at most 16 folders and 32 MB of source, `ZN_BUILD_CHECK_BATCH_FOLDERS` and `ZN_BUILD_CHECK_BATCH_BYTES`, so the compiler starts once per batch; `ZN_BUILD_CHECK_MS` (30 s) and an answer bound per folder in the batch (`ZN_BUILD_CHECK_ANSWER_BYTES`, 4 MiB, 0 for the folder's share alone, plus 1 KB per file and 32 bytes per byte of its file names and source; batches cut to 256 MiB of bounds, one answer at most V8's longest string; the source positions travel as a compact table of paths, each path built once and only when used, within a third of the bound in segments), `ZN_BUILD_CHECK_REQUEST_MS` (10 s) per compiler request (the batch's syntax trees, asked as one program of its sources: per folder), both with the batch's size allowance on top (`ZN_BUILD_CHECK_FILE_MS`, 20 ms per file, and `ZN_BUILD_CHECK_MB_MS`, 15 s per MB of source), and each request about one file (its syntax tree, its syntax errors) with `ZN_BUILD_CHECK_MB_MS` per MB of that file on top, every deadline cut to Node's longest timer (2^31 - 1 ms), one more try with a new compiler when it stops or stalls, its last stage mark named in every error: decisions 4 "The check's own bounds"; a batch's files are read only when it is sent; its compiler reads the sources and nothing else, from a full request file system and a host file system serving only them, `shadow-host.ts`), for a `today`, `always` or `never` that is not the SDK's
(`packages/sdk/src/shadow.ts`, ZN-M092), for a name starting with `__zn` (ZN-M135) and for a binding of a
global of the logic runtime, or an assignment of one by name (ZN-M136, the list `packages/sdk/src/runtime-globals.json`, held
equal to `zn_runtime::GLOBALS` by `crates/zn-runtime/tests/conformance`; the same parse reads every compute
with an allowlist, `purity.ts`, following each name it reaches through the file's helpers and the lib files
it imports, and refuses one that reaches `lib/*.server.ts` (ZN-M051) or anything it cannot prove (ZN-M170 to
ZN-M173), before any module code runs; it also finds a `get` compute that is only decimal
helpers on its `uses`, `arithmetic.ts`, at most 50 per folder; once the manifest is built, the build keeps
those whose fields are `decimal` or `money` and whose printed formula records and fits the field's scale,
and `zn-build` prints them as the warning ZN-M111 on stderr, `zn build` passing them through; they change
neither the manifest nor the exit status, as the warning ZN-M227 of a view that sets a retired option), the Node pin is enforced (version at least `.nvmrc`'s, and a startup probe,
`probe.ts`, under the sandbox's flags must see every route to the result channel refused), and the sandbox's result is
authenticated with an HMAC, every definition is fixed when it is made (`snapshot.ts`: the build reads a JSON
snapshot taken then), and inside it the loader's hooks
(`hooks.ts`) refuse every import but the module's own `.ts` files, the SDK and `typescript`; an extension reads
its owner's `schema.lock.json` from the module's parent folder, `--module-path` (relative to the module
folder) or `ZN_MODULE_PATH`, and every copy found must agree. Inside the same sandbox, before any
definition loads, `lib/*.ts`, the `model()`/`extend()` files of `models/` and `logic/*.ts` are bundled
into `dist/logic.js` (`packages/sdk/src/bundle.ts`): types stripped in place, the imports at the top
blanked (`import()` and `import.meta` refused, found with the TypeScript scanner, `scan.ts`), the hardener first
(`harden.ts`, bound once as `__znHardener`: every library hardens the exports it returns, and the runtime and the
records harden every definition, class and value they hand to module code), the SDK libraries the files import inlined at the top
(`libraries.ts`), then the records runtime, files joined in import order, then the glue the parent
generates from what the definitions declared (`glue.ts`, typed by the dependencies' built manifests;
the sandbox evaluates a stand-in with the same names), the bundle evaluated once to read its exports.
The build prints every file it wrote (`wrote dist/manifest.json,
dist/logic.js, dist/sources.json, dist/NOTICE, schema.lock.json`) and fails when a named logic function is not exported (`ZN-M039`).
Then it checks the shipped records of every folder of the run (`data/`, `demo/`; section 3 "Shipped data")
against the manifests without a database (`packages/sdk/src/data-check.ts`, decisions 5 "Shipped data"), and
any finding fails it with one `zn-build: <file>: <problem>` line each: every file read without following a
link (ZN-M076) and at most 32 MiB (ZN-M095), references into a module outside the run left to install. The
logic constraints run in data sandboxes (`data-logic.ts` through `sandbox-main.ts`, started by `sandbox.ts`
`logicInSandbox`: the evaluation sandbox's flags, `ZN_BUILD_SANDBOX_MS`, `ZN_BUILD_SANDBOX_HEAP_MB` and
`ZN_BUILD_RESULT_BYTES`, an HMAC on the result, `seal.ts`'s seals before the bundle loads, the compile cache read
only), on the bundle text the check read and hashed; module code never runs in the build's own process. Shipped
data is never capped: a module's rows go over as many requests as they take (`data-check.ts` `requestsOf`), each
of at most `ZN_BUILD_DATA_ROWS` rows and `ZN_BUILD_DATA_BYTES` bytes of values (one row at least), a call cut
between rows where a limit falls, and up to `ZN_BUILD_SANDBOXES` requests run at once. Results are not cached:
the constraints read `now` and `today`, which no build cache can prove unchanged.

External modules use the same commands from their own folder and are found through `ZN_MODULE_PATH`.
They run in sandboxed runner processes, and installing or upgrading one shows the tenant admin the
capabilities it requests.

### Server and build settings

The environment settings of `cargo run -p zn-server` and of `zn-build` (and `zn build`), moved here from
CLAUDE.md's Commands block. `tools/check_repo.py` (`check_guide_settings`, `check_code_settings`) reads the
`ZN_*` names here: the operator guides under `docs/guide/` may name only these, and every name the code reads is
here.

`pnpm build:modules` and `zn build`, env:

```
ZN_BUILD_DEFINITION_DEPTH 64 (max 1000),
ZN_BUILD_DEFINITION_NODES 100000 (limits on each
definition, ZN-M036), ZN_BUILD_SANDBOXES
(processors, at most 4; 1..64),
ZN_BUILD_CHECK_BATCH_FOLDERS 16 (1..64),
ZN_BUILD_CHECK_BATCH_BYTES 33554432
(1..268435456), ZN_BUILD_CHECK_MS 30000
(per folder of a parser batch, 1000..3600000),
ZN_BUILD_CHECK_REQUEST_MS 10000 (per compiler
request, 100..3600000),
ZN_BUILD_CHECK_FILE_MS 20 (what each source
file of a parser batch adds to its time and to
its wait for the syntax trees, 0..60000),
ZN_BUILD_CHECK_MB_MS 15000 (what each MB of
source adds to the batch's time, to its wait
for the syntax trees and, per MB of that
file, to each file's request, 0..3600000),
ZN_BUILD_CHECK_ANSWER_BYTES 4194304 (the base
of the parser's answer per folder, which adds
1024 per file and 32 per byte of its file
names and source, 0..1073741824; 0 leaves the
folder's share alone; one answer at most V8's
longest string, about 512 MiB, and a batch's
bounds at most 256 MiB),
ZN_BUILD_CHECK_MEMORY_MB 5120 (the memory the
parser and its compiler may use, each, the
kernel's data limit, 1024..132096; a batch
needs 1 GiB plus 128 bytes per byte of its
source; batches are cut to fit; a folder that
needs more on its own, or a parser out of it,
is ZN-M036; V8's heap gets half of it; the
host needs about twice it free),
ZN_BUILD_COPY_BYTES 33554432
(definitions per module folder, 1..1073741824;
data/ and demo/ are not copied or counted),
ZN_BUILD_SANDBOX_MS 60000 (1000..3600000),
ZN_BUILD_SANDBOX_HEAP_MB 256 (64..4096),
ZN_BUILD_RESULT_BYTES 16777216
(1048576..268435456), ZN_BUILD_VIEW_MS 10000
(Vue's parse of one view file, in a worker
thread; past it the file is ZN-E519;
100..3600000), ZN_BUILD_VIEW_HEAP_MB 256 (that
worker's heap, 64..4096; both read by zn-build,
the pnpm builds and `zn build`),
ZN_BUILD_DATA_ROWS 10000 (rows per request of
the data check's logic constraints,
1..10000000), ZN_BUILD_DATA_BYTES 8388608
(bytes of values per such request, one row at
least, 1..268435456), ZN_BUILD_CACHE
($XDG_CACHE_HOME/znova/zn-build, else
~/.cache/znova/zn-build; off, or an
absolute path; ZN-M122; CI: off; its
compile/ holds Node's compile cache, a
folder per checkout);
--rebuild ignores the cache; ZN_NODE: the Node
binary (else `node` on PATH when it is the
.nvmrc version)
```

`cargo run -p zn-server`, env (development runs it as `ZN_BREACHED_FILE=off cargo run -p zn-server`:
there is no default breached list, decisions 7.9):

```
ZN_DATABASE_URL,
ZN_CONTROL_DATABASE_URL, ZN_MODULE_PATH,
ZN_MIGRATE_ON_START off (decisions 5
"Migrations run outside server startup": off
needs no owner, never migrates, waits not
ready, 503 ZN-H495, until zn migrate ran and
while a run holds the migration lock,
checking again up to ZN_SCHEMA_CHECK_MAX_MS
30000 (1000..600000); on (dev): migrates at
start with ZN_ADMIN_DATABASE_URL, required,
ZN-H500, refused beside another instance,
ZN-H496; with off a set
ZN_ADMIN_DATABASE_URL refuses the start,
ZN-H503; zn migrate needs it, ZN-C720),
ZN_KEY_FILE (unset: secrets refused, ZN-G840,
the server still starts; a bad file refuses
the start, ZN-G841 to ZN-G845, through the
one checked open zn_secret::checked; a wrong key
refuses every secret use, ZN-G846),
ZN_KEY_VERSION 1, ZN_SECRET_MAX_BYTES 8192
(1..65536), ZN_SECRET_ORIGINS 16 (1..256),
ZN_SECRET_USES 64 (1..1024),
ZN_SECRET_NAME_BYTES 128 (1..255; ZN-G856;
decisions 7.6),
ZN_FILES_STORE (unset: uploads answer 503
ZN-F230; local; s3 refused until its driver
lands), ZN_FILES_DIR and ZN_FILES_SPOOL_DIR
(absolute, required with a store, on one
filesystem; made 0700, an existing store
directory open to others too, or refused),
ZN_FILES_MAX_BYTES
268435456 (1024..5497558138880),
ZN_FILES_UPLOAD_TIMEOUT_MS 5400000
(10000..86400000), ZN_FILES_UPLOAD_MIN_RATE
65536 (bytes per 30 s window per second,
1024..1073741824; the largest upload must
arrive in the timeout at it),
ZN_FILES_UPLOADS 32 (1..4096),
ZN_FILES_UPLOADS_PER_TENANT 8 (1..uploads),
ZN_FILES_UPLOADS_PER_USER (1..per tenant; unset:
half of it, at least 1, so 4),
ZN_FILES_SPOOL_BYTES 4294967296 (67108864..
17592186044416), ZN_FILES_SPOOL_TENANT_BYTES
1073741824 (67108864..spool bytes, at least
the largest upload in whole MiB),
ZN_FILES_TENANT_UPLOADS_PER_MINUTE 600
(1..1000000),
ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE
4294967296 (1048576..1099511627776; at least
the minimum rate times 60),
ZN_FILES_STORE_TIMEOUT_MS 60000 (1000..3600000),
ZN_FILES_STORE_STEPS 64 (1..4096),
ZN_FILES_STORE_STEPS_PER_TENANT 16 (1..steps;
blocking file steps at once, each holding its
permit until its thread is done, ZN-F250 when
none comes free in half the store timeout),
ZN_FILES_SNIFF_BYTES 1048576 (4096..67108864),
ZN_FILES_NAME_BYTES 255 (1..1024),
ZN_FILES_IMAGE_PIXELS 64000000 (1..1000000000),
ZN_FILES_IMAGE_SIDE 32768 (1..1000000),
ZN_FILES_UNUSED_GRACE_S 86400 (3600..2592000;
how long an upload may be attached to a
record, also without a store) (all
ZN-F245 out of range, decisions 7.8),
the one outbound HTTP client, decisions 7.2
"Shared bounds" (all ZN-H430 naming the
variable with ZN-G819 out of range; an unset
share takes its default capped by the setting
it sits under, and the resolve hold is raised
to the resolve timeout): ZN_EGRESS_RESOLVER_SLOTS 32
(1..1024), ZN_EGRESS_RESOLVER_PER_TENANT 8
(1..resolver slots), ZN_EGRESS_RESOLVER_WAIT_MS
100 (1..10000), ZN_EGRESS_RESOLVE_TIMEOUT_MS
5000 (1..60000), ZN_EGRESS_RESOLVE_HOLD_MS
30000 (resolve timeout..600000),
ZN_EGRESS_NEGATIVE_TTL_MS 60000 (1..3600000),
ZN_EGRESS_NEGATIVE_ENTRIES 4096 (1..1000000),
ZN_EGRESS_REQUESTS 256 (1..65536),
ZN_EGRESS_REQUESTS_PER_TENANT 32 (1..requests),
ZN_EGRESS_REQUESTS_PER_ORIGIN 64 (1..requests),
ZN_EGRESS_REQUESTS_PER_TENANT_ORIGIN 16
(1..requests per origin),
ZN_EGRESS_ORIGIN_OPERATOR_RESERVE 8
(0..requests per origin minus 1),
ZN_EGRESS_REQUEST_WAIT_MS 1000 (1..60000),
ZN_EGRESS_BODY_BYTES 536870912
(1048576..68719476736),
ZN_EGRESS_BODY_BYTES_PER_TENANT 268435456
(1048576..body bytes), ZN_EGRESS_BODY_WAIT_MS
2000 (1..60000), ZN_EGRESS_BREAKER_FAILURES 5
(1..1000), ZN_EGRESS_BREAKER_CONNECT_FLOOR_MS
1000 (1..60000), ZN_EGRESS_BREAKER_COOLDOWN_MS
30000 (1..3600000), ZN_EGRESS_BREAKER_ENTRIES
4096 (1..1000000), ZN_EGRESS_STREAM_WINDOW_BYTES
262144 (65536..16777216, at most half of
body bytes per tenant); the root certificates
not loading refuses the start, ZN-G820,
ZN_ACROSS_ROLE zn_across (the NOLOGIN owner of
the cross-tenant functions; start refused,
ZN-H497, unless it is fit),
ZN_AUDIT_ROLE zn_audit (the NOLOGIN owner of the
writer definers, differing from the app, control
and across roles; start refused, ZN-H665 or
ZN-H666, unless it is fit and its writers are in
place; decisions 7.7),
the audit log, decisions 7.7: ZN_AUDIT_BODY_BYTES
131072 (1024..1048576, ZN-A560; the next power
of two above the largest user.roles record;
a larger record
refuses its action, ZN-A563, never cut),
ZN_AUDIT_VERIFY_PAGE 10000 (100..100000,
ZN-A566; records a statement of zn audit
verify), ZN_AUDIT_VERIFY_STATEMENT_MS 60000
(1000..3600000, ZN-A567; each page's statement
timeout), ZN_AUDIT_KEEP_MONTHS 84 (1..1200,
ZN-M152; zn maintain drops the log's months
wholly older, each recorded first in every chain
it holds records of; zn audit verify retires an
anchor only when its time is older)
(+ optional, zn_server::config::Config; the
process: ZN_LISTEN 127.0.0.1:8080, ZN_APP_ROLE
zn_app, ZN_CONTROL_ROLE zn_control (three roles
that must differ; the control URL runs as it
alone, else ZN-H520), ZN_LOG info (error, warn, info,
debug, trace), ZN_REQUEST_TIMEOUT_MS 10000
(100..600000; then ZN-H419), ZN_BODY_LIMIT_BYTES
1048576 (1024..67108864; then ZN-H413),
ZN_TENANT_CACHE_SECONDS 30 (0..3600, how long a
resolved host is trusted), ZN_BLOCKING_THREADS
512 (16..65536; the runtime's blocking pool, read
by both binaries before their runtime starts;
with a filestore at least twice
ZN_FILES_STORE_STEPS, else
ZN-H430; decisions 7.8); database
lanes, decisions 8 "Limits per lane":
ZN_DB_READERS 2, ZN_DB_WRITERS 4, ZN_DB_SCANNERS 4,
ZN_DB_WAIT_MS 1000, ZN_DB_PER_TENANT (lane - 1),
ZN_DB_POINT_STATEMENT_TIMEOUT_MS 2000,
ZN_DB_RANGE_STATEMENT_TIMEOUT_MS 8000,
ZN_DB_STATEMENT_TIMEOUT_MS 5000,
ZN_DB_LOCK_TIMEOUT_MS 2000,
ZN_DB_IDLE_IN_TRANSACTION_MS 15000,
ZN_DB_TRANSACTION_TIMEOUT_MS 12000;
the aggregate share, decisions 8 "Aggregate
share" (groups and exact counts; out of range
ZN-H733): ZN_AGGREGATE_IN_FLIGHT (half the
range lane, ZN_DB_SCANNERS or ZN_DB_READERS
without scanners, at least 1; 1..lane),
ZN_AGGREGATE_PER_TENANT (in flight / 2, at
least 1; 1..in flight), ZN_AGGREGATE_WAIT_MS
1000 (0..5000, 0 refuses at once; then 503
ZN-H731; the wait plus
ZN_DB_RANGE_STATEMENT_TIMEOUT_MS below
ZN_REQUEST_TIMEOUT_MS; upgrading: a range
statement bound of 9000 or more, valid before,
now refuses the start naming
ZN_AGGREGATE_WAIT_MS, so lower one of them);
jobs, decisions 2.3: ZN_JOBS on,
ZN_JOBS_WRITERS 2, ZN_JOBS_GRACE 10,
ZN_JOBS_PER_TENANT (writers - 1),
ZN_JOBS_SPREAD_MAX_MS 3600000,
ZN_JOBS_DUE_SCAN_MAX 10000,
ZN_JOBS_DUE_PAGE 100 (1..1000),
ZN_JOBS_VISIT_MS 10000 (1..300000),
ZN_JOBS_EFFECTS 64 (1..4096),
ZN_JOBS_EFFECTS_PER_TENANT (effects / 4,
1..effects),
ZN_JOBS_BURY_PAGE 1000 (1..10000; jobs
whose lease ran out on their last attempt
one lease buries, later leases the rest;
as many of each state for the next one),
ZN_JOBS_UNHANDLED_GRACE_H 1 (1..720; hours
a job of a kind no handler of the worker
runs may stay due before a lease buries
it, ZN-J820; above any time two releases
with different kinds serve side by side),
ZN_JOBS_BARREN_MAX_MS 60000 (1..3600000;
the longest skip of a listed tenant whose
visits find nothing this worker runs: a
poll after the first such visit, doubled
on each next one up to this, at most one
poll when below it; ZN-J721; a tenant
whose due jobs are all of kinds outside
the worker's own: up to their first
burial when later, #776),
ZN_JOBS_RELIST_MAX 10 (0..1000; extra due
listings per poll after a full page of
skipped tenants, up to one wrap of the
walk; 0: none; ZN-J721, decisions 2.3
"Leases"),
ZN_JOBS_UNPARK_PAGES 100 (1..10000; unpark
pages one round sends, after each read
of the suspended tenants, for tenants no
longer suspended, a ZN_JOBS_BURY_PAGE of
parked jobs each; the rest wait for the
next round; ZN-J747), ZN_JOBS_UNPARK_PASS_S
60 (1..86400; seconds between two full
passes over the tenants holding parked
jobs, the first on the first round; a
reactivation no round saw is caught within
one pass; ZN-J748; decisions 2.3 "Parked
jobs of a suspended tenant");
bulk jobs, decisions 2.3 "Bulk jobs":
ZN_BULK_RUN_S 30 (1..290, below the
default lease less its margin; seconds one
run of a bulk job goes before it gives its
slot back, cut at the lease's deadline;
ZN-H516), ZN_BULK_PAUSE_MS 50 (0..60000;
the pause between its pages, holding only
its writer slot; 1000 or more gives the
job back for the pause; ZN-H517; both
read by the delete job's handler, the one
bulk kind, registered in `jobs.rs` since
#833 step 5b-2; no production start
before 3c);
the framework sweep, decisions 2.3 "The
session sweep": ZN_JOBS_KEEP_DONE_H 168
(24..8760; hours a done job is kept),
ZN_JOBS_KEEP_DEAD_H 720 (24..8760; hours a
dead job is kept; a kept job's enqueue
idempotency key stays taken), ZN_JOBS_SWEEP_PAGE 1000
(100..10000; rows one sweep job deletes per
part, a full page enqueues a follow-up);
the requeue of dead jobs, decisions 2.3
"Requeue of a dead job": ZN_JOBS_REQUEUE_PAGE
500 (1..1000; dead jobs one `zn jobs requeue`
page takes, one transaction and one audit
record each; outside it, or its largest
record over ZN_AUDIT_BODY_BYTES, ZN-J844);
ZN_JOBS_PAYLOAD_BYTES 65536
(1024..1048576; the largest job payload as
compact JSON, ZN-J712; applied once per
process by the server's start and by `zn`
commands that read these settings, another
value later ZN-J731);
job metrics, decisions 8 "Job and sandbox
metrics": ZN_JOBS_METRIC_KINDS 32 (1..64;
kinds labelled by name, the rest other),
ZN_JOBS_DEPTH_MS 15000 (1000..3600000; the
queue depth read, one statement, jittered),
ZN_JOBS_DEPTH_CAP 10000 (1..100000);
a job page a delete job relies on, decisions
2.2 part 3b: ZN_JOBS_RELIED_GIVE_UP_H 24
(1..720; hours after its enqueue a page
refused by ZN-H446 keeps waiting, 15 to
45 s at a time, before it is buried;
ZN-H519);
the live delete jobs of one tenant,
decisions 2.2 part 3b: ZN_CASCADE_LIVE_JOBS
16 (1..1000; counted in the start's one
statement, a start past it writes no job,
ZN-H528; out of range ZN-H529; read by
`zn_server::cascade::start` since #833
step 5b-2; no production start before
3c);
the revivals of an ended delete job's
dead queue job, decisions 2.2 (#934):
ZN_CASCADE_REVIVALS 3 (0..10; the hourly
sweep makes the dead queue job of a
refused or finished delete job ready
again at most this many times, each
after the sweep period times 2^n, n the
revivals so far; past it the row stays
dead for `zn jobs requeue`, counted as
zn_cascade_requeued_total{reason=
"abandoned"}; out of range ZN-H530, and
ZN-H530 too when the last backoff, the
period times 2^(cap-1), is not below
ZN_JOBS_KEEP_DEAD_H: at its 24 h minimum
the cap is at most 5);
reads, decisions 3 "No data caps":
ZN_ANSWER_CELLS 250000, ZN_PAGE_MAX 10000,
ZN_RELATED_PAGE_MAX 1000,
ZN_COMPANIES_INLINE 1000,
ZN_CURSOR_MAX_BYTES 65536,
ZN_ORDER_TERMS 32 (1..256),
ZN_GROUP_TERMS 8 (1..256; group_by
and measures each; then 400 ZN-H412),
ZN_GROUP_LIMIT 50 (1..1000; groups a grouped
insights card answers before `others`, planned, decisions 4.1 part 5),
ZN_ASSET_KEEP_S 604800 (3600..7776000; how long the
server keeps the previous release's fingerprinted assets,
planned, decisions 8 "Client delivery"),
ZN_FILTER_NODES 200 (1..10000; then
400 ZN-F214), ZN_FILTER_LIST_VALUES 1000
(1..ZN_FILTER_VALUES), ZN_FILTER_VALUES
5000 (1..30000; both then 400 ZN-F215),
ZN_KEYSET_SPLIT_BRANCHES 9 (1..61; the most
branches a search page is read as, each one
index range: the arms of an or times each
arm's keyset split; 1 sends the nested form
and no arms; decisions 3 "Keyset pages split
by runs", 5 *One branch per rule*);
ZN_GROUP_SCAN_ROWS 2000 (0..1000000; a
group of a grouping no index leads with is
read by the page's one partitioned scan while
its count is at most this; above it, walked
along the records' order when an index holds
it whole (#881), else by its own lateral, but
only when it also holds more than an eighth
of the page's records (#891, the scan takes
the rest); 0 walks every group first, and
with no index for the order sends a group to
its lateral only past that eighth; out of
range ZN-H733 inside ZN-H430; decisions 5 *A
view's grouping*);
writes, decisions 8 "Waves":
ZN_LOCK_CAP 10000 (1 to 1000000; also cuts
a write set's runs, decisions 2.3
"Writes in runs", and bounds the rows a
delete's walk locks, decisions 2.2 "Rows
attached during a walk"; the walk's lock
costs about 4 to 8 us per row it locks, so
past about 600,000 it runs over the writers'
statement_timeout (WRITE_STATEMENT, 5 s) and
such a delete answers 503 ZN-H453 on every
retry);
deletes, decisions 2.2 "On the write path":
ZN_CASCADE_INLINE 10000 or ZN_LOCK_CAP if
lower (1 to ZN_LOCK_CAP; the ids a delete's
walk reads and notes per page, a walk
reaching more read page by page);
settle, decisions 2.2 "Settle pages":
ZN_RECOMPUTE_PAGE 1000 (1 to 10000, ZN-H508;
the due ids per settle page);
install, decisions 5 "Recompute pages":
ZN_INSTALL_PAGE_ROWS 2000 (1 to 10000,
ZN-M110; zn migrate --page-rows),
ZN_INSTALL_PAGE_LOCK_MS 500 or a quarter
of ZN_DB_LOCK_TIMEOUT_MS if shorter (1 to
60000, below ZN_DB_LOCK_TIMEOUT_MS,
ZN-M112), ZN_INSTALL_COMPUTE_MS 1000 (1
to 30000, ZN-M131; zn migrate
--compute-ms; a page past it is halved),
ZN_INSTALL_PAGE_BUDGET_MS 500 or a quarter
of ZN_DB_LOCK_TIMEOUT_MS if shorter (1 to
60000, ZN-M145; zn migrate
--page-budget-ms; a page holding its rows
past it halves the next pages, four calm
pages double them back; each statement of
a page stops at the page lock wait plus
this, below ZN_DB_LOCK_TIMEOUT_MS);
ZN_MIGRATION_LOCK_WAIT_MS 600000 (1000 to
86400000, ZN-S396; zn migrate
--lock-wait-ms; how long a start, zn migrate
or zn tenant create waits for the migration
lock another process holds, then ZN-S395);
ZN_INSTALL_CONCURRENT_LOCK_MS 600000 (1000
to 86400000, ZN-S397; decisions 5
"Concurrent steps wait longer": the
lock_timeout of a concurrent index build or
drop, detach and its FINALIZE, the DDL one
set again after it; tried twice at most, so
at worst twice this; in zn maintain and the
install run's partition step a detach, its
FINALIZE and an invalid index drop also stop
at ZN_PARTITION_STATEMENT_MS, 57014);
ZN_INSTALL_CASCADE_WAIT_MS 900000 (0 to
86400000, ZN-M102; zn migrate
--cascade-wait-ms; decisions 5 "The install
waits for delete jobs": how long a run waits
for delete jobs too big for one request, per
wait point: the schema half's drain before a
foreign key into a table they may delete
from, each retake of the edge key, and the
data half's one wait for the tenants passed
over, then ZN-M096; the contract lock before
every contract a run runs, then ZN-M091; 0
refuses at once);
answers, decisions 3 "Bytes and memory in
flight": ZN_ANSWER_BYTES 16777216 (65536 to
1073741824), ZN_ANSWER_MEMORY 268435456 or
6 x ZN_ANSWER_BYTES if larger (6 x
ZN_ANSWER_BYTES to 274877906944; per pool:
requests and jobs each, install at start);
request keys, decisions 3 "Request keys":
ZN_IDEMPOTENCY_TTL_S 86400 (60..604800),
ZN_IDEMPOTENCY_KEY_MAX 128 (16..255),
ZN_IDEMPOTENCY_ANSWER_BYTES 65536
(1024..1048576),
ZN_IDEMPOTENCY_SWEEP_BATCH 1000 (100..10000),
ZN_IDEMPOTENCY_CLAIM_WAIT_MS 500 (10..5000);
observability, decisions 8 "Observability
as built": ZN_LOG_FORMAT text|json,
ZN_LOG_REQUESTS all|slow|errors|off,
ZN_LOG_SLOW_MS 500, ZN_LOG_QUEUE 8192,
ZN_LOG_QUEUE_BYTES 4194304, ZN_METRICS_ADDR
(unset: no operator listener),
ZN_METRICS_TOKEN_FILE (required off loopback; a regular file or a link to one, owned by
the server's user or root, mode 600 or 640, others never read it; the checked open of
ZN_KEY_FILE, zn_secret::checked, so a FIFO never hangs the start; ZN-H430),
ZN_METRICS_PER_SECOND 10,
ZN_METRICS_TIMEOUT_MS 5000,
ZN_TRACE_TRUST_PARENT false;
sign-in, decisions 7.1:
ZN_AUTH_CACHE_BYTES 256 MiB,
ZN_AUTH_CACHE_TENANT_BYTES 32 MiB,
ZN_AUTH_CACHE_TENANT_ENTRIES 12500,
ZN_AUTH_HASH_PER_TENANT (half the
hash slots), ZN_AUTH_TOUCH_PERCENT 10;
unknown tokens, decisions 7.1 "Unknown tokens":
ZN_AUTH_UNKNOWN_TTL_MS 3000 (0..5000),
ZN_AUTH_UNKNOWN_BYTES 16 MiB (64 KiB..1 GiB),
ZN_AUTH_UNKNOWN_TENANT_ENTRIES 16384 (1 to
what the bytes hold),
ZN_AUTH_UNKNOWN_PER_MINUTE 60 (1..60000, per
client network; then 429 ZN-A533),
ZN_AUTH_UNKNOWN_NETWORKS 100000 (4..1000000),
ZN_AUTH_LIVE_TTL_MS 28800000 (0..604800000;
live tokens skip the allowance),
ZN_AUTH_LIVE_BYTES 16 MiB (64 KiB..1 GiB),
ZN_AUTH_LIVE_TENANT_ENTRIES 16384 (1 to
what the bytes hold);
the breached password list, decisions 7.9:
ZN_BREACHED_FILE no default (unset
refuses the start, ZN-A623; an empty
value refuses every reader of these
settings; a path, or off on purpose;
development sets off),
ZN_BREACHED_TIMEOUT_MS 2000 (100..60000;
then 503 ZN-A626, the password not set),
ZN_BREACHED_MAX_BYTES 64 GiB (1 KiB..1 TiB),
ZN_BREACHED_MAX_SHARDS 65536 (1..1048576;
the file and header sizes read, ZN-A622);
password sets per signed-in user, decisions
7.9 "Password sets per user":
ZN_AUTH_PASSWORD_SETS_PER_MINUTE 30
(1..60000; then 429 ZN-A504),
ZN_AUTH_PASSWORD_SET_ACTORS 10000
(4..1000000);
logic, decisions 2.1:
ZN_LOGIC_QUEUE_PER_TENANT 256,
ZN_LOGIC_DEADLINE_MS 10000,
ZN_LOGIC_LOAD_BACKOFF_MS 30000
(1..3600000; the cap of a failed
load's window, and of a tenant's
failed build's, 1 s doubling),
ZN_LOGIC_INPUT_BYTES 33554432
(65536..67108864, ZN-L613; the
largest batch a call carries,
counted while read, then ZN-L612);
kept runtimes, decisions 2.1 "Runtime
cache by memory": ZN_LOGIC_MEMORY 4 GiB
(64 MiB..1 TiB, measured bytes of every
kept runtime), ZN_LOGIC_THREADS (cores up
to what the budget holds;
1..1024, at most ZN_LOGIC_MEMORY / 64 MiB),
ZN_LOGIC_MEMORY_PER_TENANT (an eighth of
ZN_LOGIC_MEMORY, at least 64 MiB; 64 MiB
to ZN_LOGIC_MEMORY), ZN_LOGIC_IDLE_MS
600000 (1000..86400000);
compiling, decisions 2.1 "Compiling has
bounds", per process: ZN_LOGIC_COMPILE_MS
30000 (1000..3600000; then ZN-L601),
ZN_LOGIC_COMPILE_SLOTS 8 (1..1024, those
past their deadline included; then
ZN-L608; each holds up to 256 MiB outside
ZN_LOGIC_MEMORY), ZN_LOGIC_COMPILE_BYTES
4194304 (65536..16777216; a larger bundle
is ZN-L606; the maximum keeps a compile
abandoned past its deadline to about 4
minutes, since label parsing grows with the
square of the size);
hosts, decisions 7.1 "Host lookups":
ZN_UNKNOWN_HOSTS_PER_MINUTE 60 (1..60000,
per client network; then 429 ZN-H428),
ZN_UNKNOWN_HOSTS_NETWORKS 65536
(1024..4194304),
ZN_TENANT_CACHE_KNOWN 100000
(1000..10000000),
ZN_TENANT_CACHE_UNKNOWN 10000
(1000..1000000),
ZN_TENANT_CACHE_WARM_MS 5000 (0..600000,
0: no warm-up before the listener);
partitions, decisions 7.7:
ZN_PARTITIONS_AHEAD 3 (1..24, ZN-M150;
months made ahead by every install run and
zn maintain), ZN_PARTITION_CHECK_MS 60000
(1000..3600000, ZN-M159; jittered headroom
read, one catalog statement; readiness 200
"degraded" without this or next month's
partition), ZN_PARTITION_STATEMENT_MS
60000 (1000..3600000, ZN-M156; statement
timeout of the partition step, concurrent
index builds aside);
ZN_TRUSTED_PROXIES (empty: nobody; addresses
and networks, at most 1024, wider than an
IPv4 /8 or IPv6 /16 refused: a
peer listed takes the client from
X-Forwarded-For, decisions 8 "Trusted
proxies");
holds, decisions 7.1 "Held tenants listed
across tenants": ZN_HOLDS_REFRESH_MS 5000
(1000..600000, ZN-H504; jittered, one
statement; a failed read keeps the last
view, ZN-H505; failing and older than 12
intervals: not ready);
host changes, decisions 7.1 "Host changes":
ZN_TENANT_REFRESH_MS 2000 (100..600000,
ZN-H506; jittered, one statement; a failed
read keeps the cache, ZN-H507, the TTL the
bound; off with a zero TTL);
suspended tenants, decisions 7.1 "Suspended
tenants listed while serving":
ZN_SUSPENDED_REFRESH_MS 2000 (100..600000,
ZN-H511; jittered, one statement; a failed
read keeps the view, ZN-H512, at start
refuses it; failing and older than 12
intervals: not ready),
ZN_SUSPENDED_READ_MS 5000 (100..600000 and
below 10.8 x ZN_SUSPENDED_REFRESH_MS, so one
failed read never makes the view stale;
ZN-H514; the deadline of each read, at
start, by the CLI and in a refresh);
relaxed columns, decisions 3 "A field made
optional during a rolling deploy":
ZN_RELAX_WAIT_MS 30000 (1000..3600000,
ZN-H536; G: what zn migrate waits between
recording the columns it makes nullable and
dropping NOT NULL (the larger of its own and
the G stored by the last run, on the
database's clock), stored with the run; a
server's view is trusted the lesser of its
own and the stored G, less
ZN_DB_RANGE_STATEMENT_TIMEOUT_MS and 1 s,
after its read on the database's clock;
above 3.2 x ZN_RELAXED_REFRESH_MS +
ZN_DB_RANGE_STATEMENT_TIMEOUT_MS + 1000 or
ZN-H535; a different G per process is safe),
ZN_RELAXED_REFRESH_MS 2000 (100..600000,
ZN-H537; jittered, one statement while fewer
than 10,000 columns are recorded, each read
within it; a failed read keeps the view,
ZN-H538, until it ages out; no view: every
keyset page over a required field fails
closed);
readiness, decisions 8 "Readiness is cheap":
ZN_READY_CACHE_MS 1000 (100..60000, ZN-H513;
one ping pair serves every probe, a failed
one too), ZN_READY_PING_MS (the point
statement timeout + 1000; 100..600000,
ZN-H515; a pair not answered within it
fails; the probe timeout must be above it);
listeners, decisions 8 "Listener limits":
ZN_HEADER_READ_TIMEOUT_MS 10000 (100..600000),
ZN_IDLE_TIMEOUT_MS 75000 (100..3600000; both
listeners), ZN_MAX_CONNECTIONS 4096
(1..1000000), ZN_METRICS_MAX_CONNECTIONS 16
(1..1024), ZN_IN_FLIGHT_PER_TENANT (a quarter
of ZN_MAX_CONNECTIONS; 1..ZN_MAX_CONNECTIONS;
then 503 ZN-H441), ZN_WRITE_TIMEOUT_MS 30000
(100..3600000), ZN_WRITE_MIN_BYTES 16384
(1..16777216; a blocked write's client must
take that many bytes within the timeout),
ZN_MAX_HEAD_BYTES 65536
(8192..1048576; then 431), ZN_MAX_HEADERS 100
(1..1000; then 431; these three and the
timeouts above on both listeners),
ZN_SHUTDOWN_GRACE_MS 15000 (0..600000; the API
listener's; the stop timeout of the
orchestrator must be above it); at the cap the
connection idle longest is closed);
writes per principal, decisions 8 "Writes per
principal": ZN_WRITES_PER_MINUTE 1200
(1..1000000; a user's interactive writes a
minute, then 429 ZN-H443), ZN_WRITE_JOB_PER_MINUTE
6000 (101..1000000, at least a job page's cost
of 1 + ZN_LOCK_CAP / ZN_WRITE_ROWS_PER_TOKEN),
ZN_WRITE_ROWS_PER_TOKEN 100 (1..1000000),
ZN_WRITE_PRINCIPALS 100000 (4..1000000; buckets
and ledgers held in all), ZN_WRITE_TENANT_STAFF
10000 and ZN_WRITE_TENANT_PORTAL 10000
(4..ZN_WRITE_PRINCIPALS; one tenant's user and
key buckets, its portal account buckets)
```

Planned, not yet read by any code (decisions 3.1; each build pull request moves its settings into the block above
when it lands): the job scanners' lane `ZN_JOBS_SCANNERS` 4 (2 to 256), `ZN_JOBS_SCANNERS_PER_TENANT` 2 (1 to
`ZN_JOBS_SCANNERS`), `ZN_JOBS_SCAN_STATEMENT_TIMEOUT_MS` 60000 (1000 to 3600000) and
`ZN_JOBS_SCAN_TRANSACTION_TIMEOUT_MS` 300000 (1000 to 86400000); the per-kind leases `ZN_IMPORT_PARSE_LEASE_S`
3900 (300 to 90000) and `ZN_EXPORT_LEASE_S` 600 (300 to 90000); `ZN_EXPORT_PART_S` 240 (10 to 86000) and
`ZN_EXPORTS_RUNNING` 2 (1 to `ZN_JOBS_SCANNERS` less 1), `ZN_EXPORT_PART_MAX_BYTES` 1073741824 (5 MiB to 5 GiB,
at most `ZN_FILES_SPOOL_TENANT_BYTES`), `ZN_EXPORT_MIN_READ_BYTES_PER_S` 4194304 (65536 to
1073741824); the rows file's `ZN_IMPORT_ROWS_FILE_BYTES` 4294967296 (67108864 to 17592186044416); the import
worker's `ZN_IMPORT_WORKER_WALL_S` 3600 (10 to 86400). The start checks between them answer `ZN-H648`. The other import and export settings are listed in
decisions 3.1 "Limits". The search and embedding settings are listed in decisions 7.21 part 12, with SE1's
measured defaults and its new `ZN_LAUNCHER_RANK_ROWS` 1000 (100 to 100000), `ZN_SEARCH_PRESCAN_CANDIDATES` 400 (10 to
10000) and `ZN_FIND_PRESCAN_ROWS` 1000000 (10000 to 1000000000); each search build pull request moves its own here.

Test and bench settings (read only by tests, test helpers and the bench examples, never by a server or a CLI command
in production; listed so every `ZN_*` name the code reads is documented, `check_code_settings`):

```
ZN_TEST_PG_HOST 127.0.0.1, ZN_TEST_PG_PORT 54318
(dev/compose.yaml and CI), ZN_TEST_PG_OWNER znova,
ZN_TEST_PG_APP zn_app, ZN_TEST_PG_CONTROL zn_control,
ZN_TEST_PG_ACROSS and ZN_TEST_PG_AUDIT (the across and
audit roles, defaults zn_sql::across::DEFAULT_ACROSS_ROLE
and zn_sql::audit_role::DEFAULT_AUDIT_ROLE): the test
database and its roles. ZN_BLESS (set: zn-schema's golden
tests rewrite their files; review the diff).
ZN_BENCH_DB, ZN_BENCH_ROWS 1000000, ZN_BENCH_TENANTS 1000:
the zn-install bench examples (recompute_pages,
start_tenants). ZN_T_LOG_KEEP_MONTHS 12 (1..1200): the
retention setting of the partition tests' own table.
```

## 8. Gates in detail

How each gate in CLAUDE.md "Gates" checks, moved from there verbatim; CLAUDE.md keeps what each gate enforces and
the instructions an agent acts on. Change a gate and its bullet here in the same commit.

- `tools/guard.sh` (pre-commit, commit-msg, CI; `--history [REV]` in CI checks every commit message after
  `HISTORY_FROM` up to HEAD: squashed history cannot be rewritten and three older messages hold words banned on
  2026-12-24; until then the check ran in a pipe subshell and never failed, and its self-test now proves a banned
  message, and an anchor that is not a commit, fail the run):
  no co-author trailer line in a commit message (`--msg` and `--history`, a line starting with the trailer's name
  in any case; #564, self-tested), no pull request number at the end of a commit's subject (rule 8, RO6 #348: the
  first line neither empty nor a `#` comment must not end in `(#N)`, which only the squash merge adds and
  `check_status_rows` reads as merged; `--msg` only, never `--history`, where every squash commit ends so; a
  revert's quoted subject and the number elsewhere pass; self-tested and mutation-checked), rules 1, 3 (file types), no embedded repositories, no leftover temporary debug mark in a comment (the word of
  the builders' debug tag after a comment opener, RO6; reported as file and line), and rule 11
  (secret-shaped strings in every file in the index and in commit messages: a PEM private key block, a GitHub
  token `ghp_`, `gho_`, `ghs_`, `ghu_`, `ghr_` or `github_pat_`, an AWS key id `AKIA` or `ASIA`, a Slack token
  `xoxb-` and kin, an Anthropic key `sk-ant-` or an OpenAI key `sk-` or `sk-proj-`, a Google API key `AIza`, a
  GitLab token `glpat-`, an npm token `npm_`, a Stripe live key `sk_live_` or `rk_live_`, a URL with an inline password
  unless the password is a placeholder (`p`, `pw`, `pass`, `secret`,
  `x...`, `*...`, `{...}`, `$VAR`, `%s`) or the host is reserved (`example`, `example.com`, `.net`, `.org`,
  `*.example`, `*.test`, `*.invalid`, the documentation address ranges); reported as file and line only, never
  the text; the self-test builds every trigger at run time); rule 3's `.vue` attributes (`v-html`, an innerHTML or
  outerHTML binding with `:`, `v-bind:`, `.` or `^`, and `style` or an `on` attribute, also behind the runtime's `^`) are caught
  quoted (after whitespace or at the start of a line) or unquoted inside a tag that opens on the same line (the
  innerHTML and outerHTML pattern, `(:|v-bind:|\.|\^)(inner|outer)-?html\b`, matches anywhere in a `.vue` file, so it
  refuses a script line such as `el.innerHTML = ...` too, not only a binding); a known
  limit: a `style` or `on` attribute whose `=` or unquoted value is on a later line is not seen there (in a module
  view the build still refuses it, ZN-E519). The bindings of
  decisions 4.2 part 11.1, which could set an `on` key or `innerHTML` at run time: a binding of an `on` key
  followed by a letter (`:onclick`, `v-bind:onClick`, `.onclick`, `^onclick`, any case) in every `.vue` file, and a
  `v-bind` with no argument (`v-bind="obj"`), a dynamic argument (`:[name]`), a `^` attribute or `v-pre` (under which
  a binding's form is a plain attribute) in `modules/` and `spec/` only (core components forward props with
  `v-bind="forwarded"`). With them, in every `.vue` file, a plain `innerHTML` or `outerHTML` attribute (any case,
  `inner-html` too; hardening of the refused attribute forms): `<[a-z][^>]*\s(inner|outer)-?html(?![\w-])` in a tag,
  `^\s*(inner|outer)-?html\s*(=|$)` on its own line. Each is caught inside a tag on one line (`<[a-z][^>]*\s(:|v-bind:|\.|\^)on[a-z]`,
  `<[a-z][^>]*\sv-bind\s*=`, `<[a-z][^>]*\s(:|v-bind:)\[`, `<[a-z][^>]*\s(\^[\w-]|v-pre\b)`) or on its own line, Vue's
  one-attribute-per-line layout (`^\s*(:|v-bind:|\.|\^)on[a-z][\w-]*\s*(=|$)`, the `=` on that line or the next, or
  none; `^\s*v-bind\s*(=|$)`; `^\s*(:|v-bind:)\[`; `^\s*(\^[\w-]|v-pre\b)`), the line forms only between a file's
  top-level `<template>` (indented or not) and its `</template>` (read from the index with `git show`, nested
  `<template>` elements counted), so script lines such as `  .once(handler)`, `  .onerror = f` or `  :[c]` never count
  (a text line inside the template that starts like a line form is refused too);
  self-tested in both layouts, with those script lines passing, in a core component passing, and as "the .vue binding
  check" with a broken `git grep`. A check whose grep cannot run (exit above 1)
  fails the guard, never reads as clean (self-tested with a broken grep and with a `git` whose grep fails, each `git grep` check by name).
  A refused word is never printed, so it cannot reach a public log (#676): a content or `.vue` hit is file and line,
  a path holding the word is named by its place in `git ls-files`, and any hit line that holds the word is withheld.
  `--text FILE` checks one text meant for the public repository's issues, pull requests and comments before it is
  posted: rule 1 (the banned list, decoded at run time only), rule 11's secret shapes, a private path (`notes`
  followed by a slash and a name, except after the word "release" in prose or inside a longer path such as a JSON
  pointer; any handoff folder path; `/home/`, `/Users/`, `~/`) and an email address. It exits 1 on a hit and
  reports the line numbers only, never the text; 2 on wrong usage; a missing file or a grep that cannot run fails.
  The self-test builds every trigger at run time.
- `tools/check_repo.py` (pre-commit, CI): pinned config (cooldown, toolchain, Node, pnpm settings, action
  SHAs, image digests in compose files and workflows with one digest per image, no npx; CI-7: pnpm itself
  installed in workflows only by `npm ci --prefix tools/pnpm`, whose `package-lock.json` must resolve the
  version and sha512 of `packageManager` with every entry from registry.npmjs.org, never by name, corepack,
  yarn, the install script or `pnpm/action-setup`; every apt package a workflow installs pinned as
  `name=version` with a literal version, no `dpkg -i`, npm and apt commands on one line), and docs sync
  (error codes registered, dependencies registered, crates and packages in `docs/structure.md`,
  `docs/status.md` touched when files are added or removed: per commit with `--staged`, and in CI over the
  pull request's commits with `--base origin/<base>`), and workflow safety for a public repository
  (`check_workflows`: no `pull_request_target` or `workflow_run`, `runs-on` names a GitHub-hosted runner
  literally, a top-level `permissions: {}`, a job granting nothing, `{}`, or only `contents: read` and
  `actions: read`, one scope per line, no secret but `GITHUB_TOKEN` and never all of them (`secrets: inherit`,
  `toJSON(secrets)`), no `${{ }}` expression inside a `run:` script), and rule 13
  (`unsafe` only in `crates/zn-runtime/src/quickjs/raw.rs`, scanned across lines in every workspace member
  read from `Cargo.toml`; every other crate uses the workspace lints;
  zn-runtime's differ only in `unsafe_code = "deny"` and `undocumented_unsafe_blocks = "deny"`), and rule
  12 (`TcpStream::connect`, `lookup_host`, `to_socket_addrs`, `TcpSocket`, `UdpSocket`, `hyper::client`,
  `hyper_util::client` and `reqwest` only in `crates/zn-egress`, scanned the same way), and test-only
  switches (zn-sql's `admin` and `meter` features, zn-install's `test-clock`, zn-jobs' `test-pass` (the
  one-visit `Worker::pass`, decisions 2.3 "Admission") and zn-server's `test-clock` (the write allowances'
  hand-moved clock) only in dev-dependencies
  or through zn-testkit, never
  in the root `[workspace.dependencies]`, and zn-testkit only ever a dev-dependency; a feature of any workspace
  crate whose `[features]` list turns one on, through a dependency key (renamed, inherited or `?/`) or one of its
  own features, to a fixed point, is test-only too, and no crate's `default` turns one on: #675,
  `forwarded_test_only`), and connection
  limits (outside tests, `src/` of every crate but zn-testkit: no path to `DbConfig::new`,
  `Control::connect` or `Admin::connect`, called or not, raw (`r#new`), qualified (`<DbConfig>::`,
  with a path prefix or `as Trait`) or through an alias (`as`, `type`, generic `type`) declared in any
  file; no raw `open_owned` outside zn-sql's bounded paths and no tokio-postgres `connect` outside
  `db.rs`; nested comments are blanked and a test module whose braces never close is an error; out
  of scope are paths built by a macro and `Self::new` inside an `impl ... for DbConfig` (an
  extension trait on the foreign type). Pools come from
  `DbConfig::requests|jobs|install` or a literal, connections from `connect_with`, so a lane without
  server-side bounds cannot be added unnoticed; decisions 8), and the shared vectors
  (`check_vectors`, over `VECTOR_PAIRS`: `spec/vectors/formula.json` is byte for byte what
  `tools/formula_vectors.py` writes and `spec/vectors/generate.json` what `tools/generate_vectors.py` writes,
  both files of a pair read from the index, and every tracked `tools/*_vectors.py` is a key of `VECTOR_PAIRS`;
  `packages/sdk/test/formula-vectors.test.ts` checks the same and runs
  every vector through `@znova/sdk/decimal` and the bundle's formula evaluator, and
  `packages/sdk/test/generate-vectors.test.ts` every generator vector through the SDK's value function), and fair shares (every `Semaphore::new` or
  `Semaphore as` in a crate's `src/` goes through `zn-fair` or is listed in `SEMAPHORE_ALLOWED` with
  its reason; today only zn-sql's `db/lane.rs` until it moves onto `zn-fair`; rule 18), and secrets in `Debug`
  (rules 11 and 19: a derived `Debug` over a named field matching `SECRET_FIELD`, such as password, token, secret,
  payload, `*hash`, key material (plain, sealed, wrapped, master, ciphertext, seed) or a `url` or DSN, or a derived
  `Debug` tuple struct whose own name matches (`MasterKey([u8; 32])`; its field's type is not judged), in a member's `src/` outside tests fails unless
  `file:Type` is in `DEBUG_SECRET_ALLOWED` with its reason; write `Debug` by hand like zn-auth's `Token`), and private
  paths (routine RO6: no tracked text file names a path into the private notes folder, `check_private_paths`;
  a JSON pointer such as `/values/notes/0` is fine), and rule 7 (`check_sql_text`: outside `crates/zn-sql` and
  test code (tests/, benches/ and examples/ of a member, an inline `#[cfg(test)] mod` or a file of one), no Rust
  string literal (plain, raw, byte or C, and the pieces of one `concat!` joined) reads as a SQL statement: a
  leading keyword with that statement's shape (`SELECT .. FROM`, `INSERT INTO`, `UPDATE x SET`, `DELETE FROM`,
  `CREATE`, `ALTER` or `DROP` of an object, `GRANT .. ON|TO`, `SET x TO|=`, `BEGIN`, `COMMIT`, `DO $`, a `$1`
  placeholder and the rest of `SQL_SHAPES`), in any case, but a match not in upper case also needs a mark of code
  (`$1`, `;`, `=`, `::` or `*`), so a message such as "select one from the list" passes; nor a piece of one built
  at run time (`SQL_FRAGMENT`: an upper-case clause keyword such as `WHERE`, `ORDER BY` or `RETURNING` followed by
  more text; a bare keyword and an HTTP method with a path such as `DELETE /api/..` pass); no `.sql` file sits in
  a member outside zn-sql and test directories and no `include_str!` or `include_bytes!` outside test code names
  one; and no member but zn-sql names a Postgres driver or client crate (`*postgres*`, sqlx, diesel, sea-orm, pq-sys,
  libpq) in any dependency table, dev and build and per target included, an entry `{ workspace = true }` read
  through `[workspace.dependencies]`), and guide settings (`check_guide_settings`: every `ZN_*` name in a
  `docs/guide/` page, read from the index, is one the `### Server and build settings` block of
  `docs/structure.md` (section 7) or the Commands section below names, a prefix such as
  `ZN_FILTER_*` matching some name there, so a guide never sends an operator to a renamed or missing setting),
  code settings (`check_code_settings`, the other direction: every `ZN_*` name in a quoted string literal of a `.rs`
  or `.ts` file under `crates/`, `packages/` or `tools/zn-t/` is named in that block or in the Commands section;
  test and bench settings have their own block there), and tool self-tests (`check_tool_tests`: every tracked file under `tools/` that is neither data nor inside a package
  has a one-line `run: ... tools/x --self-test` step in a workflow, sits in the self-test list of `.githooks/pre-commit`
  and reads `--self-test`, or `TOOL_TEST_REASONS` says what tests it instead, today the three data generators; a stale
  reason, step or hook entry fails, and so does a self-test step under an `if:` or with `continue-on-error`), and the
  key check store (`check_key_check_store`: `Keys::checked` only in `crates/zn-server/src/lib.rs` outside test code,
  through any alias or qualified path; `KEY_CHECK_ALLOWED`, a stale entry fails), and status rows
  (`check_status_rows`: a `docs/status.md` line calling `#N` in review, under review or in a pull request fails
  while a squash commit `... (#N)` is in the history HEAD shares with the base (every merge base with `--base`,
  which must resolve, else `origin/main`, else HEAD), so a branch's own commit ending `(#N)` is not read as
  merged; CI checks out the full history), and status numbers (`check_status_numbers`: a numbered item of
  `docs/status-detail.md` or `docs/status-history.md` (not `docs/status.md`, whose numbered list is the autopilot
  rules since the work queue moved to GitHub Issues), its first line and the indented lines under it, that says merged, done or landed as a whole
  word fails unless it names a `#N` or says no PR), the review log (`check_review_section`: under `docs/status.md`'s
  "System reviews" only the intro, the table and the "Next review" paragraph stand; notes of finished work go to
  `docs/status-history.md`), and raised codes (`check_unraised_codes`: a code row of
  `docs/error-codes.md` fails when its code appears in no file outside markdown under `crates/`, `packages/`,
  `modules/`, `spec/` or `tools/`, read from the index, `tools/check_repo.py` aside, counting only code: not a
  comment (`//`, `///`, `/* */`, `#`, a Python docstring) and not test code (a member's tests/, benches/ and
  examples/, an inline `#[cfg(test)] mod` or a file of one, a test/ or tests/ folder, a `*.test.ts`), unless the
  row says reserved or not emitted yet or `UNRAISED_ALLOWED` gives a reason; a stale entry fails, and so does a
  missing `docs/error-codes.md`), and build scripts (`check_build_scripts`, decisions 10 "No scripts, no network",
  issue #339: a workspace member with a build script, a `build.rs` that `build = false` does not turn off or a
  `build` path or `build = true` in `[package]`, must be in `BUILD_SCRIPT_ALLOWED` with its reason and in
  `deny.toml`'s `[bans.build] allow-build-scripts`; every name in that list must be a package of `Cargo.lock`; a
  stale or reasonless entry fails, and so do a missing or unparsable `deny.toml` or `Cargo.lock`, a `deny.toml`
  without the list and a repository with no crate; today no member has one), and rule 5 (`check_module_imports`:
  outside test code, scoped as for rule 7, no string literal of a member's Rust code holds a path into
  `modules/` (`modules/x`, `../../modules/x`, `{root}/modules/x`, any `../` run such as `/../../modules/x` after
  `env!("CARGO_MANIFEST_DIR")`; `node_modules/` and `a/modules/` are other
  folders), which covers `include_str!`, `include_bytes!`, `include!`, `#[path]` and a path built at run time; no
  `path` or `build` value of a member's `Cargo.toml` goes into `modules/` and no dependency is named after a
  module; no code of `packages/sdk/src` (comments removed) holds such a path or imports, re-exports or requires
  a specifier that resolves into `modules/` or names a module's package (its folder name, `@znova/<folder>` or a
  `package.json` name in it); and `packages/sdk/package.json` depends on no module. Finding no module, no SDK
  source or no SDK manifest fails), and rule 2 (`check_version_labels`: no line of a tracked text file names
  znova with a version label, the name followed by a `v` and a digit or by a blank and a dotted number, in any
  case; a manifest's semver, a package name with its version, a count or factor (a number followed by `x`,
  `times`, `%` or `percent`), a date and a path pass; one `git grep`
  over the index, and a grep that cannot run fails the gate).
- How `tools/check_repo.py` stays fast (#1100; every commit and push waits for it): `run` reads the index in one batch and
  every check shares those texts, so blanking a file (`blank_rust`, `rust_literals`), its test modules
  (`test_mod_ranges`, `test_mod_files`) and its aliases are worked out once. A pattern listed in `NEEDED_WORDS` is
  searched through `finds` or `may_hold`, which skip a text without any of its words; the self-test proves from the
  pattern itself that every match holds one, so a new alternative without its word fails. Line rules read only the
  lines `lines_with` picks, and no check walks a text character by character. Nothing is kept between runs.
- RO6 gates in `check_repo.py`, three lessons that became checks, all reading the index and failing closed
  (a manifest that does not parse, or a missing `Cargo.toml`, `Cargo.lock` or `docs/error-codes.md`, is a named
  error): test-util (`check_test_util`: no member's `Cargo.toml` and no `[workspace.dependencies]` entry turns on
  tokio's `test-util`, in any dependency table, per target, renamed or inherited from a renamed workspace entry,
  or through a `[features]` list, because dev-dependency features unify into every bench binary of a workspace
  build and its clock changes what they measure; #143 turned the perf gate red), lock members
  (`check_lock_members`: each `[workspace]` member, `exclude` honoured, has in `Cargo.lock` exactly the
  dependencies its manifest declares, an optional one may be absent, so a manifest committed without its lock
  change fails at commit; a change of version or features alone is not seen) and one row per error code
  (`check_code_rows`: a code with two rows in `docs/error-codes.md` fails, as when parallel branches each took the
  next free code and the merge had no text conflict).
  A fourth, upper wall-clock bounds (`check_clock_bounds`; #61, #531, #571): in a member's `tests/`, an inline
  `#[cfg(test)] mod` or a file of one, no `assert!` or `debug_assert!` holds a measured duration (`.elapsed()`,
  `Instant::now() -`, `duration_since` but not since `UNIX_EPOCH`, or a name the same function took from one)
  under a bound (`<`, `<=`, the mirrored `>`, a range's `contains`): prove the outcome, order or a count. A lower
  bound and a `while` or `if` that gives up pass. Read from rustfmt's spacing. Known blind spots: a duration a
  helper function or another statement's tuple hands over is not followed, and `tokio::time::timeout(d, fut).await?`
  used as the proof of speed is not an `assert!`, so it passes. `CLOCK_BOUND_ALLOWED` holds the hang guards and
  `CLOCK_BOUND_OPEN` the bounds from before the gate, each classed as a timeout proof or a speed assert (#612).
  An entry is a function, the count of bounds it holds and a reason: one more is refused, one fewer is stale.
  With `--base`, a `CLOCK_BOUND_OPEN` key or count that the base commit did not have fails: the list only shrinks.
  Every tracked `*.test.ts` is read too (#745), with the same two lists, keyed `path::unit` (a `test(` or `it(` by
  its title, a `function` by its name): no `assert(`, `assert.ok(` or `assert.equal`-like first argument holds a
  measured duration under a bound, measured being `performance.now() -`, `hrtime.bigint() -`, `process.hrtime(x)`, a
  subtraction of a start (a name the unit took from a clock read) or a name taken from one; comments, strings,
  templates and regular expression literals are blanked first. `Date.now() - KEEP_MS` is a date and `Date.now() <
  deadline` a hang guard, so both pass. Blind spots as in Rust, and a deadline handed to the code under test (a
  short `ms` it must meet) is not an assertion, so review catches it.
- RO6 gates of 2026-12-25 in `check_repo.py`, each reading the index: password literals
  (`check_password_literals`: a name holding `password` or `passwd` next to a string literal, or the path of the
  system's account or shadow file, in any tracked file, and in `.yml`, `.sh`, `.env` files and hooks an
  unquoted value too; an external scanner fails a pull request on either for
  good, so only a new branch clears it. An interpolated value passes. `PASSWORD_ALLOWED` holds the older lines as
  a count per file with its reason, a count above or below what the file holds fails, and with `--base` a new key
  or a higher count fails, #617), unchecked pipes
  (`check_unchecked_pipes`: in a workflow `run:` script, a tracked `.sh` file or a hook, a pipe from `cargo`,
  `git`, `pnpm`, `node`, `python`, `zn` or a repository tool needs `set -o pipefail` earlier in that script, else a
  failed check reads as success; a step's `shell: bash` is not read, so write the `set` line) and session signals
  (`check_backend_signals`: `pg_terminate_backend` or `pg_cancel_backend` directly after `WHERE`, `AND` or `OR`,
  since SQL may run it before the filters beside it). Also bench baselines (`check_bench_baselines`: every
  entry of `tools/bench-baselines.json` has a number for `ir` and `blocks`, so a null left for CI to fill fails
  at commit, not in the perf job; the `environment` object is required (#827) and names a real version of each of
  libc6, libc6-dbg and valgrind and nothing else, never an empty one or "unknown", so a count failure names what
  moved; the self-test holds the three names equal to `tools/bench.py`'s `PACKAGES`).
- Decimal context (`check_decimal_context`, RO6), reading the index with Python's `ast`: every tracked `.py` file
  that imports `decimal` installs a context trapping both `Inexact` and `Rounded` (`setcontext` or
  `with localcontext` of such a `Context`, or `getcontext().traps[...] = True` for both), since the default one
  keeps 28 digits and rounds silently. Defining the context without installing it fails, as does installing it in a
  function nothing in the file calls by name, setting either trap to False, or a file that does not parse or cannot
  be read. So do, at their own line, a `clear_traps()` and any other `setcontext` or `localcontext` whose context does
  not trap both, a bare `localcontext()` among them. Reachability by name is an approximation and nothing proves every
  computation runs under the context, so a generator's `Fraction` check stays the backstop. `DECIMAL_CONTEXT_ALLOWED`
  names a file that needs none, with its reason; a stale entry fails.
- Test files (`check_test_files`, #630), reading the index: every tracked `*.test.ts` matches a glob of the
  `test` script in `package.json`, read from there (`zn test` reads `lib/`, `models/` and `logic/` of a module,
  all within those globs), and every `modules/*/lib/*.ts` and `modules/*/logic/*.ts` but a test or a `.d.ts`, and
  every `modules/*/models/*.ts` that defines a function (a `get`, `test`, `run`, `batch` or `compute` member,
  shorthand and quoted keys too, on a line that is not a comment; a field of such a name, `run: f.string(...)`, is
  none), has `<name>.test.ts` beside it; a file
  nested under `lib/` or `logic/` is refused. No file needs an allowlist: every one that exists has its test.
  `spec/` is not gated, since `pnpm test` runs no test there. A script whose globs cannot be read, with an unquoted `**` or with a
  partly quoted word, fails.
- Test reports reach the runner (#756). Under `node --test` each test file reports to the runner over its own
  stdout, so a test that replaces the writer loses reports, pass or fail (stamp.test.ts declared 14 tests and
  reported 13). `check_repo.py` `check_test_stdout`, reading the index: since a stream reaches a test under many
  names (an alias, a destructured binding, a cast, `process["stdout"]`), no tracked `*.test.ts` assigns to any
  member named `write`, `_write` or `_writev` (through `.name`, also `||=`, `&&=`, `??=`, a quoted computed key, or
  inside a destructuring or parenthesized target such as `[s.write] = [f]`), calls `Reflect.set`,
  `Reflect.defineProperty`, `Object.defineProperty`, `defineProperties`, `mock.method` or `spyOn` with arguments
  that name `stdout` or `stderr` or a quoted writer name, hands `stdout` or `stderr` to `Object.assign`, or passes
  `Object.assign`, `Object.defineProperties`, `Object.defineProperty`, `Object.setPrototypeOf` or
  `Reflect.setPrototypeOf` (or a bare `assign` taken from Object by destructuring, never another object's `.assign`)
  an object literal with a writer key at its own top level or in a `...{ }` spread there (`write:`, the shorthand
  `{ write }`, a method, accessor, async or generator method, quoted or computed), so an alias handed over with the
  key is caught too (#761). A call whose first argument is fresh (`{`, `[`, `new ...`) passes, as do a writer key
  nested in a value and a writer name used as a value (#764). `Object.assign(config, { write: false })` is refused:
  the gate cannot tell a config object from a stream, so rename the key. Comments, strings and templates are
  blanked first, so a child script's text passes. No allowlist: a test captures through a writer the command takes
  (zn-build's `main` takes `out` and `err`) or runs it in a child process. Blind spots: a helper module outside
  `*.test.ts` that patches the stream, an object built first and then handed over, `Object["assign"]`, an aliased
  `Object.assign`, `Object?.assign`, a key held in a variable, a target reached through a literal
  (`[process.stdout][0]`, `{ s: process.stdout }.s`), `new Proxy(...)`, and a parenthesised or conditional argument;
  the exact-count step below backs these up.
  In CI, the TypeScript job's step "every declared test reported" runs `tools/test_timings.py --counts` on Node's
  JUnit report, also after a failed run: each tracked `*.test.ts` must report exactly the top-level tests it
  declares (a literal `test(`, `it(`, `describe(` or `suite(` call, `.only`, `.skip`, `.todo` too, outside every
  bracket, on blanked text); a file missing from the report reports none. A file that makes top-level tests in a
  loop or a helper states its count on a line of its own, `// tests: N`: only a real comment counts (never the
  same text in a template or a string), and a stated count equal to the literal count is refused (#761), as is a
  real comment that reads like one but is not exactly `// tests: N` on a line of its own (indented, extra or
  missing spaces or tabs, a trailing space, another case; #764). Blind spots of the literal count, each
  seen as a difference so the file states its count: a top-level `function test(...)` helper counts its
  declaration, `if (cond) test(...)` counts though it may not run, and a test called through an aliased import is
  not counted. Today every file reports exactly what it declares, with no stated count.
- Vue imports (`check_vue_imports`, decisions 4.2 part 11.1), reading the index: no tracked `.ts`, `.mts`, `.cts`,
  `.js`, `.mjs`, `.cjs` or `.vue` file names `vue`, `vue/...` or `@vue/...` in an import form (`from`, `import "..."`,
  a dynamic `import()`, `require()`, the call of a call's result such as `createRequire(url)("vue")`, or any call
  whose one argument is the name, such as `load("vue")` after `const load = createRequire(url)`), comments
  removed, unless it is in `VUE_IMPORT_ALLOWED` with its reason: today only `packages/sdk/src/view-parse.ts`, the
  view parser's wrapper, which exports our own types (decisions 10's wrapper rule). A package name as data (the tool
  hash's `packageFolder(root, "@vue/compiler-dom")`, a test fixture) is not an import. A known limit: a name built at
  run time (`"v" + "ue"`) is not seen, since the gate reads text; review catches it. An entry whose file no longer
  imports Vue, or without a reason, fails; the client and the Vite plugin add theirs when they land.
- Dated dependency exceptions (`check_dependency_exceptions`, decisions 10, #731), reading the index: in every
  table of `DEPENDENCIES.md` with a Verdict column, a row whose verdict starts with `exception` (in any case, after
  any punctuation: `Exception (...)` and `**exception**` count, #745) names its last day
  as exactly one "at most YYYY-MM-DD" in that cell, and fails from the next day (UTC), until the pin moves or the
  row is re-decided with a new date; under 14 days before (`EXCEPTION_WARN_DAYS`) it prints a warning, never a
  failure. A verdict with no such date or two, a date that is not a day, a register with no Verdict table, or an
  unreadable file fails; dates in other cells are not read.
- Note dates (`check_note_dates`, RO6: a note dated the next day reached two pull requests in a row, #774 and #781),
  reading the diff: with `--staged` or `--base`, every added line of a tracked `.md` file at the top or under
  `docs/` (not `docs/generated/`) dates a note at most on the day it is committed. A note's date is the first
  thing in its parentheses, or follows `owner` or `lead` and a comma there ("(owner, 2026-12-15)",
  "(2026-12-24, #561"), also when the line wraps right after that opening. The day is today's local day with
  `--staged`. With `--base`, each added line of the net diff (`base...HEAD`) is read against the committer day of
  the branch commit that added it (`git log --no-merges -p base..HEAD`; an amend keeps the author day, not this
  one; a line added again takes the later commit's day), in the commit's own time zone. Merge commits date no line:
  CI's HEAD is GitHub's merge commit, dated the run day, and a branch's own merge of main is dated the day it is made,
  so the latest day of `base..HEAD` let every note through. A line only a merge wrote (its conflict resolution)
  takes the latest day of the branch's own commits; rewriting a flagged line in a new commit clears it, so a fix
  needs no rebase; so does editing a wrapped note's opening line, after which its date line matches no commit and
  takes that latest day. Both reads are limited to `*.md` files, so a branch commit's other files (binary or not
  UTF-8) are never decoded; a document that cannot be read as UTF-8 fails like a `--base` that cannot be diffed.
  The diff uses fixed prefixes and no external differ, so a user's `diff.noprefix` or `diff.mnemonicPrefix`
  changes nothing. A due date ("by 2027-01-09", "(until 2027-01-01)", "at
  most 2027-03-31") is not read. A full run (no flag) has no diff and checks nothing; a `--base` that cannot be
  diffed fails.
- Schema copies (`check_schema_copies`, decisions 4 "Modules", #340), reading the index: every `spec/*.schema.json`
  (not in a subfolder) has a byte-identical copy in `packages/sdk/schema/`, and that folder holds nothing else, so a
  schema changed without its copy fails before the push (a Rust contract change runs no `pnpm test` locally).
  `packages/sdk/test/schema-copies.test.ts` checks the same on the working tree. The fix it prints is the `cp`.
- Status lines read as merged (`check_status_review`, RO6, #348: main went red after #788 merged with "In review as
  PR #788" in `docs/status-detail.md`, and #794 then added "is in review" with no PR number, which
  `check_status_rows` misses), reading the diff like `check_note_dates`: with `--staged` (the index) or `--base`
  (`base...HEAD`), an added line of `docs/status.md` or `docs/status-detail.md` that says "in review" (word-bounded,
  any case, any white space between the words; each run of consecutive added lines is joined with a space, so a
  phrase wrapped from one line to the next counts, at the line it starts; `*` and `_` are dropped first, so
  emphasis does not hide it; "reviewer" or "reviewed" pass, and so do "found", "fixed", "caught" and "raised in
  review", which stay true after the merge) fails with its file and line: "status lines read as they will after the
  merge: say 'in #N' or 'merged in #N'". A `+++ ` line is a file header only before the file's first hunk. A line
  already on main is never refused, a full run (no flag) checks nothing, and a `--base` that cannot be diffed fails;
  `--staged` on a merge with conflicts reads the index as git shows it, as `check_note_dates` does.
- Lessons as gates (RO6, #348; each self-tested and mutation-checked):
  - Dist versions (`check_dist_versions`; the upgrade test's check 3 refused a module changed under the same version,
    ZN-H495, only in CI): with `--staged` or `--base`, the index is compared with the merge base of HEAD and the base
    (`--base`'s ref, else `origin/main`; a clone without `origin/main` compares with HEAD). It fails closed: a base
    that is not a commit, or one with no merge base with HEAD, fails, named; only an unborn HEAD has nothing to
    compare. A module the upgrade test installs (`modules/*`, `spec/upgrade/fixture/<version>/*`; not `spec/examples`,
    which it never installs, #784) whose `dist/logic.js` or `dist/manifest.json` changed fails while its
    `module.version` equals the merge base's: a branch that already raised it may change the dist again, and a merge
    of main that brings main's raise to the same version fails. A new or removed module, and a manifest rewritten only
    in spacing or key order beside the same bundle, pass; a manifest without a version fails, named.
  - Migration ids (`check_migration_ids`; two branches took `jobs-0005`, #704): in non-test code under a crate's
    `src/` (files of a `#[cfg(test)] mod name;` and inline test modules left out), a string literal that is a whole
    migration id (`<prefix>-<4 digits>-<name>`) and is defined as one (the value of an `id:` field or of a
    `const *MIGRATION*: &str`) is collected, and one number with two names fails at the later place.
  - Test output (`check_test_output`; a stderr debug loop reached a pushed commit): `eprint!` or `eprintln!` in Rust
    test code (a crate's `tests/`, an inline `#[cfg(test)] mod`, a file of one, zn-testkit's included; not
    `benches/` or `examples/`, which print on purpose, nor a crate's non-test code such as zn-testkit's diagnostics)
    and a call of `console.log|error|warn|info|debug|trace` (also `console?.log`, `console["log"]`,
    `globalThis.console`) or `process.stdout|stderr.write` in a `*.test.ts` fail, read after comments and string,
    template text and regular expression text are blanked, so module code a test builds as a fixture is not read
    while the code of a template's `${...}` is. Clippy's `print_stdout` and `dbg_macro` cover the rest of Rust.
    `TEST_OUTPUT_ALLOWED` names a file that prints on purpose, with its reason (`crates/zn-engine/tests/modules.rs`,
    the shipped modules' check warnings); an entry whose file prints nothing in test code is stale.
  - Given ids (`check_overriding`; #754, every identity is `GENERATED ALWAYS`): in non-test Rust code under a
    crate's `src/`, `OVERRIDING SYSTEM VALUE` appears only in the files of `OVERRIDING_ALLOWED`, each with its reason
    (zn-sql's `cascade/start.rs` and `cascade/job.rs`, which give the ids they took from `nextval` up front so one
    statement links the rows), and `OVERRIDING USER VALUE` (which drops the id given silently) and a `COPY ... FROM`
    STDIN, PROGRAM or a file (which writes past the identity) nowhere; read after comments are blanked, a `\`
    continuation read as a space, any case; an entry whose file no longer gives ids is stale.
  - One answer for a field (`check_field_rights`; #1080, decisions 7 "One answer for a field"): in non-test Rust
    code of zn-engine's `compile.rs` and `compile/`, zn-server's `src/` and zn-logic's `src/`, a read of a field's
    `secret` flag (`.secret`, not a call or a path, or a pattern `Field { secret, .. }`) fails outside `FIELD_RIGHTS_ALLOWED`, each file with its reason
    (`records/ops.rs`: what an action may set is the same for every caller); comments and strings are blanked
    first; an entry whose file reads no flag is stale.
- CI shape (`.github/workflows/ci.yml`): a `changes` job skips `rust`, `members`, `perf` and `cargo-deny`
  on a pull request that changes only markdown or `docs/` (never `docs/error-codes.md`, which is compiled in);
  job-level `if` only, never workflow-level `paths:`, so the seven required checks always report. The required checks of
  `main` are bound to GitHub Actions and include "upgrade test (RO2)" and "each member builds alone" (owner,
  2026-12-29); strict and enforce_admins are off. A newer push
  cancels the older run of a pull request, never of `main`, where each commit is its own concurrency group, so
  every merge
  runs to the end and gets its verdict. `rust`, `members`, `perf` and `cargo-deny`
  wait for `repo`. `members` ("each member builds alone", a required check) runs beside `rust`: it restores the
  rust job's cargo cache, never saves it, and needs no Postgres or Node.
  Cargo and pnpm caches are restored everywhere and saved on pushes to `main` only; before the
  cargo save (and on every run, so a pull request proves it) `cargo clean --workspace` drops the members' own
  artifacts from `target/`, which a later run never reuses. The valgrind install has a step timeout and three
  tries with a longer wait each time. Every
  checkout is a deliberately duplicated step: one more try after a failure or 3 minutes, inside a job
  timeout that holds both; the cargo-deny
  download retries (ci.yml and scan.yml). CI sets
  `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=line-tables-only` and `ZN_BUILD_CACHE=off` (every module
  evaluated, never reused) and installs only rustfmt and clippy
  (`RUSTUP_TOOLCHAIN` overrides the file for editor components). The rust job starts Postgres in a step, not a
  service container: the image of `dev/compose.yaml` by the same digest, from Google's Docker Hub mirror first
  and Docker Hub second, three rounds with backoff, so one registry refusing pulls does not fail every PR.
  Starting a container (in `rust` and `upgrade`) gets one more try, as Docker sometimes fails to bind the port.
  It runs with the server flags of `dev/compose.yaml` (`pg_stat_statements` preloaded, which `answers.rs` reads).
  Its tests build in one step (`cargo test --frozen --no-run`, its JSON messages written to a file that names the
  test binaries; the run step fails unless their number is that of cargo metadata's test targets) and run in the next under their own 14-minute
  `timeout-minutes`, inside the job's 26. There the built test binaries run in two groups at once, `zn-server`,
  `zn-cli` and `zn-jobs` against the rest (#563; `zn-jobs` joined the first group to even the two, #272), one binary at a time per group, each group against its own Postgres (54318 and
  54319: tests change server-wide state), and `cargo clippy --all-targets -- -D warnings` runs as a third group
  beside them, so it stays in this required check and off the critical path; every line carries its group and
  a failed binary or clippy prints `FAILED:`. Doc tests run after, through cargo.
  `.github/workflows/scan.yml` (RO1) runs `cargo deny check` and `pnpm audit` daily, on each push to `main`
  and on demand, read-only, and fails loudly; scheduled runs start 7 to 11 hours late (measured 2026-12-22), so
  the push trigger is what keeps the scan current. `pnpm audit` keeps
  its default level (any severity fails); an advisory that does not apply is tolerated only through
  `audit.ignore` (a GHSA id) in `pnpm-workspace.yaml` with a reason beside it and a line in DEPENDENCIES.md.
- Modules (CI): every module in `modules/` builds with `zn-build --frozen` and matches its committed
  `dist/`; `zn check` passes over all of them (`crates/zn-engine/tests/modules.rs`, and through the
  `zn` CLI in `crates/zn-cli/tests/modules.rs`), and so does `zn test` (every module's model, lib and logic tests in
  QuickJS against its bundle; the rust job has the pinned Node); shipped data is checked by
  `zn-build`'s data check in the same frozen build (`packages/sdk/src/data-check.ts`).
- `cargo deny check` (CI): licences, bans, wrappers, feature bans (rquickjs `allocator`/`rust-alloc`), build
  scripts only from `[bans.build] allow-build-scripts` (every crate of both targets' graph with a `custom-build`
  target, listed from `cargo metadata --all-features --filter-platform <target>`, a reason beside each; setting
  the table also denies a native executable in any crate that runs at build time), sources, advisories. CI also runs fmt, clippy with
  warnings as errors and tests against Postgres 18, and, in its own job (`members`), checks each member's library
  alone (`cargo check -p <member> --lib`: features unify across the workspace build, so a crate that builds only
  beside others fails).
- `tools/hooks/pre_bash.py` (Claude Code hook): blocks `git add -A/./--all` (`./` and a quoted `.`, `./` or `*` too),
  `--no-verify` and every shortened form from `--no-v` (git accepts them; `--no-verbose` passes; a quoted whole
  option counts; an alias's value is judged as the command it stands for), force, mirror and deleting pushes (`--delete`, `-d`, a
  `:ref` refspec), another config file for git (`GIT_CONFIG_GLOBAL`, `GIT_CONFIG_SYSTEM`, a moved `HOME`, an
  `include.path`), `git
  stash` without `-m` (`pop`, `drop`, `clear` and `-u` included; `list`, `show` and `apply` pass: the stack is shared
  by every worktree), `git checkout -- <file>`, `checkout -f` and `git restore` without `--staged` (they drop every
  uncommitted change in the file; a `checkout <file>` without `--` reads like a branch and passes),
  `npx`/`pnpm dlx`, cooldown bypass and destructive git commands; it also reads through git's own options
  (`git -C dir`, `git -c k=v`, quoted or not), a command passed to `bash -c '...'` or `eval '...'`, lines joined
  by a backslash, combined short flags (`-nm`), `git add *`, `+refspec` pushes, `GIT_CONFIG_*` settings and
  `core.hooksPath` set to anything but `.githooks` (reading it is fine); a heredoc's body is data, like quoted
  text, unless a shell or `eval` reads it. Quotes are read as the shell reads them (`quote_spans`): a backslash
  outside quotes escapes the next character, `$'...'` reads its own escapes, a `#` comment (not inside `${...}`) is
  data, and an unclosed quote is not, so nothing misread hides a later line. From the first `$(` or backtick the
  shell would run (outside single quotes, or in a heredoc with an unquoted delimiter) the whole rest of the
  command is judged with nothing blanked: the hook over-approximates on purpose, so a double-quoted message holding one and later a refused phrase is refused
  too (single-quote it or use a `<<'EOF'` heredoc). A full shell parser is not the goal; CI is the backstop. Text for the public repository (`gh_text_verdict`, 2026-12-22; it
  catches honest slips, not a hostile shell): `gh issue|pr create|comment|edit|review|close|merge` and `gh
  release create|edit` with an inline body (`--body`, `-b`, a close's `--comment`, `--notes`, `-n`) are refused; a
  body file (`--body-file`, `-F`, `--notes-file`, `gh api --input`, a `gh api` field `key=@file`) must be a
  regular file (stdin, `/dev/stdin`, `/dev/fd/*` and FIFOs are refused) that `tools/guard.sh --text` passes; an
  inline title, merge subject and every inline `gh api` field value (any key: `body`, `message`, a graphql
  `query`) go through `guard.sh --text` by a temporary file; flags are read in every form (`--flag value`,
  `--flag=value`, `-f value`, `-fvalue`, `-f=value`); a relative file is refused when the command changes
  directory (`cd`, `pushd`, `popd`, a subshell); a posting `gh` under `xargs` is refused; `bash -c`, `sh -c` and
  `eval` are unwrapped as for git, and an inner string that cannot be parsed is refused; `gh pr create --fill`
  passes (the commit-msg hook checks commit messages). Its limits are in decisions 9. It guards the agents; CI is
  the backstop. Lessons as gates (RO6, #348; each self-tested and mutation-checked): `gh pr edit` and `gh issue
  view` without `--json` (both fail on the Projects classic GraphQL field; `gh issue view N --json ...` works) and
  `gh api` with `-R` or `--repo` anywhere (the repository goes in the endpoint path) are refused with the call to
  use (`gh_broken_reason`, read from the parsed call); a test run (`cargo test` or `cargo t`, also path-prefixed
  or after cargo's global options such as `-q`, `--locked` or `-j 2`, `cargo nextest`, `pnpm test`, `npm test`,
  `node --test`) piped, at any later stage of its pipeline (also across a line break after the pipe, and from
  inside a subshell or brace group piped on, at any depth, `{ cargo test; } | head`), into `head`, `grep -q`,
  `grep -m`, `rg -q`, `rg -m` (or `--quiet`, `--silent`, `--max-count`), a `sed` whose script holds a `q` or `Q`
  command (read command by command past addresses, so a `q` inside an address, a substitution, a `y` or the text of
  `a`, `i` or `c` is none) or an `awk` whose program calls `exit` outside its `END` blocks (strings, regex literals
  and comments aside, a `/` read as a regex where an operand may start or after `print`, `printf`, `return` or
  `in`), each also after assignments and wrappers (`LC_ALL=C`, `env` with `-u NAME`, `stdbuf` with `-o L`, `nice`,
  `timeout`, `time`, `exec`, `command`, `nohup`, `unbuffer`), is refused, since the run stops
  at the first lines and the pipeline exits 0 (`cut_run_reason` and `program_stops`, on the command with quoted text
  blanked, a `sed` or `awk` program read back from its quotes, and on a command substitution's text, there too with
  the program read back from its quotes; a plain `grep`, `grep -c`, `tail`, a `sed` or `awk` that reads to the end
  or a script from a file (`-f`) passes); and a target directory (`CARGO_TARGET_DIR=` or
  `CARGO_BUILD_TARGET_DIR=`, also exported or under `env`, `--target-dir`, or `--config build.target-dir=`) is
  refused unless it is the worktree's own: relative or `$PWD`- or `$(pwd)`-based without a `..` part (nor another
  `$` or bracket after `$PWD` or `$(pwd)`, nor a command substitution in a relative one), or, made absolute and
  normalised, with the worktree's folder (`git rev-parse --show-toplevel` of the hook's `cwd`, also inside `bash
  -c`, `eval` and a shell's heredoc, or of the directory a `cd` earlier in the same command moved to, read as the
  cargo lock rule reads it, a subshell's `cd` ending with it; #888) as one whole path part (`target_dir_reason`,
  `value_worktree`; after a `cd` into no repository or one that cannot be resolved an absolute value is refused; one
  directory for several worktrees mixed their branches' crates and built falsely green). A shell reading a heredoc is a whole word
  (`bash`, `/bin/sh`), never a file name ending in `.sh`, so a script written with `cat > s.sh <<'EOF'` is data.
  The shared cargo lock (`cargo_lock_reason`, #884): `flock /tmp/zn-cargo.lock` (any flock options, also `-c`)
  around a cargo build, test, clippy, check, bench, doc, fix or llvm-cov of more than one package is refused, so a
  waiting push hook or builder gets the lock between packages: two or more `-p`/`--package`, `--workspace`, `--all`,
  a package glob, or no `-p` at the workspace root (inside a member's folder that member is the one package). It
  reads through `timeout`, `env` and other prefixes, `bash -c`, `sh -c`, `eval` and a shell's heredoc; all the runs
  held by one lock count together. `git push` takes the lock itself. Not covered: the descriptor form (`flock 9`
  inside `( ... ) 9>/tmp/zn-cargo.lock`), a lock path held in a variable, a loop over packages in one held script
  and a script file run under the lock (`flock ... ./x.sh`, `bash script.sh`).
- The 7-day cooldown via `.cargo/config.toml`, honoured only by the pinned toolchain: always build inside
  the repo, where `rust-toolchain.toml` applies.
- Rule 17 (CI): `zn_sql::meter` counts what each request sends and `zn_testkit::Budget` compares it
  exactly; `crates/zn-server/tests/roundtrips.rs` holds a budget per route and fails on a route
  without one, on a count above or below its budget, or on a read of 100 records sending more than a
  read of one.
- Rule 18, an index that serves its path (CI, `crates/zn-sql/tests/index_paths.rs`; decisions 5 "Indexes for
  declared paths", *Leakproof comparisons*, #982): every condition of the query model over every `ColumnType`,
  rendered by zn-sql and explained as the application role, has the column in its index condition, and the catalog
  marks each comparison leakproof. `OPEN` lists the types still to fix with their issue (`numeric`), `NEVER` the ones
  no index is planned for with the reason (`jsonb`, `int4[]`); an entry whose type reaches the index fails as stale.
  A new column type, operator, condition or value kind does not compile there until it is placed. A column type gets a
  row in `samples` (its rows as SQL, and two values when a query value binds to it); when its comparisons are not
  leakproof it also gets an entry in `OPEN`, with an issue, or in `NEVER`, with the reason. An operator gets a row in
  `ops` and its arm in `want`, a condition its row in `condition`, its arm in `want` and its case in `cases`, a value
  kind its row in `value_kind`, its arm in `column_of` and a sample that holds it; a row without its case fails.
- Rule 20 (CI): the `perf` job runs every bench binary (`[[bench]] harness = false`, iterations as its
  argument: the count its crate declares under `[package.metadata.zn-bench.iterations]`, a positive integer,
  else the baseline's, else 10,000; a declared count and a baseline that disagree fail `check` before anything
  is measured; built in the `bench` profile, no LTO and 16 code generation units, decisions 8 "The bench
  profile") under valgrind through `tools/bench.py check`: instructions per iteration above
  `tools/bench-baselines.json` by 2 % or below it by 5 % fail, heap blocks per iteration exact, a bench
  without a baseline or a baseline without a bench fails. `check`, `update` and `measure` print the dpkg
  versions of libc6, libc6-dbg and valgrind (installing valgrind upgrades libc6, #800); the baselines file
  holds those of its numbers in one top-level `environment` object, written by `update`; a count out of range
  under other versions, or under a file that records none, says so and still fails; other versions with every
  count in range are a note. `tools/check_repo.py` fails on a reporting
  method outside tests (`pub fn x(&self) -> XStats`, a `pub fn x(&self)` whose return type holds an `XStat` or
  `XStats` type, such as `-> [(&str, KeyStat); 4]`, or any `pub fn stats(&self ...)`) that
  `crates/zn-server/src/metrics.rs` does not read (the call `.x(` and the `XStats` type in its code,
  not its comments, and the method's type named), and on a `Fair::new` outside tests in a file it does
  not name. `crates/zn-server/tests/observe.rs` proves the request lines, series and ids, cut
  requests, that no secret, header, path, query or value reaches a line, a scrape or an error answer,
  and the operator listener's token, rate and single scrape; `observe::codes()` reads every `ZN-H`,
  `ZN-A` and `ZN-F` code from `docs/error-codes.md` (compiled in), and a test fails on a declared
  route missing from `observe::ROUTES`.
- Manual bench measurement (`.github/workflows/bench-measure.yml`, `workflow_dispatch`, no inputs): builds and
  measures the branch it is dispatched on (`--ref <branch>`; no SHA, and no fork's commit can be named) as
  the `perf` job does (`tools/bench.py measure`), compares
  nothing, and uploads `bench-measured.json` in the shape of `tools/bench-baselines.json` (`environment`
  included: copy it only together with all the numbers, never beside a few benches' numbers). Red only on a real
  error (build failure, no valgrind, a bench that dies, nothing measured). It runs in the branch's own
  cache scope, restores the perf job's cargo cache and never saves it. The branch must hold the workflow file
  (merge `main` first if it predates it). `tools/check_repo.py` (`check_bench_measure`,
  self-tested) fails when its toolchain or valgrind step, cache paths and key, runner or build settings differ
  from the perf job's. It measures the branch itself, while the gate measures the merge with `main`: bring the
  branch up to date first.
- Branch checks, not a gate (`.github/workflows/branch-check.yml`, `workflow_dispatch`; `tools/branch_check.py`; #1090,
  decisions 9 "Branch checks"): clippy and the tests of named crates for a branch that has no pull request yet, on a
  hosted runner instead of this machine's cores. `tools/branch_check.py <crate> ... [--only clippy|tests] [--test
  <target>]` pushes HEAD to `try/<branch>` (`--name`), starts the workflow on it with a random label that its run name
  carries (a start by hand returns no run id), waits `--wait-minutes` (60, 1 to 360) and prints the failing tests and
  the clippy findings; `--run ID` reads a run started before. A test target is a file of the crate's `tests/` or `lib`
  (its unit tests). Names are checked against the workspace's manifests before the start and again on the runner,
  arrive there through the environment and reach cargo as arguments, never through a shell. The run is green when a
  check failed (a red run emails the owner) and red only on a real error, so `verdict.json` (sha, what was asked, each
  crate's checks) is the one answer: the tool exits 0 only when it is complete, for the pushed commit and the same
  arguments, and every check passed; 1 when one failed; 2 when there is no usable verdict, which a check cut or left
  out because the run's time was up is too, beside a failed one as well (both are printed). It and the full logs are the
  artifact `branch-check` (7 days), downloaded to `target/branch-check/<run id>/`. All checks of a run share 35
  minutes, under the step's 40 and the job's 65. `contents: read`, no secrets, caches restored and never saved.
  `tools/check_repo.py` (`check_branch_check`, self-tested) fails when its steps up to `cargo fetch`, its runner or its
  build settings differ from the `rust` job's (the `cargo fmt` step and time limits aside), when it gains another
  trigger, a second job, any job name but the one line `name: branch check (not a gate)` (a required check is matched by
  name alone, and `ci.yml` may not use this one) or a saved cache, and when the `repo` job
  no longer refuses a pull request from a `try/` branch. Like the bench measurement it checks the branch itself, not
  its merge with `main`, and the branch must hold the workflow file. The `try/` branches are left behind on purpose
  (`--run` reads a run again) and go with the weekly housekeeping (routine RO3).
- Tenants already up to date (CI, `cargo test -p zn-install`): every `.rs` file of `crates/zn-install/src`
  (test modules aside) is either in `zn_install::sync::SOURCES`, whose text is in the run's key so a change
  to it moves every tenant once, or in `sync/tests.rs` `OUTSIDE` with the reason it writes nothing a tenant
  keeps; a new file, a listed file gone or a compiled text unlike the file fails. A change in another crate
  that changes what the data half writes raises `SYNC_VERSION` (decisions 5 "Tenants already up to
  date").
- The upgrade test (routine RO2, decisions 5 "RO2 gate"): CI job `upgrade`, `needs: [changes, zn-bin]`, running
  only when `tools/upgrade_gate.py paths` says the change touches its paths (`PATHS`: `FIXED_PATHS` and `src/` and
  `Cargo.toml` of `zn-install`, `zn-schema`, `zn-sql` and every crate they depend on by path, read from the manifests, so a
  crate they start to use is covered without an edit, #676; a crate update or a new
  toolchain included: `Cargo.lock`, the root `Cargo.toml`, `rust-toolchain.toml`, `.cargo/config.toml`; job-level `if` only, so the
  skipped job still reports; a failed `changes` runs it; a failed or skipped `zn-bin` fails it in its first step,
  never skips it). The `zn-bin` job ("zn binary for the upgrade test",
  beside `rust`, so the gate waits for one binary's build, not the whole test run; #563) builds `zn` alone on the rust
  job's cargo cache, uploads it stripped for the run and, on `main`, caches it as `zn-bin-<hash>` (`upgrade_gate.py inputs`: the tree ids of what the binary is built from);
  `upgrade` takes the release before's (the first parent) from that cache after checking its stamp, else builds it.
  `upgrade_gate.py gate` then seeds `spec/upgrade/seed.json` and the fixture module `spec/upgrade/fixture/` through
  the old binary and checks: nothing lost (`ROW_DROPS`), values kept (numbers compared exactly, and the seed's nulls
  read back as null; `VALUE_CHANGES`; `UPGRADE_RUN`, the sync key,
  may move on any release; a module whose manifest changed may move `MODULE_UPGRADE`'s columns, the audit head only
  of a tenant that moved a module and by exactly its new `module.install` records, one per tenant not held; a release
  recorded with no module upgrade may move the relax mark to it and contract the release before, its steps cleared,
  `RELEASE_RECORD`; the recorded releases are logged and
  the newest must have `numbered_indexes` true), both releases serve (the held
  tenant answers 503 `ZN-H426`), a second run and an `--all-tenants` run change nothing (`RUN_BOOKKEEPING`), and the
  schema equals a fresh install's. Two paths prove that a planner change strands no release (#985): the old binary leaves
  the contract of its last release to this one, and in a third database a stopped old run is finished by this one
  (`stopped_run`). The log also names each path index the upgrade's expand built (`__px`, or a cut
  name) with the rows its table held before. Every framework table must hold rows before the upgrade (`UNSEEDED`
  lists the ones no path of the old release can write), and check 6 holds a framework table the head adds to the
  same rule in its own pull request: the head writes the seed entries the old release could not (`deferred_part`)
  and each new table must then hold rows in both framework tenants or be in `UNSEEDED` (read after the held tenant's
  fix); an `UNSEEDED` table the seed now fills is logged so its entry goes in the next change, whose rows check then
  fails the entry as stale. Its `--self-test` (the `repo` job) proves each check fails on a changed value, a lost
  row, a changed hold, a touched held tenant, a release that moved otherwise than expanded to contracted, a module upgrade's bookkeeping outside an upgraded module or tenant,
  without its one record per tenant or with an audit head that moved past its records, a manifest that only changed
  its spacing, a second run that did work, a schema difference and a new framework table without rows; `seed-check`
  (same job) fails a seed naming a model or field the head lacks and a compiled-in file outside the cache inputs.
  `check_repo.py` fails a Rust file outside `PATHS` that builds framework migration steps. Run it locally with two
  binaries and a checkout of the release before: `python3 tools/upgrade_gate.py gate --old-zn <bin> --new-zn <bin>
  --old-tree <dir> --work <dir> --pg-container znova-dev-postgres-1 --db-prefix zn_t_<name>` (drops and creates
  `<prefix>_up`, `<prefix>_fresh` and `<prefix>_stop`). It is a required check of `main` (owner, 2026-12-29).
- `.githooks/pre-push` (routine RO6: pushing before clippy finished turned CI red twice): `cargo clippy
  --all-targets -- -D warnings` over the members the pushed commits change since they left `origin/main` (a
  file outside `crates/`, such as `docs/error-codes.md` or a spec example's `dist/`, counts for every member
  that compiles it in with `include_str!` or `include_bytes!` of a literal path), plus the members that depend
  on them directly (`tools/push_crates.py`, self-tested in CI on a made-up workspace and on this one); a
  change to the root Cargo files, the toolchain or the cargo or clippy config lints the whole workspace; a
  push that changes nothing a member compiles skips it. It takes `/tmp/zn-cargo.lock` like the builders' cargo runs,
  so `git push` runs bare: a push inside `flock /tmp/zn-cargo.lock` is refused at once (it would wait for its own
  lock), and any other wait stops after `ZN_PUSH_LOCK_WAIT_S` (1800 s, 1 to 86400; rule 18). Before clippy, when
  the push holds HEAD, it runs `tools/check_repo.py --base origin/main` (#564: the added-files status rule passed
  `--staged` and turned CI red in #501); a push of another ref leaves that to CI. A push whose every ref goes to
  `refs/heads/try/` (a deletion counts as a ref) runs those checks and skips clippy, which `tools/branch_check.py`
  runs on a hosted runner (#1090); one ref elsewhere and the whole push is linted, and the `repo` job fails a pull
  request from a `try/` branch, so nothing reaches `main` that way. check_repo's self-test runs the hook itself in a
  made-up repository with stand-ins for cargo and flock.
- TypeScript lint and format (decisions 9): `pnpm lint` (`oxlint --type-aware --deny-warnings
  --report-unused-disable-directives` over `packages`,
  `spec` and `modules`, rules in `.oxlintrc.json`) runs in the CI TypeScript job after `pnpm typecheck` (which
  writes the generated types) and in pre-commit when a `.ts`, `.vue`, `.oxlintrc.json`, `package.json` or
  `pnpm-lock.yaml` is staged;
  `check_repo.py` `check_ts_whitespace` refuses CRLF, a trailing blank, a tab indent and a missing final newline
  in `.ts`, `.vue` and `.css` files outside `dist/`.
- `.githooks/pre-commit` (under `set -euo pipefail`, with git's output captured before it is tested, so a failing
  git fails the commit instead of skipping a gate, #676): guard, `check_repo --staged`, `cargo fmt --check` when a `.rs` file is staged,
  `pnpm typecheck` (the command CI's TypeScript job runs, on the working tree, about 10 s on the VM cold or warm)
  when a `.ts`, `.vue` or `tsconfig*.json` under `packages/`, `modules/` or `spec/`, a `tsconfig*.json` at the
  root, or an input of the type check (the root `package.json` and `packages/*/package.json`, `pnpm-lock.yaml`,
  `.nvmrc`, `modules/*/dist/manifest.json` and any `spec/**/dist/manifest.json`, which zn-types reads) is staged or
  deleted, both sides of a rename counted and non-ASCII paths unquoted (`git -c core.quotePath=false diff --cached
  --name-only --no-renames`; `typecheck_paths`; a `grep` that cannot run fails the commit), on the `.nvmrc` Node
  only (`use_pinned_node` loads nvm when PATH has another and refuses the commit when it still is not; RO6, after a
  type the local Node declarations lack turned CI red twice), `pnpm lint` on the same triggers and when any
  `.ts` or `.vue` file, `.oxlintrc.json`, the root `package.json` or `pnpm-lock.yaml` is staged (`lint_paths`; a
  package manifest or a tsconfig changes what the type-aware rules see), and the
  self-test of every repository tool that is staged (`guard.sh`, `check_repo.py`, `hooks/pre_bash.py`,
  `push_crates.py`, `code_map.py`, `bench.py`, `test_timings.py`, `upgrade_gate.py`, `branch_check.py`), as CI runs them: `--staged` never runs a self-test, and an
  allowlist entry the self-test's fixtures did not use once turned CI red. The self-tests run without git's
  repository variables (`GIT_DIR`, `GIT_INDEX_FILE` and kin, check_repo's `GIT_REPO_VARS`, which its self-test
  holds equal to the hook's list): in a worktree git exports them to hooks, and a self-test's temporary
  repositories once committed over a branch and set `core.bare` in the shared config. When a file under
  `packages/sdk/src/` (or `packages/sdk/NOTICE`), `modules/`, `spec/examples/` or `spec/upgrade/` is staged it also
  rebuilds every set of dists (modules, examples, the upgrade fixture's versions 1 to 3) with `zn-build --frozen` (the .nvmrc Node, loading nvm when PATH has another; about 2 s) and fails when a dist file
  changed, went missing or is new but is not staged: the SDK glue is copied into every bundle and `--frozen` only
  freezes `schema.lock.json` (RO6). It assumes sources are staged as they are on disk. The fixture's version
  folders are listed first (`fixture_versions`): a folder that is gone, cannot be listed or holds no version fails
  the commit, never builds nothing and passes; `pnpm build:upgrade` (CI's frozen build) fails the same way, and
  `check_repo.py`'s self-test runs both as written (#745), and runs `typecheck_paths` and `use_pinned_node` as
  written too (paths that must and must not trigger the type check, a broken `grep`, the hook's `names=` line in a
  repository with a rename out of the folders, a deletion and a non-ASCII name, a stand-in `node` of another version
  and of the pinned one) and holds the hook's command and its failure exit equal to CI's. Every trigger of the hook
  (the self-tests, fmt, the type check, lint, the dist rebuild and its status) matches through one helper, `matched`,
  which accepts grep's status 0 or 1 only, so a grep that cannot run fails the commit (#846); the self-test runs
  `matched` and `lint_paths` with a broken `grep`, checks lint's paths and that lint runs on every type check trigger
  too, and fails on any other grep in the hook's code.
