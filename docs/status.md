# Status

The living plan: where the work is, what comes next, and what the owner decided. Read it at the start of
every session and after every context compaction; update it in the same commit as the work it describes.
`decisions.md` says what was chosen, `structure.md` says where things go, this file says where we are.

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

## Phase

**Phase 0: framework core, batch A.** Stopped 2026-11-20 at the usage limit, at a clean fix point. Nothing
from batch A is merged into `main` yet. Every branch below lives in `.claude/worktrees/agent-<id>`; its
`HANDOFF.md` is there and copied to `notes/handoff/<name>.md` (private research repo).

| Piece | Branch | State |
|---|---|---|
| Repo foundation, gates, CI (Rust, TS, cargo-deny), agents, skills, `zn_app` role | main | done |
| Contracts: manifest (defaults omitted), filter AST, physical names incl. PK and sequence, catalog keys | main | done |
| `zn-sql` renderer, params, decode, `Db`/`Tx`, admin + `zn-testkit` | main | merged 2026-11-21 (62cf9d8) |
| `@znova/sdk` + `spec/` + contract test | `worktree-agent-aa6daf5f876ff56fd` | all review rounds fixed (sandboxed build, lockfile hardening, parent re-checks the output); squashed onto main, pull request open |
| `zn-engine` registry, `zn check`, compiler | main | merged 2026-11-21: all 17 review items, monotonic access, caller API `scope`/`scope_json`/`access` |
| `zn-sql::ddl` + `zn-schema` planner | `worktree-agent-ad6910e706a23ffd7` | in the review-fix round (10 items + notes); WIP committed at stop, see its handoff |

## Next, in order (resume here)

1. Read `notes/handoff/{sql-core,sdk-ts,engine-core,schema-planner}.md` and the two reviewers' final
   findings (in the lead handoff `notes/handoff/main.md`).
2. Fix sql-core's review items (must-fix first), then merge it (`merge-branch` skill). Its RLS policy
   expression becomes a `pub const` contract in zn-sql that the schema planner uses (review item 12).
3. Resume engine-core and schema-planner (SendMessage to the same agents, or new `rust-builder` agents
   on the same branches) to finish their fix lists; schema moves its live test onto `zn-testkit` and uses
   `zn_sql::TENANT_SETTING`. Then merge engine, schema, sdk in that order.
4. After merges: tighten the guard so the banned contact word also matches inside identifiers
   (`contacts_<word>`; `\b` misses it after `_`); add `docs/design.md` to CLAUDE.md "Start here" and the
   structure docs list; planner GRANTs for `zn_app`; `Catalog` iterator for retired-name reuse.
5. Batch B: `zn-server` (HTTP API, login, sessions, tenant routing), `zn` CLI, QuickJS logic bridge.
6. Batch C: module `base`, install/upgrade end to end. Batch D: platform (jobs, files, mail, PDF,
   sequences, money/i18n, audit/history, webhooks, AI + MCP).
7. `zn ui` (own Chrome DevTools driver), when the client first renders.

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

## Tooling (this machine)

- Node: the repo pins 26.13.1 in `.nvmrc` (`nvm use`); the machine default stays 26.8.2 because global CLIs live there.
- `.claude/settings.json` (committed) re-injects this file at session start and after every compaction.
- Personal `.claude/settings.local.json` turns off unrelated plugins and skills (SEO, video, marketing
  design, the minimal-code mode, other-domain skills), and enables typescript-lsp, security-guidance and
  context7 for this project only.
- TypeScript 7 has no tsserver: `~/.local/bin/typescript-language-server` is a shim to `tsc --lsp --stdio`.
- security-guidance reviews commits only (`ENABLE_STOP_REVIEW=0` in the local settings); each review
  counts against the usage limit.

## Waiting on the owner

- Nothing blocking. Later: the machine-wide default Node stays 26.8.2 for now (owner, 2026-11-20); the
  owner deletes the old GitLab project themselves.

## Private research

`notes/` (untracked here) is its own private repo, `znova-research`: research reports and agent handoffs.
Commit and push it whenever a report or handoff changes.

## Release checklist (later)

- Turn on branch protection for `main` (required checks, no force push, linear history): GitHub allows it
  on private repositories only with Pro. Until then the Bash hook, deny rules and `merge-branch` skill hold it.
- Choose the project licence (crates are unpublished until then; cargo-deny skips private crates).
- Enable GitHub private vulnerability reporting once the repository is public (unavailable while private).
