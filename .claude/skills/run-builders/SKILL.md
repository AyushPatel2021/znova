---
name: run-builders
description: Start or restart a batch of znova builder agents in parallel worktrees from the open GitHub issues and the saved handoffs, so a stop loses nothing.
---

1. Read the open issues (`gh -R AyushPatel2021/znova issue list --label P1 --state open`, then P2; the
   current milestone of `docs/status.md` "Work queue"), `docs/status.md` for the phase and standing rules, and any handoffs in the local private notes
   folder (gitignored). Pick at most three independent issues for this batch, one issue per agent; finish contract changes they depend on FIRST, alone, and commit them.
2. Make sure the dev database is up: `docker compose -f dev/compose.yaml up -d --wait`.
3. Spawn all agents of the batch in ONE message, each with `isolation: "worktree"`, `run_in_background:
   true`, a `name`, and `subagent_type` `rust-builder` or `ts-builder` (or `docs-sync` for mechanical
   work, on Sonnet). Each brief states: the goal, the exact files it owns, the contract it builds against,
   what is already done (from its handoff), the issue it fixes (its PR says "Fixes #n"), and that it reports to
   main.
4. Tell the owner what is running, then wait: never poll.
5. As each agent reports, copy its handoff into the local private notes folder as `<name>.md`, commit and push the research repo
   (the notes folder is its own repository; `git -C notes add <paths> && git -C notes commit -m ... && git -C notes push`), then use the
   `merge-branch` skill.
6. A merged PR closes its issue; an agent stopped mid-way leaves a status comment on its issue. Update
   `docs/status.md` only when the phase or a standing rule changes; finished detail moves to
   `docs/status-history.md`.
