---
name: run-builders
description: Start or restart a batch of znova builder agents in parallel worktrees from docs/status.md and the saved handoffs, so a stop loses nothing.
---

1. Read `docs/status.md` ("Next") and any handoffs in the local private notes folder (gitignored). Pick at most three
   independent pieces for this batch; finish contract changes they depend on FIRST, alone, and commit them.
2. Make sure the dev database is up: `docker compose -f dev/compose.yaml up -d --wait`.
3. Spawn all agents of the batch in ONE message, each with `isolation: "worktree"`, `run_in_background:
   true`, a `name`, and `subagent_type` `rust-builder` or `ts-builder` (or `docs-sync` for mechanical
   work, on Sonnet). Each brief states: the goal, the exact files it owns, the contract it builds against,
   what is already done (from its handoff), and that it reports to main.
4. Tell the owner what is running, then wait: never poll.
5. As each agent reports, copy its handoff into the local private notes folder as `<name>.md`, commit and push the research repo
   (the notes folder is its own repository; `git -C notes add <paths> && git -C notes commit -m ... && git -C notes push`), then use the
   `merge-branch` skill.
6. Update `docs/status.md` with what landed and what is next.
