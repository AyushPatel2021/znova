# znova: rules for working in this repository

Scope: this file governs the files git tracks here. Any untracked folder in this directory is a separate
project with its own rules; these rules do not apply there and nothing from there is copied in.

## Start here: every session and after every compaction

1. Read `docs/status.md`: current phase, next steps, open questions and the owner's standing preferences. It is
   the current state only; `docs/status-detail.md` holds each item's detail and `docs/status-history.md` the
   finished history, both read only when needed. Then `gh -R AyushPatel2021/znova issue list --label P1 --state
   open`: the work queue is GitHub Issues, milestone by milestone (`docs/status.md` "Work queue").
2. Read the sections of `docs/decisions.md` (what was chosen) and `docs/structure.md` (where things go) that the
   code you touch is governed by, found through the index at the top of `docs/decisions.md`: never the whole
   file. Never re-decide something recorded there; change it only by editing the file in the same commit, with
   the reason.
3. Keep `docs/status.md` true: update it in the same commit as the work, so the next session, or this one
   after a compaction, continues without asking. A new item gets an issue (P1/P2/P3, area, kind) and, if it
   needs more than the issue holds, its detail in `docs/status-detail.md`; finished items move to
   `docs/status-history.md`.
4. Decisions, plans and progress live in these files and in the GitHub issues they cite, never only in the
   conversation.
5. Before any UI or design work, read `docs/design.md` (the client's direction and what the framework must provide
   for it).
6. For an overview of every file (purpose, public items, crate dependencies) grep
   `docs/generated/code-map.md`, never read it whole; it is regenerated at session start and after compaction
   (`tools/code_map.py`; rerun it after adding or renaming files). Use it to find the right file, then read that
   file itself.

## Autopilot mode (the owner is not here)

Most work runs unattended, at night and at weekends: the autopilot on the VM starts and stops the lead by usage
windows. In that mode, and again after every compaction (read this section and the top of `docs/status.md`
first, the session hook injects them):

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

## Nothing goes stale

Every change updates everything that describes it, in the same commit. Before committing, check this map:

