#!/usr/bin/env python3
"""Claude Code PreToolUse hook for Bash: blocks commands that broke things in this repository before.

Reads the hook JSON on stdin. Exit 2 blocks the command and shows the reason to the agent; exit 0 allows it.
    tools/hooks/pre_bash.py --self-test

Text posted on the public repository (issue, pull request and comment bodies and titles through `gh`) is checked
with `tools/guard.sh --text` first (`gh_text_verdict`): an inline body is refused, a body file is checked.
"""

import json
import os
import re
import shlex
import subprocess
import sys
import tempfile
from pathlib import Path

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


def verdict(command: str, cwd: str | None = None) -> str | None:
    for doc in HEREDOC.finditer(command):
        line = command[: doc.start()].rsplit("\n", 1)[-1]
        if SHELL_HEREDOC.search(line) or SHELL_PIPE.search(doc[3]):
            reason = verdict(doc[4])
            if reason:
                return reason
    command = HEREDOC.sub("<<''", command)
    # A backslash before a newline continues the command on the next line.
    command = command.replace("\\\n", " ")
    reason = gh_text_verdict(command, cwd or os.getcwd())
    if reason:
        return reason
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
    gh_text_self_test()
    print("pre_bash self-test passed")


def main() -> int:
    if "--self-test" in sys.argv:
        self_test()
        return 0
    event = json.load(sys.stdin)
    reason = verdict(event.get("tool_input", {}).get("command", ""), event.get("cwd") or None)
    if reason:
        print(f"Blocked by znova policy: {reason}", file=sys.stderr)
        return 2
    return 0


# ── Text posted on the public repository (owner, 2026-12-22; decisions 9 "The work queue is GitHub Issues") ──
# `gh issue|pr create|comment|edit|review|close|merge` and `gh api` may post text on the public repository. An inline
# body is refused (it cannot be checked before it is sent); a body file is checked with `tools/guard.sh --text`
# (the banned list, secret shapes, private paths, email addresses) and refused on a hit, a missing file or stdin
# (`-`); an inline title or merge subject is checked through a temporary file. `gh pr create --fill` takes the
# commit messages, which the commit-msg hook already checked. A `cd <dir>` before the command moves where a
# relative body file is read from.
GUARD = Path(__file__).resolve().parents[1] / "guard.sh"
GH_POSTS = {"create", "comment", "edit", "review", "close", "merge"}
GH_BODY = {"--body", "-b"}
GH_BODY_FILE = {"--body-file", "-F"}
GH_TITLE = {"--title", "-t", "--subject"}
GH_API_FIELDS = {"-f", "--raw-field", "-F", "--field"}
GH_SEPARATORS = {"&&", "||", ";", "|", "&", "(", ")", "\n"}
GH_FIX = "write the text to a file, run tools/guard.sh --text on it, and pass it with --body-file"


def gh_values(args: list[str], names: set[str]) -> list[str]:
    """Every value given to one of `names`, as `--name value` or `--name=value`."""
    found = []
    for i, arg in enumerate(args):
        if arg in names and i + 1 < len(args):
            found.append(args[i + 1])
        for name in names:
            if name.startswith("--") and arg.startswith(name + "="):
                found.append(arg[len(name) + 1:])
    return found


