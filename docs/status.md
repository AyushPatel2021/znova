# Status

The living plan: where the work is, what comes next, and what the owner decided. Read it at the start of
every session and after every context compaction; update it in the same commit as the work it describes.
`decisions.md` says what was chosen, `structure.md` says where things go, this file says where we are.

Finished history is in `docs/status-history.md` and each item's detail (`(detail: Next 21)`) in `docs/status-detail.md`; neither is
injected, read them only when needed. A new work item gets a GitHub issue (see "Work queue" below) and, if it
needs more than the issue holds, its detail in the detail file; a finished item moves to the history file.

## Autopilot mode (read first, also after every compaction)

The owner is not present while the autopilot runs the lead. The rules (also in CLAUDE.md, "Autopilot mode"):

1. The owner cannot answer. Never ask a question in the chat or with `AskUserQuestion`, never wait for an
   answer and never stop other work for one.
2. Decide yourself with your own recommendation, as long as quality is not compromised, no data is capped
   (rule 18) and speed stays at the top. Record the choice and its reason in `docs/decisions.md` as usual.
3. Only a genuine owner decision (a real preference, money, a risk to the owner, an action outside the
   repository that cannot be undone) goes into the private owner-questions note under a dated "Open" heading,
   with a recommendation. Then continue with the next unblocked item. Everything else you decide.
4. Framework migrations and module version bumps never need the owner (owner, 2026-12-15, drops and contracts
   included). Keep `docs/decisions.md` section 5, the tests and the reviewer's check, and write it in the notes.
5. Use the whole usage window: idle below the soft limit is waste, so take the next unblocked item of the lead's
   queue. The autopilot nudges an idle lead.
6. A permission prompt that was declined was declined by the autopilot, never by the owner (it declines only
   unsafe ones and says so). Never read a rejection as an owner decision: find a safer way, or note it and go on.
7. The bar for every decision taken in the owner's place: no compromise on quality, no cap on data, speed at the
   top. Never trade one of them away to avoid a decision.

## Work queue: GitHub Issues (since 2026-12-22)

Open work lives in GitHub Issues on this repository (owner, 2026-12-22), in five milestones worked in this order
(owner, 2026-12-31; decisions 9 "Milestones"):

1. **Backend core** (current): models, logic, access, search, money, view contracts, every P1.
2. **Framework services:** files, import and export, mail, PDF, automations, webhooks, privacy, AI, portal, voice.
3. **Framework frontend**, beside the services: the shell, views, widgets, sign-in pages.
4. **Base module**, growing with the frontend: contacts, companies, settings and their screens.
5. **Framework finish:** small follow-ups, speed, the security review, and what mostly serves a hosting product.

A finding goes into the milestone it belongs to; it enters the current one only when it gives wrong data, loses data or
leaks data. Within a milestone the order is dependencies first, then P1 by risk, then speed and polish. Start every window from
`gh issue list --label P1 --state open` (then P2 and P3, by area), never from memory.

- Labels: priority `P1` `P2` `P3`; area `sql` `engine` `server` `auth` `runtime` `jobs` `sdk` `ci` `docs` `ops`;
  kind `feature` `bug` `perf` `review` `routine`; `blocked`, with the reason in a comment.
- Every pull request links its issue (`Fixes #n`) so the merge closes it; only a docs or tooling PR may have none.
- An agent that stops mid-item comments on its issue: where it stopped, the branch. At wind-down every issue in
  flight gets a status comment.
- The repository is public: no security finding, owner question or private path in an issue, PR or comment
  (they stay in the private notes or a private security advisory). Check every body with
  `tools/guard.sh --text FILE` before posting, and never mention anyone.
- Each issue names the item it came from ("Next 21", "Background 9"); the item's detail stays in
  `docs/status-detail.md` under that heading, and the numbers stay because decisions and reviews cite them.
  Finished items are in `docs/status-history.md`.

