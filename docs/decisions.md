# Decisions

The settled design of znova. Each entry is a decision, not a proposal; change one only by editing it here
in the same PR that changes the code. Open items are listed last.

## Index (read only the sections a change touches)

This file is large. Find a section with `grep -n '^## \|^### ' docs/decisions.md`; the quoted names other files
cite (`decisions 5 "Recompute pages"`) are bold lead-ins inside a section: `grep -n '\*\*Recompute pages' docs/decisions.md`,
then read only that part. The index names headings, never line numbers, which move with every edit.

- 1. What znova is: the product in short: AI-native both ways (authorable by agents, acting for users).
- 2. Stack: the layer choices and the logic engine.
  - 2.1 Module logic engine: QuickJS runtime, tiers, call shape, deadlines, frozen realm, runtime cache, formulas, limits.
  - 2.2 Module logic contract: what a module declares and ships for its logic, and what the build and `zn check` verify.
  - 2.3 Jobs and schedules: `zn-jobs`, leases, effect jobs, fairness, external calls in a business flow, writes in runs.
- 3. Data: Postgres as the only store, cells and id ranges, answers and budgets, no data caps and keyset paging, request keys.
- 4. Modules, views and UI: one schema (the manifest), filters, authoring, build cache, views, widgets, tokens, reports and mail.
- 5. Migrations and upgrades: planner, indexes for declared paths, install executor, shipped data, holds, recompute pages, concurrent steps.
- 6. AI: development tooling and the AI runtime rules (acts as the calling user, proposals).
- 7. Security: the baseline and the enforced choices.
  - 7.1 Framework tables, tenants and the caller: control tables, roles and connections, tenant resolution, sign-in, caches, holds, principal.
  - 7.2 Egress: `zn-egress`, the only outbound network path.
  - 7.3 Database TLS: connection security for every Postgres connection.
  - 7.4 Post-quantum readiness: where znova stands and what it keeps.
  - 7.5 Derived `Debug` never prints a secret: hand-written `Debug` for secret-holding types.
  - 7.6 Stored secrets: master key, wrapped tenant keys, secret use and limits.
  - 7.7 Audit log and time partitions: the admin audit record and partition maintenance.
  - 7.8 Files: the filestore design: drivers, content address per tenant, upload and download paths, checks, sanitising, collection, backup, build plan.
  - 7.9 API keys, session control and password rules: keys with narrowing scopes, ending sessions, strength and an offline breached list.
  - 7.10 Tenant lifecycle and feature flags: trial to deletion with a grace period and a proven purge, the control audit record, flags with a stable percent rollout.
- 8. Operations: packaging, write budgets, limits per lane, waves, observability and metrics, listener limits, scale, trusted proxies.
- 9. Repository: workspace, tests, no fixed file-length limit, public repository, reviews, autopilot, routines, gates.
- 10. Dependencies and supply chain: cooldown, no install scripts, register, wrap, write-it-ourselves, licences, releases.
- 11. Open items: what is still undecided and what settles each.
- 12. System design toolkit: the checklist every design is held against, with a status per concept.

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
| Module authoring | TypeScript `defineModule`, one file per model (`model()` / `extend()` sections; `defineModel` + `logic/` still build, for modules not moved yet), views as `.vue` files, compiled to `manifest.json` |
| Module logic | TypeScript run by QuickJS-ng (rquickjs) behind a bridge trait we own; see section 2.1 |
| Client | Vue 3.6 Vapor + TypeScript + Vite 8; views and components are `.vue` single files (large scripts and styles in sibling `.ts`/`.css`), zn-build applies module patches to each view's template tree (per module set), and our Vite plugin compiles the merged tree with Vue |
| System of record | PostgreSQL 18 (19 from 19.2) with pgvector, pg_textsearch, pg_trgm |
| Pooling | PgBouncer; PgDog or Citus when sharding |
| Cache | In-process cache for metadata and access rules, and for hot records. Decided (owner, 2026-12-05, Q4): Valkey **not used**; tenant-affine routing at the edge keeps per-tenant caches and limits hot on one or two instances instead (section 12 "Load balancer") |
| Events | The durable source of events is the Postgres change log (the outbox, read with the `zn_consumer_cursor` frontier); no LISTEN/NOTIFY. Decided (owner, 2026-12-05, Q5, NS 5): core NATS, with no JetStream, is used only for realtime fan-out, through our own small core-NATS client over `zn-egress` and axum `ws` (tokio-tungstenite, recorded in DEPENDENCIES.md when it lands), with Postgres as the log and one relay per cell; until realtime is built nothing depends on NATS |
| Files | S3-compatible object storage (local disk for self-host); never MinIO; designed in section 7.8 |
| Analytics at scale | ClickHouse fed by CDC, added only when its trigger fires |
| PDF | Typst embedded (no headless browser), run in the isolated PDF worker; templates `.typ` (layout) + `.ts` (data) |

### 2.1 Module logic engine

Measured on the development laptop (10k orders x 5 lines as columns, results checked against Rust):

| Engine | Start | No-op call | Batch | Memory per runtime | Binary |
|---|---|---|---|---|---|
| V8 (`v8` crate) | 3.8 ms | 71 ns | 0.6 ms | 0.7 MB | 50 MB |
| QuickJS-ng native | 0.3 ms | 42 ns | 5.5 ms | 143 KB | 1.6 MB |
| QuickJS-ng in wasmtime | 0.03 ms | 110 us | 14 ms | 264 KB | n/a |

Decision: QuickJS-ng, one JS semantics in three tiers.

- **Tier 0:** common computes (sums, related values, formulas) are declarative and run in Rust or SQL with
  no engine at all.
- **Tier 1:** first-party and vetted modules run native QuickJS on engine threads.
- **Tier 2:** untrusted modules run our own QuickJS-ng WASM build in wasmtime, in a confined worker
  process with no database credentials, network or secrets.
- Fallback, only if profiling shows JS CPU dominating: the `v8` crate directly behind the same trait,
  first-party modules only. Never `deno_core`.

Boundary:

- Records cross as columns (typed arrays, offsets for one-to-many, a validity bitmap for nulls).
- Computes, constraints and onchange handlers are pure: they receive only the fields they declare,
  prefetched by Rust in one round trip. Batch reads from logic are allowed only in actions and schedules.
- Rust owns the transaction. Actions return write sets, and every call runs in a savepoint, which also
  gives AI dry runs.
- Errors carry stable codes (`logic.timeout`, `logic.memory`, ...). A deadline is set per call (wall time on the engine thread,
  though the limit is named `cpu`), a memory and a stack limit per runtime, and a killable worker process is the backstop, because engine
  limits have known gaps. Evaluating a module as it loads has its own, longer deadline
  (`Limits::load_cpu`, 10 s): deadlines run on the monotonic clock, so a busy or swapping host counts
  against them, and a load that takes milliseconds when idle must never fail on a loaded host (2026-11-28,
  after `zn migrate` timed out loading base under load); calls keep the per-call deadline.
- Types are stripped at build time preserving line and column, so stack traces need no source maps. Hot
  reload swaps a runtime built from bytecode.
- CI bans the rquickjs `allocator` and `rust-alloc` features (cargo-deny `bans.features`, on `rquickjs`
  and `rquickjs-core`), which silently disable the memory limit.
- The logic contract stays engine-neutral, so switching engines is a test run, not a rewrite:
  - plain synchronous ES2023 (no async in computes, constraints or onchange)
  - no engine globals, only our host set
  - no `Intl`: formatting and time zones come from the host
  - data crosses only as columns and JSON values
  - one conformance suite runs in CI against every engine adapter

As built in `zn-runtime` (2026-11-21):

- **No clock and no randomness in logic:** no `Date` and no `Math.random`. Dates cross as `Int32` days
  since 1970-01-01 and datetimes as `Float64` epoch milliseconds (UTC); `now` and the user's time zone
  arrive in the call's JSON params. Reason: `Date` reads the host's wall clock and local time zone, so the
  same call would give different results on different servers and on a retry; pure calls are what make
  savepoint retries and AI dry runs trustworthy.
- **The globals are a fixed list** (`zn_runtime::GLOBALS`): the ES2023 standard objects minus `eval`,
  `Promise`, `queueMicrotask`, `SharedArrayBuffer`, `Atomics`, `WeakRef`/`FinalizationRegistry`, Annex B
  `escape`/`unescape`, newer-than-ES2023 globals and engine-specific classes, plus our frozen `host`
  object (`host.read` is a stub that throws until actions get batch reads). The global object is frozen
  before the bundle loads, with every built-in ("The realm is frozen before the bundle" below). Runtimes are built from bytecode without the parser entry point, so `eval` and
  `new Function` throw. The conformance suite compares the list exactly.
- **Call shape:** `fn(batch, params)`, where `batch` is `{ length, cols, valid }`: numbers are typed
  arrays (`Float64Array`, `Int32Array`, `BigInt64Array`), booleans `Uint8Array` 0/1, strings an array
  with `null` for null rows, nulls an Arrow-order validity bitmap (bit `i` of byte `i >> 3`, LSB first,
  1 = present), one-to-many a nested `{ length, offsets, cols, valid }` with `length + 1` offsets.
  Computes return `{ cols, valid? }` with exactly the declared columns; constraints an array of
  `{ row, message, field? }`; actions `{ ops: [create | update | delete], messages? }`. Every result is
  checked; a wrong shape (or a returned Promise) is `logic.contract`. String columns must be real arrays
  (a Proxy is refused before any trap runs); a field may be named `constructor`, since presence means an
  own property.
- **Module code is hostile to the host:** it can run whenever the host touches a value it made (getters,
  Proxy traps, `toJSON`, setters on prototypes). So the CPU deadline is armed for the whole time the host
  is inside the engine (building input, calling, reading the result, reading an error's `message` and
  `stack`), and once it fires every further instruction is interrupted. Input objects have no prototype
  and are filled with defined properties, so no planted setter runs (a second line now: the realm is
  frozen before module code runs, so no such setter can be planted). `Limits::output_bytes` caps what is copied out (string and key bytes,
  and an upper bound of the host memory a JSON result takes to parse: 3x its text plus its parsed
  values; all charged before copying; text must be valid UTF-8), error messages and stacks are capped
  as they are read (an unpaired surrogate becomes U+FFFD), and `Limits::max_cpu` caps the deadline a
  call may ask for.
- **The deadline is polled, not preemptive:** QuickJS-ng checks it every 10,000 interpreter ticks, so
  plain JavaScript stops about 0.1 ms after it, but one native builtin that never polls runs to its end
  first (`JSON.stringify` of a 1.5-million-element array ran 0.75 s past a 10 ms deadline on the
  development laptop). That overrun is bounded only by the runtime's memory limit; the killable worker
  process is the hard limit. Details on `zn_runtime::Limits`.
- **State between calls:** module-scope variables persist across calls within one (tenant, module
  version) runtime; keeping logic free of such state is the author's responsibility. Built-ins and
  globals cannot carry state: the realm is frozen before the bundle loads (next item).
- **The realm is frozen before the bundle** (2026-12-17, status Next 18; reviews rev23 and rev23c of #23).
  Before, the prototypes stayed open (freezing `Error.prototype` makes `this.name =` in an error subclass
  throw) and the global object was frozen only after the module loaded, so a module's top level could
  put a value or a setter on `Object.prototype` (read for a column a batch's `cols` or `valid` left out),
  an index setter on `Array.prototype` (it ran for every push into a fresh list and every `values[i] =`
  of a result column: a total became `999.00`), a `toJSON` on a prototype (the host reads a write set
  with the engine's `JSON.stringify`), or replace a global the SDK glue reads. Now every runtime, before
  the bundle (the SDK libraries and the module's own code, which share one module) is evaluated, runs
  `crates/zn-runtime/src/quickjs/realm.js`: compiled once per process with the adapter's own compiler and
  loaded from that bytecode, it removes nothing and adds nothing, and freezes every object reachable
  from the global object or only through syntax (the generator, async function, iterator, iterator
  helper and wrapped iterator prototypes): each object and function, its prototype chain, and every
  value, getter and setter of its own properties, all the way down. Reading each descriptor also
  realizes the methods QuickJS-ng defines lazily, so none appears unfrozen later. Then the host removes
  the globals logic does not get, adds the frozen `host`, freezes the global object and checks that it
  and `Object.prototype` are frozen. This mirrors the build sandbox's `sealGlobals`
  (`packages/sdk/src/load.ts`, decisions 4), deeper: that one stops two levels down, this one walks everything.
  Two kinds of member are prepared first. Assigning a property an object inherits from a frozen
  prototype throws in strict code (the "override mistake"), so the data members of `Object.prototype`,
  `constructor`, `name` and `message` of every error prototype, `toString` of `Error.prototype`, and
  `constructor` and `toString` of `Function.prototype` become a frozen getter and setter pair: the getter
  answers the built-in value; the setter defines the property on the object assigned to, as an ordinary
  assignment would, and refuses with "<key> of a built-in prototype cannot be changed: the realm is
  frozen" when the object is the prototype itself. Other prototypes keep plain data members (a getter
  on `Array.prototype.push` would cost every call; assigning over an inherited array method is not
  ordinary code), so assigning `constructor` on an object made from another built-in prototype
  (`Object.create(Map.prototype).constructor = ...`) now throws, where before it made an own property.
  And a native setter that writes engine state still works on a frozen object:
  `Error.prepareStackTrace` (a function the engine calls for every error made, with call-site objects
  nothing else reaches) and `Error.stackTraceLimit` become read-only data holding what they answered.
  A patch from module code now fails like any other write to a frozen object (a `TypeError`; at the top
  level, uncaught, the load fails with `logic.load`), and no error code was needed. The freeze runs under
  its own deadline (`REALM_CPU`, 10 s: the host's fixed work, the same for every module and not driven
  by its input, so it is not counted against the module), before the module's `Limits::load_cpu`
  starts; running out of time there is `logic.unavailable`, running out of the runtime's memory
  `logic.memory`. Kept runtimes (the RT-1 cache) stay frozen for every later call: nothing of it is
  undone. Proven by the conformance cases in `tests/conformance/realm.rs`: 23 patches (a value, a defined
  value and a setter on `Object.prototype`, an index setter on `Array.prototype`, `toJSON` on the
  `Object`, `Array` and `BigInt` prototypes, a global assigned, defined, set through `Reflect` and added,
  replaced statics, methods, the array iterator, `Map.prototype.get`, `Function.prototype.call`,
  `String.prototype.padStart`, a swapped prototype, `Error.prepareStackTrace` and `stackTraceLimit`,
  and the override setter of `Object.prototype` called on `Math` and through `Reflect.set` with
  `Array.prototype` as the receiver) appended to the sales bundle, tried at load and again at call time, are each refused, and two formulas
  (one over children) and two write sets (the glue's action recorder and a schedule pushing into its own
  list) answer exactly what the unpatched bundle answers, call after call on the same runtime; a walk
  from module code finds no object left open (`host` included), from the freeze's roots and from roots
  of its own it reaches another way (a promise and its constructor, `Iterator` with `from` and `zip` and
  what they make, a strict `arguments` object and its `callee` accessor, an error the engine throws, a
  generator), so a root the freeze drops shows; and ordinary code (an error subclass
  naming itself, `toString`, `valueOf`, `constructor` assigned on a plain object and a function, its own
  constructors' and classes' prototypes, collections, arrays, generators, JSON, `BigInt`) works.
  `zn test` over every module and the sales example's conformance pass unchanged.
  The host reads a write set with the engine's `JSON.stringify`, which calls `toJSON` and getters. It
  keeps doing so, with no second line that reads own data properties only: no built-in prototype can
  gain a `toJSON` or a getter any more, and what is left (a getter or `toJSON` on an object the module
  made itself) changes only what that module returns, which it could return directly; a reader of own
  data in Rust would cost a property read per value through the engine for no power taken away.
  Cost (`cargo run -p zn-runtime --release --example bench`, wall time; instructions under cachegrind):
  the freeze is paid once per runtime built, never per call. On the development VM (2 cores, aarch64,
  shared with another build), old and new binaries in turns: a runtime from bytecode 0.17 ms before and
  2.6 ms after for a small module (1.2 million instructions and 20.3 million), 0.9 ms and 3.5 ms for the
  sales bundle, the first call of a new tenant through the pool 0.27 ms and 3.3 ms; an idle runtime
  holds 103 KiB before and 252 KiB after (every built-in method realized, and a shape of its own per
  frozen object), the sales runtime about 427 KiB and 571 KiB, so the RT-1 cache keeps fewer runtimes
  in the same budget. Calls cost the same (the 10k-row batches and the sales formulas, checks and
  actions within noise), except that measuring memory, every 16th call, walks a larger heap: the
  `zn-runtime/pool_call` bench rose from 24,430 to 25,515 instructions a call under cachegrind (+4.4 %;
  the baseline moved from 24,298 to 25,829, measured by the PR's CI perf run, with this reason) and fell from 9.90 to 7.98 heap blocks a
  call (the walk leaves free slots in QuickJS-ng's object arenas, so a call's input objects and its
  JSON result no longer take a fresh arena each; baseline 10 to 8). The build itself is gated by the
  `zn-runtime/instantiate` bench (a runtime from a small module's bytecode, realm included, 50
  iterations a run): 20.2 million instructions and 279 heap blocks a build under cachegrind on the
  development VM (aarch64); the baseline, 20,739,681 instructions and 279 blocks, is CI's measured
  number (x86; first seeded from the VM's number times `pool_call`'s CI-to-VM ratio, then replaced). Cheaper walks were measured and
  taken where they held: wrapping the walk in a function so its set and stack are freed (70 KiB less
  per runtime), skipping `length` and `name` of built-in functions and using index loops (29.0 to 20.3
  million instructions); reading members through `__lookupGetter__` instead of descriptors saved 6 %
  more and was not worth the second way of reading. Rejected: freezing objects and leaving methods
  unrealized (a method realized later is a fresh, open function whose `call` module code could
  shadow), and walking in Rust over the raw engine API (a fourth `unsafe` block with manual reference
  counts, for a once-per-runtime cost).
- **Codes:** `ZN-L601`-`ZN-L612` (`logic.timeout`, `memory`, `error`, `contract`, `not_found`, `load`,
  `input`, `unavailable`, `expired`, `tenant_busy`, `late`, `input_budget`). A runtime that hit the CPU or memory limit, or holds 90 % of its memory limit
  after a call (an out-of-memory error caught by the logic), is discarded, never reused. Memory is
  measured after a call that failed or took 250 us or more, and every 16th call, because measuring
  walks the heap (about 3.5 us on an idle runtime).
- **Unsafe:** exactly three blocks, all in `crates/zn-runtime/src/quickjs/raw.rs`: loading bytecode,
  which the engine trusts (only our own compile in this process makes a `Bytecode`, and it can never be
  built from stored or received bytes); copying output typed arrays into a `Vec` with no JavaScript
  running meanwhile (unsafe in rquickjs; the safe alternative, one property read per element, costs
  about 1 ms per 10k-row column); and borrowing the bytes of an engine string's UTF-8 copy, because
  `CString::as_str` assumes valid UTF-8 and an unpaired surrogate breaks that, so the bytes are
  validated first. `tools/check_repo.py` fails on `unsafe` anywhere else and
  on any crate lint table other than the workspace's (zn-runtime's differs only in `unsafe_code = "deny"`
  and clippy `undocumented_unsafe_blocks = "deny"`).
- **Pool:** a fixed set of engine threads; each (tenant, module) always runs on the same thread, one
  runtime per (tenant, module version), rebuilt from bytecode on a new version (hot reload), dropped
  after an idle time or least recently used when the kept runtimes' measured memory passes the pool's
  budget ("Runtime cache by memory" below). Installing trial-loads the module
  first, so a version whose top-level code throws or loops never replaces the installed one. Each thread
  queues a bounded number of calls and answers more with `logic.unavailable` (busy); a panic fails only
  its call. The config is checked: `threads x memory_bytes` must fit `memory_budget` (4 GiB by
  default), the tenant share lies between one runtime's limit and the budget, and the thread stack must
  be twice the engine's stack limit. Async callers use `Pool::submit` with a reply callback.
- **One install per module version, one runtime per tenant** (2026-12-16, RT-3 of the 2026-12-14 review).
  Before, the first call of each (tenant, module) trial-loaded the bundle on the blocking pool and then
  built the runtime again on its engine thread (two builds per tenant and module), concurrent first calls
  each ran their own trial, and the registry kept an entry per (tenant, module) for ever. Now
  `Pool::install` takes a module, not a (tenant, module): the registry holds one version per module, so it
  grows with modules and never with tenants, and needs no eviction setting. An install of the version and
  bytecode already loaded runs no trial, and installs of one module at the same time share the one trial
  running (`pool/flight.rs`: the registry check and the flight lookup under one lock, the leader enters
  the version before it ends the flight; a waiter waits at most `Limits::load_cpu` plus `ANSWER_GRACE`,
  then `logic.unavailable`; a trial that panics ends its flight as `logic.unavailable`). `zn_logic::Runtime`
  installs a bundle at the first call into its module from any tenant: one load at a time per bundle
  behind an async mutex, so calls at the same time wait on the async side and park no blocking thread,
  each at most until its own deadline (then `logic.expired`, `ZN-L609`; the deadline is computed before
  the load, so the load counts against it; `PoolStats::loads_expired` counts it). The blocking task holds
  the load's turn until the trial ends and records the outcome itself, so a caller that gave up loses
  nothing and the next caller waits for the turn on the async side, never starting an install of its
  own. A failed load is the answer, with no trial, for a window that starts at 1 s and doubles with
  each failure in a row up to `ZN_LOGIC_LOAD_BACKOFF_MS` (`PoolConfig::load_backoff`, 30 s by default,
  1 ms to one hour); a successful load starts it over. A host fault so clears in about a second, and a
  module whose top level never ends reaches one `load_cpu` trial per 30 s after five failures (1, 2, 4,
  8, 16 s), not one per call (reviews rev22 and rev22b of PR #22). Only `logic.load` (the
  bundle does not compile into a runtime or its top level throws) is remembered for good; `logic.memory`
  is not, because an allocation failure under the runtime's limit cannot be told apart from the host
  running short, and a runtime the host cannot allocate before any limit applies is `logic.unavailable`
  (host state), never `logic.memory`. The default cap: long enough that a spinning module holds a
  blocking thread at most a quarter of the time (10 s of `load_cpu` per 40 s); the 1 s start keeps a
  passing fault short. The per-call registry read (a lock and a `String` clone
  per call) is gone; a call into an installed module reads one atomic flag. What tenants share is only what no tenant can change: the bytecode (immutable,
  never run outside a tenant's own runtime) and its trial's verdict (the trial evaluates top-level code
  with no tenant input, and logic has no clock or randomness). What stays per tenant: the runtime (its
  heap, module-scope variables, prototype changes, memory and limits), its engine thread (by hash of
  tenant and module), its account in the runtime cache (its memory against the budget and its tenant's
  share, and `idle`), and its queue share. A runtime that hit
  a limit is still discarded and the tenant's next call builds a fresh one from the same bytecode, with no
  new trial (`ZN-L601`, which the install's recompute pages rely on). `PoolStats` counts `builds`
  (runtimes built for calls), `trials` and `trials_shared`; the server exports them as
  `zn_logic_loads_total{kind}`. Builds for N tenants of M modules: 2·N·M before, plus one trial per
  concurrent first call; N·M + M after (counter tests: 16 concurrent first calls run 1 trial and build 1
  runtime; 4 more tenants build 4 runtimes and run no trial; 1,000 tenants leave one registry entry per
  module). Measured with `cargo run -p zn-runtime --release --example bench` (wall time, laptop at load
  about 3): a runtime from bytecode 0.17 ms for a small module and 0.61-0.73 ms for the sales bundle
  (130 KB); the first call of a new tenant through the pool, the old binary (from a `main` archive)
  and the new one run in turns six times: median 0.44 ms before, 0.27 ms after (every pair lower); a
  warm no-op call through the pool unchanged (7-21 us either way, noise). One version
  per module per pool: a process serves one release, and tenants on another release are moved by the
  install step's own runtime, so no caller needs two versions of a module in one pool.
- **Call deadlines and queue shares** (2026-12-12, audit 2.3 and 3.4): `Pool::submit` takes the
  caller's deadline and a `Reply` that says when its caller has gone. A deadline already past is
  refused at once (`logic.late`, `ZN-L611`); one tenant holds at most `queue_per_tenant`
  (`ZN_LOGIC_QUEUE_PER_TENANT`, 256 of the 1,024 places) of a thread's queue, through a `zn_fair::Fair`
  per thread tried without waiting, and one more is `logic.tenant_busy` (`ZN-L610`) at once while
  other tenants' calls still queue. When the thread takes a call, a call whose caller is gone is
  dropped unrun and unanswered, and one whose deadline passed is answered `logic.expired` (`ZN-L609`)
  unrun: neither costs a runtime, so a saturated host never runs work nobody waits for. A call that
  runs gets `min(its CPU limit, deadline - now)`. `zn_logic::Runtime` submits with the earlier of
  `call_deadline` (`ZN_LOGIC_DEADLINE_MS`, 10 s) from now and the request's own deadline
  (`zn_logic::runtime::within`, set by the server's hardening layer from `ZN_REQUEST_TIMEOUT_MS`), and
  awaits the answer at most until then: a request's logic calls share its budget, and a call made after
  it is `ZN-L611` at once (2026-12-13, rev61). Jobs and other paths outside a request keep
  `call_deadline`. The blocking `Pool::call` waits at most the deadline plus `ANSWER_GRACE` (1 s). The
  queue share bounds how many calls a tenant has queued on a thread (1,024 places in all); their order
  across tenants is "Turns by run time" below (RT-2; before, one FIFO per thread, so a tenant's call
  waited behind every call queued before it). `Pool::stats` counts ran,
  abandoned, expired, late, tenant-busy and busy calls and the calls queued. Not here: least-loaded
  dispatch across threads (audit 5.1): a (tenant, module) stays on its thread, where its runtime is
  kept; the runtime budget by measured memory is "Runtime cache by memory" below.
- **Runtime cache by memory** (2026-12-17, RT-1 of the 2026-12-16 measured review). Before, the cache
  was sized from the worst case: `max_per_thread = memory_budget / (threads x memory_bytes)`, 64 MiB a
  runtime, so two cores kept 32 runtimes a thread (64 in all) in a 4 GiB budget while a runtime really
  holds 105 KiB empty and 378 KB with the sales bundle; and the cap was per thread, so the hash split
  left one thread over its 32 while the other had room. Now every kept runtime is accounted by its
  measured memory against one budget for the whole pool (`PoolConfig::memory_budget`,
  `ZN_LOGIC_MEMORY`, 4 GiB) in `pool/cache.rs`, shared by every thread under one mutex: its bytes,
  whether a call runs on it, and its last use. The engine measures a runtime once as built and then
  after a slow or failed call and every 16th call (measuring walks the heap); the pool reads that
  number after every call (`LogicInstance::memory_held`, a field read), so a runtime that grows is
  accounted again. A growth on calls too fast to measure (under 250 us and not the 16th) is caught by
  the thread's tick: once a tick it re-measures every runtime called since its last measure
  (`LogicInstance::remeasure`, off the call path) and the cache evicts what no longer fits, so such a
  growth is under-counted for at most a tick (a re-measure that panics drops its runtime as a panic,
  and the thread lives on); the per-runtime limit (`Limits::memory_bytes`, 64 MiB)
  stays the cap of one runtime (review rev30). A runtime counts at least 64 KiB, so an
  engine that reports nothing still keeps a bounded number. When a new or grown runtime passes the
  budget, the least recently used idle runtimes go, whichever thread holds them: the cache drops the
  account at once and hands the runtime to its thread's inbox, which the thread empties before its
  next call and at least every tick (a quarter of the idle time, 5 ms to 1 s). So the memory itself is
  freed within the longer of a tick and the call that thread is running (up to `ZN_LOGIC_DEADLINE_MS`,
  10 s): until then real memory passes the budget by those bytes, at worst every other thread's
  evictions held behind long calls, about twice the budget; the gauge `zn_logic_runtime_bytes_unfreed`
  (`PoolStats::runtime_bytes_unfreed`) shows them. Every account carries an id, so a late inbox entry never drops a newer
  runtime of the same key. A runtime running a call is never evicted; one thread runs one call at a
  time and the config makes `threads x memory_bytes` fit the budget, so evicting every idle runtime
  always makes room (the review's note that `max_per_thread`'s `.max(1)` could pass the budget is gone
  with it; `PoolConfig::most_threads` and validate refuse a budget under one runtime per thread, with a
  test at odd core counts). Fair share (rule 18): one tenant's kept runtimes hold at most
  `tenant_memory` (`ZN_LOGIC_MEMORY_PER_TENANT`, an eighth of the budget, at least 64 MiB); past it,
  that tenant's own least recently used idle runtimes go first, so it never pushes out others' beyond
  its share. Not `zn-fair`: a share there refuses when full, while a cache must evict, and the share
  is a byte count that changes after the acquire (a runtime that grows); the counters prove it
  (`evicted_share` against `evicted_memory`). A tenant whose runtimes on several threads all run at
  once may pass its share by those running runtimes only. Settings: `ZN_LOGIC_THREADS` (one per core
  up to what the budget holds, `PoolConfig::threads_for`, so a larger budget allows more than the 64 of
  4 GiB; 1 to 1,024 and at most the budget over 64 MiB), `ZN_LOGIC_MEMORY` (64 MiB to 1 TiB),
  `ZN_LOGIC_MEMORY_PER_TENANT` (64 MiB to the budget), `ZN_LOGIC_IDLE_MS` (600,000, 1 s to a day),
  refused out of range at start with `ZN-H430` naming the variable; the pool itself refuses them as
  `ZN-L607`. Counted (rule 20): `PoolStats::runtimes` and `runtime_bytes` (gauges
  `zn_logic_runtimes`, `zn_logic_runtime_bytes`), the unfreed bytes above, and evictions by reason
  (`memory`, `share`, `idle`, `version`, `limit`, `panic`; `zn_logic_evictions_total{reason}`). Each
  call takes the cache's lock twice (take and give back); the idle sweep now scans a thread's runtimes
  once a tick, not after every call. The lock's contention across many threads is not measured yet (two
  cores here): the next measured system review runs a many-threads case. Also unmeasured: the tick's
  re-measure of a hot runtime of 20 to 60 MiB walks its heap on its engine thread with no deadline, so
  that thread's queue waits for the walk; the same review measures it. A tenant's order of idle
  runtimes with one entry keeps its tree node: a remove then an insert allocates nothing (measured with a
  counting allocator, 0 allocations in 10,000 turns, for one entry and for eight). Measured (`cargo run -p zn-runtime --release --example cache <tenants> <rounds>`, the sales
  bundle's formula compute on one row, default settings on two cores, the laptop at load 1 to 3;
  before from a `main` archive): 100 tenants round robin, 3 rounds: 300 builds for 300 calls (1.00 a
  call), p50 0.89 ms before; 100 builds (0.33, the first round only), p50 82 us after; 10 rounds: 1.00
  a call and p50 0.88 ms before, 0.10 and p50 77 us after. 1,000 tenants, 10 rounds: 1.00 a call, p50
  0.91 ms before; 0.10 a call, p50 78 us after, 1,000 runtimes holding 378 MB together (378 KB each).
  64 tenants, 3 rounds: 136 builds for 192 calls before (the per-thread cap), 64 after. A warm call of
  one tenant: p50 30.4 us before, 30.7 us after (the two locks; three runs each). The CI perf job
  gates a cached call through the pool (`crates/zn-runtime/benches/pool_call.rs`, eight tenants in
  turn, a build inside the loop fails the bench).
- Measured on the development laptop under load (`cargo run -p zn-runtime --release --example bench`,
  ranges over runs at load average 3 to 6): runtime from bytecode 0.18-0.47 ms, idle runtime 103 KiB,
  first 10k-row batch on a cold runtime 1.2-2.6 ms, a no-op call through the bridge 1.4-3.7 us (the bare
  engine call is 42 ns; the rest is the batch objects, result checking and JSON) and 14-17 us through
  the pool, 10k rows `qty * price` 0.9-2.0 ms, 10k orders x 5 lines 5.9-10.2 ms.
- Authored logic measured the same way (2026-11-26, PR #40; 10,000 records each, median of 20, the
  laptop at load average about 8 from other builds, so read as upper bounds): a formula compute
  `quantity * price` rounded to 2 in 99 ms, a sum over 5 lines each (50,000 lines) 265 ms (725 ms
  before summing in one pass and keeping the identity map to refs), a check per record through a ref
  (`customer.credit_limit`) 204 ms, an action per record recording 10,000 updates 115 ms; hand-written
  batch JavaScript over 10k rows of floats takes about 1 ms. The cost is exact decimal string arithmetic
  (BigInt) in QuickJS and the per-record objects; formulas rendered to SQL (section 11) leave the
  sandbox. Not a CI gate yet (section 11).
- Formulas compiled once (2026-12-16, SDK-3). The bundle's formula evaluator (`records.ts`) walked the
  AST for every record and passed text between nodes, so every intermediate was formatted and parsed
  again (an exact product of 40 digits: `toString`, pad, slice, regex, `BigInt` of the text, per node
  per record). Now `compileFormula` turns a formula into one closure per node, once (kept per formula
  AST and decimal library in a `WeakMap`, like the record class per shape, so single-record writes do
  not pay it per call; a batch without rows compiles nothing), with paths split and literals parsed at
  compile time. Values between nodes stay `Parsed` (`{ units: bigint, scale }`) and only the result is
  formatted; `@znova/sdk/decimal` gained `parseDecimal`, `formatDecimal` and `addParsed`, `subParsed`,
  `mulParsed`, `divParsed`, `roundParsed`, `sumParsed` (the same arithmetic, which the text functions
  now call: one implementation, as exact and unbounded, the same scale and mode checks). Behaviour is
  unchanged to the digit: a field's or literal's text stays unparsed until an operation takes it, so
  a null operand still ends an operation before the other's text is checked, a zero divisor is still
  any zero (text by the same pattern, a parsed value by `units === 0n`), and a field or literal alone
  is its text as read. Only which error is reported first can differ, in three cases, none reachable
  by a formula that passed authoring and `zn check`: (1) a `sum` now parses each item's term as it
  reads it, where the text evaluator collected every term and parsed them at the end, so a malformed
  term ahead of an item whose field holds a JS number reported the number's error; (2) an exact `mul`
  took its scale from the decimals of the two texts and checked it before parsing, so a malformed
  operand writing more than 16383 decimals (or a literal that is not text) reported the scale, where
  now the operand is reported; (3) a node with two faults at once, a bad cut (scale or mode) and a
  malformed operand, reported the cut, where now the operand is reported. They cannot happen because
  every operand is canonical text before it runs: a field's value comes from the batch, where decimals
  are canonical strings and ints `BigInt` (never a JS number, "Values in logic" below), and a literal
  is a string the SDK checks when the formula is written and `zn check` refuses unless canonical and at
  most 40 digits (ZN-S313); a cut's scale and mode are checked by the SDK (`checkScale`,
  `checkMode`) and by `zn check` (ZN-E272, ZN-E273), and an exact `mul` past scale 255 has no known
  scale (ZN-E270). Proven by every vector of `spec/vectors/formula.json` through the compiled closure,
  row after row and as batches, and by 300 random trees over 1,800 records (digit strings up to 210
  digits, zeros in every form the old zero pattern accepts, malformed text) against the evaluator
  before compiling, line for line, over the text library as it was
  (`packages/sdk/test/fixtures/decimal-text-oracle.ts`, a test-only copy that `src/` never imports,
  so the oracle shares no code with what it checks): every result equal, and every refusal the same
  error class and message (`packages/sdk/test/formula-compiled.test.ts`). Measured in Node 26.13.1
  with `packages/sdk/test/formula.bench.ts` (10,000 rows through `records.formula`; 20 warm-up batches,
  then the median and fastest of 30, then V8 `total_allocated_bytes` around one batch after a full
  collection; run under `node --expose-gc` against this checkout and against a worktree of the base
  commit, interleaved over six runs, load average 1 to 3; the fastest of 30 is quoted):
  `round(quantity x price, 2)` 13.4-14.0 to 9.1-9.6 ms, a sum over 5 lines each 30.7-32.6 to
  27.4-29.3 ms (the 50,000 line records dominate it), a nested formula of six operations 60.9-63.6 to
  25.7-27.1 ms; bytes allocated per batch 8.4-8.8 to 7.5-8.1 MiB, 28.7-29.0 to 25.7 MiB and 32.5-33.9
  to 20.9-22.2 MiB. The text functions did not move (within noise). No bench in
  `tools/bench-baselines.json` covers this path (they are zn-obs and zn-server benches), so no
  baseline changes; the gated number for QuickJS, where bundles run, is a zn-runtime bench over a
  built formula bundle (`docs/status.md`, Next).

Values in logic (contract, 2026-11-22). One table for every call that builds a batch or reads a result
(computes, function defaults, logic constraints, actions); `zn_engine::encoding` and
`spec/vectors/encoding.json` hold it, and the contract test keeps them equal.

| Field kind | Column in the batch | Null | In JSON (write sets) |
|---|---|---|---|
| `string`, `text`, `rich_text`, `email`, `phone`, `url`, `enum` (the key) | array of strings | `null` entry | string |
| `decimal`, `money` | array of plain decimal strings `-?(0\|[1-9][0-9]*)(\.[0-9]+)?` (trailing zeros allowed) | `null` entry | the same string |
| `json` | array of JSON texts | `null` entry (SQL null; a stored JSON null is the text `null`) | the JSON value |
| `bool` | `Uint8Array` of 0 and 1 | bitmap | `true` / `false` |
| `int`, a `ref` read as its id, system `id`, `version`, `created_by`, `updated_by` | `BigInt64Array` | bitmap | a number when it is a safe integer, else its decimal string (any int8 value) |
| `date` | `Int32Array`, days since 1970-01-01 | bitmap | integer days |
| `datetime`, system `created_at`, `updated_at` | `Float64Array`, epoch milliseconds UTC, microseconds in the fraction | bitmap | number |
| `ref_many`, `children`, and a `ref` the call declares a path through | nested batch: `offsets` (`Uint32Array`, length + 1) and a child batch holding `id` plus the declared sub-paths | never null; an empty relation (or null `ref`) owns no child rows | `ref_many`: the full id list; `children`: not writable |
| `file` | not available to logic (`zn check` refuses the path) | | refused |

- **Decimals and money cross as decimal strings.** Reason: `f64` cannot hold 0.1, and a scaled
  `BigInt64Array` caps money (Postgres `numeric` without scale) at 18 digits and wraps silently when
  logic writes a larger value into it. Strings are the form the API and `zn-sql` already use
  (section 3), unbounded, and checked on return. Logic computes exactly with `@znova/sdk/decimal`
  (exact `add` and `sub`; `mul`, `div` and `round` to a scale with a rounding mode; `compare`, `isDecimal`;
  `BigInt` counts of 10^-scale units inside, also offered as `Parsed` values with `parseDecimal`,
  `formatDecimal` and the `*Parsed` twins, so a chain parses once and formats once; modes `half_up`
  (default), `half_even`, `down`, `up`, `floor`, `ceiling`; a scale up to 16383, Postgres' limit,
  for logic's own arithmetic; a formula compute's scale is at most 255, section 4 "Module
  authoring"), which `zn-build` inlines into the bundle (section 2.2). `int` and ids are `BigInt`
  because `int8` ids above 2^53 lose precision as numbers.
- **Returned values are checked like an API write** (the same validators as the record API): a decimal
  with more fraction digits than the field's scale, a string over its `max`, an unknown enum key or a
  malformed decimal is `logic.contract`; the host never rounds, except datetimes to the microsecond.
- **Params** (`params`, the call's JSON): `{ now, today, tz, user, company, companies }`: `now` epoch
  milliseconds, `today` days in the user's time zone `tz`, ids as decimal strings. `tz` is the value of
  the principal's declared `tz` field (section 7.1); without one, or for a null value or a name the
  host's time-zone data does not know, it is `UTC`. Computes receive `{}`,
  so a stored value never depends on who wrote it or when; function defaults, logic constraints and
  actions receive the full params. Actions also receive `args`: one entry per declared argument
  (section 2.2), in the JSON column of the table above, `null` for one omitted without a default.
- **Runtime changes this asks of the logic wiring:** `write_set_from_json` accepts an `id` given as a
  decimal string as well as a positive safe integer (done with the write-set labels of section 2.2; an
  `int` value above 2^53 in `values` arrives as a decimal string too, which the host's int validator
  accepts); the `ColumnType::F64` doc ("decimals and money") becomes datetimes only; a stack frame in a
  bundle is mapped through `logic.files` to its source, `logic/<file>.ts` or an inlined
  `@znova/sdk/<library>` (line minus the entry's first bundle line plus one, same column; the first line
  of a library also carries the binding of the imported names, so its column shifts) before an error is
  shown.
- **Turns by run time** (2026-12-17, RT-2 of the 2026-12-16 measured review). Before, each engine thread
  took its calls from one FIFO: with tenant 1's 256 calls of 35 ms queued, tenant 2's one call waited
  about 9 s and expired at its 2 s deadline, and one thread could hold some 256 s of backlog for one
  tenant. Now each thread keeps a queue per waiting tenant, first in first out within it, and gives the
  next turn by start-time fair queueing on run time (`zn-runtime` `pool/turns.rs`): a turn that starts
  at `s` and runs `d` (wall time on the engine thread, which runs nothing else: runtime builds and
  skipped calls included) ends at `s + d`, where the tenant's next turn starts; a tenant that starts
  waiting starts at the present (the start of the turn taken last) or at the end of its last turn if
  later. So a tenant's one call waits behind the call running and at most the turns of tenants no further
  ahead than it, and tenants that keep a thread busy get equal run time whatever their calls' length
  (tests: tenant 2's call runs first after a held call, not 31st; 50 calls of 10 against 50 of 1 share
  time within one call). The admission caps (`queue`, `queue_per_tenant`, `zn_fair::Fair` tried without
  waiting) are unchanged. A debt (a turn's end ahead of the present) is kept only while ahead (pruned
  once a tick), forgiven when the thread was idle a whole tick (time nobody else wanted is no one's
  debt), and at most `queue` of them per thread: the present moves only when a turn starts ahead of it,
  so tenants that each come once leave debts it never passes, and at the cap the half nearest the
  present goes in one pass (amortized; each of those tenants gains at most one turn's run time; review
  rev44). A thread that ends, closed
  or by a panic no catch held (a reply's drop), closes its lane and answers every queued call and count
  asked as gone (`logic.unavailable`), so callers never wait on a thread that is not there. Steady state allocates
  nothing per call (queues, order and debts keep their room; 16 spare queues are reused), and the
  tenant maps use a multiply hash (tenant ids are the server's, never a caller's choice; with SipHash a
  cached pool call cost 3.0 % more instructions, with it 0.6 %; heap blocks unchanged at 8, `pool_call`
  bench under valgrind). A turn ends under the same lock that takes the next call. Counts asked by
  `Pool::loaded` are answered between two calls instead of behind the queue, so it is never busy. Not
  chosen: weights per tenant (no plan or tier exists yet; a weight divides `d` when one does), and a
  deadline-first order (it lets a tenant jump the line by asking for short deadlines).
- **Input budget** (2026-12-17, RT-5 of the 2026-12-17 code review). Before, `zn-logic` `load.rs`
  read a call's records with `Tx::select`, which collects every row, and `Limits::input_bytes` (32 MiB)
  was checked only by the engine once the whole batch was built, outside the answer memory: an install
  recompute page or a wide action could hold any amount of memory before the refusal. Now every load
  (`zn_logic::Loader`: computes, logic constraints, function defaults, actions, schedules and the
  install's recompute pages) reads under one `zn_sql::ReadBudget` of the runtime's input limit
  (`Runtime::input_bytes`, the operator setting `ZN_LOGIC_INPUT_BYTES`: default 33,554,432 bytes, the
  engine's own, from 65,536 to 67,108,864, the memory limit of one runtime, which the batch must fit in
  once it crosses; anything else refuses the server's start, `ZN-L613` inside `ZN-H430`; the install
  keeps the default). Its statements stream (`Tx::select_within`,
  `Tx::select_for_update_within`) and each row is counted as it decodes at the bytes it adds to the
  batch, measured as `Batch::byte_size` measures it (`values::batch_bytes`: a string 16 plus its bytes,
  a JSON value its compact text, a fixed width its width, a null its placeholder), times the batch rows
  that repeat it (a `ref` target read once for 10,000 lines counts 10,000 times); the offsets and child
  ids of nested batches are counted as they are built. The count never exceeds the built batch's size
  (column names and validity bitmaps are left to the end), so the limit refuses only what the engine
  would; the pool's answer memory may refuse first (`ZN-S335`, a `LogicFault::Db`: a large read while
  other reads hold the memory), which the record API answers as before (`503 ZN-H452`) and which a
  recompute page halves on like `ZN-L612` (one row still refused holds its tenant; the text says
  "over the logic input limit or its answer memory"), so a busy pool never stops an install run;
  the row that takes it past the limit ends the read (the rows after it are never decoded, so at most
  one row past the limit is held) and the built batch is measured exactly once more. Over is
  `ZN-L612 logic.input_budget` (`LogicFault::Budget`; the engine's own check answers the same code,
  before `ZN-L607`): the record API answers `503 ZN-H423` like `logic.memory`, and a recompute page
  halves on it like `ZN-L602`, a page of one row holding its tenant at once (`ZN-M130`, naming the row
  and the limit; another try reads the same bytes; section 5 "Recompute pages"). Shipped records whose
  computes or constraints read over the limit (or the answer memory) hold their tenant like a broken
  constraint (`ZN-M089`, the module's records rolled back), since what they read is the tenant's own
  records; the run carries on. Rows the caller may not read are never read (rule 19): the scope rides
  in the relation's own statement, ANDed on the target table for `children` and as an `EXISTS` on the
  target for `ref_many`, so a hidden row never leaves Postgres and cannot change a refusal or its byte
  count, and every pair read counts as it arrives; a target the caller can see none of sends no
  statement. Before, those pairs were read whole and a second statement asked which child ids the
  scope kept (every child id sent outside both budgets); that statement is gone, so a scoped action
  or schedule reading `children` or `ref_many` sends one statement less per such relation and level
  (rule 17): a scoped load sends what a trusted one sends (`crates/zn-server/tests/load.rs` counts
  it). No budget of `crates/zn-server/tests/roundtrips.rs` or `crates/zn-jobs/tests/budget.rs` reads
  a scoped relation in a logic batch, so their exact counts stay. A `ref` read through a scope still sends one statement for the targets it names, at
  most one per row already read. The rows hold the pool's answer memory (section 3 "Bytes and memory
  in flight") like any read, charged once at their held size as they decode and given back when the
  load returns, on every exit path. Ids bind as one array (`= ANY($1)`). Not chosen: counting wire
  bytes (an `int8` is 12 wire bytes and 8 in the batch, so a batch within the limit would be refused),
  a separate setting for the read (two limits for one batch), holding the answer memory through the
  call (the rows are dropped once the batch is built; the batch itself is bounded by the input limit
  and the writer lane's connections, one call per connection at a time).

### 2.2 Module logic contract (2026-11-22)

What a module declares and ships so the framework can run its logic; checked by `zn-build` (`ZN-M038`
to `ZN-M040`) and `zn check` (`ZN-E176` to `ZN-E180`, `ZN-E187`, `ZN-E136`, `ZN-E137`, `ZN-E139`).

- **The bundle.** A module's `logic/*.ts` files (flat in `logic/`, `snake_case` names, `*.test.ts`
  and files `module.ts` lists in `disabled` excluded, section 5) become one ES module, `dist/logic.js`,
  built by `zn-build` inside the definition sandbox once `module.ts` is evaluated and before any model
  file runs. Trade-off (2026-11-22): `module.ts` must run first, because it says which logic files are
  disabled, so it could in principle set globals the bundle's top-level code sees, or shape the exports
  the sandbox reports. That is accepted because `module.ts` is one `defineModule` call under sealed
  globals and frozen intrinsics, the parent rebuilds the bundle from the files and writes its own text
  (the reported text must match), and the runtime trial-loads the bundle and checks its exports at
  install. Types are stripped by Node's `stripTypeScriptTypes` in strip mode, which leaves spaces, so every line and column stays (erasable syntax only: no `enum`, `namespace` or
  parameter properties, `ZN-M040`). The imports at the top of each file are blanked in place and the
  files are joined in import order (independent files by name; a cycle is `ZN-M038`). Allowed imports:
  `import { a, b } from "./<file>.ts"` of another logic file, `import { add, mul } from
  "@znova/sdk/decimal"` of an SDK library, and types (`import type`; anything from `@znova/sdk` itself
  must be a type). No `as`, default, namespace or side-effect imports, no other packages, no import
  after other statements, no `export default`, no `import()` or `import.meta` (`ZN-M038`). The files share one module scope, so their
  top-level names must differ (`ZN-M040` names the clash). The bundle is evaluated once in the sandbox
  (as a `data:` module whose imports are refused) and its function exports, classes excluded, are read
  off the module namespace. Reason: no new dependency (Node 26 ships the stripper; TypeScript 7 has no
  stable JavaScript emit API; the stripper is still marked experimental, so the pinned Node and the
  position test in `packages/sdk/test/logic.test.ts` catch any change); one module is what
  `zn_runtime::Source` loads; positions survive, so
  stack traces still need no source map (section 2.1); the JavaScript engine, not a parser of ours,
  decides what is exported. Trade-off: one scope, so a private helper may need renaming. The sandbox
  only reports what it evaluated: the build rebuilds the bundle from the same private copy in its own
  process, writes that text, and refuses a report whose text or files differ (`ZN-M036`), so module
  code can never shape what is installed. The build evaluates in V8, the runtime is QuickJS with the
  fixed globals of section 2.1, so logic using `Intl`, `Date` or newer syntax passes `zn-build`: the
  install executor trial-loads every bundle with `zn-runtime` and checks `exports()`, and `zn check` /
  `zn test` compile it with `zn-runtime` too. SDK libraries (2026-11-22): a library a file imports is inlined
  once, before the files, as `const { <imported names> } = (() => {<library, types stripped, export
  blanked>return { <names> };\n})();`, so its private helpers keep their own scope and only the imported
  names enter the shared one (a logic file declaring one of them is `ZN-M040`); `logic.files` lists it
  first as `@znova/sdk/<library>`, so positions inside it map back too. Reason: logic loads nothing at
  run time, and modules stop carrying their own copies of decimal arithmetic; inlining only what is
  used keeps names a module defines (`round`) free. `import()` and `import.meta` are found with the
  TypeScript scanner (`typescript/unstable/ast`, already in the workspace), not a pattern: text in
  strings, comments, templates and regular expressions never counts, and `import/**/(` is caught. A
  `/` divides after a name, a literal, `)`, `]`, `}` and every keyword but those an expression follows
  (`return`, `typeof`, `in`, ...), since the scanner returns keywords for words used as names (`type`,
  `of`). A `/` after `)` or `}` is read as division, the one lexer ambiguity left (a regular expression
  holding a quote right after `if (...)` or a block could hide an import). That is accepted because the runtime has no
  module loader: in QuickJS-ng `import()` only returns a promise whose loading job never runs (calls run
  no pending jobs), and `import.meta` is `{}` (the conformance suite asserts both). The scanner is from
  the pinned TypeScript, under its `unstable` entry: the scan tests catch a change on upgrade, and the
  build sandbox may read the package (read-only grant). Trade-off against section 10 ("write it
  ourselves under about 300 lines"): a lexer for strings, comments, templates and regular expressions
  is about that size, but the package is already a pinned workspace dependency with no added supply
  chain, and its scanner tracks the language as TypeScript does; ours would have to be kept in step
  by hand.
- **In the manifest:** `logic: { file: "dist/logic.js", sha256, exports, files: [{ path, line }] }`,
  written by the build only (definitions cannot set it); a `path` is `logic/<file>.ts` or an inlined
  `@znova/sdk/<library>`. `sha256` covers the bundle's bytes; the install
  executor refuses a bundle whose hash differs, and a compiled module whose `exports()` lacks one of
  `exports`. `files` lists the sources in bundle order with the bundle line each starts on (the first on
  line 1). Every function named by a compute, a function default, a logic constraint or an action must be
  in `exports`: `ZN-M039` at build, `ZN-E176` in `zn check`; a malformed entry is `ZN-E177`.
- **Which bundle runs a call:** a field's compute and function default run in the bundle of the module
  that declares the field (`Field::origin`; an extension field's in the extending module's bundle);
  logic constraints and actions in the bundle of the model's owner. Calls are grouped by (model,
  declaring module, function), never by function name alone: two modules may export the same name.
- **Where logic execution lives** (2026-11-22): `crates/zn-logic`, never under the installer. The
  server's write path uses all of it (batch loading, value checks, the runtime holder, call grouping,
  recomputes and constraints); the install executor shares the batch loading, the value checks and
  the calendar so far, and keeps its own page-wise recompute (`zn_install::recompute`, resumable
  per page) until it moves onto `zn_logic::plan` (status follow-up).
- **On the write path, as built** (2026-11-22): each `depends` path of a stored compute or logic
  constraint is watched at every model it passes through (`zn_logic::plan`): a change to the field
  the path reads next there, or past a `children` hop to the child's inverse reference (new, moved and
  deleted children), makes the owner rows reached by walking the path back due. A write notes its
  changes before (rows it is about to move or delete) and after; recomputes run to a fixed point
  (at most 256 rounds, else `logic.contract`), then logic constraints, all before commit. A
  recompute writes only the computed columns and leaves `version`, `updated_at` and `updated_by`
  alone, like the executor's: no user edited that record. Deletes recompute what pointed at the
  deleted rows too: a path ending in a relation is watched for deletes of what it reaches, and
  before a delete the server notes every row the database will delete with it (`on_delete:
  cascade`, recursively) and every reference it will empty (`set_null`). The update notes include
  `version`, `updated_at` and `updated_by`, and a create's own computes reading system columns run
  again after the insert. Recomputes run in rounds (everything due, each model's groups in
  dependency order), at most 256. A value the database itself refuses after a recompute (a check
  constraint, a numeric overflow) answers `422 ZN-H409`. Actions run in the request's transaction,
  not a savepoint of their own: the HTTP path has nothing to keep when the action fails (the
  savepoint arrives with `confirm` dry runs). Accepted trade-off: a message a compute, function
  default or constraint writes (thrown, or a violation's) goes to the caller although the logic read
  without the caller's scope, so the module author decides what it quotes; a violation on a row the
  caller cannot read shows only the rule (above). A value logic returns that does not fit its field, and a write-set op that breaks
  the rules, answer `ZN-H423` carrying `logic.contract`; broken constraints answer `422 ZN-H422`
  with every violation (`{model, constraint, record, field?, message}`, only `{model, constraint,
  message}` for a row the caller cannot read).
- **Whose access loads a batch:** computes, function defaults and logic constraints read their batch as
  a trusted, tenant-scoped framework read (no caller scope, no record rules), so a stored value or a
  verdict never depends on who wrote the row. Only actions load through the caller's scope.
- **Computes:** one call per (model, declaring module, function) per batch of changed rows; the batch
  holds the union of the `depends` of every field naming that function, and the result exactly those
  fields' columns (nullable unless the field is required). On an upgrade that adds a stored compute,
  changes its `depends`, or changes the module's `logic.sha256`, the executor recomputes the module's
  stored computes as a keyset-batched data migration (section 5, R1). A compute or function default on a `ref_many`, `children` or
  `file` field is refused (`ZN-E178`).
- **Function defaults:** the field key `default_function` names an export; exclusive with `default` and
  `compute`, never on a secret field (`ZN-E178`, `ZN-E139`). On create, one call per (model, declaring
  module, function) over all rows created together: the batch is `{ length, cols: {}, valid: {} }`, params are full, and
  the result holds one column per field naming the function; a row's value is used only where that row
  omitted the field (an explicit null stays null). Order of a create: function defaults, stored
  computes, insert, logic constraints. Reason for a separate key rather than `default: { function }`: a
  `json` field's literal default may be any object, so an object default would be ambiguous.
- **Logic constraints:** a model constraint `{ kind: "logic", name, function, depends, message }`.
  Evaluated after the write and its computes, before commit: one call per constraint over the created or
  updated rows whose `depends` changed (on create all of them; changes through relations are tracked
  as for stored computes). The batch holds the `depends` paths, params are full, the result is
  `[{ row, message, field? }]`; any violation rolls the write back and reports every violation. The
  manifest `message` summarises the rule (docs, AI tools, the error title); each violation's message
  is shown for its row, but a violation on a row the caller cannot read (re-checked because a related
  record changed) reports only the manifest `message`, with no row id or data (rule 9). `depends` may
  not be empty (`ZN-E137`): such a rule could read nothing and would never be checked again. A logic
  constraint added by an upgrade does not validate existing rows; it holds from the next write of each.
- **Actions:** `actions: [{ name, label, help, function, ai, records, roles?, reads? }]` on a model.
  `ai` is required (`auto`, `confirm`, `never`; section 6). `records`: `one` (exactly one id), `many`
  (1 to 1,000 ids), `none` (an empty batch, model-level; `reads` refused, `ZN-E137`). The batch holds
  `id` plus the `reads` paths, loaded through the caller's read scope: one unreadable id makes the
  whole call answer not found (nothing runs), and a `reads` path the caller may not read makes the
  action unavailable to that caller (it answers like one that does not exist). The caller needs read
  on the model and, when `roles` is set, one of them (implied roles count), otherwise the action
  answers like one that does not exist. The result `{ ops, messages? }` is applied in a savepoint
  through the normal write path as the caller: every op is access-checked; ops may target only models
  of the action's module and of the modules it lists in `depends` (rule 5), else `logic.contract`; an op
  may set a `readonly` field only when the action's module declared that field (readonly limits direct
  edits, not the declaring module's own logic), never computed fields, system columns or `children`;
  `confirm` and AI dry runs roll the savepoint back and show the diff. Names are `snake_case`, unique per model (`ZN-E179`); roles must be visible (`ZN-E180`).
- **Action arguments** (2026-11-22): an action may declare `params: [{ name, label, help, type,
  required?, pii?, default? }]` in display order, written in the SDK as `params: { reason: f.text({ help,
  pii, required }) }` with the field builders. An argument is a value of a field kind, never stored: it
  is checked like a field (name, texts, `pii`, kind options, literal default) and may not be a `file`,
  `ref_many` or `children`, nor repeat a name (`ZN-E187`); a `money` argument's `currency` names a `ref`
  argument of the same action (`ZN-E128`); a `ref` argument's target must be visible (`ZN-E130`,
  `ZN-E131`) and resolves in the registry (`registry::Param::target`). There is no `secret`,
  `readonly`, `index`, `compute` or `default_function` key (the manifest refuses them; the SDK says
  why). The host validates the caller's arguments before the call with the same validators as a
  record write and the JSON encoding of section 2.1 (an unknown name, a missing required one or a
  wrong value answers like an invalid write; a `ref` argument the caller cannot read answers not
  found), fills omitted ones with their default or `null`, and passes them as `params.args`; the HTTP
  action endpoint takes them as `args` in the request body. `ai: confirm` shows them in the proposal,
  and `pii` arguments are kept out of logs like `pii` fields. Reason: actions such as cancelling with a
  reason or moving to a date need input the records do not hold; reusing the field kinds gives one
  validator, one encoding and the same widgets later. Trade-off: no list arguments; an action on many
  records takes them as its records.
- **Write sets that create related records** (2026-11-22): a `create` op may carry `tmp: "<label>"`
  (a non-blank string). Later ops of the same write set write `{ "tmp": "<label>" }` wherever an id is
  expected: an update or delete target (`id`), a `ref` value, a `ref_many` entry. Labels resolve in op
  order inside the one transaction, to the id the `create` produced. A label declared twice, used by no
  earlier `create` (unknown, or declared by the same or a later op), or naming a record of another
  model than the one expected, is `logic.contract`. `zn_runtime::write_set_from_json` checks the shape,
  the declarations and every update or delete target (`WriteOp::{Update, Delete}.id` is an `IdRef`:
  `Id(i64)` or `Tmp(label)`; a stored id is a positive safe integer or its decimal text); a `ref` value
  and a `ref_many` entry are checked by the host as it applies each op with `WriteSet::labels()` then
  `Labels::id(op, value, target_model)`, because only the host knows which fields are references (in a
  `json` field the same object is plain JSON). Example, an order with its lines: `{ op: "create",
  model: "sales:order", tmp: "o", values: {...} }, { op: "create", model: "sales:order_line", values:
  { order: { tmp: "o" }, ... } }`. Reason: an action must be able to create a record and its children in
  one savepoint, without a round trip to learn ids. **HTTP record API counterpart** (specified here,
  built with the record API): a create body may give a `children` field an array of new child records,
  `{ "lines": [{ "description": "...", "quantity": "2" }] }`; they are created in the same transaction
  after the parent, the child's inverse `ref` filled by the host (giving it is an error), each child
  checked with the caller's create access on the child model, and the response holds the parent with
  the new child ids. Updates of `children` through the parent stay out until the API needs them.
- **Paths logic receives** (compute and constraint `depends`, action `reads`) must resolve (`ZN-E137`)
  and never reach a secret (`ZN-E139`; CLAUDE.md rule 11) or a file field (`ZN-E137`).
- **Authoring in the SDK:** `f.<kind>({ defaultFunction })`, `logic(name, { function, depends },
  message)` among the constraints, `action({ ..., params })` in the model options, types for logic files
  (`Batch`, `Params` with `args`, `ColumnsResult`, `Violation`, `WriteSet`, `TmpRef`) exported as types
  from `@znova/sdk`, and `@znova/sdk/decimal` for exact decimal arithmetic.

### 2.3 Jobs and schedules (2026-11-22)

Background work is the first platform service (`crates/zn-jobs`). Postgres holds every fact; NATS may
only wake a worker sooner.

- **The queue is a tenant table**, `zn_job` (framework migration `jobs-0001-queue`, owned by zn-jobs,
  applied after zn-install's list): `tenant_id`-led keys (`(tenant_id, id)` primary key, a unique
  `(tenant_id, idempotency_key)`, an index on `(tenant_id, state, run_at)`), FORCE RLS, DML granted to
  the application role. Columns: `kind` (which handler runs it), `payload` (JSON), `run_as_user` or
  `run_as_role` (one of them, or neither for a framework job), `for_user` (planned with D3, section 2.3
  "External calls in a business flow": the queuing user of a `zn.call_as` job, only beside
  `run_as_role`, framework migration `jobs-0003-call-user`), `state` (`ready`, `running`, `done`,
  `dead`), `attempts`, `max_attempts`, `run_at`, `lease_until`, `lease_token`, `idempotency_key`,
  `last_error`, `created_at`, `finished_at`. Its schedule state is `zn_job_schedule (tenant_id, name)`
  with the cron it was computed from and `next_at`. The statements are fixed and parameterised in
  `zn_sql::queue` (rule 7): the query model has no `FOR UPDATE SKIP LOCKED`, `ON CONFLICT` or advisory
  locks, and only the queue needs them, so they stay out of the shared query model.
- **Leases.** A worker leases due jobs of one tenant in one statement (`zn_sql::queue::LEASE`): the
  candidates (per kind the oldest ready jobs whose `run_at` has passed, and running jobs whose lease
  expired, each branch `FOR UPDATE SKIP LOCKED LIMIT n`, then the oldest `n` of them) are a
  `MATERIALIZED` CTE that the `UPDATE` joins, so they are read exactly once. The same statement
  leases the plain kinds and the effect kinds as two such candidate sets, each with its own limit
  (writer slots and effect slots), and buries the expired last attempts (MR-5, 2026-12-17; see
  "Effect jobs" and *Round trips* below) (2026-12-06: as `UPDATE ... WHERE id IN (SELECT ...
  LIMIT n FOR UPDATE SKIP LOCKED)` a plan that ran the subquery again per row skipped the rows the
  statement had just updated and leased more than `n`, a CI flake in `deadline.rs`); each lease counts an attempt, sets `lease_until` from the database clock (no clock
  skew between workers) and a fresh random `lease_token`. A job runs in one transaction that also marks
  it `done`, guarded by its token: a worker whose lease expired and whose job was leased again can
  never complete it, so its effects roll back (database work happens exactly once per success). The
  completion is sent with the `COMMIT` in one round trip (MR-5): on a lost lease it raises `ZNV01`
  through `zn_guard` (`zn_sql::queue::complete_held`), the `COMMIT` behind it answers `ROLLBACK`,
  and the worker reports the lease lost (the commit rule of decisions 8 "Waves"). These finishes
  (the job's completion, a release, an effect record's `finish_job`) are sent on the caller's task,
  not through a spawned commit, so a cut at shutdown (`abort_all`) or the record's visit bound can
  drop a `COMMIT` in flight; the lease token keeps that safe, as decisions 3 "Request keys" says for
  keyed writes: a cut `COMMIT` that rolled back leaves the job leased with its work rolled back, so it
  runs again, and one that committed leaves nothing for the token to match, so `release_cut` (which
  first waits on the row lock of a `COMMIT` still running) changes nothing. A
  failure releases the job in a new transaction: `ready` again after a backoff drawn uniformly
  below a window of 30 s doubling to at most 1 h (full jitter, audit2 F7, 2026-12-06: jobs that failed
  together, a database restart, do not come back together), or `dead` once `attempts`
  reaches `max_attempts` (5 by default) or the handler says it can never succeed. A running job whose
  lease expired on its last attempt is made `dead` by the next lease of its tenant, in the lease's
  own statement (`ZN-J704`; a data-modifying CTE over rows the lease never takes, `attempts >=
  max_attempts` against `<`, so one snapshot changes nothing). Two workers never
  run one job at once: `SKIP LOCKED` hands each row to one lease, the token decides which run may
  finish, and a run never outlives its lease. The lease length crosses in fractional seconds; the
  worker's deadline is that length after an instant taken before the leasing transaction starts (the
  lease end counts from that start), less a margin (a tenth of the lease, at most 5 s). The deadline
  covers the whole run, waiting for a connection included; a job that gets one only at its deadline
  does not run. At the deadline the handler is stopped and its transaction dropped (closing the
  connection: a rollback could wait behind a running statement), and the job's transaction carries
  `statement_timeout` up to half a margin past the deadline (still before the lease ends), set in its
  `BEGIN` (`zn_sql::Opening`, no statement more; fixed before the wait for a connection, which the
  deadline bounds, and backed by the job lane's `transaction_timeout`), so the database ends any
  statement the worker could not. Jobs run on slots (below), at most one per writer connection, so
  a leased job does not queue for one. A worker leases only the kinds it has
  handlers for, so another worker's kinds are never buried as unknown. Framework kinds (`zn.*`) run as
  the framework only and the framework runs no other kind: `enqueue` refuses a mismatch and a row
  holding one is buried (`ZN-J707`). A failing tick is logged and the tenant's due jobs still run.
- **Idempotency keys.** Enqueueing with a key the tenant already has does nothing (`ON CONFLICT DO
  NOTHING`); the key stays taken while the row exists. Schedule firings use `schedule:<id>:<minute>`.
- **Retention.** `done` rows are deleted after 7 days and `dead` rows after 30 by the framework sweep
  (below), so the table holds recent history and a dead letter list an administrator can read.
- **Every job runs as a principal** (rules 9 and 10): the user who enqueued it, loaded again through
  the principal reader when it runs (a user who can no longer sign in makes the job `dead`), or a
  schedule's declared role. A role run has no user (`$ctx user` matches nothing, `created_by` and
  `updated_by` stay null, `params.user` is null), works in every company of the tenant without reading
  or listing one and in no company of its own (`$ctx company` matches nothing; "Role runs in every
  company" below), and has exactly the role's rights through `Compiler::scope`. Reason: a schedule is the module's
  own tenant-wide work, like an administrator acting for the account (7.1), but never beyond its role:
  a role's record rules still apply. Framework jobs (`kind` `zn.*`) run no module logic and touch only
  framework tables through the crate that owns them; a module can never enqueue one.
- **Module schedules** (manifest `schedules`, from `schedules.ts`; contract): `{ name, label, help,
  cron, function, run_as, model?, filter?, reads? }`, written in the SDK as `export const x =
  defineSchedule({ ..., runAs })`, sorted by name, serialised after `principal` and before `logic`.
  `zn check`: `ZN-E188` name, `ZN-E189` cron (also one that never fires), `ZN-E190` run_as unknown, not
  visible, or unable to read the model or a model its reads pass through, `ZN-E191` model unknown or not
  visible, or `filter`/`reads` without a model; `ZN-E176` for a function the bundle does not export; the
  filter compiles under the role's read scope (filtering needs read permission, rule 9) and `reads`
  follow the rules of every logic path (no secrets, no files). Cron is our own five-field grammar in
  UTC (`zn_engine::cron`: `*`, `n`, `a-b`, lists and `/step`; no names or macros; both day fields
  restricted means either matches), so no dependency; a tenant time zone for schedules is a follow-up.
- **"Batch reads in schedules" (2.1) are declarative:** the host, not the logic, reads. With a `model`
  the job selects the ids the role may read that match `filter`, a page of up to 1,000 by ascending
  id, loads `id` plus `reads` through the role's read scope (`zn_logic::load`), calls the function in
  the declaring module's bundle with the action params (`now`, `today` and `tz` in UTC, `user` and
  `company` null, `companies` `[]`: "Role runs in every company" below), and applies the returned write set through the normal write path as the
  role, with the same op rules as an action of that module (`logic.contract` otherwise); its logic and
  scope checks run before commit. A full page enqueues the next page as a new job (`after` the last id
  in its payload, idempotency key per page) in the same transaction, so every page is its own
  exactly-once unit and a long schedule never holds one long transaction. Without a model the function
  runs once with an empty batch. Reason: logic stays pure and synchronous (no host call blocking an
  engine thread on the database), and what a schedule reads is checked by `zn check` up front.
  `host.read` stays a stub.
- **The tick.** Each visit of a tenant with a due schedule takes `pg_try_advisory_xact_lock(
  hashtextextended(<tenant id>, <jobs namespace>))` in a transaction (64 bits, 2026-12-06; it was the
  id cast to `int4`, so ids that differed by a multiple of 2^32 shared a lock); a worker that does not
  get it skips the tick this time, so one tick runs per tenant at a time. Of the due firings, the
  kinds with a job pending are found in one statement, one `LATERAL ... LIMIT 1` probe per kind on the ready index; the firings are
  enqueued in one statement (`queue::enqueue_all`, `jsonb_to_recordset` with `ON CONFLICT DO NOTHING`) and the new states
  written in one (`queue::set_schedules`, an upsert; 2026-12-11, review of #54: it was one statement per schedule and per
  firing). For every installed and framework schedule, a missing state row gets the next
  firing after now (a new schedule never fires for the past); a due one enqueues its job (idempotency
  key per firing) and moves to the next firing after now, so missed firings while no worker ran fire
  once, not once per missed minute; a cron changed by an upgrade recomputes `next_at`.
- **The worker** lives in the serving process (`ZN_JOBS=off` turns it off; tests drive it directly).
  Since F1 (2026-12-06, audit2 F1-F4) it is a continuous loop (`zn_jobs` `serve.rs`) on **slots**: a
  fair semaphore (`zn_fair::Fair`) of one slot per job writer, a tenant at most `ZN_JOBS_PER_TENANT`
  of them (default and maximum: the job pool's share per tenant, one less than the writers, `ZN-J708`
  otherwise at start), so one tenant's slow export never holds up another tenant's mail. Each round
  reads one page of tenants with due work (`Due`; one statement whatever the tenant count, round
  robin from where the last round stopped), and visits each while slots are free: it takes up to its
  share of free slots (as many as it has due work), ticks if a schedule is due, buries expired last
  attempts, leases at most one job per slot, and spawns each job holding its slot. A tenant at its
  share is skipped, never waited for; with every slot taken the round ends and the next starts at
  that tenant. A visit holds its slots before its first statement, so neither it nor a job ever
  waits for a connection. There is no batch: a job that ends gives its slot back and wakes the loop,
  which otherwise sleeps the poll interval (1 s) or until woken. Each visit and each listing has a
  bound of 10 s: past it the worker logs `ZN-J709` or `ZN-J718` and moves on. **Schedule state is
  written where it is born** (owner, 2026-12-06): the install executor's per-tenant step writes the
  tenant's `zn_job_schedule` rows for exactly its schedules (the framework sweep and every installed
  module schedule) in one statement (`zn_sql::queue::schedule_state`), for a new tenant (`zn tenant
  create` runs the executor for it) and for every install or upgrade; a new or changed schedule gets a
  pending state (cron `''`, due now), which the due listing finds and whose first tick computes the
  first firing (never one in the past), an unchanged one keeps its firing, and a removed one's state
  is deleted. Existing tenants get theirs on the next install run, which already visits every tenant.
  Reason: a tenant without state is due by no index, and a periodic walk of every tenant would be
  O(tenants) work forever. **Missed firings run once on admission** (owner, 2026-12-06): a schedule
  the tenant's admission does not let run (a module schedule of a suspended or held tenant) is still
  ticked: its state moves to the next firing, so the tenant leaves the due listing instead of being
  visited every round, and is marked `missed` (`zn_job_schedule.missed boolean NOT NULL DEFAULT
  false`, added by `jobs-0002-lease`; a constant default, so no rewrite). When a hold is released, the
  install executor sets `next_at = now()` on the tenant's marked schedules in the same transaction
  (`zn_sql::queue::wake_missed`, one statement, only on release), so the due listing finds the tenant
  and the next tick fires each of them once, however many firings were missed, and clears the mark.
  A suspended tenant made active again (no command does that yet; the operator edits the control
  row) runs its missed firing at its next firing, folded into it. A marked schedule whose kind still
  has a job pending on admission is skipped as usual and its mark cleared (the pending job covers
  it).
  Within one tenant, a grown share goes before new acquires (zn-fair, approved 2026-12-06), so a
  holder never waits behind a waiter that needs the holder's own slots. `Worker::wake` (in process
  today, a NATS subject later) only shortens the sleep: a lost wake-up delays a job by one poll at
  most. Slots' use, waiters and refusals are `Worker::slots` (rule 20).
  The due-tenant hint once planned here (written with the job) cannot work: the enqueue runs as the
  application role, which can write no control table, and a tenant table is unreadable across tenants.
  It is replaced by the cross-tenant listing below ("Scale").
- **Overdue rows are bounded** (lead and owner, 2026-12-10; decisions 7.1's invariant: every due
  schedule row of a listed tenant is moved past `now()` by the visit that follows). The due listing's
  schedule half rereads the oldest `scan` due rows, so a row left overdue takes a place in that window
  until something moves it. Every path that could leave one is closed: a visit ticks its tenant
  (all schedules, admitted or not: a refused one is marked `missed`); a tick that fails moves the
  tenant's due rows `TICK_RETRY` (60 s) ahead in a new transaction (a tick waits at most
  `TICK_LOCK_WAIT`, 2 s, for any lock, set in its `BEGIN`, so a held schedule row fails it with
  `55P03` well inside the visit's 10 s bound instead of the visit running out with the tick
  dropped; the deferral skips rows another transaction holds; tested: a held row fails the tick,
  the tenant's free rows move ahead and the next tenant waits about 2 s); a cron with no next firing is
  parked at 9999-12-31; rows of schedules this worker does not run (a newer release's) move
  `UNKNOWN_RETRY` (600 s) ahead on every tick; a tenant listed while every slot is taken keeps its
  rows but is the oldest in the window, so it is served next (queueing, never hiding). The one case
  that cannot tick at once is a tenant holding its share: all its connections on the job lane are
  its running jobs' (or effect jobs' claims and records, which hold writer slots too), so its tick
  is owed to the first of those jobs or effect phases that ends and runs on the connection it
  frees, before the slot goes to anyone else. Bound: at most `writers` tenants
  hold slots, each with at most `S` due rows (`S` = the framework sweep plus every installed module
  schedule), so at most `writers x S` rows are overdue at a time; the worker sizes the window at
  `scan = clamp(2 x writers x (S + 1), 1000, ZN_JOBS_DUE_SCAN_MAX)`, which leaves at least as many
  places again for every other tenant, and refuses to start (`ZN-J720`, naming the numbers to
  change) when that is above the maximum (10,000), never starting with a window that could starve a
  tenant. Tested: `zn_jobs::due_scan` at the bound and one above; `tests/window.rs` (twelve stuck rows
  in front of a later tenant, a window of five: the later tenant's schedule fires and nothing stays
  overdue). The loop keeps the listing's three resume markers (ready, leases, schedules) and moves each
  only past tenants it served (`serve.rs` `advance`), so a tenant skipped at its share or left when
  every slot was taken comes first in that half next round. Tested: a tenant listed with a due
  schedule while its one job holds its whole share is owed the tick, and that job's end runs it and
  empties the owed set, also when the job panics (`tests/fairness.rs`, `Worker::owed_ticks`), and
  the same when an effect job's record holds the share (`tests/effects.rs`).
  Known bound (review of #54, recorded, not fixed): the schedule half's marker stops before the
  first tenant at its share, so if every tenant of that half's page were at its share, the half would
  list the same page until one of their jobs ends and settles its tick, and tenants past the page
  would wait that long: at most a lease, since every job is cut at its deadline. It cannot happen
  with the defaults: at most writers / `ZN_JOBS_PER_TENANT` tenants hold their share at once (4 with
  4 writers), against a page of 100; it needs writers at or above the page times the share. The job
  halves are not affected (a tenant at its share counts as served there).
  Settings and constants (rule 18): the due page (`ZN_JOBS_DUE_PAGE`, 100, 1 to 1,000) and the visit
  bound (`ZN_JOBS_VISIT_MS`, 10 s, 1 ms to 5 minutes; also the listing's bound) are operator settings,
  since they trade a poll's size and patience against the database's load (`ZN-J721` in the worker,
  `ZN-H430` at server start). The rest stay constants because each is fixed by a correctness argument
  rather than by load: `TICK_RETRY` (60 s) and `UNKNOWN_RETRY` (600 s) only move overdue rows out of
  the listing's window, so their value changes how soon a failing row is tried again, never a bound;
  `TICK_LOCK_WAIT` (2 s) only lets a tick wait briefly for another worker's tenant lock instead of
  skipping at once, and the visit bound still ends any visit that waits longer; the poll (1 s) and the lease (5 minutes) are already `zn_jobs::Config`
  fields, and the server keeps their defaults until an operator needs to change them (making them
  settings then is one row each, as for the two above).
- **The session sweep** (zn-auth follow-up) is the framework schedule `zn:sweep` (jobs of kind
  `zn.sweep`), hourly at minute 17: per tenant it deletes `zn_session` rows past their absolute expiry
  or idle limit or whose auth epoch no longer matches their credential's (a password change or
  `revoke_sessions` ended them), and `zn_login_failure` rows whose window and lock both ended, in pages
  of 1,000, and the queue's own finished rows past their retention.
- **Role runs in the server** (2026-11-24): a schedule job is refused (`dead`) unless it runs as its
  schedule's declared role; the server builds its caller with `Caller::role` on `Ctx::role_run` (no
  user, so every condition on `$ctx user` keeps rows out under any operator, `created_by`/`updated_by`
  stay null and `params.user` is null; the SDK types it `string | null`). A registry that declares no
  principal has no role runs (no company model; the job is buried); a tenant whose company table is
  empty runs them, and every company condition reads nothing (2026-12-19, "Role runs in every
  company"). The next page's job key is
  `schedule:<id>:page:<job id>:<last id>`, so a retried page enqueues its successor once. The registry
  keeps each schedule's cron text (`Schedule::cron_text`) for the tick's change check.
- **Role runs in every company** (2026-12-19; measured review of 2026-12-19, P1): a role run's
  `Ctx` (`Ctx::role_run(tenant, today)`) says "every company of the tenant" without listing one
  (`Ctx::companies()` is `CompanyScope::Every`) and has no current company (`Ctx::company()` is
  `None`); the page reads no company ids. Before, the page read every record of the company model
  and bound them all, inline, in every compiled statement: at 100,000 companies the read took 12.6 ms
  and a page of 100 with that 589 KB array 46 ms, 44 of them planning, against 0.2 ms without it.
  How `$ctx companies` compiles for it (rule 9: exactly the companies it saw before):
  - a column that holds company ids by construction (the company model's own `id`, a `ref` to the
    company model, the targets of a `ref_many` link or the ids of children of that model) is a
    company whenever it holds a value: `in` compiles to `col IS NOT NULL`, `not_in` to `col IS NULL`.
    Exact because references are composite foreign keys (section 5, planner shapes), which keep every
    value an existing company of the same tenant, the guarantee the read guards already rest on
    (section 7, the access compiler: "its foreign key keeps every id readable"). Measured at 100,000 companies
    and 1,000,000 contacts (a page of 100 under `company IS NULL OR company IN $ctx companies`):
    0.45 ms planning and 0.10 ms execution, against 43 ms and 8 ms with the array, plus the 31 ms
    read of the ids it no longer makes;
  - any other int column (no reference) is probed against the company table, `EXISTS (SELECT 1 FROM
    <company table> c WHERE c.id = col)`, `not_in` its negation or a null: exact, no array, the same
    text at any size, but inside an `or` Postgres runs it as a hashed subplan over the whole company
    table (41 ms at 100,000 companies, measured), so a module references companies with a `ref`, and
    `zn check` warns (`ZN-E193`) when a schedule's role meets a read rule doing this (status Next 24.3);
  - a registry with no principal (no company model) has nothing to test a value against: the
    condition fails closed by the null-user rule, `in`, `not_in` and `not` alike (review of #98);
    the server runs no role run there anyway.
  Three deliberate changes of behaviour come with it (lead, 2026-12-19):
  - a role run's `$ctx company` has no value and fails closed by the null-user rule (polarity-aware:
    false when allowing, true under an odd number of `not`s, matching in a denying filter), the rule
    section 2.3 "External calls" set for `role_run_for`. Before, it was the lowest company id: a
    stand-in nobody chose, which needed a read; no shipped rule names `$ctx company`, and `zn check`
    warns (`ZN-E192`) when a schedule's role meets a read rule that does, on the schedule's model, a
    model its `reads` pass through or a parent they follow (status Next 24.2);
  - a role run's logic params are `company: null` and `companies: []`, as under `role_run_for`, and
    the SDK's `Params.company` is `string | null` (a contract change of the logic params, section
    2.1). Before, every company id went into each call;
  - a tenant whose company table is empty now runs its schedules, and every company condition reads
    nothing there. Before, its schedule jobs were buried: the refusal only kept a stand-in `$ctx
    company` from widening `!=` and `not_in`, and there is no stand-in now.
  Users are unchanged: a
  principal keeps its listed companies, bound inline up to `ZN_COMPANIES_INLINE`, then the membership
  `EXISTS`. Statements: a schedule page of one record sends 18 statements in 13 round trips, one of
  each fewer than before (`role_runs.rs` `SCHEDULE_PAGE`); a page of 100 sent 216 in 211, the
  function's writes costing two of each per record, until its writes became one run ("Writes in
  runs" below, 2026-12-19): now 18 in 13 like a page of one. Tests: the compiled forms and the closed `$ctx company` on base (`zn-engine` `modules.rs`), no
  `IN` array in a role run's scope and the same rows as the old array over seven companies in one
  tenant and two in another, through the role's rules and a schedule filter's `in`, `not_in`, `not`,
  `!=` and null conditions on a company reference and on an int column that is no reference
  (`zn-server` `role_runs.rs`), and the params (`records/apply.rs`).
- **A page writes only what still matches** (2026-11-24; narrowed 2026-11-25): the first update or
  delete of each record the page read lands only on a row that still matches the page's condition
  (the role's read scope and the schedule's filter), re-checked in the write itself; a record changed
  since the page read it (a quotation confirmed meanwhile) is left alone, the page fails `ZN-H406`
  (an update that waited for the row lock while the change committed answers `ZN-H415`; a delete
  answers `ZN-H406` either way; the same when the page's writes form a run, which never waits but goes
  op by op when a row is held, so no answer moves from `ZN-H415` to `ZN-H406`: "Writes in runs" below)
  and is retried, and the next attempt no longer selects it. That first write holds the row lock until commit, so
  later writes of the same record are not re-checked (an update that moves it out of the filter does
  not refuse the next one), and records the page did not read go through the role's scope only. A failure is judged by its code: a version conflict, a record gone or changed, the
  database or the logic engine busy or out of time, and database faults retry; the logic throwing or
  breaking the write-set rules, refused values, constraints and scope do not.
- **No pile-up, suspended tenants, shutdown** (2026-11-24): a due firing is skipped (and the schedule
  moves on to its next firing) while a job of its kind is still `ready` or `running`, so a run slower
  than its interval never queues up behind itself. A suspended tenant (control status other than
  `active`) gets framework work only: its sweep keeps running, its module schedules neither tick nor
  lease until it is active again. Since 2026-12-18 the worker reads suspension through
  `tenant_admission` like every channel (section 7.1 "Suspended tenants listed while serving"), so a
  poll of the due listing is one statement with due tenants or without. At shutdown the worker leases nothing more and gives running jobs
  `ZN_JOBS_GRACE` (10 s) to finish; those still running are cut and each released at once in a fresh
  transaction (`ready` again while attempts remain, else `dead`; the lease token makes it safe), so
  they run again without waiting for their leases (F3, 2026-12-06; a failed release is `ZN-J710`, and
  the job then waits for its lease). The worker has its own pool of the application role (`ZN_JOBS_WRITERS`, 2), so jobs never
  take the connections of requests and sign-ins, and is built before the listener binds (`ZN-H440`
  refuses to serve).
- **Held tenants** (2026-11-26): the worker admits every tenant through
  `zn_server::admission::tenant_admission`, the check every channel calls (CLAUDE.md rule 9). A tenant
  it refuses (held: its shipped data did not load, decisions 5 "Shipped data") gets framework work
  only, like a suspended one: no module schedule ticks and no module kind is leased, so no module logic
  runs against data the release could not bring to its target; module jobs already queued wait and
  run once a refresh admits it. The framework sweep still runs for it, because it touches framework
  tables only (sessions, failed sign-ins, finished jobs), none of which the hold is about, and because
  stopping it would keep spent sessions and sign-in failures of a tenant past their retention exactly
  while an operator is repairing it. Tested in `crates/zn-server/tests/role_runs.rs`.
- **Scale (audit 3, 2026-12-05; planned, not built).** What changes when one database holds many tenants
  and some tenants hold millions of jobs (the third audit's scale findings X1, X2, T2, T6, H6, kept in the private notes):
  - *Due discovery* goes through `zn_due_tenants`, one of the fixed cross-tenant functions of 7.1 (owner,
    2026-12-05; the listing is built, `Db::due_tenants`; the worker switches to it in W1 F1): one statement per poll returning tenant ids and counts, whatever the tenant count. Ready
    jobs are found by a loose index scan over the tenant-led partial index `zn_job (tenant_id, run_at)
    WHERE state = 'ready'`, resumed round robin, so one tenant's backlog of a million due jobs never hides
    another tenant's; expired leases are walked the same way over `zn_job (tenant_id, lease_until) WHERE
    state = 'running'`; due schedules are read over `zn_job_schedule (next_at)`, one of the two indexes not
    led by `tenant_id` (7.1). Each of the three halves goes round robin by tenant with its own resume
    marker (lead, 2026-12-08, after the review of #49: a held tenant must never fill a page, and one half
    must never hold back another). Reason: a walk of every tenant each poll is O(tenants) and a
    `run_at`-ordered listing would read one tenant's whole backlog first.
  - *Leases* (built in F1: the statement, and `jobs-0002-lease`'s `zn_job__kind_ready__ix (tenant_id, kind, run_at, id) WHERE state = 'ready'`; the running index comes with `sql-0001-across`) read two index-ordered branches (ready by `(tenant_id, kind, run_at, id)`, expired running by
    `(tenant_id, lease_until)`, both partial indexes) instead of one `OR` that sorts the whole due set; the
    busy check is one `LATERAL ... LIMIT 1` probe per kind, ordered as the ready index. Reason: with a
    backlog of a million ready rows every lease, every lane and every tick read and sorted all of them.
    Not `EXISTS ... OR EXISTS`: with one kind in the table the planner takes `kind = k.kind` to match
    every row and scans the table for the first match, 13,336 buffers for a kind with no job. Gate
    (`crates/zn-sql/tests/queue_plans.rs`, 1,000,000 ready jobs of one kind in one tenant): a lease of
    another kind and the busy check read under 100 buffers each; a lease of the backlog kind reads
    under 100 plus 25 per job it takes (its row and the new row version's index entries).
  - *Round trips* (rule 17, `crates/zn-jobs/tests/budget.rs`): a visit with no job sends 9
    statements in 6 round trips (the tick's transaction with its lock, schedules and deferrals, 5 in
    4; then the lease's transaction, 4 in 2: its `BEGIN` with the tenant and the one lease statement
    in one round trip through `Db::open`, then the commit, which runs to its answer); each job adds 5
    statements in 3 round trips (its own transaction: the opening with the tenant, the handler's
    statement, then the completion and the commit together through `Tx::finish`). Before MR-5
    (2026-12-17) a visit was 10 in 8 (11 in 8 with effect kinds) and a job 5 in 4: the burial and each
    lease were statements of their own, and the plain and effect leases, pipelined with `try_join!`,
    took a round trip more whenever the second was sent after the first answer (the budget test
    failed 4 runs in 50 under load in the 2026-12-16 review). A failed job's release (retry or bury)
    and an effect job's put-back are one `Db::write`: `BEGIN`, the release and `COMMIT`, 4 statements
    in 1 round trip (4 in 3 before; a visit with one failed job 17 in 10, `budget.rs`). Folding the lease's `COMMIT` into the same round trip
    (`Db::write`) would cost the bound's guarantee: a visit bound that fires after the `COMMIT` went
    out could leave leased rows unspawned until their lease ends, so the commit stays its own round
    trip, sent only after the lease answered. Jobs of one visit run side by side, so their round trips overlap: a visit with
    two jobs kept in step waits exactly as often as with one (19 statements in 9 round trips; the
    test runs on one thread with a handler that gates both jobs after their `BEGIN` and their write,
    so the count does not hang on the order the database answers in, and a worker that ran them one
    after another would never pass the first gate; before MR-5 it asserted "no more than one job"
    on a pool of threads and failed 1 run in 20 under load). A tick sends the same count for one schedule as for
    fifty: 6 statements in 5 round trips for new schedules (BEGIN with the tenant and the lock wait,
    the tick lock, the states, the new states, COMMIT) and 8 in 7 for due ones (also the busy kinds
    and the firings).
  - *Finished jobs* move, in their completing statement, to `zn_job_log`, range-partitioned by
    `finished_at` with partitions created ahead automatically (owner, 2026-12-05, Q2), and retention drops
    partitions instead of deleting rows; idempotency keys that must outlive the hot row live in
    `zn_job_key (tenant_id, key, expires_at)`. Reason: the hot table then holds only work in flight, and
    retention costs no WAL, bloat or vacuum.
  - *Firings are spread* (built in F1, 2026-12-06): a per-tenant firing runs at the cron time plus an
    offset below the spread, a sixth of the cron's interval and at most `ZN_JOBS_SPREAD_MAX_MS` (1 h by
    default, at most a day, `ZN-J719`; 0 fires at the exact time): 10 minutes for hourly, an hour for
    daily. The offset is a Weyl sequence over the tenant id shifted by a hash of the schedule's name
    (`zn_jobs::offset`), so the same tenant always fires at the same moment and 10,000 consecutive
    tenants put at most the even share plus two into any second (19 for 10,000 tenants over 600 s,
    tested). Plus one is not reachable: a Weyl sequence has a discrepancy that grows with the log of
    the count, and an offset that a tenant always keeps cannot depend on the other tenants (owner,
    2026-12-06: plus two accepted). A declared `spread` on module schedules is a later manifest contract.
    The tick lock keys the tenant on 64 bits (built). A cross-tenant sweep (deleting
    across tenants) is not covered by the owner's answer and stays open.
  - *Payload versions* (audit 3 H6): a kind whose payload shape changes gets a new version a worker checks
    before leasing, so release N-1 never buries release N's jobs during a rolling deploy (owner: F1 and the
    effect-job brief).
- **Effect jobs** (mail M0-C1, 2026-12-12; mail design 2.6, contract C1 for mail, webhooks and AI
  effects). A job whose work is an external effect (an SMTP conversation, a webhook call, an AI
  request) never holds a transaction or a connection while the effect happens, so it is a second
  handler shape, `zn_jobs::EffectHandler`, in three phases: **claim** in its own short
  transaction, committed before anything is performed (the handler marks the units it takes with
  its own claim token and returns them); **perform** with no transaction open, starting no new
  unit after its soft deadline (the hard deadline less the margin) and pushing each finished
  unit's outcome into an `OutcomeSink` at once; at the hard deadline (the lease's end less the
  margin, as for every job), at shutdown's cut, or on a panic the perform is dropped or caught;
  **record** always runs, in a fresh transaction, with whatever outcomes were gathered, even after
  the lease was lost: the handler writes them guarded by its claim tokens, then the worker
  finishes the job guarded by the lease token. A lost lease skips the job's row and keeps the
  outcomes the claim tokens still guard (another run that re-claimed the units owns them). The
  handler's types are its own (`type Claim`, `type Outcome`); `Handlers` stores a crate-private
  erased object built by a blanket impl, so no downcast exists. Record gets the claim and the
  outcomes by reference, so a failed or panicking record transaction is tried again (a panic is
  caught like a perform's): at most 3 tries (`RECORD_TRIES`) with full-jitter backoff from 100 ms,
  each bounded by the visit bound, its wait for a writer slot included; then `ZN-J714` (logged
  with the count) and the job is left to its lease. **Delivery is at least once, never exactly
  once:** a crash between perform and record, or a record that failed three times, runs the units
  again on the next lease (counted as an attempt) while the job has attempts left. On its last
  attempt the lease's end buries it (`ZN-J704`, as for every job: attempts stay bounded, so a
  perform that crashes the process every time cannot run forever) and the units it claimed stay
  the handler's, under its claim token: the handler's own claim expiry (mail's `claim_until`) lets
  a later claim take them again (review of #58; tested: a failed record on the last attempt
  leaves the units claimed and not done). Every unit has a stable effect key
  (`EffectKeys::key(unit)`: tenant, job id and the unit's own identity, its row id or its index in
  the job's full unit list fixed at enqueue, never its position in a claim, which after partial
  progress would hand a later unit an earlier unit's key; review of #58), which the handler passes
  to the receiver's own deduplication (an idempotency header, a fixed Message-ID), so a re-run
  never acts twice where the receiver deduplicates (lead, 2026-12-12; tested: a re-run after
  `ZN-J714`, after a crash and after partial progress hands each unit its own key, and a re-sent
  unit the same key).
  `Finish::Done` completes the job; `Finish::Later(wait)` puts it back `ready` `wait` after the
  record transaction's now (the database clock, no skew) and gives back the attempt its lease took
  (`zn_sql::queue::later`: `attempts - 1`), so a rate limit, an open breaker or deferred units wait
  without spending the five attempts (tested: five waits then a success, one attempt). A wait is
  at least a second (`MIN_LATER`: a shorter one, zero included, is raised to it, so a handler that
  waits without progress never spins on its effect slot; tested) and at most a week (`MAX_LATER`);
  a longer one is a handler bug, `ZN-J713`, and the outcomes are kept while the job is buried in
  the same transaction; the handler's own give-up time bounds how often it waits. **Slots:** a perform holds only an effect slot (`zn_fair`, `ZN_JOBS_EFFECTS` 64, 1 to
  4,096, a share per tenant `ZN_JOBS_EFFECTS_PER_TENANT`, a quarter of them by default, so one
  tenant's campaign never takes every slot; `ZN-J715`; `Worker::effects` for rule 20); the claim
  and the record each hold one writer slot only for their transaction, so writer slots stay the
  worker's guard of its connections, and each pays its tenant's owed tick on that slot before
  giving it back (as a plain job's end does, "Overdue rows are bounded"). The claim waits at most
  the visit bound for its writer slot (and at most until its deadline for a connection); one that
  gets neither never started, so the job is put back `ready` after a jittered 1 to 2 s with the
  attempt its lease took given back (`zn_sql::queue::later`, review of #58: a tenant whose
  writers are busy must not burn its effect jobs' attempts; tested). A claim whose own handler
  runs to the deadline is retried and counted, like any job that does. A visit takes the tenant's
  free effect slots after its tick, as many as its ready jobs plus the jobs the tick enqueued (at
  most its share), and leases effect kinds in the same lease statement as the plain kinds, a
  candidate set of their own limited by them (MR-5, 2026-12-17; until then a second lease statement
  pipelined with the plain one, which took a round trip more under load whenever the second went out
  after the first answer: the flaky budget test). The two sets are disjoint by contract (a kind is plain or an effect; `Ask` documents it and a
  debug build asserts it); the statement still leaves out of the effect set a job the plain set took.
  The plan gate (`crates/zn-sql/tests/queue_plans.rs`) measures the combined statement with the
  backlog kind in either set. At shutdown, effect performs still
  running after the grace are told to stop and record what finished; only those still recording
  after `(RECORD_TRIES + 1) x` the visit bound are cut and released like plain jobs.
  **Round trips** (rule 17, `tests/budget.rs`, the test effect kind): a visit leasing one effect
  job, its claim (BEGIN with the tenant and the opening, the handler's select and update, COMMIT),
  its perform (none) and its record (BEGIN, the handler's update, then the completion and COMMIT
  together through `Tx::finish`) send the same count for 1 unit and for 100: 19 statements in 13
  round trips (the visit 9 in 6 as an idle one; the claim 5 in 4; the record 5 in 3; MR-5, 20 in 16
  before). An idle visit of a worker with both plain and effect kinds holding effect slots is the
  same 9 in 6 (one lease statement). A caller-carrying job's reload adds 1 statement in 1 round trip (the user
  row, its companies and its roles in one joined statement since SV-2; `zn-server` `tests/jobs.rs`).
  The record's finish is an `Item::Fixed` (`zn_sql::queue::release_item`) sent with its `COMMIT`; it
  is not guarded, since a lost lease must still commit the outcomes the claim tokens guard. The
  claim's own statements are the handler's, so it keeps its separate `COMMIT`.
  **Caller-carrying framework kinds:** a `zn.*` kind registered with `Handlers::with_caller` or
  `with_caller_effect` runs as the user who caused it (`run_as_user`), not as the framework. Only the
  host enqueues one (`zn_jobs::enqueue_caller`; the serving process's `zn_server::jobs::enqueue_for`);
  the module path (`enqueue`) refuses a `zn.*` kind run as a user with `ZN-J716`, and a registered
  caller kind run as anything but a user is buried (`ZN-J707`). When it runs, the worker loads the
  user again through the host's reader (`Callers`, in the server the sign-in path's principal
  reader, bounded by the visit bound) before the handler; one who can no longer act is buried with
  `ZN-J717` (never retried), and the handler reads the loaded principal back with
  `job.caller::<Principal>()`, so it is read once. Registering caller kinds without a reader, or a
  caller kind outside `zn.*`, is `ZN-J713` at start. **Admission:** a held or suspended tenant
  (`Admit::FrameworkOnly`) runs no effect kind and no caller-carrying kind, only the framework's
  plain work (rule 19; tested). Logs carry codes and counts only, never outcome text (audit2 F5;
  tested with a canary in every outcome).
- **External calls in a business flow** (D3, owner, 2026-12-15: every recommended answer of the design
  taken; the design is kept in the private notes; this contract is recorded before anything of it is
  built; three rounds of review (rev14) on the contract pull request tightened it, each choice below
  with its reason). The module side is section 4 "Call definitions".
  - *The rule.* No outbound call runs inside a database transaction or while a row lock is held.
    Reason: the database's backstops (`ZN_DB_TRANSACTION_TIMEOUT_MS` 12 s, `ZN_DB_IDLE_IN_TRANSACTION_MS`
    15 s) end such a transaction only after the call went out (egress allows 60 s), the worst outcome:
    the other side acted and our write is lost. A flow that needs the outside world has one of two
    shapes:
    - **Fire after commit.** The business step commits and queues the call; an effect job makes it and
      writes the outcome back.
    - **Reserve then confirm.** The step commits a waiting state (the reservation: `authorizing`, what
      the call commits to, a `reserved_until`) and queues the call; the job's record transaction
      confirms or releases it. The committed state field is the lock, a logical lock in a row, never a
      database lock: the next actions are guarded by `when` on it, the call sends only the values pinned
      when it was queued (*Pinned values*, below), a schedule releases reservations whose time passed,
      and an answer that arrives after the release is compensated by another call (`reply` sees the
      state is no longer waiting and queues the undo; section 12 "Saga pattern"). Nothing holds a lock
      across the call: the reserve transaction commits before the job can be leased, the claim commits
      before perform starts, perform holds only an effect slot, and record takes its row locks inside
      its own short transaction, in id order.
  - *Jobs and units.* One job per action and call definition: the `call` ops of one action naming the
    same definition become one job whose units are their records (one unit with `records: "one"`), so
    an action over 100 records pays one enqueue, one claim and one record, not 100 (rule 17). Each unit
    has its row in `zn_call` (below). Attempts and the next try belong to the job (`zn_job`), never
    copied per unit. Mixed outcomes in one perform: units that ended (`done`, `answered`, `failed`,
    `unknown`) are recorded as ended; units told to wait (429, 503 with `Retry-After`, egress busy) go back
    to `queued`; units with a transient failure (below) go back to `queued` too. The job then finishes:
    every unit ended, `Finish::Done`; some unit had a transient failure, `Finish::Retry(floor)` with the
    longest wait a unit was told as its floor; only waits, `Finish::Later(the shortest wait)`, no attempt
    spent. `Finish::Retry(floor)` is an addition to the effect-job contract (`Finish` has only `Done` and
    `Later`, and `Failure::Retry` takes no floor): the attempt is spent and the job is `ready` again after
    the queue's backoff or the floor, whichever is later, on the database clock; a floor above a week
    (`MAX_LATER`) is a handler bug, `ZN-J713`, like a long `Later`; on the last attempt the job is `dead`
    like any failure. Tested: a floor of 10 minutes over a 30 s backoff runs no earlier than 10 minutes and
    spends one attempt; a floor above a week is `ZN-J713`. A later claim takes only `queued` units and units
    left `sending` whose `claim_until` has passed (mail's rule, so it never races a perform still running;
    the unknown rule below), never an ended one, so a unit that succeeded is never sent again.
  - *How it runs.* The framework effect kind `zn.call`, caller-carrying (`with_caller_effect`), or
    `zn.call_as` for a definition with `runAs` (below). An action queues a declared call with
    `ctx.after.call`, an op `call` in its write set; the server re-checks it (the host checks of section
    4) and enqueues the job and its `zn_call` rows in one fixed statement (`zn_sql::queue`, a CTE: the
    job insert, then the unit rows from arrays with their pinned values' hash, the same text for 1 unit
    and 1,000) in the action's own transaction, after its writes; a rolled-back action calls nothing.
    **Claim** (short transaction): reads the units' records, every value of `reads` and `to`, composed
    into the handler's select, hashes them the same way; the same select also returns, unhashed, the
    fields `waiting` names and the `writes` fields, carried per unit in the handler's `Claim` type for
    the write-back's check (rev14c: the columns ride in the one select, so the count is unchanged);
    and in the update that marks the units
    `sending` (claim token, `claim_until`) ends every unit whose record is gone or whose hash differs
    (*Pinned values*); a record that no longer matches the call's `waiting` (released by hand or by the
    expiry schedule) ends `failed` "no longer waiting". That update is fenced by `HELD` on the job row
    (same lease token, still running), which it locks `FOR SHARE` inside the same statement (0
    statements more; rev14h): a claim racing a bury of its job either commits first, and the bury,
    which waits for or skips the locked row, buries the job only after it, so the hook sees its
    `sending` units and enqueues the settle job, or finds the job no longer held and marks nothing.
    Tested: a claim committing while a bury of its job waits leaves its units to the settle job.
    **Perform** (no transaction, no connection, one
    effect slot): the definition's `request` function builds the bodies in the sandbox from the values
    the claim read, so a body is exactly what was hashed; egress sends them, and `reply` (an answer) or
    `failed` (a permanent refusal, or attempts or `expires_s` used up) turns each outcome into a write
    set limited to the definition's `writes`. Sandbox calls are batched per job: each function is
    written per record, and the generated glue's batch entry loops over the units in one sandbox call
    (as for every section): `request` once for the claimed units, `reply` and `failed` once each over
    the answers gathered when sending ends (all units sent, or the soft deadline); units not yet sent at
    the soft deadline are reported "not sent" and go back to `queued`; the outcomes then go into the
    `OutcomeSink`. **Record** (fresh short transaction): applies the write sets (*Write-back*, below),
    writes each unit's state, adds the timeline lines, enqueues any compensating call a `reply` queued,
    and finishes the job.
    **A compensating call** (rev14c) runs as the parent job's principal: its `zn_call` rows and job
    inherit `queued_by` and `run_as`, so a compensation of a `runAs` call is a `zn.call_as` job of the
    same role for the same user, and one of a caller call is a `zn.call` job reloading the same user.
    `zn check` refuses a definition whose `calls` lists one with another `runAs`, another model, or
    `reads` and `to` paths crossing a model its own paths do not cross (`ZN-E313`), and a compensation
    is queued for the unit's own record only (the SDK and the host refuse another record). So the
    inherited principal is always the one the compensation declares, and the check made when the parent
    was queued (under `runAs`, the user's read of every model the paths cross) covers the compensation
    too, even when the user is deactivated meanwhile. Its enqueue is the same fixed statement as an
    action's, run inside the record transaction, with its pinned values read and hashed under the
    parent principal's scope (the reloaded user, or the role with the user's company set), and section
    4's host checks apply as for an action: the call is in the parent definition's `calls`, the record
    is readable by that principal, and the principal holds one of the call's roles (under `runAs`, the
    role itself). A refused compensation queues nothing; the parent unit keeps its outcome, records the
    refusal's code as its last error and puts a "compensation refused" line on the timeline, so a
    person sees it. A compensation of a caller call reloads that user when it runs (rev14d): if they
    were deactivated meanwhile, `ZN-J717` buries the job like any caller-carrying job, so the
    compensation never runs (a void is never sent and the money stays reserved at the provider). The
    bury is not silent, and it never states an outcome it does not know (rev14g). For the call kinds
    it ends `failed`, with the bury's code (`ZN-J717` here), only the job's units still `queued`,
    which no run has sent, and puts "<call label> could not run: <user> can no longer act" (for
    `ZN-J717`; "<call label> could not run" with the code otherwise) on each one's record timeline, so
    a person sees the record still waiting and acts. A unit left `sending` (by an earlier attempt
    whose record failed, or a perform the last attempt's hard deadline dropped) may already have
    reached the receiver, so it never ends `failed`, which would invite a person to do the work
    twice: it stays `sending` under its claim token, with the handler (section 2.3 "Effect jobs", as
    after `ZN-J704`), and its record gets the line "<call label> may have been sent: check with the
    receiver before trying again" at once (rev14h). A buried job has no later claim, so the hook
    also enqueues, only when such a unit exists, one job of the framework kind `zn.call_settle`
    (plain, run as the framework, so neither `ZN-J717` nor `ZN-J707` can bury it; its payload the
    buried job's id, its queue key derived from it, `ON CONFLICT DO NOTHING`), due at the latest
    `claim_until` among those units. It ends every unit of that job still `sending` whose
    `claim_until` has passed `unknown` with the bury's code, in one plain job's transaction (1
    statement beyond the plain job's own): the state *Unknown outcome* gives a `dedupe: "none"` unit,
    since no run of the job is left to send a lookup or a resend, and the module's "try again" queues
    it again under the same receiver key. Its attempts are the queue's (5, with its backoff); a settle
    job buried after them (`ZN-J704`, as for every job) is logged with `ZN-J725` and its id by the
    lease transaction's bury, which returns the `zn.call_settle` rows it buried (0 statements more),
    and its units stay `sending` with the line above already on their records, telling a person to
    check at the receiver.
    A call unit's `claim_until` is its job's lease end plus `(RECORD_TRIES + 1)` visit bounds, the
    worker's own cut of a record step. Settle and a late record step are kept apart by a fence, not by
    timing (rev14h): every record write, paged or not, matches a unit only while its `zn_call` row is
    `sending` with this claim token and `claim_until > statement_timestamp()` (the statement's own
    time; `now()` would be the BEGIN's), and the statement that writes a group (or the whole set)
    first locks those `zn_call` rows in a CTE (`SELECT ... FOR UPDATE`, inside that one statement: 0
    statements more), as settle's update locks them. Whichever commits first wins, and the other finds
    the rows no longer `sending` and writes nothing, so a late record write never puts a second
    outcome over `unknown`.
    The hook is an addition to the effect-job contract, like `Finish::Retry(floor)` (rev14e): a new
    `EffectHandler::buried(jobs, tx)` with a default that does nothing, called once per effect kind
    with all the jobs of that kind buried and each one's code, before the burying transaction
    commits: for `ZN-J717` and `ZN-J707` the transaction that buries that one job, and for expired
    last attempts a transaction of its own, never the lease's (rev14h). The lease transaction's bury
    takes only the worker's plain kinds and reports, in the same statement, whether an expired effect
    job waits; only then does the visit, after the lease transaction commits, run the effect bury:
    BEGIN with the tenant (2 statements in 1 round trip); the bury of expired effect jobs in
    `(lease_until, id)` order, keyset-bounded so that the units of the jobs it takes sum to at most
    `ZN_LOCK_CAP` (each job's unit count rides in its payload, set at enqueue, 1 for a kind without
    units; the first job is always taken, and a call job never has more units than `ZN_LOCK_CAP`),
    returning them (1 in 1); the hooks (2 statements per call kind with jobs in the batch, all
    pipelined in 1 round trip); COMMIT (1 in 1). That is 6 statements in 4 round trips with one call
    kind in the batch, 8 in 4 with both, 4 in 3 with none, whatever the number of jobs; the jobs past
    the bound wait for the next visit. After the lease rather than before, so that no visit pays a
    probe: the jobs it buries have used their attempts and cannot be leased anyway. So a hook never
    holds or rolls back the lease, and its work per visit is bounded. The call kinds' hook is 2
    set-based statements (no statement per job, rule 17): the update of the `queued` units with the
    settle jobs' enqueue composed in (a CTE), and the timeline insert. Both are written so that no data
    can refuse them: the update sets only the state and a code of the registry's, the enqueue skips a
    key already taken, and the timeline insert is an `INSERT ... SELECT` from the units the update
    ended and the jobs' `sending` units, joined to the records that still exist (a deleted record gets
    no line, never a foreign key error), each line holding the call id, the code and the user id,
    rendered when read, never a text a length or check constraint could refuse. A transient error
    (SQLSTATE classes 08, 40, 53 and 57, and `55P03`) rolls the effect bury back and it is tried
    again, at most `RECORD_TRIES` times with full-jitter backoff from 100 ms, each try within the
    visit bound. After the last try, after a try past the visit bound, or on any other SQLSTATE (a
    framework bug), the worker buries the same batch without the hooks in a fresh transaction and logs
    `ZN-J724` with the kind, the SQLSTATE (or the timeout) and the jobs' ids (counted per kind for rule
    20); their units keep their states. If that bury fails too, the batch waits for the next visit;
    the lease is never affected. Tests: an expired last attempt with one `sending` unit and one
    `queued` unit ends the `queued` one `failed` with its line and leaves the `sending` one `sending`
    with its line; the settle job, run once its `claim_until` passed, ends it `unknown`, and the
    receiver stub counts no request more; a buried call job whose record was deleted meanwhile buries
    with no line for it; a hook forced to fail with `23514` still buries the job, once, and logs
    `ZN-J724`; a `40P01` in the hook is tried again and buries with the hook; a buried settle job logs
    `ZN-J725`. At the limit: expired call jobs of 5,000, 5,000 and 1 units are buried by two visits,
    the first taking the two jobs of 5,000 (10,000 units) in 6 statements in 4 round trips, the
    second the last one; a hook that times out on every try takes the `ZN-J724` path after
    `RECORD_TRIES` tries, and the same visit's lease still leases a ready job. The fence: a first
    record page held before its group statement until past `claim_until`, while the job is buried and
    its settle job runs, writes 0 rows, the units stay `unknown` and the receiver stub counts no
    request more. A compensation that
    must finish when its user is deactivated (a void that releases money) is therefore declared with
    `runAs`, which `ZN-E313` then requires of its parent too; the recipe says so, and the payment example
    does it.
  - *Pinned values* (rev14, third review: one mechanism instead of rules around a freeze). The body may
    only ever carry what the caller could read when the call was queued, and the same receiver key must
    always mean the same body. So at enqueue, as the caller, the enqueue reads every value the body will
    be built from: each `reads` path and the `to` path, refs, `children` and `ref_many` rows (as lists
    ordered by id, of the fields the path names), stored computes and formulas included (a formula
    inlined as every statement inlines it). A compute that logic runs on read (a `get` with no column)
    has no SQL form, so it cannot be hashed in a statement: `zn check` refuses a `reads` or `to` path
    that ends in or crosses one (`ZN-E311`, rev14c), as a formula may not read one (`ZN-E230`). It
    stores a SHA-256 of them in the unit's `zn_call` row: each value as `jsonb` text, length-prefixed,
    in `reads` order then `to`. One expression, rendered by `zn-sql` from the call's paths, computes the
    hash in SQL at enqueue and at claim, so both sides produce the same bytes by construction; it names
    every rendering itself and depends on no session setting: `decimal` and `money` as their text at
    the field's stored scale (`1.50` stays `1.50`), timestamps converted to UTC in the expression
    (`AT TIME ZONE 'UTC'`, never the session's time zone) as ISO 8601 with microseconds, dates as ISO
    dates, booleans `true` and `false`, enums their keys, ids integers, text a JSON string, a null and
    any value reached through a null ref JSON `null`, and an empty `children` or `ref_many` list `[]`.
    Tests: a `get` compute in a path is `ZN-E311` and a stored compute or a formula is accepted (a
    `zn check` fixture); the hash is equal under two session time zones and two `DateStyle`s, and for
    `1.5` and `1.50` in a scale-2 field. At the
    claim, as the job's principal (the caller reloaded, or the role with the caller's company set), the
    same read is hashed and compared before anything is sent: a different hash ends the unit `failed`
    "changed", a missing or deleted record `failed` "gone"; both are permanent, put a line on the
    timeline, and the user can queue the call again (with a new `key` when the values changed). This
    covers every writer, whoever it is: an edit of the record, a repointed ref, a child added, edited or
    deleted, a recompute that changes a total, a ref cleared by the database (`set_null` on a delete),
    a record moved out of `waiting`, changed and moved back, and a role that sees a child the caller
    could not see (its read differs from the caller's). A write that leaves every value as it was (a
    no-op, or a recompute to the same total) changes nothing and the call is sent. Writes from an owner
    connection (the install executor's backfill, `zn maintain`) pass no access check, but a value they
    change changes the hash like any other. `waiting` stays as the state the call needs, never an
    access control.
    - For calls run as the caller too (decided): the hash costs no statement (below), keeps the body
      equal to what the action saw (a call does not send an invoice edited after posting), and makes
      `dedupe` honest, since a resend under one receiver key always carries one body. The cost: an edit
      after queueing fails the call "changed" instead of sending the new values; the module queues it
      again, which is what a business call wants.
    - A unit re-claimed after an unknown outcome whose hash now differs may have landed with the old
      values, so it is never resent with the new ones: with `lookup`, the lookup runs (it carries no
      body) and a landed answer is applied, a not-landed one ends `failed` "changed"; with `header` or
      `"none"` it becomes `unknown`.
    - Tests, against a receiver stub that counts requests, each ending `failed` with 0 requests: repoint
      a ref, edit, add and delete a child, a recompute changing a total, a `set_null` clear by deleting
      the referenced record, move out of `waiting`, repoint and move back, delete the record (`gone`), a
      role that reads a child the caller could not. And: a no-op write still sends; a re-claimed unit
      with a changed hash under `header` becomes `unknown`.
  - *Write-back* (rev14, third review). One update per model over all the definition's `writes`, so 1
    unit and 100 send the same: per unit and field a keep flag, `CASE WHEN keep THEN f ELSE v END`, so a
    field a reply leaves out keeps its value in the same single statement. The conflict check covers
    only what `reply` depended on: the fields `waiting` names and the `writes` fields, compared with the
    values the claim read, never the whole row's `version`. Reason: the claim's version may be minutes
    old, and an unrelated write meanwhile (a comment, the expiry schedule touching another field) would
    otherwise fail the record step, use up `RECORD_TRIES` on a busy row, give `ZN-J714` and push a call
    that landed down the unknown path. `version` is still bumped. A `reads` value edited after the
    claim is not seen by the write-back, as intended: the body was built from the pinned values the
    caller saw, so the answer belongs to them, and a later edit is the user's own next change, not a
    conflict with `reply`. Values are checked like any write (a text too long is refused, never cut).
    The principal's right to write is proven twice (rev14c, rev14d): `zn check` refuses a call unless
    every one of its `roles` (with the roles they imply) may update the model and every `writes` field,
    or under `runAs` the role may (`ZN-E312`); and for `zn.call` the claim checks the reloaded user's
    role set against the call's `roles` (*Who it runs as*), and the write-back runs with that checked
    role set. So a model or field refusal cannot happen after the call landed. What is left at run
    time has three sources: a value refused by its checks before any statement is sent (a text too
    long); a row the principal's record rules no longer let it update (found by the conflict path's
    re-read below, counted there); and a refusal by the database itself, a constraint violation of
    SQLSTATE class 23 (a unique index on a `writes` field, `409 ZN-H416`; a check; a foreign key; not
    null), which aborts the one update for every unit in it. The planner creates every constraint
    immediate (none `DEFERRABLE`), so such a refusal comes from the statement, never from `COMMIT`.
    It is isolated by halving (rev14d, paged in rev14e), so one unit's duplicate value never stalls the
    others: the record transaction rolls back, and the units are written again in groups, each group
    under its own savepoint (`SAVEPOINT`, the same one update over the group's units, `RELEASE`: 3
    statements pipelined in 1 round trip). A refused group is rolled back to its savepoint (1
    statement, 1 round trip) and its two halves (in unit id order, the first half the larger) are tried
    in turn, until a refused group is one unit: that unit is refused. A job of one unit needs no group
    (its unit is the refused one). With r refused units among n, at most min(2r times the ceiling of
    log2 n, 2n - 2) groups for n up to `ZN_CALL_PAGE_UNITS` (B, *Pages*), and above it min(2 times the
    ceiling of n / B plus 2r times the ceiling of log2 B, 2n - 2), the groups above B being split
    untried: few refusals cost a logarithm each, and when most units are refused (every
    reply writes the same deleted ref, or the same unique constant) the bound is the full split tree,
    2n - 2 groups of at most 4 statements each, about 8n statements.
    - *Pages.* So that this bound never becomes one long transaction (at n = `ZN_LOCK_CAP`, 10,000,
      the full tree is some 40,000 round trips, past `ZN_DB_TRANSACTION_TIMEOUT_MS`), the halving runs
      in committed pages, and the tree is walked once across them (rev14g). The groups still to try
      are one list in unit id order, starting with the root's two halves (the first transaction was
      the root, so a one-unit job has no group; rev14h): a refused group is replaced by its two
      halves, a passed one leaves the list, and a group above `ZN_CALL_PAGE_UNITS` units (B: default
      1,000, 1 to `ZN_LOCK_CAP`, refused at start outside that with `ZN-H430`) is replaced by its
      halves before it is tried, which tries no group the tree does not have. The record step carries
      the list from page to page: `record` may return `Finish::Page(pages)`, where `pages` is the
      handler's own type (`type Pages`, beside `type Claim` and `type Outcome`) holding that list, and
      the worker commits that transaction with the lease extension and calls `record` again in a fresh
      one with the claim, the outcomes and `Option<&Pages>`, all by reference (`None` on the first
      call; rev14h). So the groups over all pages are the ones the bound above counts, at most 2n -
      2, and since every page tries at least one group (its first is opened whatever the clock says, so
      a BEGIN and a first statement already past the window still take one group to its end), the pages
      are at most that many groups. A page opens no further group once a quarter of the visit bound
      (`ZN_JOBS_VISIT_MS`, 2.5 s at the default 10 s) has passed since its BEGIN, or once the next
      group would take the units it resolved past B (rev14h), so its closing `zn_call` update and
      timeline insert cover at most B units and fit the statement bound as its groups do; every
      statement in it runs under a statement bound of a sixteenth of the visit bound (625 ms at the
      default, at least 1 ms), set by the page's `Opening` in the BEGIN text (section 8 "Limits per
      lane": no statement more). After the window a page sends at most 6 statements that can take time
      (its last group's update and the rollback to its savepoint, then the `zn_call` state update, the
      timeline insert, the lease extension and COMMIT; SAVEPOINT and RELEASE do no work), so it ends
      within a quarter plus six sixteenths of the visit bound (6.25 s at the default), for every visit
      bound since both parts scale with it, and the rest of the bound covers round-trip latency. Chosen
      over a start-time refusal (a quarter of the visit bound plus the job writers' statement bound
      kept under the visit bound), which the defaults themselves fail (2.5 s plus 30 s) and which would
      let one group run as long as the lane allows. A group of more than one unit cancelled by that
      bound (`57014`) is rolled back to its savepoint and replaced by its halves like a refused one: no
      unit is refused for it, and the tree, so the bound, is the same; a one-unit group cancelled by it
      fails the page (below). Each page writes the write-backs of the groups that passed, their units'
      `zn_call` rows (`done`) and the refused singletons' (`answered`), and their timeline lines, then
      commits; each write is fenced as every record write is (the claim token, `sending` and
      `claim_until`, the `zn_call` rows locked first; *A compensating call*), so a row already written
      is skipped, nothing is written twice and nothing landed is lost to a later abort. The units not
      yet resolved stay `sending` with their answers in the record step's memory. The lease extension,
      in place of the job's completion, is one statement fenced by the lease token as the completion is
      (`HELD` in `zn_sql::queue`: same token, still running): it moves the job's `lease_until` to the
      later of itself and one visit bound past now and, in a CTE only when that row matched, the
      unresolved units' `claim_until` to the new lease end plus `(RECORD_TRIES + 1)` visit bounds (a
      call unit's `claim_until` is always set so, at the claim too). Since a page lasts under a visit
      bound, a lease that one page extended never lapses before the next page commits, so no visit
      re-leases or buries a job whose record step is making progress, and the worker's cut after
      `(RECORD_TRIES + 1)` visit bounds counts from the last page. An extension that matches no row
      means the lease was lost before this page (another run leased the job, or it was buried): the
      page still commits the groups it wrote, guarded by the claim token as every record write after a
      lost lease is (section 2.3 "Effect jobs"), extends nothing, and the record step ends; the units
      left stay `sending` for their `claim_until` and the unknown path (the settle job, when the job
      was buried). Not a rollback, as rev14g suggested: the groups that passed hold answers whose 2xx
      landed, which the claim token already fences, and rolling them back would send those calls down
      the unknown path for nothing. A crash between pages leaves only the unresolved units `sending`,
      the unknown path as for a crash between perform and record today.
    - *Only class 23 is a refusal* (rev14e). Any other error in a page (a deadlock `40P01`, a lock
      not available `55P03`, a `57014` other than a group of more than one unit cut by the page's own
      bound, a lost connection) aborts the current page as a failed record try: it counts against
      `RECORD_TRIES` with the queue's backoff, the pages already committed stay, and no unit ends
      `answered` for it. `record` is then called again with the `pages` of the last committed page
      (or `None` before the first), since the failed page's groups rolled back with it, so it resumes
      from the unresolved set exactly as the last commit left it, never from one whole group again
      (rev14g): the groups stay within the bound plus those of at most `RECORD_TRIES` failed pages,
      then `ZN-J714`.
    - *A group that updates fewer rows than it has units* (their `waiting` or `writes` values changed
      between the first transaction and this page; the update returns the ids it wrote) is no refusal:
      the missing units take the conflict path below (re-read, `reply` again, written by the next
      round), inside `RECORD_TRIES`. A halving inside a conflict round costs the same as any page, the
      counts under *Round trips* over that round's units, plus the round's re-read (1 statement in 1
      round trip) and its sandbox call.
    The halving does not count against `RECORD_TRIES`, so a constraint refusal never reaches
    `ZN-J714`, the unknown path or a resend.
    A refusal after a 2xx, of any of the three kinds, never runs `failed` (the call landed; `failed` is
    for calls that did not, and running it would write a false outcome): the unit ends in the state
    `answered`, never resent, with the refusal's code and a timeline line "answered, but the answer
    could not be written". No sandbox call more. The recipe offers a "try again" on an `answered` unit
    only for a call whose `dedupe` is `header` or `lookup`: the same `key` sends the same receiver key,
    so a receiver that deduplicates answers again, or the lookup finds the landed call, instead of
    acting twice; under `dedupe: "none"` a person checks with the receiver first. A refused write set
    from `failed` itself ends the unit `failed` with that code, isolated by the same halving. Tests: two
    units of one job whose answers set the same value of a unique `writes` field, and one whose answer
    duplicates another record's value, after their 2xx: each refused unit ends `answered` with
    `ZN-H416`, the others `done`, the receiver stub counts no request more, and no unit reaches
    `ZN-J714`; the same with a check and a foreign key refusal. At the limit (rev14e): a job of
    `ZN_LOCK_CAP` units whose answers all set the unique value an existing record already holds, so
    every unit is refused: every unit ends `answered`, the groups over all pages are exactly 2n - 2
    less the 14 above B split untried (two of 5,000, four of 2,500, eight of 1,250: 19,984 groups;
    rev14h) with 4 statements each, the pages at most that many and none closing more than B units,
    every page tries at least one group, no page lasts past a quarter plus six sixteenths of the visit
    bound, every lease extension matches its row (the lease never lapses), the receiver stub counts no
    request more and no unit reaches `ZN-J714` (rev14g). And: a page whose BEGIN and first statement
    are held past the window (an injected delay) still takes one group to its end, so the step
    finishes; a group of two cancelled by the page's bound is split and no unit ends `answered` for it;
    a page aborted by an injected `40P01` keeps the pages already committed, counts one record try,
    ends no unit `answered`, and the next page resumes from the carried list (the groups stay 19,984
    plus the aborted page's); a page whose lease token was changed underneath commits its groups,
    extends neither the lease nor any `claim_until`, and ends the step with the rest `sending`. A row
    that no longer matches is a conflict: the units that wrote commit, the conflicting ones are re-read
    (1 statement on a point reader, outside any transaction), `reply` runs again for them (1 sandbox
    call), and a second record transaction writes them, within `RECORD_TRIES` (3) rounds; then
    `ZN-J714`, the units stay `sending`, and the next claim treats them as an unknown outcome. The
    write-back is the one writer a module's `immutable_when` lets through (a posted invoice still
    receives its registration id), bound in the guard SQL, never a flag a writer can pass: the
    exception holds only for that unit's record, only for the definition's `writes` columns (the
    statement lists no other), and only while its `zn_call` row is `sending` with this record
    transaction's claim token and its `claim_until` has not passed (the `zn_call` rows the statement's
    CTE locked, inside the same guard; rev14h).
  - *Who it runs as.* By default the caller who queued it: `zn.call` is a caller-carrying kind, the user
    reloaded when it runs (`ZN-J717` when they can no longer act), like mail. After the reload the
    claim checks, in memory (0 statements), that the loaded role set, with the roles it implies, still
    holds one of the call's `roles` (rev14d; the enqueue checked it, but a role may have been taken away
    since): if not, every unit of the job ends `failed` with `ZN-J722`, nothing is sent and each record
    gets a timeline line; the job is done, not buried, since nothing about it can change by retrying.
    Tested (rule 19): a role removed from the user between queueing and the claim leaves the receiver
    stub at 0 requests, for a call and for a compensation. A definition may name a
    `runAs` role instead, for a flow that must finish even when the user is deactivated meanwhile (a
    registration with a public authority). That needs a third shape of `zn.*` kind, because a framework
    kind runs as the framework only and a caller-carrying kind run as anything but a user is buried
    (`ZN-J707`): **role-carrying**, registered with a new `Handlers::with_role_effect`. Its job row
    carries `run_as_role` (the definition's `runAs`, a role of the definition's own module); only the
    host enqueues one (the module path refuses a role-carrying `zn.*` kind, as it refuses a
    caller-carrying one with `ZN-J716`; a code from `ZN-J722`-`J729`), and the worker refuses a row of
    that kind without a role or with a role the registry does not hold (buried, the same range). It
    runs as `Caller::role` on its own `Ctx` constructor (below), like a schedule page on `Ctx::role_run`,
    with one difference: a schedule
    page passes every company of the tenant, while `zn.call_as` passes the **queuing caller's company
    set**, so the role never reaches a company the user could not. Where it is carried (rev14c): the
    job row holds only the user's id, a `for_user` column beside `run_as_role` (set by the host, null
    for every other kind), never the set itself, which has no size bound (section 7.1 "No cap on a
    user's companies"; rule 18, data never capped). The column comes with the framework migration
    `jobs-0003-call-user` (zn-jobs, section 5; rev14d): `ADD COLUMN for_user bigint`, nullable with no
    default (R0, metadata only), and `CHECK (for_user IS NULL OR run_as_role IS NOT NULL)` added `NOT
    VALID` (R0) and then validated (R1, a scan that blocks no writer; every existing row is null),
    built from a new typed variant of `zn_sql::ddl::Check` (which has only `MaxChars`, `OneOf` and
    `Octets` today; rule 14, no hand-written DDL; rev14e): `Check::NullUnless { column, requires }`,
    rendering `column IS NULL OR requires IS NOT NULL`, with its rendering test, so a `for_user`
    without a role can never be stored. No foreign key: the principal model is a module's
    table (as for `zn_credential`), and a user gone meanwhile is the claim's case below. Tests: the
    plan's ops and risk levels, a row with `for_user` and no `run_as_role` refused (`23514`), and the
    upgrade test from the previous release with data (a second run changes nothing). The role's
    context is a new third constructor,
    `Ctx::role_run_for(tenant, for_user, today)` (section 7.1 "The caller"), and it is sealed like the
    other two:
    - `$ctx user` stays null (no user acts; a condition on it matches nothing, as in every role run).
      The user's id sits in a separate private field, `for_user`, read by the compiler only for the
      company links, so no rule can mistake the role run for that user. `Ctx::companies_linked` is
      true whenever `for_user` is set, and the membership `EXISTS` keys on `for_user` then (on
      `user` otherwise, as today), so the role run never needs `user` to be set.
    - `$ctx companies` always compiles to that membership `EXISTS` on the user's company links, the
      form a caller above `ZN_COMPANIES_INLINE` already gets, one primary-key probe per row, composed
      into the claim's select (no statement more, the same text for 1 company and 100,000). The array
      is empty for this constructor and nothing reads it: every compile of `$ctx companies` takes the
      linked form (tested). A registry with no principal, so no company link table, fails closed: the
      compiler refuses `$ctx companies` for such a context, never binds an empty array, and the units
      end `failed` with `ZN-J723`, nothing sent.
    - `$ctx company`: there is none. A role run works in no company of its own, and the user's current
      company at queueing would need a second column and a membership check in every expression that
      names it to keep the rule that the current company is one of the companies, or a read at the
      claim that changes its budget. So a condition on `$ctx company` fails closed for this context,
      by exactly the rule a null `$ctx user` follows today, polarity-aware (rev14e; `filter.rs`
      `no_user(negated)`): every comparison with it (`=`, `!=`, `in`, `not_in`) compiles to false in
      an allowing filter, to true when an odd number of `not`s enclose it, so `not (company = $ctx
      company)` stays false and never opens a row, and in a denying filter (`immutable_when`,
      compiled by `denying_filter` with the polarity flipped at its root) it matches, so a locked row
      stays locked to the role. `Ctx::company()` changes shape from `i64` to `Option<i64>`: `Some`
      for `for_user` (always one of `companies`, as today), `None` for `role_run_for` and, since
      2026-12-19, for `role_run` too ("Role runs in every company"), and the compiler maps `None` to
      `no_user(negated)` as it does for `user()` (built with `role_run`).
      Tests: a rule `company = $ctx company` reads nothing, a rule `not (company = $ctx company)`
      reads nothing, and `denying_filter` over `immutable_when: company != $ctx company` compiles to
      true, so the row is refused, each under `role_run_for` (the write-back's own exception to
      `immutable_when` stays bound to its unit's record, its `writes` columns and its `sending` row,
      *Write-back*, and is not widened by this). A row a rule grants only through `$ctx company` is
      unreadable to the role, so the unit ends `failed` "gone" or "changed" with nothing sent, never a
      wider read. `zn check` warns
      when a `runAs` role's record rules on a model the call's paths cross name `$ctx company`
      (`ZN-E314`), since such a call can only fail.
    - The logic params follow the same shape (rev14g). When the write-back runs function defaults
      or logic constraints (section 2.1), the params the server builds for them (`records/apply.rs`
      `params`, which renders `company` from `Ctx::company()` today) carry `user: null`, `company:
      null` and `companies: []` under `role_run_for`: `company` renders `null` for `None`, never a
      stand-in id, and the empty array is the context's own (the user's set is read only through the
      membership `EXISTS`, never loaded, so it has no size to cap). A default or constraint written
      for a user therefore sees no company, as a rule on `$ctx company` does. Tested: a constraint
      that reads `company` under `role_run_for` gets `null`, and one that reads `companies` gets
      `[]`.
    So the set is the user's links as they are at the claim: a company removed from the user since
    queueing is out at once (the safe side), and the job row stays a fixed size. Deactivating a user
    removes no link. A user deleted meanwhile has no links: where the model's record rules need a
    company, the role reads no row and the unit ends `failed` "gone", nothing sent; on a model with no
    company rule the role still reads the record, the pinned values match, and the call is sent, as
    `runAs` intends for a user who left. Tests: a user with 5,001 companies queues a `runAs` call and
    it is sent; a company removed after queueing ends a unit on that company's record `failed` "gone";
    a rule naming `$ctx company` makes the role run read nothing; a registry without a principal
    gives `ZN-J723`. No user, so no reload and
    no `ZN-J717`; `created_by` and `updated_by` stay null, and the role's record rules still apply. Whose
    name the write-back carries: the `zn_call` row keeps `queued_by` (the user whose action queued it) and
    `run_as` (the role, or null for the caller), the timeline line says "<call label> by <role> for <user>"
    under `runAs`, "<call label> for <user>" otherwise, and the change log, when it lands (section 3 "Change
    log and history"), records the role as the actor and `queued_by` as the user it acted for. Reason: the
    deactivated-user case is the reason `runAs` exists, so the reload must not apply, and a role run is
    already a reviewed principal with an audit form. `runAs` is elevated access (the role may read and write
    what the caller cannot), so under rule 10 (AI acts as the calling user, never elevated) `zn check`
    refuses `runAs` on a call that is not `ai: "never"` (`ZN-E310`), and every action listing such a call is
    then `ai: "never"` too (section 4; lead, 2026-12-15, under the rule, not an owner question): no AI path
    ever queues a role-run call. What keeps a role run to what the caller could do: the caller's company
    set, the host check that the caller may read every model the paths cross (section 4), and the pinned
    values, so the role can only ever send what the caller could read when queueing. A held or suspended
    tenant runs no call of either kind (admission, as for every effect kind).
  - *Two keys.* The queue key (`(tenant_id, idempotency_key)` of `zn_job`, so one action never enqueues
    twice) and the receiver key, what the other side deduplicates on: always `SHA-256` of the tenant
    id, the call id and the action's `key`, or `EffectKeys::key(unit)` in its place when there is no
    `key`, length-prefixed and hex-encoded (rev14c). Nothing raw is ever sent: neither the `key` nor
    the fallback, whose text `zn-{tenant}-{job}-{unit}` would tell the receiver our tenant and job ids.
    Reason: record ids are not promised distinct across tenants (today one identity sequence per table hands
    out distinct ids, 7.1 "Record ids across tenants"), so `register:${inv.id}` alone could collide at one
    receiver. The key is the same on every re-run; a manual "try again" (an action the module offers)
    enqueues a new job, so a new queue key, with the same `key`, so the same receiver key. The fallback
    holds the job id, so a "try again" without a `key` would make a new receiver key and could act
    twice; therefore a call whose `dedupe` is `header` or `lookup` requires `key`:
    `ctx.after.call` without one is refused by the SDK and by zn-runtime alike (`ZN-M140`), and the
    server's host check refuses such an op the same way, whatever the SDK did. `zn check` cannot see
    each call site, so the check is at run time, tested on all three. With `dedupe: "none"` the key
    stays optional: nothing is resent, and the hashed fallback only names the unit in `zn_call`.
  - *Outcomes.* 2xx: `reply`, unit done (`answered` when its write-back is refused, *Write-back*). A 3xx is
    followed by egress by hand under its redirect rules (section 7.2), the credential never across origins;
    a redirect egress refuses (`ZN-G826`) is permanent. 4xx other than 408, 409, 425 and 429: permanent,
    `failed`, no retry. 429, or 503 with `Retry-After`: wait clamped to 1 s to 1 h, no attempt spent. Egress
    busy (`EgressError::is_busy`, `ZN-G822`-`G825`, an open breaker included): wait, no attempt spent. Other
    5xx (503 without `Retry-After` included), 408, 409, 425, and a connect failure (nothing was sent):
    transient, the unit retries with the queue's backoff (full jitter below 30 s doubling to 1 h, 5
    attempts), the same receiver key. A request refused because its secret is not bound to the destination's
    origin (a code of `ZN-G870`-`G879`, nothing sent): permanent, `failed`. An answer body above
    `ZN_CALL_MAX_BODY` with a 2xx status: the receiver accepted the call, so it landed: `answered` with
    the code (rev14d), neither `reply` nor `failed` runs, never resent. With any other status the
    status is known before the body, so the unit follows that status's rule above (a 4xx permanent
    `failed`, a 429 or 503 a wait, another 5xx transient), with the body unread and `failed` given the
    status and the code (rev14e).
    Changed or gone at the claim (*Pinned values*): permanent, `failed`, nothing sent. Attempts or
    `expires_s` used up: `failed`. Every ended unit puts a line on the record's timeline.
  - *Unknown outcome.* A timeout or a lost connection after the body was sent, and **every unit a claim
    finds `sending`** (once its `claim_until` passed): a perform dropped at the hard deadline, a record
    that failed three rounds (`ZN-J714`), a crash between perform and record, or a lease lost; and,
    for a buried job, which no claim takes again, the `zn.call_settle` job ends them `unknown` once
    their `claim_until` passed (*A compensating call*, the bury hook). The unit
    may have reached the receiver, so it is never resent blind (these are exactly the re-runs that
    could act twice; a unit that was in fact never sent is treated the same, the safe side). Delivery
    is at least once, so the definition says how a resend stays safe, `dedupe`:
    - `{ header: "<name>" }` sends the receiver key in that header on every send, so the unit is resent
      (with the same pinned values; a changed hash makes it `unknown`, above).
    - `{ lookup: { request, reply, method? } }` first asks the receiver whether the call landed: the
      lookup's `request` returns `{ query?, body?, headers? }` (`method` `GET`, the default, or `POST`
      for a body; same destination and auth as the call), its `reply` gets `{ status, body }` and
      returns `{ landed: true, values }` (the values, limited to `writes`, are applied like the call's
      reply and the unit is done) or `{ landed: false }` (the call is resent). A lookup is a read, so
      its own failure, timeout or unknown outcome is retried as a lookup with the unit's backoff, never
      by resending the call; attempts used up during lookups make the unit `unknown`. Two functions,
      because the sandbox has no network, like the call itself; the unknown path costs 2 sandbox calls
      and 1 egress call more per job, and the happy path nothing.
    - `"none"` never resends: the unit becomes `unknown` and a person decides (the module's state field
      shows it, and its "try again" action queues it again with the same `key`). `zn check` warns on
      `dedupe: "none"` for any call that is not a `GET`.
    - Tests, one per kind, each for the three ways a unit is left `sending` (a perform dropped at the
      hard deadline, a record failing three rounds, a process killed between perform and record),
      against a receiver stub that counts requests: `header` sends a second request with the same key
      header; `lookup` sends the lookup, then nothing more when it answers landed (the values applied)
      and the call once more when it answers not landed; `none` sends nothing more and the unit is
      `unknown`.
  - *State the user sees.* The module owns the business state (`registration: pending`), so the record
    shows it in its own words. The framework keeps one row per unit in a tenant table, `zn_call`
    (tenant-led keys, composite foreign keys, FORCE RLS): the call id, the job id, the model and record
    id, `state` (`queued | sending | done | answered | failed | unknown`), the claim token and
    `claim_until`, `queued_by` and `run_as`, the pinned values' hash, the last error code and the receiver
    key's hash; never a body, header, value or answer text, and no attempts or next try (the job's).
    Finished rows move out like `zn_job_log`. One line on the record's timeline when a unit ends.
  - *Gates* (before the first caller). **G1**, a runtime guard, always on: `zn-obs` counts the open
    transactions in its task-local context, `zn-sql`'s `Tx` raises the count when it opens and lowers it
    on commit, rollback and drop, and `Egress::send` and `connect_checked_for` refuse before resolving
    while it is above zero, with a code of `ZN-G870`-`G879` ("an outbound call inside an open
    transaction"); the cost is one task-local read per call. Requests already run inside a
    `zn_obs::scope`; jobs join one first (`Channel::Job`). A `Tx` moved to another task is not seen
    (documented), which G3 covers. **G3**, a static allowlist in `tools/check_repo.py`, built like the
    connection-limits gate: only the crates it lists may depend on zn-egress (every `Cargo.toml`,
    renamed dependencies through `package = "zn-egress"` included), and inside them only the `src/`
    files it lists may name the crate in any form (a path, `use zn_egress as x`, `extern crate ... as`,
    a `type` alias declared in another file), nested comments blanked; each entry with its reason, like
    `SEMAPHORE_ALLOWED`. The `zn.call` and mail handlers join it, so no request handler can call out.
    **G2**, a test per effect kind: every effect kind's tests assert that its perform sends 0
    statements and holds no connection (the meter and the lane's in-use count), the rule
    `tests/budget.rs` proves today for the test kind.
  - *Limits* (rule 18), per step: the action's limits as today; the effect slot (`ZN_JOBS_EFFECTS` 64, a
    quarter per tenant); the claim and the record within the visit bound (`ZN_JOBS_VISIT_MS` 10 s) on a
    writer slot, the record at most 3 rounds, a record page at most `ZN_CALL_PAGE_UNITS` units (1,000),
    an effect bury at most `ZN_LOCK_CAP` units; `request`, `reply` and `failed` under
    `ZN_LOGIC_DEADLINE_MS` (10 s) and `ZN_LOGIC_QUEUE_PER_TENANT`; the send under egress's limits
    (connect 10 s, read 30 s, total 60 s; 32 requests per tenant, 16 per tenant and origin, the breaker
    per caller and origin); the request body and the answer body each at most `ZN_CALL_MAX_BODY` (1 MiB,
    1 KiB to egress's 10 MiB), a request body above it refused before sending, never cut; `Retry-After`
    clamped to 1 s to 1 h; 5 attempts; `expires_s` 1 s to 72 hours (a manifest constant like mail's, so
    a definition that passes `zn check` passes everywhere; a flow that must try longer offers a "try
    again" action). Each tested at the limit and one past it.
  - *Round trips* (rule 17), per step, targets the budget tests fix exactly:
    - Enqueue: 1 statement more in the action's transaction, the CTE above, with the pinned values'
      read and hash composed into it as a set-based subquery under the caller's scope, so no read
      statement more for 1 unit or 1,000. On waves (C4d, the server's write path on `zn_sql::Wave`) it
      is one more `Item::Fixed` after the write items of the action's wave, no round trip more. Before
      C4d the action path runs on `Tx` (`records/apply.rs`), where it is 1 round trip more; step (5) of
      the build order therefore follows C4d, and if it must land first its budget entry says 1
      statement and 1 round trip more.
    - Claim: 5 statements in 4 round trips (BEGIN with the tenant and the opening, the handler's select
      of the units with their records' values and hash composed in, the update to `sending` that also
      ends the changed and gone units, COMMIT), as built for effect jobs; the `waiting` and `writes`
      columns ride in that select. Before it, `zn.call` reloads the caller (`Principals::load`, the
      user row, its companies and its roles in one joined statement since SV-2): 1 statement in 1 round
      trip more (`zn-server` `tests/jobs.rs`, `RELOAD`), so the claim step is 6 statements in 5 round
      trips for `zn.call` and 5 in 4 for `zn.call_as` (no user to reload; its company set is the
      membership `EXISTS` composed into the select).
    - Perform: 0 statements (G2); 2 sandbox calls per job (`request`, then `reply` or `failed`; `failed`
      a third only when a perform has both answers and permanent failures), 2 more on the unknown path
      of a lookup; one egress call per unit.
    - Record: BEGIN with the tenant (2 statements, 1 round trip), the write-back update, the `zn_call`
      state update, the timeline insert, the job's completion, COMMIT: 7 statements in 6 round trips, 8
      in 7 with a compensating enqueue; with `writes: []` there is no write-back update, so 6 in 5 (7
      in 6 with a compensating enqueue); plus the write path's own statements for those fields (its scope
      check and any recompute, as for any update of them; the budget test fixes them for the example
      models). On waves: one wave, 1 round trip. A conflict adds, per round, 1 read statement in 1 round
      trip, 1 sandbox call and one more record transaction of the same count. The happy path takes no
      savepoint, so these counts are unchanged by the halving (rev14d). A constraint refusal
      (*Write-back*) replaces the record with: the first transaction up to its refused update and its
      ROLLBACK (BEGIN 2 statements in 1 round trip, the update 1 in 1, ROLLBACK 1 in 1: 4 in 3), then
      the halving pages: each page BEGIN (2 in 1), its groups, then the `zn_call` state update, the
      timeline insert, the lease extension (the job's completion on the last page) and COMMIT (4 in
      4); over all pages g groups of 3 statements in 1 round trip each and 1 statement in 1 round
      trip more for each of the f refused groups (or groups split after the page's bound cut them):
      with p pages, 6p + 3g + f statements in 5p + g + f round trips, plus the write path's own
      statements for each group's update. g is at most the bound under *Write-back* (min(2r times
      the ceiling of log2 n, 2n - 2) up to B units); p is 1 unless a page reaches a quarter of the
      visit bound or B units, so the exact budgets below are one page. Exactly:
      one unit refused in a job of 1 needs no group, so the record is 10 statements in 8 round trips;
      the last unit by id refused in a job of 100 visits 12 groups of which 6 are refused (halves 50,
      25, 12, 6, 3, then 1), so 4 in 3 plus 48 in 23, 52 statements in 26 round trips.
    - Per job, a visit that leases it (9 statements in 6 round trips since MR-5, section 2.3 "Effect
      jobs"; the totals in this item were set at 10 in 8 with a record whose completion and COMMIT
      were two round trips, so on the built path each per-job total below drops by 1 statement and
      3 round trips, and the implementation PR's budget tests fix the exact counts),
      the claim step and the record, exactly: `zn.call` 23 statements in 19 round trips, `zn.call_as`
      22 in 18; with `writes: []` 22 in 18 and 21 in 17; 1 statement and 1 round trip more with a
      compensating enqueue; plus the write path's own statements above. With a constraint refusal:
      one unit of 1, `zn.call` 26 statements in 21 round trips and `zn.call_as` 25 in 20; the last of
      100, `zn.call` 68 in 39 and `zn.call_as` 67 in 38. The claim's role check is in memory, 0
      statements; when it refuses (`ZN-J722`) the job sends, exactly, the visit (10 in 8), the reload
      (1 in 1), a claim without the handler's select (BEGIN 2 in 1, the update that ends every unit
      `failed` with `ZN-J722` instead of marking it `sending`, 1 in 1, COMMIT 1 in 1: 4 in 3), no
      perform (0 statements, 0 sandbox and 0 egress calls: neither `request`, `reply` nor `failed`
      runs), and a record without write-back or `zn_call` update (BEGIN 2 in 1, the timeline insert,
      the job's completion, COMMIT: 5 in 4): 20 statements in 16 round trips, for 1 unit and 100. A
      bury of call jobs on an expired last attempt is the effect bury's own transaction, 6
      statements in 4 round trips with one call kind for any number of jobs up to `ZN_LOCK_CAP`
      units, only on a visit whose lease transaction found an expired effect job; every other visit
      keeps its count (rev14h). A unit left `sending` adds one `zn.call_settle` job later: a plain
      job's visit and transaction with 1 statement of its own.
    - The `zn.call` and `zn.call_as` budget tests prove these counts for 1 and 100 units, the two
      refusal cases above included, beside the G2 assertion. The implementation PR for this step
      re-proves every count and bound above with its own meter and limit tests, and may correct a
      count with the reason, as rule 17 allows (rev14h).
  - *Credentials.* `auth` names a tenant secret, and **a tenant secret is bound to the origins it may be
    sent to**, set with the secret by a person holding the right to manage secrets; storing a secret or
    changing its origins is an admin action and leaves an audit record (rule 19). Egress attaches it
    only to a request whose origin is one of them, checked on every hop, so a redirect to another origin
    goes without it or is refused, and the header is a sensitive value (never in a log or `Debug`).
    Reason: `to: { path }` reads a URL field that tenant users may edit, so without the binding a user
    could point it at their own host and receive the token. A call to `{ endpoint }` uses the
    credentials the deployment configured for that endpoint. Calls that need a secret wait for the
    secrets work (`ZN-G840`-`G869` are kept for it); until then a call carries no credential, or goes to
    an operator endpoint. Tests: a user changes the URL field to another host before queueing and the
    call is refused before any byte is sent (a canary host receives nothing, the secret appears in no
    log); a redirect off the bound origin does not carry it; an endpoint call carries the deployment's.
  - *Not now.* A bounded synchronous wait on actions (the action's answer waiting a few seconds for the
    call): realtime makes it unnecessary for most screens, so it is revisited with realtime (section
    11). `ctx.after.job` (`ZN-M053`) stays separate; calls do not need it.
  - *Build order.* (1) this contract, alone; (2) one `Egress` in the server from `ZN_EGRESS_*` settings,
    with the shares wired; (3) gates G1 and G3; (4) the `zn.call` and `zn.call_as` kinds and the
    `zn_call` table, the `for_user` column (framework migration `jobs-0003-call-user`, *Who it runs as*) and
    `Ctx::role_run_for` (with `Ctx::company()` as `Option<i64>`), `Check::NullUnless`, the claim's
    role check, the paged halving write-back with `Finish::Page(pages)`, the page's statement bound
    and `ZN_CALL_PAGE_UNITS` (and `zn_sql::Opening`'s comment, which says bounds above the lane's,
    corrected to say it may lower one), the record fences, the claim's `HELD` fence, the effect bury's
    own bounded transaction and the call kinds' `EffectHandler::buried` hook with the
    `zn.call_settle` framework kind, `ZN-J724` and `ZN-J725`, with the budget test for 1 and 100 units,
    the limit test at `ZN_LOCK_CAP`, G2, the unknown-outcome tests and `Finish::Retry(floor)`; (5) the
    server applies the `call` op with its host checks, the pinned values and the write-back guard,
    after C4d so the enqueue rides in the action's wave; (6) `auth` once secrets, with their origin
    binding, land.
  - *Codes reserved* (docs/error-codes.md): `ZN-G870`-`G879` for the G1 refusal, the origin binding and
    calls in egress, `ZN-E310`-`E319` for `zn check` (assigned: `ZN-E310` `runAs` on a call that is not
    `ai: "never"`; `ZN-E311` a `reads` or `to` path ending in or crossing a compute logic runs on read;
    `ZN-E312` a `writes` field a role of the call, or its `runAs` role, may not update; `ZN-E313` a
    compensation with another model or `runAs`, or paths crossing a model its parent's do not;
    `ZN-E314`, a warning, a `runAs` role's record rules naming `$ctx company`),
    `ZN-M140`-`M144` for the SDK (assigned: `ZN-M140` no `key` on a call whose `dedupe` is `header` or
    `lookup`), `ZN-J722`-`J729` for `zn.call` and the role-carrying kinds (assigned: `ZN-J722` the
    reloaded user no longer holds one of the call's roles at the claim; `ZN-J723` a `zn.call_as` run
    whose registry has no principal, so no company links; `ZN-J724` the bury hook failed on a
    SQLSTATE that is not transient, or kept failing, so the jobs were buried without it; `ZN-J725` a
    `zn.call_settle` job was buried); each builder's brief assigns
    the rest from these.
  - *Section 12 concepts.* Message queue (two effect kinds on the existing queue), saga pattern (reserve
    then confirm, compensation by another call, each step idempotent, state in Postgres), idempotency key
    (queue key and receiver key, `dedupe`, one body per key through the pinned values), circuit breaker
    and rate limiting (egress's breaker and shares, effect slots per tenant), SQL transactions (none
    held across a call; the outcome applied in one short transaction with a check on the fields it
    depends on), poison-unit isolation (rev14e: a unit whose write-back the database refuses is found
    by halving under savepoints, in committed pages bounded by the visit time, and ends `answered`
    alone while the others land; never a resend). Not used: Pub/Sub and stream processing (a call is queued
    by its action, not by a change-log consumer; webhooks fed by the change log come with the outbox),
    caching (nothing is read twice).
- **Writes in runs** (2026-12-19, status Next 24.1, rule 17; `records/ops.rs` `apply`,
  `Writer::update_run`, `Writer::delete_run`). Before, every update op of a write set (a schedule
  page's, an action's) sent two statements, its version read under the scope and the page guard and
  its update, and every delete op its check, the walk of what it reaches and its delete, so a page of
  100 cost about a hundred times a page of one.
  The ops still apply in op order, but back-to-back updates of one model with the same field set, or
  deletes of one model, each record once, form a run of at most the pool's lock cap (`ZN_LOCK_CAP`,
  read through `Tx::lock_cap`, never fixed in code; a longer run is cut there). An update run is cut
  again where its one update would bind more values than Postgres takes (`render::update_rows_max`:
  `MAX_PARAMS` less what the condition binds, divided by the id, the values and the three the server
  sets, measured on the whole run's condition, which binds at least as much as a piece's), so a run
  of any length never fails with `ZN-S306`. A run sends the records its values name checked in one
  statement per target model, then a savepoint and one locking read of its ids (and versions) under
  the scope and the page guard, lowest id first, that never waits and takes the row lock its write
  takes (`FOR NO KEY UPDATE ... SKIP LOCKED` for updates, `FOR UPDATE ... SKIP LOCKED` for deletes),
  the two in one round trip (`Tx::savepoint_then_select_skip_locked`), then one `UPDATE ... FROM
  (VALUES ...)` bumping each version, or one `DELETE`. Its logic is noted once for all its records,
  before and after the write (for deletes once before, with what they reach). The zn-sql calls
  (`Tx::lock_cap`, `Tx::savepoint_then_select_skip_locked`, `Tx::rollback_to_savepoint`,
  `Tx::rollback_to_savepoint_then_select`, `render::select_skip_locked`, `render::update_rows_max`,
  `db::SAVEPOINTS`) are additions to the transaction API; the query model gains only
  `query::RowLock`, the lock mode of that read (2026-12-19, follow-ups of #106).
  - **Answers never change.** A run writes nothing until its checks pass. When the locking read
    misses a row (gone, no longer matching the scope or the guard, or held by another transaction and
    so skipped) or a value names a record the caller cannot read, it applies its ops one at a time
    through the old path (`Writer::update`, `Writer::delete`), so the answer is the first failing
    op's in op order, with its code and pointer, and an earlier op's database error answers as
    before. That path waits for a held row as before: an update whose record changed meanwhile still
    answers `ZN-H415`, a delete `ZN-H406`. No answer moves from `ZN-H415` to `ZN-H406`. Why skip and
    not wait: a waiting read would return the new version, and the run would write over a change the
    version check refuses today. Every other database error one multi-row update can meet answers
    one code whatever the row (`ZN-H409` for every check and value error; `ZN-H411` for a reference
    gone only under a concurrent delete, which op by op can meet at any op too), and a multi-row
    delete's `ZN-H417` is one code too. `ZN-H416` cannot come from a run's update: a field of a unique
    rule always goes op by op (below), so a run never writes one.
  - **A short write** (2026-12-19, whole-system review 2026-12-19b). The locking read and the write
    are two statements under read committed, both under the scope and the guard, and a scope or guard
    may read another table (only the tables the run writes send it op by op, `reads_any`). The write
    runs on a newer snapshot, so a commit between the two that takes a row out of reach leaves the
    write short of the rows the read locked. Before, that answered `500`. Now the run rolls back to
    its savepoint, set before the read, so what it wrote is undone and its read's locks go back, takes
    back what its notes made due (`Effects::mark` before the first note, `Effects::undo`: only the
    rows not due before; `Effects::keep` once the write counted right), counts `mismatched` and goes
    op by op (`Writer::unwrite`), so the answer is the first failing op's: the op whose record left
    reach answers `ZN-H406` (or the guard's answer), as when the commit lands before the run's read.
    Op by op meets the same commit at one op only: landing before that op's version read it answers
    `ZN-H406`, landing between that read and its update `ZN-H415`. The run's read and write bracket
    every op, so no single op by op order matches every race; the replay gives the answer op by op
    gives when the commit lands before the failing op's read, which is every case where it is not the
    first op of the run, and the answer `write_runs.rs` compares. Not chosen: dropping the scope and
    guard from the write once the rows are locked. Op by op's update re-checks them on its own
    snapshot and writes nothing on a record the caller just lost, so a write without them would
    write where op by op refuses. Cost: only on this path, measured by `write_runs.rs` as exact
    differences from op by op alone in the same race: an update run sends 4 statements in 3 round trips
    more (the savepoint with the read, the write, the rollback), a delete run 6 in 5 (those, and the two
    reads its notes repeat), and nothing on a run that is not short.
    The undo is proved by `zn-logic` `effects::tests::undo_gives_back_exactly_the_work_the_notes_since_the_mark_made_due`
    (and `keep_leaves_the_work_the_notes_since_the_mark_made_due` for the other end): no count in the server's tests shows it, because the replay
    that follows ends in an abort.
  - **Locks: no more than op by op while a replay waits.** The read takes the row lock the write
    takes, so a row the write would wait for is skipped, never waited for later while the run holds
    its other rows: `FOR NO KEY UPDATE` for an update run (an `UPDATE` that changes no key column
    takes it, and a run never writes a field of a unique rule), `FOR UPDATE` for a delete run (what a
    `DELETE` takes; 2026-12-19, review 2026-12-19b). Until then delete runs locked `FOR NO KEY
    UPDATE` too, which a concurrent insert's foreign key check (`FOR KEY SHARE` on the row it points
    at) does not conflict with: the read locked that row, the `DELETE` then waited for the insert
    while holding every later row of the run, and an inserter that went on to update one of them
    deadlocked (`40P01`) where op by op answers `ZN-H417` or waits in order. Before a missed run goes
    op by op it rolls back to its savepoint, which gives back every row lock its read took, and reads
    the missing ids once without locking to tell a held row (`skipped`) from a gone or changed one
    (`mismatched`, for the counters only; the answer comes from the ops), the rollback and the read in
    one round trip (`Tx::rollback_to_savepoint_then_select`; two before). So while a replayed op
    waits for a held row, the request holds what op by op holds at that point: the rows its earlier
    ops wrote and the locks the transaction took before the run, never a later row of the run, which
    another transaction takes at once; a replay adds no wait and no deadlock that op by op does not
    have. A lock taken before the savepoint stays after the rollback, also when the read locks that
    row again: an action's batch read under `when` (`Loader::locked`, `FOR NO KEY UPDATE`, the same
    mode) already holds the row, so the read inside the savepoint takes no new lock on it, and the
    rollback ends only the savepoint's own. That is safe because op by op holds those locks too: they
    were taken before the run, and no op gives a lock back before the transaction ends. Each savepoint
    is a subtransaction, and Postgres keeps only 64 of a transaction's subtransactions in shared memory
    (`PGPROC_MAX_CACHED_SUBXIDS`; past them every other session's snapshot looks the transaction up in
    `pg_subtrans` on disk), so after 64 runs (`zn_sql::db::SAVEPOINTS`, Postgres's own constant, not
    an operator setting) a transaction's later runs go op by op (counted `savepoints`). The count lives
    on the transaction (`Tx`), which refuses a 65th savepoint without sending it, so the limit holds
    per transaction whoever sets them (it was per `Writer` before). A run that writes keeps its
    savepoint until the transaction ends: a `RELEASE` would cost a statement and would not free the
    slot. Still open (status Next 24.6): the write of a run can wait on a row its read did not lock,
    holding every row of the run meanwhile, where op by op holds only the rows of earlier ops: an
    update's foreign key check takes `FOR KEY SHARE` on the record a value names (another transaction
    deleting it holds it), and a delete's `cascade` and `set_null` change the rows pointing at its
    records. A transaction holding such a row that then writes a later record of the run deadlocks
    (`40P01`: Postgres aborts one of the two) where op by op waits in order.
  - **Op by op where exactness is not proven** (static, before anything is sent; `update_run_rows`,
    `Run::update`, `delete_run`, `run_deletes`): fewer than two ops (nothing to save); a principal
    record (a login rename or a credential delete per record); links (`ref_many`, set per record); a
    field of a unique rule (Postgres checks those row by row in the order it meets them, so which op
    collides first, and its pointer, would depend on it); a required field set empty (one row's
    `ZN-H410` beside another's `ZN-H409` would answer by row order); a value naming a record of the
    run's own model, or of a model whose read scope reads the run's table (an earlier op could change
    what the caller reads there); a scope or page guard with a subquery on a table the run writes
    (its model's for updates, every table the deletes change for deletes: an earlier op could change
    whether a later row matches); a logic path that walks back through the run's model twice
    (`walks_back_twice`, over every field the run notes, the version, time and user the server sets
    included: a record's walk would read another record of the run, so which records are due could
    depend on the op order); and for deletes a reference of the model to a model its deletes reach (a
    self reference), a cascade leading back to it (a cycle), or a restricting reference among the
    models its deletes reach (an earlier delete would change or refuse a later row).
  - **The same records due.** With one step on the model, each record's walk back reads only its own
    row, which only its own op changes, so noting all records before and after makes due exactly what
    noting each before and after its op makes due. For deletes, walking all before any is deleted
    reaches, besides what each reaches alone, only rows an earlier delete of the run removes; those
    that earlier delete already made due, and a removed record due changes nothing.
  - **Creates stay one op at a time.** A run of creates would run prepare (defaults and computes) over
    all its new rows in one logic call, which could pass the logic input limit (`ZN-L612`) where one
    row per call fits. A known rule 17 gap (status Next 24.4), beside updates with links or a login
    change and the static cases above.
  - **Counted** (rule 20; `ops::RunMeter`, read by `metrics.rs` `WriteRuns`, no tenant label):
    `zn_write_runs_total{outcome}` counts runs written together (`together`) and runs that went op by
    op after their read (`skipped`, `mismatched`), their write (`mismatched`, a short write), their
    reference check (`unreadable`) or because the transaction set its 64 savepoints (`savepoints`;
    counted with the static reasons before 2026-12-19);
    `zn_write_run_ops_alone_total` counts the ops a static reason sent op by op. Runs of one op are not
    counted.
  - **Measured** (`zn_sql::meter`, before runs, then now): a schedule page of 100 updates 216
    statements in 211 round trips, now 19 in 13 (18 in 13 for one record: the savepoint is one
    statement more in the same round trip); a page deleting 100 records 315 in 310, now 19 in 13 (18
    for one); a confirm of 100 orders 206 in 205, now 9 in 7 (8 in 7 for one); a purge action of 100
    quotations 305 in 304, now 9 in 7 (`role_runs.rs` `SCHEDULE_PAGE`, `SCHEDULE_RUN`, `DELETE_PAGE`,
    `DELETE_RUN`; `roundtrips.rs`). One record over the lock cap is a run of the cap and that record
    alone, which sends its version read and its update (`OVER_THE_CAP`, 21 in 15). A run that goes op
    by op after its read sends five statements in three round trips more than its ops alone (its
    reference check, the savepoint with the read, the rollback with the read that tells held from
    gone; five in four before 2026-12-19, the rollback and that read apart). The budgets of
    `role_runs.rs` and `roundtrips.rs` are unchanged: no budgeted path misses. A run of 13,106
    one-field updates, the bind limit of that statement, is one update; one row more is cut.
  - **One statement's time** (2026-12-19, status Next 24.5). A run's write is one statement whose work
    grows with its rows, bounded by the lock cap (`ZN_LOCK_CAP`, 10,000 by default) and the bind
    limit, under the writers' `statement_timeout` (`ZN_DB_STATEMENT_TIMEOUT_MS`, 5 s). Measured on the
    dev database with `EXPLAIN (ANALYZE, BUFFERS)` at 13,107 ids, three times each, on an analysed
    `sales_order` of 13,116 rows (nine indexes, pages full from one bulk insert, as the bind-limit test
    seeds it): the locking read is one index scan of the primary key, 15 to 22 ms to run and 16 ms to
    plan (240 buffers); the update is a hash join of its values with one sequential scan, 600 to 660 ms
    in all, 45 ms of it planning and 470 to 530 running (318,533 buffers). No updated column is
    indexed, but full pages leave no room for the new row versions, so none is updated in place and
    each gets an entry in all nine indexes. The same table with room on its pages (fillfactor 50,
    rewritten) runs the update in 131 to 151 ms (about 72,000 buffers), every row in place. So the plans
    are right and the time is the index entries of 13,107 new row versions; op by op writes the same
    entries and a statement per row more. The bind-limit test once ran past 5 s on a shared two-core CI
    runner (`ZN-H453`), where its write-ahead log and page writes compete with every other test's
    database: its writers now bound one statement at 15 s (`shop_wide` in the server's tests), below
    its 20 s deadline, so it proves where a run is cut and what it sends, not the runner's speed. Not
    chosen: an `unnest` join for large id sets (the read is already one index scan, the update one hash
    join) and a run cut by time (the lock cap is the operator's bound). A large `= ANY` read on a table
    never analysed taking a bad generic plan was the first guess; the failing test analysed after
    seeding, so it was not the cause.
  - **Tests.** `write_runs.rs` runs every case on two servers over the same data, one with the default
    lock cap and one with cap 1 (every op alone, the old path), and compares the answers, every column
    but `updated_at` of every order and line (the computed amounts and totals too) and the broken logic
    constraints; a run against the same three updates sent as three write sets of one op; one test per
    static reason (a principal model, links, a unique field, a required field emptied, a self reference
    for updates and deletes, a target whose read scope reads the run's table, a logic path through the
    model twice, also over `updated_at` only, a cascade cycle and a restricting reference for deletes,
    a scope and an action guard reading their own table), each proving the run went op by op by equal
    statement counts and each failing when its reason is taken out; an earlier op's database error
    after a skipped row (`ZN-H411`, never `ZN-H415`); two unreadable values, the first in op order
    answering; a replay that holds the rows its ops wrote and the action's locked record but gives
    back the rest; a run at the bind limit and one row over; the counters. `role_runs.rs`: a held page
    record makes the run go op by op and answer `ZN-H415` (update) or `ZN-H406` (delete), retried;
    pages at the lock cap and one over it. Follow-ups (2026-12-19): a short write, a commit between
    the read and the write taking a record out of a scope that reads contacts, for updates and
    deletes, answers what op by op answers in the same race (`ZN-H406`, `500` before); a delete run
    skips a row a concurrent insert points at and, while the replayed delete waits, leaves a later
    row free (it held it before); 66 runs in one transaction, the last two op by op and counted
    `savepoints`; each of the first two fails with its fix taken out. zn-sql: the savepoint with the read in one round trip, its
    rollback giving back only the read's locks, the `FOR UPDATE` read skipping a row a concurrent
    insert points at where `FOR NO KEY UPDATE` locks it, the 65th savepoint refused without a
    statement, the rollback with a read in one round trip (`tests/writes.rs`), and the bind limit at the last row
    that binds (`render/tests/writes.rs`). Unit tests: the tables a delete changes (`run_deletes`),
    subqueries (`reads_any`), logic paths (`walks_back_twice`), the skipping read's SQL. There is no
    change log on tenant tables yet, so none is compared.
- **Codes:** `ZN-J7xx` (docs/error-codes.md).

## 3. Data

- PostgreSQL is the only store of facts. Cache, search and vector indexes, analytics and client copies are
  disposable projections rebuilt from one change log, and every result carries an `as_of` watermark.
- Module authors declare capabilities (`search`, `embed`, `analytics`, `history`, `files`), never stores.
- Keys are `(tenant_id, int8 id)`. `tenant_id` leads every primary key, unique key and index (the one
  exception is section 7.1 "Cross-tenant functions"). Foreign keys are composite, so a cross-tenant link
  cannot be stored.
- **Cells and id ranges (owner, 2026-12-05, Q1; planned: the `cells` brief).** A cell is one Postgres
  cluster (primary plus replicas) and the app instances that serve only it. Each cell's database records
  its cell number k (0 to 8191) once, and every identity sequence it holds (module tables, framework
  tables, the tenant id sequence) lies in `[k*2^40 + 1, (k+1)*2^40]`, with no cycling. An existing
  database is cell 0, whose ids already lie in that range, so its sequences convert by `ALTER SEQUENCE ...
  MINVALUE ... MAXVALUE` (metadata only). Reason: the primary key `(tenant_id, id)` keeps tenants on one
  cluster apart, but a tenant moved to another cluster would collide with ids that cluster's sequences
  draw later, and ids cannot be renumbered (they are in URLs, API clients, webhooks, files and the change
  log); 2^40 ids per table per cell is 1.1e12, and 8,192 cells stay under 2^53, the safe-integer bound
  the sandbox and JSON rely on. Tenant ids come from the cell's own ranged sequence until a global
  placement store assigns them. This replaces "an id range per future shard".
- Tenancy: shared tables (pool) by default, a dedicated database (silo) for large tenants. Every pool
  database carries the schema of every module, so installing a module for a tenant is data only.
  Proposed (audit 3, not yet decided by the owner): a per-database size ceiling (P3, T1) (for example 500 GB per table) above which tenants
  move to another cell or a silo instead of the table growing, with a tenant move tool (copy by keyset,
  catch up from the change log, hold, flip placement, release) that also serves per-tenant export and
  per-tenant restore.
- Custom fields: `jsonb` in pool databases, real columns in silo databases. In pool databases a custom
  field is, as proposed (audit 3, not yet decided by the owner), filterable by equality only (a tenant-led GIN index, `jsonb_path_ops` with `btree_gin`) and is
  not sortable; range filters and sorts on custom fields need a silo, and `zn check` and the API refuse the
  rest (audit 3 T12, 2026-12-05; applies when custom fields are built). Reason: rule 18 needs an index for
  every declared filter and sort, and a per-tenant custom field could only get one by per-tenant DDL.
- Every write also writes its change row (the outbox) in the same transaction, with a per-record version:
  **planned** (batch D R2), not built yet (`records/write.rs` still notes it as a follow-up), so no design
  may rely on it today.
- **Change log and history (audit 3 C1, C3, T2; owner, 2026-12-05, Q2; planned: the `change-log` brief,
  then batch D R2).** `zn_change` is range-partitioned by time on `at` (the transaction's start), with `at`
  in its key `(tenant_id, at, id)`, partitions created ahead automatically and retention by dropping
  partitions, never by `DELETE`. Consumers read with a cursor that tracks transactions still in progress
  (the snapshot's `xmax` as the frontier and its `xip` list kept as a small pending set) instead of waiting
  for `pg_snapshot_xmin`: lag is the poll interval, whatever runs long. Reason: the `xmin` rule held every
  consumer of every tenant (realtime, webhooks, search, AI refresh) behind the longest write transaction in
  the cluster, minutes at a time. Every consumer cursor lives in Postgres (the `zn_consumer_cursor` table and `restore_epoch`, decided by the
  owner, 2026-12-05, NS 4), and a restore epoch bumped by
  the restore runbook makes every external projection and client cache rebuild after a point-in-time
  restore (which rewinds transaction ids).
- Counts are capped ("10,000+") unless the caller asks for an exact count, which is always
  reachable and has no cap (section 3 "No data caps").
- Money is a decimal type end to end (PG `numeric`, `rust_decimal`, our own TS decimal), sent as strings.
- SQL identifiers are `[a-z_][a-z0-9_]*`, at most 63 bytes, and always rendered double-quoted, so
  reserved words (`order`, `user`, `group`, `check`, `default`) are valid table and column names. The
  character rule stays because a quote can then never appear inside a name. (Changed 2026-11-20: a
  reserved-word ban blocked natural field names and protected nothing that quoting does not.)
- Row-level security reads the tenant from the setting `zn.tenant_id`, only ever set with
  `set_config(.., true)` (transaction-local). A read is one statement that sets it in a lateral
  subquery evaluated before any policy; a write is an explicit transaction on a connection leased to
  one request. A session-level setting would leak into the next request on a shared connection, so
  nothing sets one, and `Db::check_no_session_tenant` proves it on live connections.
- Every tenant table has one policy, `USING` and `WITH CHECK` both `zn_sql::TENANT_POLICY_EXPR`:
  `"tenant_id" = (SELECT NULLIF(current_setting('zn.tenant_id', true), '')::bigint)`. The scalar
  subquery is evaluated once per statement; `missing_ok` and `NULLIF` make an unset tenant see and
  write nothing. The schema planner emits it and the tests use it, so they cannot drift apart.
- SQL text is built only in `zn-sql`. The one exception is caller-supplied scripts run through
  `zn_sql::admin::Admin::script`: test fixtures (a `zn-testkit` setup script) and, later, the
  module-plan executor's planner output. `admin` sits behind the `admin` cargo feature, enabled only
  by `zn-testkit` (and later the module-plan executor), never on a request path. The framework
  migration runner needs no `admin`: it applies typed `zn_sql::ddl` ops through
  `zn_sql::control::Migrator`.
- `ref_many` links are rows `(tenant_id, source, target)`: added with a plain `Insert`, removed with
  `query::DeleteLinks` (one source id, an array of target ids, tenant-bound like every statement).
  Changing a record's links needs only its update scope, which the caller checks first.
- Values travel as text parameters with explicit casts (`$2::numeric`); results come back binary and
  decode to the same strings for `numeric`, `date` (`YYYY-MM-DD`) and `timestamptz` (RFC 3339, UTC).
- No data caps: pages within the answer budget (2026-12-05, applies CLAUDE.md rule 18 "Data is never
  capped" to the record API; replaces the refusals of 2026-12-04). Reason (owner, 2026-12-05): a list,
  search, relation or company set must work at any size, so a read answers a page and says how it
  goes on; only one answer's size is bounded, by the operator.
  - Settings (operator, `zn_server::config::Config`): `ZN_ANSWER_CELLS` (250,000, 1,000 to 2,500,000; answers now
    stream within `ZN_ANSWER_BYTES` and `ZN_ANSWER_MEMORY`, so the ceiling may rise once measured;
    `zn_sql::DbConfig::answer_cells`, `Db::answer_cells`), `ZN_PAGE_MAX` (10,000, at most the
    renderer's `MAX_LIMIT`), `ZN_RELATED_PAGE_MAX` (1,000), `ZN_COMPANIES_INLINE` (1,000; section
    7.1), `ZN_CURSOR_MAX_BYTES` (65,536, 1,024 to 1,048,576: one `after` cursor, refused before it
    is decoded). The defaults are `MAX_ANSWER_CELLS`, `records::PAGE_MAX`, `RELATED_PAGE_MAX`,
    `zn_engine::compile::INLINE_COMPANIES` and `records::CURSOR_MAX_BYTES`.
  - The answer budget: `Read::cells` counts the values a read's answer can hold, from the plan as the
    statement sends them: per root row its columns (sort keys included), two per `ref` (id and
    display, an upper bound), one per nested array and per nested field `cap + 1` rows (one past the
    cap is read to learn the list was cut) of their columns and refs, and two more with a count (the
    count and the page marker); times the page (`limit`, or the ids a point read lists at the top of
    its filter; at least one row with a count); saturating, so it only errs large, and a read without
    a limit or ids counts as unbounded. A live test (`zn-sql/tests/reads.rs`) decodes a page whose
    every list is cut and finds exactly that count. `Db::read` and `Tx::read` refuse a read above
    the pool's bound first (`ZN-S332`, nothing sent): a net for a caller that forgot to cut, never
    reached by the record API. `Select` and `Aggregate` are not budgeted there; their callers bound
    them (status lists the ones still unbounded).
  - The cut (`crates/zn-server/src/records/page.rs`, no statement sent to decide it): `limit` above
    `ZN_PAGE_MAX` is that many; a page whose answer is over `ZN_ANSWER_CELLS` keeps its related caps
    and gets the largest page that fits, and when one row is already over, every related list is cut
    to the largest uniform cap (down to 0) that fits one row, then the page is fitted again. Only a
    record too wide with every list at 0 is refused, `422 ZN-H450` (fewer fields, or the operator
    raises `ZN_ANSWER_CELLS`); a page of one related list keeps at least one row. `group` pages the
    same way: `limit` x (`group_by` + measures) cut to the budget, at least one group.
  - Continuations, all keyset (no `offset` to walk): `search`, `read` (sent again with the same ids)
    and `group` answer `next`, the cursor after the page's last row (groups: their keys), when the
    page came back full (`null` otherwise; the page after the last full one may be empty), and take it
    back as `after` (with `offset` refused at `/offset`; with `count` the count is of the rows from the
    cursor on). Every related list cut, by `related_limit` or by the budget, is named in `more`:
    `{"<field>": {"<record id>": <cursor>}}`, and `POST .../records/{id}/related/{field}` with
    `{fields?, limit?, after?}` pages one list from that cursor at any depth (one statement: the
    record under its read scope with the one list nested, the keyset inside the list's filter).
    `related_limit` above `ZN_RELATED_PAGE_MAX` lists that many, 0 lists none; a write's answer
    carries `more` beside `record`. The keyset condition is `zn_sql::keyset` over the
    order the compiler gives (each term asc or desc with nulls last, ending in `id`, which is
    descending after an all-descending order; an all-descending order of never-null terms sorts
    nulls first, "Tie-break and nulls of a descending order" below; a link list by target, a group by
    its keys): for some term, the earlier ones equal and this one after the value
    (`>` or `<`, or null, which sorts last; nothing is after a null), written nested, `c1 after v1
    OR (c1 = v1 AND (c2 after v2 OR (c2 = v2 AND ...)))`, so each term appears at most twice and the
    condition grows linearly with the terms (2026-12-17: the sum of products it replaced repeated
    the equality prefix per term, `k * (k + 1) / 2` parameters, 20,100 for 200 terms against 399
    now; one predicate under three-valued logic, same plans and pages). Only a column that may hold
    nulls gets the `IS NULL` arm (a field that is not required, `created_by`, `updated_by`); when the
    leading column never holds nulls the whole condition is also bounded by `c1 >= v1` (`<=`
    descending), so an index on the order starts a deep page at the cursor's leading value
    (`zn-sql/tests/plans.rs` proves it with `EXPLAIN` deep in 50,000 rows on a mixed order). A
    nullable leading key has no such range (a row comparison cannot hold its nulls). When every term
    has one direction and none holds nulls (the default order of a required field then `id`,
    `created_at` then `id`, a required field descending then `id` descending; `id` alone stays one
    comparison), the condition is instead one row
    comparison, `(c1, .., ck) > (v1, .., vk)` (`<` all descending; `zn_sql::query::Cond::Row`,
    2026-12-20), the same predicate, which Postgres takes whole as the index condition, so the scan
    starts at the cursor itself (measured below). A mixed order, such as a descending field followed
    by the caller's `id` ascending, or a nullable term, keeps the nested form. On its order's index
    (section 5 "Indexes for declared paths") a cursor inside the null group still starts there, since
    every arm holds `c1 IS NULL`, which Postgres moves into the index condition, and filters the later
    terms over the null group up to the cursor, and a cursor among the values filters from the tenant's
    first row; a continued `search` page whose leading runs an index the planner builds holds is
    therefore read split ("Keyset pages split by runs" below, built 2026-12-20): the same predicate as
    disjoint branches, each one range of that index, so the page starts at the cursor in every case.
    The count, `read` of listed ids, related lists, `group` and any order no index holds keep the
    nested form. The sort keys not selected are read with the rows (appended columns, never returned)
    so each cursor comes from the rows. Both forms rely on a required column never showing NULLs to a read, also while a
    new required column is expanded and backfilled: the planner refuses to add a required field, or
    make one required, on a table that may hold rows (`ZN-M020`, section 5), so the column is
    nullable until it is filled. `zn-server/tests/answers.rs` proves the server sends the row form
    only where this holds (`pg_stat_statements` text of a continued page).
  - Sort terms (2026-12-17): the compiler keeps only the terms that can change the order. A field's
    first term decides, so its later copies are left out, and the order ends at `id` (unique, never
    null: nothing after it breaks a tie); every term is still checked, so a typo after `id` is
    refused at its own pointer. A compiled order is thus at most the model's sortable columns plus
    `id`, whatever the request sends, and so is its cursor. A cursor names the compiled order, so a
    cursor taken before this change of an order with repeats or with terms after `id` (sent, or a
    declared default order with terms after `id`) no longer matches (`400 ZN-H457`, read the first
    page again); other cursors keep working. The request itself is bounded by protection limits,
    not data caps: `order` holds at most `ZN_ORDER_TERMS` terms (32, 1 to 256) and `group_by` and
    `measures` each at most `ZN_GROUP_TERMS` (8, 1 to 256, the old fixed 8), refused whole with
    `400 ZN-H412` at the list, never cut. The planner's order index reads the same kept terms
    (`paths::orders`, 2026-12-20 with SQL-14), so a declared order with repeats or terms after `id`
    no longer puts a column twice in its index. A caller filter is bounded the same way (2026-12-18, status
    Next item 21): `ZN_FILTER_NODES` (200, 1 to 10,000) groups and conditions (`400 ZN-F214`),
    `ZN_FILTER_LIST_VALUES` (1,000, 1 to `ZN_FILTER_VALUES`) values in one list and `ZN_FILTER_VALUES`
    (5,000, 1 to 30,000) in all lists (`400 ZN-F215`). A comparison binds one parameter and a list
    one array parameter, so the node ceiling is what keeps a statement inside the protocol's 65,535
    bound parameters and the values ceiling bounds the request and the compile work; a filter at
    both ceilings runs on search, count and group (`the_largest_filter_settings_run_on_every_route`;
    480 KB of compact JSON with seven-digit numbers, measured, inside the default `ZN_BODY_LIMIT_BYTES`
    of 1 MiB; longer values, text ones, can need it raised). The limits are carried on
    the caller's `Ctx` (`zn_engine::compile::FilterLimits`, the old constants as defaults) so every
    channel that compiles a caller filter through `Compiler::scope` uses them; a run as a role (a
    job) compiles under the defaults, as it does for `ZN_COMPANIES_INLINE`, since its filters come
    from module code; a role run that ever takes a filter a user supplied applies the operator's
    limits (`Ctx::with_filter_limits`). Measured on 200,000 rows with an index on the order: the
    nested and the old form give the same plan (`Index Cond: tenant_id = 1 AND a >= 90`, the rest a
    filter, 830 buffers for a page of 7). Built since (SQL-13, 2026-12-20): the query model's
    `Cond::Row` (columns against bound values, rendered only in zn-sql as `("t0"."a", "t0"."id") >
    ($2::int8, $3::int8)`, an empty row refused `ZN-S302`), used by `zn_sql::keyset` when every term
    has one direction and none holds nulls. Measured with `EXPLAIN (ANALYZE, BUFFERS)`, a page of 7,
    index-only scans on `(tenant_id, a, b, c, id)` (and its all-descending twin for the descending
    form): 200,000 rows with seven leading values, cursor at row 190,000: 204 buffers, 18,572 index
    entries filtered and 2.7 ms in the nested form against 4 buffers, none filtered and 0.12 ms as a
    row; at row 100,000 157 against 4; 1,000,000 rows with twenty leading values, cursor at row
    190,000: 441 buffers, 40,001 filtered, 7.5 ms against 4 buffers and 0.1 ms; descending on the
    descending index 436 against 4. The nested form costs the cursor's place inside its leading
    group, the row form costs the page. Where the leading key is nearly unique the two are close (7
    against 4 buffers on 1,000,000 rows with a thousand leading values). `zn-sql/tests/plans.rs`
    asserts the row comparison is the whole index condition with no filter left; statement counts
    do not change (one statement a page, as before).
  - What keyset paging gives under concurrent change: each page is its own statement over the live
    table, so a walk is not one snapshot. While no row the walk covers changes, following `next` to
    the end returns every row exactly once, in order (the tests prove it on real sorts: descending,
    mixed, ties, nulls, microsecond datetimes and decimals). Under concurrent change it guarantees
    only this: no row is returned twice unless its sort key moved past the cursor between pages, and
    no row that existed for the whole walk with an unchanged key is missed; a row inserted or moved
    before the cursor is not seen, a row deleted before it is read is not returned, a row moved from
    before the cursor to after it is returned twice. A consistent full walk (an export) reads one
    snapshot in one job.
  - Lists cut on one record (`GET .../records/{id}`, a write's answer) hold at least `MAX_IDS`
    (1,000) related rows even when `ZN_RELATED_PAGE_MAX` is lower, so a list read whole can be
    written back whole. A list named in `more` was cut: never write it back as the whole set, that
    would drop the rest; change it with the delta form instead.
  - `ref_many` writes (2026-12-11, `waves`): a value is the whole set (`"tags": [1, 2]`, at most
    `MAX_IDS` ids; links the caller can read and did not list are removed) or a delta (`"tags":
    {"add": [3], "remove": [1]}`, each list at most `MAX_IDS`; every other link stays), so a record
    holds any number of links, written a thousand at a time (`tests/answers.rs`: 5,000 links). On a
    create `add` is the whole set and `remove` is refused; an id in both lists, another key or neither
    list is `400 ZN-H402` at its pointer; every id of both lists is checked readable first (`422
    ZN-H411`, one statement per target model for every id the write names of it), so removing
    cannot probe for records either. Neither form ever reads a record's links into the server
    (review of #55): a delta is the delete of `remove`, the look-up of `add` among the links and the
    insert of the rest; a whole set is one `DELETE` of the unlisted links whose target the caller
    can read (`zn_sql::query::KeepLinks`, an `EXISTS` under the target's read scope, over the
    `(tenant_id, source)` key), the same look-up and insert, so its statements do not grow with the
    links held (11 for a `PATCH` over 4,990 links or 1,000, `tests/answers.rs`); a create inserts
    only. The worst delta (`roundtrips.rs`) is 11 statements. The look-up goes once `INSERT ... ON
    CONFLICT DO NOTHING` can be built, which waits for C4b's array writes (the query model has no
    conflict clause today). Logic write sets keep the whole-set form (they carry no `MAX_IDS` cap).
  - The cursor (`records/cursor.rs`): base64url of `{"m": model, "f": related field or null, "o":
    sort fields with `-` for descending, "k": the last row's keys in the record API's JSON form, or
    null to start}`. It is not signed, on purpose: the caller's scope and filter apply to every page
    whatever the cursor says, and the keys are values of fields the caller may sort on (sorting needs
    read permission), so a made-up cursor only moves where a page starts and reads nothing a filter
    could not. A cursor of another model, list or order, or with keys that do not parse for their
    fields, is `400 ZN-H457`; one reused with another filter is not refused (its pages still hold
    only rows of that filter). No anchor-row lookup (an id-only cursor would reveal the order value
    of a row the caller cannot read, and break when the row is gone). base64 is wrapped by zn-auth
    only, so the 30-line codec is our own.
  - Default selection (owner question 2, the recommended default, accepted by the lead for now):
    `search` and `read` without `fields` return the stored columns only, `ref_many` (like `children`)
    only when named; `GET .../records/{id}` and a write's answer keep `ref_many`. `related_limit` is
    50 by default on `search`/`read` (`RELATED_LIMIT_MANY`) and `ZN_RELATED_PAGE_MAX` on one record.
  - Every route states its worst-case cells in `crates/zn-server/tests/roundtrips.rs` (`CELLS`) and
    its statements; a page cut to the budget and a page after a cursor are one statement, a bad cursor
    sends none. Counts: the capped count stops at 10,000 ("10,000+") and `count {exact: true}` is one
    `count(*)` with no cap, so an exact count is always reachable. The byte budget, streaming and
    memory in flight are the dynamic part (C5b, below). H450-H459 are the answers-and-limits block
    (owner question 6, the recommended default, accepted by the lead for now).
  - **Bytes and memory in flight** (C5b, 2026-12-12). Every read (`Db::read`, `Db::read_list`,
    `Db::groups`, `Tx::read`) is answered row by row from the driver's row stream (`RowStream`,
    never collected first), each row counted as the JSON the server writes from it (re-review of
    #67, `db/read/size.rs`): every value exactly as the record API writes it (an integer's digits,
    a float's shortest text, a string with its quotes and escapes, a decimal, date or timestamp as
    quoted text), with its key and punctuation (`"name":` and a comma, the key widths taken once per
    read from the longer of each column's name and the name the server writes it under, carried in
    `query::Read::names`: a field renamed since its column was created keeps its column, so its
    key may be longer), every record's braces (nested and related rows too),
    and, from bounds, what the answer adds around them: a related list's key, the `more` cursor of
    a list that was cut and the page's `next` cursor (names at their longest, 63 bytes, the model
    127; keys counted from the row; base64), a `refs` entry per reference, a `deferred` entry per
    value left out, and the envelope with a `refs` key per join. A group counts `{"key":[],
    "values":[]}`, its values and a `next` cursor holding all of them. The count is never below the
    body: the server compares the two on every answer (`records/json.rs` `Out::body`, logged and
    counted if ever above; every zn-server test fails on one). A `json` value not yet decoded is
    counted by its wire text, which Postgres writes with spaces. A decimal is counted from its
    header without decoding it: a money field is an unconstrained `numeric` (`zn-schema`
    `column.rs`), as are sums and averages, so its text can be far longer than its wire bytes
    (`1e-16000` is 10 bytes and 16,002 characters, Postgres allows 16,383 fraction digits and
    131,072 integer digits); what a row's decimals decode to beyond their wire bytes is worked out
    before decoding (`size::spread`), a row whose decimals alone pass the budget is never decoded
    (but the first, which is fitted from its wire form, its large values deferred), and the rest
    is charged to answer memory before decoding, so no decode spike goes uncharged.
    The page's wire bytes (`Row::raw_size_bytes`, length words included) stay within the budget
    too, so a page of small numbers under short names, whose JSON is smaller than its wire, is
    still bounded in memory. A row whose wire bytes would pass the budget never decodes; one that
    passes it as JSON is decoded, then left for the next page (never the first row):
    - Bytes: a page whose rows would pass `ZN_ANSWER_BYTES` (`DbConfig::answer_bytes`, 16 MiB,
      64 KiB to 1 GiB) ends before the row that would pass it (`ReadRows::cut`, `Groups::cut`),
      and the record API answers `next` from the last row kept, as for a full page (a search, and
      a read of ids even when its ids fit one page). The first row
      always comes: when it alone is over the budget its related lists keep the largest equal
      number of rows that fits (named in `more`), and then its largest values that are not sort
      keys are left out (their own bytes reported, never their content); a page of one related
      list (`Db::read_list`) keeps its first row and defers that row's values first, so its `next`
      always moves on. Nothing is refused for its size (owner, data is never capped). Client
      contract (review of #67): a deferred value reads `null` in its record and is named in a
      top-level side table, `"deferred": {"<field>": {"<record id>": <bytes>}}`, present only when
      a value was left out (search, read, `GET`, a page of one list, and a write's answer), so it is
      never mistaken for a value inside a `json` field and a client writing the record back leaves
      it out instead of sending a marker.
      Deferred values get their own field read route next (substring chunks over keyset or a
      server cursor, its own budget and rule 19 tests; then the marker gains an `href`): until
      then a client reads such a value whole only by raising `ZN_ANSWER_BYTES`. The sort keys,
      ids and joined displays are never deferred, so a row whose keys alone pass the budget is
      answered over it.
    - Memory: every read of a pool shares `ZN_ANSWER_MEMORY` (`DbConfig::answer_memory`, 256 MiB,
      at least six times `ZN_ANSWER_BYTES`, at most 256 GiB) in 64 KiB permits of a `zn_fair::Fair`
      keyed by tenant, a tenant at most half (`db/memory.rs`). The first permit is taken before the
      statement is sent, waiting at most 1 s (`ANSWER_WAIT`), else `ZN-S335`, answered `503
      ZN-H452` with `Retry-After: 1` and nothing sent. A row is charged its wire bytes (the wire
      buffer) plus twice the larger of its wire bytes and its JSON (the decoded values, no larger
      than their JSON text, and the written output) plus 64 bytes a value (`CELL`): before it is
      decoded its JSON is not known and its wire bytes stand in (x 3, `FACTOR`); a first row is
      charged at most the tenant's half (the driver has already buffered it, so it is never refused
      for its size). Once decoded, the charge grows to its JSON (keys, cursors and side table
      entries included, all counted in the row's size) and to the values inside its related lists,
      so the memory held is never below the body written. A numeric value decodes to text about
      twice its wire bytes and is written as much again, so a numeric row holds about five times
      its wire bytes (wire plus 2 x 2 x wire), which the charge counts; a small integer under a
      30-character name is about five times its wire bytes as JSON, also counted. The largest
      answer stays within 3 x `ZN_ANSWER_BYTES` (its JSON and its wire bytes are each at most the
      budget), so the floor of six times keeps a tenant's half holding one. A
      range read on a leased scanner waits up to 1 s for each grow; a point read on a shared reader
      and a `Tx::read` never wait (pipelined neighbours must not stall behind it; a transaction
      holds its locks meanwhile). A grow refused after the first row ends the page there (`next`),
      so memory pressure gives smaller pages, never a refusal once rows came. Every pool takes the
      settings (requests, jobs, and install at start), each with its own memory, so a serving
      process holds at most twice `ZN_ANSWER_MEMORY`. A wave's `Read` items have no byte budget
      yet: they decode after the wave is received, inside the cell budget (`ZN_ANSWER_CELLS`).
    - Logic loads (2026-12-17, RT-5): the rows a logic batch is built from stream through the same
      answer memory (`Tx::select_within`), charged per row as above, a grow never waiting and a
      refused one `ZN-S335` (a batch cannot continue on a next page), held until the load returns.
      Their byte budget is the logic input limit, not `ZN_ANSWER_BYTES`, and the row that passes it
      refuses the batch (`ZN-L612`) instead of ending a page (section 2.1 "Input budget").
    - Release point: the answer's memory travels in `ReadRows::memory` into the response bytes
      (`records/json.rs`, `Bytes::from_owner`): it goes back when the last `Bytes` sharing the
      buffer is dropped, after hyper has written it, not when the JSON is built
      (`crates/zn-server/tests/memory.rs` samples the resident memory of 17 concurrent maximal
      answers against the bound). A write's answer (`read::one`) reads its bytes back as a value.
    - Cut short: a range read cut by the budget, or stopped on this side (a row that does not
      decode, no memory for the first row, a caller gone), drops its scanner (the socket closes,
      the backend stops within the client check, the lane opens a replacement in the background);
      a statement that fails itself keeps its scanner, since the connection has it behind it. A
      point read cut short leaves the rest to the shared reader's connection, which reads and
      discards it, so the reader stays usable (`zn-sql/tests/stream.rs`); a `Tx::read` cut short
      leaves the rest to its writer connection before the transaction's next statement. Cost of
      a drop (review of #67): a new connection measured 4.7 ms on the dev Postgres (pgbench `-C`,
      trust, no TLS); with TLS and SCRAM expect 10 to 20 ms, against a 16 MiB page that takes
      about 130 ms to send at 1 Gbit/s, so under 15% at the default budget and dominant near the
      64 KiB floor. Each drop is counted (`LaneStat::cut_drops`; per tenant with the request
      metrics). Planned (status.md next steps, high priority): stop a cut range read without
      losing the connection, by a portal (`Execute` with a row limit inside a read-only
      transaction, which costs two statements more per page and so needs a budget change) or a
      query cancel (a second connection to the server for the cancel request).
    - One JSON pass: the record API writes each answer straight from the decoded rows into the
      body bytes, no `serde_json::Value` tree between them, with every object's keys in byte order
      and `serde_json`'s escapes, so the bytes are what the tree gave (every response of the
      zn-server test suite is checked to equal its value re-serialized).

- **Request keys** (`Idempotency-Key`, 2026-12-12; owner answers 2026-12-08 and 2026-12-11 A1, B1;
  design kept in the private research notes). A write repeated with the same key acts once.
  - *Where.* `POST .../records`, `PATCH` and `DELETE .../records/{id}`, `POST .../actions/{name}`; any other
    route answers a key with `400 ZN-H470` (reads are idempotent already; a password's body is a secret
    and is never fingerprinted). A key is 1 to `ZN_IDEMPOTENCY_KEY_MAX` bytes (128, 16 to 255) of
    `[A-Za-z0-9._:~+/=-]`; empty, longer, another byte or the header twice is `ZN-H470`, never cut.
  - *Scope and fingerprint.* Unique per `(tenant_id, principal, key)`: another user's or tenant's key gets
    its own claim, never someone else's answer. The fingerprint is `SHA-256(salt || SHA-256(route
    template, path params, raw body))` (each part length-prefixed, `zn_auth::token::sha256_parts`), 16
    random bytes of salt per row against offline guessing of a secret sent in a body. The same key on
    another route, path or body is `422 ZN-H471`. Raw bytes, not canonical JSON: a client retries with
    the bytes it sent.
  - *Storage.* `zn_request_key` (zn-sql `request_key`, framework migration `sql-0003-request-keys`, risk
    R0): `(tenant_id, principal, key)` primary key (exact uniqueness, owner A1: not partitioned, since a
    partitioned key is unique per period only), `salt`, `fingerprint` and `claim` as `bytea` of fixed
    length (`ColumnType::Bytea` and `Check::Octets` joined the DDL model for it; they cross as hex text so
    the value codecs stay text), `status`, `answer` (`jsonb`), `expires_at` (`ZN_IDEMPOTENCY_TTL_S`,
    86,400, 60 to 604,800); FORCE RLS with the one tenant policy; index `(tenant_id, expires_at)`.
  - *Flow* (owner B1: claim first). The claim is the first statement of the write's transaction, sent with
    its `BEGIN` (`Db::open` with the claim as item 0, `Item::Fixed`: a statement only zn-sql builds):
    `INSERT ... ON CONFLICT DO UPDATE` that takes a new or expired key and returns a live one unchanged
    (`ours` false). A live row with the same fingerprint rolls back and replays; another fingerprint is
    `ZN-H471`; a row held by a transaction still running is waited for up to
    `ZN_IDEMPOTENCY_CLAIM_WAIT_MS` (500, 10 to 5,000), then `409 ZN-H472` with `Retry-After: 1`. The wait
    is the opening's `lock_timeout` (`Opening::lock`, in the `BEGIN` text: no statement more); once its
    row is taken the claim sets `lock_timeout` back to the session's own value (`pg_settings.reset_val`,
    the lane's) in the same statement, so the write after it waits with the writers' bound. A burst of
    repeats therefore answers `409 ZN-H472` within the claim wait instead of holding writers into
    `503 ZN-H452`; the client retries with the same key and gets the replay. On a replay the claim's
    `ON CONFLICT DO UPDATE` writes a row version that the rollback discards (one dead tuple per replay,
    vacuumed like any other; the live row is never changed). The write runs as before; the finish, the last item before
    `End::Commit` (`Tx::finish`), stores the answer on the claimed row and calls `zn_guard` (`ZNV01`) when
    it matches no row, so a key never commits without its answer. A failed write rolls its claim back:
    only committed outcomes replay, a retry after a `4xx` runs again.
  - *What is stored.* A pointer, never field values (rule 11): a create's `{model, id, made}` with
    `made` the names of the `children` fields it gave (bounded by the model, never by the data: a create
    of any size is never refused for its key, data is never capped), an update's `{model, id}`, nothing
    for a delete, an action's answer (ids and messages) up to `ZN_IDEMPOTENCY_ANSWER_BYTES` (65,536, 1,024
    to 1,048,576; over it `422 ZN-H473`, rolled back, never cut; actions only, since only their answer
    is stored whole). A replay reads the record again as the caller with the code a first answer uses,
    a create's children through those names (a list longer than `ZN_RELATED_PAGE_MAX` continues in
    `more`, as any read), so a record the caller can no longer read answers `{"id"}` (rule 9), and
    carries `Idempotent-Replayed: true`. A replay of an update, a delete or an action tells the principal
    cache again about the models written, as the first attempt did. A finish that fails is a `500`
    only when its guard fired (`ZNV01`, a bug); a timeout or a lost connection there is the database's
    answer (`ApiError::db`). A keyed request refused before its claim (body, access, links) looks its
    key up once on a point reader (failure path only) and replays a committed request with the same
    fingerprint, so a retry replays even after access changed.
  - *Lost commits.* `ZN-H455` now says to repeat with the same key: the retry replays when the first
    attempt committed and claims afresh when it did not, exactly. A keyed write ends with `Tx::finish`
    instead of `Tx::commit`, so it does not get the spawned-commit protection (a cancelled caller cuts the
    pipeline, the dropped connection rolls back what has not committed, the deadline answers `ZN-H455`);
    the key resolves that outcome, tested with a commit held past the request deadline and retried.
  - *Retention.* The per-tenant framework sweep (`zn.sweep`) deletes one batch of
    `ZN_IDEMPOTENCY_SWEEP_BATCH` (1,000, 100 to 10,000) expired keys through `(tenant_id, expires_at)` (a
    materialized CTE, `FOR UPDATE SKIP LOCKED`); a full batch enqueues a follow-up `zn.sweep` job for
    the keys alone (`{"keys": true}`, keyed by the job's id so a retry adds none), committed with it.
    Each batch commits in its own short job transaction, and a backlog drains under the tenant's fair
    share of the job lane. An expired key not yet reached is inert (the next claim takes it over). No
    cross-tenant scan, so not `zn maintain` (rule 8).
  - *Security.* Admission and sign-in run before the claim; a lookup is always inside the caller's own
    tenant and user, so neither key nor fingerprint is a secret (no constant-time compare needed); logs
    carry the tenant, the route and the first 8 hex digits of the key's SHA-256, never the key; the
    `Debug` of `KeyRef` and `Fixed` shows neither the key nor any bound value.
  - *Metrics* (rule 20). `AppState::key_meter` (`KeyMeter`, `KeyStat`) counts per route:
    claims taken, replays (after the claim or after a refusal before it), mismatches (`ZN-H471`),
    in-flight refusals (`ZN-H472`) and the time spent opening keyed transactions (the claim's wait
    included). A fixed array of four routes, never a map keyed by tenant (review 2026-12-19: the old
    per-tenant map grew with every tenant that sent a key and was never pruned); the tenant stays on the
    request line. Exported as `zn_idempotency_requests_total{route,outcome}` (outcome `claimed`,
    `replayed`, `mismatched`, `in_flight`) and `zn_idempotency_claim_seconds_total{route}`; one short
    lock per count. Claims and replays run on the primary
    (writers, point readers), never a replica. Jobs use their own keys (section 2.3).
  - *Budgets* (rule 17, `roundtrips.rs`): a keyed create, update, delete or action sends 2 statements more
    (claim, finish) and no round trip more (the claim's wait rides in the `BEGIN` text); a replay sends the request's own checks before the claim (an
    order create's three link checks, an action's readable check, nothing for an update of plain fields
    or a delete), then `BEGIN` with the claim, then the rollback beside the answer's read: one round trip
    each (an order create 8 statements and 5 round trips, an update 5 and 2, a delete 4 and 2, an action
    5 and 3); a key reused for another request is the checks, the claim and the rollback; a keyed request
    refused before its claim sends 1 statement more (the look-up). A failed create with unique
    conflicts sends 1 statement more after its rollback. Unkeyed budgets are unchanged.
- **Unique conflicts per row** (2026-12-12, owner answer 5 of 2026-12-08; C1 of 2026-12-11: creates now,
  multi-row updates later). After a create (a record with `children`, an action's write set) fails on a
  unique rule (`23505`) and rolls back, one statement on a point reader (`zn_sql::collisions`,
  `Db::collisions`) tells which rows collide: per unique rule of every model the write created rows of,
  one `UNION ALL` branch over the rows as arrays (`unnest(...) WITH ORDINALITY`, one parameter per key
  column, the same text for 2 rows and 1,000), an `EXISTS` probe of the tenant-led unique index per row
  and a window over the key for repeats inside the request; NULL key columns never collide (`NULLS
  DISTINCT`); arrays are cast to the values' type, so `1.0` = `1.00`. `409 ZN-H416` gains `conflicts`:
  `{pointer, rule, fields, with}` per row, `with` `"existing"` or the pointer of the first earlier row
  holding the values; the pointer names the row's first rule field the request gave (not a child's
  inverse the server fills). Never the other record's id or any value (rule 9). No row to blame (it went
  away meanwhile): an empty list and the fix "try again". The happy path sends nothing more; the failure
  path one statement.
- **The page first** (2026-12-17, P1 of the measured review of 2026-12-16). A screen's read cuts its page of
  root rows before it joins anything: `FROM (SELECT "t0".* FROM <root> AS "t0" WHERE <tenant, filter> ORDER BY
  ... LIMIT ... OFFSET ...) AS "t0"`, then the `ref` joins, the nested arrays and the select list over that
  derived table under the root's own alias, and the order applied again over at most one page (a join may
  reorder). Reason: with the join and the laterals in the same level as the sort, Postgres may build every
  matching row's display names and child arrays before it sorts and cuts. Measured on a scratch database
  (one tenant of 400,000 orders, 2,000,000 lines, 100,000 contacts; the scoped statement as rendered, one
  display join, lines nested with their cap): an unindexed sort with a limit of 50 ran the lines lateral 400,000
  times (7.8 s, 2.0 million buffers); cut first, 50 times (0.27 s, 13,000 buffers); with a filter keeping a
  third of the orders, 3.0 s against 0.13 s; a limit of 1 the same. An indexed order is unchanged (1.2 ms both).
  The cut applies only when it cannot change the answer: the read has a limit, every sort term is a root column
  (the engine sorts on nothing else) and no root join is inner (an inner join drops rows, so it must run before
  the limit). Otherwise the one-level form stays. The filter is written with only the root alias in scope (a
  join's alias in it is `ZN-S309`), the parameters are the same in both forms, and the count lateral is
  untouched. Round trips are unchanged (one statement); the budgets in `roundtrips.rs` hold.
- **Tie-break and nulls of a descending order: design** (2026-12-20, SQL-14, lead under autopilot; built
  2026-12-20 as designed, see *As built* at the end). Today the compiler ends every order in `id ASC NULLS LAST` and
  sorts every term `NULLS LAST`, so `order: ["-d"]` compiles to `d DESC NULLS LAST, id ASC NULLS LAST`: mixed
  directions, hence the nested keyset (not the row comparison of "Continuations"), and served only by an index
  built `DESC NULLS LAST` (section 5 "Indexes for declared paths", *Direction*). The queue's first proposal,
  appending `id` in the last term's direction, gains nothing alone on any index the planner builds (measured,
  below): Postgres 18 matches an index to an order by each term's direction and nulls placement and never uses
  `NOT NULL` to ignore the placement, so a backward scan of an ascending `(tenant_id, d, id)` gives `d DESC NULLS
  FIRST, id DESC NULLS FIRST`, and `d DESC NULLS LAST, id DESC NULLS LAST` still sorts every row of the tenant.
  The gain needs the placement too. Decided:
  - *Tie-break*: the appended `id` is descending when every term the compiler keeps is descending, else
    ascending. Not the last term's direction: a mixed order keeps the nested form whatever `id`'s direction (a
    row comparison has one direction), so following the last term would change the cursors and order indexes of
    every mixed order ending in a descending term and gain nothing. The rule reads directions only, never
    `required`, so making a field optional never moves `id` or a cursor (it does move the order index of an
    all-descending order of that field: its ascending twin is replaced by `(x DESC NULLS LAST, id DESC NULLS
    LAST)`, one concurrent build in expand and the twin dropped in contract, below); a nullable all-descending order
    (`ordered_at desc` alone) takes `id DESC` as well, which is also what a reader of a newest-first list
    expects (the newest record first among equal values). An order the caller ends in `id` keeps the caller's
    direction, as today (`["-d", "id"]` stays mixed). The terms counted are those the compiler keeps (a `ref`
    term of the default order left out for a caller who cannot read every target does not count). A related
    list takes the same rule: it pages in its target's default order through the same compiler
    (`records/graph.rs`, the related rows' order), so its tie-break, placement and cursors change exactly as a
    search's.
  - *Nulls*: every term stays `NULLS LAST` (nulls last in both directions is the product rule), except in an
    order whose every term, `id` included, is descending and never holds nulls (the nullability
    `zn_sql::keyset` uses: `id`, `version`, `created_at`, `updated_at` and a required field never; `created_by`,
    `updated_by` and an optional field may). Such an order is sorted `NULLS FIRST` on every term. No row holds a
    null there, so the rows and their order are the same, and the order becomes the exact reverse of its
    ascending twin, which a backward scan of any ascending index on its columns reads with no sort: the primary
    key for `-id`, the path index `(tenant_id, x, id)` of a filter on `x`, the order's own index. Only that
    class changes: a mixed order with a required descending term keeps `DESC NULLS LAST` and its index, since a
    new placement there would rebuild its index and serve nothing new. The nullability moves into one zn-engine
    function that the compiler, `paths` and zn-server's `records/cursor.rs` (which holds the list today) all
    read, so they never disagree.
  - *Which orders change*: an all-descending order of never-null terms (`-id`, `-created_at`, `-x` on a
    required `x`): `NULLS FIRST` and `id DESC`, so the row comparison (SQL-13) on a backward scan. An
    all-descending order with a nullable term: `id DESC NULLS LAST`, the nested form as before. Every other
    order: unchanged, statement text and plans.
  - *Cursors*: a cursor names its compiled order with `id`'s direction (`"o": ["-d", "id"]`,
    `records/cursor.rs`), compared whole before any statement. So a cursor taken before the change of an order
    whose appended `id` flips (an all-descending order not ending in `id`, a related list's included) no longer
    matches (the order is `["-d", "-id"]` now) and answers `400 ZN-H457` with the
    fix "start again without after", never a page: no wrong page is possible, and the client reads the first
    page again (nothing is capped; the walk restarts). No version byte is needed, the order list is the
    version. Not done: serving an old cursor in its own order, a special case kept forever since cursors never
    expire (a client may still send `["-d", "id"]` to keep the old order). "Sort terms" (2026-12-17) did the
    same. A field's nulls placement is named in the cursor (`"-x nulls first"`, added at review): it moves
    no row of one release, but it follows the field's `required` flag, and the planner drops `NOT NULL` in
    expand, so while a field made optional rolls out an instance still reading it as required sorts `-x`
    nulls first and a new one sorts it nulls last with the same `["-x", "-id"]`; a page ending on a null
    row would then skip every row with a value. Named, the two orders differ and refuse each other's
    cursors (`ZN-H457`, sent before any statement), and `zn_sql::keyset` also reads a null key under
    `NULLS FIRST` as "every value follows" whatever the column's nullability says. A system column's
    placement follows its name alone and is never named. The cost: a caller's order already ending in
    `-id` after a required field (`["-title", "-id"]`) now names the mark, so its cursors taken before
    answer `ZN-H457` once. Every other cursor keeps working, `-id` alone, `-created_at` then `-id` and an
    order ending in `-id` after a nullable field included: their `"o"` is unchanged. During a rolling deploy, of this change or of a field made optional, a walk
    crossing an old and a new instance answers `ZN-H457` either way, never a wrong page. One case stays
    open: while a field is made optional, an old instance still reads it as never null and its own pages of a
    `NULLS LAST` order skip the rows that turned null meanwhile, a cursor it writes and reads itself ("Keyset
    pages split by runs" below, *A field made optional during a rolling deploy*, with the fix recommended).
  - *Indexes*: the planner keys an order index by column and direction (`PathColumn`, `desc` meaning `DESC
    NULLS LAST`), and that set of keys does not grow. The class is decided on the full order the compiler
    keeps, never on the terms the index holds: `paths::orders` cuts an order's index at its first term no index
    may hold (`Order::terms`), while the compiler sorts on every term, so `["-a", "s"]` with a required `a` and
    an unbounded string `s` compiles mixed (`a DESC NULLS LAST, s, id`) and keeps today's `(tenant_id, a DESC
    NULLS LAST, id)`, which serves its first term; reading the cut terms (`-a` alone) would build the twin `(a,
    id)`, which serves `a DESC NULLS FIRST` and not that order: a regression. An all-descending order of
    never-null terms gets its index built as its ascending twin, every column ascending (`(tenant_id, x, id)`), read backward: the same
    key and name (`<table>__x__px`) as a filter's path index on `x`, so the two share one index. `-id` alone
    needs none (the primary key), so the `(tenant_id, id DESC NULLS LAST)` built today for a default order `-id`
    is dropped. An all-descending order with a nullable term gets `id DESC NULLS LAST` where it had `id`. Every
    other order index stays. The change rides the planner as it is: a changed key builds the new index
    `CONCURRENTLY` in expand (R1 on a table that may hold rows) and drops the old one in contract, once per
    model table (tenants share it, `tenant_id` leading), never blocking writes (rule 18); a plan that changes
    path indexes is a change of its own, so a database gets it on its next `zn migrate` with an unchanged
    target. No new kind of key and no install state change (`PathColumnName` stays), so an older instance
    still reads the state. No default order in `modules/` or `spec/examples/` is all-descending (the one
    descending order, the sales order's `ordered_at desc, number`, is mixed), so no shipped index changes and
    the install budgets in `zn-schema/tests/paths.rs` stay. For a module that has one: one concurrent build per
    affected order per database, one read of the table (as for adding a default order), and one drop in the
    contract; none when a filter's index already holds the key. So the backward scan does make the index
    change unnecessary for every all-descending order of never-null terms, but only because the compiler also
    writes their placement `NULLS FIRST`; with `id` following the direction alone, each would need a new `(x
    DESC NULLS LAST, id DESC NULLS LAST)` index.
  - *Measured* before building (rule 20; Postgres 18.7 of `dev/compose.yaml`, a scratch database removed after,
    parallel workers off, `EXPLAIN (ANALYZE, BUFFERS)` of `SELECT id ... WHERE tenant_id = 1 [AND keyset] ORDER
    BY ... LIMIT 50` as the compiler would write it): 1,000,000 rows of tenant 1 and 1,000 of tenant 2, `d date
    NOT NULL` with 1,000 values (1,000 ties each), the primary key `(tenant_id, id)` and the path index
    `(tenant_id, d, id)`. A caller's `order: ["-d"]` today (`d DESC NULLS LAST, id ASC NULLS LAST`): a
    sequential scan of the tenant and a top-N sort, 7,272 buffers, 191 to 247 ms; with `id DESC NULLS LAST`
    alone the same plan, 239 ms; with `NULLS FIRST` as decided, an index-only backward scan, 8 buffers and 0.16
    ms, and a page deep in a tie group, the row comparison its whole index condition, 4 buffers and 0.08 ms.
    `-id` alone: `id DESC NULLS LAST` sorts every row (220 ms), `id DESC NULLS FIRST` scans the primary key
    backward (0.05 ms). A default order `-d` on today's `(tenant_id, d DESC NULLS LAST, id)`: the nested form
    filters the cursor's place inside its group, 6 to 9 buffers with 1,000 ties; with 20 values (50,000 ties
    each, a second table) 229 buffers, 45,001 entries filtered and 8.4 ms, against 4 buffers, none filtered and
    0.08 ms for the row comparison on the backward scan of `(tenant_id, e, id)`. Statement counts do not change
    (one per page).
  - *Toolkit* (section 12): database index applies (one ascending index serves both directions, the `-id` index
    goes, a filter and an order share one); monitoring applies (the plans above are the numbers, statement
    counts stay and `roundtrips.rs` asserts them); load balancer applies to a rolling deploy (old and new
    instances refuse each other's cursors with one defined answer, and the install state is unchanged);
    sharding: `tenant_id` still leads every index and the backward scan keeps its equality. Caching, queues,
    pub/sub, streams, websockets, rate limiting, replication, transactions, idempotency and the rest do not
    apply: a read's sort text and an index key change, with no new state, transport or boundary.
  - *Build plan* (size M, one Rust builder, no new error codes): zn-engine `compile/order.rs` (the tie-break and
    the placement), the shared nullability (a function at the end of `registry.rs` over a field's `required`
    and the system columns), `paths.rs` (`orders`: `id`'s direction by the same rule and the ascending twin;
    `needs`: a term of such an order counts ascending, so its cover and `ZN-E330` follow the index actually
    built; both decide the class on the full order, never on the cut `Order::terms`); zn-server `records/cursor.rs` (`key_of` reads the shared function; the format stays). Nothing in
    zn-sql (the renderer writes `NULLS FIRST`, `keyset` already reads `nulls_first`) or zn-schema (keys as
    before). Tests: compile tests for `["-a"]` and `["-a", "-b"]` on required fields (`NULLS FIRST`, `id
    DESC`), `["-n"]` nullable (`NULLS LAST`, `id DESC NULLS LAST`), `["-a", "b"]` and `["a", "-b"]`
    (unchanged, `id ASC`), `["-a", "id"]` and `["-a", "-id"]` (the caller's `id` kept); `paths` tests for each
    class, `-id` alone (no index), the share with a filter's index, the drop of `(tenant_id, id DESC NULLS
    LAST)`, `["-a", "s"]` with an unbounded `s` (today's `(a DESC NULLS LAST, id)` kept, no twin) and a required
    descending field made optional (the twin replaced by `(x DESC NULLS LAST, id DESC NULLS LAST)`); a zn-install upgrade test (a state holding the old descending index: expand builds the twin,
    contract drops the old, a second run sends nothing); `zn-sql/tests/plans.rs` at 50,000 rows like its other
    plan tests (a backward scan, the row comparison as the whole index condition, no `Sort`, on the ascending
    path index and on the primary key); `zn-server/tests/answers.rs` beside the SQL-13 proof (`order: ["-x"]`
    on a required field sends `DESC NULLS FIRST` and the row comparison, on an optional one the nested form;
    an old cursor `["-x", "id"]` answers `ZN-H457` and sends no statement). Mutation targets: "every term
    descending" turned into "the last term" (caught by `["a", "-b"]`) or "any term" (caught by `["-a", "b"]`);
    the never-null check dropped (caught by `["-n"]`); the placement applied to a mixed order (caught by `["-a",
    "b"]` on a required `a`); the twin built for a nullable or mixed order; the class read from the cut
    `Order::terms` instead of the full order (caught by `["-a", "s"]`); the `-id` skip removed. Docs in the
    same change: this section's "Continuations" and "Sort terms", section 5 *Direction* and "One index per
    default order", the comments on `paths::Need::desc` and `zn_sql::ddl::Index`, and `docs/status.md`. Bench
    baselines move only if a bench compiles an order (then `tools/bench.py update`, with the reason).
  - *As built* (2026-12-20): the shared nullability is `zn_engine::registry::never_null` over a
    `SortColumn` (a field's `required`, or a system column by name), read by the compiler
    (`compile/order.rs`), `paths` (`Index::order_class`, over the full kept order) and zn-server's
    `records/cursor.rs`, which names a field sorted nulls first in the cursor's order (`"-x nulls
    first"`, *Cursors* above). `paths::orders` now also keeps the terms the compiler keeps (a field's first
    term, nothing after `id`): it had put a repeated column, or terms after `id`, in the index, which
    no compiled order sorts on. zn-sql's one code change is the keyset reading a null key under
    `NULLS FIRST` as "every value follows" (review); zn-schema's code did not change (the planner
    builds, shares and drops by key as before); zn-install's upgrade test holds a
    `(name DESC NULLS LAST, id)` index and gets `(name, id)`, built concurrently in expand, the old
    one dropped in contract, a second run sending nothing. Measured again on a scratch database
    (Postgres 18.7 of `dev/compose.yaml`, removed after; 1,000,000 rows of tenant 1 and 1,000 of
    tenant 2, 15,397 heap pages, `d date NOT NULL` with 1,000 values, the primary key and
    `(tenant_id, d, id)`, parallel workers off, `SELECT id, d, title ... LIMIT 50`): `-id` from a
    sequential scan and top-N sort of the tenant, 15,400 buffers and 484 ms, to the primary key
    backward, 8 buffers and 0.10 ms; `-d` from 15,400 buffers and 339 ms to the path index backward,
    54 buffers (50 rows on as many heap pages) and 0.11 ms; a page deep in a tie group, the row
    comparison the whole index condition, 54 buffers and 0.15 ms. Statement counts unchanged
    (`roundtrips.rs`); `zn-sql/tests/plans.rs` proves the backward scans at 50,000 rows.
- **Keyset pages split by runs: design** (2026-12-20, P1 point 4 of the measured review of 2026-12-20, lead under
  autopilot; built in its own pull request after SQL-14, 2026-12-20, as designed, see *As built* at the end). A continued page costs its depth wherever the keyset is
  not one index range. Under a nullable first term ("Continuations": a row comparison cannot hold its nulls, so
  the leading range is left out) the scan starts at the tenant's first row and filters every row before the
  cursor: the review's sales order list (`-ordered_at`, then `number`) read 513,772 buffers in 248 ms 511,000 rows
  deep. A cursor inside the null group has `ordered_at IS NULL` as its range and filters the null group up to the
  cursor. A mixed order (`-a, b` on a required `a`) has the leading range `a <= v` and filters the cursor's tie
  group up to the cursor: 10,194 buffers and 28 ms 35,000 rows into a group of 50,000. The rows after a cursor are
  always a few index ranges, one after the other; the fix is to read each one where it starts. Decided:
  - *Runs*: the compiled order is cut into runs, each a stretch of consecutive terms with one direction and no
    nullable term; a nullable term is a run of its own. The last run always ends in `id` (never null). The sales
    order's `ordered_at DESC NULLS LAST, number, id` is `[ordered_at]`, `[number, id]`; `-a, b` on a required `a`
    is `[a]`, `[b, id]`; an order of one direction and never-null terms (SQL-13, SQL-14) is one run.
  - *Branches*: the rows after the cursor are, in index order, for each run from the last back to the first: the
    rows whose earlier runs equal the cursor's values (`c = v`, `c IS NULL` for a null value) and whose run is
    after its values (one comparison for one term, the row comparison of "Continuations" for more, `>` or `<` by
    the run's direction); then, for a nullable run whose value is not null, the rows with the same equal prefix
    and the column null. Every compiled order that reaches the split sorts its nullable terms `NULLS LAST` (SQL-14
    sorts `NULLS FIRST` only an all-descending order of never-null terms, which is one run and never splits), so
    in both directions the values come first (ascending smallest first, descending largest first) and the null
    group after them; a cursor whose value is null has nothing of that term after it but the rest of its null
    group, so that run gives no branch and the later prefixes hold `IS NULL`. Were a nullable term ever sorted
    `NULLS FIRST`, its null branch would come before its value branch, and a cursor in the null group would have
    every value after it (`IS NOT NULL`): the same rule read in index order, kept in the function and its tests.
    The sales order list gives three branches for a cursor among the dates (`ordered_at = v AND (number, id) > (n,
    i)`, then `ordered_at < v`, then `ordered_at IS NULL`) and one for a cursor in the null group (`ordered_at IS
    NULL AND (number, id) > (n, i)`). Each branch is one range of the order's index: equalities on a prefix, then
    one range. The branches are disjoint and their union is exactly today's nested condition, so the rows, their
    order and the place of every null are the same.
  - *Statement shape*, still one statement (rule 17): one branch (the cursor in the null group, any single-run
    order) is written where the keyset is today, `AND <branch>`, so an order of one run renders exactly as now.
    Several branches go into the page the read cuts first ("The page first"): a chain of common table expressions,
    `WITH "zn$b0" AS MATERIALIZED (SELECT "t0".* FROM <root> AS "t0" WHERE <tenant, scope, filter> AND <branch 0>
    ORDER BY <order> LIMIT n), "zn$r1" AS MATERIALIZED (SELECT n - (SELECT count(*) FROM "zn$b0") AS "r"), "zn$b1"
    AS MATERIALIZED (... AND <branch 1> ORDER BY <order> LIMIT (SELECT "r" FROM "zn$r1")), ... SELECT * FROM
    "zn$b0" UNION ALL SELECT * FROM "zn$b1" ...`, as the derived table `"t0"` the joins and nested arrays read;
    the order applied again over the page (as today) puts the rows in order. Each branch's limit is what the
    branches before it left of the page: `zn$r1 = n - count(zn$b0)` and `zn$r(i) = zn$r(i-1) - count(zn$b(i-1))`
    for every later branch, each count over at most the rows that branch kept. So the union is exactly the first
    `n` rows after the cursor by SQL's own rules, whatever order the plan returns them in, and a branch whose
    limit is 0 is never run (its `Limit` returns before it reads: "never executed" in the plan). A page that
    crosses from one group to the next (the last dates, then the first nulls) fills from each branch in turn.
    Measured and not chosen: a plain `UNION ALL` with an outer `ORDER BY ... LIMIT` (Postgres plans a `Merge
    Append`, which reads the first row of every branch before it returns one: with the filter `state = confirmed`
    the null branch, holding no confirmed order, read the whole null group of 500,000 rows, 19,976 buffers and 284
    ms), and a `UNION ALL` with only an outer `LIMIT` (it relies on the order of an `Append`, which SQL does not
    promise). The filter is rendered once and its text pasted into every branch, and each cursor value is bound
    once and its placeholder reused, so the parameters are those of today's nested form or fewer (`k` cursor
    values against up to `2k`); the text grows with branches times the filter, and so does the planning (below).
    The count lateral keeps today's nested condition (the rows from the cursor on, unchanged). A read with an
    `offset` (never with `after` on the record API) and a page not cut first keep the nested form.
  - *Where it applies*: the root page of a search. The split is cut at a boundary: the first `L` runs are split
    and every term after them stays in one last branch, the equalities of those runs then today's nested form over
    the rest (`zn_sql::keyset` over the tail, with its leading range when the tail's first term is never null).
    `L` is the number of leading runs an index the planner builds holds, lowered while the branches would pass
    `ZN_KEYSET_SPLIT_BRANCHES` (below); `L = 0` is today's nested form, one branch, and when every run is held and
    within the budget the tail is the last run itself. An index holds a run when its key after `tenant_id` starts
    with every term of the order up to the end of that run, term by term the same column, direction and null
    placement as the compiler writes them (and, when those runs are the whole order, `id` last in its direction),
    or when its key read backward does (the ascending twin SQL-14 reads backward for an all-descending order of
    never-null terms: an old instance's cursor whose value is null on such a `NULLS FIRST` term splits that
    one-run order into `x IS NULL AND id < v`, then `x IS NOT NULL`, both ranges of the twin read backward). The
    keys are those `paths` plans: a model's default order index, a filter's path index `(column, id)`, the primary
    key (`id` alone, one run). The cut is a speed choice only: every branch, the tail included, is part of the
    same predicate, so no row is ever left out (data is never capped).
  - *What the orders left nested cost*: an order whose first run no index holds (a caller's order on a column with
    no index of its own, or a declared order whose first term the planner cannot index, `ZN-E330`) keeps today's
    cost, a scan and a top-N sort of every row the scope and filter keep, the first page as well, which the split
    cannot change (each branch would be a scan of its own). A declared order the planner cuts (`Order::terms`
    stops at its first unindexable term) has its held leading runs split and the rest in the tail: `["-a", "s"]`
    with a nullable `a` and an unbounded `s`, index `(a DESC NULLS LAST, id)`, splits `[a]` and keeps `s, id`
    nested inside each branch, so a page costs the tie group of `a` it lands in (an incremental sort of that
    group) instead of every row before the cursor. Measured (1,000,000 rows, half with `a` null, 500 rows per
    value, `s` random text): 400,000 rows deep 11,031 buffers and 77 to 85 ms nested against 35 and 0.6 ms split;
    a page crossing into the null group, which is itself one tie group of 500,000 rows that the page must sort,
    26,528 and 310 to 333 ms against 12,796 and 164 to 193 ms. So such an order is split up to what its index
    holds rather than left out, but its cost still grows with the data (rule 18): a page costs the tie group it
    lands in, so every page inside that null group sorts the whole group again (about 180 ms here wherever the
    cursor sits) and walking the group costs its pages times its size. `zn check` already warns on such an order
    (`ZN-E330` names the term the planner cannot index, where its index stops), and the remedy is the author's:
    `index: true` on that field, or a string with `max` at most 600, so the index holds the whole order and every
    page is a range again. A read of listed ids keeps the nested form (its page is at most its ids). Related lists
    keep it: their rows are reached through the parent and no index on `(tenant_id, inverse, <order>)` exists to
    split on (a follow-up if a list is ever measured deep). `group` keeps it: a group page aggregates every row
    after its cursor, which costs more than the start.
  - *Composes with SQL-13 and SQL-14*: an order of one run (one direction, never null: the row comparison, and an
    all-descending one on the backward scan of its ascending twin) is one branch, rendered as today. A mixed order
    with required terms (`-a, b`) is two: `a = v AND (b, id) > (vb, vi)`, then `a < v`. A run of several
    never-null terms is one branch whatever its length, so `["a", "b", "-c"]` on required fields, where the
    compiler ends the mixed order in `id` ascending, is `[a, b]`, `[c]`, `[id]`: `a = va AND b = vb AND c = vc AND
    id > vi`, then `a = va AND b = vb AND c < vc`, then `(a, b) > (va, vb)` (corrected while building: the design
    had `[c, id]`, which would need `id` descending).
  - *N terms and the planning budget*: every run is a branch, plus one per nullable run with a value, so an order
    of `m` runs gives at most `2m - 1` branches (the last run never null), and Postgres holds at most 32 columns
    in an index, `tenant_id` and `id` among them, so at most 30 terms before `id` and 61 branches. Stopping at the
    first term would leave a page deep in a large tie group of a later nullable or turning term costing its depth,
    which grows with the data (rule 18); the split's cost grows with its branches instead, and it is paid on every
    page: a search is an unnamed statement planned on every call (`zn-sql/src/db/prepared.rs` prepares only point
    reads by id, decisions 8 "Round-trip budgets as built"), so nothing is cached between pages. Planning grows
    with the branches times the scope and filter text, each branch holding both. Measured (Postgres 18.7, 200,000
    rows, nullable terms of three values, eight indexes on the table, load about 3, the median of four runs after
    a warm-up), planning of the split against the nested form: with no filter 3 branches 0.6 ms against 0.2, 9
    branches 1.9 against 0.4, 17 4.1 against 0.9, 33 9.6 against 2.0, 61 30 against 4.6; with a scope (`company =
    ANY(..)` and an `EXISTS` over a membership table) and a filter of 200 nodes (`ZN_FILTER_NODES`, twenty groups
    of ten conditions), 3 branches 4.1 ms against 1.3, 9 12 against 2.0, 17 24 to 38 against 3 to 4, 33 49 to 52
    against 5, 61 106 to 108 against 8 to 9; execution meanwhile 0.5 to 14 ms split against 25 to 97 ms nested.
    Hence a named operator setting, `ZN_KEYSET_SPLIT_BRANCHES`: 9 (1 to 61; 1 sends today's nested form), the most
    branches one page sends. At the default the worst planning measured is 22 to 26 ms: 30 nullable terms at the
    filter ceiling, cut to four split runs and a long nested tail (an order of four nullable runs split whole
    plans in 12 ms there, 2 ms with no filter), and every order shipped today (the sales order: three branches,
    0.3 to 0.6 ms of planning; three branches at the filter ceiling plan in 4 ms) is split whole. Above it the
    leading runs are split while the branches stay within it and the rest is the tail branch (above): 30 nullable
    terms at the filter ceiling with a budget of 9 planned in 22 to 26 ms and ran in 9 to 11 ms (421 buffers),
    against 9 ms and 80 ms (45,543 buffers) nested and 106 to 119 ms and 14 ms split whole; with a budget of 3, 12
    ms and 21 ms. A speed fallback only, never a cap on rows. A possible follow-up, not done: a budget weighted by
    branches times filter nodes, since planning grows with both, which would split longer orders whole when the
    filter is small; 9 branches stays until a case asks for it. Not done: skipping the split for a shallow cursor.
    How deep a cursor sits is not known without reading (a probe would be a second statement, rule 17), and near
    the top the split costs about what the nested form does (the sales order 100 rows in: 11 buffers against 21,
    planning 0.3 to 0.6 ms against 0.6 ms); the budget bounds the rest. The page is still `limit` (`ZN_PAGE_MAX`),
    every branch is read at most once (materialized), at most `n` rows are held in all, and the read's statement
    timeout is the one it has today.
  - *Indexes*: none new and none changed. Every split branch is an equality prefix and one range of the index that
    already holds its runs (the tail of a cut order reads a range of it and sorts the one tie group it lands in):
    the default order's index (section 5 "One index per default order": every term in its direction, a descending
    one `DESC NULLS LAST`, then `id`), whose `NULLS LAST` placement is the compiler's, so `c IS NULL` and `c < v`
    are both index conditions on it (measured: `Index Cond: (tenant_id = 1) AND (ordered_at IS NULL) AND
    (ROW(number, id) > ROW(...))`). Rule 18's index for every declared sort holds as before; an order no index
    holds is not split.
  - *Old cursors*: read correctly, never refused. The cursor already says which group it is in (its key is `null`
    for a null value) and names the same compiled order (`"o"`, where SQL-14 names a field sorted nulls first,
    `["-title nulls first", "-id"]`, a system column never); the split adds nothing to its format or its order,
    and the predicate is the same, so a cursor taken before the change gives the same page after it, and a walk
    across an instance that splits and one that does not reads every row once. Refusing them (`ZN-H457`) would
    restart every open walk for nothing.
  - *A field made optional during a rolling deploy*: expand drops `NOT NULL` before the instances of the old
    release stop, so for a while the column may hold nulls (written by new instances) while old instances still
    read the field as required. The branches are built from the cursor as well as the registry, as `beyond` does
    after the fix of #133's review: a term whose cursor value is null always ends its run there (a row comparison
    cannot hold a null) and its later prefixes hold `IS NULL`; a term sorted `NULLS FIRST` with a null value gets
    the branch `x IS NOT NULL` after its null group, whatever its declared nullability. So a page an old instance
    serves after its own null row (a nulls-first order, where new nulls sort first) continues through the values
    instead of stopping at `x IS NULL AND id < v`, and a nulls-first cursor that reaches a new instance, which
    sorts the field nulls last and so names it without the mark, answers `ZN-H457` (read the first page again).
    What stays open, with or without the split, and drops rows against rule 18: an old instance gives a never-null
    term no null branch and may fold it into a row comparison, so its pages of a `NULLS LAST` order skip the rows
    that turned null during the window, and its count skips them too. A cursor mark cannot close it, since the old
    instance both writes and reads that cursor; a cursor read by a new instance continues with the null branch, so
    only pages served by old instances miss those rows. The split neither widens nor closes it (today's nested
    form has no `IS NULL` arm for a required field either). Its real constraint is timing: the old instances must
    treat the column as nullable before any null can be written, and they hold the old registry until they stop.
    Two ways close it. (a) Old instances learn it while serving, failing closed: the install run records "nullable
    from now" for the column in the install state; every instance reads that set at start, before it serves (an
    old instance may restart inside the window), and again on a jittered refresh (one statement, as the holds
    refresh does, section 7.1), and gives those columns null branches and arms and no row comparison. A view's age
    runs from the moment its read was sent. The run waits `G` after the commit of its record is acknowledged, then
    drops `NOT NULL`; `G` is one operator setting both the run and the instances read (named with the build, a few
    tens of seconds by default, refused at start unless `G > F + B + 1 s`: `F` the refresh interval plus its
    jitter plus the read deadline, `B` the leased scanners' connection wait plus their `statement_timeout`, 9 s
    with today's defaults, and 1 s a margin for the network transit `statement_timeout` does not count). An
    instance uses its view only for a statement on a leased range scanner connection (one statement per lease,
    never pipelined, section 8 "Limits per lane"), and only when the view's age when the statement is built plus
    `B` plus the margin is at most `G`; every other path fails closed and treats every sortable required field as
    nullable, as does an instance that has not read the set since start: speed lost, never rows. The other paths
    are the shared point readers (also range reads when `ZN_DB_SCANNERS` is 0), a keyset read inside a pipelined
    write wave, and a job unless its kind's effective timeout plus its connection wait fits `G`; on those a
    statement can queue behind other statements on its connection, a wait no lane term counts. On a leased scanner
    the two terms bound the snapshot: the connection wait ends when the lease is held, and `statement_timeout`
    starts when the backend begins the statement, with nothing ahead of it, so it covers the planning (22 to 26 ms
    at the default budget, 106 ms at 61) and the start of the portal, where the snapshot is taken. Under `READ
    COMMITTED` a statement takes its snapshot when it starts; a snapshot taken earlier is older, which is safe.
    `transaction_timeout` cannot be the bound: it is off on the point readers and range scanners, which serve
    every search page. A relaxing run takes `G` longer, a few tens of seconds; no other run waits. A top-level `a
    IS NULL` on a column still `NOT NULL` plans as `One-Time Filter: false`, so a split null branch costs nothing
    while the constraint holds (checked by the reviewer of this note on Postgres 18.7); inside the nested form it
    is one more filter arm. Going not ready alone would not do: it takes an instance out of the load balancer, but
    requests on connections it already holds still run. With these rules the gap closes: a snapshot that can see a
    new null is taken after the drop commits, at least `G` after the record's commit; the statement behind it was
    built from a view either read after that commit (it holds the column) or sent before it, whose age plus `B`
    and the margin then exceeds `G`, so the statement used no view and treated every required field as nullable.
    Only durations on each machine's own clock are compared, never two clocks. The first framework release that
    carries (a) cannot protect a field relaxed in the same deploy: its old instances lack (a). Either that deploy
    relaxes no sortable field, or the planner holds such a relax until the install state shows that every instance
    carries (a). Recommended: no such relax in that deploy, enforced by the planner, which refuses a run that
    relaxes a sortable required field while the install state shows the previous run was made by a framework
    without (a) (a new error code with the follow-up's build, fix: deploy the framework alone first, then the
    module release); it costs one ordering rule once, where tracking every instance's version needs an instance
    register with heartbeats kept forever for a one-time step. (b) The planner moves the drop to contract: then
    the new release cannot write a null until contract, so expand would no longer promise that the new release
    runs on its own schema (a create leaving the field empty would fail with `23502` until contract), a change to
    section 5's contract for every relaxed field. Recommended: (a), since it keeps expand's promise and costs one
    cheap statement per interval, one read at start, and a wait of `G` in the runs that relax a field; reading the
    install state only at start, or going not ready on a failed refresh, closes nothing on its own. A P1 of its
    own (`docs/status.md` item 27), not part of this build. The tests: the property and live walks also run with a
    column declared never null that holds nulls in the cursor, checking the walk from a null cursor value reaches
    every value after it.
  - *Measured* before building (rule 20; Postgres 18.7 of `dev/compose.yaml`, a scratch database removed after,
    parallel workers off, load about 3, `EXPLAIN (ANALYZE, BUFFERS)` of a page of 50, `SELECT t0.*` as the cut
    page reads): 1,000,000 orders of tenant 1 (every even id confirmed with `ordered_at`, five a minute; every odd
    id a quotation, `ordered_at` null) and 1,000 of tenant 2, `number` text, the planner's `(tenant_id, ordered_at
    DESC NULLS LAST, number, id)`. Nested against split: 400,000 rows deep among the dates 36,964 buffers and 206
    ms (400,001 rows filtered) against 8 to 17 buffers and 0.16 to 0.48 ms, the null branch never executed; the
    same with `state = confirmed` 36,964 and 157 ms against 8 and 0.2 to 0.4 ms (the scoped form); a page crossing
    from the last dates into the nulls 46,198 and 167 ms against 11 and 0.16 to 0.29 ms, with `state = draft`
    46,199 and 276 ms (500,000 filtered) against 12 and 0.15 to 0.20 ms; 900,000 rows deep in the null group (one
    branch) 15,980 and 184 ms against 6 and 0.08 ms; a cursor 100 rows in 21 buffers and 0.13 to 0.20 ms against
    11 and 0.14 to 0.20 ms, planning 0.6 ms against 0.3 to 0.6 ms warm; the first page has no cursor and is
    unchanged (10 buffers). A second table of 1,000,000 rows, `a` with 20 values (50,000 ties each), `b` random
    text, `(tenant_id, a DESC NULLS LAST, b, id)`: 35,000 rows into a group 373 buffers and 9.4 ms (35,001
    filtered) against 55 buffers (50 rows on as many heap pages) and 0.16 to 0.56 ms. A generic plan
    (`plan_cache_mode = force_generic_plan`, the cursor and limit as parameters) gives the same branches, 8
    buffers. Statement counts do not change (one per page).
  - *Toolkit* (section 12): database index applies (each branch is one range of the index the planner already
    builds; an order without one is not split); monitoring applies (the plans and numbers above, statement counts
    unchanged and asserted in `roundtrips.rs`, the sent text in `answers.rs`, planning measured and bounded by
    `ZN_KEYSET_SPLIT_BRANCHES`); caching does not apply: a search is unnamed and planned on every call (only point
    reads by id are prepared), so the split's planning is paid per page and the budget, not a cache, bounds it;
    SQL transactions apply as one statement is one snapshot, so the branches see the same rows; load balancer
    applies to a rolling deploy (old and new instances give the same page for the same cursor, except the window
    of a field made optional, above); sharding: `tenant_id` leads every branch's index condition. Queues, pub/sub,
    streams, websockets, rate limiting, replication, idempotency and the rest do not apply: the text of a read
    changes, with no new state, transport or boundary.
  - *Build plan* (size M, one Rust builder, no new error codes, no index or install change, one new setting): it
    builds after #133 with both fixes of that review in it (a field sorted nulls first named in the cursor's
    `"o"`, `"-title nulls first"`, system columns never; and `beyond` giving `IS NOT NULL` after a null key under
    `NULLS FIRST` whatever the column's nullability), both in `main` since #133 merged; the builder starts from
    `main`. zn-sql: the branches as a function at the end of `keyset.rs` (runs, the cut at `L`, the tail through
    `zn_sql::keyset`, which stays for the count, group pages, related lists and every order not split), the query
    model's root keyset kept apart from the filter on `Read` (the nested condition and the branches; the filter no
    longer carries it), and the chain in `render/read.rs` (a function at the end; the filter rendered once, each
    cursor value bound once); zn-engine: how many leading runs of a compiled order an index the planner builds
    holds (exact or reversed, as defined above), from the keys `paths` plans, read once per model with the
    registry (linear in models and fields) so the planner and the reader never disagree; zn-server:
    `ZN_KEYSET_SPLIT_BRANCHES` in `zn_server::config` (9, 1 to 61, refused outside at start like its neighbours)
    carried with the read settings, and `records/graph.rs` `Plan::after` setting the keyset apart for a search
    page with `L` above 0. Tests: in `keyset.rs`, property style over every order of up to four terms (each
    direction, each nullable or not, each placement `NULLS LAST` or `NULLS FIRST`, `id` last by the compiler's
    rule, every boundary `L` and budget from 1 up) and random cursors with nulls over small domains with ties,
    also a null value on a term declared never null, the branches concatenated in order equal the rows after the
    cursor of the full sort (so they are disjoint, complete and in index order; checked once in a throwaway
    script, 3,000 cases, while writing this note, and by the reviewer of this note on Postgres, 1,200 cases);
    render tests (one branch written as `AND`, the chain's text and its `zn$r` recurrence, the count's nested
    condition, the offset and not-cut cases nested, and at the 30-term extreme the parameters no more than the
    nested form's and the text length pinned); a config test at the limits (1 sends the nested form, 61 splits 30
    nullable terms whole, an order needing 11 branches under 9 splits its first four runs and sends one tail, 0
    and 62 refused); `zn-sql/tests/plans.rs` at 50,000 rows, replacing the two tests that pin today's cost (a
    cursor among the values filtering from the tenant's first row, and the null group's): each executed branch an
    index scan of the order's index with its range and row comparison in `Index Cond`, no rows removed by a filter
    on an order column, at most `n` rows a scan, a branch past a full page "never executed", no `Sort` below a
    branch, for a cursor among the values, in the null group, a page crossing into it, a filter that keeps no row
    of the null branch, a mixed tie group, a cut order (an incremental sort of one group, never the rows before),
    a split held only by the reversed twin, and a generic plan; a live walk in `zn-sql/tests` over random data
    with ties and nulls in three columns, orders of every class, page sizes 1 to 7 and budgets 1, 3 and 61, the
    split and the nested form each returning exactly the ids of one `ORDER BY` of the whole tenant (the unsplit
    SQL); `zn-server/tests/answers.rs` beside the SQL-13 and SQL-14 proofs (a continued page of an order with a
    nullable first term sends the chain, a caller's order no index holds sends the nested form, an old cursor
    gives the same page); `roundtrips.rs` budgets unchanged; an engine test that the held runs match
    `paths::orders` for each class, the cut order and the reversed twin included. Mutation targets: a run's null
    branch before its values, or an outer run before an inner one (the walk); a prefix equality dropped, or `=
    NULL` for a null value (the walk loses rows); `>=` in a run (duplicates); a null branch for a null value, or
    none for a value (the walk); a run joined across a nullable term or a turn of direction (the walk); a run not
    ended at a null cursor value, or no `IS NOT NULL` branch after the null group of a `NULLS FIRST` term (the
    walk over a never-null column holding nulls); every branch limited to `n` instead of what is left (a page
    longer than `n`, and a later branch executed in the plan test); `zn$r(i)` computed as `n` minus only the
    previous branch (a page spanning three branches or more returns too many rows); `MATERIALIZED` dropped (a
    branch scanned twice, `loops`); the count over the branches; the budget ignored or off by one (the config
    test); `L` counting a run the index does not hold, or the reversed twin not counted (the engine and plan
    tests); the split for an order no index holds (the answers test sends the nested form). The bench gate's
    benches render no keyset read, so their baselines stay. Docs in the same change: this section's
    "Continuations", the comment of `zn_sql::keyset`, section 12's database index row, `ZN_KEYSET_SPLIT_BRANCHES`
    in the commands of `CLAUDE.md` (since #136 the settings list of `docs/structure.md` section 7) and `docs/status.md`.
  - *As built* (2026-12-20): zn-sql `keyset::split` (the runs, each run's branches, the equality prefix, the cut
    at `L` lowered to the budget, the tail through `keyset`) returns `query::Keyset`, the nested condition and the
    branches, carried boxed on `Read::keyset` apart from the root filter; `render/read.rs` writes one branch where
    the keyset stood, several as the chain (`chain_page`, its `zn$r` recurrence in `remaining`), and the nested
    condition in the count and in a page with an offset or not cut first; `render::Writer::reuse_values` binds each
    cursor value once and writes its placeholder again in every branch and in the count. zn-engine
    `paths::keys` lists per model the keys `paths` plans (a default order's index, a derived filter path's
    `(column, id)`), and `registry/held.rs` keeps them with the primary key's `(id)` on each model, read once with
    the registry; `Model::held(order)` counts the leading terms one key holds forward or backward. zn-server reads
    `ZN_KEYSET_SPLIT_BRANCHES` into `Reads::keyset_split_branches` (`ZN-H430` outside 1 to 61, like its
    neighbours; no new code), and `records/read.rs` passes `Model::held` to `Plan::after` for a `search` page only
    (a `read` of listed ids passes 0, the nested form). One defensive case beyond the design: a cursor with
    nothing after it in any run (a null `id`, never a real row's) is one `false` branch, as the nested form is.
    The property test covers every order of up to three terms before `id` (eight choices a term), six random
    cursors each, every `L` and budgets 1 to 61, over 100,000 cases against both the nested form's rows and the
    rows after the cursor, the data also holding nulls in columns said to hold none. Mutation checks, each a
    temporary inserted line removed after: the budget ignored, a run joined across a nullable term, a null value
    or a turn of direction, a run's null branch dropped, the `IS NOT NULL` branch after a `NULLS FIRST` null
    dropped, `L` counting a run no index holds, the budget off by one, the tail not counted, the branches out of
    index order, a prefix one term short, the empty set of branches, the chain off or on with an offset, one
    branch not written in place, every part limited to `n`, the count's or the branches' values bound again,
    `Model::held`'s placement, backward reading, column check and filter-path keys, a `search` page not split and
    the budget forced to 1 in `Plan::after`: all 26 caught. Measured on a scratch database (Postgres 18.7 of
    `dev/compose.yaml`, removed after; 1,000,000 rows of tenant 1 and 1,000 of tenant 2, `ordered_at` null on
    every even id, `number` text, `a` with 21 values of about 50,000 rows, `pa` null on every even id and 500 rows a
    value, `s` random text; the indexes `(tenant_id, ordered_at DESC NULLS LAST, number, id)`, `(tenant_id, a
    DESC NULLS LAST, b, id)` and the cut `(tenant_id, pa DESC NULLS LAST, id)`; the statements rendered by
    `zn_sql::render::read`, `SELECT id, number, s`, a page of 50, the median of four runs after a warm-up, load
    about 1), nested against split, buffers and execution: the sales order 100 rows in 155 and 0.87 ms against 63
    and 0.62 ms; 250,000 rows deep among the dates 251,840 and 252 ms against 63 and 0.61 ms, the null branch
    never executed; a page crossing from the last 20 dates into the nulls 503,575 and 545 ms against 36 and 0.44
    ms; 750,000 rows deep in the null group (one branch) 8,934 and 89 ms against 6 and 0.17 ms; with `state = 3`
    90,000 rows deep 453,471 and 443 ms against 264 and 1.45 ms; the mixed order 35,000 rows into a group of
    50,000, 35,229 and 22 ms against 59 and 0.44 ms; the cut order 400,000 rows deep among the values 14,118 and
    93 ms against 33 and 0.72 ms, crossing into its null group 34,370 and 426 ms against 16,791 and 197 ms, and
    inside the null group 16,764 and 248 ms either way (one branch: the group sorted again, the cost named
    above, whose remedy is the author's index). Planning 0.7 to 1.0 ms nested, 0.9 to 1.15 ms for three branches.
    Every pair returned the same 50 rows. Two costs the design did not name, found in review and measured: a
    part is materialized, so it keeps every column it selects, and as first built each part selected `"t0".*`.
    A page whose columns all sit in the order's index lost its index-only scan (`SELECT id, number`, 100 rows
    in: 5 buffers and 0.13 ms nested against 63 and 0.59 ms split), and a wide table held its whole row in the
    parts for up to `ZN_PAGE_MAX` rows, which `page::fit` does not see (it counts the selected columns): on a
    second scratch database (400,000 rows of 41 columns, 1,113 bytes a row on average, `work_mem` 4 MB, the
    same sales order index, `SELECT` of five columns, load 4 to 6) a page of 10,000 100 rows in spilled two
    parts to disk (1,342 temp blocks written and read), 43 ms against 21 ms nested. So each part now selects
    only the root columns the statement names outside the page (`render/read.rs` `read_columns`: `tenant_id`,
    `id`, then every column of the root alias in the select list, the order, the joins' columns and scopes and
    the nested reads; a column missed would fail the statement, never change its rows). Measured again: no
    part spills (2,082 kB in memory for 10,000 rows); 100 rows in, pages of 1,000 2.5 ms nested against 3.2 ms
    split and of 10,000 17 against 37 ms (the outer sort of the page and the count over a part, about 2 MB
    each, are the difference); 100,000 rows deep 393 against 4.5 ms (1,000) and 457 against 39 ms (10,000);
    crossing into the nulls 5,000 rows on, 490 against 42 ms (10,000); the covered page of 50 an index-only
    scan again, 31 buffers and 0.18 ms nested against 23 and 0.36 ms 100 rows in, 18,405 and 14.6 ms against
    21 and 0.36 ms 100,000 rows deep. Where `Model::held` claims an index the database does not hold: the registry reads the
    planned keys from its own manifests, so an old instance still serving while contract drops an index only its
    release planned, or while expand first drops an index whose field lost its bound, splits on an index that is
    gone; so would any instance while a concurrent build of a new path index is still invalid after a failed
    run. Each branch is then a scan and a sort of its own, so a page costs up to `ZN_KEYSET_SPLIT_BRANCHES` scans
    and sorts instead of the nested form's one, for the length of that window. Speed only: the predicate is the
    same, so no row is lost or repeated, and the read's statement timeout bounds the page (`57014`, answered like
    any read past it). The planner and the registry read one list, `zn_engine::paths::planned`, so outside
    such a window they never disagree (the schema planner's `path_index.rs` builds from it). Statement counts
    unchanged (`roundtrips.rs`); `ZN_KEYSET_SPLIT_BRANCHES` is listed with the
    server's settings.
  - *As built, a field made optional during a rolling deploy* (2026-12-21, option (a) above, status item 27
    point 5; reworked after review the same day: one clock, the database's, and a stored G). zn-sql: two
    owner-only control tables, `zn_relaxed_column (table_name, column_name, release_id, recorded_at)` keyed by
    table and column, and `zn_relaxed_mark`, one row naming the newest release when a framework with the view
    last ran, with that run's G (`wait_ms`), the G before it while a lowered one is young (`previous_ms`,
    `changed_at`) and `marked_at` (`control/migrator/relaxed.rs`, created by zn-install's
    `install-0007-relaxed`), and the guard function `zn_relaxed_guard(until text)` (plpgsql, volatile, security
    invoker, a fixed search path, executable by the application role only), which raises SQLSTATE `ZNR01` when
    `statement_timestamp() >= until` or `until` is null. zn-server's `server-0005-relaxed-reads` lets the
    control role read both tables and creates the guard. *One clock, the database's.* A pooler (PgBouncer)
    may queue a statement after this host sent it, so no instant on this host bounds when its snapshot is
    taken; every bound is checked on the database's clock instead. The view's read returns its own
    `transaction_timestamp()` as the base (never later than the read's snapshot, so a column it missed was
    committed at or after it) and the instant `until = base + LEAST(own G, stored G) - (ZN_DB_RANGE_STATEMENT_TIMEOUT_MS
    + 1 s)`; no mark, no trust. A trusted page carries `until` into its statement: the scoped read's tenant
    subquery gains `WHERE zn_relaxed_guard($n) = 0` (`render::guarded_read`), so Postgres checks it when the
    statement starts, and the statement timeout bounds when its snapshot is taken after that. A guard that
    fails raises `ZNR01`, which `zn_sql::Db::read_trusting` tells apart from an empty page (an error, never
    rows) and answers by sending the closed read at once (`Sent::Refused`): still one statement per page
    whenever the guard holds, two only when the database refuses. `ZNR01` never reaches a caller (were it to,
    it reads as `ZN-S321`). The pick of `read_trusting` still runs right before each send (a leased range
    scanner only; a shared point reader, a pool without scanners and every other path send the closed one),
    with this host's instant (the read's send plus the same trust) kept only as a cheap pre-check that skips
    a page bound to be refused. The install run waits on the same clock: after the record commits it reads
    `clock_timestamp()`, sleeps the wait, then asks the database how much of it is left and sleeps that, up
    to 8 rounds, past which it fails with `ZN-M163` and drops nothing. *Stored G* (servers never trust more
    than the run waited): every run writes its G into the mark; a server trusts the lesser of its own G and
    the stored one; a run waits the larger of its own G and the mark's floor, the stored G or, for the
    length of a lowered G's predecessor plus 1 s after the change, that predecessor, so a view read under the
    larger G has aged out before a run waits only the smaller one. That 1 s and what a server takes off every
    trust (the range statement timeout plus 1 s) together cover a change whose commit comes up to the
    statement timeout plus 2 s after its `now()`. So a server or a run with a larger G than
    the others is safe, and one with a smaller G trusts or waits less. zn-install (`apply.rs`): every
    `DropNotNull` step of a plan counts as a relax, whatever the field (a step names a column, not a kind; a
    column no page sorts on costs a wait, never rows). A changed plan that relaxes is refused with `ZN-M162`
    unless the mark names the newest release the run started from and no connection named `znova-server`
    (a server of a framework before the view) is open (`instances.rs`; servers with the view connect as
    `znova-server:relaxed`, and `ZN-H496` counts both names), so the first framework with the view must run
    alone before a release relaxes (the planner rule above). When the newest release is an expand an older
    framework stopped part way, only the same target may resume it, so the remedy is to finish it with that
    framework, or, once no older release serves, to run this one with `--contract`; the message says so. The
    release is recorded and marked in one statement; its relaxed columns are recorded in one more, committed
    when it returns, and the run then waits as above before the expand steps; a resumed run records and waits
    again. Under `--contract` (no older release serves) it neither refuses nor waits. A contract forgets the
    columns of its release and older ones before its phase is written, and so does a later release that
    contracts the one before. The run's finish (the release's last phase) writes the mark in the same
    statement, so a run that stops before it leaves neither. The mark is read in the releases' statement,
    and a run that changes no release writes it only when it names another release or another G.
    zn-server (`relaxed.rs`): the view is read on the control connection before the listener and again
    every `ZN_RELAXED_REFRESH_MS` (2 s, jittered by a fifth, each read within one interval), one keyset page
    of 10,000 per statement; a failed read logs `ZN-H538` and keeps the last view (at start: no view).
    `records/cursor.rs` `Keys::nullable` fails closed: a key on a required field counts as nullable
    everywhere; `Keys::trusting` gives the nullability a view allows (a required field's column not in it
    never null). Only a continued `search` or `read` page uses it, rendering both the trusted and the closed
    read for `read_trusting`. `G` is refused at start, by every server and by `zn migrate`, unless above
    `2.2 x ZN_RELAXED_REFRESH_MS + ZN_DB_RANGE_STATEMENT_TIMEOUT_MS + 1 s` (`ZN-H535`, 13.4 s at the
    defaults, so a view whose refreshes succeed never ages out of trust; the trust itself is 21 s at the
    defaults); the scanner wait no longer counts, since the guard checks each page when it runs. Out of
    range `ZN-H536` and `ZN-H537`. Metrics (rule 20, `metrics.rs`, read from `AppState::relaxed_stats`):
    `zn_relaxed_columns`, `zn_relaxed_refreshes_total{result}`, `zn_relaxed_refresh_failing`,
    `zn_relaxed_age_seconds` and `zn_relaxed_pages_total{statement="trusted|closed|refused"}`. Statement
    counts (rule 17): a continued page is one statement whichever is sent, two when the database refuses the
    trusted one (`roundtrips.rs` unchanged); the start's read and each refresh one statement while fewer than
    10,000 columns are recorded, two at exactly 10,000 (`tests/relaxed.rs`); a run that relaxes one more for
    the record, one to read the database's clock and one per round of the wait's check, the check of older
    servers one; a contract one more (forget); a run with nothing to do sends no statement for the mark
    (`tests/skip.rs` stays at 7, constant in tenants); the release insert and the finish carry the mark at no
    extra statement. The tests: the old instance of `crates/zn-server/tests/relaxed.rs` walks every row once
    in both directions across a relax, fails closed with a stale view or none (no row comparison sent), sends
    every page closed when the database's instant has passed while this host still trusts it, and trusts the
    stored G under a larger own one (none without a mark); `crates/zn-install/tests/relaxed.rs` proves the
    record before the drop, the wait (the stored G when longer), a run stopped after its record recording and
    waiting again, a later release forgetting the columns of the one it contracts, `ZN-M162` after an older
    framework and beside a connected older server, `--contract`, and an upgrade of a database an older
    framework left whose second run changes nothing; `crates/zn-sql/tests/relaxed.rs` proves, as `zn_app`,
    the mark's cap and floor, the trusted statement going out only on a leased scanner before its instant,
    the database refusing a page past it, and a page whose instant passes while it waits for a scanner
    sending the closed read. Leftovers, named: the pick's local pre-check uses this host's monotonic clock,
    which stops while the host is suspended, but it only ever skips a page, since the guard decides; with the
    guard the stall between the pick and the statement's start is closed. The older-servers check sees
    server backends by name only: behind a pooler the backends carry the pooler's name, so there the mark
    (an older framework never writes it) is the guarantee, and an older server started after the check is
    the operator's rollback, which `docs/guide/operations.md` says not to do during a rolling deploy.
    *Measured* (rule 20; Postgres 18.7 of `dev/compose.yaml`, a scratch database removed after, parallel workers
    off, load about 3.5, `EXPLAIN (ANALYZE, BUFFERS)`): the view's read is an index-only scan of the primary
    key, 2 buffers and 0.04 ms empty, 154 buffers and 4.0 ms for a full page of 10,000. A page of 50 over a
    required `title` then `id`, 1,000,000 rows of tenant 1 and 1,000 of tenant 2, index `(tenant_id, title,
    id)`, 600,000 rows deep: trusted (the row comparison) 53 buffers and 0.15 ms; closed and split, as a search
    page is, 53 buffers and 0.13 ms, its `title IS NULL` branch `One-Time Filter: false` and never executed;
    closed in the nested form, which a split page never uses (the count beside it does), 603,769 buffers and
    480 ms (a search page whose order no index holds has no range either way, and a read of listed ids is
    bounded by its ids); the capped count of 10,001 5.5 ms trusted against 8.8 ms closed, the closed one
    filtering from the tenant's first row. Failing closed therefore costs a search page nothing measurable
    and its count up to the rows before the cursor, only while no fresh view is held.

## 4. Modules, views and UI

- One schema: the compiled `manifest.json` with a published JSON Schema is the contract. Database schema,
  API, client types, default views, MCP tool schemas and docs are all derived from it. The OpenAPI
  document is derived from it too, but never shipped as a file: the server generates it per caller from
  the loaded registry (every installed manifest merged, `extend()` included) and that caller's role set,
  and `zn openapi` prints the same document from a module path (section 7.1 "The OpenAPI document").
- Definitions are pure: evaluated without I/O at build time; a fetch or database call fails the build.
  `zn-build` enforces it in two layers. First it copies the module folder into a fresh private folder,
  refusing symbolic links, hard-linked and special files (`ZN-M037`), because Node's read grant follows
  links. The copy is evaluated in a child Node process under the permission model: read access to the
  copy and the SDK sources only, no file writes, child processes, workers, addons or network, an empty
  environment, `prlimit --as` at 2 GiB (V8's heap flag does not cover ArrayBuffers; the build refuses to
  run without prlimit, so it is Linux-only for now), a 60 s timeout, and 4 MB caps on stdout and stderr.
  Before any definition loads, the child captures `writeSync`, `JSON.stringify` and the low-level exit,
  locks the process exit functions, and replaces `fetch`, `WebSocket`, `EventSource`, timers and
  `process.getBuiltinModule`/`binding`/`dlopen`/`loadEnvFile`/`report`/`kill`/`_debugProcess`/`_debugEnd` with non-configurable
  throwers (`ZN-M034`); an import hook that is never removed allows only `@znova/sdk` and the copy's own
  files. The single result goes out on file descriptor 3, which definitions cannot reach; a child killed
  by a signal or over a cap has its result discarded. The parent alone writes `dist/manifest.json` and
  `schema.lock.json`, and checks the child's output as untrusted data (definition code can still shape
  its content; `--frozen-intrinsics` makes prototype tampering throw, as an extra layer only): shape, no
  `__proto__` keys, no self-dependency, roles named after the module, every referenced model and role
  within the module or its `depends`, then the numbered manifest against `spec/manifest.schema.json`. The permission model
  is Node's; a flaw in it is the residual risk, which is why third-party modules also run in their own
  sandboxed runner at run time (section 7).
- **Build cache and parallel sandboxes** (2026-12-15, T2; `packages/sdk/src/stamp.ts`, `settings.ts`).
  A build of many folders evaluates up to `ZN_BUILD_SANDBOXES` sandboxes at once (default: the
  processors Node may use, at most 4; 1 to 64, `ZN-M122`; more than two gained nothing on two processors
  and each sandbox holds a process in memory), each still one process granted only its own
  copy; started in the order given, a failure starts no later folder, stops the later running ones and
  reports the first failing folder in order, so the error is the one a run one by one gives. Writing stays
  one by one in dependency order (it is cheap; the sandboxes were three quarters of the time).
  A module is reused instead of evaluated when every input of its build is as at its last build: its
  folder exactly as the copy takes it (every file and folder but `dist/`, `node_modules` and `.git`, its
  lockfile included), the tools (the stamp format, Node's version, every file of the SDK package, every
  `spec/*.schema.json` the finished manifest is checked against (a reused module skips that check, so a
  stricter schema builds everything), the `typescript` package's manifest and real path (pnpm's store
  path names its version and patch), the definition limits, the parser), and every copy the build finds of
  the `dist/manifest.json` and `schema.lock.json` of each module it reads (its depends, the owners of the
  models it extends, the owners its lockfile's extensions name), in the order the build reads them.
  Its `dist/manifest.json`, `dist/logic.js` (or its absence) and `schema.lock.json` must also hash as that
  build wrote them, and every module of the run it reads must be reused too: a module built in the run
  makes every module that reads it built as well (conservative: a dependency rebuilt to identical bytes
  still rebuilds its dependents; real changes almost always change the manifest its dependents read).
  The only check that depends on which folders are built together, a dependency built in the run against
  its copies on the module path (`ZN-M120`), is repeated for a reused module. Names of folders not yet
  evaluated are guessed from their stamps, so one evaluation round covers every folder that needs one;
  the guess is confirmed with the evaluated names, and a folder found not reusable then is evaluated in
  a second round (rare: a module renamed).
  The record of the last build, the stamp, is one small JSON file per module folder in the cache folder
  `ZN_BUILD_CACHE` (default `$XDG_CACHE_HOME/znova/zn-build`, else `~/.cache/znova/zn-build`; `off`; an
  absolute path, else `ZN-M122`), in a folder per stamp format (`v1/`: checkouts on different SDK
  versions keep each other's stamps), named by the SHA-256 of the folder's real path. Outside the
  repository, deliberately: a committed stamp could be forged in a pull request next to a hand-made
  `dist/`, and an SDK change would rewrite every committed stamp. CI starts with no cache, so it builds
  every module and `git status` proves every byte, as before (and sets `ZN_BUILD_CACHE: off` on every
  step that builds, so a cache can never reach it); locally `--frozen` with a reused module is
  exact because the inputs are hashed fresh on every run and the outputs on disk are hashed against the
  stamp, which only names the last build. A stamp is written only for a build that changed no lockfile
  and took no `--rename`/`--retire`, so it always names a fixed point a second build repeats (a new
  module is therefore reused from its third build); otherwise it is removed. The dependency files are
  hashed before the build reads them and the folder from the private copy it evaluated, so a change
  while a build runs leaves a stamp that misses. A broken or misplaced stamp is a miss. A problem with
  the cache folder is one warning per build (`ZN-M123`) and the modules are built. A cache folder (or
  its stamp folder) that is a link, owned by another user or writable by its group or others is not
  used at all (`ZN-M123`, every module built): another user could plant a stamp naming a build that
  never happened; a stamp file like that is a miss. Both folders are looked at again after `writeStamp`
  makes them, and a stamp is opened with `O_NOFOLLOW | O_NONBLOCK` and checked on the open file, so a
  folder or stamp swapped for a link after the first look is not used, and a FIFO never blocks a build
  (#17 review). A stamp whose module folder is gone, or one that does not start like a stamp or is not a
  regular file, and a temporary file of `writeStamp`'s own name pattern over an hour old, are removed by
  the next build that uses the cache, only in a stamp folder this code writes stamps to (it writes a
  `CACHEDIR.TAG`, which backup tools also skip, with a stamp whenever the tag is missing, never over a
  file or through a link: a build stopped between making the folder and tagging it would otherwise
  leave stamps never pruned); any other file is kept. The tag is opened like a stamp (`O_NOFOLLOW |
  O_NONBLOCK`, a regular file on the open descriptor) and only its signature's bytes are read; a tag
  that is a link, a FIFO, another kind of file or a file without the signature prunes nothing, with
  one warning naming it (`ZN-M123`, rev23 review). A temporary stamp is created with `wx`, so a file
  planted at its name is never written through,
  and pruning reads only the first 64 KB of a stamp, the start that names its folder. `zn-build --rebuild` builds every module and still writes the stamps; the library default
  (`buildMany` without `cache`) is no cache. Measured on the 2-processor VM at load 5 to 7 (builders
  compiling beside), medians of 7 interleaved runs from git archive copies: the five examples with no
  change 7.5 s on `main`, 0.55 s reused; one leaf module changed 4.6 s, 1.7 s; `modules/` (one module)
  unchanged 3.3 s, 0.38 s; parallel sandboxes alone, the five examples, 4.13 s with one sandbox, 3.61 s
  with two (same CPU time, 6.1 to 6.4 s; four gain nothing on two processors).
- **Filters** are one JSON AST (explicit and/or/not, placeholder values) used by views, record rules, the
  API, UI conditions and AI queries. There is no string expression language anywhere.
  In TypeScript, `cond(path, op, value)` takes its model from the type the filter is expected to have,
  so paths, operators and values are checked against that model's fields (dotted paths through
  references are left to `zn check`). In today's SDK that inference does not reach into the object
  literal that declares the fields, so `defineModel(id, { label, help, fields }, { display, order,
  capabilities, constraints })` takes what uses the fields as a third argument, and rules are
  `rule(Model, { ... })`. The authoring contract (4 "Module authoring") replaces this: fields are declared
  first in the one `model()` literal and TypeScript infers them into the later sections (verified with
  TypeScript 7.0.2: wrong fields and wrong return types are errors); conditions are typed lambdas recorded
  into this same AST.
  Compiled semantics (`zn-engine::compile`): `!=`, `not_in` and `not` are two-valued, so a row
  without a value matches them (`not` renders `(...) IS NOT TRUE`; `not_in` always adds `OR IS NULL`,
  also on required columns, which may hold nulls while a release makes them required); `in []` is false
  and `not_in []` true; a dotted path through `ref`, `ref_many` or `children` is an `EXISTS` (at most
  four hops); on `ref_many` and `children`, `=`/`in` mean "contains", `!=`/`not_in` "does not contain",
  `= null` "has none"; `contains`/`starts_with` escape `%`, `_` and `\` and render with `ESCAPE '\'`;
  `$date` is `today[+|-]<n><d|w|m|y>` and months clamp to the month end; a date (or `$date`) compared
  with a datetime means that whole day in the user's time zone (`=` is `[midnight, next midnight)`).
  With no user (`Ctx.user` is `None`: a job or schedule run as a role, section 7.1) a condition
  comparing with `$ctx user`, or a list holding it, binds no value and fails closed whatever its
  operator. In a filter whose match lets rows in (record rules, check constraints, caller filters;
  `Compiler::filter` and `scope`) it compiles to `FALSE`, and to `TRUE` under an odd number of
  `not`s so that the negation is `FALSE`. A filter whose match refuses (`immutable_when`: matching
  rows cannot change) compiles with flipped polarity through `Compiler::denying_filter`, so there the
  condition matches and the row stays refused; every deny-meaning filter goes through that entry.
  Inside `and`/`or` the condition is that constant, and `not` of a constant folds to the other one.
  The path is still checked, so the errors are those a user would get. Record rules compile from
  their own root, so a caller's `not` around a path never flips the rules that cut its related rows.
  Reason: binding a stand-in id (0) or SQL null would let `!=`, `not_in` and `not` (`IS NOT TRUE`)
  match rows, widening access (rules 9 and 10). A record rule or allowing declared filter without a
  user never matches a row that some user would not match, and a denying one refuses every row some
  user is refused; a caller's own filter is not a boundary and stays inside the role's rows (a
  related row the role cannot read compares as empty, as for any caller).
  Sorts put nulls last and always end in `id`. Caller filters are capped (200 nodes, 1000 values per
  list, 5000 in total) so a statement stays far below Postgres' 65535 parameters.
- **Visibility:** a module references models, roles and fields of its own and of the modules it lists
  directly in `depends`; transitive dependencies are not enough, and a module never sees fields a
  dependent module added to its models (also inside its record rules and constraints). A bridge with a
  missing dependency is inactive (a warning), never an error.
- **Names:** SQL reserved words (`order`, `user`, `group`) are valid model and field names, because
  every identifier is quoted. Refused: `__` (the separator of physical names), the system columns, the
  hidden Postgres columns (`xmin`, `xmax`, `cmin`, `cmax`, `ctid`, `tableoid`), an `_id`/`_ids` suffix,
  and names over 63 bytes, for fields and action arguments alike. The SDK refuses each of them at
  authoring (`requireColumnName` in `model.ts`) and `zn check` again (`ZN-E120`, `ZN-E122`,
  `ZN-E124`), so an author meets the refusal where the name is written; the
  reserved lists and the length are written on both sides and a zn-engine test reads the SDK's
  `model.ts` and fails when they differ (2026-12-17).
  - **Record member names** (2026-12-17): a field of a model or an extension may not be named like a
    member every record and action draft has in logic besides its fields and system columns: `set` (the
    draft's `set({...})`) and `constructor` (the record's class), listed in both the SDK's
    `RECORD_MEMBERS` and `zn check`'s `check::fields::RECORD_MEMBERS`, kept equal by a zn-engine test that
    reads the SDK's list (the same test keeps `SYSTEM_COLUMNS` equal to the SDK's). The SDK refuses them at
    authoring (`ZN-M146`), `zn check` reports them as `ZN-E122`; action arguments may use them, since no
    record carries an argument. A test walks the row and draft prototypes (up to `Object.prototype`, the
    `snake_case` names only, since nothing else is a valid field name) and fails on a member the reserved
    lists leave out, so a new method on a record cannot reopen the hole. Reason: a field `set` made every
    draft class of its model throw while it was built (the field's accessor and the method on one
    prototype), so every action on the model failed. Moving the draft's methods off the field namespace
    (a symbol, or `ctx.set(order, {...})`) was the other way: it frees two names nobody uses today, but it
    changes the public authoring API of every action that calls `order.set({...})` and leaves `constructor`
    to collide anyway; refusing two names at authoring is cheaper and says so where the author can act.
    A record created in a run (the handle `ctx.create` and `children.add` return, and the row `add` puts
    in the list) is known to the glue through a weak map, never by its own keys: the row holds the values
    it was given, so a child field named `model` or `tmp` reads as the field, and a plain object with
    those keys is not taken for a created record. The map keeps the run that made the record, since every
    run numbers its labels from `new1`: a handle kept from another run is refused (`ZN-M055`, `ZN-M108`
    for a mail), never matched by its label. `children.add` returns the handle (`Created`: `model`,
    `tmp`), as its type always said.
- **Views are Vue single files on our components** (owner, 2026-11-25; replaces "structure plus
  templates" of 2026-11-22, which kept the form skeleton in TypeScript and allowed only bindings in
  templates). Reason: one format for standard and custom layouts is easier to read, design and generate,
  and the client is Vue already.
  - A view is a `.vue` file whose root says what it is: `<form-view model="sales:order"
    name="order_form">`, `<list-view>`, `<kanban-view>`, `<search-view>`. Inside: our components
    (`body`, `group`, `field`, `tabs`, `tab`, `action-button`, `role-only`) and free HTML; full Vue
    template syntax (`v-if`, `v-for`, bindings, slots). A small `<script setup lang="ts">` and
    `<style scoped>` may sit inline; large ones move to `name.ts` / `name.css` beside it. No `style=""`
    attributes (tokens, dark mode, brand, CSP), no `on*` attributes (so component props never start with
    `on`; Vue treats `onX` props as listeners anyway), no `v-html`.
  - A model without views gets generated list, form and search views.
  - Patching: another module's `.vue` file with `<patch view="sales:order_form">` and operations
    `before / after / inside (at first | last | index) / replace / set / move / wrap / hide` (`set`
    changes attributes only). Every
    element has an id: explicit `id="..."`, or automatic (a field's name; a repeated field is `name@1`,
    `name@2`, with a zn check warning to give it an explicit id). Targets: `id`, `name@n`, `kind:id`
    (`tab:lines`) and paths (`tab:lines > group:main > field:discount`); a positional step (`group@2`) is
    allowed like `name@n`, with the same zn check warning to name it. Patches compile to a JSON patch
    list (also accepted directly, for generators and AI) and apply to the template tree before Vue
    compiles it, in dependency order; a missing or ambiguous target fails the build with file:line.
  - zn-build parses each `.vue` file (Vue's SFC compiler, recorded in DEPENDENCIES.md when added) and
    writes the template tree into the manifest; zn check (Rust) checks it there: fields exist and are visible to the module,
    widgets fit the field kind, actions and patch targets exist. The fields a view needs come from the
    tree (one read per screen); dynamic access loads lazily with a dev warning. Template type-checking
    against generated model types follows when the Vue language tools support TypeScript 7.
  - Server-side `when` conditions use the condition language; `v-if` is UI only (never trusted).
  - Safety: module view code runs in the browser as the signed-in user (the API's access rules bound it;
    a CSP limits network calls to our origin); anything run on the server runs in the sandbox.
- **Widgets** are named, typed `.vue` components that declare supported field types, a typed options
  schema and a version. Modules register them; views reference them by name only; every field type has a
  default widget.
- **Platform choices** (owner, 2026-11-25, batch D):
  - Inbound mail: both ways from the start: a relay or mail server forwards raw messages to an inbound
    endpoint, and configured mailboxes are fetched (IMAP) by a scheduled job per account; messages are
    routed by alias to records and threads. The owner runs a mail server for testing.
  - Outbound mail: both a tenant's own mail accounts (several per tenant, chosen by company, alias or
    sender rules) and an operator relay that signs mail for tenant domains (DKIM); every send goes
    through the job queue with per-tenant rate limits, retries, bounce and complaint handling, a
    suppression list, threading headers, and campaign mail kept apart from transactional mail; built to
    scale to many senders and very large volumes.
  - Master key on self-host: a key file (`ZN_KEY_FILE`, backed up apart from the database).
  - AI and MCP: personal API tokens now, the OAuth 2.1 server after the frontend; AI uses each tenant's
    own provider key (API-key based now; a credit system later); answers stream instantly and use
    retrieval over pgvector embeddings of records the user can read.
  - Reports and mail look: simple ready-made blocks and one font until the design pass.
  - Breached-password check: on for the hosted service, off by default on self-host (it sends only the
    first 5 characters of the password's hash, never the password).
- **Reports and mail** (owner, 2026-11-22). Reports are Typst (embedded, no headless browser, run in the isolated PDF worker; reliable pagination,
  PDF/A-3 for e-invoices): `name.typ` layout + `name.ts` data (`defineReport({ model, reads, data })`, run
  in the logic sandbox with the requesting user's access). They read the company brand theme (colours,
  fonts, logo), are built mostly from ready-made blocks (header, address, lines table, totals, notes,
  signature); ready-made blocks and `name.typ` sections are named, and other modules patch those names with
  the same rule as views. Mail bodies are HTML + CSS + TS (email clients only read HTML; CSS inlined at
  send), read the same brand theme, and are patchable by element id like views; designed
  attachments are reports, other attachments (uploads, exports, calendar invites, e-invoice XML) pass
  through unchanged.
- **Registries** (views, view types, widgets, actions, menus, commands) each have a typed, versioned
  contract. One `commands` registry feeds the command palette, hotkeys, menus and AI tools.
- **Design** uses layered tokens: framework base, then theme, then tenant brand. Components use tokens
  only, so theme, dark mode, density or a full redesign is a token swap. No utility-class CSS framework.
- **Own design and motion:** components, layout, tokens and animation are our own code, as light and fast
  as possible; icons and similar assets may come from outside sources. Visual design is done flow by flow,
  each starting from inspiration the owner provides.
- **Clean views:** `.vue` single files; a large script or style moves to a sibling file. No `style=""`
  attributes, no `on*` attributes, no `v-html`; no `.tsx/.jsx/.svelte` (CLAUDE.md rule 3, guard).
- **Module authoring** (owner, 2026-11-25; built with modules/base and spec/examples moved; the SDK
  still builds `defineModel` + `logic/` for modules not moved yet):
  - One file per model: `model("<module>:<entity>", { label, help, fields, computes, checks, suggest,
    actions })`, fields on top, behaviour below in named sections; `extend("<module>:<entity>", {...})`
    from other modules (an override receives the original as `base`; a named logic check can be switched off; a database
    check goes through the planner with its risk level, section 5).
    No decorators (the build strips types with Node's own stripper and QuickJS runs the bundle; neither
    supports decorators): the sections give the same structure in erasable TypeScript.
  - Fields: one chain per field, label first (`f.ref("contacts:contact", "Customer").required()`);
    refs by typed model id (a generated registry), never by importing another model file, so file order
    and mutual references never matter.
  - Written per record, run per batch: functions take one record; the runtime calls them over the batch in
    one sandbox call with every declared `uses` path prefetched in bulk; a `batch` form stays for
    set-level logic.
  - Computes: `formula` (a recorded expression compiled to SQL and to browser JavaScript, no sandbox call)
    or `get` (any TypeScript, in the sandbox). Pure; computes run live in the form and again on save.
    Live in the form: `formula` runs in the browser on the form's own values; a `get` compute runs on the
    server through the same call as `suggest`, as the calling user (unreadable related rows read as
    empty), and its value is a preview until the save recomputes it with the write path's trusted read.
    A `get` that is only decimal arithmetic on its `uses` gets a build warning, `ZN-M111`, with the formula
    that would run in SQL instead (owner, 2026-12-14: exact decimal arithmetic in the sandbox is the
    largest measured logic cost, section 2.1). Two checks must agree, since a false hint is worse than a
    missed one: an allowlist over the syntax tree (only a top-level `export const` of `model()` or
    `extend()`; one return of the `@znova/sdk/decimal` helpers `add`, `sub`, `mul`, `div`, `round` on
    one-hop `uses` fields and decimal string literals, a number literal only as the scale; no operator,
    since in a `get` a decimal is a string and an int a bigint), then the manifest (the computed field and
    every field read `decimal` or `money` and columns, the printed formula records through the SDK's
    formula recording and its result scale fits the field as `zn check`'s ZN-E270 requires). Bounded
    (at most 50 hints per module folder, then one line with how many more; a formula of at most 500
    characters; depth 32) and advisory only (stderr, no change to the manifest or the exit status).
  - Actions may assign (`order.state = "confirmed"`, `order.set({...})`, `order.lines.add({...})`,
    `ctx.create(...)`): recorded into the write set, applied by the host through the normal write path in
    one transaction (still a proposal; AI-safe; all-or-nothing). Effects: jobs are enqueued inside that
    transaction and run after commit; mail and outbound calls go out through a job or the outbox (section
    3), never inside the transaction (`ctx.after` declares them).
  - Frontend and backend: the browser may propose, the server decides. Computes run on both sides; view
    scripts are UI only; `suggest` asks the server (one debounced call, as the user); checks, defaults,
    stored computes and actions always run on the server at save.
  - Conditions: one typed condition language (`(o, me) => o.salesperson.is(me.user)`, methods not JS
    operators) recorded at build time into the existing filter AST, for record rules, action `when`,
    `immutable_when`, search filters and menus. `zn explain <model>` prints every rule in plain text.
  - Access: rules are named; `follow: "order"` gives a child model its parent's rules. A patch from
    another module may add restrictions, and add or change grants for its own roles; hiding, replacing or
    loosening another module's restriction is refused by zn check (access stays monotonic, section 7;
    rule 9), and `zn explain` shows which module contributed each rule.
    Model access lives in each model file's `access` section; roles are declared once per module in
    `roles.ts` (owner, 2026-11-25).
  - Round trips (owner, 2026-11-25, lead's recommendations): actions may declare `writes` (the fields
    they change), which keeps an action of any size to 2 round trips (`zn check` suggests it); record ids
    come from per-process id blocks, so ids are known before the insert and are not in creation order
    across processes ("newest" sorts by `created_at`); a recompute fan-out above 10,000 rows runs as a job
    and marks the records stale until done; `formula` has one exact specification (decimal and rounding
    included) with shared test vectors that SQL, Rust and the browser must all pass.
  - As built (2026-11-26), the refinements:
    - Files: `models/<entity>.ts` (or `models/<owner>_<entity>.ts` for an extension) exports the
      `model()` / `extend()` result; `lib/<file>.ts` holds helpers model files import
      (`../lib/<file>.ts`), `lib/<file>.server.ts` helpers that run only on the server; `roles.ts` declares
      the roles (`defineRoles({ user: {...}, manager: { implies: ["user"] } })`, ids `<module>:<name>`);
      tests sit beside what they test (`models/<entity>.test.ts`, `lib/<file>.test.ts`) and run in the
      engine through `zn test` and in Node.js through `pnpm test`, with `@znova/sdk/testing`
      (`checkOf`, `computeOf`, `defaultOf`, `ctxOf`) reaching a section by name and failing a read its
      `uses` does not declare (ZN-M052). The `logic/` folder and `security.ts` go: they still build, and
      retire once no module uses them. Schedules name an exported function of a model or lib file.
    - The build bundles the model files as written and generates the glue: one exported batch function
      per section entry, named `<module>$<entity>$<section>$<name>` (`sales$order$check$within_credit`),
      that runs the per-record function over the batch (`records.ts`, row classes from the field shapes,
      no Proxy). The glue is typed by the module's own template and its dependencies' built manifests,
      so a module builds after the modules it depends on.
    - The glue's names are the bundle's own (2026-12-16, after the #20 review): the model, lib and logic
      files share one module scope with the glue and the SDK libraries it inlines, whose bindings start
      with `__zn` (`__znS`, the shapes and formula trees; the holders `__znRecords`, `__znRuntime`,
      `__znDecimal`; the test module's `__znH`, `__znFile0`, `__znLoad`, `__znCase`). So a module file
      may name no identifier that starts with `__zn` (a binding, a use or a property name; `shadow.ts`
      walk, ZN-M135), and `__znS` is frozen all the way down as it is made (`records.ts` `frozenJson`:
      the glue holds the data as JSON text in a string literal, parsed with the captured `JSON.parse`, so
      a `"__proto__"` key in it is an own key, never a prototype). A record class and a compiled formula
      are kept per shape and per tree object, so a tree changed after compiling would have run stale;
      neither guard alone is enough (a test file shares the scope and is not checked; module code could
      reach the data through a path we did not foresee), so both hold. Test files keep the right to read
      `__znS`: they run only under `zn test`. Rejected: renaming the bindings to something unguessable
      (a secret name is no boundary), and wrapping the glue in its own function scope (the libraries'
      holders and the exports would still share the module scope with module code).
    - Module code cannot replace what the bundle's libraries call (2026-12-16, rev23 review of #23). The
      same module scope resolves the libraries' global names (`WeakMap`, `Object`, `BigInt`, ...), and a
      function declaration in a module file is hoisted above them. So a module file may not bind a name
      the logic runtime has as a global, or assign one by name, at any depth (ZN-M136; the list is
      `packages/sdk/src/runtime-globals.json`, which a zn-runtime conformance test holds equal to
      `zn_runtime::GLOBALS`, itself proven equal to the engine's globals). An assignment through the
      global object (`globalThis.TypeError = ...`, `Object.defineProperty(globalThis, ...)`,
      `Reflect.set`) is not refused by the build. Until 2026-12-17 a module's top level could then
      replace a global or patch the built-ins' properties before any formula ran (QuickJS froze the
      global object only after the module was evaluated); now the runtime freezes the realm before the
      bundle loads (decisions 2.1 "The realm is frozen before the bundle"), which closes the residue
      below and makes these captures the second line. So `records.ts` and `decimal.ts` take what they call when the library opens
      the bundle, before module code runs: every static and constructor they use, file-wide
      (`Object.freeze`, `hasOwn`, `defineProperty`, `entries`, `keys`, `Array.isArray`, `Number.*`,
      `JSON.*`, `Reflect.get`, `BigInt`, `WeakMap`, `Map`, `Set`, `Proxy`, `String`, `Number`, `Error`,
      `TypeError`, `RangeError`, the typed arrays); on every path (formulas, record classes, computes,
      defaults, checks, batch checks, suggestions, actions and their write sets, mail options, and
      `runtime.ts`'s `model`, `extend` and `definition`) also the instance methods, uncurried (`WeakMap`
      get and set, `Map` get, set and has, `Set` add and has, `push`, `splice`, `indexOf`, `slice`,
      `charCodeAt`, `RegExp` exec, `padStart`), `Reflect.apply` instead of a getter's `.call`, `String`
      instead of a BigInt's `toString`, with index loops instead of iterators, no array destructuring
      or spread of the glue's data or of what module code hands it (both call
      `Array.prototype[Symbol.iterator]`, which a module could replace to rename a field of a row class
      cached for every later formula: rev23c), no `map`, `filter`, `some`, `every`, `findIndex` or
      `join`, error texts included (decimal's list of modes is joined when it loads), property
      descriptors without a prototype (`{ __proto__: null, get }`, so defining a getter reads no `value`
      or `set` from `Object.prototype`), own-key reads (`hasOwn`) of the formula trees, field shapes and
      a draft's own state instead of `in` or a missing optional field, and a write set's values defined
      as own properties (never assigned, so a setter on `Object.prototype` cannot drop a field and a
      key named `__proto__` stays a key), each `Col` flag (`w`, `t`, `inv`) read only when the shape
      owns it, and Proxy handlers without a prototype. A record's frame and row, and a draft's recorder and own
      writes, are private class fields (`RecordBase`, `DraftBase` in `records.ts`), never properties: a
      property was readable (`row.r.ops` was the write set, so module code pushed any op past `writes`
      and `sends` with no patch at all), assigning it ran an `Object.prototype` setter (an accessor `f`
      handed the record a forged frame and changed a formula), and a model field named `f`, `i`, `r` or
      `o` collided with it (every record class of that model threw). What a relation read is kept in a
      private field too, and records, drafts and the record classes' prototypes are frozen, so a record
      owns no property and module code can add none (a `\u0000lines` defined first was read back as
      the relation before). Records cannot be wrapped: a getter called on a Proxy of a record or on an
      object made with `Object.create(record)` throws a bare TypeError (the private-field brand check). A module that patches any of 47 built-ins at its top level (the array, string, `Set`,
      `Map` and `WeakMap` methods above, both iterators, `Object.keys`, `entries`, `freeze`, `hasOwn`,
      `JSON.stringify`, `Function.prototype.call`, `BigInt.prototype.toString`,
      `RegExp.prototype.test`, setters on `Object.prototype` for a field name, `to`, `cc`, `bcc`, `key`,
      `at`, `id`, `f`, `i`, `r` and `o`, an accessor `f`, a value `w` or a draft's list changes) changes
      neither a formula's result nor the frozenness of `__znS`, nor any compute, check or write set, nor
      lets an action past the glue's `writes` (ZN-M055) or `sends` and mail checks (ZN-M108):
      `packages/sdk/test/intrinsics.test.ts` runs every glue path under each patch alone, and a record
      or draft owns no property at all, relations read or not.
      Who checks what: the glue's ZN-M055 and ZN-M108 are the early answer, with the module's own line.
      The host checks again what it applies: zn-server refuses an update of the action's own model that
      sets a field its `writes` leaves out (`records/ops.rs`), zn-runtime checks each `send_mail` op's
      addresses, key and `at` (`call/write_set.rs`), and the server refuses `send_mail` for now (no mail
      host yet). A `children` `add` or `remove` is held to `writes` by the glue alone (the host sees a
      create or delete of the child model, which `writes` does not cover), and `ctx.create` gets around
      that anyway (creates of other models are not covered by `writes` yet, below).
      Closed since 2026-12-17 (decisions 2.1 "The realm is frozen before the bundle"): the residue the captures
      left open, a value or accessor on `Object.prototype` answering a read of a key a host-made
      object does not own (the batch's `cols` and `valid`, `params.args`), an index setter on
      `Array.prototype` running for every push and every `values[i] =` (a total became `999.00`), and a
      `toJSON` on a prototype rewriting a write set or violations after the glue checked them (the host
      reads them with the engine's `JSON.stringify`), can no longer be planted: zn-runtime freezes every
      built-in before the bundle loads, and a conformance case patches each one and expects the answers
      unchanged. The captures here stay as the second line. Rejected: a scope analysis to allow a global name in
      an inner scope (a `var` hoists out of a block, and the rule is simpler to state as "never").
      Reversed (2026-12-17): an earlier "capture only the formula path" left the glue's own refusals
      (`writes`, `sends`, mail addresses and keys) and the runtime's registry behind built-ins any module
      could replace, so every path now captures. `testing.ts` is left as it is: it runs only in
      `zn test` bundles, where module test code is meant to do anything.
    - Typed registry: `zn-types <folder>` writes `<folder>/.gen/models.d.ts` (ignored by git) from the
      built manifests, so `f.ref("contacts:contact", ...)` and paths through it are typed without
      importing another module's file. Hidden folders are never modules.
    - Checks: `{ unique, message }` and `{ where, message }` are database objects; `{ uses, test }` (per
      record: `true`, `false` for the message, or a string with the record's own text) and
      `{ uses, batch }` run in the sandbox. Computes: `{ formula }` (recorded, `depends` derived) or
      `{ uses, get }`. A compute may not reach a `lib/*.server.ts` export, directly or through the file's
      own helpers, and a lib file that imports one is a `.server.ts` file itself (ZN-M051): computes also
      run in the browser.
    - Compute purity is proven on the syntax tree, an allowlist over a small grammar that fails closed
      (SDK-5, 2026-12-19, after the review of 2026-12-18 ran the token scan and found three bypasses: a
      `computes` object bound to a name, `const { run } = lookup`, `globalThis["lookup"]`; tightened
      2026-12-20 after the review of #119 found four more classes, each closed by narrowing the grammar,
      never by listing the case). `packages/sdk/src/purity.ts` runs in the ZN-M092 parser process on the
      same trees (no second parse: the ZN-M092 walk notes the references to `model`/`extend` and every
      name a file assigns as it goes), before any module code runs, so a refusal never depends on what
      module code did. The grammar:
      - Definitions. Every model file names `model` and `extend` only as `const X = model("<id>", { ... })`
        at its top level, and no lib, logic or model file names them without importing them (ZN-M171): the
        bundle binds both in the scope every file shares. The definition, its `computes` section and each
        entry are object literals written inline (ZN-M171) with plain keys, and no spread, computed key,
        `__proto__`, getter or setter among them, nor a method among the sections (ZN-M172). Each property of
        an entry is an arrow function, a function expression or a method written inline (ZN-M171), plain or
        async and never a generator (ZN-M172), so nothing of a compute runs when the model file loads: only those
        functions are made, and they are the roots. Methods stay allowed in an entry: `get(record) { ... }` is the
        documented form (the `ComputeEntry` type and the build's own fix text), and a method binds no name of its own,
        so with `this` and `super` refused nothing inside it reaches its function object.
      - Names, read with JavaScript's scoping: a function's parameters and their defaults see the
        parameters, the function's own name and `arguments`, and only its body sees the body's hoisted
        `var`s and lexical declarations (a default is evaluated before they exist, so
        `get(r, run = lookup) { var lookup; ... }` reads the outer `lookup`); blocks, `for` heads, `catch`
        and class expressions open their own scopes. Each name resolves in one map read whatever the
        nesting. A local is fine, except a function expression's own name, which may only be called; `this`
        and `super` are ZN-M172 (they could reach the function itself).
      - A top-level binding is followed once (a work list, linear in what the computes reach) and must be a
        function declaration or a `const` arrow or function expression of a kind on an explicit list (read
        the same way), a `const` naming another binding (its initializer read in turn, so
        `const run = lookup` is ZN-M051), a `const` of primitive value or an `Object.freeze` literal of
        those. The list of function kinds (`purity.ts` `isPlainFunction`): plain or async, with no modifier
        but `export`, `default` and `async`. A plain call returns only what its body returns, which is read
        in turn, and an async one the realm's Promise, which the realm freezes. A generator of any form
        (`function*`, `async function*`, a `const` generator expression) is ZN-M172: its result inherits
        from the function's own `prototype`, an object the module made, so `gen().impl` or
        `Object.getPrototypeOf(gen())` read what a logic file stored with `gen.prototype.impl = ...`, a
        property write the assignment facts never see (fourth review of #119, a bypass that passed a real
        build). A `let` or `var` is ZN-M172 whether or not
        anything assigns it: another bundled file may declare the same `var` again (`var h = lookup` in a
        logic file replaces the model file's `var h`), while two `const` or function declarations of one name
        in one module scope do not load. A function some bundled file assigns by name is ZN-M172 too.
      - A followed function or import, SDK names included, may appear only as the callee of a direct call,
        `name(...)` or `(name)(...)`: read, passed on, aliased inside a function, put behind a comma or
        handed to `Reflect.get`, it is ZN-M172. A function is an object any bundled file can store on
        (`base.impl = lookup` in a logic file), and a syntactic rule against property reads alone missed
        `const b = base; b.impl()` and `(0, base).impl()`.
      - An import is followed into the lib file it names (declared and exported there as it is), a
        `.server.ts` import is ZN-M051, and the SDK is listed in the check rather than left to the bundle's
        refusals: in a model file a name the bundle binds from `@znova/sdk` (`BUNDLED`), anywhere a library
        module code may use (`libraries.ts` `isModuleLibrary`: not the runtime, the records or testing); any
        other SDK import is ZN-M172. A global of the logic runtime is fine but
        `globalThis`, `Function` and `host`; any other name is ZN-M170, since the bundle's shared scope would
        let a name no import brings reach another file's server-only function. `import()` and `import.meta`
        are ZN-M170.
      - Files it cannot read: a lib file a compute imports that is missing or does not parse is ZN-M173,
        and so is any lib, model or logic file Node strips but the parser rejects (an octal escape such as
        `"\08"`): its declarations and assignments share the scope, and the bundle, which never parses with
        this parser, could still hold it. A file Node cannot strip stays unreadable for ZN-M092: the bundle
        refuses it with ZN-M040 whenever it would hold it (the same stripper) and leaves it out when
        disabled. Disabled model files are checked like the others, though the bundle leaves them out:
        stricter, and the build cannot tell which files are disabled before module code runs; a disabled
        file must still parse.
      The run-time half: `model()` and `extend()` in the bundle runtime (`runtime.ts`) refuse a definition
      that is not an object literal, a section or entry that is a function, inherits from anything but
      `Object.prototype` (`null`, or `Array.prototype` for an array) or has a getter or setter (read from
      the descriptors, so no getter runs), then harden the definition, so no file swaps a compute's `get`
      after the check read it (the glue reads `get` when it calls) or stores on one. The realm is frozen
      before the bundle loads (decisions 2.1), so module code cannot patch a built-in a compute calls. A
      function built from text (`(() => 0).constructor("...")`) throws in the runtime, whose instances have
      no parser and no `eval`, and in the build's sandbox runs in the global scope, which holds no module
      binding; that, not the grammar, is what holds against code from text: refusing `Function` and
      `globalThis` by name only gives a clearer message, since `(() => 0).constructor` reaches `Function`
      without naming it.
      Hardened, not only frozen (third review of #119, 2026-12-20). The grammar trusts a compute's locals
      because they come from the record or the SDK, which holds only if nothing a local reaches is a place
      module code could store a function: the review stored on `today().plus` (a frozen object with open
      methods) from a model file, and on `RecordBase` (reached from an action as
      `Object.getPrototypeOf(Object.getPrototypeOf(draft.constructor))`, prototypes alone were frozen), then
      read either from a compute. So `harden.ts` freezes a graph all the way down: own properties read from
      the descriptors (no getter runs; getter and setter functions included), prototypes, constructors and
      every function object with its own `prototype`, remembering what it hardened so a shared graph is
      walked once, never entering the realm's built-ins. What it holds against: a property added,
      changed or removed and a prototype swapped on any object of the graph, functions and their `prototype`
      objects included. What freezing cannot reach: the contents of a `Map`, `Set`, `WeakMap`, `WeakSet`,
      `WeakRef`, `Date` or `ArrayBuffer`, refused by brand checks (each throws when it fails), and a Proxy,
      whose handler answers for it and which the realm gives no way to detect, and other objects with internal
      state (a `Promise`, generator and iterator objects, a `FinalizationRegistry`, a `DataView`), none of them in
      an SDK graph or reachable by a compute. Where the brand checks run
      (fourth review): the runtime's graphs (`today()`'s object, `me`, the conditions, every definition and
      what `model()` returns) are made once per load, so every object but a function or an array is checked,
      and a `Map` with its prototype reset to `Object.prototype` or a `Date` without one is refused too; a
      record's class graph is made while records are read, so there only an object whose prototype is not
      plain or already hardened is checked, and the class graph, all plain or hardened prototypes, throws
      nothing. A Proxy stays undetected: the SDK's graphs hold only the runtime's own field-chain proxies
      (handlers out of reach), and a definition, which module code writes, is out of a compute's reach: the
      grammar refuses `this` and a function's own name, and strict code throws on every read of
      `arguments.callee` (the grammar's refusal of the dotted form only gives a clearer message). Applied
      structurally where values are made, never per object: the bundle
      binds the hardener once before every library (`__znHardener`, `libraries.ts`; a name module code
      cannot bind, ZN-M135), each library returns its exports through it, the runtime hardens `today()`'s
      object, `me`, the conditions (`always()` and `never()` each one frozen value, made once) and every
      definition with what `model()` returns, and the records runtime
      hardens `RecordBase` and `DraftBase` at load and each row, draft and handle class when it is made.
      Records keep their own state in private fields and were already frozen, so nothing runs per record:
      in Node, a million rows of one class read in the same time before and after (160 to 330 ms per
      million, noise), while making a class of 20 fields takes about 240 us instead of 50 us (freezing
      functions dominates), once per shape for the life of a kept runtime. Rejected: hardening each
      record (per-record cost on the hot path, and its classes are the shared part); copying the hardener
      into every library (about 21 KB more per bundle, against 8.1 KB bound once); a test of the brands on every object
      (about 1.4 ms per class, the failed checks' exceptions).
      One admission rule (same review): the work list read a followed binding's body without the checks
      the model file's own bindings got, so a lib function a logic file assigns (`withTax = lookup`, or a
      helper it calls), a lib `export let` or `var` and a re-export (`import { hb } from "./b.ts"; export
      { hb }`, whose file was never read) all passed. Every binding reached, in the model file or in a lib
      file, is now admitted by one function (`purity.ts` `admit`), and a re-export is followed into its
      file under the same rules. `arguments.callee` is refused by name (strict code throws on it anyway;
      the message is clearer). Measured (load 4 to 6 from other work, `ZN_BUILD_CACHE=off`, `--frozen`,
      interleaved with the code before, medians of 5): `pnpm build:modules` 4.10 s before and 3.45 s
      after, `pnpm build:examples` 5.93 s and 5.96 s, within noise; each bundle with libraries grows by the
      hardener, about 8.1 KB (8,315 bytes). Measured before the review fixes (load 3
      to 5, `ZN_BUILD_CACHE=off`, `--frozen`, runs interleaved with main's code, medians): `pnpm
      build:modules` 1.63 s before and 1.66 s after (10 runs each), `pnpm build:examples` 3.66 s and 3.63 s
      (6 runs, within noise); the parser alone on a 380 KB model file of 2,000 computes, each reaching a
      chain of up to 2,000 helpers, 0.89 s and 1.07 s (6 runs). After the review fixes (load 4 to 8 from
      other work, so only each A/B against main counts, same commands, interleaved, medians): `pnpm
      build:modules` 2.30 s and 2.37 s, `pnpm build:examples` 6.10 s and 6.23 s (8 runs each); the parser on
      the same 380 KB file 1.54 s and 1.92 s (15 runs). Rejected: a better token
      scan (six review rounds of ZN-M092 showed a scan never converges); the compiler's checker for symbol
      resolution (an RPC per identifier through `typescript/unstable/async`, and it would still need these
      rules for values); refusing computed member access outright (with names resolved, values limited and
      functions only called, `values[i]` reaches nothing new, and refusing it would refuse ordinary loops);
      checking only the model file (lib files and the shared scope are how two of the four first bypasses
      worked); refusing methods in an entry (the documented form, safe as above).
    - Personal data: a field of a kind that can hold it (string, text, rich_text, email, phone, url,
      json, file, date, datetime) must say `.pii()` or `.pii(false)`, refused at build (ZN-M050) as well
      as by `zn check` (ZN-E125): a missing answer cannot be told from a forgotten one, and a date or a
      short string is often personal (a birthday, a name). Every other kind (bool, int, decimal, money,
      enum, ref, ref_many, children) is not personal unless `.pii()` says so (a salary): they hold
      numbers, fixed keys or links, and the record linked to keeps its own answer.
    - Action `when` is a condition on the records; the server checks it with the caller's read scope in
      the one statement that checks the ids (rule 17: no extra round trip; a second statement runs only
      on a refusal, to tell the answers apart): an unreadable id is "not found" (ZN-H406), a readable one
      the condition refuses is ZN-H427, naming the record and never a field value. An action on no
      records has no `when` (ZN-E233). Inside the transaction the batch load reads the records with
      `when` and `FOR NO KEY UPDATE` in the statement that reads their fields (`zn_logic::load::
      Loader::locked`, `zn_sql::Tx::select_for_update`, in id order so two runs lock the records they
      share in the same order; no statement more when `reads` names an own field of the model, one
      when it names none): a record another request is changing is waited for and checked again, one that
      left `when` is ZN-H427 before the function runs, and the locked records cannot change before
      commit, whatever the action writes. The wait is bounded by the writer lane's `lock_timeout`
      (2 s for requests, section 8 "Limits per lane"); past it the action answers `409 ZN-H454`.
      Reason: checking only the first write of each record missed
      actions that write other records, and a delete that found its record changed answered "not
      found". `NO KEY UPDATE` leaves foreign-key checks of inserts elsewhere unblocked; a `when` through
      a relation reads the related record as the statement sees it (only the action's records are
      locked). The first update or delete of each record also carries `when` in its filter.
    - Action `writes` lists the fields of the model's records the action sets (assignments, `.set()`,
      relation `.add()`/`.remove()`); the runtime refuses any other (ZN-M055) and so does the server for
      the write set's updates of the model (logic.contract); `zn check` refuses a field that is
      computed, a file or not visible (ZN-E234) and warns on an action on records without it (ZN-E235).
      Present it is never empty (ZN-E234; the manifest keeps it as an optional list, so `[]` cannot
      read as "not declared", which would let the action set any field).
      Creates of other models (`ctx.create`) are not covered by `writes` yet. Its round-trip use (the
      write set and the computes it sets off planned before the action runs) comes with the round-trip
      work.
    - `follow` is checked (ZN-E231: a `ref` the model's own module declares, no cycle, at most 4 hops)
      and compiles to an `EXISTS` on the parent with the parent's rules (read for read, update for every
      write); `extend(..., { checks: { name: false } })` switches off a logic check of the target only
      (ZN-E232), never a database constraint.
    - Not built yet, refused with ZN-M053 until they land: field-level `access.fields`, a new check on
      another module's model, an override of another module's compute (`base`), `ctx.after.job` (needs
      the jobs outbox; `ctx.after` is an object, and `ctx.after.mail` records the `send_mail` op, see
      "Mail definitions" below). Formulas run through the generated JavaScript; rendering them to SQL needs an
      expression node in the zn-sql query model, which is the next contract change (made alone, then
      announced), not part of this one.
    - Inside an action: related records of one path are one object per record (an identity map per
      call, so `a.customer === b.customer` when they are the same contact); a `children` list shows the
      lines `.add()` gave and hides the ones `.remove()` took. Computed values (an order total over its
      lines) are not recomputed inside the action: they are recomputed when the write set is applied
      (open item, section 11).
    - Recorded lambdas (conditions, formulas, `uses`, and lambdas handed to `.any()` / `.sum()`) are
      read, never run: recording interprets the parse and runs no module code. The source is checked
      and parsed, fail closed, and the rule is built from the parse (`packages/sdk/src/interpret.ts`)
      by the SDK's own builders on values the SDK made. JavaScript operators are refused with their
      own codes (ZN-M048, ZN-M047, ZN-M049), then the source is parsed against a strict grammar (`packages/sdk/src/grammar.ts`, ZN-M092) and
      anything it does not name is refused, including a source that does not parse. The grammar: one
      arrow or function expression (or a method's own source) whose parameters are plain names (no
      pattern, default or rest; at most two for a condition, `(o, me)`, one otherwise), whose body is
      an expression or a block of `const <name> = <expression>;` declarations and one `return
      <expression>;`. An expression is a string, number, bigint, `true`, `false` or `null` literal (a
      `-` only right before a number), a list of expressions, a parenthesised expression, a
      parameter or an earlier `const` of the same lambda followed by snake_case field reads (`?.` only
      right after the name) and builder method calls with expressions as arguments (after a call only
      methods follow), or `today()`, `always()` or `never()` with no arguments, `today()` taking one
      `.plus`/`.minus(<number>, <string>)`. A number is finite and an integer one at most 2^53 - 1
      (`Number.MAX_SAFE_INTEGER`; a bigint or a string otherwise: JavaScript would round it unseen). A lambda appears only as the
      argument of `.any()` or `.sum()`, written inline, with one parameter of its own; it sees the outer
      `const`s that hold values and the caller's context (`me`), never an outer path or condition. Nothing else is in it: no
      other operator, object literal, spread, element access, template, `new`, `this`, `typeof`,
      `in`, `instanceof`, `let`, `var`, assignment, statement, label, nested function or class, and
      no name that is not a parameter, a `const` or an SDK function (`globalThis`, `Symbol`,
      `undefined`, a helper); `today`, `always`, `never` and the globals cannot be bound. A source is
      at most 65,536 characters (`MAX_LAMBDA_SOURCE`, checked before any scan), 4096 tokens
      (`MAX_LAMBDA_TOKENS`) and 32 levels deep (`MAX_LAMBDA_DEPTH`). A bound,
      native or Proxy-wrapped function shows no source and is refused. The source is scanned with its
      trivia: every character is inside a token, a comment, a line terminator (U+2028 and U+2029
      count, so `return` before one is refused) or whitespace JavaScript knows; a merge conflict
      marker, a `#!` line, U+200B or U+0085 is refused. A function's own name is bound as a value, so
      `function today(o) {...}` is refused like any other binding of `today`. In a formula a field step
      named `ast`, `plus`, `minus`, `times`, `div`, `round` or `sum` is refused (ZN-M093): the formula
      value answers it itself. `today()`, `always()` and `never()` in a recorded lambda are always the
      SDK's own: the interpreter calls the SDK's functions without looking at the module's scope, and
      each module file but tests must import them from `@znova/sdk` unaliased and give the names no
      other meaning (`shadow.ts`, ZN-M092): a declaration, parameter, destructured binding, alias,
      import from elsewhere, export, key, method, property assignment (`globalThis.always = ...`), use
      as a value or a call without the import is refused, so what JavaScript would call is what the
      rule records. What the check reads, exactly: every `.ts` file of the private copy but tests
      (`*.test.ts`, which the definitions may not load), decoded as UTF-8, stripped of its types by
      Node's own `stripTypeScriptTypes` in strip mode (what Node runs when it loads the file; offsets
      and lines kept), and that JavaScript parsed by TypeScript's own parser (the native compiler
      behind `typescript/unstable/async`) as an ES module (`.mjs`: JavaScript mode, so `a < b > (c)` is
      two comparisons and a leftover type is a syntax error; module mode, so a file with no import or
      export reads `await /re/` as Node does). So a class `extends (...)` or an instantiation `f<T>`
      is read as the code V8 runs (rev40i), and no regular expression, string, comment or line break
      can hide a binding (rev40h: a token scan misread `++/'/`, a `/` after a line break, `export
      default /'/` and `return` before a line break). The walk reads to `MAX_SHADOW_DEPTH` = 1000
      levels and refuses a deeper node (ZN-M092) before recursing further. The parse runs before the
      sandbox starts (it may not start a process), in a child process of the build
      (`shadow-parse.ts`) in its own process group with the compiler it starts. A build of many
      folders sends them in batches (`readFolders`): at most `SHADOW_BATCH_FOLDERS` = 16 folders and
      `SHADOW_BATCH_BYTES` = 32 MB of source (the copy limit of one folder, which alone is always a
      batch), one parser per batch, so the compiler starts once per batch (six folders: 3.7 s one by
      one, 0.7 s in one batch). Both are operator settings since T2 (rule 18: protection limits are
      settings): `ZN_BUILD_CHECK_BATCH_FOLDERS` (1 to 64) and `ZN_BUILD_CHECK_BATCH_BYTES` (1 byte to
      256 MB, below V8's longest string, since a batch is one JSON request), `ZN-M122` out of range.
      The build's remaining fixed limits are settings too (2026-12-18, system review P2): the top-level
      `data/` and `demo/` of a module folder (shipped records, which install reads from the folder and the
      sandbox never loads) are not copied, hashed or counted, so shipped data has no cap and its changes do not
      rebuild a module; the rest of the copy is `ZN_BUILD_COPY_BYTES` (32 MB, 1 to 1 GiB, `ZN-M037`), a sandbox's
      time `ZN_BUILD_SANDBOX_MS` (60 s, 1 s to 1 h), heap `ZN_BUILD_SANDBOX_HEAP_MB` (256, 64 to 4096; the
      address space grows with the excess over 256) and result `ZN_BUILD_RESULT_BYTES` (16 MB, 1 MB to 256 MB),
      all `ZN-M122` out of range (no new codes: M122 fits). Rule 21: bounded pool and per-boundary limits
      apply; round trips and AI/tenant concepts do not (a local build tool).
      Only the names and sizes of every folder's files are listed up front; a batch's files are read,
      hashed and sent when the batch starts and dropped once it is answered, so the parent holds one
      batch of sources at a time, never every folder's. A batch is stopped at `SHADOW_TIMEOUT_MS` = 30 s times its folders,
      answered for as soon as it exits, its stderr kept to `SHADOW_STDERR_BYTES` = 16 KB, its answer
      capped at `SHADOW_OUTPUT_BYTES` = 4 MB times its folders and each folder's part at 4 MB; time is
      pooled within a batch. It waits at most `SHADOW_CLOSE_MS` = 2 s for the compiler to close, and
      the build kills the group anyway. The startup probe (below) runs beside the copies and this
      check, and both finish before any sandbox starts. A file Node could not load as it is (not UTF-8, types Node does
      not strip such as an `enum`, a syntax error) is not refused by the check, since a logic file the
      bundle reads, or a disabled one, may be such a file; it gets no hash, and the sandbox refuses to
      load it with the reason (ZN-M092). The parent hashes the exact bytes of every file it read
      clean (SHA-256) and hands the hashes to the sandbox with the request; the `load` hook loads a
      file of the folder only when its bytes hash the same (through hash methods captured at load),
      so a file changed between the check and the load, or one the check never read, is refused
      (ZN-M036). Names are compared decoded, as Node opens them.
      Every file the definitions load is a `.ts` ES module of the folder (ZN-M094): a `.cts`, `.mts`,
      `.js`, `.json` or test file is refused at `resolve`, and a `.ts` file that would run as CommonJS
      (no import or export) at `load`, since CommonJS reaches every built-in module through
      `module.constructor._load`, past `resolve`. The loader's hooks (`hooks.ts`) run in the module's
      thread, registered before any module code runs. Off-thread hooks (`module.register`, also
      `--experimental-loader`) were rejected (2026-12-05): under the permission model they need
      `--allow-worker`, which Node warns may invalidate the model (PERM0006) and which would let every
      module's code start threads, and `module.register` is deprecated in Node 26 (DEP0205). So the hooks touch nothing module code could change: they
      compare strings computed before module code runs (the folder's URL, every entry file `load.ts`
      imports, the SDK's and `typescript`'s folders), work on frozen intrinsics and resolve with the
      captured `URL`. They fail closed on the importer: a file of the module folder imports only
      `@znova/sdk`, its libraries and the folder's `.ts` files; the SDK and `typescript` import
      built-ins, each other and the named entries, and `bundle.ts` its one `data:` bundle; any other
      importer (a `data:` module, another scheme or folder, none) is refused, and so is any other
      target (rev40h: a model file redefined `URL.prototype.href`, which Node's own resolver reads, so
      `load.ts`'s next import became a `data:` module that reached `node:module`). Recording relies on
      `--frozen-intrinsics` (built-in objects and prototypes frozen: `Map.prototype.get =` or
      `Array.prototype.map =` fails the load) plus `sealGlobals` (`load.ts`), which before any
      definition loads freezes, for every global but `process` (its risky members are locked
      instead), `globalThis` and `global`: the value with its whole prototype chain; for a
      constructor, its `prototype` with that one's chain; and one level deeper, every value, getter
      and setter on the value's and the `prototype`'s own properties, each with its chain (static
      methods such as `URL.canParse`, methods such as `MessagePort.prototype.postMessage`). That
      covers `URL`, `URLSearchParams`, `TextDecoder`, `TextEncoder`, `EventTarget`,
      `AbortController`, `Blob`, `MessagePort`, `Atomics`, `DisposableStack`, ..., and the lazy
      `performance`, `crypto`, `navigator` and `Buffer`, read once and kept as values. It denies web
      storage, makes every global binding non-writable and non-configurable, reads the names again
      until a pass finds none left, then freezes the global object's prototype chain and makes the
      global object non-extensible. Objects two levels down (what a static method returns, a member's
      own members) are not frozen. Then the stream classes and prototypes (rev40j): `Stream`, `Readable`,
      `Writable`, `Duplex`, `Transform`, `PassThrough` and the prototype chains of a `Hash` and an `Hmac`
      (through the internal `LazyTransform`), each frozen up to but not including
      `EventEmitter.prototype`, which stays open because every emitter assigns `_events` on itself and
      that assignment throws under a frozen prototype; stdout's own `net.Socket` prototype stays open
      too. So nothing can hook `_options` or a method there; nothing in the sandbox makes a stream with
      its own `_read`, `_write` or `_transform` after the freeze. A model file that assigns or adds a global (`globalThis.Function`,
      `URL`, `globalThis.always`), or redefines `URL.prototype.href`, fails to load. No exception was
      needed: every module and example builds with all of it frozen. The SDK captures what the recording path and the loader's hooks use
      when it loads, before any module code (`primordials.ts`: `Function.prototype.toString`,
      `Object.hasOwn`/`freeze`/`isFrozen`/`keys`/`getOwnPropertyDescriptor`, `Array.isArray`,
      `types.isProxy`, `Number.isSafeInteger`, `Symbol.toPrimitive`, `Reflect.apply`, `URL` and its
      `href`, the SHA-256 methods and a `TextEncoder`); the SDK's library paths are computed when it
      loads too (`libraries.ts`). The sandbox protocol (rev40i, 2026-12-05): definition code can open
      file descriptor 3, the result channel, so the result is authenticated. The parent sends `{"dir",
      "hashes", "unreadable", "key"}` on stdin, `key` 32 fresh random bytes per run as 64 hex digits,
      the bytes being the HMAC key. Before `sealGlobals` and before any definition loads, `evaluate.ts`
      (`keyed`) decodes the hex by hand into a `Uint8Array` of its own (never `Buffer`, whose shared
      pool module code can read), hands it to `createSecretKey` (which copies it), zeroes it and
      builds the `Hmac` object, taking its `update` and `digest` then; `finish` only calls those two,
      so no key material is made, and no stream constructor runs, after module code ran (rev40j: an
      `Hmac` built in `finish` put the key in the pool through `Buffer.from` and assigned `_options`
      through a `Duplex.prototype` module code had hooked, and the key was printed). `finish` writes
      the hex HMAC-SHA256 of the result's JSON, a line break, then the JSON. Before a success it lets
      the event loop turn once (`setImmediate`, imported before any definition loads), so every promise
      callback definitions queued has run and a rejection none handled has failed the run. The parent accepts a result only when that HMAC
      matches in constant time with no byte before or after it (`sandbox.ts` `authenticated`), so a
      forged result, or bytes written beside the real one, are refused (ZN-M036).
      `process.exit` and `process.reallyExit` are replaced by functions that refuse (ZN-M034) before
      any definition loads, so `finish`, which captured the real low-level exit first, is the only
      way out. The Node pin is enforced at build time, once per process before the first sandbox
      (`sandbox.ts` `requireSandboxedNode`): Node 26.8.2's permission model let module code open fd 3
      (a raw `Pipe` of stdout's class opened on 3, a `net.Socket` over fd 3, stdout's handle reopened on
      3, and the `TCP` handle a fresh socket makes when asked to connect, opened on 3), 26.13.1 refuses
      all four. So a `process.versions.node` below `MIN_NODE` (the `.nvmrc`
      version; a test checks they and `package.json` `engines` agree) is refused (ZN-M036), and a
      startup probe (`probe.ts`) runs under exactly the sandbox's flags, `prlimit` and an fd 3 pipe,
      tries the four routes and must see each refused with `ERR_ACCESS_DENIED` and nothing reach fd 3,
      within `PROBE_TIMEOUT_MS` = 10 s (it answers in about 0.1 s) and printing at most
      `PROBE_OUTPUT_BYTES` = 4096 bytes on stdout and on stderr (its report is under 200); anything else
      (a route allowed or failing otherwise, a byte on fd 3, a report that is not JSON, a probe over
      either limit) refuses the build (ZN-M036) naming the Node found and the one required. Tests sit at
      each limit. A failed check is not remembered: the next build in the same process checks again. The version
      gate alone would trust that newer releases keep the refusal; the probe checks it on the Node that
      actually runs, and the HMAC stays as the layer behind both. Definitions are fixed when they are
      made (rev40j, `snapshot.ts`): module code holds its definitions, and another model file, a promise
      callback or the rest of a file after a top-level `await` rewrote `M.authored.rules[0].filter` (the
      source said deny-all, the manifest allow-all). So each constructor (`model`, `extend`,
      `defineModel`, `extendModel`, `defineSecurity`, `defineRoles`, `defineSchedule`, `defineModule`)
      first copies its input with `plainCopy` and checks and builds from that copy only, then ends with
      `sealed`: what the build reads (the definition less `def`, the sections as written, which only
      tests call) is copied the same way, written to JSON text and kept in a `WeakMap` private to
      `snapshot.ts`, keyed by the returned object. `plainCopy` runs no module code (rev40k: `JSON.stringify`
      called a `toJSON`, even a non-enumerable one, and getters, after the checks had run, so the
      snapshot held a version and a field nobody checked): it reads own data properties of plain objects
      (prototype `Object.prototype` or null) and arrays through property descriptors, keeps strings,
      finite numbers, booleans and null, drops functions (`model()` and `extend()` keep their lambdas,
      field chains, recorded conditions and other definitions by reference, all frozen SDK objects), and
      refuses (ZN-M036) a getter or setter, a `toJSON` or `__proto__` key, a symbol key, a Proxy, any
      other object (a Map, a class instance, `process`), a sparse array, a cycle, a bigint and a number
      that is not finite. It is bounded (rule 18): at most `ZN_BUILD_DEFINITION_DEPTH` = 64 nested
      objects and arrays and `ZN_BUILD_DEFINITION_NODES` = 100,000 values per copy, a shared object
      counted each time it is reached (40 levels of `{ a: x, b: x }` are 2^40 paths; an array is
      counted by its length before its keys are listed, so `new Array(5_000_000)` is refused, not an
      out-of-memory crash), refused with ZN-M036 naming the path and the limit; every module and example measured at most 9 levels and
      under 600 values (2026-12-05). Both are settings with these defaults: `zn-build`'s
      `definitionLimits` option, else the environment (the `zn` CLI passes both variables through),
      sent to the sandbox with the request. Depth may be set to at most 1,000 (`MAX_DEFINITION_LIMITS`):
      the copy recurses once per level and overflowed the stack near 3,100 levels (Node 26.13.1, default
      stack, 2026-12-06), and 1,000 leaves room for the module code's own frames; nodes to at most
      2^31 - 1; a Proxy, also one around a function, is refused before
      any trap runs, and `deepFreeze` stops at the same depth and never freezes a Proxy.
      `defineModule` records its known keys only and refuses any other (ZN-M047), so a typo such as
      `dependss` is not lost; its copy keeps functions (never called), so a typo holding one is refused
      too and a known key holding one fails its type check. So what is checked is exactly what is recorded. The loader hands the build only a view parsed from that text (`viewOf`), never the
      object module code holds, and refuses an exported object the SDK did not make (ZN-M036); that is
      the guarantee. The returned object's plain objects and arrays are also frozen all the way down
      (functions shallowly, nothing else is walked, no getter is called), so a later change usually
      throws a `TypeError` (module files are strict) that fails the build through `unhandledRejection`
      or the load itself (ZN-M036). That is best effort, not the guarantee: `process.emit` is writable,
      so a module could swallow the error, and the change still cannot reach the manifest. Second layer: what the SDK makes is branded in
      `WeakSet`s (conditions, formula values, `today()` dates, `me` values, the interpreter's lambda
      arguments), and the builders, `valueJson` and the recorders take no other object, checked with a
      lookup that runs none of its code. `Condition` and `Num` are built only through factories
      private to their files (the constructor refuses a call without the file's own symbol;
      `@znova/sdk` exports both as types only), every builder method refuses a `this` that is not
      branded, and each recorded AST is deep-frozen when its value is made, so a kept reference cannot
      change it. `Condition`, `Num`, `DefinitionError` and their prototypes are frozen at load, and the
      interpreter calls the members taken once from the frozen prototypes, never a lookup up a
      prototype chain. `valueJson` refuses a proxy (which runs no trap) and copies a list index by index
      from its own data properties up to its own length into a fresh array (no iterator, species
      constructor, getter or prototype of it; a hole or a getter is refused); since no module value
      reaches it, every list comes from the source and is bounded by `MAX_LAMBDA_TOKENS`. A shadowing
      `today` therefore never runs during recording, and its file does not load. Reason: a helper called
      inside a lambda that runs on recording proxies acts on the recording, so its `===` is always
      false and its `?:`, `&&` or `||` keeps one branch, recording a different rule unseen; patching a
      token scan one escape at a time did not converge, and neither did guarding a lambda that runs in
      a realm module code controls (globals and shadowing names, rev40f), so nothing of it runs. A rule
      is shared as a whole lambda (`where: isDraft`), whose own source is checked.
    - Reads outside `uses` throw ZN-M052 at run time at every depth: the glue gives each relation of a
      shape the target's fields it leaves out (`Col.a`), a related record loaded by id only is a handle
      whose other fields throw, and an action's `children` or `ref_many` list its `uses` leaves out
      throws on any read. A `children` list still takes `add` and `remove` (they need no read); a
      `ref_many` list takes `set` (of an array: anything else is ZN-M055), and `add` and `remove` throw
      unless `set` ran first (they start from the current list, which was not loaded). Reason: `undefined` from an undeclared
      read passes a check and gives a compute a wrong value.
    - What one entry prefetches is bounded (rule 18, ZN-E236): a `depends` or `reads` list of a compute,
      logic check, action or schedule names at most 64 paths (`MAX_LOGIC_PATHS`), each at most 4 fields
      long (`MAX_PATH_STEPS`).
  - Formulas in SQL (2026-12-02, C1a, built in zn-sql): a formula
    compiles to `zn_sql::query::Expr` and renders in `render/expr.rs`. Values are exact decimals; a
    NULL operand gives NULL; a cut to a scale is applied once, to the exact value, by one of six modes
    (`half_up` default, `half_even`, `down`, `up`, `floor`, `ceiling`, the names of
    `@znova/sdk/decimal`). Division is never Postgres `/` (it rounds at about 20 significant digits):
    it is `div` and `mod` on `num * 10^s` and `NULLIF(den, 0)`, so a zero divisor gives NULL. `half_up`
    renders as `round`, `down` as `trunc`; the other modes and every division read their operand
    several times, so it is computed once in an `OFFSET 0`-fenced subquery (inlining it would grow the
    text with nesting). Scale constants are structural literals, literals are parameters, so one
    formula's text is the same for every call. Nothing is rounded on store: `zn check` proves the result
    scale fits the field (C1b), because assigning to `numeric(p,s)` would round silently. A same-row
    formula is computed inside the `INSERT`/`UPDATE` that writes its inputs (zero extra statements):
    it reads the row's new values, an earlier formula inlined, or (update) the stored value. A new
    value is read as its column stores it (`Expr::Col` carries the declared type, `Stored::Fixed`
    casts to `numeric(p,s)`), so a same-row formula and a later `Recompute` over the stored row give
    the same digits. A `sum` over children or links is never same-row (children are written after
    their parent): it is a `Recompute`, one statement per (owner model, formula group) after the child writes, which writes
    only rows whose values change (`IS DISTINCT FROM`), never bumps `version` and returns the changed
    ids; it computes under the engine's alias and writes through `"zn$a"`, so its row condition needs
    no rebasing. Its caller locks the owner rows first: under READ COMMITTED two transactions that
    each wrote a child of one owner would otherwise each miss the other's child. Related values and
    sums are trusted reads (decisions 2.2) that still carry `tenant_id = $1` and the composite tenant
    equality (proven as a role without row-level security too). Limits: `MAX_EXPR_NODES` 256 nodes
    after inlining and `MAX_EXPR_FENCES` 32 fenced subqueries per expression, `MAX_STATEMENT_NODES`
    2,048 nodes over all formulas of one statement, charged node by node before the operands are
    visited so a deep tree is refused without being walked (`ZN-S311`); misuse of computed columns
    `ZN-S312`, a non-canonical literal or one over `MAX_LITERAL_DIGITS` (40 digits) `ZN-S313`. Money formulas use a fixed scale for now (owner question 1, 2026-12-02). **Required
    follow-up, not optional** (owner, 2026-12-05: it must be dynamic at any cost): per-currency rounding,
    with the decimal places taken from the record's currency, replaces the fixed scale once the currency
    declaration (R3) exists.
  - Formula rounding modes and the shared vectors (2026-12-06, C1b part 1): `mul` with a `scale`, `div` and `round` take an optional `mode` (the six names of
    `@znova/sdk/decimal` `Rounding`), written into the manifest only when it is not `half_up`, so every
    manifest without one keeps its bytes and each formula has one form; the schema refuses it on `add`, `sub` and an exact `mul`, and an explicit `half_up` anywhere. SDK:
    `times(x, scale, mode)`, `div(x, scale, mode)`, `round(scale, mode)`, interpreted from the parse like
    every formula form; `zn check` refuses a `mode` on a node that cuts to no scale (ZN-E272) in a
    hand-written manifest; one argument more or fewer than a method takes is refused (ZN-M047), never
    ignored (an ignored mode would round differently without a word). A formula scale is at most 255
    (rule 18; `zn_sql::query::Expr` scales are one byte and each scale is a power of ten in the SQL text).
    The one exact specification is `spec/vectors/formula.json`: about 3,000 single operations (every
    mode at scales 0-6, 30, 31, 100, 254 and 255, forced ties and near ties, negatives, zero results never `-0`, fractional
    and zero divisors, null operands, 40-digit operands, sums) and 320 formulas (every node, nested sums,
    `ref` paths of two hops, sums over `children` and `ref_many`, `decimal(p,s)` overflow at and one
    past the limit), generated by `tools/formula_vectors.py` from Python's `decimal` module, a fourth
    implementation independent of the JavaScript, Rust and SQL ones, and checked inside the generator
    against a second derivation from exact fractions. Each formula case lists every path it reads with
    its kind (`inputs`), so a consumer builds its tables from the case alone; inputs hold exactly their
    field's scale, as the write path stores them (it refuses more decimals than a field keeps, which
    same-row formulas rely on), and `expect` is the value at the formula's own result scale, `null`, or
    `"overflow"` (what zn-logic refuses as `ZN-H409`). The fixed seed and our own generator (splitmix64)
    make the output the same bytes on every Python version; `tools/check_repo.py` fails when the
    committed file is not what the generator writes, and the JavaScript evaluator passes every case.
    Reason: three evaluators drift unless one file outside all three decides every digit.
  - Formula scale checks, compile and the Rust evaluator (2026-12-11, C1b part 2). `zn check` works out a formula's result scale without data
    (`Formula::scale`, `ResultScale::Known(k) | Unknown`: a `decimal(p,s)` field gives `s`, `int` 0,
    `money` unknown; `add`/`sub` the larger, an exact `mul` the sum, unknown past 255; a node with a
    `scale` that scale; `sum` its term's) and refuses (ZN-E270) a `decimal(p,s)` target unless the
    result is known and at most `s`, and a `money` target unless it is known: a `numeric(p,s)` column
    rounds more decimals silently on store, which JavaScript and Rust would not, so the database never
    has to round. Precision (`p`) is checked at run time like every write (`22003`, `Overflow`, both
    `ZN-H409`). ZN-E271 keeps a formula inside one statement: at most 32 literals
    (`MAX_FORMULA_LITERALS`), 256 rendered nodes and 32 fenced subqueries (zn-sql's limits), measured
    on the compiled expression with the same-row formulas it reads inlined, as the statement inlines
    them; each field is measured once per model (memoised) and a measure stops at the first limit it
    passes, and `Compiler::formula` itself stops at 256 nodes (`ZN-E271`), so a chain of formulas that
    each read the one before twice costs linear time, never exponential. ZN-E275 refuses a formula
    field that reads itself, directly or through formula fields inlined into it (a formula without a
    column anywhere, a stored one on the same row), found once per registry (strongly connected
    components, no recursion); so after a clean `zn check` compiling a formula always ends. An exact
    `mul` anywhere in a formula whose scale passes 255 makes the result scale unknown even under a cut
    (ZN-E270 for every target), so no intermediate value passes 255 decimals and the evaluators cannot
    differ at Postgres' 16,383-decimal limit. ZN-E273 is a node scale above 255 (moved off ZN-E230). ZN-E230 also refuses a formula reading
    `created_at`/`updated_at` or a compute logic runs on read (no column, nothing to inline).
    `Compiler::formula` (`compile/formula.rs`) compiles a formula field to `query::Expr` once per
    installed registry (`Compiler::for_formulas`: formulas read no `$ctx`, so no caller context is
    needed): columns carry their declared type (`Stored` from the field kind, so a same-row formula
    reads a new value as stored), each `ref` hop is a `Related` (aliases `f1`, `f2`, ...), a `sum` a
    `Sum` over children or links, a formula field without a column is inlined where read; trusted
    (computes read without the caller's scope, 2.2); any error is internal (`ZN-F299`), never after a
    clean `zn check`. `zn_logic::Plan::formulas` holds a model's stored formulas in dependency order
    (a formula after those whose column it reads), compiled when the plan is built; building it sends
    no statement (metered). `zn_logic::decimal` (`Dec`, `Big`: base-10^9 limbs, schoolbook multiply,
    Knuth division, the six cuts) and `zn_logic::formula::eval` give the digits of the SQL rendering
    and the bundle on every vector (`formula/tests.rs`, and `zn-sql/tests/formula.rs` renders and runs
    every vector on Postgres 18 as `zn_app`); used by the write path when a formula feeds logic (C4c).
    Deviations from contracts-next 1.5-1.6, accepted by the lead (2026-12-11): `Dec`'s scale is `u16`
    up to 16,383 and its range Postgres `numeric`'s (131,072 integer digits), not `u8`, because a
    `money` input may hold any scale and the evaluator must give what SQL gives; `eval` answers
    `Result<Option<Dec>, Fault>` with `Fault::Overflow` (`ZN-H409`) or `Fault::Malformed` (`ZN-E230`,
    a formula `zn check` refuses) instead of an overflow alone, so an unchecked formula is never
    evaluated by guess, and `eval_into` adds the target `decimal(p,s)` check; the static scale is
    `ResultScale` because `manifest::formula::Scale` already names whether an operation takes a scale;
    `Compiler::for_formulas` builds the compiler without a caller; ZN-E230's two new refusals above.
    Money keeps a fixed scale until R3's currency declaration brings `scale: "currency"` (open item,
    section 11; status background item 10).
  - Delta recompute (2026-12-11, C1b part 2, the scale amendment):
    a stored `sum` recomputed in full is O(children) per child write and serialises on the owner row
    (a balance over 50 M lines would read them all per posting). So a child's own write moves its
    owners' sums by a delta: `zn_logic::formula::delta(f, inverse, old, new)` gives, per owner, the
    change of the child's term (create: plus; delete: minus; moved: minus on the old owner, plus on
    the new; evaluated by the Rust evaluator, so the digits SQL adds), and `zn_sql::query::Adjust` /
    `Tx::adjust` adds them in one statement (`coalesce(c, 0) + delta` from `unnest` of an id and a
    numeric array; zero deltas write nothing; `version` untouched, like a `Recompute`), one statement
    per `MAX_ADJUST_OWNERS` (10,000) owners, never a cut; an owner twice is refused (`ZN-S310`,
    `UPDATE ... FROM` would drop one delta); a delta with more decimals than the column keeps is
    refused before sending (`ZN-S312`, `Adjust.stored`), never rounded; past the column's precision
    `22003`, `ZN-H409`. Owners are sorted by id, so the per-owner primary key probes of two
    overlapping adjusts lock rows in the same order and wait instead of deadlocking; a deadlock with
    another statement that locks the same rows in another order is retried like every lost deadlock
    of the write path (zn-sql `retrying.rs`). The delta follows `sum` over one `children` relation
    (`formula::Relation::Children`), optionally rounded to a scale every term already fits
    (`round(sum(lines.amount), 2)`); anything else answers `None` and the owners get a full
    `Recompute`: a sum over `ref_many` (a link change has no term of its own), a term that holds a
    `sum` itself (a grandchild's write changes a child's term), a term with more decimals than the cut.
    A change that fans out to more than 10,000 owners (decisions 4 "Round trips", the recompute
    fan-out cap) goes to a job that marks them stale until done (C4c, section 11). Full `Recompute` stays for install, on demand, and the fan-out of a change to
    something the term reads through a child's `ref` (the product's price changes every line's term):
    `zn check` warns about such a stored sum, and about a stored sum over `ref_many` (`ZN-E296`). Proven by `zn-logic/tests/delta.rs`: 1,000
    random child creates, updates of amount, rate and owner, and deletes over 20 owners in two tenants
    with the same ids, as `zn_app` with row-level security forced; after every step each owner's
    adjusted sum equals a full recompute to the last digit. Wiring into the write path is C4c's
    (contracts-next 4.4): nothing in zn-server calls `Adjust` yet; the delta then runs in the same
    transaction as the child write (rule 21, SQL transactions). Known limit, hot owners: one row
    receiving most child writes serialises them on its row lock. The alternative, recorded for when a
    benchmark shows it: an append-only balance model (each child write appends its delta as a row)
    summed on read, with periodic snapshots that fold the old rows into one, so writers never wait on
    one row.
  - Mail definitions (2026-12-13, Mail M0-C4; the design is kept in the private notes;
    mail uses the codes reserved for its branch, `ZN-E300`-`E309` and `ZN-M105`-`M108`, in place of the
    design's draft E280-E289, which stay free):
    - Layout: `mail/<name>/<name>.ts` exports exactly one `mail("<module>:<name>", {...})`, beside
      `<name>.html` and `<name>.css`, an optional `<name>.test.ts` and nothing else (ZN-M106);
      `mailboxes.ts` exports `mailbox(...)` results (ZN-M107). A role name without a module is the
      module's own. The sandbox loads the mail files like model files and the build checks again that
      every folder gave its definition.
    - Manifest (additive, format 1): top-level `mails` and `mailboxes` after `schedules`, sorted by id.
      A mail holds id, label, help, model, `records` (`one` or `many`), `stream` (`transactional` or
      `campaign`, paired with one and many), `to` (1 to 10 paths ending in `email` fields), optional
      `language`, `company` and `from` (`company`, the default and left out, `user` or `{ path }`),
      `replies` (`anyone` or `recipients`), `roles` (at least one), `extra` (roles that may add their
      own addresses, transactional only), `subject` with `{path}` slots each listed in `reads`,
      `data` (an exported function), `list` (campaign only), `expires_s` and `timeline`, and `ai`
      (`confirm` or `never`; campaigns `never`). A mailbox holds id, label, help, model, `role` (its
      functions run as that role, never as a user), `accept` (`anyone`, the default, `known` or
      `aligned`), `create`, `reply`, `acknowledge` (a transactional mail on the same model) and
      `writes` (sorted, at least one). `capabilities.timeline` is an object `{ post?, internal? }` of
      role ids; `true` in older manifests reads as `{}`. An action may declare `sends: [mail ids]`,
      never empty and never with `ai: "auto"`.
    - Sending: `ctx.after.mail("<id>", record, { to?, cc?, bcc?, key?, at? })` records `{ op:
      "send_mail", mail, record: id | { tmp }, to?, cc?, bcc?, key?, at? }` (`at` in epoch
      milliseconds, a deviation from the design's ISO string, like the 72 h `expires` below: a number
      crosses the sandbox, the op and the queue without a date parser) in the action's write set, so the send is queued in the action's transaction and
      composed after commit as the caller; a rolled-back action sends nothing. The SDK refuses a mail
      the action's `sends` leaves out (ZN-M108) and zn-runtime parses the op with the same limits. The
      server refuses the op with `logic.contract` ("this server does not send mail yet") until mail N1
      applies it; a test sends it alone and after a create and checks nothing is committed. A `key` is
      1 to 200 visible characters (no control character, line break, white space or Unicode format
      character such as U+202E or U+200B) and an address refuses the same format characters, on the
      SDK's and zn-runtime's side alike.
    - N1's host checks re-check `sends` itself, whatever the SDK did: the mail is in the action's
      `sends`; the record (an id or a `tmp`) is of the mail's model and readable by the caller
      (otherwise not found, like any unreadable record); the caller holds a mail role, plus one of
      the mail's `extra` roles for every address added through `to`, `cc` or `bcc`. `at` gets a bounded
      far-future limit in N1 (a named operator setting with a documented default); until then only
      "a non-negative safe integer" is checked.
    - Limits: `MAX_MAIL_EXTRA` 50 extra addresses over `to`, `cc` and `bcc` together and `MAX_MAIL_KEY`
      200 characters for the idempotency key become operator settings in N1 (protection limits, rule
      18), the SDK's value then an upper bound, and the test reading the Rust constants changes with
      it. The rest are manifest-contract constants, not settings, because a definition that passes
      `zn check` on one server must pass on every other: `MAX_ADDRESS` 254 bytes per address,
      `MAX_MAIL_TO` 10 recipient paths per definition, 64 reads, 64 bytes for a mail or mailbox name.
      Each is tested at the limit and one past it, and packages/sdk/test/mail.test.ts reads the Rust
      constants and fails when the SDK's differ.
    - `expires_s` is at most 72 hours (ZN-E302). The design's own example says `"7d"`, against its
      rule of 72 hours; the rule stands, because a message still undelivered after three days (a quote,
      a reset link) is stale by the time it arrives.
    - `zn check`: E300 paths (resolved as the module sees them, at most 4 steps, ending in the right
      kind, never a secret, every subject slot read, at most 64 reads), E301 shape, E302 expiry, E303 a
      model or role unknown or not visible (mails, mailboxes, timeline roles), E304 `sends`, E305
      `sends` against the AI mode, E306 mailboxes (writes stored, non-computed, non-file fields, the
      role may create, and update when `reply` is set, the acknowledgement fits), E308 (a warning: no
      role that may run an action may send a mail it lists in `sends`) and E309 (`company` ends in a
      ref to the company model, the one the principal's `company` points to; not checked when the
      installation declares no principal). E307 is reserved: inbound text written to a field not
      declared untrusted, which lands with the AI contract's untrusted flag (E251) before any AI path
      reads what a mailbox wrote.
    - Not in this step: compiling templates and checking `reads` against them (T2), `z-if`
      conditions, attachments, the `post_message` op, running `data` and the mailbox functions (N1,
      N4), campaign sends over a filter (N3), and typed paths through the generated registry.
  - Call definitions (D3, owner, 2026-12-15; the framework side, outcomes, pinned values, gates, limits
    and round trips are section 2.3 "External calls in a business flow"; codes `ZN-E310`-`E319` and
    `ZN-M140`-`M144`, reserved). Modelled on mail definitions, so modules stay off the network and
    `zn check` has something to check: a module declares what to call and what to write back, never
    how to reach the network.
    - Layout: `calls/<name>/<name>.ts` exports exactly one `call("<module>:<name>", {...})`, beside an
      optional `<name>.test.ts` and nothing else. The functions it names are exports of a model or lib
      file, as for mailboxes.
    - Manifest (additive, format 1): top-level `calls` after `mailboxes`, sorted by id. A call holds id,
      label, help, model (its module's own or one it sees), `records` (`one`; `many` later), `roles` (at
      least one; the caller must hold one), `to` (`{ path }` ending in a `url` field, a
      `Destination::Public`, https only; or `{ endpoint: "<name>" }`, an operator endpoint the
      deployment configures under that name, a `Destination::Operator`, never built from tenant input),
      `method` (`GET`, `POST`, `PUT`, `PATCH`, `DELETE`), optional `auth` (`{ secret, header, template
      }`, a tenant secret by name, sent only to the origins the secret is bound to, waiting for the
      secrets work), optional `headers` (at most 16 more request header names the `request` function may
      set; never `authorization`, `cookie`, `host`, `content-length`, `transfer-encoding`,
      `connection`, a `proxy-` header, the `auth` header or the `dedupe` header), `dedupe` (`{ header
      }`, `{ lookup: { request, reply, method? } }` or `"none"`), optional `waiting` (a condition on the
      model, the state the call needs: `registration = pending`; a record that no longer matches it at
      the claim is not sent; it is a state, never an access control), `reads` (at most 64 paths,
      resolved as the module sees them, at most 4 steps, never a secret, like mail, and never ending in
      or crossing a compute logic runs on read, `ZN-E311`), `request`, `reply` and `failed` (exported
      functions), `writes` (sorted stored, non-computed, non-file fields of the model, each of which
      every role of the call, or its `runAs` role, may update, `ZN-E312`; may be empty for a call whose
      answer changes nothing), optional `runAs` (a role of the module that the call runs as instead of
      the caller; only with `ai: "never"`), `ai` (`confirm` or `never`), `expires_s` (1 s to 72 hours)
      and optional `calls` (the calls its `reply` may queue, a compensation, each on the same model
      with the same `runAs` and paths crossing only models its own cross, `ZN-E313`).
    - Actions: an action may declare `calls: [call ids]`, never empty, never with `ai: "auto"`, and never
      with an `ai` less strict than any call it lists (`confirm` beside a `never` call is refused), as
      for mail.
    - Queueing: `ctx.after.call("<id>", record, { key? })` records `{ op: "call", call, record: id |
      { tmp }, key? }` in the action's write set, so the call is queued in the action's transaction; a
      rolled-back action calls nothing. `key` follows mail's rule (1 to 200 visible characters, no
      control, white space or format character), checked by the SDK and zn-runtime alike, and required
      when the call's `dedupe` is `header` or `lookup` (`ZN-M140` from the SDK and zn-runtime, the same
      refusal from the server's host check); the receiver gets a hash of the tenant, the call and the
      key (section 2.3 "Two keys"), never the key itself.
      The values the body will be built from are pinned at this moment (section 2.3 "Pinned values"): an
      edit before the send fails the call "changed", so a new attempt after a change takes a new key
      (the record's `version` in the key does it). The SDK refuses a call the action's `calls` leaves
      out; `reply` may queue another call the same way (the compensation of a late answer), limited to
      the calls the definition lists in its own `calls`, for the unit's own record only, run as the
      parent's principal (section 2.3 "How it runs", a compensating call).
    - Host checks (the server, whatever the SDK did): the call is in the action's `calls`; the record (an
      id or a `tmp`) is of the call's model and readable by the caller (otherwise not found, like any
      unreadable record); the caller holds one of the call's roles. Under `runAs`, also: the caller may
      read every model the `reads` and `to` paths cross, else the op is refused exactly like an
      unreadable record. Row by row, the pinned values do the rest: they are read as the caller at
      enqueue and compared with the role's read at the claim, so a row the caller could not see, or a
      value changed afterwards by anyone, ends the unit `failed` with nothing sent (rev14, third review:
      this replaces the freeze and its `zn check` rules, which left children, recomputes, `set_null`
      clears and a re-entered `waiting` open; the write-path codes reserved for the freeze,
      `ZN-H480`-`H484`, are free again). Tests: a caller without read on a model one path crosses cannot
      queue a `runAs` call (the answer equals a missing record's, byte for byte), the same caller with
      read can; the pinned-value tests of section 2.3.
    - The functions: `request(record, ctx)` returns `{ body, query?, headers? }` (JSON; only the header
      names the definition lists; decimals as canonical strings, section 2.1) from the values the claim
      read; `ctx` holds the call id and the receiver key (the hex hash, for a receiver that wants it in
      the body) and nothing that changes between sends: no clock, no random value, no counter (rev14c),
      so a resend under one receiver key builds the same body; a body that needs a time reads it from a
      stored field in `reads`; `reply(record, answer)` gets `{ status, body }` and returns the field values
      to set (only `writes`) and any compensating call; `failed(record, reason)` gets `{ code, status? }`
      and returns the field values to set. Each is written per record, and one generated batch entry loops
      over the job's units in one sandbox call. They run with no transaction open and read only what `reads`
      names.
    - Untrusted text: a text field in `writes` holds what a remote service sent, so once the AI
      contract's `untrusted` field flag lands (`ZN-E251`), a text field a call writes must be declared
      untrusted, like a mailbox's (`ZN-E307`); its code is reserved now in `ZN-E310`-`E319`.
    - `zn check` (codes from `ZN-E310`-`E319`, the rest assigned by the builder): the paths of `reads`
      and `to` (one ending in or crossing a compute logic runs on read, `ZN-E311`, assigned now), the
      shape, the headers, the expiry, an unknown or invisible model or role, an action's `calls`,
      `calls` against the AI mode, `runAs` on a call that is not `ai: "never"` (rule 10; `ZN-E310`,
      assigned now), `writes` (a field a role of the call, or its `runAs` role, may not update,
      `ZN-E312`, assigned now), a compensation listed in `calls` with another model or `runAs` or paths
      crossing a model the parent's do not (`ZN-E313`, assigned now), and a cycle in the graph of
      definitions' `calls` (A queues B and B queues A, or A itself): refused, so compensations end; with the
      graph acyclic, a chain is as long as the module's definitions at most, and no depth setting is needed.
      Two warnings: `dedupe: "none"` on a call that is not a `GET`, and a `runAs` role whose record
      rules on a model the call's paths cross name `$ctx company` (`ZN-E314`, assigned now: a role run
      has no current company, so such rows are never readable and the call can only fail).
    - Recipe for module authors, "Calling another service". Your logic never talks to the network.
      Declare a call, list it in the action's `calls`, queue it with `ctx.after.call`. Give the record a
      state field for where the call is and name it in the call's `waiting`. The call sends the values
      the record had when it was queued; if they change before the send, the call fails "changed" and
      the user queues it again. `reply` and `failed` return the fields to set; the write-back lands even
      on a row your `immutable_when` locks, for those fields only. If the user must wait for the answer,
      reserve: a waiting state, `when` guards on the next actions, a schedule that releases old
      reservations. Always pass a stable key (required with `dedupe` `header` or `lookup`), take a new
      one when the values changed, and choose `dedupe` honestly. Read stored fields, stored computes and
      formulas only (a compute logic runs on read cannot be pinned, `ZN-E311`), and give the call's
      roles, or its `runAs` role, the right to update every field it writes (`ZN-E312`). A compensation
      that must finish even when its user is deactivated (a void that releases money) uses `runAs`, and
      so does its parent (`ZN-E313`): a caller-run compensation is buried with `ZN-J717` once its user
      is deactivated. `runAs` covers deactivation only: a user deleted meanwhile has no company links,
      so on a model with a company rule the compensation reads nothing and ends `failed` "gone", with a
      timeline line, for a person to act on. Offer a "try again" on an `answered` unit (the answer could not
      be written) only for a call whose `dedupe` is `header` or `lookup`, so a resend cannot act twice. Two
      worked examples, in short form:
      - *Registering an invoice on posting* (fire after commit). An `invoicing` module must register a
        posted invoice with a public registration service, which answers a registration id. Fields on
        `invoicing:invoice`: `state` (`draft | posted`), `registration` (`none | pending | registered |
        rejected | unknown`), `registration_id`, `registration_note`. The call
        `invoicing:register_invoice`: model `Invoice`, records `one`, roles `[Accountant]`, `to: { path:
        "company.registration_url" }`, `waiting: registration = pending`, method `POST`, `auth` by the
        secret `invoicing:registry_token` (bound to the service's origin when it is stored), `dedupe: {
        header: "idempotency-key" }`, `reads` the number, date, customer tax id, line amounts and total,
        `request: "buildRegistration"`, `reply: "onRegistered"`, `failed: "onRegistrationFailed"`,
        `writes` the three registration fields (which `Registrar` may update), `runAs: Registrar`, `ai:
        "never"` (a role-run call is never queued by AI, rule 10; posting stays a person's action),
        `expires_s` 86,400. The `post` action (`ai: "never"`) lists it in `calls`, sets `state = "posted"`
        and `registration = "pending"` and queues it with `` { key: `register:${inv.id}` } `` (the receiver
        sees the hash of the tenant, the call and this key, so two tenants' invoice 42 never collide). The
        posting user must be able to read the invoice, its customer, its lines and the company (the `runAs`
        host check); the values are pinned as that user read them, so the registrar role sends exactly the
        posted invoice, and an invoice changed before the send (a line edited, the customer repointed, the
        company's URL changed) fails "changed" with nothing sent. A 2xx sets `registered` and the id; a
        validation 4xx sets `rejected` with the service's message (the function shortens it to the field's
        length itself, the write path never cuts; the note is an untrusted field); a 5xx, a timeout, or a
        unit left `sending` retries with the same `idempotency-key`. A service without such a header that
        can be searched by invoice number takes `dedupe: { lookup: { request: "findRegistration", reply:
        "onFound" } }` instead. Attempts used up: `unknown`, and a "Register again" action queues the call
        again with the same key.
      - *Authorising a payment, with expiry and void* (reserve then confirm). Card data never reaches
        znova: the provider's hosted form returns a single-use token, stored in `payment_token`, a plain
        text field, not `secret`: it is useless without the tenant's provider credential (the secret,
        bound to the provider's origin), `reads` may name it, and `reply` clears it once used (rule 11
        covers the credential, never this token). `sales:order` gains `payment` (`none | authorizing |
        authorized | declined | expired`), `payment_token`, `payment_ref`, `payment_amount` and
        `reserved_until`. The calls are the sales module's own, `sales:authorize_payment` and
        `sales:void_payment` (a call on another module's model would need that model in the module's
        `depends` and its fields in that module's public surface, rule 5; keeping the calls in `sales`
        avoids it). The action `authorize` (`ai: "never"`) sets `payment = "authorizing"` and
        `reserved_until` 15 minutes ahead and queues `sales:authorize_payment` (`waiting: payment =
        authorizing`, `reads` the amount, currency and token) with ``
        { key: `auth:${order.id}:${order.version}` } `` (a new attempt after a change has a new version,
        so a new key); that call has `dedupe: { header: "idempotency-key" }`, and its `reply` maps an
        approval to `authorized` with the reference and the authorised amount in `payment_amount`, a
        decline to `declined` with the reason, and in the same write clears `payment_token` (rev14: a
        model `immutable_when` on the token would have refused this write and ended the happy path
        `failed`; the pinned values already guarantee the token, amount and currency sent are those of
        the click). Amounts cross as decimal strings, never floats. A schedule
        `release_stale_authorizations` every 5 minutes moves `authorizing` orders whose `reserved_until`
        passed to `expired`; a late approval sees `expired` in `reply` and queues `sales:void_payment`
        (listed in the authorise call's `calls`; the void lists none, so the graph has no cycle). Both
        calls declare `runAs: PaymentAgent` (so `ai: "never"`, like the actions that queue them;
        rev14d): the void must run even when the user who clicked is deactivated a minute later (a
        caller-run void would be buried with `ZN-J717` and the money would stay reserved), and
        `ZN-E313` makes the authorise call use the same role; `PaymentAgent` may update the payment
        fields both calls write (`ZN-E312`), and the clicking user must be able to read the order (the
        `runAs` host check). If that user is deleted rather than deactivated before a late approval,
        their company links are gone, so on an order model with a company rule the void reads nothing
        and ends `failed` "gone" with nothing sent and a timeline line: the order stays `expired` with
        the reservation open at the provider until a person voids it there. The
        action `ship` has `when: payment = authorized and amount_total = payment_amount`, so an order
        changed after the authorisation needs a new one; capturing later is a plain fire-after-commit
        call that reads `payment_amount`. No lock is held at any point between the click and the answer.

- **Vocabulary for core business entities is our own.** People and organisations are `contacts:contact`
  (never the reference platform's word for them); sales vocabulary uses generic terms (lead, stage, quote, order, invoice) without
  copying another platform's field set or lifecycle (no lead-to-opportunity conversion, stage "fold" or
  "expected revenue" fields). The guard bans the giveaway terms.

- **Base units** (lead, 2026-12-17, SDK-12). A unit category has at most one base unit: `base:unit.base`
  (a bool, false by default) marks it, the stored compute `base_of` holds the unit's category when `base`
  is true and the factor is exactly 1, and nothing otherwise, and the unique constraint `base_unique` on
  `base_of` is a plain unique index (`NULLS DISTINCT`, section 5), so any number of other units leave it
  empty and a second base unit of one category is refused by the database, race-free, at the write that
  makes it (409 `ZN-H416`). A unit marked base whose factor is not 1 is not the base unit: its category
  has none until the factor is 1 again (review rev50). Chosen over a check that holds a marked unit to the
  factor 1 (`base_factor`, removed): shipped data cannot condition on a tenant's own factor, so a tenant
  that legitimately rebased a category (gram 1, kilogram 1000) would have been held at the upgrade with
  hand SQL as its only fix; a category without a base unit still converts correctly (below). Other units
  may also have the factor 1 (an alias such as a piece beside the unit), which is why the flag is explicit
  and not "the unit with factor 1". Rejected: a logic check over the category's units (loads every unit of the
  category on each write and two concurrent writes could each pass), a `base` reference on the category
  (the category and unit data files would reference each other, a cycle the shipped data cannot load).
  "At least one base unit" is not checked at write time: a new category exists before its first unit,
  and swapping the base unit passes through a moment with none; quantities convert through the factors
  alone, so a category without a base unit converts correctly. Base's shipped data has exactly one per
  category, tested in `modules/data.test.ts`.
- **Base 0.1.0 to 0.2.0 on an existing tenant** (SDK-12; `crates/zn-install/tests/base_upgrade.rs`
  installs 0.1.0 with data, upgrades, and a second run changes nothing). The expand adds `base`
  (constant default false, no rewrite) and `base_of` (nullable, its foreign key and index) and builds
  the `base_unique` index concurrently while every `base_of` is still empty. The shipped data step
  writes `base: true` on the six shipped base units (a field never shipped before, so no tenant edit is
  overwritten), and the recompute of the new stored compute fills `base_of` for every unit, keyset paged
  (section 5). Logic constraints added by an upgrade check no existing row (section 2.2): a stored
  login not in the sign-in form stays as it is and still signs in (its credential holds the normalised
  form); it is refused only when that user's login is written next. A tenant that rebased a category
  (kilogram's factor 1000, gram's 1) upgrades: its kilogram is marked base and `base_of` stays empty, so
  that category has no base unit. A tenant that had moved one of the six shipped base units into another
  category beside that category's base unit (metre into weight) is held with `ZN-M160`: the data step's
  compute cascade gives both units `base_of` = weight and the database refuses the second (section 5
  "Shipped data"); every other tenant moves. The fix is the tenant's data: move the unit back to its
  category or give it a factor other than 1 (the operator, in that tenant's rows), and the next install
  run moves the tenant and deletes the hold; `zn tenant release` is needed only when a new release must
  pass first (`ZN-M091`). The test proves the hold, the other tenant moving, the run after the fix, and a
  last run that skips both.
- **A company is never its own ancestor** (lead, 2026-12-17, SDK-12): needs the framework, not built yet.
  The module surface cannot express it without a cap: a logic check sees only the paths its `uses`
  declares, a fixed depth, and a stored compute of the ancestor path would recompute one level per
  round (at most 256) and grow with the depth. The proposal for the lead: a check form
  `{ acyclic: "<ref field>", message }` (manifest `{ kind: "acyclic", name, field, message }`, the field a
  `ref` to the model itself), checked after the write set by one recursive statement over the rows whose
  field changed (walking up by primary key, Postgres' `CYCLE` clause so a cycle already stored elsewhere
  still ends), under a transaction lock per (tenant, model, field) so two concurrent re-parentings cannot
  each miss the other's edge; any depth, one statement per write set, inside the statement timeout.
  `base:company.parent` declares it once the form exists.

## 5. Migrations and upgrades

- Declarative by default: the planner diffs the installed manifest against the new one and emits ordered,
  lock-safe operations. Hand-written code only for real data changes (`defineMigration`).
- Stable ids in a generated, committed `schema.lock.json`; ids are never reused. A rename needs no DDL. A
  name that vanishes while a new one appears fails the build until `zn-build --rename` or `--retire` says
  which (the `zn` CLI wraps them as `zn rename` and `zn retire`).
  Scopes follow `physical.rs`: model ids per module, field ids per (declaring module, model). Fields a
  module adds to another module's model are numbered in its own lockfile under `extensions`, keyed like
  `physical::ModelKey` by the owner module and the model's stable id read from the owner's committed
  `schema.lock.json`, so the owner renaming its model keeps the scope. The next id is one above the
  highest ever used, retired included, and no scope is ever dropped. A name that vanishes alone is retired.
  When the owner replaces an extended model (same id, new stable id) the build stops (`ZN-M031`) until
  `--retire <model id>` confirms. Every copy of the owner's lockfile on the module path must agree.
- Drops are soft: retire first, archive values for 30 days, purge only in an explicit, human-approved step.
- Every release is expand, then backfill, then contract. Release N works against schema N-1 and N.
  Start checks that refuse what they do not know honour this too: the across role check tolerates a
  reviewed-shape definer a newer release added (section 7.1 "Held tenants listed across tenants").
  `lock_timeout` 3 s with five retries and jitter (section 8 "Limits per lane"), `CONCURRENTLY` (its steps
  under a longer lock wait of their own, "Concurrent steps wait longer" below), `NOT VALID` then `VALIDATE`, no
  in-place type changes.
- Data migrations are keyset-batched, resumable and idempotent; CI fails one whose second run changes a row.
- Backfills and data migrations run per tenant with an explicit transaction-local tenant setting, as a
  role without `BYPASSRLS`. Owning a table does not bypass `FORCE ROW LEVEL SECURITY` (only a
  superuser or `BYPASSRLS` does), so row-level security stays on for migrations too.
- Framework upgrades ship a codemod recipe, a manifest upcaster and an eval for every breaking change;
  `zn upgrade` steps one minor version at a time and proves the result with `zn check` and `zn test`.
- Fleet rollout: internal, 1 % canary, 10 %, 50 %, 100 %, with automatic gates; pause, resume and re-run
  are always safe.
- Risk levels R0 to R3. R2 (data-changing) needs a human to approve the plan hash; R3 (destructive) also a
  typed confirmation. Agents never hold production credentials; apply runs only in the control plane.
- **Migrations run outside server startup (owner, 2026-12-05, Q6; as built 2026-12-18, the `migrate-out`
  brief).** In production a separate step, `zn migrate` (a Kubernetes Job before the rollout;
  `znova upgrade` in self-host), runs the framework migrations, the schema expand and the per-tenant data
  steps, takes the migration lock with a bound (`ZN_MIGRATION_LOCK_WAIT_MS`, never "waiting without a
  timeout"), and records each long concurrent index build as its own step so a stopped run continues with
  the next one. Reason: an index build on a very large table inside the first new instance's startup takes
  hours; the orchestrator's probe kills it, the build is left `INVALID`, the next start drops it and begins
  again, and the rollout never completes, while every other new instance waits on the lock. And a serving
  process that holds the database owner's URL for its whole life gives a sandbox escape owner rights (it
  could turn `FORCE ROW LEVEL SECURITY` off: system review 2026-12-17, F1). This settles the contradiction
  between "apply runs only in the control plane" (here) and "the server is the one runner" (7.1): the
  control-plane step is the runner. The design:
  - **Two modes, one setting:** `ZN_MIGRATE_ON_START` `off` (the default) or `on`; any other value refuses
    the start (`ZN-H430` wrapping `ZN-H498`). Default `off` because a production deployment must never
    get owner rights by forgetting a setting; the paths that want the old behaviour say so: the server
    tests that start the whole binary set `on`, `zn serve` (dev) follows the server and its help says to
    run `zn migrate` first or set `on`. `on` is for development and a throwaway single machine only. The
    self-host files (not written yet; section 8) run `zn migrate` as a one-shot service the server waits
    for (`depends_on: condition: service_completed_successfully`), or start with `zn migrate && exec env
    -u ZN_ADMIN_DATABASE_URL zn serve`, so the serving process never has the owner URL in its
    environment. A `ZN_ADMIN_DATABASE_URL_FILE` setting was considered and rejected: code that escapes
    the sandbox runs as the same user and rereads the file, so it closes nothing that `on` leaves open.
  - **`off`: the server needs no owner credentials.** A serving process given `ZN_ADMIN_DATABASE_URL`
    refuses to start (`ZN-H430` wrapping `ZN-H503`, the URL never in the message): a deployment that
    left it in the server's environment is told at once instead of carrying owner rights unused. The
    zn commands that read the same settings are not affected. A start reads the installed schema
    version in **one statement on the control role** (`Control::schema_version`): the ids of this
    binary's framework migrations missing from `zn_migration`, the `dev` flag, whether a session holds
    the migration lock (`pg_locks`, readable by every role: an advisory lock of type `advisory`,
    granted, in this database, the bigint key split into `classid` and `objid`, `objsubid` 1), how many
    tenants have no `zn_tenant_sync` row, counted up to `UNSYNCED_CAP` (10,000) and `capped` past it
    (review 2026-12-19: every id in one array was 81 ms and 689 KB at 100,000 tenants, on every check,
    while the start only counts them; the exact set is what `zn migrate` moves, one line per tenant;
    logged as serving on unfinished data steps; the holds
    themselves are read in one more statement across tenants, `zn_held_tenants`, section 7.1 "Held
    tenants listed across tenants", 2026-12-18), and the newest three rows of
    `zn_schema_release` (a release in progress, the settled one and the one before, as the executor
    reads them). The control role gets `SELECT` on those four tables through a new framework migration,
    `server-0002-control-reads`, last in the order; they hold no row data and no secret, the control
    role already lists the tenants, and the application role still reaches none of them (`ZN-H434`). A fresh database (`42P01`) or the grant not yet applied
    (`42501`) reads as "not migrated". `zn_install::fit` (pure, the executor's own rules) compares the
    installed state with the module path: the same target, or an older release of the installed modules
    (only lower versions: during a rolling deploy release N-1 runs against schema N, above),
    serves; a release toward another target still `expanding` serves only when the settled
    one is this target or newer, as the executor's start does today. Anything else is **behind**:
    framework migrations pending, nothing installed, a target not installed yet, this target's own
    release still expanding, a module removed, or **this target while a run holds the migration lock**
    (`Behind::Running`): the executor records the release `expanded` before its data half (recompute,
    shipped data, the tenants' `zn_tenant_sync` rows), so a release alone does not mean the run is
    done; the lock does, since every runner (`zn migrate`, an `on` start, `zn tenant create`) holds it
    to the end. A newer release (an older binary in a rolling deploy) still serves while a run holds
    the lock, so the pods of the previous release keep their capacity. Behind, the server binds its API
    listener and serves a waiting router: `/health/live` answers `200`, `/health/ready` and every other
    path `503 ZN-H495` with a generic message ("not one this release serves; run zn migrate"): the
    readiness route is unauthenticated, so what is behind is named only in the log. It checks again with backoff (1 s, doubling,
    jittered, at most `ZN_SCHEMA_CHECK_MAX_MS`, 30 s by default, 1,000 to 600,000, `ZN-H501` inside
    `ZN-H430`); a check that fails on the database is logged (`ZN-H502`) and tried again. It never
    takes the migration lock and never waits on DDL. Once the schema fits, the start goes on as today
    without the executor (isolation, pool and across-role checks, the holds of the tenants without a
    finished run, the registry from the module path's manifests and the installed catalog, the bundles
    checked as `zn migrate` checks them) and serves on the same socket. So a server started before the
    `zn migrate` Job serves once the Job is done, and not while it runs. Not checked, on purpose:
    whether each tenant's data steps ran for this exact run key, since the key depends on `--demo`,
    which a server does not know. What that leaves: a run that crashed between tenants (the lock ends
    with its session) fails `zn migrate`, which is run again; until then a tenant it had not reached
    serves on its previous data steps, and the start logs how many tenants have no finished run. The
    holds are tenant rows behind row-level security, so the start reads them one tenant transaction per
    tenant without a finished run: none or a few (the held ones) once a run finished, as many as the
    tenants only after a crashed run or for an older binary started while a newer run holds the lock;
    the executor itself reads them the same way for every tenant it moves. One statement for them needs
    a cross-tenant listing of held tenant ids (7.1 "Cross-tenant functions"), a reviewed addition to
    that fixed set: noted in status.md Next, not done here. The waiting router has no observation layer
    and the operator listener starts with the application, so the wait is seen in the log and in the
    readiness answers.
  - **The first `zn migrate` after this change moves every tenant once.** `zn-install`'s `lib.rs` is in
    `zn_install::sync::SOURCES`, so adding `pub mod fit` changed the run key, and that run re-runs every
    tenant's data half (intended: the key says "this code has run here"). Servers of this release stay
    not ready while it holds the lock, and servers of the previous release keep serving.
  - **`on`: migrate at startup, then forget the owner.** `ZN_ADMIN_DATABASE_URL` is required (`ZN-H430`
    wrapping `ZN-H500`). The start takes the URL out of `Config` first, so the served configuration
    never holds it; it runs the framework migrations, then the install executor (expand only), as the
    server did before, and drops the URL, every owner connection and the executor before the listener
    binds: the served process holds no owner connection. Refused when another instance is connected
    (`ZN-H496`): under the migration lock, before any DDL, the owner connection counts the backends of
    this database whose `application_name` is `znova-server`, its own excluded; every pool of a server
    sets that name (over the URL's own), so another instance is seen whatever its role or mode, while
    `zn` commands and test harnesses, which connect as the same roles with the default `znova` name,
    are not. The lock makes it race-free: the start keeps holding it after the framework migrations
    until its own named control connection and request pool are open (`migrate::Alone`), and only then
    unlocks and runs the executor (which takes the lock again), so of two instances starting together
    the second gets the lock only once the first's connections exist, and sees them; a test starts two
    at once and expects exactly one `ZN-H496`. Limits, in the code's row: servers of a release before
    this one set no name, so the first upgrade with `on` beside an older running server is not
    guarded; and any login can set the name, which can only block `on` starts (a denial of service by
    someone who can already connect), never let one through. Caveat, written in the help: the URL stays
    in the process environment (clearing it is `unsafe` in Rust 2024, which the crate forbids), so `on`
    protects against a leak through our own structures, logs and `Debug`, not against code that
    escapes the sandbox; the protection against that is `off`.
  - **`zn migrate`, `zn plan`, `zn tenant create` and `zn tenant release`** keep using the owner URL and
    refuse without it (`ZN-C720`). The framework migration lists are built once, in
    `zn_server::migrate::lists`, for the server, the CLI and the start check.
  - **Round trips (rule 17):** the start check is one statement per check on the control connection,
    the lock test included (`tests/migrate_out.rs` counts it with and without a run holding the lock);
    the serving path is unchanged. A start with nothing to migrate sends fewer statements than before
    (no owner connection, no lock, no ledger read, no executor).
- Import: parse, profile, map, validate, dry-run, commit; every import can be undone and re-importing the
  same file is a no-op.
- Planner shapes (`zn-schema`): every table starts with the system columns and the key `(tenant_id, id)`.
  Its primary key and identity sequence are named `<table>__id__pk` and `<table>__id__seq`; a link table
  is `(tenant_id, source, target)` with key `<link>__link__pk`. Creating a table is one op, run in one
  transaction: the table, ENABLE + FORCE row-level security with one `tenant` policy on
  `zn_sql::TENANT_POLICY_EXPR` (`tenant_id = (SELECT NULLIF(current_setting('zn.tenant_id', true),
  '')::bigint)`), and the grants of the application role (`PlanInput::app_role`, an `AppRole` that is never `public`, a special role or a `pg_` role: `ZN-S340`): `SELECT, INSERT, UPDATE,
  DELETE` on the table and `USAGE, SELECT` on its id sequence. So a table never exists without isolation or
  access, and a session without a tenant reads and writes nothing.
  Strings are `text` with a named length check and enums `text` with a named `IN` check, so raising a max
  or adding keys swaps a constraint (`NOT VALID`, then `VALIDATE`) and never changes a type. References
  are composite foreign keys, always indexed; `set_null` clears only the reference column
  (`SET NULL (col)`); `ref_many` link tables cascade on both sides. Unique constraints are unique indexes
  on `(tenant_id, columns)` with the default `NULLS DISTINCT`, so many rows may leave a nullable unique
  field empty. File fields hold their object handle as `jsonb` until section 7.8's storage change makes
  them a `bigint` reference to `zn_file` under the derived column `<field>__file`. Names containing `__` are refused, and
  every planned table, index, key and sequence name is checked against the installed ones.
- **Planner shapes at scale (audit 3, 2026-12-05; planned).**
  - *Sequence ranges* (owner, Q1; `cells` brief): every identity sequence is created in its cell's range
    (section 3 "Cells and id ranges").
  - *`scale: "large"`* (owner, Q2; `partitions` brief): partitioning is opt-in. A model marked `scale:
    "large"` (stock moves, journal lines, order lines, messages) is created `PARTITION BY HASH
    (tenant_id)` with 16 partitions from its first migration; every other model stays one plain table.
    Adding or removing `scale` on an installed model is refused with `ZN-M100` (no ALTER partitions a table;
    it needs a new model and a data migration), and `zn maintain` uses the owner connection (decided by the
    owner, 2026-12-05, NS 3). The primary key `(tenant_id, id)` and every tenant-led unique key and
    foreign key already contain the partition key, so rule 8 needs no change. Reason: one shared table of
    a pool database past a terabyte cannot be vacuumed or indexed in reasonable time, and converting it
    later is a full rewrite (rule 18); partitioning every table instead would multiply planning work for
    reads that join up to about 19 tables.
  - *Time-partitioned framework tables* (owner, Q2): the change log, finished jobs and audit are
    range-partitioned by time from their first migration; partitions are created ahead automatically (3
    periods at every install run and by `zn maintain`, section 8) and retention detaches and drops them.
  - *Indexes on partitioned tables* are built without blocking: `CREATE INDEX ... ON ONLY` the parent, then
    `CREATE INDEX CONCURRENTLY` per partition and `ALTER INDEX ... ATTACH PARTITION`.
  - *Storage parameters* (audit 3 T5): typed `fillfactor` and per-table autovacuum settings on
    `CreateTable` and a metadata-only `AlterTableSet`, set on update-heavy framework tables (queue,
    schedules, sessions, cursors, quotas) and on `scale: "large"` partitions. Reason: the default
    autovacuum scale factor 0.2 lets a 7 M-row queue collect 1.4 M dead rows before it is vacuumed.
  - *Extended statistics* (audit 3 T8; `order-index`): with each derived `(tenant_id, x)` index, `CREATE
    STATISTICS (dependencies, mcv) ON tenant_id, x`, and higher per-column statistics targets on `scale:
    "large"` models, so one big tenant's value distribution does not decide every small tenant's plan.
- **Indexes for declared paths (2026-12-16, SQL-5; CLAUDE.md rule 18).** `zn_engine::paths::needs` lists
  every path a manifest declares and the index that covers it; `zn check` and the planner both read it,
  so the warning and the plan never disagree.
  - *Declared* means a place the framework reads rows by the path: every term of a model's default
    `order` (a page in it is read in that order, ties included); every condition of a record rule's or a schedule's filter
    whose operator a B-tree serves (`=`, `<`, `<=`, `>`, `>=`, `in`, `= null`) outside any `not`; the
    principal's `login`; every `ref` and `ref_many` field. Not declared: a negation (`!=`, `not_in`,
    a `not`, rendered `IS NOT TRUE`) selects most rows and no index serves it; search fields get their
    text index with text search; `immutable_when`, action `when`, check constraints and compute
    `depends` read rows by id. A substring match (`contains`, `icontains`, `starts_with`) on a declared
    filter is warned (`ZN-E331`): no B-tree serves it.
  - *Where the need is*: on the column the path ends at, on the model it reaches (`order.company` of an
    order line needs `company` on the order). Every hop is covered by construction: a `ref` by its
    foreign key index and the target's primary key, a `ref_many` by its link key and target index, a
    `children` relation by its inverse reference's index.
  - *Covered* (no new index): the primary key (`id`), a unique constraint the field leads, `index:
    true`, a reference or a link table. Otherwise the planner creates `<table>__<column>__px` on
    `(tenant_id, column, id)` (`physical::ObjectKind::PathIndex`), `CONCURRENTLY` (R1 on a table that
    may hold rows, R0 on a new one): a filter on the column reads a range and pages by `id` without
    sorting (a filtered list's default order is `id`). A default order gets its own index (below). Its own name, never the field's
    `__ix`, so turning `index: true` on or off never collides with it: the field index is added in
    expand and the path index dropped in contract, or the other way round. Bool and enum fields get one
    too, even an enum of one value: a filter on a flag may keep most rows, but `(tenant_id, flag, id)`
    still hands a keyset page of the rows it keeps in id order at any size (data is never capped),
    where a scan reads every row before the page.
  - *One index per default order* (2026-12-17, from the lead's measurements of 2026-12-16 under
    *Measured*): a model's default
    order gets one index with every term, in order and in its direction (all ascending, read backward,
    for an all-descending order of never-null terms: *Direction*), then `id`:
    `(tenant_id, t1, t2, ..., id)` (`paths::orders`, `paths::Order`), even when its first term is
    covered, since a field's index `(tenant_id, column)` hands ties in heap order and the page still
    sorts them. A single-column index serves only the first term: the compiler appends every later
    term and `id` (zn-engine compile/order.rs), so with many rows per first value Postgres sorts each
    group (`Incremental Sort`) or the whole range. The terms stop at the first one no index may hold
    (`ZN-E330` names it) or at a related path (refused, `ZN-F212`); an order whose first term cannot be
    indexed gets none. No index when the primary key serves it: an empty order, `id` ascending
    alone, or `id` descending alone (read backward, *Direction*). A filter on the order's only column shares its index (`(column, id)` is both); every other
    filter keeps its own `(tenant_id, column, id)`. Keyed in the plan and the install state by its
    columns with their directions (`PathIndex::columns`, `PathColumn`, the state's `PathIndexName`;
    an entry with no columns is refused, `ZN-M079`), so changing a term, its direction or the order's
    length builds the new index in expand and drops the old one in contract.
  - *Names*: `<table>__<columns>__px`, the columns joined by `__`, a descending one followed by
    `0desc` (`zn_schema::DESC_MARK`), a trailing ascending `id` left out (`demo_item__state__px`,
    `demo_item__ordered_at__0desc__number__px`). A column name starts with a letter and never holds
    `__` (`ZN-E120`), so every part between two `__` is a column or the mark, which starts with a
    digit: two different keys never share a name, a field named `desc` included. A name too long is
    cut and ends in a 32-bit hash of the whole name (`zn_engine::physical`); a cut name that meets
    another's after hashing is refused like any name another relation holds (`ZN-M007`), never
    silently shared.
  - *Direction*: the compiler orders every term `NULLS LAST` and ends with `id`, ascending unless
    every term is descending, so a descending term reads `column DESC NULLS LAST`. No ascending index
    serves that (a backward scan gives `NULLS FIRST`, which is a top-N sort of every row), not the
    primary key, a unique, `index: true` or a reference either. A descending term is `DESC NULLS
    LAST` in its order's index (`zn_sql::ddl::Index::desc_nulls_last`), keyed by the direction in
    the need (`paths::Need::desc`) and the column (`PathColumn::desc`). The exception (2026-12-20,
    SQL-14, section 3 "Tie-break and nulls of a descending order"): an order whose every term, `id`
    included, is descending and never null is sorted `NULLS FIRST`, the exact reverse of its
    ascending twin, so its index is that twin, every column ascending, read backward (shared with a
    filter's `(column, id)` when it has one term), and `-id` alone needs none (the primary key); the
    `(tenant_id, id DESC NULLS LAST)` built before for it is dropped in the contract. A
    kind the planner never indexes stays `ZN-E330` when sorted descending even with `index: true`,
    whose index is ascending (the fix text says so). Filters, logins and references read in index
    order: no direction.
  - *Dropped*: a path index whose path is gone is dropped in the contract phase. One whose field lost
    its bound (a string `max` raised above 600 or removed; a kind never changes in place, `ZN-M021`) is
    dropped first in expand (`Stage::DropUnboundIndex`, R1, before any column or check change): the old release
    serves until the contract, and a value too long for the index would fail its insert (`54000`)
    meanwhile. One whose model or field is retired, or whose file a dev build switched off, stays
    (retiring touches nothing physical).
  - *Never indexed automatically*, warned instead (`ZN-E330`): text, rich_text, email, phone, url,
    json and file fields, strings without `max` or with `max` above 600
    (`paths::INDEXED_STRING_MAX`), and secret fields. A B-tree entry holds about 2,700 bytes, so a long
    value would make an insert fail; 600 characters of four bytes with the tenant and id stay below it.
    The author can still set `index: true` on a field whose values are always short. Such a field
    covered only by `index: true` or a unique constraint it leads stays in its default order's index
    (speed), but that entry is wider than the field's own, so `zn check` warns there too (`ZN-E330`,
    naming the field and the order's index; `paths::Order::wide`). Later: framework lengths for
    email, phone and url, so they can be indexed too.
  - *What the database holds* is recorded in the install state (`zn_install::State::path_indexes`,
    `CatalogChange::AddPathIndex`/`DropPathIndex`), never derived from the installed manifests, so a
    database installed before these indexes existed gets them on its next run, even with an unchanged
    target: a plan that adds or drops a path index is a change of its own (`zn_install` apply.rs
    `changes_path_indexes`), recorded as a release, and a second run plans and sends nothing. A build
    that died part way leaves an invalid index under the name, which the next run drops and builds
    again (the migrator's `INDEX_VALID` probe). A state recorded before
    them has no `path_indexes` key: its release plans again with `PlanInput::path_indexes: None`
    (none planned), so its pending contract still hashes to the plan it recorded (`ZN-M079`). An
    `expanding` release the older framework recorded (no `path_indexes` in its state) is finished the
    same way, planned with `None` so its hash matches and recorded without them (`zn_install` apply.rs
    `plan_toward`), never refused (`ZN-M086`); the next run adds them. Known cost: an older framework
    reads a newer state as unknown (`deny_unknown_fields`) and refuses it, so a rolling deploy across
    this change must not restart old instances after the new one has recorded a release.
  - *Measured*. Reads (the lead's measured system review of 2026-12-16: one tenant of about 400,000
    sales orders and 2 million order lines, debug build, two cores; the examples' sales order list,
    sorted `ordered_at desc, number`, before and after the index `(tenant_id, ordered_at DESC NULLS
    LAST, number, id)`): the first page of the default order 806 ms to 6.4 ms, the next keyset page
    1,399 ms to 7.0 ms, a page scoped by a record rule 253 ms to 6.9 ms, a draft-filtered page with its
    lines and display names composed in 2,977 ms to 8.4 ms (measured before the page was cut ahead of
    its joins, decisions 3 "The page first", #43); the contacts list on `(name, id)` took 188 ms
    without its index. `zn-sql/tests/plans.rs` proves the
    plans with `EXPLAIN` over 50,000 rows: a single-column order ascending and descending, a rule's `=`
    in id order, and a many-term order with a nullable first term holding 5,000 nulls (`m DESC NULLS
    LAST, n, id`), first page and a keyset page inside the null group, each an index scan with no
    `Sort` or `Incremental Sort`, where an index on `m` alone leaves an `Incremental Sort`; a cursor
    among the values is pinned as it is (below). Planning (release build, fresh plan; measured with
    the leading-column indexes, the per-order ones add no pass): 225 to 253 µs for `modules/base` and 281 to 325 µs for the
    five examples; `paths::needs` itself 20 and 29 µs, about a tenth of `zn check` (197 and 291 µs). A
    fresh plan is now 109 steps for `modules/base` and 143 for the examples. An install sends three
    statements per path index (two catalog probes and the build), on the owner connection: 24 for
    `modules/base` (8 indexes: the `name` order of company, country, language, unit, unit category and
    user, currency's `code`, role's `key`) and 18 for the examples (6: currency's `code`, role's `key`,
    the contact's `name`, the order's `ordered_at desc, number`, and the sweep schedule's `state` and
    `quoted_on`), a budget `zn-schema/tests/paths.rs` asserts exactly; a second run plans and sends
    nothing. No request path sends more statements.
  - *Known cost*: an order on a required field with a unique constraint of its own (currency `code`,
    role `key`, unit category `name`) gets an order index beside the unique one, since the compiler
    still appends `id` and Postgres does not know the unique column has no ties. The three are small
    reference tables. Follow-up: the compiler stops an order at a required single-column unique term,
    the unique index serves it, and the order index is dropped in the next contract.
  - Left to `order-index`: the split scan for a nullable leading key (a keyset page after a cursor
    among its values also keeps the `IS NULL` rows, which is not one range; a cursor inside the null
    group already starts there, Postgres moving the shared `IS NULL` into the index condition;
    `zn-sql/tests/plans.rs` pins the filter from the tenant's first row, so the split scan shows up
    as a change) and the extended statistics.
- Planner risk: R0 is metadata only, and any step on a table the same plan creates; R1 scans or builds over
  existing rows (validate, index build or drop). The planner never emits R2 or R3: data changes are
  migrations and drops are retirements.
- Planner phases: a plan has an expand script and a contract script, never applied together (each with
  `psql -v ON_ERROR_STOP=1` or the executor). Contract holds what the old release would still trip over:
  removing a default (it may still insert relying on it), dropping the foreign keys of retired fields
  (metadata only; a retired `restrict` key would keep blocking deletes and a `cascade` key would delete
  live rows or archived links), and dropping indexes.
- A model or field that vanishes is retired with no data touched (a required column drops NOT NULL so new
  code can insert). If another stored one appears in the same module or model at the same time, the plan
  is refused (`ZN-M010`) until the lockfile records the rename or the retirement. A reference whose target
  model is gone (retired, or renamed without updating the reference) is refused (`ZN-M003`). Check
  constraints are refused (`ZN-M060`) until the filter compiler renders DDL checks. `zn check` refuses the same (`ZN-E335`, one predicate `Constraint::planner_renders` and one fix text in zn-engine, so the two never drift); only `check()` (the CLI) reports it, never the registry load every runtime path shares, which would refuse the spec examples; their contract test exempts it.
- **Disabled files (owner, 2026-11-22): a debugging switch, never a drop.** `defineModule({ disabled:
  ["models/order_line.ts", "logic/order.ts"] })` switches module files off temporarily. Each entry names an
  existing file in a folder the build loads (`models/`, `logic/`; `views/` once views exist); a malformed,
  repeated or missing entry fails the build (`ZN-M041`, which lists the files that exist). A listed file
  is not evaluated (models) or bundled (logic); what it defined is known from the file name the build
  already requires (`models/<entity>.ts` is `<module>:<entity>`, `models/<owner>_<entity>.ts` the
  extension of `<owner>:<entity>`). Its `schema.lock.json` entries stay exactly as they were, so nothing
  is retired or renumbered and a `--frozen` build passes. The manifest records `module.disabled`, sorted.
  Nothing enabled may refer to what a disabled file defines. The build refuses an import of a disabled
  file (so it is never evaluated), reference targets, access entries and record rules on a disabled
  model, and record-rule paths whose first segment is a field of a disabled extension (`ZN-M042`); `zn
  check` refuses references, extensions, access entries and record rules on a disabled model across
  modules (`ZN-E184`, once the owner is in `depends`) and a malformed or inconsistent list (`ZN-E185`).
  Other uses (dotted paths into a disabled extension field through a reference, compute `depends`) fail
  as unknown fields in `zn check`. A function named by enabled definitions must still be exported by the
  enabled logic files (`ZN-M039`/`ZN-E176`, whose fix names the disabled files), and an enabled logic
  file importing from a disabled one is `ZN-M038`. `defineModule` freezes its result, and the parent
  refuses a template that is missing a model file that is not disabled (`ZN-M036`), so definitions
  cannot shrink the list to have a model retired. The planner treats an installed model or extension
  field whose file is disabled as skipped: it neither creates nor retires it, its table, columns and data
  stay, and the plan warns (`ZN-M011`). After a dev plan is applied, the installed record keeps the
  previous definitions of what was skipped (`zn_schema::installed_after`), so switching the file back on
  plans only what changed while it was off, never a second `CREATE TABLE`. **A manifest with a non-empty
  `disabled` is a dev build:** `zn check` warns (`ZN-E186`), `Plan::has_disabled()` and
  `Registry::has_disabled()` report it, and the install executor refuses to apply such a plan to a
  database that is not marked as a dev database.
- **The install executor (2026-11-22, `crates/zn-install`).** Modules reach the database only through
  it: `zn migrate` runs it for every module on `ZN_MODULE_PATH` (folders holding built module
  folders, the layout `zn-build` reads; it replaces `ZN_MANIFESTS`), and so does a server's start with
  `ZN_MIGRATE_ON_START=on` (section 5 "Migrations run outside server startup"); a server that does not
  migrate builds its registry from the module path and the installed catalog with nothing applied. A run is: (1) every logic bundle checked before anything is applied (section 2.2: SHA-256,
  trial load in `zn-runtime`, exports; `ZN-M072`-`ZN-M075`) and the target loaded by `zn check`
  (`ZN-M077`); (2) under the migration advisory lock, the schema planned **once per database**, from
  the installed release to the target; (3) per tenant, the data steps. Reason for (2): module tables
  are shared by every tenant of a database (`tenant_id` leads every key), so a plan per tenant would
  create the same table twice, and a column name reused after a retirement would silently bind to the
  retired column. Installing a module for one tenant therefore extends the shared schema for all
  tenants; "installed for a tenant" governs that tenant's data steps, menus and access, not whether the
  tables exist. Upgrades are per database, and every tenant moves to the new release together. As built,
  every tenant gets every module on the module path; choosing modules per tenant is an open item
  (section 11).
  - **The installed schema** is the newest row of the control table `zn_schema_release (id, phase,
    plan_sha256, state, created_at)` (written by the owner only; the control role reads it for the
    start's schema check, section 5 "Migrations run outside server startup"): `state` holds the target manifests, the installed
    record (`zn_schema::installed_after`), the retired ids it was planned with (read from each module's
    `schema.lock.json`) and the physical catalog (table and column of every model and field by stable
    key; a renamed model keeps its table, so the registry resolves names through it). No DDL is
    stored: a pending contract is planned again from the release before and the newest release's
    target, and must hash to the plan that release recorded (`ZN-M079`). A target equal to the
    newest release's target plans and records nothing.
  - **Gates, before anything runs:** a dev build on a database not flagged `dev` is refused
    (`ZN-M070`); a plan whose risk is above `Options::allowed` (R1 by default, since the planner emits
    only R0 and R1) needs the SHA-256 of exactly that plan (`zn_install::plan_sha256`: of the expand
    script, a newline and the contract script) approved by a human (`ZN-M071`). A target that no longer
    holds an installed module is refused (`ZN-M084`), and so is one that lowers a module's version while
    raising another (`ZN-M085`), unless `Options::downgrade` (an explicit `zn` decision, never startup).
    Reason: an empty or mistyped module path would otherwise retire every model with an R0 plan. A
    target that only lowers versions is an older release starting during a rolling deploy: it plans,
    applies and syncs nothing and serves against the installed (newer, not yet contracted) schema. A
    module with models or extensions must ship its `schema.lock.json` (`ZN-M082`), since the retired ids
    tell a retirement from an unrecorded rename. The data connection must be a role row-level security
    filters (`ZN-M087`).
  - **Applying:** expand steps run op by op on the owner connection, each skipped when already in
    place (from the catalog; an index name held by another relation is refused, since `IF NOT EXISTS`
    would pass silently), each retried with backoff while its table locks are busy (`55P03`, ten tries
    over about half a minute). The release row is written `expanding` before the first step, with the
    state it leads to, and becomes `expanded` once every step is in place. A run that stopped resumes on
    the next run, but only toward the same target and plan (`ZN-M086`): ops are skipped by name, so a
    different target could bind to half-built objects of the first one. The settled release, or an
    older one, still starts meanwhile and serves without planning (a half-applied expand only adds). Reason for recording first: the reviewer
    of PR #19 found that otherwise an edited target after a failed install silently reuses them. Its contract steps run when the
    next, different target is applied (the release before it has stopped by then), or at once when
    asked (`Options::contract`: one process, or `zn migrate --contract`); then it is `contracted`. The
    server's startup applies expand only, because an older release may still be serving.
  - **The dev flag** is a row `dev` in the control table `zn_flag (name, set_at)` (owner only, a check
    allows only known names), set by an explicit owner action (`Executor::mark_dev`, later a `zn`
    command), never from the environment or a default. The application role reaching `zn_flag` or
    `zn_schema_release` stops the server (`ZN-H434`), since a role that could set `dev` could get a
    dev build applied. `load_registry` refuses a dev build on a database not flagged `dev` (`ZN-H436`)
    and serves it on a dev database with a `ZN-E186` warning; every registry warning is logged.
  - **Per tenant, as the application role** (row-level security on, section 5 above): role records
    (section 7.1), then shipped data (below, "Shipped data": one transaction per module), then for
    each module whose manifest changed for the tenant its stored computes (section 2.2), then its
    `zn_module` record. A stored compute of any module that reads a field a due
    compute writes (directly or through a path) is due too, and computes run in dependency order (a
    compute after every due compute whose fields it reads); every module is recorded only after all of
    them ran, so a stopped run recomputes the same set again. A module the tenant had and the target lacks
    (only with `Options::downgrade`) is forgotten (its tables and data stay, retired). Recomputes are
    keyset pages in id order, one
    transaction per page writing the changed values and the step's cursor (`zn_module_step`) together,
    so a failed recompute resumes after its last committed page and a second run writes nothing (only
    values that differ are written; decimals compare by value). The step key includes the SHA-256 of
    the whole target (every module with its manifest's SHA-256), so progress toward another target is
    never reused. Computes receive empty
    params; recompute writes leave `version`, `updated_at` and `updated_by` alone (no user changed the
    record). Shipped-data updates are the exception (re-decided 2026-11-24, PR #27): they bump
    `version`, set `updated_at` and clear `updated_by`. Reason: a shipped update changes a value a
    user can see and may be editing, so an edit begun before the upgrade must fail on `version`
    instead of silently overwriting the new shipment; a recompute only rewrites what follows from the
    record's own values. A logic constraint added by an upgrade checks no existing row.
  - **Every per-tenant transaction is retried** (2026-11-24): the role records, each module's
    shipped-data load and each recompute page are tried again from scratch after `40P01` or `55P03`,
    with `Options::retry` like the DDL steps (`zn_install::retrying`). A failed try rolled back, so the
    next one rebuilds its state (a new shipped-data `Load`) from what is committed. Reason: these
    transactions meet the tenants' own traffic, which can deadlock with them or hold a row they write.
  - **Recompute pages** (2026-12-14, R1 and R3): the rows per recompute page are the operator setting
    `ZN_INSTALL_PAGE_ROWS` (`zn_install::PageRows`), **2,000 by default, 1 to 10,000**, out of range
    refused with `ZN-M110` before anything connects; `zn migrate --page-rows` overrides it for one run,
    and the server's start and `zn tenant create` read it too. The top is the page read's own limit
    (`zn_sql::render::MAX_LIMIT`, 10,000 rows per select). A page's write is one `UPDATE` while its
    values fit the protocol's 65,535 bind parameters (a 2,000-row page up to 31 output columns, a
    10,000-row page up to 5) and is split into more statements past that, so every allowed size works
    for every compute group. **A page locks its rows as it reads them** (`Tx::select_for_update`,
    `FOR NO KEY UPDATE`, id order like a wave's `Lock`) and holds them until it commits. Reason: the
    write path computes stored values too, so an edit committed between a page's read and its write
    used to be overwritten with a value computed from what the edit replaced (and an edit in flight
    went unseen when the page found nothing to change); now the edit waits for the page, or the page
    waits for the edit (at most the page lock wait below, then the page rolls back and is retried)
    and computes from its committed values. Rows a page reads through a path (`ref`, `children`) are not
    locked: an edit of one recomputes its dependents on the write path, whose write of a locked row
    waits for the page and lands after it. The other option, writing only where the depends still
    hold what was read, was rejected: it needs a per-row condition in `Update` (a query model change)
    and cannot check depends read through a path at all.
    - **Page lock wait** (review of PR #4): a page waiting for a row keeps every row it has already
      locked, so a user's edit of one of those waits as long as the page does, plus the page's
      compute and write once it gets its last row. On the install pool's 5 s `lock_timeout` that
      edit answered `409` after the request writers' 2 s. So a page opens its transaction with its
      own `lock_timeout` (`Db::begin_with`, in the `BEGIN` text, no statement more): the operator
      setting `ZN_INSTALL_PAGE_LOCK_MS` (`zn_install::PageLock`), **500 ms by default, or a quarter
      of `ZN_DB_LOCK_TIMEOUT_MS` when that is shorter, never under 1 ms; 1 to 60,000**, out of range
      refused with `ZN-M112`, and the server's start, `zn migrate` and `zn tenant create` refuse a
      value set that is not below `ZN_DB_LOCK_TIMEOUT_MS` (`ZN-H430`). A page past it rolls back,
      releasing every row, and is tried again after a pause; the page's retry
      (`zn_install::recompute::page_retry`) keeps the patience `Options::retry` has on the 5 s wait
      (6 tries: 30 s of waits and 7.75 s of pauses) by capping each pause at 1 s and adding tries
      until the waits and pauses reach it again (27 tries at 500 ms); one try stays one. An edit
      of a row a page holds therefore waits at most the page lock wait plus that page's compute
      and write, inside the writers' 2 s while those stay under about 1.5 s (a 2,000-row page
      computed and wrote in a quarter of a second here, see Measured). Large pages weaken this: at
      10,000 rows a page measured 1.10 s and once 1.5 s, so an edit there can still answer `409`
      (until the page budget below halves such pages, after the first one). Postgres bounds each lock wait on
      its own, so a page that meets several held rows in turn keeps its earlier rows through each
      of those waits: the bound is per held row the page meets, and a page lock wait of 1 ms makes
      a page give up at the first one. This is the new fair-share concern
      of the recompute (rule 18, section 12): the window in which install work holds rows the
      tenant's users are editing, and the page lock wait and the page size bound it. Test: an
      editor on the request pool probes a row with a 1 ms wait until a page holds it, then edits it
      with the writers' own wait, three times, while another transaction holds a later row of the
      page: no edit answers `409` and the page retried
      (`an_edit_of_a_row_a_waiting_page_holds_never_answers_a_lock_timeout`; with a 4 s page wait
      two of the three edits answer `55P03`).
    - **Measured** (`crates/zn-install/examples/recompute_pages.rs`: the fixture's stored
      `shop:item.total` over 1,000,000 rows of one tenant through `Executor::run` on the install
      pool's bounds, dev Postgres 18 on a shared 2-core VM; `change` clears every total first so every
      row is written, `same` writes none; two editors updating random rows on the request pool's
      bounds; commits and WAL read by hand around each run with psql, `xact_commit` of
      `pg_stat_database` and `pg_current_wal_lsn()` (the queries are in the example's doc, since
      zn-sql's admin connection returns no rows), and the longest page transaction sampled from
      `pg_stat_activity` every 10 ms by the same script; 50,000 rows per page is refused by the
      page read's limit, so it was not run). Commits per million rows: 2,000 at 500, 500 at 2,000,
      100 at 10,000 (plus about 30 per run). Peak process memory: 10 MB, 12 MB, 23 MB. Longest page
      transaction: up to 0.46 s at 500, up to 0.30 s at 2,000, up to 1.10 s at 10,000 (0.84 to 1.10 s
      whenever rows change). Wall time, `change`: 38 to 65 s at 500, 30 to 49 s at 2,000, 54 to 84 s
      at 10,000; `same`: 15 to 37 s, 10 to 28 s, 8 to 28 s (each range is several runs under the
      other builders' load; the VM is noisy, so read the counts first). The lock (interleaved runs
      with and without it, after a first pass without): every row a page reads is marked, so a run
      that changes nothing writes 56 to 68 MB of WAL per million rows instead of under 5 MB (a lock
      record per row, every heap page dirtied once), and a run that changes every row writes 45 to
      80 % more WAL; wall time and memory moved within the noise. The editors' p99 with the lock was
      10 to 20 ms at 500 and 2,000 rows per page (11 to 16 ms without) and 52 ms at 10,000 (21 ms
      without); their slowest edit 28 to 215 ms at 500 and 2,000, 795 ms at 10,000.
    - **Measured again with the page lock wait** (review of PR #4; same setup, two rounds, two
      editors, the example now printing the executor's own page numbers; its longest page was
      within 10 ms of the sampler's longest transaction in every run where that was not an editor's
      own slow edit). Longest compute call of one page:
      23 to 76 ms at 500, 74 to 93 ms at 2,000, 115 to 697 ms at 10,000 (the call's deadline is
      1 s of wall time). Longest page: 87 to 193 ms, 107 to 273 ms, 307 to 1,546 ms. Editors: no
      lock timeout in any run, p99 8 to 15 ms at 500, 8.5 to 31 ms at 2,000, 24 to 77 ms at 10,000,
      slowest edit 0.26 s at 2,000 and 1.23 s at 10,000. No page waited out its lock wait
      (`lock_retries` 0): the editors' edits are short. The run with a 697 ms call and a 1.5 s page
      at 10,000 is the reason the default stays at 2,000: one more load spike there and the call
      meets its deadline, or an edit meets the writers' 2 s.
    - **Why 2,000**: a quarter of the commits of 500 and the fastest wall time in both modes, at
      2 MB more memory; 10,000 was slower than 2,000 in every run that changed rows and only
      slightly faster when none changed, and its pages run near 1 s: that is the compute call's whole
      deadline (`zn_runtime::Limits::cpu`, 1 s, which every compute call gets; the install's is
      `ZN_INSTALL_COMPUTE_MS` since PR #19, 1 s by default; `ZN_LOGIC_DEADLINE_MS` is the server's queue-to-answer bound and does not reach the
      install's own runtime) and half the request writers' 2 s `lock_timeout` an edit of a locked row
      waits before it answers `409`. Despite its name that deadline is wall time, not CPU time: the
      engine thread arms it with the clock when the call starts (`zn_runtime` `globals.rs`), and the
      batch's conversion into and out of the engine counts against it. A page of 2,000 holds its rows a quarter of a second here, well
      inside both.
    - **Compute deadline** (review of PR #19, rule 18): each page's compute call asks for
      `ZN_INSTALL_COMPUTE_MS` (`zn_install::ComputeDeadline`, through `zn_runtime::Call::cpu`),
      **1,000 ms by default, 1 to 30,000**, the top being the engine's own ceiling on any call
      (`zn_runtime::Limits::max_cpu`); out of range is refused with `ZN-M131` before anything
      connects; `zn migrate --compute-ms` overrides it for one run, and the server's start and `zn
      tenant create` read it too; a value raised in the environment takes effect on the next server
      start or `zn migrate` run (each reads it once when it starts). The install pool awaits an answer at least that long plus the
      engine's grace (`zn_runtime::ANSWER_GRACE`), so a long deadline is not cut by the wait (10 s
      by default). Reason: it was the engine's fixed default, a limit in code; an operator with a
      heavy compute and quiet tenants may let it run longer, and the tests run at 200 ms. The
      default stays 1 s: a page keeps its rows locked while it computes, and a user's edit of one
      of them waits that long (Page lock wait above).
    - **A page past the deadline** (owner, 2026-12-15, option B; replaces stopping the run): a page
      whose compute call runs past its deadline (`ZN-L601`) is rolled back (explicitly, so the connection
      stays for the next try) and tried again from the same cursor at half its rows, rounded down
      from the rows it held (`zn_install::recompute::halve`); the engine discarded the runtime that
      met the deadline, so the next call loads a fresh one from the compiled bundle. The halved size
      stays for the rest of that compute group's pass over that tenant, then the next group and the
      next tenant start again at `ZN_INSTALL_PAGE_ROWS`. Reason for that scope: a call past the
      deadline usually means the function is heavy for this model's rows (per-row work that grows
      with the batch, a slow path), which every later page of the pass meets as well; growing back
      would meet the deadline again about once per window, each costing a second and a page read,
      and would make the failures grow with the data, while a size that only shrinks meets the
      deadline at most log2(page rows) + 1 times per pass (14 at 10,000 rows), whatever the data or
      the logic, and is never a loop. Within one pass a deterministically slow row costs at most
      two tries at its own cursor once the size has shrunk to fit it: what a cursor met (`here`:
      halved, second try used) is reset after each committed page, so the halvings are bounded per
      pass, and the tries at one row per cursor at 2. A single slow row among light ones costs more commits for the
      rest of the pass, never correctness; `Paging::halvings` reports it per tenant (logged, printed
      by `zn migrate`) so the operator can fix the function or lower the setting. **A page out of
      memory** (lead, 2026-12-16): a compute call that runs out of the engine's memory limit
      (`logic.memory`, `ZN-L602`) is treated exactly like one past the deadline: rolled back,
      halved from the rows it held, the same bound (log2(page rows) + 1 calls past either limit per
      group and tenant, the two counted together, since `here` and the halved size are shared),
      the same second try for a page of one row and the same hold (`ZN-M130`, whose message then
      says "runs out of the logic memory limit"). Reason: the engine discards the runtime on both,
      and both usually mean the batch is too big for the function (memory that grows with the rows
      of a page), which a smaller page fixes; a row that needs the whole memory alone holds only
      its tenant instead of stopping the run for every tenant after it. **A page over the input
      limit** (2026-12-17, RT-5): a batch over the logic input limit (`ZN-L612`, found while the
      load reads it, section 2.1 "Input budget") is rolled back and halved the same way, within
      the same bound; a page of one row over it holds its tenant at once, without the second try
      (the row reads the same bytes again), `ZN-M130` then saying "reads a batch over the logic
      input limit or its answer memory". A load the pool's answer memory refuses (`ZN-S335`, a
      read larger than the memory a tenant may hold, or one while other reads hold it) is halved
      and held the same way, never stopping the run (review of #53). Every other logic error still stops the run with `ZN-M081`. A page that held one row on its first try
      at its cursor (a last page of one row, or one row per page) was tried only once, so it gets
      one more try on a fresh runtime (`Paging::second_tries`); a page halved down to one row does
      not, since its row was already tried in every bigger page. A page of one row still past the
      deadline then holds only that tenant (`ZN-M130`, naming the model, function and row id) through the shipped-data
      hold (`zn_tenant_hold`, `zn_install::hold`; the server refuses it with `ZN-H426` on every
      channel, `zn migrate` prints it, every tenant held refuses the start with `ZN-H439`), and the
      run carries on with the next tenant. The held tenant keeps the pages committed before it and is
      never marked up to date, so a later run moves it again: with the same target it resumes at the
      row (after its data was fixed), with a fixed module (a new target) it recomputes from the start,
      and the run that moves it releases the hold, as for `ZN-M089`/`ZN-M090`/`ZN-M160`. The executor logs the
      held tenant's pages up to the hold (pages, longest page and compute, lock retries, halvings,
      second tries) in its `tenant held` line (rule 20). "A hold holds back the contract" applies as
      for those holds: with a release still to contract, a new target waits for the held tenant
      (`ZN-M091`). The recovery routes, in order: fix the row's data, or raise
      `ZN_INSTALL_COMPUTE_MS`, and run the same target again (it resumes at the row, no new target,
      so no contract runs); or deploy the fixed module with `zn migrate --contract` on the run that
      first holds the tenant, so its release is already closed when the fix comes (nobody is held when
      that run starts); or release the hold (`zn tenant release <host> --reason <text>`, "Releasing a
      hold" below) and deploy the fix. Since the deadline is wall time, a
      load spike can still give `ZN-L601` to a page that needs far less than 1 s of CPU: now it costs
      a halving, not the run, and at the server's start it no longer refuses every tenant. Tests
      (`crates/zn-install/tests/deadline.rs`): a row too slow on a page of more than two rows halves
      8 to 4 to 2 and the pass keeps 2 while the next tenant stays at 8; a row past the deadline
      alone holds only its tenant while the next one is moved in the same run, a run with the same
      target holds it again and skips the other, and after the row is fixed a run resumes at it and
      releases the hold; a fixed module releases it; the halving bound and the error mapping are unit
      tests in `recompute/tests.rs`, with the second try's decision (`next_try`). These tests run
      with a 200 ms compute deadline.
      - **Round trips** (rule 17): a page that fits sends exactly what it sent before (the code path
        is unchanged; `a_page_costs_the_same_statements_at_any_size_plus_one_per_extra_write`). A try
        past the deadline sends 5 statements in 4 round trips: its `BEGIN` (two statements with the
        tenant's setting, one round trip), its locked read, the batch read (one per path the tree
        follows, one for own columns) and its `ROLLBACK`; the retry is an ordinary page. So a halved
        pass costs its pages plus 5 statements per halving, at most log2(page rows) halvings
        (`a_try_past_the_deadline_costs_its_reads_and_a_rollback_and_a_fitting_page_what_it_did`,
        `zn_sql::meter`, exact). A page of one row on its first try adds one more try (5 statements)
        before its hold, so it sends what a page of two halved to its row sends
        (`a_one_row_page_gets_the_same_two_tries_a_halved_page_gets_before_the_hold`). A hold adds
        the hold's own transaction (read and insert or update, as for a shipped-data hold); the next
        tenant's walk is unchanged. Sandbox calls: one per try, so at most log2(page rows) + 1 calls
        past the deadline per group and tenant, and 2 at one row per page.
    - **Reported** (rule 20): each tenant's `TenantReport::paging` (`zn_install::Paging`) holds its
      pages committed, its longest page (open to commit), its longest compute call of one page and
      its page tries retried after a lock wait or a lost deadlock. The executor logs them in one
      line per tenant (`tenant data steps done`) and `zn migrate` prints them. They are fields of
      the run's outcome, not a reporting method, so check_repo's metrics rule (a `pub fn ... ->
      XStats` the metrics must read) does not apply; the server's metrics come with the jobs.
    - **Round trips** (rule 17): a page sends the same statements for one row as for a full page:
      its locked read, the batch's read (one per path the tree follows, as `load`), the write,
      the cursor and the commit; a write split past the bind parameters adds exactly one statement
      and one round trip per extra part (`a_page_costs_the_same_statements_at_any_size_plus_one_per_extra_write`,
      `zn_sql::meter`: a whole run sends 61 statements at 1 row and at 10, 63 with the write in
      three parts). The page's locked read and the batch's read of the same rows' own columns
      stay two statements: `zn_logic::Loader::locked` reads known ids under a condition, and the page
      learns its ids from that keyset read, so using it adds a statement; merging the two needs
      zn-logic to build a batch from rows already read, a change to its public surface left for
      later (one statement less per page).
    - **Page budget** (measured review 2026-12-16, MR-7; rule 18): only the compute call had a
      deadline, while a page's locked read, batch read, write and commit were unbounded, and the
      review measured a page holding 2,000 row locks for up to 1.55 s against the request writers'
      2 s lock wait. Every page now has a time budget for how long it holds its rows, timed from
      just before its locking read (its first row lock) to its commit, each try from its own read:
      the operator setting `ZN_INSTALL_PAGE_BUDGET_MS` (`zn_install::PageBudget`), **500 ms by
      default, or a quarter of `ZN_DB_LOCK_TIMEOUT_MS` when that is shorter, never under 1 ms
      (`PageBudget::under`, as the page lock wait); 1 to 60,000**, out of range refused with
      `ZN-M145` before anything connects (wrapped in `ZN-H430` from the environment); `zn migrate
      --page-budget-ms` overrides it for one run, and the server's start and `zn tenant create`
      read it too (all three through `zn_server::config::Config::install_options`, which also
      hands the executor `ZN_DB_LOCK_TIMEOUT_MS` as `Options::writers_lock`).
      - **Paced rows** (`zn_install::recompute::Pacer`). A page past the budget commits what it
        did, and the next pages ask for half the rows it held (rounded down). A page held within
        half the budget is calm, and after four calm pages in a row the rows double; a page
        between half the budget and the budget (the budget included) keeps them and breaks the run.
        The rows never grow above the pass's ceiling: `ZN_INSTALL_PAGE_ROWS`, halved for good by
        each compute call past a logic limit ("A page past the deadline" above, unchanged: that
        ceiling only shrinks, so its bound of log2(page rows) + 1 calls per pass holds). A page of
        one row past the budget only counts and never holds the tenant: the budget paces pages, it
        refuses no data, and every row is still recomputed. Reason for growing back (review of
        PR #33): `held` includes stalls that have nothing to do with the page's size (a lock wait
        on a user's row, itself up to 500 ms, the logic queue, an fsync, a noisy machine), so with
        a size that only shrank about eleven such stalls would leave a million-row pass at one row
        per page for hours; with the run of four calm pages a stall costs a few smaller pages. Half
        the budget, not the budget, is the calm mark, so a doubled page still fits when its time
        grows with its rows, and a size whose pages take between half the budget and the budget is
        kept: the pages settle at a size that fits. Where the doubled size does not fit, at most
        one page in five overruns, and it is still committed. Reason for commit over
        retrying smaller: when the overrun is known (at the commit) the rows were already held that
        long and the work is done; rolling it back would give no user their row sooner, would throw
        the compute away, and would lock the same rows a second time for the retry. A check before
        the write was rejected too: it saves only one page's write per halving and wastes that
        page's compute. **Computing before locking** and re-checking versions under the lock was
        rejected: the re-check needs a per-row condition in `Update` or a second locking read
        comparing versions plus a loop recomputing the rows that moved (a query model change,
        rejected above for the same reason), framework writes leave `version` alone, and rows read
        through a path still could not be checked.
      - **Statement bound** (review of PR #33). The budget alone bounds no page: until the commit
        shows the overrun, a page's statements ran under the install pool's 600 s
        (`zn_sql::db::INSTALL_STATEMENT`). A page of more than one row now opens with a
        `statement_timeout` of the page lock wait plus the budget, at most `ZN_DB_LOCK_TIMEOUT_MS`
        less 1 ms and never under 1 ms (`recompute::statement_ceiling`; 1 s with the defaults),
        sent in the `BEGIN` text with the lock wait, so no statement more. The lock wait always
        ends first (55P03, tried again at the same size as before), since the bound is at least
        the lock wait. A statement past the bound (57014) drops the page's transaction, as a lock
        wait does, and the next try asks for half the rows (`Paging::cancels`); calm pages grow
        them back as above. A page of one row runs without the bound, under the install pool's
        own, so no row is ever refused for its time. Bounded: each cancel halves, and the rows grow
        only after four committed pages, so between two commits a pass meets at most log2(page
        rows) cancels. Every statement of a page therefore ends before a user's edit of one of
        its rows would answer `409`; the page as a whole can still hold them longer (several
        statements, and the compute call, bounded by its own deadline), which the paced rows
        correct from the next page on.
      - **Not carried across tenants** (review of PR #33, should 3): each tenant's pass starts at
        `ZN_INSTALL_PAGE_ROWS`. The size a pass learned reflects that tenant's rows and that
        moment's load (a slow row, a busy editor), which say nothing about the next tenant, and the
        grow-back would reach the configured size again within eight calm pages anyway; carrying
        it would also make the walk's tenants depend on each other's order.
      - Not range-checked against `ZN_DB_LOCK_TIMEOUT_MS` (unlike the page lock wait, which is a
        hard wait): the budget is a pacing target, and the statement bound stays under that wait
        whatever the budget. `Paging::overruns`, `growths` and `cancels` are logged per tenant and
        printed by `zn migrate` and the page-size example; a halving logs a warning, a growth an
        info line, a page of one row past the budget only counts, so a slow tenant cannot flood the
        log.
      - **Tests.** The holds are scripted (`zn_install::PageClock::Holds`, `Options::page_clock`):
        a test switch behind the feature `test-clock`, which only zn-install's own dev-dependency
        on itself enables, and which `tools/check_repo.py` refuses in any normal dependency (as
        zn-sql's `meter`), so no server or CLI build carries a way to turn the budget off and no
        assertion depends on elapsed time. `crates/zn-install/tests/budget.rs`: pages past the
        budget go 8, 4, 2, 1 rows over 15 rows while the next tenant starts again at 8; pages at
        the budget keep 8; two stalls then calm pages go 8, 4, 2, 2, 2, 2, 4, 4, 4, 4, 8 over 40
        rows; an overrun followed by a compute halving keeps the ceiling of 2 (a failed try reads
        no hold, so the committing try is timed from its own read); a trigger sleeping 50 ms per
        written row cancels pages of 8, 4 and 2 rows at a 2 ms bound while pages of one row finish.
        Unit tests: `Pacer` (within, at, past, halved from the rows held, one row stays, at most
        log2 halvings, growth after four calm pages only, a page above half the budget breaking the
        run, the ceiling never passed, a cancel halving and growing back), `statement_ceiling`, the
        cancel mapping, both clocks, each setting at both limits and one past each (zn-install,
        zn-server config, `zn migrate`), and the wiring of `Config::install_options`.
      - **Measured** (`crates/zn-install/examples/recompute_pages.rs`, debug build, 200,000 rows at
        10,000 per page, every row changed, two editors, two rounds on the shared 2-core VM, busier
        than in the first round of PR #33). The budget out of the way (60,000 ms): 20 pages,
        longest 1.40 to 1.57 s, editors' p99 1.04 to 1.26 s and slowest edit 1.27 to 1.42 s, wall
        19.4 to 24.6 s. At the default 500 ms: 87 to 99 pages, 8 to 10 overruns and 6 to 8
        growths (the pages settle near 2,500 rows, and a doubled page overruns now and then),
        longest page 0.99 to 1.09 s (the first page, at 10,000 rows), no statement cancelled (each
        stayed under the 1 s bound), editors' p99 67 to 87 ms and slowest edit 0.73 to 0.92 s,
        wall 27.4 to 29.6 s; no lock timeout and every row recomputed in all four. The first
        round, with the rows only shrinking, gave p99 204 to 211 ms against 508 to 510 ms on a
        quieter machine.
      - Round trips (rule 17): unchanged; the budget reads the clock once per committed page and
        the statement bound rides in the `BEGIN` text. Section 12: SQL transactions (one per page,
        committed whole, its size now follows how long it holds its rows, each statement bounded),
        rate limiting in its fair-share sense (the window in which install work holds rows the
        tenant's users edit is bounded per statement and paced per page), back-off (halve on
        trouble, grow back on calm, the shape of a circuit breaker's half-open probe), monitoring
        (`Paging::overruns`, `growths`, `cancels`); caching, indexes, queues, replicas, sharding and
        the rest do not apply (no new read, store or service: the same statements on the tenant's
        own rows).
  - **Tenants already up to date** (2026-12-15, R2): a run skips a tenant whose row in the control
    table `zn_tenant_sync` (`zn_sql::control::sync_table`) holds the run's key: the SHA-256
    (`zn_install::sync::key`) of the code (`zn_install::sync::code`: zn-install's version, the
    SHA-256 of the data half's own sources, `zn_install::sync::SOURCES`, compiled in, with the
    statement texts it sends through `zn_sql::queue`, and `zn_install::sync::SYNC_VERSION`, raised by
    hand only for a change in another crate that changes what the data half writes), whether demo
    files load, the framework's sweep schedule, every target module's manifest SHA-256 (its logic SHA-256
    inside) and the text of every shipped file the run loads. Under the migration lock it finds those
    tenants in one statement (`Migrator::synced_among`, 10,000 tenant ids per statement), reads holds
    only for the others (a held tenant never has a row), deletes the others' rows in one statement
    before it touches any of them (`forget_synced`), and records the tenants it moved in full in one
    statement at the end, also when a later tenant stops the run (`mark_synced`). So a run that
    stopped part way (step cursors left), a held tenant, a new tenant, a module added or removed, and
    a changed manifest, bundle, shipped file or code never match; a record lost to a crash only moves
    that tenant again. The run's holds (`Outcome::holds`) replace the server's start and `zn tenant
    create` reading them again, and the logic runtime is built only when a tenant moves, so a run
    with nothing to do sends 7 statements up to 10,000 tenants and one more per further 10,000 (the
    finished targets are read 10,000 ids per statement; measured with
    `crates/zn-install/examples/start_tenants.rs`, 1,000 tenants: 22,006 statements and about 5 s
    before, 7 statements and 21 ms after). A run that moves n tenants sends those 7, one forget and
    one record (one more of each per 10,000 tenants moved) and 22 statements in 17 round trips per
    tenant with nothing to change in it (its hold read, data steps and release check), 3 more than
    before for a run that moves every tenant; `skip.rs` pins both budgets.
    Reason: the table is written by the owner only (no row-level security, no grant to the application
    role, tenant ids and keys only, like `zn_schema_release`; the control role reads it for the start's
    schema check, section 5 "Migrations run outside server startup") and read and written on the executor's owner
    connection, which rule 19 allows. The other option, a cross-tenant definer over `zn_module`,
    `zn_module_step` and `zn_tenant_hold` (7.1), would add a function to the reviewed set and still
    could not tell a changed shipped file, which no tenant row records. An unchanged shipped file
    writes nothing (a key loaded before changes only where its shipped value changed), so skipping a
    tenant changes no data. Tests: `crates/zn-install/tests/skip.rs` and the shipped-data tests.
    - *The code in the key* (2026-12-15, review of R2): before the skip every start brought role
      labels and records, schedule states, holds and shipped data back in step with the running code,
      so a change to that code must reach every tenant. A `SYNC_VERSION` raised by hand is forgotten,
      so the key carries the SHA-256 of the eleven files whose code decides what a tenant's data half
      writes (role records, `zn_module` records, schedule states, holds, shipped data and its load
      order, recomputes, and the executor's walk with its data and demo file filter)
      and of the two `zn_sql::queue` statements it sends; a test fails on a file of the crate that
      is neither in `SOURCES` nor in its list of files outside the data half with the reason, and on
      a listed file that is gone. Cost: a deploy that changes one of those files, a comment
      included, walks every tenant once (what every start cost before); a restart never does. A
      build id was rejected: every deploy would walk every tenant. A change in another crate that
      changes what the data half writes (zn-logic's record preparation, zn-sql's statement builders)
      still raises `SYNC_VERSION` by hand; the reviewer checks it.
    - *Writers outside the executor* (2026-12-15): the invariant holds only while the executor is
      the one writer of a tenant's install state. Anything else that writes it deletes the tenant's
      `zn_tenant_sync` row in the same transaction or before: the planned tenant move tool (it also
      serves per-tenant restore, so a tenant restored from an older copy is never skipped under a row
      of its newer state), a repair by hand of `zn_module`, role records or schedule states, and
      deleting a tenant (its row goes with it). A whole-cluster point-in-time restore needs nothing:
      the table is restored to the same moment as the tenant rows. Drift made outside the executor
      (a role record relabelled by hand, a schedule state deleted) is repaired at the next change of
      the key, or at once by `zn migrate --all-tenants` (`zn_install::Tenants::All`: the finished
      targets are not read and every tenant moves and is recorded again).
    - *An older binary* (2026-12-15): a binary from before `zn_tenant_sync` (or after a change in
      another crate shipped without raising `SYNC_VERSION`) that runs against the database after it
      walks every tenant with its own code
      (its schedule list may delete a newer schedule, say) and leaves the rows as they were, so the
      newer binary, back again, would skip tenants that older code moved. Nothing an older binary
      writes is visible database-wide without reading every tenant: it records no release when the
      schema is unchanged and adds no ledger entry, so the key cannot see it. So whenever such a
      binary started after the newer one (a rollback, or a rolling deploy where an old instance
      restarted after a new one), the runbook ends with `zn migrate --all-tenants`, run from the CLI
      with the newer binary once no older one is left (one full walk, what every start cost before);
      a server start has no forced walk.
  - **The data half's engine pool** (2026-12-15, RT-8): one engine thread and runtimes for two
    tenants (`install_pool`), since the data half moves one tenant at a time and makes one compute
    call at a time, instead of the server's one thread per core; the bundles' checks (compile and
    trial load) run on a blocking thread, off the async one. Measured at 1,000 tenants on a 2-core
    VM: at most 6 threads before, 5 for a run that moves every tenant, 4 for one with nothing to do
    (peak memory 9.1 MB and 8.4 MB with the fixture's small bundle); each engine thread reserves an
    8 MiB stack, so a 64-core server saves 63 of them. The migration lock is still held through the
    data half: releasing it after the schema half would let two runs move the same tenant at once
    and race on its finished target, which nothing here provides for.
  - Codes `ZN-M070`-`ZN-M091`, `ZN-M110`, `ZN-M112`, `ZN-M130`-`ZN-M134`.
- **Shipped data** (2026-11-22, agreed between module `base` and the install executor). A module ships
  records in `data/*.json` (and `demo/*.json`, installed only with `--demo`) in the format of
  structure.md section 3: one model per file, a `snake_case` `key` per record, values in the record
  API's create encoding, references as `{"$key": "<module>.<key>"}`. The executor loads them per tenant,
  after role records and before recomputes, as a trusted framework write through the normal write
  validators (no caller scope or record rules), files after the files they reference. A tenant table
  `zn_module_data (tenant_id, module, model, key) -> record id` with the values last shipped per field
  records what was loaded. Install creates every record. Upgrade creates missing keys and, for a key
  already loaded, writes only the fields whose shipped value changed since the last load, so a tenant's
  edits to other fields stay. A key that leaves the file is forgotten, never deleted; a record the tenant
  deleted is not created again. A module ships records of its own models only (changed in the PR #20
  review: a file for a dependency's model would let any module, also a third-party one, create rows
  there in every tenant as a trusted write, past the owner's access rules, such as companies or
  memberships that grant rights; when a real need appears, the owner model will have to opt in).
  References may still point at records a dependency ships. Records of the principal model and its
  role model are refused: users come from tenant bootstrap, role records from the install step. Reason:
  reference data (currencies, countries, units) must reach every tenant and follow corrections in later
  releases without overwriting what a tenant changed; per-field tracking is what tells the two apart.
  Base's shipped countries, currencies and languages come from Unicode CLDR (`Unicode-3.0`), so display
  names follow CLDR (for example "St. Lucia", "Côte d’Ivoire"), except the readable overrides listed in
  DEPENDENCIES.md "Data sources".
  Data is not part of the manifest: `modules/data_check.ts` checks the files against the compiled
  manifest and the module's logic constraints at build time, and `zn-install` (`zn_install::shipped`)
  runs the same checks again at install before anything is applied (`ZN-M088`), then loads per tenant
  (`ZN-M089` a broken logic constraint rolls the module's records back for that tenant, `ZN-M090` the
  database refuses a record, `ZN-M160` the database refuses a value the load's compute cascade computed);
  moving the build-time check into `zn-build` or `zn check` is a
  follow-up. Shipped keys are permanent: a record is never re-keyed (structure.md section 3), since a
  new key is a new record and the old one is retired, not renamed.
  - **A tenant's failed shipped data stops only that tenant** (lead, 2026-11-24; owner may override).
    A `ZN-M089`/`ZN-M090` for one tenant is recorded for that tenant in `zn_tenant_hold` with its code
    and text, and the run carries on with the others (`Outcome::held`); so is a `ZN-M160` (review
    rev50, SDK-12: the database refuses values computed for the tenant's rows, an integrity error,
    class `23`, in the data step's compute cascade or in a recompute page, which names its first and
    last id), since the tenant's own rows meet the release there just as with `ZN-M090` and a retry
    never gets past it. Before, such a refusal was a plain `ZN-M080` and stopped the run for every
    tenant. Every other error still stops the run. A held tenant stays where it was: the module whose data failed rolled back, and its
    later steps (recomputes, `zn_module` records) wait for the next run, which retries it and, once it
    gets through, deletes the hold. The server reads the holds at startup and refuses every API
    request of a held tenant with `503 ZN-H426` (inside the tenant layer, before auth) until an
    operator fixes the data and an install run moves it (the next start, or `zn migrate` and then a
    restart); every other tenant serves. Reason: shipped data meets each tenant's own records, so
    one tenant's conflicting data (a currency created by hand before the release shipped it) must not
    stop an upgrade, or the server start, for every tenant after it in the walk.
    - **One admission check for every channel** (lead, 2026-11-24): `zn_server::admission::
      tenant_admission(state, tenant)` is the one entry point that decides whether a tenant may be
      served; the HTTP layer calls it now, the job worker, the CLI and every later channel call it
      too (rule 9). The holds are a required argument of `AppState` (no state exists without them,
      so a channel cannot forget them) and sit in a swappable cell (`AppState::replace_holds`) that
      a serving process refreshes every `ZN_HOLDS_REFRESH_MS` (section 7.1 "Held tenants listed
      across tenants"). `Outcome::held` lists the held tenants; `Outcome::tenants` reports only the
      tenants the run moved.
    - **Every tenant held refuses the start** (lead, 2026-11-24): with at least one tenant and every
      one held, startup stops with `ZN-H439` and readiness reports not ready with the held count.
      Reason: nothing could be served, and in a rolling deploy a release whose shipped data fails for
      every tenant must stop at the first instance instead of replacing the working ones. With some
      tenants left, each held tenant is held on its own.
    - **A hold holds back the contract** (lead, 2026-11-24): while any tenant is held when a run
      starts, no contract step runs (`Options::contract` waits), and a new target, which would first
      contract the pending release, is refused (`ZN-M091`). Reason: a held tenant has not finished
      the data steps of the release that contract would close (its recomputes and records still read
      what the contract retires). When only a new release can fix the held tenants' data, an
      operator releases their holds (below) and deploys it; the run then retries them against it.
      A released hold is not counted here.
    - **Releasing a hold** (lead, 2026-12-16; replaces deleting the `zn_tenant_hold` row by hand):
      `zn tenant release <host> --reason <text>` (`zn_install::Executor::release_hold`,
      `zn_install::Release`). Name: it acts on one tenant addressed by its host like `zn tenant
      token`, and "release" is the word the executor and its log already use for ending a hold
      ("tenant released"); it is not a flag of `zn migrate`, since it moves no tenant and applies no
      schema, and must work exactly when `zn migrate` refuses (`ZN-M091`).
      - **What it does** (the safe choice): the hold row stays and is marked released
        (`zn_tenant_hold.released_at`), so the tenant **stays refused on every channel** (the server's
        start, the CLI and the jobs all read the holds through `zn_install::held`, released or not;
        `ZN-H426`) **until the next install run moves it**; the release only stops the hold holding
        back the contract, so that run may pass `ZN-M091` (and `Options::contract`) and the fixed
        module reaches the tenant. The run that moves it deletes the row as for any hold; a run that
        holds it again (a new cause) clears `released_at`, so the contract waits again until another
        release. The other choice, deleting the row and admitting the tenant at its current state,
        was rejected: its data half is unfinished (a module's shipped data rolled back, recomputes
        part way), and a server already running, or an older binary starting during a rolling
        deploy (which moves no tenant), would serve it so.
      - **The contract then runs first** (review of #21): with the hold released, the next run with
        a new target contracts the pending release before the released tenant has finished that
        release's data steps, and so does `zn migrate --contract` (`Options::contract`) after a
        release. Acceptable because a contract only ever holds what the old release would trip
        over (removing defaults, dropping indexes and the foreign keys of retired fields; section 5
        "Planner phases") and drops are soft (retired columns keep their data, section 5): the
        tenant's rows, shipped data and recompute progress stay, and the same run then moves the
        tenant on the new target, which recomputes from what is there. The operator's reason in
        the audit record says why this tenant was let past.
      - **Path** (rule 19): the install executor. It tries the migration lock once on the owner
        connection (`Migrator::try_lock`, no wait and no DDL: the release never interleaves with a
        run, which could be moving or holding that tenant, and never waits hours for one; refused
        with `ZN-M134` instead), reads the migration ledger under it (before
        `install-0006-hold-release` is applied, `ZN-M134` says to run `zn migrate` first, instead
        of a raw database error), and writes as the application role in one transaction of the
        tenant, so row-level security scopes every statement; the data role is checked first as
        for a run (`ZN-M087`).
      - **Audit record** (rule 19): `zn_tenant_hold_release` (tenant-scoped, `(tenant_id, id)`,
        FORCE RLS, framework migration `install-0006-hold-release` with the column above; risk R0:
        a nullable column without a default is metadata only, and a new table): the hold's code,
        message and `held_at` as they were, the operator's reason, who (`released_by`: `$USER` on
        the machine's name, as `zn tenant token` logs; an unset or empty `USER` is refused), the
        database role it logged in as (`released_as`, the column's default `session_user`, no
        statement more) and when (`released_at`, the database's `now()`, the same time the hold is
        marked with), written in the same transaction as the mark, so there is no release without
        its record. Append-only for the application role: the migration revokes `UPDATE` and
        `DELETE` from it (`DdlOp::AppendOnly`, new in zn-sql; tested: both answer `42501`), so the
        request path cannot rewrite or remove the record. One row per release, an operator action,
        so it needs no partitions or retention until the general audit log absorbs it (section 7.7). The executor
        also logs a warning with the same fields.
      - **Refusals**: a tenant not held, or whose hold is already released, `ZN-M132` (the second
        names who released it and when); a reason or operator empty or over
        `zn_install::hold::RELEASE_TEXT_MAX` (2,000 characters) `ZN-M133`, checked before anything
        connects (a fixed bound, not an operator setting: both are typed by the operator for a
        human reader); a host without an active tenant `ZN-C707`.
      - **Round trips** (rule 17): a release sends exactly `RELEASE` in
        `crates/zn-install/tests/release.rs` (`zn_sql::meter`): the data role's check (1), on the
        owner connection the lock tried, the ledger read and the lock released (3), and the tenant's
        transaction: `BEGIN` with the tenant's setting (2 statements, one round trip), the hold read
        `FOR NO KEY UPDATE`, the audit insert (returning its id, role and time), the mark and
        `COMMIT`: 10 statements in 9 round trips, plus opening the owner connection (connection
        setup, which the meter does not count, as for a run); the CLI adds the host lookup and the
        isolation and pool checks any database command makes. A refusal for a released hold adds one read of the newest audit
        row (to name who released it).
      - **Tests** (`crates/zn-install/tests/release.rs`, `crates/zn-cli/tests/tenant.rs`): a tenant
        held with a release pending refuses the fixed module (`ZN-M091`); a tenant not held is
        refused; the release writes its audit record (row-level security hides it from another
        tenant) and the tenant is still held (`held` lists it, so the in-process router and `zn
        tenant token` still answer `ZN-H426`); a second release is refused naming the first; the
        fixed module's run then contracts the pending release, moves the tenant and deletes the
        hold; a run holding the migration lock refuses the release with nothing written; a run
        that holds the tenant again clears the release, so the fixed module is refused again until
        a second release; the application role cannot update or delete an audit row (`42501`); a
        database at `install-0005` with a hold refuses the release until the migration is applied
        (`ZN-M134`), then the hold reads as not released, the release works and a second migrate
        applies nothing; without `USER` the CLI refuses (`ZN-M133`).
- **`sql-0002-guard`** (owner approved, 2026-12-05, NQ 1; built 2026-12-11): zn-sql's second framework
  migration (`zn_sql::wave::framework_migrations`, after `sql-0001-across` in the server's and the
  CLI's lists) creates `zn_guard(int8[], text, int4, int4)`, the function a wave's verdicts and locks
  raise through (section 8 "Waves"), on `DdlOp::Function` as `SECURITY INVOKER` plpgsql with the fixed
  search path, `EXECUTE` revoked from `PUBLIC` and granted to the application role only. Risk R0 (a new
  function, nothing to backfill or contract). The next zn-sql migration is `sql-0003-request-keys`.
- **Concurrent steps wait longer (lead, 2026-12-19; P1 of the measured review of 2026-12-19).** A DDL step
  that cannot run in a transaction (`DdlOp::in_transaction` false: `CREATE INDEX CONCURRENTLY`, `DROP INDEX
  CONCURRENTLY`, `DETACH PARTITION ... CONCURRENTLY`, its `FINALIZE`) ran under the migrator's 3 s DDL
  `lock_timeout`. While it waits for every transaction older than its snapshot, such a step holds only
  `SHARE UPDATE EXCLUSIVE`, which readers and writers pass; at its end `DETACH ... CONCURRENTLY`'s second
  transaction and `FINALIZE` take `ACCESS EXCLUSIVE` on the partition, and `DROP INDEX CONCURRENTLY` on the
  index. Measured: a reader holding a `REPEATABLE READ`
  snapshot for 8 s, which the range statement and transaction timeouts allow, failed the build with
  `55P03` after its whole scan; the index stayed `INVALID` and the retry rebuilt it up to six times; a
  concurrent detach stayed pending the same way.
  - **Choice:** each such step runs under its own lock wait, `ZN_INSTALL_CONCURRENT_LOCK_MS` (600,000, 1,000 to
    86,400,000, `ZN-S397`; `zn_sql::control::ConcurrentLock`), and the DDL `lock_timeout` is set again right
    after it, on success and on failure (`Migrator::apply_op`, the partition run's steps; the drop of an
    `INVALID` index before its rebuild included). Each `SET` is its own simple-protocol round trip: a
    multi-statement simple query is one implicit transaction, which a concurrent build refuses. Zero
    ("forever") is refused (rule 18): an operator's `psql` session left open in a transaction would hang a
    migration without a word; ten minutes outwaits any request the server's timeouts allow (at most 12 s)
    and a long report, and a holder past it is an operator's problem that surfaces as `55P03`. The other
    DDL steps keep 3 s: they take locks that queue readers or writers behind them.
  - **Tries (review rev96):** the DDL retry policy tries a step six times on `55P03`, so with a ten-minute
    wait one stuck snapshot would hold the migration lock for about an hour. A concurrent step is tried
    twice at most (`Retry::for_step`, `Retry::CONCURRENT_ATTEMPTS`): the worst case is twice
    `ZN_INSTALL_CONCURRENT_LOCK_MS` (20 minutes at the default) before the run fails with `55P03`. In a
    framework entry that mixes both kinds, the migrator says which op failed (`Migrator::apply_marked`,
    `ApplyFailure::concurrent`), and the server's runner counts the concurrent step's failures against
    its two tries and every failure against the six in all, so a busy in-transaction op of that entry
    keeps the full policy (R-mig2, 2026-12-19; before, the whole entry got two). Each concurrent step
    logs one info line with the step and the wait as it starts, so an operator sees why a run waits.
  - **Plumbing:** like `ZN_MIGRATION_LOCK_WAIT_MS`: `zn_server::config::InstallPages::concurrent_lock`,
    `zn_install::Options::concurrent_lock`, `Migrator::with_concurrent_lock`; every owner path that runs DDL
    takes it (a start that migrates, `zn migrate`, `zn tenant create`, `zn maintain`). In the partition run
    (every install run and `zn maintain`) every step but the index build also stops at the run's statement
    timeout, `ZN_PARTITION_STATEMENT_MS` (60 s): a detach, its `FINALIZE` and an invalid index drop wait the
    lesser of the two settings and fail with `57014` past the statement timeout. That bound stays: it is
    the partition step's own protection, and the next run tries the step again.
  - **Scripts:** `Plan::psql_script` wraps each such step in the two `SET`s for an operator applying a plan
    by hand with `psql` (no framework path calls it; `zn plan` prints steps, not a script); `Plan::script`,
    the text the plan's SHA-256 covers, leaves them out, so an operator setting never changes a plan's hash
    and every release recorded before keeps its hash (its contract is planned again and compared).
  - **Round trips:** two statements more per concurrent step (both `SET`s), none for any other step; a
    partition run with nothing to do still sends 4 statements in 2 round trips.
  - **Tests:** zn-sql `tests/migrator.rs` (a reader holding its snapshot 8 s, past the 3 s DDL wait: the build
    waits for it, visibly on a lock at 4 s, and ends valid, and an op in a transaction on a busy table then
    gives up with `55P03` within the DDL wait; at the shortest concurrent wait the build fails with
    `55P03`, leaves the index `INVALID`, the DDL `lock_timeout` is the session's last `SET` after the
    failure and after the rebuild), `tests/partitions.rs` (a detach outwaits a reader holding the parent
    past the DDL wait, and the expired months are detached and dropped in the same run); the try count in
    zn-install's `apply.rs` tests (6 for a step, 2 for a concurrent one, never more than asked); the setting at
    both limits in `control/lock_wait.rs` and zn-server's config tests; the rendering in zn-sql's ddl tests
    and zn-schema `tests/fresh.rs`.
- **Holds read once for every tenant (lead, 2026-12-19; P1 of the measured review of 2026-12-19; rule 17).**
  An install run read each stale tenant's hold in a transaction of its own (`hold::holds_among`: 4
  statements in 3 round trips a tenant). On a release every tenant is stale: about 300,000 round trips at
  100,000 tenants, some 36 s before the first tenant moved.
  - **Choice:** the run lists the held tenants once through the reviewed cross-tenant listing `zn_held_tenants`
    (section 7.1 "Held tenants listed across tenants": tenant ids only), in keyset pages of 10,000 through
    zn-sql's one pager (`Db::held_pages`, which the server's held view uses too; review rev96), stops at
    the page that reaches past the highest tenant asked about, keeps those among its tenants, and reads only their rows, each in its tenant's transaction (row-level
    security scopes it; the code and message never leave the tenant). `zn_install::held`, which the CLI and
    the tests call, reads the same way. Nothing changes what a tenant keeps, so `SYNC_VERSION` stays
    (`hold.rs` is in `sync::SOURCES`, so its text moves every tenant once anyway).
  - **Dependency:** a run needs `sql-0004-held-tenants`, which the server's lists apply before any run (`zn
    migrate`, a start that migrates, `zn tenant create`); before it the run fails with `ZN-M080` (`42883`),
    whose text names the listing and the migration and says to run `zn migrate` (tested).
    Tests that build their own lists apply the queue, the cross-tenant listings and the held listing
    (`zn-install` `tests/common` `listings`).
  - **Budget:** no statement for no tenant; one statement in one round trip for 1 or 100 stale tenants with
    none held (one more per 10,000 held tenants in the database); 4 statements in 3 round trips more per
    held tenant among them (`crates/zn-install/tests/release.rs`). A run moving n tenants sends its
    constant part, one listing, one forget, one record and 18 statements in 14 round trips per tenant
    (was 22 in 17; `crates/zn-install/tests/skip.rs`). At 100,000 stale tenants with none held: one statement
    instead of about 400,000 statements in 300,000 round trips.

## 6. AI

- Development: `zn check --json` reports every finding with code, file, line, fix and doc link; `zn mcp`
  (stdio, development tenant only) exposes introspection, resolved views, plans, checks and tests, with
  no destructive tools.
- Product: one tool catalog serves the chat panel and a per-tenant MCP endpoint (stateless spec,
  OAuth 2.1). About 12 generic tools, never one per model. Off until an admin enables it; read-only per
  user; writes and deletes need their own groups.
- Every AI call runs as the human user; no elevated access on any AI path.
- Each module action declares `ai: auto | confirm | never`; the manifest format refuses a missing one.
  `never`: not in the AI tool catalog and refused on AI paths. `confirm`: a dry run in a rolled-back
  savepoint, the diff shown, applied on the user's confirmation. `auto`: run and applied without asking,
  as the user, unless the session has read untrusted content (then as `confirm`); module authors use it
  only for actions whose writes a user would not want to review.
- Writes are proposals: executed in a rolled-back transaction, the diff is shown, applied on confirm
  (every AI write path except an `auto` action, above).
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
- One access compiler for every channel (UI, API, MCP, chat, realtime, export, RAG, jobs), with one
  entry for callers (`Compiler::scope`; sorting needs the scope it returns). Rows a caller may touch for
  an operation = AND(rules without roles) AND OR over each of the caller's roles (implied roles
  included) that holds the model right for the operation, where a role contributes the OR of its own
  grant rules, or TRUE when it has none. No such role means deny. Reason: access is monotonic, so
  adding a role never removes rows, and no "see everything" workaround rule is needed for managers.
  A caller may filter or sort only on fields it can read: every model on a path readable, no secret
  field, and related rows (also `ref_many` targets) cut by their own read rules. A caller's condition
  on a `ref` value treats a target it cannot read as empty: positive comparisons also need the
  target readable (`EXISTS` under its read rules), and so does `!= null`, while `= null`, `!=` a
  value and `not_in` also hold on a hidden target; a target with no read rule for the caller needs no
  guard (its foreign key keeps every id readable). The `ref` value belongs to the caller's readable
  model, so comparing it (also as `customer.id`) is allowed even when the target model is unreadable
  (it then compares as empty); a dotted path to any other field of the target reads the target and
  needs that model readable. Unreadable looks missing in errors (2026-11-26, audit 4.3, rule 9): a
  caller naming, in a filter or a sort, a secret field, a `ref` path into a model it cannot read, or a
  `ref_many` or `children` field whose target it cannot read gets byte for byte the `ZN-F201` of a
  field that does not exist (code, pointer, message, fix), and every `ZN-F201` fix lists only what
  that caller may filter on and through (no secret, no compute on read, no relation into an
  unreadable model), so no error names a secret field or an unreadable model
  (`crates/zn-engine/tests/access.rs`). Declared filters (module authors) keep the full list. This
  covers errors only: read and search still return such a `ref_many` or `children` field as `[]`
  (a follow-up in `docs/status.md` makes reads consistent). Sorting on a `ref` needs every target
  readable (`ZN-F209` otherwise), since the order of hidden ids would show, so a default order may
  not name a `ref` (`ZN-E175`); a channel grouping on a `ref` asks `Compiler::sees_every_target_of`
  first. Today a group key or counted field that is a `ref` with hidden targets is refused
  (`ZN-H421` in the HTTP API); once `zn-sql` `Aggregate` can group by an expression, hidden targets
  will fall into one null group instead. Reason: no channel may disclose an id the caller cannot
  read, by value, by comparison or by position. Declared filters (rules, constraints) are trusted and
  skip these read checks.
- Tenant isolation proven five ways: composite FKs, FORCE RLS, a compiler tenant check on every
  statement, a runtime per-row check, and a two-tenant canary suite.
- Third-party modules run in sandboxed runner processes, never in the core process.
- Strict CSP with nonces, Trusted Types, Fetch Metadata CSRF checks, uploads on a separate origin.
- Per-tenant envelope encryption; `pii` declared on every field that can hold personal data (string-like, json, file, date, datetime); hash-chained audit log.

### 7.1 Framework tables, tenants and the caller (batch B contract)

- **Framework-owned tables** use the `zn_` prefix in the same database; the module names `zn` and `zn_*`
  are reserved, so no module table can collide. They are created from code through `zn-sql::ddl` ops (a
  short, versioned framework migration list), never from a module manifest.
  - **Reserved module names (2026-12-18, code review 2026-12-18b P1):** two relation prefixes are
    reserved (`zn_engine::physical::RESERVED_PREFIXES`): `zn_`, the framework's tables, and `pg_`,
    Postgres' catalog. Postgres lets a public table be named `pg_class`, but an unqualified name finds
    the catalog's first, so every compiled statement would silently miss a module's `pg_class`,
    `pg_stat_activity` or `pg_locks`. `zn check` refuses a module named `zn` or `pg`, or starting with
    `zn_` or `pg_` (`ZN-E340`, one code: one rule, the message names the prefix), `zn new` calls the
    same rule (`physical::reserved_module`, `ZN-C706`), and the schema planner refuses any new module
    relation starting with a reserved prefix (`ZN-M161`, in `take_relation`, the one claim every table,
    link table, index, key and sequence goes through; it also catches such a name handed to a new model
    by the catalog, or built from an installed table). The rule is complete: every physical name of a
    module starts with `<module>_` (a table is `<module>_<entity>`; link tables and objects start with
    their table, and a shortened name keeps its first 54 bytes), and each prefix is two letters and `_`
    (tested), so a one-letter module (`x_`) never reaches one and a longer one exactly when `<module>_`
    starts with it: only `zn` or `pg`, or a name starting with `zn_` or `pg_`. `znx`, `zn1`, `z_n`,
    `pgx` and `p_g` stay free. A physical test enumerates every snake_case module name up to four bytes
    over `z`, `n`, `p`, `g`, `a`, `1` and `_` with short and long entities and checks the table, link
    table, key and a shortened index against the rule. Reason: a module table named like a framework
    table (`zn_tenant` plus `change` is `zn_tenant_change`) blocks the install or a later framework
    migration, and the planner cannot see framework or catalog tables to report the collision.
- **Control tables** (not tenant-scoped, no RLS, readable only by the server's control role):
  `zn_tenant (id, name, status, created_at)` and `zn_tenant_host (host primary key, tenant_id)`.
  They are created with the typed `zn_sql::ddl::DdlOp::CreateControlTable`: no `tenant_id`, no
  row-level security, no application-role grant; it renders `REVOKE ALL ... FROM PUBLIC` and grants
  only to an optional control role (none means the owner alone). Reason: tenant rows describe
  tenants, so a tenant policy cannot apply, and the request role must never list other tenants.
  Default privileges for the application role would undo this, so deployments never set any.
  **Cell control and global placement (audit 3 P2, 2026-12-05; planned: the `cells` brief).** Each cell's
  database keeps these control tables for its own tenants, unchanged, plus `zn_cell` (its cell number, set
  once; decided by the owner, 2026-12-05, NS 2: the table now, the placement database in a later PR). A separate small placement database, written only by the operator CLI (`zn cell`, `zn tenant
  place`), maps host to cell and tenant to cell; the edge routes by an exported map (or by DNS, one hostname
  per cell), and no request path reads it. An instance serves only its own cell (`ZN_CELL`, checked against
  the database at start); a host of another cell answers `404`, exactly like an unknown host, and is never
  proxied. Reason: every current statement and row-level security rule stays as it is, and sharding
  becomes a deployment fact. The admission snapshot (W3 `admission`) refreshes incrementally from a
  `revision` stamp on the control rows instead of rereading every host every 10 s on every instance
  (audit 3 H4; planned).
- **Framework migrations** are ordered lists of `zn_sql::ddl::FrameworkMigration { id, ops }`, one per
  crate that owns framework tables (the server's control tables, then `zn_auth::framework_migrations`,
  then `zn_install::framework_migrations`, then `zn_jobs::framework_migrations`).
  Ids read `<owner>-<NNNN>-<name>` (`server-0001-tenants`, `auth-0001-credential`) and are never
  reused or renamed once released.
  The runner is `zn migrate` (owner Q6, as built 2026-12-18: section 5 "Migrations run outside server
  startup"); a server runs it at startup only with `ZN_MIGRATE_ON_START=on`, and otherwise only reads
  which ids are applied. On the owner connection it takes an advisory lock
  (polling with `pg_try_advisory_lock`, 50 ms doubling to 1 s with jitter, for at most
  `ZN_MIGRATION_LOCK_WAIT_MS`: 10 minutes by default, 1 second to 24 hours; then `ZN-S395`; the DDL
  `lock_timeout` is set only once it holds the lock), creates the
  `zn_migration (id, applied_at)` control table if missing, and applies every entry whose id is not
  recorded. The lock wait: a wait past 5 s is logged, again every minute. The default is long because a
  second server starting while the first migrates legitimately waits for it, while a holder stuck longer,
  such as a crashed process whose session lingers, must show as an error with a code and not as a start
  that hangs without a message; the bounds keep a value that would never time out or never wait out of
  reach. `zn migrate --lock-wait-ms` and `zn tenant create` use the same setting. Polling stays: a
  blocking `pg_advisory_lock` deadlocks against `CREATE INDEX CONCURRENTLY`. An entry whose ops all run in a transaction is applied with its record in one
  transaction; one holding a concurrent index runs op by op and records itself last, and a retry
  skips the ops already in place (from the catalog) and drops an index a failed concurrent build left
  `INVALID` before building it again. The migration connection has no statement timeout; an entry
  that cannot get its table locks within the `lock_timeout` (`55P03`) is tried again with jittered
  backoff (the first try and five retries, about half a minute), so busy tables never queue every
  request behind one DDL.
- **Cross-tenant functions: the one exception to rule 8 (owner, 2026-12-05, Q3; the migration and the
  `zn_across` role decided by the owner, 2026-12-05, NS 1; built: `zn_due_tenants` and
  `zn_queue_depth` in `zn_sql::across`, 2026-12-06; `zn_change_tenants` comes with the change log).** A small fixed set of reviewed `SECURITY DEFINER` functions may return only
  tenant ids and counts across tenants. This is a documented exception to rule 8, and each function is
  tested. The set: `zn_due_tenants` (tenants with a ready job or a schedule due), `zn_queue_depth`
  (capped counts only), `zn_held_tenants` (held tenants with the number of their hold's code, added
  2026-12-18 below) and `zn_change_tenants` (tenants with new change rows); adding one is a decision
  recorded here. Each is created by a framework migration through a typed `DdlOp::Function` with its body
  a constant in zn-sql (rule 7), `SET search_path` fixed, `EXECUTE` revoked from `PUBLIC` and granted to
  the application role only, and is owned by a dedicated `NOLOGIN` role (`zn_across` by default; never
  `BYPASSRLS`, never a role the application role can switch to) that holds column-level `SELECT` on
  exactly the columns it reads and one `SELECT` policy for itself on each table it reads (FORCE row-level
  security applies to a table owner too, so a function owned by the table owner would see nothing). The
  caller then works per tenant through the normal row-level security path. The two indexes these
  functions need are the only indexes not led by `tenant_id`: `zn_job_schedule (next_at)` and the change
  log's `(txid)` (ready jobs use the tenant-led partial index `zn_job (tenant_id, run_at) WHERE state =
  'ready'` with a loose index scan, so one tenant's backlog never hides another's). Tests per function:
  its result columns are only tenant ids and counts (and `zn_due_tenants`' `resume`, which half a
  marker row resumes), it runs as its owner with the fixed search path, a
  catalog test fails on any definer function outside the set, and the application role still reads
  nothing of another tenant. Reason: framework work (the job worker, change-log consumers, the queue depth
  metric) must find the tenants with work without walking every tenant, which is O(tenants) per poll,
  while no code path may read another tenant's rows; without these functions every tenant must be probed
  through its own row-level security, which stays O(tenants) per poll. There is no cross-tenant
  sweep function (owner, 2026-12-05, NS 1): cleanup runs per tenant, and a sweep that deletes across
  tenants is a write and is not covered by this exception.
  How it is built (2026-12-06):
  - *The op.* `DdlOp::Function` takes a `Function` only zn-sql can construct (its body a `&'static str`).
    A definer must be named in `ddl::DEFINERS` with its exact result columns, be `LANGUAGE sql` with a
    standard body (`BEGIN ATOMIC`, which binds every object it reads when it is created, so a temporary
    table or a function a caller creates later changes nothing), read at least one table and not be
    executable by its own owner (`ZN-S389`); anything unrenderable is `ZN-S391`. Rendered in one
    transaction: a guard that raises `ZN-S389` unless the owner exists, is `NOLOGIN`, no superuser, not
    `BYPASSRLS` and no executing role is its member; the column grants and the owner's policy per table;
    the function; `EXECUTE` revoked from `PUBLIC` and granted to the application role; last the owner,
    with `CREATE` on the schema granted and revoked around `ALTER FUNCTION ... OWNER TO` (a new owner
    needs it, and nobody sees it committed). `DdlOp::CreatePartialIndex` (`IndexFilter::Equals`, a typed
    literal, never SQL text) runs concurrently and is checked and rebuilt by the migrator like an index.
    Right after `CREATE OR REPLACE`, the op drops every other function of the same name in the schema
    (review of #49, 2026-12-10): a changed signature makes an overload beside the old one instead of
    replacing it, and an old definer left behind would keep its owner's rights. So a signature change
    is always the same op with the new arguments, never a second function.
  - *The listings.* `Db::due_tenants(after: Resume, limit, scan) -> Due { tenants, resume: Resume }`,
    `Resume { ready, leases, schedules }`: one statement in three halves, each round robin by tenant
    with its own resume marker (lead, 2026-12-08: one merged walk was tried at review and rejected, a
    half must never hold back another). Ready: a loose index scan over `zn_job__ready__ix (tenant_id,
    run_at) WHERE state = 'ready'`, one descent per tenant, after `resume.ready` and wrapping round once
    to it. Leases: the same walk over `zn_job__running__ix (tenant_id, lease_until) WHERE state =
    'running'`, a tenant due when its first `lease_until` is before `now()`. Each walk stops after `scan`
    descents (at most 10,000) or `limit` due tenants (at most 1,000). Schedules: the oldest `scan` due
    schedules over `zn_job_schedule (next_at)`, grouped by tenant and taken round robin after
    `resume.schedules`, `limit` of them; a tenant holds one schedule row per declared schedule, so the
    oldest `scan` reach past a tenant only while the rows ahead of it are fewer than `scan`. The half is
    therefore fair only under this invariant, which the worker (W1 F1, `feat/jobs-fair`) must keep:
    every due schedule row of a listed tenant is moved past `now()` by the visit that follows, whatever
    happens (ticked, failed, skipped for a held or suspended tenant or one at its share, a cron with no
    next firing, a schedule the worker does not know). For held and suspended tenants it moves the row
    to its next firing and sets `missed`, and releasing the hold wakes it; F1 closes the other paths (section 2.3 "Overdue rows are
    bounded"). Each due tenant's counts are capped at 1,000; one
    marker row per half, with null counts and `resume` 1, 2 or 3, names the last tenant that half
    walked, so a walk over tenants with nothing due still advances. `Db::queue_depth(cap)`: ready jobs, running jobs and tenants holding a ready
    job, each counted to `cap` (at most 100,000). A bound out of range is refused before anything is
    sent (`ZN-S390`) and clamped again in the bodies (`least(greatest(..))`). Every read of a queue table
    is ordered like the index it walks: with `LIMIT` alone the planner may pick a sequential scan,
    which on a skewed queue (one tenant holding nearly every row) reads the whole backlog (seen in the
    million-job test). Both run on a point reader under its statement timeout (2 s by default); the
    maximum bounds are tested there. Callers still run the tenant admission check on each listed tenant
    (rule 19). Migration `sql-0001-across` (zn-sql's list, after the jobs list in the server and the
    CLI). Tested in `crates/zn-sql/tests/across.rs`: the catalog (exact `EXECUTE` holders, the across
    role's column privileges equal to the reads, no table privilege, a stray column taken back when
    the op runs again), two tenants with and without a tenant set, shadowing, bounds at the maximum,
    each half round robin with its own marker past a held tenant (listed once a round, never every
    page), the wrap path (every marker set) over 100,000 schedule rows with no sequential scan, and
    1,000,000 ready jobs in one tenant next to 1,000 tenants with one due job each (the first
    page reaches them, no sequential scan, one statement at 1 and at 1,000 tenants). Buffers are
    asserted under 4 per step plus 4 per due tenant plus 1,000 (an index of a million entries is 3
    levels deep; the 1,000 covers planning the body on a fresh connection). Measured on Postgres 18:
    the first page (limit 100, so 100 steps, all due) 1,264 buffers on a fresh connection and 627 once
    planned; limit and scan 1,000 over the 1,001 tenants 6,030; the maximum bounds (10,000 steps,
    1,000 due) 33,137 in 0.11 to 0.15 s, well inside the 2 s point bound. The bound assumes the ready
    index is vacuumed, or that an earlier scan marked its dead entries: after 100,000 of the backlog's
    jobs were leased and finished with autovacuum off, the first page read 3,674 (the dead entries'
    heap pages, about one page per 36 dead entries), the next 861 and after `VACUUM` 699. The test
    allows one page per 20 dead entries on top of the bound for that first scan. Autovacuum on
    `zn_job` is left at the server's defaults here; its per-table settings belong to the queue's
    tables (W1 F1). The alternative of the scale
    brief (0.3 point 4), a listing in `run_at` order over `zn_job (run_at) WHERE state = 'ready'`, read
    17 buffers in 2 ms but its first 1,000 due rows were all the backlog's: it found 1 tenant of 1,001,
    where the walk's first page found 100. Reason for the walk: cheap is worthless when it starves.
  - *The role.* `ZN_ACROSS_ROLE` (`zn_across`), created by the deployment (`dev/initdb/01-roles.sql`).
    The server refuses to start (`ZN-H497`, one statement on the request pool, sent alongside the pool
    check, after the framework migrations) unless it exists; is not the application role nor a role the
    application role is a member of; cannot log in; has no superuser, `BYPASSRLS`, `CREATEROLE`,
    `CREATEDB` or `REPLICATION`; is a member of no role; has no direct member but the database owner or
    a superuser; may create neither in the database nor in a schema; owns each reviewed function in the
    current schema as `SECURITY DEFINER` with the fixed search path, each found by its identity
    signature (name and argument types from `ddl::DEFINERS`, so an overload of a reviewed name is
    another function); owns nothing else (no other function, an overload included, and no table, view
    or sequence); and no other `SECURITY DEFINER` function exists outside the system schemas (the real
    owner is checked, not only the role the setting names). The function op's guard requires the same of the owner before it hands a function
    over (`ZN-S389`). Tested in `crates/zn-server/tests/startup.rs` (each refusal, a re-owned function,
    a function made `INVOKER` or given another search path, a stray definer, an old signature of a
    reviewed name left behind as a definer or not, a view the role owns).
- **Held tenants listed across tenants (lead, 2026-12-18; P1 of the measured review of 2026-12-18;
  CLAUDE.md rules 8, 17, 18, 19).** A serving process read the holds once, at start. A hold made
  while servers serve (by a `zn migrate` run, the normal path since migrations left the start,
  section 5) was not seen, so a live server admitted the held tenant until a restart; and a tenant
  whose hold a later run deleted stayed refused until a restart (a `zn tenant release` alone keeps
  the tenant refused, section 5 "Releasing a hold", so it changes nothing here). The server now
  reads the holds again on a bounded interval, in one statement for every tenant, through a further
  reviewed definer: `zn_held_tenants(after int8, "limit" int4) RETURNS TABLE (tenant_id int8)` over
  `zn_tenant_hold`, a keyset page in tenant order over the table's primary key `(tenant_id)` (no
  index outside the two exceptions above), at most 10,000 a call (`zn_sql::across::MAX_HELD_LIMIT`,
  refused above with `ZN-S390`, clamped in the body). It returns **tenant ids only**, within rule 8
  as written: the across role is granted the `tenant_id` column alone, never the hold's code or
  message (the install error's text, which may name records). Admission needs nothing more: a held
  tenant answers `ZN-H426` without the install code (the answer comes before sign-in, so it names
  none), and the operator reads the code and message with `zn tenant token` and `zn migrate`, which
  read the table as the owner. Released holds are listed too (a released tenant stays refused until
  a run moves it). Migration `sql-0004-held-tenants` (risk R0: a function, a column grant and a
  policy), applied after the install executor's list (it binds the table when it is created) and
  before the control role's reads, which stay last.
  - *The refresh* (`zn_server::holds`): every `ZN_HOLDS_REFRESH_MS` (5,000 ms, 1,000 to 600,000,
    `ZN-H504`), jittered by a fifth either way so instances do not refresh together, the listing
    read page by page on the request pool's point reader (its statement timeout applies) within a
    deadline of the interval (a refresh never overlaps the next), and the view swapped whole with
    `AppState::replace_holds`; the HTTP admission layer and the job worker read the same view through
    `tenant_admission`, so both see it at once. A tenant still listed keeps its earlier hold (the
    code and message of an install run in the same process, when a start that migrated made it);
    new holds are logged as errors, admitted tenants as info. A start that does not migrate reads
    the holds the same way (one statement instead of one tenant transaction per tenant without a
    finished run). The start keeps only tenants of the control list, since it counts held tenants
    against that list (`ZN-H439` when every tenant is held); a refresh reads no list, so it keeps a
    hold row whose tenant left the control list: such a tenant has no host and is never asked for,
    and shows only in `zn_tenants_held` and one log line. Filtering it would cost a control read per
    refresh for no change in what is admitted.
  - *Round trips* (rule 17): one statement in one round trip per refresh while fewer than 10,000
    tenants are held, one more per further 10,000 (a full page asks once more, so exactly 10,000
    send two); measured exactly (`zn_testkit::Budget`) with 3, 500, exactly 10,000 and 10,001 held
    tenants. At 5 s that is 0.2 statements a second per process, whatever the number of tenants.
  - *Failure* (rule 19: a held tenant is refused): a failed or late refresh (`ZN-H505`, logged with
    the database error) keeps the last view, so an error never admits a held tenant, and is counted.
    When the last refresh failed and the view is older than 12 refresh intervals
    (`zn_server::holds::STALE_INTERVALS`, a minute at the default; derived from the interval so a
    slower refresh tolerates a longer gap), the view is stale: an error is logged once and
    `/health/ready` answers `503 ZN-H420` until a refresh succeeds, so the orchestrator takes the
    process out of rotation instead of serving on an old view. Age, not a count of failures: a
    reader lane saturated for a few seconds, which every instance may see at once, must not take
    them all out of rotation together, while a view a minute old is out of rotation whatever the
    failures were. Requests that still reach it are admitted against the last view rather than all
    refused: the refresh fails mostly when the database does not answer, and then those requests
    fail on their own; refusing every tenant of a process for a failed side read would turn a hiccup
    into an outage. A refreshed view counts no tenants (that would read every tenant), so it never
    judges "every tenant held": only a start refuses for that (`ZN-H439`); a serving process answers
    each held tenant `ZN-H426`.
    The job worker fails closed instead (review 2026-12-19): while the held view is stale it runs
    framework work only, for every tenant, as it does on a stale suspended view. A job has no caller
    whose request fails on its own, so module work for a tenant held since would run unseen; the
    framework's own work (sweeps, the change log) runs on. Proven in `tests/jobs.rs`.
  - *An older binary beside a newer schema* (section 5 "Release N works against schema N-1 and
    N"): the start's across role check refuses any `SECURITY DEFINER` outside the binary's
    `ddl::DEFINERS` (`ZN-H497`), so release N-1 would refuse a schema where release N added a
    definer, and a rolling deploy or a rollback could not start. The check tolerates such a function
    only when the schema is newer than the binary (`zn_migration` holds framework ids the binary does
    not know, read by the start's schema check, `SchemaVersion::newer`) and the function is owned by
    the across role, in the current schema, with the fixed search path: every other problem still
    refuses first, and the function is logged as a warning (`AcrossRole::Newer`). Such a function is
    one the newer release's planner created and its own start checks; the older binary never calls
    it. A definer owned by anyone else, in another schema or with another search path is refused as
    before, newer schema or not. The release that brings this tolerance cannot extend it to binaries
    older than itself; none was deployed.
  - *Rejected:* one statement per tenant through row-level security (O(tenants) per refresh);
    reading the holds on the owner connection (the serving process holds none since section 5
    "Migrations run outside server startup"); a signal or a notification from `zn migrate` (a
    process that misses it serves the old view forever, and a `LISTEN` connection is one more lane;
    a timer bounds the lag whatever happens); refusing every tenant when the view is stale (above);
    returning the hold's code number (a wider rule 8 for nothing admission uses); staleness after a
    fixed count of failures (it ignores the interval and fires on a brief saturation everywhere at
    once).
  - *Measured* (rule 20): `zn_holds_refreshes_total{result="ok"|"failed"}`,
    `zn_holds_refresh_failing` (failures since the last success) and `zn_holds_age_seconds` (since
    the last read) beside `zn_tenants_held`, read from `AppState::hold_stats`.
  - *Tests:* `crates/zn-sql/tests/across.rs` (tenant ids only, keyset pages, the maximum page and the
    next in one statement each, no sequential scan, no code or message column, the application role
    sees only its own hold row directly, another role is refused, the catalog holds exactly the
    reviewed definers), `crates/zn-server/tests/holds.rs` (a hold written while serving refuses the
    tenant after one refresh without a restart, a released hold still refuses, the hold gone admits
    it again, one statement per refresh; a failing refresh keeps the holds, a young view stays ready
    and an old one answers `503` until a success; the background loop picks a hold up; exactly 10,000
    and 10,001 held in two statements, every tenant back; the upgrade from the real lists of
    `migrate::lists` without `sql-0004-held-tenants`, with a hold in place, applies exactly it and a
    second run nothing), `crates/zn-server/tests/startup.rs` (the across role check with the fourth
    function in place; an older binary against a newer release's definer: refused while the schema
    is not newer, tolerated once it is, refused again with another search path).
- **Suspended tenants listed while serving (srvp1, 2026-12-18; P1 of the whole-system review of
  2026-12-18; CLAUDE.md rules 9, 17, 18, 19).** `tenant_admission`, the one check every channel calls,
  refused only held tenants. Suspension was checked elsewhere: an inactive host reads as unknown in
  host resolution, and the job worker asked the control table itself (`suspended_among`, one more
  statement per due page). The next channel that relies on admission alone (the CLI, MCP, realtime)
  would have admitted a suspended tenant. Admission now refuses a suspended tenant too
  (`Refused::Suspended`, `ZN-H510`), checked before the hold so a tenant both suspended and held still
  answers like a missing one.
  - *The view* (`zn_server::suspended`): the ids of every suspended tenant, a `HashSet` in a swappable
    cell of `AppState` like the holds, read on the control connection by
    `Control::suspended_tenants(after, limit)`, a keyset page by id of `status = 'suspended'`, at most
    10,000 a call (`MAX_SUSPENDED_LIMIT`, `ZN-S390` outside), through the partial index
    `zn_tenant__suspended__ix ON zn_tenant (id) WHERE status = 'suspended'` (control migration
    `server-0004-suspended-index`, risk R0, built concurrently, appended after the control role's
    reads). A read costs the suspended tenants, never every tenant (rule 18). The page's condition is
    the index's filter written as a constant, so the planner uses it; the status check constraint
    allows `active` and `suspended` only, and a third status would have to join both the constraint
    and this read.
  - *The refresh*: read at start before the job worker and the listener (a failure refuses the
    start, `ZN-H512`: nothing is served on an unknown view), then every `ZN_SUSPENDED_REFRESH_MS`
    (2,000 ms, 100 to 600,000, `ZN-H511`), jittered by a fifth. Each read, the start's and every
    refresh's, has its own deadline, `ZN_SUSPENDED_READ_MS` (5,000 ms, 100 to 600,000, `ZN-H514`;
    rev82, 2026-12-18): the interval was the deadline before, which cut a read of many pages at a short
    interval and tied two unrelated knobs. The worst-case lag of a suspension is the longest pause
    (1.2 x the interval) plus the read deadline, 2.4 s + 5 s = 7.4 s at the defaults; a read that
    answers in milliseconds, as one page does, keeps it near the pause. The deadline must stay below
    10.8 x the refresh (`ZN-H514` at start; rev82 recheck): a failed read ages the view by the
    longest pause plus the read, and past 12 intervals the view is stale, so a longer deadline would
    let one slow read take readiness down and stop every tenant's module jobs instead of twelve
    failures in a row (the default 5,000 ms needs a refresh of 463 ms or more). 2 s matches the host change
    log, so the `404` of host resolution and admission's refusal reach a process within about the same
    bound. A failure (`ZN-H512`, logged) keeps the last view, never admitting a suspended tenant on an
    error; the same staleness rule as the holds (the last refresh failed and the view is older than 12
    intervals) takes readiness down until a read succeeds, and the job worker runs framework work only,
    for every tenant, while the view is stale (rev82: it fails closed, since a tenant suspended after
    the last good read would otherwise run its module schedules).
  - *Measured at scale* (lead, 2026-12-19, re-measured after review; rev82 had guessed a many-page read
    could miss its deadline): on Postgres 18 with 1,000,000 tenants of which 100,000 suspended, a refresh
    reads pages of `MAX_SUSPENDED_LIMIT` (10,000) ids, so it sends ceil(suspended / 10,000) + 1 statements:
    11 here (ten full pages and an empty one). Each page is an index-only scan of the partial index (30
    buffers, no heap fetch): about 1 ms warm, 2.3 ms for the first page or under `EXPLAIN ANALYZE`, 10 to
    12.5 ms for all eleven in the database. A client reading every id over TCP took 27 to 34 ms (65 ms in
    an earlier run on a loaded machine); that figure already includes the database time. At the worst
    figure, 65 ms, the 5 s read deadline has about 75 times the room. The read is linear in the suspended
    count (pages of equal cost by the same index range), so it fits the deadline up to about 7 million
    suspended tenants (101 statements and about 650 ms at a million). A resume-from-the-last-page refresh
    or a change log is planned once suspended tenants pass a million, while the read is still under a
    seventh of its deadline.
  - *The CLI reads it too* (rev82, 2026-12-18): `AppState::new` and `with_logic` start with an empty
    view, so a tool building the state would admit a suspended tenant. `zn tenant create` and `zn
    tenant token` run `suspended::start` on the state they build (one statement per command, refused
    with `ZN-H512` on a failure), and `Local`'s doc says it refuses what the caller's view holds.
    Chosen over a default view that refuses every tenant until read: that costs the same one statement
    wherever a state serves, but every in-process tool and test building a state would have to read it
    before its first call, a wider change for no fewer statements. The CLI's host lookup already
    finds active tenants only; the view closes the window between that lookup and the admission check
    and keeps one rule for every caller.
  - *A cached host spends no allowance:* a suspended tenant whose host is still in the host cache
    answers `404` from admission without the host lookup, so it does not spend the unknown-host
    allowance (`ZN_UNKNOWN_HOSTS_PER_MINUTE`) until the next host change refresh (about 2 s) drops the
    host, after which it is an unknown host like any other. Accepted: the window is one refresh, the
    answer costs no statement, and the allowance guards the database lookups, which this path never
    sends.
  - *Round trips* (rule 17): no statement per request or per job page (two lookups in memory); one
    statement per refresh while fewer than 10,000 tenants are suspended (a full page asks once more),
    0.5 a second per process at the default, whatever the number of tenants. The job worker's due
    listing drops `suspended_among`: one statement per poll with due tenants instead of two
    (`crates/zn-server/tests/jobs.rs`). Its freshness moves from exact at the poll to one refresh
    (2 s), the bound HTTP already had through the host change log.
  - *The answer* (rule 19): an HTTP caller gets exactly what a host nobody serves gets, `404 ZN-H404`
    with the same body (`tenant::unknown_host_error`, shared), before sign-in and without a statement
    either way, so suspension is never told apart from absence. The job worker runs framework work
    only for the tenant; `ZN-H510` and the tenant id reach the log and an operator's channel only.
  - *Rejected:* reading suspension through the host cache and its change log (it is keyed by host,
    a tenant without a host records no change, and the job worker serves such tenants); a read per
    request or per due page (rule 17); a read of every tenant per refresh without the index (O(tenants)
    every 2 s per process); folding the read into the holds' refresh (another connection, another
    interval, and a failure of one would hold back the other).
  - *Measured* (rule 20): `zn_tenants_suspended`, `zn_suspended_refreshes_total{result="ok"|"failed"}`,
    `zn_suspended_refresh_failing` and `zn_suspended_age_seconds`, read from `AppState::suspended_stats`.
  - *Tests:* `crates/zn-server/tests/suspended.rs` (the start and each refresh one statement; a tenant
    suspended while its host is cached answers on a record route exactly what an unknown host answers
    after one refresh, and is served after the refresh that sees it active; a failing refresh keeps
    the view, a stale view is not ready until a success; 10,000 suspended in two statements and
    10,001 in two; the background loop; the index migration once; a start that cannot read is
    refused, `ZN-H512`), `crates/zn-server/tests/role_runs.rs` and `jobs.rs` (a suspended tenant runs
    its sweep but no module schedule, one statement per poll; a stale view runs framework work only
    for every tenant),
    `crates/zn-sql/tests/control.rs` (keyset pages, the active tenant left out, the limits, the
    application role refused).
- **Three connections, three roles:** the owner (`ZN_ADMIN_DATABASE_URL`) only runs framework
  migrations and module installs, in `zn migrate` (a serving process holds none unless it migrates at
  start, `ZN_MIGRATE_ON_START=on`, and then drops it before serving; section 5); the control role (`ZN_CONTROL_DATABASE_URL`, `ZN_CONTROL_ROLE`, `zn_control` by
  default) holds the control tables and serves host lookups, tenant management, readiness and the
  start's schema check (reading the ledger, the releases, the flags and the finished runs); the
  application role serves requests. The server refuses to start (`ZN-H434`) when the application role
  holds any privilege on a control table or the tenant id sequence, directly, through a column grant or
  through a role it can switch to. Reason: least privilege; a request path never runs as the owner, and a
  stray grant cannot silently expose the tenant list.
- **The request pool must be filtered by row-level security:** at startup the server reads the pool's
  `current_user` with its `rolsuper` / `rolbypassrls` and `session_user`, and refuses to start (`ZN-H435`)
  when the pool connects as another role than `ZN_APP_ROLE`, as a superuser or `BYPASSRLS` role, or
  logged in as one role and switched to another. Reason: a superuser or owner URL would run every
  request with RLS silently bypassed, and a superuser login that switched roles could switch back.
  Also refused (2026-11-22): an application role that owns the database or any table outside the
  system schemas, or is a member (`pg_has_role ... 'MEMBER'`, whatever its `INHERIT` and `SET`
  options) of a superuser, a `BYPASSRLS` role or such an owner (`zn_sql::PoolRole::escalation`).
  Reason: a `SET ROLE` at run time, or an owner's `ALTER TABLE ... NO FORCE ROW LEVEL SECURITY`,
  would escape row-level security as surely as a superuser URL. Since the review of #130 a schema's
  owner counts as well (`pg_namespace.nspowner`, outside the system schemas), itself or through a
  membership: measured, an application role owning a schema with its own `CREATE` revoked passed the
  `CREATE` check, then dropped the owner's table there, granted itself `CREATE` again and made the table
  anew as its own. One more `EXISTS` in the same subquery, no statement added; live in zn-server
  `tests/startup.rs` for the role and for a member role.
- **Readiness is cheap; the deep check runs in the background.** `/health/ready` is two pings (one reader
  and the control connection), shared by every probe (srvp1, 2026-12-18; P1 of the whole-system review of
  2026-12-18): the verdict of the last pair serves every probe for `ZN_READY_CACHE_MS` (1,000 ms, 100 to
  60,000, `ZN-H513`), and probes arriving while a pair is out wait for it (single flight, an async lock),
  so a probe flood sends at most one pair per interval. A failed verdict is shared and cached like a good
  one. The pair's deadline is `ZN_READY_PING_MS` (by default the point statement timeout plus 1,000 ms;
  100 to 600,000, `ZN-H515`), so a hung connection holds the probes at most that long and a burst shares
  one failed pair (unit tests in `health.rs` count the pings of a failing and of a hung pair, and take a
  pair slower than the interval within its deadline as ready), never queueing tenants' host lookups behind it on
  the one control client (rules 17 and 18; `crates/zn-server/tests/roundtrips.rs` counts eight concurrent
  probes as one pair, a probe within the interval as none and the first after it as a pair). The in-memory
  checks (an unsafe pool, a stale view of the holds or of the suspended tenants) are read by every probe,
  so they show at once. The answers are generic, since a probe needs no sign-in: `{"status": "ready"}`,
  `{"status": "degraded"}` (partition headroom, section 7.7), or `503` with
  `{"code": "ZN-H420", "message": "not ready"}`; why (a database error, a stale view, the headroom and the
  `zn maintain` that fixes it) goes to the log only. The readiness check no longer judges "every tenant
  held": both start paths refuse it (`ZN-H439`) and a refresh counts no tenants, so the branch was dead,
  and its answer told any caller how many tenants a process serves. *The deadline* (review 2026-12-19,
  replacing rev82's "the interval is the timeout, no second knob"): the pool's ping takes no lane permit and
  rides a reader connection behind point reads, each allowed `ZN_DB_POINT_STATEMENT_TIMEOUT_MS` (2 s), so a
  1 s timeout failed the probe whenever one allowed read was slow, and under load shared by every instance
  they all left rotation together: an outage made by the check itself. rev82's worry, a verdict stale on
  arrival, does not hold: the verdict is stamped when the pair ends and serves the interval after that. The
  cost is that an orchestrator's probe timeout must be above the deadline (3 s at the defaults;
  `docs/guide/operations.md`). Measured: `zn_ready_probes_total` and
  `zn_ready_pings_total` (`AppState::ready_stats`). While a start that does not migrate waits for `zn migrate` it answers
  `503 ZN-H495` (`ZN-H502` while the schema version cannot be read) with no database work at all, the
  background check on its own backoff (section 5 "Migrations run outside server startup"). A background probe checks every 60 s that no idle pooled connection carries a
  session tenant (`ZN-S325`); if one ever does, the process reports not ready (`ZN-H420`) for good and
  must be restarted. Reason: a probe flood must not churn the writer pool, while a leaked tenant setting
  must never be served.
- **Tenant resolution:** the request target's authority (HTTP/2 `:authority`, absolute-form targets),
  else the `Host` header, lowercased, without port and without a trailing dot, is looked up in
  `zn_tenant_host` through an in-process cache with a short TTL. Hosts are ASCII only: an
  internationalised name is served in its A-label (`xn--`) form, and a Unicode host is **404**.
  An unknown host is **404** and never falls back to a default tenant. Self-host installs have one
  tenant and one host. Reason: one canonical spelling per host, so the cache and the table agree.
- **Host lookups** (SEC-1, SV-11; 2026-12-15, review fixes 2026-12-16): the host cache (`zn-server`
  `tenant/cache.rs`) is 64 shards, each one lock over a CLOCK map of known hosts
  (`ZN_TENANT_CACHE_KNOWN`, 100,000 in all, 1,000 to 10,000,000, the configured TTL) and one of
  unknown hosts (`ZN_TENANT_CACHE_UNKNOWN`, 10,000, 1,000 to 1,000,000, at most 5 s), each shard
  holding its share rounded up, keyed by a per-process SipHash so nobody aims hosts at one shard. A
  hit is one uncontended lock and no allocation (the host is borrowed from the request when it is
  already lowercase). A full kind evicts one entry by the CLOCK rule: the first the hand finds
  expired or unused since it last passed, not strictly an expired one first (that would scan the
  whole map under the lock); never the whole map, and a flood of unknown hosts never evicts a known
  one. A host is looked up once for all concurrent requests (single flight): the requests queued
  behind a lookup, and only those, take its answer, success or failure, so N requests send one
  statement even while the control connection fails, with or without a token (review rev16b; a
  cancelled or refused lookup leaves no answer, and the next in line looks up itself). Answers are
  numbered per host slot: a request notes the count when it takes its share and accepts only a later
  answer, and the count is read and raised under the map's lock, so a request that comes after an
  answer looks up again even while overlapping arrivals keep the slot alive; otherwise a failure, or
  an answer under a zero TTL, would be served with no TTL at all (review rev16c). A host never
  known, or evicted since, is looked up only after the client's network took a token from its bucket
  (`tenant/lookups.rs`): `ZN_UNKNOWN_HOSTS_PER_MINUTE` (60, 1 to 60,000) refilled evenly over a
  minute, per IPv4 address and IPv6 /64, 16 times that per /24 and /48, 4 times per /56 (the sign-in
  limiter's levels), one shared network for requests without an address (in-process callers). A
  lookup that finds a tenant gives its token back, so only unknown hosts spend the allowance; a
  refusal takes no token. Without a token the answer is `429 ZN-H428` with `Retry-After` (at least 1
  s), before any statement: N random hosts send at most the allowance of control statements
  (`tests/hosts.rs` counts them with the meter). Known hosts past the TTL stay as stale entries
  (they count against `ZN_TENANT_CACHE_KNOWN` and the CLOCK hand takes them as soon as it reaches
  them) and are refreshed without a token: the review found that behind a proxy, or on a shared /24
  or /48, one client sending one random host a second empties the shared bucket, and every tenant
  would then get `429` within one TTL of its last refresh. A stale refresh is bounded by the single
  flight (one lookup per host at a time whatever its outcome, one per TTL when it succeeds) and by
  the known hosts kept, so it needs no allowance; `tests/hosts.rs` proves a drained network still
  gets `200` for a stale known host with one control statement. A refresh that fails answers the
  database error (`ApiError::db`, not cached) and the host stays stale, never served from the stale
  entry: the TTL is the documented bound on how long a removed host or a suspended tenant keeps
  resolving while the host change log cannot be read ("Host changes" below), and serving stale on error would stretch it without a bound or need one more setting;
  the control connection shares the database server with the request pool, so a control outage that
  serving stale would bridge stops the requests anyway. The next refresh of that host takes no token
  either. A refresh that finds no tenant moves the host to the unknown ones, after which it needs a
  token like any other. The start warms the known hosts (`tenant::warm`, before the listener binds):
  keyset pages of 1,000 (`Control::active_hosts`, by host, the primary key) until the hosts run out,
  the hosts added reach `ZN_TENANT_CACHE_KNOWN` (a host whose shard is full is skipped, never
  evicting one, so the count is exact; the skipped hosts are counted and logged) or
  `ZN_TENANT_CACHE_WARM_MS` passes (5,000, 0 to 600,000, 0: no warm-up; `tokio::time:: timeout_at`
  over each page, so the bound holds even for a page in flight). Then the listener binds: the pages
  read stay, the stop (deadline or failure) is logged with the pages, the hosts loaded and the hosts
  skipped, and the other hosts resolve on first use; nothing continues in the background. So a
  restart under a flood does not make every tenant's first request spend a shared allowance. Start
  budget: at most `ZN_TENANT_CACHE_WARM_MS` and ceil(hosts / 1,000) statements (one more when the
  last page is full; about 100 at the default bound). Past the bound the first hosts by name are
  warmed. The buckets are bounded (`ZN_UNKNOWN_HOSTS_NETWORKS`, 65,536, 1,024 to 4,194,304); a new
  network in a full map evicts one bucket by the CLOCK rule: the first the hand finds either full
  again (nobody took from it for a whole period) or unused since the hand last passed it, so a
  bucket in use, an attack in progress among them, is spared once per turn. Not strictly a full
  bucket first: that would scan every bucket per eviction under the lock. `MISS_TTL` (5 s, never
  above the TTL) stays fixed: it is a freshness bound, not a protection limit (shorter only means
  more lookups, which the allowance already bounds; longer delays a newly added host for a client
  that met it unknown). Chosen over answering `404` when limited: a `404` would tell a real client
  that its existing site is not served, while `429` is the same for every uncached host, known or
  unknown, so it reveals only the cache's state, never which hosts exist (the limited answer is
  faster than a lookup, but it is given whatever the host). Trade-off: behind a proxy that does not
  pass the client address every client shares the proxy's buckets, so one client spending them makes
  the first lookup of a host never seen since start wait for the refill (cached, stale and warmed
  hosts still serve); the trusted-proxy client address (section 8) removes it. Not covered: a flood
  of unknown hosts from many networks at once still reaches the one control connection at up to the
  allowance per network; its own bounds (`Limits::CONTROL`) and the listener caps (SEC-3) bound it.
  Std only: a lock-free snapshot (`arc-swap`) would be a new dependency for a hit that is already
  one uncontended lock (rule 15). Counters: `HostStats` (`zn_tenants_known`, all hosts cached as
  before, `zn_tenants_unknown`, `zn_tenants_host_lookups_total` by result,
  `zn_tenants_host_refreshes_total`, `zn_tenants_host_evictions_total` by kind,
  `zn_tenants_host_networks`).
- **Host changes (lead, 2026-12-18; P1 of the measured review of 2026-12-18; CLAUDE.md rules 8, 17,
  18, 19).** The TTL above was the only bound on how long a suspended tenant or a removed host kept
  resolving: suspends and host edits happen in another process (the operator's SQL, `zn tenant`, an
  older binary) and `TenantCache::expire` had no caller. Now the control tables record their own
  changes and every serving process reads them on a short interval.
  - *The log* (`zn_sql::control::changes`, migration `server-0003-tenant-changes`, before the control
    role's reads, which stay last): a control table `zn_tenant_change (txid int8, host text,
    at timestamptz)`, primary key `(txid, host)`, an index on `at`, and an index on
    `zn_tenant_host (tenant_id)` (built concurrently; the trigger reads a tenant's hosts on a status
    change and a deleted tenant's cascade finds them by it; the foreign key had none), granted to the control role like
    the other control tables and to nobody else (the start's isolation check counts it). Written by
    row triggers through one trigger function `zn_tenant_changed()` (plpgsql, invoker, the fixed
    search path, the tables named through `TG_TABLE_SCHEMA`, `EXECUTE` granted to nobody: Postgres
    checks no privilege when a trigger fires it): on `zn_tenant` a status change records every host of
    the tenant (a rename records nothing), on `zn_tenant_host` an added, removed or changed row records
    its host before and after; a deleted tenant's hosts go by the cascade and record themselves. The
    writer's transaction id is `pg_current_xact_id()` as `int8`. Triggers, not the writers: the
    operator edits the control tables by hand today (no suspend command exists), an older binary
    writes hosts, and a cascade writes none of its own; a trigger sees all of them. `TRUNCATE` fires no
    row trigger and is not covered (the TTL still bounds it); nor are writes made with
    `session_replication_role = replica` (triggers do not fire) or loaded by `pg_restore` (the data
    is loaded with triggers off), which the TTL bounds the same way. The triggers only insert.
    *Retention* runs in the reader's statement instead (review of #66: a trigger that deleted old rows
    made two overlapping writers wait for each other's deleted rows, and could deadlock them): the
    first page of every read deletes, in the same statement (a data-modifying `WITH`, so no extra
    round trip), at most `PRUNE_PAGE` (1,000) rows recorded more than `CHANGES_KEPT_SECONDS` ago
    (7,200: twice the longest TTL, `ZN_TENANT_CACHE_SECONDS` at most 3,600, a unit test ties the two,
    so a process that could not read the log for longer has refreshed every host it cached before
    the change through its TTL anyway), oldest first through the index on `at`, by `ctid`, `FOR UPDATE
    SKIP LOCKED`: a row another session holds is passed, never waited for, and no writer ever waits on
    retention (tested: two overlapping writers that refuse any lock wait, with old rows present, and
    a read while both are open). 1,000 a refresh of every process (every 2 s) is 30,000 a minute per
    process, far beyond what operators write; a later page deletes nothing. Not a setting: it bounds
    the work of one statement, never an answer. `at` is the writer's transaction start (`now()`), so a
    writer's session open longer than the retention can have its rows deleted before a refresh reads
    them; the TTL bounds that case too. New DDL for it:
    `Returns::Trigger` (no arguments, plpgsql, volatile, invoker, nobody executes it; `ZN-S391`
    otherwise) and `DdlOp::Trigger` (`CREATE OR REPLACE TRIGGER ... AFTER ... FOR EACH ROW`, built only
    by `Trigger::after_row` over a trigger function and at least one event; `SHARE ROW EXCLUSIVE` on
    its table for the moment it is created; idempotent, so the migrator runs it again on a retry).
    Risk R0: a new table, a new function and two triggers on small control tables, expand only; a
    binary of the release before runs beside it (its schema check reads the ledger as newer, its start
    checks pass, and its host writes are recorded by the triggers; tested).
  - *Exact under any commit order:* a sequence or a time stamp would skip a transaction that took its
    number first and committed after a later one was read. A read is instead after a mark, the
    `pg_snapshot` of the previous read: one statement returns its own snapshot and the rows whose
    transaction is not visible in the previous one (`pg_visible_in_snapshot`), keyset by `(txid,
    host)` from the previous snapshot's `xmin` (the primary key's range). A transaction still running
    at one read is in that snapshot's in-progress list and read by the first read after it commits,
    never twice; a long transaction elsewhere never holds the reads back (only its own rows wait for
    its commit). Its cost: the keyset starts at the previous snapshot's `xmin`, which a long
    transaction anywhere in the cluster holds back, so while one runs every refresh walks the primary
    key from its `xmin` and skips the rows the mark already saw: O(changes since that transaction
    began), at most the rows kept (the retention bounds it, operator actions, a few thousand at most),
    never O(tenants). Later pages of one read pass the first page's snapshot as an upper bound, so they
    read exactly what it saw. 1,000 hosts a page (`tenant::changes::PAGE`; at most 10,000 a call,
    `ZN-S390`): one statement while fewer changed in an interval, a full page asks again. Where a read
    stands (the first page's mark and the last change read) is kept after every page, so a read with
    more pages than fit in one deadline, or one that failed part way, goes on from its last page at
    the next refresh instead of starting again at page 1 (review of #66); the mark moves only when a
    read ends, and a change committed meanwhile is read by the read after it (tested).
  - *The refresh* (`zn_server::tenant::changes`): the first mark is read at start before the cache is
    warmed (so a change committed while it warms is read by the first refresh), then every
    `ZN_TENANT_REFRESH_MS` (2,000 ms, 100 to 600,000, `ZN-H506`, jittered by a fifth either way) the
    changes are read on the control connection within a deadline of the interval, and only the hosts
    named are expired (`TenantCache::expire_hosts`): a known host is marked stale (its next request
    refreshes it without spending the network's allowance), an unknown one is forgotten (a tenant made
    active again or a host just added is looked up at once). Nothing changed: one indexed statement,
    nothing expired, never O(tenants) and nothing per request. With a zero TTL nothing is cached, so
    nothing is read and no loop runs. Separate from the holds' refresh: another connection (the
    control role's, not the request pool's), another failure rule (no readiness change) and another
    natural interval, so a loop of its own with its own setting. The answer to a suspended tenant is
    the one it always got, `404 ZN-H404` (an inactive host reads as unknown).
  - *A lookup in flight across an expiry:* the lookup may have read the control tables before the
    change committed. The cache keeps an epoch raised before every batch of expirations; a lookup
    reads it before it is sent and its answer is stored under the shard lock checking it: when it
    moved, a tenant is stored stale and an unknown host not at all, so no answer older than a change
    the log named is kept fresh (the request itself is served the answer, as any request concurrent
    with the change may be).
  - *Failure:* a failed or late read (`ZN-H507`, logged) keeps the cache and the mark, so the next
    refresh reads the same changes again; the TTL stays the bound while the log cannot be read. A
    failed start read leaves no mark: the first refresh that works reads one and marks every cached
    host stale once (O(hosts cached), once), since nothing cached before can be checked against it.
    No readiness change: a stale cache serves for at most the TTL, which the operator chose.
  - Budget (rule 17): one statement per refresh while at most a page changed, retention included;
    one more per further page; nothing sent with the cache off. Counters (`HostStats`):
    `zn_tenants_host_change_reads_total{result}`, `zn_tenants_host_change_failing`,
    `zn_tenants_host_changed_total`, `zn_tenants_host_changes_pruned_total`. Tests:
    `crates/zn-server/tests/tenant_changes.rs` (a suspend refused and a resume served after one
    refresh, a removed and a moved host, a failing refresh serving from the cache, one statement per
    refresh also with nothing changed and two from a full page, a read going on across refreshes, the
    refresh with no mark expiring every cached host in one statement, the background loop, the
    upgrade from the real lists with the control role's host insert and status update recorded, the
    cache off), `crates/zn-sql/tests/host_changes.rs` (every trigger case, a transaction committing
    after a later one read once, pages bounded by the first snapshot, the retention bounded per read
    and passing locked rows, overlapping writers neither waiting nor deadlocking, the key walk, the
    isolation check).
- **Tenant-scoped framework tables** (`zn_credential`, `zn_session`, later `zn_audit` and others) follow
  the module rules: `tenant_id` leads every key, composite foreign keys, FORCE RLS, app-role grants.
- **The caller** is a `zn_auth::Principal { tenant, user, roles, company, companies, tz }`, `tz` a
  `String` holding the IANA zone and already `UTC` when the declaration has none or the value is null or
  unknown (the field is added with the principal reader; changed 2026-11-22 for the logic params of
  section 2.1). Every channel
  (HTTP, MCP, chat, jobs) builds one before touching data, and every read or write goes through
  `zn_engine::compile::Compiler::scope` with the principal's role set and the `Ctx` built from it.
  Nothing else may construct a `Ctx` for a caller. A principal always has a user; `Ctx.user` is
  `Option<i64>` because a run as a role (a schedule) has none, and then `$ctx user` matches nothing
  (filter semantics in section 4). `Ctx` is sealed: its fields are private to zn-engine, read through
  accessors, and it has exactly three constructors, each failing closed:
  `Ctx::for_user(tenant, user, company, companies, today, utc_offset_minutes)` (the server's caller,
  from the principal; `None` when `company` is not in `companies`, which also refuses an empty list),
  `Ctx::role_run(tenant, today)` (zn-jobs; no user and no current company, every company of the tenant
  never read or listed, `today` and the offset in UTC; section 2.3 "Role runs in every company"; it
  took the companies, the lowest as the current one, until 2026-12-19), and, planned with D3 (section 2.3 "External calls in a business flow", *Who it runs as*),
  `Ctx::role_run_for(tenant, for_user, today)` for `zn.call_as`: no user and no current company
  (`Ctx::company()` is `Option<i64>`, `None` here and for `role_run`; a condition on `$ctx user` or `$ctx
  company` follows the null-user rule, polarity-aware: false when allowing, true under an odd number
  of `not`s, matching in a denying filter), `$ctx companies` always the membership
  `EXISTS` on `for_user`'s company links, refused at compile time when the registry has no principal
  (`ZN-J723`), never an empty array. A server caller whose `Ctx` cannot be built is not signed in
  (`ZN-H401`, logged). Reason: a stand-in or stray company would let `!=` and `not_in` on `$ctx company`
  reach other companies' rows, as a stand-in user would on `$ctx user`; a struct literal could skip either
  check.
- **Users and roles are business data in module `base`** (`base:user`, `base:role`, user-role links).
  `zn_auth::PrincipalSource` is the seam: given (tenant, user id) it returns the role ids, companies,
  current company and time zone. The server implements it from the principal declaration below, never from
  `base` itself (changed 2026-11-22: "base implements it" would have the framework import a module,
  CLAUDE.md rule 5); until a module declares one the server uses `NoUsers`.
- **The principal declaration** (contract, 2026-11-22). Exactly one installed module declares
  `principal: { model, login, active, roles, company, companies }` (`ZN-E181` for a second one),
  naming a model of its own (`ZN-E182`) and fields it declares on it itself (`ZN-E183`): `login` a
  required, non-secret `string` or `email` field with a unique constraint on it alone; `active` a
  `bool`; `roles` a path `<ref_many field>.<key field>` to a role model of the same module, whose key is
  a required, readonly `string` with a unique constraint on it alone holding role ids (`sales:manager`), which
  displays the key or a text field and defaults every other required field; `company` a `ref`;
  `companies` a `ref_many` to the model of `company`; optional `tz` a non-secret `string` field with the
  user's IANA time zone. `Registry::principal()` returns it resolved (with the role model); no
  declaration means nobody signs in.
- **The principal reader** (a `PrincipalSource` the server builds from the registry): for (tenant,
  user) it is a trusted framework read through the `zn-sql` query model, tenant-scoped by row-level
  security (the `Db` scoped read as the application role), never `Compiler::scope` and without record
  rules, so a user who may not read users still signs in. It reads (1) the user row by id: `active` and
  `company`; (2) the key of every role-model row that is a target of the user's `roles` links; (3) the
  targets of the user's `companies` links, and (4) the declared `tz` field when there is one. It answers
  `None` when the row is missing or `active` is not `true` (null is not true). `companies` is the links
  only; `company` is the field's value when it is one of them, else the lowest linked id; no links is
  `None` (a user works in some company). Reason: `company` is a preference the user may switch, so it
  must never widen what `$ctx companies` grants. Roles
  are the key values; a key no installed module declares grants nothing (`Registry::role_set` skips
  unknown ids). Tables, columns and link tables come from the registry (`Model::table`,
  `Field::column`, `Storage::Link`).
- **Sign-in and the credential link:** the login is normalised (`normalize_login`) and looked up in
  `zn_credential` by (tenant, login); its `user` is the id of the principal record; after the password
  verifies, `PrincipalSource::load` must answer, else `ZN-A501` (a session whose principal no longer
  loads is `ZN-A502`). `zn_credential` has no foreign key to the module's table (framework migrations
  run before any module exists), so the write path keeps the two in step in the same transaction:
  creating a principal record creates no credential (it has no password yet); an update that changes
  the login of a record that has a credential sets the credential's login to the normalised value
  (`ZN-A517` and a rollback when another credential holds it); deleting a principal record deletes its
  credential (sessions and failure rows cascade); `active = false` keeps the credential and ends every
  session at its next request. Setting a password takes the login from the principal record and
  creates the credential, answering `ZN-A517` when the normalised login is taken. Module `base` stores
  logins in the normalised form (below, "Logins in the sign-in form"), so its unique constraint already
  refuses two logins differing only in case when they are written; a principal model that does not is
  still safe, since only one of them can hold a credential.
- **Principal cache** (2026-11-25, CLAUDE.md rule 17): `zn_auth::Auth` keeps, per (tenant, session
  token hash), the session row and the principal it read, and answers a request from memory (no round
  trip) until the earlier of `AuthConfig::principal_cache_ttl` (10 s by default, at most 60 s, zero
  turns it off) after that read and the session's own expiry; a session due a touch of `last_seen`
  sends the touch alone and keeps its entry (SV-2, below). A session is touched once `touch_percent`
  (`ZN_AUTH_TOUCH_PERCENT`, 10 by default, 1 to 50) of its idle window has passed since the last write (owner question 20; 48 minutes at the 8-hour
  default, audit 4.8 and audit2 C4): a read inside it writes nothing, cached or not, and idle expiry is
  exact to within that share. **Shards and bounds** (2026-12-12, audit2 C1 and C3): one shard per
  tenant behind its own lock, so a forget, prune or eviction of one tenant never holds up another's
  reads; `forget_tenant` empties one shard (the entries are freed after its lock), `forget_user` scans
  one. The generation is a global clock read before the database read, and every forget stamps only its
  own shard, so a forget in one tenant never discards another tenant's put; an empty shard is removed by
  a prune a minute after its last forget, behind a watermark that still refuses puts begun before it;
  a prune never removes a shard a put or forget is holding (its reference count is checked under the
  map's write lock, where no new reference can be taken), so that caller's stamp and counted entry never
  land on a shard the map no longer reaches (rev61). Each shard orders its keys by last use, so the
  least recently used entry is found in logarithmic time under the tenant's lock. A lookup that misses
  makes its tenant's shard when there is none (one per tenant with traffic), and keeps the token's
  flight there (SV-2, below); flights are bounded by the requests in flight, which the listener caps
  bound (SEC-3), and a shard holding one is never reclaimed. At most
  `principal_cache_tenant_capacity` (`ZN_AUTH_CACHE_TENANT_ENTRIES`, 12,500, an eighth of the 100,000
  entries) sessions of one tenant are held, so one tenant cannot take every entry slot. Bytes are
  counted per entry (token, roles, companies, zone): at most `principal_cache_bytes`
  (`ZN_AUTH_CACHE_BYTES`, 256 MiB) in all and `principal_cache_tenant_bytes`
  (`ZN_AUTH_CACHE_TENANT_BYTES`, 32 MiB) per tenant; a tenant at either budget, or a full cache, drops
  expired entries and then evicts that tenant's least recently used sessions, never another tenant's;
  an entry above a budget on its own is not cached (its requests read the database), never refused, so
  a user in any number of companies signs in (decisions 3, no data caps; NQ 2's caps were dropped).
  `Auth::cache_stats` reports entries, bytes, shards, hits, misses, discarded and refused puts,
  evictions, and the refreshes, touches and shared outcomes of misses; `Auth::hash_stats` the hash
  slots. `/auth/me` lists at most `ZN_COMPANIES_INLINE` companies, lowest id first, with `companies_count`, `companies_more` and `companies_after` (the last
  id listed when more follow, else `null`); the client reads the rest by keyset through a search of the
  company model with `id > companies_after` and `id in $ctx companies`, sorted by `id`, so the pages
  join without a gap or an overlap. The bound: a revoked or ended session, a changed password, a
  deactivated user or changed roles or companies are never served from the cache longer than `principal_cache_ttl` after the
  change. In the process that makes the change they are dropped at once: logout drops the session,
  `set_password` and `revoke_sessions` drop the user, and a committed record-API update, delete or
  action write on the principal or role model drops the tenant (`AppState::principals_changed`); a
  read racing such a drop is not stored (a generation counter). A token the database refuses (unknown,
  expired, an inactive user) drops only its own entry, with no generation move, and is remembered as
  unknown for a moment (SEC-2, "Unknown tokens" below). Logout (a route with
  no session and no rate limit) drops its entry before looking the session up, and moves the
  generation afterwards only when it ended a session or its database call failed; a logout that
  ended nothing (unknown, expired, already ended) is again one map removal and one bounded unknown
  entry. So a flood of made-up tokens, signed in with or signed out, costs one map removal each and
  never stops the cache for anyone else (test: `zn-auth/tests/sessions.rs`); from the network, its
  reads are bounded by the allowance below. Bounded only by the TTL, also in this process:
  changes that do not pass through those calls, namely a company deleted (its user links cascade in
  the database), writes to the principal or role model made by logic (computes, recomputes) and by
  jobs or schedules, and another process (a second server, the CLI's `zn tenant token
  --reset-password`), until revocation over NATS (section 7) pushes them. At most
  `principal_cache_capacity` (100,000) entries; a full cache prunes expired entries at most once a
  second and otherwise evicts within the tenant or stores nothing new. Reason: two round trips before every handler
  were the largest fixed cost of a request.
- **The principal reader as built** (2026-11-22, `zn-server` `principal.rs`; one statement since
  2026-12-15, SV-2 below): the user row (only when `active` is true), the company links and the role
  keys are one scoped statement (`zn_sql::principal`), the links as `to_jsonb(ARRAY(...))` columns;
  the role keys are role records with an `Exists` on the user's links. The time zone is checked against the
  database's own time-zone data (`pg_timezone_names`, real zone names only, never abbreviations or
  POSIX rules), served from a table read once per quarter hour of UTC ("Time zone table" below); the
  caller's `Ctx` takes its `today` and UTC offset from it. Reason: no time-zone dependency, and
  Postgres already ships the data the server would need.
- **Time zone table** (2026-12-20, P2 of the measured review of 2026-12-20; CLAUDE.md rules 17 and 18;
  `zn-server` `zones.rs`, `zn_sql::Db::zone_table`). The per-name cache it replaces held at most 1,024
  answers of Postgres's 1,198 names and cached unknown names too, so junk `tz` values filled it, and
  once full every request for an uncached zone read the view: about 40 ms, the scan of every zone file,
  for one name. Reading every name costs the same 40 ms (measured, below), so one statement now reads
  the whole view, every name with its offset, and every lookup until the next quarter hour of UTC is a
  hash lookup in that table; a name the table lacks is unknown and sends nothing. Decided:
  - *Refresh on first use after the boundary*, not on a background tick: an idle server reads
    nothing, and there is no window before a first tick to define. One caller reads at a time (single
    flight, a `tokio::sync::Mutex` held across the read); the others wait for it and take its table,
    or its error. The wait is bounded by that read, which runs on a shared, multiplexed point reader
    with no pool wait (`ZN_DB_WAIT_MS` does not apply): the point statement timeout
    (`ZN_DB_POINT_STATEMENT_TIMEOUT_MS`), at most one reopen of a closed reader within the connect
    bound, and one retry of the read. A request's own timeout (`ZN_REQUEST_TIMEOUT_MS`; a job's visit
    timeout) cuts the wait sooner, and a caller dropped while it holds the lock (its request timed out
    or its client left) releases it, so the next caller reads. So a boundary costs one statement
    whatever the number of requests at it. The table is read once more at start, before the listener,
    in what the host cache's warm-up left of `ZN_TENANT_CACHE_WARM_MS` (one deadline for both, so a
    start waits at most that long; a stop or a failure is logged and leaves it to the first lookup).
  - *The offsets of the quarter's first instant, bound by the process* (review of #135): the read
    passes that instant (`to_timestamp($3)`, each zone's offset as the difference of the instant's
    local and UTC wall times), never the database's `now()`. A table is labelled by the process's
    quarter, so a database clock a few milliseconds behind would otherwise serve the quarter before a
    daylight-saving change for the whole quarter of it (a wrong offset and `today` for 15 minutes).
    A table is kept for its quarter or a later one: a caller whose instant was taken just before a
    boundary another caller already read is answered from the newer table, and a newer table is never
    replaced by an older caller's. Such a caller gets the offsets of the newer quarter's first instant:
    wrong only when a change falls exactly on that boundary, and then only for the few milliseconds
    its instant lies before it.
  - *A failed read is answered as its error*, to the caller that read and to every caller that waited
    for it (a failing database gets one read, not one per waiter); the next caller tries again. Never
    last quarter's table: an offset may have moved at the boundary, and a request that cannot read the
    zone list cannot run its own statements either.
  - *Bounds*: names longer than 64 bytes (`zones::MAX_NAME`; the longest IANA name is 38) are left out
    in SQL and are unknown to a lookup before any table is read. At most 4,096 names
    (`zones::MAX_ZONES`): read with a limit one above and refused whole (`ZN-S322`), never cut. A
    structural bound, not an operator setting: the list is the server's time-zone data, which no
    tenant or request grows, so only a broken or foreign data set passes it. The table is at most
    4,096 x 68 bytes of names and offsets (about 25 KB for the 1,198 names of Postgres 18).
  - *Measured* on the dev Postgres 18 (`EXPLAIN ANALYZE`, three runs): one name, 39.9 to 41.3 ms; every
    name (1,198 rows, 25 KB), 39.6 to 41.4 ms; a lookup in the table sends no statement and takes about
    70 ns (a release build, 100,000 lookups).
    `zn-server/tests/zones.rs` counts the statements: one read serves every name of its quarter, an
    unknown name sends none, 32 callers at a boundary send one, 16 callers waiting for a failed
    read send one and all get its error, an older caller sends nothing and leaves the newer table, a
    holder cancelled mid-read leaves its waiter to read once, and a past change (Berlin, 2024-03-31
    01:00 UTC) gives the old offset the quarter before and the new one at it; `zn-sql/tests/control.rs`
    checks the bound instant at two past changes.
  - *Follow-up, not done*: the read is a 40 ms scan on a pipelined point reader, so the point reads
    queued behind it on that connection wait for it, once a quarter hour per process. Moving it to the
    range lane needs a framework (tenant-less) lease on the leased scanners, which have a fair share per
    tenant; until a pool wait is measured there, it stays on the point lane, well inside the point
    statement timeout (2 s).
- **One refresh per token, a joined read, a touch alone; the principal shared** (2026-12-15, SV-2
  and SV-3 of the 2026-12-14 system review; CLAUDE.md rules 17 and 20). Measured with
  `zn_testkit::measure` (statements, round trips): a cold signed-in request sent the session lookup,
  then the user row, companies and roles (4, 2); it now sends one statement (1, 1): the session select
  with its own conditions (token, expiry, the credential's epoch) `LEFT JOIN`s the user (active only)
  and carries the companies and role keys as arrays (`zn_sql::principal`, `Start::Row`; every table
  reference tenant-filtered, the tenant set in the statement, run on a range scanner because its
  answer holds uncapped lists, section 8 "Lanes"). Sign-in's
  user check is the same statement started from the user (`Start::User`): `POST /auth/login` 9 to 7
  statements, round trips unchanged at 6. A session due a touch whose entry is still cached sends the
  touch alone in one wave (`BEGIN`, the tenant, the update, `COMMIT`: 4, 1; it was the full read and a
  three-round-trip touch, 8 and 5, with the server's source) and keeps the cached principal and the
  time it is served until, so the TTL bound above is unchanged; the touch updates only a live session
  (its filter repeats the expiry and epoch conditions), so a session revoked by another process is
  refused at its touch (`ZN-A502`) and its entry dropped. A cold read that finds a touch due sends the
  read and then the touch (5, 2). **Single flight:** requests that miss join the token's flight, kept
  in the tenant's shard (`tokio::sync::OnceCell`, under the shard's lock); the first runs the refresh,
  the others wait for it and share its outcome, a refusal or a database error included, so a burst of
  N cold requests of one session sends one refresh (test: N concurrent first requests send 1
  statement, `roundtrips.rs` and `zn-auth/tests/sessions.rs`). The refresh drops its flight once its
  outcome is stored, so a later request finds the entry or starts a new flight; a forget drops the
  flights it covers with the entries (logout the token's, a user or tenant forget all of the tenant's),
  so a request that arrives after a logout never takes the answer of a read that began before it. A
  cancelled refresh is taken over by a waiting request (the cell's own semantics), and the last share
  dropped removes a flight nobody runs. Errors are shared rather than retried by each waiter, because
  under a database limit a stampede of retries is what the flight exists to stop. **Shared, built
  once:** an entry holds `Arc<Principal>` and `Arc<S::Grants>` (`PrincipalSource::Grants`, the server's
  `RoleSet`, built once per read by `PrincipalSource::grants`); a hit clones two reference counts under
  the shard lock, the `protect` middleware inserts both `Arc`s, and `Caller` keeps the role set and
  reads the time zone from the shared principal. A principal inserted without grants (the in-process
  API, test fixtures) has its role set built per request as before. Left per request: `Ctx::for_user`
  takes the companies as a `Vec` (a zn-engine contract), one copy of the ids. Observed: the
  `zn_auth_cache_total` events `refresh`, `touch` and `shared`. Toolkit (section 12): caching (the
  staleness bound and the byte budgets unchanged; the grants are counted inline, the role set's
  registry-bounded bits are not), request coalescing under the cache (the single flight), SQL
  transactions (the touch is one transaction in one wave); not applicable: queues, pub/sub, replicas
  and sharding (in-process work on one connection lane), idempotency keys (a touch repeats safely).
- **No cap on a user's companies** (owner, 2026-12-05, question 19 answered "no cap"): a user may
  belong to any number of companies; nothing refuses or cuts the set (the 1,000-company cap and
  `ZN-A530`/`A531` once proposed for `shares` are dropped). The reader still loads the user's
  links whole (the principal's `companies`, which `Ctx::for_user` checks the current company
  against). Up to `ZN_COMPANIES_INLINE` (1,000 by default, `Ctx::with_inline_companies`) companies,
  `in` / `not_in` `$ctx companies` binds them as one `int8[]` parameter, as before; above it, for a
  caller with a user, it compiles to `EXISTS (SELECT 1 FROM <the principal's companies link table>
  m WHERE m.source = $ctx user AND m.target = <column>)` (`not_in`: `NOT EXISTS ... OR column IS
  NULL`, the same two-valued shape), one primary-key probe per row, so a statement whose scopes
  name `$ctx companies` several times no longer binds the whole set each time. The rows are the
  same: the principal's companies are exactly those links (the array as read, up to the principal
  cache's bound; the links as they are now, so a removed company takes effect at once). A run as a
  role keeps the array (no user; `f6-fold` turns it into `IS NOT NULL`). Proven by
  `zn-engine/tests/modules.rs` (`many_companies_compile_to_a_membership_exists`) and
  `zn-server/tests/principal.rs` (5,001 companies: sign-in, the contacts their rule grants, a
  company joined later). Follow-ups (status): `/auth/me` and logic `params.companies` still carry
  the whole set.
- **Who may write the principal:** `roles`, `companies`, `active` and `login` grant access, so the
  module that declares the principal grants update on its model to administrator roles only, and keeps
  data users edit about themselves (preferences, dock, widgets) in a separate model they own. A
  self-service rule on the principal model would let a user give themselves roles.
- **Administrators are account-wide** (owner, 2026-11-22): the administrator role of the module that
  declares the principal (`base:admin`) reads and manages every company and user of its tenant, whether
  or not it is a member of those companies; ordinary users stay limited to their own companies. Reason:
  someone must be able to administer the whole account without joining every company; tenants stay
  isolated from each other by row-level security regardless.
- **Users read themselves** (lead, 2026-12-17, SDK-12): `base:user` has the rule `themselves` (`id =
  $ctx user`, read only, role `base:user`) beside `colleagues`, so a user reads their own record whatever
  companies it shares. Today a signed-in user always has a company (the principal reader answers `None`
  without company links), so the rule widens nothing a caller reaches now; it keeps reading oneself
  independent of membership for every channel. Every other user record still needs a shared company
  (`crates/zn-engine/tests/modules.rs`), and a run as a role has no user, so the rule grants it nothing.
- **Logins in the sign-in form** (lead, 2026-12-17, SDK-12): `base:user` checks (`login_sign_in_form`)
  that a login is stored exactly as `normalize_login` makes it: no White_Space character at either end
  (the Rust set, spelled out, since `String.prototype.trim` differs on U+FEFF and U+0085), lower case, no
  control character. The plain unique index on `login` is then case-insensitive for sign-in, the
  credential's login equals the stored one, and sign-in keeps its lookup and cache unchanged. Chosen over
  a unique index on `lower(login)` (needs an expression index in the planner, and a stored value unlike
  the signed-in one) and over rewriting the value on write (the SDK has no write hook, and a silent
  rewrite would answer a different value than was sent). A writer sending `Ann@Example.test` gets 422
  `ZN-H422` with the form to use. The check runs in the sandbox, whose Unicode tables (QuickJS, Unicode 17)
  are older than Rust's (Unicode 18): 20 code points lower-case in Rust but not in the sandbox (U+A7DD,
  U+A7E2, U+AB6C, U+AB6D and 16 in U+1DF40-U+1DF7E). So the check also refuses a code point unassigned
  in the engine's tables (`\p{Cn}`, "a character this version does not know yet"), and the exact claim
  is: over every Unicode scalar, a login the check passes is one `normalize_login` returns unchanged, and
  a "write as" names exactly what `normalize_login` returns; anything else is refused. Proven by
  `crates/zn-cli/tests/login_forms.rs`, which runs the built check in the sandbox over every scalar and
  compares with `normalize_login`, and fails if one of the 20 passes (review rev50). When the engine's
  tables catch up, those code points pass on their own. Existing rows are checked from their next write
  (section 2.2, logic constraints added by an upgrade). `zn tenant create --admin` and `zn tenant token
  --admin` take the login through `normalize_login` first (an invalid one answers `ZN-A510`), so an
  operator may type it in any case. `zn tenant token` finds the user through the credential
  (`zn_auth::Auth::user_of_login` on the normalised login; it holds the sign-in form, so any case finds
  every user who can sign in) and, when there is none, by the stored login as typed or normalised (a user
  stored before the sign-in form and without a password yet); a filter on the two forms alone would miss
  a third spelling.
- **Role records:** the install and upgrade executor keeps one role-model record per role an installed
  module declares, matched on the key, created when missing with the display field set to the role's
  label (unless the display is the key or there is none), never deleted (an undeclared key grants
  nothing). The key is readonly (`ZN-E183`), so nobody can rename a role record into a more powerful
  role. It is a
  trusted framework write per tenant. `created_by` and `updated_by` hold principal record ids.
  As built (2026-11-22, `zn_install::roles`): every run that moves a tenant brings its records in step
  (since 2026-12-15 a tenant already up to date is skipped, section 5 "Tenants already up to date", so
  a record changed outside the executor is put back at the next change of the run's key, or at once
  by `zn migrate --all-tenants`); a record
  whose display differs from the declared label gets the label (the label is the module's, like the
  key; translations come with i18n); a record whose key no installed module declares any more is
  soft-retired: kept untouched and reported, never deleted. The principal contract has no field to
  mark a record retired, so the record itself does not show it; it simply grants nothing. The writes
  leave `version` and the `created_*`/`updated_*` columns to their defaults.
- **Install tables** (`crates/zn-install`, framework migrations `install-0001-release`,
  `install-0002-module`, `install-0003-data`, `install-0004-hold`, `install-0005-sync`, applied after the server's and zn-auth's lists): the control tables
  `zn_schema_release`, `zn_flag` and `zn_tenant_sync` (section 5), and the tenant tables `zn_module (tenant_id, module)`
  (`version`, `manifest_sha256` of the manifest as installed, `installed`: the tenant's record of the
  manifest, `logic_sha256`, `installed_at`) and `zn_module_step (tenant_id, module, step)` (`cursor`:
  the last id a running data step finished), and `zn_module_data (tenant_id, module, model, key)`
  (section 5 "Shipped data": `model` the model's stable id, so a renamed model keeps its records;
  `kind` `data` or `demo`; `record` the record's id; `shipped` the values last shipped by field stable
  id, in the file's encoding, keeping a field's last value while a release leaves it out;
  `retired_at` set once the key left the files, the record stays; `loaded_at`), and
  `zn_tenant_hold (tenant_id)` (section 5 "Shipped data": present while the tenant is held; `code`
  `ZN-M089`, `ZN-M090`, `ZN-M130` or `ZN-M160`, `message` the error's text, `held_at`). The tenant tables
  have an `id` identity column for the query model, force row-level security and grant DML to the
  application role.
- **The migration lock waits by polling** (2026-11-22): `pg_try_advisory_lock` every 50 ms, doubling up to
  1 s, instead of a blocking `pg_advisory_lock`. Reason: a blocking wait is a running statement with a
  snapshot, and the holder's `CREATE INDEX CONCURRENTLY` waits for every older snapshot, so two runners
  starting together deadlocked (found by the executor's concurrent-run test).
- **Sessions:** an opaque random token in a `__Host-zn_session` cookie (Secure, HttpOnly, SameSite=Lax);
  only its SHA-256 is stored in `zn_session` with tenant, user, expiry and an auth epoch. Passwords use
  Argon2id (decisions section 7 parameters). API keys: section 7.9; OAuth comes later through the same Principal.
- **The HTTP record API** (`zn-server`, `/api/v1/models/{model}/...`): search, read, count, group,
  create, update, delete for every model, all through `Compiler::scope`. A model without the right, or
  a record outside the scope, answers exactly like one that does not exist (`404`). Writes run in one
  transaction: every referenced record must be readable by the caller (`422`, so ids cannot be
  probed); update compares and bumps `version` (`409` on a mismatch); after the write the row must
  still lie in the caller's create or update scope, else the transaction rolls back (`403`). Errors
  share one flat JSON body with `zn-auth`: `{"code", "message", "pointer"?, "fix"?}`, the pointer into
  the request body. Bodies must be `application/json` (also a CSRF barrier); unknown keys are refused.
  The host cache keeps hits 30 s and misses at most 5 s, each kind with its own bound (a flood of
  unknown hosts can never evict a known one), and concurrent lookups of one host share one query;
  sharding, eviction and the per-network lookup allowance are in section 7.1 "Host lookups".
  The tenant layer runs before the auth layer. Nested creates of `children` in one create body, and
  `args` in the body of the action endpoint, are specified in section 2.2 (write sets, action
  arguments). As built (2026-11-22): the body may carry one more member when an error is many at
  once, `violations` of `422 ZN-H422` (section 2.2); the create answer lists the new child ids under
  each `children` field it gave; `POST /api/v1/models/{model}/actions/{name}` takes `{ids?, args?}`
  (args in the record API's JSON form, like a write) and answers `{action, ai, created, updated,
  deleted, messages}`; `POST /api/v1/models/{model}/records/{id}/password` takes `{password}` for a
  record of the principal model the caller may update (`ZN-H425` otherwise).
  Reads as built (2026-11-26, CLAUDE.md rule 17): every read (`search`, `read`, `GET records/{id}`,
  the capped `count`) is one statement (`zn_sql::query::Read`, `crates/zn-server/src/records/graph.rs`)
  and one snapshot. Each `ref` is joined under its target's read scope: an unreadable record reads
  as `null`, as before. The answers carry two side tables beside `records` / `record`: `refs`,
  `{"<model id>": {"<id>": <display>}}`, the display value of every record a returned reference
  names, `null` for a model without a stored, non-secret `display` field (owner, 2026-11-28: every
  referenced record is listed; a client labels a `null` by id), and `more`, `{"<field>": {"<record
  id>": <cursor>}}`, the records whose `children` or `ref_many` list was cut (at the read's
  `related_limit`, at most `ZN_RELATED_PAGE_MAX`, or by the answer budget), each with the cursor
  that continues the list through `POST .../records/{id}/related/{field}` (section 3 "No data
  caps"); both always present, possibly empty. Reads of many also answer `next` (changed
  2026-12-05). In `fields`,
  `<children>.<field>` (`lines.quantity`) asks for the child rows themselves: each an object with its
  system fields and the stored fields named, its references joined like the root's, in the child
  model's order; without a sub-field a `children` field still reads as ids (`400 ZN-H407` for a
  sub-field that is not a stored field of the child, or one on a field that is not `children`).
  `search` takes `count: true` and then also answers `count` and `capped` (stopping at 10,000, as
  `count` does) from the same statement, whatever the page. Reason: a form or a list page with its
  count and every label is one round trip instead of 6 HTTP calls and 28-32 statements.
  Reason: one access path for every channel, no existence leaks, and errors an agent can act on.
  Accepted trade-off: constraints hold tenant-wide, so a write refused by a unique constraint
  (`409 ZN-H416`) or a delete refused because other records still point at it (`409 ZN-H417`) tells
  the caller that such a record exists, even one it cannot read. Hiding it would need a constraint
  per access scope, which no database can enforce; the message names only the constraint, never the
  other record.
- **The OpenAPI document** (D4, owner, 2026-12-15: every recommended answer of the design taken; the
  design is kept in the private notes; recorded before anything of it is built; review rev14 of the
  contract pull request tightened it, each choice below with its reason).
  - *Generated per caller from the loaded registry* (option B). A Rust generator over the registry the
    server already holds, pure: registry plus role set in, document out. Rejected, option A (`zn-build`
    writes a document per module, the server merges and prunes): a module build sees one module while
    `extend()` from other modules adds fields, so the real shape exists only after the registry merges
    every module; the pruning would be a second copy of the engine's access rules; two generators (shape
    in TypeScript, access in Rust) drift.
  - *Route.* `GET /api/v1/openapi.json`, behind tenant admission and sign-in like every route (a held or
    suspended tenant is refused, an unsigned caller gets the auth error), in `observe::ROUTES` and the
    round-trip budget table. No document is public before sign-in: it would tell anyone which modules
    and models are installed; the three auth routes are in every signed-in document. `?module=<name>`
    returns that module's models only (plus the fixed part), the page form of the document for large
    deployments. `module` is one name of at most 64 bytes (the manifest's limit); a longer or malformed
    one, or any other parameter, is `400` with a code of `ZN-H474`-`H479`.
  - *One empty slice* (rev14). Before the cache lookup the slice is resolved against the role set's
    surface (the models, fields and actions it may use, cached beside the documents, keyed by
    (registry identity, role set) like them, so a new registry never meets an old surface, and counted
    in the same `ZN_OPENAPI_CACHE_BYTES` and tenant share): a module that is not installed and a module
    with nothing readable both map to one canonical empty-slice key, by the
    same single map lookup. So both answer the same bytes and ETag, take the same path in the same time,
    and invented module names add no cache entries.
  - *CLI.* `zn openapi [--roles <role>,<role>] [--module <name>]` (planned, docs/structure.md section 7)
    prints the same document from a module path with no server, for client types, docs and review; the
    same generator, and a test proves its output equals the route's for the same role set.
  - *Where.* The pure part (which models, fields and actions a role set may use) in `zn-engine` as a
    small `surface` module, since it is registry knowledge and MCP tool schemas render from the same
    answer; the OpenAPI rendering in `crates/zn-server/src/openapi.rs` (a folder beside it if it grows),
    since it describes HTTP routes.
  - *Content follows access* (rule 9: a model listed is a model confirmed). A model appears only if the
    role set may read it (`Model::allows(roles, Read)`); its create, update and delete paths only with
    their own right; record rules change no shape, so they stay out (rows are still filtered at run time
    by `Compiler::scope`). Fields: never a secret field; a `ref` into an unreadable model stays (its id
    belongs to the caller's model) as a bare id schema that never names the target model (no `$ref`,
    no title, description or format naming it; rev14c), so the document does not confirm a model the
    caller cannot read; a `ref_many` or `children` into
    an unreadable model is left out. Actions: only those whose roles the caller holds, on a model it may
    read, each with its `params` schema. The password route only on the principal model with the update
    right, mirroring the handler. Field-level read, when it lands, feeds the same function.
  - *Two prerequisites, first.* (1) One engine function for the fields a role set may read,
    `Compiler::readable_fields(model, roles)`, used by the read route, group, the read graph, the filter
    compiler's fix lists and the document, replacing the separate `!secret` checks, so the channels
    cannot drift. (2) Read and search leave out a `ref_many` or `children` field into a model the caller
    cannot read (today they answer `[]` while a filter calls it unknown, section 7 "Unreadable looks
    missing"), so the document and the answers agree; this lands before or with the generator.
  - *The cache key holds every input* (rev14). The document is a function of the merged registry, the
    expanded role set and the slice, so the key is (registry identity, role set, slice). The registry
    identity is a SHA-256 over the merged registry's content (the installed manifests' hashes in module
    order), computed once per registry load, never a generation counter: two tenants with the same
    module set share it (and so the same bytes and ETag for the same roles), and two different module
    sets never share one, whether modules are chosen per tenant (section 11; each tenant's registry
    then has its own identity) or not. Nothing tenant-specific is inside the document (`servers` is the
    relative `/api/v1`; the host decides the tenant as for every route). Any later input of the
    generator joins the key in the same change that adds it: the language when labels are translated,
    and tenant grants of roles or fields if they ever exist. The generator takes one input struct and
    the key is derived from that struct, so an input cannot reach the generator without reaching the
    key; a test also builds the document twice with the key fixed and each input varied.
  - *Shape.* OpenAPI 3.1 (`openapi: "3.1.1"`): its dialect is JSON Schema 2020-12, the dialect of
    `spec/manifest.schema.json`, so one schema vocabulary everywhere; 3.2 when its tool support is common
    (a one-line change and a test run). Concrete paths per model (`/api/v1/models/sales:order/search`),
    never the generic `{model}` template, which gives clients no types. Components per model: `Record`
    (the system fields and the readable stored fields), `Values` (the writable fields for create and
    update), `Filter` (the filter AST of `spec/filter-ast.schema.json` with field names narrowed to what
    the caller may filter on), one `ActionArgs` per action; shared: the error answer (`code`, `message`,
    `pointer`, `fix`), the page answer (`next`, `more`), the auth bodies. Values follow the record API's
    JSON forms: `decimal` and `money` strings with a pattern, ids integer or string, enums their keys,
    `json` any, `String { max }` a `maxLength`. Labels and help become `title` and `description` (the
    manifest's language until i18n). The four write routes state `Idempotency-Key` with
    `ZN-H470`-`H473`. `info.version` is the installed release plus the generator's own version, so a
    client can tell its types are stale. Deterministic bytes: keys in byte order, models and fields in
    manifest order. JSON only, no YAML; no internal path, tenant id or row data; error codes with their
    public text only.
  - *Versioning.* The API version stays in the path; changes inside `/api/v1` are additive; a breaking
    change to the generic routes is `/api/v2` with its own document.
  - *Round trips* (rule 17). 0 statements of its own: the generator reads only the in-process registry,
    so the route costs what sign-in costs (1 statement in 1 round trip for a cold principal, the one
    joined read of SV-2, 0 when cached, like `GET /auth/me`); `roundtrips.rs` proves it, cold and warm, and
    that a registry of 2 models and one of 50 send the same count.
  - *Limits and caching* (rule 18). A cache per process keyed as above holds the finished bytes,
    uncompressed, shared by `Arc`, bounded by `ZN_OPENAPI_CACHE_BYTES` (32 MiB, 1 MiB to 1 GiB), least
    recently used out first, with a share per tenant (rev14c), like the principal cache's
    `ZN_AUTH_CACHE_TENANT_BYTES`: `ZN_OPENAPI_CACHE_TENANT_BYTES` (4 MiB, 64 KiB to
    `ZN_OPENAPI_CACHE_BYTES`). An entry, document or surface, is charged to the tenant whose request
    built it, and stays charged to it while other tenants with the same registry identity hit it (a
    hit charges nothing, so sharing costs no tenant more); a tenant at its share evicts its own least
    recently used entries first, so one tenant inventing role sets or slices pushes out only its own
    entries, never another tenant's. Tested: one tenant filling its share leaves another tenant's
    entries cached; a shared entry counts once, against its builder. No gzip in the server (rev14):
    compression would need a dependency (rule 15) for one route; the edge may compress. A document larger
    than the cache bound is built and served, never cached and never refused; its bytes count against the
    answer memory (`ZN_ANSWER_MEMORY`, section 3 "Bytes and memory in flight") from the build until the last
    `Bytes` is written, like any answer, so many slow clients holding large uncached documents get `503
    ZN-H452` with `Retry-After` instead of growing memory; cached bytes count against the cache bound only.
    Single flight: one build per key at a time, the other callers for that key wait for it at most
    `ZN_OPENAPI_WAIT_MS` (2,000, 10 to 30,000), then `503` with `Retry-After` and a code of
    `ZN-H474`-`H479`. Build slots: at most `ZN_OPENAPI_BUILDS` (2, 1 to 64) builds in a process and
    `ZN_OPENAPI_BUILDS_PER_TENANT` (1, 1 to `ZN_OPENAPI_BUILDS`) per tenant, through `zn-fair`, refused the
    same way when full, so one tenant inventing role sets cannot burn the CPU. No cap on the document itself
    (section 3 "No data caps"): it is bounded by the registry, which the build limits bound
    (`ZN_BUILD_DEFINITION_NODES`), and `?module=` is its page. `ETag` from a hash of the bytes,
    `If-None-Match` answers `304`, `Cache-Control: private, no-cache` and `Vary: Cookie, Authorization` (it
    is per caller; a shared cache must never keep it or serve it to another caller). Settings out of range
    refuse the start like every other setting.
  - *Measured* (rule 20). Cache hits, misses, builds, build time and bytes through a `stats` method read
    by `metrics.rs`, and a bench binary for generation with a baseline in `tools/bench-baselines.json`;
    the cache's hit rate is a guess until measured (base plus the spec examples, then a generated
    300-model registry).
  - *Dependency* (rule 15). None: `serde_json` is already in zn-server and the document is written by our
    own code; derive-based generators describe Rust handler types, while our paths come from manifests
    at run time.
  - *Tests.* Golden documents for the spec examples and `modules/base`, two role sets each, committed
    under `spec/openapi/` and compared byte for byte by a test of the generator, so any change to the
    generator or the routes shows in the pull request's diff (like the formula vectors). Conformance
    (rev14: the SDK's validator in `packages/sdk/src/json-schema.ts` covers our own subset and cannot
    read the official 3.1 schema, so validating against that schema is not a test here; adding a
    validator that can is a dependency decision for later, rule 15): every answer of the record API
    tests is validated against the document's schema for its route by a small test-only validator in
    zn-testkit for exactly the keywords the generator emits; a structural test of the generator checks
    that every keyword it writes is in that list and every `$ref` resolves; the golden diffs are
    reviewed. Access (rule 19): a role without read on a model gets bytes that contain neither the
    model id nor any of its field names (a canary, with field names unique across the fixture so a
    match can only be a leak), no secret field ever, an action without the role absent, an unknown and
    an unreadable slice byte for byte the same, a held or suspended tenant refused. Tenants: two tenants
    with the same module set and roles the same bytes and ETag, different module sets different keys,
    the key-inputs test above. Limits: the cache evicting at its bound, an uncached document counted in
    the answer memory, 100 concurrent callers causing one build, build slots refusing at the limit for
    the process and the tenant, `module` at 64 bytes and 65.
  - *Codes reserved* (docs/error-codes.md): `ZN-H474`-`H479`, assigned in the builder's brief.
  - *Section 12 concepts.* Caching (the byte cache with its bound, keyed by the registry's content hash,
    so a new registry is a new key and no entry goes stale), rate limiting (build slots per process and
    per tenant through `zn-fair`, single flight), API gateway (one more route behind admission and
    sign-in), monitoring (the stats and the bench). Not used: database index and SQL transactions (no
    statement of its own), message queue (built on demand within a request), CDN (per caller and
    `private`, never shared).
- **zn-auth as built** (2026-11-21):
  - Tables (`framework_migrations`, ids `auth-0001-credential`, `auth-0002-session`,
    `auth-0003-login-failure`): `zn_credential` keyed `(tenant_id, login)` with unique `(tenant_id,
    user)`; `zn_session` keyed `(tenant_id, token_sha256)`; `zn_login_failure` keyed `(tenant_id, user,
    prefix)`. All have an `id` identity column because the query model keys updates and deletes on
    `id`, and every such statement also filters on the key columns. Sessions and failure rows reference
    the credential through `(tenant_id, user)` `ON DELETE CASCADE`. A session is live only while
    unexpired and its `auth_epoch` equals the credential's in the same tenant (one scoped read with an
    `Exists`), so bumping the epoch (password change, `revoke_sessions`) ends every session of the
    user. Epochs start at the creation time in microseconds and only grow, so a deleted and re-created
    credential never revives an old session (the cascade removes them as well).
  - Passwords: Argon2id, floor `m=19456 KiB, t=2, p=1`, raised by `HashParams::calibrate`; a weaker stored
    hash is replaced at the next sign-in. Hashing runs on the blocking pool behind a fair semaphore
    (`zn_fair::Fair`, 2026-12-12, audit 3.4): at most `hash_concurrency` hashes at once and at most
    `hash_per_tenant` (`ZN_AUTH_HASH_PER_TENANT`, half the slots by default, at least 1) of one tenant,
    unknown logins hashing their dummy under their tenant's share, so a sign-in flood on one tenant
    leaves slots for every other, proven by admission and never by a latency bound: tenant 1 holding
    its whole share with three sign-ins queued behind it, tenant 2 signs in while all three still wait
    and nobody is refused, and released they answer `ZN-A501` (`service/login.rs` tests); and under a
    real flood with a zero `hash_wait` every sign-in of the other tenant is served at once and the pool
    never runs out (`zn-auth/tests/fairness.rs` through `zn_testkit::fairness`); a wait
    longer than `hash_wait` answers `ZN-A505` (every slot busy) or `ZN-A532` (the tenant's share full),
    both 503 with one message; memory times concurrency must fit `hash_memory_budget_kib` (1 GiB), and a
    stored hash whose own parameters exceed the accepted maximum is refused before any work. New passwords: 15 to 256 code points, 8 with a second factor (NIST
    SP 800-63B); breached passwords are checked offline, nothing leaving the server (section 7.9, item 3;
    changed 2026-12-21 from "arrive with `zn-egress`"). Logins are trimmed and lowercased.
  - Sign-in answers `ZN-A501` alike for unknown login, wrong password, locked account and a user
    whose principal no longer loads (the principal is loaded after the hash, before any session or
    counter reset; a principal of another tenant is `ZN-A514`). Every `ZN-A501` is held to
    `failure_floor` (500 ms by default, above one hash plus one write) after the request started, so
    timing does not tell them apart either. A locked attempt still passes the hash pool's admission (a
    slot of its tenant's share, taken and given back at once, no hashing), and the busy answers
    `ZN-A505` and `ZN-A532` are held to the same floor, so under a saturated pool a locked login and an
    unknown one answer alike (2026-12-12; closes the batch B follow-up). A sign-in whose credential changed after verification
    (epoch or hash) never writes its rehash and answers `ZN-A501`.
  - Lockout (lead decision 2026-11-21, ASVS 5.0 level 3). A lock keyed on the login alone lets anyone
    who knows a login keep its owner out, so locks are keyed on `(tenant, login, client network)`,
    the network being the /32 of IPv4 and the /64 of IPv6 (one host usually holds a whole /64):
    10 failures from one network within 15 minutes lock that login for that network for 15 minutes,
    and the count restarts after the window or the lock, so one attempt every 15 minutes never keeps
    anyone locked. The user signing in from another network is unaffected. A per-login backstop
    across all networks limits a distributed attack: from 100 failures within an hour, each further
    failure locks the login for 1 s, 2 s, 4 s, ... up to 15 minutes, and the hour window restarts, so
    no lock is permanent. Attempts while locked are refused without verifying or counting. Both
    counters are compare-and-swap updates, so concurrent failures are all counted.
  - Rate limits: a token bucket per `(tenant, login, client network)` (10 per 15 minutes) and per client
    network (30 per minute) refuses with `ZN-A504` and `Retry-After` before any hash. Networks are
    counted at every level of a hierarchy (2026-11-26, audit 4.1: one /48 held 65 536 /64 keys and
    filled the map, which then refused every new network): IPv4 at its address (1x) and its /24
    (16x the per-network rate), IPv6 at its /64 (1x), /56 (4x, a usual customer allocation) and /48
    (16x, the largest usual end-site allocation). An ISP's /32 is not capped, since one customer
    would then lock out every other. An attempt is admitted only when every bucket it counts in has
    a token and only an admitted one takes them, so a network refused at a coarse level never mints
    finer buckets, and a refused network hammering away does not drain its neighbours' share. Each map
    holds at most `limiter_capacity` buckets (at least 4: one attempt's three network levels and its
    login), each of a fixed size (the login only as the first 16 bytes of a SHA-256 keyed with a
    random secret per process); a new key in a full map evicts the least recently used one (refused
    attempts keep theirs fresh), so a full map never refuses an unrelated network: the limit fails
    per network, never globally, and the database lockout per login stays the hard limit. A bucket
    nobody took from for a whole period is full again, the same as none, so each attempt drops up to
    four of those, oldest first, and a map empties once the traffic ends. The maps are per process
    for now (moves to Valkey when the server scales out). The client address comes from the server's
    `ClientIp` or the socket; neither is `ZN-A511`, never a shared bucket.
  - Sessions: 32 random bytes, base64url, only the SHA-256 stored. Idle limit 8 hours (enforced by the
    server), absolute limit 7 days (also the cookie's `Max-Age`, so the browser never ends an active
    session early); `last_seen` is touched once 10% of the idle window has passed (owner, 2026-12-05, question 20;
    48 minutes at the 8-hour default), so a session read stays a read for most requests.
  - CSRF: every auth route and every `protect`ed route requires `Sec-Fetch-Site` of `same-origin` or
    `none`; `same-site` is refused because tenant subdomains are same-site. Without the header, an
    unsafe method with an `Origin` must match `Host`. Sign-in also requires `application/json`.
  - HTTP errors use the body shared with zn-server: `{"code", "message", "pointer"?, "fix"?}`, with
    `Cache-Control: no-store`; server faults send a generic message.
- **First user of a tenant** (`zn tenant create`, 2026-11-24): records are created only through the
  record API, the first administrator too, never by direct SQL or an HTTP bootstrap endpoint. The CLI drives the server's router in-process (`zn_server::local`) as user 0 (no user
  exists yet) holding the administrator role given (default `<principal module>:admin`) in the new
  tenant, so access, defaults, computes and logic constraints apply as to any request; the company
  and the user it creates carry `created_by = 0`, which marks bootstrap records. The tenant and its
  host are created in one statement (`Control::create_tenant_with_host`), and a tenant is added only
  to the installed release (`zn migrate` first; an older module path is refused), so creating one
  never changes the schema the other tenants run on. The user's credential gets a random
  43-character password nobody sees, and one sign-in makes a full administrator session whose token
  is printed once on stdout only (never logged, redacted from `Debug`). It lasts 60 minutes unused;
  once used it lasts like any session (8 h idle, 7 days at most), and setting the password ends it,
  so the output says to set the password first. A run that stopped before the user was created is
  resumed on the host's tenant (its company found by name, so a company of that name made by hand
  in between is reused). `zn tenant token --reset-password` replaces a lost token: it replaces the
  user's password with a new random one and ends every session of theirs, so it refuses without the
  switch, and it writes a warning naming the user, tenant, operator (`$USER`) and machine (never
  the token) to stderr, the only record until `zn_audit` exists. It checks only that the users on
  `ZN_MODULE_PATH` are the installed ones and reads the installed schema, so an administrator gets
  back in during a broken upgrade. Reason: no default password, no unauthenticated endpoint,
  one access path (CLAUDE.md rule 9). The token can do more than set the password until zn-auth has
  a setup-only scope (follow-up in `docs/status.md`).
- **Unknown tokens** (2026-12-16, SEC-2 of the 2026-12-14 system review; CLAUDE.md rules 17 to 19).
  A well-formed session token that no cache entry answers costs one statement, so a client sending
  random or dead tokens made the server read once per request, with no limit on the network
  (`protect` and `POST /auth/logout`, the two lookups an HTTP client starts). Two parts:
  - **A short memory of refusals.** A lookup that finds no live session (none, expired, revoked, or
    its user no longer loads) stores the token's SHA-256 in its tenant's shard for
    `unknown_cache_ttl` (`ZN_AUTH_UNKNOWN_TTL_MS`, 3 s, 0 to 5 s, zero keeps none), and the same
    token is refused from memory meanwhile (`ZN-A502`, the same body and cleared cookie), by
    `protect` and by sign-out; only from the instant of that read on, since a session past its
    expiry was live before it (a lookup for an earlier instant reads again). Entries have one fixed size (`UNKNOWN_ENTRY_BYTES`, the digest, its
    deadline and its place in the order of insertion): at most `ZN_AUTH_UNKNOWN_BYTES` (16 MiB, 64
    KiB to 1 GiB) in all and `ZN_AUTH_UNKNOWN_TENANT_ENTRIES` (16,384, or what the budget holds if
    less) per tenant, so a tenant's bytes are its count times the entry size; a tenant at either
    bound drops its expired entries, then evicts its own oldest (one TTL for all, so the oldest
    expires first), and stores nothing when it holds none (a full cache prunes expired entries
    everywhere at most once a second, like the principals). **Fair share** (review of #18): when
    the global bound is what blocks a put, a tenant below its fair share first takes the oldest
    entry of the largest holder, if that holder is above the share; the share is the global bound
    divided by the tenants holding entries (the storing tenant counted), at least one, at most the
    per-tenant cap. A tenant at or below its share is never evicted for another, and one at or
    above it makes room only in itself. The largest holder comes from a count per tenant kept
    beside the global one (`O(log tenants)`, no scan of the shards). The same rule serves both
    kinds of mark: the 3 s TTL alone would heal the unknown tokens' memory quickly, the live marks'
    8 h would not (8 busy tenants at 16,384 each fill the default 16 MiB). A token stays
    unknown only while nothing could have revived it: a sign-in drops its token's entry and stamps
    the tenant once the session is committed (`Cache::issued`), and an unknown entry whose read
    began before the stamp is not stored, so a token just issued is never shadowed (the read
    either began after the commit and saw it, or its put meets the stamp or is dropped by it;
    `cache/tests.rs`, `tests/unknown.rs`); a tenant forget (a user reactivated, roles changed)
    drops them with the principals and refuses older puts the same way; a logout's forget drops its
    token's; a user forget leaves them (no change to one user revives a token nobody holds). The
    stamp moves only unknown puts, never a principal's. Another process issuing the same token
    would need to draw the same 32 random bytes. Forgets are per process: a user reactivated (or
    given back a role) through another process stays refused from memory in this one for up to
    `unknown_cache_ttl` (3 s by default), since that forget reaches only the process that made it;
    the next lookup after the TTL reads again and finds the session.
  - **An allowance per client network.** A lookup that is not answered from memory, of a token not
    marked live (below), takes one token of its client network's bucket first
    (`ZN_AUTH_UNKNOWN_PER_MINUTE`, 60, 1 to 60,000; burst and refill per minute), at every level of
    the sign-in limiter's hierarchy, which the server's unknown-host allowance uses too: an IPv4
    address and its /24 (16 times), an IPv6 /64, its /56 (4 times) and its /48 (16 times). Only the
    request that runs the token's read takes it (inside the read's single flight), so requests that
    join that read take nothing (k concurrent requests of one token spend at most one). The runner
    gives the token back when the read finds a live session or fails in the database (`ZN-A512`
    spends nothing), and so does a runner dropped mid-read (its client went away: the taken token
    gives itself back when dropped unsettled); only a read that found no session keeps it. A network with any level empty is
    refused before the read: `429 ZN-A533` with `Retry-After`, nothing sent, and the flight is
    landed so the next request starts a new read. The counted requests joined to that flight share
    the `429`; a joined request that is not counted (an in-process caller, a live token) reads once
    itself instead, so a refusal never reaches a caller the allowance does not cover. A request
    keeps its cookie, a sign-out refused alike still
    clears it (the browser asked to drop it; the session, unread, ends at its idle limit). A
    refusal takes nothing. The map holds at most `unknown_networks` buckets
    (`ZN_AUTH_UNKNOWN_NETWORKS`, 100,000, 4 to 1,000,000), the least recently used evicted first
    (refused networks keep theirs fresh). Not counted: hits, refusals from memory, malformed tokens
    (never read), a touch of a cached session (read live moments ago), a token marked live,
    in-process callers (`Auth::authenticate`, `signed`, `logout`), and the sign-in's own sign-out
    of the previous cookie, which the sign-in limiter already bounds. N lookups in flight hold at
    most the burst.
  - **The client address.** It is the address the server determined: a `ClientIp` extension, else
    the socket's (`ConnectInfo`). zn-server sets `ClientIp` from the socket and trusts no forwarded
    header, so every client behind one NAT, carrier-grade NAT, corporate proxy or reverse proxy
    shares that address's buckets (and its /24 or /48 with the neighbours). One behaviour for a
    missing address on every route that reads a session: a session cookie without a client address
    is a wiring fault, `500 ZN-A511`, on `protect` and on sign-out, as a sign-in without one
    always was, never a shared bucket; a sign-out without a cookie needs no address and answers as
    before. A
    trusted-proxy setting (take the client from a forwarded header only when the socket is a
    listed proxy) is built: section 8 "Trusted proxies".
  - **Live tokens skip the allowance** (review of #18). Without them an outsider on a shared address
    could spend its allowance with random tokens and refuse the people behind it: a live session
    whose principal entry expired or was evicted needs a read, and that read was counted like an
    unknown token. A token a read just found live (and one a sign-in just issued) is marked in its
    tenant's shard with its user for `live_cache_ttl` (`ZN_AUTH_LIVE_TTL_MS`, 28,800,000 ms, the
    idle timeout; 0 to 604,800,000, seven days, the longest session; zero marks none), and each
    read that finds it live marks it again; its lookups skip the allowance. A mark grants nothing:
    every lookup still reads the session or finds its principal in the cache, as before. It is a
    fixed-size entry like an unknown token's (`UNKNOWN_ENTRY_BYTES`), at most `ZN_AUTH_LIVE_BYTES`
    (16 MiB, 64 KiB to 1 GiB) in all and `ZN_AUTH_LIVE_TENANT_ENTRIES` (16,384, or what the budget
    holds if less) per tenant; a tenant at either bound drops its expired marks, then evicts its own
    oldest, and stores nothing when it holds none; the fair share above keeps one tenant from
    holding the whole budget. A mark goes with a
    refusal of its token (the read that finds it dead stores an unknown entry in its place), a
    logout of it, a user forget (`set_password`, `revoke_sessions`) and a tenant forget; a tenant
    forget after a read began refuses that read's mark (a sign-in's stamp does not: it only stops
    unknown puts). Precisely what a shared address still risks while an outsider keeps its bucket
    empty: on this process, a token with no mark answers `429` until a token refills. That is a
    session never read by this process within `live_cache_ttl`: used only through another process,
    or since this process started, or idle longer than the TTL (with the default its session has
    ended anyway), or evicted by the tenant's bound. A marked session, its cached requests and its
    touches are served; sign-in has its own limiter and is unaffected.
  Measured (`zn_testkit::measure`, `tests/unknown.rs`): 200 random tokens sent 200 statements and
  still do in process; from one network they send 60 (the allowance) and the other 140 answer
  `ZN-A533` with none; 50 requests of one dead token sent 50 and now send 1 (49 answered from
  memory, the allowance spent once); a sign-out repeated with an ended token sends 1, then 0.
  **Answers and timing:** an unknown token answers `401 ZN-A502` exactly as before, the body and the
  cleared cookie byte for byte whether the refusal came from the database or from memory. Timing
  differs in one way: a repeat within the TTL answers without a round trip. That tells only that
  the same token was presented in the last seconds and found unknown, which only a holder of the
  token can ask; it tells nothing about live sessions, since a live cached token is answered from
  memory too, so the gap between a live and an unknown token narrows. `ZN-A533` answers every token
  without a live mark alike, live or not; a marked token skips the allowance, which tells only the
  holder of that token that this process read it live lately, something the holder already knows.
  Trade-off: while a network is refused, a session of that network with no live mark whose entry
  expired gets `429` until a token refills (the cases are listed under "Live tokens skip the
  allowance"); the refill rate is an operator setting. Observed: the `zn_auth_unknown_held` and
  `zn_auth_unknown_total` (hit, stored, discarded, refused, evicted) families, the same two for
  live marks (`zn_auth_live_held`, `zn_auth_live_total`; a hit is a lookup that skipped the
  allowance, counted only where it would otherwise have been counted), and `zn_auth_lookup_total` (spent, refused, evicted) with `zn_auth_lookup_networks`.
  Per process, like the sign-in limiter (Valkey or tenant-affine routing later, section 12). The
  bucket type is the sign-in limiter's (`limiter::Buckets`, LRU); the server's allowance for
  unknown hosts (`crates/zn-server/src/tenant/lookups.rs`) keeps its own CLOCK map, and still
  counts a request without an address against one `Local` network of its own, where zn-auth
  answers `ZN-A511`; one shared network-bucket type for the three, with one behaviour for a
  missing address, is a follow-up. Toolkit (section 12): caching (a negative cache, its staleness bound the TTL and the
  issue stamp; a positive mark that grants nothing, dropped by every forget), rate limiting (token
  buckets per network level, taken only by a read's runner and given back when it is dropped,
  refused before any work, `Retry-After`), fair share (per-tenant caps, and a full global bound
  makes room only from a tenant above its share),
  limits (every bound a named setting with a test at it), monitoring (the families above), a
  Bloom filter not needed (the exact bounded map is a few MiB); sharding, replication and queues do
  not apply (a per-process guard in front of one read).
- **The isolation list follows the migrations** (2026-12-18, branch `fix/secret-p1`; P1 of the code review
  of 2026-12-18b). The start's check that the application role reaches no control table
  (`Control::role_reaches_control_tables`; the start refuses with `ZN-H434`) named the control tables and
  sequences by hand inside its statement, so a control table added later and forgotten there would pass
  the start while `zn_app` could reach it. Chosen: the list stays a constant,
  `zn_sql::control::CONTROL_RELATIONS` (every control table and identity sequence), and the statement
  takes it as a JSON parameter (`to_regclass(quote_ident(n))` over `jsonb_array_elements_text`), so the
  text and the list cannot drift; tests tie the list to the migrations both ways:
  `zn_sql::control::control_relations(ops)` reads the tables of every `DdlOp::CreateControlTable` and their
  identity sequences, and `control/isolation.rs` compares it with the constant over zn-sql's own control
  lists, and zn-server's `migrate.rs` over every list the runner applies (`migrate::lists`) plus the
  ledger, so a control table added to any crate's migrations without being listed fails CI. Deriving the
  list at run time from `migrate::lists` was the other way: it would pass a list of names from zn-server
  into zn-sql's statement on every start and make the server's start depend on building every
  migration list, for the same guarantee the tests give at build time; rule 7 holds either way (the
  statement stays in zn-sql). Live: `zn-sql/tests/control.rs` grants each listed relation to the
  application role in turn and the check finds every one, sequences included. Toolkit (section 12): none
  of its concepts apply (a start-time guard, one statement, no cache, queue or shard). The `ZN-H434`
  message prints the same constant (#82), so the refusal names exactly what the check read. Since review
  2026-12-20 (mr4-sec, measured: with `GRANT MAINTAIN ON zn_tenant`, or membership of `pg_maintain`, the
  application role started and could `LOCK zn_tenant IN ACCESS EXCLUSIVE MODE`, stopping every host
  lookup for every tenant) the privileges it judges include `MAINTAIN`, as the control role's tenant table
  check already did; live in `tests/control.rs` for the grant and the membership. Memberships are read
  with `pg_has_role(.., 'MEMBER')`, no longer `'SET'` (measured the same day, mr4-srv: the application role
  as a member `WITH ADMIN TRUE, INHERIT FALSE, SET FALSE` of a role holding `SELECT` on `zn_tenant` passed
  the `SET` check, then ran `GRANT grp TO` itself `WITH SET TRUE`, `SET ROLE grp` and read every tenant
  row): any membership counts, an `ADMIN`-only one included, which is what every other role check here
  already reads; live in `tests/control.rs` with exactly that sequence. The check runs at start
  and in every command that runs `check_isolation` (`zn migrate`, `zn secret set|list|delete`,
  `zn tenant create|token|release`). Since R-rights3 the check is an allowlist, the application role's
  own set (bullet "Own sets, not lists of what is refused" below); the control relations are never in it.
- **Record ids across tenants** (review 2026-12-19): one identity sequence per table hands out every
  tenant's ids, so they never repeat across tenants, and a tenant can read the write volume of the others
  from the gaps between its own ids (tenant 1's first currencies took 1 to 155, tenant 2's 156 to 310).
  Accepted for now: the counts are coarse, no row data or tenant id is exposed, and per-tenant ids would cost
  a counter row locked by every insert of a table (rule 17 and lock waits). Nothing may rely on ids being
  distinct across tenants, so the sequences stay free to change later; revisit with cells.
- **The control connection runs as the control role alone** (review 2026-12-19): a start, and every CLI
  command that opens the control connection, refuses `ZN_CONTROL_DATABASE_URL` unless it runs as
  `ZN_CONTROL_ROLE` itself, logged in as it, neither superuser nor `BYPASSRLS`, owning nothing and a member of
  no such role (`ZN-H520`; the request pool's own check, `ZN-H435`, with the same judgement). Before, a
  superuser URL there started and answered ready, and host lookups for unauthenticated traffic ran as the
  owner (rule 19). One statement at start (`Control::role`, the pool's role read), none per request.
  Review 2026-12-19b: the same statement also refuses a control role that is a member of `ZN_APP_ROLE` (any
  membership, with or without `INHERIT` or `SET`) or that holds any privilege (on the table, a column, or
  through `PUBLIC`) on a table carrying the tenant policy, itself or through any role it is a member of. The
  tenant policy keys on the session setting `zn.tenant_id`, which any role may set, so either would put every
  tenant's rows in reach of the unauthenticated host lookups. The check stays one statement (rule 17): the
  pool role read as a derived table plus two scalar subqueries (`zn_sql::control::ControlRole`), a catalog
  read linear in the tenant policies times the roles the control role belongs to (one or two), at start and
  once per CLI command, never per request. The tenant tables are found by the policy's name
  (`ddl::TENANT_POLICY`, bound as a parameter), so the check and the planner cannot drift apart. Since
  R-rights3 the tenant table column is the control role's own set check (bullet "Own sets, not lists of what
  is refused" below): any right outside the control relations, a tenant table or anything else, refuses it.
  The pool role read both checks share (`ZN-H435` for the request pool, `ZN-H520` for the control role) also
  refuses the ways around row-level security outside SQL: a `REPLICATION` role or a member of one (the attribute
  is never inherited, but a member may `SET ROLE` to it and read every row through the logical decoding
  functions, `pg_create_logical_replication_slot` and `pg_logical_slot_get_changes`, when `wal_level` is
  `logical`), a member of `pg_read_server_files`, `pg_write_server_files` or `pg_execute_server_program` (raw heap
  files, or programs as the server's user), and a role that may `CREATE` in any schema outside the system ones or
  in the database, itself, through a member role or through `PUBLIC`. An object it creates in a schema a search
  path reads could shadow a function or operator the statements call; `CREATE` on the database makes a schema
  named after the owner, first on the owner's default `"$user", public` path, and another schema may be on some
  path too, so the check uses the across role's two conditions (rev115c), not the current schema alone. Checked
  against what the deployment roles hold: `dev/initdb/01-roles.sql` creates `zn_app` and `zn_control` members of
  nothing and `NOREPLICATION` only by default (`CREATE ROLE` does not name it), with no `CREATE` on the database,
  and Postgres 15 and later gives `PUBLIC` no `CREATE` on `public`; the planner and the install executor create
  objects as the owner, and only `zn_across` is granted `CREATE` on the schema, for the moment it takes its
  functions over, and it is no pool role. So the rule applies to both checks with no exception. Cost: still one
  statement, one more scalar subquery over the role's memberships (one or two rows), each checking the database
  and the non-system schemas (a handful), and one more column.
- **Append-only tables stay append-only** (2026-12-19, branch `fix/append-only-rights`; from the review of
  #80, rule 19). A table is append-only for a role only by a migration's `REVOKE UPDATE, DELETE`
  (`DdlOp::AppendOnly`: `zn_tenant_key` and `zn_tenant_hold_release` for the application role,
  `zn_secret_check` for the control role). An operator's later `GRANT ... ON ALL TABLES IN SCHEMA`, a grant to
  `PUBLIC` or to a role the login role is a member of gave the right back silently, and a leaked credential
  could then overwrite or wipe every wrapped data key, the key check or an audit record. Chosen: the start
  refuses it (`ZN-H521`, naming the setting, the role and the first such table, never a value). The rights
  are read in the role statement each check already sends: the pool's `Db::role` (`check_pool`, for the
  request, job and install pools at start and in `zn migrate`, `zn secret set|list|delete` and
  `zn tenant create|token|release`) and the control connection's `Control::role` (`check_control`, at
  start and in every CLI command that opens it, the same commands) each gain one scalar subquery
  (`zn_sql::append_only::writable`): the first listed table on which the role, any role it is a member of
  (`pg_has_role(.., 'MEMBER')`, with or without `INHERIT` or `SET`) or `PUBLIC` (counted by
  `has_table_privilege` for every role) holds `UPDATE`, `DELETE` or `TRUNCATE`, or `UPDATE` on a column
  (`has_any_column_privilege`). `TRUNCATE` counts though no migration grants it: it removes every row and
  row-level security does not apply to it. The rights are judged after the role itself (`ZN-H435`,
  `ZN-H520` first). For the same reason the pool's statement gains a second scalar subquery: the first
  table under the tenant policy (found by the policy's name, `ddl::TENANT_POLICY`, bound as a parameter, as
  the control role's tenant table check finds them) on which the role, a role it is a member of or `PUBLIC`
  holds `TRUNCATE`, refused with `ZN-H522` after `ZN-H521`: one grant would let a leaked application
  credential empty a table for every tenant. The control role needs no such column in its verdict: any
  privilege on a tenant table already refuses it (`ZN-H520`). The list is one constant, `zn_sql::append_only::APPEND_ONLY` (table and holder), bound
  as a JSON parameter like `CONTROL_RELATIONS`, so the text and the list cannot drift; `revoked(ops)` reads
  every `DdlOp::AppendOnly` of a list, and tests compare both ways: zn-sql's `append_only/tests.rs` over its
  own lists, zn-server's `migrate.rs` over every list the runner applies, the role mapped from the holder,
  so a table made append-only in any crate without being listed, or revoked from another role than the
  listed one, fails CI. Rule 17: no statement added (the start's role reads stay one statement each, one
  round trip, counted with `zn_testkit::measure` in `tests/startup.rs`); the subquery reads the catalog
  for three tables times the role's memberships (one or two), at start and once per CLI command, never per
  request. Other ways weighed: a separate statement (one more round trip for nothing); an event trigger on
  `GRANT` (needs a superuser to create, and fires only for grants made while it exists); deriving the list
  at run time from the migration lists (the start would build every list, for what the tests already prove,
  as "The isolation list follows the migrations" chose). Live: zn-server `tests/startup.rs` grants each way
  (`UPDATE`, `DELETE`, `TRUNCATE`, a column `UPDATE`, through a member role with neither `INHERIT` nor
  `SET`, through `PUBLIC`, and the broad `GRANT ... ON ALL TABLES IN SCHEMA`) to a fresh application role
  and a fresh control role in turn: each is refused naming the role and the table, each passes once revoked,
  and the real roles pass over every migration; `TRUNCATE` on a tenant table outside the list (itself,
  through a member role, through `PUBLIC`) is refused with `ZN-H522` the same way. The second subquery reads
  the tenant policies times the role's memberships, at start only. Toolkit (section 12): none of its concepts apply (a
  start-time guard folded into an existing statement; no cache, queue, shard or replica).
- **No trigger right on any table** (2026-12-20, branch `fix/role-trigger-rights`; R-rights2, from the review
  of #124, rule 19). `TRIGGER` on a table lets a role attach a trigger, and a trigger runs in every later
  statement on that table with that statement's rights, whoever attached it. Checked live on Postgres 18 with
  a role holding only `SELECT`, `INSERT` and `TRIGGER` on a table and no `CREATE` anywhere: it creates the
  trigger function in its own `pg_temp` (every role has `TEMP` on a new database through `PUBLIC`) and
  attaches it; the trigger fires in other sessions while the role's session lives (the temporary schema's
  cleanup drops it when the session ends), so a `BEFORE INSERT` function returning `NULL` drops every row
  other roles add and one setting `NEW` rewrites them, and a superuser's `INSERT` ran the role's function as
  the superuser, which made the role a superuser (`ALTER ROLE ... SUPERUSER` from inside it). With `TEMP`
  revoked the role still attaches any function it may execute (`PUBLIC` may execute functions by default,
  built-in trigger functions included). So the check matters, and revoking `TEMP` is no fix. Chosen: the
  pool's and the control connection's role statement (`role_sql`) gains one more scalar subquery,
  `zn_sql::db::TRIGGER`: the first table, partitioned table, partition, view or foreign table (`relkind` `r`,
  `p`, `v`, `f`) outside the `pg\_%` schemas (which leaves out every session's temporary tables; Postgres
  refuses a trigger on a system catalog, checked live, and no role may create a `pg_` schema; since the
  review of #130 `information_schema` is read too, whose tables take a trigger like any other, checked
  live) on which the role, a role it is a
  member of in any way, or `PUBLIC` holds `TRIGGER`; refused with `ZN-H523` (naming the setting, the role and
  the table) for both roles, after `ZN-H435`, `ZN-H520`, `ZN-H521` and `ZN-H522`. Every table rather than
  the append-only and tenant tables the review named: the owner's, `zn migrate`'s and the install executor's
  statements on any table would run the trigger, and the migrations grant `TRIGGER` on none, so the wider
  check costs nothing a deployment needs. One code for both roles and every table, as `ZN-H521` is for both
  roles: one right, one fix (`ZN-H524` later went to default privileges, below, whose fix differs).
  The role's memberships are read once into a
  `MATERIALIZED` list, then each relation is checked against it, so the cost is the roles plus the
  relations times the memberships (one or two), not relations times every role of the cluster. Measured as
  the application role over 10,000 tables (10,415 relations): 9 ms warm, 35 ms on a cold connection, at
  start and once per CLI command, never per request. Rule 17: no statement added (still one statement and
  one round trip per role read, asserted in zn-server `tests/startup.rs`). Partitions are covered: rights on
  a partition are its own, and the check reads every partition, as `ZN-H522`'s reads each one by the tenant
  policy every partition carries (`partition()` creates it); both are proved live on a partition made by the
  real renderer. The append-only check (`ZN-H521`) reads only the listed tables, so a test holds that none
  of them is partitioned or has a child (a table made partitioned extends that check first); membership
  of `pg_write_all_data` (`UPDATE` and `DELETE` on every table) is refused by it, proved live. The waited
  start (`ZN_MIGRATE_ON_START=off` on a schema that does not fit yet) judged the control role before
  `zn migrate` had made the tables, when no grant on them could show, and never again: it now runs
  `check_control` once more when the schema fits, one more statement on that path only (a start on a
  migrated database, and `ZN_MIGRATE_ON_START=on`, which opens the control connection after migrating, send
  none more); the pools are checked after the wait already. Live: `tests/startup.rs` shows the `pg_temp`
  trigger made and seen, then grants `TRIGGER` on an append-only table, a tenant table, a control table
  through a member role with neither `INHERIT` nor `SET`, any table through `PUBLIC` and a partition alone,
  and `TRUNCATE` on that partition (`ZN-H522`), each refused naming the role and the table and passing once
  revoked; the control role's `TRIGGER` on the key check is refused with `ZN-H523`; `tests/migrate_out.rs`
  grants it while a start waits and the start is refused instead of serving. `MAINTAIN` joins the same
  reads (review 2026-12-20, mr4-sec): it allows `VACUUM FULL`, `CLUSTER`, `REINDEX` and `LOCK` in
  `ACCESS EXCLUSIVE` mode, none filtered by row-level security, and `pg_maintain` grants it on every table.
  `ZN-H521` counts it on an append-only table (the role holds `INSERT` there, which allows no stronger lock
  than `ROW EXCLUSIVE`, checked live: a role with `INSERT` alone is refused `LOCK ... ACCESS EXCLUSIVE`),
  `ZN-H522` on a tenant table beside `TRUNCATE`; one more privilege name in each subquery, no statement
  added. What it does not close: Postgres lets `UPDATE` or `DELETE` alone take `ACCESS EXCLUSIVE` too
  (checked live), and the application role holds those on tenant tables by design, so a leaked application
  credential can still hold a shared tenant table from every tenant for as long as its own session lives;
  that is a matter of the lock and session limits a deployment sets for that role, not of grants, and is
  left to its own item. On tenant tables `MAINTAIN` is therefore kept as defence in depth, not as the one
  way to hold the table: it adds the rewrites (`VACUUM FULL`, `CLUSTER`) the application never runs, and
  refusing it costs one privilege name and no statement; the doc comments and `ZN-H522` say so. On
  append-only tables it is a new power (the role holds `INSERT` only there) and is refused for that.
  Live: `MAINTAIN` on an append-only table, `pg_maintain` membership and `MAINTAIN` on
  a tenant table in `tests/startup.rs`, the control role's `MAINTAIN` on the key check (`ZN-H521`) there
  too. Toolkit (section 12): none of its concepts apply (a start-time guard folded into an existing
  statement; no cache, queue, shard or replica).
  Default privileges (review of #130, measured: `ALTER DEFAULT PRIVILEGES FOR ROLE <owner> GRANT TRIGGER ON
  TABLES TO` the application role passed every check, and a table the renderer made afterwards, `REVOKE ALL
  FROM PUBLIC` and its grants included, gave the role `TRIGGER`). `zn migrate` and `ZN_MIGRATE_ON_START`
  check the roles before the install executor creates the module tables, so the role could attach a
  trigger to a table the same run creates and fills as the owner. Chosen: one more scalar subquery in the
  same role statement, `zn_sql::db::default_grant`, over `aclexplode(pg_default_acl.defaclacl)` for tables,
  in one schema or in every one (`defaclnamespace` `0`): `TRIGGER`, `TRUNCATE` or `MAINTAIN` granted to the
  role, a role it is a member of in any way, or `PUBLIC` (grantee `0`), and `UPDATE` or `DELETE` granted to
  a member role or `PUBLIC`. `UPDATE` and `DELETE` to the role itself pass: the migrations grant them on
  every tenant table and revoke them from the role on each append-only one, a revoke that a grant to a
  member role or `PUBLIC` would survive (zn-testkit sets exactly that default for `zn_app`). The creator's
  own entry is left out (owning a table is already an escalation). A distinct code, `ZN-H524`, since the fix
  is another statement: the answer is the `ALTER DEFAULT PRIVILEGES ... REVOKE` that undoes the first such
  grant, which the message prints; judged after `ZN-H523`. Still one statement per role read
  (`real_roles_pass`); `pg_default_acl` holds a row per creating role and schema. Live in zn-server
  `tests/startup.rs`: the right shown on a later table, then a global grant to the role, a per-schema one to
  `PUBLIC`, `MAINTAIN` and `DELETE` to a member role without `INHERIT` or `SET`, and the control role, each
  refused, undone by the statement the message names and passing again; `UPDATE` and `DELETE` to the role
  itself pass. Rejected: judging the new tables after the executor made them, which is too late for a
  trigger the same run's backfill fires. The control role (rev130b on #130, measured: a default `SELECT`,
  `UPDATE` or `DELETE` to it passed, and lands on every tenant table the install creates, which `ZN-H520`
  refuses only at the next start; a default `EXECUTE ON FUNCTIONS` to it survives a function's
  `REVOKE ALL ... FROM PUBLIC` and its new owner) only ever gets the migrations' explicit grants, so for it
  the subquery, now `zn_sql::db::default_grant(Holder::Control)`, refuses every default privilege on tables
  and sequences to it, a role it is a member of, or `PUBLIC`, and `EXECUTE` on functions to it or a member
  role; `PUBLIC`'s `EXECUTE`, which every global entry for functions carries as every function's default,
  passes (the renderer revokes it per function). The statement differs per holder only in that condition,
  still one statement. Live: the later function's right shown, then `TRIGGER`, `SELECT` in one schema,
  `DELETE`, `USAGE ON SEQUENCES` and `EXECUTE ON FUNCTIONS` to the control role, each refused and undone by
  the statement the message names, and `PUBLIC`'s `EXECUTE` beside it passing; a `FOR ROLE` of another
  creating role refused with that role named; the role's own creator entry passing. Left for item 27 P2:
  `control_table()` revokes only from `PUBLIC`, so a default `UPDATE` or `DELETE` to the application role
  itself lands on a later control table until the next start's `ZN-H434` (changing the renderer moves the
  install sync key).
- **Own sets, not lists of what is refused** (2026-12-20, branch `fix/role-allowlists`; R-rights3, P1 of the
  measured review of 2026-12-20, rule 19). The control role's check (`ZN-H520`) judged only tables under the
  tenant policy and the application role's (`ZN-H434`) only the named control relations, so an owner's view
  over `zn_session` granted to the control role read both tenants and passed the start (measured): a view, a
  materialized view and a `SECURITY DEFINER` function run with their owner's rights, and the tenant policy
  keys on a setting any role may set. Chosen: both checks are allowlists. Each finds the first relation or
  function on which the role, a role it is a member of in any way (`pg_has_role(.., 'MEMBER')`, an
  `ADMIN`-only membership included), a predefined role it belongs to or `PUBLIC` holds any right, outside the
  role's own set (`zn_sql::control::isolation::outside`, one scalar subquery):
  - *Its own set.* The control role: the control relations, `CONTROL_RELATIONS` by name (the list already
    tied to the migrations both ways) or a table carrying the control mark, with the sequences either kind
    owns (bullet "Own sets read from the catalog" below), and no function but a marked one. The application
    role: every table or partitioned table with row-level security enabled and forced that carries the
    tenant policy, no other permissive policy that applies to it or to `PUBLIC`, and no rule or trigger on it
    or its partitions (foreign keys' internal triggers aside), every sequence such a table owns
    (`pg_depend`, identity or `OWNED BY`), never a control relation even under the policy, and the functions
    `zn_sql::control::functions(Holder::App)` or any carrying the framework mark. A second permissive policy
    `USING (true)` widened the tenant one, and a rule (`ON INSERT DO INSTEAD SELECT` from the hosts) or a
    definer `BEFORE` trigger ran as the owner, each measured in the review of #138; the framework puts
    triggers on control tables only (`DdlOp::Trigger` appears in `control/changes.rs` alone) and no rule
    anywhere, and the definers' read policies name the cross-tenant role alone. The tables and sequences are
    found in the catalog by the policy, as `ZN-H522` finds tenant tables, so the module tables the install
    creates count without a list;
    the functions are built from `ddl::DEFINERS` (the reviewed cross-tenant functions, each granted to the
    application role alone), `wave::GUARD_ARGS` (the guard's arguments, from which its op is built too) and
    `control::GUARD_ARGS` (the relaxed view's guard `zn_relaxed_guard(text)`, section 3 "A field made
    optional during a rolling deploy", built the same way), never a second list kept by hand. `zn_sql::control::granted(ops, role)` reads what a list of ops grants a
    role (tenant tables, other tables, functions), and the tests compare both ways: zn-sql's own lists in
    `control/isolation.rs`, every list the runner applies in zn-server's `migrate.rs` (the application role
    gets no table but tenant tables and exactly its function set; the control role only control relations
    and no function), so a grant added to any crate's migrations outside the sets fails CI.
  - *What counts.* Every object users made, whatever its schema: an oid at or above 16384
    (`FirstNormalObjectId`; initdb's objects, `information_schema` included, sit below it, and oids never
    wrap below it), never another session's temporary schema (nobody else may read it). The first version
    left out `pg_%` and `information_schema` by name, and a superuser owner's view put in
    `information_schema`, or a definer put in `pg_catalog`, granted to either role passed (measured in the
    review of #138). Any table or column right on a
    table, partitioned table, view, materialized view or foreign table (`has_table_privilege`,
    `has_any_column_privilege`, which count `PUBLIC`'s grants and the predefined roles), any right on a
    sequence, and `EXECUTE` on a function or procedure granted to the role or a member role (or owning it),
    or through `PUBLIC` on a definer only: a `SECURITY DEFINER` function, or an aggregate one of whose
    support functions (`pg_aggregate`: transition, final, combine, serial, deserial and the moving-aggregate
    three) is one, since the aggregate runs them as their owner and `PUBLIC` may execute an aggregate by
    default (`SELECT peek(1)` returned every tenant's sessions as either role, review of #138). `PUBLIC` may
    execute every function by default, and an invoker runs with its caller's rights, so its `EXECUTE` gives
    nothing (as the default privilege check, `ZN-H524`, treats it); pgvector's functions are invokers. The
    rights the `pg_stat_statements` extension's script gave `PUBLIC` on its two views
    (`pg_stat_statements` and `pg_stat_statements_info`, matched as members of that extension in its schema
    through `pg_depend` `e`, their initial rights in `pg_init_privs`) are every role's by design and pass;
    one `PUBLIC` gets later counts, and so does any other object, an extension member or not: `ALTER
    EXTENSION .. ADD VIEW` after a `PUBLIC` grant forged the first version's exemption, which trusted
    `pg_init_privs` alone. Any right on a large object, to the role, a member role or `PUBLIC`, or its
    ownership. Any membership at all (`membership of r`): the framework roles are members of nothing
    (`dev/initdb/01-roles.sql`, which CI applies), and a membership with no object right still acts
    (`pg_signal_backend` cancels the other role's sessions, `pg_read_all_stats` reads every statement).
    Objects come first, so a right reached through a membership names the object; the per-right reading runs
    only for those two views, and each relation is tested against the own set before any right. Since the
    re-review of #138 (rev138b, each proved live): any right on a configuration parameter (`pg_parameter_acl`,
    `parameter p`: `SET` on `session_replication_role` turns off every foreign key's triggers, so a tenant's
    rows could point at another's, and `ALTER SYSTEM` on `archive_command` runs a shell command after a
    reload), and `USAGE` on, or ownership of, a foreign server or foreign-data wrapper (`foreign server s`,
    `foreign-data wrapper w`), to the role, a member role or `PUBLIC`; neither role needs any. An object the
    role or a member role owns is never in its set, whatever its name or mark: an owner holds every right and
    may write a mark itself, and `db::ROLE` refuses owning tables and schemas but not functions, so a role
    that owned a definer could comment the mark onto it and erase its own finding. Another session's temporary
    functions are left out as its tables are (`permission denied for schema pg_temp_N` for any other role,
    measured). The names this binary holds resolve in the framework schema only (the session's current schema,
    where the migrations made them, as the across role's check reads its functions), never through the rest of
    the search path, and only to a table, partitioned table or sequence: a view under a control relation's
    name in another schema is no control relation.
  - *Codes.* The two codes are reused with wider texts, since the fix is the same (revoke the right or the
    membership): the message names the object (`a right on view v`, `materialized view m`, `sequence s`,
    `function f(integer)`, `large object 7`, `parameter p`, `foreign server s`, `foreign-data wrapper w`, or
    `a membership of r`), and both list the own set and the marks. The control role's `ControlRole.outside`
    replaces `tenant_table` (every tenant table is outside its set); `Control::role_outside_app_set` replaces
    `role_reaches_control_tables`, which now answers the object, not a yes or no.
  - *Rule 17.* The own sets add no statement: the control role read stays one statement and one round trip
    (`real_roles_pass`), and the isolation check two (the host read and the own set, asserted in zn-server
    `tests/startup.rs`); a first column of the isolation statement fails with `42704` for a role that does
    not exist, so an unknown role is never a pass on an empty database. Measured on the dev laptop under
    load over 10,000 tenant tables (20,003 relations, each table with its identity sequence granted to the
    application role): the isolation statement 84 to 106 ms warm, the control role statement 101 to 107 ms
    warm and 299 ms on a cold connection, where the trigger subquery alone took 27 ms warm under the same
    load; linear in relations, at start and once per CLI command, never per request. The cost is the
    privilege functions themselves (the eight table rights and the column rights of every relation the role
    is not the owner of), which a deployment of that size pays once per start. With the review of #138's
    conditions, over 10,000 tenant tables each with a foreign key (two internal triggers, so every trigger
    probe runs; 30,089 relations): the isolation statement 139 to 154 ms warm, the control role statement
    (run as the control role) 106 to 108 ms warm and 270 ms on its first run. Two shapes keep it there: the
    tenant tables are read once into a materialized list (`s`, `isolation::app_tables`) that the relation and
    the owned-sequence tests probe, and the marked objects once into another (`k`), since a per-row
    `obj_description` (a SQL function) cost 555 ms and the sequence test over every tenant table again another
    66. The re-review (rev138b) adds one statement where no caller knew yet whether a newer release migrated:
    `Control::newer_release` (one `EXISTS` over the ledger) before the control role check, at a start that
    does not migrate and in each CLI command's control connection; a start that migrates reads it there
    instead of through `schema_version`, so its count is unchanged. Once per start or command, never per
    request, and the price of honouring marks only when they can be a newer release's.
  - *What it does not close.* A table an owner made with a policy of the tenant policy's name and another
    expression would count as a tenant table, the trust `ZN-H522` and the planner already place in the
    name (a restrictive policy only narrows and passes). The marks are comments an owner can write on any
    object (`COMMENT ON` needs ownership), so an owner can put an object into a set as an owner can grant
    any right; the checks guard against grants that drift, not against the owner. A framework function
    carrying the mark is in either role's set, whichever role it is granted to (`migrate.rs` holds what the
    migrations grant to exactly each role's set). A rule on a partition is refused though only a write
    naming the partition fires it. `lo_compat_privileges` on lets every role read every large object, a
    server setting the checks do not read; it is off by default. The other role checks still leave out the
    system schemas by name: the pool role's ownership and `CREATE` columns (`ZN-H435`, `db::ROLE`), its
    `TRIGGER` check (`ZN-H523`) and the across role's schema, definer and ownership columns (`ZN-H497`,
    `across.rs`); only a superuser puts an object into, or grants `CREATE` on, `pg_catalog` or
    `information_schema`, and moving them to the oid test is in the item 27 P2 queue. A definer an extension
    ships with `PUBLIC`'s `EXECUTE` is refused (none of the approved ones ships one). Default privileges are
    still judged by `ZN-H524`'s refused list, not by the own set (a gap the review of #138 noted and left
    open): a default `SELECT` on later tables to the application role would land on a later control table
    until the next start, as the item 27 P2 note on `control_table()` says (zn-testkit sets such defaults for
    its databases). A large object the application role makes itself (`lo_create` needs no right) refuses
    every later start until an operator removes it (`lo_unlink`): kept so (rev138b's NIT, the builder's call),
    since the framework makes no large object, one is a sign of a path writing outside the tenant tables, and
    its rows sit under no row-level security; leaving out the ones the role owns would also pass one it then
    granted further. The framework schema is the control connection's current schema, as the across role's
    check takes the request pool's: a schema named after the control role that the search path reads first
    would move it, and the real control relations would then be refused, never passed.
  - *Live.* zn-sql `tests/control.rs`: the application role's tenant table and its identity sequence pass,
    and an invoker every role may execute; a view and a materialized view over the tenants, a free sequence
    and a definer function, each granted directly, through a membership with neither `INHERIT` nor `SET` and
    through `PUBLIC`, are found and pass once revoked; so are an explicit `EXECUTE` on the invoker,
    `pg_read_all_data`, a tenant table whose row-level security is no longer forced and its sequence, a
    control table put under the tenant policy, and a later `PUBLIC` grant on `pg_stat_statements`, whose own
    grants pass; and (review of #138) a second permissive policy for every role or for the role, a rule, a
    definer trigger on the table or on a partition, a rule on a partition, a view added to the extension
    after a `PUBLIC` grant, a membership of `pg_signal_backend` alone, a large object granted to the role or
    to `PUBLIC`, a marked table under the tenant policy and a sequence a named control table owns are
    refused, while a policy for another role, a restrictive one, another session's temporary table and a
    marked function this binary does not name pass. zn-server `tests/startup.rs`: the same four objects
    (the view over `zn_session`, the measured case) and a view put in `information_schema`, a definer put
    in `pg_catalog` and an aggregate over a definer, three ways, for a fresh application role through
    `check_isolation` (`ZN-H434`) and a fresh control role through `check_control` (`ZN-H520`), each refused
    naming the object and passing once revoked, over every migration, with the real roles passing; and the
    rollout both ways (bullet below). Each clause was mutation-checked (the column, sequence, initial-right,
    function-grant, definer, forced-security, owned-sequence, control-relation, membership and
    relation-kind clauses, and both own-set conditions; then the oid filters, the temporary schemas, the
    aggregate, membership and both large-object clauses, the extension allowlist, the policy, trigger,
    partition and rule clauses and both flag shortcuts, each mark and each name branch, the rank order and
    both rendered marks): each mutation fails a test. Toolkit (section 12): none of its concepts apply (a
    start-time guard folded into the statements the checks already send; no cache, queue, shard or replica).
- **Own sets read from the catalog** (2026-12-20, branch `fix/role-allowlists`, review of #138). The first
  version took the control relations and the application role's functions from the binary alone, and an older
  binary still serves a newer schema during a rolling deploy (decisions 5 "Release N works against schema N-1
  and N"): an old instance restarting after a release that adds a control table or a framework function would
  have been refused (`ZN-H520`, `ZN-H434`) where it passed before. Chosen: the renderer marks what it makes, as
  the time partitions are marked (`partition::MARKER`): every control table carries the comment
  `znova control table` (`control::CONTROL_MARK`, written by `control_table()` after its `REVOKE`) and every
  framework function `znova framework function` (`control::FUNCTION_MARK`, written by `function()` right after
  the `CREATE`, while the migrating session still owns it). The sets are the union of the binary's names and
  the marks: a new binary on an older schema (objects made before the marks) passes by its names, an older
  binary on a newer schema by the marks, so no framework migration writes the marks on existing objects (the
  ledger records migrations by id, so the extra statement leaves applied ones alone). The marks are read once
  per statement (`k`, `pg_description` filtered by the two texts); one statement and one round trip each, as
  before. Live: zn-server `tests/startup.rs` strips every mark from a migrated schema, adds a control table
  with an identity granted to the control role (rendered from a `CreateControlTable`) and a definer granted to
  the application role (rendered from the held tenants' op, renamed), and both checks pass; without the marks
  the same two objects are refused. Toolkit (section 12): none apply, as above.
  Re-review (rev138b, 2026-12-21): the marks were matched by their text alone, so a role owning a definer
  could comment the mark onto it and pass (`db::ROLE` does not refuse owning a function), and a superuser's
  marked definer in `pg_catalog`, which `PUBLIC` may execute, passed on a steady schema. Chosen: the marks
  count only while the ledger holds a migration this binary does not know (`newer`, a boolean parameter of
  both own set statements, as `check_across_role` and `ZN-H497` take it), only on objects in the framework
  schema, and never on an object the role or a member role owns (bullet "What counts"). The control connection
  reads `newer` first (`Control::newer_release`, `false` on a database never migrated or before the control
  role's reads are granted, the strict reading), so `check_control` and `check_isolation` take it from the
  start (`schema_version`'s `newer` once the schema is known) and from the CLI's `database::control`, which
  now runs the isolation check itself for the four commands that ran it next. On a steady schema the sets are
  the binary's names alone, so a mark written there widens nothing. Rejected: matching the marks only on
  objects the migration owner owns, since a superuser deployment owns everything as that owner. Live: the
  rollout test reads `newer` from a real ledger row, and refuses the same marked objects on a steady schema;
  zn-sql `tests/control.rs` refuses a marked definer the role owns and a marked definer in `pg_catalog`, and
  answers `newer` on a missing ledger, a known one and one with an extra id.

### 7.2 Egress (batch D)

`zn-egress` is the only outbound network path (CLAUDE.md rule 12): webhooks, AI providers, object
storage, mail relays and every later caller go through it. Codes `ZN-G801`-`ZN-G839`.

- **Two destinations.** `Destination::Public` is any URL a tenant, a module or a user supplied:
  `https` only (redirects included), never an address in a blocked range. `Destination::Operator` is an
  endpoint from the deployment's own configuration (object storage, an SMTP relay), given as an origin
  only: it may be private or plain HTTP, but a request must stay on that origin (`ZN-G818`), and it may
  trust only its own CA (`Operator::trust_only`, an internal CA) instead of the system roots. Nothing
  built from tenant input may become an operator destination. Reason: the deployment owns its
  internal services; nothing else may reach them.
- **Resolve once, check every answer, pin.** A name is resolved once per connection
  (`tokio::net::lookup_host`, or a `Resolve` implementation whose answers get the same checks); every
  answer is checked on its parsed address and one blocked answer refuses the whole name (`ZN-G803`),
  so a name answering one public and one private address cannot be raced to the private one. The
  connection goes to a checked address and TLS verifies the certificate for the name (SNI), so a
  second lookup (DNS rebinding) never happens. Address literals are checked without DNS; odd numeric
  forms (`2130706433`, `0x7f.1`) do not parse as addresses, go to DNS, and their answers are checked.
- **Blocked ranges** (`crates/zn-egress/src/ranges.rs`): IPv4 0/8, 10/8, 100.64/10, 127/8,
  169.254/16 (link-local, cloud metadata), 172.16/12, 192.0.0/24, 192.0.2/24, 192.88.99/24 (deprecated
  6to4 relay), 192.168/16, 198.18/15, 198.51.100/24, 203.0.113/24, 224/4, 240/4 (with broadcast); IPv6
  ::/96 (unspecified, loopback and the deprecated IPv4-compatible form), 64:ff9b:1::/48 (local-use
  NAT64), 100::/64, 2001::/23 (IETF protocol assignments: Teredo 2001::/32, which tunnels to an
  address we cannot check, benchmarking 2001:2::/48, ORCHID 2001:10::/28 and 2001:20::/28),
  2001:db8::/32 and 3fff::/20 (documentation), 5f00::/16 (SRv6 SIDs), fc00::/7, fe80::/10, fec0::/10
  (deprecated site-local), ff00::/8; and the IPv4 inside ::ffff:0:0/96 (mapped), ::ffff:0:0:0/96 (SIIT
  translated), 64:ff9b::/96 (NAT64) and 2002::/16 (6to4) is judged by the IPv4 table. The additions to
  the batch D plan's list (192.88.99/24, all of ::/96, 64:ff9b:1::/48, 2001::/23, 3fff::/20,
  5f00::/16, fec0::/10, the SIIT form) are ranges no public service is reached through.
- **Redirects by hand.** The HTTP layer never follows a redirect: each one is a new request through
  every check above, at most 3 (`Limits::redirects`, 0 returns the redirect as is, more is
  `ZN-G816`). 303, and 301/302 after a `POST`, continue as a body-less `GET`; 307/308 repeat method
  and body. A redirect to another origin (scheme, host or port) drops every sensitive header and the
  `authorization`, `cookie` and `proxy-authorization` headers; leaving an operator's origin makes the
  next hop public.
- **Limits per request** (`Limits`, defaults): connect 10 s (DNS, TCP and TLS), read 30 s (the wait
  for the head and for each part of the body), total 60 s (all hops), body cap 10 MiB (at most
  256 MiB; a declared `Content-Length` over the cap is refused before reading), `application/json`
  only (`content_types`, or `any_content_type` for byte downloads, which also takes a response
  without one); a missing or other type is `ZN-G815` with the status. Response heads are capped at 64 KiB and 100 headers. `Accept-Encoding:
  identity` unless the caller asks otherwise: nothing decompresses, the cap counts what arrives.
- **Headers.** `host`, `content-length`, `content-type` (given with the body), `transfer-encoding`,
  the connection headers and `proxy-authorization` are set only by egress (`ZN-G810`), so a caller
  cannot smuggle a request or pick another virtual host. `HeaderValue::sensitive` marks a token: never
  logged, hidden from `Debug`, dropped across origins. Stored secrets (its master key is a key file,
  section 4 "Platform choices") are another `HeaderValue` constructor, `HeaderValue::secret` (a secret
  reference with a template such as `Bearer {{secret}}`, opened only right before a hop's connection and only
  for one of the secret's bound origins; built, section 7.6 "As built, slice 2"), so callers do not change.
- **No proxy, no pool, HTTP/1.1.** No setting is read from the environment (no `HTTPS_PROXY`). Every
  request opens its own connection to its pinned address: a pool would reuse a connection made for an
  earlier resolution. HTTP/1.1 only (ALPN `http/1.1`); HTTP/2 and a pool keyed by checked address come
  when a measured caller needs them.
- **Other protocols.** `Egress::connect_checked(destination, host, port, timeout)` returns a TCP
  connection to a checked address with the host for the TLS name check (SMTP; an operator destination
  accepts only its own host and port).
- **Logs** carry the origin, destination kind, status, body bytes and milliseconds of each hop, or the
  error code; never a path, query string, header or body. Error messages and `Debug` output
  (`Request`, its redirect hops and parsed URLs show the origin, header names and body size) follow the
  same rule. A sensitive header sent to a plain-http operator origin logs a warning (origin only).
- **Gates.** deny.toml lets only zn-egress depend on hyper's client side, hyper-util, rustls,
  tokio-rustls and rustls-platform-verifier (their upstream crates excepted), lets only tokio and
  tokio-postgres use socket2, and bans reqwest, ureq, isahc, curl, attohttpc, surf and
  hickory-resolver;
  `tools/check_repo.py` refuses `TcpStream::connect`, `lookup_host`, `hyper_util::client` and
  `reqwest` in Rust code outside `crates/zn-egress`.
- **Why hyper's connection API, not a client crate.** reqwest and hyper-util's legacy client each bring
  their own DNS, connector, pool and proxy handling, all of which egress must replace or switch off;
  what remains is `hyper::client::conn::http1` over a socket we opened, which is what egress uses
  (hyper-util only for its tokio IO adapter).
- **One answer for an unreachable public address** (audit2 E1, 2026-12-12). For `Destination::Public`,
  a blocked range, a name that does not resolve, a refused connection and a connect timeout are all
  `ZN-G821` "this address cannot be reached", byte for byte, without the host (`Display`, `Debug`,
  code and `is_refusal` alike), at the first hop and after a redirect. Host, range and the inner code
  (`cause`) go to the operator's warn log by origin and tenant. Reason: a tenant who can set a webhook
  or provider URL and see the error would otherwise learn which internal names exist and in which
  range, and scan ports by refused versus timed out. Operator destinations keep `ZN-G803`-`ZN-G806`.
  A total timeout that ends while a public hop is still connecting answers the same `ZN-G821`. Not
  covered: timing (a blocked literal answers at once, a slow name after the connect timeout); a TLS
  failure (`ZN-G807`) stays visible since only public addresses get that far.
- **The calling tenant.** `Request::new`, `get` and `post` take a required `Caller` (`Operator` or
  `Tenant(Tenant)`), so a call can never be unattributed by forgetting a builder call; `Egress::connect_checked`
  is the documented operator call and `connect_checked_for` takes a tenant. The operator shares one key. `zn_egress::Tenant(i64)` is egress's own
  type, not `zn_sql::TenantId`: zn-sql's tests depend on zn-egress, so the reverse would be a cycle
  and would put the Postgres client in the network crate. The tenant is a field of every log line.
- **Shared bounds** (audit2 E2, E3; CLAUDE.md rule 18), all in `Settings` with a checked range
  (`ZN-G819` naming the setting) and a test at each edge, built with `Egress::with_settings`; nothing
  constructs an `Egress` yet, so the first caller exposes them as `ZN_EGRESS_*` (docs/status.md):
  - *Resolver slots*: at most `resolver_slots` (32) lookups in flight, `resolver_per_tenant` (8) per
    tenant through `zn-fair`, `ZN-G822` after `resolver_wait` (100 ms). A lookup runs in its own task
    that holds its slot until the lookup really ends, at most `resolve_hold` (30 s, at least
    `resolve_timeout`). The caller waits `resolve_timeout` (5 s) and then answers and writes the
    negative entry, while the slot stays held. A blocked system lookup thus keeps counting against
    `resolver_slots` after the caller left, and slow DNS cannot pile up blocking threads.
  - *Failed-name cache*: a public name that failed (error, no address, deadline) is answered without a
    lookup for `negative_ttl` (60 s; a name that starts resolving stays refused that long at most),
    at most `negative_entries` (4,096) names, oldest out first. Operator names are never cached (a
    passing DNS failure must not refuse the deployment's own endpoint for a minute). A hit costs zero
    lookups (counted in `tests/budgets.rs`). A Bloom filter (section 12) is the later form if the
    cache ever needs to remember more names than it can hold.
  - *Requests in flight*: `requests` (256) in total, `requests_per_tenant` (32) per tenant for the
    whole request, `requests_per_origin` (64) per origin for each hop, `ZN-G824` after
    `request_wait` (1 s). The origin share is across tenants (it protects the destination and our
    slots from one slow origin). `requests_per_tenant_origin` (16) is one caller's share of one origin,
    taken before the origin's, so one tenant cannot hold more than a quarter of it. Tenants together
    may hold at most `requests_per_origin` minus `origin_operator_reserve` (8) of an origin, so the
    operator's own calls (object storage, a relay) are still admitted when four or more tenants
    saturate it (tested in `budget.rs`); the reserve is 0 to the share minus 1.
  - *Body bytes in flight*: reserved before a body is read, the declared `Content-Length` or else the
    request's body cap, `body_bytes` (512 MiB) in total and `body_bytes_per_tenant` (256 MiB) per
    tenant, counted in KiB, `ZN-G823` after `body_wait` (2 s). Only that trusted length is allocated
    up front and the buffer never grows past the cap. Measured: 16 concurrent 8 MiB downloads through
    a 16 MiB budget run two at a time and resident memory stays far under the 128 MiB an unbounded
    read holds. The reservation ends when the body is read; the caller owns the bytes after that.
  - *Circuit breaker per caller and origin*: kept per (tenant or operator, origin), so one tenant's
    failures never refuse another's calls. Only failures independent of the caller count: connect
    refused, TLS failure, and a connect timeout when the request's connect timeout is at least
    `breaker_connect_floor` (1 s; a caller's own tiny timeout proves nothing). For a public
    destination every cause hidden behind `ZN-G821` counts alike, so `ZN-G825` tells no more than
    `ZN-G821`. `breaker_failures` (5) in a row open it; refused at once (`ZN-G825`, `is_busy`) for
    `breaker_cooldown` (30 s) plus up to a fifth more at random, then one trial call: an answer
    closes it, a failure opens it again, a trial stopped by our own refusal or cancelled lets the
    next caller try. An answer we refuse (size, content type) counts as an answer. Only failing
    origins have an entry, at most `breaker_entries` (4,096), a closed one evicted first; under a
    flood of failing origins entries churn and an evicted open breaker lets a call through.
  - `Egress::stats` reports slots, waiters and refusals of every share, the cache's hits and misses
    and the breakers' states, trips and refusals (rule 20; exported with the observability work).
  - `EgressError::is_busy` marks `ZN-G822`-`ZN-G825`: the same call may succeed later (a job finishes
    it later rather than spending an attempt).
- **Cross-origin redirects** (audit2 E4). A redirect to another origin that would resend the body
  (307, 308, or 301/302 after a method other than `POST`) is refused (`ZN-G826`) unless the request
  calls `resend_body_across_origins`; an operator request follows no redirect off its origin unless it
  calls `leave_operator_on_redirect` (the next hop is then public). Reason: an object store answering
  `307 Location: https://elsewhere/` would otherwise receive the upload's bytes elsewhere.
- **Operator blocked ranges** (audit2 E6). `Egress::with_blocked(&["203.0.113.0/24", ...])` adds the
  deployment's own ranges (its services on public addresses), at most 1,024, each `address/prefix`
  with no bits past the prefix (`ZN-G827` otherwise, at construction). They are checked for public
  destinations after the built-in ranges, the IPv4 inside mapped, NAT64 and 6to4 forms included.
- Connection reuse (audit2 E5) stays with AI's egress work (the AI design's egress section, private notes), with streaming and the
  pool (`ZN-G828`-`ZN-G835`).
- **No call inside a transaction** (D3, owner, 2026-12-15; planned, before the first caller other than a
  test): egress refuses a call while the task holds an open transaction (gate G1, a code of
  `ZN-G870`-`ZN-G879`), and only the crates and files `tools/check_repo.py` lists may depend on or name
  `zn_egress` (gate G3, aliases and renamed dependencies included). A tenant secret is sent only to the
  origins it is bound to, checked on every hop, as a sensitive header value (built: section 7.6 "As built,
  slice 2", `ZN-G870`-`G876`; G1 takes `ZN-G877`-`G879`). Modules reach the network
  only through call definitions run by the `zn.call` and `zn.call_as` effect kinds (section 2.3
  "External calls in a business flow").

### 7.3 Database TLS (2026-11-26)

Every connection to Postgres (the request pool, the job pool, the control connection, the migration
runner, the owner connection of the planner and the install executor) goes through `zn-sql`, which
reads two settings of the libpq-style connection string (`key=value` pairs or a `postgresql://` URL's
query) before the driver parses the rest. Reason: audit 4.4; a non-local deployment sent the app,
owner and control passwords' SCRAM exchange and every row in clear text.

- **`sslmode`:** `verify-full` (TLS required, the chain verified and the certificate valid for the
  host name or address the string names; a server that answers without TLS is refused, never used in
  clear text) or `disable`. Left out, a database on this machine (`localhost`, `127.0.0.0/8`, `::1`,
  a Unix socket; with `hostaddr`, those addresses decide) gets `disable` and every other host
  `verify-full`, so production is verified by default and the dev and CI databases need nothing.
  `disable` for any other host is refused (`ZN-S370`): a deployment cannot go out in clear text by
  accident. `allow` and `prefer` (fall back to clear text), `require` (encrypts but trusts any
  certificate) and `verify-ca` (any host's certificate from the CA) are refused (`ZN-S371`). With
  TLS on, every server must be named by a TCP host name (`ZN-S375`, when the string is read): Postgres
  has no TLS on a Unix socket, and a `hostaddr` alone gives no name to verify the certificate for.
- **`sslrootcert`:** the CA certificates (PEM file) the server's certificate must chain to, for a
  database with its own CA; `system` or left out uses the system's root certificates (the image must
  carry the CA bundle, as for egress). A file that cannot be read or holds no certificate is
  `ZN-S372`; settings given twice or a string that cannot be read is `ZN-S373` (never quoting the
  string, which may hold a password); a TLS client that cannot be built is `ZN-S374`.
- **Stack:** rustls with the aws-lc-rs provider and safe default protocol versions (TLS 1.2 and 1.3),
  the same as `zn-egress`, wired into tokio-postgres's `MakeTlsConnect` in `zn-sql` itself (about 100
  lines of our own instead of a connector crate; deny.toml lets `zn-sql` use rustls, tokio-rustls
  and rustls-platform-verifier). Client certificates are not supported yet.
- **Bounded connect:** tokio-postgres applies `connect_timeout` only to the socket, so a server that
  accepts it and then stalls the TLS handshake or the sign-in would hang `Db::connect` forever.
  Opening a connection is bounded as a whole by `connect_timeout` (10 s when left out) times the hosts
  the driver may try, and fails with `ZN-S320` "timed out" (CLAUDE.md rule 18).
- **Tests:** the parsing, defaults and refusals are unit tests (`crates/zn-sql/src/tls/tests.rs`);
  `crates/zn-sql/tests/tls.rs` connects to the dev Postgres (which runs without TLS) through a TLS
  proxy with a CA made at test time: verify-full succeeds with that CA, and fails with another CA,
  with the system roots, for a name the certificate does not hold, and against the dev Postgres itself
  (it answers without TLS); a server that accepts the socket and never answers, with TLS or without,
  times out within the bound.
- **Follow-ups:** channel binding (`SCRAM-SHA-256-PLUS`, needs the certificate's signature hash);
  client certificates (`sslcert`, `sslkey`) when a deployment needs them; a CI job against a Postgres
  with TLS turned on once the image config allows it.

### 7.4 Post-quantum readiness (owner, 2026-12-16)

A quantum computer large enough would break today's public-key algorithms (RSA, elliptic curves) used for
key exchange and signatures; traffic recorded now could be decrypted later. Hashes and symmetric
ciphers only need their key sizes, which we already use. Where znova stands and what it must keep:

- **Key exchange we make:** every TLS connection znova opens (egress, Postgres) uses rustls with the
  `prefer-post-quantum` feature (section 7.2, 7.3): the hybrid classic plus ML-KEM exchange is offered
  first. Keep that feature on in every TLS client we add; a new TLS stack needs a decision that keeps it.
- **Unaffected:** Argon2id password hashes, session tokens stored as SHA-256, the planned per-tenant
  envelope encryption with AES-256 (section 7). Nothing to change.
- **Incoming HTTPS:** znova serves plain HTTP behind whatever terminates TLS in a deployment. When that
  front server is chosen (and in any deployment guide we write), it must offer the hybrid post-quantum
  key exchange (X25519 with ML-KEM-768, which current browsers already send); a front without it is not
  a supported setup.
- **Signatures, when we add any:** znova signs nothing today (no signed tokens, packages or updates). Any
  future signed format (module packages, update files, tokens, exports) names its algorithm in the
  format and verifies by that name, so we can move to a post-quantum signature (ML-DSA) or a hybrid
  without a migration. No algorithm is hard-coded as the only one.

### 7.5 Derived `Debug` never prints a secret (2026-12-18)

A derived `Debug` prints every field, so a type with a secret field writes `Debug` by hand, as `Token` does,
and leaves the field out (`finish_non_exhaustive`). Done for `Credential` and `NewSession` (password hashes),
`Enqueue`, `Leased`, `NewJob` and `Job` (payloads may hold user data) and the lease token; each has a canary
test over `{:?}` and `{:#?}`. `tools/check_repo.py` fails a derived `Debug` over a named field matching
`SECRET_FIELD` unless `file:Type` is in `DEBUG_SECRET_ALLOWED` with its reason: flags, counts, paths and column
names that only look like secrets. A bare `key` is not matched (model and field keys are everywhere) and a tuple
struct has no names to read; both stay a review item.

### 7.6 Stored secrets: design (2026-12-18, lead under autopilot; built in its own pull request)

Tenant secrets (API tokens for `call` destinations, AI provider keys, mail account passwords) were waiting on
the master key question, answered by the owner on 2026-11-25: on self-host the master key is a key file
(section 4 "Platform choices"). Section 2.3 "External calls in a business flow" (its "Credentials") already
fixed the contract: a secret is bound to the origins it may be sent to, storing it or changing its origins is
an admin action with an audit record, and egress attaches it only on a request to one of those origins. This
section fixes how it is stored, opened and rotated (reviewed as rev65).

- **Envelope encryption.** One master key (the key encryption key) per deployment, 32 random bytes. Each
  tenant has its own data key, 32 random bytes, stored only wrapped by the master key. Each secret value is
  sealed with its tenant's data key. Both seals use AES-256-GCM-SIV through aws-lc-rs's `RandomizedNonceKey`,
  which makes the random 96-bit nonce itself: nonce-misuse resistant, so a repeated nonce leaks only
  equality, never the key; with these small volumes the per-key limits never matter, and aws-lc-rs has no
  XChaCha. Random bytes for keys come from `aws_lc_rs::rand`, never `getrandom` (wrapped to zn-auth and
  rand). Symmetric only, so section 7.4 needs nothing more.
- **Dependency (rule 15).** aws-lc-rs is already built (rustls), but `deny.toml` lets only rustls,
  rustls-webpki and rcgen use it. The build PR adds a `zn-secret` crate, adds it to that wrappers list, adds
  a workspace entry with `default-features = false` and only the features used, and a `DEPENDENCIES.md` row.
  No other crate uses aws-lc-rs for this.
- **Format.** Every wrapped key and sealed value starts with an algorithm id byte (1: AES-256-GCM-SIV), then
  the nonce, ciphertext and tag, so a later algorithm (a FIPS-approved mode for a hosted deployment, or a
  KMS) is added beside it, never in place of it, as section 7.4 does for signatures.
- **Binding.** The associated data is a length-prefixed encoding that starts with a domain label per purpose
  (`zn-secret/wrap`, `zn-secret/seal`, `zn-secret/check`), so no two encodings collide. A wrapped data key
  binds the tenant id, the data key version and the master key version. A sealed value binds the tenant id,
  the name, the data key version, **the canonical origins list** (sorted, deduplicated, each one
  normalized) and **the canonical `uses` list** (sorted, deduplicated): changing a secret's origins or uses
  re-seals it, and either list edited in the database without the key fails to open, so neither binding
  (section 2.3's origins, nor the uses below) can be moved by a database-only attacker or a tampered backup. A ciphertext copied to another row, name or tenant fails to open; it is never decrypted
  into the wrong place. A database writer that rolls a whole row back to an earlier consistent state (an
  old value with its old origins) is out of scope for the cipher; only the audit chain catches it.
- **Origins.** For HTTP an origin is scheme, host and port, as in section 2.3. Mail passwords travel over
  SMTP or IMAP through `connect_checked`, never as an HTTP header; their origin is the same triple with the
  `smtp`, `smtps`, `imap` or `imaps` scheme, and egress checks it on the connection the same way.
- **Storage.** Two tenant tables in the framework schema, tenant-led keys, FORCE RLS like every other:
  `zn_tenant_key (tenant_id, version, wrapped, master_version, created_at)` and `zn_secret (tenant_id, name,
  origins, uses, sealed, key_version, set_at, set_by)`. Values are write-only: there is no read path, and
  the record API, export, search, embeddings, AI tools, the change log and realtime never carry `sealed`
  (rules 9, 10, 11); a read returns the name, origins, uses, when and by whom. Tenant export leaves values
  out.
- **Opening.** Only egress opens a secret, at send time. Rule 17 holds for batches: the claim step of a call
  job fetches the sealed rows of every distinct secret name its units need, with their tenant's wrapped data
  keys, in one statement, so a job of 1 unit and a job of 100 send the same count. The build PR composes
  that read into the claim transaction's existing select where it can (no new statement); where it cannot,
  each per-job total of section 2.3 grows by exactly 1 statement and 1 round trip, for 1 unit and 100, and
  the budget tests are updated with that reason. The sealed bytes wait in memory until the perform; each is
  opened just before its request, used once and dropped. No plaintext cache. A request whose origin is not
  among the secret's origins is refused before any byte is sent (section 2.3).
- **Who may use a secret.** An origin alone is not enough: any module's call to that origin, with a path a
  user can edit, could drive the tenant's account there. So a secret also lists its `uses`, the modules or
  call kinds allowed to name it; a call outside them is refused with a code. AI provider keys are used by the
  platform, never shown to a model or a tool, and only on behalf of a user who has the right to use AI; an
  AI-started call stays an action with its `ai:` level (rule 10).
- **Key file.** `ZN_KEY_FILE` names a file read at start: exactly 32 bytes, a regular file or a symlink to
  one (secret mounts are symlinks), whose target is owned by the server's user or root and not readable by
  others; refused otherwise, with a code. `zn secret keygen` writes a correct file (no hand-written hex,
  no trailing newline). The key never sits in the environment, a log or `Debug`.
- **Memory.** Only the aws-lc-rs key objects are kept (their C context is cleansed when dropped), and the
  buffer the key file was read into is zeroed by hand. Opened values are dropped right after use, but the
  copies made into `http::HeaderValue` and the TLS buffers cannot be zeroed: this is best effort, said
  plainly. The operations guide asks for core dumps off (`LimitCORE=0`) and encrypted swap.
- **A wrong or missing key.** A key check value (the `zn-secret/check` label sealed under the master key)
  lives in the control database, one row per master key version, outside the tenant tables (it holds no
  tenant data, so rule 8 is untouched). The first instance to start inserts it if absent and then re-reads
  it, so two instances first starting with different key files cannot both win: the loser finds a check it
  cannot open. At start a key that does not open its version's check refuses every secret use with its own
  code (from the kept range `ZN-G840`-`G869`) instead of failing per call. Without `ZN_KEY_FILE` the server
  still starts; calls that need a secret, and `zn secret` commands, are refused with a code. Losing the key
  file loses every stored secret, so the operations guide says to back it up apart from the database.
- **Master key rotation**, in three phases so no instance ever meets a key it does not have: (a) every
  instance is given the new key as accepted (a second key file) beside the current one and reports both
  versions; (b) only then does `zn maintain` rewrap each tenant's data key under the new version, paged by
  tenant, each row a conditional update on its old master version (a tenant created or a data key made
  while it runs is wrapped under the new version); completion is proven by a count of rows
  still on the old version, read through the reviewed cross-tenant set (decisions 7.1; tenant ids and counts
  only) or the maintain connection, and phase (c) is refused until it is zero; (c) the old key is removed.
  Nothing re-encrypts values.
- **Data key rotation.** A tenant's data key is rotated by sealing each of its secrets again under a new
  version, paged, each row a compare-and-set on `(key_version, set_at)`, so a page never writes an old value
  back over one an admin just set. Old versions are kept until no secret uses them. Both rotations are
  resumable and leave an audit record.
- **Moves and deletes.** A tenant or cell move rewraps the data keys under the target's master key, never
  through plaintext values. Deleting a tenant deletes its data keys, which crypto-shreds its secrets in the
  live database; copies in backups stay openable until the master key is rotated, and the operations guide
  says so. The restore drill (routine RO7) opens a secret after the restore.
- **Later: a KMS.** Wrap and unwrap sit behind a trait, so a hosted deployment can use a KMS instead of the
  key file. An unwrap there is a network call, so that mode needs a bounded data key cache (a timeout, a
  limit and a fair share, rule 18), a deliberate exception to "no plaintext cache" decided when it is built.
- **Limits** (rule 18, named settings with tests at the limit): the value size (`ZN_SECRET_MAX_BYTES`, 8
  KiB), origins per secret (`ZN_SECRET_ORIGINS`, 16), uses per secret (`ZN_SECRET_USES`, 64) and the name's
  length (`ZN_SECRET_NAME_BYTES`, 128). The number of secrets per tenant is not capped (data is never
  capped; the list pages by name).
- **Who manages them.** Setting, changing origins or uses, rotating and deleting need a dedicated right in
  the role model, never implied by record rights; every such action writes an audit record (the audit table
  this slice adds is the general one status Next item 21 lists, so password and session admin actions use it
  too). `zn secret` commands are rate limited like sign-in.
- **Metrics** (rule 20): secrets opened, refusals by code, and rewrap progress (rows left on the old master
  version), per endpoint and job kind, never per tenant label.
- **Design toolkit** (rule 21, section 12): cache: none, because a plaintext cache is a store of secrets in
  memory and an open costs one AES operation, while the read is already composed into the claim; idempotent:
  setting the same value and origins twice leaves one row and one current version; rate limit: `zn secret`
  and the admin endpoints; backpressure and fair share: opening runs inside the call job's existing slots;
  consistency: the compare-and-set rotations above; no new queue, index or shard.
- **Tests the build PR brings:** a canary value never appears in a log line, `Debug`, an error, a panic, an
  export, the change log, realtime or an answer; a sealed value moved to another tenant or name fails to
  open; origins or uses edited in SQL make the open fail; a wrong key file, a loose mode and a bad length are refused
  at start, and two instances racing first start with different keys end with one check value; an
  off-origin request, an off-origin redirect and a call outside the secret's uses carry no secret; a held or
  suspended tenant's calls open nothing; a job of 1 unit and a job of 100 send the same count; a master
  rotation resumes after a stop and phase (c) is refused while rows remain; a data key rotation never
  overwrites a value set meanwhile.
- **As built, slice 1** (2026-12-18, branch `feat/zn-secret-store`; slices 2 and 3 in status). Choices the
  design left open, decided here: the master key's version comes from `ZN_KEY_VERSION` (1 by default, a
  file of exactly 32 bytes has no room for it); the key file may be read by its group (secret mounts use one)
  but never written by it (a group member could put their own key in place), and others get no permission
  at all (`mode & 0o027` refused, `ZN-G844`); it is opened with `O_NONBLOCK` (std has no constant, so the
  kernel's generic value on the Linux architectures listed in `keys.rs`, the flag left out elsewhere; a C
  binding crate is not worth one flag), so a FIFO swapped in after the kind check cannot block the start;
  the server loads it first thing, before the database and the schema wait, so a bad file refuses the
  start at once, and checks it against the stored value once the schema fits; a set `ZN_KEY_FILE` that is unusable refuses the start (`ZN-G841` to
  `ZN-G845`), an unset one starts without secrets (`ZN-G840`), a wrong key starts and refuses every use
  (`ZN-G846`); a secret's HTTP origins are `https` only, as tenant egress is (7.2); origins and uses are
  stored as JSON arrays of their canonical strings; the algorithm id leads the associated data the cipher
  authenticates, so a value relabelled with another id fails under that algorithm (done now, before a
  second algorithm could exist). The check table is `zn_secret_check (slot, master_version, check_value,
  created_at)`, granted to the control role only and in the start's isolation check; until rotation (slice
  3) it holds one row, keyed by `slot`, which may only be `current`: a start with another `ZN_KEY_VERSION`
  than the stored check's (often a typo) is refused, `ZN-G862`, instead of leaving a second check row that
  would never go away, and two first starts with different versions keep one row (the key decides, no
  race). Slice 3 keys the table by version when a second key can be accepted. Every `zn secret` database
  command needs the key, as above; `zn secret set` refuses a terminal standard input (`ZN-G863`), so a
  value is never typed where the screen or the shell's history keeps it. Budgets: set is one transaction
  in 2 round trips, `BEGIN` with the tenant and the data key ensured, then the row upserted with `COMMIT`:
  5 statements (a racing first key costs one statement more, once), atomic, so a failure keeps no data
  key without its secret (review rev68; the first build used two transactions, 8 statements); delete 4 in
  1; list 1 in 1; the batch fetch 1 statement (4 in 1 on its own, to be composed into the claim in slice
  2). The fetch has no cap on its names (rule 18: no fixed cap in code; review rev68 dropped a 10,000
  limit): the claim in slice 2 bounds the names by its own unit limits, and the names travel as one JSON
  parameter, which Postgres bounds itself. Not built yet: the rate limit
  on `zn secret`. The CLI runs with the deployment's database and key file credentials, which can write
  the tables directly, so a limit there would protect nothing; the limit lands with the admin endpoints
  in slice 2, counted from the audit records (shared across instances), with the dedicated right. The
  `Wrapper` trait is synchronous: the key file needs no I/O per call, and a KMS (a network call) brings
  its async form with its bounded cache.
- **As built, slice 2** (2026-12-18, branch `feat/secret-egress`; the egress half, the admin half waits for
  the audit table, section 7.7). The `zn.call` effect handler and its claim select do not exist yet (D3,
  status Next item 14), so this slice builds what they plug into and proves it on its own; D3 wires it:
  the claim's first wave carries `zn_secret::attach::fetch` for the distinct secret names of its units,
  `Batch::read` takes its answer, and the perform builds `zn_egress::HeaderValue::secret(batch.attach(name,
  use)?, template)` per request. Choices:
  - *The read rides in the claim's first wave* beside its own select, not composed into that select:
    the select is the model's compiled query, and folding a secret read into it would tie the secret
    tables to every model's select shape for one statement. Pipelined, it costs **1 statement and 0
    round trips**, the same for 1 name and 100, inside the design's allowance (one statement and one
    round trip at most). `tests/attach.rs` counts it on a stand-in claim wave (a compiled query-model
    select through `Db::open`, then `COMMIT`): 4 statements in 2 round trips alone, 5 in 2 with the fetch
    of 1 name or of 100.
  - *Where the open lives.* egress defines a `Secret` trait (name, `allows(origin)`, `open`) and zn-secret
    implements it over a fetched, still sealed row (`attach::Attached`); egress never depends on zn-secret,
    for the reason it does not depend on zn-sql (zn-sql's tests depend on egress; the reverse would be a
    cycle). Egress checks `allows` when it builds a hop's request, before the hop's breaker and slots
    (`ZN-G870`), and opens the value only once the hop has passed its breaker and holds its slots, right
    before the connection (review rev74): the plaintext never waits in a queue, and an open is counted only
    for a request that goes out. A refused open drops the breaker's pass unreported, so our own refusal
    never counts against the destination. Every refusal still comes before any byte or connection. The
    plaintext lives in an `Opened` (wiped when dropped; zn-secret moves its `Plain` into it without a copy)
    and the one buffer the header is assembled in (wiped right after); hyper's `HeaderValue` copy is marked
    sensitive and cannot be wiped (best effort, "Memory" above). No plaintext cache: a hop opens again (a
    same-origin redirect opens twice).
  - *Origins.* Egress hands `allows` the canonical `scheme://host:port` (the port always written), the
    form the stored origins take, so one spelling is compared; zn-secret's `tests/attach.rs` runs one list
    of spellings (case, a trailing dot, a written default port, IPv4 and IPv6 forms) through both. The first hop off the bound origins is
    `ZN-G870`. A redirect to another bound origin keeps the secret, even under the name `authorization`
    (the bound list is the admin's explicit allow list, narrower than the general rule that drops
    credentials across origins). A redirect off them is refused, `ZN-G871`, instead of dropping the
    header silently and following: nothing reaches the other origin and the caller learns why. A
    downgrade to `http` on a bound host is off them (bound HTTP origins are `https` only).
  - *Uses are checked in the open*, then the key, then the seal: `ZN-G872` a use the row does not list,
    `ZN-G873` no usable master key (`ZN-G840` or `ZN-G846` in the message), `ZN-G874` a seal that does not
    open (the store's code, such as `ZN-G848`), so a use widened in SQL passes the list and still opens
    nothing. One place for every refusal keeps them counted together. `ZN-G875` is a template without
    `{{secret}}` exactly once in header text, `ZN-G876` a value that cannot travel in a header (a line
    break, NUL or another control character; never shown). All are refusals (`is_refusal`).
  - *Metrics* (rule 20): `EgressStats::secrets` (`SecretStats`: opened, and refused by reason), rendered by
    the metrics source of the egress client as `zn_secret_opens_total` and `zn_secret_refusals_total{reason}`
    (`off_origin`, `off_redirect`, `uses`, `key`, `sealed`, `value`); they appear on the operator listener
    once the server holds an `Egress` (D3 step 2). The key state is there now: `zn_secret_key{state}` is 1
    for `absent`, `wrong` or `ready` (`Keys::state` through `AppState::keys`), 0 for the others.
  - *Limits* (rule 18): no new setting. A value is bounded by `ZN_SECRET_MAX_BYTES` when it is set, the names
    of one fetch by the claim's own units, opens by egress's request shares; a template is code (a call
    definition), checked for its placeholder.
  - *The first-key race* (review rev68): two first sets for a new tenant both succeed with one data key; a
    set whose ensure statement waits on another set's uncommitted first key and then sees neither row asks
    once more in the same transaction: 6 statements in 3 round trips (one statement and one round trip more
    than a set's 5 in 2), proven deterministically by holding the other key's transaction open until the
    set waits on it (a condition read from `pg_locks`, never a time).
  - *Tests*: zn-egress `tests/secrets.rs` (the value reaches its bound origin, asserted at the server; a
    same-origin redirect keeps and reopens it; a request refused its slot never opens; an origin outside, a redirect to another host and a
    downgrade to http send nothing more; each open refusal sends nothing; stats per reason) and
    `tests/secret_logs.rs` (the log canary, its happy line asserted); the redirect unit tests (another
    bound origin keeps it, a downgrade is refused); zn-secret `tests/attach.rs` (the budget above, uses and
    origins of real sealed rows, a widened use, no key, egress refusing a real secret off its origins, the
    race); zn-server `tests/secrets.rs` (the key gauge in each state) and the metrics unit tests (refusals by
    reason, no value or name in a scrape). Left for their callers: mail passwords over `connect_checked`
    (with the first mail account that stores one), and a held tenant's call opening nothing (the worker
    admits the tenant before the claim, tested with D3's handler).

- **As built, P1 fixes** (2026-12-18, branch `fix/secret-p1`; P1 of the code review of 2026-12-18b, each
  checked in the code by the lead). Three holes, closed:
  - *Data keys append-only for the application role.* `sql-0005-secrets` created `zn_tenant_key` with the
    plain tenant grants, so `zn_app` held `UPDATE` and `DELETE`: a sandbox escape or a leaked
    `ZN_DATABASE_URL` could overwrite or remove every tenant's wrapped key, destroying every stored secret
    at once (the values stay sealed under a key nobody has). The application path only reads keys and adds
    one (`ensure_key` is `INSERT ... ON CONFLICT DO NOTHING`, which needs no `UPDATE`), so a new framework
    migration, `sql-0006-secret-keys-append-only` (`zn_sql::secret::keys_append_only`), revokes both with
    `DdlOp::AppendOnly`; `sql-0005` is applied and stays as it is. Section 5: one `REVOKE`, metadata only,
    holding only `ACCESS SHARE` on the table (measured on Postgres 18 in review rev80; no reader or writer
    waits; `DdlOp::lock` still classes it `ShareUpdateExclusive`, an upper bound), one transaction with its ledger row, idempotent,
    R0; nothing to backfill or contract. The secret's foreign key to its data key (restricted) is checked by
    Postgres as the key table's owner, so inserting a secret needs no more right on the key table. What
    needs `UPDATE` or `DELETE` on data keys later runs on the owner connection of `zn maintain` (rule 19:
    the planner, the install executor and `zn maintain` alone use owner connections): rewrapping under a
    new master key (rotation phase b, its conditional updates), removing a deleted tenant's keys
    (crypto-shredding) and removing a data key version no secret uses. `zn_secret` keeps `UPDATE` and
    `DELETE` for the application role: a set replaces a value whole (an upsert, `ON CONFLICT DO UPDATE`,
    which needs `UPDATE`), a delete is a user action, and a data key rotation re-seals rows in place by
    compare-and-set. What a stolen application credential can do there is overwrite or delete a value
    (one secret lost, as an admin's delete would), never read, forge or move one (no key; the binding of
    tenant, name, origins and uses); the audit records of the admin half (AUDIT-1) are where such writes
    show. Tests: zn-secret `tests/store.rs` (as `zn_app`, `UPDATE` and `DELETE` of a data key answer
    `42501` and `INSERT` and `SELECT` still work; set, list, fetch, open and delete still work; the upgrade
    from `sql-0005` alone with a secret stored, then the current lists twice: the first run applies
    `sql-0006` (and `sql-0007` since #102), the secret still opens, the second run applies nothing), zn-server `tests/secrets.rs`
    (both migrations on a database with tenants, a second run applies nothing) and the unit test of the
    rendered statement.
  - *The `zn secret` commands never store the key check.* They called `Keys::start`, whose check inserts
    the check value when none is stored, so the first command run anywhere with any key file (an
    operator's laptop) fixed that key as the deployment's, and the real server then refused every secret
    use (`ZN-G846`). Now only the server's start stores it (`Keys::check` through `Keys::checked`); the
    commands use `Keys::start_verified` and `Keys::verify`, which read it through
    `Control::stored_secret_check` (one statement, writes nothing) and refuse with `ZN-G864` while none is
    stored, with the hint to start the server once with the deployment's key file; a stored check the key
    does not open is `ZN-G846` and another version's `ZN-G862`, as at the start. The hint names only the
    server start: `zn migrate` does not load the key file (it runs on the owner connection and never
    opens a secret), and making it store the check would bring back the same hole for whoever runs it
    with another file. Tests: zn-secret `tests/store.rs` (verify with none stored refuses and stores
    nothing, then judges like the start; the application role cannot read the check) and zn-cli
    `tests/secret.rs` (set, list and delete before any start refuse with `ZN-G864`, with the deployment's
    key file and another one, and store nothing; the start's path then stores it; another key file is
    `ZN-G846`). A gate keeps it so (#124): `tools/check_repo.py` `check_key_check_store` fails on
    `Keys::checked` (through `Keys`, any alias of it or a qualified `<Keys as ..>::` path) in any member's
    `src/` outside test code, except in the files of `KEY_CHECK_ALLOWED` (today only
    `crates/zn-server/src/lib.rs`, the server's start), and a stale entry there fails too.
  - *The isolation list follows the migrations*: section 7.1, the bullet of that name.
  - *The check append-only for the control role* (review 2026-12-19, which ran the `UPDATE` as the control
    role): `sql-0005-secrets`
    granted the control role `UPDATE` and `DELETE` on `zn_secret_check` with its control table grants,
    though the start only stores the check once (`INSERT ... ON CONFLICT DO NOTHING`) and reads it. A leaked
    control credential could wipe or overwrite it, so every later start answered `ZN-G846`, or a check
    stored under another key let that key in. Migration `sql-0007-secret-check-append-only`
    (`zn_sql::secret::check_append_only`) revokes both with `DdlOp::AppendOnly`, as `sql-0006` does for the
    data keys: one `REVOKE`, metadata only (only `ACCESS SHARE` on the table, as rev80 measured for
    `sql-0006`), one transaction, idempotent, R0, nothing to backfill or contract.
    Rotation (slice 3) will change the check on the owner connection. Tests: the rendered statement (zn-sql),
    zn-server `tests/secrets.rs` (as the control role the check is stored and read, `UPDATE` and `DELETE`
    answer `42501`; all three migrations on a database with tenants, a second run applies nothing; the
    release before `sql-0007` with a check stored, where the control role may still update it, then
    `sql-0007` alone, the check kept and `UPDATE` and `DELETE` refused) and the
    zn-secret upgrade from `sql-0005` alone (the first run applies `sql-0006` and `sql-0007`).
- **Derived keys** (planned with section 7.8, build step 4). `Keys::derive(label)` returns a 32-byte key for
  one purpose: HMAC-SHA256 under the master key over a domain label (`zn-files/link/v<epoch>` is the first),
  the expand step of HKDF with one block, through aws-lc-rs. The master key never leaves zn-secret, a derived
  key is held in a type with a hand-written `Debug` (section 7.5), and a label names its purpose and version,
  so no two uses share a key. A master key rotation derives under the current and the accepted key, so links
  verify under either until the old key is dropped.
### 7.7 Audit log and time partitions: design (2026-12-18, lead under autopilot; built in its own pull requests)

Rule 19 asks every admin action to leave an audit record. Today only the hold release has one
(`zn_tenant_hold_release`, section 2.3 "Held tenants"), `zn tenant token --reset-password` writes stderr only,
and section 7.6 and status Next item 21 wait on a general table. Section 3 "Time-partitioned framework tables"
(owner, Q2) and section 8 "Partition maintenance" already fixed that the audit log is range-partitioned by time
from its first migration, that partitions are made ahead and that retention drops them; section 7 fixed that it
is hash-chained. Nothing partitioned is built yet, so the partitions come first. This section fixes how
(reviewed as rev67).

**Slice 1: time partitions** (zn-sql, zn-install, zn-cli, zn-server). As built: a partitioned table and its
partitions are zn-sql `DdlOp`s (`CreatePartitioned`, `CreatePartition` and the index, detach and drop ops)
that framework migrations and the partition run use; the zn-schema planner does not plan them.
- *DDL.* The planner gains a range-partitioned framework table (`PARTITION BY RANGE (at)`, the partition key
  in every unique key; no foreign key to or from a partitioned table) and its monthly partitions
  (`<table>_pYYYYMM`, bounds on the first day of a month in UTC). Indexes follow section 3 "Indexes on
  partitioned tables" (`ON ONLY` the parent, `CONCURRENTLY` per partition, `ATTACH`). No DEFAULT partition
  (section 8).
- *Making a partition without blocking writers.* `CREATE TABLE ... PARTITION OF` takes an `ACCESS EXCLUSIVE`
  lock on the parent, so a partition is made as a plain table `LIKE` the parent with a `CHECK` matching its
  bounds, its rights revoked and FORCE RLS with the policy set, then `ATTACH PARTITION` (a `SHARE UPDATE
  EXCLUSIVE` lock on the parent; the `CHECK` spares the scan), all in one transaction, so no role can write
  into the plain table before it becomes a partition; then the `CHECK` is dropped. As built: the `CHECK` is
  named `zn_partition_bounds` (check names are per table, so one name serves every partition) and is dropped
  by the last statement of the same transaction, after the `ATTACH`, so a partition is made whole or not at
  all. Every object of a partition is named after its parent's object plus the partition's `_pYYYYMM`
  (its primary key and indexes are made in that transaction, empty, so `ATTACH` attaches them instead of
  naming its own); a parent table, primary key or index name is therefore at most 55 bytes (`ZN-M151`).
- *Rights and row-level security per partition.* Postgres checks rights and policies on the parent for a
  query through the parent, and on the partition for a query that names it. So every partition revokes all
  rights from the application role (rows are reached only through the parent, whatever default privileges
  say) and carries FORCE RLS with the tenant policy as a backstop. The isolation check covers every
  partition; a test proves a direct `UPDATE`, `DELETE` or `SELECT` on a partition answers `42501`.
- *Detaching.* `DETACH PARTITION ... CONCURRENTLY` cannot run in a transaction block and leaves the partition
  "detach pending" if a lock wait or a crash stops it; only one may be pending per parent. So detaches run as
  single autocommit statements under the session-level migration lock, and every run first finishes any
  pending detach with `DETACH PARTITION ... FINALIZE` (tested by stopping one half way). A detached
  partition is then dropped. As built (rev71): a run makes the months ahead of every table first, and only
  then, per table, finishes a pending detach, makes indexes and expires partitions, going on past a failed
  step and reporting every one; `FINALIZE` waits for every older snapshot, so under steady long transactions
  it may fail on run after run, and it must never keep next month from being made. A finished detach is
  dropped only once past the run's retention (an install run has none and drops nothing; `zn maintain`
  drops it later), in month order with the partitions it detaches. Every partition is marked when it is
  made (`COMMENT ON TABLE ... IS 'znova time partition'`, in the same transaction), and the drop guard
  refuses a table that is still a partition or lacks the mark (SQLSTATE `ZN153`, read as `ZN-M153`), so a
  plain table that only holds a partition's name is never dropped. A new partition also asserts, in its
  transaction, that its rights list holds only its owner: default privileges that grant it to another role
  refuse it (`ZN-M153`) rather than being revoked silently. Fail-closed by the lead's decision (rev71
  re-review): a silent revoke would quietly undo an operator's explicit default privileges, the refusal
  names the cause, `zn maintain` reports `ZN-C721` weeks before a table runs short, and production code
  sets no default privileges.
- *Indexes on a live parent (rev71).* `CREATE INDEX ON ONLY` the parent takes `SHARE`, which queues writers
  behind it, so it runs with `SET LOCAL lock_timeout` at `ZN_INSTALL_PAGE_LOCK_MS` (500 ms) and at most four
  tries 200 ms apart, doubling, jittered by half; then it gives up, reports it, and the next run tries again.
  A writer waits at most the short lock wait, once per try of each new index. While a parent index is not
  valid, every attached partition gets its index before expiry, the expiring ones included, so detaching
  them never leaves the parent's index invalid; and while one is invalid, a table whose index step failed
  in the run expires nothing: dropping a partition that failed its build would leave every remaining
  partition attached and valid, no later run would `ATTACH` again, and only an `ATTACH` makes Postgres
  validate the parent's index. A parent index found invalid with every partition's index attached (such
  a drop by hand, or before this rule) is reported as `ZN-M153`, naming the fix: drop it and run again.
- *Statement timeout (rev71, rule 18).* The owner connection runs without a statement timeout (migrations
  may backfill for long), so a partition run sets `ZN_PARTITION_STATEMENT_MS` (60,000, 1,000 to 3,600,000,
  `ZN-M156`) for the session and puts none back at the end: it bounds the catalog reads, making a partition,
  attaching an index, `FINALIZE`, `DETACH ... CONCURRENTLY` and the drops (a step past it fails alone).
  `CREATE INDEX CONCURRENTLY` runs without it by design: it takes as long as its partition needs and blocks
  no writer. No install setting fits (the page settings bound one recompute page, far shorter), so it is a
  setting of its own. A run with nothing to do sends four statements in two round trips (rule 17, lead's
  target): the `SET`, the state read and the index read go out together in one wave, then the reset. The
  index read asks for every relation named like a declared index or like it with a `_pYYYYMM` suffix, so it
  needs nothing from the state read. Folding it into the state statement was not taken: the partitions'
  index names would have to be rebuilt in SQL from the Rust naming rule, a second place that rule lives,
  for a statement saved in a round trip already shared. The reset cannot join the wave: it must follow
  the work.
- *Install runs fail only on a missing month (rev71).* An install run fails only when a table is left
  without the partition of the current or the next month (rows would have nowhere to go). Every other failed
  partition step (a detach that cannot finish, an index, an expiry) is logged, kept in
  `Outcome.partitions` and written to stderr by `zn migrate`, and the run goes on: the schema step has
  already committed, and a maintenance hiccup must not block deploys; the next run or `zn maintain` tries
  again.
- *Ahead and behind.* Every install run and `zn maintain` make the partitions for the current month and the
  next `ZN_PARTITIONS_AHEAD` (3, 1 to 24) months of every partitioned table, idempotently. Retention per table
  is a named setting (the audit log's below); `zn maintain` detaches and drops partitions wholly past it,
  oldest first, one at a time.
- *`zn maintain`.* A one-shot command on the owner connection (rule 19: the planner, the install executor and
  `zn maintain` are the only owner paths), scheduled by the operator (section 8). It waits for the migration
  lock like a migration (`ZN_MIGRATION_LOCK_WAIT_MS`), writes its report (what it made, detached and dropped)
  to stderr and the audit anchors below to stdout as JSON lines, and exits non-zero on any failure.
- *Headroom.* The server reads the newest partition bound of each partitioned table every
  `ZN_PARTITION_CHECK_MS` (60,000, 1,000 to 3,600,000, jittered): one catalog statement on a reader of the
  tenant database (the catalogs live there, not in the control database; no tenant data). Under one month of
  headroom readiness reports degraded and `zn_partition_headroom_seconds{table}` (a fixed label set) alerts.
  As built: "under one month of headroom" means the partition of the current month or of the month after
  it is missing (so rows have nowhere to go now or once next month begins; both are checked, rev71); the headroom is read from the newest partition's name,
  never from bound text a session setting formats. Degraded readiness answers `200` with `"status":
  "degraded"` (lead, 2026-12-18): a partition shortage hits every instance at once, so a `503` would take
  them all out of rotation together; the gauge alerts instead.
- *Codes.* `ZN-M150`-`ZN-M159` (partition DDL and refusals), `ZN-C721`-`ZN-C729` (`zn maintain`, `zn audit`).

**Slice 2: the audit log** (zn-sql, zn-auth, zn-install, zn-server, zn-cli).
- *Tables.* `zn_audit (tenant_id, at, seq, kind, actor, via, subject, body, prev_hash, hash)`, primary key
  `(tenant_id, at, seq)`, partitioned monthly on `at`; `body` is `bytea`, never `jsonb` (which reorders and
  normalizes, so the stored bytes would differ from the hashed ones). `zn_audit_head (tenant_id, seq, hash,
  last_at)`, one row per tenant, with a low fillfactor (section 3 "Storage parameters"); it is made in the
  tenant's create transaction, and the first migration makes it for every existing tenant.
- *One way in.* The application role has `SELECT` on both tables (the head for verification, the log through
  the one access path, below) and no other right on them. Records are appended only by
  `zn_audit_append(body)`, a `SECURITY DEFINER` function owned by a role that is `NOLOGIN`, not a superuser,
  without `BYPASSRLS` and not the tables' owner (`ZN_AUDIT_ROLE`, `zn_audit` by default; the start is refused,
  with a code, unless it is fit, like `ZN_ACROSS_ROLE`), with a pinned `search_path` and `EXECUTE` the
  application role's only grant on it; signature changes and older definers follow section 7.1's definer
  rules. It takes only the body and derives `kind`, `actor`, `via` and `subject` from it (a body that does not
  parse or lacks a field is refused with a code), so the columns can never disagree with what is hashed. It reads the tenant from `zn.tenant_id`, so FORCE RLS still scopes it to the calling tenant (it
  is not one of the cross-tenant functions of section 7.1 and returns nothing but the new `seq`). It locks
  the tenant's head row, raises if the head is missing (so no action commits without its record), sets `seq`
  and `at` and computes the hash itself, so the application role cannot choose `at`, `seq` or a hash.
- *Hash.* `hash = sha256('zn-audit/1' || int8send(tenant_id) || int8send(seq) || int8send(at in microseconds
  since the Unix epoch) || int4send(octet_length(body)) || body || prev_hash)`, every piece `bytea` of fixed
  or stated length, so no two inputs collide and no session setting (time zone, date style) changes it.
  The first record's `prev_hash` is 32 zero bytes. `sha256` is built into Postgres (no dependency).
  The hash is one immutable SQL function, `zn_audit_hash(...)`, used by the append, the backfill and
  verification alike, so it has one definition.
  `at = greatest(clock_timestamp(), last_at)`, so it never goes back; a forward jump past the partitions
  made ahead fails the insert with a code (no DEFAULT partition), and one within them is reported by
  verification as a record from the future.
- *Body.* The exact canonical JSON bytes of every field of the record: `kind`, `actor`, `via`, `subject` and
  the kind's detail. `kind` is a framework name (`password.set`, `password.reset`, `session.revoke`,
  `user.create`, `user.roles`, `user.disable`, `secret.set`, `secret.origins`, `secret.uses`, `secret.delete`,
  `secret.rotate`, `key.rewrap`, `tenant.hold_release`, `module.install`; a new kind is added in code with its
  test). A body never holds a secret, a token or a password, even hashed (rules 11, 19; a canary test per
  kind).
- *Personal data.* A body holds ids and framework names only: `actor` a user id, `subject` a model and id or
  a framework name, never an email, a login or a person's name. The one exception is `via` `cli:<operator>`,
  the operator's login name on the machine, as the hold release already keeps it. The chain is never edited:
  an erasure request removes or anonymizes the person's record elsewhere, which leaves the ids here
  pseudonymous. The basis for keeping the log is the operator's legitimate interest in security records; the
  default retention below is a common bookkeeping period, and operators set their own.
- *Round trips and ordering* (rule 17). The action sends `zn_audit_append` as its own statement, pipelined
  last in the action's own wave: one statement more, no round trip more, and the head lock is always the last
  lock the transaction takes (never mixed into one statement's data-modifying CTEs, whose order Postgres
  does not fix, so two admin actions of one tenant cannot deadlock on it). An admin transaction touches one
  tenant only. Each audited action's budget test states its new count with that reason. No action without
  its record and no record without its action.
- *Verification* (`zn audit verify [--tenant <host>]`, on the application role under row-level security, a
  tenant at a time, in one `REPEATABLE READ` snapshot that reads the head first and walks up to its `seq`, so
  concurrent writers cause no false break). Set-based and paged by `(at, seq)`, `ZN_AUDIT_VERIFY_PAGE`
  (10,000, 100 to 100,000) rows a statement: each row's hash recomputes from its own fields; each column
  equals its field in the body (so an edited `kind`, `actor`, `via` or `subject` column breaks it); each
  `prev_hash` equals the previous row's `hash` (`lag()` within the page, the boundary carried over); `seq`
  rises by exactly one; the last row matches the head. After retention the walk starts from the first kept
  row's stored `prev_hash`. A break is reported with its `seq`, `at` and a code, never the body. No hashing
  in Rust.
- *Anchors.* The chain catches an edited, removed or reordered row, not a database owner who rewrites a whole
  tail. So `zn maintain` writes every tenant's head `(tenant id, seq, hash)` to stdout, one JSON line each, for
  the operator to ship off the database host (the operations guide says so); `zn audit verify --anchor
  <line>` checks the chain still passes through it. The tenants are paged through the reviewed cross-tenant
  listing (section 7.1, tenant ids only) and each head is read under that tenant's row-level security, the
  reads pipelined: O(tenants) only in `zn maintain`, never per request. Anchors are metadata (a tenant id and
  how many records it has), no row data. An anchor older than retention is retired. A rewritten tail is
  caught at the next anchor check; between anchors it is not, and this section says so.
- *Restore.* A point-in-time restore rewinds the chains behind anchors already shipped. The restore runbook
  bumps `restore_epoch` (section 3 "Change log and history"), anchors carry the epoch, and `zn maintain`
  re-anchors after a restore; the restore drill (routine RO7) verifies every chain after the restore.
- *Retention and deletes.* `ZN_AUDIT_KEEP_MONTHS` (84 by default, 1 to 1,200): partitions wholly older are
  dropped by `zn maintain`. A tenant's rows go with the tenant on the owner path that deletes it (the install
  executor), never through the application role.
- *Reading* (rule 9). A read-only framework model, `zn.audit`, read through the one access path with a
  dedicated right (`audit.read`) that no role has by default; without it every read answers like a missing
  record. Filters on `kind`, `actor`, `subject` and time, each with its index (rule 18:
  `(tenant_id, kind, at, seq)`, `(tenant_id, actor, at, seq)`, `(tenant_id, subject, at, seq)`, so keyset
  ties need no sort); the list pages by `(at, seq)` keyset, never capped. AI reads it only as the calling user
  with that right; there is no write path to expose (rule 10). The audit log is not a source of the change
  log: appends are not record changes and reach no consumer.
- *What writes it.* zn-auth's admin actions (password set and reset, session revoke of another user, user
  create, roles and disable); the hold release (the same transaction as today, one statement more, its budget
  restated); `zn tenant token --reset-password` (`via` `cli:<operator>`; the stderr warning stays); the
  install executor once per tenant and run (`module.install` with the module versions, in the run's last
  transaction of that tenant). Section 7.6's secret actions write it when that slice lands. Creating and
  deleting a tenant leave no tenant chain to write to (it does not exist yet, or no longer), so they wait for a
  control-side record, kept as a follow-up (designed in section 7.10, "The control audit record").
- *The hold release table.* The first migration makes the monthly partitions from the oldest `released_at`
  onward, then copies every `zn_tenant_hold_release` row into the chain in `released_at` order (seq 1 upward,
  their original times), one tenant at a time under the migration lock, before any new record, with the hash
  from `zn_audit_hash` like every append; retention then applies to them like
  any record. A later release retires the old table (a soft drop, section 5).
- *Moves and export.* Tenant export carries its chain and the importer verifies it; a tenant move makes the
  target's partitions from the source's oldest month first and keeps the chain as it is (tenant ids survive a
  move, and they are in the hash).
- *Limits* (rule 18): `ZN_AUDIT_BODY_BYTES` (16,384, 1,024 to 1,048,576): a body over it refuses the action
  with a code and rolls back, never truncated; every kind's inputs are bounded, and a test proves the largest
  body of each kind fits under the default. The number of records is never capped.
- *Metrics* (rule 20): `zn_audit_writes_total{kind}` (a fixed label set); verification breaks and anchors
  written, from `zn audit verify` and `zn maintain`; never a tenant label.
- *Codes.* `ZN-A560`-`ZN-A579` (audit writes, a missing head, the body limit, a forward clock jump,
  verification breaks).

**Design toolkit** (rule 21, section 12): partitioning by time (retention by dropping partitions, never a
`DELETE`; each partition's indexes small); locking: one row lock per tenant orders its chain, always the last
lock of a short admin transaction; consistency: the record and its action commit together; idempotency:
making partitions, finishing a pending detach and the backfill can each run again; integrity: the hash
chain, anchors shipped off the host and one definer as the only way in; cache: none; queue and shard: none
new; a fair share: audit writes ride their action's slot.

**Tests the build PRs bring.** Slice 1: partitions made ahead at install and by `zn maintain` without
blocking a writer on the parent, a second run changes nothing; a pending detach is finished by the next run;
an expired partition detached and dropped while a writer inserts into the current one; no DEFAULT partition;
direct `SELECT`, `UPDATE` and `DELETE` on a partition answer `42501` and isolation holds on every partition;
under a month of headroom readiness is degraded; the upgrade test. Slice 2: every audited action writes
exactly one record in its own transaction (a refused action writes none; a missing head refuses the action);
the application role cannot insert, update or delete a record or touch the head (`42501`); 100 concurrent
admin actions of one tenant give seq 1 to 100 with no gap, fork or deadlock; an edited body, column or
`prev_hash`, a removed row and a reordered pair each break verification at the right `seq`, and concurrent
writers during a verify cause none; a rewritten tail fails `--anchor`; the hash is the same under another
session time zone and date style; a body canary per kind never appears; an unreadable audit answers like a
missing record; the backfill keeps every release and makes its old partitions; each action's statement budget
restated and exact; a page of 1 and of 100 records read with the same count.

### 7.8 Files: design (2026-12-20, lead under autopilot; built in its own pull requests)

The owner's brief for the platform milestone (2026-12-20) asks for a proper filestore: a storage driver with at
least local disk and any S3-compatible service chosen by operator settings, content-addressed and deduplicated,
streamed and never a whole file in memory, size limits as settings, files reachable only through the one access
path, garbage collected when unreferenced, and backed up with the database. The owner's file safety notes add:
the type checked from the content, virus scanning and previews in background jobs with a file pending until
clean, a separate serving origin with `Content-Disposition`, `nosniff` and a strict CSP, path traversal in names
refused, zip and image bombs refused, SVG and rich text sanitised server-side with an allowlist, and a test per
guard that fails without it. The stack table ("Files"), section 10 ("Self-host file storage") and section 12
("Object storage", "CDN") already fixed S3-compatible storage through `zn-egress` as an operator destination,
local disk behind `zn-files` for self-host, never MinIO, Postgres keeping metadata and access, private files
through short-lived signed links. This section fixes the rest. Codes `ZN-F230`-`ZN-F249` (reserved in
`docs/error-codes.md`). Every choice below is the lead's recommendation under autopilot, with its reason.

- **The crate and the driver.** A new crate `zn-files` (planned in `docs/structure.md`) owns the store, the
  upload and download logic, type checks, names and the framework migration of its tables (`files-0001-tables`,
  as zn-jobs owns `jobs-0001-queue`); its SQL lives in zn-sql (rule 7), its HTTP in zn-egress (rule 12), its
  routes in zn-server. The driver is a trait the crate owns, with no third-party type in it:
  `put(key, source: Spool, len, sha256)`, `get(key, range: Option<Range>) -> ByteStream`, `head(key) -> Option<Meta>`,
  `delete(keys)` and `list(prefix, after)` (only for `zn files reconcile`). `put` takes the finished spool file
  (below), so every driver gets a known length and a known hash and can retry from the file. `Key` is built only
  inside the crate from a `TenantId` and a `BlobId` (`t/<tenant id>/<blob id>`, under an optional
  `ZN_FILES_S3_PREFIX`); no caller passes a string key, so a key can never come from a file name or a request.
  - *Local disk* (`ZN_FILES_STORE=local`): objects under `ZN_FILES_DIR`, directories `0700`, files `0600`;
    `put` renames the spool file into place after `fsync` of the file and of its directory (the spool must be on
    the same filesystem, checked at start by device id, `ZN-F245`), so a stored object is never a partial
    write and costs no copy; `get` opens, seeks and reads 64 KiB chunks; `delete` unlinks. The path is two
    integers joined by the crate, so traversal cannot be expressed. For one instance, or several on one shared
    mount.
  - *S3-compatible* (`ZN_FILES_STORE=s3`): any service speaking the S3 API with SigV4 (hosted or self-hosted;
    path-style addressing by `ZN_FILES_S3_PATH_STYLE` for services without virtual hosts). Its endpoint is an
    `Operator` destination (section 7.2: may be private or plain HTTP, never left on a redirect, may trust only
    its own CA through `ZN_FILES_S3_CA_FILE`), so its calls get egress's limits, shares, breaker and logs. An
    object up to `ZN_FILES_PART_BYTES` is one `PUT`; a larger one is a multipart upload of parts of one size fixed when the upload starts, never per file
    afterwards: from the declared `Content-Length` (`ZN_FILES_PART_BYTES`, raised to `ceil(length / 10,000)` when
    the file would need more than the 10,000 parts S3 allows), and for a chunked body with no length from
    `ceil(ZN_FILES_MAX_BYTES / 10,000)` at least `ZN_FILES_PART_BYTES`, so the part hashes taken on receipt stay
    valid whatever the body turns out to be. At most
    `ZN_FILES_PART_CONCURRENCY` parts in flight, each part retried up to 3 times with full jitter by re-reading
    the spool file, the upload aborted on failure. Every request carries a signed payload hash
    (`x-amz-content-sha256`): the whole file's for a single `PUT` (already computed on receipt), each part's for
    a multipart (computed on receipt beside the whole hash, since part boundaries are fixed by the part size),
    so the service checks that it stored the bytes we hashed, also over plain HTTP on a private network.
    `DeleteObjects` (up to 1,000 keys) where the service answers it, one `DELETE` per key where it answers
    `501`. The access key id comes from `ZN_FILES_S3_KEY_ID` and the secret from `ZN_FILES_S3_SECRET_FILE` (a
    file, like `ZN_METRICS_TOKEN_FILE`), held in a type with a hand-written `Debug` (section 7.5), never logged;
    the `authorization` header is sent as a sensitive egress header. No presigned URL is ever made, so the
    secret never signs anything that leaves the process.
  - *Egress streaming* is the one piece missing: egress sends a body in one piece and reads a response
    completely (body cap at most 256 MiB). The first build step adds a request body read from a file with a
    declared length and a streamed response whose body bytes are charged to the egress budget per chunk window
    instead of for the whole length, each chunk under the read timeout (codes from the kept streaming block
    `ZN-G828`-`ZN-G831`, this design's sub-range of the block shared with the AI egress work, which keeps `ZN-G832`-`ZN-G835`). Connection reuse waits for egress's pool (section 7.2); a multipart upload of a
    100 MB file opens 8 connections (create, 6 parts, complete), a cost measured when the S3 driver lands.
- **S3 signing: our own code.** Weighed honestly against section 10 ("write it ourselves under about 300
  lines, never for crypto or protocols"):
  - `object_store` (already named in `deny.toml` as wrapped by `zn-files`) is rejected: its `aws` feature pulls
    `reqwest`, which `deny.toml` bans, and brings its own HTTP stack that egress would have to replace. The
    `deny.toml` entry is replaced in the S3 pull request.
  - `rusty-s3` 0.12 is the serious candidate: sans-IO (it signs, we send through egress), BSD-2-Clause, an
    `aws-lc-rs` backend. Against it: four breaking releases in eight months (0.9.0 2026-03-30 to 0.12.0
    2026-11-18, crates.io, checked 2026-12-20), each a wrapper change under the 7-day cooldown; it needs `url`,
    which brings `idna` and its Unicode tables, plus `jiff` and, for its XML types, `instant-xml`; and its main
    value, presigning, is what we never do.
  - Ours: header SigV4 for the eleven calls the design needs: `PutObject`, `GetObject` (with `Range`),
    `HeadObject`, `DeleteObject`, `DeleteObjects`, `CreateMultipartUpload`, `UploadPart`,
    `CompleteMultipartUpload`, `AbortMultipartUpload`, `ListMultipartUploads` (the stale-upload sweep) and
    `ListObjectsV2` (`list(prefix, after)` for `files-restored` and `zn files reconcile`), about 400 lines
    (roughly 250 for the signing and the calls, 150 for the list answers): canonical request, string to sign, signing key derivation. The
    cryptography is not ours: HMAC-SHA256 and SHA-256 come from aws-lc-rs (already built as rustls' provider and
    wrapped by zn-secret; `zn-files` joins its wrappers list), which uses the CPU's SHA-2 instructions. The
    error-prone part is the canonical form, so it is proven against the published SigV4 test suite vectors and
    against a real S3-compatible server in CI (an Apache-2.0 licensed one, pinned by digest, never MinIO).
    The XML answers we read are `UploadId` (create), the error `Code` (any call, and a `200` body of
    `CompleteMultipartUpload` that is an error), the `DeleteObjects` `Deleted` and `Error` entries,
    `ListMultipartUploads` (`Key`, `UploadId`, `Initiated`, `IsTruncated`, `NextKeyMarker`,
    `NextUploadIdMarker`) and `ListObjectsV2` (`Key`, `Size`, `IsTruncated`, `NextContinuationToken`), read by a
    small bounded extractor (no DTD, no entities, a 64 KiB cap per answer, 1 MiB for a list page of at most
    1,000 entries).
  - Recommendation: our own code, recorded in the section 10 table as a reasoned exception (like the decimal
    core), with `rusty-s3` (default features off, `aws-lc-rs` on) as the fallback if ours grows well past its
    estimate or the vectors find a gap.
- **Content address, per tenant.** A blob is identified by the SHA-256 of its bytes within one tenant: unique
  `(tenant_id, sha256)`. Two uploads of the same bytes in one tenant store one object; the same bytes in two
  tenants are two blobs and two objects. Reason against deduplicating across tenants: whether an upload was a
  duplicate shows (the answer comes faster when the store write is skipped, and a known file is already
  `clean`), so tenant A could confirm that some other tenant holds an exact file, and for a document filled
  from a template with a few unknown values (a salary letter, a contract) guess those values by uploading
  candidates. Per tenant it also keeps tenant deletion, a tenant move between cells and per-tenant encryption
  (below) to one prefix. Within one tenant the same signal remains between users: a user who already holds the
  exact bytes can learn that an identical file exists somewhere in the tenant, never where or whose; accepted,
  since every answer is per upload (a fresh file id, the same shape) and the alternative is no deduplication.
  No endpoint ever takes a hash as input (no "upload by hash", no "do you have this"), so a guessed hash has
  nowhere to go. The one place a hash is compared is `If-None-Match` on a download, which carries the ETag
  (the SHA-256) of a file the caller already read through the one access path: it only answers `304` for that
  file and names no other blob, so it is no lookup by hash.
- **Tables** (framework migration `files-0001-tables`, tenant-led keys, composite foreign keys, FORCE RLS on the
  tenant policy, the application role's grants, as every planner table):
  - `zn_blob (tenant_id, id, sha256 bytea, size bigint, type text, state text, reason text, checked_at,
    scanner text, released_by, touched_at, created_at)`, key `(tenant_id, id)`, unique `(tenant_id, sha256)`.
    `size` is never negative; `sha256` is 32 bytes (checked); `state` and `reason` are `text` with named `IN`
    checks (section 5 "Planner shapes").
  - `zn_file (tenant_id, id, blob_id, name, type, model, field, created_by, created_at)`, key `(tenant_id, id)`, a
    foreign key `(tenant_id, blob_id)` to `zn_blob` `ON DELETE RESTRICT`, indexes `(tenant_id, blob_id)` and
    `(tenant_id, created_by, id)`. One row per upload: the name the uploader gave, the served `type` (the blob's sniffed type, or the subtype
    the name's extension picks within its family, below: kept here, never on the shared blob, so another user's
    `.txt` with the same bytes is never served as CSV), the field it was uploaded
    for (the model id and the field's stable key), who and when.
  - `zn_file_derived (tenant_id, blob_id, kind, derived_id)`: previews and the sanitised form of an SVG, which
    are blobs too; key `(tenant_id, blob_id, kind)`, `blob_id` `ON DELETE CASCADE`, `derived_id` `RESTRICT`,
    index `(tenant_id, derived_id)`.
  - `zn_blob_trash (tenant_id, blob_id, deleted_at)`, key `(tenant_id, blob_id)`, index `(tenant_id,
    deleted_at)`: collected blobs waiting for the delete delay (below).
- **A file field is a reference.** The planner stores a `file` field as `bigint` with a composite foreign key
  `(tenant_id, column)` to `zn_file` `ON DELETE RESTRICT` and the index `(tenant_id, column)` the planner gives
  every reference. Today it is a `jsonb` handle (section 5 "Planner shapes") that has never held a value: the
  record API refuses every write to it (`records/changes.rs`: "files are uploaded through the files
  endpoint"). The catalog maps each field key to one column named after the field
  (`zn_engine::physical::Catalog::column`) and the planner refuses a kind or storage change with `ZN-M021`, so
  the move is a framework storage change for `file` alone, announced as a physical naming contract change
  before build step 2 and made alone: the planner retires the empty `jsonb` column (soft drop, section 5) and
  adds the reference under a derived name `<field>__file` (the `__` keeps it apart from every authored name,
  which may not hold `__`), which the catalog records for the field key, so every later plan and read finds
  it; `ZN-M021` exempts exactly this one change (an installed `file` field whose column is `jsonb` and whose
  new storage is the reference), and any other kind or storage change still fails. Nothing is rewritten and
  nothing is locked beyond the usual `ADD COLUMN`; the upgrade test proves it (the release before with file
  fields installed, the plan, a second run changing nothing, the old column retired with no value to archive).
  Reason for a real foreign key over an id inside
  `jsonb`: integrity (a record never points at a missing file), a deleted record's reference goes away with it and the collector then finds the file unreferenced (a deleted record releases
  its files), an index per field for garbage collection, and `RESTRICT` as the last guard of every race with
  the collector. Record reads compose each file field's metadata into the screen's one statement (a join on
  `zn_file` and `zn_blob`, counted in the cell budget, rule 17): `{"id", "name", "size", "type", "state",
  "link", "previews"}` or `null` (`link` and previews' links in API and UI answers only, below); writes take the file id or `null`. Logic still never receives a file field
  (`ZN-E137`); `pii` applies to file fields as today.
- **Attaching a file.** A write may set a file field only to a file the caller uploaded for that same model and
  field less than `ZN_FILES_UNUSED_GRACE_S` ago, or leave it at the value it holds. Checked inside the write's
  wave by a `zn_guard` probe (section 8 "Waves"), so it costs no round trip. Anything else, another user's
  file, another tenant's id, an old file, a file of another field or an id that does not exist, is the same
  `422 ZN-F246` at the field's pointer (the same code answers an upload to an unknown, unreadable or unwritable field, `404`; rule 19: another's file answers like a missing one). Reason: without
  it a user who can write any record could attach a file id they cannot read (an HR document) and read it
  through their own record. A server-side duplicate of a record (later) copies file references by reading the
  source under the caller's scope, never through this rule. The upload applied the field's `max_bytes` and
  `mime` (checked by `zn check`, `FieldKind::File`), and attaching only to that field keeps them
  applied.
- **The upload path.** `POST /api/v1/files?model=<id>&field=<name>&name=<file name>` on the API origin, the raw
  bytes as the body (a browser sends a `File` as a fetch body; no multipart form to parse). In order:
  1. Admission, session and the caller's right to write that field (create or write on the model, the field
     writable, not computed or secret), all from caches: no statement. An upload to an unknown model or field, to one the caller cannot read, or to one
     they cannot write answers one way: `404 ZN-F246` with one text naming nothing (rule 9), the same code and
     timing as an unknown one, checked before the body is read. An upload slot (`ZN_FILES_UPLOADS`, a
     share per tenant `ZN_FILES_UPLOADS_PER_TENANT`, through `zn-fair`) or `503 ZN-F236` with `Retry-After` at
     once, never queued. A `Content-Encoding` on the body is refused (`415 ZN-F239`): nothing decompresses a
     request. The name is checked (below). A declared `Content-Length` above the limit is refused before a
     byte is read (`413 ZN-F231`).
  2. The body streams into a spool file (a directory of its own per instance under `ZN_FILES_SPOOL_DIR`, named by a random instance id made at start, `0600` files with random names) through a 64 KiB buffer,
     each chunk hashed (SHA-256 of the whole and, for S3 multipart, of each part) and counted: past the limit
     the upload stops with `413 ZN-F231`. The type and, for an image, its dimensions are read from
     the spool as it grows, until the header is found or `ZN_FILES_SNIFF_BYTES` is passed (a JPEG frame header
     behind large metadata, an ID3 tag, an office document whose `[Content_Types].xml` comes late). Past the
     cap nothing is refused: the file is stored `pending` with the provisional type
     `application/octet-stream` and the check worker decides, rejecting it (`type`) when the field's `mime`
     list does not hold what it finds. Spool bytes are reserved in 1 MiB steps against `ZN_FILES_SPOOL_BYTES`
     and its tenant share (`503 ZN-F237` when full). The spool file is removed on every exit path (a drop
     guard) and the instance's own directory emptied at start and removed at stop; the sweep never reads another instance's
     directory, so a spool dir on a shared mount is safe. The instance id is random at each start, so a restart
     leaves its old directory behind: only `zn maintain` clears the directories of dead instances (untouched for
     the upload timeout plus an hour).
  3. Wave 1, one round trip: `INSERT INTO zn_blob ... ON CONFLICT (tenant_id, sha256) DO UPDATE SET touched_at
     = now() RETURNING id, state`, and in the same statement (a data-modifying CTE built by zn-sql) the
     `zn_file` row when the blob is already stored. A hit ends here: nothing is written to the store, no spool
     `fsync`. A hit on a `rejected` blob writes no file row and answers `409 ZN-F241` with the reason; a hit on
     a `storing` blob (another upload of the same bytes in flight) goes on as a miss.
  4. A miss reserved the blob as `storing` (committed, so every object the store ever holds has a row first).
     The driver stores the spool file under the blob's key (local: `fsync` and rename; S3: `PUT` or multipart
     from the file, no `fsync` needed). Two uploads of the same new bytes at once both reserve the same row and
     both write the same bytes to the same key, which is harmless.
  5. Wave 2, one round trip: the blob `storing` to `pending`, the `zn_file` row, and the check job enqueued in
     the same transaction (keyed by the blob id), so a stored blob is never left without its check. Wave 2 is conditional: the blob update is `WHERE state = 'storing'`
     and the row must still exist, else it writes no file row and the upload is retried once as a miss (the collector
     may have taken a stalled `storing` row); an object it left is collected by the next pass.
  The answer is the file's metadata as a record read shows it (state `pending` or the blob's state).
- **Why through the server, not presigned uploads.** A presigned `PUT` straight to S3 would take the bytes off
  our listeners. Against it, and decisive: before anything is committed we must hash, count, sniff the type,
  read image dimensions and refuse; a presigned `PUT` lets the client send any size and any bytes (only a
  presigned `POST` policy bounds the length, and not every S3-compatible service supports it), the object key
  would have to be chosen before the hash is known (a staging key and a server-side copy per upload), the
  bytes would bypass the per-tenant shares, and the store would see plaintext (no encryption at rest of our
  own, below). Rule 9 also wants one path. Presigned downloads are rejected for the same reasons plus one: S3
  cannot add `nosniff` or a CSP to its answers. Bandwidth is the cost, bounded by the upload and download
  slots per process and per tenant; a deployment that outgrows it adds instances (uploads are one request on
  one instance, nothing else is local).
- **The download path and the files origin.** Bytes are served only on `ZN_FILES_ORIGIN`, a host of its own
  (required with a store; refused at start when it equals the API's host or any tenant host, `ZN-F245`, and
  refused by `zn tenant create`), routed by host on the same listener: that host serves only `GET` and `HEAD`
  of `/f/<link>` and reads no cookie (the session cookie is `__Host-`, so a sibling host never receives it;
  a separate registrable domain is recommended for SaaS).
  - *The link* is minted while a record read writes its JSON, so it costs no statement: `v1.<payload>.<mac>`,
    base64url, the payload holding the tenant id, the file id, the blob id, the user id, the disposition and
    the expiry (`ZN_FILES_LINK_TTL_S`), the MAC an HMAC-SHA256 under a key zn-secret derives from the master
    key with the label `zn-files/link/v<epoch>` (section 7.6 "Derived keys") (the master key never leaves zn-secret; a key rotation verifies
    under the current and the accepted key, section 7.6). Without `ZN_KEY_FILE` every files route answers
    `503 ZN-F230`. An unattached file's own link comes only from the upload's answer, to its uploader.
    Links are minted only in answers of the record API and the client it serves. A link is a bearer
    capability for its lifetime, so rule 11 keeps it out of everything else that carries a record read: AI
    prompts and tools, MCP, export, search, the change log, realtime and outbox payloads and mail bodies carry
    the file metadata without `link`; a later channel that needs the bytes asks for its own download as the
    calling user.
  - *A download* checks the MAC in constant time, the expiry, and the tenant's admission from the in-memory
    holds and suspended views (no statement), then reads one point statement under that tenant's row-level
    security: the file row still pointing at that blob, and the blob's state, size and type. A bad MAC, an
    expired link, a collected file and another tenant's ids are all the same `404 ZN-F242`, byte for byte.
    `pending` is `409 ZN-F240` with `Retry-After`; `rejected` and `unscannable` are `409 ZN-F241` with the
    reason. Bad links are allowed `ZN_FILES_BAD_LINKS_PER_MINUTE` per client network, then `429 ZN-F249`
    (as section 7.1 "Unknown tokens"). The link is a capability for its lifetime: the access check happened
    when the record read minted it, through the one access path, and the TTL is its staleness bound, as the
    principal cache's TTL is for sign-in.
  - *Answer headers*, each with a test that fails without it: `Content-Type` from the checked type (text with
    `; charset=utf-8`; anything we do not recognise `application/octet-stream`), `X-Content-Type-Options:
    nosniff`, `Content-Disposition: attachment` with an ASCII fallback `filename` and `filename*=UTF-8''`
    (inline only for raster images, audio, video and a sanitised SVG), `Content-Security-Policy:
    default-src 'none'; style-src 'unsafe-inline'; sandbox; frame-ancestors 'none'`,
    `Cross-Origin-Resource-Policy` (`same-site` when the files host shares the API's site, else
    `cross-origin`), `Referrer-Policy: no-referrer`, `Cache-Control: private, max-age=<seconds left>`,
    `ETag` (the SHA-256), `Accept-Ranges: bytes`.
  - *Ranges*: one range (`a-b`, `a-`, `-n`) answers `206` from a ranged store read; several ranges answer the
    whole `200`; an unsatisfiable one `416 ZN-F243`. `If-None-Match` answers `304`. The store's length must
    equal the blob's size or the answer is cut with `ZN-F248`, logged and counted.
  - Bytes stream in 64 KiB chunks from the store to the client under the listener's write timeout and minimum
    bytes (section 8 "Listener limits"), in a download slot (`ZN_FILES_DOWNLOADS`, a share per tenant).
- **Round trips** (rule 17; each counted in `tests/roundtrips.rs` when built): an upload that finds its blob,
  1 round trip (wave 1); a new blob, 2 (waves 1 and 2) plus the store's requests (1 `PUT`, or 2 plus one per
  part); a download, 1 point statement plus 1 store `GET`; a record read with file fields, the same statements
  as without (the join is composed in); attaching, 0 more (a guard in the write's wave); the link, 0. Sign-in
  and admission come from caches as on every route.
- **Limits** (rule 18; each a named setting with a checked range, `ZN-F245` outside it at start, and a test at
  its edge; defaults below, operators raise them; no data cap: the number and total size of a tenant's files
  is never limited, only one request's size and the resources in flight):
  - `ZN_FILES_MAX_BYTES` 268435456 (256 MiB; 1024 to 5 TiB): one file, and a field's `max_bytes` lowers it.
  - `ZN_FILES_UPLOAD_TIMEOUT_MS` 5400000 (90 minutes; 10000 to 86400000) for the whole upload request, and
    `ZN_FILES_UPLOAD_MIN_RATE` 65536 bytes a second over each 30 s window (1024 to 1073741824): slower is
    `408 ZN-F235`. The files route is exempt from `ZN_BODY_LIMIT_BYTES` and `ZN_REQUEST_TIMEOUT_MS` and
    bounded by these instead. Why 64 KiB/s and 90 minutes: a weak mobile or rural uplink sits near or below 2
    Mbit/s (256 KiB/s), and cutting off an honest user for a slow link is a data cap in effect (rule 18), so the
    rate stays low and the total timeout admits the largest default upload at that rate (256 MiB at 64 KiB/s is
    68 minutes, inside 90). Abuse stays bounded by the minimum rate, the tenant's upload rate and the
    concurrency limits.
  - `ZN_FILES_UPLOADS` 32 (1 to 4096) and `ZN_FILES_UPLOADS_PER_TENANT` 8 (1 to 4096, at most
    `ZN_FILES_UPLOADS`); `ZN_FILES_DOWNLOADS` 256 (1 to 65536) and `ZN_FILES_DOWNLOADS_PER_TENANT` 64 (1 to 65536,
    at most `ZN_FILES_DOWNLOADS`).
  - `ZN_FILES_SPOOL_BYTES` 4 GiB (64 MiB to 16 TiB) and `ZN_FILES_SPOOL_TENANT_BYTES` 1 GiB (64 MiB to
    `ZN_FILES_SPOOL_BYTES`), a tenant's share.
  - Start checks (`ZN-F245`, the server refuses to start): `ZN_FILES_MAX_BYTES` must arrive within
    `ZN_FILES_UPLOAD_TIMEOUT_MS` at `ZN_FILES_UPLOAD_MIN_RATE` (at the defaults 256 MiB takes 68 minutes at 64 KiB/s,
    inside the 90 minute timeout; a larger max size or a lower rate is refused at start until the operator raises
    the timeout), and `ZN_FILES_MAX_BYTES` may not exceed `ZN_FILES_SPOOL_TENANT_BYTES`, since one file must fit its own tenant's spool.
  - A tenant's upload rate (rule 19, expensive operations rate limited): `ZN_FILES_TENANT_UPLOADS_PER_MINUTE`
    600 (1 to 1000000) and `ZN_FILES_TENANT_UPLOAD_BYTES_PER_MINUTE` 4 GiB (1 MiB to 1 TiB), per process,
    counted as bytes arrive; past either, `429 ZN-F249` with `Retry-After`. A protection limit: what a
    tenant stores in all is never limited.
  - `ZN_FILES_PART_BYTES` 16777216 (5 MiB to 5 GiB), `ZN_FILES_PART_CONCURRENCY` 4 (1 to 16),
    `ZN_FILES_STORE_TIMEOUT_MS` 60000 (1000 to 3600000) per store request (`503 ZN-F244` after, and on an open
    breaker; a job meeting it finishes `Later`).
  - `ZN_FILES_LINK_TTL_S` 300 (10 to 3600), `ZN_FILES_BAD_LINKS_PER_MINUTE` 60 (1 to 60000).
  - `ZN_FILES_SNIFF_BYTES` 1048576 (4096 to 67108864), read from the spool, never held in memory.
  - `ZN_FILES_NAME_BYTES` 255 (1 to 1024), `ZN_FILES_UNUSED_GRACE_S` 86400 (3600 to 2592000),
    `ZN_FILES_DELETE_DELAY_S` 2592000 (30 days; 86400 to 31536000), `ZN_FILES_GC_PAGE` 1000 (10 to 10000).
  - Checks: `ZN_FILES_IMAGE_PIXELS` 64000000 (1 to 1000000000), `ZN_FILES_IMAGE_SIDE` 32768 (1 to 1000000),
    `ZN_FILES_IMAGE_FRAMES_PIXELS` 256000000 (1 to 4000000000) for all frames of an animation,
    `ZN_FILES_ZIP_ENTRIES` 10000 (1 to 1000000), `ZN_FILES_ZIP_UNPACKED_BYTES` 1 GiB (1 MiB to 1 TiB),
    `ZN_FILES_ZIP_RATIO` 100 (1 to 10000), `ZN_FILES_ZIP_DEPTH` 2 (0 to 8), `ZN_FILES_SVG_NODES` 100000
    (1 to 10000000), `ZN_FILES_SCAN` (`clamd` or `off`, default `off`), `ZN_FILES_CLAMD_ADDR` (`host:port`, no
    default, required with `clamd`, refused at start when missing; an `Operator` destination),
    `ZN_FILES_SCAN_MAX_BYTES` 268435456 (1 MiB to 4 GiB, at most the scanner's own stream limit, `ZN-F245`
    above it), `ZN_FILES_CHECK_TIMEOUT_MS` 120000 (1000 to 3600000),
    `ZN_FILES_WORKER_MEMORY_MB` 512 (64 to 16384).
  - The store: `ZN_FILES_STORE`, `ZN_FILES_DIR`, `ZN_FILES_SPOOL_DIR`, `ZN_FILES_ORIGIN`,
    `ZN_FILES_S3_ENDPOINT`, `ZN_FILES_S3_BUCKET`, `ZN_FILES_S3_REGION`, `ZN_FILES_S3_KEY_ID`,
    `ZN_FILES_S3_SECRET_FILE`, `ZN_FILES_S3_PATH_STYLE`, `ZN_FILES_S3_CA_FILE`, `ZN_FILES_S3_PREFIX`. Unset
    `ZN_FILES_STORE`: the server starts and every files route answers `503 ZN-F230`.
- **Codes** (`ZN-F230`-`ZN-F249`, all taken by this design): F230 files not configured; F231 too large; F232
  type not allowed for the field or the deployment; F233 name refused; F234 name's extension disagrees with the
  content; F235 upload too slow or past its timeout; F236 no upload or download slot; F237 spool full; F238
  image over its pixel or side limit; F239 encoded request body; F240 file pending its checks; F241 file
  rejected or unscannable; F242 link invalid, expired or its file gone; F243 range not satisfiable; F244 store
  unreachable or past its timeout; F245 a files setting out of range or inconsistent; F246 file cannot be
  attached or uploaded to (two statuses by design: `404` for an upload, `422` for an attach, one code so both
  read as the same refusal); F247 SVG or rich text cannot be sanitised; F248 stored object unlike its metadata; F249 a files rate limit passed
  (bad links from one network, or a tenant's upload requests or bytes per minute; the message names the
  setting).
- **Type from the content.** Our own sniffing table in `zn-files` (magic numbers and structure, a few hundred
  lines with a fixture per type; the `infer` crate was weighed and is not needed for an allowlist this short):
  PNG, JPEG, GIF, WebP, PDF, the zip family told apart by their entries (`[Content_Types].xml` for the office
  open formats, the `mimetype` entry for the open document formats, else zip), MP4 and QuickTime (`ftyp`
  brands), WebM, MP3, WAV, Ogg, SVG (an XML document whose root is `svg`), JSON, XML, and text (valid UTF-8
  with no NUL in the first 64 KiB). HTML and anything unknown are `application/octet-stream`, always served as
  an attachment. The client's declared type is ignored. The name's extension may only pick a subtype within the
  sniffed family (`.csv` for text); an extension naming a known type of another family (`invoice.pdf` that is a
  zip) is `415 ZN-F234`. The subtype is stored on the upload's `zn_file` row, `zn_blob.type` keeping only the
  sniffed type, and downloads serve the file row's type. The checked type must be in the field's `mime` list when it has one (`415 ZN-F232`).
  The check job sniffs the whole object again with the structure checks below, and a disagreement rejects it.
- **Names.** A name is a label, never a path: no store key, spool name or response path uses it. Refused with
  `400 ZN-F233`, never cleaned silently: empty or over `ZN_FILES_NAME_BYTES` after NFC normalisation, `/`,
  `\`, NUL, C0 and C1 controls and DEL, the bidirectional controls (U+200E, U+200F, U+202A to U+202E, U+2066 to
  U+2069, so `invoice<RLO>fdp.exe` cannot pose as a PDF), `.` and `..`, a leading or trailing space or a
  trailing dot, and the reserved device names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`-`COM9`, `LPT1`-`LPT9`, with
  any extension), so a downloaded file saves under the same name everywhere.
- **Pending until checked.** A blob's `state`: `storing` (reserved, being written) to `pending` (stored, its
  check job enqueued) to `clean` or `rejected` (reason: `infected`, `archive`, `image`, `type`, `svg`) or
  `unscannable` (the scanner could not judge: over `ZN_FILES_SCAN_MAX_BYTES`, an encrypted archive, or the job
  out of attempts). Only `clean` is served, previewed or attached to mail. A tenant admin may release an
  `unscannable` blob to `clean` (an admin action with an audit record, section 7.7, `released_by` set); a
  `rejected` blob is never released. The state is the blob's, so the same bytes are checked once. Nothing of
  this runs in the request path: the upload answers `pending` and the client sees the change on its next read
  (realtime later). With `ZN_FILES_SCAN=off` the job still runs every structure check and marks `clean` with
  `scanner` empty, and readiness reports files unscanned (`degraded`, never `not ready`).
- **The check and preview jobs** (section 2.3 "Effect jobs"). `zn.files_check` is a framework effect kind run
  as the operator, never as a user, enqueued in wave 2 with the blob id as its key: the claim marks the blob
  with its claim token; the perform, holding no transaction, streams the object once from the store into the
  check worker and, with `clamd`, into the scanner's `INSTREAM` at the same time; the record sets the state.
  Store or scanner failures finish `Later` (an egress `is_busy`, a breaker); a perform past
  `ZN_FILES_CHECK_TIMEOUT_MS` counts an attempt, and the last attempt marks `unscannable`. The check worker is
  a child process like the PDF and import workers (section 10 "Isolated workers"): no network, no credentials,
  no secrets, the bytes on stdin and a verdict out, an address space limit of `ZN_FILES_WORKER_MEMORY_MB` and a
  CPU time limit, at most one per effect slot, so a decoder bug or a bomb can only kill its own process (which
  rejects the blob). The `clamd` conversation is the documented length-prefixed `INSTREAM` framing, a few
  lines over `Egress::connect_checked` to an operator destination (rule 12); the scanner is a service the
  operator runs, never linked. `zn.files_preview` is enqueued by the check's record when a clean blob is a
  raster image: the worker decodes within the limits below and re-encodes 256 and 1,024 pixel previews (which
  also drops embedded metadata), stored as derived blobs, `clean` by construction. PDF and video previews are
  later. Held or suspended tenants run no effect kind (section 2.3), so their files stay `pending`.
- **Bombs.** Checked by size, ratio and pixels, always with streamed parsing and a counter that stops at the
  limit, never by trusting a header:
  - *Images*: the upload reads the dimensions from the head of the body, up to `ZN_FILES_SNIFF_BYTES` (PNG
    `IHDR`, JPEG `SOFn`, GIF screen, WebP `VP8`, `VP8L`, `VP8X`) with our own small readers and refuses a pixel
    count over `ZN_FILES_IMAGE_PIXELS` or a side over `ZN_FILES_IMAGE_SIDE` (`422 ZN-F238`); a header past the
    cap is left to the worker. The frames of an animation are added up against `ZN_FILES_IMAGE_FRAMES_PIXELS`
    only in the worker, which reads the whole file. The preview worker decodes with an allocation limit of the
    declared pixels times four bytes, so a header that lies fails inside the worker and rejects the blob
    (`image`).
  - *Archives* (the zip family, office documents included): the worker reads the central directory with our
    own reader (end record, zip64, about 200 lines), refuses more than `ZN_FILES_ZIP_ENTRIES` entries, a
    declared unpacked total over `ZN_FILES_ZIP_UNPACKED_BYTES`, a ratio over `ZN_FILES_ZIP_RATIO` for any entry
    or the whole, archives nested deeper than `ZN_FILES_ZIP_DEPTH`, entries whose data ranges overlap (the
    overlapping-entry bomb, where one compressed stream is counted by many entries), and entry names with `..`,
    a leading `/`, a drive letter, `\` or NUL (unsafe for whoever extracts it later). Then it inflates every
    entry (miniz_oxide) counting real bytes, stopping at the declared size, so an entry that lies is rejected
    (`archive`). We never extract to disk.
  - Other compressed formats (gzip, xz, 7z) are opaque to us and left to the scanner's own limits; a request
    body is never decompressed (F239).
- **Sanitising SVG and rich text.** In a wrapper crate `zn-sanitize`:
  - *Rich text*: every write of a `rich_text` field is sanitised on the server with `ammonia` (built on
    `html5ever`, a parser that follows the HTML standard; our own HTML sanitiser is ruled out, since parser
    differences are how sanitisers get bypassed): an allowlist of `p`, `br`, `strong`, `em`, `u`, `s`, `code`,
    `pre`, `blockquote`, `h1` to `h4`, lists, tables and `a` with `href` only in `http`, `https` and `mailto`
    and `rel="noopener noreferrer nofollow"` added; no attribute outside the list, no `style`, no image yet.
    The write's answer returns the stored value, so the client sees what was kept. Unparseable or over its
    field's length after sanitising: `422 ZN-F247`.
  - *SVG*: the check job parses with `roxmltree` (a DTD is refused by default, `allow_dtd: false`, which stops
    entity expansion; `nodes_limit` from `ZN_FILES_SVG_NODES`) and writes a new document from an allowlist of
    shape, text, gradient, clip, mask, pattern and grouping elements and their presentation attributes; `use`
    and every `href` only to `#id`; `style` only as allowlisted properties with `url(#id)`; no `script`,
    `foreignObject`, animation elements (they can change an `href`), event attributes or external references.
    The result is a derived blob (`sanitised`); the original is kept and never served. A document that cannot
    be parsed or is over the limit is `rejected` (`svg`).
- **Garbage collection** (a framework schedule `zn:files_gc`, daily per tenant, jobs of kind `zn.files_gc`, as
  `zn:sweep`; tenants are found by the due-schedule discovery that exists, so no new cross-tenant function;
  cleanup runs per tenant, section 7.1): mark and sweep by keyset pages, not reference counts. Counts would
  have to change on every write, every cascade (which never passes through the write path) and every restore;
  the foreign keys already say what is referenced.
  - *Files*: a page of `zn_file` rows older than the grace plus one hour, deleted in one statement unless a
    file field references them (`NOT EXISTS` per file column, each on its index, the list built from the
    catalog and so holding retired file columns too while their values are archived), with `RESTRICT` as the
    final guard. Attach and collection never overlap in time: attaching needs a file younger than the grace,
    collecting one older than the grace plus an hour, and a write transaction lives at most
    `ZN_DB_TRANSACTION_TIMEOUT_MS`. A page that still meets `23503` (a reference no probe covered) is halved and tried again,
    down to single rows; a single row that fails is skipped, logged and counted, so one reference never
    blocks a page for good. Measured
    below: 13 ms per 1,000 files with one file field; each file field adds its probe and its foreign key
    check, so a page is `ZN_FILES_GC_PAGE` divided by the number of file fields (at least 10).
  - *Blobs*: a page of `zn_blob` rows not `storing`, untouched for an hour, referenced by no `zn_file` and no
    `zn_file_derived.derived_id`, moved to `zn_blob_trash` in one statement (a `DELETE ... RETURNING` feeding
    the insert); derived rows go with their source by cascade, and their blobs on the next page. `storing`
    rows untouched for the upload timeout plus an hour (a crashed upload) go to the trash too. The race with an
    upload is closed by the key: an upload of the same bytes after the row left gets a new row, a new id and so
    a new key, so the later delete of the old key never touches it; an upload before takes the row's lock and
    refreshes `touched_at`, and the collector's re-checked condition skips it.
  - *Purge*: trash rows older than `ZN_FILES_DELETE_DELAY_S` are deleted from the store by the effect kind
    `zn.files_purge` (perform: the store deletes, no transaction; a key already gone, as after a restore to an earlier time, counts as deleted; record: the trash rows), enqueued by the
    collector when some are due. Aborting stale multipart uploads does not wait for trash rows: the daily
    `zn.files_gc` job enqueues it on every run as its own `zn.files_purge` pass (stale uploads only when nothing
    is due). That pass aborts the tenant prefix's incomplete multipart uploads
    started more than the upload timeout plus an hour ago (`ListMultipartUploads` by prefix, paged), which a
    crashed upload leaves behind (a failing upload aborts its own at once). Our own sweep rather than
    requiring an abort-incomplete lifecycle rule: S3-compatible services differ in lifecycle support, and a
    rule the operator forgot would leave parts billed forever.
  - Scale: the file walk is O(files of the tenant) per day (1,000,000 files about 13 s of one writer slot,
    from the page measured below). A tenant past that moves to a list of possibly loose files kept by the
    write path and the cascades, built only when a measured tenant needs it.
- **Backup and restore.** Postgres (base backups and WAL, point in time) is the record of facts (rule 6); the
  store holds immutable objects only added or deleted. The rule that makes them consistent: an object is
  deleted only `ZN_FILES_DELETE_DELAY_S` after its row left, and that delay must be at least the backup
  retention (the operations guide says so; the default 30 days). So at any moment the store holds every
  object that any database backup inside the retention references.
  - *Taking it*: the database backup first, then the store copy, never the other way (local disk: a snapshot
    or copy of `ZN_FILES_DIR` after the base backup; S3: the service's own durability and, if wanted, bucket
    replication). Object versioning is not required (S3-compatible services differ in it) and harmless if on;
    a lifecycle rule must never expire current objects. The key file (section 7.6) is backed up apart, as
    today; with encryption at rest it also opens the files.
  - *Restoring*: restore the database to a time T, then, before any traffic, `zn maintain files-restored`
    (the owner connection, which rule 19 allows `zn maintain`): it reads the highest blob id in the store
    (per tenant prefix), moves the `zn_blob` id sequence past it and the `zn_file` id sequence past the highest `zn_file` id in the
    database, so no id a lost timeline used is issued again and no reissued id can meet an old object or a
    record's reference, and bumps the link key's epoch (the label becomes
    `zn-files/link/v<epoch>`, the epoch a control value every instance reads at start), so a link minted
    before the restore, whose file id may be reissued, stops working. Then `zn files verify` (a `HEAD` per
    stored blob, paged; `--deep` reads and hashes each one; reports `ZN-F248`) and `zn files reconcile`
    (deletes every object with no blob or trash row; all of them now lie below the sequence, and uploads never
    take an id below it, so a new object is never touched). Both walk tenants from the existing tenant listing
    and work one tenant prefix at a time on the application role under that tenant's row-level security,
    never an owner connection across tenants. A tenant moving between cells carries its prefix.
- **Encryption at rest per tenant** (section 7 "Per-tenant envelope encryption"; a later step, behind its own
  security review). Each blob gets a random data key wrapped by its tenant's data key (section 7.6), and its
  bytes are sealed in 64 KiB segments with AES-256-GCM-SIV from aws-lc-rs, the associated data binding the
  tenant, the blob id, the segment's index and a last-segment flag (the published STREAM construction: no
  segment can be moved, dropped or cut off); a range read opens whole segments. Deduplication is unchanged
  (the plaintext hash lives only in Postgres). `zn_blob` gets an algorithm byte from the first migration
  (`0`, plain), so blobs stored before it stay readable. Until then the store's own encryption at rest and TLS
  in transit apply. Reason for doing it later: the composition is ours (section 10 never lets crypto be ours
  alone), so it waits for the strongest model's security review (CLAUDE.md "Routines").
- **Tenant isolation** (rule 8; a guessed hash, id or key reaches nothing): tenant-led keys, composite foreign
  keys from the model column to `zn_file` and from `zn_file` to `zn_blob`, FORCE RLS on every files table;
  deduplication per tenant only; no input anywhere takes a hash, a blob id or a store key; store keys are built
  inside `zn-files` from typed tenant and blob ids; a link binds its tenant and the download reads under that
  tenant's row-level security; attaching answers another tenant's file exactly like a missing one. The
  two-tenant canary suite gains: the same bytes in both tenants give two blobs and two objects; tenant B's
  attach, link and download of A's ids all answer like missing ones; a link edited to name B's tenant fails
  its MAC.
- **Numbers.** Measured on the development VM (aarch64 Neoverse-N1, 2 cores, Postgres 18 dev container), the
  rest marked as guesses until the build measures them:
  - SHA-256: OpenSSL 3.0 `speed -evp sha256` 1.83 GB/s at 16 KiB blocks; `sha256sum` of 100 MiB from the page
    cache 0.11 s (about 0.95 GB/s). aws-lc-rs was not measured here; an estimate inferred from OpenSSL (the same SHA-2 instructions), so 1 MB costs about 0.6 to 1.1
    ms and 100 MB about 55 to 110 ms per pass, overlapped with the receive (two passes with per-part hashes).
  - Spool write plus `fsync` (`dd`, 64 KiB blocks, so an upper bound for the spool's share alone): 100 MiB in 0.48 to 0.51 s (206 to 218 MB/s), 1 MiB in 9.2 ms.
    Only the local driver's miss pays it; a hit and every S3 upload skip the `fsync`.
  - Metadata, on a scratch database of 200,000 blobs and 300,000 files over 20 tenants with the tables above:
    the commit transaction (role, tenant, the upsert-and-insert statement, `COMMIT`, sent one statement per
    round trip by pgbench) 2.85 ms on average with 1 client (`COMMIT` 1.5 ms of it), 571 a second with 4
    clients. A page of 1,000 collectable files with one file field: 13.2 ms (the `RESTRICT` checks 7.2 ms of
    it); 1,000 blobs: 26.9 ms (14.9 ms). A first form that joined the page back as a CTE hashed every file of
    the tenant (51 ms); the build uses `id = ANY(ARRAY(<page>))`. The scratch database was dropped.
  - Memory in flight (estimate from the buffers; the build measures it with DHAT in a bench): an upload holds
    the 64 KiB write buffer, hyper's body frames and two hash states, about 150 KiB whatever the size; a
    download two 64 KiB chunks plus TLS buffers, about 130 KiB. 1 MB and 100 MB are the same.

  | Upload | 1 MB | 100 MB |
  |---|---|---|
  | Memory in flight | about 150 KiB (estimate) | about 150 KiB (estimate) |
  | Spool disk | 1 MB | 100 MB |
  | Database | hit 1 round trip, miss 2 | the same |
  | Store requests (S3, 16 MiB parts) | 1 `PUT` | create, 6 parts, complete |
  | Server time after the last byte, hit | about 3 ms (measured transaction) | the same |
  | Server time after the last byte, local miss | about 15 ms (fsync 9 ms, 2 transactions) | about 0.5 to 0.6 s (fsync-bound) |
  | Server time after the last byte, S3 miss | 50 to 150 ms (guess: one `PUT` in region with a new TLS connection) | 1 to 2 s (guess: 4 parts in flight at 50 to 100 MB/s each) |

  The files route's latency budget and statement counts are fixed from the build's own measurements, as rule
  20 asks; the store leg is the part to watch (the later form, if it dominates, streams parts to a staging key
  while receiving and copies on the server side).
- **Build plan**, one pull request each, in this order, each with its docs and the reviewer:
  1. *Egress streaming* (zn-egress): a file body with a declared length, a streamed response charged per chunk
     window. Tests: 100 MiB through a 1 MiB body budget, a stalled chunk past the read timeout, a response
     longer or shorter than its declared length, the budget given back on a dropped stream.
  2. *File fields as references* (contract change, alone, announced to every builder first: the `file` field's
     physical column becomes `<field>__file`, recorded by the catalog, and `ZN-M021` exempts exactly the `jsonb`
     to reference change of a `file` field; zn-schema, zn-sql, zn-server): the planner shape,
     `files-0001-tables`, the record read shape without `link`. Tests: planner fixtures and the upgrade test
     (the empty `jsonb` column retired, the reference added, nothing rewritten), RLS and the foreign keys
     across two tenants, read statement counts unchanged with file fields.
  3. *zn-files with the local driver and the upload route* (also: `observe::ANSWER_KINDS` already reads `ZN-F` codes, so the F codes of this design enter the route label's code set, and its "filters" comment becomes "filters and files"): settings, spool, sniffing, names, image headers,
     the attach guard. Tests, each failing without its guard: declared and counted size, each type and the
     field's `mime`, an extension of another family, every name rule, an encoded body, a slow upload, slots and
     their tenant share, a full spool, the image pixel and side limits; hit 1 and miss 2 round trips; two
     tenants with the same bytes; another user's, tenant's, field's and an old file all answer F246 alike; a held
     and a suspended tenant refused on upload; the F249 tenant rate at its edge (requests and bytes); a log
     canary: no secret or token reaches a log, `Debug` output, an error or a panic on the upload path (rule 19).
  4. *The files origin and links*: host routing, the derived link key, downloads, ranges, headers, the bad
     link allowance. Tests: one per header, bad MAC, expiry, collected file and another tenant all the same
     404, a held and a suspended tenant refused, range cases, 1 statement per download, a log canary for
     links and keys.
  5. *The S3 driver*: SigV4, multipart, the S3-compatible server in CI. Tests: the SigV4 test suite vectors,
     part retry from the spool, a lying length (F248), timeouts and the breaker (F244), a canary for the
     secret key in logs, `Debug` and errors.
  6. *Checks*: the state machine, `zn.files_check`, the check worker, archive and image limits, the `clamd`
     client (a pinned scanner image in CI). Tests: the standard antivirus test file rejected, a nested archive
     bomb, an overlapping-entry bomb, a ratio bomb, an entry that lies about its size, traversal entry names, a
     pixel-flood PNG with a true and a lying header, `pending` refusing downloads, `ZN_FILES_SCAN=off`.
  7. *Sanitising* (`zn-sanitize`): rich text on write, the SVG derivative. Tests: a vector corpus (script,
     event attributes, `javascript:` links, `foreignObject`, `use` with an external `href`, a DTD with entities,
     CSS `url()` out, animation changing an `href`), each kept out only with its rule in place.
  8. *Collection and purge*, `zn files verify` and `reconcile`. Tests: attach at the edge of the grace, an
     upload racing a blob's collection (new row, new key, object kept), the delete delay, a restore drill
     (database restored to before a collection: every object still there, reconcile removes only orphans),
     statements per page.
  9. *Previews* (raster images) in the worker. 10. *Encryption at rest*, after its security review.
  11. The operator guide pages (settings, backup order, the scanner).
  A guard's test is shown to fail with the guard removed once, in its pull request.
- **Section 12 concepts.** Apply: object storage (this section); CDN (private files through short-lived signed
  links, as the row says; public files and a CDN later); caching (no bytes cached in process; `ETag` and
  private caching by the browser for the link's life); rate limiting (upload, download and spool shares per
  tenant through `zn-fair`, a tenant's upload rate, the bad-link allowance); message queue (check, preview, collection and purge jobs);
  idempotency key (the blob id keys its check job; a `PUT` to a blob's key is idempotent; part retries);
  circuit breaker (egress per origin for the store; the scanner through `connect_checked`); saga (an upload is
  reserve, store, commit, and a crash is compensated by collecting the `storing` row and its key); SQL
  transactions (metadata in one wave per step); database index (every files index tenant-led); replication
  (the store's own, plus the delete delay that keeps backups whole); sharding (tenant-led keys and one store
  prefix per tenant, so a tenant moves with its prefix); monitoring (uploads, bytes, refusals per code, spool
  bytes, store time, blobs per state, collection pages and purges; tenant ids never labels). Do not apply:
  read replicas (the download's point read must see a just-committed state; primary only); consistent hashing
  and load balancer beyond what exists (an upload is one request on one instance, nothing else is local);
  pub/sub and WebSockets (a state change reaches the client on its next read until realtime); stream
  processing, NoSQL, Bloom filter (no expensive miss to guard), leader election (per-tenant schedule ticks use
  the existing locks), search index (text extraction for search is a later projection); CAP (the database
  decides, the store only follows).
- **Not now.** Cross-tenant deduplication (never, above); presigned uploads and downloads (above); storage
  quotas per tenant (a plan and price matter for the owner, recorded in the owner questions when plans are
  designed; the protection limits above stand meanwhile); resumable uploads of very large files over bad
  links; rescans when the scanner's signatures change; tenant export of files.

### 7.9 API keys, session control and password rules: design (2026-12-21, lead under autopilot; built in its own pull requests)

Three items of the backend milestone ("HTTP API with login and sessions") that zn-auth does not have yet: keys
for integrations, a user's and an administrator's control over sessions, and password rules beyond length. It
builds on section 7.1 (sign-in, the principal cache and its TTL bound, unknown tokens and the allowance per
network, the record password route), section 7.7 (the audit record) and section 8 "Waves". Nothing recorded
there is decided again; where this section changes a recorded line it says so below. Section 7.8 is the files
design.

**What it changes elsewhere.** Section 7.1 "zn-auth as built" said breached-password checks arrive with
`zn-egress`; they are offline instead (item 3), so a password never leaves the server, not even as a hash
prefix. Section 7.1 "Sessions" said API keys come later through the same principal; they are item 1, and OAuth
(section 7 baseline) stays later, for applications acting for a user, beside keys for a tenant's own scripts and
integrations. Section 12 "Bloom filter" said a filter is never the only check; the breached list is the one
exception, with its reason in item 3. The job queue (section 2.3 "The queue is a tenant table", its column list,
and section 2.3 "External calls in a business flow") gains a `run_as_key` column and the claim reloads a job's
principal through it (`Job::of`, `RunAs`; item 1, "Jobs a key's request enqueues keep the key's scope"): build
PR 6 updates that column list in the same change, and since zn-jobs is shared, the change is announced to every
builder before it merges, like the `RoleSet` contract.

**Shared parts.**
- *The caller knows how it signed in.* The `protect` middleware records whether a request came with a session
  or a key (and the key's public id) beside the principal. A key is refused on every credential route with `403 ZN-A602`:
  sign-in, sign-out, the session and key routes below and the record password route
  (`POST .../records/{id}/password`); `/auth/me` answers it (it only reads). Reason: a stolen key must never mint a longer-lived
  credential, change a password or end the owner's sessions; credentials are managed from a signed-in browser.
- *One constant-time compare.* zn-auth gets one `ct_eq(&[u8], &[u8])` over aws-lc-rs's
  `constant_time::verify_slices_are_equal` (never a compare of our own: section 10 "Write it ourselves" excludes
  crypto), with tests, and the metrics token (section 8) moves onto it, so the repository has one such function.
  zn-auth joins aws-lc-rs's wrappers in `deny.toml` for this and for SHA-1 (item 3), and the `DEPENDENCIES.md`
  row of aws-lc-rs names both uses; no crate is added.
- *Administrator means "may update that user".* An action on another user's sessions or keys needs the update
  right on that user's principal record through the one access path, the same gate as the record password
  route (section 7.1, `records/password.rs`). The check is composed into the action's own statement as an
  `EXISTS` over the principal model under the caller's update scope (`Compiler::scope`, record rules
  included), so it costs no statement. A user the caller may not update answers exactly like a user that does
  not exist (rule 9). Reason: updating the principal grants roles, companies, `active` and the login, which is
  more than ending sessions, so no new right is needed and no manifest contract changes.
- *Audit.* Every action below that issues, rotates or revokes a key, and every administrator action, writes one
  section 7.7 record (a user ending their own sessions writes none, item 2) in its own wave (`zn_audit_append`, pipelined last; a refused action
  writes none, its verdict raising through `zn_guard` so the wave rolls back). New kinds: `api_key.create`,
  `api_key.rotate`, `api_key.revoke`, `session.revoke_all`; `session.revoke` exists. A body holds ids, the
  key's public id, its scope and expiry, never a secret, a hash of one or a network. The admin routes and the
  keys therefore land after AUDIT-1 slice 2.
- *Pages.* Every list is keyset paged by `id` descending (newest first), `limit` from 1 to
  `ZN_AUTH_LIST_PAGE_MAX` (500, 1 to 10,000; default page `ZN_AUTH_LIST_PAGE`, 50, 1 to the maximum), the
  continuation `after` the last id listed with `more`; a `limit` outside the range or a malformed `after` is
  `400 ZN-A613`, never clamped. Lists run on a range scanner (section 8 "Lanes"). Nothing is capped: a page and
  its continuation reach every row.
- *Request keys.* None of these routes takes `Idempotency-Key` (`400 ZN-H470`, section 3 "Request keys"): a key
  create or rotate answer holds a secret that must never be stored for a replay, and the rest are idempotent.

**1. API keys for integrations.**
- *The key.* `znk_` + a public id (12 random bytes, 16 base64url characters) + `_` + the secret (32 random bytes,
  43 base64url characters) + a check (the first 3 bytes of SHA-256 of `znk/check`, the id and the secret, 4
  base64url characters): 68 characters, parsed by position, so the `_` and `-` of base64url never confuse it. The
  check is a typo filter, not security (anyone can compute it): a key whose check fails is refused before any
  lookup, like a malformed session token, spending nothing. The prefix lets secret scanners find leaked keys:
  the build PR adds the shape to `tools/guard.sh`'s rule 11 list (with its self-test trigger built at run time).
  A key travels only in `Authorization: Bearer`, never in a cookie or a query string (logged by proxies). A
  request carrying both a session cookie and a key is `400 ZN-A601` (one caller per request).
- *Stored as a hash, shown once.* Only SHA-256 of the secret is stored (the secret is 256 random bits, so a slow
  hash adds nothing; the same reason as session tokens). The create and rotate answers carry the key once, with
  `Cache-Control: no-store`; nothing shows it again. The key type writes `Debug` by hand like `Token` (rules 11
  and 19; `check_repo`'s derived-`Debug` gate covers the field names).
- *Constant time.* The row is found by its public id, which is not secret, and the secret's SHA-256 is compared
  with the stored one by `ct_eq`. So the database index never compares a secret and the only compare of one is
  constant time (rule 19). The presented secret is hashed first on every path, before the cache or the
  database is asked, so an unknown id and a wrong secret cost the same hash.
- *Table* `zn_api_key` (framework migration `auth-0006-api-key`, risk R0, a new table): `tenant_id`, `id`
  (identity), `public_id` (16 characters), `user`, `name` (1 to 100 code points, no control character),
  `secret_sha256` (64 hex characters), `roles` (`text[]`, null = the user's roles), `ops` (a bit set of `create`,
  `update`, `delete` and `act`, possibly empty; `read` is always granted, below), `models` (`text[]`, null =
  every model), `per_minute` (null = the default), `created_at`, `expires_at` (required), `last_used_at`,
  `last_used_net`, `revoked_at`, `revoked_by`, `replaces` and `replaced_by` (the public ids of the key it rotated
  and of the key that rotated it, no foreign key). Primary key `(tenant_id,
  public_id)`; unique `(tenant_id, id)` (the admin list's keyset); index `(tenant_id, user, id)` (the user's
  list, the live count, and the composite foreign key `(tenant_id, user)` to `zn_credential` `ON DELETE
  CASCADE`, so a deleted user takes its keys along); index `(tenant_id, expires_at)` for the sweep. FORCE RLS
  and the application role's grants like every zn-auth table. Revoking sets `revoked_at` and lowers
  `expires_at` to it, so one condition (`expires_at > now()`) and one index serve liveness and the sweep.
  `zn_auth_tenant` (item 2) holds the tenant's `keys_ended_at`.
- *Live* means not expired, `created_at` after the tenant's `keys_ended_at` (item 2), and the user active and
  loading as a principal. A password change does not end keys (they are separate credentials, rotated on their
  own); deactivating the user stops them at once (the principal no longer loads), deleting the user deletes
  them, and an administrator ends them with the user's sessions on request (item 2).
- *Scopes only narrow* (rule 9). Effective access is the user's own, narrowed three ways, and never more:
  `roles` is intersected with the user's roles at every principal read, so a role the user loses is lost by
  the key (an empty intersection grants nothing, and every model answers as missing); `ops` and `models` mask
  the role set. `read` is always in the mask: update, delete and act on a model the key cannot read would answer
  `404` anyway (unreadable is missing), so a key without `read` could only create, a combination with no use
  worth its confusion. The mask lives in the engine, inside `RoleSet` (an optional narrowing: operations and a
  model bit set), and `Model::allows(roles, op)` checks it before the role bits. Every compile path that asks
  whether a role set may touch a model goes through that one function: `Compiler::scope`, the action role check,
  filter paths (`compile/filter.rs`), sorts (`compile/order.rs`), display names through a ref (`compile/refs.rs`)
  and `follow` and record rules through `rules_at`, which answers deny for a masked model or operation. So a key
  limited to orders reads no customer display name through a ref, and every channel (records, actions,
  exports, search, realtime, MCP, AI) honours a key with no code of its own; unreadable stays missing, the same
  code and body as a right no role grants. This is a zn-engine contract change, made alone (build PR 4). The grants are built once per principal read and cached
  with it (section 7.1 "Shared, built once"), so the mask costs nothing per request. A key's `ai:` behaviour is
  the user's (rule 10): an AI path entered with a key acts as the key's narrowed principal, writes are
  proposals.
- *Jobs a key's request enqueues keep the key's scope.* Effect jobs and `zn.call` jobs run as `RunAs::User`
  and reload the user with every role at the claim (section 2.3; `zn-server` `jobs.rs` `enqueue_for`,
  `zn-jobs` `Job::of`), so without more an action a key may `act` would run its effects with the user's full
  access. So the job row carries the key's public id (a nullable `run_as_key` column on the queue, zn-jobs
  framework migration `jobs-0004-run-as-key`, or the next free id when it lands; an expand step, risk R0, with a
  `CHECK (run_as_key IS NULL OR run_as_user IS NOT NULL)` added `NOT VALID` and then validated), set whenever
  the enqueuing principal holds a key: a request made with one, and equally a job claimed through one, so a
  `zn.call` job claimed through `Start::Key` passes the key on to its settle and compensation jobs. The claim
  reloads that principal through `Start::Key` with the key's liveness conditions, building the narrowed
  grants. A key ended, expired or revoked between the enqueue and the claim refuses the job the way `ZN-J722`
  refuses a user who lost a role: its units end `failed`, nothing is sent or written, logged as `ZN-A614`.
  Tests: a key masked to one model runs an action whose effect writes another model, and the effect's write is
  refused exactly as the request's would be; a key revoked after the enqueue makes the claim end the units
  `failed` with `ZN-A614`; a `zn.call` job claimed through a key enqueues its settle and compensation jobs with
  the same `run_as_key`, and they too are refused once the key ends; a job enqueued from a session is
  unchanged; the check refuses a row with `run_as_key` and no `run_as_user` (`23514`).
- *Creating a key* (`POST /api/v1/auth/keys`, from a session only): `{password, name, ops, roles?, models?,
  expires_in_days, per_minute?}`. The current password is asked again and verified on sign-in's path (the
  sign-in limiter's buckets per login and network, the lockout counters, the tenant's hash share, a failure
  held to `failure_floor`): `401 ZN-A607` alike for a wrong password and a locked network. Reason: a key
  outlives the session, so a session left open or stolen must not turn into a year-long credential.
  `roles` must each be held by the user (`422 ZN-A605`), `models` must each be a model the user's role set may
  read (one that is not answers like an unknown model, the same `ZN-A605` message form); a name, `ops`, an
  expiry or a rate out of range is `422 ZN-A604` with a pointer. Expiry is required: 1 to
  `ZN_API_KEY_MAX_DAYS` (365, 1 to 3,650) days; no key lives for ever. At most `ZN_API_KEYS_PER_USER` (50, 1 to
  10,000) live keys per user: `409 ZN-A606` (a protection limit on credentials, which each cost cache entries,
  not business data). The body is at most `ZN_API_KEY_BODY_BYTES` (65,536, 1,024 to 1,048,576): `413 ZN-A609`.
  Anyone who can sign in may create keys for themselves; a key acting as another user does not exist (an
  integration gets its own user with the roles it needs). A tenant switch that limits who may create keys
  needs a principal declaration field, a contract change made alone, and waits until a module asks for it.
- *Rotation* (`POST /api/v1/auth/keys/{public_id}/rotate`, from a session, password again): a new key with the
  same name and scope, `replaces` set, its own `expires_in_days` (default the old key's lifetime, within the
  maximum), and the old key's `expires_at` lowered to now plus `grace_minutes` (0 to
  `ZN_API_KEY_GRACE_MAX_MIN`, 10,080, 0 to 43,200; default 1,440) and its `replaced_by` set, so an integration
  swaps keys without a gap. A key in its grace (one with `replaced_by`) is not counted against
  `ZN_API_KEYS_PER_USER`, so a user at the limit can still rotate; rotating a key that already has a successor
  is `409 ZN-A615` (rotate the successor instead), so one key never fans out into many.
- *Listing and revoking.* `GET /api/v1/auth/keys` lists the caller's keys (public id, name, scope, effective
  roles, created, expires, last used and its network, revoked); `GET /api/v1/auth/users/{user}/keys` lists
  another user's for an administrator. `DELETE /api/v1/auth/keys/{public_id}` revokes the caller's own key or
  one of a user the caller may update. A key that is not there, already ended or of a user the caller may not
  update answers `404 ZN-A608` alike. Ended keys stay listed for `ZN_API_KEY_KEEP_DAYS` (90, 0 to 3,650), then
  the sweep deletes them in pages like sessions.
- *Signing in with a key: a cache hit* (rule 17). A key's entry sits in the principal cache beside sessions,
  keyed `(tenant, key public id)` in its own key space: the stored hash, the expiry, the effective scope, the
  shared principal and the narrowed grants, counted in the same byte budgets and the same per-tenant bounds,
  served until the earlier of `principal_cache_ttl` after its read and the key's expiry. A request finds the
  entry, compares in constant time and runs: no statement. A miss joins the key's single flight and sends one
  statement: `zn_sql::principal` gains a start from the key (`Start::Key`, the session start's twin: the key
  row with its liveness conditions, the tenant mark, the active user, companies and role keys as arrays). The
  entry is stored whatever secret was presented (it holds only the hash), so wrong secrets for a known id cost
  nothing more. An unknown id is remembered like an unknown session token (section 7.1 "A short memory of
  refusals"), keyed by the public id. A key's live mark (section 7.1 "Live tokens skip the allowance") is keyed
  by the SHA-256 of the whole presented key and is set and read only after `ct_eq` passed, so a wrong secret for
  a known id never finds a mark and always spends the allowance. `401 ZN-A600` answers an unknown id, a wrong secret, an expired, revoked
  or ended key, an inactive user and a malformed key alike, the same body.
- *Last used.* `last_used_at` and `last_used_net` (the client's IPv4 /24 or IPv6 /48, coarser than the sign-in
  limiter's levels on purpose; "Networks shown" in item 2) are written once `ZN_API_KEY_TOUCH_S` (300, 60 to 86,400) has passed since the last write, sent alone in one
  wave like a session's touch; the touch repeats the liveness conditions, so a key ended by another process is
  refused at its touch and its entry dropped. "Last used" is exact to within that interval.
- *Rate limits.* Per key, a token bucket of `per_minute` (default `ZN_API_KEY_PER_MINUTE`, 600; a key may ask up
  to `ZN_API_KEY_PER_MINUTE_MAX`, 6,000; both 1 to 1,000,000), burst and refill per minute, checked after the
  key is accepted and before the handler: `429 ZN-A603` with `Retry-After`. Buckets live in a bounded map
  (`limiter::Buckets`, LRU, `ZN_API_KEY_BUCKETS`, 100,000, 4 to 1,000,000), per process like the sign-in
  limiter (N instances allow N times the rate; Valkey when scaled out, section 12 "Load balancer"). Lookups that
  find no key spend the network allowance (`ZN-A533`) exactly as unknown session tokens do; so does a wrong
  secret on a cached key. A key's requests also count in its tenant's lane shares (section 8), so keys cannot
  starve another tenant.
- *Revocation reaches every process within the TTL.* Revoking, rotating's grace end, the tenant's end mark and
  deactivating the user drop the entry in the process that made the change, at once; in any other process the
  entry is served at most `principal_cache_ttl` (10 s by default, at most 60 s) after its read, then read
  again (section 7.1's bound, until revocation over NATS pushes it). Realtime, when it is built, checks a
  socket's principal again at the same interval, so a socket opened with an ended key closes within it.
- *Observed* (rule 20): `zn_auth_key_total{outcome}` (accepted, refused, limited, touched) and the cache's own
  families, a key counted as a principal entry; the request line carries the key's public id (not secret),
  never the key.
- *Budgets* (statements, round trips): a request with a cached key 0, 0 more than the handler; cold 1, 1; a
  cached key due a touch 4, 1 (`BEGIN`, tenant, update, `COMMIT`); cold and due 5, 2. Create and rotate: the
  credential read 1, 1 (the password check), then one wave of 6 (`BEGIN`, tenant, the credential row locked
  `FOR UPDATE` so two creates cannot both pass the count, the insert guarded by the live count read with a
  `LIMIT` of the bound, the audit append, `COMMIT`; rotate's update of the old key, guarded on `replaced_by`
  being null, replaces the lock), 7, 2 in all; a refused password writes the failure counters with sign-in's own budget. List 1, 1 (the caller's
  principal is cached). Revoke 5, 1 (`BEGIN`, tenant, the update with the administrator `EXISTS`, the audit
  append, `COMMIT`).

**2. Session control.**
- *Sessions get a handle.* `zn_session` gains (migration `auth-0004-session-handle`, an expand step: nullable
  columns and indexes made concurrently, section 5) `public_id` (12 random bytes, base64url), `agent` (at most
  32 characters: a browser family and system our own matcher reads from `User-Agent`, such as `Firefox, Linux`,
  else `other`; the raw header is never stored, so nothing to cut and less personal data), `created_net` (the
  network, as for keys) and `breached` (item 3). New indexes: unique `(tenant_id, public_id)` and
  `(tenant_id, user, id)` (the list's keyset); the old `(tenant_id, user)` index, which the new one covers, is
  soft-dropped in a later release. Sessions issued before the migration have no handle: they are listed without
  one and end through "end the others" or an administrator's end. The contract step (`public_id NOT NULL`) comes
  in a later release, once the absolute limit (7 days) has passed and the sweep left no such row. The session
  token hash never leaves the server. Migration ids follow the build order: `auth-0004-session-handle`,
  `auth-0005-tenant-mark`, `auth-0006-api-key`.
- *Networks shown.* `created_net` (sessions) and `last_used_net` (keys) are the client's IPv4 /24 or IPv6 /48,
  never the address, so a user can spot a session or key used from a network they do not know. Shown to the
  user and to administrators who may update that user; never in an audit body or a log line. Kept as long as
  the row: a session until the sweep removes it after it ended (at most the 7-day absolute limit after it was
  issued), a key for `ZN_API_KEY_KEEP_DAYS` (90) after it ended. Deleting the user deletes both.
- *A tenant end mark.* `zn_auth_tenant (tenant_id, sessions_ended_at, keys_ended_at)` (migration
  `auth-0005-tenant-mark`, risk R0), primary key `tenant_id`, FORCE RLS; no row means never ended. A session is
  live also only while its `created_at` is after `sessions_ended_at` (a key: after `keys_ended_at`). The
  session read (`Start::Row`) and the touch join it by primary key inside the statement they already send: no
  statement more. Reason: ending every session of a tenant is one row written, atomic and exact, whatever the
  tenant's size, instead of an epoch bump per credential paged across many transactions. A sign-in racing the
  end may keep its session if its transaction began after the end's (both use the database clock); the same
  user may sign in again a moment later anyway, so ending sessions never locks anyone out.
- *A user's own sessions.* `GET /api/v1/auth/sessions` lists the caller's live sessions (handle, created, last
  seen, idle and absolute expiry, agent, network, `current`). `DELETE /api/v1/auth/sessions/{public_id}` ends
  one: deleted, its token hash returned and dropped from this process's cache; another user's handle, an ended
  or an unknown one is `404 ZN-A610` alike. `POST /api/v1/auth/sessions/end-others` deletes every session of the
  caller but the current one and forgets the user in this process (the current entry reads once again). Not
  audited: a user's own sessions are not an administrator action, and the record would add a statement to
  every sign-out-like action for no reader.
- *An administrator.* `POST /api/v1/auth/users/{user}/sessions/end` with `{keys: bool}` ends every session of a
  user the caller may update (`revoke_sessions`' epoch bump with the administrator `EXISTS`; a user it may not
  update or that does not exist is `404 ZN-A611` alike) and, with `keys`, revokes that user's live keys; one
  audit record `session.revoke` (`keys` in its detail). `POST /api/v1/auth/sessions/end-all` with `{keys:
  bool}` writes the tenant's `sessions_ended_at` (and `keys_ended_at`), an upsert; it needs an account-wide
  administrator (section 7.1 "Administrators are account-wide"): the update right on the principal model with
  no record rule narrowing it, that is `Compiler::scope(principal model, roles, Update, None)` answering
  `Access::Allow` with `rows` equal to `Cond::True` (tested both ways: an account-wide administrator passes, a
  role whose update rule names a company is `403 ZN-A612`; there is no record to hide). The caller's own session
  ends too and the answer clears its cookie: "every session" means every one. One audit record
  `session.revoke_all`.
- *Break glass.* When no administrator can sign in (every administrator's session stolen, say), the operator runs
  `zn tenant end-sessions <host> [--keys]`, on the same path and connection as `zn tenant token
  --reset-password` (section 7.1 "First user of a tenant"): the same upsert of the tenant end mark and one
  `session.revoke_all` record with `via` `cli:<operator>`, plus its stderr warning naming the tenant, operator
  and machine. Then `zn tenant token --reset-password` gets an administrator back in.
- *Cached principals end within the TTL.* The process that ends a session drops it (one session: its token
  hash; the others or a user: `forget_user`; the tenant: `forget_tenant`, which also drops live marks); every
  other process serves a cached entry at most `principal_cache_ttl` after its read, and its touch, which
  repeats the liveness conditions now including the tenant mark, refuses an ended session earlier
  (`ZN-A502`). The same bound as section 7.1, unchanged.
- *Observed:* `zn_auth_session_end_total{scope}` (one, others, user, tenant).
- *Budgets:* list 1, 1. End one 4, 1 (`BEGIN`, tenant, the delete returning the hash, `COMMIT`); end the others
  4, 1. Administrator end of a user 5, 1 (`BEGIN`, tenant, the credential's epoch bump with the `EXISTS`, the
  audit append, `COMMIT`; 6 with `keys`, the keys' update). End all 5, 1 (`BEGIN`, tenant, the upsert, the audit
  append, `COMMIT`). Sign-in stays 7 statements and 6 round trips (the handle, agent and network ride its
  insert); a cold session read stays 1, 1 and a touch 4, 1.

**3. Password rules.**
- *What exists stays:* 15 to 256 code points, 8 with a second factor (NIST SP 800-63B), no composition rules.
- *Strength, our own code* (`password::check_new`, used by every path that sets a password: the record password
  route, `zn tenant token --reset-password`, a user's own change when it lands). Two more refusals, `422
  ZN-A621` with a pointer naming the rule, never the password: (a) *context words*: the normalised login, its
  part before `@`, the first label of the tenant's host and `znova`, each when at least 4 code points, removed
  from the lowercased password; what remains must still meet the minimum; (b) *runs*: a code point equal to the
  one before it, or one more or one less continuing the step of the pair before it, does not count, and a
  password that is a shorter unit repeated counts as that unit; what counts must be at least half the minimum
  (8 of 15, 4 of 8). So `aaaaaaaaaaaaaaaa`, `abcdefghijklmnop` and `correctcorrectcorrect` are refused and a
  passphrase of words passes. Linear in the length (at most 256). No strength estimator: one with its
  dictionaries is a dependency of about a megabyte of word lists in a few languages (a guess, not measured),
  and the breached list does a dictionary's job with real data.
- *The breached list, offline.* A password is refused (`422 ZN-A620`) when its SHA-1 is in a list of passwords
  seen in breaches: the format of the largest public corpus (Pwned Passwords, published as SHA-1 hashes with a
  count each), so a list is built from hashes and nobody handles plaintext breach data. The password's UTF-8
  bytes are hashed as given (the corpus is case-sensitive). Nothing leaves the server: no prefix, no hash.
- *Format: a binary fuse filter, our own.* A 3-wise binary fuse filter (Graf and Lemire, 2022) with 16-bit
  fingerprints over the first 8 bytes of each SHA-1. Measured with a Python model of the filter over 1,000,000
  entries (the build PR repeats it in a Rust test): 18.09 bits per entry (2,260,992 bytes), no
  false negative, 22 false positives in 1,000,000 other passwords (0.0022 %, the theory 2^-16 = 0.0015 %).
  A sorted file of 8-byte prefixes, the plain alternative, takes 64 bits per entry (8,000,000 bytes, 3.5 times
  more) and 20 reads per lookup against 3. The file is cut into shards by the leading bits of the hash, each at
  most `--shard-entries` (4,194,304) entries, so the build holds one shard in memory at a time (about 140 MB at
  about 34 bytes per entry while building: a guess from the layout, measured by the build PR) and the corpus
  is already sorted by hash, so shards are consecutive. Header: a magic, the format version, the shard table
  (seed, segment length, segment count and offset of each, 24 bytes a shard: about 240 shards for a billion
  entries, so about 5.6 KiB, more than one 4 KiB page), the entry count, the source and build date, the SHA-256
  of the body and of the header itself.
- *Size.* About 2.26 GB for a billion entries (18.09 bits each, measured; the corpus is close to a billion
  hashes by public reports, not measured here: `zn passwords build` prints the count it read). `--min-count N`
  keeps only hashes seen at least N times, for a smaller file; the default keeps all.
- *Lookup, from disk, no resident memory.* Rule 13 forbids the `unsafe` a memory map needs, and the list must not
  take gigabytes of RAM on a small server, so the server keeps the verified file open and its parsed header in
  memory (a few KiB), and each check reads the 3 fingerprints with positional reads (`FileExt::read_exact_at`,
  safe), on the blocking pool inside the hash slot the password set already takes (so lookups are bounded by
  `hash_concurrency` and the tenant's share).
- *A file is verified once per identity.* A corrupted body would answer wrong without a sound (a false
  negative lets a breached password through), so the body's SHA-256 is checked against the header before a
  file is used: at start, and whenever the path names a new file. Each check stats the path; a new identity
  (device, inode, size, modification time) is verified in the background on the blocking pool, one file at a
  time, while the old verified file, still open, keeps answering; once the new one passes, its header is cached
  under its identity and it replaces the old. A new file that fails (missing, unreadable, malformed, a checksum
  or length that does not match) is not used and is logged and counted; the old one stays. At start the cheap
  checks (the file opens, the header parses and its checksum and the length match) run first and a failure
  refuses the start with `ZN-A622`; then the body check runs before the listener binds, within what the host
  warm-up and the time zone table left of `ZN_TENANT_CACHE_WARM_MS` (section 7.1, one deadline for all three).
  Hashing alone measured 701 MiB/s here (Python's SHA-256 over 256 MiB in memory), so 2.26 GB takes about 3 s
  before its disk reads: it may outlast the 5 s default. If the deadline passes first, the listener binds and
  the check goes on in the background; until it passes, every password set answers `503 ZN-A622` and sign-in
  leaves the `breached` mark off (logged), and a body that fails keeps them so until a good file is renamed in.
  So nothing is ever checked against an unverified file. A check over `ZN_BREACHED_TIMEOUT_MS` (2,000,
  100 to 60,000) answers `503 ZN-A626`: fail closed, a password is never set unchecked. The body check runs
  once per file; an update is a file rename.
  Measured in Python with a warm page cache: the 3 reads 5.73 us, the stat 3.1 us; Rust will be lower (a
  guess). Cold, it is up to 3 disk reads. Next to the Argon2id hash the same request already pays (held to the
  500 ms `failure_floor` on refusal, and calibrated upward by `HashParams::calibrate`), the cost does not
  show.
- *Why the filter is the only check here* (section 12 "Bloom filter"). A filter has no false negatives, so every
  breached password is refused; a false positive costs a user choosing another password, about 1 in 65,000. The
  exact list to confirm a positive would be over 20 GB (20 bytes per hash, a guess for the corpus size above),
  which nothing here justifies.
- *Where it ships: not in the repository and not in the binary.* `ZN_BREACHED_FILE` names the file; it has no
  default. Unset, the server refuses to start (`ZN-A623`); `off` turns the check off on purpose and the start
  logs a warning. Development sets `off` explicitly: the build PR adds `ZN_BREACHED_FILE=off` to the `cargo run
  -p zn-server` line of CLAUDE.md's Commands and to section 7 of `docs/structure.md` (the compose file runs only
  Postgres, Valkey and NATS, so it is not the place). In code the source has no silent default either:
  `AuthConfig`'s breached source defaults to unset, which `Auth::new` refuses with `ZN-A623`, so every test
  names `off` or a filter built from a fixture in its own config (through the testkit's helper), never by
  falling through `Default`. Reasons:
  a public repository holds no third-party breach data and no gigabytes, and a deployment decides explicitly,
  never silently without the check. The data's licence (the corpus is published for free use with attribution,
  to be confirmed by the build PR before any guide links it) is the operator's to honour.
- *How it is updated.* `zn passwords fetch --out <dir>` downloads the corpus's 1,048,576 hash ranges (16^5 prefixes
  of 5 hex digits) from `ZN_BREACHED_SOURCE` (an `https` origin; default the corpus's public range service,
  `https://api.pwnedpasswords.com`, or a mirror the operator runs) through `zn-egress` (rule 12): requests carry
  only the prefix being fetched, nothing about any user. Bounded and resumable: `ZN_BREACHED_FETCH_CONCURRENCY`
  (8, 1 to 64) at once, each within `ZN_BREACHED_FETCH_TIMEOUT_MS` (30,000, 1,000 to 300,000) and at most
  `ZN_BREACHED_RANGE_BYTES` (4 MiB, 64 KiB to 64 MiB; a larger answer is refused, never cut),
  `ZN_BREACHED_FETCH_RETRIES` (5, 0 to 20) with backoff and full jitter. Each range is checked before it is
  kept: every line is 35 hex digits (the hash after the prefix), a colon and a count; the suffixes rise strictly;
  padding rows (count 0) are dropped. A range that passes is written to a temporary file and renamed only when
  whole, so a rerun skips what it has; a range that fails its check counts as a failed attempt, and one that
  fails every retry stops the run with `ZN-A625` naming the prefix. `zn passwords build --from <dir|file> --out <file> [--min-count N]
  [--shard-entries N]` builds the filter from that directory or any file of `SHA1HEX:COUNT` lines (a line that
  is not one is `ZN-A624` with its file and line, never skipped), and `zn passwords check <file>` verifies the
  body's SHA-256 and prints the count and age. The operations guide asks for a monthly fetch and build; the
  start logs the list's age, and `zn_auth_breached_age_seconds` reports it.
- *At sign-in too.* After a password verifies, sign-in looks it up as well (the plaintext is in hand, no
  statement) and marks the session `breached`; `/auth/me` reports `password_breached: true` so the client asks
  for a change. Sign-in is not refused or narrowed: whoever holds the password can change it anyway, so
  narrowing the session protects nothing and would only stop integrations. A failed lookup at sign-in logs and
  leaves the mark off; it never refuses a sign-in.
- *Dependency* (rule 15, section 10). The filter is our own code: lookup and file format are small and the build
  about 150 lines (a guess), under section 10's "about 300", not crypto, and the existing crates keep the whole
  filter in memory, which this design avoids. SHA-1 is crypto, never ours, and needs no new crate: aws-lc-rs
  (1.19.0, already built for rustls and zn-secret) has `digest::SHA1_FOR_LEGACY_USE_ONLY`. zn-auth joins its
  wrappers in `deny.toml` (with `ct_eq`, above) and the aws-lc-rs row of `DEPENDENCIES.md` names the use. SHA-1
  serves only to match the corpus format, never security.
- *Observed:* `zn_auth_breached_total{outcome}` (clean, breached, error, timeout), the lookup duration, the
  list's age.
- *Budgets:* no statement; one stat and 3 positional reads per check, inside the hash slot.

**Limits, all named** (rule 18; planned settings, listed in section 7 of `docs/structure.md` by the PR that adds
each): `ZN_AUTH_LIST_PAGE` (50), `ZN_AUTH_LIST_PAGE_MAX` (500, 1 to 10,000), `ZN_API_KEY_MAX_DAYS` (365, 1 to
3,650), `ZN_API_KEYS_PER_USER` (50, 1 to 10,000), `ZN_API_KEY_BODY_BYTES` (65,536, 1,024 to 1,048,576),
`ZN_API_KEY_GRACE_MAX_MIN` (10,080, 0 to 43,200), `ZN_API_KEY_KEEP_DAYS` (90, 0 to 3,650), `ZN_API_KEY_TOUCH_S`
(300, 60 to 86,400), `ZN_API_KEY_PER_MINUTE` (600) and `ZN_API_KEY_PER_MINUTE_MAX` (6,000, both 1 to
1,000,000), `ZN_API_KEY_BUCKETS` (100,000, 4 to 1,000,000), `ZN_BREACHED_FILE` (a path or `off`, no default),
`ZN_BREACHED_TIMEOUT_MS` (2,000, 100 to 60,000), `ZN_BREACHED_FETCH_CONCURRENCY` (8, 1 to 64),
`ZN_BREACHED_FETCH_TIMEOUT_MS` (30,000, 1,000 to 300,000), `ZN_BREACHED_FETCH_RETRIES` (5, 0 to 20),
`ZN_BREACHED_SOURCE` (an `https` origin, default the corpus's public range service), `ZN_BREACHED_RANGE_BYTES`
(4 MiB, 64 KiB to 64 MiB). Out of
range is `ZN-A518` (its text grows with each), as for every `AuthConfig` setting. Each has a test at its limit.
The principal cache's budgets (`ZN_AUTH_CACHE_*`) bound key entries too; no new cache budget.

**Tests the build PRs bring** (rule 19, beside each PR's own):
- *Unreadable equals missing:* another user's key or session handle, a user the caller may not update and a
  user that does not exist answer byte for byte alike (`ZN-A608`, `ZN-A610`, `ZN-A611`); a key's masked model or
  operation answers exactly like one no role grants, on records, actions and a relation path; a model in a
  create body the user cannot read answers like an unknown one. Timing: the key and session lookups are by a
  random public id (96 bits), so what a cached or uncached answer could tell needs that id first, as section
  7.1 "Answers and timing" says for tokens.
- *Held or suspended tenant:* every new route and a key request on such a tenant are refused at admission, before
  any auth work (the tenant layer runs first), tested per route.
- *Secrets canary:* a key, its secret and a password, each a marked canary, never appear in a log line, a
  request line, `Debug` output, an error body, an audit body, a metric scrape or a panic message; the create
  answer is `no-store`.
- *Constant time:* `ct_eq`'s tests (equal, one byte off at each position, different lengths), and a test that
  the key path compares through it (the only compare of a secret).
- *Break glass:* `zn tenant end-sessions` ends every session (and with `--keys` every key) of the tenant and
  writes its record; the compiler gate of the end-all route on both kinds of role.
- *Rate limits:* a key over its rate gets `429 ZN-A603` with `Retry-After` and another key of the same user is
  served; unknown key ids and wrong secrets from one network stop at the allowance (`ZN-A533`) while a live
  key's requests go on; key creation with wrong passwords locks like sign-in.
- *Narrowing:* for every model and operation, a key's effective access is a subset of its user's (a
  property test over generated role sets and masks, run through `Compiler::scope`, the action role check, filter
  paths, sorts, display names through a ref and `follow`); a key masked to one model reads no display name of a
  ref into another; a role removed from the user is gone from the key at the next read; scopes cannot name a
  role the user lacks; the jobs tests above.
- *Revocation within the TTL:* a key revoked, a session ended, a user's sessions ended and the tenant's end
  mark are refused at once in the process that made the change and, in a second `Auth` over the same database,
  no later than `principal_cache_ttl` after its last read (driven by the test clock, never a wall-clock bound),
  and at the next touch.
- *Budgets:* `roundtrips.rs` gets every route's exact count above, and a list of 1 and of 100 sends the same.
- *Passwords:* the strength rules on their examples; the filter's no-false-negative test over its whole input
  and the false-positive rate over a fixed set; a truncated or corrupted file is never used (at start
  `ZN-A622`; after a rename the old file keeps answering); a good rename is used once verified; a range that
  fails its check is retried and never kept; `zn passwords build` refuses a bad line with its place; the fetch resumes
  after a stop (through a local egress test origin).
- *Keys never manage credentials:* every credential route answers a key `403 ZN-A602`; both a cookie and a key
  is `400 ZN-A601`.

**Build plan, small pull requests in order.**
1. Password strength and the breached list: `check_new`'s two rules, the filter and its file format,
   the verification per file identity, `zn passwords build|check`, `ZN_BREACHED_FILE`, the sign-in mark, zn-auth
   in aws-lc-rs's wrappers with `ct_eq` on it. Independent of the rest.
2. `zn passwords fetch` through `zn-egress`.
3. A user's own sessions: the session handle migration, the three own-session routes, `zn_auth_tenant` and its
   join in the session read and touch.
4. The engine contract: `RoleSet` narrowing checked in `Model::allows` and `rules_at`, with the subset property
   test over every compile path; announced to every builder before it merges. `Model::allows` is hot in the
   compile benches, so the PR measures them and updates `tools/bench-baselines.json` with the before and after
   (CLAUDE.md rule 20).
5. After AUDIT-1 slice 2: the administrator session routes (a user, the tenant), `zn tenant end-sessions`, with
   their audit records.
6. After 4 and 5: API keys: the table, create, list, rotate, revoke (own and administrator), the key start of
   the principal read, the cache's key space, the per-key limiter, the credential-route refusal, the guard's
   key shape, the key on enqueued jobs (`run_as_key`, `jobs-0004-run-as-key`, the claim through `Start::Key`,
   section 2.3's column list updated, announced to every builder as a shared contract), the metrics and every
   route in `observe::ROUTES`.
Each PR states its codes from the reserved range below, its settings, its budgets and the section 12 concepts.

**Design toolkit** (rule 21, section 12). Caching: keys share the principal cache with its TTL bound, byte
budgets and single flight; a negative memory for unknown key ids; no plaintext cache of any secret; the breached
list sits in the operating system's page cache, nothing of ours. Rate limiting: a bucket per key, the network
allowance for lookups that find nothing, sign-in's limiter and lockout for the password asked again, refused
before any work with `Retry-After`. Bloom filter: the binary fuse filter, a static filter, the only check here
for the reason in item 3. Database index: every new list, liveness and sweep path has its tenant-led index
(above). SQL transactions: every change is one wave, its audit record last, a refusal rolling it back. Fair
share: key requests ride their tenant's lane shares, breached lookups the hash slot share. Idempotency: ending
and revoking repeat safely; creates refuse request keys because their answer is a secret. Monitoring: the
families above. API gateway: the routes sit behind admission, CSRF and `protect` like every auth route. Not
used: queues and pub/sub (revocation over NATS is section 7's later step; until then the TTL bounds it),
sharding and replicas (per-tenant rows, read like sessions), consistent hashing (per process state as today),
object storage and CDN (the list is a local file the operator places).

### 7.10 Tenant lifecycle and feature flags: design (2026-12-21, lead under autopilot; built in its own pull requests)

Two items of the backend milestone (multi-tenancy, owner 2026-11-20) in the control plane: a tenant's life from
trial to deletion, and feature flags per tenant with a staged rollout. Both build on what exists and re-decide
nothing: the control tables and the control role (7.1 "Control tables"), the in-memory view of refused tenants
and `tenant_admission`, the one check every channel calls (7.1 "Suspended tenants listed while serving"), the host
cache and its change log (7.1 "Host changes"), the holds (7.1 "Held tenants listed across tenants"), the audit
chain (7.7 slice 2), wrapped tenant keys (7.6) and the filestore (7.8). Decided by the lead under autopilot; each
choice carries its reason. Settings named here are planned: each build pull request adds its own to
`docs/structure.md` section 7. Codes are `ZN-H600`-`ZN-H629` (reserved in `docs/error-codes.md`), the CLI's and
`zn check`'s among them, not in the `ZN-C` or `ZN-E` families: a code names one condition wherever it is raised,
and most of these are raised by more than one program (the server's admission and the CLI's tenant commands
refuse with the same lifecycle code; `ZN-H620` and `ZN-H622` come from `zn check`, the install executor and the
server's start alike), so one block keeps each condition one code and the feature's codes together.

**1. Tenant lifecycle.**

- **States.** `zn_tenant.status` takes five values: `trial`, `active`, `suspended`, `closed`, `deleting`. A tenant
  whose deletion has finished no longer has a row. Held is not a state: a hold is an install fact kept in
  `zn_tenant_hold` (section 5 "Shipped data") and stays apart, so a held tenant keeps its lifecycle state and an
  install run never touches the lifecycle. Reason for one status column over flags: one value is one partial
  index, one compare-and-set and one answer, and the check constraint keeps any other value out.
- **New columns on `zn_tenant`** (all nullable, no default, so adding them rewrites nothing): `status_at`
  (when the status last changed), `trial_ends_at` (set while `trial`), `closed_at` and `delete_after` (set while
  `closed` or `deleting`), `closed_from` (the status the tenant had when it was closed). Check constraints:
  `trial` has `trial_ends_at`; `closed` and `deleting` have `closed_at`, `delete_after` and `closed_from`. No
  reason column: the reason of a suspension lives in its audit record only (below), so the hot table holds no
  free text.
- **Transitions and who moves them.** Only the operator, through `zn tenant` on the control connection, and
  `zn maintain` for the moves that time triggers. No HTTP route, no module, no AI path and no tenant
  administrator moves a lifecycle state (rule 10: no elevated path exists to propose). Every move is one
  compare-and-set, `UPDATE zn_tenant SET status = $new, ... WHERE id = $1 AND status = ANY($from) RETURNING`,
  with its control audit record in the same transaction (below); a tenant in another state answers `ZN-H603`
  with the state it is in, and nothing is written.

  | Command | From | To | Notes |
  |---|---|---|---|
  | `zn tenant create ... [--trial [DAYS]]` | none | `trial` or `active` | `--trial` without days takes `ZN_TENANT_TRIAL_DAYS` |
  | `zn tenant trial <host> --days N` | `trial`, `suspended` | `trial` | ends N days from the later of now and the current end |
  | `zn tenant activate <host>` | `trial`, `suspended` | `active` | clears `trial_ends_at` |
  | `zn tenant suspend <host> --reason R` | `trial`, `active` | `suspended` | R is one of `billing`, `abuse`, `operator`; keeps `trial_ends_at` |
  | `zn tenant resume <host>` | `suspended` | `active` | clears `trial_ends_at` |
  | `zn tenant close <host> --confirm <host> [--grace-days N]` | `trial`, `active`, `suspended` | `closed` | `delete_after` = now + N days (`ZN_TENANT_GRACE_DAYS`) |
  | `zn tenant reopen <host>` | `closed` while `delete_after` is ahead | `closed_from` | back to the exact state it was closed from; `delete_after > now()` is in the compare-and-set's `WHERE` |
  | `zn tenant delete <host> --confirm <host>` | `closed` | `closed` | moves `delete_after` to now: the customer asked for deletion at once |
  | `zn maintain` | `trial` past `trial_ends_at` | `suspended` | reason `trial_ended`; keeps `trial_ends_at` |
  | `zn maintain` | `suspended` with `trial_ends_at` older than `ZN_TENANT_TRIAL_CLOSE_DAYS` | `closed` | reason `trial_abandoned`, then the normal grace period; never with the setting at 0 |
  | `zn maintain` | `closed` past `delete_after` | `deleting` | never reversed |
  | `zn maintain` | `deleting`, proven empty | (row deleted) | below |
  | `zn tenant forget --from FILE` | any | `deleting` | after a restore, below |
  | `zn tenant show <host>` | | | state, its times, hold, the last lifecycle records |

  Reasons for the shape: reopening to `closed_from` means close and reopen can never lift a suspension; a typed
  `--confirm <host>` on close and delete is section 5's R3 rule (destructive needs a typed confirmation), and the
  grace period is the human-approved purge step of section 5 "Drops are soft"; `deleting` cannot be left
  because its first step destroys the keys (below), so nothing could be reopened whole. The suspension reasons
  are a fixed list so a record never holds free text about a customer. A `trial_ends_at` that stays set past
  the trial marks a tenant that was never activated (only `activate` and `resume` clear it), so the close of an
  abandoned trial needs no reason column: a suspended tenant that still carries it, whatever the suspension's
  reason, is a trial nobody took on.
- **What each state allows (rule 9, one rule for every channel).** `trial` before its end is served exactly like
  `active`. `trial` past its end, `suspended`, `closed` and `deleting` are refused by `tenant_admission` on every
  channel: UI, API, MCP, chat, AI, export, search and realtime are HTTP or behind it and answer exactly what a
  host nobody serves answers, `404 ZN-H404` with the same body, before sign-in, and with the same statements
  as absence (7.1, rule 19: none of these states is ever told apart from absence). Same statements, not none:
  a host in the cache costs no statement whether its tenant is served or refused, and a host not in the cache
  costs one lookup that finds nothing and spends the client network's allowance (7.1 "Host lookups"), for an
  unknown host and a refused tenant's host alike, because the lookup and the warm-up read only tenants that
  are served (below). API key requests arrive on the tenant's host and are refused there before any key is
  read. The files origin answers absence with its own code, so a refused tenant's download is `404 ZN-F242`,
  byte for byte the answer to a bad or expired link (7.8 "A download", which already checks admission from
  the views), never `ZN-H404`. An open realtime subscription, once built, is closed at the first view refresh
  that refuses its tenant; the CLI's tenant commands (`zn tenant token`, `zn secret`) refuse with the admission
  code, which only the operator reads. The job worker: a suspended, trial-ended or closed tenant gets framework
  work only, as a suspended tenant does today (section 2.3 "No pile-up, suspended tenants, shutdown",
  `Admit::FrameworkOnly`), where framework work means the framework's own upkeep kinds (`zn.*`: the sweep,
  file collection and checks); an effect kind that carries a module's outbound action (an external call, mail)
  is module work, which `FrameworkOnly` never leases, so a refused tenant sends nothing out and its module
  schedules are marked missed as a suspended tenant's are. A `deleting` tenant gets nothing at all, not even
  the sweep, since its jobs are being deleted: `Admit` gains a third variant, `Nothing`, which leases no kind
  and visits no schedule. A held tenant keeps its recorded answer (`503 ZN-H426`, 7.1), whatever its state.
  Admission order: deleting, closed, suspended, trial ended, then held, so every lifecycle refusal answers like
  absence even when a hold also applies (as 7.1 already orders suspension before the hold).
- **Admission: zero statements per request (rule 17).** The existing view of suspended tenants widens into the
  view of tenant states: a map from tenant id to its non-active state (`Trial { ends_at }`, `Suspended`,
  `Closed`, `Deleting`), read by the same refresh, on the same control connection and interval, with the same
  start rule, deadline, staleness and fail-closed job rule as 7.1 records. Only the page's statement changes:
  `SELECT id, status, trial_ends_at FROM zn_tenant WHERE status <> 'active' AND id > $1 ORDER BY id LIMIT $2`,
  an index-only scan of the new partial index `zn_tenant__inactive__ix ON zn_tenant (id) INCLUDE (status,
  trial_ends_at) WHERE status <> 'active'`, at most 10,000 a page. A refresh still costs the tenants that are
  not plainly active, never every tenant; 7.1 measured the same read shape at 100,000 rows in 11 statements and
  12.5 ms in the database. Trials are in the view so that admission can compare `ends_at` with the clock in
  memory: a trial ends to the second on every instance, without waiting for `zn maintain`, and with no statement.
  Memory: an entry is a tenant id and a state of at most 16 bytes, about 28 MB per million entries in a hash map
  at its usual load (computed from the layout, not measured; the build PR measures it with its bench). The host
  lookup and the warm-up's page (`active_hosts`) read `(t.status = 'active' OR (t.status = 'trial' AND
  t.trial_ends_at > now()))` instead of `= 'active'`, so a running trial's hosts resolve and an ended one's do
  not, even before `zn maintain` moves it: an ended trial must never be found, cached as known and give the
  lookup's allowance token back, which would tell it apart from an unknown host once the network's allowance
  is drained (`429 ZN-H428` for the unknown host, `404` for the found one). A cache entry of a trial's host
  carries the trial's end and turns into a miss at that second, so a host cached before the end is looked up
  again after it and finds nothing; an extended trial is found again on that lookup with its new end. Every
  status change already records the tenant's hosts in `zn_tenant_change` (7.1 "Host changes"), so the host
  cache drops a closed tenant within one refresh, about 2 s. Lag of any move: at most 1.2 x `ZN_TENANT_STATE_REFRESH_MS` plus
  `ZN_TENANT_STATE_READ_MS`, 7.4 s at the defaults (7.1's bound, unchanged).
  The settings `ZN_SUSPENDED_REFRESH_MS` and `ZN_SUSPENDED_READ_MS` become `ZN_TENANT_STATE_REFRESH_MS` and
  `ZN_TENANT_STATE_READ_MS` (same defaults, ranges and codes); the old names are read for one release with a
  warning, then refused. Reason: a setting named after one state of five would mislead the operator, and one
  release of overlap is section 5's expand and contract applied to settings. The metric `zn_tenants_suspended`
  becomes `zn_tenants_state{state}` (a fixed label set: trial, trial_ended, suspended, closed, deleting).
- **Trial expiry.** Admission refuses an ended trial at once (above); `zn maintain` then moves it to `suspended`
  with the reason `trial_ended`, in pages of at most 1,000 through `zn_tenant__trial_end__ix ON zn_tenant
  (trial_ends_at, id) WHERE status = 'trial'`, each page one transaction: the compare-and-set update of the page
  and one append of its records, 2 statements in 1 round trip. The move exists so the state is visible in the
  table and in `zn tenant show`, and so the record says when it ended; serving does not depend on it.
- **Abandoned trials** (lead under autopilot, 2026-12-21). Without an end, every trial nobody activates stays
  suspended for ever, with its rows, files and keys, so they would grow without bound. `ZN_TENANT_TRIAL_CLOSE_DAYS`
  (60, 0 to 3,650; 0 means never): past it, counted from `trial_ends_at`, `zn maintain` moves a suspended tenant
  that still carries `trial_ends_at` to `closed` (`closed_from` `suspended`, reason `trial_abandoned`, a
  `tenant.close` record with `via` `maintain`), and from there the normal grace period and final deletion
  apply, so the customer still has `ZN_TENANT_GRACE_DAYS` in which the operator can reopen it. Same pages as
  the expiry, through `zn_tenant__trial_close__ix ON zn_tenant (trial_ends_at, id) WHERE status = 'suspended'
  AND trial_ends_at IS NOT NULL`, 2 statements in 1 round trip per page of 1,000. In a self-hosted product the
  operator, not znova, owns this choice: how long an unused trial's data is kept is the operator's policy toward
  its own customers, so it is a setting with a default rather than a fixed rule, and 0 keeps every trial until
  the operator closes it.
- **Close and the grace period.** `closed` refuses the tenant at once and keeps every row, file and key, so
  `reopen` restores it exactly, with nothing to rebuild. `ZN_TENANT_GRACE_DAYS` (30 days, 1 to 3,650) is the
  default and the bounds of `--grace-days`. Section 7.8's rule that an object outlives its row by the backup
  retention (`ZN_FILES_DELETE_DELAY_S`) protects restores of a live tenant; it does not apply to a tenant whose
  deletion is the point, and the operations guide says a backup keeps a deleted tenant's rows until the backup
  retention passes, as 7.6 already says of its secrets.
- **Final deletion** (run by `zn maintain`; zn-install drives it, which 7.7 already names as the owner path that
  deletes a tenant's rows, so rule 19's list of owner paths does not grow; every statement it sends, the catalog
  listing, the paged delete, the key shred, the proof and the end, is a function of zn-sql, `zn_sql::purge`, so
  zn-install builds no SQL, rule 7). A run takes the tenants
  past `delete_after` through `zn_tenant__delete_after__ix ON zn_tenant (delete_after, id) WHERE status IN
  ('closed', 'deleting')`, moves each to `deleting` (compare-and-set and record), and deletes them one at a time,
  each under a session advisory lock taken with `pg_try_advisory_lock` (two `zn maintain` runs never delete one
  tenant together; the second passes it). The key is tagged, never the raw tenant id, which shares the `int8`
  space with the migrator's lock and the tick's: `hashtextextended(tenant id as text, PURGE_LOCK)` with its own
  seed `PURGE_LOCK` (`znpg`, `0x7a6e_7067`), as the tick seeds its lock with `TICK_LOCK` (`zn_sql::queue`).
  - *The install run and the deletion* (section 5 "Shipped data", "A hold holds back the contract"). The
    install's data half walks every tenant id (`Control::tenant_ids`) and writes shipped rows per tenant, so
    without a rule it could write rows after the proof, and a `deleting` tenant, whose rows are half gone, could
    fail its data steps, be held and hold back the contract (`ZN-M091`). So: the tenant listing of install and
    sync (on the owner connection) skips `deleting`, and the contract's count of tenants that have not finished
    a release does not count one. The data half itself runs as the application role, which reaches no control
    table (7.1 "Own sets, not lists of what is refused": the start refuses any right outside the role's set), so
    it cannot read or lock `zn_tenant`; a `FOR SHARE` there would also need `UPDATE` on it, letting the
    application role rewrite a tenant's status. It uses the purge's advisory key instead: every transaction of
    the data half for a tenant pipelines, ahead of its batch, `SELECT zn_guard(CASE WHEN
    pg_try_advisory_xact_lock_shared(hashtextextended($1::text, PURGE_LOCK)) THEN '{}'::int8[] ELSE
    ARRAY[$1::int8] END, 'ZNV07', 0, 0)`, the pattern `queue::complete_held` already uses. A failed try raises
    instead of answering false, so the server discards the rest of the pipeline up to its `Sync` and the batch
    never runs: an answer read in Rust would come after the batch had already executed, and its writes could
    deadlock with a purge page's row locks (`40P01`), which would stop the whole install run. `ZNV07` is a new
    verdict of `zn_guard` ("tenant being deleted"; its body's verdict pattern widens from `ZNV0[1-6]` to
    `ZNV0[1-7]` in L2's migration, and the function stays in the application role's set), decoded like the
    others to `DbError::Verdict` (`ZN-S330`). The install treats SQLSTATE `ZNV07` as "skip this tenant this
    run": the transaction is rolled back, the tenant is neither held nor marked synced, the run goes on with the
    next tenant, and nothing is fatal; any other error keeps its meaning. An advisory lock needs no right on any
    table. Budget: 1 statement in the same pipeline, 0 added round trips. The purge holds that key exclusively at session level from before step 1 through the commit of the
    end, so no install transaction can commit a row of the tenant between the proof and the end; a share held
    first makes the purge's `pg_try_advisory_lock` fail, and it passes the tenant until the next run, as it
    passes one another `zn maintain` holds. Rows an install transaction wrote while no purge held the key (its
    listing taken before the move) are deleted by the next run's pages, and the proof catches any it missed. A
    lock on the key rather than on the row also keeps the move to `deleting`, one `UPDATE` of a page of up to
    1,000 tenants, from waiting behind one tenant's long install transaction and stalling the whole page. The
    end takes no `FOR UPDATE`, dropped with the row lock: the key is what keeps the install out, and the end's
    `DELETE` takes the row's lock itself, so a concurrent operator command on the tenant either commits first
    (its rows cascade or are found by the end's check) or fails on the foreign key. The sync mark
    (`zn_tenant_sync`, owner connection) joins `zn_tenant` `FOR KEY SHARE` and writes nothing for a tenant that
    is gone or `deleting`: the key share conflicts with the end's `DELETE` of the row, so a mark that started
    before the move either commits before the end's `DELETE` goes on, and the end then deletes its row, or finds
    the tenant gone, and never lands after the end.
  Steps, each idempotent, so a stopped run goes on at the next:
  1. *Secrets and keys first (crypto-shred).* The tenant's `zn_tenant_key` rows are deleted before any other
     row but its secrets, on the owner connection (`sql-0006` revoked `DELETE` from the application role only),
     so from that moment no sealed secret of the tenant can be opened, even if the rest of the run stops (7.6 "Moves and
     deletes"). `zn_secret`'s `(tenant_id, key_version)` is a `restrict` foreign key to `zn_tenant_key`
     (`zn_sql::secret`), so deleting the keys alone fails with `23503`. The tenant's `zn_secret` rows are
     therefore deleted first, in pages of `ZN_TENANT_PURGE_PAGE`, and the keys go in the transaction of the
     last page, after its secrets, with the foreign key checks on. Chosen over replica mode for this step:
     deleting the sealed values with their keys is the point of the shred anyway, and every commit keeps the
     foreign key true, while keys deleted with the checks off would leave committed secrets pointing at no key,
     which a stopped run would keep and a later `VALIDATE CONSTRAINT` or a restore would trip on. Encrypted
     blobs (7.8 "Encryption at rest per tenant", later) are shredded by the same step, since their data keys
     are wrapped by the tenant's key.
  2. *Rows, page by page.* Every tenant table is listed from the catalog at run time: every table of the
     framework schema with a `tenant_id` column and row-level security forced, module and framework tables
     alike, retired columns and archives included, and for a partitioned table (the audit log, the change log
     and the outbox once built) each leaf partition, oldest first. Each table is emptied by keyset pages over its
     primary key, which leads with `tenant_id` (rule 8): `DELETE ... WHERE tenant_id = $1 AND (key) IN (SELECT
     key ... WHERE tenant_id = $1 AND (key) > $after ORDER BY key LIMIT $page)`, one transaction per page that
     sets `zn.tenant_id` (row-level security stays on, section 5: owning a table does not bypass `FORCE`) and
     `session_replication_role = replica` transaction-locally, so foreign key triggers do not fire. Reasons,
     measured (below): composite foreign keys between module tables are `restrict`, `cascade` or `set null` and
     may form cycles, so no table order deletes every graph, while with the checks off any order works; and each
     check is an index probe per row, which made a referenced table's page 2.7 times slower. Safe because every
     row of the tenant goes and every key is tenant-led, so no other tenant's row can be left pointing at a
     deleted one, and row-level security still confines each statement to the one tenant. The setting needs
     `GRANT SET ON PARAMETER session_replication_role TO <owner role>` (Postgres 15 and later), which the
     deployment's role script gives next to the other grants; the owner can already drop any constraint of its
     tables, so it gains no power. The run checks the privilege first and refuses with `ZN-H606` before it
     deletes anything. A trigger on a tenant table would not fire either: none exists (the planner makes none;
     the only triggers are on control tables) and the deletion may never rely on one. The keyset `$after`
     matters: a page that restarts from the tenant's first key walks the dead index entries of every earlier
     page, measured at 11.2 ms a page after 500,000 deleted rows against 4.8 ms with the keyset. A failed page
     (a lock wait past the transaction timeout, a lost connection) is retried with backoff and jitter
     (`ZN-H609`, logged); after three failures the tenant is left for the next run.
  3. *Files.* Once the filestore exists: every object under the tenant's prefix `t/<tenant id>/` is deleted by
     the store's paged `list(prefix, after)` and `delete(keys)` (up to 1,000 keys a call on S3), and the prefix's
     incomplete multipart uploads are aborted, through zn-files and zn-egress as every store call is (rule 12).
     The listing is by prefix, not by rows, so it finds objects whose rows were already deleted by an earlier
     run, or that no row ever named (a crashed upload).
  4. *Proof.* One statement over every table and leaf with a `tenant_id` column, listed again from the catalog
     at proof time whatever its row-level security, the control tables aside (not the deletion's list, so a
     table a migration added meanwhile, or one wrongly made without row-level security, is caught): an array of `EXISTS (SELECT 1 FROM
     t WHERE tenant_id = $1)`, one probe of each table's tenant-led key; measured at 4 ms of execution for 302
     tables (below). Every element must be false; then the store listing under the prefix must be empty, and no
     multipart upload left. A table with rows answers `ZN-H607` with the table's name and its row count only,
     never row data; objects left answer `ZN-H608` with their count. A failed proof leaves the tenant `deleting`
     for the next run. The store listing runs before the transaction of steps 4 and 5 (a store call never
     holds a database transaction open); the database half of the proof runs inside it, under the exclusive key.
  5. *The end.* In the proof's transaction, still under the exclusive key (above), with `session_replication_role` left at `origin`, since the
     cascades and the host change trigger are triggers and replica mode would skip them: it deletes the `zn_tenant` row first (its hosts in
     `zn_tenant_host` and its named entries in `zn_feature_tenant` go by their foreign keys' cascade, and the
     host change trigger records the hosts), which waits for any sync mark holding its key share, then the
     tenant's `zn_tenant_sync` row, which has no foreign key to `zn_tenant` (`zn_sql::control::sync_table`) and
     would otherwise outlive it, in a later statement, so it sees a mark that committed meanwhile; then it checks every control table keyed by tenant: today `zn_tenant_host` and `zn_tenant_sync`, and
     `zn_feature_tenant` once built (the tables of `CONTROL_RELATIONS` with a `tenant_id` column; `zn_control_audit`
     keeps the tenant id on purpose, below, and `zn_tenant_change` keys hosts, not tenants), a test comparing
     that list with the control tables that have the column, so a new one cannot be missed. A row left fails
     the transaction with `ZN-H607`. Then it appends the `tenant.deleted` record with the proof: the tables
     checked, the rows deleted, the objects deleted, the start and end times, ids and counts only. The record
     and the deletion commit together. `zn maintain` also writes one JSON line per deleted tenant to stdout
     (tenant id, time, the record's `seq` and hash), shipped off the host with the audit anchors (7.7
     "Anchors").
  - *Restores.* A point-in-time restore to a time before a deletion brings the tenant back with its last
    state. The restore runbook feeds the shipped deletion lines to `zn tenant forget --from FILE`, which moves
    every listed tenant that exists again to `deleting` (and records it, `ZN-H611` logged per tenant), so the
    next `zn maintain` deletes it again. A tenant already `closed` or `deleting` in the restored data is deleted
    again by the normal run, since its `delete_after` has passed. The runbook runs `forget` before the restored
    database serves any traffic, because a restore to a time before the close brings the tenant back `active`
    (or `trial`) while its objects are already gone from the store, which a point-in-time restore of the database
    does not bring back; served, it would answer with files missing. Only deletions in the shipped lines are
    replayed: a deletion that finished after the last line shipped off the host is not, and its tenant comes
    back; the runbook says so, and the anchor shipping interval (7.7 "Anchors") bounds that window.
  - *Legal retention.* The tenant's `zn_audit` partitions' rows go with it, by design: as a processor, znova's
    operator deletes or returns the customer's data at the end of the contract, and the tenant's audit log is
    the customer's data (its users' actions on its records). What is kept is the operator's own record: the
    control audit chain (below), ids, states, reason codes, times and counts only, never a name, a host or row
    data, for `ZN_AUDIT_KEEP_MONTHS`, and the shipped deletion lines for as long as the operator keeps its
    anchors. A whole-tenant export handed to the customer before the close is listed under "Not now".
  - *Pace and fair share* (rule 18). One tenant at a time, one owner connection, pages of `ZN_TENANT_PURGE_PAGE`
    rows (1,000, 100 to 10,000), a pause of `ZN_TENANT_PURGE_PAUSE_MS` between pages (10 ms, 0 to 10,000) so
    the write-ahead log and replicas keep up and requests keep their share of the database, and at most
    `ZN_TENANT_PURGE_RUN_S` (600 s, 10 to 86,400) of deletion per `zn maintain` run, after which it stops at a
    page boundary (`ZN-H610`, logged) and the next run goes on. Data is not capped: a tenant of any size is
    deleted, over as many runs as it needs. Each statement has the owner connection's statement timeout.
  - *Measured* (lead, 2026-12-21, Postgres 18 dev container on the development VM, 2 cores; a scratch database of
    a parent table with three tenant-led indexes and a child with a `restrict` composite foreign key, 1,000,000
    rows of the deleted tenant beside 900,000 of nine others; dropped after): a keyset page of 1,000 rows took
    4.8 to 5.7 ms on the parent and 4.2 to 5.8 ms on the child, flat over 500 pages; restarting each page at the
    tenant's first key grew from 6.0 to 11.2 ms; deleting the referenced table with the foreign key checks on
    took 13.5 ms a page against 5.0 ms in replica mode; deleting a referencing and a referenced row in one
    statement passes `restrict` (checked at the end of the statement); a non-superuser owner given `SET` on the
    parameter can use replica mode, and row-level security still hid every other tenant's rows there. So
    1,000,000 rows take about 5 to 6 s of one connection plus the pauses (10 s at the default), and a tenant of
    100,000,000 rows about 10 to 20 minutes, two or three runs at the default budget (a guess from the page
    figure; real tables have more indexes, and the build PR measures a module table).
- **The control audit record.** 7.7 left tenant creation and deletion waiting for "a control-side record". This
  design adds it, because a lifecycle move must leave a record that outlives the tenant: `zn_control_audit (at,
  seq, kind, via, tenant_id, body, prev_hash, hash)`, a control table partitioned monthly like `zn_audit`, with
  one head row `zn_control_audit_head (seq, hash, last_at)`. It is the same chain as 7.7: the same canonical
  body, the same hash function `zn_audit_hash` with tenant id 0 (no tenant has it; ids start at 1), so one
  definition of the hash and one verifier (`zn audit verify --control`), and `zn maintain` writes its head as an
  anchor line beside the tenants'. Appended only through `zn_control_audit_append(bodies bytea[])`, a `SECURITY
  DEFINER` owned by `ZN_AUDIT_ROLE` with the pinned search path (it joins `ddl::DEFINERS` and the start's
  definer checks), taking an array so a page of moves costs one statement, at most 1,000 bodies a call;
  `EXECUTE` is granted to the control role and the owner, `SELECT` to the control role, and the table is
  append-only for the control role (`append_only::APPEND_ONLY`, `Holder::Control`). Kinds: `tenant.create`,
  `tenant.trial`, `tenant.activate`, `tenant.suspend`, `tenant.resume`, `tenant.trial_ended`, `tenant.close`,
  `tenant.reopen`, `tenant.delete_requested`, `tenant.deleting`, `tenant.deleted`, `tenant.forget`, and for
  flags `flag.set`, `flag.tenants`, `flag.retired`, `flag.deleted`. `via` is `cli:<operator>` or `maintain`, where
  `<operator>` is `$USER` on the machine that runs `zn`, read as `zn tenant release` and `zn secret set` read it:
  unset or empty refuses the command before anything is written, and a value that is not plain text is
  `ZN-C711` (its row widened to these commands by L1). A
  body holds ids, states, reason codes, times and counts, never a tenant's name, a host, an email or any row data
  (rule 11 and 7.7 "Personal data"). Retention is `ZN_AUDIT_KEEP_MONTHS` by dropping partitions, as for 7.7.
  `ZN_AUDIT_BODY_BYTES` applies to each body.
- **Tables and migrations (section 5).** Framework migrations of the server, appended after the last `server-*`
  entry of the migration lists (today `server-0004-suspended-index`, which already follows the control role's
  reads); each carries its own `GrantRead` to the control role for what it creates, and `zn_control_audit`,
  `zn_control_audit_head`, `zn_feature`, `zn_feature_tenant` and `zn_feature_change` join `CONTROL_RELATIONS`
  (`zn_sql::control::isolation`) in the pull request that creates them, so the own-set checks know them. The ids
  below follow `server-0005-relaxed-reads` (pull request #141) and are placeholders: each is assigned at build
  time, the next free number when its pull request lands.
  - `server-0006-tenant-lifecycle` (expand, R0 and R1): the five nullable columns (metadata only); a new check
    `zn_tenant__status2__ck` allowing the five states, added `NOT VALID` and validated (R1, a scan of a small
    table that blocks no writer), then the old `zn_tenant__status__ck` dropped (the old release writes only
    `active` and `suspended`, which the new check allows, so the drop is safe in the expand phase); the two
    state checks of the columns, `NOT VALID` then validated.
  - `server-0007-tenant-lifecycle-indexes` (R1, each built concurrently on the existing table):
    `zn_tenant__inactive__ix`, `zn_tenant__trial_end__ix`, `zn_tenant__trial_close__ix`, `zn_tenant__delete_after__ix`.
  - `server-0008-control-audit` (R0, after 7.7 slice 2's migrations, whose partition ops and hash it uses): the
    control audit table, its head, the definer and the grants.
  - Readers before writers: the release that adds the columns and switches the view and the host lookup writes
    no new state; the commands that write `trial`, `closed` and `deleting` come in a later release, so release
    N-1 never meets a state it does not know (section 5 "Release N works against schema N-1 and N"). A release
    older than the readers fails closed: its host lookup reads `= 'active'`, so a trial, closed or deleting
    tenant reads as unknown.
  - Contract, one release after the readers: drop `zn_tenant__suspended__ix` (7.1's index, read by the old view
    only).
  - zn-install's new deletion files hold nothing a tenant keeps, so they join `sync/tests.rs` `OUTSIDE` with that
    reason (CLAUDE.md, "Tenants already up to date").
- **Round trips** (rule 17; each counted with `zn_testkit::Budget` when built): a request or a job admission, 0
  statements (unchanged); a view refresh, 1 statement while fewer than 10,000 tenants are not plainly active, one
  more per further 10,000 (unchanged shape); a lifecycle command, 1 statement to find the host's tenant and 1
  round trip for the compare-and-set and its record; trial expiry, the close of abandoned trials and the move to
  `deleting`, 1 round trip per page of 1,000; deletion, 1 round trip per page of secrets (the last with the
  keys), 1 round trip per page per table, one empty page per emptied table, 1 for the proof and the end
  together, plus store calls of 1,000 keys each; an install transaction for a tenant, one more statement (the
  shared advisory key, in the same pipeline) and 0 added round trips.
- **Limits** (rule 18; each a named setting with its range checked at start, `ZN-H604` outside, and a test at the
  limit): `ZN_TENANT_TRIAL_DAYS` (14, 1 to 366), `ZN_TENANT_TRIAL_CLOSE_DAYS` (60, 0 to 3,650, 0 never;
  above), `ZN_TENANT_GRACE_DAYS` (30, 1 to 3,650; also the bounds of
  `--days` and `--grace-days`, `ZN-H605` outside, and of a `--confirm` that does not match), `ZN_TENANT_PURGE_PAGE`,
  `ZN_TENANT_PURGE_PAUSE_MS`, `ZN_TENANT_PURGE_RUN_S` (above), and the renamed `ZN_TENANT_STATE_REFRESH_MS` and
  `ZN_TENANT_STATE_READ_MS` with 7.1's defaults and ranges. Listings (`zn tenant list --state S`) page by
  keyset on the partial indexes, at most 1,000 a page with `--after`, never capped.
- **Codes:** `ZN-H600` a closed tenant refused, `ZN-H601` an ended trial refused, `ZN-H602` a deleting tenant
  refused (each logged and read by the operator; an HTTP caller sees `404 ZN-H404`, like 7.1's `ZN-H510`);
  `ZN-H603` a lifecycle move from a state that does not allow it (the current state named); `ZN-H604` a lifecycle
  setting out of range; `ZN-H605` a command's days out of range or a `--confirm` that does not name the host;
  `ZN-H606` the owner cannot set `session_replication_role` (nothing deleted); `ZN-H607` the proof found rows
  (table and count); `ZN-H608` the proof found objects (count); `ZN-H609` a deletion page failed and is retried;
  `ZN-H610` a run reached `ZN_TENANT_PURGE_RUN_S` and stopped at a page boundary; `ZN-H611` a restored tenant
  moved back to `deleting` by `zn tenant forget`.
- **Tests the build PRs bring.** Rule 19: an ended trial, a suspended, a closed and a deleting tenant each answer
  on every route exactly what an unknown host answers (same status, code and body, the same statements, so no
  timing gap), with the host cached and uncached, and again with the client network's lookup allowance drained
  (the unknown host and every refused tenant's uncached host both `429 ZN-H428`, a cached one both `404`); an
  ended trial's host cached before its end is a miss after it; on the files origin each answers `404 ZN-F242`
  byte for byte like a bad link; an API key request on each is refused before its key is read, like an unknown
  host; each is refused by the job worker (no module kind leased,
  no outbound effect, framework work only, module schedules marked missed, nothing at all for `deleting`,
  `Admit::Nothing`) and by the CLI; a held tenant keeps `503
  ZN-H426` in every lifecycle state that is otherwise served, and answers like absence in every refused one; a
  trial is refused at its end second with no refresh in between (a test clock). The view: one statement per
  refresh with 0, 9,999, 10,000 and 10,001 non-active tenants; a move reaches admission after one refresh; the
  old setting names read with a warning. Transitions: every row of the table above, every refused pair answering
  `ZN-H603` with nothing written; two racing moves of one tenant, one wins; each writes exactly one control
  record in its transaction, and a refused move writes none; reopen restores `closed_from` and `trial_ends_at`,
  and a reopen racing the moment `delete_after` passes is refused (`ZN-H603`); an abandoned trial closes at
  `ZN_TENANT_TRIAL_CLOSE_DAYS`, never at 0, and an activated tenant never does.
  Deletion: a tenant with rows in module tables with `restrict` cycles, a self reference, link tables, every
  framework tenant table, two audit partitions, secrets and files is emptied and its neighbours keep every row
  (compared before and after); a tenant that holds secrets, with `zn_secret`'s `restrict` foreign key in place,
  loses its secrets and keys with no `23503`, and more secrets than a page go over several pages with the keys
  in the last; a stop after each step (keys, a page, the files, the proof) goes on at the next run and a second
  complete run changes nothing; the secrets and keys are gone before any other row; the proof catches a table
  added after the deletion's list was taken; an install run racing the deletion (its data half started before
  the move to `deleting`, and one started after) writes no row the proof does not see, a share held first
  makes the purge pass the tenant, an install transaction meeting the exclusive key raises `ZNV07` before
  its batch runs (none of the batch's statements executes, no `40P01`), keeps nothing and the run goes on with
  the next tenant, unheld;
  the data half needs no right on any control table (the own-set check still passes), the listing skips the
  tenant once it is `deleting`, and it never holds back the contract; the tenant's `zn_tenant_sync` row is gone, including a mark that started before the
  move and commits while the end waits, and a control table keyed by tenant with a row left fails the end; the end runs with the cascades and the host trigger
  firing; a missing `SET` privilege refuses with nothing deleted; the
  run budget stops at a page boundary; the advisory lock keeps a second run off; `zn tenant forget` after a
  restore; secrets of the deleted tenant cannot be opened (a canary); no record body holds a name, a host or a
  canary value. Each budget above exact.

**2. Feature flags per tenant.**

- **What a flag is.** A named switch whose value per tenant the operator controls from the control plane without a
  release: off, on, or a staged rollout to named tenants and a percentage of the others. It is never an access
  control: record rules and rights cannot read a flag (`zn check` refuses it, `ZN-H621`), because access has one
  path (rule 9) and a rollout tool must not become a second one.
- **The registry: who declares.** The framework declares its own flags in code (`zn.<name>`); a module declares
  its flags in its manifest (`flags: { new_invoices: { description, default: 'off' | 'on', client: false } }`),
  named `<module>.<name>` from outside. Names follow the identifier rule (`[a-z][a-z0-9_]*`, at most 63 bytes;
  `ZN-H622`). Modules declare through the manifest because rule 5 gives them the SDK and the manifest only, and
  because the manifest is what `zn check`, the install executor and the server already read. A module reads only
  its own flags (rule 5: a flag is not part of a module's public surface). `default` is the value with no
  operator row: `off` for a new feature, `on` for a kill switch kept around a launched one. `client: true` lets
  the client see it. At most `ZN_FLAGS_PER_MODULE` flags per module (64, 1 to 1,024; `ZN-H620` at `zn check` and
  install). The manifest change is a contract change, made first and alone (CLAUDE.md "Agents work as one
  team").
- **Tables** (control tables, not tenant tables: a flag's rollout is the operator's decision across tenants, and
  the serving process reads it on the control connection like the tenant states). Named `zn_feature*`, not
  `zn_flag*`: `zn_flag (name, set_at)` already holds the database's own switches, such as `dev`
  (`zn_sql::control::migrator::release`), and the two must never be confused or share a prefix that a
  listing or a grant could match together.
  - `zn_feature (name text primary key, state text, percent_bp int4, changed_at timestamptz)`, primary key
    `zn_feature__name__pk`: `state` is `off`,
    `rollout`, `on` or `retired`; `percent_bp` is the rollout share in basis points, 0 to 10,000 (two decimals
    of a percent). A row exists only once the operator set something; no row means the declared default. The
    first `zn flag add` for a flag without a row makes one in `rollout` at the default's share (0 for `off`,
    10,000 for `on`), so named entries mean what they say from the start.
  - `zn_feature_tenant (tenant_id int8, feature text, enabled bool)`, primary key
    `zn_feature_tenant__tenant_id_feature__pk (tenant_id, feature)` (tenant-led: the cascade from a deleted
    tenant and the reload use it), and `zn_feature_tenant__feature_tenant_id__ix ON (feature, tenant_id)`,
    built in the migration that creates the table and without `CONCURRENTLY` (a concurrent build cannot share a
    transaction with its `CREATE TABLE`, and the new table is empty, so a plain build blocks nothing), which the cascade from a deleted feature row and the per-flag listing of `zn flag show`
    need (without it each would scan the whole table); foreign keys `zn_feature_tenant__tenant_id__fk` to
    `zn_tenant` and `zn_feature_tenant__feature__fk` to `zn_feature`, both `ON DELETE CASCADE`. `enabled` false
    names a tenant kept out of a rollout.
  - `zn_feature_change (txid int8 primary key, at timestamptz)`, primary key `zn_feature_change__txid__pk` and
    `zn_feature_change__at__ix ON (at)`, written by row triggers on both
    tables through one trigger function (`INSERT ... ON CONFLICT DO NOTHING`, one row per writing transaction), as
    `zn_tenant_change` is (7.1 "Host changes"): triggers so a hand edit is seen too.
- **Evaluation**, in this order: `state = off` gives false for every tenant (the emergency stop beats every named
  entry, which stay for when the rollout resumes); `on` gives true; `retired` gives false; `rollout` gives the
  tenant's named entry when it has one, else `bucket(flag, tenant) < percent_bp`; no row gives the default.
- **Stable percent bucketing.** `bucket = mix(fnv1a64(flag name) XOR tenant id) mod 10,000`, where `mix` is the
  64-bit finalizer of splitmix64. A tenant's bucket never changes, so raising the share from 1 % to 10 % to 50 %
  only adds tenants (batches), lowering it removes the highest buckets first, and the name in the hash gives each
  flag its own order, so the same tenants are not always first. Our own 15 lines rather than SHA-256 through a
  wrapper: it is no security boundary (nobody gains from guessing a bucket, and a flag is never access), it must
  be stable across releases and platforms (std's hasher is not), and it costs nanoseconds. Measured (lead,
  2026-12-21, a Python model of the function over 200,000 tenant ids in three layouts: sequential from 1, cell 3's
  range from 3 x 2^40 + 1, and every 1,000th id): chi-square over the 10,000 buckets 9,768 to 10,060 (the 99 %
  bound for 9,999 degrees of freedom is 10,331, so indistinguishable from uniform), the share at 1 %, 10 % and
  50 % within 0.03 points of the target, and two flags both on at 10 % for 0.99 % to 1.06 % of tenants
  (independent is 1.00 %); SHA-256 gave the same quality. The inputs are pinned: `fnv1a64` runs over the UTF-8
  bytes of the qualified name (`<module>.<name>`, or `zn.<name>` for the framework's), never the short name a
  module uses, and the tenant id enters as a `u64` (the `int8` id's bits; ids are positive). A golden test pins a
  table of (qualified name, id, bucket), ids near 1, near 2^40 and near 2^63 among them, so neither the function
  nor its inputs can change silently.
- **The view and its refresh** (`zn_server::flags`, a swappable cell of `AppState` like the tenant states): every
  declared flag with its rule, and the named entries as a map from (tenant, flag index) to `enabled`. Read at start
  before the job worker and the listener (a failure refuses the start, `ZN-H619`: a process must never serve on
  an empty view, which would turn a rolled-out flag off and on again), then every `ZN_FLAGS_REFRESH_MS` (2,000 ms,
  100 to 600,000, jittered by a fifth) within `ZN_FLAGS_READ_MS` (5,000 ms, 100 to 600,000, below 10.8 x the
  refresh as 7.1 requires of its views). A refresh reads `zn_feature_change` after its mark, exactly as the host
  change log is read (the previous read's `pg_snapshot`, so a change committing out of order is read once and
  never missed; retention in the same statement): one statement, nothing more when nothing changed. When
  something changed it reads `zn_feature` (one statement, its rows bounded by the declared flags) and the named
  entries by keyset over the primary key, 10,000 a page, and swaps the whole view. Reason for a whole reload over
  per-flag reads: changes are operator actions, a few a day, and one tenant-led key serves the reload and the
  cascade alike. A failed read (`ZN-H619`, logged) keeps the last view. Its own loop and settings, not folded into
  the tenant state refresh, for the reason 7.1 gives for keeping the holds apart: a failure of one must not hold
  back the other. Staleness changes no readiness: a flag is not a security control, so a stale view keeps
  serving its last values, and `zn_flags_age_seconds` alerts.
- **Refresh latency.** A change reaches every process within 1.2 x `ZN_FLAGS_REFRESH_MS` plus the read, under
  2.4 s typically and 7.4 s at worst at the defaults (the same arithmetic as 7.1); module logic sees it on its next
  call; the client on its next `GET /api/v1/auth/me`.
- **How a flag reaches module logic.** The logic call's parameters gain `flags`: the names of the calling module's
  flags that are on for the tenant, evaluated once per call (at most `ZN_FLAGS_PER_MODULE` hashes and lookups in
  memory) and frozen. The SDK reads them as `ctx.flags.on('new_invoices')`, typed by a union of the module's
  declared names, so a typo fails the type check, and `zn check` refuses a name the manifest does not declare
  (`ZN-H622`). No call into the host per check and no statement. A flag may be read in actions, handlers and
  defaults; never in a stored compute, a formula, a logic constraint or a record rule (`ZN-H621`): a stored
  value must follow from the record's data alone, or it would change with a rollout and never be recomputed, and
  a constraint judges whether data is valid, which must not change when a share moves (a record valid yesterday
  would fail today, and an install run would hold a tenant with `ZN-M089`, or not, by its bucket). A default may
  read one because it runs once, when a record is made, and its answer is stored as an ordinary value the user
  sees and can change. The job worker builds the same parameters from the job's tenant, so jobs and requests
  agree (rule 9). Install runs (`zn migrate`, which holds no flag view): logic that runs there, the defaults of
  shipped records among it, gets `ctx.flags` from the declared defaults alone, never the operator's rows. Chosen
  over giving the install a view because an install's result must follow from its target alone: the key of
  "Tenants already up to date" (section 5) holds the code and the target, not the rollout, so a run that read the
  rows would give answers that a later run, skipping the tenant, never revisits; and shipped records are the same
  for every tenant by design. Flags are never compiled into a bundle, so the build and runtime caches do not
  depend on them.
- **How a flag reaches the client.** `GET /api/v1/auth/me` adds `flags`, the names of every `client: true` flag on
  for the caller's tenant; from memory, so its statement budget is unchanged (asserted in `tests/roundtrips.rs`).
  Server-only flags are never sent, so an unreleased feature's name does not reach the browser unless its module
  says so.
- **Commands** (`zn flag`, on the control connection, operator only, each change one transaction with its
  control audit record): `zn flag list [--after NAME]` (declared flags with their state and share, keyset by name,
  at most 1,000 a page), `zn flag show <flag> [--after TENANT_ID]` (rule, share and named tenants, keyset by tenant
  id over `zn_feature_tenant__feature_tenant_id__ix`, at most 1,000 a page, each row the tenant id, `enabled`
  and the tenant's first host by name read in the same statement; never keyed by host, which is not unique per
  tenant, so a tenant with several hosts would repeat or a page boundary inside one would skip entries), `zn flag on|off <flag>`, `zn flag rollout <flag> --percent P` (P from 0 to 100 with at most two decimals,
  `ZN-H616`), `zn flag add <flag> --tenant HOST... [--file F] [--disable]` and `zn flag remove <flag> --tenant HOST...`
  (written in transactions of at most the audit page below, each with one record carrying the count), `zn flag check
  <flag> --tenant HOST` (the value and why: state, named entry, or bucket against share). An undeclared name is
  refused (`ZN-H615`); so is a change to a retired flag (`ZN-H623`).
- **Audit.** Every change appends one control record (`flag.set` with the old and new state and share,
  `flag.tenants` with the flag, the tenant ids and the count, `flag.retired`, `flag.deleted`), in the change's
  transaction. A `flag.tenants` body lists every id of its transaction, so the page is sized from the limit,
  never the reverse: at most `min(1,000, floor((ZN_AUDIT_BODY_BYTES - fixed) / per_id))` entries, where `fixed`
  is the byte length of the same body with no ids (kind, `via`, the flag's name, the count) and `per_id` the
  length the body grows by for one more id of the largest value an id can take (`i64::MAX`), both measured
  before the first transaction with the audit's own canonical encoder, so the page stays right whether 7.7's
  body writes an id as a number or as a string. Written as a bare number, `per_id` is 20 bytes (19 digits and a
  comma), and with a fixed part of a few hundred bytes that is about 800 entries at the default 16,384 bytes
  (1,000 such ids are about 20 KB, over the limit) and about 40 at the minimum 1,024; a
  body that cannot hold even one id refuses the command before anything is written, with 7.7's code. Chosen over
  a count and a hash of the ids because the record must say which tenants changed, and no other table keeps a
  removed entry.
- **Retirement and cleanup.** When no installed module declares a flag any more (removed from its manifest, or the
  module uninstalled), its row is marked `retired` (with a record) in the contract step of that release (section
  5: expand, backfill, contract), never in its expand step, so it evaluates false and every command refuses it.
  Reason: during a rolling deploy the instances of release N-1 still run code that reads the flag, and a
  `default: on` kill switch retired while they serve would evaluate false there and turn the launched feature off
  for every tenant they serve; the contract runs once no instance of N-1 is left. Until then the row keeps
  evaluating as it did, and the commands refuse changes to a flag the installed release no longer declares
  (`ZN-H615`). `zn maintain` deletes rows retired for more than `ZN_FLAG_RETIRED_DAYS` (30, 1 to 3,650), their
  named entries by cascade, with a `flag.deleted` record, in pages of 1,000. A flag declared again while its row is
  `retired` has the row deleted by that install run (with its named entries and a `flag.deleted` record), so it
  returns to no row and evaluates its declared default, like a flag declared for the first time, never its old
  state, share or entries; a flag declared again before its retirement's contract ran was never retired and keeps
  its row. `zn flag list --stale` lists flags `on`, or at 100 %, for
  more than 30 days, as candidates to remove from code.
- **Limits** (rule 18; each a named setting, `ZN-H618` outside its range at start, a test at the limit):
  `ZN_FLAGS_PER_MODULE` (above); `ZN_FLAG_TENANTS_MAX`, named entries over all flags (100,000, 0 to 10,000,000):
  each entry is memory in every process and part of every reload, so it is a protection limit and an `add` past
  it is refused whole (`ZN-H617`), never cut; it caps no business data (a rollout past it uses the percentage);
  `ZN_FLAGS_REFRESH_MS`, `ZN_FLAGS_READ_MS`, `ZN_FLAG_RETIRED_DAYS`. Every listing pages by keyset (`ZN-H624` for
  a `--after` or page size out of range), never capped. Memory: about 30 bytes a named entry, 3 MB at the default
  (computed from the layout, measured by the build PR's bench).
- **Round trips** (rule 17): evaluation, 0 statements (memory); a refresh with nothing changed, 1; with a change, 3
  plus one per further 10,000 named entries; a command, 1 to find each page of hosts plus 1 round trip per page
  written with its record.
- **Metrics** (rule 20): `zn_flags_refreshes_total{result}`, `zn_flags_refresh_failing`, `zn_flags_age_seconds`,
  `zn_flags_declared`, `zn_flags_named`; never a tenant or flag label. The evaluation's cost is a `[[bench]]` in
  the bench gate (instructions per evaluation and per logic call's flag set).
- **Tests the build PRs bring.** The golden bucket table; growing a share never drops a tenant (every share
  step from 0 to 10,000 over 100,000 ids), and the spread at 1, 10 and 50 % within a stated tolerance; the
  evaluation order (off beats a named entry, a named disable beats the share, no row gives the default); a change
  reaches admission-time evaluation after one refresh, a change committed out of order is read once; one
  statement per refresh with nothing changed; a failed refresh keeps the view and a failed start refuses; the
  limit refuses an `add` whole; logic sees only its own module's flags and the same values in a request and a
  job; `zn check` refuses a flag in a compute, a formula and a record rule, and an undeclared name; `/auth/me`
  carries only `client: true` flags with its budget unchanged; `zn check` refuses a flag in a logic constraint,
  and an install run's logic sees the declared defaults whatever the rows say; retirement only at the contract,
  with an instance of the previous release still evaluating a `default: on` flag as on during the expand; the
  cleanup after the period; a re-declared flag back to no row and its declared default; every change writes
  exactly one control record, and a `flag.tenants` page of ids of 19 digits fits `ZN_AUDIT_BODY_BYTES` at its
  default and at its minimum; `zn flag show` pages a flag whose tenants have several hosts with every entry once;
  a deleted tenant's named entries go with it, and a deleted feature row's by the `(feature, tenant_id)` index.

**Build plan**, one pull request each, in this order, each with its docs, its tests and the reviewer:

- L0 (prerequisite, already queued): 7.7 slice 2, the audit log (AUDIT-1).
- L1: the control audit record (`server-0008-control-audit`, the definer, `zn audit verify --control`, the anchor
  line) and `tenant.create` writing it.
- L2: lifecycle readers: `server-0006` and `server-0007`, the view of tenant states with the renamed settings, the
  new refusals and their order, the job worker's rule per state; every reader of `zn_tenant.status` in zn-sql's
  control code (the host lookup, the warm-up's `active_hosts`, `tenant_activity`) moved to "active or trial", with
  a test that lists them so none is missed; the host cache's trial end; `Admit::Nothing`; the install and sync
  listings skipping `deleting`, the contract not counting it and the data half's shared advisory key, so they are in
  place before any release writes `deleting`; the rule 19 tests. No writer of a new state.
- L3 (a release after L2): the `zn tenant` lifecycle commands and `zn tenant show` and `list`, trial expiry, the
  close of abandoned trials and the move to `deleting` in `zn maintain`.
- L4: final deletion, its statements in `zn_sql::purge` and driven by zn-install, run by `zn maintain`, without
  the store step while no files table exists;
  `zn tenant forget`; the operations guide's deletion and restore pages. The filestore's first build step that
  stores objects (7.8 build step 3) adds the store step and its proof in the same pull request, so no object is
  ever stored without a way to delete it with its tenant.
- L5: the flags contract change alone: manifest `flags`, SDK types and `ctx.flags`, the `zn check` rules.
- L6: flag tables (`server-0009-features`, its indexes built in the same migration as the tables, without
  `CONCURRENTLY`, since they are new and empty), the view and refresh, evaluation with the golden table and the bench,
  the `zn flag` commands with records.
- L7: flags in logic parameters (requests and jobs) and in `/auth/me`, with the round trip tests.
- L8: retirement at the contract step and cleanup; the contract of L2 (`zn_tenant__suspended__ix` dropped, the old setting names
  refused); the operations guide's flags page.

**Section 12 concepts.** Apply: caching (both views in memory, refreshed on an interval from indexed reads and a
change log, zero statements per request); database index (a partial index per lifecycle path, tenant-led keys
for the deletion's keyset and the flag entries); consistent hashing (the stable bucket per flag and tenant, so a
growing share only adds tenants); SQL transactions (each move or flag change commits with its record; the end of
a deletion commits with its proof record); idempotency (every `zn maintain` step and every deletion step runs
again safely; moves are compare-and-set); leader election (an advisory lock per tenant being deleted, the
migration lock as today); rate limiting and fair share (deletion pages bounded, paced and budgeted per run on one
connection); pub/sub (the flag change log read by every process, the same mechanism as host changes); replication
and backup (what a backup keeps of a deleted tenant, and the replay of deletions after a restore); object storage
(deletion by tenant prefix, proven empty); sharding (tenant-led keys make a tenant's rows one range per table, and
a cell keeps its own control tables and lifecycle); monitoring (states, refreshes, ages, deletion progress in
`zn maintain`'s report). Do not apply: message queue (deletion runs in `zn maintain` on the owner connection,
which jobs never hold, rule 19); read replicas (the views read the primary, since replica lag would stretch the
refusal of a closed tenant); load balancer (each instance converges on its own within one refresh); circuit
breaker (no new outbound path; store calls use egress's); WebSockets (a closed tenant's subscriptions end at the
next refresh once realtime exists; flags reach the client on its next read); saga (the database and store steps
of a deletion are ordered and idempotent with one proof over both, so nothing needs compensating); CAP (both
views fail closed for refusals and keep the last value for flags); Bloom filter, search index, NoSQL, stream
processing, CDN and API gateway beyond the existing admission layer (nothing here needs them).

**Not now.** Self-service closing by a tenant administrator (a route that proposes a close the operator
confirms, once plans and billing exist; an owner decision about money); a billing system driving trial and
suspension (the commands are its interface); a public status page telling a closed tenant's users why (a frontend
matter, and it must not tell closed apart from absent to strangers); per-user or per-company flags (tenant only,
so evaluation needs nothing but the tenant id); flags inside formulas; a silo tenant's deletion (its own
database, dropped by the operator after the same proof, when silos exist); a whole-tenant export (records, files
and the tenant's audit log) handed to the customer before the close, the "return" half of a processor's "delete
or return" (until it exists, the grace period and `reopen` are the window in which the customer takes its data
out through the channels that exist).

## 8. Operations

- Packaging: one glibc binary (x86_64, aarch64) with the client embedded; hardened minimal container base.
- Self-host: `znova init` then `docker compose up -d`; `znova upgrade`
  plans, backs up, swaps, health-checks and reverts automatically. No auto-update by default. A
  single-machine self-host keeps migrating at startup (owner, 2026-12-05, Q6: section 5), in a process of
  its own: the self-host files (not written yet) run `zn migrate` as a one-shot compose service that the
  server waits for (`depends_on: condition: service_completed_successfully`), or start the container
  with `zn migrate && exec env -u ZN_ADMIN_DATABASE_URL zn serve`, so the serving process never has the
  owner URL, not even in its environment (2026-12-18, review of the `migrate-out` PR: a file setting
  would not help, the same user rereads the file). `ZN_MIGRATE_ON_START=on` stays for development. More
  than one instance uses the separate step as in SaaS.
- SaaS: Kubernetes with CloudNativePG; regions built from cells. A cell is one Postgres cluster (primary
  plus replicas) with the app instances that serve only it (owner, 2026-12-05, Q1: sections 3 and 7.1). A
  release runs `zn migrate` as a Kubernetes Job before the rollout; the servers only check the schema
  version (owner, Q6: section 5).
- Observability: OpenTelemetry from Rust into a VictoriaMetrics/Logs/Traces + Grafana stack. Every
  request counts SQL statements, round trips and engine time. `tenant_id` is never a metric label.
- Performance gates use deterministic numbers in CI (instruction counts, committed SQL query budgets);
  open-loop load tests only, never closed-loop p99.
- Round-trip budgets as built (2026-11-25, CLAUDE.md rule 17): `zn_sql::meter` counts, per tokio
  task, every request `zn-sql` sends (statements, syncs, prepares) and the round trips (a request sent
  while another of the same task is in flight rides the same wave, so pipelined or `try_join!`ed
  statements are one round trip). It exists only behind zn-sql's `meter` feature, which only
  `zn-testkit` (a dev-dependency) enables, so no release build carries it; the production request
  metrics above come with the observability work. `zn_testkit::measure` scopes a future and
  `zn_testkit::Budget::check` compares exactly: above the budget a change must say why here and raise
  it, below it the budget comes down, so the committed numbers always state what the code sends.
  A wave (`db/wave.rs`, MR-5, 2026-12-17) is itself in flight in the meter (`meter::hold`) and in the
  observability context (`zn_obs::db::hold`, so the production round trips per request and per
  channel count it the same way, and its time is the whole wave's) from before its first request
  until its last answer is read, so its requests always ride it: counting by the
  requests alone, a task preempted between two requests of one wave on a loaded machine could read
  the first answer before queuing the second and count two round trips where nothing waited. The
  guard is per wave, so a wave of another job in the same measured task never hides that job's own
  wait. No count moves on a run that was not preempted: every route budget of
  `crates/zn-server/tests/roundtrips.rs` passes unchanged. Requests sent outside a wave
  (`try_join!` of single statements) keep the request rule; on a pool of threads they can still read
  a whole round trip in one poll, so a budget that depends on two independent chains overlapping
  runs on one thread (`crates/zn-jobs/tests/budget.rs`, the two-job visit). A commit sent in its own
  task (`Tx::commit`) gives the tenant's lane share back before its answer wakes the caller, so the
  caller's next transactions (a visit's jobs) never wait for that task to be scheduled again (the
  rule of "release guards before replies").
  `crates/zn-server/tests/roundtrips.rs` holds one budget per route the server declares (it reads the
  `.route(...)` calls) and fails on a route without one. One statement may hold the scopes of several
  models (a read's joins). The root's scope is compiled by the request handler, the joined models'
  scopes and the orders by one `Compiler` per read (each model's scope compiled once); their `Exists`
  aliases (`t1`, `t2`, ...) may repeat between the two, which is sound because an `Exists` alias is
  only visible inside its own subquery and the renderer refuses one that shadows an alias in scope.
  Each joined scope is rebased from the root alias onto its join alias (`Cond::rebase`); join aliases
  (`r1`, `n1`, ...) are names the compiler never gives, so no rebased column can name another
  table. Nested rows come back as `array_agg(ROW(...))`, decoded from the
  binary `record[]` format into the same values a flat column gives (no JSON text, so decimals and
  instants stay exact).
  Point lookups are prepared (2026-11-26): a read whose root rows are picked by id at the top of its
  filter (`t0.id = $n`, `t0.id = ANY($n)`) is a primary-key probe for every tenant, so each reader
  connection keeps it as a named statement keyed by SQL text (at most 256, the least recently used
  dropped first, gone with the connection) and later runs skip parse and planning. The cache is keyed
  by a 64-bit hash of the text computed once per call, the text kept to compare on a hit (a second
  text with the same hash is never cached), and is a segmented LRU in O(1) per call: a text enters
  probation and moves to a protected segment (at most four fifths) when used again; eviction takes
  the oldest probation entry first, so one-off texts never push out statements in steady use
  (audit2 B1, B2; the cost of a hit is a counted gate in `db/prepared.rs`). A read's selection
  follows the model's field order whatever order `fields` names, so each set of fields is one text. A form read is a
  point shape, so its nested `children` and `ref_many` laterals ride along in the same generic plan
  (each an index probe on the related table's `(tenant_id, inverse)` key, capped). A miss runs unnamed
  and prepares in the same wave, so a prepare never costs a round trip; a hit refused with `0A000` (a
  migration changed a result type) or `26000` (the statement is gone: `DEALLOCATE`, or a pooler that
  does not keep it) is dropped and run again as a miss, once. Range shapes (searches, lists, counts)
  stay unnamed and planned per call, so a skewed tenant never runs on a generic plan costed for
  another. The meter counts prepares apart (`Counts::prepares`). Requirement on deployment: the
  readers connect to Postgres directly, or through PgBouncer 1.21 or later in transaction mode with
  `max_prepared_statements` above zero (it then keeps protocol-level prepared statements per client);
  any other pooler turns every hit into a `26000` and a re-prepare, which is correct but slower.
- **Write budgets** (2026-12-15, SV-1 of the 2026-12-14 review, rule 17; `roundtrips.rs`,
  `a_write_sends_the_same_for_one_child_or_a_hundred`). No statement per record or per field on the write
  path of a create: its records of one model go in one insert (as before), their `ref_many` links in one
  `zn_sql::query::InsertLinks` per field (`unnest` of a source and a target array, so the 65,535 bind
  parameters never limit a write; one statement per `MAX_LINK_PAIRS`, 10,000 pairs, more go in further
  statements, never cut); every record the parent and its new children name is checked readable in one
  statement per target model (`links::check` over all of them; the first unreadable value in request order
  still answers `ZN-H411` at its pointer, and an error reading a later child still comes after it); every
  written record's scope is checked in one statement per model and scope (`Writer::check_scopes`,
  `id = ANY(...)`; any record outside still answers `403 ZN-H403`, also on actions and schedule pages).
  Measured with `zn_sql::meter`, before and after: an order created with 1 line 21 and 21 statements, with
  100 lines 120 and 21; a contact created with 1 person (an owner and two tags each) 15 and 13, with 100
  people 411 and 13; the order create of the record cases 22 and 21 (keyed 24 and 23, round trips 21 and
  20); a confirm of one order 8 and 8, of 100 orders 305 and 206 (then 8, below).
  **Runs** (2026-12-19, status Next 24.1): back-to-back updates of one model and field set, or
  deletes of one model, are written as one run, a locking read that never waits and one write, and
  go op by op wherever that could answer otherwise (decisions 2.3 "Writes in runs"): a confirm of 100
  orders now sends 9 statements in 7 round trips (8 in 7 for one; the run's savepoint goes with its
  locking read), a schedule page of 100 19 in 13 (18 in 13 for one).
  Creates, updates with links or a login change and the cases a run leaves to one op at a time still
  cost per record (status Next 24.4).
- **Limits per lane** (2026-12-02, contract C3; audit 1.4, 3.1-3.4, audit2 rank 3). Every connection
  carries server-side bounds set at connect as startup options (`-c statement_timeout=... -c
  lock_timeout=... -c idle_in_transaction_session_timeout=... -c transaction_timeout=... -c
  client_connection_check_interval=...`, `zn_sql::Limits`), so they cost no round trip and come after
  any options in the connection string (a URL cannot loosen them). A connection reads the five back
  once when it opens, with `server_version_num` in the same statement, before its first use (never per
  request, not counted by the meter, like the startup exchange): another value is `ZN-S326`, a server
  older than Postgres 18 `ZN-S328` (one of 16 or older already refuses `transaction_timeout` at startup,
  `42704`, answered as `ZN-S328` too). **PgBouncer**: a pooler in transaction mode does not forward
  startup options per client, so the readback refuses it; with PgBouncer 1.21 or later set the five in
  its `connect_query` (beside the prepared-statement requirement above). `transaction_timeout=0` is
  sent explicitly where it is off, so a role or database default cannot switch it on. **`jit=off`**
  (2026-12-17, measured review MR-3) rides with them and is read back in the same statement (refused
  as `ZN-S326` too): our statements are keyset pages, point probes and bounded writes, and on a
  2-million-row tenant the planner's cost passed `jit_above_cost` and spent 0.7 to 0.9 s of a 3 s list
  read compiling the plan; no statement of ours runs long enough to repay a compile. With PgBouncer
  set it in `connect_query` beside the five.
  **Lanes** of the request pool (`DbConfig::requests`): 2 shared point readers, 4 leased range
  scanners, 4 leased writers. A read the root filter picks by id (`t0.id = $n`, `= ANY($n)`) is a point
  read on the readers, pipelined and prepared; every other read (searches, lists, counts, groups,
  exact counts) runs on a scanner, one statement per lease, never pipelined, so one heavy list read
  never sits in front of form reads (head of line). The principal read (`zn_sql::principal`,
  2026-12-15) runs on a scanner too: it finds its session or user by key, but its answer carries one
  user's whole company and role lists, which are never capped, so it stays off the point readers;
  it is the same one round trip, unprepared, under the tenant's scanner share. With `scanners = 0` range reads share the readers
  as before. **Shared readers are never cancelled**: a `CancelRequest` cancels whatever the backend runs
  at that moment, which on a pipelined connection may be another request's read; their bound is
  `statement_timeout` (2 s) and their statements are primary-key probes, so a wait behind one is
  bounded too. **Cancellation of abandoned work** is by closing the socket: a dropped `Tx` or range
  read aborts its connection's driver task, which closes the socket even with a statement in flight
  (tokio-postgres alone keeps it open until the server answers), and `client_connection_check_interval`
  makes the backend notice within about a second and stop (rolling back). No `CancelRequest`: it needs a
  new TCP and TLS connection per cancel, the wrong cost under a burst of timeouts. The lane then reopens
  the connection in the background, only while it has room: a census per leased lane counts the
  connections that exist or are being opened (idle, leased, refilling) and never passes the lane size,
  so a storm of dropped leases opens at most the lane size at once, and a lease that finds no idle
  connection and no room waits for the refill in flight; waiting and opening share one deadline, the
  connect bound, so a lease never takes longer than that to get a connection. On the server, a
  dropped lease's backend lives on until its client check notices (about a second), so under a storm
  of disconnects the database briefly sees more sessions than the lanes hold; that is the price of
  cancelling by closing. The client check is Linux-only in Postgres; a server that refuses it gets the
  connection without it and one warning per lane.
  **Defaults** (each a named constant in `zn_sql::db`, operator-movable ones as `ZN_DB_*` settings):

  | | point readers | range scanners | request writers | job writers | install | control | owner (DDL) |
  |---|---|---|---|---|---|---|---|
  | `statement_timeout` | 2 s | 8 s | 5 s | 30 s (a kind's own by `Opening`) | 10 min | 5 s | 10 min (off on the `Migrator`: a DDL statement such as a concurrent index build takes as long as its table needs) |
  | `lock_timeout` | 1 s | 1 s | 2 s | 5 s | 5 s | 2 s | 3 s, five retries with jitter |
  | `idle_in_transaction` | (15 s, unused) | (15 s, unused) | 15 s | 60 s | 60 s | 30 s | 60 s |
  | `transaction_timeout` | off | off | 12 s | 295 s (the 300 s lease less 5 s) | off | 10 s | off |
  | `client_check` | 1 s | 1 s | 1 s | 1 s | 5 s | 1 s | 5 s |
  | connection wait | none (shared) | 1 s | 1 s | 30 s (the worker caps its batch) | 60 s | none | none |
  | per tenant | none | scanners - 1 | writers - 1 | writers - 1 | writers - 1 | none | none |

  Why: the request deadline is 10 s, so a range statement (8 s) and a write (5 s per statement, 12 s
  for the whole transaction as the backstop of a leaked `Tx`) end at or just after it; a row held over
  2 s by another writer is a `409` to retry, not a reason to hold a connection; reads take
  `AccessShareLock` only, so their 1 s lock wait bites exactly when DDL holds the table and the read
  fails fast instead of queueing behind the migration; an `ACCESS EXCLUSIVE` request waiting in the
  lock queue blocks every reader that arrives after it, so DDL waits 3 s and retries rather than waits
  long. `DbConfig::check` (at `Db::connect`) refuses contradictions with `ZN-S326`: a lane of no
  connections or over 256, a bound under 1 ms or over Postgres's maximum, a `transaction_timeout` on
  readers or scanners (it would end a shared connection under its pipelined reads), a range bound
  under the point one, a per-tenant share of 0 or of a whole lane of two or more; the server also
  checks the request pool against `ZN_REQUEST_TIMEOUT_MS` (each statement bound under it, the
  writers' `transaction_timeout` at least it) and the job pool against the lease (its
  `transaction_timeout` under it). `Opening` sets the statement or lock bound for one transaction,
  raising it (a job kind that needs more) or lowering it (the call kinds' record pages, section 2.3),
  in the `BEGIN` text (`set_config(.., true)` in the `SELECT` that already sets the tenant: no
  statement more; never under 1 ms, which would switch it off); the job worker moves to it in F1,
  one statement fewer per job. `Admin::connect` stays unbounded because test setup waits on advisory
  locks by design; everything else connects with explicit limits (`DbConfig::requests|jobs|install`,
  `Control::connect_with`, `Admin::connect_with`, and `Migrator::connect`, which opens on the owner
  bounds and then switches `statement_timeout` off; the `tools/check_repo.py` limits gate also
  refuses aliases of the unbounded constructors and any raw `open_owned` outside the bounded paths).
  **Waits and fair share** (load shedding, audit 3.2 and 3.4): a lease of a writer or scanner waits at
  most `Waits::connection`, then `ZN-S327`; a tenant already holding its share (`Waits::per_tenant`,
  one less than the lane) waits for one of its own to come back, holding nothing meanwhile, so it
  never takes the last free connection; the others queue first come, first served. A returned
  connection wakes only its own tenant's waiters (one wake per waiting tenant), never every waiter of
  the lane. The share map holds only tenants holding a connection (at most the lane size), the wake
  map only tenants with a caller waiting (each wait is bounded); an entry goes at zero.
  **Reconnect** (audit 3.3): a reader found closed is reopened by one caller at a time (a mutex around
  the reopen); the others wait for it, at most the connect bound, and use its connection; a failed open
  backs the lane off 100 ms doubling to 5 s with full jitter, and callers in that window fail fast with
  `ZN-S320` (the breaker on the database link). Opens that fail together count once: only an open
  started after the last counted failure doubles the wait. Retries of DDL, data steps and framework
  migrations all sleep `Retry::wait`: the backoff delay with equal jitter (half fixed, half random).
  **Answers** (`zn_server::error::ApiError::db`, the one mapping for the record API, actions and every
  channel built on them): `57014` `503 ZN-H453` `Retry-After: 2` with the fix to narrow the request or
  use the capped count; `55P03` on a writer `409 ZN-H454` `Retry-After: 1` (another change holds the
  record); `55P03` on a reader or scanner (`DbError::ReadLocked`: a read takes no row lock, so a schema
  change holds its table) and `ZN-S327` `503 ZN-H452` `Retry-After: 1` (busy, not a conflict over a
  record); the transaction ended by the server (`25P03`, `25P04`, `57P01`-`57P03`, the connection
  lost inside it or at `ROLLBACK`: `DbError::Ended`, `ZN-S320`, nothing committed) `503 ZN-H419` like
  the request deadline. **A lost `COMMIT`** (the connection closed, a fatal answer or a terminated
  session after `COMMIT` was sent and before its answer) is `DbError::CommitUnknown`, `ZN-S329`,
  answered `503 ZN-H455` with no `Retry-After` and the fix "read before you repeat": the outcome is
  unknown (a session terminated while it waits for a synchronous standby has already committed
  locally), so "nothing committed, retry" would let a client create a record twice. Only an
  idle-in-transaction end (`25P03`, before the `COMMIT` was read) stays `Ended`. A request sent with an
  `Idempotency-Key` repeats with it and resolves exactly (section 3 "Request keys"); one sent without
  reads first. `Tx::commit` runs the `COMMIT` in a task of its own, so a request cut off by its deadline (or any cancelled caller) never cuts it short: it runs to its answer, the connection goes back to the lane and the outcome is logged; the deadline middleware runs each request under a `CommitWatch`, and a request past its deadline after its `COMMIT` was sent answers `503 ZN-H455`, not `ZN-H419`. A `COMMIT`
  the server refuses on a healthy session (a deferred constraint, `40001`) is passed on as `ZN-S321`
  and the connection goes back to the lane. A `BEGIN` that meets a dead idle connection drops it
  first, so its place is free for the new one even on a full lane. The wait comes from one place,
  `DbError::retry_after`, which `ApiError::db` copies into its `Retry-After` and the sign-in routes of zn-auth
  (their own `503 ZN-A512`) use for their `Retry-After` too. The answer never names a tenant or a statement; the log line carries the
  lane and SQLSTATE (zn-sql logs each statement or lock timeout with its lane) and the route (each API
  request runs in a span with its declared path). **Metrics** (rule 20): `Db::lanes` gives per lane
  the size, connections in use, connections open (`open`: on a leased lane those open or opening,
  the census; on the readers those the server has not closed), waits and their total
  (`lane_wait_seconds`), refusals, statement and lock timeouts (`statement_timeouts_total`) and
  reopens; the lane is their only label (never the
  tenant, never the route: per-route numbers come from the error counters of the observability work,
  which also brings the exporter).
  **Connections per process** (owner question 3, accepted 2026-12-02 on the lead's recommendation): 2
  readers + 4 scanners + 4 writers + the job pool's 1 reader and 2 writers = 13, plus one control
  connection and, at startup only, the owner connection and the install pool (1 + 2, closed once the
  modules are installed). Plan `max_connections` as 13 x processes + 3 x processes starting at once +
  the superuser reserve; a PgBouncer in front changes the count it sees, not the per-process lanes.
  Tests: each zn-testkit database holds 7 (1 reader, 3 scanners, 3 writers, so the suites run the real
  range routing), and the development and CI servers run with `max_connections = 300`.
- **Operating at scale (audit 3, 2026-12-05; planned unless marked).**
  - *Partition maintenance* (owner, Q2): `zn maintain`, a one-shot command on the owner connection that the
    operator schedules (a Kubernetes CronJob in SaaS, a systemd timer or a compose service in self-host),
    creates time partitions ahead and detaches and drops expired ones; every install run also creates them
    3 periods ahead (as built: section 7.7 slice 1). When any table's headroom is under one period, readiness reports degraded (`200`, section 7.7) and the
    partition headroom metric (no tenant label) alerts. A DEFAULT partition is not used: rows would land in
    it and attaching the real partition later scans and locks it. Reason: an install left alone longer than
    its headroom would otherwise reach a period with no partition, and every insert there fails.
  - *Connection topologies* (audit 3 H3): two supported shapes. **Direct**: instances x connections per
    process (#44) plus a reserve stay under `max_connections`, enforced with `ALTER ROLE <app> CONNECTION
    LIMIT` so extra instances fail to connect instead of eating the superuser reserve, and each start logs
    the arithmetic from `SHOW max_connections`. **Pooled**: one pooler database alias per lane, each with its
    own `connect_query` (one alias cannot satisfy every lane's bounds), the owner and control connections
    always direct, and the idle-connection session-tenant probe run on a direct path. A CI job runs the lane
    limit tests through PgBouncer 1.21 or later in transaction mode.
  - *Trusted proxies* (audit 3 H1): behind a load balancer the socket peer is the proxy, so the client
    address comes from `X-Forwarded-For` (the rightmost entry that is not a trusted proxy) or PROXY protocol
    v2, and only when the peer is in `ZN_TRUSTED_PROXIES`; a header from any other peer is ignored, and
    trusting every address is refused at start. Reason: otherwise the sign-in limiter keys every sign-in of
    every tenant on the balancer's address and locks everyone or no one. Built (2026-12-18,
    `zn_server::proxy`): `ZN_TRUSTED_PROXIES` is a comma-separated list of addresses and networks (empty:
    nobody; at most 1,024, a fixed bound on an operator-typed list; a network wider than an IPv4 /8 or an
    IPv6 /16, bits set past a prefix or a name refuse the start with `ZN-H430`, so no few wide networks
    together trust every address), an IPv4-mapped address counting as its IPv4 form. Every listed address
    can set any client identity (a host inside a listed network writes the whole header itself), so the list
    names the proxies only, never whole workload networks, and each proxy must append the address it saw
    to the header or replace it, never pass a client's header through untouched (the operations guide says
    so). From a trusted peer
    the walk goes right to left over every `X-Forwarded-For` line (last line first; bounded by
    `ZN_MAX_HEAD_BYTES`), skips trusted hops and takes the first entry that is not trusted (`1.2.3.4`,
    `1.2.3.4:port`, an IPv6 address, `[v6]` with an optional port); every hop trusted means a request from
    inside, the leftmost; no entry, the peer. An entry that is not an address (`unknown`, an obfuscated
    name, a zone id, leading zeros, bytes that are not text) stops the walk at the last trusted hop, never
    turning garbage into a client identity, and so does a walk past `MAX_HOPS` (64) trusted hops, which
    bounds the work a header from inside a listed network can ask for (at most 64 entries, each against at
    most 1,024 networks; a real chain has a few). The result is the request's `ClientIp`, read by the sign-in limiter, the unknown-token
    allowance and the host lookup allowance; `zn_client_address_forwarded_total{result="ok|malformed|too_long"}`
    counts it (`too_long`: the walk stopped at `MAX_HOPS`, told apart from a broken entry, 2026-12-18). No statement and no allocation per request (the walk splits the header in place). A bench
    of the walk at the head limit is a follow-up: its baseline must be measured under valgrind before the
    bench lands, never seeded by CI (rule 20). PROXY protocol v2 and
    the standard `Forwarded` header are follow-ups for when a deployment needs them (the listener would
    read PROXY v2 before HTTP). Tests: `crates/zn-server/src/proxy/tests.rs` (parsing, refusals, the walk)
    and `crates/zn-server/tests/proxies.rs` (two clients behind one proxy get their own host lookup
    allowance, a forged left entry and an untrusted peer's header are never read, no list trusts nobody).
  - *Restore* (audit 3 C3, R2): point-in-time restore of a cluster bumps the restore epoch (section 3
    "Change log and history"), so every external projection and client cache rebuilds; per-tenant restore
    uses the tenant move tool fed from a restored copy (which deletes the tenant's `zn_tenant_sync`
    row, section 5 "Tenants already up to date"); a restore drill runs in CI on a small fixture
    (restore, start, read, write, consumers resume); file bytes are restored before metadata and the key
    file is backed up apart.
- **Waves** (2026-12-11, contract C4a; built in zn-sql, the server
  switches to them in C4d). A write is statements sent together without waiting (`zn_sql::Wave`, items by
  position, `db/wave.rs`): `Db::write` sends `BEGIN` with the tenant and the `Opening`, every statement and
  `COMMIT` (or `ROLLBACK`, a dry run) in one round trip whatever the length; `Db::open` keeps the
  transaction open for `Tx::send` and `Tx::finish` (one round trip each, the 2-round-trip path when the
  sandbox needs answers first). At most `MAX_WAVE_ITEMS` (64) statements per wave (`ZN-S316`), every item
  rendered and checked (tenant, answer budget, lock cap) before anything is sent.
  - *The commit rule.* A write committed only if every statement and the `COMMIT` succeeded: a `COMMIT` in
    an aborted transaction answers `ROLLBACK` without an error, so the first failure decides and later
    statements (`25P02`) are not reported (`WaveError { at, error, outcome }`). `Outcome::RolledBack` when a
    statement got a server answer before the end (the transaction was aborted there) or the end refused;
    `Unknown` (`ZN-S329`, reused: it already means "lost after `COMMIT` was sent") when the connection was
    lost with the `COMMIT` sent and no server answer said otherwise; `Committed` when everything succeeded
    but an answer could not be decoded (`ZN-S322`, a bug, the write is saved). A connection seen closed
    before sending sends nothing (`ZN-S320`); a pooled writer whose session is gone at `BEGIN` (answered,
    so nothing ran) is replaced and the wave sent once more. A request the client cannot queue (it
    fails on its first poll, with no server answer) stops the join from sending anything behind it,
    above all the `COMMIT`; the connection then closes, which rolls back the part already sent
    (review of #55; unit-tested on the join with fake requests). A failed wave aborts the transaction
    for every later wave: `Tx::send` answers `25P02` with nothing sent and `Tx::finish` rolls back
    (tested). A dropped wave future marks the transaction failed and the dropped `Tx` closes its
    connection (the backend stops within its client check, tested under 1.5 s).
  - *Verdicts in SQL.* Checks Rust does not need before `COMMIT` are a `Guard`: one `SELECT` calling
    `zn_guard(bad int8[], verdict text, op int4, rule int4)` once per check, left to right, each probe an
    `ARRAY(... LIMIT 10)` of failing ids (`Probe::Rows`: listed rows matching `fail`; `Probe::Absent`:
    listed ids with no row matching `ok`). A failing check raises `ZNV01`-`ZNV05` (missing, version, out
    of scope, reference, check `rule`), decoded to `DbError::Verdict { verdict, op, ids }` (`ZN-S330`): ids
    and the op only, never values. Class `ZN` is outside every class Postgres uses, and `zn_guard`
    refuses any verdict not of ours, so it cannot fake a serialization failure or a terminated session.
    The fourth argument (not in the first sketch) carries a check's index back, and a lock's cap.
  - *Locks.* `Lock` takes the rows of a condition `FOR NO KEY UPDATE` in id order (`ORDER BY id` below the
    lock, so two writers on overlapping rows queue instead of deadlocking: 200 crossing rounds, no
    `40P01`) and answers their ids. Its cap is checked in SQL: the statement locks `cap + 1` rows and a
    row past the cap raises `ZNV06` (`ZN-S334`), because a check in Rust would come after the pipelined
    `COMMIT`. The cap is at most the pool's `DbConfig::lock_cap`, the operator setting `ZN_LOCK_CAP`
    (10,000 by default, 1 to `MAX_LOCK_CAP` 1,000,000, checked by `DbConfig::check`; a lock asking
    more than the pool's cap is `ZN-S334` before sending). It protects one statement,
    never the data: a write over more rows than the cap hands the work to a job that walks them in keyset
    pages (the fan-out job of section 4), each page its own wave.
  - *Prepared texts wait for C4b.* Write texts still change with the row count (one `VALUES` row per
    record), so preparing them per writer would only churn the cache; C4b binds arrays and makes the text
    stable, then point-shaped writes are prepared like the readers'.
  - *The request key's seam.* Positions are the seam for whatever must run first or last in a write: an
    `Idempotency-Key` claim is the item pushed first and its finish the last before `End::Commit`
    (design in the private research notes); the wave needs nothing more for it but `Item::Fixed`, a
    statement whose text only zn-sql builds. Built (section 3 "Request keys"): the server sends the
    claim with `BEGIN` through `Db::open` and the finish with `COMMIT` through `Tx::finish`, so a keyed
    commit relies on the key, not on `Tx::commit`'s spawned commit, when its caller is cancelled.
  - Round trips: `Db::write` 1 whatever the wave's length (a 12-statement wave is 15 statements, 1 round
    trip, `tests/wave.rs`), `Db::open` + `Tx::send` + `Tx::finish` 3. `Db::waves()` counts waves,
    statements, commits, failures, verdicts and unknown outcomes per pool (rule 20).
- **Observability as built** (PR 1, 2026-12-13; owner answers 21-28, audit2 K, audit 6.1/6.2;
  design in the private research notes). OpenTelemetry is the standard we speak, not the SDK we link: W3C trace
  context now, OTLP for traces in PR 2, both written by small encoders in `zn-obs` (the SDK crates,
  `prometheus*` and `metrics*` are banned in `deny.toml`). Grafana and the VictoriaMetrics stack stay
  optional outside services. What PR 1 built:
  - `zn-obs` (a leaf crate, tokio only): trace and span ids, `traceparent` parsed strictly; `scope` runs
    a unit of work (request, job, tick) in a task-local with its channel, route, tenant, user and
    company; zn-sql's send and prepare report each request to it (`db::sent`), so every scope knows its
    statements, round trips and database time without the test-only meter; a registry whose labels are
    closed `&'static str` sets fixed at startup (`tenant`, `tenant_id`, `user`, `host`, `ip`, `model`,
    `id`, `company`, `path`, `url`, `email`, `session` refused, a value named twice refused, at most
    5,000 series, `ZN-V902`); values pulled at scrape time from every `stats()` (`Source`); the
    Prometheus text writer; a bounded line queue drained by one thread (`ZN-V904` when it drops).
  - zn-server `observe.rs`: one scope per request, outermost, so a deadline cut is seen with its `503
    ZN-H419` and a request whose client went away is recorded as class `cut` by a guard inside the
    scope. Metrics by route template (`ROUTES`, every declared route, `unmatched` for the rest) and
    status class; errors by code (`codes()`, every `ZN-H`, `ZN-A` and `ZN-F` row of
    `docs/error-codes.md`, compiled in with `include_str!` and read once at startup, then `other`: a
    branch adding a code changes nothing here). `ROUTES` stays a list kept by hand (axum cannot list a
    router's routes); `tests/observe.rs` fails on a declared route missing from it and CLAUDE.md's
    "Nothing goes stale" map names it. A route's id is one hash lookup by its template. One request line per request (`ZN_LOG_REQUESTS`: ids, route, method, status, code,
    channel, tenant, company and user ids, time, statements, round trips, database time), never the
    path, query, headers, bodies, values or the client address. Every answer carries `zn-request-id`
    (the trace id) and every JSON error answer a `"request"` member with the same id, added by the
    layer (only to an answer with `Content-Type: application/json` of at most 64 KiB), so error.rs and
    zn-auth are unchanged. The caller's `traceparent` is joined only with `ZN_TRACE_TRUST_PARENT=true`
    (behind a proxy that sets or strips it). PR 1 scopes HTTP and local requests only; the job,
    schedule, install and boot channels exist in `zn_obs::Channel` and get their scopes in PR 2 (until
    then their statements count under `other`; a job run has its scope since "Job and sandbox metrics").
  - zn-server `metrics.rs`: the operator listener on its own address (`ZN_METRICS_ADDR`, never
    `ZN_LISTEN`): `GET /metrics` only, the bearer token first (`ZN_METRICS_TOKEN_FILE`, required off
    loopback; only its SHA-256 is kept, compared in constant time, a missing and a wrong one get the
    same `401`), then the rate (`ZN_METRICS_PER_SECOND`, `429` with `Retry-After`), then one scrape at
    a time (`ZN_METRICS_TIMEOUT_MS`, `503`), all `ZN-V905`. Refused scrapes have a rate budget of
    their own (the same size): a flood of bad tokens gets `429` itself and never takes the real
    scraper's share (the token check before the rate costs one SHA-256 per refused request, which the
    refused budget does not bound; the listener is an operator address, not a public one). The window
    is a `Limits` field (1 s from the settings), so tests use a long one and depend on no wall clock.
    A scrape sends no statement. Sources: both pools' lanes, prepared statements and waves
    (`zn_db_waves_total{pool,outcome}`: committed, verdict, unknown, failed, open; and the statements
    they sent), each pool's answer memory (`zn_fair_*{pool="answers_requests|answers_jobs"}`) and
    scanners dropped mid-answer (`zn_db_cut_drops_total{pool,lane}`; C5b), answers written
    longer than counted (`zn_answer_undercounted_total`, never expected; C5b), the write path's runs
    (`zn_write_runs_total{outcome}`, `zn_write_run_ops_alone_total`; 2.3 "Writes in runs"), the job
    worker's job and effect slots, the tenant cache and holds, the log queue, the process, the per-channel
    statement counters, the build. Known gaps (sources written, nothing to
    read yet): `EgressShares` (`Egress::stats`: shares, failed names, breakers) waits for the server's
    first `Egress`, which pushes it beside `metrics::sources`.
  - JSON logs (`ZN_LOG_FORMAT=json`) through the line queue (`ZN_LOG_QUEUE`, `ZN_LOG_QUEUE_BYTES`), a
    second rule-11 line redacting any field named like a password, token, secret, authorization,
    cookie, credential or key, in any case; the text format applies the same rule (`text_fields`).
    The queue and its writer thread swap two deques made once (room for 1,024 lines), so queuing a
    line allocates only the line. Lines still queued after 2 s at exit are reported as `ZN-V906`.
  - Postgres logs slow statements (`log_min_duration_statement=250ms`) without their bind parameters
    (`log_parameter_max_length=0`: values, password hashes and token digests never reach the
    Postgres log, rule 11; `dev/compose.yaml`, and the same setting for every deployment).
  - Gates: `tools/check_repo.py` fails on a reporting method outside tests (any `pub fn x(&self) ->
    XStats`, any `pub fn x(&self)` whose return type holds an `XStat` or `XStats` type, such as an array or a
    `Vec` of them, each of them named (review 2026-12-19: the request-key meter's `snapshot` escaped the
    narrower pattern), and
    any `pub fn stats(&self ...)`) that `metrics.rs` does not read, meaning the call
    `.x(` and the `XStats` type in its code (comments and strings blanked first) and the method's type
    named there, and on a file with a `Fair::new` outside tests that `metrics.rs` does not name; `tools/bench.py` runs every bench binary under valgrind
    (cachegrind and DHAT) in the CI `perf` job against `tools/bench-baselines.json` (instructions per
    iteration above by 2 % or below by 5 % fail, heap blocks exact); `crates/zn-server/tests/observe.rs`
    proves the lines, series, ids, cut requests, the canaries and the listener. Postgres measures what
    it measures best (slow statements, lock waits, query ids, I/O timing, `pg_stat_statements`:
    `dev/compose.yaml`).
  - Overhead, budget (the design's overhead section, private research notes) against measured, instructions (Ir) and
    heap blocks per iteration under valgrind in the CI perf job, committed in
    `tools/bench-baselines.json` (before the review fixes, then after):
    | Bench | Budget | Before | After |
    |---|---|---|---|
    | `zn-obs/request`: scope, ids, route/tenant/user, 3 round trips, the HTTP series | 1,950 Ir (1,500 + 3 x 150), 0 blocks | 2,652 Ir, 0 | 2,460 Ir, 0 |
    | `zn-server/line`: the JSON request line into the queue | 6,000 Ir, 1 block | 9,691 Ir, 1.03 (not deterministic) | 3,416 Ir, 1.00 |
    | `zn-obs/render`: a scrape of 4,700 series | 3 M Ir, bounded blocks | 4.95 M Ir, 453 | 1.53 M Ir, 29 |
    | `zn-server/layer`: `observe::layer` and `observe::route` around a stub handler on a one-route router | none set | (new) | 20,958 Ir, 34.02 |
    What changed: the line is written by hand (digits, hex, the date cached per second) instead of
    through `fmt`; the scrape writes each tuple's labels once into one reused buffer, bucket bounds are
    formatted at registration and integers digit by digit, so its heap blocks no longer grow with the
    series; the scope reads the clock only when it is used; route ids are one hash lookup; the log
    queue's two deques are made once and swapped, so the line's one block is exact. Still above budget:
    `zn-obs/request` by 510 Ir, accepted (2026-12-13): the three SipHash rounds of the ids (a trace id
    is two, a span one: unique per process with no new crate, decisions 10) and the clock reads, which
    valgrind counts in full, are most of it; cheaper ids would mean a new generator to review, for about
    a quarter of a microsecond per request. `zn-server/layer` includes axum's own routing, the request
    and answer types and the boxed middleware futures (most of its 34 blocks); the `zn-request-id`
    header copies 32 bytes into a `HeaderValue` (only a `'static` value is free), and the fraction is
    the first request's one-time setup (the HTTP registry, the route map) spread over 10,000 requests.
    Its number is the baseline later PRs are held to.
  - Left for PR 2: spans and their OTLP export, egress metrics (logic and job metrics: "Job and sandbox
    metrics" below; the job scope with them), the schedule, install and boot scopes, `/debug/top`, the open-loop latency bench with its ceilings and A/B.
- **Listener limits** (2026-12-16, SEC-3 of the 2026-12-14 system review; CLAUDE.md rules 18 to 20).
  Both listeners (`ZN_LISTEN`, `ZN_METRICS_ADDR`) serve HTTP/1.1 through zn-server's own accept loop
  (`listener.rs`) on hyper's server connection instead of `axum::serve`, which offers no bound at all:
  its connections were neither counted nor timed, and the request deadline (`harden::layer`) starts only
  once a head is parsed. What is bounded now, each a setting with a checked range (`ZN-H430` outside it):
  - Request heads: `ZN_HEADER_READ_TIMEOUT_MS` (10,000; 100 to 600,000). A new connection has that long
    for its first complete head, a kept-alive one that long from the first byte of its next head; then
    it is closed with no answer (slowloris). The body is read inside the request deadline, as before.
  - Idle keep-alive: `ZN_IDLE_TIMEOUT_MS` (75,000; 100 to 3,600,000): a connection whose answer was sent
    and whose next request has not begun is closed after that long. 75 s is above the 60 s idle timeout
    common to proxies and load balancers, so a proxy in front drops an idle upstream connection before
    this side does and never sends a request on one being closed; that is also why it is a setting apart
    from the head timeout and not the same one.
  - Connections: `ZN_MAX_CONNECTIONS` (4,096; 1 to 1,000,000) on the API listener,
    `ZN_METRICS_MAX_CONNECTIONS` (16; 1 to 1,024) on the operator one. A connection is accepted only with
    a slot (a `zn_fair::Fair` with one key, so no plain semaphore: rule 18's gate), held until it closes.
    With every slot taken the loop accepts one connection more and holds it unserved while it makes
    room: it asks the connection idle longest to close (hyper's graceful shutdown, which closes an idle
    keep-alive connection at once), never one with a request in flight, a head on its way or a
    pipelined request already in hyper's buffer, and serves the held one on the slot that frees. With none idle it waits for a slot or for a connection to go
    idle; the next connections wait in the kernel's listen backlog, which refuses beyond it, and no task
    is spawned above the cap. Eviction, because the idle timeout alone does not free slots fast enough:
    a client with no token can open every slot with one cheap request each (`GET /health/live`) and
    then hold them idle for the whole `ZN_IDLE_TIMEOUT_MS`, and the same goes for the operator listener.
    Every other state of a slot is bounded within seconds: a head by the head timeout, a request by the
    request deadline, its answer by the write timeout. The idle connections are a list in the order
    they went idle, each entry the connection's head, read and request counts at that moment (requests
    are counted as they reach the router, so a pipelined request parsed from the buffer with no read
    counts too), so an entry whose connection read a byte since, started its next head or request, or
    closed is skipped as stale; stale entries
    are dropped once the list reaches twice the slots, so it stays bounded and costs O(1) per entry. A
    connection that read a byte of its next head just as it was asked may still be closed: the client
    sees a closed idle connection, which every HTTP client already retries; the connection's own
    future is polled before the request to close, so a head already in its buffer is parsed first and
    the connection is busy, not idle. The open-file limit must be above the cap plus the database
    connections; at the limit an accept fails, is counted and
    retried after 1 s, as `axum::serve` did.
  - Head size: `ZN_MAX_HEAD_BYTES` (65,536; 8,192 to 1,048,576) and `ZN_MAX_HEADERS` (100; 1 to 1,000),
    hyper's read buffer (`max_buf_size`, about 400 KiB by default) and header count, both listeners. A
    larger head is answered `431` and closed. 8,192 is hyper's least buffer (it refuses a smaller one).
    The header count is set only when it is not hyper's 100, which hyper keeps on the stack: any other
    count costs a heap allocation per request. hyper's one `max_buf_size` also caps its write buffer
    (an answer's bytes queued before it waits for the socket) and the chunk a body is read in, so both
    are 64 KiB by default too; what that costs large answers and uploads is not measured yet (the bench
    below sends a two-byte answer).
  - Writes: `ZN_WRITE_TIMEOUT_MS` (30,000; 100 to 3,600,000) and `ZN_WRITE_MIN_BYTES` (16,384; 1 to
    16,777,216), both listeners. A write the client does not take (it stopped reading an answer larger
    than the socket buffers, or reads it slowly) opens a window; the client must take
    `ZN_WRITE_MIN_BYTES` in it, or everything hyper still holds (its flush ends), before
    `ZN_WRITE_TIMEOUT_MS` passes, else the next blocked write fails as `TimedOut`, which closes the
    connection and frees its slot. A window that met the floor closes, and the next blocked write opens
    a fresh one. The default floor is 16 KiB per 30 s, about 550 bytes a second: below the 870 bytes a
    second the idle clock used to demand of an answer's tail, far below any working link, and enough to
    cut a reader that takes a byte now and then (lead, 2026-12-19, rev91: progress of any size used to
    restart the clock, so such a reader held its connection and its tenant's in-flight slot as long as
    it liked). The deadline and the window's count live in the socket wrapper beside the read count (one
    timer per connection, made at its first blocked write and reused). Without it a signed-in client
    could hold a slot for ever, and shutdown would never end.
    The answer's tail: hyper starts reading the next head as soon as an answer's body has ended, while
    up to `max_buf_size` (64 KiB by default) of that answer may still sit in its buffer. The idle clock
    (`ZN_IDLE_TIMEOUT_MS`) therefore restarts at every write that puts bytes on the socket while it
    waits idle (the socket wrapper counts them as it counts reads), so it runs from the last byte the
    kernel took, and a reader is not closed as idle with part of its answer unwritten while its bytes
    move (lead, 2026-12-19; it used to run over that tail, closing a reader slower than about 870 bytes
    a second on it). The tail is bounded like the body, by the write floor above. What the kernel still
    buffers is not seen (that needs an ioctl, outside rule 13), so once the last byte is in the kernel a
    reader slower than the kernel buffer per idle timeout may find the connection closed after its whole
    answer; it reconnects. A connection asked to close at the cap still flushes its tail first. The unit
    tests pin the restart and the window. A live test with default buffers cannot show either fault on
    loopback (they grow to 32 MiB here and take any answer of test size at once); one with small socket
    buffers can (review 2026-12-19: a trickler on pipelined answers was cut, but by the kernel's write
    wakeup after each flush closed its window early; the follow-up keeps the window open across them).
  - Shutdown grace: `ZN_SHUTDOWN_GRACE_MS` (15,000; 0 to 600,000), the API listener's. After the signal
    its connections have that long to finish their request in flight; the ones still open then are
    dropped and counted, and serving returns. The operator listener is stopped right after (its task
    is aborted, which asks its connections to close). The orchestrator's stop timeout must be above
    the grace plus the job worker's (`ZN_JOBS_GRACE`), or it kills the process first: Docker's default
    of 10 s is below the 15 s default here, so set `stop_grace_period` (Kubernetes:
    `terminationGracePeriodSeconds`, 30 s by default).
  - Requests in flight per tenant: `ZN_IN_FLIGHT_PER_TENANT` (a quarter of `ZN_MAX_CONNECTIONS`, at
    least 1; 1 to `ZN_MAX_CONNECTIONS`), out of `ZN_MAX_CONNECTIONS` slots in all (an HTTP/1.1
    connection carries one request at a time, so the total is reached first through the connections;
    only in-process callers can meet it here, `503 ZN-H442`). A record request above its tenant's share
    answers `503 ZN-H441` with `Retry-After: 1` at once, never waiting, the usual JSON error answer, while
    every other tenant is still admitted (`inflight.rs`; the share is a `Fair<TenantId>` taken with
    `try_acquire`). The slot is given back once the answer is written to the socket, not when the
    handler returns: it rides in the answer's body, which never reports its end while it holds the
    slot (so hyper polls it once more when its buffer has room again, instead of dropping it with the
    whole answer still queued), and at the body's end the connection holds it until hyper's buffer is
    written (`listener::Delivery`, released at the socket's next flush, which hyper calls only with
    its buffer empty) or the connection closes. Otherwise a tenant's signed-in clients could read big
    answers slowly enough to pass the write timeout (a few bytes per interval) on more connections
    than its share, each holding a connection slot for as long as it reads, until every slot of the
    listener was theirs and nothing was idle to evict; now they hold at most the tenant's share. Where it sits:
    after the tenant layer, the admission layer (a held tenant is refused as before, with no slot) and
    the auth layer, before the handler. Behind the auth layer on purpose: a slot taken before it could be
    spent by anyone who knows a tenant's host, so an outsider could hold a tenant's whole share with slow
    sign-in bodies and shut its users out; behind it only the tenant's own signed-in users spend it.
    Unsigned requests are bounded by the connection slots and the head timeout, the sign-in routes by
    their hashing slots (`ZN_AUTH_HASH_PER_TENANT`) and the per-network allowances.
  How the two clocks run: hyper arms its header read timer whenever it starts reading a head, at a
  connection's start and again as soon as an answer is written, and closes the connection when it
  fires. The listener gives hyper its own timer (`Clock`), whose wait is the head timeout on a new
  connection and, on a kept-alive one, the idle timeout until a byte arrives (seen by the socket wrapper
  as one relaxed atomic add per read), then the head timeout from that moment. hyper uses that timer for
  nothing else on an HTTP/1 server; the unit tests pin the deadlines, the live tests (`tests/listener.rs`)
  the closes over real sockets (`an_idle_connection_is_closed_and_a_next_head_has_the_header_timeout`
  is the canary for a hyper bump that changes how it uses the timer). Shutdown is the one
  `axum::serve` had, with a bound: the signal ends accepting, every connection is asked to close once
  its request in flight is answered (an idle one closes at once), and serving returns when the last one
  has closed or, past the shutdown grace, once the rest were dropped; dropping the operator's task asks
  the same. Every request still carries
  `ConnectInfo` (the client address of `zn_auth::http::ClientIp`). No upgrades are served (no route
  needs one), and HTTP/2 stays off as before.
  Metrics (rule 20): `zn_http_connections{listener}` (open), `zn_http_connection_slots{listener}` and
  `zn_http_connections_total{listener,event}` with `accepted`, `full` (the loop found every slot taken and
  waited), `failed` (accept errors), `header_timeout`, `idle`, `evicted` (an idle connection asked to
  close at the cap), `write_timeout` and `dropped` (open past the shutdown grace); the request slots as
  pool `requests_in_flight` of the `zn_fair_*` families (`bound="key"` counts the `ZN-H441` answers).
  Nothing is logged per connection, so a flood of slow heads costs no log line. Cost (rule 20): the bench
  `listener` (zn-server) measures instructions per kept-alive request over loopback through the socket
  wrapper and the clock. Follow-up: a share of the connection slots per client network. The trusted-proxy
  setting exists now (section 8 "Trusted proxies"), but it names the client from a request header, after
  the connection is taken, so a share per network at accept time needs PROXY protocol v2 behind a proxy
  (without it every client behind the proxy is one network, and such a share would starve them).
  Until then one client can still hold every slot without a byte: a connection
  that never sends one is not idle (it is not in the eviction list), it is closed only by the head
  timeout, so a client reconnecting about `ZN_MAX_CONNECTIONS / ZN_HEADER_READ_TIMEOUT_MS` times a
  second (410 with the defaults) keeps every slot taken.
- **Per tenant without tenant labels** (lead, 2026-12-17, autopilot; system review SV-12(a)). Rule 20 asks for
  numbers per endpoint and per tenant; metric series carry the route and never a tenant id, so the series count
  does not grow with tenants. The per-tenant view comes from the request lines (each carries its tenant id and
  its statement, round trip and engine time counts) and from the per-tenant fair shares. A reporting type that
  keeps a map keyed by tenant (the request key meter) exports totals per route only; any top-N per tenant would be
  a request-line query, never a label. CLAUDE.md rule 20 says the same.
- **Job and sandbox metrics** (b-obs, 2026-12-20, autopilot; status Next 25.3, rule 20 open for three reviews).
  What is exported on the operator listener:
  - Module logic time per unit of work. The engine thread reports when it took a call off its queue and
    how long the call ran (`zn_runtime::Timing`, through `Reply::send_timed`); `zn_logic::Runtime::call`,
    which runs in the caller's task, adds the queue wait (from its own submission) and the run time to the
    caller's `zn_obs` scope (`zn_obs::sandbox` into `Finished::sandbox`, a `zn_obs::Sandbox` of calls, run
    and wait time kept apart from `Stats`, which every database send copies, so that copy does not grow). A call
    refused at submission never reached a thread and is not counted. Per route:
    `zn_http_request_sandbox_seconds{route}` and `zn_http_request_sandbox_wait_seconds{route}`, observed only
    for a request that called logic (one branch for every other request); per tenant: the request line's
    `sandbox_calls`, `sandbox_ms` and `sandbox_wait_ms`, written only when the request called logic.
  - Jobs per kind, from a registry of the worker's own (`zn_jobs::Worker::registry`, rendered through
    `zn_obs::Source::registry`, a family named twice refused): `zn_jobs_total{kind,outcome}` (done, retried,
    buried, lease_lost, abandoned, later: the worker's `Outcome`; cut: stopped at shutdown after the grace
    and released), `zn_job_retries_total{kind}` (leases on a second or later attempt),
    `zn_job_run_seconds{kind}` (lease to outcome), `zn_job_queue_wait_seconds{kind}` (from `run_at`, a
    retry's backoff included, to the lease; for a running job whose lease ran out, from that lease's end,
    so the time a dead worker held it is not counted as queue wait), `zn_job_sandbox_seconds{kind}` and
    `zn_job_sandbox_wait_seconds{kind}` (jobs that called logic), `zn_jobs_expired_total` (running jobs a
    visit buried, `ZN-J704`; the lease answers a count, so no kind). Each job runs in its own scope
    (`Channel::Job`, its tenant set), so its statements now count under `zn_db_statements_total{channel="job"}`
    instead of `other`; visits and ticks stay outside a scope.
  - The queue depth: `zn_job_queue{state}` (ready, running, tenants_ready), `zn_job_queue_capped{state}`,
    `zn_job_queue_cap` and `zn_job_queue_reads_total{outcome}`, from `Db::queue_depth` (7.1) read by
    `Worker::refresh_depth`.
  The kind label is bounded at start: the kinds the worker has handlers for (the framework's `zn.*` kinds
  first, then the rest by name; `zn_jobs::labelled`), at most `ZN_JOBS_METRIC_KINDS` (32, 1 to 64, `ZN-J721`
  in zn-jobs, `ZN-H430` at the server's start) of them, then `other` for every kind past them. The worker
  leases only kinds it handles, so the set grows with installed schedules and effect kinds, never with
  tenants, jobs or data; 65 kinds of 66 series each (the outcome counter 7, retries 1, run and wait 15 each,
  the two logic histograms 14 each) fit `zn_obs::MAX_SERIES` with the depth. Label values are `&'static
  str`, so each distinct kind list is made once per process and kept (once in a serving process). No tenant
  id is a label; per tenant, the job's statements reach the channel counters and the request lines carry
  the request's own.
  Costs: a request records one more branch (two histogram observations when it called logic); a logic call
  one clock read more on its engine thread and one in the caller (the `zn-runtime/pool_call` bench moves by
  that read; heap blocks unchanged); measured by the CI perf job, `zn-obs/request` went from 2,459.6 to
  2,623.6 instructions per iteration (+6.7 %, the scope's own `Sandbox` cell set up and handed out in
  `Finished`) and `zn-server/layer` from 20,957.5 to 21,521.2 (+2.7 %, the branch on the logic time and the
  request line's fields), so their baselines were raised to those numbers; heap blocks did not move; a job one hash lookup of its kind, a scope (no allocation) and about
  ten relaxed atomic adds; the lease statement returns one more column (`now()` less the ready job's
  `run_at` or the expired job's `lease_until`, in microseconds, computed by the database so no clock skew
  enters it; plans unchanged, `tests/queue_plans.rs`); a scrape
  sends nothing. The depth is one statement on a reader of the job pool every `ZN_JOBS_DEPTH_MS` (15 s,
  1,000 to 3,600,000, jittered) in each process that runs jobs, each count walking at most
  `ZN_JOBS_DEPTH_CAP` (10,000, 1 to 100,000) index entries of its partial index (the tenants walk one
  descent each), so at the defaults at most about 30,000 index entries every 15 s; a failed read is counted
  and the last counts stay, and so is a read past its deadline, the point statement timeout plus a second
  with the wait for a connection included (`ZN-J711`, rule 18).
  A logic call its caller stopped waiting for at its deadline is counted too, so the slowest calls are never
  left out of `*_sandbox_seconds`: the engine thread notes when it takes a call (`zn_runtime::Reply::taken`,
  one `OnceLock` per call in zn-logic), so such a call waited until the take and ran since; one never taken
  waited the whole time. Statement budgets are unchanged (`tests/roundtrips.rs`, `crates/zn-jobs/tests/budget.rs`).
  Why so: a per-call label on the logic pool would need the pool to know routes and kinds; summing in the
  caller's scope keeps zn-runtime free of both and gives the request line its per-tenant figure for free.
  The worker's own registry exists because its label values exist only once the worker is built (the
  process registry is fixed before it). The depth is read on a timer because a scrape sends no statement.

## 9. Repository

- Cargo workspace + pnpm workspace; `just` is the single entry point; `mise` pins tools.
- Lint: clippy pedantic, cargo-deny, oxlint, ESLint only for the template gate, stylelint, typos.
- Tests: real Postgres with a template database cloned per test; module tests run inside the real engine;
  snapshots, property tests, mutation tests on critical crates, Playwright with accessibility checks.
- Conventional commits; one shared version; changelog generated from git.
- **No fixed file-length limit** (owner, 2026-11-22; replaces the earlier 500-line rule and its guard
  check). Files are split by feature and kept readable instead. Reason: a hard line count forced splits by
  arbitrary chunk and churned agent work, while what matters is that a file holds one feature. This
  project rule overrides the general 500-line rule in the owner's machine-wide instructions for znova.
- **Public repository, source available, GitHub-hosted CI** (owner, 2026-12-14). The repository is public
  under the PolyForm Strict License 1.0.0: anyone may read the code and run it for noncommercial purposes;
  nobody may distribute it, change it, build new work from it or use it commercially without a separate
  licence from the author. It is source available, not open source, and the README says so. Reason: a public
  repository gets free GitHub Actions minutes, and the private one ran out mid month, which failed the
  checks of open pull requests. CI therefore runs on GitHub-hosted runners only; the self-hosted VM runner
  and the `ZN_RUNNER` switch are retired. The private repository, with pull requests #1 to #67 and old
  branches, is kept as `znova-private` (its pull request refs cannot be deleted and still held an old work
  email address, so the public repository is a new repository with the same `main`, not the old one made
  public). Outside contributors need approval before any workflow runs on their pull request.
  The rust job's Postgres (2026-12-17) is started in a step rather than as a service container: Docker Hub
  refused GitHub's runners for over half an hour on 2026-12-16 (`toomanyrequests: too many failed login
  attempts`), and a service pull has one registry and no retry, so every pull request failed before a line
  ran. The image is pinned by digest, so its content is the same from any registry: the step tries Google's
  Docker Hub mirror (`mirror.gcr.io`) first and Docker Hub second, three rounds with backoff and jitter, each
  pull under a timeout. Rejected: Docker Hub credentials (an outside account and a secret for a public
  repository's CI), a copy on ghcr.io (one more image to keep in step with the digest), and Postgres from
  apt (a second way of installing it, unlike what developers run). `tools/check_repo.py` keeps every image
  in compose files and workflows pinned by digest, one digest per image name, so CI tests the Postgres
  developers run.
- **Scheduled whole-system reviews, read-only and measured in turns** (owner, 2026-12-14). Agents building
  one feature at a time each see only their part, so problems between parts and slow drift from these rules
  go unseen. A review of the whole system runs at least every two weeks and after every 15 merged PRs. Read-only
  reviews are cheap and good at structure, security and rule drift, but they rank speed by reading, which is a
  guess; measured reviews turn guesses into numbers but cost compile time and database space and miss design
  issues. So the two alternate, and a speed change needs numbers either way. The two numbers (two weeks, 15 PRs)
  are defaults the owner can change. How it runs: CLAUDE.md, "Agents work as one team".
- **Autopilot mode: the lead decides, the owner is asked only for genuine preferences** (owner, 2026-12-15).
  Reason: the owner is away while the lead works, and a question in the chat blocks it for hours. On 2026-12-15
  a permission prompt for a builder was declined by the autopilot's own dialog handler; the harness read it as
  an owner rejection and the lead sat idle until the window reset, using 34% of it. So: no questions in the
  chat; the lead takes its own recommendation under the quality bar (no compromise on quality, no cap on data,
  speed at the top) and notes only genuine owner decisions; the autopilot answers a prompt with its first option
  and declines only unsafe ones, telling the lead; an idle lead below the soft limit is nudged; night mode runs
  to 90% soft and 95% hard like weekends. Migrations and module version bumps no longer wait for the owner,
  drops and contracts included: the owner's choice, taken against the lead's recommendation to keep drops and
  version bumps with the owner; decisions section 5, tests and the reviewer's check still apply. Revisit before
  the first real customer.
- **Recurring routines beyond reviews** (owner, 2026-12-14): advisories, upgrades, security, housekeeping, usage
  and restore are checked on a timer, not when someone remembers, because a gate that runs only on pull requests
  never sees a dependency that became vulnerable after it merged or a backup that stopped restoring. The list and
  the cadence are in CLAUDE.md "Routines"; the log is `docs/status.md` "Routines".
- **Gates for rules 7 and 11** (CI-5, 2026-12-16). Rule 7 (all SQL from `zn-sql`) and rule 11 (no secrets in the
  repository) had no gate. `tools/check_repo.py` `check_sql_text` reads every Rust string literal outside
  `crates/zn-sql` and test code and refuses one that reads as a SQL statement; `tools/guard.sh` refuses
  secret-shaped strings in every file in the index and in commit messages. Choices and reasons:
  - **Shape, not keywords.** A leading keyword alone matches hundreds of messages and labels ("create",
    "update the field", `DELETE /api/...`); a keyword followed by its statement's shape (`UPDATE x SET`,
    `GRANT .. ON`) matched every SQL literal in the repository (663, all in `zn-sql` or test code) and no
    message. Keywords match in any case, but prose shapes ("select one from the list", "grant {role} create
    on {}") pass unless the text is upper case or carries a mark of code (`$1`, `;`, `=`, `::`, `*`; a
    snake_case name is no mark, since messages name fields too). SQL put together at run time (`push_str`,
    `+`, `format!` of parts) is caught piece by piece: an upper-case clause keyword followed by more text
    (`" WHERE id = "`, `"ORDER BY a"`), while a bare keyword and an HTTP method with a path pass. A `.sql`
    file outside zn-sql and test directories, and an `include_str!` or `include_bytes!` of one outside test
    code, are refused too. Out of scope: lower-case pieces, SQL whose keyword comes from a variable, and an
    included file under another extension or named through a constant; the gate catches the common slip, the
    review the rest.
  - **Test code is outside the rule**, as for the limits gate: tests, benches and examples drive the
    database as its owner to set up and inspect, and none of it is shipped.
  - **No allowlist.** There is nothing to allow: SQL outside `zn-sql` is always moved, and a false
    positive refines `SQL_SHAPES`. A Postgres client crate outside `zn-sql` is refused by name
    (`*postgres*`, sqlx, diesel, sea-orm, pq-sys, libpq) in every dependency table, dev included; deny.toml's
    wrappers rule covers tokio-postgres and the crates built on it too, but only in CI, and not drivers
    beside it (diesel's libpq) or the protocol crates alone.
  - **Secrets: few patterns, high signal.** PEM private keys, GitHub, AWS key id, Slack, Anthropic and
    OpenAI keys and URLs with an inline password, the forms that leak and that GitHub push protection and GitGuardian also
    look for, caught before the push. Placeholders are named narrowly (a short list of fake passwords,
    templates, the reserved example hosts and documentation address ranges), so a real host with any real
    password fails. Hits print as file and line only, so the guard never copies a secret into a CI log,
    and the self-test builds every trigger at run time, so this public repository never holds one.

## 10. Dependencies and supply chain

Every 2026 registry compromise arrived through install or build scripts, stolen publish tokens or mutable CI
references, and was pulled within hours. The policy is built around that:

- **Cooldown:** no version younger than 7 days (`.cargo/config.toml` `global-min-publish-age`, pnpm
  `minimumReleaseAge: 10080`, Renovate). A security fix may bypass it only with `Security-Bypass: <advisory>`
  in the commit message.
- **No scripts, no network:** npm install scripts never run; Rust build scripts only from an allowlist;
  builds run offline after a separate locked fetch.
- **Register:** every direct dependency has a row in `DEPENDENCIES.md` (purpose, verdict, wrapper,
  publishers, licence, review date). The resolved dependency count has a budget that only grows with a
  register change.
- **Wrap everything:** third-party crates are used only through their `zn-*` wrapper, and no third-party
  type appears in a wrapper's public API, so any dependency can be replaced in one crate.
- **Write it ourselves** when it is under about 300 lines, never for crypto or protocols.
- **Licences:** permissive allowlist only; AGPL, SSPL, BSL and ELv2 never enter the build.
- **Releases:** signed artifacts and images, provenance, CycloneDX SBOM, auditable binaries, and an
  independent rebuild whose hash must match. Actions pinned by SHA; signing only in the release job.
- **Isolated workers:** the JS engine, PDF and import workers run with no network, credentials or secrets.
- **Services hardened:** Valkey scripting off with ACLs and TLS; NATS MQTT, WebSocket and leafnode
  listeners off; dev servers bind to localhost only.

Settled by this review:

| Item | Decision |
|---|---|
| `deno_core` | Avoided: Deno acquired, 41 breaking releases in 12 months, repository archived |
| LLM client crates | None; our own adapter (Anthropic + OpenAI-compatible) |
| Small utility crates (caches, pools, JSON Schema validators) | Our own code |
| `tokio-postgres` | Adopted behind `zn-sql`; a ready fork is kept because it has one main maintainer |
| Decimal arithmetic for formulas (2026-12-11) | Our own `zn_logic::decimal`: the integer core (`Big`, Knuth division) is about 330 lines of code, about 560 with the decimal API, the cuts, text and the typed errors, past the "about 300" line, kept because a dependency would bring the same API surface to wrap and the vectors already prove it digit for digit; `rust_decimal` holds 28 digits while Postgres `numeric` and JavaScript `BigInt` are unbounded; `num-bigint` stays the fallback, through a wrapper, only if ours grows well past that |
| Sharding (PgDog, Citus) | Both AGPL: only as an unmodified external service, decided when sharding is needed |
| Self-host file storage | Local filesystem behind `zn-files`; MinIO is archived and never bundled |
| S3 request signing (2026-12-20) | Our own SigV4 header signing in `zn-files` (about 400 lines) on aws-lc-rs's HMAC-SHA256 and SHA-256, a reasoned exception to "never protocols": the cryptography stays aws-lc-rs's, the canonical form is proven by the published SigV4 test suite and a real S3-compatible server in CI. Rejected: `object_store` (its `aws` feature pulls the banned `reqwest`); `rusty-s3` 0.12 kept as the fallback (sans-IO and a fit, but four breaking releases in eight months, `url` with `idna`, `jiff`, `instant-xml`, and presigning we never use). Section 7.8 "S3 signing: our own code" |
| File checks and sanitisers (2026-12-20) | Our own type sniffing, image header readers and zip central directory reader (small, fixture tested); `miniz_oxide` to inflate archive entries with a counter; `ammonia` for rich text (a standard HTML parser underneath; our own HTML sanitiser never); `roxmltree` (DTD refused by default) under our own SVG allowlist; image decoders (`png`, `zune-jpeg`, `image-webp`, `gif`) only in the isolated preview worker; the scanner (`clamd`) is an operator service, never linked. Each gets its register row when its pull request lands. Section 7.8 |
| Headless UI library | Reka UI, used only inside core components |
| Vue 3.6 | Still a release candidate: exact pin with a dated exception in the register |
| axum in zn-auth | axum types may appear in `zn-server` and in `zn_auth::http` only (the framework's HTTP layer), so sign-in and session middleware live next to the code they guard. `deny.toml` allows axum only in `zn-auth` and `zn-server`, and argon2, sha2, base64 and getrandom only in `zn-auth` plus the upstream crate that already depends on each (`postgres-protocol` for sha2 and base64, `rand` for getrandom) |
| rustls in zn-sql (2026-11-26) | TLS to Postgres (7.3): `zn-sql` uses the egress TLS stack (rustls, tokio-rustls, rustls-platform-verifier; rcgen in its tests) directly as the driver's connector, so the database client stays in one crate; no new crate |
| `tracing`, `tracing-subscriber` | Logs to stderr now; the OpenTelemetry export (section 8) plugs into the same subscriber later |
| Observability libraries (2026-12-13) | None: W3C trace context, the Prometheus text format and (PR 2) OTLP are small encoders in `zn-obs` (section 8 "Observability as built"); `opentelemetry*`, `tracing-opentelemetry`, `prometheus*` and `metrics*` are banned in `deny.toml`. Valgrind (cachegrind, DHAT) is a CI tool from the runner image's packages, never linked or shipped |
| Outbound HTTP and TLS (batch D) | `hyper` 1.12 client connections (no pool, connector or proxy) plus `hyper-util` for the tokio adapter; `rustls` 0.23 with the `aws-lc-rs` provider (also rustls', object stores' and mail clients' default, post-quantum key exchange, and the AEAD and HMAC later crates need) through `tokio-rustls`; `rustls-platform-verifier` for the system roots. All only in `zn-egress` (section 7.2). Rejected: `reqwest` (banned: its DNS, pool, proxy and redirect handling would all be switched off), `webpki-roots` (licence not on the allowlist; the system roots are used), `hickory-resolver` (`lookup_host` plus our own checks suffice), `ring` (no release for 20 months). `rcgen` makes test certificates at test time, so no key is committed |
| CI trust model (2026-12-15) | A skipped or failed `changes` job runs every code job (job-level `if` on `!cancelled()` and `!= 'false'`, never workflow-level `paths:`); only pushes to `main` save the cargo and pnpm caches, pull requests only restore; `docs/error-codes.md` always counts as code (compiled in). The daily scan (`scan.yml`) is read-only |
| pnpm in CI (2026-12-17, CI-7) | `npm ci --prefix tools/pnpm` with a committed lockfile. pnpm 12 is a small wrapper whose optional `@pnpm/exe.<platform>` package holds the binary that runs; the `packageManager` sha512 covers only the wrapper, and `npm install -g pnpm@X` checks only what the registry reports. The lockfile pins every platform tarball by sha512, `tools/check_repo.py` keeps it on `packageManager`'s version and hash, and a bump is one `npm install --package-lock-only` there. Not corepack: Node 25 and later no longer ship it, and it would check the wrapper only. With install scripts skipped the wrapper starts Node once per call to find its platform binary, a few tens of milliseconds a call in CI. valgrind is pinned the same way (`name=version` with a literal version from noble's release pocket), since the bench gate's instruction counts depend on its version. The gate refuses pnpm by name, corepack, yarn, the install script, `pnpm/action-setup`, `dpkg -i` and npm or apt commands continued over lines; a download piped to a shell stays out of its reach |

## 11. Open items

| Item | Settled by |
|---|---|
| Typst PDF/A-3 with attached XML passing veraPDF | spike before invoicing |
| Compiled client per module set: views are patched by zn-build and compiled by the Vite plugin, but modules can be chosen per tenant and installed at run time; where the compiled client lives per module set (built at install, cached by the set's hash) | the views pipeline PR |
| Tier-2 sandbox: our own reusable QuickJS-ng WASM build (the measured 110 us call was a one-shot tool limit) | spike before third-party modules |
| Vendor-published performance numbers | our own benchmarks before anything depends on them |
| Choosing modules per tenant (today every tenant gets every module on `ZN_MODULE_PATH`; decisions 5, install executor). Recorded for it (audit 3 H7, 2026-12-05): an install that changes one tenant's module set bumps a registry generation in control, and every instance compares it on the admission refresh and reloads, so no instance serves a stale registry until its restart | before the first tenant that needs a different module set |
| Computed values inside an action: an action reading `order.total` after `order.lines.add(...)` sees the stored total; recomputing formulas (and `get` computes) on the action's drafts before the write set is applied | with `writes` planning (round trips) |
| `writes` for creates of other models (`ctx.create`) and the 2-round-trip plan it enables | the round-trip write path |
| Recompute fan-out at scale: a benchmark of one change reaching 1,000,000 dependent rows, and a fan-out above 10,000 rows run as a job that marks the records stale until done (4 "Module authoring", round trips) | the round-trip write path, with the jobs queue |
| The authored logic benchmark (2.1: formula, sum, check through a ref, action per 10,000 records) as a CI gate (CLAUDE.md rule 20): run on every pull request on a quiet runner and failing on a regression past a set margin; today it runs by hand | the CI benchmark job of the rule 20 gates |
| Per-currency rounding of money formulas: an IR addition `scale: "currency"` that cuts to the record's currency decimals, replacing the fixed scale (`ZN-E270` asks a money formula for a known scale until then) | R3, the currency declaration (status background item 10, required) |
| Formula engine deviations from contracts-next 1.5-1.6, accepted 2026-12-11 (section 4 "Formula scale checks, compile and the Rust evaluator"): `Dec` scale `u16` (money inputs hold any scale), `eval` returns `Fault` (`Overflow` or `Malformed`), `ResultScale` (name), `Compiler::for_formulas`, ZN-E230 for `created_at`/`updated_at` and non-stored `get` computes | settled; C4c builds on them |
| A bounded synchronous wait for a call's answer inside an action (D3, section 2.3 "External calls in a business flow"; not now) | realtime |

## 12. System design toolkit (owner, 2026-11-28)

Every design (a feature, an endpoint, a crate, a module capability) is checked against this list before it
is built: say which concepts apply and how, and which do not and why. The reviewer checks it. Postgres stays
the only store of facts (rule 6); everything else here is a projection, a transport or a guard. Status:
**built** (with where), **partly**, or **planned** (the design to follow when it is built; not a fact yet).

| Concept | Use it when | In znova | Status |
|---|---|---|---|
| Caching | the same data is read again and again | in-process registry and access plans; principal cache with a TTL bound (private #38), sharded per tenant with byte budgets per tenant and in all, invalidated per shard (audit2 C1, C3); prepared statements per reader connection, an O(1) segmented LRU of 256 keyed by a 64-bit hash under the cache's own random keys with the text compared on a hit, dropped on a stale-plan error or with its connection (audit2 B2, C5b); later HTTP ETag from record versions, a client cache refreshed by the change log, and Valkey for hot records and cross-process state (stack table). Planned (D4, section 7.1 "The OpenAPI document"): the OpenAPI document's finished bytes per (registry content hash, role set, slice), bounded by `ZN_OPENAPI_CACHE_BYTES` with a share per tenant (`ZN_OPENAPI_CACHE_TENANT_BYTES`, entries charged to the tenant that built them), single flight, a new registry a new key. The host cache (section 7.1 "Host lookups") is invalidated through the control tables' change log, read every `ZN_TENANT_REFRESH_MS` (section 7.1 "Host changes"), with its TTL the bound while the log cannot be read. Every cache states its invalidation and staleness bound | partly: registry and plans built; principal cache in #38, sharded and bounded in bytes (2026-12-12); prepared cache bounded (C5b); logic runtimes kept by measured memory in one budget with a share per tenant (RT-1, decisions 2.1 "Runtime cache by memory") |
| Load balancer | too much traffic for one server | sessions and jobs live in Postgres, so instances can run behind a load balancer; per-process state that must move to Valkey when scaled out: the sign-in limiter (N instances allow N times the rate) and the principal cache (bounded by its TTL). Planned (audit 3 H1): the client address from trusted proxies only (section 8). Decided (owner, 2026-12-05, Q4): **tenant-affine routing** instead of Valkey: the edge routes a host to an instance by consistent hashing with bounded load (an instance above 1.25 times the mean spills to the next), so per-process per-tenant limits are nearly global and per-tenant caches stay hot; correctness never depends on it (any instance serves any tenant, proven by a 3-instance test) | partly |
| CDN | users far from the server | hashed, immutable client assets and public files behind a CDN; private files through short-lived signed links | planned (client, files) |
| Database index | slow queries on a big table | the planner indexes `index: true` fields and refs, tenant-led (zn-schema field.rs), and every declared filter, sort, rule and login path no other index covers with `(tenant_id, column, id)`, and every default order with one index of all its terms in their directions (zn-schema path_index.rs, `zn_engine::paths`); a path it cannot index safely (unbounded text) or a substring match is a `zn check` warning (`ZN-E330`, `E331`; section 5 "Indexes for declared paths", rule 18). The keyset split by runs, for a nullable leading key and a deep tie group, is built (section 3 "Keyset pages split by runs"): a continued search page reads one range of the order's index per branch, at most `ZN_KEYSET_SPLIT_BRANCHES`; extended statistics come with `order-index` | partly: path and order indexes built |
| Sharding | data too big for one database | `tenant_id` leads every key, so tenants can move to separate databases or a sharding layer (PgDog or Citus, stack table); control would route a tenant to its database (today it maps hosts to tenants only). Decided 2026-12-05 (owner, Q1, Q2): cells, each with its own 2^40 id range per sequence, and a global placement map from host and tenant to cell (sections 3, 7.1); a tenant move tool; `scale: "large"` models hash-partitioned by tenant into 16 parts inside a database (section 5) | planned (the `cells` and `partitions` briefs) |
| Read replicas | too many database reads | reader connections can point at replicas; a request that just wrote reads from the primary. Recorded (audit 3 R1) so no code assumes one primary for reads: (a) read-your-writes across requests through a commit LSN token returned after a write, a replica read only once `pg_last_wal_replay_lsn()` has reached it, else the primary; (b) security reads (principal, admission, access rules) stay on the primary or are bounded by lag; (c) standby conflicts: `max_standby_streaming_delay` above the longest range read, and `40001` from a replica is retried, never a 500; (d) range readers go to replicas first, point readers only with the token | planned |
| Consistent hashing | spreading keys across servers | placement of sandbox runtimes, workers and cache shards by tenant or (tenant, module). Job firings spread by `hash(tenant, schedule)` (section 2.3, planned). Decided (Q4): the edge's host-to-instance routing by rendezvous or ring hashing with bounded load (row "Load balancer"). Feature flag rollout: a stable bucket per (flag, tenant), so a growing share only adds tenants (section 7.10, planned) | planned |
| Message queue | slow work blocking requests | `zn-jobs`: Postgres queue with leases, retries (full jitter), dead letter; enqueue inside the request's transaction (job.rs); one slot per job writer with a fair share per tenant (`zn-fair`), due tenants found in one statement per round, round robin, no batch wait, leases read once from two index-ordered branches, firings spread per tenant (section 2.3, F1); effect jobs in three phases (claim, perform with no transaction on an effect slot with a share per tenant, record always) with `Finish::Later` costing no attempt (section 2.3 "Effect jobs") | built |
| Pub/Sub | one event, many listeners | the Postgres change log (the transactional outbox) feeds caches, realtime, search and webhooks through consumer cursors; core NATS carries only the realtime fan-out (stack table, no JetStream). Decided (owner, 2026-12-05, Q5): one relay per cell (a leader by advisory lock) reads the change log across tenants through `zn_change_tenants` and per tenant through row-level security, and publishes `(model, ids, txid)` per tenant on core NATS (no JetStream, no field values); Postgres stays the log, so a lost message is caught up from the cursor | planned (the change-log work first, NATS later) |
| Stream processing | millions of live events | change-log consumers by cursor, at-least-once, idempotent handlers. The cursor tracks transactions in progress (`xmax` frontier and an `xip` pending set) so no long transaction stalls a consumer, and every cursor lives in Postgres (section 3, "Change log and history") | planned |
| WebSockets | real-time updates | one socket per tab, deltas from the change log, filtered through the one access path (rule 9). Planned (audit 3 C2, with Q5, decided): visibility checked per group of sockets with the same access signature (one batched read per group and batch, never per socket), clients resume from their last `txid` and reconnect with full jitter after a deploy | planned |
| Rate limiting | too many requests from one user | network-level sign-in limiter (built, per process); a per-tenant share of the writers and scanners with load shedding and `Retry-After` (built, section 8 "Limits per lane"); a per-tenant share of the password-hash slots (`ZN-A532`) and of each sandbox thread's queue (`ZN-L610`), refused rather than queued (built, sections 2.1 and 7.1); answer memory per process with a tenant at most half, `503 ZN-H452` and `Retry-After` when it stays full (built, section 3 "Bytes and memory in flight"); per-user and per-tenant limits on expensive calls (rule 18, audit 4.2); outbound calls: resolver slots, requests and body bytes in flight per tenant and per origin in `zn-egress` (built, section 7.2 "Shared bounds"); session lookups that find no session per client network, `ZN-A533` (built, section 7.1 "Unknown tokens"). Record requests in flight per tenant, `503 ZN-H441`, and connection slots per listener with head and idle timeouts (built, section 8 "Listener limits"). Across instances (audit 3 H2): every per-process limit allows N times its rate at N instances; with tenant-affine routing (decided, Q4) a tenant's traffic mostly meets one instance's limits, and per-network sign-in failures already persist in Postgres. Planned: OpenAPI build slots per process and per tenant through `zn-fair` (D4, section 7.1) | partly |
| API gateway | one entry point for all services | `zn-server`: host routing, tenant admission, auth, records and actions; files, AI and MCP join behind it | partly |
| Circuit breaker | one failing service breaks the rest | the database link: a failed reopen backs the lane off with jitter and callers fail fast (built, section 8 "Limits per lane"); per outbound origin in `zn-egress` (built, section 7.2 "Shared bounds"): open after 5 connection failures in a row, refuse at once for 30 s plus jitter, one trial call closes or reopens it, bounded entries; mail, webhooks, AI, object storage and module call definitions (D3, section 2.3 "External calls in a business flow", planned) get it by calling egress | built |
| Replication | a server dies and data must survive | Postgres streaming replication and point-in-time recovery; files replicated by the object store; restore tested. Added (audit 3 R2, C3): per-tenant restore through the tenant move tool fed from a restored copy, a restore epoch that makes projections rebuild, and a restore drill in CI (section 8) | planned (operations) |
| Leader election | pick one leader among servers | Postgres advisory locks: migrations (control/migrator.rs), schedule ticks per tenant (zn-jobs schedule.rs), install apply | built |
| CAP theorem | the network splits: consistent or available | business data chooses consistency (a partitioned primary refuses writes); availability from replicas and the client cache, never conflicting writes | design rule |
| SQL transactions | money and strict consistency | every write set is one transaction with version checks (ZN-H415, records/apply.rs); exact decimals (zn-sql); waves (C4a, `zn_sql::Wave`, section 8 "Waves"): a write is one pipelined transaction, `BEGIN` to `COMMIT` in one round trip, verdicts computed in SQL by `zn_guard` so the commit rule holds without an answer in Rust, row locks in id order; the server moves onto them in C4d | built (waves in zn-sql; server in C4d) |
| NoSQL | huge scale, flexible schema | not a store of facts (rule 6); flexible parts are typed `json` fields; projections (search, vectors, caches) may use other engines | design rule |
| Saga pattern | one transaction across many services | a chain of jobs with the outbox and compensating steps, each idempotent, state in Postgres. Decided (D3, section 2.3 "External calls in a business flow"): reserve then confirm, where a committed state field is the lock, a schedule releases expired reservations and a late answer is compensated by another call | planned (needs the outbox; call definitions first) |
| Object storage | images, video, large files | S3-compatible storage through `zn-egress` (Operator destination); Postgres keeps metadata and access; content-addressed per tenant, streamed through the server, checked in jobs, served from its own origin (section 7.8) | planned: designed (section 7.8), build next |
| Search index | full-text search over large data | Postgres pg_textsearch and pg_trgm, pgvector for meaning (stack table); an external engine only as a rebuildable projection | planned |
| Bloom filter | fast "definitely not present" checks at scale | in front of expensive misses (unknown tokens, cache negatives); never the only check, except the breached-password list (section 7.9, item 3: a binary fuse filter, no false negatives, a false positive only asks for another password). Egress's failed-name cache (section 7.2) and the unknown session tokens (section 7.1 "Unknown tokens") are bounded exact maps with a TTL for now, the Bloom filter their later form if they must remember more than they can hold | planned |
| Idempotency key | a retried request must not act twice | job keys (built); a stable effect key per unit of an effect job, the same on every re-run, for the receiver's deduplication (built, section 2.3 "Effect jobs"); `Idempotency-Key` on API writes and actions (built, section 3 "Request keys"); on every webhook and mail send, and on every module call through its receiver key and `dedupe` (planned, D3, section 2.3 "External calls in a business flow") | partly: API writes, actions and effect jobs |
| Monitoring | knowing what the system is doing | rule 20: statements per request (the meter, private #38), sandbox time, pool and lock waits, slow queries, error rates per endpoint and tenant, alerts on budgets; readiness at /health/ready (built); waits, refusals, timeouts and reopens per connection lane counted in `Db::lanes` (built, section 8 "Limits per lane"), exported on the operator listener (built, section 8 "Observability as built": HTTP requests, time, statements and round trips per route, errors per code, lanes, fair slots, tenants, logs, process; one request line per request with tenant and user ids, never as labels); the job queue's depth (ready and running jobs, tenants with ready jobs, capped counts) read in one statement by `Db::queue_depth` (built, 7.1) and exported on a timer (built); job outcomes, retries, run time, queue wait and module logic time per job kind, and module logic run time and queue wait per route and on the request line (built, section 8 "Job and sandbox metrics"); alerts on budgets and traces with PR 2 | partly |
