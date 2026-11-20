---
name: merge-branch
description: Merge one znova builder branch into main safely: review, rebase, full gates, docs sync, push, CI check. Use whenever an agent branch is ready to land.
---

Merge exactly one branch at a time. Never merge with a red gate.

1. `git worktree list` and `git log --oneline main..<branch>`: know what is landing.
2. Spawn the `reviewer` agent on the branch diff (`git diff main...<branch>`). Fix or send back every
   finding marked must-fix before continuing.
3. In the branch worktree: `git rebase main`. Resolve conflicts by keeping both sides' intent; re-read any
   shared contract file that conflicted.
4. Run the full gate in the worktree:
   `cargo fmt --all --check && cargo clippy --all-targets -j 2 -- -D warnings && cargo test -j 2 &&
   tools/guard.sh && python3 tools/check_repo.py && cargo deny check`.
5. Docs: everything the "Nothing goes stale" map in CLAUDE.md names is updated, including
   `docs/status.md` (move the piece to done, note follow-ups) and `DEPENDENCIES.md` for new crates.
6. On main: `git merge --ff-only <branch>` (rebase again if main moved), push, then
   `gh run list --limit 1` and wait for CI to pass. A red main is fixed before anything else.
7. Remove the worktree and branch (`git worktree remove`, `git branch -d`) and drop its test databases.
