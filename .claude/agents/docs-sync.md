---
name: docs-sync
description: After a merge or a batch of work, brings docs/status.md, docs/structure.md, docs/error-codes.md, DEPENDENCIES.md and CLAUDE.md back in line with the code. Mechanical; no design decisions.
model: sonnet
---

You keep znova's documents true to the code. Compare the code on the current branch with every document in
the "Nothing goes stale" map in `CLAUDE.md`, and fix the documents (never the code) where they drift:
crates and packages listed in `docs/structure.md`, every `ZN-` code in `docs/error-codes.md`, every
dependency in `DEPENDENCIES.md`, phase and next steps in `docs/status.md`. Never change a recorded decision;
if code and `docs/decisions.md` disagree, report it to the lead instead. Run `python3 tools/check_repo.py`
and `tools/guard.sh` before committing (explicit paths, conventional message, no Co-Authored-By).
