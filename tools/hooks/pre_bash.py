#!/usr/bin/env python3
"""Claude Code PreToolUse hook for Bash: blocks commands that broke things in this repository before.

Reads the hook JSON on stdin. Exit 2 blocks the command and shows the reason to the agent; exit 0 allows it.
    tools/hooks/pre_bash.py --self-test

Text posted on the public repository (issue, pull request and comment bodies and titles through `gh`) is checked
with `tools/guard.sh --text` first (`gh_text_verdict`): an inline body is refused, a body file is checked.

Lessons as gates (RO6, #348; at the end of this file): a `gh` call that cannot work here (`gh_broken_reason`), a test
run piped into something that stops reading it (`cut_run_reason`, a `sed` or `awk` by `program_stops`) and a Cargo
target directory shared across worktrees (`target_dir_reason`). The shared cargo lock held around more than one
package is refused too (`cargo_lock_reason`).
"""

import json
import os
import re
import shlex
import stat
import subprocess
import sys
import tempfile
from pathlib import Path

# (pattern, reason). Patterns run on each shell segment, so `cd x && git add -A` is caught too.
RULES = [
    (r"\bgit\s+add\b.*\s(-A|--all|\./?|:/|\*)(\s|$)",
     "stage explicit paths (git add <path>...) and review `git status --short` first; -A/./--all once "
     "committed nested agent worktrees"),
    # git accepts a shortened long option: `git am --no-v` and `git commit --no-veri` skip the hooks (#676).
    (r"--no-v(?:e(?:r(?:i(?:f(?:y)?)?)?)?)?\b|\bgit\s+commit\b.*\s-[a-zA-Z]*n[a-zA-Z]*(\s|$)"
     r"|(?i:\bcore\.hookspath\b(?![\s=]+\.githooks(\s|$)))|\bGIT_CONFIG_(COUNT|KEY_\d+|VALUE_\d+|PARAMETERS|GLOBAL|SYSTEM)\b"
     # Another config file can set core.hooksPath too: a moved HOME, an include (#689).
     r"|(?:^|\s)(?:XDG_CONFIG_)?HOME=\S*\s+(?:\S+=\S*\s+)*(?:(?:command|env|exec|nice|nohup|time)\b[^;&|]*?\s)?git\b"
     r"|\bexport\s+(?:XDG_CONFIG_)?HOME="
     r"|(?i:\binclude(?:if\.[^\s=]+)?\.path\b)",
     "never skip the hooks; fix what the guard or checks report"),
    (r"\bgit\s+push\b.*\s(-[a-zA-Z]*f[a-zA-Z]*|--force|--force-with-lease|--force-if-includes)(\s|$|=)"
     r"|\bgit\s+push\b.*\s\+\S"
     # A mirror push or a deleting one (`--delete`, `-d`, a `:ref` refspec) removes remote branches (#689).
     r"|\bgit\s+push\b.*\s(--mirror|--delete|--prune|-[a-zA-Z]*d[a-zA-Z]*)(\s|$|=)|\bgit\s+push\b.*\s:\S",
     "no force, mirror or deleting pushes; add a new commit instead"),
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
# Quoted text (commit messages, echo arguments) and comments are data, not flags: `quote_spans` finds them.
# A quoted word that is a whole option is still the option (`git commit "--no-verify"`), unlike quoted text; an
# option's value stays data. `$'...'` and `$"..."` are quotes too.
# A quoted refspec is still a refspec: `git push origin ':x'` deletes x, `'+x'` forces it (#689).
QUOTED_REFSPEC = re.compile(r"(?<![^\s;&|(])\$?([\"'])([:+][^\s\"']*)\1(?![^\s;&|)])")
QUOTED_OPTION = re.compile(r"(?<![^\s;&|(])\$?([\"'])(-{1,2}[\w-]+)(=(?:(?!\1).)*)?\1(?![^\s;&|)])")
# A quoted `.`, `./` or `*` is still that pathspec: `git add "."` stages everything, as `git add .` does (rv899).
QUOTED_PATHSPEC = re.compile(r"(?<![^\s;&|(])\$?([\"'])(\./?|\*)\1(?![^\s;&|)])")
# An alias runs its command under another name, so its value is judged as that command: `git config alias.x '...'` or
# `git -c alias.x=...`.
ALIAS = re.compile(r"\bgit\b[^\n|;&\"']*?(?:\sconfig\b[^\n|;&\"']*?\s|\s-c\s*)"
                   r"(?:\"alias\.[\w.-]+=((?:\\.|[^\"\\])*)\"|'alias\.[\w.-]+=([^']*)'"
                   r"|alias\.[\w.-]+(?:=|\s+)(?:\"((?:\\.|[^\"\\])*)\"|'([^']*)'|(\S+)))")
# A command handed to another shell as one quoted argument is checked as a command of its own.
NESTED = re.compile(r"(?:\b(?:ba|z|da)?sh\s+-[a-z]*c|\beval)\s+(?:'([^']*)'|\"((?:\\.|[^\"\\])*)\")")
# A quoted value of git's -c option is a setting, not data: `git -c "core.hooksPath=/dev/null" commit`.
QUOTED_SETTING = re.compile(r"\bgit\b[^|;&]*\s-c\s*[\"']?\s*core\.hookspath\s*=(?!\s*\.githooks)", re.I)
# git's own options before the subcommand (`git -C dir add -A`, `git -c k=v commit -n`).
GIT_OPTIONS = re.compile(r"\bgit((?:\s+(?:-C|-c)\s*\S+|\s+--(?:git-dir|work-tree|namespace)(?:=|\s+)\S+)+)")
# A segment that only reads core.hooksPath (no value after the key) is fine in every read form: `--get`,
# `--show-origin`, a scope, or the `git config get` subcommand.
READ_SETTING = re.compile(r"git\s+config(?:\s+get)?(?:\s+--(?:show-origin|show-scope|includes|no-includes|local|global"
                          r"|system|worktree|null|name-only|get|get-all|get-regexp))*\s+"
                          r"(?:core\.hookspath|include(?:if\.[^\s=]+)?\.path)", re.I)


# A heredoc's body is data (a commit message given with -F -), like quoted text, unless a shell reads it.
HEREDOC = re.compile(r"<<-?\s*(['\"]?)(\w+)\1([^\n]*)\n(.*?)\n\s*\2[ \t]*(?=\n|$)", re.S)
# A shell or eval reads the heredoc: it is the command before `<<`, or a pipe on the same line leads to one.
# The shell is a whole word, maybe path-prefixed (`bash`, `/bin/sh`), never a file name ending in `.sh`.
SHELL_HEREDOC = re.compile(r"(?:^|[\s;&|(])(?:\S*/)?(?:ba|z|da)?sh(?=\s|$)[^\n|;&]*$|\beval\b[^\n|;&]*$")
SHELL_PIPE = re.compile(r"\|\s*(?:\S*/)?(?:(?:ba|z|da)?sh|eval|xargs)\b")


def verdict(command: str, cwd: str | None = None) -> str | None:
    for doc in HEREDOC.finditer(command):
        line = command[: doc.start()].rsplit("\n", 1)[-1]
        if SHELL_HEREDOC.search(line) or SHELL_PIPE.search(doc[3]):
            reason = verdict(doc[4], cwd) or heredoc_lock_reason(line, doc[4], cwd)
            if reason:
                return reason
    # Command substitutions, judged before any quoted text is blanked. A quoted delimiter's heredoc body is data.
    live = HEREDOC.sub(lambda d: "<<''" + d[3] if d[1] else d[0], command).replace("\\\n", " ")
    # The rest of a heredoc's first line is command text: it stays.
    command = HEREDOC.sub(lambda d: "<<''" + d[3], command)
    # A backslash before a newline continues the command on the next line.
    command = command.replace("\\\n", " ")
    reason = gh_text_verdict(command, cwd or os.getcwd())
    if reason:
        return reason
    tail = substitution_tail(live)
    if tail is not None:
        reason = tail_reason(tail, cwd)
        if reason:
            return reason
    # A `git` inside quoted text is data (a message naming an alias).
    quoted = [(start, end) for start, end, _ in quote_spans(command)]
    for alias in ALIAS.finditer(command):
        if any(a < alias.start() < b for a, b in quoted):
            continue
        reason = alias_reason(alias, cwd)
        if reason:
            return reason
    if QUOTED_SETTING.search(command):
        return "never skip the hooks; fix what the guard or checks report"
    for inner in NESTED.finditer(command):
        reason = verdict(inner[1] if inner[1] is not None else inner[2], cwd)
        if reason:
            return reason
    reason = target_dir_reason(command, cwd) or cargo_lock_reason(command, cwd)
    if reason:
        return reason
    command = QUOTED_REFSPEC.sub(lambda q: q[2], command)
    command = QUOTED_OPTION.sub(lambda q: q[2] + ("=''" if q[3] else ""), command)
    command = QUOTED_PATHSPEC.sub(lambda q: q[2], command)
    blanked = blank_quoted(command)
    kept: list[str] = []
    return cut_run_reason(blank_quoted(command, kept), kept) or segment_reason(blanked)


def segment_reason(text: str) -> str | None:
    """The first rule a segment of `text` breaks; `text` holds no quoted data any more."""
    # A bracket of a subshell or a process substitution ends a word: `(git push --force)`.
    for segment in SEGMENTS.split(re.sub(r"[()]", " ", text)):
        segment = segment.strip()
        texts = (segment, GIT_OPTIONS.sub("git", segment))
        # Git's own `-c` settings are not skipped with the read: only `-C dir` and the like.
        if READ_SETTING.fullmatch(texts[1]) and not re.search(r"\s-c", segment):
            continue
        for text_ in texts:
            for pattern, reason in RULES:
                if re.search(pattern, text_):
                    return reason
    return None


def alias_reason(alias: re.Match[str], cwd: str | None) -> str | None:
    value = next((group for group in alias.groups() if group), "")
    # `!` makes the value a shell command; anything else is git's own arguments.
    reason = verdict(value[1:] if value.startswith("!") else f"git {value}", cwd)
    return f"an alias of a refused command: {reason}" if reason else None


def self_test() -> None:
    blocked = ["git add -A", "cd x && git add .", "git add --all", "git commit --no-verify -m x",
               # A quoted pathspec is still the pathspec (rv899).
               'git add "."', "git add '.'", "cd x && git add \"*\"", "git add -- '.'",
               "git add ./", 'git add "./"', "git add './' && ls",
               "git commit -n -m x", "git push --force",
               "git am --no-v x.patch", 'git commit "--no-verify" -m x', 'git commit "--no-verif"',
               "git commit '-n' -m x", 'git push "--force" origin x', "git config alias.cc 'commit --no-verify'",
               'git config --global alias.cc "commit --no-veri"', "git -c alias.cc='commit --no-verify' cc",
               'git -c "alias.cc=commit --no-v" cc', "git config alias.ci 'commit -n'", "git -c alias.ci='commit -n' ci",
               "git config alias.a 'add -A'", "git config alias.x '!git push --force'",
               'bash -c "git commit --no-verify"', "sh -c 'git commit -n'", 'eval "git commit --no-v"',
               "echo $(git commit -n -m x)", 'echo "$(git commit -n -m x)"', 'echo "a `git add -A` b"',
               'x="$(echo $(git push --force))"', 'echo "$(git commit --no-veri)"',
               'echo "$(git -c alias.ci=\'commit -n\' ci)"', 'x="$(git commit --no-verify -m x)"',
               'x="$(git push --force)"', 'x="$(git add -A)"', 'x="$(git reset --hard)"', 'echo "`git push --force`"',
               'x="$(git config alias.cc \'commit --no-verify\')"', 'echo ok # don\'t\nx="$(git push --force)"',
               'x="$(git commit -m \')\' -n)"', "cat <<EOF\n$(git push --force)\nEOF",
               "cat <<EOF\nit's `git push --force`\nEOF", "cat > f <<EOF\n$(git commit -n -m x)\nEOF",
               'x="$(echo \')\'; git push --force)"', 'x="$(echo \\"(\\"; git add -A)"',
               'x="$(case a in a) git push --force;; esac)"', "cat <<EOF && git push --force\nx\nEOF", "cat > f <<EOF\n`git add -A`\nEOF",
               "git commit $'--no-verify' -m x", 'git commit $"--no-verify" -m x', "git commit $'-n' -m x",
               "git push $'--force'", "git add $'-A'", "(git push --force)", "(git add -A)",
               "diff <(git push --force) x", "tee >(git add -A)",
               "git push --mirror", "git push origin :x", "git push origin --delete x", "git push -d origin x",
               "GIT_CONFIG_GLOBAL=f git commit -m x", "GIT_CONFIG_SYSTEM=f git commit -m x", "HOME=/tmp git commit -m x",
               "XDG_CONFIG_HOME=/tmp git commit -m x", "HOME=/tmp A=b git push", "export HOME=/tmp; git commit -m x",
               "git config --global include.path f", "git -c include.path=f commit -m x",
               "git config --global includeIf.gitdir:/x/.path f", "git push --prune origin", "git push --all --prune",
               "git push origin ':x'", 'git push origin ":x"', "git push origin '+main'",
               "HOME=x command git commit -m y", "XDG_CONFIG_HOME=/x env git commit -m y", "HOME=x nice -n 5 git commit",
               "echo it\\'s; git push --force; echo \\'", "echo $'\\''; git push --force; echo ''",
               "echo $'\\''; x=$(git push --force); echo ''", "echo it\\'s; x=$(git add -A); echo \\'",
               "echo \\\"; git add -A; echo \\\"", "echo ${x:- #}; git push --force", "(true)# it's\ngit push --force",
               "(true)#'\ngit add -A", "echo 'unclosed\ngit push --force", "(true)# it's\ngit push --force\necho 'x'",
               "(true)#'\ngit add -A\necho 'x'", "case a in a)# it's\ngit push --force;; esac; echo 'y'",
               "cat <(true)#; git push --force", "echo $((1))#; git push --force", "a=(x)#y; git push --force",
               "a+=(x)#; git add -A", "cat <(echo ${x:-)})#; git push --force",
                "git commit --no-ve -m x", "git commit --no-ver -m x",
               "git commit --no-veri -m x", "git push --no-verif origin x", "git -C . merge --no-verify side", "git push -f origin main", "npx foo",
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
               "git commit -m '.'", 'echo "*"', "git add './tools/guard.sh'", "git add 'a b.md'",
               "git add ./tools", "git add ./.github/workflows/ci.yml", "git add '.github'",
               "git commit --no-verbose -m x", "git commit -m 'about --no-veri'",
               "git config alias.st 'status --no-verbose'", 'git commit "--message=a -n b"',
               "git commit -m 'git config alias.cc --no-verify'",
               "cat <<'EOF'\n$(git push --force)\nEOF", 'echo "\\$(git add -A)"', 'x="$(git config --get core.hooksPath)"',
               'git commit -m "$(cat <<\'EOF\'\nci: never --no-verify, it\'s `git add -A` (and a) case\nEOF\n)"',
               "cat <<EOF\nbuilt on $(date)\nEOF",
               "git commit -m 'about git config alias.cc --no-verify'", 'git commit -m "built on $(date)"',

               "git config alias.st 'status -s'", "git config alias.co checkout", "git -c alias.lg='log --oneline' lg",
               "echo '$(git add -A)'", 'git commit -m "mentions \\`git add -A\\` only"',
               'git commit -m "$(cat <<\'EOF\'\nci: about git add -A\nEOF\n)"',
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
               "git checkout --detach", "git checkout -B x origin/main",
               "git commit -m 'it'\\''s fine, not --no-verify'", "git status # it's not git add -A",
               "echo $'a\\'b -n' && git status", "echo \\$'x' && git status",
               "(cd x && git status) # it's git add -A", "a=(x y) && git status # it's -n",
               "git push --dry-run origin x", "git push origin HEAD:refs/heads/x", "echo $HOME", "cd $HOME && git status",
               "git commit -m 'about include.path and HOME=/tmp git'", "git config --get include.path",
               "git config --show-origin includeIf.gitdir:/x/.path", "git push origin 'feat/x'"]
    for cmd in blocked:
        assert verdict(cmd), f"should block: {cmd}"
    for cmd in allowed:
        assert verdict(cmd) is None, f"should allow: {cmd} ({verdict(cmd)})"
    gh_text_self_test()
    broken_gh_self_test()
    cut_run_self_test()
    target_dir_self_test()
    cargo_lock_self_test()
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
# Catches an agent's honest slip, not a hostile shell. `gh issue|pr create|comment|edit|review|close|merge`, `gh
# release create|edit` and `gh api` post text on the public repository:
# - an inline body (`--body`, `-b`, a close's `--comment`, release `--notes`, `-n`) is refused;
# - a body file (`--body-file`, `-F`, release `--notes-file`, `gh api --input`, a `gh api` field `key=@file`) must be
#   a regular file that `tools/guard.sh --text` passes: stdin, `/dev/stdin`, `/dev/fd/*` and FIFOs are refused;
# - an inline title, merge subject and every inline `gh api` field value is checked through a temporary file;
# - a relative file path is refused when the command changes directory (`cd`, `pushd`, `popd`, a subshell);
# - a posting `gh` run through `xargs` is refused (its arguments come from stdin).
# Flags are read as `--flag value`, `--flag=value`, `-f value`, `-fvalue` and `-f=value`. Commands handed to
# `bash -c`, `sh -c` or `eval` are checked through `verdict`'s own unwrapping. Limits (decisions 9): the file is
# read when the hook runs, so a write later in the same command is not seen; other `gh` commands (gist, repo edit,
# label, discussion) and programs that call the GitHub API themselves are not covered.
GUARD = Path(__file__).resolve().parents[1] / "guard.sh"
GH_POSTS = {"create", "comment", "edit", "review", "close", "merge"}
# gh flags whose value is a separate word, so the value is never read as a subcommand (`gh -R o/r pr merge`).
GH_VALUE_FLAGS = {"-R", "--repo", "--hostname"}
GH_FIX = "write the text to a file, run tools/guard.sh --text on it, and pass the file (--body-file)"
GH_CHANGES_DIR = re.compile(r"(?:^|[\s;&|(])(?:cd|pushd|popd)(?:\s|$)|\$\(|`|(?:^|[\s;&|])\(")


def gh_flags(args: list[str], long_names: set[str], short_names: set[str]) -> list[tuple[str, str | None]]:
    """Each (flag, value) of the named flags in every form; a flag with no value left gives None."""
    found: list[tuple[str, str | None]] = []
    i = 0
    while i < len(args):
        arg = args[i]
        name = next((n for n in long_names | short_names if arg == n), None)
        if name is not None:
            found.append((name, args[i + 1] if i + 1 < len(args) else None))
            i += 2
            continue
        name = next((n for n in long_names if arg.startswith(n + "=")), None)
        if name is not None:
            found.append((name, arg[len(name) + 1:]))
        elif not arg.startswith("--"):
            name = next((n for n in short_names if len(arg) > 2 and arg.startswith(n)), None)
            if name is not None:
                value = arg[2:]
                found.append((name, value[1:] if value.startswith("=") else value))
        i += 1
    return found


def guard_refuses(path: Path) -> bool:
    """True when `tools/guard.sh --text` finds something or cannot check the file."""
    try:
        run_ = subprocess.run([str(GUARD), "--text", str(path)], capture_output=True, timeout=60, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return True
    return run_.returncode != 0


def text_reason(text: str | None, what: str) -> str | None:
    if text is None:
        return f"{what} has no value"
    with tempfile.NamedTemporaryFile("w", suffix=".md", delete=False) as handle:
        handle.write(text + "\n")
    try:
        if guard_refuses(Path(handle.name)):
            return f"tools/guard.sh --text refuses {what}: fix it (the repository is public)"
        return None
    finally:
        os.unlink(handle.name)


def file_reason(value: str | None, cwd: str, moves: bool) -> str | None:
    if value is None:
        return f"a body file flag has no value: {GH_FIX}"
    if value == "-":
        return f"a body read from stdin cannot be checked: {GH_FIX}"
    path = Path(os.path.expanduser(value))
    if not path.is_absolute():
        if moves:
            return f"{value}: use an absolute path (the command changes directory, so a relative path is not checked)"
        path = Path(cwd) / path
    try:
        mode = os.stat(path).st_mode
    except OSError:
        return f"{value} cannot be read, so it cannot be checked"
    if not stat.S_ISREG(mode):
        return f"{value} is not a regular file (stdin, a pipe or a device cannot be checked): {GH_FIX}"
    if guard_refuses(path):
        return (f"tools/guard.sh --text refuses {value}: run it to see the lines, fix the text (the repository is "
                "public: no banned words, secrets, private paths or email addresses)")
    return None


def gh_api_reason(args: list[str], cwd: str, moves: bool) -> str | None:
    for name, value in gh_flags(args, {"--field", "--raw-field"}, {"-F", "-f"}):
        if value is None:
            return f"gh api {name} has no value"
        _, _, data = value.partition("=")
        if name in ("-F", "--field") and data.startswith("@"):
            reason = file_reason(data[1:], cwd, moves)
        else:
            reason = text_reason(data, f"the gh api field {value.partition('=')[0]!r}")
        if reason:
            return reason
    for _, value in gh_flags(args, {"--input"}, set()):
        reason = file_reason(value, cwd, moves)
        if reason:
            return reason
    return None


def gh_words(args: list[str]) -> list[str]:
    """The positional words of a gh call (`issue`, `comment`, ...), skipping every flag and the value of a repository
    flag wherever it stands: `gh -R o/r pr merge`, `gh --repo=o/r issue comment`, `gh pr -Ro/r edit`."""
    words = []
    i = 0
    while i < len(args):
        arg = args[i]
        if arg in GH_VALUE_FLAGS:
            i += 2
            continue
        if not arg.startswith("-"):
            words.append(arg)
        i += 1
    return words


def gh_call_reason(args: list[str], cwd: str, moves: bool) -> str | None:
    words = gh_words(args)[:2]
    reason = gh_broken_reason(args, words)
    if reason:
        return reason
    if words[:1] == ["api"]:
        return gh_api_reason(args, cwd, moves)
    if len(words) < 2:
        return None
    if words[0] == "release" and words[1] in ("create", "edit"):
        inline, files, titles = ({"--notes"}, {"-n"}), ({"--notes-file"}, {"-F"}), ({"--title"}, {"-t"})
    elif words[0] in ("issue", "pr") and words[1] in GH_POSTS:
        comment = ({"--comment"}, {"-c"}) if words[1] == "close" else (set(), set())
        inline = ({"--body"} | comment[0], {"-b"} | comment[1])
        files, titles = ({"--body-file"}, {"-F"}), ({"--title", "--subject"}, {"-t"})
    else:
        return None
    if gh_flags(args, *inline):
        return f"an inline body in gh {words[0]} {words[1]}: {GH_FIX}"
    for _, value in gh_flags(args, *files):
        reason = file_reason(value, cwd, moves)
        if reason:
            return reason
    for name, value in gh_flags(args, *titles):
        reason = text_reason(value, f"the {name} value")
        if reason:
            return reason
    return None


def gh_text_verdict(command: str, cwd: str) -> str | None:
    if not re.search(r"\bgh\b", command):
        return None
    try:
        lexer = shlex.shlex(command.replace("\n", " ; "), posix=True, punctuation_chars=";&|()")
        lexer.whitespace_split = True
        tokens = list(lexer)
    except ValueError:
        return "a gh command that cannot be parsed cannot be checked: write the body to a file and use --body-file"
    moves = bool(GH_CHANGES_DIR.search(command))
    calls: list[list[str]] = [[]]
    for token in tokens:
        if set(token) <= set(";&|()"):
            calls.append([])
        else:
            calls[-1].append(token)
    for call in calls:
        at = next((i for i, word in enumerate(call) if word == "gh" or word.endswith("/gh")), None)
        if at is None:
            continue
        reason = gh_call_reason(call[at + 1:], cwd, moves)
        if reason:
            return reason
        if "xargs" in call[:at] and gh_call_reason(call[at + 1:] + ["--body", "x"], cwd, moves):
            return "a gh command that posts text, run through xargs, cannot be checked: run it directly"
    return None


def gh_text_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        clean, bad, fifo = Path(tmp, "clean.md"), Path(tmp, "bad.md"), Path(tmp, "fifo")
        clean.write_text("What: a pager for long lines.\n")
        bad.write_text("see /ho" + "me/someone/x\n")
        os.mkfifo(fifo)
        badword = "/ho" + "me/x"
        refused = [
            # inline bodies, in every flag form (3)
            "gh issue create -R o/r --title x --body 'inline'", "gh issue comment 5 -b hi", "gh pr edit 3 --body=x",
            "gh issue comment 5 -bhi", "gh issue comment 5 -b=hi", "gh issue close 5 --comment 'done'",
            "gh issue close 5 -cdone", "gh pr review 4 -b ok", "gh pr merge 5 --squash --subject 'x (#5)' --body 'y'",
            "gh release create v1 --notes 'x'", "gh release edit v1 -nx", "gh issue create -t x --body",
            # body files the guard refuses, in every flag form (3)
            f"gh issue create --title t --body-file {bad}", f"gh pr create -t x -F {bad}", f"gh pr create -F{bad}",
            f"gh pr create -F={bad}", f"gh issue edit 3 --body-file={bad}", f"gh pr merge 5 --squash --body-file {bad}",
            f"gh release create v1 --notes-file {bad}", f"gh issue comment 5 --body-file {tmp}/missing.md",
            # titles and subjects, in every flag form (3)
            f"gh issue create -t '{badword}' -F {clean}", f"gh issue create -t'{badword}' -F {clean}",
            f"gh pr merge 5 --squash --subject='{badword}' --body-file {clean}",
            # gh api fields, any key, every form (1, 2)
            f"gh api -X PATCH repos/o/r/pulls/1 -F body=@{bad}", f"gh api repos/o/r/pulls/1 --field=body=@{bad}",
            f"gh api repos/o/r/pulls/1 -F=body=@{bad}", f"gh api repos/o/r/pulls/1 -Fbody=@{bad}",
            f"gh api repos/o/r/issues -F title=ok -F body=@{bad}", f"gh api repos/o/r/issues -F body=@{clean} -F body=@{bad}",
            f"gh api repos/o/r/issues/1/comments -f body='{badword}'", f"gh api repos/o/r/x -f message='{badword}'",
            f"gh api graphql -f query='mutation {{ x(body: \"{badword}\") }}'", f"gh api repos/o/r/x -F description=@{bad}",
            f"gh api repos/o/r/issues --input {bad}", "gh api repos/o/r/issues --input -", "gh api repos/o/r/x -F",
            # not a regular file (4)
            "gh issue create -t x -F -", "gh issue create -t x -F /dev/stdin", "gh issue create -t x -F /dev/fd/0",
            f"gh issue create -t x -F {fifo}", f"gh api repos/o/r/issues -F body=@/dev/stdin",
            # wrappers (5)
            f"bash -c 'gh issue create -t x -F {bad}'", "sh -c \"gh issue comment 5 --body hi\"",
            "eval 'gh pr edit 3 -b x'", f"env GH_REPO=o/r gh issue create -t x -F {bad}",
            "printf 'x' | xargs gh issue comment 5 -F", f"cat list | xargs -n1 gh issue comment --body-file {clean}",
            "bash -c 'gh issue create -t \"x'",
            # relative paths after a change of directory (6)
            f"cd {tmp} && gh issue create -t x -F clean.md", f"pushd {tmp} && gh pr create -t x --body-file clean.md",
            f"(cd {tmp}; gh issue comment 5 -F clean.md)", f"cd {tmp} && gh api repos/o/r/x -F body=@clean.md",
        ]
        allowed = [
            f"gh issue create -R o/r --title 'a pager' --body-file {clean} --label P2",
            f"gh pr create -F{clean} -t x", f"gh pr create -F={clean} -tx", f"gh issue comment 5 -F {clean}",
            f"gh api -X PATCH repos/o/r/pulls/1 -F body=@{clean}", f"gh api repos/o/r/pulls/1 --field=body=@{clean}",
            f"gh api repos/o/r/issues -F title=ok -F body=@{clean} -f state=open", f"gh api repos/o/r/x --input {clean}",
            "gh api graphql -f query='query { viewer { login } }'", "gh api repos/o/r/pulls/5 -q .body",
            "gh pr create --base main --fill", f"gh release create v1 --notes-file {clean} --title v1",
            f"gh pr merge 5 --squash --delete-branch --subject 'fix: x (#5)' --body-file {clean}",
            "gh issue list --label P1 --state open", "gh pr view 5 --json body", "gh issue view 7 --json title,body",
            "gh issue edit 5 --add-label blocked", "gh issue close 5", "gh pr merge 5 --squash --delete-branch",
            "git commit -m 'gh issue create --body x in a message'", f"bash -c 'gh issue create -t x -F {clean}'",
            f"env GH_REPO=o/r gh issue comment 5 --body-file {clean}", "gh issue list | xargs echo",
            f"cd {tmp} && gh issue create -t x -F {clean}", f"(cd {tmp}; gh issue comment 5 -F {clean})",
        ]
        refused += [cmd.replace("gh ", "gh -R o/r ", 1) for cmd in refused if cmd.startswith("gh ")]
        refused += [
            "gh -R o/r issue comment 5 -b x", "gh -R o/r api repos/o/r/issues -f body='" + badword + "'",
            f"gh --repo o/r pr edit 3 -F {bad}", f"gh --repo=o/r pr edit 3 -F {bad}", f"gh -Ro/r pr edit 3 -F {bad}",
            f"gh -R AyushPatel2021/znova pr merge 9 --squash --subject \"x (#9)\" --body-file {bad}",
            f"gh pr -R o/r edit 3 --body-file {bad}", "gh -R o/r issue close 5 --comment done",
        ]
        allowed += [
            f"gh -R AyushPatel2021/znova pr merge 9 --squash --subject \"x (#9)\" --body-file {clean}",
            "gh -R o/r pr list", "gh -R o/r pr checks 9", "gh -R o/r pr view 9 --json body", "gh -R o/r issue list",
            f"gh --repo o/r issue comment 5 --body-file {clean}",
        ]
        cwd = os.getcwd()
        try:
            os.chdir(tmp)
            assert verdict("gh issue comment 5 -F clean.md") is None, "a relative file without a cd is read from cwd"
            assert verdict("gh issue comment 5 -F bad.md"), "a relative file without a cd is checked"
        finally:
            os.chdir(cwd)
        for cmd in refused:
            assert verdict(cmd), f"should block: {cmd}"
        for cmd in allowed:
            assert verdict(cmd) is None, f"should allow: {cmd} ({verdict(cmd)})"



# ── Command substitutions | #676 ──
# Where a substitution ends is not worked out: quotes, `case` patterns and heredocs inside it made every attempt at
# matching parentheses miss a command. From the first `$(` or backtick the shell would run, the whole rest of the
# command is judged with no text blanked. This over-approximates on purpose: a double-quoted message holding `$(` or
# a backtick, followed later by a refused phrase, is refused too (single-quote it or use a `<<'EOF'` heredoc). This
# hook is not a shell parser and CI is the backstop. Not covered, as contrived: a command fed to `xargs` from a
# here-string.
def substitution_tail(command: str) -> str | None:
    """`command` from its first live `$(` or backtick on: one outside single quotes and comments with no backslash
    before it, or one in a heredoc body left in `command` (an unquoted delimiter's, where quotes are literal)."""
    starts = []
    for doc in HEREDOC.finditer(command):
        live = re.search(r"(?<!\\)(?:\\\\)*(\$\(|`)", doc[4])
        if live and not doc[1]:
            starts.append(doc.start(4) + live.start(1))
    # The bodies are blanked, length kept, so an apostrophe in one opens no quote.
    scan = HEREDOC.sub(lambda d: d[0][:d.start(4) - d.start()] + " " * len(d[4]) + d[0][d.end(4) - d.start():], command)
    # Single-quoted, `$'...'` and comment text runs nothing; a double-quoted string still runs its substitutions.
    dead = [(start, end) for start, end, kind in quote_spans(scan) if kind != '"']
    for live in re.finditer(r"(?<!\\)(?:\\\\)*(\$\(|`)", scan):
        if not any(start <= live.start(1) < end for start, end in dead):
            starts.append(live.start(1))
            break
    return command[min(starts):] if starts else None


def tail_reason(tail: str, cwd: str | None) -> str | None:
    for alias in ALIAS.finditer(tail):
        reason = alias_reason(alias, cwd)
        if reason:
            return reason
    if QUOTED_SETTING.search(tail):
        return "never skip the hooks; fix what the guard or checks report"
    # Quotes and brackets become spaces, so a flag at a substitution's end or in quotes is still a flag.
    text = re.sub(r"""[$()`"'{}]""", " ", tail)
    # A `sed` or `awk` program keeps its quotes as a marker, so `"$(cargo test | awk 'NR>1{exit}')"` is read whole.
    kept: list[str] = []
    marked = re.sub(r"""[$()`"{}]""", " ", blank_quoted(tail, kept))
    return (cut_run_reason(text) or cut_run_reason(marked, kept) or segment_reason(text)
            or cargo_lock_reason(text, cwd))


def quote_spans(text: str) -> list[tuple[int, int, str]]:
    """The spans of `text` that are data as the shell reads it, with their kind: `'...'`, `"..."` and `$'...'` (the
    last two read backslash escapes, so `\\'` inside `$'...'` does not close it), and `#` comments to the line's end.
    A backslash outside quotes escapes the next character, so `\\'` opens nothing. An unclosed quote is no data: the
    shell refuses such a command anyway, and judging the rest as command text means no misread comment or quote can
    hide a later line. A `#` inside `${...}` starts no comment; a `#` right after the `)` of a subshell, a group or a
    `case` pattern starts one, but not after the `)` of a `$(...)`, `<(...)` or `>(...)`, where it continues the word."""
    spans: list[tuple[int, int, str]] = []
    i, escaped, braces = 0, -1, 0
    parens: list[bool] = []  # True for a substitution's `(`, False for a subshell's or group's
    comment_after = -1  # the index after a `)` that ends a subshell, group or case pattern
    while i < len(text):
        char = text[i]
        if char == "\\":
            escaped = i + 1
            i += 2
        elif text.startswith("${", i):
            braces += 1
            i += 2
        elif char == "}" and braces:
            braces -= 1
            i += 1
        elif char == "(" and not braces:
            # After `$`, `<`, `>` or `=` (an array) the parenthesis belongs to a word.
            parens.append(i > 0 and text[i - 1] in "$<>=" and escaped != i - 1)
            i += 1
        elif char == ")" and not braces:
            if not (parens and parens.pop()):
                comment_after = i + 1
            i += 1
        elif char in "'\"":
            ansi = char == "'" and i > 0 and text[i - 1] == "$" and escaped != i - 1
            reads_escapes = char == '"' or ansi
            j = i + 1
            while j < len(text) and text[j] != char:
                j += 2 if reads_escapes and text[j] == "\\" else 1
            if j >= len(text):
                i += 1
                continue
            spans.append((i - 1 if ansi else i, j + 1, "$" if ansi else char))
            i = j + 1
        elif char == "#" and not braces and (i == 0 or text[i - 1] in " \t\n;&|(" or i == comment_after):
            end = text.find("\n", i)
            end = len(text) if end < 0 else end
            spans.append((i, end, "#"))
            i = end
        else:
            i += 1
    return spans


def blank_quoted(text: str, kept: list[str] | None = None) -> str:
    """`text` with every quoted span and comment replaced by `''`; with `kept`, a quoted span becomes a marker
    (QUOTE_MARK) and its text, quotes off, goes in `kept`, so a program given to `sed` or `awk` can be read back."""
    parts, at = [], 0
    for start, end, kind in quote_spans(text):
        mark = "''"
        if kept is not None and kind != "#":
            mark = f"'\x01{len(kept)}\x01'"
            kept.append(text[start + (2 if kind == "$" else 1):end - 1])
        parts += [text[at:start], mark]
        at = end
    return "".join(parts) + text[at:]


# ── Lessons as gates (RO6, #348; decisions 9 "Lessons a script could catch") ──

# `gh` commands that cannot work here: `gh pr edit` and `gh issue view` without `--json` fail on the Projects classic
# GraphQL field, and `gh api` takes no `-R` (the repository goes in the endpoint path). Each made a loop or a monitor
# spin on an error it hid. Read from the parsed call, so a message that names one is data.
def gh_broken_reason(args: list[str], words: list[str]) -> str | None:
    if words[:1] == ["api"] and any(a in ("-R", "--repo") or a.startswith(("--repo=", "-R")) for a in args):
        return "gh api takes no -R or --repo: put the repository in the endpoint path (repos/<owner>/<repo>/...)"
    if words == ["pr", "edit"]:
        return ("gh pr edit fails here (the Projects classic GraphQL field): patch the pull request with gh api -X PATCH "
                "repos/<owner>/<repo>/pulls/<n> -F body=@<file> (or -f title=..., or the labels endpoint)")
    if words == ["issue", "view"] and not any(a == "--json" or a.startswith("--json=") for a in args):
        return ("gh issue view without --json fails here (the Projects classic GraphQL field): add --json "
                "title,body,comments, or read repos/<owner>/<repo>/issues/<n> with gh api")
    return None


def broken_gh_self_test() -> None:
    refused = ["gh pr edit 3 --add-label x", "gh pr edit 3 --body-file=b.md", "gh -R o/r pr edit 3 -t x",
               "gh issue view 7", "gh issue view 7 -R o/r --comments", "gh -R o/r issue view 7 --web",
               "gh api -R o/r repos/o/r/pulls/1", "gh api repos/o/r/pulls/1 --repo o/r", "gh api --repo=o/r x",
               "gh api -Ro/r x", "gh -R o/r api repos/o/r/issues", "cd x && gh pr edit 3 --title y",
               "bash -c 'gh issue view 7'"]
    allowed = ["gh issue view 7 --json title,body,comments", "gh issue view 7 -R o/r --json=body",
               "gh pr view 5", "gh api repos/o/r/issues/7 -q .title", "gh api -X PATCH repos/o/r/pulls/1 -f title=x",
               "git commit -m 'never gh pr edit or gh issue view 7'", "gh issue list -R o/r", "gh pr checks 5 -R o/r"]
    for cmd in refused:
        assert verdict(cmd), f"should block: {cmd}"
    for cmd in allowed:
        assert verdict(cmd) is None, f"should allow: {cmd} ({verdict(cmd)})"


# A test run piped into something that stops reading: `cargo test | head -N` ends the run at line N and the pipeline
# exits 0 (its last command's status), so a failure after that line reads as a pass. `grep -q` and `grep -m` (and
# `rg -q`, `rg -m`) stop early the same way, and so do a `sed` whose script holds a `q` or `Q` command and an `awk`
# whose program calls `exit` outside its `END` block (`program_stops`, which reads the quoted program back); a plain
# `grep`, `tail`, a `sed` or `awk` that reads to the end, or a file read the whole run. Judged per pipeline
# (`|` and `|&` join, also across a line break after the pipe; `;`, `&&`, `||` and other line breaks split) on the
# command with quoted text blanked. A subshell or brace group piped on is one stage, at any depth: `{ cargo test; } |
# head`, `( ( cargo test ); ls ) | head`. Cargo's global options may stand before the subcommand (`cargo -q test`,
# `cargo --locked test`, `cargo -C dir -j 2 test`). Known limits (this is not a shell parser; CI is the backstop): an
# `if`, `for` or `while` body piped on is not one stage, a brace expansion (`a{b,c}`) hides the group around it, and
# `( cargo test > f; grep -q ok f ) | head` is refused although the run goes to a file.
# An option that takes a value takes the next word, even one spelled like a subcommand (`cargo -C test build`).
CARGO_OPTIONS = (r"(?:(?:(?:-[CZj]|--(?:color|config|jobs))\s+[^\s|;&()]+"
                 r"|-(?!(?:[CZj]|-(?:color|config|jobs))\s)[^\s|;&()]+)\s+)*")
TEST_RUN = re.compile(r"(?:^|[\s;&|(])(?:(?:\S*/)?cargo\s+(?:\+\S+\s+)?" + CARGO_OPTIONS + r"(?:test|nextest|t)"
                      r"|pnpm\s+(?:-\S+\s+(?:\S+\s+)?)*(?:run\s+)?test"
                      r"|npm\s+(?:run\s+)?test|node\s+(?:\S+\s+)*--test)(?:\s|$|\))")
# What may stand before the command that stops reading and still runs it: assignments and wrappers (rv899:
# `| LC_ALL=C sed 5q`, `| stdbuf -oL head`).
WRAPPERS = (r"^\s*(?:(?:\w+=\S*|(?:\S*/)?env(?:\s+(?:-u\s+\S+|-\S+))*|(?:\S*/)?stdbuf(?:\s+(?:-[ioe]\s+\S+|-\S+))*"
            r"|(?:\S*/)?(?:command|nohup|unbuffer|time|exec)(?:\s+-\S+)*"
            r"|(?:\S*/)?nice(?:\s+-n\s*\S+|\s+-\S+)*|(?:\S*/)?timeout(?:\s+(?:-[sk]\s+\S+|-\S+))*\s+\d\S*)\s+)*")
STOPS_READING = re.compile(WRAPPERS + r"(?:\S*/)?(?:head(?:\s|$)|(?:[ef]?grep|rg)\b.*\s(?:-[a-zA-Z]*[qm]"
                           r"|--(?:quiet|silent|max-count)\b))")


# An innermost bracket pair: a subshell `( )`, a brace group `{ }`, or `$( )` / `${ }`, which stay as written.
INNER_GROUP = re.compile(r"(?<!\w)(\$?)\(([^(){}]*)\)|(\$)\{([^(){}]*)\}|(?<![\w$])\{(\s[^(){}]*)\}")
GROUP_MARK = re.compile("\x00(\\d+)\x00")
PIPED_ON = re.compile(r"\s*\|(?!\|)")
SEPARATORS = re.compile(r"&&|\|\||;|\n")


def ungroup(text: str) -> str:
    """`text` without its subshell and brace group brackets: every innermost group becomes a marker until none is
    left, then each group piped on (or inside one) is read as one stage, its separators as spaces."""
    groups: list[tuple[str, str, str]] = []

    def mark(g: re.Match[str]) -> str:
        if g[2] is not None:
            groups.append(("$(", g[2], ")") if g[1] else ("", g[2], ""))
        elif g[4] is not None:
            groups.append(("${", g[4], "}"))
        else:
            groups.append(("", g[5], ""))
        return f"\x00{len(groups) - 1}\x00"

    while (marked := INNER_GROUP.sub(mark, text)) != text:
        text = marked

    def expand(part: str) -> str:
        """`part` with its markers replaced, inner ones first; a group piped on flattens all it holds."""
        def one(m: re.Match[str]) -> str:
            opening, body, closing = groups[int(m[1])]
            body = expand(body)
            if opening:
                return opening + body + closing
            return " " + (SEPARATORS.sub(" ", body) if PIPED_ON.match(part, m.end()) else body) + " "
        return GROUP_MARK.sub(one, part)

    return expand(text)


def cut_run_reason(text: str, kept: list[str] | None = None) -> str | None:
    text = re.sub(r"(\|&?)[ \t]*\n\s*", r"\1 ", text)
    text = ungroup(text)
    for pipeline in re.split(r"&&|\|\||;|\n", text):
        stages = re.split(r"\|&?", pipeline)
        for i, stage in enumerate(stages[:-1]):
            if TEST_RUN.search(stage) and any(STOPS_READING.match(later) or program_stops(later, kept or [])
                                              for later in stages[i + 1:]):
                return ("a test run piped into head, grep -q or grep -m (or rg), a sed with a q command or an awk "
                        "with exit stops at the first lines and exits 0, so a failure after them reads as a pass: pipe "
                        "into a plain grep or tail, or write the run to a file")
    return None


def cut_run_self_test() -> None:
    refused = ["cargo test -p zn-cli | head -40", "cargo test -p zn-sql -j 2 2>&1 | head -n 5",
               "cargo test 2>&1 | grep -q 'test result'", "cargo test | grep -m1 FAILED", "cargo test | grep -Eq ok",
               "cargo test | grep --max-count=3 x", "cargo test |& head", "cargo +nightly test | head",
               "pnpm test | head", "pnpm --filter sdk test | head", "pnpm run test 2>&1 | grep -c x | head -1",
               "node --test test/a.test.ts | head -20", "node --experimental-x --test a.test.ts | /usr/bin/head",
               "npm test | egrep -q ok", "cd x && cargo test -p y | tail -3 | head -1", "timeout 600 cargo test | head",
               "flock /tmp/l cargo test -p x | grep --quiet ok", "cargo t -p x | head", "cargo t | head -3",
               "~/.cargo/bin/cargo test | head", "/usr/bin/cargo +stable test | head", "(cargo test) | head",
               "(cargo test -p x 2>&1) | grep -q ok", 'out="$(cargo test | head)"', "x=$(cargo test -p y | head -1)",
               "cargo test | rg -q ok", "cargo test | rg -m1 FAILED", "cargo test | rg --quiet ok",
               # Cargo's global options before the subcommand, a pipe that ends a line, a group piped on.
               "cargo -q test | head", "cargo --locked test -p x | head", "cargo -j 2 test | head",
               "cargo -C crates/x --color always test | head", "cargo -Zunstable-options test | grep -q ok",
               "cargo --config net.offline=true t | head", "cargo test |\n  head -5", "cargo test 2>&1 |\nhead",
               "{ cargo test; } | head", "{ cargo test -p x; git log; } | grep -q ok", "( cargo test; ls ) | head",
               "{ ( cargo test ); } | head", "cargo nextest run | head", "cargo -q nextest run | head",
               "cargo test | fgrep -q ok", "cargo test | fgrep -m 1 ok", "pnpm test |\n  grep --quiet ok",
               # Groups at any depth, and a shell's heredoc (a path-prefixed shell too) read as commands.
               "( ( cargo test; ls ) ) | head", "( ( cargo test ); ls ) | head", "{ { cargo test; }; ls; } | head",
               "( x=$(ls); cargo test ) | head", "( { cargo test; } | head )",
               "bash <<'EOF'\ngit add -A\nEOF", "/bin/bash <<'EOF'\ncargo test | head\nEOF",
               # A sed script with a q or Q command, an awk program that calls exit before its END block.
               "cargo test | sed 5q", "cargo test 2>&1 | sed -n '1,20p;20q'", "cargo test | sed -e '/FAILED/q'",
               "cargo test | sed '/x/{p;q}'", "cargo test | sed -ne 10q", "pnpm test | sed --expression=3q",
               "cargo test | sed '$!N;5Q'", "cargo test | /bin/sed -n 's/a/b/p;3q'", "cargo test | sed 0~4q",
               "cargo test | sed -e 's/a/b/' -e 4q", "cargo test | sed '/a/,/b/ q'", "x=$(cargo test | sed 5q)",
               "cargo test | awk 'NR>5{exit}'", "cargo test | awk '/FAILED/ {print; exit 1}'",
               "cargo test | /usr/bin/awk -F: '{print} NR==3 {exit}'", "cargo test | gawk -v n=3 'NR>n{exit}'",
               "cargo test | awk '{print} END {n=1} /x/ {exit}'", "node --test a.test.ts | mawk -- 'NR==2{exit}'",
               # rv899: a `#` in a regex literal, a division beside an exit, a quoted substitution, a wrapper first.
               "cargo test | awk '/#/ {exit}'", "cargo test | awk '{ x = a / 2 } NR>1 {exit}'",
               "cargo test | awk '$0 ~ /a#b/ {exit}'", "x=\"$(cargo test | awk 'NR>1{exit}')\"",
               "x=\"$(cargo test | sed '5q')\"", "cargo test | LC_ALL=C sed 5q", "cargo test | stdbuf -oL head",
               "cargo test | env LC_ALL=C grep -q ok", "cargo test | nice -n 5 head -3", "cargo test | timeout 5 head",
               "cargo test | /usr/bin/env -i LANG=C awk 'NR>1{exit}'", "cargo test | timeout -s KILL 9 sed 2q",
               # Review of #901: a regex after print, printf, return or in; env -u, stdbuf -o VALUE, time and exec.
               "cargo test | awk '{print /#/} NR>1{exit}'", "cargo test | awk '{printf /#/} NR>1{exit}'",
               "cargo test | awk 'function f(){return /#/} NR>1{exit}'", "cargo test | awk '{b = 1 in /#/} NR>1{exit}'",
               "cargo test | awk '{ y = prints / 2 } NR>1 {exit}'", "cargo test | env -u FOO head",
               "cargo test | stdbuf -o L head", "cargo test | stdbuf -i 0 -o L grep -q ok", "cargo test | time head -3",
               "cargo test | exec head", "cargo test | time -p sed 5q", "cargo test | env -u A -u B awk 'NR>1{exit}'"]
    allowed = ["cargo test -p zn-cli 2>&1 | grep -E 'test result|FAILED'", "cargo test | tail -30",
               "cargo test > /tmp/t.log 2>&1; head -5 /tmp/t.log", "cargo build | head", "pnpm typecheck | head",
               "cargo test; ls | head", "git log | head -3", "cargo test -p x | grep -c ok",
               "echo 'cargo test | head'", "cargo test -p x && git log | grep -q fix", "cargo tree | head",
               "cargo test | rg 'test result'", "cargo test | rg -c ok", 'x="$(cargo build | head)"',
               "(cargo test) > /tmp/t.log", "my-cargo test | head", "cargo -q build | head",
               "cargo --locked tree | head", "cargo test || git log | head", "cargo test -p x || echo failed | head -1",
               "cargo test |\n  tail -5", "cargo test\ngit log | head", "{ cargo test; } > /tmp/t.log; head /tmp/t.log",
               "{ cargo build; } | head", "echo ${HOME} | head", "x=$(cargo test; ls) ; echo | head",
               "cargo nextest run | tail", "cargo test | fgrep ok", "( cargo test ) && git log | head",
               "( cargo test && git log | grep -q fix )", "{ cargo test; git log | head; }",
               "( ( cargo test ) ) > /tmp/t.log; head /tmp/t.log",
               "( cargo test; git log | head ) || echo failed", "f() { cargo test; }; f > /tmp/t.log",
               # A script written with a quoted delimiter is data, even when its file name ends in `.sh`.
               "cat > /tmp/s.sh <<'EOF'\ncargo test | head\ngit add -A\nEOF", "tee run.sh <<'EOF'\ngit add -A\nEOF",
               # A value-taking cargo option takes its value, even one spelled like a subcommand.
               "cargo -C test build | head", "cargo --color test build | head", "cargo -j t build | head",
               # A sed or awk that reads to the end, a q inside a substitution, an exit in END or in a string.
               "cargo test | sed -n '/test result/p'", "cargo test | sed 's/q/x/'", "cargo test | sed -e 's;a;q;g'",
               "cargo test 2>&1 | sed -n '1,20p'", "cargo test | sed y/q/Q/", "cargo test | sed '/quit/d'",
               "cargo test | sed 'a quit'", "cargo test | sed -f /tmp/s.sed", "cargo test | sed 's/x/y/w /tmp/q'",
               "git log | sed 5q", "cargo build | sed 5q", "cargo test | awk '/FAILED/'",
               "cargo test | awk '{n++} END {print n; exit n == 0}'", "cargo test | awk '/x/ {print \"exit\"}'",
               "cargo test | awk -f /tmp/p.awk", "cargo test | awk '{exits++}'", "git log | awk 'NR>5{exit}'",
               "cargo test | sed 's/a;q/b/'", "cargo test | sed '/a;q/d'", "cargo test | sed '\\;q;d'",
               "cargo test | awk '/#/ {print}'", "cargo test | awk '{ x = a / 2 } { print } # exit'",
               "x=\"$(cargo test | awk 'END{exit}')\"", "cargo test | LC_ALL=C sed -n '/x/p'",
               "cargo test | stdbuf -oL tail", "cargo test | env grep ok", "git log | stdbuf -oL head",
               "cargo test | awk '{print /#/}'", "cargo test | env -u FOO tail", "cargo test | stdbuf -o L tail",
               "cargo test | time tail", "cargo test | awk '{ y = prints / 2 } { print } # exit'"]
    for cmd in refused:
        assert verdict(cmd), f"should block: {cmd}"
    for cmd in allowed:
        assert verdict(cmd) is None, f"should allow: {cmd} ({verdict(cmd)})"


# A Cargo target directory shared across worktrees: one CARGO_TARGET_DIR for several worktrees mixed the workspace
# crates of different branches, and a build went falsely green. A target directory (`CARGO_TARGET_DIR=` or
# `CARGO_BUILD_TARGET_DIR=`, also exported or under `env`, cargo's `--target-dir`, or `--config build.target-dir=`)
# passes when it is the worktree's own: relative (inside the directory the command runs in), `$PWD`-based, or, once
# made absolute and normalised, with the worktree's folder (`git rev-parse --show-toplevel` of `cwd`, or of the
# directory a `cd` earlier in the command moved to, #888: `value_worktree`) as one of its path parts
# (`<worktree>/target`, `/tmp/g348b/target`). After a `cd` into no repository, or one that cannot be resolved, an
# absolute value is refused. A relative or `$PWD`-based value with a `..` part can leave
# the worktree, so it is refused; any other path is the same from every worktree and is refused, and so is one written
# with another variable unless the worktree's folder is one of its parts (it cannot be resolved here). An unquoted value
# reads through a `$(...)`; after the `$PWD` or `$(pwd)` part no other `$` or bracket may follow, and a relative value
# holds no command substitution (`$(pwd)/t$(cd /; pwd)`, `t$(echo /../x)` and `` `pwd`/t `` are refused).
TARGET_DIR = re.compile(r"(?:(?<![\w-])CARGO(?:_BUILD)?_TARGET_DIR=|(?<![\w-])--target-dir(?:=|\s+))"
                        r"(?:\"((?:\\.|[^\"\\])*)\"|'([^']*)'|((?:\$\([^()]*\)|[^\s;&|()])*))")
# cargo's `--config KEY=VALUE`, whose value is TOML: `--config build.target-dir=/t`, `--config 'build.target-dir="/t"'`.
CONFIG_ARG = re.compile(r"(?<![\w-])--config(?:=|\s+)(?:\"((?:\\.|[^\"\\])*)\"|'([^']*)'|((?:\$\([^()]*\)|[^\s;&|()])*))")
CONFIG_TARGET_DIR = re.compile(r"\s*build\s*\.\s*target-dir\s*=\s*(?:\"([^\"]*)\"|'([^']*)'|(\S*))\s*")


def worktree_root(cwd: str | None) -> Path:
    here = cwd or os.getcwd()
    try:
        top = subprocess.run(["git", "-C", here, "rev-parse", "--show-toplevel"], capture_output=True, text=True,
                             check=False, timeout=10).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        top = ""
    return Path(top or here)


def target_dirs(command: str) -> list[tuple[str, int]]:
    """The target directory values `command` sets, outside quoted text and comments, each with where it stands."""
    quoted = [(start, end) for start, end, _ in quote_spans(command)]
    values = []
    for found in TARGET_DIR.finditer(command):
        if not any(a < found.start() < b for a, b in quoted):
            values.append((next((g for g in found.groups() if g is not None), ""), found.start()))
    for found in CONFIG_ARG.finditer(command):
        if any(a < found.start() < b for a, b in quoted):
            continue
        arg = found[1].replace('\\"', '"') if found[1] is not None else found[2] if found[2] is not None else found[3]
        setting = CONFIG_TARGET_DIR.fullmatch(arg)
        if setting:
            values.append((next((g for g in setting.groups() if g is not None), ""), found.start()))
    return values


def target_dir_reason(command: str, cwd: str | None) -> str | None:
    for value, at in target_dirs(command):
        if not value:
            continue
        pwd = re.match(r"\$(?:\{PWD\}|PWD(?![\w])|\(pwd\))", value)
        root = value_worktree(command, at, cwd)
        if pwd or not value.startswith(("/", "~", "$")):
            rest = value[pwd.end() if pwd else 0:]
            if ".." not in re.split(r"/+", rest) and not re.search(r"[$()`]" if pwd else r"\$\(|`", rest):
                continue  # inside the directory the command runs in
        elif root is not None and root.name in Path(os.path.normpath(os.path.expanduser(value))).parts:
            continue
        mine = f"a path with {root.name} as one of its parts" if root is not None else "a path inside it"
        return (f"a Cargo target directory shared across worktrees ({value}) mixes the workspace crates of their "
                f"branches and can build falsely green: use the worktree's own (under it, relative without `..`, or "
                f"{mine})")
    return None


def target_dir_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        tree, short = Path(tmp, "wt-g348b"), Path(tmp, "wt-g348")
        for folder in (tree, short):
            folder.mkdir()
            subprocess.run(["git", "init", "-q", str(folder)], check=True, capture_output=True)
        (tree / "sub").mkdir()
        here = str(tree)
        refused = ["CARGO_TARGET_DIR=/tmp/target cargo test", "export CARGO_TARGET_DIR=/tmp/zn-target",
                   "env CARGO_TARGET_DIR=~/.cargo-target cargo build", 'CARGO_TARGET_DIR="/tmp/shared" cargo clippy',
                   "cargo build --target-dir /tmp/t", "cargo test --target-dir=/var/tmp/t -p x",
                   "CARGO_TARGET_DIR=$HOME/target cargo build", "cd x && CARGO_TARGET_DIR=/tmp/t cargo check",
                   f"CARGO_TARGET_DIR={tmp}/other/target cargo build", "CARGO_TARGET_DIR=/tmp/target-wt-g348b cargo t",
                   "CARGO_TARGET_DIR=$TMPDIR/wt-g348b-target cargo build",
                   # `..` leaves the worktree, relative, `$PWD`-based or absolute.
                   "CARGO_TARGET_DIR=../../shared cargo build", "CARGO_TARGET_DIR=$PWD/../../shared cargo build",
                   "cargo build --target-dir t/../../x", "CARGO_TARGET_DIR=$(pwd)/../x cargo build",
                   "CARGO_TARGET_DIR=$(dirname $PWD)/t cargo build", "CARGO_TARGET_DIR=$(pwd)/t$(cd /; pwd) cargo t",
                   "CARGO_TARGET_DIR=$(pwd)$(echo /../x) cargo build", 'CARGO_TARGET_DIR="$(pwd)$(echo /x)" cargo t',
                   "CARGO_TARGET_DIR=$PWD/t$HOME cargo build", "CARGO_TARGET_DIR=t$(echo /../x) cargo build",
                   "CARGO_TARGET_DIR=`pwd`/t cargo build", f"CARGO_TARGET_DIR={here}/../shared cargo build",
                   # The other spellings: cargo's build.target-dir setting.
                   "CARGO_BUILD_TARGET_DIR=/tmp/t cargo build", "export CARGO_BUILD_TARGET_DIR=/tmp/t",
                   "cargo --config build.target-dir=/tmp/t build", "cargo --config=build.target-dir=/tmp/t build",
                   """cargo --config 'build.target-dir="/tmp/t"' test""",
                   'cargo --config "build.target-dir=\\"/tmp/t\\"" test',
                   # Inside another shell, judged from the same directory.
                   f'bash -c "CARGO_TARGET_DIR={tmp}/other/target cargo build"',
                   f"bash <<EOF\nCARGO_TARGET_DIR={tmp}/other/target cargo build\nEOF"]
        allowed = ["CARGO_TARGET_DIR=target-b cargo build", f"CARGO_TARGET_DIR={here}/target cargo test",
                   "cargo build --target-dir /tmp/wt-g348b/t", "CARGO_TARGET_DIR=$PWD/target cargo build",
                   "CARGO_TARGET_DIR=${PWD}/t cargo test", "CARGO_TARGET_DIR=$HOME/wt-g348b/t cargo build",
                   "git commit -m 'never CARGO_TARGET_DIR=/tmp/target'", "cargo build # CARGO_TARGET_DIR=/tmp/x",
                   "cargo build --target-dir ./t", f"cargo test --target-dir={here}", f"CARGO_TARGET_DIR={here}/. cargo t",
                   f"CARGO_BUILD_TARGET_DIR={here}/t cargo build", f"cargo --config build.target-dir={here}/t build",
                   """cargo --config 'build.target-dir="t"' test""", "cargo --config net.offline=true build",
                   "echo '--config build.target-dir=/tmp/t'", "CARGO_TARGET_DIR=$(pwd)/target cargo build",
                   "cargo build --target-dir $(pwd)/t", 'CARGO_TARGET_DIR="$(pwd)/t" cargo test',
                   "cargo --config build.target-dir=$(pwd)/t build", "CARGO_TARGET_DIR=target-$USER cargo build",
                   f'bash -c "CARGO_TARGET_DIR={here}/target cargo build"',
                   f"bash <<EOF\nCARGO_TARGET_DIR={here}/target cargo build\nEOF"]
        for cmd in refused:
            assert verdict(cmd, here), f"should block: {cmd}"
        for cmd in allowed:
            assert verdict(cmd, here) is None, f"should allow: {cmd} ({verdict(cmd, here)})"
        # The worktree is git's top level, not the directory the command runs in.
        assert verdict(f"CARGO_TARGET_DIR={here}/target cargo build", str(tree / "sub")) is None
        # A folder name is a whole path part: wt-g348 does not own wt-g348b's directory.
        assert verdict(f"CARGO_TARGET_DIR={here}/target cargo build", str(short))
        assert verdict(f"CARGO_TARGET_DIR={short}/target cargo build", str(short)) is None
        # Outside any repository the directory itself is the worktree.
        plain = Path(tmp, "plain")
        plain.mkdir()
        assert verdict(f"CARGO_TARGET_DIR={plain}/t cargo build", str(plain)) is None
        assert verdict("CARGO_TARGET_DIR=/tmp/t cargo build", str(plain))
        # #888: a `cd` earlier in the command moves the worktree; a subshell's `cd` ends with it; after a `cd` that
        # leaves every repository, or cannot be resolved, an absolute value is refused.
        assert verdict(f"cd {here} && CARGO_TARGET_DIR={here}/target cargo test -p x", str(short)) is None
        assert verdict(f"cd {here}; cargo build --target-dir {here}/t", str(short)) is None
        assert verdict(f"cd {here}/sub && CARGO_TARGET_DIR={here}/target cargo build", str(short)) is None
        assert verdict(f"cd {here} && CARGO_TARGET_DIR={tmp}/other/target cargo test", str(short))
        assert verdict(f"cd {short} && CARGO_TARGET_DIR={here}/target cargo build", here)
        assert verdict(f"(cd {here}) && CARGO_TARGET_DIR={here}/target cargo build", str(short))
        assert verdict(f"cd {plain} && CARGO_TARGET_DIR={plain}/t cargo build", here)
        assert verdict(f'cd "$X" && CARGO_TARGET_DIR={here}/target cargo build', here)
        assert verdict(f'cd "$X" && CARGO_TARGET_DIR=target cargo build', here) is None
        assert verdict(f"cd {here} && CARGO_TARGET_DIR=target cargo build", str(short)) is None
        assert verdict(f"cd {short} && cd {here} && CARGO_TARGET_DIR={here}/target cargo build", str(short)) is None
        assert verdict(f"CARGO_TARGET_DIR={here}/target cargo build && cd {short}", here) is None
        # Quotes the reader cannot close before the value: the directory is unknown, so an absolute value is refused.
        assert verdict(f"echo $'a\\'b'; cd {short} && CARGO_TARGET_DIR={here}/target cargo build", here)

# ── The cargo lock around more than one package | #884 ──
# One builder's five-package test run held /tmp/zn-cargo.lock for 40 minutes while pre-push hooks timed out behind it,
# so each package takes the lock in its own command. A command under `flock /tmp/zn-cargo.lock` (any flock options,
# also as `-c 'script'`) is read through `timeout`, `env` and other prefixes, `bash -c`, `sh -c`, `eval` and a shell's
# heredoc: all the cargo build, test, clippy, check, bench, doc, fix and llvm-cov runs held by that one lock may name one package
# together.
# `--workspace`, `--all`, a package glob, or no `-p` at the workspace root counts as every package. `git push` takes the
# lock itself (`.githooks/pre-push` refuses it around flock). Not covered: the descriptor form (`flock 9` inside
# `( ... ) 9>/tmp/zn-cargo.lock`), a lock path held in a variable, a loop over packages inside one held script and a
# script file run under the lock (`flock ... ./x.sh`, `bash script.sh`).
CARGO_LOCK = "/tmp/zn-cargo.lock"
CARGO_LOCK_FIX = ("the cargo lock held around more than one package makes every other builder and the pre-push hook "
                  f"wait: take {CARGO_LOCK} per package, one command each (flock {CARGO_LOCK} cargo test -p <crate>), "
                  "and test only what the change touches")
EVERY_PACKAGE = "every package"
LOCKED_SUBCOMMANDS = {"build", "b", "test", "t", "clippy", "check", "c", "bench", "nextest", "doc", "d", "fix",
                      "llvm-cov"}


def shell_calls(script: str, cwd: str) -> list[tuple[list[str], str | None]]:
    """Each simple command of `script` with the directory it runs in (None after a `cd` that cannot be resolved).
    Raises ValueError when the quotes do not close."""
    for start, end, kind in reversed(quote_spans(script)):
        if kind == "#":
            script = script[:start] + script[end:]
    lexer = shlex.shlex(script.replace("\\\n", " ").replace("\n", " ; "), posix=True, punctuation_chars=";&|()<>")
    lexer.whitespace_split = True
    lexer.commenters = ""
    calls: list[tuple[list[str], str | None]] = []
    words: list[str] = []
    here: str | None = cwd
    outer: list[str | None] = []
    substitutions, skip = 0, False

    def end_call() -> None:
        nonlocal here, words
        if words[:1] == ["cd"]:
            target = os.path.expanduser(words[-1])
            here = None if len(words) != 2 or "$" in target or here is None else os.path.join(here, target)
        elif words:
            calls.append((words, here))
        words = []

    for token in lexer:
        if substitutions:
            substitutions += token.count("(") - token.count(")")
        elif set(token) <= set(";&|()<>") and ("<" in token or ">" in token):
            skip = True  # a redirection: its target is no argument
            if words and words[-1].isdigit():
                words.pop()  # `2>/dev/null`: the descriptor is no argument either
        elif token.startswith("(") and words and words[-1].endswith("$"):
            substitutions = token.count("(") - token.count(")")  # `-j $(nproc)` does not end the command
        elif set(token) <= set(";&|()"):
            end_call()
            for char in token:
                if char == "(":
                    outer.append(here)
                elif char == ")" and outer:
                    here = outer.pop()
        elif skip:
            skip = False
        else:
            words.append(token)
    end_call()
    return calls


def lock_command(words: list[str]) -> list[str] | None:
    """The words `flock` runs while holding the cargo lock (`-c script` kept as such), or None."""
    at = next((i for i, word in enumerate(words) if os.path.basename(word) == "flock"), None)
    if at is None:
        return None
    script: list[str] = []
    i = at + 1
    while i < len(words) and words[i].startswith("-"):
        if words[i] in ("-c", "--command"):
            script = words[i:i + 2]
            i += 2
        elif re.fullmatch(r"-[a-zA-Z]*[wE]|--(?:wait|timeout|conflict-exit-code)", words[i]):
            i += 2
        else:
            i += 1
    if i >= len(words) or os.path.normpath(words[i]) != CARGO_LOCK:
        return None
    return script + words[i + 1:]


def member_of(folder: str | None) -> str:
    """The package cargo picks in `folder` with no `-p`: EVERY_PACKAGE at the workspace root or when unknown."""
    if folder is None:
        return EVERY_PACKAGE
    start = Path(os.path.normpath(folder))
    for place in (start, *start.parents):
        try:
            text = (place / "Cargo.toml").read_text()
        except OSError:
            continue
        name = re.search(r'^name\s*=\s*"([^"]+)"', text, re.M)
        return EVERY_PACKAGE if re.search(r"^\[workspace\]", text, re.M) or not name else name[1]
    return EVERY_PACKAGE


def cargo_packages(args: list[str], here: str | None) -> set[str]:
    """The packages the cargo call with `args` builds; empty when its subcommand is not in LOCKED_SUBCOMMANDS."""
    i = 0
    while i < len(args) and args[i].startswith(("-", "+")):
        if args[i] == "-C" and i + 1 < len(args) and here is not None:
            here = os.path.join(here, args[i + 1])
        i += 2 if args[i] in ("-C", "-Z", "-j", "--color", "--config", "--jobs") else 1
    if i >= len(args) or args[i] not in LOCKED_SUBCOMMANDS:
        return set()
    packages: set[str] = set()
    rest = iter(args[i + 1:])
    for arg in rest:
        if arg == "--":
            break
        short = re.fullmatch(r"-[qvr]*p=?(.*)", arg)
        if arg in ("--workspace", "--all"):
            return {EVERY_PACKAGE}
        if arg == "--package" or (short and not short[1]):
            packages.add(next(rest, EVERY_PACKAGE))
        elif short or arg.startswith("--package="):
            packages.add(short[1] if short else arg.partition("=")[2])
        elif arg == "--manifest-path" or arg.startswith("--manifest-path="):
            path = arg.partition("=")[2] or next(rest, "")
            here = None if here is None or "$" in path else os.path.dirname(os.path.join(here, path))
    if any(set("*?[") & set(name) for name in packages):
        return {EVERY_PACKAGE}
    return packages or {member_of(here)}


def held_packages(words: list[str], here: str | None) -> set[str]:
    """The packages built by `words`, one command that runs under the lock."""
    for i, word in enumerate(words):
        name = os.path.basename(word)
        script = None
        if word in ("-c", "--command") and i == 0:
            script = " ".join(words[1:2])
        elif name in ("bash", "sh", "zsh", "dash"):
            flag = next((j for j in range(i + 1, len(words)) if re.fullmatch(r"-[a-zA-Z]*c", words[j])), None)
            script = None if flag is None else " ".join(words[flag + 1:flag + 2])
        elif word == "eval":
            script = " ".join(words[i + 1:])
        elif name == "cargo":
            return cargo_packages(words[i + 1:], here)
        if script is not None:
            return script_packages(script, here)
    return set()


def script_packages(script: str, here: str | None) -> set[str]:
    """The packages built by a script that runs under the lock as a whole."""
    found: set[str] = set()
    for words, folder in shell_calls(script, here or "/"):
        found |= held_packages(words, None if here is None else folder)
    return found


def too_many(packages: set[str]) -> bool:
    return EVERY_PACKAGE in packages or len(packages) > 1


def cargo_lock_reason(command: str, cwd: str | None) -> str | None:
    if "flock" not in command or os.path.basename(CARGO_LOCK) not in command:
        return None
    try:
        for words, here in shell_calls(command, cwd or os.getcwd()):
            held = lock_command(words)
            if held is not None and too_many(held_packages(held, here)):
                return CARGO_LOCK_FIX
    except ValueError:
        return f"a command around {CARGO_LOCK} whose quotes cannot be read cannot be checked: simplify its quoting"
    return None


def heredoc_lock_reason(line: str, body: str, cwd: str | None) -> str | None:
    """`flock <lock> bash <<EOF`: the whole body of a shell's heredoc runs under the lock."""
    try:
        for words, here in shell_calls(line, cwd or os.getcwd()):
            if lock_command(words) is not None and too_many(script_packages(body, here)):
                return CARGO_LOCK_FIX
    except ValueError:
        return None
    return None


def cargo_lock_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp, "ws")
        for name, text in ((".", '[package]\nname = "root"\n[workspace]\n'), ("a", '[package]\nname = "zn-a"\n'),
                           ("b", '[package]\nname = "zn-b"\n'), ("docs", None)):
            (root / name).mkdir(parents=True, exist_ok=True)
            if text:
                (root / name / "Cargo.toml").write_text(text)
        here = str(root)
        lock = f"flock {CARGO_LOCK}"
        two = "cargo test -p zn-a -p zn-b"
        refused = [
            f"{lock} {two}", f"{lock} cargo build -p zn-a --package zn-b", f"{lock} cargo clippy -pzn-a -pzn-b",
            f"{lock} cargo check --package=zn-a --package=zn-b", f"{lock} cargo bench -p=zn-a -qp zn-b",
            f"{lock} cargo test --workspace", f"{lock} cargo clippy --all --all-targets", f"{lock} cargo test",
            f"{lock} cargo test -p 'zn-*'", f"{lock} cargo nextest run", f"{lock} cargo t --no-fail-fast",
            f"{lock} cargo +nightly -q test", f"{lock} cargo -j 2 clippy --all-targets -- -D warnings",
            f"{lock} timeout 900 {two}", f"{lock} env A=b {two}", f"{lock} nice -n 5 {two}",
            f"flock -w 600 -E 75 {CARGO_LOCK} {two}", f"flock -n --timeout=5 {CARGO_LOCK} {two}",
            f"/usr/bin/flock -x {CARGO_LOCK} {two}", f"timeout 900 {lock} {two}", f"A=b {lock} {two}",
            f"{lock} -c '{two}'", f"flock -c '{two}' {CARGO_LOCK}", f"{lock} bash -c '{two}'",
            f"{lock} sh -lc 'cargo test --workspace'", f"{lock} eval '{two}'", f"bash -c '{lock} {two}'",
            f"bash -c \"{lock} cargo test\"", f"eval '{lock} {two}'", f"eval \"{lock} {two}\"",
            f"{lock} \\\n {two}", f"{lock} cargo test \\\n -p zn-a \\\n -p zn-b", f"echo ok\n{lock} {two}",
            f"# it's slow\n{lock} {two}", f"x=$({lock} {two})", f'x="$({lock} {two})"',
            f"{lock} {two} 2>&1 | tail", f"{lock} cargo test -j $(nproc) -p zn-a -p zn-b",
            f"{lock} cargo test 2>&1 -p zn-a -p zn-b",
            # One lock around several runs of different packages.
            f"{lock} bash -c 'cargo test -p zn-a && cargo test -p zn-b'",
            f"{lock} sh -c 'cargo test -p zn-a\ncargo test -p zn-b'",
            f"{lock} bash -c 'cd a && cargo test && cd ../b && cargo test'",
            f"{lock} bash <<EOF\ncargo test -p zn-a\ncargo test -p zn-b\nEOF",
            f"bash <<EOF\n{lock} {two}\nEOF",
            # The workspace root, reached in other ways.
            f"cd docs && {lock} cargo test", f"cd a && {lock} cargo test --manifest-path ../Cargo.toml",
            f"(cd a && ls); {lock} cargo test", f'cd "$X" && {lock} cargo test',
            f'cd a && cd "$X" && {lock} cargo test', f'cd "$X" && cd a && {lock} cargo test',
            f"cd a && {lock} cargo test --all", f'cd a && {lock} cargo test --manifest-path "$X/Cargo.toml"',
            f"{lock} --command '{two}'", f"flock --command '{two}' {CARGO_LOCK}", f"{lock} cargo b --workspace",
            f"{lock} cargo c", f"{lock} cargo check", f"{lock} cargo bench", f"{lock} cargo build",
            f"{lock} cargo doc", f"{lock} cargo d", f"{lock} cargo fix", f"{lock} cargo llvm-cov",
        ]
        allowed = [
            f"{lock} cargo test -p zn-a", f"{lock} cargo clippy -p zn-a --all-targets --all-features -- -D warnings",
            f"{lock} timeout 900 env A=b cargo +nightly test --package=zn-a", f"flock -w 600 {CARGO_LOCK} cargo b -pzn-a",
            f"{lock} cargo test -p zn-a -- -p x --workspace", f"{lock} cargo test -p zn-a 2>&1 | tail",
            f"{lock} cargo test -p zn-a && {lock} cargo test -p zn-b", f"{lock} cargo test -p zn-a; cargo test -p zn-b",
            f"{lock} bash -c 'cargo clippy -p zn-a && cargo test -p zn-a'", f"bash -c '{lock} cargo test -p zn-a'",
            f"eval '{lock} cargo test -p zn-a'", f"{lock} \\\n cargo test -p zn-a",
            f"cd a && {lock} cargo test", f"cd a && {lock} bash -c 'cargo clippy -p zn-a && cargo test'",
            f"{lock} cargo test --manifest-path a/Cargo.toml", f"{lock} cargo -C a test",
            f"{lock} cargo fmt --all --check", f"{lock} cargo metadata", f"{lock} python3 tools/bench.py check",
            f"flock /tmp/other.lock {two}", two, "cargo test --workspace", "git push -u origin fix/x",
            f"git commit -m '{lock} {two}'", f"cargo test # {lock} {two}",
            f"cat <<'EOF'\n{lock} {two}\nEOF",
            f"{lock} cargo test -j $(nproc) -p zn-a", f"cd a 2>/dev/null && {lock} cargo test",
            f"{lock} cargo doc -p zn-a", f"{lock} cargo llvm-cov -p zn-a",
        ]
        for cmd in refused:
            assert verdict(cmd, here), f"should block: {cmd}"
        for cmd in allowed:
            assert verdict(cmd, here) is None, f"should allow: {cmd} ({verdict(cmd, here)})"
        assert verdict(f"{lock} cargo test", str(root / "a")) is None
        assert verdict(f"{lock} {two}", here) == CARGO_LOCK_FIX


# ── A sed or awk that stops reading (#272 review 2026-12-28b): read by `cut_run_reason` ──

# A quoted span left as a marker by `blank_quoted(text, kept)`: its index in `kept`.
QUOTE_MARK = re.compile("'\x01(\\d+)\x01'")


def program_stops(stage: str, kept: list[str]) -> bool:
    """Whether the pipeline stage `stage` is a `sed` whose script quits (`q`, `Q`) or an `awk` whose program calls
    `exit` outside `END`: either stops reading its input. A script from a file (`-f`) cannot be read: it passes."""
    stage = re.sub(WRAPPERS, "", stage, count=1)
    words = [QUOTE_MARK.sub(lambda m: kept[int(m[1])] if int(m[1]) < len(kept) else "", w) for w in stage.split()]
    if not words:
        return False
    name = os.path.basename(words[0])
    if name == "sed":
        return any(sed_quits(script) for script in program_texts(words[1:], "e", "fl", ("--expression",)))
    if name in ("awk", "gawk", "mawk", "nawk"):
        return any(awk_exits(program) for program in program_texts(words[1:], "e", "fvF", ("--source",)))
    return False


def program_texts(args: list[str], script_flags: str, value_flags: str, script_options: tuple[str, ...]) -> list[str]:
    """The scripts a `sed` or `awk` call runs: each `-e` (or a long `script_options` form), else its first operand;
    none when one comes from a file (`-f`, `--file`), which cannot be read here."""
    scripts: list[str] = []
    operands: list[str] = []
    from_file = False
    i = 0
    while i < len(args):
        arg = args[i]
        if arg == "--":
            operands += args[i + 1:]
            break
        if arg.startswith("--"):
            option, eq, value = arg.partition("=")
            takes = option in script_options or option in ("--file", "--line-length", "--assign", "--field-separator")
            if takes and not eq:
                i += 1
                value = args[i] if i < len(args) else ""
            if option in script_options:
                scripts.append(value)
            from_file |= option == "--file"
        elif arg.startswith("-") and len(arg) > 1:
            for j, flag in enumerate(arg[1:], start=1):
                if flag in script_flags or flag in value_flags:
                    value = arg[j + 1:]
                    if not value:
                        i += 1
                        value = args[i] if i < len(args) else ""
                    if flag in script_flags:
                        scripts.append(value)
                    from_file |= flag == "f"
                    break
                if flag == "i":
                    break
        else:
            operands.append(arg)
        i += 1
    if from_file:
        return []
    return scripts or operands[:1]


def sed_quits(script: str) -> bool:
    """Whether a sed script holds a `q` or `Q` command, read command by command past each address, so a `q` inside
    an address, a substitution, a `y` or the text of `a`, `i` or `c` is not one."""
    n = len(script)

    def delimited(i: int, close: str) -> int:
        while i < n and script[i] != close:
            i += 2 if script[i] == "\\" else 1
        return i + 1

    def address(i: int) -> int:
        if i < n and (script[i].isdigit() or script[i] in "+~"):
            i += 1
            while i < n and (script[i].isdigit() or script[i] == "~"):
                i += 1
        elif i < n and script[i] == "$":
            i += 1
        elif i < n and script[i] == "/":
            i = delimited(i + 1, "/")
        elif i + 1 < n and script[i] == "\\":
            i = delimited(i + 2, script[i + 1])
        while i < n and script[i] in "IM":
            i += 1
        return i

    def to_end(i: int, stops: str) -> int:
        while i < n and script[i] not in stops:
            i += 1
        return i

    i = 0
    while i < n:
        if script[i] in " \t\n;{}!":
            i += 1
            continue
        i = address(i)
        while i < n and script[i] in " \t":
            i += 1
        if i < n and script[i] == ",":
            i = address(i + 1)
        while i < n and script[i] in " \t!":
            i += 1
        if i >= n:
            break
        command = script[i]
        i += 1
        if command in "qQ":
            return True
        if command in "sy" and i < n:
            i = delimited(delimited(i + 1, script[i]), script[i])
            i = to_end(i, ";\n}")
        elif command in "aicrRwWe#":
            i = to_end(i, "\n")
        elif command not in "{}":
            i = to_end(i, ";\n}")
    return False


def awk_exits(program: str) -> bool:
    """Whether an awk program calls `exit` outside its `END` blocks (strings, regex literals and comments read as
    nothing)."""
    text = awk_code(program)
    for end in reversed(list(re.finditer(r"\bEND\s*\{", text))):
        depth, j = 1, end.end()
        while j < len(text) and depth:
            depth += {"{": 1, "}": -1}.get(text[j], 0)
            j += 1
        text = text[:end.start()] + " " + text[j:]
    return re.search(r"\bexit\b", text) is not None


# ── awk's strings, regex literals and comments (rv899: a `#` inside `/.../` is no comment) ──

# The awk words after which a `/` starts a regex literal, not a division (review of #901).
AWK_OPERAND_WORDS = frozenset(("print", "printf", "return", "in"))

def awk_code(program: str) -> str:
    """`program` with its strings, regex literals and comments blanked. A `/` opens a regex where an operand may
    start (at the start, after a newline, after one of `(,~!{};&|=?:` or after the word `print`, `printf`, `return`
    or `in`), and is a division elsewhere."""
    out: list[str] = []
    n, i, prev, word = len(program), 0, "", ""
    while i < n:
        char = program[i]
        operand = prev == "" or prev in "(,~!{};&|=?:\n" or word in AWK_OPERAND_WORDS
        if char == '"' or (char == "/" and operand):
            j = i + 1
            while j < n and program[j] not in (char, "\n"):
                j += 2 if program[j] == "\\" else 1
            out.append(" ")
            i, prev, word = j + 1, char, ""
        elif char == "#":
            j = program.find("\n", i)
            i = n if j < 0 else j
        else:
            if char.isalnum() or char == "_":
                word = word + char if out and (out[-1].isalnum() or out[-1] == "_") else char
            elif not char.isspace() or char == "\n":
                word = ""
            out.append(char)
            if not char.isspace() or char == "\n":
                prev = char
            i += 1
    return "".join(out)



# ── The worktree a target directory is set in follows `cd` | #888 ──

def git_top(here: str) -> Path | None:
    """The top level of the git worktree `here` is in, or None outside every repository."""
    try:
        top = subprocess.run(["git", "-C", here, "rev-parse", "--show-toplevel"], capture_output=True, text=True,
                             check=False, timeout=10).stdout.strip()
    except (OSError, subprocess.SubprocessError):
        top = ""
    return Path(top) if top else None


def value_worktree(command: str, at: int, cwd: str | None) -> Path | None:
    """The worktree of the command that sets the target directory standing at `at` in `command`: the directory it runs
    in follows every `cd` before it, as the cargo lock rule reads them (`shell_calls`; a subshell's `cd` ends with the
    subshell). Without a `cd` it is `worktree_root(cwd)`; after one, git's top level of the new directory, and None
    when that is in no repository, the `cd` cannot be resolved (`cd "$X"`) or the quotes before the value cannot be
    read, so an absolute value is refused."""
    start = cwd or os.getcwd()
    try:
        calls = shell_calls(command[:at] + " ; true", start)
    except ValueError:
        return None
    here = calls[-1][1] if calls else start
    if here is None:
        return None
    return worktree_root(here) if os.path.normpath(here) == os.path.normpath(start) else git_top(here)


if __name__ == "__main__":
    sys.exit(main())
