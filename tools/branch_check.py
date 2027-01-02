#!/usr/bin/env python3
"""Clippy and the tests of named crates for a branch, on a hosted runner, before its pull request (#1090).

    python3 tools/branch_check.py zn-files zn-server                     clippy and every test of both
    python3 tools/branch_check.py zn-server --test files --test lib      clippy, and these test targets only
    python3 tools/branch_check.py zn-engine --only clippy                clippy alone (or `--only tests`)

Pushes HEAD to `try/<branch>` (`--name` for another name; the pre-push hook runs the repository checks for
such a ref and leaves clippy to the runner), starts `.github/workflows/branch-check.yml` on it, waits at most
`--wait-minutes` (60), downloads the verdict and the logs to `target/branch-check/<run id>/` and prints them.
`--run ID` reads a run started before for this same HEAD and these same arguments, without a new one.

`--hosted-clippy SHA CRATE ...` is the push hook's question: did clippy pass on a runner for every one of these crates
at exactly this commit, the clean checkout's HEAD? Exit 0 and a line naming the runs, or 2 and the reason, and then
the hook runs clippy itself (`hosted_clippy` has the conditions; it starts nothing).

It is not a gate: CI on the pull request still runs everything. The run itself is green when a check failed (a
red run emails the owner), so the verdict file is the only answer. Exit status: 0 every check asked for passed,
1 one failed, 2 no usable verdict (the run broke, was cancelled or took too long, a check was cut or not run because
the run's time was up, or its verdict is missing, unfinished, of another commit or of other arguments). Nothing
missing ever reads as a pass, and nothing cut as a failure.

Crate names are the workspace members' and test targets the files of the crate's `tests/` (or `lib`, its unit
tests): both are checked here and again on the runner, and reach cargo as an argument list, never a shell.

On the runner `--runner DIR` runs the checks that `CRATES`, `CHECKS` and `TESTS` name and writes
`DIR/verdict.json` with one log per check. `--pull-request` fails when `HEAD_REF` is a `try/` branch (ci.yml's
`repo` job). `--self-test` checks all of it on a made-up workspace with stand-ins for cargo and gh.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import secrets
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import tomllib
from pathlib import Path
from urllib.parse import urlsplit

REPO = Path(__file__).resolve().parent.parent
WORKFLOW = "branch-check.yml"
WORKFLOW_PATH = f".github/workflows/{WORKFLOW}"
ARTIFACT = "branch-check"
PREFIX = "try/"
CHECKS = {"both": ["clippy", "tests"], "clippy": ["clippy"], "tests": ["tests"]}
TARGET = re.compile(r"[a-z0-9_]+")
CRATE = re.compile(r"[a-z0-9][a-z0-9_-]*")
# The time all checks of a run share. Under the workflow step's own timeout, so that a hung test is cut here and
# its verdict still written.
RUN_BUDGET_S = 35 * 60
# The pause between two looks at a run, and the failed looks in a row that end the wait.
POLL_S = 15.0
POLL_ERRORS = 5
GIT_VARS = ("GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE", "GIT_PREFIX", "GIT_COMMON_DIR")


class Problem(Exception):
    """No verdict can be given, and why: exit status 2."""


# ── what was asked for, read the same way on both sides ──


def members(root: Path) -> dict[str, Path]:
    """The workspace's crates and their folders, from the manifests."""
    listed = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["members"]
    return {tomllib.loads((root / d / "Cargo.toml").read_text())["package"]["name"]: root / d for d in listed}


def targets_of(crate: Path) -> set[str]:
    """The test targets of a crate: each file or folder with a main.rs in `tests/`, and `lib`."""
    found = {p.stem for p in crate.glob("tests/*.rs")} | {p.parent.name for p in crate.glob("tests/*/main.rs")}
    return found | ({"lib"} if (crate / "src/lib.rs").is_file() else set())


def asked(root: Path, crates: list[str], checks: str, tests: list[str]) -> dict:
    """The checks to run, as the verdict repeats them: every name is one of the workspace's own.

    Each crate runs the test targets of the list it has; one that has none of them, and a name no crate has,
    are refused, so that nothing asked for is left out quietly."""
    known = members(root)
    if not crates:
        raise Problem("name at least one crate")
    for name in crates:
        if not CRATE.fullmatch(name) or name not in known:
            raise Problem(f"{name!r} is no crate of the workspace: {', '.join(sorted(known))}")
    if checks not in CHECKS:
        raise Problem(f"what to run is one of {', '.join(CHECKS)}, not {checks!r}")
    if tests and "tests" not in CHECKS[checks]:
        raise Problem("test targets are named, but the tests are not asked for")
    for name in tests:
        if not TARGET.fullmatch(name):
            raise Problem(f"{name!r} is no test target: lower case letters, digits and _ only")
    per_crate = {c: sorted(set(tests) & targets_of(known[c])) for c in dict.fromkeys(crates)}
    unknown = sorted(set(tests) - {t for found in per_crate.values() for t in found})
    if unknown:
        raise Problem(f"no crate named here has the test target {', '.join(unknown)}")
    without = [c for c, found in per_crate.items() if tests and not found]
    if without:
        raise Problem(f"{', '.join(without)} has none of the named test targets; check it in a run of its own")
    return {"checks": CHECKS[checks], "tests": per_crate}


# ── on the runner ──


def command(crate: str, check: str, tests: list[str]) -> list[str]:
    if check == "clippy":
        return ["cargo", "clippy", "--frozen", "-p", crate, "--all-targets", "--", "-D", "warnings"]
    picked = [a for t in tests for a in (["--lib"] if t == "lib" else ["--test", t])]
    return ["cargo", "test", "--frozen", "-p", crate, "--no-fail-fast", *picked]


def findings(log: str) -> list[str]:
    """The compiler's and clippy's findings in a log, each once: the blocks that start with `error` or `warning`,
    without cargo's own closing lines."""
    found: dict[str, None] = {}
    for block in re.split(r"\n\s*\n", log):
        start = re.search(r"^(?:error|warning)(?:\[\w+\])?: ", block, re.M)
        if start:
            text = block[start.start():].rstrip()
            if not re.match(r"error: could not compile|error: \d+ targets? failed|error: test failed|warning: build failed"
                            r"|warning: `[\w-]+` \(.*\) generated", text):
                found[text] = None
    return list(found)


RESULT = re.compile(r"^test result: \w+\. (\d+) passed; (\d+) failed; (\d+) ignored", re.M)
# cargo's line before each test binary, or the doc tests.
RUNNING = re.compile(r"^\s+(?:Running (?:unittests )?(\S+) \(|Doc-tests (\S+))")


