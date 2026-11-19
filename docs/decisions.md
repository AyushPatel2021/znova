# Decisions

The settled design of znova. Each entry is a decision, not a proposal; change one only by editing it here
in the same PR that changes the code. Open items are listed last.

## 1. What znova is

An AI-native framework for business applications. A module is a folder dropped on a path: it declares
models, views, permissions, logic and data, and the framework does storage, API, UI, search, history,
migrations and AI access. "AI-native" means both:

- **AI-authorable:** coding agents write correct modules fast. One typed schema, an offline checker with
  actionable errors, a development MCP server, generated agent docs.
- **AI in the product:** end users get agents that act on records with the user's own permissions, semantic
  search, and natural-language reporting.

Delivered as multi-tenant SaaS and as a self-hosted install that runs on one 4 GB VM.
First applications that prove the framework: Contacts + CRM, Sales + Invoicing, Accounting, Inventory.

## 2. Stack

| Layer | Choice |
|---|---|
| Core | Rust 1.100 (pinned in `rust-toolchain.toml`), axum, tokio-postgres with pipelining |
| Module authoring | TypeScript `defineModule / defineModel / defineView / ...`, compiled to `manifest.json` |
| Module logic | TypeScript in an embedded engine behind a thin bridge we own (engine choice: open item) |
| Client | Vue 3.6 Vapor + TypeScript + Vite 8; every component is a `name.html` + `name.ts` + `name.css` triplet assembled by our own Vite plugin |
| System of record | PostgreSQL 18 (19 from 19.2) with pgvector, pg_textsearch, pg_trgm |
| Pooling | PgBouncer; PgDog or Citus when sharding |
| Cache | Valkey (in-process cache for metadata and access rules, Valkey for hot records) |
| Events | Transactional outbox to NATS JetStream; no LISTEN/NOTIFY |
| Files | S3-compatible object storage (local disk for self-host); never MinIO |
| Analytics at scale | ClickHouse fed by CDC, added only when its trigger fires |
| PDF | Typst in-process; templates `.typ` (layout) + `.ts` (data) |

## 3. Data

- PostgreSQL is the only store of facts. Cache, search and vector indexes, analytics and client copies are
  disposable projections rebuilt from one change log, and every result carries an `as_of` watermark.
- Module authors declare capabilities (`search`, `embed`, `analytics`, `history`, `files`), never stores.
- Keys are `(tenant_id, int8 id)` with an id range per future shard. `tenant_id` leads every primary key,
  unique key and index. Foreign keys are composite, so a cross-tenant link cannot be stored.
- Tenancy: shared tables (pool) by default, a dedicated database (silo) for large tenants. Every pool
  database carries the schema of every module, so installing a module for a tenant is data only.
- Custom fields: `jsonb` in pool databases, real columns in silo databases.
- Every write also writes its outbox row in the same transaction, with a per-record version.
- Counts are capped ("10,000+") unless the caller asks for an exact count.
- Money is a decimal type end to end (PG `numeric`, `rust_decimal`, our own TS decimal), sent as strings.

## 4. Modules, views and UI

- One schema: the compiled `manifest.json` with a published JSON Schema is the contract. Database schema,
  API, OpenAPI, client types, default views, MCP tool schemas and docs are all derived from it.
- Definitions are pure: evaluated without I/O at build time; a fetch or database call fails the build.
- **Filters** are one JSON AST (explicit and/or/not, placeholder values) used by views, record rules, the
  API, UI conditions and AI queries. There is no string expression language anywhere.
- **Views** are TypeScript `defineView()` files compiled to JSON. A model without views gets generated
  list, form and search views. Modules extend another module's view only through stable named nodes
  (`after / before / inside / replace / hide`), applied in dependency order; a patch aimed at a missing
  node fails the build.
- **Views are renderer-agnostic data.** Web is the first renderer; mobile, portal and kiosk renderers read
  the same views with no backend change.
- **Widgets** are named, typed triplet components that declare supported field types, a typed options
  schema and a version. Modules register them; views reference them by name only; every field type has a
  default widget.
- **Registries** (views, view types, widgets, actions, menus, commands) each have a typed, versioned
  contract. One `commands` registry feeds the command palette, hotkeys, menus and AI tools.
- **Design** uses layered tokens: framework base, then theme, then tenant brand. Components use tokens
  only, so theme, dark mode, density or a full redesign is a token swap. No utility-class CSS framework.
- **Strict separation:** templates, logic and styles are separate files. No inline `style`, no `on*`
  attributes, no `v-html`, no logic in templates beyond bindings, no single-file components.

## 5. Migrations and upgrades

- Declarative by default: the planner diffs the installed manifest against the new one and emits ordered,
  lock-safe operations. Hand-written code only for real data changes (`defineMigration`).
- Stable ids in a generated, committed `schema.lock.json`; ids are never reused. A rename needs no DDL. A
  name that vanishes while a new one appears fails the build until `zn rename` or `zn retire` says which.
