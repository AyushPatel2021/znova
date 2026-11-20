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

**Phase 0: framework core.** Contracts are on `main`; builders were stopped by the usage limit before merging.

| Piece | State |
|---|---|
| Repo foundation, guard, CI, dev services, toolchain pins, cooldown | done |
| Gates: Rust CI (fmt, clippy, tests on PG 18), cargo-deny, config + docs-sync checks, Bash hook | done |
| Project agents (`rust-builder`, `ts-builder`, `reviewer`, `docs-sync`) and skills (`merge-branch`, `run-builders`) | done |
| `zn_app` database role (no superuser) so row-level security applies in tests | done |
| Contracts: manifest, filter AST, physical naming, SQL identifiers, query model | done |
| `zn-sql` renderer, `Db` handle, `zn-testkit` | not started (design ready) |
| `zn-engine` registry, `check`, filter and access compiler | not started |
| `zn-sql::ddl` + `zn-schema` planner | DDL op types on branch `worktree-agent-a0cec20708d993971` (does not build yet) |
| `@znova/sdk` | pnpm scaffolding on branch `worktree-agent-a0151b3de4519a21f` |

## Next, in order

1. Done 2026-11-20: contract changes (catalog keys tables per (module, model) and fields per (declaring
   module, model); index and constraint names in `physical.rs`; manifests omit defaults).
2. Batch A (running): sql, engine, schema (Rust) + sdk (TypeScript). Merge order: sql, engine, schema,
   sdk. The schema planner's live-database test is added after `zn-testkit` merges (cargo-deny allows the
   Postgres client only inside `zn-sql`). Batch B: server + CLI + logic bridge, then base and platform.
3. Register new dependencies in `DEPENDENCIES.md` as builders add them (the docs-sync check enforces it).
4. `zn-server` and the `zn` CLI (`check --json`, `build`, `plan`); the QuickJS logic bridge.
5. Module `base`, then phase 1 modules (contacts, product) per `structure.md` section 5.
6. `zn ui`: our own browser driver instead of Playwright, built when the client first renders. TypeScript
   on Node's built-in WebSocket over the Chrome DevTools protocol, no dependencies. One long-lived session
   per run, JSON-line commands (`open`, `click`, `fill`, `type`, `shot`, `check`, `errors`, `eval`), waits
   for the page to settle, captures console errors, dark-mode and device-size emulation, stops by itself
   when idle, and always kills its Chrome and deletes its profile on exit or signal. It grows with every
   UI feature (see CLAUDE.md, "Nothing goes stale").

## Findings that shape the next code

- The RLS tenant setting cannot share an implicit transaction with the statement through the Postgres
  client's public API: every call sends its own Sync. Reads use a single statement that sets the tenant
  in a subquery; writes use a short explicit transaction (they need one for the outbox row anyway).
- The development database role is a superuser, which bypasses RLS: isolation tests must run as a
  non-superuser role.
- Cargo honours the 7-day cooldown only on the pinned toolchain; build inside the repo.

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