def test_report(log: str) -> dict:
    """What a `cargo test` log says: the counts, the failing tests with their target, and their output."""
    counts = [tuple(map(int, m.groups())) for m in RESULT.finditer(log)]
    failing: dict[str, None] = {}
    target, listing = "", False
    for line in log.splitlines():
        running = RUNNING.match(line)
        if running:
            target, listing = running[1] or f"doc tests of {running[2]}", False
        elif line == "failures:":
            listing = True
        elif line.startswith("test result: "):
            listing = False
        elif listing and re.match(r"    \S", line):
            failing[f"{target}: {line.strip()}"] = None
        elif re.fullmatch(r"test .+ \.\.\. FAILED", line):
            failing[f"{target}: {line[5:-len(' ... FAILED')]}"] = None
    output = re.findall(r"^(---- .+? ----\n.*?)(?=^---- .+? ----$|^failures:$|\Z)", log, re.M | re.S)
    return {"binaries": len(counts), "passed": sum(c[0] for c in counts), "failed": sum(c[1] for c in counts),
            "ignored": sum(c[2] for c in counts), "failing": list(failing), "details": [o.rstrip() for o in output]}


def run_command(args: list[str], root: Path, log: Path, budget: float) -> int | None:
    """Runs `args` with its output in `log`; `None` when it was cut after `budget` seconds, with every process
    it started."""
    env = {**os.environ, "CARGO_TERM_COLOR": "never"}
    with log.open("wb") as out:
        process = subprocess.Popen(args, cwd=root, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT,
                                   env=env, start_new_session=True)
        try:
            return process.wait(timeout=budget)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
            return None


def run_check(crate: str, check: str, tests: list[str], root: Path, out: Path, left: float) -> dict:
    if left <= 0:
        return {"status": "cut", "details": ["not run: the checks before it used up the run's time"]}
    path = out / f"{crate}-{check}.log"
    code = run_command(command(crate, check, tests), root, path, left)
    log = path.read_text(errors="replace")
    # A check cut by the clock says nothing about the code, so it is no failure: the verdict has no answer for it.
    status = "cut" if code is None else "passed" if code == 0 else "failed"
    entry: dict = {"status": status, "log": path.name, "details": []}
    if check == "tests":
        entry.update(test_report(log))
        # A green exit of a run that reported no test binary, or fewer than were named, proves nothing.
        if code == 0 and entry["binaries"] < max(1, len(tests)):
            entry["status"] = "failed"
            entry["details"].append(f"cargo ended well, but only {entry['binaries']} test binaries reported a result")
    if entry["status"] != "passed":
        entry["details"] = findings(log) + entry["details"]
        # The end of a cut log names what was still running: a test that always hangs would read as no verdict only.
        if code is None or (not entry["details"] and not entry.get("failing")):
            entry["details"].append("the last lines of the log:\n" + "\n".join(log.splitlines()[-30:]))
        if code is None:
            entry["details"].append("cut: the checks of this run have a fixed time in all, and it was up")
    return entry


def runner(out: Path, root: Path) -> int:
    """Runs what the environment asks for and writes the verdict after each check. 0 also when a check failed:
    only a real error of the run itself ends red."""
    ask = asked(root, os.environ.get("CRATES", "").split(), os.environ.get("CHECKS", ""),
                os.environ.get("TESTS", "").split())
    out.mkdir(parents=True, exist_ok=True)
    sha = sh(["git", "rev-parse", "HEAD"], root).strip()
    verdict: dict = {"sha": sha, "asked": ask, "complete": False, "results": {c: {} for c in ask["tests"]}}

    def write() -> None:
        (out / "verdict.json").write_text(json.dumps(verdict, indent=1) + "\n")

    write()
    ends = time.monotonic() + RUN_BUDGET_S
    for crate, tests in ask["tests"].items():
        for check in ask["checks"]:
            print(f"{crate}: {' '.join(command(crate, check, tests))}", flush=True)
            entry = run_check(crate, check, tests, root, out, ends - time.monotonic())
            print(f"{crate}: {check} {entry['status']}", flush=True)
            verdict["results"][crate][check] = entry
            write()
    verdict["complete"] = True
    write()
    status, lines = judge(verdict, sha, ask)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        title = {0: "passed", 1: "FAILED", 2: "no usable verdict"}[status]
        text = "\n".join(lines).replace("```", "'''")
        Path(summary).write_text(f"## Not a gate: {title}\n\nA green run only says that the checks ran.\n\n"
                                 f"```text\n{text}\n```\n")
    return 0


# ── the verdict ──


def judge(verdict: object, sha: str, ask: dict) -> tuple[int, list[str]]:
    """The exit status a verdict means for `sha` and `ask`, and what to print. Only a complete verdict of this very
    commit and these very checks, each one saying `passed`, is a pass."""
    if not isinstance(verdict, dict):
        return 2, ["the verdict is not readable"]
    if verdict.get("complete") is not True:
        return 2, ["the verdict is unfinished: the run stopped in the middle"]
    if verdict.get("sha") != sha:
        return 2, [f"the verdict is of {verdict.get('sha')}, not of the pushed {sha}"]
    if verdict.get("asked") != ask:
        return 2, [f"the verdict is of other checks: {json.dumps(verdict.get('asked'))}"]
    status, lines = 0, []
    results = verdict.get("results")
    for crate in ask["tests"]:
        for check in ask["checks"]:
            by_check = results.get(crate) if isinstance(results, dict) else None
            entry = by_check.get(check) if isinstance(by_check, dict) else None
            said = entry.get("status") if isinstance(entry, dict) else None
            if said not in ("passed", "failed", "cut"):
                status = 2
                lines.append(f"{crate}: {check} has no result")
                continue
            counts = ""
            if "passed" in entry:
                counts = f" ({entry['passed']} passed, {entry.get('failed')} failed, {entry.get('ignored')} ignored)"
            lines.append(f"{crate}: {check} {said}{counts}")
            if said != "passed":
                status = 2 if said == "cut" else max(status, 1)
                lines += [f"  FAILED {name}" for name in entry.get("failing", [])]
                lines += ["\n".join("  " + line for line in str(text).splitlines())
                          for text in entry.get("details", [])]
    return status, lines


# ── from the branch ──