The owner's standing order (2026-12-14: "whatever is best for speed and good in design"): each issue is its own
pull request in the standard flow, with its docs in the same commit. One compiling Rust builder at a time with a
TypeScript builder beside it (on the VM up to two Rust builders, owner 2026-12-22); a branch that waits for a place is
compiled and tested on a hosted runner with `tools/branch_check.py` (#1090). Speed issues are measured
before and after (statement counts, bench gate numbers, memory); a cache or a rewrite is never built on a guess.
Migrations and module version bumps do not wait for the owner (owner, 2026-12-15; CLAUDE.md "Autopilot mode").

In flight: nothing tracked here; open work is the P1 issue list.

## Owner preferences (standing)

- **No compromise on code.** Strict types, every lint clean, tests for all logic, root-cause fixes only.
  Never weaken a check to get green.
- **Speed is a feature** everywhere: request path, database access, UI and build.
- **Built structurally** (owner, 2026-12-29): general mechanisms in the contracts, never a special case for one
  model, field or screen, and no hard-coded names (decisions 1).
- **Plan is approved.** The owner approved the whole plan (decisions + structure + phases) on 2026-11-20
  and does not review each step; ask only when a decision is genuinely theirs.
- **Design goes flow by flow.** Before each UI flow the owner brings design inspiration (apps, look and
  feel); nothing visual is designed ahead of that.
- **Own design and motion.** Components, layout, tokens and animation are our own code, kept as light and
  fast as possible. Icons and other assets may come from outside sources.
- **Parallel agents are welcome** for independent work; keep batches small enough to finish inside one
  usage window, commit WIP often.
- No ticket IDs for this project.
- **No fixed line limit** (2026-11-22): files are split by feature and kept readable; the guard no
  longer counts lines.
- **Office hours** (2026-12-23): a usage window that runs into office hours (10:00-19:00) on a weekday is used
  before 10:00 with 20% of the window for each hour of it before 10:00; morning batches are sized to finish and
  hand off by then.
- **The owner's standing job (2026-12-14): the repository is public and it stays tidy and safe.**
  - Every change goes branch, pull request, reviewer agent, green CI, squash merge. Nothing goes straight to `main`.
  - GitHub Actions grow with the code: a job or check lands with every feature (module builds, `zn check` and
    `zn test`, the perf and security gates, each new crate). Actions are pinned by commit SHA and upgraded as far
    as the 7-day cooldown allows. Use caching, path filters and concurrency groups. Every job is fast and green;
    a red or missing check is a bug to fix first.
  - CI is GitHub-hosted only: never self-hosted runners, never `pull_request_target`.
  - Nothing private in the repository: no email but the owner's public one, no IP addresses, tokens, local paths,
    private notes or handoffs.
  - `main` is protected: required checks, linear history, squash merge through a pull request only. Push
    protection is on: a blocked push is fixed (remove the secret), never bypassed.

## Backend milestone (owner, 2026-11-20)

"Backend core" is finished before any frontend work; the services and the frontend then run side by side (owner,
2026-12-31, before: the whole backend first). Someone given the framework can write a complete module and it works. Core
and platform:

- **Core:** every field kind and relation; create, read, write, delete, search, count, group; stored
  computes, defaults, constraints, actions; access and record rules on every channel; module install,
  upgrade and migrations; HTTP API with login and sessions; multi-tenancy; the `zn` CLI; module `base`.
- **Platform:** jobs and schedules, files, mail out and in, PDF reports, sequences, money and i18n,
  audit and history, webhooks, AI runtime and MCP.

**Held for the frontend.** Functions whose purpose is live behaviour in the UI are built only after the
frontend exists, and are listed here before the backend is declared done:

- edit handlers (form values recomputed while the user edits);
- live (non-stored) computes previewed in the form before save;
- client-side evaluation of view conditions (visible, readonly, required);
- realtime subscriptions from the browser (the server side of the change feed is backend work).

## Engine contract changes during batch B

A hidden `ref` target reads as empty or null on every channel. Open follow-ups: hidden targets into one null group,
`created_by` guards (detail: Engine contract).
Caller checks (#783; decisions 2.2 "Caller checks"): the contract and the SDK half (`model()`'s `caller` form in
`caller.ts`, typed to the written row's own stored fields, `ZN-M200` to `ZN-M202`) are in; the engine half
(`Constraint::Caller`, the schema's `caller` branch, `zn check` `ZN-E540` to `ZN-E543` in `check/callers.rs`,
`spec/vectors/checks.json`) is in; the server half (one read of the first failing written row per check,
`zn_sql::render::failing`, judged in the write's transaction by `zn-server`'s `records/callers.rs`,
`422 ZN-H950`, tests in `tests/callers.rs`) is in.
Parked jobs (#753; decisions 2.3 "Parked jobs of a suspended tenant"): `zn_job.state` gains `parked` and `held`
(`jobs-0010-parked`; `held` is #749's, written by nothing yet); a suspended tenant's lease parks its other jobs and
`zn_jobs::Unparker` (`park.rs`, tested in `crates/zn-jobs/tests/parked.rs`) makes them ready again once it is
admitted, after each read of the suspended tenants (`zn_server::jobs::Unparking`, `crates/zn-server/tests/parked.rs`).
A date compared with a datetime is its local midnights in the caller's zone, each date in its own offset (#810;
decisions 7.1 "A date's midnight in its own offset"): `Ctx` carries the zone and the compiler emits `Cond::Local`,
resolved by Postgres's zone data in `zn-sql`'s `render/bucket.rs` (its gap and repeated-hour rules pinned in
`tests/local_time.rs`), which VK2's date buckets (#601) grow.
Cascade part 3b step 1 (#833; decisions 2.2 "The install's own references"): the install's recompute pages and shipped
loads check the references their logic sets against records a delete job is deleting and pass the tenant over on a
hit, a held tenant excepted (`crates/zn-install/tests/cascade_refs.rs`). Step 1b: the schema half's one edge key
hold is proven to span only the foreign key stage (decisions 5 "The install waits for delete jobs"), with the walk's
poll and the contract lock's waits counted. Step 2 (zn-sql, inert, nothing calls it yet; decisions 2.2 "The query
model of the delete job"): `Cond::Cascade` with the hiding term `Without` and the `ZN-H446` probe `NotRelied`, the
overlay read `OverlaySelect` (`ZN-S398` out of shape) and `zn_sql::cascade::encode`, each probe one index probe per row
(`crates/zn-sql/tests/cascade.rs`, beside 100,000 value rows). Step 3: users' credentials go in one keyed delete for
any number of users (`zn_auth::credential::remove_users`; decisions 2.2 "Removing users"), the record write path's
user delete included. Step 4 (decisions 2.2 "Outside writes meet the delete job"): records, actions and schedules
read a hiding job's tree as gone in their computes and constraints, lock each settle page's due rows before probing
them, and a write making a relied row due (changed or not) answers `409 ZN-H446` with `Retry-After: 5`; a schedule
page waits and gives up after `ZN_JOBS_RELIED_GIVE_UP_H` (`crates/zn-server/tests/cascade.rs`). Step 5a (zn-jobs and
zn-sql, inert; decisions 2.3 "Bulk jobs", 2.2 "The delete job's statements (part 3b step 5a)"): the bulk runner
(`zn_jobs::BulkHandler`, pages committed one by one inside one lease, `crates/zn-jobs/tests/bulk.rs`), the delete job's
statements in `zn_sql::cascade` (the typed cursor, the start, the walk, the fence, the phase move, the clean-up, the
route's read; `crates/zn-sql/tests/cascade_job.rs`) and `sql-0023-cascade-walk`. Step 5b, its zn-sql half (decisions 2.2
"The delete job, part 1 continued"): the phase move refuses a dead queue job's delete job before its point of no
return and counts it (`zn_cascade_refused_total`), `ZN_CASCADE_LIVE_JOBS` bounds a tenant's live delete jobs in the
start's one statement, and the jobs route names another user's job ahead by nothing. Step 5b, its server half
(`crates/zn-server/src/cascade/`): what a job of each root model relies on (the foreign keys Postgres must hold and the
walk edges, from the registry), the start, the handler and the jobs route. Steps 6 and 7 follow the part 3b plan. The 2026-12-29 area review's fixes, merged in #948 (decisions 2.2 "The first
generation and the page bound", "Dead queue jobs of refused and finished jobs, and the sweep"): a job whose first walk
stamps nothing passes its fence (#933), a walk page counts its sources so it sends at most 1 + e statements (#935), the
hourly sweep's `cascade` part revisits dead delete-job queue jobs with a doubling backoff and at most
`ZN_CASCADE_REVIVALS` revivals (#934), #936's items 1 to 5 and 7, and a test flake on a dropped lock holder (#946).
A start the gate or the live job cap refuses rolls the caller's transaction back and keeps the dead jobs its statement
refused by refusing them again alone in a fresh transaction, only when there were any (#954).
Money and languages, the contract (MO0, #428; decisions 7.20): `capabilities.currency`, `scale: "currency"`
(`FormulaScale`, `ResultScale::Currency`), `principal.language` and a module's source `language` in the manifest,
the schema and the SDK; `zn check` `ZN-E470` to `ZN-E474`, `ZN-E478` and `ZN-E479` (`check/money.rs`,
`registry/currency.rs`, each code tested in `zn-engine/tests/money.rs`, the SDK's half in
`packages/sdk/test/money.test.ts`); the spec examples' base declares the currency capability, and `modules/base`
0.6.0 (MO0b) declares it and `principal.language` (`base:user_preference`, `language.code`). The `currency`, `fit`
and `recut` vector groups are in `spec/vectors/formula.json` (MO1v), and both evaluators pass them: the bundle's,
reading the decimals through the money context the build passes (`records.ts` `FormulaMoney`, `glue.ts`
`decimalsPath`, MO1b), and the Rust one (`zn_logic::formula::eval_money` with its `Money` context), with `zn check`
accepting the derived decimals path in `depends` and refusing money inside a nested sum (`ZN-E472`) (MO1a). MO2a
(zn-sql): the money functions of `sql-0018-money` (`zn_sql::money`), the currency cut in SQL (`Expr::Money`,
`Scale::Currency`), the write check and re-fit in inserts and updates (`Fit`, `render/money.rs`) and the run-time
currency checks of `Recompute` and `Adjust` (`Mix`, `AdjustMix`), proven by the `currency` and `fit` vectors, the
exact SQL of each form and by hand on Postgres (`crates/zn-sql/tests/money.rs`), with the page that re-cuts money
stored before the fit (`Tx::recut`) and a bench of the cut's render (`zn-sql/currency_cut`). MO2b (the wiring): the
formula compiler renders the currency cut and the mix check (`zn_engine::compile::formula`), and every write path asks
`zn_engine::money::fits_deferring` which money its statement fits (`ZN-H873` for a currency's decimals named by an update,
`ZN-H872` for decimals outside 0 to 18); an action's money argument is fitted in Rust (`zn_logic::money::fit`) to the
decimals its currency argument's row holds, read with every `ref` argument of the action in one statement (#955), and shipped data keeps a currency's own decimals
(`ZN-H877`, logged). The data half re-cuts money stored before the fit check on every data-half run
(`zn_install::money`, in `SOURCES`, `SYNC_VERSION` raised), to be removed once every installation ran it. A switch
re-fits computed amounts after the recomputes, and the stored-values step locks only the rows it re-cuts (#937,
#939). Next: MO2c.
The SQL formula path (formulas in the write statement, `Recompute`, `Adjust` and their mix checks) is built but not
wired: the bundle computes formulas and sums in the settle (#938). A built module refuses a formula total over
two currencies (`ZN-H871`), since base 0.6.7 and the sales example 0.2.9: the build derives the currencies each sum
compares into `depends` and the money context (`currencyReads` in `glue.ts`, `mix_paths` in `check/money.rs`). An
install keeps an older mixed total as stored, counted and logged, and holds the tenant only when the total is new
(#996).

Aggregate share (#606; decisions 8 "Aggregate share"): a group or an exact count takes a slot of the request pool's
`zn_fair` share first (`zn_sql::db::aggregate`, `ZN_AGGREGATE_*`, `ZN-S337` answered `503 ZN-H731`), so one tenant's
aggregates never hold the scanners every list needs; insights reuse it (decisions 4.1 part 5). Tested in
`crates/zn-sql/tests/aggregate.rs` and `crates/zn-server/tests/aggregates.rs`.
Grouped records read (#602, VK3 PR 1; decisions 4.2 part 3): the group route's `records` part, one statement
(`zn_sql::query::GroupedRead`, `render/grouped.rs`, `Db::grouped`, decoded in `db/read/grouped.rs`), served by
`zn-server` `records/grouped.rs` (search's fields, order and joins; cut by `page::fit_grouped`), indexed by a
view's default grouping (`zn_engine::paths` `grouped.rs`: its shown terms, then the default order), tested in
`crates/zn-sql/tests/grouped.rs` (answers, the byte cut, the plans: one index range per group, the null group too)
and `crates/zn-server/tests/grouped.rs` (search continues a group, cuts with `next`, refusals, trust, admission);
bench `zn-server/grouped` (fit and render, 20 groups of 20). A grouping no index leads with splits its groups by
count (#841): the small ones by one partitioned scan, the large ones walked along the order index from their seek
when an index holds the records' order, each read bounded by its group's count (#881, decisions 5 *The bounded
walk*; bench `zn-server/grouped_walk`), else by a lateral each, only for a group past an eighth of the page (the
rest by the scan, so fewer than 8 laterals a page; #891, decisions 5 *A lateral only past an eighth of the page*).
Window filter contract (#603, VK4 PR 0; decisions 4.2 part 3 "The window filter: its contract"): the
`{"window": ...}` node in the engine, the filter schema and its vectors and the SDK (`within()`), refused in every
declared filter (`ZN-F219`, `zn check` and the SDK's `declaredAst`) and from every caller until it compiles
(`ZN-F217`), its walker arms, the `__wx` index name and the install state's span (read back as `ZN-M079`). Next:
PR 1 (the compile and SQL, `ZN-F218`, the span class and index), then PR 2 (VK3 laterals, the month).
The build's child processes, the sandbox children and the module check's parser, start under `prlimit` with a core
limit of 0 and their own address space (`packages/sdk/src/prlimit.ts`); the parser and its compiler are bounded by
the memory they use, `ZN_BUILD_CHECK_MEMORY_MB` (the kernel's data limit, V8's heap at half of it), not by a tight
address space, and their time bounds grow with a batch's files and bytes (`ZN_BUILD_CHECK_FILE_MS`,
`ZN_BUILD_CHECK_MB_MS`) while the syntax trees come as one program in time linear in the files, so 250 and 500 models
of 30 fields, a batch of 16 modules of 14 models and 5,000 one-line files pass at every default bound (#920, #930);
its answer bound grows with each folder's files and source (`ZN_BUILD_CHECK_ANSWER_BYTES` is only its base) and the
source positions travel as a compact table of paths, so a module of 63,000 declared keys builds (#921),
and a parser out of memory fails once as `ZN-M036` naming the setting (decisions 4 "The check's own bounds").
Sandbox threat list (#925; decisions 2.1 "The sandbox threat list and its finish line"): `docs/sandbox-threats.md`
names every class of both sandboxes with its proof test; the build sandboxes' rows are closed (their flags turn off
the built-ins not left to the permission model, and its test covers them). Open: the runtime rows R7, R9, R14 and
R20, for a Rust builder; once they close, hardening passes end.
Source positions (C1 PR 1, #260; decisions 4 "Source positions"): zn-build writes `dist/sources.json` beside the
manifest, never inside it: each manifest pointer of a declaration (`defineModule`, `defineRoles`, `model()`,
`extend()`) to its module file, line and column, read from the syntax tree the module check's parser already holds
(`positions.ts`, joined in `sources.ts`, `spec/sources.schema.json`, `ZN-M205`); nothing reads it yet. Next: PR 2,
the Rust reader (`zn check` and install errors with the place), then PR 3, the server, after DV0 and DV2.
Action targets (#919 PR 1; decisions 4.5, 2.2 "Actions an extension adds"): `extend()` takes actions (the manifest's
`extensions[].actions`, run by the extending module's bundle, names unique on the model across modules); an action
declares `targets` (`target` in the SDK), checked against the table `zn_engine::targets::TARGETS` and its SDK mirror
`packages/sdk/src/targets.ts` (`ZN-E564`, `ZN-E565`, SDK `ZN-M221`, `ZN-M222`), left out `["current"]`, so no dist
moved. PR 2a, the host: a write set's `open` is checked in the shared write path before its first op
(`records/open.rs`; `ZN-L630`-`ZN-L632` through `ZN-H423`, a schedule's always refused) and answered with its label
resolved, no statement added. PR 2b, the SDK: `ctx.open` writes the write set's `open` with the action's declared
targets (the glue's one options object), refusing a second call, an undeclared target, a record with a filter, a
record whose model it cannot tell, or a filter that is not JSON data (`ZN-L633`, 422); the sales example's
`duplicate` opens its copy, end to end in `tests/actions.rs`. Next: PR 3 (the `action-button` `target`,
`ZN-E566`) and typed run-time filters (#961).
The SDK's licence notice in built modules (owner, 2026-12-30; decisions 9): a bundle holding SDK code opens with a
one-line comment and `zn-build` writes `dist/NOTICE` from `packages/sdk/NOTICE`; since base 0.6.4 and the sales example 0.2.6.
The records runtime's writes (#977, #980; decisions 4 "What an action writes, and in which order"): `ctx.delete` names the
model of a record that is not the batch's or the run's own, a change that must follow another write starts a new update
op, a record is told by what it is and never by an `id` key, a `ref_many` takes created records and reads back what was
written, `children` `.remove()` takes its own rows only, and an action returns nothing; end to end in `tests/actions.rs`;
since base 0.6.5 and the sales example 0.2.7. What reads back, and the types (#980, #979): what a run cannot know throws
`ZN-M052` instead of reading `undefined`, a record or a shipped key given as a value is refused, `.set()` writes a
`ref_many`, computes are held to their column's range, and a module that declares its `language` builds; base 0.6.6, the
sales example 0.2.8.
A release runs the steps it recorded (#985; decisions 5 "The install executor", *The recorded steps*): `zn_schema_release.steps`
(`install-0013-steps`, `zn_install::steps`) holds its plan's steps, so a later planner no longer strands a pending contract
or a stopped upgrade; `zn plan` shows the pending contract, and the upgrade gate finishes a stopped run of the release
before and runs the contract it left. #982, #987 and #906 build on it.
An older `zn` on a newer database (#986, with #265; decisions 5 "An older binary on a newer database" and "The release
before serves until the contract"): it names the ledger ids it does not know, serves the installed modules and the
release before them with nothing planned, and refuses the rest (`ZN-M114`; `zn_install::newer`, `stand.rs`); only the
release directly before the installed one serves, until the contract (`ZN-M085` past it); `zn tenant create` applies no
framework migration and waits for a release that is not finished. A framework migration id is never removed or renamed.
The build's check (#956; decisions 4): its parser ends itself and its compiler when the build is gone, however it went
(`shadow-request.ts`), and the startup probe gets the built-ins to find absent from `PROBE_ABSENT`, the one list.
Decimal and money paths (#982 PR 1, the gate; decisions 5 "Indexes for declared paths", *Leakproof comparisons*): under
row-level security a `numeric` comparison is never an index condition, so such a path reads the whole tenant;
`crates/zn-sql/tests/index_paths.rs` explains every comparison of every column type as the application role and lists
`numeric` as open. The upgrade fixture has a decimal amount in an order and a rule, and the upgrade gate compares numbers
exactly. Next: PR 2 (the key function, its trigger and the start's check), after #986, then PR 3 (the key columns and
their fill) and PR 4 (the reads).
Uploads (#1007, #1008; decisions 7.8 "Limits" and *File steps hold a permit to the end*): the spool file is made and
removed on the blocking pool under a file step's permit, so a stalled disk stops no other request, and one user holds at
most `ZN_FILES_UPLOADS_PER_USER` of their tenant's upload slots (half of them unless set).
The server's outbound client (EG1, #943; decisions 7.2 "Shared bounds"): the start builds one `zn_egress::Egress`
from `ZN_EGRESS_*` (every field of `zn_egress::Settings`, `config/egress.rs`; out of range `ZN-H430` with `ZN-G819`,
root certificates missing `ZN-G820`), held as `AppState::egress` and scraped as `EgressShares`; it is for AI1b (#437).
View options (#924 PR 1, the contract; decisions 4.2 part 12): each view kind's named, typed options with their
defaults and the device classes in one file both sides read (`packages/sdk/src/view-options.json`), the manifest key
`views[i].options` (one value, or a value per device class), `ViewKind.options` in the registry (list, board, calendar,
timeline and chart at version 2) and `zn check` `ZN-E571`-`ZN-E574`. PR 2: zn-build writes the key from the root's
attributes (`sticky-columns="1, phone: 2"`, `ZN-M225`-`ZN-M227`) and `@znova/sdk/api` resolves an option for a device
(`view-resolve.ts`). No view uses an option yet, so no dist moved; the top-level sizes work as before. Next: PR 3 (the
registry reads its sizes from the file), then PR 4 drops the top-level sizes, then the layout keys with the client.
Deletes judged on settled values and one settle order (#984, #992; decisions 2.3): a delete settles the stored values
its rule reads before it is judged, an unreadable record answers like a missing one there too, and every settle runs the
compute groups by the plan's rank, so each reads final values and is written once
(`crates/zn-server/tests/settle_order.rs`). A unique rule on a stored compute that the settle breaks answers the
rule's `409 ZN-H416` like any other, and the answer names only fields the request gave (#1089; decisions 3 "A rule the
settle breaks"; `crates/zn-server/tests/unique_settle.rs`).
Immutable rows refuse updates and deletes (#1060; decisions 2.2 "Locked records"): a record a model's `immutable_when`
matches answers `409 ZN-H449` to a write of it, at no statement more for a write that succeeds. A module that
declares the condition sees the answer from now on (`crates/zn-server/tests/immutable.rs`, the refused budgets in
`roundtrips.rs`). A model that declares it builds with logic beside it, since base 0.6.9 and the sales example 0.2.10
(the bundle runtime refused the condition; `packages/sdk/test/purity.test.ts`). Records that a delete of another
record reaches, and lines of a locked record, follow in the next pull requests.
What reads the date a numbering fills runs in the same write (#1010; decisions 7.17 "As built"): an update that fills it
names it as written on those records only, and a create gives it to its own computes before the insert. Next on
sequences: #1011.
Conditions mean the same everywhere (#989, #990, #991; decisions 4 "Filters"): through references `!=`, `not_in` and
`= null` answer as `not` of their opposite, so an empty reference matches; a related record's `id` is compared as written;
ids and ints also take their decimal text; `spec/vectors/conditions.json` holds the meaning, run against Postgres
(`crates/zn-server/tests/conditions.rs`). A negated `EXISTS` is an anti join in reads and stays a subplan in statements
that lock or write, which judge a changed row again.
Logic lookups, logic across modules, large runs, time zones, files in logic, data steps, action forms, field rights,
what a reference may choose and defaults that read (#1059, #1063, #326, #1062, #1073, #1076, #1061, #1080, #1074,
#1075), the reader: the manifest keys they add are read by name with any value, kept and written back, so a server of
this release runs beside a newer one; a module that uses one is refused (`ZN-E625`, `check/unbuilt.rs`; the list:
decisions 4.2 part 11.3). No SDK type and no dist moved. `contract.rs` now holds the schema's keys of the manifest,
models, extensions, fields, file fields, computes, actions, arguments, schedules and logic checks equal to the Rust
types'. Next: checks on another module's model, which lifts `constraints` on an extension.
The second reader: the keys of computes worked out on read, database rules, archived records, copies, trees, apps and
menus, settings, and values per company or language (#1068, #1078, #1034, #1035, #1036, #1038, #1039, #1040, #1037) are
read and refused the same way; a compute with `on_read` needs no `function`. Each of those features can now land.

## Tooling, private research, release checklist

Node is pinned in `.nvmrc`; CI is GitHub-hosted only; research lives in a private repository. Full text:
status-detail.md, Tooling and Release checklist.
TypeScript lint and whitespace gates are in (#467); a code formatter waits for the client (decisions 11).
The SDK parser's answer caps count bytes, not string length (#468).
VK1 is done (#600): zn-build reads `views/` into the manifest (decisions 4.2 part 11), parsed by Vue's template parser
(`@vue/compiler-dom`) in a worker with a deadline and a heap limit behind `view-parse.ts`, the one importer (held so by
`check_repo.py`'s Vue import gate); `zn check` refuses views against the registry (`ZN-E517` to `ZN-E519`); the guard
refuses `on` bindings in every `.vue` file and the refused attribute forms in module views.

## Waiting on the owner

Nothing is blocking: every 2026-12-15 question is answered, and migrations and version bumps no longer need the
owner (CLAUDE.md "Autopilot mode"). What is left:
- Scale proposals the owner has not decided yet: a per-database size ceiling and the custom-field filter limits
  (background item 9).
- Later: the machine-wide default Node stays 26.8.2 for now (owner, 2026-11-20); the owner deletes the old GitLab
  project themselves.
- CI-6: whether the encoded banned-terms list may stay public (it keeps the words out of searchable text, it does
  not hide them), move to a CI secret, or be hashed. Recommend: keep public, it is only an obfuscation; moving it
  to a secret breaks fork PR guards.
- The official publisher signing key's location (decisions 7.16 "Who signs", SM7): the release job signs only after
  the owner decides where that key is held; the recommendation is in the private owner notes.
- An operator-paid AI provider and its credits (decisions 7.19 part 1 and "Not now"): waits for the owner; until then
  each tenant brings its own provider entry.
Earlier questions the lead decided under autopilot are in `docs/status-history.md`.

## System reviews

Schedule and rules: CLAUDE.md, "Whole-system reviews". The lead adds one row per review and sets the next due
date. Reports are kept in the private notes; this table is the public log.

| Date | Kind | Areas | Result |
|---|---|---|---|
| 2026-12-14 to 2026-12-20 | (earlier rows) | see `docs/status-history.md` | the 2026-12-19b row: 46 findings, three P1 (Next item 25); the 2026-12-20 measured row: about 55 findings, four P1 (Next item 27), tenant isolation measured clean |
| 2026-12-21 | read-only code review (nothing built or run; `check_repo` and `guard` self-tests run in a throwaway worktree; CI timings over 30 runs) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-20 and 2026-12-19b items (the role allowlists, MAINTAIN, TRIGGER, the time zone single flight, the job metrics, the keyset page under a nullable first term done; AUDIT-1, the effect key, the CPU deadline on compile, the serve round budget, the duplicate indexes open) | about 50 findings, no P1 from an agent; four P1 ranked by the lead (Next item 33): an allowlist gap in the purity check, the relax wait's single count of older servers, the audit writers' definers against the across start check, AUDIT-1 |
| 2026-12-22 | measured (scratch database of 1M orders and 1M lines plus 100 small tenants, EXPLAIN ANALYZE on every compiled statement; bench gate, statement counts and CI timings read from main's green runs) | six areas: SQL and engine, server and auth, runtime and sandbox, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-21 items | about 46 findings, one P1 (trash visibility on the privacy walks, fixed in #374); fixed since: #374, #375, #376; filed: #378 to #381 and #383 to #387; default reads and deep keyset pages measured clean |
| 2026-12-23 | read-only code review (nothing built or run; CI timings over 30 runs) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-22 and 2026-12-21 items | about 60 findings, no P1 from an agent; four P1 ranked by the lead: three hardening fixes in progress and this design-consistency fold of decisions, error codes and status |
| 2026-12-24 | measured (scratch database of 1M orders, 1M lines and 1M contacts plus 100 small tenants, auto_explain with ANALYZE and BUFFERS, pgbench on the audit append; bench gate, statement counts and CI timings over the last 100 runs) | three agents, each over two areas (the VM runs a few agents at once): SQL, engine and jobs; server, auth and runtime; TypeScript SDK, CI, docs and cross-crate security; re-check of the 2026-12-23 and 2026-12-22 items | about 27 findings, one P1: a next page on a multi-term order scanned every ref target (725-935 ms at 1M contacts, 2.0 ms with an outer limit; #534); filed: #531, #532, #534 to #536, #538; fixed since the last review: #464, #465, #466, #498, #501; default reads, rule paths and tenant isolation measured clean |
| 2026-12-24b | read-only code review (nothing built or run; CI timings over 30 runs) | three agents, each over two areas: SQL, engine, jobs and install; server, auth and runtime; TypeScript SDK, CI, gates and docs; re-check of the 2026-12-24 and 2026-12-23 items (the keyset chain limit, the purge index, the lease burial bound and the audit drop read fixed in #541, #543, #547 and #548) | about 32 findings, no P1; filed: #561 to #567; fixed in this pass: three borrowed words renamed and banned (decisions 4 "Vocabulary"), the builder limit, pre-commit and e2e lines, the `jobs-0004-call-user` name; next measured review reads `zn_job__state__ix`'s use on a busy queue |
| 2026-12-24c | measured (scratch database of 1M orders, 1M lines, 1M contacts, 1M audit rows and 1M jobs plus 100 small tenants, auto_explain with ANALYZE and BUFFERS; bench gate, statement counts and CI timings over the last 100 runs read from main) | three agents: SQL, engine, jobs and install; server, auth, runtime and files; TypeScript SDK, CI, docs and cross-crate security; re-check of the 2026-12-24b and 2026-12-24 items | about 28 findings, one P1: an equality path under the default order walks the order index (1.1 s at 1M orders, 1.1 ms with the order's terms in the path index; #383 widened); filed: #594 to #598; fixed since the last review: #534, #543, #547, #571, #572, #577; statement counts unchanged apart from new routes, benches inside their baselines |
| 2026-12-25 | read-only code review (nothing built or run; the repository tools' self-tests in a throwaway worktree; CI timings over 29 main runs) | three agents: SQL, engine, schema, jobs, install and fair share; server, auth, runtime, logic, files, egress, secrets, observability and the CLI; TypeScript SDK, modules, tools and gates, CI and docs; re-check of the 2026-12-24c items | about 20 findings, no P1 (the open P1 stays #383); filed: #630 (every test file runs, a test beside every lib file), #631 (the audit body default), #632 (small follow-ups); comments on #563, #597, #612, #615; fixed since the last review: #472, #573, #594; CI wall p50 705 s |
| 2026-12-25b | measured (scratch database of 1M orders, 1M lines, 1M contacts, 1M audit rows and 1M jobs plus 100 small tenants, auto_explain with ANALYZE and BUFFERS; CI timings over the last 100 runs; statement budgets read from `roundtrips.rs`) | three agents: SQL, engine, jobs and install; server, auth, runtime and files; TypeScript SDK, tools, CI, docs and cross-crate security; re-check of the 2026-12-25 items | about 22 findings, one P1: a sequence draw of 1000 ids over 1000 series takes 15.1 s (a 1000-order confirm answered 503 `ZN-H453`; 109 ms measured with the position counted in one pass; #615); raised: #598, #615; filed: #650, #652; fixed since the last review: #383 (#635, the sole-rule list at 0.5 to 1.1 ms, from 1,066 ms), #559 (#629), #630 (#634), #647 (#651); the upgrade test now runs on a crate update (#648); statement budgets unchanged apart from the new user routes of #582; tenant isolation clean on every captured statement; CI wall p50 705 s |
| 2026-12-25c | read-only area reviews, early (nothing built or run), counted toward the next review | three agents, one area each: runtime and jobs (after #659); SQL compiler and engine (after #658 and #656); server and auth | about 24 findings, no P1; the security ones kept private and queued as hardening; filed: #663, #664, #665 (jobs), #666, #667 (SQL), #669, #670 (server), #672 (install holds), and #661 (P1: the lease prepared once with a generic plan, from the #659 review); zn-runtime clean; the per-rule branches of #658 only narrow and keep the tenant filter |
| 2026-12-25g | read-only code review (nothing built or run; the repository tools' self-tests in a throwaway worktree; CI timings over 29 main runs) | one agent over CI, gates, docs and cross-crate security, after the early area reviews of 2026-12-25c (runtime and jobs, SQL and engine, server and auth) and the TypeScript SDK; re-check of the 2026-12-25 and 2026-12-25b items | 7 findings, no P1; filed: #688 (a bench profile without LTO: the perf job is the critical path in 3 of 7 runs), #689 (the typescript job without a lockfile, more push and config forms in the hook), #690 (test and bench settings documented); #272 narrowed; finished-work notes moved out of this section with a gate; fixed since the last review: #598, #615, #652, #661, #666, #676, #677, #683, #686; the hook reads the shell's quoting (#681, #687); CI wall p50 603 s |
| 2026-12-26 | measured (scratch database of 1M contacts, orders, lines, audit rows and jobs plus 100 small tenants and a three-level cascade of 121k rows, auto_explain with ANALYZE and BUFFERS; CI timings over the last 100 runs; statement budgets read from `roundtrips.rs`) | three agents: SQL, engine, jobs and install; server, auth, runtime and the CLI; TypeScript SDK, tools, CI, docs and cross-crate security; re-check of the 2026-12-25b and 2026-12-25g items (#598 and #652 fixed) | about 16 findings, no P1, no security finding from an agent; filed #715 (a `HEAD` spends a write token), #716, #717 (a running index for the job probes), #718 (barren tenant back-off); #562 widened (30 statements per tenant); the delete walk's numbers went to its open pull request; tenant isolation clean on 32 captured statements |
| 2026-12-26b | read-only area reviews, early (nothing built or run), counted toward the next review | two agents, one area each: the TypeScript SDK and views after VK1 (#714, #722); jobs and install after #721, #723 and #726; re-check of #562, #565, #595, #663 to #665 | 16 findings, no P1 from an agent, no security finding; the lead ranked one P1, a regression from #718 (an admission change never ends a barren skip; #732); filed #731 (SDK and views follow-ups, both halves in #734 and #735), #733; comments on #562, #595 (now actionable after #726) and #665; #663 and #664 closed |
| 2026-12-26c | read-only code review (nothing built or run; the repository tools' self-tests in a throwaway worktree; CI timings over 29 main runs) | three agents: SQL, engine, schema, jobs, install and fair share; server, auth, runtime, logic, files, egress, secrets, observability and the CLI; TypeScript SDK, modules, tools and gates, CI and docs; re-check of the 2026-12-26 and 2026-12-26b items | 23 findings, no P1, no security finding from an agent; filed #741 (the delete walk and a concurrent attach, test first), #742 (the recompute after a big cascade is one batch), #743 to #747; comments on #595, #632, #650, #670, #716; fixed since the last review: #669, #689, #690, #715, #717, #728, #731; CI wall p50 576 s, the rust job now the critical path |
| 2026-12-26d | measured (scratch database of 1M contacts, orders, lines, audit rows and jobs plus 100 and then 5,100 small tenants and a three-level cascade of 121k rows with links, auto_explain with ANALYZE and BUFFERS; clippy, tests and the bench gate read from main's green run on c23b8cb1; CI timings over the last 100 runs; statement budgets read from `roundtrips.rs`) | three agents: SQL, engine, schema, jobs, install and fair share; server, auth, runtime, logic, files, egress, secrets, observability and the CLI; TypeScript SDK, modules, tools, CI, docs and cross-crate security; re-check of the 2026-12-26, 2026-12-26b and 2026-12-26c items | about 13 findings, no P1; one hardening fix merged (#773); filed #775 (link rows count toward the inline delete size: a 121k-row cascade with 240k links took 6.6 s inline), #776 to #779; comments on #272, #471, #772; fixed since the last review: #595, #733, #741, #742, #744, #745; tenant isolation clean on 36 captured statements; CI wall p50 576 s, p90 643 s |
| 2026-12-27a | read-only code review (nothing built or run; the repository tools' self-tests and the full `check_repo` and `guard` on main; CI timings over 30 main runs) | three agents: SQL, engine, schema, jobs, install and fair share; server, auth, runtime, logic, files, egress, secrets, observability and the CLI; TypeScript SDK, modules, tools and gates, CI and docs; re-check of the 2026-12-26c and 2026-12-26d items | about 27 findings, no P1; one hardening item kept private; the note-date gate (#782) found to let a late-dated note through on a pull request (it reads the day of the newest commit, and CI's merge commit carries the run day; a fix in progress); filed #799 (the install cascade hold: tests and per-record reads), #800 (libc and valgrind versions with the bench counts), #801 (logins in NFC), #802 (the walk counters asserted above zero); comments on #272, #406 (red on main again), #632, #798; the refused delete job's clean-up and the edge key span went to the cascade part 3b plan; fixed since the last review: #742, #772, #776, #779, #792; CI wall p50 596 s |
| 2026-12-27b | measured (scratch database of 1M contacts, 1M orders over three years and 1.1M jobs on 100 active and 5,000 suspended tenants plus tenants with 13k and 300k parked jobs, auto_explain with ANALYZE and BUFFERS, zn-server run for 60 s; clippy, tests and the bench gate read from main's green run on b3c71da0; CI timings over the last 100 main runs; statement budgets read from `roundtrips.rs`) | three agents: SQL, engine, jobs and install; server, auth, runtime and the CLI (read only, from main's CI); TypeScript SDK, tools, CI, docs and cross-crate security; re-check of the 2026-12-27a and 2026-12-26d items | 9 findings, no P1; one P2: every parameter is bound as text, so a date bound in a Filter is parsed again per row (1.18 s against 0.11 s with typed parameters on 1M rows, #824); filed: #824 to #828; comments on #272, #601, #798 (widened by #796); the parked listing (#804) measured: a wrap of the due listing at 5,100 tenants takes 1 page instead of 51; a date's midnight across a DST change (#813) stays an index condition; tenant isolation measured clean (FORCE RLS on all 36 tenant tables); fixed since the last review: #406, #753, #793, #810, and the note-date gate in #805; CI wall p50 621 s |
| 2026-12-27c | read-only code review (nothing built or run; the repository tools' self-tests and the full `check_repo` and `guard` on main; CI timings over 30 main runs) | three agents: SQL, engine, schema, jobs, install and fair share; server, auth, runtime, logic, files, egress, secrets, observability and the CLI; TypeScript SDK, modules, tools and gates, CI and docs; re-check of the 2026-12-27b and 2026-12-27a items | 18 findings, no P1; one hardening item kept private; three P2 bugs: the grouped read's ref key joins run outside the tenant lateral, so a hash or merge join drops the key's display (fails closed, #848), a contract can run past a tenant a delete job left behind (#849), and a read answers 500 on a filter value Postgres refuses (#844); filed #845 to #847, #850; comments on #431, #560, #632, #670, #799, #833; fixed since the last review: #824 (#838), #828 (#830); CI wall p50 666 s, p90 734 s, the rust job the critical path |
| 2026-12-28a | measured (scratch database of 1M contacts, 1M orders and 1.12M lines plus a 121k-line cascade root, 100 active and 5,000 suspended tenants, on the real base module and four examples; every number through zn-server over HTTP and EXPLAIN ANALYZE BUFFERS as the application role with typed parameters; clippy, tests and the bench gate read from main's green runs on 70f17fb8 and dd2014de; CI timings over the last 100 main runs; the seven RO6 gates mutation-checked) | three agents: SQL, engine, schema, jobs, install and fair share; server, auth, runtime, logic, files, egress, secrets, observability and the CLI (read only, from main's CI); TypeScript SDK, modules, tools, CI and docs; re-check of the 2026-12-27c and 2026-12-27b items | 22 findings; one P1 kept private and queued as hardening; #841 widened and raised to P1 (an unindexed user-picked grouping answers 503 at the default page of 80 groups: 21.1 s, against 1.52 s for one partitioned scan); #850 measured and raised to P2 (a lone tenant's second aggregate is refused while a slot stays free); filed #870, #871; comments on #777 (203 ms against 0.07 ms with a pattern index), #841, #850; RO6 gate gaps taken up in #868; measured clean: #854 (10k groups, one statement, the key display present with each join method off), #843 (the walk charge equals the rows reached), #842 (the edge key held under 0.1 ms; the FK stage 4.7 ms on 1M rows), #855 (refused values send no statement); tenant isolation measured clean (FORCE RLS on 41 of 43 tables holding tenant_id, the other two control tables the application role cannot read); fixed since the last review: #844 (#855), #846 (#857), #847 (#859), #848 (#854), #827 (#863), #762 (#860), #348 (#865, #866); CI wall p50 632 s, p90 734 s, the rust job the critical path |
| 2026-12-28b | read-only code review (nothing built or run; the repository tools' self-tests and the full `check_repo` and `guard` on main; CI timings over the last 100 main runs) | three agents: SQL, engine, jobs and install; server, auth, runtime and the CLI; TypeScript SDK, tools, CI, docs and cross-crate security; re-check of the 2026-12-28a items | 26 findings, no P1, no public security finding; filed #897 (the delete job's plan proofs on the real statements and a wide walk test) and #898 (bulk runner hardening); the tools and docs fixes in #899; #272 widened; fixed since the last review: #841 (#874), the 28a datetime bound (#873), the 28a hook items (#868); CI wall p50 642 s, all 100 main runs green |
| 2026-12-29a | measured (main's CI green over the last 100 runs, wall p50 676 s, p90 789 s) | three agents: SQL, engine, jobs and install; server, auth, runtime and the CLI; TypeScript SDK, tools, CI and docs | one P1 (#920: the check parser's address space limit refuses 230 models of 30 fields); P2 #921; P3 batch #922; SQL, engine, jobs and install measured on 1M contacts, orders, lines and jobs with 5,100 tenants: no P1; #891 raised to P1 (a grouped list with no index for its records' order answers 503 at 8.0 s on 1M orders in 37 groups; 3.2 to 4.3 s with the fixes), more P3s in #922 (the phase move's two plan faults, 605 to 794 ms down to 91 to 129 ms); tenant isolation clean on 36 captured statements, FORCE RLS on 41 of 43 tenant tables (the other two are control tables the app role cannot read) |
| 2026-12-29b | read-only area reviews, early (nothing built or run), counted toward the next review | two agents, one area each: the delete job (zn-server, zn-sql and zn-install cascade) after #927; money after #912; re-check of the 2026-12-28b and 2026-12-29a cascade items | delete job: one P1 (#933, a job whose first walk stamps nothing never leaves its fence), P2 #934 and #935, P3 batch #936; money: no P1, P2 #937 to #939, P3 batch #940; #933 to #935 and part of #936 merged in #948 |
| 2026-12-30a | read-only code review (nothing built or run; CI timings over 30 runs) | three agents: SQL, engine, jobs and install; server, auth, runtime and the CLI; TypeScript SDK, CI, docs and security; re-check of the 2026-12-29a, 2026-12-28b and the 2026-12-29 area items | no P1; P2 #952 to #955; P3 batch #956; #272 closed |
| 2026-12-30b | read-only topic reviews, early (nothing built or run), counted toward the next review | eight topics, each followed through every crate it touches: conditions and rules, install and upgrade, computed values, request keys and jobs, read and write rights, operations, files and sign-in, numbering | 27 issues filed (#985 to #1011), eight of them P1 (#985, #993, #994, #996, #997, #998, #1010, #1011), each read again in the code by the lead, none reproduced yet; the security ones kept private and queued as hardening; #320 closed (fixed earlier). Next measured review due by 2027-01-05 |

Next review: measured, due by 2027-01-05. Reviews run on a clock (owner, 2026-12-29):
read-only every 3 to 4 days and measured once a week, alternating, plus an early area review only when a large
feature lands in that area (decisions 9), before new builders start. It also re-checks the open items of the
reviews before it.

## Routines

Rules: CLAUDE.md, "Routines". The lead updates the last done and next due columns.

| Routine | How often | Last done | Next due |
|---|---|---|---|
| RO1 Dependency and advisory scan (CI schedule, and every push to `main` since 2026-12-18) | daily | 2026-12-27 (last scheduled run 09:00 UTC, success; the cron runs 6 to 11 h late, the scans on every push to `main` cover the gap; started 2026-12-15, cron moved to 02:23 UTC on 2026-12-21) | daily; read a failed run the same day. GitHub disables a scheduled workflow after 60 days without activity: re-enable it |
| RO8 Action and crate update pass (7-day cooldown) | weekly | 2026-12-28 (evening), pnpm half: oxlint 1.98.0 to 1.99.0 with its native bindings (published 2026-12-21 at 19:11 UTC, past the cooldown from 2026-12-28 at 19:11 UTC; the lockfile moves only oxlint; lint clean, and a floating promise is still refused); oxlint 1.100.0 (2026-12-28 at 10:09 UTC) stays inside the cooldown until 2027-01-04 at 10:09 UTC. 2026-12-28, actions and pnpm half: nothing to take; the five actions are on their latest releases (checked by SHA against each release tag); oxlint 1.99.0 was published 2026-12-21 at 19:11 UTC and leaves the cooldown on 2026-12-28 at 19:11 UTC, after this pass, and pnpm 12.31.0 stays inside it until 2027-01-01; `pnpm outdated` lists nothing past the cooldown; `pnpm audit` clean. 2026-12-25, TypeScript half: typescript 7.0.2 to 7.1.2 with its native packages and oxlint-tsgolint 7.0.2009 to 7.1.2000, together; 7.1 renamed the `typescript/unstable/*` entry points and replaced the parser's virtual file system, so `shadow-parse.ts` now hands the compiler a full request file system and a host file system that serve only the module sources (`shadow-host.ts`, each line tested alone and mutation-checked); no dist changed; oxlint 1.99.0 (until 2026-12-28) and pnpm 12.31.0 (until 2027-01-01) stay inside the cooldown; the five actions are on their latest releases; `pnpm audit` clean. 2026-12-25, crate half (#344, #644): 50 lock entries (serde 1.0.230, hyper 1.13.1 with its timer re-checked, rustls 0.23.49 on aws-lc-rs 1.20.0, tokio-postgres 0.7.19, tokio 1.54.2, tracing 0.1.45, base64 0.23.1 for zn-auth so the tree holds one), the cpufeatures build script reviewed and allowed, two bench baselines lowered after hyper 1.13.1; the next pass picks up tokio 1.55.0, cc 1.15.0, libc 0.2.192, thiserror 2.0.24 and smallvec 1.16.7 once past the cooldown. 2026-12-24, actions and pnpm half (pnpm 12.29.0 to 12.30.1; the five actions on their latest releases; oxlint 1.99.0, oxlint-tsgolint 7.1.2000 and typescript 7.1.2 then still inside the cooldown; `pnpm audit` clean) | actions and pnpm by 2027-01-04 (oxlint 1.100.0 from 10:09 UTC and pnpm 12.31.0 then past the cooldown), crates by 2027-01-01; renew or drop the Vue RC exception (`DEPENDENCIES.md`, decisions 10 "Vue 3.6") before 2027-03-31: `tools/check_repo.py` warns from 2027-03-18 and fails from 2027-04-01 |
| RO2 Upgrade test gate, previous release to current, with data; a second run changes nothing | every pull request touching manifests, migrations, install | a CI job since 2026-12-24 (`upgrade`, decisions 5 "RO2 gate"), a required check of `main` (owner, 2026-12-29) | every pull request the job runs on |
| RO3 VM housekeeping (disk, scratch databases, worktrees, branches with the `try/` ones of `tools/branch_check.py`, the zn-build cache's `compile/` folders) | weekly | 2026-12-27 (disk 29 %; a finished review worktree and one merged local agent branch removed; test templates left, builders were running; one database outside the scratch naming kept for the owner; no browser or profile left). 2026-12-25 (disk 40 %; one merged local agent branch deleted; a bench work-in-progress worktree kept; test templates and the gate databases left, builders were running; no browser or profile left). 2026-12-24 (disk 43 %; ten merged local agent branches deleted; dev services re-created so the Postgres log rotation applies) | by 2027-01-03 |
| RO4 Autopilot usage report; owner questions open over 7 days and pull requests over 3 days; the last scheduled scan (RO1) older than 36 h | weekly | 2026-12-27 (since 2026-12-25: 7 windows with a lead, 10 soft-limit wind-downs, 109 idle nudges and 5 pace nudges; seven owner questions over 7 days raised again, with a recommendation to close them as overtaken; no pull request over 3 days; 332 open issues, 105 blocked; milestone Backend core 328 open, 132 closed; last scheduled scan 2026-12-27 09:00 UTC, success, under 36 h). 2026-12-25 (since 2026-12-23: 12 windows, 11 of them with a lead running, 8 soft-limit wind-downs and 35 idle nudges; no owner question over 7 days, no pull request over 3 days; 306 open issues, none over 7 days, 103 blocked; milestone Backend core 305 open, 66 closed; last scheduled scan 2026-12-24 09:00 UTC, success, under 36 h) | by 2027-01-03 |
| RO5 Security review by the strongest model | monthly, and before the first customer | 2026-12-24 (first run, read-only, two areas: server, auth, files and egress; SQL, engine, runtime, jobs and install; report kept in the private notes; hardening landed in #551 and #553, the rest queued) | by 2027-01-24, or before the first customer |
| RO6 Lessons become gates in `tools/guard.sh` or `tools/check_repo.py` | whenever a lesson repeats | 2026-12-28 (`tools/hooks/pre_bash.py` refuses the cargo lock held around more than one package, after a five-package test run held it for over 40 minutes and two pre-push hooks timed out, #884). 2026-12-28 (three `tools/hooks/pre_bash.py` gates from the #348 list: `gh pr edit`, `gh issue view` without `--json` and `gh api -R`; a test run piped into `head`, `grep -q` or `grep -m`; a Cargo target directory shared across worktrees). 2026-12-28 (four gates from the #348 list: `check_repo.py` refuses a module's changed dist under the same version against the merge base with main, a migration number taken twice in non-test code and a test that prints outside `TEST_OUTPUT_ALLOWED`; `guard.sh --msg` refuses a subject ending in `(#N)`). 2026-12-28 (a draft list of seven lessons a script could catch, with the gate for each: decisions 9 "Lessons a script could catch", #348). 2026-12-27 (`.githooks/pre-commit` runs CI's `pnpm typecheck` on the `.nvmrc` Node when a TypeScript file or tsconfig is staged, after a type the local Node declarations lack turned CI red in #14 and #818). 2026-12-27 (`check_repo.py` `check_status_review` refuses an added line of the status files that reads as not yet merged, after #788 and #794, #348). 2026-12-26 (`check_repo.py` refuses an added note dated after the day it is committed, after a note dated the next day reached #774 and #781). 2026-12-25 (`check_repo.py` refuses an upper wall-clock bound asserted in a Rust test (older ones in `CLOCK_BOUND_OPEN`, #612), password-like literals and account file paths (older lines in `PASSWORD_ALLOWED`, #617), a check command piped without `pipefail`, a session-ending call inside a condition and a null bench baseline; earlier gates listed in `docs/status-history.md`; also a tracked Python file that imports `decimal` without a context trapping Inexact and Rounded, #645, tightened in #649) | next time a lesson repeats |
| RO7 Restore drill | quarterly, and before the first customer | not yet | before the first customer |
| GitHub vulnerability alerts | on | 2026-12-14 | n/a |
