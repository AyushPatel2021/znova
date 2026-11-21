---
name: merge-branch
description: Land one znova branch on main through a pull request: review, rebase, CI on GitHub (or the self-hosted runner), then squash-merge when green. Use whenever an agent branch is ready.
---

One branch at a time. Nothing merges on a red or pending check. Heavy runs happen in CI, not locally.

1. `git log --oneline main..<branch>`: know what is landing.
2. Bring it up to date: in its worktree `git rebase main`. If several commits conflict on the same docs,
   squash instead: a temporary branch from `main`, `git merge --squash <branch>`, resolve once
   (keep both sides' intent in docs/error-codes.md and the status table), commit with a full message.
3. Fast local checks only (fmt, clippy and tests for the touched crates, guard, check_repo).
4. Push and open the pull request: `git push -u origin <branch>` then
   `gh pr create --base main --head <branch> --title "<conventional title>" --body "<what and why>"`.
5. Spawn the `reviewer` agent on the PR diff (`gh pr diff <n>`), in parallel with CI. Every must-fix goes
   back to the builder; push the fixes to the same branch (CI reruns).
6. Wait without polling by hand: `gh pr checks <n> --watch --fail-fast`. Red means fix and push again.
7. Green and no must-fix: `gh pr merge <n> --squash --delete-branch`, then `git pull --ff-only` on main,
   confirm the push run on main is green (`gh run list --branch main --limit 1`), and record it in
   `docs/status.md`.
8. Remove the worktree (`git worktree remove`, `git branch -D`) and drop its test databases.