def sh(args: list[str], root: Path, limit: float = 120) -> str:
    """The output of a command, or a [`Problem`] naming it with what it said."""
    try:
        done = subprocess.run(args, cwd=root, capture_output=True, text=True, check=False, timeout=limit,
                              stdin=subprocess.DEVNULL)
    except subprocess.TimeoutExpired:
        raise Problem(f"`{' '.join(args[:3])}` did not end within {limit:.0f} s") from None
    except OSError as e:
        raise Problem(f"`{args[0]}` cannot run: {e.strerror}") from None
    if done.returncode:
        raise Problem(f"`{' '.join(args[:3])}` failed: {(done.stderr or done.stdout).strip()}")
    return done.stdout


def try_branch(root: Path, name: str | None) -> str:
    """`try/<name>`, by default named as the checked out branch."""
    name = name or sh(["git", "branch", "--show-current"], root).strip()
    if not name:
        raise Problem("no branch is checked out; pass --name")
    branch = name if name.startswith(PREFIX) else PREFIX + name
    sh(["git", "check-ref-format", "--branch", branch], root)
    return branch


def push(root: Path, branch: str) -> None:
    try:
        sh(["git", "push", "origin", f"HEAD:refs/heads/{branch}"], root, 1800)
    except Problem as e:
        hint = ""
        if "non-fast-forward" in str(e) or "fetch first" in str(e):
            hint = f"\n{branch} holds commits this branch does not (a rebase?): pass --name for a new one"
        raise Problem(f"{e}{hint}") from None


def look(root: Path, ends: float, what: str, ask) -> dict:
    """Asks GitHub until `ask` gives an answer; a few failed looks in a row, or the end of the wait, give up."""
    errors = 0
    while True:
        try:
            found = ask()
            errors = 0
            if found is not None:
                return found
        except (Problem, ValueError) as e:
            errors += 1
            if errors >= POLL_ERRORS:
                raise Problem(f"{what}: {errors} looks in a row failed, the last: {e}") from None
        if time.monotonic() >= ends:
            raise Problem(f"{what}: not within the wait (--wait-minutes)")
        time.sleep(min(POLL_S, max(0.0, ends - time.monotonic())))


def start(root: Path, branch: str, sha: str, ask: dict, checks: str, tests: list[str], ends: float) -> dict:
    """Starts the workflow on `branch` and finds the run: its title holds a label only this call knows, since
    starting one returns no id."""
    label = secrets.token_hex(6)
    fields = [f"crates={' '.join(ask['tests'])}", f"checks={checks}", f"tests={' '.join(tests)}", f"label={label}"]
    sh(["gh", "workflow", "run", WORKFLOW, "--ref", branch, *(a for f in fields for a in ("-f", f))], root)

    def found() -> dict | None:
        listed = json.loads(sh(["gh", "api", "-X", "GET", f"repos/{{owner}}/{{repo}}/actions/workflows/{WORKFLOW}/runs",
                                "-f", "event=workflow_dispatch", "-f", f"branch={branch}", "-F", "per_page=30"], root))
        return next((r for r in listed["workflow_runs"] if f"[{label}]" in r["display_title"]), None)

    run = look(root, min(ends, time.monotonic() + 300), "the run just started", found)
    if run["head_sha"] != sha:
        raise Problem(f"the run is of {run['head_sha']}, not of the pushed {sha}: {run['html_url']}")
    return run


def verdict_of(root: Path, run_id: int, ends: float) -> tuple[object, Path]:
    """Waits for the run and downloads its verdict and logs."""

    def done() -> dict | None:
        run = json.loads(sh(["gh", "api", f"repos/{{owner}}/{{repo}}/actions/runs/{run_id}"], root))
        return run if run["status"] == "completed" else None

    run = look(root, ends, f"run {run_id}", done)
    if run["conclusion"] != "success":
        raise Problem(f"the run ended as {run['conclusion']}, so it gives no verdict: {run['html_url']}")
    out = root / "target/branch-check" / str(run_id)
    shutil.rmtree(out, ignore_errors=True)
    out.mkdir(parents=True)
    sh(["gh", "run", "download", str(run_id), "-n", ARTIFACT, "-D", str(out)], root, 600)
    try:
        return json.loads((out / "verdict.json").read_text()), out
    except (OSError, ValueError) as e:
        raise Problem(f"the run left no readable verdict ({e}): {run['html_url']}") from None


def check_branch(args: argparse.Namespace, root: Path) -> int:
    ask = asked(root, args.crates, args.only or "both", args.test)
    ends = time.monotonic() + args.wait_minutes * 60
    sha = sh(["git", "rev-parse", "HEAD"], root).strip()
    dirty = bool(sh(["git", "status", "--porcelain", "--untracked-files=no"], root).strip())
    if args.run is None:
        try:
            sh(["git", "cat-file", "-e", f"HEAD:{WORKFLOW_PATH}"], root)
        except Problem:
            raise Problem(f"this branch has no {WORKFLOW_PATH}: merge origin/main first") from None
        branch = try_branch(root, args.name)
        push(root, branch)
        run = start(root, branch, sha, ask, args.only or "both", args.test, ends)
        run_id = run["id"]
        print(f"{branch} at {sha}: {run['html_url']}\n(to read it later: the same command with --run {run_id})", flush=True)
    else:
        run_id = args.run
    verdict, out = verdict_of(root, run_id, ends)
    status, lines = judge(verdict, sha, ask)
    print("\n".join(lines))
    print(f"logs: {out}")
    if dirty:
        print("note: uncommitted changes were not part of it")
    said = {0: "passed", 1: "FAILED", 2: "NO VERDICT"}[status]
    print(f"branch check {said} for {sha} (not a gate: CI on the pull request runs everything)")
    return status


def refuse_try(head_ref: str) -> int:
    if not head_ref:
        print("HEAD_REF is empty: the pull request's branch is unknown", file=sys.stderr)
        return 1
    if head_ref.startswith(PREFIX):
        print(f"{head_ref} is a branch for checks before a pull request (tools/branch_check.py), pushed without clippy: "
              f"push the work under a name outside {PREFIX} and open the pull request from that", file=sys.stderr)
        return 1
    return 0


# ── for the push hook | #1107 ──

# The same bytes at the pushed commit as on origin/main, or its verdict counts for nothing: the workflow, and this
# tool, which runs the checks there and writes the verdict.
TRUSTED = (WORKFLOW_PATH, "tools/branch_check.py")
# What all calls to GitHub for one push share; then the hook's own clippy starts. And the most runs one commit may have.
HOSTED_BUDGET_S = 60.0
HOSTED_RUNS = 20