def guard_refuses(path: Path) -> bool:
    """True when `tools/guard.sh --text` finds something or cannot check the file."""
    try:
        run_ = subprocess.run([str(GUARD), "--text", str(path)], capture_output=True, timeout=60, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return True
    return run_.returncode != 0


def text_refused(text: str) -> bool:
    with tempfile.NamedTemporaryFile("w", suffix=".md", delete=False) as handle:
        handle.write(text + "\n")
    try:
        return guard_refuses(Path(handle.name))
    finally:
        os.unlink(handle.name)


def file_reason(value: str, cwd: str) -> str | None:
    if value == "-":
        return f"a body read from stdin cannot be checked: {GH_FIX}"
    path = Path(os.path.expanduser(value))
    path = path if path.is_absolute() else Path(cwd) / path
    if guard_refuses(path):
        return (f"tools/guard.sh --text refuses {value} (or cannot read it): run it to see the lines, fix the text "
                "(the repository is public: no banned words, secrets, private paths or email addresses)")
    return None


def gh_call_verdict(args: list[str], cwd: str) -> str | None:
    if args[:1] == ["api"]:
        for field in gh_values(args, GH_API_FIELDS):
            key, _, value = field.partition("=")
            if key not in ("body", "title"):
                continue
            if value.startswith("@") and args[args.index(field) - 1] in ("-F", "--field"):
                reason = file_reason(value[1:], cwd)
                if reason:
                    return reason
            elif key == "body":
                return f"an inline body field in gh api: {GH_FIX} and pass it as -F body=@file"
            elif text_refused(value):
                return "tools/guard.sh --text refuses the inline title: fix it (the repository is public)"
        return None
    words = [a for a in args if not a.startswith("-")][:2]
    if len(words) < 2 or words[0] not in ("issue", "pr") or words[1] not in GH_POSTS:
        return None
    inline = GH_BODY | ({"--comment", "-c"} if words[1] == "close" else set())
    if gh_values(args, inline):
        return f"an inline body or comment in gh {words[0]} {words[1]}: {GH_FIX}"
    for value in gh_values(args, GH_BODY_FILE):
        reason = file_reason(value, cwd)
        if reason:
            return reason
    for value in gh_values(args, GH_TITLE):
        if text_refused(value):
            return "tools/guard.sh --text refuses the inline title or subject: fix it (the repository is public)"
    return None


def gh_text_verdict(command: str, cwd: str) -> str | None:
    if not re.search(r"\bgh\b", command):
        return None
    try:
        lexer = shlex.shlex(command.replace("\n", " \\n "), posix=True, punctuation_chars=";&|()")
        lexer.whitespace_split = True
        tokens = list(lexer)
    except ValueError:
        return "a gh command that cannot be parsed cannot be checked: write the body to a file and use --body-file"
    calls: list[list[str]] = [[]]
    for token in tokens:
        if token in GH_SEPARATORS or set(token) <= set(";&|()"):
            calls.append([])
        else:
            calls[-1].append(token)
    for call in calls:
        if call[:1] == ["cd"] and len(call) == 2:
            target = Path(os.path.expanduser(call[1]))
            cwd = str(target if target.is_absolute() else Path(cwd) / target)
            continue
        at = next((i for i, word in enumerate(call) if word == "gh" or word.endswith("/gh")), None)
        if at is None:
            continue
        reason = gh_call_verdict(call[at + 1:], cwd)
        if reason:
            return reason
    return None


def gh_text_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        clean, bad = Path(tmp, "clean.md"), Path(tmp, "bad.md")
        clean.write_text("What: a pager for long lines.\n")
        bad.write_text("see /ho" + "me/someone/x\n")
        refused = [
            "gh issue create -R o/r --title x --body 'inline'", "gh issue comment 5 -b hi", "gh pr edit 3 --body=x",
            "gh pr create --title t --body \"what\"", "gh issue close 5 --comment 'done'", "gh pr review 4 -b ok",
            "gh pr merge 5 --squash --subject 'x (#5)' --body 'y'", f"gh issue create --title t --body-file {bad}",
            f"gh pr create -t x -F {bad}", f"gh pr merge 5 --squash --body-file {bad}", "gh issue create -F -",
            f"gh issue comment 5 --body-file {tmp}/missing.md", f"cd {tmp} && gh issue create -t x -F bad.md",
            f"gh api -X PATCH repos/o/r/pulls/1 -F body=@{bad}", "gh api repos/o/r/issues/1/comments -f body=hi",
            "gh api repos/o/r/issues -F body=text", f"echo x && gh issue edit 3 --body-file={bad}",
            f"gh issue create -t \"see /ho\"\"me/x\" -F {clean}",
        ]
        allowed = [
            f"gh issue create -R o/r --title 'a pager' --body-file {clean} --label P2",
            f"cd {tmp} && gh issue comment 5 --body-file clean.md", f"gh pr edit 3 --body-file={clean}",
            f"gh api -X PATCH repos/o/r/pulls/1 -F body=@{clean}", "gh pr create --base main --fill",
            f"gh pr merge 5 --squash --delete-branch --subject 'fix: x (#5)' --body-file {clean}",
            "gh issue list --label P1 --state open", "gh pr view 5 --json body", "gh issue view 7",
            "gh api repos/o/r/pulls/5 -q .body", "gh issue edit 5 --add-label blocked", "gh issue close 5",
            "git commit -m 'gh issue create --body x in a message'", "gh pr merge 5 --squash --delete-branch",
        ]
        for cmd in refused:
            assert verdict(cmd), f"should block: {cmd}"
        for cmd in allowed:
            assert verdict(cmd) is None, f"should allow: {cmd} ({verdict(cmd)})"


if __name__ == "__main__":
    sys.exit(main())
