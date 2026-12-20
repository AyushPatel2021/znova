# znova: rules for working in this repository

Scope: this file governs the files git tracks here. Any untracked folder in this directory is a separate
project with its own rules; these rules do not apply there and nothing from there is copied in.

## Start here: every session and after every compaction

1. Read `docs/status.md`: current phase, next steps, open questions and the owner's standing preferences.
2. Read `docs/decisions.md` (what was chosen) and `docs/structure.md` (where things go) before touching code
   they govern. Never re-decide something recorded there; change it only by editing the file in the same
   commit, with the reason.
3. Keep `docs/status.md` true: update it in the same commit as the work, so the next session, or this one
   after a compaction, continues without asking.
4. Decisions, plans and progress live in these files, never only in the conversation.
5. Before any UI or design work, read `docs/design.md` (the owner's direction for the client).
6. For an overview of every file (purpose, public items, crate dependencies) read
   `docs/generated/code-map.md`, regenerated at session start and after compaction (`tools/code_map.py`;
   rerun it after adding or renaming files). Use it to find the right file, then read that file itself.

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
| any work item, phase or plan | `docs/status.md` |
| a choice or a trade-off | `docs/decisions.md` (with the reason) |
| a crate, package, folder or module layout | `docs/structure.md` |
| an error code | `docs/error-codes.md` |
| a dependency (add, bump, remove) | `DEPENDENCIES.md` |
| a rule, command or gate | this file |
| a CLI command or its output | its help text, `docs/structure.md` section 7, and any tool that calls it |
| an HTTP route of zn-server | `observe::ROUTES` (the metrics' route label) |

Our own tools (`zn` CLI, `zn ui`, guard, checks) evolve with the framework: when a feature lands, extend the
tool that inspects or tests it in the same change, so no tool lags behind what it checks.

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
  `tools/guard.sh`, `python3 tools/check_repo.py` (plus `pnpm typecheck && pnpm test` for TypeScript).
  The full workspace tests, cargo-deny and the long database proofs run in CI on the pull request.
  Do not spend time running the whole suite locally (owner, 2026-11-25): test what you changed and what
  directly depends on it (a crate's own tests, its callers' tests when a public signature changes, the
  one integration test file that covers the path), and let GitHub CI run everything else. Reviewers
  follow the same rule.
- **Every branch lands through a pull request:** push the branch, open a PR, the `reviewer` agent finds
  no must-fix, CI is green, then it is squash-merged into `main`, one at a time. Nothing merges on a red
  or pending check; a broken `main` is fixed before anything else. Use the `merge-branch` and
  `run-builders` skills.
- At most three Rust builders at once (8 GB machine: compile memory) plus one TypeScript builder, so a
  batch fits in memory and finishes inside one usage window. Design-heavy work runs
  on the `rust-builder` / `ts-builder` agents (Opus); mechanical work (docs sync, renames, test fill-in)
  on `docs-sync` or a Sonnet agent. Reviews use the read-only `reviewer` agent.
- **Whole-system reviews, on a schedule** (owner, 2026-12-14). Building without looking back piles up blind
  spots, so the lead reviews the whole system with several agents (one per area: SQL and engine, server and
  auth, runtime and jobs, TypeScript SDK, CI, docs and security) at least every two weeks and after every 15
  merged PRs, whichever comes first, before new builders start. Two kinds, in turns. A read-only code review
  (no builds) finds structure, design, security and drift from these rules and ranks what to fix. A measured
  review runs what the first one only guessed: the bench gate, statement counts, a large scratch database,
  clippy and tests over everything (drop the scratch database after). Reading alone never justifies a speed
  change: a speed finding stays a guess until measured numbers or the PR's own before and after show it. Each
  agent reports at most 12 findings in under 5,000 characters (file:line, fix, gain, effort, verified or
  guess); the lead checks the top findings itself before queuing them, files the reports in the private notes,
  puts the P1 items in `docs/status.md` Next, and re-checks the previous review's open items first. The log of
  reviews and the next due date: `docs/status.md`, "System reviews".
- **Routines** (owner, 2026-12-14): besides reviews, the lead keeps these going and logs each in `docs/status.md`
  "Routines": dependency and advisory scan daily (CI schedule) and an action and crate update pass weekly inside
  the 7-day cooldown; the upgrade test (previous release to current, with data, a second run changes nothing) on
  every PR that touches manifests, migrations or install; a security review by the strongest model monthly and
  before the first real customer; VM housekeeping weekly (disk, scratch databases, worktrees, stale branches);
  the autopilot usage report weekly; a lesson that repeats becomes a gate in `tools/guard.sh` or
  `tools/check_repo.py`; a restore drill quarterly and before the first customer; owner questions open over 7
  days and PRs open over 3 days are raised weekly.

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

Enforced now:
- `tools/guard.sh` (pre-commit, commit-msg, CI; `--history` in CI checks every commit message on HEAD):
  rules 1, 3 (file types), no embedded repositories, no leftover temporary debug mark in a comment (the word of
  the builders' debug tag after a comment opener, RO6; reported as file and line), and rule 11
  (secret-shaped strings in every file in the index and in commit messages: a PEM private key block, a GitHub
  token `ghp_`, `gho_`, `ghs_`, `ghu_`, `ghr_` or `github_pat_`, an AWS key id `AKIA` or `ASIA`, a Slack token
  `xoxb-` and kin, an Anthropic key `sk-ant-` or an OpenAI key `sk-` or `sk-proj-`, a Google API key `AIza`, a
  GitLab token `glpat-`, an npm token `npm_`, a Stripe live key `sk_live_` or `rk_live_`, a URL with an inline password
  unless the password is a placeholder (`p`, `pw`, `pass`, `secret`,
  `x...`, `*...`, `{...}`, `$VAR`, `%s`) or the host is reserved (`example`, `example.com`, `.net`, `.org`,
  `*.example`, `*.test`, `*.invalid`, the documentation address ranges); reported as file and line only, never
  the text; the self-test builds every trigger at run time); rule 3's `.vue` attributes are caught quoted (after
  whitespace or at the start of a line) or unquoted inside a tag that opens on the same line. A check whose grep cannot run (exit above 1)
  fails the guard, never reads as clean (self-tested with a broken grep and with a `git` whose grep fails, each `git grep` check by name).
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
  switches (zn-sql's `admin` and `meter` features and zn-install's `test-clock` only in dev-dependencies
  or through zn-testkit, never
  in the root `[workspace.dependencies]`, and zn-testkit only ever a dev-dependency), and connection
  limits (outside tests, `src/` of every crate but zn-testkit: no path to `DbConfig::new`,
  `Control::connect` or `Admin::connect`, called or not, raw (`r#new`), qualified (`<DbConfig>::`,
  with a path prefix or `as Trait`) or through an alias (`as`, `type`, generic `type`) declared in any
  file; no raw `open_owned` outside zn-sql's bounded paths and no tokio-postgres `connect` outside
  `db.rs`; nested comments are blanked and a test module whose braces never close is an error; out
  of scope are paths built by a macro and `Self::new` inside an `impl ... for DbConfig` (an
  extension trait on the foreign type). Pools come from
  `DbConfig::requests|jobs|install` or a literal, connections from `connect_with`, so a lane without
  server-side bounds cannot be added unnoticed; decisions 8), and the formula vectors
  (`spec/vectors/formula.json` is byte for byte what `tools/formula_vectors.py` writes, both read from the
  index; `packages/sdk/test/formula-vectors.test.ts` checks the same and runs every vector through
  `@znova/sdk/decimal` and the bundle's formula evaluator), and fair shares (every `Semaphore::new` or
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
  `docs/guide/` page, read from the index, is one the Commands section below names, a prefix such as
  `ZN_FILTER_*` matching some name there, so a guide never sends an operator to a renamed or missing setting),
  and tool self-tests (`check_tool_tests`: every tracked file under `tools/` that is neither data nor inside a package
  has a one-line `run: ... tools/x --self-test` step in a workflow, sits in the self-test list of `.githooks/pre-commit`
  and reads `--self-test`, or `TOOL_TEST_REASONS` says what tests it instead, today the two data generators; a stale
  reason, step or hook entry fails, and so does a self-test step under an `if:` or with `continue-on-error`), and the
  key check store (`check_key_check_store`: `Keys::checked` only in `crates/zn-server/src/lib.rs` outside test code,
  through any alias or qualified path; `KEY_CHECK_ALLOWED`, a stale entry fails), and status rows
  (`check_status_rows`: a `docs/status.md` line calling `#N` in review, under review or in a pull request fails
  while a squash commit `... (#N)` is in the history HEAD shares with the base (every merge base with `--base`,
  which must resolve, else `origin/main`, else HEAD), so a branch's own commit ending `(#N)` is not read as
  merged; CI checks out the full history).
- CI shape (`.github/workflows/ci.yml`): a `changes` job skips `rust`, `perf` and `cargo-deny` on a pull request
  that changes only markdown or `docs/` (never `docs/error-codes.md`, which is compiled in); job-level `if` only,
  never workflow-level `paths:`, so the five required checks always report. A newer push cancels the older
  run of a pull request, never of `main`, where each commit is its own concurrency group, so every merge
  runs to the end and gets its verdict. `rust`, `perf` and `cargo-deny`
  wait for `repo`. Cargo and pnpm caches are restored everywhere and saved on pushes to `main` only. Every
  checkout is a deliberately duplicated step: one more try after a failure or 3 minutes, inside a job
  timeout that holds both; the cargo-deny
  download retries (ci.yml and scan.yml). CI sets
  `CARGO_INCREMENTAL=0`, `CARGO_PROFILE_DEV_DEBUG=line-tables-only` and `ZN_BUILD_CACHE=off` (every module
  evaluated, never reused) and installs only rustfmt and clippy
  (`RUSTUP_TOOLCHAIN` overrides the file for editor components). The rust job starts Postgres in a step, not a
  service container: the image of `dev/compose.yaml` by the same digest, from Google's Docker Hub mirror first
  and Docker Hub second, three rounds with backoff, so one registry refusing pulls does not fail every PR.
  It runs with the server flags of `dev/compose.yaml` (`pg_stat_statements` preloaded, which `answers.rs` reads).
  `.github/workflows/scan.yml` (RO1) runs `cargo deny check` and `pnpm audit` daily, on each push to `main`
  and on demand, read-only, and fails loudly. `pnpm audit` keeps
  its default level (any severity fails); an advisory that does not apply is tolerated only through
  `audit.ignore` (a GHSA id) in `pnpm-workspace.yaml` with a reason beside it and a line in DEPENDENCIES.md.
- Modules (CI): every module in `modules/` builds with `zn-build --frozen` and matches its committed
  `dist/`; `zn check` passes over all of them (`crates/zn-engine/tests/modules.rs`, and through the
  `zn` CLI in `crates/zn-cli/tests/modules.rs`), and so does `zn test` (every module's model, lib and logic tests in
  QuickJS against its bundle; the rust job has the pinned Node); shipped data is checked by
  `modules/data.test.ts`.
- `cargo deny check` (CI): licences, bans, wrappers, feature bans (rquickjs `allocator`/`rust-alloc`), sources, advisories. CI also runs fmt, clippy with
  warnings as errors, each member's library checked alone (`cargo check -p <member> --lib`: features unify across
  the workspace build, so a crate that builds only beside others fails), and tests against Postgres 18.
- `tools/hooks/pre_bash.py` (Claude Code hook): blocks `git add -A/./--all`, `--no-verify`, force pushes, `git
  stash` without `-m` (`pop`, `drop`, `clear` and `-u` included; `list`, `show` and `apply` pass: the stack is shared
  by every worktree), `git checkout -- <file>`, `checkout -f` and `git restore` without `--staged` (they drop every
  uncommitted change in the file; a `checkout <file>` without `--` reads like a branch and passes),
  `npx`/`pnpm dlx`, cooldown bypass and destructive git commands; it also reads through git's own options
  (`git -C dir`, `git -c k=v`, quoted or not), a command passed to `bash -c '...'` or `eval '...'`, lines joined
  by a backslash, combined short flags (`-nm`), `git add *`, `+refspec` pushes, `GIT_CONFIG_*` settings and
  `core.hooksPath` set to anything but `.githooks` (reading it is fine); a heredoc's body is data, like quoted
  text, unless a shell or `eval` reads it. It guards the agents; CI is the backstop.
- The 7-day cooldown via `.cargo/config.toml`, honoured only by the pinned toolchain: always build inside
  the repo, where `rust-toolchain.toml` applies.
- Rule 17 (CI): `zn_sql::meter` counts what each request sends and `zn_testkit::Budget` compares it
  exactly; `crates/zn-server/tests/roundtrips.rs` holds a budget per route and fails on a route
  without one, on a count above or below its budget, or on a read of 100 records sending more than a
  read of one.
- Rule 20 (CI): the `perf` job runs every bench binary (`[[bench]] harness = false`, iterations as its
  argument) under valgrind through `tools/bench.py check`: instructions per iteration above
  `tools/bench-baselines.json` by 2 % or below it by 5 % fail, heap blocks per iteration exact, a bench
  without a baseline or a baseline without a bench fails. `tools/check_repo.py` fails on a reporting
  method outside tests (`pub fn x(&self) -> XStats`, a `pub fn x(&self)` whose return type holds an `XStat` or
  `XStats` type, such as `-> [(&str, KeyStat); 4]`, or any `pub fn stats(&self ...)`) that
  `crates/zn-server/src/metrics.rs` does not read (the call `.x(` and the `XStats` type in its code,
  not its comments, and the method's type named), and on a `Fair::new` outside tests in a file it does
  not name. `crates/zn-server/tests/observe.rs` proves the request lines, series and ids, cut
  requests, that no secret, header, path, query or value reaches a line, a scrape or an error answer,
  and the operator listener's token, rate and single scrape; `observe::codes()` reads every `ZN-H`,
  `ZN-A` and `ZN-F` code from `docs/error-codes.md` (compiled in), and a test fails on a declared
  route missing from `observe::ROUTES`.
- Tenants already up to date (CI, `cargo test -p zn-install`): every `.rs` file of `crates/zn-install/src`
  (test modules aside) is either in `zn_install::sync::SOURCES`, whose text is in the run's key so a change
  to it moves every tenant once, or in `sync/tests.rs` `OUTSIDE` with the reason it writes nothing a tenant
  keeps; a new file, a listed file gone or a compiled text unlike the file fails. A change in another crate
  that changes what the data half writes raises `SYNC_VERSION` (decisions 5 "Tenants already up to
  date").
- `.githooks/pre-push` (routine RO6: pushing before clippy finished turned CI red twice): `cargo clippy
  --all-targets -- -D warnings` over the members the pushed commits change since they left `origin/main` (a
  file outside `crates/`, such as `docs/error-codes.md` or a spec example's `dist/`, counts for every member
  that compiles it in with `include_str!` or `include_bytes!` of a literal path), plus the members that depend
  on them directly (`tools/push_crates.py`, self-tested in CI on a made-up workspace and on this one); a
  change to the root Cargo files, the toolchain or the cargo or clippy config lints the whole workspace; a
  push that changes nothing a member compiles skips it. It takes `/tmp/zn-cargo.lock` like the builders' cargo runs,
  so `git push` runs bare: a push inside `flock /tmp/zn-cargo.lock` is refused at once (it would wait for its own
  lock), and any other wait stops after `ZN_PUSH_LOCK_WAIT_S` (1800 s, 1 to 86400; rule 18).
- `.githooks/pre-commit`: guard, `check_repo --staged`, `cargo fmt --check` when a `.rs` file is staged, and the
  self-test of every repository tool that is staged (`guard.sh`, `check_repo.py`, `hooks/pre_bash.py`,
  `push_crates.py`, `code_map.py`, `bench.py`), as CI runs them: `--staged` never runs a self-test, and an
  allowlist entry the self-test's fixtures did not use once turned CI red. The self-tests run without git's
  repository variables (`GIT_DIR`, `GIT_INDEX_FILE` and kin, check_repo's `GIT_REPO_VARS`, which its self-test
  holds equal to the hook's list): in a worktree git exports them to hooks, and a self-test's temporary
  repositories once committed over a branch and set `core.bare` in the shared config. When a file under
  `packages/sdk/src/`, `modules/` or `spec/examples/` is staged it also rebuilds both sets of dists with
  `zn-build --frozen` (the .nvmrc Node, loading nvm when PATH has another; about 2 s) and fails when a dist file
  changed, went missing or is new but is not staged: the SDK glue is copied into every bundle and `--frozen` only
  freezes `schema.lock.json` (RO6). It assumes sources are staged as they are on disk.

Pending gates (bugs to fix first): the remaining gates for rules 18-20 are listed per finding by the
audit (kept in the private research notes; status.md background item 6) and land in the PRs that fix them; rule 20's open-loop
latency ceilings and A/B come with observability PR 2.

Every other rule gets its gate in the same change that introduces the code it governs; a rule that applies
to existing code but has no gate yet is a bug to fix first.

## Commands

```
git config core.hooksPath .githooks              once per clone
tools/guard.sh --self-test && tools/guard.sh     repository guard
docker compose -f dev/compose.yaml up -d --wait  Postgres 18 :54318, Valkey :63790, NATS :42220
docker compose -f dev/compose.yaml down          stop (add -v to delete data)
nvm use && pnpm install --frozen-lockfile        TypeScript workspace (Node from .nvmrc)
pnpm typecheck && pnpm test                      SDK type checks and tests
pnpm build:examples [--frozen]                   rebuild spec/examples manifests
pnpm build:modules [--frozen]                    rebuild every module in modules/ in one zn-build
                                                 run, in dependency order (CI: --frozen,
                                                 no diff allowed); zn-build (and zn build) env:
                                                 ZN_BUILD_DEFINITION_DEPTH 64 (max 1000),
                                                 ZN_BUILD_DEFINITION_NODES 100000 (limits on each
                                                 definition, ZN-M036), ZN_BUILD_SANDBOXES
                                                 (processors, at most 4; 1..64),
                                                 ZN_BUILD_CHECK_BATCH_FOLDERS 16 (1..64),
                                                 ZN_BUILD_CHECK_BATCH_BYTES 33554432
                                                 (1..268435456),
                                                 ZN_BUILD_COPY_BYTES 33554432
                                                 (definitions per module folder, 1..1073741824;
                                                 data/ and demo/ are not copied or counted),
                                                 ZN_BUILD_SANDBOX_MS 60000 (1000..3600000),
                                                 ZN_BUILD_SANDBOX_HEAP_MB 256 (64..4096),
                                                 ZN_BUILD_RESULT_BYTES 16777216
                                                 (1048576..268435456), ZN_BUILD_CACHE
                                                 ($XDG_CACHE_HOME/znova/zn-build, else
                                                 ~/.cache/znova/zn-build; off, or an
                                                 absolute path; ZN-M122; CI: off);
                                                 --rebuild ignores the cache; ZN_NODE: the Node
                                                 binary (else `node` on PATH when it is the
                                                 .nvmrc version)
cargo run -p zn-server                           HTTP server; env: ZN_DATABASE_URL,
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
                                                 the start, ZN-G841 to ZN-G845; a wrong key
                                                 refuses every secret use, ZN-G846),
                                                 ZN_KEY_VERSION 1, ZN_SECRET_MAX_BYTES 8192
                                                 (1..65536), ZN_SECRET_ORIGINS 16 (1..256),
                                                 ZN_SECRET_USES 64 (1..1024),
                                                 ZN_SECRET_NAME_BYTES 128 (1..255; ZN-G856;
                                                 decisions 7.6),
                                                 ZN_ACROSS_ROLE zn_across (the NOLOGIN owner of
                                                 the cross-tenant functions; start refused,
                                                 ZN-H497, unless it is fit)
                                                 (+ optional, zn_server::config::Config; the
                                                 process: ZN_LISTEN 127.0.0.1:8080, ZN_APP_ROLE
                                                 zn_app, ZN_CONTROL_ROLE zn_control (three roles
                                                 that must differ; the control URL runs as it
                                                 alone, else ZN-H520), ZN_LOG info (error, warn, info,
                                                 debug, trace), ZN_REQUEST_TIMEOUT_MS 10000
                                                 (100..600000; then ZN-H419), ZN_BODY_LIMIT_BYTES
                                                 1048576 (1024..67108864; then ZN-H413),
                                                 ZN_TENANT_CACHE_SECONDS 30 (0..3600, how long a
                                                 resolved host is trusted); database
                                                 lanes, decisions 8 "Limits per lane":
                                                 ZN_DB_READERS 2, ZN_DB_WRITERS 4, ZN_DB_SCANNERS 4,
                                                 ZN_DB_WAIT_MS 1000, ZN_DB_PER_TENANT (lane - 1),
                                                 ZN_DB_POINT_STATEMENT_TIMEOUT_MS 2000,
                                                 ZN_DB_RANGE_STATEMENT_TIMEOUT_MS 8000,
                                                 ZN_DB_STATEMENT_TIMEOUT_MS 5000,
                                                 ZN_DB_LOCK_TIMEOUT_MS 2000,
                                                 ZN_DB_IDLE_IN_TRANSACTION_MS 15000,
                                                 ZN_DB_TRANSACTION_TIMEOUT_MS 12000;
                                                 jobs, decisions 2.3: ZN_JOBS on,
                                                 ZN_JOBS_WRITERS 2, ZN_JOBS_GRACE 10,
                                                 ZN_JOBS_PER_TENANT (writers - 1),
                                                 ZN_JOBS_SPREAD_MAX_MS 3600000,
                                                 ZN_JOBS_DUE_SCAN_MAX 10000,
                                                 ZN_JOBS_DUE_PAGE 100 (1..1000),
                                                 ZN_JOBS_VISIT_MS 10000 (1..300000),
                                                 ZN_JOBS_EFFECTS 64 (1..4096),
                                                 ZN_JOBS_EFFECTS_PER_TENANT (effects / 4,
                                                 1..effects);
                                                 job metrics, decisions 8 "Job and sandbox
                                                 metrics": ZN_JOBS_METRIC_KINDS 32 (1..64;
                                                 kinds labelled by name, the rest other),
                                                 ZN_JOBS_DEPTH_MS 15000 (1000..3600000; the
                                                 queue depth read, one statement, jittered),
                                                 ZN_JOBS_DEPTH_CAP 10000 (1..100000);
                                                 reads, decisions 3 "No data caps":
                                                 ZN_ANSWER_CELLS 250000, ZN_PAGE_MAX 10000,
                                                 ZN_RELATED_PAGE_MAX 1000,
                                                 ZN_COMPANIES_INLINE 1000,
                                                 ZN_CURSOR_MAX_BYTES 65536,
                                                 ZN_ORDER_TERMS 32 (1..256),
                                                 ZN_GROUP_TERMS 8 (1..256; group_by
                                                 and measures each; then 400 ZN-H412),
                                                 ZN_FILTER_NODES 200 (1..10000; then
                                                 400 ZN-F214), ZN_FILTER_LIST_VALUES 1000
                                                 (1..ZN_FILTER_VALUES), ZN_FILTER_VALUES
                                                 5000 (1..30000; both then 400 ZN-F215);
                                                 writes, decisions 8 "Waves":
                                                 ZN_LOCK_CAP 10000 (1 to 1000000; also cuts
                                                 a write set's runs, decisions 2.3
                                                 "Writes in runs");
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
                                                 ZN_METRICS_TOKEN_FILE (required off loopback),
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
                                                 logic, decisions 2.1:
                                                 ZN_LOGIC_QUEUE_PER_TENANT 256,
                                                 ZN_LOGIC_DEADLINE_MS 10000,
                                                 ZN_LOGIC_LOAD_BACKOFF_MS 30000
                                                 (1..3600000; the cap of a failed
                                                 load's window, 1 s doubling),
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
                                                 connection idle longest is closed)
python3 tools/code_map.py                        regenerate docs/generated/code-map.md
python3 tools/formula_vectors.py                 regenerate spec/vectors/formula.json (--stdout: print)
python3 tools/bench.py check|update|measure      instructions and heap blocks per bench iteration under
                                                 valgrind vs tools/bench-baselines.json (CI perf job;
                                                 valgrind is not needed locally)
cargo run -p zn-cli -- <command>                 the zn CLI: new, build, check, test, plan, migrate,
                                                 tenant create|token|release, secret
                                                 keygen|set|list|delete, serve, maintain
                                                 (time partitions ahead and past retention;
                                                 owner connection; schedule it) (zn help;
                                                 docs/structure.md section 7)
```

## Working style

- Read the code a change touches end to end before editing; fix root causes in the shared function.
- New fields with the field group, new functions at the end of their file, one model per file.
- Shared registration lists (workspace members, module lists, registries): append at the end.
- Parallel agents get disjoint files; say in each brief who they report to.
- Commits: conventional commit messages, no `Co-Authored-By` trailers.
- Close any headless browser you start, and drop scratch databases when done.
- Design skills (owner, 2026-11-28): use `unslop` (de-AI the look of UI) and `logo-design` (logo
  process, critique and SVG construction) for design work. Use their guidance only: never their
  scripts that install or run Playwright or `npx` (rule 15, `zn ui` is ours); logo-design's local
  SVG tools (`rsvg-convert`) are fine.
