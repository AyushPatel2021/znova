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
    (r"\bgit\s+add\b.*\s(-A|--all|\.|:/|\*)(\s|$)",
     "stage explicit paths (git add <path>...) and review `git status --short` first; -A/./--all once "
     "committed nested agent worktrees"),
    (r"--no-verify\b|\bgit\s+commit\b.*\s-[a-zA-Z]*n[a-zA-Z]*(\s|$)"
     r"|(?i:\bcore\.hookspath\b(?![\s=]+\.githooks(\s|$)))|\bGIT_CONFIG_(COUNT|KEY_\d+|VALUE_\d+|PARAMETERS)\b",
     "never skip the hooks; fix what the guard or checks report"),
    (r"\bgit\s+push\b.*\s(-[a-zA-Z]*f[a-zA-Z]*|--force|--force-with-lease|--force-if-includes)(\s|$|=)"
     r"|\bgit\s+push\b.*\s\+\S",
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
    # Review 2026-12-19b: two lessons nothing enforced. The stash stack is shared by every worktree and session, so
    # a bare stash or pop can take another session's changes; a checkout or restore of a file drops every
    # uncommitted change in it, fixes included, not only the debug lines meant.
    (r"\bgit\s+stash\b(?!\s+(list|show|apply|create|store)\b)(?!.*\s(-[a-zA-Z]*m|--message)(\s|=|$))",
     "the stash stack is shared across worktrees and sessions: commit work in progress instead, or "
     "`git stash push -u -m <tag>` and apply your entry by its SHA (never pop or drop by number)"),
    # Not caught: `git checkout <file>` without `--`, which reads like a branch name.
    (r"\bgit\s+checkout\b.*\s(--|-[a-zA-Z]*f[a-zA-Z]*|--force)(\s|$)|\bgit\s+checkout\s+\.(\s|$)"
     r"|\bgit\s+restore\b(?!.*\s(--staged|-S)(\s|$))|\bgit\s+restore\b.*\s(--worktree|-W)(\s|$)",
     "this drops every uncommitted change in the file, fixes included: remove tagged debug lines by hand, or "
     "commit work in progress first"),
]

SEGMENTS = re.compile(r"&&|\|\||;|\||\n")
# Quoted text (commit messages, echo arguments) is data, not flags.
QUOTED = re.compile(r"'[^']*'|\"(?:\\.|[^\"\\])*\"")
# A command handed to another shell as one quoted argument is checked as a command of its own.
NESTED = re.compile(r"(?:\b(?:ba|z|da)?sh\s+-[a-z]*c|\beval)\s+(?:'([^']*)'|\"((?:\\.|[^\"\\])*)\")")
# A quoted value of git's -c option is a setting, not data: `git -c "core.hooksPath=/dev/null" commit`.
QUOTED_SETTING = re.compile(r"\bgit\b[^|;&]*\s-c\s*[\"']?\s*core\.hookspath\s*=(?!\s*\.githooks)", re.I)
# git's own options before the subcommand (`git -C dir add -A`, `git -c k=v commit -n`).
GIT_OPTIONS = re.compile(r"\bgit((?:\s+(?:-C|-c)\s*\S+|\s+--(?:git-dir|work-tree|namespace)(?:=|\s+)\S+)+)")
# A segment that only reads core.hooksPath (no value after the key) is fine in every read form: `--get`,
# `--show-origin`, a scope, or the `git config get` subcommand.
READ_SETTING = re.compile(r"git\s+config(?:\s+get)?(?:\s+--(?:show-origin|show-scope|includes|no-includes|local|global"
                          r"|system|worktree|null|name-only|get|get-all|get-regexp))*\s+core\.hookspath", re.I)


# A heredoc's body is data (a commit message given with -F -), like quoted text, unless a shell reads it.
HEREDOC = re.compile(r"<<-?\s*(['\"]?)(\w+)\1([^\n]*)\n(.*?)\n\s*\2[ \t]*(?=\n|$)", re.S)
# A shell or eval reads the heredoc: it is the command before `<<`, or a pipe on the same line leads to one.
SHELL_HEREDOC = re.compile(r"\b(?:ba|z|da)?sh\b[^\n|;&]*$|\beval\b[^\n|;&]*$")
SHELL_PIPE = re.compile(r"\|\s*(?:\S*/)?(?:(?:ba|z|da)?sh|eval|xargs)\b")