| When you change | Also update |
|---|---|
| any work item, phase or plan | the issue, plus `docs/status.md` when the phase or a standing rule changes |
| a choice or a trade-off | `docs/decisions.md` (with the reason) |
| a crate, package, folder or module layout | `docs/structure.md` |
| an error code | `docs/error-codes.md` |
| a dependency (add, bump, remove) | `DEPENDENCIES.md` |
| a rule, command or gate | this file (a gate's detail: `docs/structure.md` section 8 "Gates in detail") |
| a `ZN_*` setting (add, rename, default, range) | `docs/structure.md` section 7 "Server and build settings" |
| a CLI command or its output | its help text, `docs/structure.md` section 7, and any tool that calls it |
| an HTTP route of zn-server | `observe::ROUTES` (the metrics' route label) |

Our own tools (`zn` CLI, `zn ui`, guard, checks) evolve with the framework: when a feature lands, extend the
tool that inspects or tests it in the same change, so no tool lags behind what it checks.

Status, status-detail and decisions lines that describe a change ride in that change's own PR (owner, 2026-12-29).
A separate docs PR is only for a review row or a routine, and even those go into the next PR when one opens within
the hour.

## Agents work as one team

- Each agent gets disjoint files, the contract it builds against, and the name it reports to.
- A contract change (manifest, filter, query model, physical naming) is made first, alone, then
  announced to every agent building on it. Nobody changes a shared contract silently.
- Agents commit work in progress at least every 30 minutes AND push it to GitHub
  (`git push -u origin <branch>`), and keep a handoff in their worktree, so a stop (usage limit, crash,
  the laptop closing) loses nothing. Handoffs are also copied to the private research notes (a separate
  private repository, never part of this one) and pushed there.
- **Fast checks locally, full runs in CI.** Locally run only what the change touches: `cargo fmt --all
  --check`, `cargo clippy -p <crate> --all-targets -- -D warnings`, `cargo test -p <crate>`,
  `tools/guard.sh`, `python3 tools/check_repo.py` (plus `pnpm typecheck && pnpm lint && pnpm test` for TypeScript).
  The full workspace tests, cargo-deny and the long database proofs run in CI on the pull request.
  When no compile place is free, `tools/branch_check.py` runs the same clippy and tests on a hosted runner (#1090).
  Do not spend time running the whole suite locally (owner, 2026-11-25): test what you changed and what
  directly depends on it (a crate's own tests, its callers' tests when a public signature changes, the
  one integration test file that covers the path), and let GitHub CI run everything else. Reviewers
  follow the same rule.
- **Every branch lands through a pull request:** push the branch, open a PR, the `reviewer` agent finds
  no must-fix, CI is green, then it is squash-merged into `main`, one at a time. Nothing merges on a red
  or pending check; a broken `main` is fixed before anything else. The required checks of `main` include
  "upgrade test (RO2)" (job id `upgrade`) and "each member builds alone" (job id `members`) (owner, 2026-12-29); a
  skipped job counts as passing.
  Use the `merge-branch` and `run-builders` skills.
- One compiling Rust builder at a time with a TypeScript builder beside it; on the VM up to two Rust builders
  (owner, 2026-12-22; `docs/status.md`), so a batch fits in memory and finishes inside one usage window. Design-heavy work runs
  on the `rust-builder` / `ts-builder` agents (Opus); mechanical work (docs sync, renames, test fill-in)
  on `docs-sync` or a Sonnet agent. Reviews use the read-only `reviewer` agent.
- **Whole-system reviews, on a schedule** (owner, 2026-12-14). Building without looking back piles up blind
  spots, so the lead reviews the whole system with several agents (one per area: SQL and engine, server and
  auth, runtime and jobs, TypeScript SDK, CI, docs and security) on a clock (owner, 2026-12-29), before new
  builders start: a read-only code review every 3 to 4 days and a measured review once a week, plus an early
  area review only when a large feature lands in that area. There is no trigger by a count of merged PRs. Two
  kinds, in turns. A read-only code review
  (no builds) finds structure, design, security and drift from these rules and ranks what to fix. A measured
  review runs what the first one only guessed: the bench gate, statement counts, a large scratch database,
  clippy and tests over everything (drop the scratch database after). Reading alone never justifies a speed
  change: a speed finding stays a guess until measured numbers or the PR's own before and after show it. Each
  agent reports at most 12 findings in under 5,000 characters (file:line, fix, gain, effort, verified or
  guess); the lead checks the top findings itself before queuing them, files the reports in the private notes,
  puts the P1 items in `docs/status.md` Next, and re-checks the previous review's open items first. The log of
  reviews and the next due date: `docs/status.md`, "System reviews". P1 and P2 findings each get their own issue;
  the P3 findings of one review go into one batch issue for that review, as a checklist (owner, 2026-12-29).
- **Routines** (owner, 2026-12-14): besides reviews, the lead keeps these going and logs each in `docs/status.md`
  "Routines": dependency and advisory scan daily (CI schedule) and an action and crate update pass weekly inside
  the 7-day cooldown; the upgrade test (previous release to current, with data, a second run changes nothing) on
  every PR that touches manifests, migrations or install; a security review by the strongest model monthly and
  before the first real customer; VM housekeeping weekly (disk, scratch databases, worktrees, stale branches, the list of finished `try/` branches: docs/structure.md section 8 "Branch checks");
  the autopilot usage report weekly (it also flags a last scheduled scan older than 36 h); a repeated mistake becomes a gate (`tools/guard.sh`,
  `tools/check_repo.py` or the pre_bash hook) only when it did real damage (a broken or red main, a leaked secret,
  lost data or lost work, a wrong merge), otherwise the lesson goes in the notes and memory, and the pre_bash hook's
  shell parsing does not grow for agents' own command styles (owner, 2026-12-29); a restore drill quarterly and before the first customer; owner questions open over 7
  days and PRs open over 3 days are raised weekly. Sandbox hardening has a finish line (owner, 2026-12-29;
  decisions 2.1): once the threat list is written and its open items closed, a sandbox change needs a new threat or
  a finding with a working exploit; the monthly security review stays.

## Non-negotiable

1. **Our own vocabulary only.** No product names or terms from other business platforms in code,
   comments, docs, file names, identifiers or commit messages. `tools/guard.sh` enforces a banned list
   stored encoded in `config/banned-terms.b64`; never decode it into a tracked file.
2. **No version labels for znova itself in prose.** It is znova; releases are semver in manifests only.
3. **Clean views.** Views and components are Vue single files (`.vue`: template, optional
   `<script setup lang="ts">`, optional `<style scoped>`); a large script or style moves to its own
   `name.ts` / `name.css` beside it (owner, 2026-11-25). No `.tsx/.jsx/.svelte`, no `style=""`
   attributes (styles use tokens), no `on*` attributes, no `v-html`. Views use our components (decisions 4
   "Views"); widgets are named and typed.
4. **Split by feature.** Keep each file focused on one feature and readable; split when a file mixes
   features, never by arbitrary chunk. There is no fixed line limit (owner, 2026-11-22); for this
   repository this overrides the 500-line rule in the owner's machine-wide CLAUDE.md.
5. **Framework never imports a module**, not even `base`. Modules use only `@znova/sdk` and
   `@znova/client`, and other modules only through their declared public surface.
6. **Postgres is the only store of facts.** Everything else is a rebuildable projection.
7. **All SQL comes from `zn-sql`.** No other crate holds a Postgres client or builds SQL strings.
8. **Tenant isolation:** `tenant_id` leads every key and index, FKs are composite, FORCE RLS is on, every
   compiled statement is tenant-filtered. One exception (owner, 2026-12-05; decisions 7.1): a small fixed set of
   reviewed cross-tenant functions, owned by the `zn_across` role, may return tenant ids and counts only, never
   row data; each is tested, and their indexes (`zn_job_schedule (next_at)`, the change log's `txid`) are the
   only ones not led by `tenant_id`.
9. **One access path for every channel** (UI, API, MCP, chat, realtime, export, search, jobs). Unreadable
   means not found. Filtering or sorting on a field needs read permission on it.
10. **AI acts as the calling user.** No elevated access on any AI path; writes are proposals; every action
    declares `ai: auto | confirm | never`.
11. **Secrets** never in the repo, env files, logs, exports, embeddings or prompts.
12. **All outbound HTTP through `zn-egress`.** No other HTTP client.
13. **`#![forbid(unsafe_code)]`** in every crate except `zn-runtime` (the QuickJS bridge).
14. **Migrations follow `docs/decisions.md` section 5:** expand, backfill, contract; soft drops; risk
    levels; no hand-written DDL outside the planner.
15. **Dependencies are a liability** (`docs/decisions.md` section 10). Add one only when it is stable,
    maintained, permissively licensed and clearly cheaper than our own code; record it in
    `DEPENDENCIES.md`; use it only through its `zn-*` wrapper; never bypass the 7-day cooldown without a
    `Security-Bypass:` advisory line. Never run `npx` or `pnpm dlx`. pgvector is pre-approved.
16. **No compromise on quality.** Strict types, clippy pedantic, lint and format clean, tests for every
    logic file and migration. Never skip, silence or weaken a check to get green; fix the cause.
17. **Round trips are a budget, designed first** (owner, 2026-11-25). Every read and write path is
    designed for the fewest database round trips before it is built, never grown query by query: a
    screen's read is one statement (refs, display names, children and the capped count composed in), a
    write set is one pipelined transaction, an action of any size is two, sign-in checks hit a cache.
    No query inside a per-record or per-field loop. Every endpoint states its budget, a test counts the
    statements it sends and fails above it, and a PR that raises a count says why in decisions. The same
    applies to every other expensive boundary: sandbox calls, network calls, AI calls.
18. **Every boundary has a limit, a timeout and a fair share** (owner, 2026-11-25). Nothing grows with
    input, data or tenants unchecked:
    - Input limits everywhere (body size, list lengths, filter depth and nodes, string lengths, batch and
      file sizes): refused with a code, never truncated silently.
    - A timeout on every await that leaves the process (database, sandbox, network, AI) and on every lock
      wait; retries bounded with backoff and jitter; concurrency bounded by pools and semaphores, never an
      unbounded spawn.
    - No unbounded reads: every query has a limit or a proven bound per page; paging is keyset; counts are
      capped, with an exact count always reachable.
    - **Data is never capped** (owner, 2026-12-05): every list, search, relation and company set works at any size; an answer is a page with a continuation (a keyset cursor, `more`, "show more"), never a refusal for being big and never a silent cut. Protection limits (request size, timeouts, rate limits, upload size, concurrency) are operator settings with documented defaults, never fixed in code.
    - An index for every declared filter, sort, foreign key and rule path (the planner creates them; an
      unindexed path is a zn check finding).
    - A fair share per tenant for requests, jobs and sandbox time, so one tenant cannot starve others.
    - Scale: nothing O(tenants) per request, registry work linear in models and fields, DDL on large
      tables never rewrites or blocks them (concurrent indexes, no volatile defaults on ADD COLUMN).
    Each limit is a named setting with a documented default and a test at the limit.
19. **Security is proven on every path, never assumed** (owner, 2026-11-25). Every new endpoint, job,
    CLI command, tool or AI path goes through the one access path and the tenant admission check and has
    tests for: an unreadable record answers exactly like a missing one (same code, no timing gap); a
    held or suspended tenant is refused; secrets and tokens never reach logs, Debug output, errors or
    panics (a canary test); tokens and passwords are compared in constant time; sign-in and expensive
    operations are rate limited. Owner or admin database connections are used only by the planner, the
    install executor and `zn maintain` (partitions ahead, retention). Admin actions leave an audit record.
20. **Measure what matters.** Statements per request, sandbox time, pool waits, lock waits and slow
    queries are recorded per endpoint as metrics and per tenant on the request lines (a tenant id is never a
    metric label; decisions 8 "Per tenant without tenant labels"); latency budgets and benchmarks run in CI and
    fail on regression. A design without numbers is not done.
21. **System design toolkit** (owner, 2026-11-28). Every design is checked against the concepts of
    docs/decisions.md section 12: the PR says which apply and how, and which do not and why. The
    reviewer agent checks it.

## Gates

Enforced now. How each gate checks, its exact triggers and allowlists: `docs/structure.md` section 8 "Gates in
detail" (read the matching bullet before changing a gate or when one fails).
- `tools/guard.sh` (pre-commit, commit-msg, CI; `--history` checks every commit message after `HISTORY_FROM`, the
  last commit before three words were banned, up to HEAD): rules 1, 3 (file
  types and `.vue` attributes and bindings: no binding of an `on*` key anywhere, no argument-less or dynamic
  `v-bind`, `^` attribute or `v-pre` in module views; decisions 4.2 part 11.1), no embedded repositories, no leftover temporary debug mark in a comment, and rule 11 (secret-shaped
  strings in every indexed file and commit message, reported as file and line only, never the text), and no
  co-author trailer line in a commit message (`--msg`, `--history`; #564), and no pull request number `(#N)` at the
  end of a commit's subject (`--msg` only: the squash merge adds it; #348). A check whose
  grep cannot run fails the guard, never reads as clean. Banned list: `config/banned-terms.b64`, never decoded
  into a tracked file.
  `tools/guard.sh --text FILE` checks a body before it is posted on GitHub (issue, PR, comment): run it on every one.
- `tools/check_repo.py` (pre-commit, CI): pinned config (cooldown, toolchain, Node, pnpm, action SHAs, image digests,
  no npx), docs sync (error codes, dependencies, crates and packages, `docs/status.md` touched when files are added or
  removed), workflow safety for a public repository, and rules 7, 11, 12, 13, 17 to 20 as code scans: SQL and Postgres
  clients only in zn-sql, outbound sockets only in `zn-egress`, `unsafe` only in `zn-runtime`'s `quickjs/raw.rs`,
  pools from `DbConfig::requests|jobs|install`, every `Semaphore::new` through `zn-fair` or `SEMAPHORE_ALLOWED`,
  secrets in `Debug` (write `Debug` by hand like zn-auth's `Token`), private paths, password-like literals and account
  file paths, check commands and `git` piped without `pipefail`, session-ending calls in a condition, null bench
  baselines or baselines without their environment, guide and code settings, tool self-tests, status rows and numbers,
  the review log section, and raised codes (a code row of `docs/error-codes.md` must be raised in code or say
  reserved), test-only crate features (also forwarded through another crate's `[features]`) only in dev-dependencies,
  and no tokio `test-util` in any manifest, `Cargo.lock` naming the dependencies of each member's manifest, one row per
  error code and no upper wall-clock bound asserted in a Rust or TypeScript test (`CLOCK_BOUND_ALLOWED` holds hang
  guards, `CLOCK_BOUND_OPEN` the older ones (#612) and only shrinks), and a tracked Python file that imports `decimal`
  installs a context trapping Inexact and Rounded, and a dated exception row of `DEPENDENCIES.md` ("at most
  YYYY-MM-DD"; the verdict read in any case after any punctuation) warns 14 days before its day and fails once it has
  passed, and every `spec/*.schema.json` has a byte-identical copy in `packages/sdk/schema/`, which holds nothing else
  (the schemas the SDK ships, #340). Every allowlist (`SEMAPHORE_ALLOWED`, `DEBUG_SECRET_ALLOWED`, `KEY_CHECK_ALLOWED`,
  `UNRAISED_ALLOWED`, `TOOL_TEST_REASONS`, `BUILD_SCRIPT_ALLOWED`, `CLOCK_BOUND_ALLOWED`, `PASSWORD_ALLOWED`,
  `DECIMAL_CONTEXT_ALLOWED`, `VUE_IMPORT_ALLOWED`, `TEST_OUTPUT_ALLOWED`, `OVERRIDING_ALLOWED`)
  entry needs its reason, and a stale entry fails. Also: build scripts only from an allowlist (a workspace crate with
  one in `BUILD_SCRIPT_ALLOWED` and in `deny.toml`'s `[bans.build] allow-build-scripts`, whose every name is in
  `Cargo.lock`), rule 5 (no non-test framework code under `crates/` or `packages/sdk/src` reads or imports a path into
  `modules/` or depends on a module) and rule 2 (no version label for znova in any tracked text). Every `*.test.ts` is
  one `pnpm test` runs, and every module lib file, logic file and model file with functions has its test beside it.
  Vue (`vue`, `vue/*`, `@vue/*`) is imported only by the files of `VUE_IMPORT_ALLOWED` (today the view parser's
  wrapper, `packages/sdk/src/view-parse.ts`; decisions 4.2 part 11.1).
  Outside tests, `OVERRIDING SYSTEM VALUE` only in the files of `OVERRIDING_ALLOWED` (zn-sql's two cascade files),
  and `OVERRIDING USER VALUE` or a `COPY ... FROM` STDIN, PROGRAM or file nowhere: every identity is generated always
  (#754).
  No `*.test.ts` assigns to a `write`, `_write` or `_writev` member or redefines or mocks `stdout` or `stderr`: it
  would swallow the test runner's own reports (#756); CI also fails a test file whose JUnit report holds another
  count of top-level tests than it declares (`tools/test_timings.py --counts`; a `// tests: N` line states it).
  An added line of a tracked document never dates a note ("(owner, D)", "(lead, D)", a date first in its
  parentheses) after the day it is committed (`--staged`, `--base`), and an added line of `docs/status.md` or
  `docs/status-detail.md` never says "in review": it reads as it will after the merge ("in #N", "merged in #N").
  RO6 (#348): a module's or upgrade fixture version's changed dist raises its `module.version` against the merge
  base with main (`--staged`, `--base`); no framework migration number is taken by two ids in non-test code; and no
  test prints (`eprint!`/`eprintln!` in Rust test code, a console or stream write in a `*.test.ts`) outside
  `TEST_OUTPUT_ALLOWED`.
- CI shape (`ci.yml`, `scan.yml`): a `changes` job skips `rust`, `members`, `perf` and `cargo-deny` for markdown and
  `docs/` only changes (never `docs/error-codes.md`); job-level `if` only, never workflow-level `paths:`, so the seven
  required checks always report; `scan.yml` (RO1) runs `cargo deny check` and `pnpm audit` daily and fails loudly (an advisory
  that does not apply is tolerated only through `audit.ignore` with a reason and a DEPENDENCIES.md line).
- Modules (CI): every module builds with `zn-build --frozen` and matches its committed `dist/`; `zn check` and
  `zn test` pass over all of them; shipped data is checked by `zn-build`'s data check in the same build.
- TypeScript (CI, pre-commit): `pnpm lint` (oxlint with type-aware promise rules, warnings fail) and
  `check_repo.py`'s whitespace check (decisions 9).
- `cargo deny check` (CI): licences, bans, wrappers, feature bans, the build-script allowlist, sources, advisories; CI also runs fmt, clippy with
  warnings as errors and tests against Postgres 18 (two groups of test binaries and clippy at once,
  `docs/structure.md` section 8), and, in its own job (`members`, a required check), checks each member's
  library alone.
- `tools/hooks/pre_bash.py` (Claude Code hook): blocks `git add -A/./--all`, `--no-verify` (and every
  shortened form git accepts), force, mirror and deleting pushes, another config file for git, `git
  stash` without `-m`, `git checkout -- <file>`, `checkout -f`, `git restore` without `--staged`, `npx`/`pnpm dlx`,
  cooldown bypass and destructive git commands, also through git options, `bash -c`, `eval` and `core.hooksPath`
  set to anything but `.githooks`; a `gh` issue, PR or comment with an inline body, or a body file that
  `tools/guard.sh --text` refuses; and (RO6, #348) `gh pr edit`, `gh issue view` without `--json` and `gh api -R`,
  a test run piped into `head`, `grep -q`, `grep -m`, a `sed` with a `q` command or an `awk` with `exit`, and a
  Cargo target directory shared across worktrees; and
  (#884) `flock /tmp/zn-cargo.lock` held around a cargo build, test, clippy, check, bench, doc, fix or llvm-cov of
  more than one package (take the lock per package, one command each). It guards the agents; CI is the backstop.
- The 7-day cooldown via `.cargo/config.toml`, honoured only by the pinned toolchain: always build inside the repo,
  where `rust-toolchain.toml` applies.
- Rule 17 (CI): `zn_sql::meter` and `zn_testkit::Budget`; `crates/zn-server/tests/roundtrips.rs` holds a budget per
  route and fails on a route without one or a count above or below it.
- Rule 20 (CI): the `perf` job runs every bench under valgrind through `tools/bench.py check` against
  `tools/bench-baselines.json` (a bench and a baseline must pair); `check_repo.py` fails a reporting method
  `metrics.rs` does not read; `crates/zn-server/tests/observe.rs` proves nothing secret reaches the request lines,
  series or errors; a declared route missing from `observe::ROUTES` fails a test.
- The upgrade test (RO2, CI job `upgrade`; `tools/upgrade_gate.py`, `spec/upgrade/`): when a change touches the
  gate's paths (fixed ones, and the sources and manifests of `zn-install`, `zn-schema`, `zn-sql` and their
  dependencies), the release before (the first parent of the commit) is migrated and seeded, upgraded by this one
  and checked: nothing lost, values kept, both releases serve, a second run changes nothing, same schema as a fresh
  install, and a framework table this release adds holds seeded rows or is in `UNSEEDED` (check 6), whose entry
  fails as stale once the seed fills its table. A value or row a migration changes on purpose goes in
  `VALUE_CHANGES` or `ROW_DROPS` with its migration and reason. `check_repo.py` fails a Rust file outside the paths
  that builds framework migration steps. A required check of `main`.
- Tenants already up to date (CI, `cargo test -p zn-install`): every `.rs` file of `crates/zn-install/src` is in
  `zn_install::sync::SOURCES` or in `sync/tests.rs` `OUTSIDE` with a reason; a change in another crate that changes
  what the data half writes raises `SYNC_VERSION` (decisions 5).
- `.githooks/pre-push`: `cargo clippy --all-targets -- -D warnings` over the members the pushed commits change and
  their direct dependents (`tools/push_crates.py`). It takes `/tmp/zn-cargo.lock` itself, so `git push` runs bare:
  never inside `flock /tmp/zn-cargo.lock` (refused at once); any other wait stops after `ZN_PUSH_LOCK_WAIT_S`.
  When the push holds HEAD it first runs `tools/check_repo.py --base origin/main` (#564). Only a push whose every ref
  goes to `refs/heads/try/` skips clippy (`tools/branch_check.py` runs it on a hosted runner, #1090), and the `repo` job
  fails a pull request from a `try/` branch. Any other push skips it only when finished branch checks of exactly the
  pushed commit, by the workflow and tool of `origin/main`, say that clippy passed for every crate the hook names (never
  for the whole workspace); anything else runs it here, and the hook prints which it was (#1107).
- `.githooks/pre-commit`: guard, `check_repo --staged`, `cargo fmt --check` when a `.rs` file is staged, the
  self-test of every staged repository tool (`--staged` never runs a self-test), CI's `pnpm typecheck` on the
  `.nvmrc` Node (another Node is refused) when a `.ts`, `.vue` or `tsconfig*.json` under `packages/`, `modules/` or
  `spec/` (or a root `tsconfig*.json`), or a type check input (the root or a package's `package.json`,
  `pnpm-lock.yaml`, `.nvmrc`, a built module's `dist/manifest.json`) is staged or deleted, `pnpm lint` on those
  same triggers and when any `.ts` or `.vue` file or `.oxlintrc.json` is staged, and, when a file under
  `packages/sdk/src/` (or `packages/sdk/NOTICE`), `modules/`, `spec/examples/` or `spec/upgrade/` is staged, a rebuild of every set of dists with
  `zn-build --frozen` that fails when a dist file changed, went missing or is new but not staged, or when the upgrade
  fixture's versions cannot be listed or there are none (`pnpm build:upgrade` too). The self-tests run
  without git's repository variables (`GIT_REPO_VARS`). Every trigger matches through one helper (`matched`): a
  grep that cannot run fails the commit, never reads as nothing staged.

Pending gates (bugs to fix first): the remaining gates for rules 18-20 are listed per finding by the
audit (kept in the private research notes; status.md background item 6) and land in the PRs that fix them; rule 20's open-loop
latency ceilings and A/B come with observability PR 2.

Every other rule gets its gate in the same change that introduces the code it governs; a rule that applies
to existing code but has no gate yet is a bug to fix first.

## Commands

```
git config core.hooksPath .githooks              once per clone
tools/guard.sh --self-test && tools/guard.sh     repository guard
tools/guard.sh --text FILE                       check an issue, PR or comment body before posting
docker compose -f dev/compose.yaml up -d --wait  Postgres 18 :54318, Valkey :63790, NATS :42220
docker compose -f dev/compose.yaml down          stop (add -v to delete data)
nvm use && pnpm install --frozen-lockfile        TypeScript workspace (Node from .nvmrc)
pnpm lint                                        TypeScript lint (after a typecheck, for the types)
pnpm typecheck && pnpm test                      SDK type checks (each upgrade fixture version too) and
                                                 tests (TEST_FLAGS: more node --test flags; CI adds a
                                                 JUnit report, and tools/test_timings.py prints each
                                                 file's time from it, slowest first; --counts fails a
                                                 file reporting other than the tests it declares)
pnpm build:examples [--frozen]                   rebuild spec/examples manifests
pnpm build:upgrade [--frozen]                    rebuild the upgrade gate's fixture module
                                                 (spec/upgrade/fixture, builds every version folder)
tools/upgrade_gate.py paths --base R --head R    whether a change runs the upgrade gate (RO2)
tools/upgrade_gate.py inputs REV                 the cache key of zn's build inputs at REV
tools/upgrade_gate.py seed-check                 the upgrade seed, cache inputs and allowlists
tools/upgrade_gate.py gate --old-zn P --new-zn P --old-tree D --work D
                                                 the whole upgrade test (more options:
                                                 docs/structure.md section 8)
pnpm build:modules [--frozen]                    rebuild every module in modules/ in one zn-build
                                                 run, in dependency order (CI: --frozen,
                                                 no diff allowed);
                                                 settings (zn-build env): docs/structure.md section 7
ZN_BREACHED_FILE=off cargo run -p zn-server      HTTP server; settings: docs/structure.md section 7
                                                 (no breached list in development, on purpose:
                                                 unset refuses the start, ZN-A623)
python3 tools/code_map.py                        regenerate docs/generated/code-map.md
python3 tools/formula_vectors.py                 regenerate spec/vectors/formula.json (--stdout: print)
python3 tools/generate_vectors.py                regenerate spec/vectors/generate.json (--stdout: print)
python3 tools/bench.py check|update|measure      instructions and heap blocks per bench iteration under
                                                 valgrind vs tools/bench-baselines.json (CI perf job;
                                                 valgrind is not needed locally; ZN_BENCH_JOBS: cargo
                                                 build jobs for the bench binaries, default 2, CI 4)
gh workflow run bench-measure.yml --ref <branch> measure a branch in CI, comparing nothing (never red on a
                                                 count; for new or moved baselines); then gh run list
                                                 --workflow bench-measure.yml and gh run download <id> -n
                                                 bench-measured
tools/branch_check.py <crate> ... [--only clippy|tests] [--test TARGET]
                                                 clippy and the tests of these crates for HEAD on a hosted
                                                 runner, without a pull request and without the build lock:
                                                 pushes try/<branch>, waits, prints the failures (exit 0
                                                 passed, 1 failed, 2 no verdict). Not a gate: CI on the pull
                                                 request still decides (docs/structure.md section 8).
                                                 The push hook takes its clippy answer for the same commit
cargo run -p zn-cli -- <command>                 the zn CLI: new, build, check, test, plan, migrate,
                                                 tenant create|token|release, secret
                                                 keygen|set|list|delete, serve, maintain
                                                 (time partitions ahead and past retention,
                                                 then the audit anchors on stdout; owner
                                                 connection; schedule it), audit verify
                                                 (the audit log's hash chains, optionally
                                                 through an anchor or a file of them),
                                                 passwords build|check (the breached
                                                 password list), jobs requeue (dead
                                                 jobs ready again) (zn help;
                                                 docs/structure.md section 7)
```

## Working style

- Read the code a change touches end to end before editing; fix root causes in the shared function.
- Build everything structurally (owner, 2026-12-29): every feature is a general mechanism declared in the contracts
  (manifest, view and action registries, query model) and works the same for every model, module and tenant; no
  special case for one model, field, screen or module in framework code, no hard-coded names, no one-off paths. If
  a need looks particular, find the general rule behind it and build that (record it in decisions). A violation is
  a review must-fix.
- New fields with the field group, new functions at the end of their file, one model per file.
- Shared registration lists (workspace members, module lists, registries): append at the end.
- Parallel agents get disjoint files; say in each brief who they report to.
- Commits: conventional commit messages, no `Co-Authored-By` trailers.
- Close any headless browser you start, and drop scratch databases when done.
- Design skills (owner, 2026-11-28): use `unslop` (de-AI the look of UI) and `logo-design` (logo
  process, critique and SVG construction) for design work. Use their guidance only: never their
  scripts that install or run Playwright or `npx` (rule 15, `zn ui` is ours); logo-design's local
  SVG tools (`rsvg-convert`) are fine.