def repository(root: Path) -> str:
    """`owner/name` of origin on GitHub."""
    url = sh(["git", "remote", "get-url", "origin"], root).strip()
    short = re.fullmatch(r"git@github\.com:(.+)", url)
    parts = urlsplit(url)
    path = short[1] if short else parts.path if parts.scheme in ("https", "ssh") and parts.hostname == "github.com" else ""
    found = re.fullmatch(r"/?([\w.-]+/[\w.-]+?)(?:\.git)?/?", path)
    if not found:
        raise Problem("origin is no GitHub repository")
    return found[1]


def hosted_clippy(root: Path, sha: str, crates: list[str]) -> dict[str, str]:
    """Each of `crates` with the run that says its clippy passed at `sha`; a [`Problem`] when one has none, or when
    anything about a run of this commit is missing, unreadable or unsure.

    `sha` is the clean checkout's HEAD, since the hook reads the crates from the checkout. Several runs of the one commit
    may cover the crates between them (zn-server has a run of its own), and a failed clippy in any of them refuses."""
    ends = time.monotonic() + HOSTED_BUDGET_S

    def ask(args: list[str]) -> str:
        left = ends - time.monotonic()
        if left <= 0:
            raise Problem(f"GitHub did not answer within {HOSTED_BUDGET_S:.0f} s")
        return sh(args, root, left)

    known = members(root)
    strange = [c for c in crates if c not in known]
    if strange or not crates:
        raise Problem(f"{', '.join(strange) or 'nothing'} is no list of the workspace's crates")
    if not re.fullmatch(r"[0-9a-f]{40}", sha) or sh(["git", "rev-parse", "HEAD"], root).strip() != sha:
        raise Problem("the pushed commit is not the checkout's HEAD")
    if sh(["git", "status", "--porcelain", "--untracked-files=no"], root).strip():
        raise Problem("the checkout has uncommitted changes")
    for path in TRUSTED:
        ours, theirs = (sh(["git", "rev-parse", f"{rev}:{path}"], root) for rev in (sha, "origin/main"))
        if ours != theirs:
            raise Problem(f"{path} is not the one of origin/main")
    here = repository(root)
    passed: dict[str, str] = {}
    try:
        listed = json.loads(ask(["gh", "api", "-X", "GET", f"repos/{here}/actions/workflows/{WORKFLOW}/runs",
                                 "-f", f"head_sha={sha}", "-f", "status=completed", "-F", f"per_page={HOSTED_RUNS}"]))
        if listed["total_count"] != len(listed["workflow_runs"]):
            raise Problem("it has more runs than are read")
        for run in listed["workflow_runs"]:
            if run["conclusion"] != "success":
                continue  # a run that broke left no verdict
            if (run["head_sha"], run["path"], run["event"], run["status"], run["run_attempt"]) \
                    != (sha, WORKFLOW_PATH, "workflow_dispatch", "completed", 1) \
                    or {run["repository"]["full_name"], run["head_repository"]["full_name"]} != {here}:
                raise Problem(f"{run['html_url']} is no first run by hand of {WORKFLOW_PATH} in {here} at this commit")
            with tempfile.TemporaryDirectory() as tmp:
                ask(["gh", "run", "download", str(int(run["id"])), "-R", here, "-n", ARTIFACT, "-D", tmp])
                verdict = json.loads((Path(tmp) / "verdict.json").read_text())
            if verdict["sha"] != sha or verdict["complete"] is not True:
                raise Problem(f"the verdict of {run['html_url']} is unfinished or of another commit")
            if "clippy" not in verdict["asked"]["checks"]:
                continue
            for crate in verdict["asked"]["tests"]:
                said = verdict["results"][crate]["clippy"]["status"]
                if said == "failed" and crate in crates:
                    raise Problem(f"clippy of {crate} failed in {run['html_url']}")
                if said == "passed":
                    passed[crate] = run["html_url"]
    except (OSError, ValueError, KeyError, TypeError, AttributeError) as e:
        raise Problem(f"what GitHub has for it is not readable ({type(e).__name__}: {e})") from None
    missing = [c for c in crates if c not in passed]
    if missing:
        raise Problem(f"no finished run says that clippy passed for {', '.join(missing)}")
    return {c: passed[c] for c in crates}


def answer_hook(root: Path, sha: str, crates: list[str]) -> int:
    """The hook takes only the whole first line with its own sha for a yes, so a tool that ends well without having
    looked never skips clippy."""
    try:
        runs = hosted_clippy(root, sha, crates)
    except Problem as e:
        print(f"no hosted verdict stands in for it: {e}")
        return 2
    print(f"hosted clippy passed for {sha}: {' '.join(runs)}")
    print("\n".join(dict.fromkeys(runs.values())))
    return 0


def main(argv: list[str]) -> int:
    def wait_minutes(text: str) -> int:
        if not re.fullmatch(r"[0-9]{1,3}", text) or not 1 <= int(text) <= 360:
            raise argparse.ArgumentTypeError("1 to 360")
        return int(text)

    parser = argparse.ArgumentParser(description="Clippy and the tests of named crates on a hosted runner, before the "
                                     "pull request. Not a gate. Exit status: 0 passed, 1 failed, 2 no verdict.")
    parser.add_argument("crates", nargs="*", help="workspace crates to check")
    parser.add_argument("--only", choices=("clippy", "tests"), help="one of the two (default: both)")
    parser.add_argument("--test", action="append", default=[], metavar="TARGET",
                        help="only this test target (a file of tests/, or lib for the unit tests); repeatable")
    parser.add_argument("--name", help="push to try/NAME (default: the branch's own name)")
    parser.add_argument("--wait-minutes", type=wait_minutes, default=60, help="give up after this long (60, 1 to 360)")
    parser.add_argument("--run", type=int, metavar="ID", help="read this run of the same HEAD instead of starting one")
    parser.add_argument("--runner", type=Path, metavar="DIR", help="on the runner: run the checks, write DIR/verdict.json")
    parser.add_argument("--hosted-clippy", metavar="SHA", help="for the push hook: whether finished runs say that "
                        "clippy passed for these crates at this commit")
    parser.add_argument("--pull-request", action="store_true", help="in CI: refuse a pull request from try/")
    parser.add_argument("--self-test", action="store_true", help="check this tool")
    args = parser.parse_args(argv)
    try:
        if args.self_test:
            self_test()
            return 0
        if args.pull_request:
            return refuse_try(os.environ.get("HEAD_REF", ""))
        if args.runner:
            return runner(args.runner, REPO)
        if args.hosted_clippy is not None:
            return answer_hook(REPO, args.hosted_clippy, args.crates)
        return check_branch(args, REPO)
    except Problem as e:
        print(f"branch check: NO VERDICT: {e}", file=sys.stderr)
        return 2


# ── self-test ──

