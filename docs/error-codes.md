# Error codes

Every stable code the framework emits. A code is never reused or renumbered; retired codes stay listed as
retired. `tools/check_repo.py` fails if code uses a code that is not listed here.

| Range | Area |
|---|---|
| `ZN-E1xx` | manifest validation (`zn check`) |
| `ZN-F2xx` | filters |
| `ZN-S3xx` | SQL rendering (`S301`-`S319`) and execution (`S320`-`S349`) |
| `ZN-M0xx` | schema planning and migrations |
| `ZN-T9xx` | test databases (`zn-testkit`, tests only) |
| `ZN-H4xx` | HTTP server (`zn-server`): requests (`H400`-`H429`, `H499`), startup (`H430`-`H449`) and answers and limits (`H450`-`H459`) |
| `ZN-A5xx` | authentication and sessions (`zn-auth`) |
| `ZN-L6xx` | module logic (`zn-runtime`); each code also has an engine-neutral `logic.*` name |
| `ZN-C7xx` | the `zn` command line (`zn-cli`) |
| `ZN-J7xx` | background jobs and schedules (`zn-jobs`) |
| `ZN-G8xx` | outbound network (`zn-egress`, `G801`-`G839`); `G840`-`G869` are kept for tenant secrets |

| Code | Meaning | Fix |
|---|---|---|
| `ZN-S301` | A read asks for more rows than `render::MAX_LIMIT` (10,000). | Page with keyset or offset; the record API refuses a `limit` above it (`ZN-H402` at `/limit`) before rendering. |
| `ZN-S302` | A list that must not be empty is empty: select columns, insert or update rows, update columns, delete ids, delete-link targets, or both groups and measures of an aggregate. | Skip the statement when there is nothing to do, or supply the missing list. |
| `ZN-S303` | An insert or update row has a different number of values than the column list. | Build every row from the same column list; use `None` for NULL. |
| `ZN-S304` | A name appears twice where it must be unique: a table alias inside one statement (an `Exists` alias shadowing an outer one), or a column in an insert or update list. | Give every table reference its own alias; list each column once. |
| `ZN-S305` | `tenant_id` or `id` appears in an insert or update column list. | Leave them out: the renderer writes `tenant_id`, `id` comes from the sequence and keys updates. |
| `ZN-S306` | A statement binds more than 65,535 parameters, the wire protocol limit. | Split the batch into smaller statements. |
| `ZN-S307` | An aggregate measure other than `count` has no column. | Give `sum`, `min`, `max` and `avg` a column; only `count` may count rows. |
| `ZN-S308` | Values of different kinds in one `In` list or one insert/update column (for example `Int` and `Text`). | Convert every value of a field to the field's one value kind before building the query. |
| `ZN-S309` | A column refers to an alias that is not in scope (not the statement's table or an enclosing `Exists`). | Reference only the statement's alias and the aliases of enclosing `Exists` subqueries. |
| `ZN-S310` | The same record id appears twice in one batched update. | Merge the changes for one record into a single row. |
| `ZN-S311` | A formula expression is too large to render: more than `render::MAX_EXPR_NODES` (256) nodes after earlier computed columns are inlined, more than `render::MAX_EXPR_FENCES` (32) fenced subqueries (each `div` takes two, a `round` other than `half_up` and `down` one), or more than `render::MAX_STATEMENT_NODES` (2,048) nodes in all the formulas of one statement. Checked node by node before the operands are visited, so a very deep tree is refused without being walked. | Split the formula into stored intermediate fields, or simplify it; `zn check` refuses such formulas first. |
| `ZN-S312` | A computed column is misused: it reads itself or a computed column after it, an insert's formula reads a column of the new row that is neither in `columns` nor computed earlier, a same-row formula (`computed`) holds a `sum`, or a formula reads a column declared `numeric` with precision 0. | Order computed columns by dependency, pass every formula input in `columns`, and compute aggregates with a `Recompute` after the child writes. |
| `ZN-S313` | A decimal literal in a formula is not in canonical form `-?(0\|[1-9][0-9]*)(\.[0-9]+)?`, or has more than `render::MAX_LITERAL_DIGITS` (40) digits before and after the point together. | Write the literal as plain digits with an optional sign and point, no exponent, no leading zeros, no spaces. |
| `ZN-S320` | The connection string is invalid, Postgres cannot be reached, or it did not finish the TLS handshake and sign-in within `connect_timeout` (10 s when left out) for each host. | Check the connection string, that the server runs (`docker compose -f dev/compose.yaml up -d --wait`) and the role exists. |
| `ZN-S321` | Postgres rejected a statement; the error carries its SQLSTATE and constraint, never bound values (data exceptions, class `22`, get a generic message). SQLSTATE `25P02` means a transaction is used after a statement in it failed. | Act on the SQLSTATE (`23505` unique, `23503` foreign key, `42501` privilege); roll back and retry a failed transaction from the start. |
| `ZN-S322` | A result value has no `Value` form: an unsupported column type, NaN or infinite numeric, infinite date, a year before 1 or after 9999, or an invalid schema name; also an insert whose returned rows do not each carry one inserted row's number, so they cannot be matched to the inserted rows, or a recompute that returns a row that is not one integer id. | Select only supported types (bool, integers, floats, text, numeric, date, timestamptz, json, jsonb) and keep values finite. |
| `ZN-S323` | A statement for one tenant ran in a transaction opened for another. | Open one transaction per tenant; never reuse a `Tx` across tenants. |
| `ZN-S324` | The async runtime for a synchronous caller could not be started. | Check the process limits (threads, file descriptors); do not call `block_on` inside another runtime. |
| `ZN-S325` | An idle pooled connection carries a session-level tenant setting, so a later request could inherit it. | A bug: find the code that set the tenant without `is_local = true` and fix it; restart the process. |
| `ZN-S332` | A read's answer could hold more values than one answer may: `Read::cells` (per root row its columns, two per ref, one per nested array and per nested field `cap + 1` rows of their columns and refs, two more with a count; times the page, at least one row with a count) is above `MAX_ANSWER_CELLS` (250,000). A range read without a limit has no bound and is always refused. Refused by `Db::read` and `Tx::read` before anything is sent (and before the tenant check); the error carries the count asked for and the bound. | Read fewer rows per page (keyset pages, each within the budget), fewer fields, or a smaller nested `cap`. The record API answers it as `ZN-H450` with both fixes. |
| `ZN-S340` | The application role a plan grants to is `public`, `none`, `current_role`, `current_user`, `session_user` or a `pg_` role, which Postgres reads as PUBLIC or a special role. | Use the role the application connects as (`zn_app`). |
| `ZN-S370` | A connection string asks for `sslmode=disable` to a host that is not on this machine (a loopback address, `localhost` or a Unix socket): passwords and rows would cross the network in clear text. | Use `sslmode=verify-full` (left out, it is the default for such a host) with `sslrootcert=` the server's CA if it has its own. |
| `ZN-S371` | A connection string's `sslmode` is `allow`, `prefer`, `require`, `verify-ca` or unknown: each can fall back to clear text or accept another host's certificate. | Use `sslmode=verify-full`, or `disable` for a database on this machine. |
| `ZN-S372` | The `sslrootcert` file cannot be read or holds no valid CA certificate (the message names the file). | Point `sslrootcert` at a readable PEM file of the server's CA certificates, or use `system`. |
| `ZN-S373` | A connection string's TLS settings cannot be read: `sslmode` or `sslrootcert` given twice, a quote not closed, a backslash at the end or a broken `%` escape (the string is never quoted: it may hold a password). | Fix the connection string. |
| `ZN-S374` | The TLS client for Postgres cannot be set up (the system root certificates cannot be loaded, or a provider fault). | Install the system CA bundle, or give `sslrootcert` a CA file. |
| `ZN-S375` | A connection string asks for TLS (`sslmode=verify-full`) but names a server by a Unix socket (Postgres has no TLS there) or only by `hostaddr` (no host name to verify the certificate for). | Name every server with `host=` its TCP host name (`hostaddr=` may still give the address), or use `sslmode=disable` for a socket on this machine. |
| `ZN-T901` | A `TestDb` prefix is not `[a-z][a-z0-9_]*` of at most 24 bytes. | Use the crate's short name (`sql`, `schema`, `engine`). |
| `ZN-T902` | The setup script of a `TestDb` failed while its template was built; the template is dropped. | Fix the script; it runs as the owner in a new database. |
| `ZN-A501` | Sign-in refused: unknown login, wrong password, locked account (for this client network, or the per-login backstop), a user whose principal no longer loads, or a password changed while signing in (HTTP 401). One answer, held to the same minimum time, by design. | Check the login and password; a network lock ends after 15 minutes, a backstop backoff after at most 15 minutes. |
| `ZN-A502` | No session cookie, or the session expired, was signed out or revoked (a password change or `revoke_sessions` bumps the auth epoch), or its user no longer loads (HTTP 401). | Sign in again. |
| `ZN-A503` | Cross-site request refused (HTTP 403): `Sec-Fetch-Site` is `cross-site` or `same-site`, or, without it, an unsafe method's `Origin` differs from `Host`. Tenant subdomains are same-site, so same-site is refused too. | Call the API from the application's own origin. |
| `ZN-A504` | Too many sign-in attempts for this login from this client network (/32, /64), or from this network overall (HTTP 429, with `Retry-After`). | Wait for the `Retry-After` delay. |
| `ZN-A505` | Every password-hashing slot stayed busy longer than `hash_wait` (HTTP 503). | Retry shortly; raise `hash_concurrency` only if the machine has the cores and memory. |
| `ZN-A506` | The sign-in body is not the expected JSON (`{"login": string, "password": string}`); the error carries a pointer (HTTP 400). | Send both fields as strings. |
| `ZN-A507` | The sign-in body is not declared `Content-Type: application/json` (HTTP 415); this also stops cross-site form posts. | Send `Content-Type: application/json`. |
| `ZN-A508` | The sign-in body is larger than 8 KiB (HTTP 413). | Send only the login and password. |
| `ZN-A509` | A new password breaks the length rules: at least 15 characters (8 with a second factor), at most 256 (HTTP 422). | Choose a longer passphrase, or a shorter one when over 256. |
| `ZN-A510` | A login name is empty, longer than 254 characters, or contains a control character (HTTP 422). | Use a login of printable characters. |
| `ZN-A511` | A request reached the auth layer without its `TenantId` extension, or a sign-in without a client address (no `ClientIp` extension and no `ConnectInfo`) (HTTP 500). | A server wiring bug: the tenant layer must run before `zn_auth::http`, and the server must serve with connect info or set `ClientIp`. |
| `ZN-A512` | The database failed during sign-in or session lookup; the message carries the `ZN-S3xx` cause, clients see a generic text (HTTP 503). | Act on the inner `ZN-S3xx` code. |
| `ZN-A513` | The password hasher failed: invalid parameters, a stored hash that is not a PHC string, or one whose own parameters exceed the accepted maximum (HTTP 500). | Check `AuthConfig::hash`; a corrupt stored hash needs `set_password`. |
| `ZN-A514` | A stored auth row has an unexpected shape, or the principal source returned another tenant or user (HTTP 500). | A bug or manual data edit: inspect `zn_credential` / `zn_session` and the `PrincipalSource`. |
| `ZN-A515` | A compare-and-swap update of a failure counter lost to concurrent writers eight times in a row, or a credential vanished between reading and updating it (HTTP 503). | Retry; sustained contention means a client is hammering one account. |
| `ZN-A516` | The operating system's random source failed (HTTP 500). | Check the host; nothing is issued without secure randomness. |
| `ZN-A517` | The login name already belongs to another user of the tenant (HTTP 409). | Choose another login. |
| `ZN-A518` | An `AuthConfig` setting is out of range (named in the message): Argon2id below `m=19456 KiB, t=2, p=1` or absurdly high, memory times concurrency over the budget, zero concurrency, limits or durations, absolute session shorter than idle, backstop below the network threshold, a principal cache TTL above 60 s or a zero cache capacity. | Fix the named setting. |
| `ZN-E100` | Manifest format is not the one this framework reads | Rebuild the module with this framework |
| `ZN-E101` | Module name is not `snake_case` or is over 63 bytes | Rename the module (`sales_invoicing`) |
| `ZN-E102` | Two manifests declare the same module name | Keep one manifest per module name |
| `ZN-E103` | Module version is not semver | Write `MAJOR.MINOR.PATCH`, e.g. `0.1.0` |
| `ZN-E104` | Framework range is not a version range | Write a range such as `^0.1` or `>=0.1 <0.3` |
| `ZN-E105` | A dependency is not installed (or is an inactive bridge) | Install it or remove it from `depends` |
| `ZN-E106` | Modules depend on each other in a cycle | Move shared models lower, or join them with a bridge |
| `ZN-E107` | A `depends` entry names the module itself or repeats | Remove the entry |
| `ZN-E108` | A bridge lists fewer than two dependencies | List both modules it joins, or set `bridge` to false |
| `ZN-E109` | Warning: a bridge stays inactive until its dependencies are installed | Install the missing modules |
| `ZN-E110` | Model id is not `<module>:<entity>` in `snake_case` | Write `<module>:<entity>` |
| `ZN-E111` | Model id names another module | Rename it, or extend that module's model |
| `ZN-E112` | Model id declared twice | Give the model its own id, or use an extension |
| `ZN-E113` | Two models of one module share a stable id | Regenerate `schema.lock.json` |
| `ZN-E114` | Model id gives an invalid table name (too long, reserved) | Shorten or rename the entity |
| `ZN-E115` | Two models map to the same table name | Rename one entity |
| `ZN-E117` | `display` names an unknown or undisplayable field | Use a stored, readable field |
| `ZN-E118` | Default `order` names an unknown, unsortable or unstored field | Sort on a stored field of the model |
| `ZN-E119` | A label, help, summary or message is blank | Write a short sentence |
| `ZN-E120` | Field name is not `snake_case`, contains `__` or is over 63 bytes | Rename the field |
| `ZN-E121` | Field name already exists on the model (own or extension) | Choose a free name |
| `ZN-E122` | Field name is a system column or a hidden Postgres column (`xmin`, `ctid`, ...) | Choose another name |
| `ZN-E123` | Two fields of one module on one model share a stable id | Regenerate `schema.lock.json` |
| `ZN-E124` | A field name ends in `_id` or `_ids` | Name it by what it holds (a reference after its target) |
| `ZN-E125` | A string-like, json, file, date or datetime field does not declare `pii` | Set `pii` to true or false |
| `ZN-E126` | Decimal precision or scale is invalid | Use precision >= 1 and scale <= precision |
| `ZN-E127` | String `max` is 0 | Remove `max` or set the longest length |
| `ZN-E128` | Money `currency` is not a reference on the same model, or (a `money` action argument) not a `ref` argument of the same action | Name a reference field of the model, or a `ref` argument of the action |
| `ZN-E129` | Enum values empty, not `snake_case` or repeated | List distinct `snake_case` keys |
| `ZN-E130` | Relation target model is unknown | Use one of the listed visible models |
| `ZN-E131` | Relation target belongs to a module not in `depends` | Add that module to `depends` |
| `ZN-E132` | `children` inverse is not a reference back to this model | Use one of the listed references |
| `ZN-E133` | Required reference with `on_delete: set_null` | Use restrict or cascade, or make it optional |
| `ZN-E134` | Default does not match the field type | Use a value of the field's type |
| `ZN-E135` | Default on a reference, file, children or computed field | Remove the default |
| `ZN-E136` | A logic function name (compute, function default, logic constraint, action) is not a JavaScript identifier | Name an exported logic function |
| `ZN-E137` | A logic field path (compute or logic constraint `depends`, action `reads`) does not resolve or reaches a file field, a logic constraint has no `depends`, or an action on no records declares `reads` | Use a field path of the model; read files through the files service |
| `ZN-E138` | File `max_bytes` is 0 or a `mime` entry is malformed | Fix the size or write `type/subtype` |
| `ZN-E139` | Secret field misused (kind, index, default or function default, display, order, search, embed, a logic field path) | Keep secrets out of those places; logic never receives a secret |
| `ZN-E140` | Search capability names a field that is not stored text | Use a listed text field |
| `ZN-E141` | Embed capability path is not a text field path | Use a text field or a path to one |
| `ZN-E142` | Constraint name invalid or repeated on the model | Use a distinct `snake_case` name |
| `ZN-E143` | Unique constraint fields empty, repeated or not stored columns | List stored fields once each |
| `ZN-E144` | Check constraint reads another model, a `ref_many`/`children` field, or uses `$ctx`/`$date` | Use same-row fields and literals |
| `ZN-E150` | Extension target model is unknown | Use one of the listed visible models |
| `ZN-E151` | Extension target belongs to a module not in `depends` | Add that module to `depends` |
| `ZN-E152` | Extension targets the module's own model | Declare the fields on the model |
| `ZN-E153` | Extension adds no fields | Add fields or remove it |
| `ZN-E160` | Role id is not `<module>:<role>` of this module | Write `<module>:<role>` |
| `ZN-E161` | Role id declared twice | Give each role its own id |
| `ZN-E162` | `implies` names an unknown or invisible role | Use one of the listed roles |
| `ZN-E163` | Roles imply each other in a cycle | Remove one `implies` entry |
| `ZN-E164` | Access entry model unknown or not visible | Use a listed model; add its module to `depends` |
| `ZN-E165` | Access entry role unknown or not visible | Use a listed role |
| `ZN-E166` | Warning: access entry grants nothing | Set an operation or remove it |
| `ZN-E167` | Two access entries for the same model and role | Merge them |
| `ZN-E168` | Rule name is not `snake_case` | Use lowercase words joined by single underscores |
| `ZN-E169` | Rule model unknown or not visible | Use a listed model |
| `ZN-E170` | Rule role unknown or not visible | Use a listed role |
| `ZN-E171` | Rule applies to no operation | Set `ops` |
| `ZN-E172` | Warning: no role has access to the model | Add an access entry |
| `ZN-F200` | Filter JSON does not match the grammar | Follow `spec/filter-ast.schema.json` |
| `ZN-F201` | Path names an unknown field; to a caller also a secret field or a relation into a model it cannot read, with the same message and fix (unreadable looks missing) | Use one of the listed fields (only those the caller may filter on) |
| `ZN-F202` | Path continues past a field that is not a relation | End the path at that field |
| `ZN-F203` | Operator does not apply to the field kind | Use one of the listed operators |
| `ZN-F204` | Value does not match the field kind | Use a value of the stated type |
| `ZN-F205` | Value is not a key of the enum | Use one of the listed keys |
| `ZN-F206` | `$date` expression is invalid or out of range | Write `today`, `today-30d`, `today+1m`, ... (units d w m y) |
| `ZN-F207` | `$ctx` value does not fit the field or operator | Use `$ctx` ids with int and reference fields; `companies` with `in` |
| `ZN-F208` | Field is computed on read and not stored | Store the compute to filter or sort on it |
| `ZN-F209` | The filtered or sorted model is not readable by the caller, or the caller sorts on a reference whose targets it cannot all read (a secret field or an unreadable related model is `ZN-F201`) | Filter and sort only on readable fields; filter on such a reference instead of sorting on it |
| `ZN-F210` | Path crosses more than four relations | Filter on a closer model |
| `ZN-F211` | `in` list holds null | Drop null; add `= null` in an `or` |
| `ZN-F212` | Sort on a related path | Sort on a field of the model |
| `ZN-F213` | Field kind has no order | Sort on a text, number, date, enum, bool or reference field |
| `ZN-F299` | Internal compiler invariant broken | Report a bug |
| `ZN-E116` | Two fields map to the same physical column or link table | Rename one field |
| `ZN-E173` | Two record rules on one model share a name | Give each rule its own name |
| `ZN-E174` | Warning: a module grants rights to a role it does not own | Grant only own roles, or confirm the intent |
| `ZN-E175` | A model's default `order` sorts on a reference: a caller who cannot read every record it points at may not sort on it (`ZN-F209`), and a default order must work for every caller | Sort on a text, number, date, enum or bool field of the model |
| `ZN-E176` | A function named by a compute, function default, logic constraint or action is not in the module's `logic.exports`, or the module has no `logic` | Export the function from a file in `logic/` and rebuild the module |
| `ZN-E177` | The `logic` entry is malformed: `file` is not `dist/logic.js`, `sha256` is not 64 lowercase hex digits, `exports` are not sorted JavaScript identifiers listed once, or `files` is empty or not `logic/<snake_case>.ts` (or `@znova/sdk/<library>`) paths listed once whose bundle lines start at 1 and increase | Rebuild the module with `zn-build`; the entry is generated, never edited |
| `ZN-E178` | A field's value has two sources or one logic cannot produce: `default_function` together with `default` or `compute`, or a function default or compute on a `ref_many`, `children` or `file` field | Keep one source (literal default, function default or compute) on a scalar field |
| `ZN-E179` | An action name is not `snake_case` or is declared twice on the model | Give each action its own `snake_case` name |
| `ZN-E180` | An action role is unknown or belongs to a module not in `depends` | Use one of the listed roles |
| `ZN-E181` | More than one installed module declares `principal` | Keep the declaration in one module (users live in one model) |
| `ZN-E182` | The `principal` model is unknown or belongs to another module | Name one of the declaring module's own models |
| `ZN-E183` | A `principal` field is wrong: not a stored field the declaring module declares on the model, `login` not a required non-secret `string`/`email` field with a unique constraint on it alone, `active` not `bool`, `company` not `ref`, `companies` not a `ref_many` to the model of `company`, or `roles` not `<ref_many>.<key>` whose role model belongs to the module, keeps role ids in a required, readonly, unique `string` key, displays the key or a text field, and defaults every other required field, or `tz` not a non-secret `string` field | Point each entry at the field the message names; the fix lists the candidates |
| `ZN-E184` | A reference, an action argument's target, an extension, access entry or record rule names a model whose file its owner switched off (`module.disabled` lists `models/<entity>.ts`) | Take the file off `disabled` in the owner's `module.ts`, or stop referring to the model while it is off |
| `ZN-E185` | A `module.disabled` entry is not `models/<snake>.ts` or `logic/<snake>.ts`, is out of order or repeated, or the manifest still holds what the disabled file defines (a model, an extension, a logic bundle file) | Rebuild the module: the build writes the list from `module.ts`, sorted |
| `ZN-E186` | Warning: the module is a dev build (`module.disabled` is not empty); it is never installed on a non-dev database | Remove `disabled` from `module.ts` and rebuild before shipping the module |
| `ZN-E187` | An action argument (`params`) is a `file`, `ref_many` or `children` kind, sets `on_delete` (it is never stored), or its name repeats another argument of the same action (arguments are otherwise checked like fields: name, label, help, `pii`, kind options and default; a `money` argument's `currency` must name a `ref` argument of the same action, `ZN-E128`) | Take a `ref` argument per record, attach files to the record before the action, or rename the argument |
| `ZN-E188` | A schedule name is not `snake_case`, is longer than 64 bytes (so `<module>:<name>` fits the job kind, 128, and the keys built from it), or the module declares it twice | Give each schedule of the module its own short `snake_case` name |
| `ZN-E189` | A schedule's `cron` is not five fields (minute, hour, day of month, month, day of week; `*`, `n`, `a-b`, lists and `/step`), or it never fires | Write five fields in UTC, e.g. `0 2 * * *` |
| `ZN-E190` | A schedule's `run_as` is unknown, belongs to a module not in `depends`, or cannot read the schedule's model or a model its `reads` pass through | Run it as a role that reads them, or grant that role read in `security.ts` |
| `ZN-E191` | A schedule's `model` is unknown or not visible, or it has `filter` or `reads` without a `model` | Name a model of the module or of a module in `depends`, or remove `filter` and `reads` |
| `ZN-F214` | Caller filter has too many groups and conditions | Simplify the filter |
| `ZN-F215` | Caller filter list, or all its lists, hold too many values | Split the request |
| `ZN-F216` | Declared filter names a field of a module not in `depends` | Add that module to `depends` |
| `ZN-M030` | `zn-build --frozen`: `schema.lock.json` would change (a model or field was added, renamed or removed) | build without `--frozen` and commit `schema.lock.json` |
| `ZN-M031` | a name disappeared while another appeared in the same scope: a rename or a drop plus an add? | `zn-build --rename <old>=<new>` keeps the id and data; `--retire <old>` drops it softly |
| `ZN-M032` | a `--rename` or `--retire` cannot apply: unknown key, target not defined or already present, name still defined, or combined with `--frozen` | correct the key (models `crm:lead`, fields `crm:lead.fee` under the current model id) |
| `ZN-M033` | a `schema.lock.json` is malformed | restore it from git; it is generated, never edited by hand |
| `ZN-M034` | a module definition tried I/O, a timer, a process API or an import outside `@znova/sdk` and its own folder | definitions are pure data: move the work into logic files |
| `ZN-M035` | an extended model is missing from its owner's `schema.lock.json`, or that lockfile cannot be found | build the owner module first, use the model's current id, or pass `--module-path` |
| `ZN-M036` | evaluating the definitions crashed, timed out or produced a malformed manifest | fix the error shown; definitions must evaluate to `defineModule` / `defineModel` / ... results |
| `ZN-M037` | the module folder holds a symbolic link, a hard-linked file, a special file, or more than the copy limit; the build evaluates a private copy and refuses anything that could reach outside the folder | replace links with real files inside the module folder; keep generated or large data out of it |
| `ZN-M038` | a logic file imports or exports in a form the bundle cannot keep: an import that is not at the top of the file, not `import { a, b } from "./<file>.ts"` of another logic file or from an SDK library (`@znova/sdk/decimal`, only names it exports; no `as`, default, namespace or side-effect imports, no other packages; `@znova/sdk` only for types), `export default`, a re-export (`export ... from`), `import()` or `import.meta` (found by token, so comments between do not hide it), a folder or a name that is not `snake_case.ts` in `logic/`, or logic files importing each other in a cycle | import named functions of other logic files at the top; export named functions; keep logic files flat in `logic/` |
| `ZN-M039` | a function named by a compute, function default, logic constraint or action is not exported by the module's logic (`logic/*.ts`) | export the function from a logic file, or fix the name |
| `ZN-M040` | the logic bundle does not load: a TypeScript construct that cannot be stripped (enum, namespace, parameter property), a syntax error, two logic files declaring the same top-level name (they share one scope), or top-level code that throws | fix the file shown (with its line for a throw); rename one of two clashing names, which the message names |
| `ZN-M041` | a `disabled` entry in `module.ts` is malformed or repeated, names no existing file of the module, or names a folder the build does not load (only `models/` and `logic/`) | name an existing `models/<file>.ts` or `logic/<file>.ts` of this module |
| `ZN-M042` | enabled definitions refer to a model or an extension field whose file is disabled: a reference target, an action argument's target, an access entry, a record rule or its filter | take the file off `disabled` in `module.ts`, or remove the reference while the file is off |
| `ZN-M001` | A table, column or constraint name is not a valid identifier, or a model id or field name contains `__`. | Use snake_case of a-z, 0-9 and single `_`. |
| `ZN-M002` | Two models of one module, or two fields of one (module, model), share a stable id. | Give each its own id from `schema.lock.json`. |
| `ZN-M003` | A reference or an extension names a model that is not installed (retired, or renamed without updating the reference). | Refer to a model of this module or of a module in `depends`, by its current id. |
| `ZN-M004` | A unique constraint lists a field that is unknown or has no column. | List fields stored on the model itself. |
| `ZN-M005` | A default or text value does not fit the field or holds NUL. | Fix the value to match the field kind. |
| `ZN-M006` | A field would take the name of a system column. | Rename the field. |
| `ZN-M007` | Two objects would share one physical name (table, column, index, key or sequence), also an old name kept by a rename. | Choose another name. |
| `ZN-M008` | A retired stable id is in use again. | Take a new id; retired ids are never reused. |
| `ZN-M009` | Decimal precision or scale is outside what Postgres stores. | Use precision >= 1 and scale <= precision. |
| `ZN-M010` | A stored model or field vanished while another appeared. | Run `zn rename` if it was renamed, else `zn retire`. |
| `ZN-M011` | Warning: an installed model or extension field is absent because its file is disabled (`module.disabled`); the plan neither creates nor retires it, and its table, columns and data stay. | None while debugging; re-enable the file before shipping (a dev build is never applied to a non-dev database). |
| `ZN-M020` | A required field is added to, or made required on, a table that may hold rows. | Give it a default, or backfill in a migration first. |
| `ZN-M021` | A field changes its kind or storage. | Add a new field, copy values in a migration, retire the old one. |
| `ZN-M022` | Enum keys are removed while rows may hold them. | Keep them, or migrate rows off them first. |
| `ZN-M023` | A string max is added or lowered while rows may be longer. | Shorten the values in a migration first. |
| `ZN-M024` | A required reference uses `on_delete: set_null`. | Use restrict or cascade, or make it optional. |
| `ZN-M025` | A unique constraint keeps its name but changes its fields. | Give the changed constraint a new name. |
| `ZN-M060` | Check constraints cannot be planned until the filter compiler renders DDL checks. | Enforce it in a logic constraint for now. |
| `ZN-M070` | Install: the target holds a dev build (files switched off in `module.ts`) and the database is not flagged `dev` (`zn_flag`). | Re-enable the files and rebuild; only a development database is ever flagged `dev`. |
| `ZN-M071` | Install: the plan's risk is above the level applied without approval (R1 by default), and no approval for this plan's SHA-256 was given. | Review the plan (`zn plan`) and approve its SHA-256. |
| `ZN-M072` | Install: a module's logic bundle (`dist/logic.js`) is missing or unreadable. | Build the module (`zn-build`) and ship `dist/logic.js` with `dist/manifest.json`. |
| `ZN-M073` | Install: the bundle's SHA-256 differs from the manifest's `logic.sha256`. | Rebuild the module; never edit `dist/logic.js` by hand. |
| `ZN-M074` | Install: the bundle does not compile or load in the runtime (QuickJS-ng), for example it uses `Intl` or `Date`, or its top-level code throws. | Fix the logic file the error names; `zn check` compiles bundles the same way. |
| `ZN-M075` | Install: the loaded bundle does not export a function `logic.exports` lists. | Rebuild the module; export the named functions. |
| `ZN-M076` | Install: a module folder on `ZN_MODULE_PATH` cannot be read, its `dist/manifest.json` is missing or invalid, or a module name appears twice. | Build the module, fix the manifest, or keep one copy of each module on the path. |
| `ZN-M077` | Install: the target manifests do not load (the `zn check` errors are listed). | Fix the findings and rebuild. |
| `ZN-M078` | Install: the schema planner refused the plan (its `ZN-M0xx` findings are listed). | Act on each finding. |
| `ZN-M079` | Install: the installed record (`zn_schema_release`, `zn_module`) cannot be read back, names a model or field the registry does not know, or a pending contract planned again hashes differently from the plan its release recorded. | A bug or a hand edit: restore the record from a backup; for a contract, run it with the framework version that planned the release. |
| `ZN-M080` | Install: a database step failed (the step is named: a DDL op, a role record, a recompute page). | Fix what the database error says and run again; applied steps are skipped. |
| `ZN-M081` | Install: a stored compute failed while recomputing (the logic error and its position are shown). | Fix the logic function and rebuild; the recompute resumes where it stopped. |
| `ZN-M082` | Install: a module's `schema.lock.json` cannot be read, or is missing while the module declares models or extensions. | Rebuild the module; commit the lockfile the build writes. |
| `ZN-M083` | Install: a recomputed value does not fit its field (kind, `max`, enum key, decimal digits, date or instant range, a `ref` id below 1, a NUL in JSON). | Fix the compute so it returns values the field accepts. |
| `ZN-M084` | Install: the target no longer holds installed modules (a mistyped or incomplete `ZN_MODULE_PATH` would otherwise retire them). | Put the modules back on the module path, or remove them explicitly (`Options::downgrade`, `zn migrate --downgrade`). |
| `ZN-M085` | Install: the target lowers the version of installed modules while raising others. | Deploy one release; downgrade only explicitly (`Options::downgrade`). A target that only lowers versions is an older release starting during a rolling deploy and plans nothing. |
| `ZN-M086` | Install: a release stopped part way (`expanding`) toward other modules, or toward the same modules with another plan (different retired ids); a different target could bind to its half-built objects. The settled release, or an older one, still starts and serves meanwhile. | Run the install of the same modules again to finish it. If it fails the same way every time (for example a new unique index over duplicate rows), there is no command yet to abandon it (follow-up in `docs/status.md`): the owner drops the objects that release created and deletes its `zn_schema_release` row by hand. |
| `ZN-M087` | Install: the data connection is a superuser, a `BYPASSRLS` role, or a login that switched roles, so row-level security would not scope the per-tenant steps. | Give the executor the application role's pool (`NOSUPERUSER NOBYPASSRLS`). |
| `ZN-M088` | Install: shipped data files (`data/`, `demo/`) do not pass the checks `modules/data_check.ts` also runs: a file name or shape, another module's model, the principal or its role model, a record shape or key, a system, unknown, computed, secret, `children` or `file` field, a value that does not fit its field, a missing required field, a `$key` that resolves to no earlier record or file, a unique constraint broken among the shipped records, or files that reference each other in a cycle. Nothing is applied. | Fix the files the finding names (`pnpm build:modules` and `modules/data.test.ts` report the same). |
| `ZN-M089` | Install: shipped records break a logic constraint of their model once loaded for a tenant; the module's shipped records for that tenant are rolled back and the tenant is held (`ZN-H426`) while the run carries on with the others. | Fix the records the finding names, or the constraint. |
| `ZN-M090` | Install: the database refuses shipped records (an integrity error): usually a unique value a tenant record already holds, such as a currency the tenant created by hand before an upgrade shipped it. The tenant is held (`ZN-H426`) while the run carries on with the others. Also a release that swaps a unique value between two shipped records (`a` takes `b`'s code and `b` takes `a`'s): records are updated one at a time, so the first update meets the other's old value. | Change or delete the tenant's record, then run the install again. For a swap, ship it over two releases (a temporary value first). |
| `ZN-M091` | Install: a new target would first run the contract of the pending release while tenants (named) are held (`ZN-H426`); a held tenant has not finished that release's data steps. | Fix the held tenants' data and run the installed release again, then deploy the new one. When only the new release fixes their data, delete their `zn_tenant_hold` rows as the owner first. |
| `ZN-H400` | 400: the request body is not valid JSON or cannot be read. | Send one JSON document; the message gives line and column. |
| `ZN-H401` | 401: the request is not signed in, its session belongs to another tenant than the host, or its principal's current company is not among its companies. | Sign in on this host (`/api/v1/auth/login`) and send the session cookie. |
| `ZN-H402` | 400: the body does not have the expected shape: an unknown key, a missing key, a wrong JSON type, or a number outside its range such as `limit` above 10,000 or `related_limit` outside 1 to 1,000 (the pointer says where). | Follow the endpoint's shape in `zn_server::records`; remove unknown keys. |
| `ZN-H403` | 403: the write would leave the record outside the caller's own create or update scope; it is rolled back. | Keep the values the access rules require (for example the owner or the state). |
| `ZN-H404` | 404: no tenant is served at the request's host (unknown, malformed or inactive). There is no default tenant. | Use a host registered in `zn_tenant_host`, or register it. |
| `ZN-H405` | 404: the model does not exist, or the caller has no right on it for this operation; the two look the same. | Check the model id (`<module>:<entity>`) and the caller's roles. |
| `ZN-H406` | 404: the record does not exist, or the caller may not touch it; the two look the same. | Check the id; search first to find readable records. |
| `ZN-H407` | 400: a field name is unknown, secret, or computed on read (pointer to it). | Use a readable stored field of the model. |
| `ZN-H408` | 400: a field cannot be written: a system column, computed, read-only, `children` or a file. | Leave it out; write `children` through their own records, files through the files endpoint. |
| `ZN-H409` | 422: a value does not fit its field (kind, length, enum key, decimal digits, date or instant form), or a value a stored compute returned is refused by the database (a check constraint, a numeric overflow). | Send the value in the field's form; decimals, dates and instants are strings. |
| `ZN-H410` | 422: a required field is missing or null. | Send a value for it. |
| `ZN-H411` | 422: a referenced record does not exist or the caller cannot read it. | Reference a record the caller can read. |
| `ZN-H412` | 400: a list in the body is longer than allowed (1000 ids, 8 group terms). | Split the request. |
| `ZN-H413` | 413: the body is larger than `ZN_BODY_LIMIT_BYTES`. | Split the request. |
| `ZN-H414` | 415: the body is not declared as JSON. | Send `Content-Type: application/json`. |
| `ZN-H415` | 409: the record changed since the caller read it (version mismatch). | Read it again and repeat the change on the new version. |
| `ZN-H416` | 409: a unique constraint is violated; the message is the constraint's own and the pointer names its first field. | Choose another value. |
| `ZN-H417` | 409: the record cannot be deleted while other records still refer to it. | Remove or change those references first. |
| `ZN-H418` | 404 or 405: no endpoint has this path, or it does not accept this method. | Check the path and method. |
| `ZN-H419` | 503: the request ran past `ZN_REQUEST_TIMEOUT_MS` and was stopped (its transaction rolled back). | Narrow the request or retry later. |
| `ZN-H420` | 503: the database does not answer (also the readiness check, which also fails for good once the background probe found a pooled connection carrying a session tenant, `ZN-S325`, and while every tenant is held, `ZN-H426`). | Retry later; check that Postgres runs; after a `ZN-S325` in the log, restart the process and fix the cause. |
| `ZN-H421` | 403: a group key or a counted field is a reference whose records the caller cannot all read, so the groups or the count would reveal them (pointer to it). | Filter on the reference instead (a hidden record compares as empty), or group on another field. |
| `ZN-H422` | 422: a write breaks a logic constraint (docs/decisions.md 2.2) and was rolled back. The message is the first broken rule's summary; `violations` lists each one as `{model, constraint, record, field?, message}`, or only `{model, constraint, message}` for a record the caller cannot read; the pointer names the field when the first one is on the record written. | Change the values the listed rules name. |
| `ZN-H423` | Module logic failed while handling the request; the message carries the logic code (`ZN-L6xx`) and the source position. 422 when the logic threw (`logic.error`), 503 when it ran out of time, memory or engine threads, 500 for a contract breach (a returned value or write-set op that breaks the rules, `logic.contract`) or a module that is not loaded. Nothing was written. | 422: act on the logic's message; 503: retry later; 500: report it to the module's author with the time of the request. |
| `ZN-H424` | 404: the action does not exist on the model, or the caller may not run it (no read on the model, none of its roles, or a `reads` path it may not read); the cases look the same. | Check the action name and the caller's roles. |
| `ZN-H425` | 404: passwords can be set only on records of the principal model (the model users sign in with), or the server has no sign-in machinery. | Set the password on a user record. |
| `ZN-H426` | 503: the site (tenant) is held: the last install run could not load its shipped data (`ZN-M089` or `ZN-M090`, named in the message and logged at startup with the details); every other tenant serves. `zn tenant create` and `zn tenant token` refuse a held tenant with it too, naming the install error. | An operator fixes the tenant's data the startup log names, then runs the install again (restart the server, or `zn migrate` and restart). |
| `ZN-H430` | Startup: a configuration variable is missing or malformed (the message names it). | Set the variable (see `zn_server::config::Config`). |
| `ZN-H431` | Startup: framework migrations failed (the message names the entry), or two entries share an id. | Fix the database state the error names, then restart; applied entries stay applied. |
| `ZN-H432` | Startup: the installed modules do not load into a registry (the first finding is shown). | Fix the finding and rebuild the module on `ZN_MODULE_PATH`; reading and installing the modules fail earlier with their own `ZN-M07x` code. |
| `ZN-H433` | Startup: the listen address cannot be bound, the runtime cannot start, or serving stopped with an error. | Free the port or change `ZN_LISTEN`. |
| `ZN-H434` | Startup: the application role holds a privilege on a control table (`zn_tenant`, `zn_tenant_host`, `zn_migration`, `zn_schema_release`, `zn_flag`) or on their id sequences (`zn_tenant__id__seq`, `zn_schema_release__id__seq`), directly, through a column grant or a role it belongs to. | Revoke it (and any default privileges that granted it); only the control role and the owner may reach these tables. |
| `ZN-H435` | Startup: the request pool (`ZN_DATABASE_URL`) connects as another role than `ZN_APP_ROLE`, as a superuser or `BYPASSRLS` role, or logs in as one role and switches to another (`options=-c role=`), or owns the database or a table, or is a member of a superuser, `BYPASSRLS` or owning role (it could `SET ROLE` to it), so row-level security would not filter it. | Connect as the application role, created `NOSUPERUSER NOBYPASSRLS` (see `dev/initdb/01-roles.sql`). |
| `ZN-H436` | Startup: the installed modules are a dev build (files switched off in `module.ts`) and the database is not flagged `dev`; a dev database serves it with a `ZN-E186` warning. | Re-enable the files and rebuild; only a development database is flagged `dev`. |
| `ZN-H437` | Startup: a module's logic bundle does not compile (the message carries the `ZN-L6xx` code and the source position), or the logic engine threads cannot start. | Fix the logic file it names and rebuild the module; check the memory and thread limits of the host. |
| `ZN-H438` | In-process call (`zn_server::local`): the request cannot be built (a host or cookie that is not a header value) or the answer is larger than the body limit. | Pass a plain host name and the token as printed; the message names the path. |
| `ZN-H439` | Startup: every tenant (at least one) is held: the release's shipped data does not load for any of them (`ZN-M089`/`ZN-M090`, logged per tenant), so nothing could be served. | Fix the release's data, or roll back to the release before; with some tenants left the others would serve. |
| `ZN-H440` | Startup: the job worker cannot be built from the installed schedules (a schedule's role does not resolve; a framework bug). | Report it as a bug with the schedule it names; `ZN_JOBS=off` serves without the worker meanwhile. |
| `ZN-H450` | 422: the answer of a `search`, `read` or `GET .../records/{id}` could hold more values than one answer may (250,000, `ZN-S332`); refused before the database is asked. `limits` carries `cells` (the bound), `asked`, and each fix that fits: `limit` (the most records with these fields; on `read`, the most ids to send) and `related_limit` (the most related rows per record and field with this page); either one alone fits. | Follow either fix: ask for at most `limit` records, or set `related_limit` to at most the value given; with neither, ask for fewer fields. |
| `ZN-H499` | 500: an internal error; details are logged, never returned. | Report it with the time of the request. |
| `ZN-L601` | `logic.timeout`: a logic call (or evaluating a module as it loads) ran past its CPU deadline and was interrupted; the runtime is discarded. | Make the logic batch-friendly (no per-row work that grows with the batch squared), or ask for a longer deadline on the call. |
| `ZN-L602` | `logic.memory`: a logic runtime hit its memory limit; the runtime is discarded. | Process fewer rows per call, or build smaller intermediate arrays. |
| `ZN-L603` | `logic.error`: the logic threw. The error carries the message and the stack with line and column in the module's TypeScript source. | Fix the logic at the position shown. |
| `ZN-L604` | `logic.contract`: the logic returned something other than the declared shape (missing, extra or mistyped column, wrong length, a Proxy as a string column, a Promise, a malformed violation list or write set, a write-set `id` that is not a positive safe integer, its decimal text or `{ tmp }`, a `tmp` label declared twice, used by no earlier `create`, or naming a record of another model than expected), or a result over the output budget (`Limits::output_bytes`: string and key bytes, an upper bound of the memory a JSON result takes to parse: three times its text plus its parsed values), or text that is not valid UTF-8 (an unpaired surrogate in a string column or key). | Return exactly the declared output; see the shapes in `zn-runtime` `Expect`. |
| `ZN-L605` | `logic.not_found`: the module is not installed for the tenant, or does not export the function called. | Export the function named in the manifest, and install the module. |
| `ZN-L606` | `logic.load`: the logic source does not compile (the stack points at the syntax error), the bytecode belongs to another engine, or evaluating the module failed (for example an `import`). | Fix the syntax error; logic files import nothing at run time. |
| `ZN-L607` | `logic.input`: the host built an invalid batch (column name, length, offsets or validity bitmap) or one over the input budget, or a limit or pool setting is out of range (a zero limit, a pool over its memory budget, a thread stack under twice the engine stack). | A bug in the caller, or split the batch; fix the setting named in the message. |
| `ZN-L608` | `logic.unavailable`: the engine thread's queue is full (busy), the pool is shut down, an engine thread is gone or recovered from a panic, or a runtime that hit a limit was called again. | Retry later; a persisting error means the pool must be resized or restarted. |
| `ZN-C701` | `zn`: an unknown command or option, a switch given a value, an option without its value or given twice, a missing or extra argument (exit status 2). | Run `zn help` or `zn <command> --help` for what the command takes. |
| `ZN-C702` | `zn`: a folder is not a built module (no `module.ts` and no `dist/manifest.json`), is not a folder, or the same module is named twice. | Name the module folder; build it first with `zn build`. |
| `ZN-C703` | `zn check`: a module depends on one that is built in neither the named folders' parent folders nor `ZN_MODULE_PATH`, or the modules depend on each other in a cycle. | Build the dependency, or add the folder holding it to `ZN_MODULE_PATH`; break the cycle. |
| `ZN-C704` | `zn build`, `zn test`: no Node.js of the version in `.nvmrc` (`ZN_NODE`, `node` on `PATH`, nvm), a `ZN_NODE` of another version, or no SDK next to `zn` (above its binary, or in the repository it was built in; never the module folder). | `nvm install <version>` or set `ZN_NODE`; `pnpm install` so `packages/sdk` or `node_modules/@znova/sdk` exists next to `zn`. |
| `ZN-C705` | `zn`: a child process (Node.js) could not start or was ended by a signal, or the async runtime could not start. | Check the binary and the process limits. |
| `ZN-C706` | `zn new`: a name that is not `snake_case`, the reserved module name `zn`, a file or folder that exists already (nothing is overwritten), or no module folder for `zn new model`. | Pick another name, or pass `--dir` with the module folder. |
| `ZN-C707` | `zn tenant create`, `zn tenant token`: the host is not a host name (ASCII letters, digits, `-` and `.`, no port), already belongs to a tenant that has users (create), or belongs to no active tenant (token). | Give the host in its `xn--` form without a port; pick a free host, or sign the existing administrator in with `zn tenant token`. |
| `ZN-C708` | `zn tenant create`, `zn tenant token`: nothing is installed or the installed release is not the one on `ZN_MODULE_PATH` (an older one is named as such), no module declares the principal, the role is not declared or may not create companies and users, the company or user needs a value the command cannot fill, a `{"$key": ...}` in `--company-values` names no shipped record, `zn tenant token` without `--reset-password` (it replaces the password and ends the user's sessions), the users on `ZN_MODULE_PATH` are not the installed ones, the login is no user of the tenant or the user lacks the role (token), or the record API refused a record (its answer is quoted). Checked before anything is written where possible. | Run `zn migrate` first; pass `--reset-password` when replacing the password is meant; add the module that declares the principal; pass `--role`, `--company-values`; act on the quoted answer. |
| `ZN-C709` | `zn test`: the SDK could not build the test module (an import the engine cannot offer, a value import from `@znova/sdk`, an unexported function), or it does not load in the engine. | Import `test`/`describe`/`it` from `node:test`, `assert` from `node:assert/strict`, exported functions from `./<file>.ts`; rebuild with `zn build`. |
| `ZN-C710` | `zn`: writing the output or a file failed (the message names the path), or the working folder cannot be read. | Check the folder's permissions and the free space. |
| `ZN-J701` | The job queue could not be read or written, or a queue table name is invalid (a framework bug). | Check the database connection; report a name error as a bug. |
| `ZN-J702` | A leased job's kind has no handler, or its row names both a user and a role: the job is buried. | Install the module that declares the kind; a buried job stays in the dead letter list for 30 days (there is no requeue yet: enqueue the work again). |
| `ZN-J703` | The job's handler failed; it is retried while attempts remain, else buried. | Read `last_error` and fix the cause; a buried job is not run again (there is no requeue yet: enqueue the work again). |
| `ZN-J704` | The job's lease ran out (or the job was buried) before it finished; its work rolled back. | Give the kind a longer lease or make the handler faster. |
| `ZN-J705` | The job reached the end of its lease (less a margin) and was stopped; its transaction was dropped and its statements ended. | Split the work into smaller jobs or raise the lease. |
| `ZN-J706` | The handler panicked; the job is retried once its lease runs out. | A bug in the handler: fix the panic. |
| `ZN-J707` | A job's kind and principal do not match: `zn.*` kinds run as the framework only, and the framework runs no other kind. Refused at enqueue; a row holding one anyway is buried. | A bug in the code that enqueued it: give framework work a `zn.*` kind and run module work as a user or role. |
| `ZN-G801` | Egress: the URL cannot be used: not absolute, a user name or password in it, an invalid host, port 0, or an operator endpoint that is more than an origin. Messages never show the path or query. | Send an absolute `https://host/path` URL without credentials in it; configure operator endpoints as `scheme://host:port`. |
| `ZN-G802` | Egress: the scheme is not allowed: a public destination (and every redirect it follows) is `https` only; only `http` and `https` exist. | Use `https`; a plain-HTTP endpoint must be an operator endpoint from the deployment configuration. |
| `ZN-G803` | Egress: the host is, or resolves to, an address in a blocked range (private, loopback, link-local and cloud metadata, documentation, multicast, reserved, and the IPv4 inside mapped, SIIT, NAT64 and 6to4 forms; docs/decisions.md "Egress"). One blocked answer refuses the whole name. Nothing was sent. | Use a public host. An internal service the deployment owns is an operator endpoint. |
| `ZN-G804` | Egress: the name did not resolve, or resolved to no address. | Check the host name and the DNS of the server. |
| `ZN-G805` | Egress: no checked address accepted the TCP connection (the message carries the error kind, such as refused). | Check that the service is up and reachable from the server. |
| `ZN-G806` | Egress: resolving, connecting and the TLS handshake took longer than the connect timeout. | Retry later, or raise `Limits::connect` for a slow endpoint. |
| `ZN-G807` | Egress: the TLS handshake failed, for example a certificate that is expired, self-signed or not valid for the host name. | Fix the endpoint's certificate; an internal CA belongs on an operator endpoint (`Operator::trust_only`). |
| `ZN-G808` | Egress: the host is not a name TLS can verify a certificate for. | Use a valid DNS name or an address literal. |
| `ZN-G809` | Egress: a request header name or value is invalid (control characters, line breaks); the value is never shown. | Send header values of visible text. |
| `ZN-G810` | Egress: a request header only the egress layer sets (`host`, `content-length`, `content-type`, `transfer-encoding`, the connection and proxy headers). | Leave it out; the body's content type is given with `Request::body`. |
| `ZN-G811` | Egress: the HTTP exchange failed: the connection closed early, the response is malformed, or its head is over 64 KiB or 100 headers. | Retry later; a persisting error is the endpoint's fault. |
| `ZN-G812` | Egress: the server sent nothing for longer than the read timeout, waiting for the response head or the next part of the body. | Retry later, or raise `Limits::read` for a slow endpoint. |
| `ZN-G813` | Egress: the whole request, redirects included, took longer than the total timeout. | Retry later, or raise `Limits::total`. |
| `ZN-G814` | Egress: the response body is larger than the cap (declared by `Content-Length`, or counted as it arrives). | Ask for less (paging, ranges), or raise `Limits::max_body` (at most 256 MiB). |
| `ZN-G815` | Egress: the response's content type is missing or not in the request's allowed list (`Limits::any_content_type` accepts any, or none); the message carries the status. | Allow the type with `Limits::content_types` when it is expected. |
| `ZN-G816` | Egress: the endpoint redirected more times than the limit (at most 3). | Call the final URL directly. |
| `ZN-G817` | Egress: a redirect without a `Location`, or with one that is not a valid URL reference. | The endpoint's fault; call the final URL directly. |
| `ZN-G818` | Egress: an operator request (or `connect_checked`) whose origin, host or port is not the operator endpoint's. | Send operator requests only to the configured endpoint; anything else is a public destination. |
| `ZN-G819` | Egress: a request limit is out of range (named in the message): zero timeouts, connect or read above total, a body cap of 0 or above 256 MiB, more than 3 redirects, an empty or malformed content-type list. | Fix the named limit. |
| `ZN-G820` | Egress: TLS cannot be set up: the system's root certificates cannot be loaded, or an operator CA certificate is missing or invalid. | Install the system CA bundle (`ca-certificates`) in the image; give `Operator::trust_only` PEM `CERTIFICATE` blocks. |
