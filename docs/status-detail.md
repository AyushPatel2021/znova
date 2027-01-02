# Status detail

This file is detail, not the current state. For each large item of `docs/status.md` (its Next list, the follow-ups
and the background list) it holds the full text, moved verbatim and in the original order; the status file keeps a
summary of one to three lines and a pointer here. It is not injected at session start; read the heading of the item
you are working on (grep `## Next 27`). A new item gets a short summary in `docs/status.md` and its detail here;
a finished item moves to `docs/status-history.md`.


## Next 4: CI-1, CI-2, CI-3

4. **CI-1, CI-2, CI-3** (merged, #7; with the daily advisory scan, routine RO1, in the same pull request). CI-1: a Rust build
   cache for the `rust` and `perf` jobs, keyed on the lockfile and toolchain, saved on `main` only. CI-2: lighter
   debug info, no incremental builds and only the needed toolchain components in CI. CI-3: a changes job so
   docs-only changes skip the slow jobs (a job-level `if`, so the required checks still report), a failing
   cheap job stops the slow ones, a pnpm cache. **Merged** (#7, branch `ci/cache-skip-schedule`): the
   `changes` job skips `rust`, `perf` and `cargo-deny` on a change of only markdown or `docs/` (not
   `docs/error-codes.md`, which two crates compile in); caches are restored on every run and saved on `main`
   only; the daily scan is `.github/workflows/scan.yml`.
   Measured cold on the pull request: `rust` 7m35s (8m11s before), `perf` 5m41s (5m52s). Warm, on the `main` run
   after #9 against the cold run after #7: `perf` 357 s to 293 s; `rust` 481 s to 524 s, no gain: its time is a
   114 s step that frees runner disk plus a 315 s test step. Follow-up (CI-7): measure whether the disk step is
   still needed and what the test step rebuilds. Measured 2026-12-17: the runner now starts with about 85 GB free
   of 145 GB, so the removal runs only below 30 GB free (MR-16, #31; the rust job measured 369 s against
   423 to 453 s before); what the test step rebuilds stays open. CI-7 (2026-12-17): pnpm is installed by
   `npm ci` of `tools/pnpm`, so every tarball, the platform binary included, is checked against a hash in the
   repository (the `packageManager` hash covers only pnpm's small wrapper package); valgrind is pinned to
   noble's release version, since the bench gate's counts depend on it; `tools/check_repo.py` refuses pnpm
   installed by name and an apt package without a version. Left: what the test step rebuilds.
   The rust job's Postgres comes from a step with two registries (Google's Docker Hub mirror, then Docker Hub)
   since Docker Hub refused GitHub's runners on 2026-12-16 (branch `ci/postgres-two-registries`).

## Next 5: Server, first group

5. **Server, first group** (SV-1, SV-2, SV-3, SEC-1, SEC-2, SEC-3):
   SV-1 removes the per-record and per-field loops on the write path (one statement per model and field, one scope
   check per model) with 100-record and 100-child write cases in the round-trip test. **Merged** (#10,
   branch `feat/write-batch`; decisions 8 "Write budgets"): a create with 100 children sends what one with one
   child sends (an order with 100 lines 21 statements, 120 before, 23 since #1086; a contact with 100 people, each with an owner
   and two tags, 13, 411 before); a confirm of 100 orders 206, 305 before (2 per update op stay: follow-up, batch
   consecutive update ops of one model and field set, and check an action's references once per target model).
   Open: a schedule-page case for the scope refusal (the action path is tested, `hand_over` in `tests/actions.rs`;
   both call the same `Writer::check_scopes`). SV-2 turns the principal
   refresh into one joined statement with one in-flight refresh per token. SV-3 stops cloning the principal on
   every request (shared pointers built once). **SV-2 and SV-3 merged** (#15, bd405ca; branch
   `perf/principal-refresh`; decisions 7.1 "One refresh per token"): a cold signed-in request 1 statement and 1
   round trip (4 and 2 before), sign-in 7 statements (9), a due touch of a cached session the touch alone (4
   statements, 1 round trip; 8 and 5 before) keeping the cached principal; N concurrent cold requests of one
   session send one refresh; the principal and its role set are shared `Arc`s built once per read. SEC-1 stops a
   flood of random host names from reaching the control database, with SV-11 (the host cache's one lock):
   **merged** (#16, b55191c; branch `fix/tenant-host-cache`; decisions 7.1 "Host lookups"): 64 shards of CLOCK maps (one
   entry evicted, never the map cleared; a hit is one uncontended lock, no allocation), a per-network bucket of
   lookups of unknown hosts before any control statement (`ZN_UNKNOWN_HOSTS_PER_MINUTE` 60, `429 ZN-H428`; a
   found tenant gives its token back, a stale known host refreshes without one, the requests queued behind
   a lookup, and only those, share its answer, the start warms the known hosts within
   `ZN_TENANT_CACHE_WARM_MS`; bounds `ZN_TENANT_CACHE_KNOWN`, `ZN_TENANT_CACHE_UNKNOWN`,
   `ZN_UNKNOWN_HOSTS_NETWORKS`), and a `host` bench in the bench gate. Next after it: call
   `TenantCache::expire` (public, hidden from the docs until it has a caller) when a host is removed and
   when a tenant is held or suspended, so neither waits out the TTL (invalidation, decisions 12 "Caching").
   SEC-2 adds a short negative cache for unknown session tokens and a per-address limit on
   401s. **SEC-2 merged** (#18, 08995f3; branch `fix/unknown-token-limit`; decisions 7.1 "Unknown tokens"): a
   token the database did not know is refused from memory for `ZN_AUTH_UNKNOWN_TTL_MS` (3 s), bounded in
   bytes and per tenant; session lookups that find no session spend a per-network allowance
   (`ZN_AUTH_UNKNOWN_PER_MINUTE`, 60; the sign-in limiter's network levels), then `429 ZN-A533`. 200 random
   tokens from one network: 200 statements before, 60 now (140 refused with none); 50 requests of one dead
   token: 50 before, 1 now. A token a read found live skips the allowance for `ZN_AUTH_LIVE_TTL_MS` (the
   idle timeout), so an outsider on a shared address cannot refuse live sessions; the client address is the
   socket's. Both memories give a full global bound's room only from a tenant above its fair share, and a
   runner dropped mid-read spends nothing. Follow-ups: one shared network-bucket type for the sign-in limiter, this allowance and the
   unknown-host allowance; a trusted-proxy setting, so clients behind a proxy stop sharing its buckets (built: decisions 8 "Trusted proxies"). SEC-3 gives the listeners a header-read timeout, a connection cap and a per-tenant in-flight cap (this absorbs the earlier listener caps item, rule 18). **SEC-3 merged** (#35, 3bc2207; branch `fix/listener-limits`; decisions 8 "Listener limits"): both listeners run zn-server's own accept loop on hyper's HTTP/1 server connection (`listener.rs`) instead of `axum::serve`: connection slots (`ZN_MAX_CONNECTIONS` 4,096, `ZN_METRICS_MAX_CONNECTIONS` 16; at the cap the connection idle longest is asked to close for the new one, else accepting waits and the backlog holds the rest), a write timeout (`ZN_WRITE_TIMEOUT_MS` 30 s for a blocked write to move `ZN_WRITE_MIN_BYTES`, 16 KiB, since #92), head limits (`ZN_MAX_HEAD_BYTES` 64 KiB, `ZN_MAX_HEADERS` 100; then `431`), a shutdown grace (`ZN_SHUTDOWN_GRACE_MS` 15 s, the API listener's), a head timeout (`ZN_HEADER_READ_TIMEOUT_MS` 10 s from a connection's start or the first byte of its next head) and an idle keep-alive timeout (`ZN_IDLE_TIMEOUT_MS` 75 s) on hyper's header timer with a clock of our own; record requests in flight per tenant behind the auth layer (`ZN_IN_FLIGHT_PER_TENANT`, a quarter of the slots; above it `503 ZN-H441` with `Retry-After: 1`, `ZN-H442` when every slot is in use; a slot is held until its answer is written to the socket, so slow readers hold at most their tenant's share); metrics `zn_http_connections*` and pool `requests_in_flight`; bench `listener`. Follow-ups: a connection share per client network (needs PROXY protocol v2 behind a proxy: decisions 8 "Listener limits"); the idle wait starts only once an answer's tail is written (done, #91; decisions 8 "Writes"); a minimum transfer rate over a whole answer, body and tail (done, #92: `ZN_WRITE_MIN_BYTES`, rev91's P2; decisions 8 "Writes").

## Next 7: SQL-5: an index for every declared path

7. **SQL-5** (merged, #25, e3e1db3; branch `feat/index-every-path`): every declared filter, sort, rule and login
   path (`zn_engine::paths`) is covered by an index; the planner creates `(tenant_id, column, id)`
   (`__px`, `CONCURRENTLY`) for a filter nothing else covers and one index per default order with every
   term in its direction then `id` (`(tenant_id, ordered_at DESC NULLS LAST, number, id)`,
   `__ordered_at__0desc__number__px`; approved by the owner 2026-12-17), recorded in the install state so older databases get
   them on their next run (an unchanged target too), dropped first in expand when a field loses its
   bound, and `zn check` warns where it cannot (`ZN-E330` unbounded text, `ZN-E331` substring match;
   decisions 5 "Indexes for declared paths"). Review items of #25 done (desc, early drop, unchanged
   target, live EXPLAIN, populated and interrupted builds); `zn-sql/tests/plans.rs` proves a many-term
   order with a nullable first term reads its index with no sort, first page and deep in the null group.
   Second review done: the planner's index count is a tested budget (base 8, examples 6), a release an
   older framework left `expanding` finishes without path indexes instead of `ZN-M086`, the direction mark
   `0desc` cannot be a field name, and an order term only the author's index covers on an unbounded field
   is kept and warned (`ZN-E330`).
   Next after it: framework lengths for email, phone and url so they can be indexed; the compiler stops an
   order at a required single-column unique term, then the duplicate order indexes (currency `code`, role
   `key`, unit category `name`) are dropped in a contract; the nullable split scan and extended statistics
   with `order-index`.
   List indexes (#383): an `=` condition of a record rule every read of one of its roles carries, on a
   model with a default order, gets `(tenant_id, column, <default order>, id)` (`zn_engine::paths`,
   `listed`), since an own-orders rule walked the order index (1.1 s at 1M orders, 1.1 ms with it); not
   for schedules, whose list index measured a doubled write cost (decisions 5 *Measured cost*).
   Several sole rules (#652): a principal holding two roles, each with its own sole rule, lists through
   the `or` of the rules as one ordered, limited branch per rule on its list index, merged and kept once
   (`Model::arms`, `Read::arms`; 1.0 to 1.4 s at 1M orders before, 0.3 to 0.8 ms after; decisions 5 *One
   branch per rule*); `zn-sql/tests/arms.rs` walks it page by page and checks each branch's plan.

## Next 9: R4: the per-request compile of filters, order and access rules

9. **R4: the per-request compile of filters, order and access rules.** Measure it first with benches in the bench
   gate; only if it is a real share of a request, compile per model and role set into a cached template. No cache
   on a guess.

## Next 11: C1: source file and line in the manifest

11. **C1: source file and line in the manifest**, so check, install and API errors say `models/order.ts:42`. A
    contract change, made alone, after R2 and T1. Designed in three pull requests (decisions 4
    "Source positions"). PR 1 (TypeScript): zn-build writes `dist/sources.json` beside the manifest (the
    contract: format 1, `spec/sources.schema.json`), from the syntax tree of the module check's parser
    (`packages/sdk/src/positions.ts`, `sources.ts`), `ZN-M205`; no manifest or bundle changed, so no module
    version was raised. PR 2 (Rust): `zn_engine::sources` parses it (bounded by `ZN_MODULE_FILE_BYTES_MAX`, a bad
    file the warning `ZN-E546`), `zn check` prints `path:line:col` from it before its guess (`check/locate.rs`),
    and the install errors `ZN-M077`, `ZN-M081`, `ZN-M083`, `ZN-M089`, `ZN-M090` and `ZN-M130` append the place.
    PR 3 (server, after DV0 and DV2): `source` in API bodies on a dev database only, in log lines everywhere.
    Codes: `ZN-M206`-`ZN-M209` and `ZN-E546`-`ZN-E549` reserved.

## Next 12: Second and third groups by lane

12. **Second and third groups by lane** (smaller or later findings from the 2026-12-14 review: formula evaluation
    speed, smaller logic bundles, prepared statements for fixed write statements, one date grammar, purity checks
    on a real syntax tree, job and input loading statements, redacting `Debug` on lease types, the docs pointer
    cleanup, gates for SQL built outside `zn-sql` and for secret-shaped strings, and the P3 list).
    **CI-5, gates for rules 7 and 11: merged** (#27, 142e493, branch `ci/rule7-rule11-gates`; decisions 9 "Gates for rules 7
    and 11"): `check_sql_text` in `tools/check_repo.py` and a secret scan in `tools/guard.sh` (CLAUDE.md
    "Gates"). `main` is clean for both: every SQL literal outside `zn-sql` is test code, every credential URL
    a placeholder. The first review's should-fix items are in (SQL pieces built at run time, `.sql` files and
    `include_str!` of one, one Rust tokenizer, Anthropic and OpenAI keys), each with a self-test.
    **SDK-3, formula evaluation speed: merged** (#20, d81a3f5; branch `perf/formula-compile-once`; decisions 2.1 "Formulas
    compiled once"): the bundle compiles each formula once into closures that keep values parsed between nodes
    and format only the result (`@znova/sdk/decimal` gains `parseDecimal`, `formatDecimal` and the `*Parsed`
    twins); results unchanged on every vector. 10,000 rows in Node: a product about 13.7 to 9.3 ms, a 5-line
    sum 31.5 to 28.3 ms, a nested formula 62.4 to 26.2 ms (`packages/sdk/test/formula.bench.ts`). Checked
    against an oracle copy of the old text library (`packages/sdk/test/fixtures/decimal-text-oracle.ts`). Not
    measured in QuickJS yet: item 16.
    **Glue guard (found in the #20 review): merged** (#23, da7bcf8; branch `fix/sdk-glue-guard`; decisions 4 "The glue's names
    are the bundle's own"): module files may name nothing starting with `__zn` (`ZN-M135`, the syntax-tree walk of
    `shadow-parse.ts`), and the glue's `__znS` is frozen all the way down as it is made (`records.ts` `frozen`,
    with `Object.freeze` captured before module code runs); bundles rebuilt. The same PR takes the #17 review's
    build cache nits: the stamp folder is tagged whenever its `CACHEDIR.TAG` is missing (`wx`), both cache
    folders are looked at again after `mkdir`, stamps are opened with `O_NOFOLLOW | O_NONBLOCK` and checked on
    the open file (pruning too, so a FIFO never blocks a build), and a missing `spec/` is a clear error.
    Review rev23 taken (decisions 4 "Module code cannot replace what the bundle's libraries call"): module files
    may not bind a global of the logic runtime, or assign one by name (`ZN-M136`, the list in
    `packages/sdk/src/runtime-globals.json`, held equal to `zn_runtime::GLOBALS` by a zn-runtime test);
    `records.ts` and `decimal.ts` call only built-ins captured when they load (a module patching
    `WeakMap.prototype.get` or `Object.hasOwn` changes no formula result); the glue's data is JSON text parsed by
    `frozenJson`; the cache tag is read like a stamp, only its signature, and a bad tag prunes nothing with one
    warning; temporary stamps are created with `wx`. Review rev23c taken: the record classes walk shapes by
    index (array destructuring called the realm's iterator, which could rename a field of a cached row class),
    descriptors have no prototype, and the error constructors, `String`, `Number` and `Proxy` are captured too;
    a module patching the array iterator changes no formula result. Follow-up (Next item 18, P1): freeze the
    realm's built-ins in zn-runtime before module code is evaluated, which closes what the captures leave open
    (values and index setters placed on `Object.prototype` or `Array.prototype`).

## Next 13: Design notes the owner reads before anything is built

13. **Design notes the owner reads before anything is built:** D1 native column-wise decimal functions for the
    sandbox (decide after T1 shows what authors still write as `get`), still open; D2 built-in Rust features for
    heavy set-based work such as stock reservation, waiting for the Inventory app. D3 and D4 are decided (owner,
    2026-12-15; contract PR #14) and are items 14 and 15.

## Next 14: D3: external calls in a business flow

14. **D3: external calls in a business flow** (decided; decisions 2.3 "External calls in a business flow" and 4
    "Call definitions"; codes `ZN-G870`-`G879`, `ZN-E310`-`E319` (`E310`-`E314` assigned by the contract),
    `ZN-M140`-`M144` (`M140` assigned), `ZN-J722`-`J729` (`J722`-`J725` assigned)). Build order:
    (1) the contract, PR #14; (2) one `Egress` in the server from `ZN_EGRESS_*` settings, with the shares wired
    (built in #943: `AppState::egress`, `crates/zn-server/src/config/egress.rs`);
    (3) gates G1 (egress refuses a call inside an open transaction; jobs join a `zn_obs` scope first) and G3 (the
    check_repo allowlist of crates and files that may use `zn_egress`, which must list zn-secret's `attach.rs`
    and zn-server's `metrics.rs`); (4) the `zn.call` and `zn.call_as` kinds
    (role-carrying framework kinds, `Handlers::with_role_effect`), the `zn_call` table, the `for_user` column
    (framework migration `jobs-0005-call-user`, `Check::NullUnless`) with `Ctx::role_run_for`, the claim's role
    check, the paged halving write-back (`Finish::Page(pages)`, the page's statement bound) and the
    `EffectHandler::buried` hook (only `queued` units end `failed`; `sending` ones go to `zn.call_settle`, then
    `unknown`; the effect bury in its own bounded transaction; `ZN-J724`, `ZN-J725`), with the budget
    test for 1 and 100 units, G2, the unknown-outcome tests and `Finish::Retry(floor)` in zn-jobs; (5) the server applies
    the `call` op with its host checks, the pinned values and the write-back guard, after C4d so the enqueue
    rides in the action's wave; (6) `auth` once tenant secrets, bound to their origins, land.
    The egress half of the secrets is built (zn-secret slice 2, decisions 7.6 "As built, slice 2"): in (4) the
    `zn.call` claim's first wave carries `zn_secret::attach::fetch` for the distinct secret names of its units
    (budget: +1 statement, +0 round trips, the same for 1 and 100 units), reads it with `Batch::read`, and the
    perform builds `zn_egress::HeaderValue::secret(batch.attach(name, use)?, template)`; egress does the rest
    (origin check per hop, uses, open, `ZN-G870`-`G876`). Gate G1 takes `ZN-G877`-`G879`.

## Next 15: D4: the OpenAPI document

15. **D4: the OpenAPI document** (decided; decisions 7.1 "The OpenAPI document"; codes `ZN-H474`-`H479`). Build
    order: (1) the prerequisites: one `Compiler::readable_fields(model, roles)` used by every channel, and read
    and search leaving out a `ref_many` or `children` field into an unreadable model; (2) the generator (the
    `surface` module in zn-engine, the rendering in zn-server), `GET /api/v1/openapi.json` with `?module=`
    slices, its cache, single flight and build slots, the `ZN_OPENAPI_*` settings, `zn openapi` in the CLI, the
    golden documents under `spec/openapi/`, the round-trip budget and the bench.

## Next 16: Formula bench in QuickJS

16. **Formula bench in QuickJS** (follow-up of SDK-3, decisions 2.1 "Formulas compiled once"): the Node numbers
    do not cover the sandbox, where bundles run, and no bench of the gate covers formulas. Add a zn-runtime
    `[[bench]]` (`harness = false`, iterations as its argument) that loads a built bundle with formula computes
    (`spec/examples/sales/dist`, or a small bench module with the three formulas of `formula.bench.ts`) and per
    iteration runs one formula compute over a fixed batch of rows through the runtime; its baseline goes into
    `tools/bench-baselines.json` so `tools/bench.py check` (the CI perf job) gates instructions and heap blocks.

## Next 17: P1 of the measured review of 2026-12-16

17. **P1 of the measured review of 2026-12-16** (System reviews below; numbers from a scratch database with one
    tenant of 2 million order lines, debug build on two cores):
    - Reads at scale: no index served a model's default order, so a 50-row list page took 0.6 to 3 s and one cold
      read reached the 8 s range timeout (503). One index per declared order, every term with its direction and
      nulls position, then `id`, measured 806 to 6 ms: folded into SQL-5 (#25). Then: cut the page of ids before
      joining display names and children (`zn-sql` render read; the lines subquery ran 80k times for 50 rows;
      merged, #43, branch `perf/read-page-first`, decisions 3 "The page first": 7.8 s to 0.27 s), and
      `jit = off` in the lanes' startup options (JIT took 0.7 to 0.9 s of a 3 s read; merged, #29, branch
      `perf/sql-jit-off`, read back with the five bounds).
    - Actions per record (rule 17): an action over 100 records sends 205 to 406 statements (`zn-server` records
      ops, update and delete one by one); batch updates and deletes to a fixed count and add delete budgets to
      decisions "Write budgets".
    - Runtime: RT-1 measured (a runtime uses 105 to 378 KB but the cache reserves 64 MiB each, so 100 tenants in
      turn rebuild on every call; fixed by the RT-1 pull request: 0.10 builds a call over 10 rounds) and RT-2 measured (a queued call of a quiet tenant expired behind a busy one).
    - Jobs: one lease statement for plain and effect kinds (the two pipelined leases cost an extra round trip
      under load; the flaky `budget` test; MR-5 merged (#51, 5c27137), see its row
      above: an idle visit 9 statements in 6 round trips, a job 5 in 3), and find due tenants from the oldest due jobs instead of walking
      tenants with only future jobs (100k such tenants: about 10 polls before a due job is found).
    - Install: a time budget for the whole recompute page (a page held 2000 row locks 1.55 s against the 2 s
      request lock wait). **MR-7 merged** (#33; branch `perf/recompute-page-budget`; decisions 5 "Page
      budget"): `ZN_INSTALL_PAGE_BUDGET_MS` (500 ms or a quarter of `ZN_DB_LOCK_TIMEOUT_MS`, 1 to 60,000,
      `ZN-M145`, `zn migrate --page-budget-ms`); a page holding its rows past it commits and halves the next
      pages, four calm pages double them back under the compute limits' ceiling, and each statement of a page
      of more than one row stops at the page lock wait plus the budget (below `ZN_DB_LOCK_TIMEOUT_MS`; a cancel
      halves, a page of one row runs unbounded); proved with a scripted clock (feature `test-clock`) in
      `crates/zn-install/tests/budget.rs`.
    - Listeners: SEC-3 (header-read timeout, connection caps, per-tenant in-flight share), merged (#35, branch
      `fix/listener-limits`; item 5).

## Next 18: P1: freeze the logic realm's intrinsics

18. **P1: freeze the logic realm's intrinsics** (#23, reviews rev23 and rev23c; decisions 4 "Module code cannot
    replace what the bundle's libraries call"). Until zn-runtime freezes the realm's built-ins (the prototypes
    of `Object`, `Array`, `Function`, the iterators, the error and collection constructors, every global) after
    the SDK libraries load and before a bundle's module code is evaluated, as the build sandbox's `sealGlobals`
    does, a module can forge its own formula results: a value on `Object.prototype` answers a read of a column
    the batch's `cols` or `valid` leaves out, and an `Array.prototype` index setter runs for every push and
    `values[i] =` of a result column (rev23c made a total `999.00`), and a `toJSON` on a prototype runs when the
    host turns a write set or violations into JSON (`from_js.rs`), after the glue's checks. The lead builds it as
    its own PR; then the SDK's captures become a second line, and a test patches each residue above and expects
    the result unchanged.
    - Merged (#34, 954dc3f; branch `fix/sdk-glue-intrinsics`): every glue path (actions and write sets, mail options,
      checks, batch checks, computes, suggestions, `runtime.ts`), not only formulas, calls only built-ins
      captured at load and walks lists by index; a record's frame, row, recorder, writes and related records
      are private class fields and records are frozen (a draft's `r` was the write set, and a model field
      named `f`, `i`, `r` or `o` broke every record class of its model); `packages/sdk/test/intrinsics.test.ts` runs each path under 47 patches, one at a
      time. What is left is the three residues above (decisions 4).
    - Merged (#39, 7ac332e; branch `fix/realm-freeze`; decisions 2.1 "The realm is frozen before the
      bundle"): every runtime freezes the realm before the bundle loads (`zn-runtime` `quickjs/realm.js`), each
      residue above (the `toJSON` one included) patched from module code is refused and the formulas and write
      sets answer unchanged (`tests/conformance/realm.rs`); the freeze costs about 2.5 ms and 150 KiB per
      runtime built, nothing per call but a dearer memory measure (bench `pool_call` baseline 25,829
      instructions and 8 blocks; bench `instantiate` gates the runtime build itself).
    - Record member names: done (#38; decisions 4 "Names", "Record member names"). A model field named
      `set` made every draft class of its model throw ("Cannot redefine property: set"), so every action on
      the model failed. Field names of models and extensions may
      not be `set` or `constructor` (the members records and drafts have besides fields and system columns):
      the SDK refuses them at authoring (`ZN-M146`, `RECORD_MEMBERS` in `model.ts`), `zn check` reports them
      as `ZN-E122`; action arguments may use them. A test walks the row and draft prototypes and fails on a
      member the reserved lists leave out. A created record is known to the glue through a weak map bound
      to its run, never by its own `model`/`tmp` keys.
    - Field name rules on both sides: merged (#40, 0d8d35a; branch `fix/sdk-pg-system-columns`; decisions 4
      "Names"). The SDK now also refuses the hidden Postgres columns, names over 63 bytes and an `_id`/`_ids`
      suffix at authoring, for fields and action arguments, as `zn check` does; a zn-engine test keeps the
      lists and the length equal.

## Next 19: P1 of the code review of 2026-12-17

19. **P1 of the code review of 2026-12-17** (System reviews below; every item checked in the code by the lead).
    - Logic input reads unbounded (RT-5; branch `fix/logic-input-budget`, pull request #53; decisions 2.1
      "Input budget"): every logic load (`zn_logic::Loader`) now reads under one `zn_sql::ReadBudget` of the
      runtime's input limit, each row counted as it decodes at the bytes it adds to the batch and the read
      stopped at the row past it (`Tx::select_within`), the rows charged to the answer memory; over is
      `ZN-L612 logic.input_budget` (the engine's own check too), `503 ZN-H423` on a request, and a recompute
      page halves on it like `ZN-L602`, a page of one row holding its tenant at once (`ZN-M130`). After the
      review of #53: a page whose answer memory refuses the load (`ZN-S335`) halves the same way; shipped
      records over the limit hold their tenant (`ZN-M089`); the limit is the operator setting
      `ZN_LOGIC_INPUT_BYTES` (32 MiB, 64 KiB to 64 MiB, `ZN-L613`); a caller's scope rides in the relation's
      own statement, so hidden rows are never read and the second statement that filtered them is gone.
      Tests: `zn-sql/tests/bounded.rs`, `zn-install/tests/input.rs`, `zn-server/tests/load.rs`, the
      action test in `zn-server/tests/actions.rs`.
    - The migration lock is polled forever (`zn-sql` control migrator `lock`), against decisions 5 "never waiting
      without a timeout": a stuck holder hangs the server start, `zn tenant create` and `zn migrate`. Fixed in
      #52 (branch `fix/migration-lock-wait`): `ZN_MIGRATION_LOCK_WAIT_MS` (`zn_sql::control::LockWait`,
      10 minutes, 1 s to 24 h, `ZN-S396`; `zn migrate --lock-wait-ms`), `ZN-S395` past it, jittered polling, a
      log line while waiting; live test in `crates/zn-sql/tests/migrator.rs`.
    - Sort terms (merged #48, e30b230; decisions 3 "Sort terms"): the compiler drops a
      field's later terms and stops at `id` (every term still checked), `zn_sql::keyset` is nested and linear in
      the terms (200 terms: 399 parameters, was 20,100; same plans and pages), and `ZN_ORDER_TERMS` (32) bounds
      `order` and `ZN_GROUP_TERMS` (8, was a fixed 8) `group_by` and `measures`, refused with `400 ZN-H412`.
      Then the row comparison (SQL-13, merged #118, below): one index condition for an order
      of one direction without nulls.
    - Action ops one record at a time (MR-4; item 17's second bullet): not an owner question; #263, started in a
      quieter batch.
    - The serving process holds the database owner's URL (`ZN_ADMIN_DATABASE_URL`) for its whole life, so a
      sandbox escape would reach owner rights (FORCE RLS off). Fixed (merged #56; decisions 5 "Migrations run outside server startup"): by default (`ZN_MIGRATE_ON_START=off`) the
      server needs no owner URL and never migrates; it reads the installed schema version in one statement on
      the control role (framework migration `server-0002-control-reads` grants the reads) and serves a schema
      it can run against, else listens not ready (`503 ZN-H495`) and checks again with backoff
      (`ZN_SCHEMA_CHECK_MAX_MS`) until `zn migrate` ran, and while a run holds the migration lock (the same
      statement reads `pg_locks`); an owner URL with `off` refuses the start (`ZN-H503`).
      `ZN_MIGRATE_ON_START=on` (development) migrates at start, refused beside another instance (`ZN-H496`,
      connections named `znova-server`, the lock kept until its own connections are open), and drops the
      URL and every owner connection before serving. `zn migrate`, `zn plan`, `zn tenant create|release`
      need the owner URL (`ZN-C720`). The first `zn migrate` after it moves every tenant's data half once
      (zn-install's `lib.rs` is in the sync key).
    - Follow-up of #56: `zn_install::fit` serves an older binary against any newer installed versions, wider
      than N-1 (it copied the executor's rule); both are bound to N-1 by one function, `stand.rs` (#265).
    - Follow-up of #56: a start read holds one tenant transaction per tenant without a finished run: fixed with
      the hold refresh (`fix/holds-refresh`, pull request #60): the start reads them in one statement through `zn_held_tenants`
      (decisions 7.1 "Held tenants listed across tenants").
    - The status rows of merged work said "pull request open": brought up to date in the review's docs pull
      request; every merge updates its row from now on.
    - CI cancelled runs on `main` when a newer merge came: fixed in the CI pull request of the review (with the
      guard failing closed, the status rule and a workflow safety gate in CI, a stricter `.vue` and secret check
      and a harder Bash hook).
    Next after these (P2, ranked in the review): the shipped-data copy cap at build (PR #54, `data/` and `demo/` out of the copy, the
    copy, time, heap and result limits are `ZN_BUILD_*` settings), the
    authoring taint check still a token scan (`ZN-M051`, two bypasses; built: SDK-5, item 21), the readiness route without a rate limit
    or slot, the zone lookup without single flight, a role run binding every company id (built: item 23), an audit record for
    password and session admin actions, the tenant cache never expired on a suspend, redacted `Debug` for tokens,
    hashes and payloads with a gate, and the trusted-proxy setting (built: decisions 8 "Trusted proxies").

## Next 20: SDK-12: base module gaps

20. **SDK-12: base module gaps** (lead, 2026-12-17; pull request #50, branch `fix/base-gaps`; base 0.2.0).
    Three of four closed in the module: logins stored in the sign-in form, so `login_unique` refuses a case
    variant at the write (decisions 7.1 "Logins in the sign-in form"); at most one base unit per unit category
    (`base`, the computed `base_of`, set only at factor 1, and its unique index; decisions 4 "Base units"); a
    user reads their own record (rule `themselves`, decisions 7.1 "Users read themselves"). The fourth, a
    company never its own ancestor, needs a framework check form (decisions 4 "A company is never its own
    ancestor": a recursive check per write set); queued for a Rust builder with the contract change first.
    `zn tenant create` and `zn tenant token` normalise `--admin` the same way; the token finds the user through
    the credential first. The upgrade from 0.1.0 with data, a held tenant (`ZN-M160`, new: the database refusing
    computed values now holds the tenant instead of stopping the run) and its release after the fix are proven
    by `crates/zn-install/tests/base_upgrade.rs` (decisions 4 "Base 0.1.0 to 0.2.0 on an existing tenant",
    section 5 "Shipped data"); the login check against sign-in over every scalar by
    `crates/zn-cli/tests/login_forms.rs`. Review rev50's items are all in. Follow-ups: `zn check` now refuses a
    `where` check as the planner does (`ZN-E335`, SDK-13, done); `base_of` gets both
    the reference index and `base_unique` on `(tenant_id, base_of)` (zn-schema `field.rs`), so zn-schema should
    skip the reference index when a unique constraint leads with that column.

## Next 21: P1 of the measured review of 2026-12-18

21. **P1 of the measured review of 2026-12-18** (System reviews below; the top items checked in the code by the
    lead). In order:
    - Holds are read only at start: fixed (branch `fix/holds-refresh`, pull request #60; decisions 7.1 "Held
      tenants listed across tenants"). A serving process reads the held tenants again every `ZN_HOLDS_REFRESH_MS`
      (5 s, jittered, `ZN-H504`) in one statement through the reviewed definer `zn_held_tenants` (tenant ids
      only; migration `sql-0004-held-tenants`), swapped with `AppState::replace_holds`, so the HTTP layer and
      the job worker see a hold made or removed by `zn migrate` without a restart; a failed refresh keeps the
      last view (`ZN-H505`), and a failing view older than 12 intervals takes readiness down until a refresh
      succeeds; metrics `zn_holds_refreshes_total`, `zn_holds_refresh_failing`, `zn_holds_age_seconds`. The
      start's across role check tolerates a definer a newer release added (an older binary beside a newer
      schema, logged). Tests: `crates/zn-server/tests/holds.rs`, `crates/zn-server/tests/startup.rs`,
      `crates/zn-sql/tests/across.rs`.
    - `Debug` of secrets: done (#62, abd29e4; decisions 7.5). `Credential`, `NewSession`
      (zn-auth), `Enqueue`, `Leased` (zn-sql) and `Job`/`NewJob` (zn-jobs) write `Debug` by hand without the
      secret, each with a canary test; `check_repo` fails a derived `Debug` over a secret-named field
      (`DEBUG_SECRET_ALLOWED` lists the nine look-alikes with reasons).
    - `ZN-M051` as an AST allowlist (SDK-5, owner allowed 2026-12-19; merged, #119):
      `packages/sdk/src/purity.ts` reads every compute on the syntax tree of the ZN-M092 parse (same
      parser process, no second parse) before any module code runs, follows every name it reaches through the
      file's helpers and the lib files it imports, and refuses what it cannot prove (`ZN-M051`, `ZN-M170` to
      `ZN-M173`); the three holes (a `computes` object in a variable, a destructured binding, `globalThis[...]`)
      and a fourth (a name another file declares, reached without an import through the bundle's shared scope)
      are refused. The review of #119 found four more classes (a parameter default reading the outer name, a
      `var` another file declares again, a function used other than by a call, a definition or entry that is
      not plain data); each is closed by narrowing the grammar (decisions 4 "Compute purity is proven on the
      syntax tree"), and a bundled file Node strips but the parser rejects is refused (`ZN-M173`). The bundle
      runtime refuses a definition, section or entry that is not plain data and freezes them, so no file
      swaps a compute after `model()` (dists rebuilt). The third review found two more classes (a binding an
      import leads to skipped the binding rules; SDK values were frozen only on the surface, so a model file
      or an action could store on `today().plus` or on a record's base class): every binding reached is now
      admitted by one rule, re-exports followed, and `harden.ts` freezes every graph the SDK hands to module
      code all the way down, bound once per bundle (decisions 4 "Compute purity is proven on the syntax
      tree"). The fourth review found a generator bypass (a generator's result inherits from the function's
      own open `prototype`): a followed function must now be of a listed kind, plain or async, and every
      generator is ZN-M172; definitions get the brand checks on every object, and SDK imports are listed in
      the check. The token scan `findServerUse` is gone. Tests: `packages/sdk/test/purity.test.ts`.
    - Keyset as a row comparison when every term sorts one way and none is nullable (SQL-13; allowed by the
      owner 2026-12-19): done, merged (#118; decisions 3 "Continuations").
      The query model's `Cond::Row` (rendered only in zn-sql, an empty row `ZN-S302`), used by
      `zn_sql::keyset`; mixed directions or a nullable term keep the nested form. Measured, a page of 7 deep
      in its leading group: 204 index buffers to 4 on 200,000 rows, 441 to 4 on 1,000,000; statement counts
      unchanged. Since SQL-14 (item 26) the compiler appends `id` descending after an all-descending order,
      so a descending order of never-null terms gets the row form without `id` sent. The server path emitting the row form is proven
      (`answers.rs`, statement text from `pg_stat_statements`; the required-column guarantee is in decisions).
    - The tenant cache is never expired on a suspend or a removed host: fixed (#66, 4ba6e72;
      decisions 7.1 "Host changes"). Triggers on `zn_tenant` (a status change) and `zn_tenant_host` (a host
      added, removed or moved) write the control table `zn_tenant_change` (migration
      `server-0003-tenant-changes`, R0, a new `DdlOp::Trigger` and trigger functions in zn-sql); a serving
      process reads it every `ZN_TENANT_REFRESH_MS` (2 s, jittered, `ZN-H506`) in one statement on the control
      connection, after a `pg_snapshot` mark, so every committed change is read exactly once whatever the
      commit order, and expires only the hosts it names (nothing changed: one statement, nothing expired). A
      lookup in flight across an expiry keeps no fresh answer (an epoch). A failed read keeps the cache and
      the mark (`ZN-H507`); the TTL stays the bound. The triggers only insert; the first page of each read
      deletes at most 1,000 rows past twice the longest TTL, `SKIP LOCKED`, in the same statement, so no
      writer waits on retention; a read longer than one deadline goes on from its last page at the next
      refresh; an index on `zn_tenant_host (tenant_id)` serves the trigger (review of #66). Metrics
      `zn_tenants_host_change_reads_total`, `zn_tenants_host_change_failing`, `zn_tenants_host_changed_total`,
      `zn_tenants_host_changes_pruned_total`. Also rev60's NITs on #60: the
      startup test builds its lists from `migrate::lists`, a hold without a code prints no empty code, and
      every definer tolerated for a newer release is logged. Tests: `crates/zn-server/tests/tenant_changes.rs`,
      `crates/zn-sql/tests/host_changes.rs`.
    P2 (measured or checked in code):
    - filter limits as settings: done (`ZN_FILTER_NODES`, `ZN_FILTER_LIST_VALUES`, `ZN_FILTER_VALUES`);
    - the trusted-proxy walk bench (decisions 8 "Trusted proxies": a baseline measured under valgrind
      first, never seeded by CI);
    - the operations guide `docs/guide/operations.md`: written for what is built (roles and migrations,
      the master key file and its backup, core dumps off, encrypted swap, trusted proxies, the operator
      listener, shutdown, raising limits); the partition maintenance schedule (`zn maintain`) lands with
      the time partitions pull request and audit anchor shipping with AUDIT-1, each in its own change;
      `check_repo` fails on a `ZN_*` name in a guide that CLAUDE.md does not name (`check_guide_settings`);
    - three reads without a limit that grow with data (`principal.rs` company list, `records/read.rs` exact
      scope, `records/apply.rs`), and a renderer that requires a limit or a stated reason;
    - the request-key meter read by metrics, and the gate matching it (done: per route, exported, and the
      gate reads a return type holding a `Stat` type, #103);
    - rule 20: sandbox run and queue-wait time, job outcome counters and lag;
    - the readiness route's protection: still open, now P1 of the code review of 2026-12-18b (Next item 22: one
      cached verdict for every probe, generic public bodies). Done separately: the trusted-proxy setting
      (`ZN_TRUSTED_PROXIES`, #69, decisions 8 "Trusted proxies"; PROXY protocol v2 and `Forwarded` left for when a
      deployment needs them);
    - an audit table for password, session and user or role writes: designed in decisions 7.7 (hash-chained
      per tenant, monthly partitions, anchors from `zn maintain`); slice 1 time partitions and `zn maintain`,
      slice 2 the audit log; slice 1 merged (#71, 7996e7d; the flaky headroom test fixed in #76, 02e9bb5) (zn-sql
      `partition` and `Migrator::partitions`, every install run, `zn maintain`, the server's headroom read and
      degraded readiness; tests in zn-sql, zn-install, zn-cli and zn-server `tests/partitions.rs` and
      `tests/maintain.rs`; the rev71 fixes: months ahead first and failures per step, the partition mark,
      the parent index's short lock wait and no expiry after a failed index step, `ZN_PARTITION_STATEMENT_MS`, the
      no-op run in 4 statements and 2 round trips, install failing only on a missing
      month, the operations guide's "Partition maintenance"); slice 2 (AUDIT-1, #166): part 1 merged (#393): the table, the writer, the hold-release record, `zn audit verify` and the anchors of `zn maintain` (zn-sql `audit`, zn-cli `audit.rs`, tests in zn-sql's, zn-cli's and zn-server's `tests/audit.rs`, the last the upgrade from the release before), part 2's first pull request merged (#477): retention with drop records (`audit.drop`, written by the owner only, idempotent per partition; verification binds the first kept record to one; `HELD` gone), then the remaining writers merged (#528: `zn secret set` and `delete`, the install run's `module.install` records, the password writers and one operator format for every command), the read model (#576) and the user writers (#582, #616); `session.revoke` and the audit writes metric are #618;
    - SDK-4: comments blanked in library text (#270), merged (#444; decisions 4 "Comments blanked in library
      text"): base `logic.js` 106,242 B to 78,145 B raw (-26.4 %), 27,725 B to 18,531 B gzip (-33.2 %), every
      line kept; tests in `packages/sdk/test/comments.test.ts`;
    - `build.test.ts` split by feature (most of the TypeScript test time) into `examples`, `build-lock`, `build-args`,
      `confinement`, `layout` and `build-many` (`.test.ts`), with the 2026-12-22 review's SDK tidy items: `FieldChain`
      exported as a type, a `LOGIC_FILE` test, each test file's time in the CI typescript job (`tools/test_timings.py`)
      and the decision on the `define*` forms (retiring them: #400): merged (#402);
    - CI: test binaries in parallel (285 s of the rust job runs them one after another). Done: the scan also
      runs on every push to `main` (the schedule ran every one to two days), and the rust and perf jobs time
      out at 20 and 25 minutes (were 30);
    - a per-compute source hash, so a logic change recomputes only what changed;
    - job visits run side by side;
    - shipped records and the write path's `existing` reads batched (measured by each pull request's budget);
    - zn-secret (stored secrets for credentials and AI provider keys; decisions 7.6), in three slices. Slice 1
      merged (#68, 1adeb79): the `zn-secret` crate (key file `ZN_KEY_FILE` with
      `ZN_KEY_VERSION`, AES-256-GCM-SIV through aws-lc-rs, the labelled binding, canonical origins and uses,
      the `Wrapper` trait with the key file as its one implementation), migration `sql-0005-secrets`
      (`zn_tenant_key`, `zn_secret`, the control table `zn_secret_check`), set, list, delete and the batch
      fetch in `zn_sql::secret`, the start's key check (`Keys` in `AppState`), `zn secret keygen|set|list|delete`, `ZN-G840`-`G863`;
      proven live in zn-secret's `tests/store.rs`, zn-server's `tests/secrets.rs` and zn-cli's `tests/secret.rs`;
      the choices made while building it are in decisions 7.6 "As built, slice 1".
      Slice 2, egress half: merged (#74, 26d84c1): `HeaderValue::secret` in zn-egress (a
      stored secret in a template, opened per hop right before the connection, once the hop holds its slots, refused off its bound origins
      `ZN-G870` and on a redirect off them `ZN-G871`, a downgrade to http included, a redirect to another bound
      origin keeps it; the open's refusals `ZN-G872` uses, `ZN-G873` no key, `ZN-G874` seal, `ZN-G875` template,
      `ZN-G876` value; `EgressStats::secrets`), `zn_secret::attach` (the claim's fetch and `Batch`/`Attached`,
      the `Secret` implementation), the metrics `zn_secret_opens_total`, `zn_secret_refusals_total{reason}` and
      the gauge `zn_secret_key{state}`, the test of two first sets for a new tenant and of a lost first-key race
      (rev68); the `zn.call` handler wires it in with D3 (Next item 14). Admin half after AUDIT-1: the general audit
      table (AUDIT-1, decisions 7.7 slice 2) with an audit record per set and delete, the dedicated right to manage secrets
      and the admin endpoints with their rate limit. Slice 3: master key rotation (accepted second key,
      `zn maintain` rewrap, phase (c) refused while rows remain) and data key rotation;
    - `tenant_activity` deleted (no caller); a field indexed and unique gets one index. Done: install refuses a
      symbolic link or special file in `data/` and `demo/` (`ZN-M076`; the old reader followed a link to a file outside
      the module and loaded it, proven by `tests/shipped.rs`; since #54 the build no longer copies those
      folders, so nothing else caught it). `shipped.rs` is in the sync key, so the next `zn migrate` moves
      every tenant's data half once.

## Next 22: P1 of the code review of 2026-12-18b

22. **P1 of the code review of 2026-12-18b** (System reviews below; every item checked in the code by the lead
    on 2026-12-18). No reviewer ranked a finding P1; the lead did, for security and availability:
    - `zn_tenant_key` was a plain table, so the application role could update and delete every tenant's
      wrapped data key. Fixed in pull request #80 (branch `fix/secret-p1`; decisions 7.6 "As built, P1
      fixes"): migration `sql-0006-secret-keys-append-only` (R0, `DdlOp::AppendOnly`); `zn_secret` keeps
      `UPDATE` and `DELETE` (an upsert, a delete, rotation re-seals), recorded why. Tests: zn-secret
      `tests/store.rs` (rights as `zn_app`, the upgrade from `sql-0005` with data run twice), zn-server
      `tests/secrets.rs`.
    - The first `zn secret` command run with any key file inserted that key's check value. Fixed in #80:
      the commands verify only (`Keys::start_verified`, `Control::stored_secret_check`, one read-only
      statement), none stored is `ZN-G864`, only the server start stores it. Tests: zn-secret
      `tests/store.rs`, zn-cli `tests/secret.rs`.
    - The start's isolation check named the control tables by hand. Fixed in #80 (decisions 7.1 "The
      isolation list follows the migrations"): `zn_sql::control::CONTROL_RELATIONS`, passed to the statement
      as a parameter and compared by tests with every control relation the migrations create (zn-sql
      `control/isolation.rs`, zn-server `migrate.rs` over `migrate::lists`); live in zn-sql
      `tests/control.rs`.
    - rights1 (from the review of #80): append-only tables were append-only only by the migrations'
      revokes, so a later broad grant gave the application or control role `UPDATE` or `DELETE` back
      unnoticed. Branch `fix/append-only-rights`, merged (#124; decisions 7.1 "Append-only tables stay
      append-only"): the start and every command checking the request pool or opening the control connection
      (`zn migrate`, `zn secret set|list|delete`, `zn tenant create|token|release`) refuse
      a role that, itself, through a member role or `PUBLIC`, may `UPDATE`, `DELETE` or `TRUNCATE` a table
      append-only for it (`ZN-H521`), read in the role statement each check already sends (no statement
      added, counted in zn-server `tests/startup.rs`); one list, `zn_sql::append_only::APPEND_ONLY`, tied to
      every `DdlOp::AppendOnly` both ways (zn-sql `append_only/tests.rs`, zn-server `migrate.rs`); live in
      zn-server `tests/startup.rs` for both roles. Also `TRUNCATE` on any table under the tenant policy for
      the pool's role (row-level security does not filter it), refused with `ZN-H522` from the same
      statement, live in the same file. A gate came with it (decisions 7.6 "The `zn secret` commands never
      store the key check"): `tools/check_repo.py` `check_key_check_store` allows `Keys::checked` only in
      `crates/zn-server/src/lib.rs` outside test code.
    - R-rights2 (from the review of #124): a role holding `TRIGGER` on a table can attach a trigger whose
      function it makes in its own `pg_temp`; checked live, the trigger runs in other sessions' statements
      with their rights (a superuser's `INSERT` made the role a superuser). Branch `fix/role-trigger-rights`,
      done, merged (#130; decisions 7.1 "No trigger right on any table"): both role reads refuse `TRIGGER` on
      any table, partition or view outside the system schemas (`ZN-H523`), one more subquery in the same
      statement (still one statement, measured 9 ms over 10,000 tables); a start that waited for
      `zn migrate` judges the control role again once the schema fits (one statement on that path only);
      live tests for `TRIGGER` each way, `TRUNCATE` on a partition alone (`ZN-H522`), `pg_write_all_data`
      membership (`ZN-H521`) and that no append-only table is partitioned; `ZN-H521` to `ZN-H523` and
      `ZN-H434` documented for every command that raises them. Folded in from the measured review of
      2026-12-20 (mr4-sec): `MAINTAIN` (a `LOCK` in `ACCESS EXCLUSIVE` mode, also through `pg_maintain`)
      now counts in `ZN-H434` (control tables), `ZN-H521` (append-only tables) and `ZN-H522` (tenant
      tables), live for the grant and the membership (on tenant tables as defence in depth: `UPDATE` may
      already lock them); `ZN-H434` reads memberships with `MEMBER`, no longer `SET` (measured by mr4-srv:
      an `ADMIN`-only membership passed, then granted itself `SET` and read every tenant), live with that
      sequence in zn-sql `tests/control.rs`; `control/role.rs` listed in `docs/structure.md`. From the
      review of #130: default privileges that would give a right on a later table are refused
      (`ZN-H524`, the message names the revoke), a schema's owner counts as an escalation (`ZN-H435`),
      and `information_schema` is read by the trigger check; live in zn-server `tests/startup.rs`.
      Left open: `UPDATE` alone also takes `ACCESS EXCLUSIVE` on a tenant table (decisions 7.1 "No trigger
      right on any table"), and mr4-sec's other P2 (`ZN-H520` and `ZN-H434` as allowlists) has its own PR.
    - Tenant admission refuses held tenants only; suspension is checked in host resolution and the job worker
      separately, so the next channel that relies on admission admits a suspended tenant (rule 9). Branch
      `fix/server-p1`, merged (#82): admission refuses a suspended tenant (`ZN-H510`, answered as `404 ZN-H404`)
      from an in-memory view refreshed every `ZN_SUSPENDED_REFRESH_MS` through a partial index
      (`server-0004-suspended-index`); the job worker reads it through admission, one statement per poll, and
      fails closed while the view is stale; each read has its own deadline (`ZN_SUSPENDED_READ_MS`); the CLI
      reads the view too (decisions 7.1 "Suspended tenants listed while serving").
    - Readiness sends two statements per probe (one on the single control connection shared with host
      lookups), unauthenticated and unlimited, and its body names the tenant count and a command. One cached
      verdict for all probes, generic bodies. Same branch, merged (#82): one ping pair per `ZN_READY_CACHE_MS`
      (single flight, a failed or hung pair shared and cut at the interval), generic bodies, the dead "every tenant held" branch gone; also the trusted-proxy walk
      past `MAX_HOPS` counted as `too_long` (decisions 8 "Readiness is cheap").
    - `zn check` accepts the module names `zn` and `zn_*` (only `zn new` refuses `zn`), so a module table can
      collide with a framework table (`zn_tenant` plus `change` is `zn_tenant_change`) and block an install
      or a later framework migration. Refuse them in `zn check`; the planner reserves framework relations.
      Done (#83): `ZN-E340` in `zn check` and `zn new`, `ZN-M161` in the
      planner, for `zn_` and Postgres' `pg_` alike, the rule proven complete (decisions 7.1 "Reserved
      module names").
    P2 queued in order (the review's reports, ranked): the `Debug` gate's holes (done: tuple structs by
    their name, `plain`, `sealed`, `wrapped`, `master`, `ciphertext`, URLs and DSNs; a bare `key` stays out, it flagged
    30 cache, record and primary keys and nothing secret); job-level workflow permissions in `check_workflows` (done:
    a job grants only `contents: read` and `actions: read`); the scan schedule's age logged in Routines; partitioned tables must lead every key and index with
    `tenant_id` (with AUDIT-1); AUDIT-1 adds the audit records of `zn secret set` and `delete`, `zn tenant
    token --reset-password` and `zn maintain` drops; a `check_repo` gate for status rows that call merged work
    still under review or "in a pull request" and a test that every path `docs/structure.md` marks as existing
    does; the request-key meter (done, #103); trusted proxies proven for the sign-in limiter and the unknown-token
    allowance; rule 20 job outcome and sandbox time metrics; `every_company` gone (#98),
    a typed limit the renderer demands; one index for indexed plus unique; the TypeScript data checker
    refusing links like install (done: `lstat`, `ZN-M076`, #85); `defineModule` refusing the reserved
    names `zn`, `zn_*`, `pg`, `pg_*` (done: `ZN-M165`, #85); SDK-4 (done, #444); the concurrent DDL steps' lock wait (measure first); job visits side
    by side; shipped records batched; a per-compute source hash.

## Next 23: P1 of the measured review of 2026-12-19

23. **P1 of the measured review of 2026-12-19** (System reviews below; the reports ranked the first three P1,
    the lead ranked the last two P1 as well; each item checked in the code by the lead; numbers from scratch
    databases of 100,000 tenants, 1,000,000 records and 100,000 companies, dropped after). In order:
    - Install reads each stale tenant's hold in its own transaction (`zn_install::hold::holds_among`, three round
      trips a tenant): 100,000 tenants on a release are about 300,000 round trips, some 36 s before any tenant
      moves. List the held tenants through `zn_held_tenants` in keyset pages and read only those rows.
      Merged (#96): listed once per run, one statement while fewer than 10,000 are held
      (1 and 100 stale tenants with none held cost the same), only the held ones read; a run's walk is 18
      statements in 14 round trips a tenant, was 22 in 17 (decisions 5 "Holds read once for every tenant").
    - Concurrent DDL (`CREATE INDEX CONCURRENTLY`, `DETACH ... CONCURRENTLY`, its `FINALIZE`) runs under the
      migrator's 3 s `lock_timeout`: a reader holding its snapshot 8 s, which the statement and transaction
      timeouts allow, fails the build with `55P03` after its whole scan and leaves the index invalid, and the
      retry rebuilds it up to six times. Run those steps with no lock timeout or a named long setting (their
      locks never block reads and writes). Same pull request (#96): `ZN_INSTALL_CONCURRENT_LOCK_MS` (600000,
      1000 to 86400000, `ZN-S397`) for every step that cannot run in a transaction, the DDL `lock_timeout` set
      again after it in its own round trip; an 8 s snapshot is outwaited and the index ends valid; also
      `Plan::psql_script`, the hashed script unchanged (decisions 5 "Concurrent steps wait longer"). Merged
      (#96); its NIT R-mig2 merged (#105): a mixed framework entry counts
      only its concurrent step's failures against the two tries (`Migrator::apply_marked`).
    - A role run binds every company id inline (`principal.rs` `every_company`, `compile.rs`): at 100,000
      companies a page of 100 takes 46 ms, 44 of them planning a 589 KB array, against 0.2 ms. Merged (#98;
      decisions 2.3 "Role runs in every company"): `Ctx::role_run`
      lists no companies and has no current company; a column of company ids compiles to `IS NOT NULL`
      (0.45 ms planning and 0.10 ms for that page, measured), any other int column to a probe of the company
      table; `$ctx company` fails closed; logic params `company: null`, `companies: []`; a schedule page
      sends one statement and one round trip fewer (18 and 13 for one record). Its follow-ups are item 24.
    - The control connection's role is never checked: `zn serve` with a superuser `ZN_CONTROL_DATABASE_URL`
      started and answered ready, so host lookups for unauthenticated traffic ran as the owner (rule 19). A
      start and CLI check like `check_pool`: the control role itself, not superuser, `BYPASSRLS`, an owner or a
      member of one, with a new `ZN-H` code and a test with the owner URL. Merged (#94):
      (`ZN-H520`, `startup::check_control` at start and in the CLI's control connection; decisions 7.1 "The
      control connection runs as the control role alone").
    - `zn serve` starts logging with `logging::init`, not `logging::start`: `ZN_LOG_FORMAT=json` is ignored,
      request lines carry a double prefix and the `ZN_LOG_QUEUE` bounds do not apply, while the help sends
      production to `zn serve`. Start it like zn-server's own main, with a test. Merged (#95)
      (`zn_cli::serve_logs`; the binary's test proves a JSON line, drained before exit).
    Also small and sure (fold into the nearest pull request): the job worker treats a stale held view as
    it treats a stale suspended one (framework work only; merged, #97); merged (#102): the control role loses `UPDATE` and `DELETE` on
    `zn_secret_check`; `zn secret` through the admission verdict (done, #115: `admission::admit` over the
    suspended view and the holds, called by `tenant_admission` and by zn-cli; item 25); `Db::secrets` refuses a limit
    above its maximum (merged, #99); the readiness ping gets a deadline above the point statement timeout
    (`ZN_READY_PING_MS`, merged, #101).
    P2 and P3 queued in order: the write window kept open across pipelined answers, with a live test on small socket
    buffers; an evicted connection with an unflushed tail no longer stalls accepting; the walk back of a
    recompute bounded with the planned fan-out job above 10,000 rows; the schema check's unsynced list as a
    capped count (done, #110); `tenant_ids` paged at start; job visits side by side; one `existing` read less per compute
    group, with a statement budget for stored computes; rule 20 sandbox, queue and job outcome metrics; the
    request-key meter totals per route (done, #103); the cargo-deny download retried (done, #109); a self-test or a reason for every
    `tools/*.py` (done, `check_tool_tests` in `tools/check_repo.py`); the shipped store read filtered and paged; the effect key's fallback hashed; a retry on the
    checkout of the CI jobs (one network error turned `main` red; done, #109). SQL-13, the keyset as a row comparison, is
    done, merged (#118; Next item 21; 989 buffers and 18.9 ms against 4 and 0.08 ms on a
    deep page, measured by the review).

## Next 24: Follow-ups of the role run "every company" form

24. **Follow-ups of the role run "every company" form** (review of #98, 2026-12-19). In order:
    1. Merged (#106): rule 17, a schedule page's writes cost two statements and
       two round trips per record. Back-to-back updates and deletes now form runs, one locking read that
       never waits (`SKIP LOCKED`, under a savepoint sent with it, cut at `ZN_LOCK_CAP` and at the bind
       limit) and one write, going op by op wherever that could answer otherwise, with the read's locks
       given back first (decisions 2.3 "Writes in runs"). A page of 100 updates 19 statements in 13
       round trips (216 in 211 before; 18 in 13 for one record), a page deleting 100 19 in 13 (315 in
       310), a confirm of 100 orders 9 in 7 (206 in 205), a purge of 100 9 in 7 (305 in 304);
       `PAGE_OF_100` is gone. Answers are unchanged, `ZN-H415` included (`write_runs.rs` compares every
       case against op by op, one test per static reason); `zn_write_runs_total` and
       `zn_write_run_ops_alone_total` count how runs went. Review of #106 folded in (the bind limit, the
       savepoint, the counters, the missing trigger tests).
    2. Merged (`ZN-E192`, #104): a `zn check` warning for a schedule whose role
       meets a read rule naming `$ctx company` (its model, a model its `reads` pass through, a parent they
       follow): a role run has no current company, so such a condition fails closed without a word.
    3. Merged (`ZN-E193`, a warning, #107): a `zn check` finding for `in` or
       `not_in $ctx companies` on an int column that is no reference, when a schedule's role meets the rule: a
       role run probes the company table there, and inside an `or` Postgres hashes the whole table (41 ms at
       100,000 companies, linear in companies; rule 18). Point at companies with a `ref`.
    4. Rule 17 gaps left by the runs (decisions 2.3 "Writes in runs"): creates in a write set cost one
       insert (and one readable check per `ref` field) per op, since one prepare call over a run's new
       rows could pass `ZN-L612` where one row per call fits; updates with `ref_many` links or a principal
       login change, and the cases a run leaves to one op at a time (a unique-rule field, a required field
       emptied, a reference to its own model, a scope with a subquery on what it writes, a logic path
       through the model twice, deletes reaching their own model), cost two statements per record. Creates
       need the logic input limit handled per chunk of a run first.
    5. Done (write-run follow-ups; decisions 2.3 "Writes in runs", "One statement's time"): the plan
       of the bind-limit test's run was measured right (the locking read one index scan, 15 to 22 ms at
       13,107 ids; the update one hash join, 600 to 660 ms, nearly all of it nine index entries per row
       on full pages). Its one CI failure (`ZN-H453`) was a shared runner past the 5 s statement bound,
       so that test's writers bound one statement at 15 s, stated in the test.
    6. A run's write can still wait on a row its read did not lock while it holds every row of the run:
       an update's foreign key check (`FOR KEY SHARE` on a record a value names, held by a transaction
       deleting it) and a delete's `cascade` and `set_null` rows. A transaction holding such a row that
       then writes a later record of the run deadlocks (`40P01`) where op by op waits in order. Measure
       first, then decide: lock those rows in the run's savepoint without waiting (a `FOR KEY SHARE
       SKIP LOCKED` read of the named records, a `FOR UPDATE SKIP LOCKED` read of the rows a delete
       reaches) or send such runs op by op (decisions 2.3 "Writes in runs", "Locks").

## Next 25: P1 of the code review of 2026-12-19b

25. **P1 of the code review of 2026-12-19b** (System reviews below; read only, nothing built; the reports ranked
    none P1 but runtime's two, the lead ranked these and checked each in the code). In order:
    1. Done (write-run follow-ups, the review of #106 folded in): a short write (a commit between a run's
       locking read and its write taking a record out of a scope that reads another table) rolls back to the
       run's savepoint, takes back its notes (`Effects::undo`) and goes op by op, answering `ZN-H406` like
       op by op, where it answered `500`; delete runs lock `FOR UPDATE SKIP LOCKED` (`query::RowLock`), so a
       row a concurrent insert points at is skipped and replayed instead of waited for while holding the
       rest; the 64 savepoints are counted on `Tx` (`zn_sql::db::SAVEPOINTS`) and a run past them is its own
       outcome (`zn_write_runs_total{outcome="savepoints"}`), tested at 66 runs; a missed run's rollback and
       its held-or-gone read go in one round trip (five statements in three round trips more than its ops
       alone, was four). No budget changes (decisions 2.3 "Writes in runs").
    2. The control connection's check (`startup::check_control`, #94) refuses a superuser, `BYPASSRLS` and the
       owner, but not a control role that is a member of the app role or holds grants on tenant tables. The
       tenant policy keys on a session setting, so such a role could read any tenant on the unauthenticated
       host-lookup path (rule 19). Refuse both, with a test (`GRANT zn_app TO zn_control`); the guide names the
       rule. Done (#115, `ZN-H520`; decisions 7.1 "The
       control connection runs as the control role alone"): the same one statement (`ControlRole`) refuses a
       member of `ZN_APP_ROLE` and any privilege on a table under the tenant policy, itself, through any role
       it is a member of or through `PUBLIC`, at start and in the CLI; live tests for each of those, the
       membership and a column grant, and the CLI with the owner URL. Its review folded in (rule 19): the
       role read both checks share also refuses `REPLICATION`, the `pg_read_server_files`,
       `pg_write_server_files` and `pg_execute_server_program` memberships, and `CREATE` on any schema or
       the database, for the request pool (`ZN-H435`) and the control role alike, with a live test for each.
    3. Done, merged (#126; decisions 8 "Job and sandbox metrics"): module logic run time and queue wait per
       route (`zn_http_request_sandbox_*`) and on the request line, a call that ran out its deadline
       counted too (`Reply::taken` splits its wait from its run time); per job kind (at most
       `ZN_JOBS_METRIC_KINDS`, then `other`) outcomes, retries, run time, wait from due to lease (for an
       expired lease from its end) and logic time, each job in its own `job` scope; the queue depth on a
       timer (`ZN_JOBS_DEPTH_MS`, `ZN_JOBS_DEPTH_CAP`), each read bounded by the point statement timeout
       plus a second (`ZN-J711`, counted as a failed read). Statement budgets unchanged; the
       `zn-runtime/pool_call` bench gains a clock read per call (the perf job reports it).
    P2 queued in order: the install run records its finished tenants every page, not once at the end (a crash at
    tenant 90,000 of 100,000 redoes them all, and the doc comment says otherwise); the migration lock held only
    for the schema half (today `zn tenant create` waits out the whole data walk; design note first, it needs the
    first item); `ZN-E192` and `E193` read the schedule's own filter and `$ctx company` inside a list, through one
    rule selection shared with the compiler; `zn secret` refuses a `set_by` over its limit with a code (rule 18)
    and shares the admission function with the server (both done, #115, `ZN-G880` and
    `admission::admit`, with the `zn maintain` help marking retention and the audit anchors as planned and
    zn-engine's broken `every_company` rustdoc link fixed); AUDIT-1 (rule 19: `zn secret set` and `delete`, `zn tenant
    token --reset-password` write no audit record); the status-row gate (done: `check_status_rows`; only the history HEAD shares with the base counts as merged); a gate that every path `docs/structure.md` names
    exists (dropped: 55 of its paths are relative to a module or a sub-folder, all of them right, so the gate
    would be noise; the docs reviewer reads it); the effect key's tenant id hashed; a CPU deadline on `compile()`; job visits
    side by side; the shipped store read paged and reship's per-record `exists` batched; one `existing` read less
    per compute group; an evicted connection with an unflushed tail no longer stalls accepting; the remove ids of
    the SDK's records checked with `idOf` (done: remove, a child list's remove and its rebuild, a row without a bigint id
    is refused; `modules/data_check.ts` reads through O_NOFOLLOW and fstat and refuses a linked module.ts, `dist/`, manifest or bundle, ZN-M076, and runs only the bundle text it hashed); `pre_bash.py` blocks `git stash` without `-m`, `checkout --`, `checkout -f` and
    `restore` (done; `branch -D` stays allowed, the merge flow deletes merged branches); a self-test step under an
    `if:` or `continue-on-error` refused by `check_tool_tests` (done). The rest P3 (the private notes
    keep every report).

## Next 27: P1 of the measured review of 2026-12-20

27. **P1 of the measured review of 2026-12-20** (System reviews below; scratch databases of 1,000,000 records and
    100,000 tenants and a fresh `zn migrate` with two tenants, all dropped after; the lead checked the top items
    in the code). In order:
    1. SQL-14 (item 26), measured wider than its note: `-id` alone sorts the whole tenant even with the primary
       key there (17,027 buffers, 670 ms, against 5 buffers, 0.09 ms with `NULLS FIRST`); a filter with `-id`
       314 ms against 0.10 ms. Build it first.
    2. The start's role checks, in flight on branch `fix/role-trigger-rights`: `ZN-H523` refuses `TRIGGER` on any
       table (a `pg_temp` trigger function works for every role through `PUBLIC`'s `TEMPORARY`, measured); the
       control relation check (`ZN-H434`) counts `MAINTAIN` (a `LOCK` on `zn_tenant` stopped every host lookup,
       measured) and judges every membership, not only one that may `SET ROLE` (an `ADMIN`-only member granted
       itself `SET` and read every tenant, measured).
    3. The control and pool role checks as allowlists: `ZN-H520` judges only tables under the tenant policy, so
       an owner's view over `zn_session` granted to the control role read both tenants (measured). Refuse any
       privilege on a relation outside the role's own set, with tests for a view, a materialized view and a
       function. Done, merged (#138; decisions 7.1 "Own sets, not lists of what is refused"): `ZN-H520` and
       `ZN-H434` refuse any right, through any membership, a predefined role or `PUBLIC`, on a relation or
       function outside the role's own set (the control relations; for the application role the tables under
       the tenant policy with row-level security forced, the sequences they own and its framework functions,
       read from the catalog and from `ddl::DEFINERS` and `wave::GUARD_ARGS`, tied to every migration list
       both ways); still one statement per role read. The review of #138 closed five more ways in (objects
       put in the system schemas, judged by oid now; aggregates over a definer; a second permissive policy,
       a rule or a trigger on a tenant table; a forged extension member; any membership and large-object
       rights) and the rolling deploy: the sets are the binary's names plus the comments the renderer
       writes on every control table and framework function (decisions 7.1 "Own sets read from the
       catalog"); the re-review (rev138b) made the marks count only while a newer release migrated and never on
       an object the role owns, and added parameter rights and foreign servers and wrappers. Measured over
       10,000 tenant tables with foreign keys: 139 to 154 ms warm (application role), 106 to 108 ms (control
       role). Left: default privileges are still judged by `ZN-H524`'s refused
       list, not by the own set; the rest is under decisions 7.1 "What it does not close".
    4. A keyset page under a nullable first term costs its depth: the sales order list (`-ordered_at`, then
       `number`) 511,000 rows deep read 513,772 buffers in 248 ms; one statement scanning the dated range and
       the null group apart read 72 buffers in 0.19 ms. The same split serves a deep page inside a large tie
       group of a mixed order (10,194 buffers, 28 ms, 35,000 rows into a 50,000-row group). Design merged (#134;
       decisions 3 "Keyset pages split by runs"); done, merged (#137; decisions 3, *As built*): zn-sql
       `keyset::split` and the chain of materialized parts, zn-engine `Model::held` (`registry/held.rs`), zn-server
       `ZN_KEYSET_SPLIT_BRANCHES` (9, 1 to 61) and the split of a continued search page; measured 250,000 rows deep
       among the dates 251,840 buffers and 252 ms nested against 63 and 0.61 ms split, 35,000 rows into a tie group
       35,229 and 22 ms against 59 and 0.44 ms.
    5. P1, from the review of #134: while a field is made optional, an old instance still reads it as never null,
       so its pages of a `NULLS LAST` order (and its counts) skip the rows that turned null meanwhile, a silent
       drop against rule 18, with or without the split. Recommended fix (decisions 3 "Keyset pages split by
       runs", *A field made optional during a rolling deploy*, option a): the install run records the column as
       nullable, every instance reads that set at start and on a jittered refresh like the holds refresh, the
       view is used only on a leased scanner and only while its age plus the scanner's wait and timeout fits the
       run's wait `G`, every other path treating every required sortable field as nullable (fail closed: speed,
       never rows), and the run waits
       `G` (a few tens of seconds) from its record's commit before it drops `NOT NULL`; the first framework
       release with it refuses to relax a sortable field in the same deploy. Design note, then build.
       Done, merged (#141; decisions 3, *As built, a field made optional during a rolling deploy*): control tables `zn_relaxed_column` and `zn_relaxed_mark` (`install-0007-relaxed`, the control
       role's read `server-0005-relaxed-reads`); the run records every `DropNotNull` column and waits
       the larger of `ZN_RELAX_WAIT_MS` (30 s) and the stored G on the database's clock unless `--contract`
       (`ZN-M163`), refuses a relax after a framework without the view or beside one of its connected servers
       (`ZN-M162`), and writes the mark with its G in its finish statement (a run with nothing to do only when
       it changed); every server reads the view and the mark at start and every `ZN_RELAXED_REFRESH_MS` (2 s,
       one statement), keys on required fields fail closed, and `Db::read_trusting` sends the trusted page
       only on a leased scanner, carrying the database's instant (the read's transaction start plus the lesser
       of its G and the stored G, less the range statement timeout and 1 s), which `zn_relaxed_guard` checks
       when the statement starts (refused: the closed page at once); metrics `zn_relaxed_*`; `ZN-H535` to
       `ZN-H538`.
    P2 queued in order: the time zone cache (`zones.rs`) holds 1,024 of Postgres's 1,198 names and caches unknown
    ones, so once full every request for an uncached zone reads `pg_timezone_names` (40 ms, measured): read the
    whole view once per quarter hour (done, merged (#135); decisions 7.1 "Time zone table": one statement per
    quarter hour, an unknown name sends nothing; follow-up: the 40 ms read off the pipelined point lane once a
    tenant-less scanner lease exists); the install run records its finished tenants every page (item 25 P2,
    checked again in the code); a statement budget for a job round over N tenants; the effect key's tenant id
    hashed; a CPU deadline on `compile()`; every start reads all tenant ids (100,000: 21.8 ms, 589 KB) and a
    held tenant costs three round trips (100,000 held: about 57 s under the migration lock); a create's
    independent link and scope checks in one wave (23 statements in 22 round trips today, rule 17); the CI test
    step split into build and run with its own timeout; the guard's `git grep` checks self-tested with a
    failing `git` (done, merged (#132)); `modules/data_check.ts` linear lookups and a read size limit; the escalation check counting
    owned functions, types and operators; the role checks also on the session probe; control_table() revokes
    from the app role too (a default UPDATE/DELETE to the app role lands on later control tables until the next
    start's H434; rev130b on #130); AUDIT-1; the keyset split's large shallow pages (#137 review: a page of
    10,000 rows 100 rows in costs 37 ms split against 17 ms nested, the outer sort of the page and the count
    over a part; measure a page-size or depth-aware choice, or the outer order dropped when one part fills the
    page); the pool role's ownership, `CREATE` and `TRIGGER` checks (`db.rs`, `ZN-H435`, `ZN-H523`) and the
    across role's (`across.rs`, `ZN-H497`) leave out the system schemas by oid as the own sets do since the
    review of #138, not by name (decisions 7.1 "What it does not close"). The rest P3 (the private notes keep
    every report).

## Next 28: Filestore

28. **Filestore** (owner's brief for the platform milestone, 2026-12-20: drivers for local disk and S3-compatible
    services, content-addressed and deduplicated, streamed, size limits as settings, one access path, garbage
    collected, backed up with the database; and the file safety notes). Design written in decisions 7.8, by the
    lead under autopilot: a new crate `zn-files`; blobs content-addressed per tenant (never across tenants:
    duplicates show and would confirm another tenant's files); file fields become `bigint` references to
    `zn_file` (a contract change, alone); uploads stream through the server into a spool file with hashing on
    the fly, 1 round trip for a known blob and 2 for a new one; downloads only on a separate files origin
    through MAC-signed links minted by record reads, 1 statement each; checks, scanning and previews in effect
    jobs and an isolated worker, a blob `pending` until `clean`; mark-and-sweep collection with a delete delay
    at least the backup retention; our own SigV4 signing on aws-lc-rs (rejected `object_store`, `rusty-s3` the
    fallback); codes `ZN-F230`-`F249` reserved. Build next, one pull request each: (1) egress streaming, (2) file
    fields as references with `files-0001-tables`, (3) `zn-files` with the local driver and the upload route,
    (4) the files origin and links, (5) the S3 driver, (6) checks and the scanner, (7) sanitising, (8) collection
    and purge with `zn files verify` and `reconcile`, (9) previews, (10) encryption at rest after its security
    review, (11) the operator guide. Measured for the design: SHA-256 at 0.95 to 1.83 GB/s, a 100 MiB spool
    with `fsync` 0.5 s, the commit transaction 2.85 ms, a collection page of 1,000 files 13 ms (scratch
    database dropped).
    - Step 1, egress streaming (decisions 7.8 "Egress streaming", As built): `BodySource` and
      `Request::body_from` (a request body read as it is sent, its length checked, `ZN-G828`),
      `Egress::stream` and `Streamed` (a body by chunk in one `stream_window` of the body budget, each
      chunk under the read timeout, `Limits::exact_length`, `ZN-G829`), the slots and window given back
      on end, failure or drop. Tests: 100 MiB each way through a 1 MiB budget with resident memory
      measured (under 1.2 MiB of growth), a stalled chunk and a stalled upload past the read timeout, a
      moving upload longer than it, responses longer and shorter than their length, sources that lie
      about theirs, a dropped stream giving everything back; each guard shown to fail its test when
      removed. Also in it: the design's wording on the stale-upload purge pass and the SigV4 exception
      with its fallback trigger. From its review: no wait on the body budget while a window of it is
      held (a source body's window reserved before the connection, given back once the body is sent;
      `stream_window` at most half the tenant share), a source failing after the head fails the stream
      with `ZN-G828`, the connection closed at the total deadline even when the stream is not read,
      `Streamed` is `Send`; tests for four uploads at once through a 1 MiB share (streamed and whole),
      the half-share window, an early answer whose body stalls or fails, HEAD, 204 and 304 streams
      without a window, a followed redirect, and an unread stream; the stall tests assert their code
      only, never a time ceiling. Open: a bench for the `SourceBody` and `Chunks` path, its instruction
      baseline measured where valgrind is installed (never a null baseline).
    - Step 2, file fields as references (decisions 7.8 "A file field is a reference", As built; the
      contract change, alone): `files-0001-tables` (`zn_blob`, `zn_file`, `zn_file_derived`,
      `zn_blob_trash`; zn-sql's `files`, listed by zn-install), the planner's `bigint` column
      `<field>__file` with its composite key to `zn_file` and its index, the empty `jsonb` handle of an
      installed file field retired in place for the reference (nothing rewritten, a second plan empty),
      releases an older framework recorded planned again as they were (`PlanInput::older_files`), and the
      read shape (a file join per file field in the screen's one statement, `previews` empty, no `link`
      yet). Tests: planner fixtures and upgrades (an optional handle made required in the move refused with
      `ZN-M020`), the move live on Postgres 18 (filenode unchanged), RLS and the composite keys across two
      tenants, the executor moving a recorded handle once and finishing an older expanding release, the read
      with statement counts unchanged, a file on an unreadable record answering like a missing one (rule
      19); the upgrade from main's `zn` to this
      one with data, then a second run that changes nothing (RO2, in the PR). Merged (#162).
    - Step 3, `zn-files` with the local driver and the upload route (issue #175; decisions 7.8 "As built, step
      3"): settings `ZN_FILES_*` with ranges and cross checks (`ZN-F245`), the `Driver` interface and the local
      driver (hard link from the spool, same filesystem checked), the private spool, uploads hashed as they are
      written under a pace (minimum rate, total time) and per-tenant rates, upload slots and spool bytes on
      `zn-fair`, sniffing, the extension and `mime` checks, the name rules after NFC, the commit in
      `zn_sql::files::blobs` (1 round trip and 4 statements for known bytes, 2 and 8 for new ones), `POST /api/v1/files` without a
      request slot, metrics (`zn_files_*`). Tests: unit tests per module, `tests/commit.rs` on Postgres 18,
      zn-server `tests/files.rs` (every limit at its edge, a 32 MiB upload streamed a few chunks behind the
      body, one answer for every unwritable target, held and suspended tenants) and the two budgets in
      `roundtrips.rs`. Not in it: the check job (step 6) and the attach guard (step 3b, issue #496, its own pull
      request). Merged (#435).
    - Step 3b, the attach guard (issue #496; decisions 7.8 "As built, step 3b"; branch
      `feat/files-attach-guard`): a record create or update may set a `file` field to a file id the caller
      uploaded for that model and field within `ZN_FILES_UNUSED_GRACE_S`, or keep the one the record holds;
      anything else is `422 ZN-F246` at the field. One `zn_guard` statement (`Tx::guard`) sent together with the
      write's first statement: one statement more, no round trip more. Merged (#550).

## Next 29: API keys, session control and password rules

29. **API keys, session control and password rules** (backend milestone, "HTTP API with login and sessions").
    Design merged (#140; decisions 7.9; codes `ZN-A600`-`ZN-A629` reserved in docs/error-codes.md). Build PRs in
    order, each with its codes, settings (into docs/structure.md section 7 as each lands), statement budgets in
    `roundtrips.rs` and rule 19 tests:
    1. Password strength (context words, runs) and the offline breached list: a sharded 3-wise binary fuse
       filter, 16-bit fingerprints over SHA-1, read from disk with positional reads per check (measured 18.09
       bits per entry, 0.0022 % false positives, 5.73 us for the 3 reads in a Python model with a warm cache),
       the body verified once per file identity, `ZN_BREACHED_FILE` (no default, `off` on purpose), `zn passwords
       build|check`, the sign-in mark, zn-auth in aws-lc-rs's `deny.toml` wrappers for SHA-1 and `ct_eq` (no new
       crate). Merged (#403); the choices it settled are in decisions 7.9
       "As built, PR 1" (the session column `auth-0004-session-breached`, so the later migration ids move up by
       one); `zn passwords build|check` in zn-cli (`passwords.rs`); route and sign-in tests in
       `crates/zn-server/tests/passwords.rs`.
    2. `zn passwords fetch` through zn-egress, bounded and resumable.
    3. A user's own sessions: the session handle migration (expand), list, end one, end the others, the
       `zn_auth_tenant` end mark joined into the session read and touch.
    4. The zn-engine contract: `RoleSet` narrowing checked in `Model::allows` and `rules_at`, so filter paths,
       sorts, refs and `follow` honour it too, with the subset property test over all of them; made alone and
       announced; the compile bench baselines updated.
    5. After AUDIT-1 slice 2: the administrator session routes (a user, the tenant) and `zn tenant
       end-sessions`, with audit records.
    6. After 4 and 5: API keys (table, create, list, rotate, revoke, the key start of the principal read, the
       cache's key space, the per-key limiter, the credential-route refusal, the guard's key shape, the key
       carried on enqueued jobs and reloaded at the claim, `jobs-0006-run-as-key`, announced as a shared
       contract).

## Next 30: Tenant lifecycle and feature flags

30. **Tenant lifecycle and feature flags** (backend milestone, multi-tenancy; owner 2026-11-20). Design written in
    decisions 7.10 by the lead under autopilot; codes `ZN-H600`-`ZN-H629` reserved in docs/error-codes.md. Lifecycle:
    five states in `zn_tenant.status` (`trial`, `active`, `suspended`, `closed`, `deleting`), moved only by `zn tenant` (on the operator connection) and `zn maintain` through the writer `zn_tenant_move`,
    which runs the compare-and-set and appends the control audit record in one statement; 7.1's view of suspended
    tenants widens into a view of tenant states (zero statements per request, one per refresh, trials ending to the
    second in memory); every refused state answers like an unknown host on every channel; close keeps everything for
    a grace period (`ZN_TENANT_GRACE_DAYS`, 30) and reopen restores the state it was closed from; final deletion in
    zn-install run by `zn maintain` through zn-sql functions: secrets deleted first in pages, the keys in the last page's transaction, every tenant table and leaf partition emptied by keyset
    pages in replica mode (foreign key checks off, row-level security on), store objects deleted by tenant prefix,
    one proof statement over every tenant table plus an empty prefix, then in the proof's transaction (the purge
    holding the tenant's advisory key exclusively, install transactions taking it shared, listings skipping
    `deleting`) the sync row, the tenant row and the
    `tenant.deleted` record together; abandoned trials closed after `ZN_TENANT_TRIAL_CLOSE_DAYS` (60, 0 never); a replay of shipped deletion lines after a restore. The control audit record (`zn_control_audit`, the
    7.7 chain with tenant id 0) settles 7.7's follow-up. Flags: declared by the framework and by modules in their
    manifest (a contract change first), control tables `zn_feature`, `zn_feature_tenant` and a change log
    `zn_feature_change` read like host changes (`zn_flag` already holds the database's switches); off, on, or a rollout to named tenants and a share by a stable bucket `mix(fnv1a(flag) ^ tenant)`;
    in logic parameters and `/auth/me` from memory, never in constraints, install runs seeing declared defaults;
    retired at the contract step and cleaned up after `ZN_FLAG_RETIRED_DAYS`. Writers (2026-12-22, system review of 2026-12-21, S1 and S3): appends and moves are writer definers owned by
    the audit role in their own reviewed list `ddl::WRITERS` (not 7.1's cross-tenant `ddl::DEFINERS`), with their
    own start check (`ZN-H665`, `ZN-H666`) and newer-release allowance, `SqlType` gaining `bytea` and `bytea[]`;
    the server's control role keeps `SELECT` (plus the change logs' `UPDATE` and `DELETE` for retention and
    `zn_secret_check`'s `INSERT`) and a new operator role (`ZN_OPERATOR_ROLE`, `ZN_OPERATOR_DATABASE_URL`, only
    in `zn`) writes, with only `SELECT` on `zn_tenant`: tenants are created and moved through the writers
    `zn_tenant_create` and `zn_tenant_move`, which write the state part of each record themselves
    (`ZN-H667`-`ZN-H669`); W0 pins the four writers' signatures and creating migration ids; `ZN-H520` tolerates
    the old write rights until the ledger holds the contract; expand with L1, contract with L3. Build next, one pull request each: (W0) the readers of
    writer definers, a release of its own that creates nothing; after AUDIT-1 (L0, a later release): (L1) the
    control audit record and the operator role's expand step, (L2) lifecycle readers and the
    rule 19 tests, (L3) the control role's contract and the lifecycle commands, a release after L2, (L4) final deletion (the filestore's step 3
    adds the store step), (L5) the flags contract change, (L6) flag tables, view, evaluation and `zn flag`, (L7)
    flags in logic and the client, (L8) retirement, cleanup and L2's contract. Measured for the design: a keyset
    deletion page of 1,000 rows 4.8 to 5.7 ms and flat, a page restarted at the tenant's first key growing to
    11.2 ms, foreign key checks making a referenced table's page 2.7 times slower, a proof over 302 tables 4 ms of
    execution (scratch database dropped); the bucket spread uniform by chi-square over 200,000 ids in three
    layouts.

## Next 31: Import and export

31. **Import and export** (backend milestone, core; owner's brief: one generic path through the one access path,
    CSV and XLSX with column matching, a dry run that reports every error, batches with limits as settings, undo,
    export of any list or selection, modules declaring only import hints, and the security bar: zip bombs, XXE,
    CSV formula injection, path traversal, each guard with a failing-without-it test). Design merged (#145;
    decisions 3.1, by the lead under autopilot, revised after the rev145 review); codes `ZN-H630`-`ZN-H659`
    reserved in docs/error-codes.md. The file is a filestore upload (`for=import`, decisions 7.8; a UTF-16 or
    single-byte CSV stays an octet-stream blob and only the import's file row records the text type) parsed only in an isolated worker
    (`zn-formats-worker`, memory, CPU and wall limits) under a per-kind lease of its own into a rows file of
    blocks, each with its own shared strings, every row bounded with its strings expanded, the whole file by
    its own `ZN_IMPORT_ROWS_FILE_BYTES` and streamed to the store as it is written. `zn.import_parse`,
    `zn.import` and `zn.export` are effect jobs running as the user, keyed by phase and a run counter, one page
    per run: the effect claim, which checks the mapping and mode against the reloaded user again; a perform that
    converts cells through the record API's own functions and resolves every reference of the page in one
    statement on a new job scanners' lane; a record through `Writer` with the ledger, keys and the cursor as one
    compare-and-set. A page refused as a whole halves inside the record under nested savepoints (at most 32,
    a fresh `Writer` per try, stopping at half the visit bound), reusing its resolution. The dry run rolls each page back to a savepoint and checks what crosses pages in
    `zn_import_seen`. Undo works from a ledger partitioned by the commit's start (one import in one partition,
    the window counted from it), compares against each record's last ledger entry, and keeps and lists changed
    records, waits for held ones and halves to find referenced ones. Export is a chain of parts, each one
    snapshot of at most `ZN_EXPORT_PART_S` on the job scanners' lane, its minimum size capped by a stated read
    rate (`ZN-H657` below it), stored as a multipart upload (or appended locally) with `sha2`'s serialized
    SHA-256 state and the XLSX writer's state carried in the record; CSV with formula escaping
    (header cells too) that an import reverses, XLSX with inline strings only. One import key per record, orphan
    keys swept. Own code for CSV, zip writing, XLSX and a bounded XML reader with no DTD code (three reasoned
    exceptions in the section 10 table; `quick-xml` the fallback, `calamine` rejected); `miniz_oxide` as 7.8
    decided. The planner indexes a target's display only where a hint or `index: true` declares it. Rule 17
    gaps recorded: pass 2's self references go op by op (beside Next 24.4). Build next, one pull request each:
    (1) the query model's update, `RETURNING old` and the `(id, version) IN` guard (contract change, alone,
    announced; merged (#476), decisions 3.1 "As built, step 1"), (2) import hints in the manifest (contract change, alone), (3) `zn-formats` with every security
    fixture, (4) zn-jobs' per-kind lease and the job scanners' lane, (5) declared display paths, measured quiet
    before and after in a committed test, (6) tables and statements, (7) the upload variant, routes, parse and
    profile (after 7.8 steps 3 and 4), (8) pages and the dry run, (9) the commit, (10) undo (after AUDIT-1 slice
    2), (11) export, (12) AI tools, (13) the operator guide. Measured for the design: python3's `csv` at 65 to 70
    MB/s; deflate ratios of real sheet parts 7.4 to 20 to 1 against 412 for a degenerate shared strings part
    (7.8's ratio limit of 100 holds); on Postgres 18.7 with 1,000,000 rows at load 3 to 6, display resolution of
    1,000 values 330 ms unindexed against 16 to 29 ms indexed, a 1,000-row insert 7.6 to 11.6 ms and 15.8 to 35
    ms with the display index, `RETURNING old` on 1,000 updates 38 to 57 ms (scratch database dropped).

## Next 32: Personal data in imports and exports

32. **Personal data in imports and exports** (rev145 review of the import and export design, 2026-12-21). An
    erasure of a record's personal data must also reach every copy the import path keeps: the ledger's `before`
    values (kept `ZN_IMPORT_UNDO_DAYS`), the rows file and the upload (kept while the import is) and the error
    file (kept `ZN_EXPORT_KEEP_S`). Design it with the privacy work: which copies an erasure rewrites, which it
    drops (an import whose rows file is dropped can no longer be dry-run again, only re-uploaded), and the test
    that a canary erased from a record is found in none of them. Ids burned by dry runs and halving are metered
    (`zn_import_ids_discarded_total`, decisions 3.1 "Halving") and need no action unless the metric says so.
    Designed 2026-12-22 with item 34 (decisions 7.11 "Copies an erasure reaches"): the ledger's `before` loses the
    erased fields' keys (an index `(tenant_id, record)` per partition finds the rows; undo was already safe, the
    erasure moves the record's version); the upload, the rows file and the error file of every import of a model in
    the person's graph are dropped (`ZN-H685` on a dry run again); the reached records' import keys are deleted;
    the canary test covers all of them. Built as 7.11's PV3, in whichever lands second of it and the imports.

## Next 33: P1 of the code review of 2026-12-21

33. Read-only code review of main 71d14c1 and 7be341e by six area agents, re-checking the 2026-12-20 and 2026-12-19b
    items; the lead checked the top findings in the code before ranking them.
    - P1 (a): `packages/sdk/src/purity.ts` `visitScoped` visits every child of a function-like node but its body after
      pushing the parameter scope, a computed property name included, which JavaScript evaluates outside. A method
      `[x](x)` then resolves the key's `x` to the parameter. Fix: visit what is evaluated outside (computed names,
      decorators, heritage) before the push; tests per method kind.
      Done, merged (#149): `readOutside` reads a scoped node's computed name and decorators before the function's
      scopes open (a class expression's decorators before its own name's), so the walk skips them inside; tests
      per method kind, decorators, a default beside a key and an allowed key. Heritage and class member keys stay
      in the class name's scope, as JavaScript reads them (the name in its dead zone); a parameter's decorator never
      parses (`ZN-M173`, pinned by a test).
    - P1 (b): `crates/zn-install/src/apply.rs` `admit` reads `older_servers_connected` once; `relax` records, waits on
      the database's clock and returns with no second count, so a pod of the release before the view that starts
      during the wait pages over the column as never null. Fix: count again after the wait, refuse with `ZN-M162`;
      with a stop test between forgetting the relaxed columns and the phase write, the trust bound counted as 3.2
      refresh intervals with a warning when trust falls below it, related-list and group pages counted as closed,
      and the pooler rule for the install's control connection written down. Done, merged (#151).
    - P1 (c): the across role's start check reports any `SECURITY DEFINER` function outside the system schemas that
      the across role does not own and has not reviewed, and its allowance for a newer release covers only
      across-owned ones. 7.10's `zn_control_audit_append` (and 7.7's writer) are owned by the audit role. Fix in
      the design before either is built: a second reviewed list of writer definers with its own start check, the
      readers widened one release ahead; with it, the server's control role reads its tables only (today it may
      `UPDATE zn_tenant`, so a leaked server credential could move a tenant's state with no record).
    - P1 (d): AUDIT-1 (decisions 7.7 slice 2), open across four reviews: `zn secret` and `zn tenant token
      --reset-password` write no audit record.
    - P1 (e): W0 (decisions 7.7 "As built (W0)"), merged (#153): the reviewed list `ddl::WRITERS` with each
      writer's holders (`Holder::App`, `Operator`, `Owner`), `Function::writer`, and the audit role's start check
      (`zn_sql::audit_role`, `ZN-H665` for its properties, rights, system grants and members read through
      `pg_auth_members`, `ZN-H666` for a writer not in place), `ZN_AUDIT_ROLE`; it creates nothing. The control
      ledger is read once for the newer-release allowance. Open: L1's rollout needs the release before it to name
      `ZN_OPERATOR_ROLE`, else operator grants answer `ZN-H666`.
    - P2 queue: a statement budget for a job round over many tenants; `compile()` without a CPU deadline; the effect
      key carrying the raw tenant id; `existing` read per compute group and per constraint; a gate for a registered
      code raised nowhere; the CI test step split into build and run with its own timeout; older servers found by
      `application_name` behind a transaction pooler; the escalation check counting types, domains and operators the
      application role owns; the tenant policy recognised by name only; the keyset split's pasted filter counted once
      against the node limit; the time zone table read ahead of each quarter hour. Open on branch
      `ci/review-gates` (#150): the gate for a registered code raised nowhere (`check_unraised_codes`), the CI test step
      split into build and run, the scan cron moved off peak with its age in RO4, and a gate that a status item
      saying merged, done or landed names its pull request (`check_status_numbers`; eight items fixed with it).
      TypeScript review items (cr5-ts), merged (#156): `modules/data_check.ts` takes `logic.file`
      only as the SDK's `LOGIC_FILE` (`dist/logic.js`, now exported from `@znova/sdk`), the same rule as `zn check`
      and the manifest validator (a symlinked folder inside dist/ was followed, since O_NOFOLLOW guards only the last
      component, and a NUL in the name crashed the checker), refuses a symbolic link as a module folder under
      modules/, and the compute check's call-only message says another name for a function is refused too and to
      call it by its own name, inside an arrow for a callback (still failing closed). The test suite time is its own
      item, below.
    - Fixed in the filing change: stale status rows (zone single flight, rule 20 job metrics, role allowlists),
      the `ZN-H435` row and the startup range, `ZN-J724` and `ZN-J725` marked not emitted yet, the `ZN-E314` comment,
      `ZN_BENCH_JOBS` in the Commands block.
    - TypeScript test suite time (cr5-ts item 2), merged (#161). Measured before changing anything: the 286
      `build()` and `buildMany()` calls of a full `pnpm test`, logged with a hash of their inputs (module folder,
      sibling folders, options), build no input twice outside `stamp.test.ts`, whose repeats are the cache hits
      it tests, so a fixture shared in a `before` hook saves nothing. Each build costs about 2 s fixed (the parser
      about 0.9 s, the sandbox about 1.3 s), and Node ran one test file at a time on 2 cores
      (`availableParallelism() - 1`). `pnpm test` now runs `max(2, cores - 1)` files at once; no test changed (no override in
      the script: for another count run `node --test --test-concurrency=N` with the same globs). CI's 4-core runner
      already ran 3 files at once and still does, so CI time most likely does not change: the gain is local, on 2
      cores. Full suite, interleaved on the 2-core laptop under other agents' builds: before 646 s and
      617 s (load 5.4, 6.6), after 493 s and 486 s (load 6.9, 6.8), 334 passed each, about 22 % less. Files running
      side by side share nothing: every test writes only into its own `mkdtemp` folder (`withScratch`, the data
      checker's `findings`), builds pass their cache folder explicitly, no test opens a port, each file runs in
      its own process (its environment and globals stay its own), and the parser talks over stdio pipes; a full run at 2 files left no
      changed path in the worktree and no new fixed name in /tmp. What remains is the per-build fixed cost, an SDK
      change (one parser per test process, say), not queued.

## Next 34: Privacy tools

34. **Privacy tools** (owner's backend milestone, 2026-12-20; designed 2026-12-22 by the lead under autopilot,
    decisions 7.11). Modules declare, the core acts.
    - Declarations: the existing `pii` answer; `sensitive` (sealed at rest, equality only), `lookup` (a keyed
      equality hash), `erase` values, `person` models and `subject` answers on references (`anonymise`, `delete`,
      `retain` with a reason), model `retention`, `ai: true` on a personal field. `zn check` codes
      `ZN-E260`-`ZN-E269` (search and embeddings never name a sensitive field).
    - Encryption: a seal key per tenant and a lookup key per tenant and field in `zn_field_key`, wrapped by 7.6's
      master key; AES-256-GCM-SIV bound to tenant, model, record, field and key version (how the seal gets the record id
      goes to the owner: PV1a's id blocks are superseded by decisions 7.1, owner, 2026-12-29); HMAC-SHA256 cut to 16
      bytes for lookups on string, email, phone and url only; a bounded cache of keys with a time limit, never of
      values; seal rotation by paged compare-and-set; both hash columns made with the field, so a lookup rotation is
      driven by key rows through the cache, with no DDL; a field made sensitive takes two releases and drops its plain
      column hard after a verified seal step.
    - Every copy stores a sensitive value sealed or leaves it out (`zn_privacy::REACH` flags, a canary test).
    - Erasure: asked for under the `privacy.erase` right (account-wide administrators only), `ai: never`, checked
      again at the apply's start, then run to its end as the framework; plan pages through the
      foreign key indexes into `zn_privacy_item`, apply pages of a fixed statement count; every copy listed in
      `zn_privacy::REACH` with a test for new tables; erasure lines shipped for replay after a restore.
    - Retention: `zn maintain` on the owner connection, paged and paced, one audit record per run, tenant and model.
    - Measured on Postgres 18.7, 1,000,000 rows over 10 tenants (scratch database dropped): hash index 47 MB built
      in 2.7 s against 56 MB and 4.0 s plain; equality lookup 0.058 ms against 0.042 ms; anonymising 1,000 records
      73 to 180 ms; rewriting 1,000 ledger `before` values 13 to 15 ms.
    - PV0 built, merged (#389) (decisions 7.11 "As built, PV0"): `sensitive`, `lookup`, `erase`, `ai` and `subject` on fields,
      `person` and `retention` on models, in `zn_engine::manifest`, `spec/manifest.schema.json` and the SDK
      (`.pii({ sensitive, lookup, erase, ai })`, `.subject(...)`, `person`, `retention`); the registry's person
      graph (`Registry::erasures`, each with its walk order and delete order); `zn check` E260 to E269 with a test
      per code (`crates/zn-engine/tests/privacy.rs`), the SDK refusing the same with the code named
      (`packages/sdk/test/privacy.test.ts`); the spec examples declare each key. No storage or route. After the
      review: a cascade ref follows its target (`anonymise` and `retain` refused on it), every ref into a reached
      model answers, retain over anonymise over delete per record, check constraints proven to hold for the erase
      values, the graph work linear (Kahn's order, Tarjan's cycles, a 10,000-model test counting steps; graph
      shapes in `crates/zn-engine/tests/privacy_graph.rs`), the analytics projection without sensitive fields,
      retention periods up to 1,000,000 days. After the re-review: a cycle of cascades is one node of the delete
      order, so a model it deletes with waits for the whole cycle.
    - Build: PV0 the manifest contract; PV1a (id blocks) is superseded by decisions 7.1 (owner, 2026-12-29); PV1 field
      encryption (strongest model's review before merge); PV2 erasure; PV3 the import and export copies (item 32); PV4
      retention; PV5 backups and the operations guide. The AI mask lands with the AI path.

## Next 35: Discussion capabilities and mail

35. Design of the owner's brief of 2026-12-22 (decisions 7.12): the framework gives field tracking into history,
    mail transport in and out with deliverability, notification delivery, mentions resolution and the `followable`
    capability; the `mail` module on the SDK holds the message, follower, activity and activity type models.
    - Decided: history in the framework table `zn_history`, written by a data-modifying CTE inside the update
      statement itself (0 more statements, measured about 19 microseconds per changed record on a 1,000-record run,
      none measurable on one record); the `anchor` field kind (any record with a timeline, readable only with its
      target) and the `rich` field kind (a document tree, never HTML); one `messaging` declaration read by the
      framework like the principal; notices fanned out by a job into `zn_inbox`, the feed the client reads until
      the change log and realtime exist; `ReadableBy`, one statement for which users can read a record; mentions
      of users who cannot read deliver nothing and are listed back to the poster; transport in `zn-mail` with our
      own MIME writer and DKIM through zn-secret; bounces, complaints and suppression checked in the claim.
    - Build order: (1) contracts, alone and announced; (2) history; (3) `ReadableBy`, anchor read rule, rich
      check; (4) notices, inbox, mentions; (5) `modules/mail`; (6) mail out (mail N1 included); (7)
      deliverability and the SPF and DMARC guide; (8) mail in, after the isolated worker of 3.1 and the
      filestore's uploads.
    - Prerequisite: the AI contract's `untrusted` field flag (`ZN-E251`); the contract PR adds it if the AI
      contract has not.
    - From the review of #154 (lead's decisions, 2026-12-22): `rich` replaces `rich_text` (stored values converted
      by the html5ever converter in `zn-sanitize`, 7.8 edited); a sensitive tracked field records only "changed";
      erasure puts the erase marker in history; every table of the design in `zn_privacy::REACH` (7.12 section 17),
      mail addresses found by a keyed hash, suppressions keep the hash; no rendered message is stored, mail is
      rendered at send time, per recipient for notifications; the internal right is a second predicate of
      `ReadableBy`; an anchor holder has no timeline (`ZN-E354`); framework lines need no required field without a
      default (`ZN-E355`); MAC keys rotated with overlap; the one-click unsubscribe route; retention and
      housekeeping for every mail table; timeline pages read a doubling time window so partitions are pruned.
    - Measured for the review (Postgres 18.7, scratch database dropped): the timeline index costs about 2,000
      buffers and 96 KB of WAL per 1,000 changed records; writing the same values again adds no history; an import
      page's history 361 KB of WAL instead of 469 KB with the ledger named; a sparse record's page at 121 monthly
      partitions 28 buffers and 0.26 to 0.31 ms with a 12-month window against 260 buffers and 3 to 6 ms without.

## Next 36: Screen parts, load priority and speed items

36. **Screen parts, load priority and speed items** (owner approved 2026-12-21, confirmed 2026-12-22; speed items
    2026-12-22; design merged 2026-12-22 (#159), decisions 4.1). Nothing built yet.
    - Screen parts: a view type per part kind (`<insights-view>`, `<preview-view>`, `<assistant-view>`, module part
      kinds such as the discussion capability's `mail:timeline` and `mail:activities`, decisions 4.2 part 11.4), patchable, access on the server; the main
      view's `<parts>` names what opens; each user's layout on top in `base:user_preference.panes` through a layout
      store contract; a phone opens the main view only.
    - Load priority: the main view's read and chunk start together from the screen index; every part loads only
      when shown, after the main view's first render, as its own request and chunk; no hover prefetch.
    - Insights: `POST .../insights/{view}`, one statement for every card, after the list, a client cache of
      `ZN_INSIGHTS_CACHE_S` (5 s), aggregate slots through `zn-fair`, a timeout; summary tables only where measured,
      read only when the caller's scope fits their dimensions.
    - Pager: the record pager prefetches only the neighbours it lacks (one read by ids); lists and lines page by
      keyset (lines 40 per page); editing paged lines needs the `children` delta through the parent (contract first).
    - Live updates: designed on the change log, relay and socket plans; a refresh on tab return until then.
    - Elsewhere: delivery (8 "Client delivery"), the index shape finding `ZN-E376` (5 *Filter then order*: today's
      planner does not build the composite; recommended planner change recorded, not decided), CI module selection
      and sharding (9), cargo-nextest a candidate (10). Optimistic saves deferred (decisions 11).
    - Build: (1) the `children` delta with `ZN-H734`; (2) the insights read with its manifest contract and the
      date-bucket aggregate; (3) the part view types in the manifest and `zn check`; (4) the client parts, order,
      pager, cache and `zn ui` counts; (5) `ZN-E376`; (6) summary tables when measured; (7) live updates with the
      change log; CI module selection with the first application module, sharding when measured.

## Next 37: Automations

37. **Automations** (owner's backend milestone, 2026-12-20; designed 2026-12-22 by the lead under autopilot, decisions
    7.14; design merged (#157)). Core runs triggers through the one access path; rules hold no-code automations; a developer marks a method
    with one declaration. Numbered 37 to leave 35 and 36 to discussion (#154) and data protection (7.13), written at the same time.
    - Triggers: create, update of named fields, delete, action, schedule (rules), manual (rules), and `target` (a
      module method offered to rules). Module triggers choose `commit` (in the write's transaction, two-round-trip
      shape, depth `ZN_AUTOMATION_COMMIT_DEPTH`) or `after` (the default); rules always run after the commit.
    - Change detection: Postgres 18's `old.`/`new.` booleans in the write's `RETURNING` and a guarded event insert in
      the same statement, no read before the write and no rule cache. Measured on Postgres 18.7 (temporary tables,
      100,000 records, 20,000 watch rows, no database left behind): about 0.5 microseconds per written record without
      a watcher and 2 with one; actions gain 1 statement (the guarded action event); one event per page of ids.
    - Rights: a rule runs as `caller` (the human at the start of the chain, with the chain's API key and company
      narrowing; no human, no caller run) or a named role (the causing user's company set), never as its author;
      `automation.manage` for account-wide administrators; AI may propose caller rules (`confirm`), never role rules;
      the strictest `ai` of every fired step governs an AI write.
    - Runs: `zn.auto.dispatch` then `zn.auto.run` pages of `ZN_AUTOMATION_PAGE`, retries with the queue's jitter, a
      failing page split per record, the run log `zn_automation_run`, auto-pause after `ZN_AUTOMATION_PAUSE_AFTER`
      failures, loop stop at a repeat in the event's chain, depth `ZN_AUTOMATION_CHAIN_DEPTH`, backpressure at
      `ZN_AUTOMATION_QUEUED_PER_TENANT`.
    - Flag `zn.automations` gates rules and orders the first deploy; module work waits on refused tenants.
    - Build: AU0 the manifest contract (`on` section, `ZN-E390`-`ZN-E395`); AU1 event capture; AU2 commit triggers
      (after C4d); AU3 after triggers and the run log; AU4 rules, routes, validator, audit, flag; AU5 schedule rules
      and `wait`; AU6 notify, mail and webhook steps (after 7.12 and the call kinds); AU7 the AI path's modes.

## Next 38: Data protection

38. **Data protection** (owner's item, 2026-12-20; designed 2026-12-22 by the lead under autopilot, decisions 7.13;
    design merged (#158)).
    - Trash: opt-in per model (`trash: { days, min? }`, a tenant period between `min` and `ZN_TRASH_DAYS_MAX`);
      `deleted_at` and `trash_id` on the row, every declared index partial on `deleted_at IS NULL`, the key and the
      reference indexes whole (foreign key checks query them without the term); the compiler adds the live term
      in its one alias function, and the policy hides trashed rows unless `zn.trash` is set for the transaction.
      Unique values are freed by the trash and checked again on restore (`ZN-H416`); import keys stay bound.
    - References: cascades trashed in the same batch, `set null` references kept and read as hidden, a live
      `restrict` referrer refuses the trash (`ZN-H417`), a trashed one blocks a hard delete (`ZN-H742`) and its
      target's purge; restores refused while a parent or required target is in the trash (`ZN-H741`). Hidden
      targets sort and group as null first (DP1). Files stay referenced until the purge; history and anchored
      records stay until the purge's delete enqueues 7.12's sweeps. Erasure reads the trash and deletes for good.
    - Batches: `zn_trash`, one per request; `POST /api/v1/trash/{batch}/restore` is the Undo toast (one HTTP round
      trip, two database round trips, the restored rows in the answer). The purge is a delayed job per tenant and
      day of purge times, paged, paced, held with the tenant, halving pages a reference refuses.
    - Revert: `POST .../records/{id}/revert` to the values just after a history row, tracked fields only, through
      the write path as the caller; refused with `ZN-H743`, `ZN-H744` (erased or unknown value), `ZN-H411` (target
      gone), `ZN-H745`.
    - Point-in-time recovery: WAL archiving and base backups in the operations guide; `zn maintain restored` bumps
      the restore epoch, moves identity sequences past the lost timeline by `ZN_RESTORE_ID_GAP`, ends every session
      through the session epoch and replays the security revocation lines `zn maintain` ships; 7.8's rule keeps
      the store consistent; the restore drill (RO7) measures recovery time and point.
    - Measured on Postgres 18.7, 1,000,000 rows with 10 % deleted (scratch database dropped): partial indexes read
      what moved-out rows read (83 buffers for a list page, 64 for its capped count); whole indexes with a filter
      read 92 and 719 (the count loses its index-only scan) and keep trashed unique values; delete and restore of
      one record 3.8 to 5.7 ms in every shape; the revert read over a record with 10,000 later history rows 310
      buffers, 4.3 to 6.9 ms.
    - Build: DP0 operations guide (backup and recovery for what exists; built, drill proved on Postgres 18 with an
      encrypted, HMAC-checked archive), DP1 hidden targets sort and group as null, DP2 the manifest contract, DP3
      storage and hiding with the canary suite, DP4 trash and restore, DP5 the purge and tenant periods, DP6 revert
      (after 7.12's history), DP7 `zn maintain restored` and the first drill.

## Next 39: Webhooks

39. **Webhooks** (owner's backend milestone, 2026-12-20, issue #236; designed 2026-12-23 by the lead under autopilot,
    decisions 7.15). Outgoing only; incoming webhooks get their own design issue.
    - Endpoints: `zn_webhook_endpoint` in a new crate `zn-webhook`, an https URL as a public egress destination (no
      redirect followed), an optional auth secret bound to its origin, `personal` to allow personal fields, `batch`,
      states active, paused and disabled; `webhook.manage` for account-wide administrators; create, update and
      rotation `ai: never`; every admin action audited; the flag `zn.webhooks`.
    - Subscriptions are 7.14 rules with a `webhook` step naming the endpoint, so the event, filter and principal are
      the rule's (caller or a named role, never the endpoint's creator); 7.14's webhook step was changed to match.
    - Signing: a secret per endpoint stored through 7.6 and shown once, opened only in egress (`HeaderValue::signed`),
      HMAC-SHA256 over id, timestamp and body per attempt, two signatures during a rotation's overlap; a vector file
      and a receiver kit (`zn webhook sign|verify`, `verifyWebhook`).
    - Delivery: bodies built once by the rule's run and stored in `zn_webhook_delivery` (partitioned monthly, body
      cleared when delivered, the records each body was read from in `zn_webhook_reach` for erasure); one
      `zn.hook.send` job per endpoint by a generation key, one claim statement taking the endpoint's due units,
      the outcome judged on the answer's head (a slow or large 2xx is delivered), equal-jitter retries over 10 to
      20 hours, give-up and body keep, at least once and unordered with a stable `uuidv7` id; an endpoint breaker
      in its row and auto-disable after both a failure count and a time; webhook slots within a tenant's effect
      slots; queued bodies per tenant bounded with backpressure on the runs, nothing lost; a deleted endpoint
      stays a tombstone and a paged job cancels its deliveries.
    - Log and replay: deliveries and attempts by keyset, never a body; replay of a dead delivery with the same id;
      bulk replay as a paged job; ping.
    - Budgets: a write 0 statements more, a run 1 statement and 0 round trips more, a send job 19 statements in 12
      round trips for 1 to 8 deliveries, at most one ready send job per endpoint through a burst.
    - Reviewed as rev392 (3 must, 7 should, 1 nit) and rev392b (2 must, 3 should, 2 nit), all folded in: a
      producer wakes a sleeping send job and takes the endpoint row's lock in its counter update; queued bytes per
      tenant with a half share per endpoint; a reach cap per delivery. Signed modules carry no webhook need.
    - Build: WH0 signing in egress (after #219 and #220); WH1 endpoints; WH2 delivery; WH3 log, replay and erasure;
      WH4 receiver kit; then 7.14's AU6 builds the step (after WH2, AU3 and AU4). Issues: WH0 #394, WH1 #395,
      WH2 #397, WH3 #398, WH4 #396.

## Next 40: Signed modules and declared capabilities

40. **Signed modules and declared capabilities** (owner's backend milestone, 2026-12-20, item 7; issue #232; designed
    2026-12-23 by the lead under autopilot, decisions 7.16; merged (#390)). Numbered 40 to leave 39 to webhooks
    (decisions 7.15), written at the same time.
    - Signed: zn-build writes `dist/contents` (SHA-256 and size of every module file, sources included; links and
      special files refused); a `signatures` file at the folder's root holds hybrid `ed25519+ml-dsa-65` signatures
      (both halves must verify; aws-lc-rs, already built, through a new wrapper crate `zn-sign`); the trust file
      `ZN_TRUST_FILE` per installation lists keys with a module scope and an engine tier, and revocations.
    - Verified: `zn_install::source::load_path` verifies every module before anything else reads it, hashing each file
      as it reads it, refusing an extra file,
      checking the signed name against the manifest, keeping no path after the load (`Unverified` for check and test);
      `revoked-contents` blocks one release; `ZN_MODULE_TRUST=dev` only on a database flagged `dev`. The release
      records contents digests, key ids and the trust file's digest; an audit record per installed module.
    - Needs: `defineModule({ needs })` declares egress origins, operator endpoints and tenant-listed origins, secrets,
      AI, personal and sensitive data, files, mail, jobs, analytics, browser code (`web/`, view scripts, patches) and inbound definitions (`inhooks`, 7.18);
      `zn_engine::needs::derive` finds every use in the manifest, `zn check` refuses an undeclared one
      (`ZN-E411`-`ZN-E420`) and warns on an unused one.
    - Enforced: one `Grant::allows` per boundary (install, op host checks, every egress hop, the secret open, logic
      reads, role runs; mail, AI, files, client and analytics as they land), `ZN-H806`, a test per boundary; `Grant`
      and egress's `Allow` are type-level, built only in `zn_engine::needs` (`GRANT_ALLOWED` scan).
    - Changes: a growth of needs waits for the operator's approval of the needs hash (`zn needs approve`), checked
      at every load in either direction, a narrowing withdrawing wider approvals; outward
      entries (public origins, AI) are off per tenant until an administrator with `modules.grant` consents; consent
      is a guard in the existing waves and claim selects, no statement more.
    - Build: SM0 the `needs` contract and checks; SM1 the contents list; SM2 `zn-sign` and the CLI; SM3 the verifying
      loader; SM4 operator approvals; SM5 `Grant` and the built boundaries; SM6 tenant consent; SM7 release signing
      (after the owner decides where the official key is held).

## Next 41: Sequences

41. **Sequences** (backend milestone, issue #240, background item 4; designed 2026-12-23 by the lead under autopilot,
    decisions 7.17; merged (#404)). Gap-aware numbering for records, per tenant and company.
    - Declaration: a `sequence` key on a stored `string` field: `kind` `gapless` (default) or `fast`, a `format`
      (literal text, `{year}`, `{yy}`, `{month}`, `{day}`, the counter `{n:W}` padded and never cut), `reset` never,
      year, month or day (shown in the format), up to 4 `scope` fields, a `date` field (a null one is filled with the
      tenant's today by the write that assigns the number, before the recomputes) or the tenant's today, `assign` at
      create or when an enum field reaches a value (gapless only), `start`. Periods follow the tenant's time zone
      (`zn_tenant_locale.tz`, decisions 7.20, PR #415; UTC until built). An extension may patch the format, never the
      series' meaning; no stored compute reads a number, directly or through any dependency path (`ZN-E439`).
    - Storage: `zn_sequence_counter` per (tenant, model, field, scope, period), tenant-led with FORCE RLS, never
      deleted, its key built only in SQL by one key builder. Gapless: one draw statement per transaction, in the wave
      that carries `COMMIT`, after every trigger level, recompute and record lock, taking every counter in full key
      order (no deadlock across sequences or series), foreign key parents locked before the counter when it rides,
      the audit head the one shared lock after it, a duplicate unique key the one accepted `40P01`; it rides in the
      write's own insert or update when that is the only numbered statement (0 statements more), else 1 statement;
      `when` records are picked `FOR NO KEY UPDATE`. Fast: per-process blocks (`ZN_SEQUENCE_BLOCK`, a bounded cache
      with a tenant half), 0 statements warm, a refill on the write's own connection before `BEGIN`, a key first known
      inside the transaction drawn in its draw statement, one retry on a kept-value collision. One SQL renderer, a TS
      twin for module tests, shared vectors.
    - Rules: a partial unique index per scope, whole through the trash (7.13 amended); a set number never changes
      and a numbered record never changes series; copies get their own; rollback leaves no gapless gap; purge and
      erasure leave one, never reissued; import keeps given numbers only with `sequence.manage`, in the period their
      date parts name, and moves the counter past kept and drawn numbers; changes of kind, scope, reset, date or
      assign, and adding or removing `sequence` on an installed field, are refused by the plan.
    - Administration: `sequence.manage` for account-wide administrators, raise only with a reason, audited, `ai:
      never`; after a point-in-time restore there is no hold and no counter move: numbering continues from the restored
      data (owner, 2026-12-29).
    - Codes `ZN-E430`-`ZN-E439`, `ZN-H810`-`ZN-H818`, `ZN-S350`-`ZN-S353` (reserved).
    - Build: SQ0 the manifest contract and vectors; SQ1 gapless numbering with the tenant's today, the concurrency
      tests and the contention measurement; SQ2 fast numbering; SQ3 administration; SQ4 restores (after DP7). Issues:
      SQ0 #451 to SQ4 #455.
    - SQ0 built (merged (#546)): the manifest key and its types (`zn_engine::manifest::sequence`, the format parser and renderer),
      the registry, `zn check` `ZN-E430`-`ZN-E437` and `ZN-E439` (`ZN-E438` stays reserved: extensions add fields
      only), the SDK builder, `sequenceOf` in `@znova/sdk/testing`, `spec/vectors/sequence.json` and the sales
      order's numbered `number` (scoped by its new `company`; the quotation mail reads no number); nothing stored
      or enforced yet (decisions 7.17 "As built").
    - SQ1 in progress (issue #452, branch `feat/seq-gapless`): the counter table `zn_sequence_counter`
      (`sql-0010-sequence-counter`), the key builder, the SQL renderer and the draw in `zn_sql::sequence`, proved
      against Postgres in `crates/zn-sql/tests/sequence.rs`; the write path (`zn-server` `records/sequence.rs`,
      the draw pipelined with `COMMIT`, `ZN-H810`-`ZN-H812`), shipped data, the planner's unique index and
      `ZN-H818`; `Model::numbered` in the registry (decisions 7.17 "As built", SQ1).
    - Draw metrics and benches (#557): `Numbered.kind`, the draw's numbers per kind read after `COMMIT`,
      `zn_sequence_draws_total{kind}` and `zn_sequence_refused_total{reason}`, and the benches
      `zn-sql/sequence_draw`, `sequence_draw_page` and `sequence_format`, merged in #889 (decisions 7.17 "As
      built", #557).
    - Scope fields no write moves (#558): `ZN-E433` refuses a computed scope field for either kind and a scope
      reference that sets null on delete, so only the guarded update moves a series, merged in #892 (decisions
      7.17 part 2 and "As built", #558).

## Next 42: Incoming webhooks

42. **Incoming webhooks** (issue #399, split from decisions 7.15 part 1; designed 2026-12-23 by the lead under
    autopilot, decisions 7.18; merged (#401)). Numbered 42 to leave 40 to signed modules (7.16) and 41 to
    sequences (7.17), written at the same time.
    - Module side: an inbound definition (`inhooks/<name>/<name>.ts`, manifest `inhooks`) names one action of the
      module's own, a role of its own that every unit runs as (never a user, never one that can manage users), a
      typed mapping from JSON pointers onto the action's arguments and record (lookups by a unique field, `each` for
      arrays, `when` filters, no code or expressions), `writes`, `sends` and `calls`; `zn check` `ZN-E440`-`ZN-E449`;
      the `inhooks` need of 7.16 (merged in #390, `ZN-E426`); `token` allowed only when the definition names it and the endpoint
      sets `unsigned_body: true`.
    - Endpoints: `zn_inhook_endpoint` in a new crate `zn-inhook`, an unguessable `public_id` on the tenant's host,
      a secret generated or pasted (7.6 framework use `zn.inhook.verify`, no origins), rotation with an overlap,
      unique per tenant, `inhook.manage` for account-wide administrators, create and rotation `ai: never`, audited, the flag
      `zn.inhooks`, tombstones on delete.
    - Verification: a closed list of shapes (`zn.v1`, 7.15's own; `hmac` with declared parts, headers and encodings;
      `token` for senders that cannot sign), checked in constant time inside `zn-secret`, which never returns the
      plaintext; a timestamp window; one `401` for every unproven call and no row written for it.
    - Accept: one allowance per network for every unproven call (given back when it verifies), an unknown id
      refused before its body is read, a read budget with a minimum body rate, the in-flight share and rate buckets
      after the proof, a bounded parse, then one statement whose backpressure guard comes first and that
      deduplicates on two keys (the signed bytes' hash and the sender's id; `zn_inhook_seen`, a week by default to
      match 7.15's resends), stores the call and wakes the endpoint's job; `202` with a receipt, a repeat answered
      with the first receipt (also under backpressure), backpressure as `503` with `Retry-After` and no replay key
      written; `queued_bytes` counted per call (`held`) and released once.
    - Run: `zn.inhook.run`, a role-carrying effect kind, one job per endpoint by a generation key (7.15's pattern),
      lookups composed into the claim, large calls in slices, one sandbox call per claim, write runs in one record
      transaction that never locks the endpoint row (a short locked finish after it), a solo split
      on a write-path refusal, done units never run twice; the action's event fires 7.14 role rules (no human in the
      chain).
    - Log and replay: calls by keyset with codes and counts, a failed call's body as an audited download (`ai:
      never`), replay with the current definition, bulk replay as a paged job; bodies kept a week at most and listed
      in `REACH`.
    - Budgets: an accept 4 statements in 1 round trip with the endpoint cached; the run job the effect-job counts
      plus a one-round-trip locked finish, for 1 call or 100.
    - Build: IN0 the contract (after 7.16's SM0), IN1 verification and parsing (after 7.15's WH0), IN2 endpoints
      (after AUDIT-1 slice 2), IN3 the public route, IN4 the run (after 2.3's role-carrying kind and 7.15's WH2),
      IN5 the log and replay. Issues: IN0 #420 to IN5 #425.

## Next 43: AI runtime and MCP

43. **AI runtime and MCP** (backend milestone, issue #242; designed 2026-12-23 by the lead under autopilot, decisions
    7.19; codes `ZN-H840`-`ZN-H869`, `ZN-E450`-`ZN-E469`, `ZN-C740`-`ZN-C749`, and `ZN-E251`; `ZN-E251`, `ZN-E450`
    and `ZN-E307` live since AI0a).
    - An AI path is a channel of the caller, never a role: every tool calls the record path's own functions with the
      principal (the session, or an API key's narrowed role set) and `Channel::Ai`, re-checking admission and key
      liveness from the caches at each tool call; a new crate `zn-ai` (catalog, loop, prompts, provider adapters, MCP
      codec), the executors in `zn-server`, the statements in `zn-sql`. Rights `ai.use`, `ai.write`, `ai.delete`,
      `ai.manage`, held by no role by default; flags `zn.ai` and `zn.mcp`.
    - Catalog: eleven generic tools (`models`, `describe`, `search`, `read`, `related`, `aggregate`, `create`,
      `update`, `delete`, `act`, `proposal`), `find` with the search design (#418); the list varies by rights and
      flags only, the surface paged through `models` and `describe`; read tools answer what the record API answers,
      with 7.11's mask and a byte cut with `next`; feature tools per framework feature; every framework route declares
      `ai` in a route table with a test; the catalog cached per rights, flags and key mask.
    - Proposals: `zn_ai_proposal` and `zn_ai_proposal_target` made with the dry run in one wave (savepoint rolled
      back, a `never` step refused by a guard inside it so no proposal is made, effects listed and never sent, not
      stored); the diff through the read-access function, then the mask; secret fields refused like unknown ones;
      applied only by the person from a signed-in session (never a key or a tool) with version guards and the posted
      digest, effects and mode checked by a guard in the same wave; the session's rights narrowed by a still-live key;
      stale with a fresh dry run, preview (rate limited), reject, expiry, pending proposals per user bounded; request
      keys in the scopes `chat`, `mcp` (required `request_key`, canonical-argument fingerprint) and `proposal`, a new
      `scope` column on `zn_request_key` (expand with AI0, the primary key swap a release later, the AI scopes claimed
      only after it); `auto` actions apply at once only in an untainted chat; 7.14's strictest mode on top.
    - MCP: `POST /api/v1/mcp`, the stateless revision `2026-07-28` (`server/discover`, `tools/list`, `tools/call`; AI2
      pins it to the published text), keys of a new `mcp` channel on `zn_api_key` (amends 7.9: create body and lists)
      accepted only there, `Origin` check, exempt from `ZN_REQUEST_TIMEOUT_MS` and bounded by `ZN_MCP_CALL_MS`, every
      MCP session untrusted.
    - Untrusted: the `untrusted` field flag (`ZN-E251`) taints a chat run for good; text in ordinary fields never
      taints (said plainly); untrusted values JSON-encoded in delimited blocks; the client fetches nothing a model's
      text names. Providers in `zn_ai_provider`, keys as 7.6 secrets with the framework use `zn.ai` (amends 7.6),
      calls only through egress with a streamed answer mode and idle, deadline and byte bounds, retries only before
      the first byte.
    - Chat: runs and turns over server-sent events (exempt from the request timeout, bounded by the turn's time, the
      listener's write timeout and the turn slots), at most 10 model calls and 25 tool calls per turn with a continue,
      a window of messages and tool calls without earlier results, turn slots per process, tenant and user through
      `zn-fair`; steps and reach partitioned monthly and linked by a turn id, the `REACH` entries for erasure (decided
      proposals and run titles included), retention by `zn maintain`, MCP runs kept as long as threads. Bulk proposals
      over a filter apply as a paged job with the record set fixed at apply, a principal reloaded per page and a pause
      when a page fires more than page 1 did.
    - Budgets: a read tool the record route's count, a proposal 1 round trip (an action 2), an apply the route's plus
      3 statements, a turn 2 round trips plus its tools and k + 1 model calls for k tool rounds; MCP and proposals
      make no model call.
    - Reviewed as rev417 (5 must, 6 should, 1 nit) and rev417b (1 must, 3 should, 1 nit), all folded in.
    - Build: AI0 contract (flag, route `ai` table, rights, flags, key channel, `zn.ai` use); AI1 providers and egress
      streaming; AI2 catalog, read tools and the MCP endpoint; AI3 proposals (with 7.14's AU7); AI4 chat; AI5 bulk
      proposals; AI6 `zn mcp` (any time after AI0); AI7 feature tools. Retrieval is designed in decisions 7.21 (merged
      (#427)): `find` lands with its SE4. Issues: AI0 #436, AI1 #437, AI2 #438, AI3 #439, AI4 #440, AI5 #441, AI6 #442, AI7 #443.
    - AI0 runs as two pull requests: AI0a, the `untrusted` field flag (manifest, registry, SDK `.untrusted()`,
      `ZN-E251`, `ZN-E450`, `ZN-E307` live; decisions 7.19 "As built"), and AI0b, the framework internals (route `ai`
      levels, `Caller::right`, `zn.ai` and `zn.mcp` declared, the request key scope's expand). The contract half of
      the scope is AI0c (#821); framework right grants are #822.

## Next 44: Money and languages

44. **Money and languages** (owner's backend milestone, "money and i18n", issue #241; per-currency rounding required by
    the owner, background item 10; designed 2026-12-23 by the lead under autopilot, decisions 7.20).
    - Currencies stay module data: a model declares `capabilities.currency` (code, decimals, symbol), base on
      `base:currency`; decimals 0 to 18, changed only through the decimals change.
    - A money field's `currency` stays a required `ref` on the same model to the currency model; a money value is
      stored with at most its currency's decimals and refused past them (`zn_money_fit` inside the write statement),
      re-fitted when the row's currency changes; answers pad to the currency's decimals and carry a `currencies` map.
    - Formulas: `scale: "currency"` cuts to the target's currency in JavaScript, Rust and SQL (`zn_pow10`), new
      currency, `fit` and `recut` groups in `spec/vectors/formula.json`; a money target must be cut to the currency;
      mixing currencies refused statically or, for sums of children, in the same statement.
    - Aggregates on money group by currency; nothing converts (exchange rates Not now).
    - Decimals change: a paged, resumable job per currency (a raise at once; a lower as expand, a fence over every
      money-writing lane and the install lane, a check, re-cut pages, a final check, the contract), one effective
      decimals for the fit, the formulas and the prefetch, nothing rounded without a chosen mode, no DDL.
    - Languages: `zn_tenant_locale` (default language and time zone), the principal's optional `language` read, the
      recipient's language for mail and documents, label catalogs `i18n/<tag>.json`, formatting in the browser and in
      a new crate `zn-locale` from CLDR 49 tables.
    - Budgets: zero statements more on reads, writes, formulas and aggregates.
    - Build: MO0 contract, MO1 vectors and evaluators, MO2 SQL and writes, MO3 reads and aggregates, MO4 the decimals
      change, MO5 languages and formatting, MO6 catalogs. Issues: MO0 #428 to MO6 #434.

## Next 45: Search and embeddings

45. **Search and embeddings** (backend milestone, issue #418; designed 2026-12-23 by the lead under autopilot,
    decisions 7.21; merged (#427); codes `ZN-H880`-`ZN-H889`, `ZN-J790`-`ZN-J799`, `ZN-E480`-`ZN-E489`, `ZN-S376`-`ZN-S379`). Numbered 45 to leave 41 to 44
    to the designs written at the same time.
    - Text: each `search` field gets its tenant-prefixed words stored in a `<column>__tv` column written by zn-sql
      with the field (SE1, #457; the contract lands alone first, #906) and a GIN index of them (`btree_gin` puts
      `tenant_id` in it, `simple` configuration) on the model's own table, which keeps rule 8's shape and isolates a
      small tenant's cost beside a large one (a buffers test bounds it); a `matches` filter operator with our own query
      parser and a `rank` order, through the record API's
      compiler; ranking in id windows of `ZN_SEARCH_RANK_ROWS`, so paging reaches every match, with an exact form (a
      job past its inline bound); the launcher route (a POST) answers sections per model in one statement; on AI paths
      masked fields are left out of the match.
    - Vectors: chunk vectors per `embed` path in a planner-made `<table>__embed` per model (`halfvec`, model and size
      on each row, composite keys, cascade on purge, FORCE RLS), `embed` paths of at most one reference (`ZN-E481`),
      embedders over 7.19's provider entries with a per-process embedder cache of sealed bytes, a change-log consumer
      with digests (no call for unchanged or repeated text), a refused text split down to its record and marked
      failed, a cursor past the change log's retention sent back to backfill, fan-out by `(tenant_id, path, via)`,
      backfill and an embedder switch.
    - Rights: record rules, the trash filter and field rights are conditions of the ranked statement; unreadable
      paths never rank; one answer for a model `find` cannot search.
    - Index: exact search for every set (rule 8 as written), inline up to `ZN_FIND_INLINE_ROWS` 768-dimension
      chunk equivalents over all branches and as a job of the caller past it; sets past `ZN_SEARCH_EXACT_ROWS` use a
      pre-scan of tenant-led sign vectors with an exact rank of its best candidates (SE6, chosen in SE1, no rule 8
      exception); a one-tenant HNSW is recorded, not built; list partitions only if HNSW is ever built (SE7).
    - Build: SE0 the contracts; SE1 measurements (done, #457); SE1b the stored words contract
      (#906); SE2 text search and the launcher; SE3 the vector store and consumer (after the change log); SE4 `find`
      (with or after 7.19's AI2); SE5 the tools; SE6 the pre-scan; SE7 partitions (only with HNSW).

## Next 46: `zn dev`

46. **`zn dev`** (owner's core additions, 2026-12-20, item 7; speed item 6 of 2026-12-22; issue #234; designed
    2026-12-23 by the lead under autopilot, decisions 7.22). Numbered 46 to leave 41 to 45 to the designs written at
    the same time.
    - One process: a watcher, a cycle (`zn-build` through the build and compile caches, `zn check`, the install
      executor with dev options, the trial load, the registry swap) and the server; the owner connection used only by
      the executor; at most one cycle waits; a failed cycle keeps the last good registry serving.
    - Dev database: the `dev` flag of section 5, now settable only on a database with no schema release (`ZN-H890`),
      under the migration lock (`ZN-H896` while a run holds it), never cleared, shown by a start line and
      `zn_database_dev`; `zn dev init`; the flag read once into a `DevDatabase` type every dev path takes, checked again
      under the migration lock (`ZN-H891`); one `zn dev` per database (advisory lock on its own connection), its pools named `znova-dev`, production
      behaviour while another server is connected; loopback only (`ZN-C751`); the
      dev tenant at `ZN_DEV_HOST` (`dev.localhost`) with demo data and a one-time sign-in token.
    - Watching: a bounded scan of modification times (no notification dependency; at least ten times the last scan
      between scans), the build copy's file set, editor scratch names ignored, same-content saves and the build's own
      lockfile write dropped by hash, a quiet wait of 100 ms (at most 1 s).
    - Install: dev trust; contract once a `Weak` to the old registry is dead (no forced bound); no relax wait; held
      dev tenants released by the next cycle through the audited path; soft drops kept (`zn dev purge` after the purge
      step); renames never guessed.
    - Swap: `Served` (registry, access plans, principals, identity) in a swappable cell, one snapshot per request and
      job, in-flight work finishing on the old one, swapped only after the commits; logic not snapshotted (the pool
      install inside the swap step).
    - Client: `GET /api/v1/dev/release?after=` long poll (under the request deadline) and `GET /api/v1/dev/findings`
      for the rest, 0 statements, only on `zn dev`, outside the in-flight share, one poll per client shared by tabs;
      an unknown path elsewhere.
    - Budget: write to reloaded, median 2.0 s and 95th percentile 4.0 s for a one-file change in a base-sized leaf
      module (build 1.7 s measured, about 0.1 s left for check, install and swap, measured in DV2, with a kept-alive
      build worker as the lever); settings `ZN_DEV_*`; metrics
      `zn_dev_cycle_seconds{phase}` and the others of decisions 7.22 part 8; codes `ZN-C750`-`ZN-C758`, `ZN-H890`-`ZN-H896`; no migration.
    - Build: DV0 the registry snapshot contract with the `DevDatabase` read; DV1 the dev database gate; DV2 `zn dev` itself with the acceptance
      test and the measured phases; DV3 the client's long poll; DV4 `zn dev purge`. Issues: DV0 #445 to DV4
      #449.

## Next 47: Portal users

47. **Portal users** (owner's core additions, 2026-12-20, item 1; issue #229; designed 2026-12-23 by the lead under
    autopilot, decisions 7.23; codes `ZN-E490`-`ZN-E494`, `ZN-H900`-`ZN-H909`, `ZN-A580`-`ZN-A589`). No client: the
    portal frontend comes later.
    - Caller: a portal principal beside the internal one (`Caller` an enum), from a `portal` declaration naming a
      module's own account model (login, active, `contact`, optional `contacts`, portal roles, tz, language, the
      invitation mail); `Ctx::for_portal` with no user, company or companies and `$ctx portal`, `$ctx contact`,
      `$ctx contacts`; portal roles (`portal: true`) in a role set of their own that never mixes with internal keys.
    - Access: the same `can` and named rules; every portal right keyed on the portal identity (`ZN-E490`), `everyone`
      only on a read; portal restrictions instead of internal ones (per audience, monotonic); a field allowlist per
      portal role as the role set's field mask (default deny, no secret or sensitive field, off-list fields answer as
      missing); create rules checked; actions callable only with `portal: [...]` and `writes`.
    - Hosts: `zn_tenant_host.audience` (`app` or `portal`), a router per audience, every other path an unknown path,
      `__Host-zn_portal`, no bearer keys, the `zn.portal` flag.
    - Auth: zn-auth over a second set of tables (`Space::Portal`: credential, session, failure, invitation), sign-in,
      lockout and breached checks reused, limiter and allowance per space, sessions of 120 minutes idle and 72 hours at
      most, `portal_ended_at`; invitations and resets by single-use `zni_` tokens (hash stored, `ct_eq`, link in the
      fragment, mail only, reset answers alike with a floor); the cache's portal key space with its own tenant bound.
    - Limits: a bucket per portal session, the portal share of the tenant's in-flight share (staff never starved),
      mail rates per inviter, tenant, network and login; admission first; audit kinds `portal.*`; `portal_account` on
      history, trash batches and events (never `created_by`); `portal_account` on jobs; erasure reaches accounts.
    - Identity and files: a portal caller never writes its own login, active, contact, contacts or roles, nor the
      internal principal or role models; `portal_account` on `zn_file` with the attach guard per audience; request
      keys in scope `portal`; a bucket per account and at most 20 live sessions per account; mail rates shared in
      `zn_mail_rate` (two new key shapes); on a model any portal role reaches (any grant, field list or portal action)
      every restriction declares its audience (`ZN-E494`); a cap on jobs per account (`429 ZN-H908` at the request, a
      dispatch waits under `ZN-J765`) and portal shares of the tenant's job slots and logic queue places (`503 ZN-H904`
      when the logic share is full), each share at least 1 slot.
    - Portal chains: the portal account is the chain's human in 7.14's events, so `caller` rules run as it and role
      rules, `runAs` triggers and `zn.call_as` in its chain run in no company (`Ctx::role_run_for_portal`, fail closed,
      never every company); every job of the chain carries `portal_account`, role jobs included, and counts in both
      job bounds; every derived row (compensations, `zn_call`, split, delayed and effect runs, retries) copies it
      through one function; portal rows use twin kinds `zn.portal.*` that no older worker registers, so none claims
      them in a rolling deploy or a rollback, and the run retry resets the dead row in place; due and delayed jobs have separate bounds (`ZN_PORTAL_DELAYED_PER_ACCOUNT`, 1,000) over a
      state-filtered index; dispatch and `zn.hook.send` are not counted, the waiting events behind dispatch have
      their own bound (`ZN_PORTAL_EVENTS_PER_ACCOUNT`, 1,000; a write that would pass it answers `429 ZN-H908`),
      counting only events not yet dispatched (`dispatched_at`), and the sweep drops dispatched events past retention;
      the dispatch twin carries no account, and `zn.hook.send` and `zn.call_settle` take no twin; twins report under
      their plain kind's metric label; the fan-out past the
      gates is written out as a formula of named settings.
    - Budgets: record routes as internal; cold session 1, 1; accept 8, 2; reset 6, 1 for any login; invite 7, 1.
    - Build: PO0 the contracts; PO1 the compiler per audience and `zn check`; PO2 the portal space in zn-auth; PO3
      hosts, router and routes; PO4 who wrote it and jobs; PO5 invitations and resets (after mail out and AUDIT-1
      slice 2); PO6 own sessions and password change on the portal host; PO7 portal AI read tools (after AI2). Issues:
      PO0 #502, PO1 #503, PO2 #504, PO3 #505, PO4 #506, PO5 #507, PO6 #508, PO7 #509.

## Next 48: Templates and PDF reports

48. **Templates and PDF reports** (backend milestone, "PDF reports"; the owner's core addition of 2026-12-20; issue
    #235; designed 2026-12-23 by the lead under autopilot, decisions 7.24; codes `ZN-E495`-`ZN-E499`,
    `ZN-H910`-`ZN-H919`, `ZN-J800`-`ZN-J809`). Numbered 48 to leave 47 to the design written at the same time.
    - One template language for mail bodies, report layouts and partials: allowed HTML elements per output kind, `z-`
      elements (`z-block`, `z-field`, `z-rich`, `z-image`, `z-include`, `z-group`, `z-more`, `z-empty`, the report
      page elements), `z-if` and `z-for` with nesting and limits, a closed expression grammar with a fixed list of
      typed functions and no arithmetic; one Rust parser and an allowlist over the syntax tree in `zn-template`,
      shared by `zn check`, the registry load and the override save; contract constants for sizes and for the rows of
      nested loops (`MAX_LOOP_ROWS`); mail CSS checked by an allowlist.
    - The report layout changes from `.typ` to `<name>.html` in the template language with a `report()` definition;
      Typst stays the engine, internal to the worker (reasons in decisions 7.24 part 1).
    - One evaluator and three writers (HTML, text, the PDF layout) that escape by kind; URL and colour values checked;
      header-context text stripped of line breaks and bidirectional controls; PDF text enters Typst as data only.
    - Reads as the caller in one statement through the read compiler (mail composes it into 7.12's composition read);
      large report sets read in keyset pages by a report run; formats from `zn-locale` in the recipient's language;
      the brand through `capabilities.brand`; unreadable fields read as null; 7.11's mask on renders that reach a
      model; secrets refused.
    - The PDF worker `zn-pdf-worker` (the only place Typst links): one process per render, no network, no files, no
      environment, limits on memory, CPU, wall time, pages and bytes, slots with a share per tenant; documents past
      one part's pages split into parts.
    - A person's print inline when small, else a report run (`zn.report_render`, stored parts through 7.8); previews;
      tenant overrides as block patches, every changed path readable by the saver, audited; the compiled template
      cache keyed by registry and override version.
    - Build: TP0 the contract and `zn-template` behind `zn check`; TP1 the worker, measured (font, OS layer,
      dependency rows, numbers); TP2 the renderer (after 7.20's MO5 for formats); TP3 mail and print (after 7.12's
      send path); TP4 report runs (after 7.8's upload path); TP5 tenant overrides; TP6 PDF/A-3 with attached XML
      (after section 11's spike). Issues: TP0 #478, TP1 #479, TP2 #480, TP3 #481, TP4 #482, TP5 #483, TP6 #484.
    - TP0 merged (#552, issue #478): `zn-template` (reader, expression parser, allowlist checker, mail CSS, slots,
      patches, typed checks, the installation-wide check) behind `zn check` with `ZN-E495`-`ZN-E499`; the
      manifest's `reports`, `partials`, `patches`, the mail's `html`, `css`, `text` and `customize`, and
      `capabilities.brand`; the SDK's `report()` and the template files read by zn-build; the example report
      `sales:quotation`; one release later (the upgrade gate's old reader), #554: base 0.3.0 with its public partials
      `base:address` and `base:signature` and the company's brand fields (a colour that is not six hex digits is
      refused on save) and `capabilities.brand`;
      the shared vectors `spec/vectors/template.json`. After review: merged trees bounded (`MAX_MERGED_DEPTH`,
      `MAX_MERGED_NODES`), at most `MAX_TEMPLATE_FILES` partials and patches per module, a root named like a field
      refused, and the patch operations renamed to our own words (`z-add place`, `z-swap`, `z-remove`; decisions
      7.24 "As built").

## Next 49: Usage metering

49. **Usage metering** (owner's core additions, 2026-12-20, item 5; issue #231; designed 2026-12-23 by the lead under
    autopilot, decisions 7.25; codes `ZN-H920`-`ZN-H929`, `ZN-J810`-`ZN-J814`, `ZN-C760`-`ZN-C764`,
    `ZN-E500`-`ZN-E504`). Numbered 49 to leave 47 and 48 to the designs written at the same time.
    - Meters: `api.requests` by credential and status class, `ai.calls` and `ai.tokens_in`/`_out` by use, provider
      entry and model, `mail.sent` by stream and route, `users.active` (a UTC day with an admitted request as the user),
      its month, `users.enabled` (each user count per kind, internal or portal), `usage.dropped`, `storage.rows`,
      files, blobs and file bytes; daily rows in UTC; plans and prices stay outside.
    - Recording: AI and mail counts are one more statement in the wave that commits the work (exact, 0 round trips);
      API calls and active users are summed in memory and flushed every `ZN_USAGE_FLUSH_MS` in pipelines of one
      transaction per tenant, idempotent by a per-process source sequence (crash loss at most one interval, never a
      double count; a failing tenant rolls back alone and is retried or dropped, never stalling the others); storage by
      the daily job `zn.usage.measure`, exact counts in keyset pages.
    - Tables: `zn_usage`, `zn_usage_user` and `zn_usage_month` (first sighting per month) partitioned monthly
      with `ZN_USAGE_RETENTION_MONTHS`, `zn_usage_source`, `zn_usage_detail`; tenant-led, ids only (`Excluded` from
      erasure), found by the purge.
    - Reads: `usage.read` (and `ai.manage` for `ai.*`), `GET /api/v1/usage` and `/usage/summary`, one statement each;
      `zn usage show|export` of closed days (JSON lines or CSV, resumable cursor) for outside billing; no tenant id as a
      metric label.
    - Build: UM0 (#510) the contract, tables and pipelined per-tenant writes; UM1 (#511) the in-memory path and flusher
      (measured first); UM2 (#512) AI counts (with or after AI4 and SE3); UM3 (#513) mail counts (with or after mail
      out); UM4 (#514) the measure job; UM5 (#515) the routes; UM6 (#516) `zn usage` and the export. Quotas later,
      plugged in through the flush's returned totals.

## Next 50: Demo data and volume generators

50. **Demo data and volume generators** (owner's backend milestone, 2026-12-20, item 6; issue #233; designed
    2026-12-23 by the lead under autopilot, decisions 7.26). Numbered 50 to leave 47 to 49 to the designs written at
    the same time.
    - Demo files: the shipped format in `demo/`, own models only, keys in the module's namespace, references through
      `depends`; demo emails only under names that never resolve (`ZN-E507`), numbered fields never given (`ZN-E508`).
    - The mark: `zn_tenant.demo_at` per tenant replaces the run-wide `Options::demo`; set by `zn tenant create
      --demo`, by `zn dev` for its tenant, by `zn tenant demo load` on a dev database, elsewhere only with `--mark
      --reason` (`ZN-C765`), each with a control audit record; every `zn migrate` keeps marked tenants' samples current
      and never touches the others; `me` carries `demo` from the tenant cache, expired by the host change trigger.
    - Loading: the executor's per-tenant step as the application role through the write path, pages of
      `ZN_DEMO_PAGE_ROWS` at two round trips each (one read, one pipelined write), idempotent by the ledger's keys,
      fires nothing (7.14); holds as `data/` does.
    - Removal: `zn tenant demo remove` deletes sample records in reverse load order, keeps (and adopts) every sample a
      real record (one without a demo ledger row) points at and what those point at, each page deciding and deleting
      in one pipelined transaction with its candidates locked `FOR UPDATE`, a record removed only when nothing
      outside the page's removals refers to it (a spared closure, cycles across models removed together), a
      closing phase for the rest: components by strongly connected components, each deleted by a plan the CLI makes
      on the combined graph of refusing and cascading references and SQL executes under one guard (linear; only
      components whose combined graph has a cycle left), then clears the mark.
    - Generators: `generators/<entity>.ts` recipes (`generator`, `extendGenerator`; built-in kinds, the fake catalogue
      with `.invalid` emails, `fn` in the sandbox), deterministic by a counter-based generator with shared vectors
      (`spec/vectors/generate.json`) and a golden digest; `zn generate` with scenario files in `dev/scenarios/`
      (`ci.json` in CI, `review.json`: 1M orders and 1M lines beside 100 small tenants), only on a dev database
      (`DevDatabase`) and into tenants already made with `zn tenant create --demo` (`ZN-C766`), never in the server,
      no owner connection, the migration
      lock shared; pages of `ZN_GENERATE_PAGE_ROWS` or `ZN_GENERATE_PAGE_BYTES` in one pipelined write each through
      an `unnest` insert in `zn-sql` (COPY FROM is refused under row-level security), with the change log and history
      as any create and a continuing parent recomputed; picks by item index runs or an index probe, ids and numbers
      outside the digest; resume and extend through `zn_generate_run`, data never capped.
    - Settings `ZN_DEMO_*`, `ZN_GENERATE_*` (`ZN-C768`); metrics in the run output (statements, round trips,
      phases, rows per second), no server metric; codes `ZN-E505`-`ZN-E509`, `ZN-C765`-`ZN-C769`, `ZN-J815`-`ZN-J819`
      (the later job form); migrations: the control column and its writer, the host change trigger,
      `zn_generate_run` and its id runs `zn_generate_ids`.
    - Build: DD0 the mark and the demo checks; DD1 demo pages and `zn tenant demo load` (on #476, merged); DD2 `zn tenant demo remove`;
      DD3 the bulk insert in `zn-sql` with its measurement (`zn_sql::bulk`: one statement per page tree, its id runs
      returned and optionally written, proved against Postgres 18 in `tests/bulk.rs`, measured by `examples/bulk_measure.rs`, the bench `zn-sql/bulk_insert`, decisions 7.26 part 6 "As built (DD3)"; `COPY` measured and not taken; many-row writes on the bulk form where measured faster: #893); DD4 recipes in the SDK, `zn-build` and `zn check` (the SDK half first: `generator`, `extendGenerator`, `recipe` typed by the field's kind,
      the fake catalogue, the counter-based generator and `spec/vectors/generate.json` from `tools/generate_vectors.py`;
      then `zn-build`'s `dist/generators.json`, the codes `ZN-E505` and `ZN-E509` in the SDK and recipes for the spec
      examples; left for the Rust half: `zn check`'s `ZN-E505`-`ZN-E509` against the registry and the Rust value
      function on the same vectors; `dist/generators.js` comes with DD5); DD5 `zn
      generate` with scenarios, resume and the golden digest. Issues: DD0 #521, DD1 #522, DD2 #523, DD3 #524, DD4
      #525, DD5 #526.

## Next 51: The views pipeline

51. **The views pipeline** (issue #710; designed 2026-12-26 by the lead under autopilot, decisions 4.4). After VK1
    (#600): each view's template tree in the manifest (`template`), module patches (`view_patches`) merged by
    zn-engine over the module set, the element and URL policy, the components registry and the tree checks.
    - Codes `ZN-E530`-`ZN-E539` reserved in 4.4 part 8; their rows land with PRs 2 and 3 (not with the docs fold,
      since an `error-codes.md` change compiles most crates on push).
    - PR 1, contract and reader (Rust builder, alone): the manifest types, schema, `manifest.ts`, `view-limits.ts`,
      `packages/sdk/src/view-policy.json` and its Rust reader, `spec/vectors/views.json` and `url.json`, `ZN-E185`
      for a disabled patch, the reserved paragraph in `docs/error-codes.md`. Merged in #767:
      the grammars a regular expression subset both sides run (Rust: a Thompson
      automaton in `manifest/view/grammar.rs`), optional lists and maps left out and refused when written empty, an
      op one flat set of keys whose fit to its op is `zn check`'s (`ZN-E535`); `views.json` holds each file's source
      and entry with the expected finding (its format in its description).
    - PR 2, Rust half: ids, policy, the merge (stand-ins, the gone map, slots, the perspective), the components
      registry, the app mode of `zn_template::url`, the tree and patch checks,
      `locate.rs`, the `views_merge` bench; merged before PR 3, in #788:
      `views/ids.rs`, `views/policy.rs`, `views/merge.rs`, `view_components.rs`, `check/view_tree.rs` and
      `check/view_patches.rs` after `check::views`, patches stored by `registry::views`; tests
      `tests/view_vectors.rs` (every `both` and `check` case of `views.json`), `tests/view_tree.rs` (each file's
      bounds, policy, ids, components, sibling rules and references, the components golden list) and `tests/view_patches.rs` (the five
      traces of 4.4 part 10, each op, place, conflict and refusal); `zn check`'s file and line for a template or
      patch pointer (`check/locate.rs`); the `views_merge` bench (`crates/zn-engine/benches/views_merge.rs`).
    - PR 3, TypeScript half, beside PR 2 on disjoint files: the full parse, `view-tree.ts`, `view-patch.ts`,
      `view-files.ts` (`ZN-M053` lifted), the examples (full templates, a patch in `sales_invoicing`), the upgrade
      fixture's template in `/2` and `/3`, the rule 20 measurements of 4.4 part 9.
      Merged in #774, after PR 2 (#788) wrote the code rows naming `zn check`; built on PR 1's types, limits and
      `view-policy.json` (read by `view-policy.ts`), it widens `ZN-E530`, `ZN-E533` and `ZN-E535` to the SDK, one row
      per code. Its
      tests: `view-tree.test.ts`, `view-policy.test.ts` (with the runners of `views.json`, `url.json` and
      `grammars.json`, which gains a name past `MAX_VIEW_ATTR_BYTES`), `view-patch.test.ts`.
    - Frontend phase (Background 8), with the design that settles the open item "Compiled client per module set":
      PR 4 JSON patch files (`views/<name>.patch.json`); PR 5 and 6 the script and style join (reader, then writer);
      PR 7 the client compile (set key, export, canonical text re-parsed equal, transforms, cache, `ZN-E539`, the CSP
      of 4.4 part 5).
    - 7.16's `client` row now counts a written view's `template`; its derive and the `needs.client` declarations of
      the examples and the upgrade fixture are SM0's (#407), not this item's.
    - Follow-up (P3, engine, #738): template patches (7.24) adopt 4.4 part 6's refusal of a remove or swap over another
      unseen module's additions.

## Next follow-ups: Follow-ups from merged work

Follow-ups from merged work (small, each its own pull request or folded into a nearby one):
- `modules/data_check.ts` (measured review 2026-12-20, item 27 P2): linear lookups (one key index per module and model for references, load order and the stand-in ids of logic batches; a test counts the `key` reads of 60,000 records), a 32 MiB byte limit per file read (`ZN-M095`), bad manifest JSON and a `logic.file` outside `dist/` reported as findings (`ZN-M076`): done, merged (#131); the checker is `packages/sdk/src/data-check.ts` since #312.
- Mail (#3): a test pinning what `ZN-E309` does when there is no principal; a test that runs every Unicode `Cf`
  code point through the Rust format-character check (or a Unicode version bump chore); the `E308` and `E309`
  constants in numeric order in `check.rs`.
- Streamed reads: a read route for deferred values; keep the scanner on a byte cut.
- Recompute deadline (owner chose option B): merged (#19). Its follow-ups, the audited hold release
  (`zn tenant release`) and halving on `logic.memory`, are merged (#21, eb6f219; row
  above).
- Observability: wire `EgressShares` when the server gets an `Egress`; assert waves failed and open in the metrics;
  the log queue preallocates 1024 entries while `ZN_LOG_QUEUE` defaults to 8192, so align them.
- 7.11's field key rotation wait (decisions 7.20 part 7, review rev415): it bounds stragglers by
  `ZN_DB_TRANSACTION_TIMEOUT_MS` alone, the request lane's, while job writers (295 s) and the install lane (no
  `transaction_timeout`) also write sealed values; widen it to the largest timeout of every writing lane plus the
  migration lock, as 7.20 does, with a test of a job-lane write that straddles the mark.
- SDK build fixed cost (issue #341): a Node compile cache under `ZN_BUILD_CACHE/compile/<checkout>`, filled by a warm-up
  child that imports SDK sources only and by the parser child; the sandbox only reads it (decisions 4 "The compile
  cache"; tests in `packages/sdk/test/compile-cache.test.ts`): merged (#382).
- Deletes too big for one request (decisions 2.2 "Deletes too big for one request"): the walk in one evaluation
  merged (#713, #721). Part 2 merged (#730): the tables `zn_cascade` and `zn_cascade_work`
  (`sql-0011-cascade`), the transaction id in every writing transaction's opening statement, the checks for
  records being deleted composed into statements already sent, and `409 ZN-H444` (tests in
  `crates/zn-server/tests/cascade.rs`). Part 3a merged in #768 (the install hold): a shipped
  reference to a record being deleted waits unrecorded; `sql-0012-cascade-tenants` (the cross-tenant listing
  `zn_cascade_tenants`, the check pass's scratch table `zn_cascade_value`, `zn_cascade.ahead` and `queue_job`);
  the edge key, the phase key and the foreign key action read on the migrator (tests in
  `crates/zn-sql/tests/across.rs`); the install's wait in both halves (`crates/zn-install/src/cascade.rs`,
  `ZN-M096`, `ZN_INSTALL_CASCADE_WAIT_MS`, `ZN-M102`, `zn migrate --cascade-wait-ms`; tests in
  `crates/zn-install/tests/cascade_hold.rs`). Left: the start (its edge guard and the comparison of a job's
  edges with `pg_constraint`), the job, the overlay and the jobs route (part 3b), the request switch and the
  answer's contract change (part 3c, which also closes the two unlocked walks #741 left: one past
  `ZN_LOCK_CAP`, and a redo grown past it; decisions 2.2 "Left for part 3"), the trash and purge on the same walk (part 4). Part 3b step 1:
  the install executor's recompute pages and a shipped load's settle and created records check the references
  their logic sets against records being deleted, and a hit passes the tenant over (decisions 2.2 "The install's
  own references"; tests in `crates/zn-install/tests/cascade_refs.rs`). Part 3b step 5b, the server half
  (decisions 2.2 "The delete job, part 1"): `crates/zn-server/src/cascade/` holds what a job of each root model relies
  on (`edges.rs`, pinned to `pg_constraint` over the demo and shop fixtures), the start (`start.rs`: the edge guard
  and the gated insert pipelined, `503 ZN-H445` or `ZN-H528` with `Retry-After: 1`), the handler (`job.rs`, a bulk
  kind registered with the tenant admission check, which stops at `checking` until step 6) and
  `GET /api/v1/jobs/{id}` (`route.rs`, `404 ZN-H518`, one statement); tests in
  `crates/zn-server/tests/cascade_job.rs`. The rest of part 3b follows its plan.
  Follow-up (P2, with part 3b): a retired reference keeps its foreign key until the next release's contract,
  so a delete too big for one request through its table will answer `ZN-H445` for a release cycle; the remedy
  is `zn migrate --contract` once the old release stopped, and the start's refusal should say so.
- The recompute after a big write (issue #742; decisions 2.2 "Settle pages"). First half, branch
  `fix/settle-pages-742`: settle pages every due group (`ZN_RECOMPUTE_PAGE`, `ZN-H508`) and halves a page past a
  size limit by lane (`zn_logic::Halving`, `zn_settle_halvings_total`); tests in `crates/zn-server/tests/logic.rs`
  and `limits.rs` (fixture `tests/common/settle.rs`) and `crates/zn-install/tests/shipped.rs`. Second half: a
  delete over its inline bound starts the cascade job (cascade part 3).

## Background 1: Batch B and module base follow-ups

1. Batch B is done (auth #4, server #6, runtime #7/#9/#10, engine ref guard #8, code map #11, logic
   contract #12). The `disabled: [...]` contract is done (row above, decisions 5): `models/` and `logic/`
   files today, `views/` joins the allowed folders when views land. The install executor must call
   `Plan::has_disabled()` and refuse a dev build on a non-dev database, and record
   `zn_schema::installed_after(installed, target)` as the installed state: done in `zn-install`
   (row above), which also fixed owner renames for disabled extensions by the owner's stable key, in
   `installed_after` and in the SDK (`keptByDisabled` gets the owners' current ids from their
   lockfiles, `build.ts` `ownerIds`). Final-review follow-ups of #6 are done: retry 40P01
   in the migration runner (shipped-data loader row); the probe test, the `ref_many` pointer positions
   and the refusal of an app role that can `SET ROLE` to an owner or superuser (logic wiring row).
   Module base follow-ups (#20; the shipped data comes from Unicode CLDR 49.0.0 since #24, 66a0154,
   notice in `modules/base/NOTICE`; the shipped-data loader and `zn_module_data` are done, row above):
   a zn-install trial-load test over modules/* that also calls base's logic in QuickJS (`companyAllowed`
   with nested companies, `currentUser` with a user id above 2^53); self-service company and time
   zone switch limited to the caller's own row; a tenant default language and readable recipient language
   for documents and mail; field-level read for a colleague's login.

## Background 2: Server follow-ups from the PR #6 review

2. Server follow-ups from the PR #6 review: the uncapped count pulls up to 10,000 ids to the server
   (`records/read.rs`) and then probes one row at offset 10,000 (one `count(*)` over a limited subquery
   is cheaper); deep `offset` paging
   needs a cap or keyset paging; hyper header-read timeouts and connection limits are set at
   deployment (proxy) until the server sets them; `rich_text` sanitising (replaced by the `rich` kind,
   decisions 7.12, so no HTML is stored to sanitise) and `email`/`url` validation
   on write; cap the links loaded per `ref_many` field per page (or a row budget, signalled in the
   response), since `records/links.rs` reads every link of up to 10,000 sources; once `base:user`
   exists, treat `created_by`/`updated_by` as refs in `records/fields.rs` `Selection` so reads hide
   users the caller cannot read.
   Small follow-ups: the killable worker process as the logic engine's last-resort limit (decisions 2.1)
   and isolated JS workers with no network, credentials or secrets (decisions 10); enforce the build-script allowlist (decisions 10; rquickjs-sys runs `cc`), `physical::Catalog` iterator (retired-name reuse;
   #340's Rust half: its TypeScript half is done, the SDK ships `spec/manifest.schema.json` and the schema it refers to
   as byte copies in its own `schema/`, decisions 4 "Modules"); zn-auth follow-ups: the session sweep itself is done
   (`zn_auth::sweep`, run by the `zn:sweep` job), its server wiring is done (#30, 5f0027d); breached-password checks
   on new passwords (needs zn-egress), the sign-in limiter to Valkey when the server scales out, NFC
   normalisation of logins and zeroizing password buffers (each needs a dependency: argon2's `zeroize`
   feature, a Unicode normalisation crate).

## Background 3: Batch C: module base, install and upgrade

3. Batch C: module `base` (users, roles, companies, currencies, countries, languages, units, user
   preferences for dock, widgets and layouts), install/upgrade end to end with the migration executor.
   The module logic contract landed first (decisions 2.1 "Values in logic", 2.2, 7.1 principal). Next,
   in parallel, each against that contract: (a) the `zn` CLI (`zn migrate` and `zn plan` call
   `zn_install`; `zn tenant create` must run `Executor::run` for the new tenant, since startup moves only
   the tenants that exist then; a `zn` command sets the dev flag through `Executor::mark_dev`); (b) the
   install/upgrade executor (row above). Executor follow-ups (PR #19 review): a retired field keeps its
   index until a purge; `logic-wiring` moves `recompute/load.rs`, `values.rs` and `calendar.rs` into
   `crates/zn-logic` and unifies them with `records/values.rs` (the fourth date implementation goes with
   it); a recompute page now locks its rows as it reads them (R3, decisions 5 "Recompute pages"); rows
   the previous release writes after their page was recomputed
   keep stale values for new stored computes until the next recompute (re-run release N's recomputes when
   it is contracted, forgetting every tenant's `zn_tenant_sync` row or entering the contract in the run's
   key, so the skip of tenants already up to date does not pass over them); every start walks every tenant under the migration lock even when nothing
   changed (R2 skips the tenants already up to date; decisions 5 "Tenants already up to date"); the migration-lock wait
   logs nothing while it polls; a module removed with `Options::downgrade` and later added back plans
   `CREATE TABLE` over its retired tables (keep removed modules' retired ids in the release state); the
   manifest SHA hashes the serialised struct, so a new manifest field recomputes everything;
   per-tenant failure isolation and data-step retries: done (`feat/tenant-isolation`, row above);
   its follow-ups: the server read holds only at startup (fixed: refreshed every `ZN_HOLDS_REFRESH_MS`
   through `zn_held_tenants`, `fix/holds-refresh`, decisions 7.1 "Held tenants listed across tenants");
   `zn migrate` and `zn` status output should list
   held tenants with their code; the job worker calls `zn_server::admission::tenant_admission`
   before acting for a tenant (merged, #30, 5f0027d); `zn tenant create` and `zn tenant token` do too: they read the tenant's
   hold and refuse it with `ZN-H426`; the in-process router refuses it through the admission layer); an explicit command to release a hold when only a new
   release can fix the tenant's data (`zn tenant release`, merged in #21);
   an `expanding` release that fails the same way every run has no way out but a hand edit: add an
   explicit abandon (`zn migrate --abandon <id>`: drop the objects it created that the settled catalog
   lacks, refuse when one holds data, mark the row abandoned; this also covers a first install that
   stopped part way, when no release is settled yet and any changed target gets `ZN-M086`);
   (c) logic wiring: done (row above); its follow-ups: `ai: confirm` dry runs and proposals with the
   AI channel; updates of `children` through the parent; action `reads` through relations are cut to
   rows the caller may read but untested beyond one level; a principal model change of `roles`,
   `companies` or `active` takes effect at the next request (no cache to drop yet); runtimes are loaded
   per (tenant, module) lazily, so the first call of a tenant pays the trial load (about 0.3 ms);
   time-zone lookups all expire
   at the quarter hour, so let one lookup per name run at a time; the server tests drop the spec
   examples' `check` constraints until the planner renders them (`ZN-M060`); a test of a cascade
   reaching rows watched from another owner (the code notes them, no fixture has such a path yet).
   First-user bootstrap per tenant: `zn tenant create` and `zn tenant token` (decisions 7.1 "First
   user of a tenant"). Follow-up, an announced zn-auth contract change: a per-session absolute cap
   that touching a session never extends, and a setup-only session scope that only the password route
   accepts, so the bootstrap token can do nothing but set the password. The `zn` CLI's planned
   commands not built yet: `zn docs`, `zn import`, `zn mcp`, and migration tests in `zn test`.
   Follow-up: `zn tenant token --reset-password` is recorded only as a warning on stderr; write a
   persistent `zn_audit` record once that table exists, and optionally a zn-auth "set by bootstrap"
   marker on the credential, so a reset is visible to the tenant's administrators.
   Module `base` is done (row above). Its follow-ups: the data-file checks moved into `zn-build`
   (`packages/sdk/src/data-check.ts`, logic constraints in data sandboxes `data-logic.ts` run by `sandbox.ts` `logicInSandbox`, sealed by `seal.ts`, over bounded requests (`ZN_BUILD_DATA_ROWS`, `ZN_BUILD_DATA_BYTES`); every
   `zn-build` run fails on a finding; #312, done); CI also runs `zn check` and `zn test` over modules/ through the CLI
   (`crates/zn-cli/tests/modules.rs`), next to `crates/zn-engine/tests/modules.rs` and the node:test
   logic tests; guard
   `created_by`/`updated_by` like refs now that `base:user` has read rules (background item 2): every
   reference model shows admin user ids to `base:user` callers who cannot read those users (rule 9),
   so keep it high. Also: `zn_install::bundle::check` trial-loads every bundle at install (a local
   probe on modules/base passed: hash, QuickJS load, exports), but nothing in CI runs it on
   `modules/*`: add `crates/zn-install/tests/modules.rs` looping over modules/ with two real calls
   (`companyAllowed` with nested `companies`, `currentUser` with a user id above 2^53), since the
   logic tests run under V8 only (zn-install's owner); the language of a recipient for documents and
   mail (`base:user_preference.language` is readable by its owner only, so a job or another user
   sending to someone needs a framework read of that one field, never the whole preference row);
   a tenant default language (empty means English today); a self-service path for a user's own `company` and `tz`, which must stay on the principal
   model that only admins write (a framework "switch company / set time zone" write limited to the
   caller's own row and to `$ctx companies`, or the current company kept per session); field-level
   read for a colleague's `login` (pii, shown to every `base:user` by the colleagues rule). Decided in
   the review: admins hold no rights on other users' `user_preference` (a user's workspace is theirs;
   deleting the user cascades). Done (#29): typed filter paths offer the system
   columns the engine filters on (`id`, `version`, `created_at`, `updated_at`, `created_by`,
   `updated_by`; SDK `SystemColumns`, `FilterPath`), so base's `member_companies` rule is typed on
   `Company` without `modelRef` (compiled manifest unchanged); administrators are account-wide
   (decisions 7.1) without a rule of their own: `base:admin` holds the read right on companies and
   users with no grant rule, so `rules_at` in `crates/zn-engine/src/compile/access.rs` gives it every
   row, proven by `base_access_matches_decisions` in `crates/zn-engine/tests/modules.rs` (TRUE for
   every operation). Follow-ups of #29, done for issue #314: typed `order` terms on system columns
   (`OrderTerm` and the order check accept them); system columns in `Path` for logic `reads` and
   logic constraint `depends` (the SDK refuses `tenant_id` at the root and checks a dotted path's head
   only; `zn check` refuses a bad tail, ZN-E137), while `embed` takes field paths only (`FieldPath`); one table,
   `SYSTEM_COLUMN_CLASSES`, pinned to the engine's lists by `packages/sdk/test/system-columns.test.ts`
   (decisions 4 "Filters").

## Background 4: Batch D: platform

4. Batch D: platform (jobs, files, mail, PDF, sequences, money/i18n, audit/history, webhooks, search
   providers for the launcher, AI + MCP). Egress is merged (#36); step 0a contract (`feat/contract-0a`, about half
   done) resumes now that the authoring contract has landed. Owner answered
   O1-O7 on 2026-11-25 (decisions 4 "Platform choices"); secrets can start with the key file.
   Mail M0-C4 (branch `feat/mail-sdk`, handoff kept in the private notes; decisions 4 "Mail
   definitions"): manifest `mails`, `mailboxes`, `capabilities.timeline` roles and action `sends`; SDK
   `mail(...)`, `mailbox(...)`, `ctx.after.mail` recorded as the `send_mail` op; zn check ZN-E300-E306, E308 and E309
   (E307 reserved), SDK ZN-M105-M108; the sales example's `send_quote` action and `quote_sent` mail.
   Tests: crates/zn-engine/tests/mail.rs (every code at its pointer), send_mail parsing in zn-runtime,
   packages/sdk/test/mail.test.ts. Merged (#3). Next (mail N1): the server applies
   `send_mail` (today refused with logic.contract), the limits (50 extra addresses, 200-character
   key) become operator settings, `at` gets a bounded far-future limit, and the host re-checks `sends`,
   the record's model and readability and the caller's mail roles. Mailbox writes of inbound text need the untrusted flag before any AI
   path reads them (AI contract, E251/E307).

## Background 5: Authoring contract

5. Authoring contract (owner, 2026-11-25; decisions 4 "Module authoring" and "Views"): merged (#40,
   c542d73; branch `feat/authoring`). Codes
   ZN-E230-E236, ZN-M047-M055, ZN-M092-M094 and ZN-H427. Built: one file per model with sections (SDK
   `model()` / `extend()`, field chains, glue, the per-record runtime, the typed registry); modules/base
   and every spec example moved to it; `formula`/`get` computes; the typed condition language, refusing
   JavaScript operators (ZN-M048) and anything outside the recorded-lambda grammar
   (`packages/sdk/src/grammar.ts`, ZN-M092: a helper's `===` or `?:` would record one branch); recording
   interprets the parse (`interpret.ts`) and runs no module code, a module file may give `today`,
   `always` and `never` no meaning but the SDK's (`shadow.ts`: every `.ts` file but tests read with
   TypeScript's own parser, after Node's own type stripping, as an ES module, in a bounded child
   process before the sandbox starts, which loads only the bytes whose SHA-256 the parent took;
   rev40h, rev40i), the sandbox's result carries an HMAC under a per-run key and only `finish` can
   exit, its Hmac is keyed before any module code runs and stream prototypes are frozen (rev40j),
   definitions are fixed when made (checked and recorded from one plain-data copy that runs no module code, a snapshot the build reads, bounded in depth and size by settings (depth at most 1,000, stack safe; an array counted by its length before its keys are listed), and a best-effort freeze; rev40j, rev40k), and the Node pin is enforced at build
   time (a version gate on `.nvmrc`'s Node plus a startup probe that every route to fd 3, the TCP
   handle's too, is refused; rev40i, rev40j), every module file loads as a `.ts` ES
   module (ZN-M094: no CommonJS, `.cts`, `.js`, test file), the loader's hooks (`hooks.ts`) fail closed
   on the importer and compare only strings computed before module code runs (in-thread: off-thread
   hooks need `--allow-worker`), the sandbox relies on `--frozen-intrinsics` plus `sealGlobals`
   freezing every other global and constructor prototype (`URL`, `TextDecoder`, ...; rev40h), and the
   SDK and the hooks use built-ins captured at load (`primordials.ts`); with the
   SDK's conditions, formula values, dates and `me` values branded so nothing else is taken, the SDK
   classes on the recording path frozen, conditions and formula values built only through private
   factories (exported as types only) with deep-frozen ASTs, proxy values refused and list values
   copied by index, and a formula field named like a formula value's member refused (ZN-M093);
   `follow` (checked in the engine and on Postgres, the spec example's lines follow their order);
   action `when` (ZN-H427), checked with the ids and then held by the batch load, which reads the
   records with `when` and `FOR NO KEY UPDATE` (no statement more when `reads` names an own field,
   one when it names none), so a record changed by another
   request is waited for (at most the writers' `lock_timeout`, then `409 ZN-H454`) and refused, also for an action that writes only other records, and a
   deleting action answers ZN-H427, never "not found"; action `writes` (ZN-E234/E235, enforced in the
   runtime and the server; present it is never empty, so it cannot read as "any field"); reads outside
   `uses` throw ZN-M052 at run time at any depth through relations; logic path lists bounded
   (ZN-E236: at most 64 paths per `depends`/`reads` list, each at most 4 fields long); `zn test` on
   model and lib files with `@znova/sdk/testing`; compute purity (ZN-M051); `zn new model` in the new
   style; module loading on its own deadline (`Limits::load_cpu`). Benchmarks measured, not gated yet
   (decisions 2.1, under load: per 10,000 records a formula 99 ms, a sum over 50,000 lines 265 ms, a
   check through a ref 204 ms, an action 115 ms). Open, decisions 11: the 1M-row fan-out benchmark with
   recompute above 10,000 rows as a job, and the authored benchmark as a CI gate (rule 20); computes
   inside actions; `writes` for creates; formulas in SQL (`Expr`, the next contract). Then the
   shipped-data cycle fix (two passes inside one transaction for files that reference each other;
   required-both-ways cycles refused).

## Background 6: Round trips (rule 17)

6. Round trips (CLAUDE.md rule 17; a bug to fix first, research in the private notes).
   Today on main: open a form 28-32 statements over 6 HTTP calls, a list page with count 16-17, create an
   order with 5 lines 37, update one field 10 (23 with computes), an action on 100 records about 311,
   plus 2 for sign-in on every request; every statement is planned fresh. Targets: form 1, list with
   count 1, create/update 1 (2 with sandbox computes or logic constraints), any action 2, sign-in 0 on
   a cache hit. Work: the statement counter gate first (zn-testkit), then composed reads, pipelined
   write sets with SQL verdicts (version, scope, refs), prefetch plans, prepared point lookups, the
   principal cache; fix the undocumented INSERT ... RETURNING row order (apply.rs). Latency budgets as
   CI benchmarks.
   Part 1, reads (merged, #38, 2faf65c; branch `feat/roundtrips-read`): the gate (`zn_sql::meter`,
   `zn_testkit::Budget`, one exact budget per endpoint in `crates/zn-server/tests/roundtrips.rs`);
   the principal cache per session (decisions 7.1 "Principal cache": 0 round trips on a hit, bound
   10 s); every read one statement (`zn_sql::query::Read`, `records/graph.rs`: a form with its lines
   and every display name 1, a list page with its count 1; `refs` lists every referenced record,
   `null` for a model without a display field (owner, 2026-11-28); decisions 7.1 "Reads as built"); point
   lookups prepared per reader with no extra round trip (decisions 8). Left from the audit: request
   pool timeouts (`statement_timeout`, `lock_timeout`, `idle_in_transaction_session_timeout`) and a
   cancel on deadline, and a response byte budget: one read may return 10,000 rows, each with up to
   1,000 related rows per related field (`RELATED_CAP`), so the answer needs a size limit and paging
   of related lists (both contract changes). Part 2, writes and actions
   (pipelined transactions, checks as SQL), follows the authoring contract.
   C5a answer budget, static part (merged, #45, 67c0d5c; branch `feat/answer-budget`; decisions 3 "No data caps"):
   zn-sql `Read::cells`, `MAX_ANSWER_CELLS` (250,000) and `ZN-S332` checked first in
   `Db::read`/`Tx::read`; zn-server default selection without `ref_many` on `search`/`read`,
   `related_limit` (1-1,000, default 50 on many, 1,000 on one), `422 ZN-H450` with a `limit` and a
   `related_limit` that both fit, group cells within the budget, the A1 gate (`tests/answers.rs`), a
   refused read sending 0 statements and the worst-case cells per route (`tests/roundtrips.rs`).
   Owner questions 2 and 6 use the recommended defaults, accepted by the lead for now.
   Release note (client contract change): `search` and `read` without `fields` no longer return
   `ref_many` fields (name them in `fields`); related lists on `search`/`read` are cut at 50 rows by
   default (`related_limit`, up to 1,000; `GET .../records/{id}?related_limit=n`), the cut named in
   `more`; a read whose answer could exceed 250,000 values answers `422 ZN-H450` with the fixes.
   SDK client types: `@znova/sdk/api` says `ref_many` is read only when named in `fields`; per-model
   record shapes come from the OpenAPI document (decisions 3 "No data caps", client types; merged (#357)).
   Also in the release note: a `limit` above 10,000 on `search` or `group` is now refused
   (`400 ZN-H402` at `/limit`) instead of cut to 10,000. Follow-ups: a write's answer (`write.rs`
   through `read::one`) still reads with `related_limit` 1,000, since `one()` drops `more` (CN 5.5
   wants 50 with `more`); a `ZN-H450` there answers after the commit (`write.rs:152`), so a client
   may retry a create that was committed; a generic `ZN-S332` mapping in `error.rs` for reads outside
   the record routes (today a 500); count `ZN-H450` per route (rule 20, with C5b); C5b (byte budget,
   streaming, memory in flight).
   The budget covers every `Read` only: `Select` and `Aggregate` are not budgeted. Callers with
   `limit: None` (review of #45, 2026-12-04), unbounded unless noted:
   zn-logic `load.rs:163` `pairs` (child and link rows of a batch's parents: fan-out), `effects.rs:287`
   and `:359` (rows referencing the ids, by a non-unique column: fan-out); zn-server `principal.rs:226`
   (a user's companies), `:270` (a user's roles), `:319` (every company of the tenant; gone, item 23),
   `records/apply.rs:550` and zn-install `shipped/load.rs:553` (the link targets of one source: one
   record's `ref_many`, at most `MAX_IDS` per write through the API, unbounded in the table);
   zn-install `shipped/store.rs:106` (every shipped record of the tenant), `roles.rs:136` (every role
   record), `record.rs:73` and `:283` (installed modules, one module's steps: bounded by what the
   manifests declare). Bounded by an id list on the primary key: zn-logic `load.rs:115`, `:392`,
   `effects.rs:388`, `:544`; zn-server `records/action.rs:138`, `links.rs:56`, `apply.rs:518`;
   zn-install `shipped/load.rs:238`. `group` is an `Aggregate` bounded by its `limit` (at most
   10,000 x 16 values); the exact `count` is one row.
   The C5a release note above is superseded by "No data caps" (item 11): nothing is refused for
   its size any more.

## Background 9: Scale (audit 3)

9. Scale (audit 3, 2026-12-05): production at scale with many tenants,
   very large tenants, many instances and many clusters. The owner decided Q1 (each cluster, a cell, gets
   its own 2^40 id range now), Q2 (opt-in `scale: "large"` hash partitioning by tenant into 16 parts; the
   change log, finished jobs and audit partitioned by time, partitions created ahead automatically), Q3
   (a small fixed set of reviewed `SECURITY DEFINER` functions returning only tenant ids and counts, the
   documented exception to rule 8) and Q6 (a separate `zn migrate` step in production, servers only check
   the schema version, single-machine self-host may migrate at startup); all recorded in decisions 2.3, 3,
   5, 7.1, 8, 11 and 12 as planned. Briefs (private notes): `cross-tenant` (X1, merged as #49, being
   reworked; C3 merged as #44), `cells` (P1 cell ranges early, before production
   data; then placement and the tenant move tool), `partitions` (after `order-index`, before
   `text-search`; then finished jobs by time), `migrate-out` (after `admission`, before `boot-sync`),
   `change-log` (the cursor that tracks in-progress transactions, before batch D R2's writer part),
   `scale-out` (trusted proxies before any multi-instance deployment; tenant-affine routing, Q4 decided
   2026-12-05) and `realtime` (NATS fan-out, Q5 decided 2026-12-05). Amended: W1 F1 (due listing through
   `zn_due_tenants`, lease indexes, spread of firings), W2 `waves` (`DdlOp::Function` comes from
   `cross-tenant`), W2 `formula-engine` (delta recompute for stored sums), batch D R2 and R6.
   `cross-tenant` (branch `feat/cross-tenant`, PR #49): built `DdlOp::Function` (`Security::Definer`,
   `Volatility`, the reviewed list `ddl::DEFINERS`, `ZN-S389`/`ZN-S391`), `DdlOp::CreatePartialIndex`, the
   `sql-0001-across` migration, `zn_sql::across` (`Db::due_tenants(after: Resume, limit, scan)` ->
   `Due { tenants, resume: Resume { ready, leases, schedules } }`, three halves each round robin with its
   own marker, the poller passing all three back; `Db::queue_depth`; `ZN-S390`), `ZN_ACROSS_ROLE` with the
   `ZN-H497` start check (also the functions' real owner and no other definer), and the jobs list in the
   CLI's migrations (decisions 7.1 "How it is built"). Review fixes of #49 compiled and tested (each half
   past a held tenant, buffers and the 0.3 point 4 numbers measured into decisions 7.1), then rev49b's
   (the start check finds the reviewed functions by signature and refuses anything else the across role
   owns, the function op drops old signatures, buffers after churn, the wrap path over 100,000
   schedules); next: re-review, then merge. W1 F1 `jobs-fair` switches its due listing to `Db::due_tenants` and merges after it. Open
   for W1 F1 (`jobs-fair` fixes them in code): the schedule half is fair only while every due schedule
   row of a listed tenant is moved past `now()` by the visit that follows (decisions 7.1). Held and
   suspended tenants keep it (next firing, `missed`); four paths still leave rows overdue: a tenant at
   its share is never ticked; a failed tick; a cron with no next firing, or a schedule the worker does
   not know; more than `scan` rows due at once.
   Ids generated always (#754, decisions 7.1 "Record ids are the framework's" and 5 "Ids generated always"):
   PR A made every identity column `GENERATED ALWAYS` bounded at 2^53-1, the framework tables by
   `sql-0021-ids-always` and every installed model table by the next plan (the release column `ids_always`, `install-0010-ids`), all
   but `zn_job` and `zn_cascade` (proofs: zn-sql, zn-install and zn-server `tests/ids.rs`); PR B
   flipped those two by `sql-0022-ids-always-jobs` once PR A was the release before (proof: zn-server
   `tests/ids.rs`), so every id is generated always.

## Background 11: Data is never capped (rule 18)

11. Data is never capped (owner, 2026-12-05; CLAUDE.md rule 18). Sessions: touch `last_seen` once 10%
    of the idle window has passed (decisions 8, owner question 20): done on `feat/fair-shares`
    (`ZN_AUTH_TOUCH_PERCENT`, decisions 7.1).
    The record API part (merged, #48, 44690e4; branch `feat/no-data-caps`; decisions 3 "No data caps", 7.1 "No cap
    on a user's companies"): pages cut to the answer budget before sending (`records/page.rs`, rows
    first, then related rows, 0 statements); keyset cursors (`zn_sql::keyset`,
    `records/cursor.rs`, `400 ZN-H457`) on `search`, `read` and `group`; one related list paged by
    `POST .../records/{id}/related/{field}` (1 statement); operator settings `ZN_ANSWER_CELLS`
    (`DbConfig::answer_cells`), `ZN_PAGE_MAX`, `ZN_RELATED_PAGE_MAX`, `ZN_COMPANIES_INLINE`,
    `ZN_CURSOR_MAX_BYTES`; `$ctx companies` above the inline bound as a membership `EXISTS` on the user's links. `ZN-H450` stays
    only for one record too wide with no related rows. Tests: `tests/answers.rs` (the A1 search and
    read walk 2,003 users and 1,000 ids, each once while the data does not change (decisions 3 says
    what a walk gives under concurrent change); real sorts walked 7 at a time match one big read;
    show more walks 1,200 links and 2,500 child rows; `limit` 10,001 is 10,000 rows or groups and
    `next`; one record too wide is `ZN-H450` with 0 statements), `tests/principal.rs` (5,001
    companies, the same counts as the array and as the `EXISTS`), zn-sql `tests/plans.rs` (a deep
    keyset page is an index range),
    `tests/roundtrips.rs` (pages after cursors and show more 1 statement, a bad cursor 0; every
    existing budget unchanged), engine `tests/modules.rs`, unit tests in `page`, `cursor`, `keyset`.
    Release note (client contract change): `search` and `read` answer `next` and take `after`;
    `group` answers `next` and takes `after` (groups were cut at `limit` with no sign before); `more`
    is now `{"<field>": {"<record id>": "<cursor>"}}` (was a list of ids per field); a `limit` above
    `ZN_PAGE_MAX` (10,000) is a full page and `next` (was `400 ZN-H402`); `related_limit` above
    `ZN_RELATED_PAGE_MAX` (1,000) lists that many and names the rest in `more` (was `400`), 0 is
    allowed; a read over the answer budget is a smaller page with `next` (was `422 ZN-H450`); a
    write's answer carries `more`, and so does `GET .../records/{id}`: a list named there was cut and
    must never be written back as the whole set; new route `.../records/{id}/related/{field}`
    (`limit` at least 1); `after` with
    `offset` is `400 ZN-H402` at `/offset`. SDK client types: `@znova/sdk/api` (`packages/sdk/src/api.ts`,
    merged (#357)) has `next`, `after`, the `more` shape and the route. route-limits keeps its offset cap
    (H461), now with `after` as the way past it; its keyset part and H465 are done here.
    **Required follow-ups** (data caps left, outside the record read API):
    - Done on `feat/waves` (item 12): `ref_many` writes take a delta form, `{"add": [...],
      "remove": [...]}` beside the whole set (decisions 3), so a record holds any number of links
      (`tests/answers.rs`, 5,000 links). Release note (client contract, additive): a `ref_many` value
      may be that object; `RefManyValue`, `RefManyDelta` and `RefManyCreate` in `@znova/sdk/api`, merged (#357).
    - Done on `feat/fair-shares`: `/auth/me` lists at most `ZN_COMPANIES_INLINE` companies with
      `companies_count`, `companies_more` and `companies_after` (the last id listed when more
      follow); the client reads the rest by keyset (`id > companies_after`, `id in $ctx companies`,
      sorted by id) through a search of the company model (`roundtrips.rs` CELLS bounded). Release
      note (client contract, additive).
    - Next, its own contract PR after `feat/fair-shares` (lead, 2026-12-12): logic params.companies:
      inline up to ZN_COMPANIES_INLINE, above that `companies: null` + `companiesCount` and a paged
      companies handle for logic that must enumerate (never a silent cut; membership checks use
      me.companies conditions -> EXISTS); SDK Params type + server together
      (`records/apply.rs:73`, about 1 MB at 100,000 companies today).
    - Actions take at most 1,000 ids (`records/action.rs:86`, `records: many`): an action over every
      record a filter matches runs as a job (C4b-C4d fan-out).
    - Input limits that are named constants, not yet operator settings: `MAX_IDS` (1,000 ids in one
      request), `MAX_HOPS` (4): move them to `ZN_*` settings with route-limits' body caps (`group`'s
      `MAX_TERMS` is `ZN_GROUP_TERMS` now, beside `ZN_ORDER_TERMS`). `MAX_LIMIT` (10,000, the
      renderer) is the ceiling of `ZN_PAGE_MAX`. The caller filter limits are settings now
      (`ZN_FILTER_NODES`, `ZN_FILTER_LIST_VALUES`, `ZN_FILTER_VALUES`; decisions 3, beside
      `ZN_ORDER_TERMS`).
    - The principal reader still loads a user's companies whole (`principal.rs`, an unbounded
      `Select` of the user's own links, needed by `Ctx::for_user`): `bounded-selects` must not cap it.
    - Metrics (rule 20, with `obs`): pages cut to the answer budget, `ZN-H450` and `ZN-H457`, per
      endpoint and tenant.
    - Raise the `ZN_ANSWER_CELLS` ceiling (2,500,000): answers stream since C5b; it waits for the decoded size per value to be measured.
    - A nullable leading sort key gets no keyset range (its nulls sort last, outside any `>=`), so a
      deep page on it among the values filters in index order from the first row (inside the null
      group its order's index starts at the nulls, SQL-5): a split scan (the values, then the nulls)
      with `order-index`.
    - The framework sweep (#561, from the code review of 2026-12-24b): one page per part per `zn.sweep` job
      (sessions, failed sign-ins, finished jobs, request keys) and a keyed follow-up for the full parts, instead
      of a delete loop inside one job transaction; the keep periods and the page are settings
      (`ZN_JOBS_KEEP_DONE_H`, `ZN_JOBS_KEEP_DEAD_H`, `ZN_JOBS_SWEEP_PAGE`; decisions 2.3 "The session sweep"). Open: indexes for the
      sessions and failures pages (#578).
    - Job bounds (#472): payloads and idempotency keys have a size limit (`ZN_JOBS_PAYLOAD_BYTES`,
      `ZN-J712`, `ZN-J730`) and a schedule's logic calls keep the job's deadline (decisions 2.3). The start
      test of the limit has its own test binary, since the process's value is set once, and so does the
      test that a `zn` command applies it (`ZN-J731` on a second value).
    - Failed builds back off (#559): an engine thread refuses a (tenant, module) whose runtime failed to build,
      `logic.unavailable` with no build, for a window of 1 s doubling up to `ZN_LOGIC_LOAD_BACKOFF_MS` with up to
      a fifth of jitter (`crates/zn-runtime/src/pool/failed.rs`; decisions 2.1 "Failed builds back off");
      `zn_logic_loads_total{kind="build_refused"}` counts the refusals. The refusal carries the rest of its window
      (`LogicError::retry_after`); an install's recompute page waits it out once and tries the same page again, and a
      second refusal fails the step, resumed by the next run (decisions 5 "Recompute pages").

## Background 12: Open work of 2026-12-08

12. Open work (2026-12-08): PR #49 (`feat/cross-tenant`, X1: the reviewed cross-tenant functions and the
    `zn_across` role, decisions 7.1, rule 8), review fixes compiled, waiting for re-review; `feat/jobs-fair` (F1, job fairness on
    `Opening` and `DbConfig::jobs`, then the due-tenant listing from #49), no PR yet; the design prototype
    (item 7, `design/desktop-prototype`). After them: the rest of item 9's briefs (`cells`, `shares`, `waves`,
    `formula-engine`, `route-limits`), the required follow-ups of item 11, and C5b.
    C5b (`answers-stream`, branch `feat/answer-stream`, PR #67, 2026-12-12/13; decisions 3 "Bytes
    and memory in flight", 8): reads answered row by row from the driver's row stream (zn-sql
    `db/read.rs`), each row counted as the JSON the server writes from it (`db/read/size.rs`: values
    exactly, keys once per read from the longer of the column's name and the name written
    (`query::Read::names`, so a renamed field counts its new name), decimals from their header
    before decoding and their text charged first, record braces, `refs` entries, `more` and
    `next` cursors and `deferred` entries from bounds; the server checks every answer's body
    against its count),
    a page ending before the row that would pass `ZN_ANSWER_BYTES` (16 MiB) with `next`, a first row
    over it alone fitted (related rows that fit, the rest in `more`; its largest values that are not
    sort keys left out: `null` in the record and their own bytes in a top-level `deferred` side table,
    also on a write's answer), never refused for size; answer memory per pool (`db/memory.rs`,
    `ZN_ANSWER_MEMORY` 256 MiB in 64 KiB permits of `zn_fair::Fair`, a tenant at most half, the first
    permit before sending: `ZN-S335`, `503 ZN-H452`, 0 statements; a row charged its wire bytes plus
    twice the larger of its wire bytes and its JSON, the JSON and nested values after decoding, so
    a numeric row holds about five times its wire bytes), owned by the response bytes until hyper frees them (`records/json.rs`,
    `Bytes::from_owner`); the job and install pools take the same settings; answers written in one
    pass with the same bytes as the value tree (every zn-server test response checked);
    `Db::read_list` and `Db::groups`; a scanner kept on a statement error and dropped (counted,
    `LaneStat::cut_drops`) on a cut or a stop on this side; the prepared cache keyed by a 64-bit hash
    under its own random keys, an O(1) segmented LRU (audit2 B2), selections in field order (audit2
    B1). Closes audit2 A1 (dynamic part), B1, B2 and audit 2.1. Tests: zn-sql `tests/stream.rs` (at
    the byte limit and one byte under it, a reader answering behind a cut read, a cut scanner gone
    from `pg_stat_activity` (polled up to 30 s), deferred values charged to memory, `ZN-S335` with
    nothing sent and a tenant at most half, control characters counted as JSON, groups cut before a
    cursor that would not fit, a decode error, a
    statement timeout and a caller gone mid-stream giving back memory and scanner), zn-server
    `tests/answers.rs` (100 records of 1 MiB walked by `next` on search and on a read of their ids,
    deferred values on search, GET, a write's answer and show more, pages of control characters
    within the budget as JSON with memory covering the body, 100 integer fields of long names and
    a page of long decimals walked with every body within the budget (twenty fields renamed to
    63-byte names), side tables of many small related values with refs, `more` and `deferred` and
    pages of 3,000 small groups within the budget, money values of `1e-16000`, groups and tied NULL sort keys cut by
    bytes walked to the end, a fitted record's list walked through `related`, memory held until the
    body is freed, `503` with `Retry-After`) and `tests/memory.rs` (17 concurrent maximal answers
    within the tenant's half, resident memory sampled). Release note (client contract): a page may
    end before `limit` with `next` when its rows pass `ZN_ANSWER_BYTES`; a value over it reads
    `null` and is listed in `"deferred": {"<field>": {"<id>": <bytes>}}`; `503 ZN-H452` also means
    the answer memory stayed full.
    **Next, high priority (right after C5b):** deferred values get a field read route (substring chunks
    over keyset or a server cursor in zn-sql), a route budget and rule 19 tests; then the `deferred`
    side table gains an `href`. A byte-cut range read keeps its scanner (a portal with a row limit or
    a query cancel instead of a dropped connection, decisions 3 "Cut short"; today each cut costs a
    reconnect, about 5 ms on the dev Postgres, 10 to 20 ms with TLS and SCRAM). Also: raise the
    `ZN_ANSWER_CELLS` ceiling once the decoded size per value is measured; answer bytes, memory and
    cut drops per endpoint and tenant as metrics with the observability work (`Db::answers` and
    `Db::lanes` expose the counts now); charge the `refs` and `more` side tables; a byte budget for a
    wave's `Read` items.
    Observability PR 1 (`obs`, branch `feat/obs`; audit2 K, audit 6.1/6.2, owner answers 21-28,
    decisions 8 "Observability"): merged (private #63, f5bf81e): the `zn-obs` crate (ids, context, database hook,
    registry, Prometheus text, sources, log queue, process figures, benches); zn-server `observe.rs`
    (a scope per request, HTTP metrics, `zn-request-id`, `"request"` in error answers) and
    `metrics.rs` (the operator listener) built, live tests in `crates/zn-server/tests/observe.rs`;
    gates added (the check_repo stats rule, `tools/bench.py` with its baselines and the CI `perf` job,
    the deny bans); docs (decisions 8 "Observability as built", 10, 12 Monitoring). Merged (#63); the
    perf job runs `tools/bench.py check` against committed baselines. Review fixes (2026-12-13): slow
    statement logs carry no bind parameters (`log_parameter_max_length=0`); `Db::waves` exported
    (`zn_db_waves_total{pool,outcome}`); the stats rule reads any `pub fn x(&self) -> XStats` and wants
    the call and the `Stats` type in code, not comments; the scrape token is checked before the rate,
    refused scrapes have their own budget, the window is a `Limits` field; text logs redact like JSON;
    the answer codes are read from `docs/error-codes.md` at startup; route ids by one hash lookup; the
    request line, the scrape and the log queue made cheaper (the queue's deques are reused, so its heap
    blocks are deterministic); a `zn-server/layer` bench (observation around a stub router).
    Audit2 K is done for every source the server holds; known gap: `EgressShares` (no `Egress` in the
    server yet, decisions 8 "Observability as built"). Audit 6.1 (request metrics, statement counts per
    route) and 6.2 (the deterministic perf gate) done; latency ceilings, spans, logic, egress and job
    metrics are PR 2. The perf baselines hold the post-fix numbers (decisions 8 "Observability as
    built", budget against measured). Next: re-review, then merge.
    `feat/waves` (W2 C4a, 2026-12-11; decisions 8 "Waves", 5 `sql-0002-guard`): zn-sql `Wave`,
    `Db::write|open`, `Tx::send|finish` (one round trip per wave, the commit rule, `Outcome::Unknown`
    on a lost `COMMIT`), `Guard`/`Lock` verdicts in SQL through `zn_guard` (`ZNV01`-`ZNV06`,
    `ZN-S316`, `S317`, `S330`, `S334`; S331 and S336 released unused: S329 and S328 cover them),
    `DbConfig::lock_cap` and the server's `ZN_LOCK_CAP`, the `sql-0002-guard` migration in the server
    and CLI lists, and the `ref_many` delta form (item 11). Nothing in the server writes through waves
    yet (C4d); route budgets unchanged, plus a delta case. Review of #55: whole-set link writes never read the
    links (`zn_sql::query::KeepLinks`), one readable check per target model, the join sends nothing
    behind a request the client could not queue, `MAX_LOCK_CAP`. Next: C4b (array writes, version verdicts, id blocks), C4c,
    C4d; when C4d wires `Tx::recompute` into a route, its budget goes into `roundtrips.rs`.
    `feat/idempotency` (2026-12-12, merged as #59 in the earlier private repository, follow-ups #64; design in the private notes with the owner's answers A1, B1, C1; decisions 3 "Request
    keys" and "Unique conflicts per row"): zn-sql `request_key` (`zn_request_key`,
    `sql-0003-request-keys`: claim, finish guarded by `zn_guard`, look-up, sweep), `collisions`
    (unique conflicts per row in one statement), `ColumnType::Bytea`, `Check::Octets` and
    `Item::Fixed`; zn-auth `token::sha256_parts`, `random_bytes`; zn-server `records/key.rs`
    (`Idempotency-Key` on the four write routes, `ZN-H470`-`H473`, the `ZN_IDEMPOTENCY_*`
    settings, `ZN_IDEMPOTENCY_CLAIM_WAIT_MS` in the opening, `KeyMeter` per route), the key
    sweep in `zn.sweep` (one batch per job, a follow-up while full), `conflicts` on `ZN-H416`.
    Review of #59: refused-before-claim replays tested (a link turned unreadable, another body, an
    action whose `when` no longer holds), a deterministic `ZN-H472`, creates store the children's
    field names instead of their ids (no `ZN-H473` on creates), principal cache told on replays. Tests: zn-sql
    `tests/request_key.rs`, zn-server `tests/idempotency.rs` and the keyed budgets in
    `roundtrips.rs`. Follow-up tests (`test/idempotency-followups`): a replayed create with children
    equals the fresh answer (also at 1,000 children, the most a write sets; a create's answer never continues in `more`, since the one-record page is at least that), a replayed update and
    action drop the cached principal again (`tests/principal.rs`), and `KeyMeter::snapshot` per
    route after a claim, replay, mismatch and in-flight refusal. Exported per route since review
    2026-12-19 (`zn_idempotency_requests_total`, `zn_idempotency_claim_seconds_total`; #103). Next, kept queued (owner C, 2026-12-11): per-row unique conflicts for
    multi-row UPDATE (an action's write set of updates), the same statement with a self join for
    unchanged key columns. Applying an `ai: confirm` proposal sends `proposal:<id>` as its key and
    MCP tool calls `mcp:<call id>` when those channels land. Also next: a write rate limiter
    (rule 19: replays are rate limited; none exists on writes today).

Rules and tooling (2026-11-28): CLAUDE.md rule 21 and docs/decisions.md section 12, the system design
toolkit with a status per concept; the reviewer agent checks rules 17-21.

## Background 7: Design prototype

7. Design prototype: the owner's private design folder beside this repository (never part of it), worked on with
   the owner on the laptop. Desktop and phone are prototyped there; what the backend must provide for it is kept
   in `docs/design.md` "What the framework must provide" (updated 2026-12-24).

## Background 8: Frontend phase

8. Frontend phase after the backend milestone: the client is built from the design prototype (its open needs in
   `docs/design.md` get their decisions first), then `zn ui`; then the held UI-realtime functions.

## Background 10: Required, not optional

10. **Required, not optional** (owner, 2026-12-05: "dynamic at any cost"): per-currency rounding. Money formulas use
    a fixed decimal scale for now; the decimal places must come from the record's currency (decisions 4, R3).
    Designed in decisions 7.20 (2026-12-23, Next 44): `scale: "currency"`, built by its MO0 to MO2.

## Engine contract changes during batch B (section of the status file)

- Caller conditions on a `ref` treat an unreadable target as empty; sorting on a `ref` needs every
  target readable, default orders may not name one (`ZN-E175`). Recorded in decisions 7.
  Grouping on a `ref` lives in the server (`records/group.rs`): it calls `sees_every_target_of` for
  every `ref` group key and counted field and refuses hidden targets (`ZN-H421`); an engine
  aggregate compile, when it comes, must do the same. Follow-up: once `zn-sql` `Aggregate` can group
  by an expression, put hidden targets into one null group instead of refusing. Record reads return
  null for a hidden `ref` in the HTTP API (`links::hide`); every other channel must too. `created_by`/`updated_by` are user ids compared
  and sorted without a guard: guard them like refs once module `base` gives users read rules.

## Tooling and release checklist: Tooling (this machine)

- Node: the repo pins 26.15.1 in `.nvmrc` (`nvm use`); the machine default stays 26.8.2 because global CLIs live there.
- `.claude/settings.json` (committed) re-injects this file at session start and after every compaction,
  and regenerates `docs/generated/code-map.md` (`tools/code_map.py`): a per-file overview for agents.
- Code navigation: the typescript-lsp and rust-analyzer-lsp plugins (local settings; rust-analyzer from the
  pinned toolchain) give go-to-definition and find-references.
- CI runs on GitHub-hosted runners only. The repository has been public since 2026-12-14, so the minutes are
  free; the self-hosted VM runner `znova-vm` is retired and `ZN_RUNNER` is gone from `ci.yml`.
- The public repository starts at the same `main` as the private one, so commit hashes are unchanged. Pull
  requests #1 to #67 mentioned in this file live in the private archive `znova-private`; numbers start again
  at #1 here. Licence then: PolyForm Strict 1.0.0; since 2026-12-29 the core is commercial and the SDK and `spec` Apache-2.0 (decisions 9, `LICENSING.md`).
- Personal `.claude/settings.local.json` turns off unrelated plugins and skills (SEO, video, marketing
  design, the minimal-code mode, other-domain skills), and enables typescript-lsp, rust-analyzer-lsp, security-guidance and
  context7 for this project only.
- TypeScript 7 has no tsserver: `~/.local/bin/typescript-language-server` is a shim to `tsc --lsp --stdio`.
- security-guidance reviews commits only (`ENABLE_STOP_REVIEW=0` in the local settings); each review
  counts against the usage limit.

## Release checklist: Private research

Research reports and agent handoffs live in a separate private repository kept beside this clone, never part of
this one. It is committed and pushed whenever a report or handoff changes.

## Release checklist (later)

- Done 2026-12-14 with the move to a public repository: branch protection on `main` (the five CI checks
  required, no force push, linear history), the licence (PolyForm Strict 1.0.0 then; decisions 9 for today's), private vulnerability
  reporting, secret scanning with push protection, and approval before workflows run for outside contributors.
- Crates stay unpublished (`publish = false`); decide per crate when a release is planned.
