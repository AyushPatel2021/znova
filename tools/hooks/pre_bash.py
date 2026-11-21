#!/usr/bin/env python3
"""Claude Code PreToolUse hook for Bash: blocks commands that broke things in this repository before.

Reads the hook JSON on stdin. Exit 2 blocks the command and shows the reason to the agent; exit 0 allows it.
    tools/hooks/pre_bash.py --self-test
"""

import json
import re
import sys

# (pattern, reason). Patterns run on each shell segment, so `cd x && git add -A` is caught too.
RULES = [
    (r"\bgit\s+add\b.*\s(-A|--all|\.|:/)(\s|$)",
     "stage explicit paths (git add <path>...) and review `git status --short` first; -A/./--all once "
     "committed nested agent worktrees"),
    (r"--no-verify\b|\bgit\s+commit\b.*\s-n(\s|$)",
     "never skip the hooks; fix what the guard or checks report"),
    (r"\bgit\s+push\b.*\s(-f|--force|--force-with-lease)(\s|$|=)",
     "no force pushes; add a new commit instead"),
    (r"(^|\s)(npx|pnpm\s+dlx|bunx)\s",
     "no npx / pnpm dlx: add the tool as an exact-pinned devDependency and run it through a script"),
    (r"CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE\s*=\s*allow",
     "bypassing the 7-day cooldown needs the owner's approval and a Security-Bypass: <advisory> line"),
    (r"\bgh\s+pr\s+merge\b(?!.*--squash)",
     "pull requests land only as squash merges, after review and green CI (merge-branch skill)"),
    (r"\bgh\s+pr\s+merge\b.*--admin",
     "never bypass checks with --admin; wait for green CI"),
    (r"\bgit\s+(reset\s+--hard|clean\s+-[a-z]*f)",
     "destructive git operation: ask the owner first"),
]

SEGMENTS = re.compile(r"&&|\|\||;|\|")
# Quoted text (commit messages, echo arguments) is data, not flags.
QUOTED = re.compile(r"'[^']*'|\"(?:\\.|[^\"\\])*\"")


def verdict(command: str) -> str | None:
    for segment in SEGMENTS.split(QUOTED.sub("''", command)):
        for pattern, reason in RULES:
            if re.search(pattern, segment.strip()):
                return reason
    return None


def self_test() -> None:
    blocked = ["git add -A", "cd x && git add .", "git add --all", "git commit --no-verify -m x",
               "git commit -n -m x", "git push --force", "git push -f origin main", "npx foo",
               "pnpm dlx foo", "CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow cargo update",
               "git reset --hard HEAD~1", "git clean -fd", "gh pr merge 5", "gh pr merge 5 --squash --admin"]
    allowed = ["git add docs/status.md", "git add ./tools/guard.sh", "git commit -m 'no -n here'",
               "git push", "git commit -m \"fix: -A and --force in text\"", "pnpm install", "cargo build", "git status --short", "echo npxs", "gh pr merge 5 --squash --delete-branch"]
    for cmd in blocked:
        assert verdict(cmd), f"should block: {cmd}"
    for cmd in allowed:
        assert verdict(cmd) is None, f"should allow: {cmd} ({verdict(cmd)})"
    print("pre_bash self-test passed")


def main() -> int:
    if "--self-test" in sys.argv:
        self_test()
        return 0
    event = json.load(sys.stdin)
    reason = verdict(event.get("tool_input", {}).get("command", ""))
    if reason:
        print(f"Blocked by znova policy: {reason}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