- Drops are soft: retire first, archive values for 30 days, purge only in an explicit, human-approved step.
- Every release is expand, then backfill, then contract. Release N works against schema N-1 and N.
  `lock_timeout` 2 s with retry, `CONCURRENTLY`, `NOT VALID` then `VALIDATE`, no in-place type changes.
- Data migrations are keyset-batched, resumable and idempotent; CI fails one whose second run changes a row.
- Framework upgrades ship a codemod recipe, a manifest upcaster and an eval for every breaking change;
  `zn upgrade` steps one minor version at a time and proves the result with `zn check` and `zn test`.
- Fleet rollout: internal, 1 % canary, 10 %, 50 %, 100 %, with automatic gates; pause, resume and re-run
  are always safe.
- Risk levels R0 to R3. R2 (data-changing) needs a human to approve the plan hash; R3 (destructive) also a
  typed confirmation. Agents never hold production credentials; apply runs only in the control plane.
- Import: parse, profile, map, validate, dry-run, commit; every import can be undone and re-importing the
  same file is a no-op.

## 6. AI

- Development: `zn check --json` reports every finding with code, file, line, fix and doc link; `zn mcp`
  (stdio, development tenant only) exposes introspection, resolved views, plans, checks and tests, with
  no destructive tools.
- Product: one tool catalog serves the chat panel and a per-tenant MCP endpoint (stateless spec,
  OAuth 2.1). About 12 generic tools, never one per model. Off until an admin enables it; read-only per
  user; writes and deletes need their own groups.
- Every AI call runs as the human user; no elevated access on any AI path.
- Each module action declares `ai: auto | confirm | never`; the checker refuses a missing one.
- Writes are proposals: executed in a rolled-back transaction, the diff is shown, applied on confirm.
  Once a session has read untrusted content, every write needs confirmation.
- Audit: `zn_ai_run`, `zn_ai_step`, `zn_ai_proposal`; applied writes carry the run id.
- RAG: pgvector plus full-text in the tenant database; every hit is re-read as the calling user.
- Natural-language reporting emits a filter AST plus a group spec, never SQL.
- Providers: our own adapter trait with Anthropic and OpenAI-compatible implementations; tenants bring
  their own key, stored as a secret field.

## 7. Security

Baseline OWASP ASVS 5.0: level 2 everywhere, level 3 for authentication, sessions, authorization, crypto
and the module sandbox. The enforced rules live in `CLAUDE.md`. Key choices:

- Passkeys first; Argon2id passwords checked against breached-password data; TOTP; no SMS factors.
- Opaque `__Host-` session cookies, revocation over NATS with an auth epoch per user.
- znova is its own OAuth 2.1 server per tenant; PASETO v4 access tokens; rotating refresh tokens.
- One access compiler for every channel (UI, API, MCP, chat, realtime, export, RAG, jobs).
- Tenant isolation proven five ways: composite FKs, FORCE RLS, a compiler tenant check on every
  statement, a runtime per-row check, and a two-tenant canary suite.
- Third-party modules run in sandboxed runner processes, never in the core process.
- Strict CSP with nonces, Trusted Types, Fetch Metadata CSRF checks, uploads on a separate origin.
- Per-tenant envelope encryption; `pii` declared on every string-like field; hash-chained audit log.

## 8. Operations

- Packaging: one glibc binary (x86_64, aarch64) with the client embedded; hardened minimal container base.
- Self-host: `znova init` then `docker compose up -d`; the binary runs its own migrations; `znova upgrade`
  plans, backs up, swaps, health-checks and reverts automatically. No auto-update by default.
- SaaS: Kubernetes with CloudNativePG; regions built from cells.
- Observability: OpenTelemetry from Rust into a VictoriaMetrics/Logs/Traces + Grafana stack. Every
  request counts SQL statements, round trips and engine time. `tenant_id` is never a metric label.
- Performance gates use deterministic numbers in CI (instruction counts, committed SQL query budgets);
  open-loop load tests only, never closed-loop p99.

## 9. Repository

- Cargo workspace + pnpm workspace; `just` is the single entry point; `mise` pins tools.
- Lint: clippy pedantic, cargo-deny, oxlint, ESLint only for the template gate, stylelint, typos.
- Tests: real Postgres with a template database cloned per test; module tests run inside the real engine;
  snapshots, property tests, mutation tests on critical crates, Playwright with accessibility checks.
- Conventional commits; one shared version; changelog generated from git.

## 10. Open items

| Item | Settled by |
|---|---|
| Module logic engine (deno_core, rusty_v8, rquickjs, wasmtime) | benchmark spike |
| Dependency and supply-chain policy | supply-chain review |
| RLS `set_config` within a pipelined implicit transaction | spike before the engine's SQL layer |
| Typst PDF/A-3 with attached XML passing veraPDF | spike before invoicing |
| Vendor-published performance numbers | our own benchmarks before anything depends on them |
