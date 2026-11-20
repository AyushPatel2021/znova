# Error codes

Every stable code the framework emits. A code is never reused or renumbered; retired codes stay listed as
retired. `tools/check_repo.py` fails if code uses a code that is not listed here.

| Range | Area |
|---|---|
| `ZN-E1xx` | manifest validation (`zn check`) |
| `ZN-F2xx` | filters |
| `ZN-S3xx` | SQL rendering |
| `ZN-M0xx` | schema planning and migrations |

| Code | Meaning | Fix |
|---|---|---|