CLIPPY_LOG = """\
    Checking zn-b v0.1.0 (/w/crates/b)
error: unused variable: `x`
 --> crates/b/src/lib.rs:1:5
  |
1 | let x = 1;
  |     ^ help: prefix it with an underscore

error: could not compile `zn-b` (lib) due to 1 previous error
warning: build failed, waiting for other jobs to finish...
error: unused variable: `x`
 --> crates/b/src/lib.rs:1:5
  |
1 | let x = 1;
  |     ^ help: prefix it with an underscore

error: could not compile `zn-b` (lib test) due to 1 previous error
"""
TEST_LOG = """\
   Compiling zn-b v0.1.0 (/w/crates/b)
     Running unittests src/lib.rs (target/debug/deps/zn_b-1)

running 2 tests
test tests::fine ... ok
test tests::broken ... FAILED

failures:

---- tests::broken stdout ----
thread 'tests::broken' panicked at crates/b/src/lib.rs:9:5:
left: 1, right: 2

failures:
    tests::broken

test result: FAILED. 1 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

     Running tests/files.rs (target/debug/deps/files-1)

running 3 tests
test result: ok. 2 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.00s

   Doc-tests zn_b

running 1 test
test crates/b/src/lib.rs - f (line 3) ... FAILED

failures:
    crates/b/src/lib.rs - f (line 3)

test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s

error: 2 targets failed:
"""
GOOD_LOG = ("     Running unittests src/lib.rs (target/x)\ntest result: ok. 4 passed; 0 failed; 0 ignored; 0 measured\n")

# Stands in for cargo: what it prints and how it ends come from files beside it, by check.
FAKE_CARGO = """\
#!/usr/bin/env python3
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
with open(here + "/cargo-calls", "a") as calls:
    calls.write(json.dumps(sys.argv[1:] + [os.environ.get("CARGO_TERM_COLOR")]) + "\\n")
say, code, wait = json.load(open(here + "/cargo.json"))[sys.argv[1]]
print(say, flush=True)
time.sleep(wait)
sys.exit(code)
"""
# Stands in for gh: starts, lists, shows and downloads one run, as gh.json beside it says.
FAKE_GH = """\
#!/usr/bin/env python3
import json, os, sys
here = os.path.dirname(os.path.abspath(__file__))
plan, a = json.load(open(here + "/gh.json")), sys.argv[1:]
state = here + "/gh-state"
if a[:2] == ["workflow", "run"]:
    json.dump(a, open(state, "w"))
elif a[0] == "api" and a[-1].endswith("/runs/77"):
    looks = here + "/gh-looks"
    n = len(open(looks).read()) if os.path.exists(looks) else 0
    open(looks, "a").write("x")
    if n < plan.get("broken_looks", 0):
        sys.exit("HTTP 502")
    print(json.dumps({"status": "completed" if n >= plan.get("busy", 1) else "in_progress",
                      "conclusion": plan.get("conclusion", "success"), "html_url": "https://example.test/77"}))
elif a[0] == "api":
    started = json.load(open(state))
    label = next(f[6:] for f in started if f.startswith("label="))
    print(json.dumps({"workflow_runs": [
        {"id": 76, "display_title": "not a gate [000000000000]", "head_sha": "0", "html_url": "u"},
        {"id": 77, "display_title": f"not a gate [{label}]", "head_sha": plan["sha"], "html_url": "https://example.test/77"}]}))
elif a[:2] == ["run", "download"]:
    if plan.get("verdict") is None:
        sys.exit("no artifact matches any of the names")
    open(a[a.index("-D") + 1] + "/verdict.json", "w").write(plan["verdict"])
else:
    sys.exit(f"unexpected gh call {a}")
"""


