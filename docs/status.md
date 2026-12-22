# Status

The living plan: where the work is, what comes next, and what the owner decided. Read it at the start of
every session and after every context compaction; update it in the same commit as the work it describes.
`decisions.md` says what was chosen, `structure.md` says where things go, this file says where we are.

Finished history is in `docs/status-history.md` and each item's detail (`(detail: Next 21)`) in `docs/status-detail.md`; neither is
injected, read them only when needed. A new item gets a summary of one to three lines here and its full text in the
detail file; a finished item moves to the history file.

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

## Owner preferences (standing)

- **No compromise on code.** Strict types, every lint clean, tests for all logic, root-cause fixes only.
  Never weaken a check to get green.
- **Speed is a feature** everywhere: request path, database access, UI and build.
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

The whole backend is finished before any frontend work: someone given the framework can write a complete
module and it works. Core and platform:

- **Core:** every field kind and relation; create, read, write, delete, search, count, group; stored
  computes, defaults, constraints, actions; access and record rules on every channel; module install,
  upgrade and migrations; HTTP API with login and sessions; multi-tenancy; the `zn` CLI; module `base`.
- **Platform:** jobs and schedules, files, mail out and in, PDF reports, sequences, money and i18n,
  audit and history, webhooks, AI runtime and MCP.

**Held for the frontend.** Functions whose purpose is live behaviour in the UI are built only after the
frontend exists, and are listed here before the backend is declared done:

