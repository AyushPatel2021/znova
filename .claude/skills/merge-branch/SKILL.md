---
name: merge-branch
description: Land one znova branch on main through a pull request: review, bring up to date (rebase or merge main), CI on GitHub, then squash-merge when green. Use whenever an agent branch is ready.
---

One branch at a time. Nothing merges on a red or pending check. Heavy runs happen in CI, not locally.

1. `git log --oneline main..<branch>`: know what is landing.
2. Bring it up to date (here, and again after review fixes if `main` moved): `git fetch origin`, then
   in its worktree `git rebase origin/main` if the branch was never pushed; once pushed it cannot be
   rebased (force pushes are blocked), so `git merge origin/main` instead; the squash flattens it. If
   several commits conflict on the same docs, squash instead: a temporary branch from `main`,
   `git merge --squash <branch>`, resolve once (keep both sides' intent in docs/error-codes.md and the
   status table), commit with a full message.
3. Fast local checks only (fmt, clippy and tests for the touched crates, guard, check_repo).
4. Push and open the pull request: `git push -u origin <branch>` then
   `gh pr create --base main --head <branch> --title "<conventional title>" --body-file <file>`, the body (what
   and why, `Fixes #<issue>`) written to a file and checked with `tools/guard.sh --text <file>` first; the
   pre_bash hook refuses an inline `--body` and a body file the guard refuses.
5. Spawn the `reviewer` agent on the PR diff (`gh pr diff <n>`), in parallel with CI. Every must-fix goes
   back to the builder; push the fixes to the same branch (CI reruns).
6. Wait without polling by hand: `gh pr checks <n> --watch --fail-fast`. Red means fix and push again.
   "upgrade test (RO2)" (job id `upgrade`) is not a required check yet: find it by that name in the list; when it
   ran, it must be green (never merge while it is red or pending); "skipped" is fine, the change touched none of
   its paths.
   "each member builds alone" (job id `members`) is not a required check yet either: it must be green or
   "skipped" before merging.
   One exception: a PR red only on `cargo-deny` because a new advisory was published (the same advisory
   fails main's daily scan too, and the PR did not touch dependencies) is not the PR's to fix. Leave it
   unmerged, wait for the fix (the crate update) to land on main through its own PR, then
   `git merge origin/main` into the branch and push, so CI reruns green. Never ignore the advisory to get
   green: no `ignore` entry in `deny.toml`, no `--admin` merge.
7. Green and no must-fix: squash-merge with an explicit message, never GitHub's default (it appends
   `Co-authored-by:` lines, which CLAUDE.md forbids):
   `gh pr merge <n> --squash --delete-branch --subject "<conventional title> (#<n>)" --body-file <file>`,
   with no `Co-authored-by` line in the body; never `--admin`. Then `git fetch origin main` and check
   the merge commit: `git log -1 --format=%B origin/main | grep -i co-authored-by` must print nothing.
   Then `git pull --ff-only` on main, confirm the push run on main is green
   (`gh run list --branch main --limit 1`), and record it in `docs/status.md`.
8. Remove the worktree (`git worktree remove`, `git branch -D`) and drop its test databases.