def made_up_workspace(root: Path) -> None:
    (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/a", "crates/b"]\n')
    for name, tests in (("a", []), ("b", ["files", "observe"])):
        (root / f"crates/{name}/src").mkdir(parents=True)
        (root / f"crates/{name}/tests/big").mkdir(parents=True)
        (root / f"crates/{name}/Cargo.toml").write_text(f'[package]\nname = "zn-{name}"\n')
        (root / f"crates/{name}/src/lib.rs").write_text("")
        for test in tests:
            (root / f"crates/{name}/tests/{test}.rs").write_text("")
    (root / "crates/b/tests/big/main.rs").write_text("")


def self_test_reading() -> None:
    """The logs and the verdict."""
    found = findings(CLIPPY_LOG)
    assert len(found) == 1 and found[0].startswith("error: unused variable") and "underscore" in found[0], found
    report = test_report(TEST_LOG)
    assert (report["binaries"], report["passed"], report["failed"], report["ignored"]) == (3, 3, 2, 1), report
    assert report["failing"] == ["src/lib.rs: tests::broken", "doc tests of zn_b: crates/b/src/lib.rs - f (line 3)"], report
    assert len(report["details"]) == 1 and "left: 1, right: 2" in report["details"][0], report
    assert findings(TEST_LOG) == [], findings(TEST_LOG)

    ask = {"checks": ["clippy", "tests"], "tests": {"zn-a": [], "zn-b": ["files"]}}
    passed = {"clippy": {"status": "passed"}, "tests": {"status": "passed", "passed": 2, "failed": 0, "ignored": 0}}

    def verdict(**changes: object) -> dict:
        return {"sha": "s", "asked": ask, "complete": True, "results": {"zn-a": passed, "zn-b": passed}, **changes}

    status, lines = judge(verdict(), "s", ask)
    assert status == 0 and len(lines) == 4, (status, lines)
    bad = {"status": "failed", "failing": ["tests/files.rs: x"], "details": ["error: y"]}
    # A cut check leaves no answer, whether it comes before a failed one or after it, and both are still printed.
    cut = {"status": "cut", "details": ["cut: no time left"]}
    for one, other in (({**passed, "tests": cut}, passed), ({**passed, "clippy": cut}, {**passed, "tests": bad}),
                       ({**passed, "tests": bad}, {**passed, "clippy": cut})):
        status, lines = judge(verdict(results={"zn-a": one, "zn-b": other}), "s", ask)
        assert status == 2 and "  cut: no time left" in lines, (status, lines)
        assert ("tests failed" in "\n".join(lines)) is (bad in (*one.values(), *other.values())), lines
    status, lines = judge(verdict(results={"zn-a": passed, "zn-b": {**passed, "tests": bad}}), "s", ask)
    assert status == 1 and "  FAILED tests/files.rs: x" in lines and "  error: y" in lines, (status, lines)
    # Nothing missing, unfinished or about something else reads as a pass, nor as a mere failure.
    for broken in (None, [], {}, verdict(complete=False), verdict(complete="yes"), verdict(sha="t"), verdict(sha=None),
                   verdict(asked={**ask, "checks": ["clippy"]}), verdict(results=None), verdict(results={"zn-a": passed}),
                   verdict(results={"zn-a": passed, "zn-b": {"clippy": passed["clippy"]}}),
                   verdict(results={"zn-a": passed, "zn-b": {**passed, "tests": {"status": "skipped"}}}),
                   verdict(results={"zn-a": {**passed, "clippy": bad}, "zn-b": {}})):
        assert judge(broken, "s", ask)[0] == 2, broken


def self_test_asked(root: Path) -> None:
    got = asked(root, ["zn-b", "zn-a", "zn-b"], "both", [])
    assert got == {"checks": ["clippy", "tests"], "tests": {"zn-b": [], "zn-a": []}}, got
    got = asked(root, ["zn-b"], "tests", ["observe", "lib", "big"])
    assert got["tests"] == {"zn-b": ["big", "lib", "observe"]}, got
    for crates, checks, tests, said in (
            ([], "both", [], "at least one"), (["zn-c"], "both", [], "no crate"), (["zn-a;id"], "both", [], "no crate"),
            (["--workspace"], "both", [], "no crate"), (["a"], "both", [], "no crate"), (["zn-a"], "all", [], "one of"),
            (["zn-a"], "", [], "one of"), (["zn-b"], "clippy", ["files"], "not asked for"),
            (["zn-b"], "tests", ["$(id)"], "no test target"), (["zn-b"], "tests", ["--ignored"], "no test target"),
            (["zn-b"], "tests", ["../x"], "no test target"), (["zn-b"], "tests", ["files", "gone"], "target gone"),
            (["zn-a", "zn-b"], "tests", ["files"], "zn-a has none")):
        try:
            asked(root, crates, checks, tests)
        except Problem as e:
            assert said in str(e), (crates, checks, tests, str(e))
        else:
            raise AssertionError(f"not refused: {crates} {checks} {tests}")
    assert command("zn-b", "tests", ["files", "lib"])[-3:] == ["--test", "files", "--lib"]
    # This repository's own: the crates with long tests name their targets.
    real = members(REPO)
    assert {"zn-server", "zn-files"} <= set(real) and {"files", "lib"} <= targets_of(real["zn-server"]), sorted(real)


def self_test_runner(root: Path, fakes: Path) -> None:
    global RUN_BUDGET_S
    out, budget = root / "out", RUN_BUDGET_S
    sha = sh(["git", "rev-parse", "HEAD"], root).strip()

    def run(clippy: tuple, tests: tuple, names: str = "") -> dict:
        shutil.rmtree(out, ignore_errors=True)
        (fakes / "cargo-calls").unlink(missing_ok=True)
        (fakes / "cargo.json").write_text(json.dumps({"clippy": clippy, "test": tests}))
        os.environ.update(CRATES=" zn-b ", CHECKS="both", TESTS=names, GITHUB_STEP_SUMMARY=str(fakes / "summary"))
        assert runner(out, root) == 0, "a failed check never ends the run red"
        verdict = json.loads((out / "verdict.json").read_text())
        assert verdict["complete"] is True and verdict["sha"] == sha, verdict
        return verdict

    def status(verdict: dict) -> int:
        return judge(verdict, sha, verdict["asked"])[0]

    good = run(("Finished", 0, 0), (GOOD_LOG, 0, 0), "lib")
    assert status(good) == 0 and good["results"]["zn-b"]["tests"]["passed"] == 4, good
    assert "Not a gate: passed" in (fakes / "summary").read_text()
    calls = [json.loads(line) for line in (fakes / "cargo-calls").read_text().splitlines()]
    assert calls == [[*command("zn-b", c, ["lib"])[1:], "never"] for c in ("clippy", "tests")], calls
    warned = run((CLIPPY_LOG, 101, 0), (GOOD_LOG, 0, 0))
    entry = warned["results"]["zn-b"]["clippy"]
    assert status(warned) == 1 and entry["status"] == "failed" and len(entry["details"]) == 1, warned
    assert "Not a gate: FAILED" in (fakes / "summary").read_text()
    broke = run(("", 0, 0), (TEST_LOG, 101, 0))
    assert status(broke) == 1 and len(broke["results"]["zn-b"]["tests"]["failing"]) == 2, broke
    # A green exit that ran nothing, or less than was named, is a failure; so is a silent red one.
    for names, log, code in (("", "", 0), ("files observe", GOOD_LOG, 0), ("", "", 101)):
        quiet = run(("", 0, 0), (log, code, 0), names)
        assert status(quiet) == 1 and quiet["results"]["zn-b"]["tests"]["details"], (names, quiet)
    # A hung check is cut when the run's time is up and the one after it is not run; the verdict is still whole.
    RUN_BUDGET_S = 1
    try:
        hung = run(("test slow has been running for over 60 seconds", 0, 600), (GOOD_LOG, 0, 0))
    finally:
        RUN_BUDGET_S = budget
    said = {c: e["details"][-1] for c, e in hung["results"]["zn-b"].items()}
    assert status(hung) == 2 and "cut" in said["clippy"] and "not run" in said["tests"], hung
    assert "test slow has been running" in hung["results"]["zn-b"]["clippy"]["details"][-2], "a cut check shows its end"
    assert "Not a gate: no usable verdict" in (fakes / "summary").read_text()
    # An input that names nothing of the workspace is an error of the run, before anything runs.
    os.environ["CRATES"] = "zn-b $(id)"
    (fakes / "cargo-calls").unlink(missing_ok=True)
    try:
        runner(out, root)
    except Problem:
        pass
    else:
        raise AssertionError("an unknown crate was not refused on the runner")
    assert not (fakes / "cargo-calls").exists()


def self_test_branch(root: Path, fakes: Path) -> None:
    sha = sh(["git", "rev-parse", "HEAD"], root).strip()
    ask = asked(root, ["zn-b"], "clippy", [])
    good = {"sha": sha, "asked": ask, "complete": True, "results": {"zn-b": {"clippy": {"status": "passed"}}}}
    bad = {**good, "results": {"zn-b": {"clippy": {"status": "failed", "details": ["error: y"]}}}}

    def check(*extra: str, wait: float = 1.0, **plan: object) -> int | str:
        """The exit status, or what stood in the way."""
        for name in ("gh-state", "gh-looks"):
            (fakes / name).unlink(missing_ok=True)
        (fakes / "gh.json").write_text(json.dumps({"sha": sha, "verdict": json.dumps(good), **plan}))
        run = int(extra[extra.index("--run") + 1]) if "--run" in extra else None
        args = argparse.Namespace(crates=["zn-b"], only="clippy", test=[], name=None, wait_minutes=wait, run=run)
        try:
            return check_branch(args, root)
        except Problem as e:
            return str(e)

    assert check() == 0
    started = json.loads((fakes / "gh-state").read_text())
    assert started[2:5] == [WORKFLOW, "--ref", "try/feat/x"] and "crates=zn-b" in started, started
    assert sh(["git", "ls-remote", "origin", "refs/heads/try/feat/x"], root).split()[0] == sha
    assert check(verdict=json.dumps(bad)) == 1
    assert check(verdict=json.dumps({**good, "sha": "0" * 40})) == 2
    assert check(verdict=json.dumps({**good, "complete": False})) == 2
    assert check(broken_looks=POLL_ERRORS - 1, busy=POLL_ERRORS) == 0, "a few failed looks are only looks"
    for plan, said in (({"verdict": None}, "no artifact"), ({"verdict": "{"}, "no readable verdict"),
                       ({"conclusion": "failure"}, "ended as failure"), ({"conclusion": "cancelled"}, "ended as cancelled"),
                       ({"sha": "0" * 40}, "not of the pushed"), ({"broken_looks": 99}, "looks in a row failed"),
                       ({"busy": 10**6, "wait": 0.005}, "not within the wait")):
        got = check(**plan)
        assert isinstance(got, str) and said in got, (plan, got)
    # A run started before is read without a push or a start.
    assert check("--run", "77") == 0 and not (fakes / "gh-state").exists()
    # A rebased branch never overwrites what was pushed.
    sh(["git", "commit", "-q", "--amend", "--no-verify", "-m", "other"], root)
    got = check()
    assert isinstance(got, str) and "--name" in got, got
    sh(["git", "checkout", "-q", "--detach"], root)
    got = check()
    assert isinstance(got, str) and "no branch is checked out" in got, got
    assert try_branch(root, "try/y") == "try/y" and try_branch(root, "y") == "try/y"
    for name in ("a b", "a..b", "x:y"):
        try:
            try_branch(root, name)
        except Problem:
            continue
        raise AssertionError(f"{name!r} passed as a branch name")
    # Without the workflow on the branch GitHub could start nothing.
    sh(["git", "rm", "-q", WORKFLOW_PATH], root)
    sh(["git", "commit", "-q", "--no-verify", "-m", "gone"], root)
    got = check()
    assert isinstance(got, str) and "merge origin/main first" in got, got


# Stands in for gh as the push hook's question uses it: lists the runs of hosted.json and downloads their verdicts.
FAKE_HOSTED_GH = """\
#!/usr/bin/env python3
import json, os, sys, time
here = os.path.dirname(os.path.abspath(__file__))
plan, a = json.load(open(here + "/hosted.json")), sys.argv[1:]
time.sleep(plan.get("wait", 0))
if plan.get("down"):
    sys.exit("error connecting to api.github.com")
if a[:4] == ["api", "-X", "GET", "repos/o/r/actions/workflows/branch-check.yml/runs"] and "head_sha=" + plan["sha"] in a:
    print(plan.get("listing") or json.dumps({"total_count": plan.get("total", len(plan["runs"])),
                                             "workflow_runs": [r["run"] for r in plan["runs"]]}))
elif a[:2] == ["run", "download"] and a[3:7] == ["-R", "o/r", "-n", "branch-check"]:
    verdict = next(r["verdict"] for r in plan["runs"] if str(r["run"]["id"]) == a[2])
    if verdict is None:
        sys.exit("no artifact matches any of the names")
    open(a[a.index("-D") + 1] + "/verdict.json", "w").write(verdict)
else:
    sys.exit(f"unexpected gh call {a}")
"""


def self_test_hosted(root: Path, fakes: Path) -> None:
    """The hook's question: each condition alone turns a yes into a no, and a no always says why."""
    global HOSTED_BUDGET_S
    import contextlib
    import io

    (root / "tools").mkdir()
    (root / TRUSTED[1]).write_text("# the tool\n")
    (root / WORKFLOW_PATH).parent.mkdir(parents=True, exist_ok=True)
    (root / WORKFLOW_PATH).write_text("on:\n  workflow_dispatch:\n")

    def commit() -> str:
        sh(["git", "add", "."], root)
        sh(["git", "commit", "-q", "--allow-empty", "--no-verify", "-m", "c"], root)
        return sh(["git", "rev-parse", "HEAD"], root).strip()

    sh(["git", "update-ref", "refs/remotes/origin/main", commit()], root)
    sh(["git", "remote", "set-url", "origin", "https://github.com/o/r.git"], root)
    (root / "crates/a/src/lib.rs").write_text("// work\n")
    sha = commit()

    def made(crates: str, number: int = 1, checks: str = "both", said: str = "passed", run: dict | None = None,
             **changes: object) -> dict:
        """One run and its verdict over `crates`, their tests failed, which is not the hook's business."""
        ask = {"checks": CHECKS[checks], "tests": {c: [] for c in crates.split()}}
        results = {c: {k: {"status": said if k == "clippy" else "failed"} for k in ask["checks"]} for c in ask["tests"]}
        return {"run": {"id": number, "head_sha": sha, "path": WORKFLOW_PATH, "event": "workflow_dispatch",
                        "run_attempt": 1, "status": "completed", "conclusion": "success",
                        "html_url": f"https://example.test/{number}",
                        "repository": {"full_name": "o/r"}, "head_repository": {"full_name": "o/r"}, **(run or {})},
                "verdict": json.dumps({"sha": sha, "asked": ask, "complete": True, "results": results, **changes})}

    def answer(*runs: dict, crates: str = "zn-a zn-b", at: str = "", **plan: object) -> str:
        """What the tool prints; its exit status must agree."""
        at = at or sha
        (fakes / "hosted.json").write_text(json.dumps({"sha": sha, "runs": runs, **plan}))
        with contextlib.redirect_stdout(io.StringIO()) as out:
            code = answer_hook(root, at, crates.split())
        yes = out.getvalue().startswith(f"hosted clippy passed for {at}: {crates}\n")
        assert code == (0 if yes else 2) and (yes or out.getvalue().startswith("no hosted verdict")), out.getvalue()
        return "yes" if yes else out.getvalue()

    both = made("zn-a zn-b")
    for runs in ([both], [made("zn-a zn-b", checks="clippy")], [made("zn-a"), made("zn-b", 2)],
                 [made("zn-a zn-b", 2, checks="tests"), both], [made("zn-a", 2, run={"conclusion": "failure"}), both]):
        assert answer(*runs) == "yes", runs
    assert answer(both, crates="zn-a") == "yes"
    assert answer(made("zn-a"), made("zn-b", 2, said="failed"), crates="zn-a") == "yes", "a crate the push does not need"
    other = "0" * 40
    for runs, said in (
            ([], "no finished run"), ([made("zn-a")], "passed for zn-b"),
            ([made("zn-a zn-b", checks="tests")], "passed for zn-a, zn-b"),
            ([made("zn-a zn-b", said="failed")], "zn-a failed"),
            ([made("zn-a zn-b", said="cut")], "passed for zn-a, zn-b"),
            ([both, made("zn-b", 2, said="failed")], "zn-b failed"),
            ([made("zn-b", 2, said="failed"), both], "zn-b failed"),
            ([made("zn-a zn-b", sha=other)], "another commit"),
            ([made("zn-a zn-b", complete=False)], "unfinished"),
            ([made("zn-a zn-b", results={})], "not readable"), ([made("zn-a zn-b", asked=None)], "not readable"),
            ([made("zn-a zn-b", results={"zn-a": {"clippy": {"status": "passed"}}, "zn-b": {}})], "not readable"),
            ([{**both, "verdict": None}], "no artifact"), ([{**both, "verdict": "{"}], "not readable"),
            ([{**both, "verdict": "[]"}], "not readable"),
            *(([made("zn-a zn-b", run=run)], "no first run by hand") for run in (
                {"head_sha": other}, {"path": ".github/workflows/ci.yml"}, {"event": "pull_request"},
                {"run_attempt": 2}, {"status": "in_progress"}, {"head_repository": {"full_name": "x/r"}},
                {"repository": {"full_name": "x/r"}})),
            ([made("zn-a zn-b", run={"head_repository": None})], "not readable"),
            ([made("zn-a zn-b", run={"conclusion": "cancelled"})], "no finished run")):
        got = answer(*runs)
        assert said in got, (runs, got)
    for plan, said in (({"down": True}, "error connecting"), ({"total": 2}, "more runs"),
                       ({"listing": "<html>"}, "not readable"), ({"listing": "{}"}, "not readable"),
                       ({"at": other}, "not the checkout's HEAD"),
                       ({"at": sha[:12]}, "not the checkout's HEAD"), ({"crates": "--workspace"}, "no list"),
                       ({"crates": "zn-a zn-none"}, "zn-none is no list"), ({"crates": ""}, "no list")):
        got = answer(both, **plan)
        assert said in got, (plan, got)
    budget, HOSTED_BUDGET_S = HOSTED_BUDGET_S, 0.3
    try:
        assert "did not end within" in answer(both, wait=5)
        HOSTED_BUDGET_S = 0.0
        assert "did not answer within" in answer(both)
    finally:
        HOSTED_BUDGET_S = budget
    # The checkout is not what was pushed.
    (root / "crates/a/src/lib.rs").write_text("// more\n")
    assert "uncommitted changes" in answer(both)
    sh(["git", "checkout", "-q", "--", "."], root)
    assert answer(both) == "yes"
    # A commit whose workflow or tool is not main's wrote its verdict by rules of its own.
    for path in TRUSTED:
        kept = (root / path).read_text()
        for change in ((root / path).unlink, lambda path=path: (root / path).write_text("# changed\n")):
            change()
            sha = commit()
            got = answer(made("zn-a zn-b"))
            assert got != "yes" and path in got, got
        (root / path).write_text(kept)
        sha = commit()
        assert answer(made("zn-a zn-b")) == "yes", "the same bytes again"
    sh(["git", "update-ref", "-d", "refs/remotes/origin/main"], root)
    assert answer(made("zn-a zn-b")) != "yes", "nothing to compare with"
    for url, name in (("git@github.com:o/r.git", "o/r"), ("ssh://git@github.com/o/r", "o/r"),
                      ("https://t@github.com/o/r/", "o/r"), ("https://github.com.example.test/o/r", None),
                      ("https://example.test/github.com/o/r", None), ("/tmp/o/r", None)):
        sh(["git", "remote", "set-url", "origin", url], root)
        try:
            assert repository(root) == name, url
        except Problem:
            assert name is None, url


def self_test() -> None:
    global POLL_S
    import contextlib
    import io

    self_test_reading()
    with contextlib.redirect_stderr(io.StringIO()) as said:
        assert [refuse_try(r) for r in ("feat/x", "trying/x", "feat/try/x", "try/x", "try/feat/y", "")] == [0, 0, 0, 1, 1, 1]
        assert main(["zn-none"]) == 2
    assert "pushed without clippy" in said.getvalue() and "NO VERDICT" in said.getvalue(), said.getvalue()
    # Git's variables of a calling hook would point the made-up repository at this one.
    saved, poll = dict(os.environ), POLL_S
    try:
        for name in GIT_VARS:
            os.environ.pop(name, None)
        POLL_S = 0.01
        with tempfile.TemporaryDirectory() as tmp, contextlib.redirect_stdout(io.StringIO()):
            root, fakes = Path(tmp) / "work", Path(tmp) / "bin"
            root.mkdir()
            fakes.mkdir()
            for name, text in (("cargo", FAKE_CARGO), ("gh", FAKE_GH)):
                (fakes / name).write_text(text)
                (fakes / name).chmod(0o755)
            os.environ["PATH"] = f"{fakes}:{os.environ['PATH']}"
            made_up_workspace(root)
            (root / WORKFLOW_PATH).parent.mkdir(parents=True)
            (root / WORKFLOW_PATH).write_text("on:\n  workflow_dispatch:\n")
            (root / ".gitignore").write_text("target/\nout/\n")
            sh(["git", "init", "-q", "--bare", str(Path(tmp) / "origin.git")], root)
            for args in (["init", "-q", "-b", "feat/x"], ["config", "user.name", "t"],
                         ["config", "user.email", "t@example.com"], ["config", "core.hooksPath", str(Path(tmp) / "none")],
                         ["remote", "add", "origin", str(Path(tmp) / "origin.git")], ["add", "."],
                         ["commit", "-q", "-m", "c"]):
                sh(["git", *args], root)
            self_test_asked(root)
            self_test_runner(root, fakes)
            self_test_branch(root, fakes)
            (fakes / "gh").write_text(FAKE_HOSTED_GH)
            self_test_hosted(root, fakes)
    finally:
        POLL_S = poll
        os.environ.clear()
        os.environ.update(saved)
    print("branch_check self-test: ok")


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