- onchange handlers (form values recomputed while the user edits);
- live (non-stored) computes previewed in the form before save;
- client-side evaluation of view conditions (visible, readonly, required);
- realtime subscriptions from the browser (the server side of the change feed is backend work).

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
   pull requests: step 1 egress streaming merged (#143; source bodies, streamed responses, `ZN-G828`, `ZN-G829`); next
   step 2, file fields as references. Open: a bench for the source body and chunk path (`SourceBody`, `Chunks`)
   with its baseline from a machine with valgrind, never a null one. (detail: Next 28)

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
   (b) with its relaxed-reads follow-ups (the older servers counted at every look at the clock, a tripwire for
   the migration lock on every run, `ZN-M166`; a kill point after the forget; the `ZN-H535` bound at 3.2 refreshes and short
   trusts counted, `ZN-H660`; continued related and group pages counted closed): merged (#151).

34. **Privacy tools** (owner's backend milestone): designed 2026-12-22 (decisions 7.11): personal and sensitive
   fields, sealed values with an equality hash under a per-tenant field key, erasure or anonymisation of one person
   across models and every copy, retention by `zn maintain`, the AI mask; codes `ZN-H680`-`ZN-H699` and
   `ZN-E260`-`ZN-E269`. Build next in seven pull requests, the manifest contract first, then record ids from id
   blocks so every seal binds its record. (detail: Next 34)

35. **Chatter capabilities and mail** (owner's brief, 2026-12-22): design merged (#154; decisions 7.12), build next in
   eight pull requests, the manifest and SDK contracts first (tracked fields, `followable`, the `anchor` and `rich`
   field kinds, `rich` replacing `rich_text` as an announced contract change, the `messaging` declaration, the
   `notify` op), then history inside the update statement. Codes `ZN-H700`-`ZN-H729`, `ZN-E350`-`ZN-E369`,
   `ZN-M180`-`ZN-M189`. (detail: Next 35)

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
   `rich_text` sanitising (replaced: the `rich` kind of decisions 7.12 takes its place) and `email` and `url`
   validation; a cap on `ref_many` links per page; `created_by` and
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
   history, webhooks, search, AI and MCP; mail and history are designed in decisions 7.12 (Next 35). (detail: Background 4)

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

## Engine contract changes during batch B

A hidden `ref` target reads as empty or null on every channel. Open follow-ups: hidden targets into one null group,
`created_by` guards (detail: Engine contract).

## Tooling, private research, release checklist

Node is pinned in `.nvmrc`; CI is GitHub-hosted only; research lives in a private repository. Full text:
status-detail.md, Tooling and Release checklist.

## Waiting on the owner

Nothing is blocking: every 2026-12-15 question is answered, and migrations and version bumps no longer need the
owner (CLAUDE.md "Autopilot mode"). What is left:
- Scale proposals the owner has not decided yet: a per-database size ceiling and the custom-field filter limits
  (background item 9).
- Later: the machine-wide default Node stays 26.8.2 for now (owner, 2026-11-20); the owner deletes the old GitLab
  project themselves.
- CI-6: whether the encoded banned-terms list may stay public (it keeps the words out of searchable text, it does
  not hide them), move to a CI secret, or be hashed.
- MR-4 (action ops batched, rule 17): its builder spawn was declined by the autopilot several times; it waits for
  the owner to allow it.
- SDK-5 (the `ZN-M051` check as an AST allowlist), Next item 21: the owner allowed it on 2026-12-19; it is
  merged (#119). SQL-13 was allowed by the owner on 2026-12-19 and is built.
Earlier questions the lead decided under autopilot are in `docs/status-history.md`.

## System reviews

Schedule and rules: CLAUDE.md, "Whole-system reviews". The lead adds one row per review and sets the next due
date. Reports are kept in the private notes; this table is the public log.

| Date | Kind | Areas | Result |
|---|---|---|---|
| 2026-12-19b | read-only code review (nothing built or run; `check_repo` and `guard` self-tests run only) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-19 items (holds, every company, concurrent DDL, unsynced count, control role, `zn serve` logging, the secret check, the request-key meter, the checkout retry done; SQL-13, rule 20 job metrics, AUDIT-1, the status-row gate open) | 46 findings, two ranked P1 by a reviewer; the lead ranked three P1 (Next item 25), two of them races in #106's write runs; the CI job timeouts below the checkout retry fixed in #112 |
| 2026-12-20 | measured (scratch databases of 1,000,000 records with 100,000 more tenants, a fresh `zn migrate` with two tenants for isolation and the role checks, two-session lock and race tests, all dropped after; workspace clippy and tests are CI's full runs on main, green on each merge; CI timings over 30 runs; `check_repo` 6.0 s; the TypeScript suite 321 tests in 396 s; bundle sizes) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-19b items (the write-run races reproduced and fixed, the control role, the SDK record ids, the job metrics, the tool self-test gates done; the listener eviction, the effect key, the CPU deadline on compile, the duplicate indexes, AUDIT-1 open) | about 55 findings; tenant isolation measured clean; four P1 ranked by the lead (Next item 27), three of them in the start's role checks; one report finding rejected (a stale-dist guess that was a test expectation) |
| 2026-12-21 | read-only code review (nothing built or run; `check_repo` and `guard` self-tests run in a throwaway worktree; CI timings over 30 runs) | six areas: SQL and engine, server and auth, runtime and jobs, TypeScript SDK, CI and gates, docs and cross-crate security; re-check of the 2026-12-20 and 2026-12-19b items (the role allowlists, MAINTAIN, TRIGGER, the time zone single flight, the job metrics, the keyset page under a nullable first term done; AUDIT-1, the effect key, the CPU deadline on compile, the serve round budget, the duplicate indexes open) | about 50 findings, no P1 from an agent; four P1 ranked by the lead (Next item 33): an allowlist gap in the purity check, the relax wait's single count of older servers, the audit writers' definers against the across start check, AUDIT-1 |

Next review: due by 2027-01-04, or after 15 more merged pull requests (#147 onward), whichever comes first, before
new builders start. Kind: measured (the kinds take turns; 2026-12-21 was a read-only code review); it also
re-checks the open items of the reviews before it.

## Routines

Rules: CLAUDE.md, "Routines". The lead updates the last done and next due columns.

| Routine | How often | Last done | Next due |
|---|---|---|---|
| RO1 Dependency and advisory scan (CI schedule, and every push to `main` since 2026-12-18) | daily | 2026-12-15 (started: `.github/workflows/scan.yml`, `cargo deny check` and `pnpm audit`; first scheduled run 2026-12-16 05:17 UTC; the cron moved to 02:23 UTC, off peak, after a run 7.8 h late on 2026-12-21) | daily; read a failed run the same day. GitHub disables a scheduled workflow after 60 days without repository activity: re-enable it if that happens |
| RO8 Action and crate update pass (7-day cooldown) | weekly | 2026-12-20 (pnpm 12.20.0 to 12.29.0, released 2026-12-10, both lockfiles' 17 hashes equal; actions/checkout v7.0.1, actions/cache v6.1.0 and actions/setup-node v7.2.0 current; crates: `cargo update --dry-run` now takes 44 semver-compatible updates past the cooldown, landing as their own pull request since the lock change rebuilds and lints the whole workspace) | by 2026-12-27 |
| RO2 Upgrade test gate, previous release to current, with data; a second run changes nothing | every pull request touching manifests, migrations, install | not yet (queued) | when the gate lands |
| RO3 VM housekeeping (disk, scratch databases, worktrees, branches) | weekly | 2026-12-19 (disk 63 % to 39 %, 119 GB free: build variants and incremental caches in `target/debug` untouched for over a day removed, 71 GB to 24 GB, a check build afterwards fine; six merged local branches deleted; no worktree left; no headless browser or profile directory; only the testkit's 36 template databases (294 MB), kept as rebuildable caches) | by 2026-12-26 |
| RO4 Autopilot usage report; owner questions open over 7 days and pull requests over 3 days; the last scheduled scan (RO1) older than 36 h | weekly | 2026-12-19 (11 windows since 2026-12-17, 14 limit events: soft-limit wind-downs and two hard stops, one when automatic work was switched off and one at 96 %; idle nudges at 72 to 81 % came while two Rust builders filled the slots and the lead waited on reviews and CI; no owner question open over 7 days, three answered ones closed; no pull request open over 3 days) | by 2026-12-26 |
| RO5 Security review by the strongest model | monthly, and before the first customer | not yet | by 2027-01-14, or before the first customer |
| RO6 Lessons become gates in `tools/guard.sh` or `tools/check_repo.py` | whenever a lesson repeats | 2026-12-15 (first instance: `check_private_paths` in `tools/check_repo.py`, no tracked file names a path in the private notes folder); 2026-12-16 (CI-5, pull request #27, branch `ci/rule7-rule11-gates`: `check_sql_text` in `tools/check_repo.py` for rule 7, no SQL text outside `zn-sql` and no Postgres client crate in another member; a secret scan in `tools/guard.sh` for rule 11; none found on `main`); 2026-12-17 (`.githooks/pre-push` with `tools/push_crates.py`: clippy over the changed members and their direct dependents before every push, after two red CI runs from pushing before clippy); 2026-12-18 (#79: the pre-commit hook and `check_repo.py --self-test` clear git's repository variables, `GIT_REPO_VARS`, after a self-test's temporary repositories committed over a branch and set `core.bare`; #84: the secrets-in-Debug gate covers key material, URLs and tuple structs); 2026-12-19 (CI checks each member's library alone, after #71's `tokio::join!` built only through feature unification; measured 152 s warm and 223 s cold on 2 cores, all 15 members pass); 2026-12-20 (`.githooks/pre-commit` rebuilds the dists when SDK or module sources are staged and fails on an unstaged dist change: a stale dist was pushed twice; the guard's rule 5 refuses a leftover temporary debug mark in a comment, after one reached a pushed commit) | next time a lesson repeats; start by listing the lessons a script could catch |
| RO7 Restore drill | quarterly, and before the first customer | not yet | before the first customer |
| GitHub vulnerability alerts | on | 2026-12-14 | n/a |
