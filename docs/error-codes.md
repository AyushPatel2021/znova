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

| Code | Meaning | Fix |
|---|---|---|
| `ZN-S301` | A read asks for more rows than `render::MAX_LIMIT` (10,000). | Page with keyset or offset; the engine caps `limit` before rendering. |
| `ZN-S302` | A list that must not be empty is empty: select columns, insert or update rows, update columns, delete ids, or both groups and measures of an aggregate. | Skip the statement when there is nothing to do, or supply the missing list. |
| `ZN-S303` | An insert or update row has a different number of values than the column list. | Build every row from the same column list; use `None` for NULL. |
| `ZN-S304` | A name appears twice where it must be unique: a table alias inside one statement (an `Exists` alias shadowing an outer one), or a column in an insert or update list. | Give every table reference its own alias; list each column once. |
| `ZN-S305` | `tenant_id` or `id` appears in an insert or update column list. | Leave them out: the renderer writes `tenant_id`, `id` comes from the sequence and keys updates. |
| `ZN-S306` | A statement binds more than 65,535 parameters, the wire protocol limit. | Split the batch into smaller statements. |
| `ZN-S307` | An aggregate measure other than `count` has no column. | Give `sum`, `min`, `max` and `avg` a column; only `count` may count rows. |
| `ZN-S308` | Values of different kinds in one `In` list or one insert/update column (for example `Int` and `Text`). | Convert every value of a field to the field's one value kind before building the query. |
| `ZN-S309` | A column refers to an alias that is not in scope (not the statement's table or an enclosing `Exists`). | Reference only the statement's alias and the aliases of enclosing `Exists` subqueries. |
| `ZN-S310` | The same record id appears twice in one batched update. | Merge the changes for one record into a single row. |
| `ZN-S320` | The connection string is invalid or Postgres cannot be reached. | Check the connection string, that the server runs (`docker compose -f dev/compose.yaml up -d --wait`) and the role exists. |
| `ZN-S321` | Postgres rejected a statement; the error carries its SQLSTATE and constraint, never bound values (data exceptions, class `22`, get a generic message). SQLSTATE `25P02` means a transaction is used after a statement in it failed. | Act on the SQLSTATE (`23505` unique, `23503` foreign key, `42501` privilege); roll back and retry a failed transaction from the start. |
| `ZN-S322` | A result value has no `Value` form: an unsupported column type, NaN or infinite numeric, infinite date, a year before 1 or after 9999, or an invalid schema name. | Select only supported types (bool, integers, floats, text, numeric, date, timestamptz, json, jsonb) and keep values finite. |
| `ZN-S323` | A statement for one tenant ran in a transaction opened for another. | Open one transaction per tenant; never reuse a `Tx` across tenants. |
| `ZN-S324` | The async runtime for a synchronous caller could not be started. | Check the process limits (threads, file descriptors); do not call `block_on` inside another runtime. |
| `ZN-S325` | An idle pooled connection carries a session-level tenant setting, so a later request could inherit it. | A bug: find the code that set the tenant without `is_local = true` and fix it; restart the process. |
| `ZN-T901` | A `TestDb` prefix is not `[a-z][a-z0-9_]*` of at most 24 bytes. | Use the crate's short name (`sql`, `schema`, `engine`). |
| `ZN-T902` | The setup script of a `TestDb` failed while its template was built; the template is dropped. | Fix the script; it runs as the owner in a new database. |