def verdict(command: str) -> str | None:
    for doc in HEREDOC.finditer(command):
        line = command[: doc.start()].rsplit("\n", 1)[-1]
        if SHELL_HEREDOC.search(line) or SHELL_PIPE.search(doc[3]):
            reason = verdict(doc[4])
            if reason:
                return reason
    command = HEREDOC.sub("<<''", command)
    # A backslash before a newline continues the command on the next line.
    command = command.replace("\\\n", " ")
    if QUOTED_SETTING.search(command):
        return "never skip the hooks; fix what the guard or checks report"
    for inner in NESTED.finditer(command):
        reason = verdict(inner[1] if inner[1] is not None else inner[2])
        if reason:
            return reason
    for segment in SEGMENTS.split(QUOTED.sub("''", command)):
        segment = segment.strip()
        texts = (segment, GIT_OPTIONS.sub("git", segment))
        # Git's own `-c` settings are not skipped with the read: only `-C dir` and the like.
        if READ_SETTING.fullmatch(texts[1]) and not re.search(r"\s-c", segment):
            continue
        for text in texts:
            for pattern, reason in RULES:
                if re.search(pattern, text):
                    return reason
    return None


def self_test() -> None:
    blocked = ["git add -A", "cd x && git add .", "git add --all", "git commit --no-verify -m x",
               "git commit -n -m x", "git push --force", "git push -f origin main", "npx foo",
               "pnpm dlx foo", "CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow cargo update",
               "git reset --hard HEAD~1", "git clean -fd", "gh pr merge 5", "gh pr merge 5 --squash --admin",
               "git -C . add -A", "git -C /x/y add .", "bash -c 'git add -A'", "sh -c \"git push --force\"",
               "git push origin +main", "git push origin +HEAD:main", "git commit -nm x", "git commit -anm x",
               "git add *", "git -c core.hooksPath=/dev/null commit -m x", "git config core.hooksPath /dev/null",
               "git config --show-origin core.hooksPath /dev/null", "git config --local core.hooksPath x",
               "git config --show-origin core.hooksPath && git add -A",
               "git config --get core.hooksPath --unset", "git config --get core.hooksPath --file /x",
               "git config --get core.hooksPath --add /x", "git config --get core.hooksPath /dev/null",
               "git config --get core.hooksPath$(git add -A)", "git config get core.hooksPath /x",
               "git config --unset core.hooksPath", "git config --add core.hooksPath /x",
               "git -c alias.x=y config --get core.hooksPath",
               "git push -uf origin x", "git -c user.name=x commit -n -m y", "echo ok\ngit add -A",
               "git -c \"core.hooksPath=/dev/null\" commit -m x", "git -c 'core.hooksPath=' commit -m x",
               "git add \\\n  -A", "eval 'git add -A'", "cat <<EOF\nx\nEOF\ngit add -A", "bash <<'EOF'\ngit add -A\nEOF", "sh -s <<EOF\ngit push --force\nEOF",
               "cat <<EOF | bash\ngit add -A\nEOF", "cat <<'X' | /bin/sh\ngit commit -nm y\nX", "GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=core.hooksPath git commit",
               "git stash", "git stash pop", "cd x && git stash", "git stash clear", "git stash push -u",
               "git -C /x/y stash pop", "git checkout -- src/a.rs", "git checkout main -- a.rs", "git checkout .",
               "git restore src/a.rs", "git restore --staged --worktree a.rs", "git restore -W a.rs",
               "bash -c 'git stash pop'", "git stash -u", "git stash --include-untracked", "git stash -k",
               "git stash drop", "git stash drop stash@{1}", "git checkout -f main", "git checkout --force x"]
    allowed = ["git add docs/status.md", "git add ./tools/guard.sh", "git commit -m 'no -n here'",
               "git push", "git commit -m \"fix: -A and --force in text\"", "pnpm install", "cargo build", "git status --short", "echo npxs", "gh pr merge 5 --squash --delete-branch",
               "git -C /x/y log --oneline -3", "git -C . status --short", "git push -u origin feat/x",
               "git commit -m 'core.hooksPath in a message'", "git merge --no-edit origin/main",
               "git push -q origin HEAD", "bash -c 'git status'", "git commit -am 'x'",
               "git config core.hooksPath .githooks", "git push -n origin x",
               "git config --get core.hooksPath", "git commit -m 'about core.hooksPath and --no-verify'",
               "git config --get-all core.hooksPath", "git config --get-regexp core.hooksPath",
               "git config --show-origin core.hooksPath", "git config --local --show-scope core.hooksPath",
               "git config get core.hooksPath", "git -C /tmp/x config --show-origin core.hooksPath",
               "git commit -q -F - <<'EOF'\nci: core.hooksPath and git add -A in the message\nEOF\ngit log -1",
               "git stash list", "git stash show -p stash@{0}", "git stash push -u -m 'wip-tag'",
               "git stash apply 1234abcd", "git checkout -b feat/x", "git checkout main", "git switch -c x",
               "git restore --staged a.rs", "git restore -S a.rs", "git commit -m 'git stash pop in text'",
               "git stash push -um 'tag'", "git stash push -u --message='tag'", "git stash -m 'tag'",
               "git checkout --detach", "git checkout -B x origin/main"]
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
