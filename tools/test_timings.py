#!/usr/bin/env python3
"""Per-file test timings of the TypeScript suite (CI typescript job), slowest first.

Reads the JUnit report `node --test --test-reporter=junit` wrote (the CI step sets `TEST_FLAGS` for
`pnpm test`; nothing but Node's own reporter) and prints one line per test file: the seconds its
top-level tests took together, their count, and the file's path relative to the repository; then the
total. A file's time is the sum of its top-level tests (each top-level `testcase` or `testsuite`), which
run one after another in the file's own process, so it leaves out only the process start. A top-level
`testsuite` (a test with subtests) carries no `file` attribute: the first `file` under it names it.

Limits: the report is Node's own output, read with the standard library's parser; an element without a
readable `time` or `file` is refused with a message (exit 1), never counted as zero.

`--counts REPORT` instead compares each tracked `*.test.ts` file's declared tests with the top-level tests the
report holds for it, and fails (exit 1) on any difference (#756): a test whose report never reached the runner
(a test that swallowed the file's stdout lost one this way) is caught even when nothing failed. A declared test
is a literal `test(`, `it(`, `describe(` or `suite(` call (`.only`, `.skip`, `.todo` too) at the top level of the
file, outside every bracket, read on the text with comments, strings and templates blanked (check_repo's
`blank_ts`). A file that makes top-level tests in a loop or a helper states the count it expects on a line of
its own, `// tests: N`, which replaces the literal count: only a real comment counts, never the same text inside a
template or a string, and a stated count equal to the literal count is refused, so the line is there only when
it is needed (#761); two such lines are refused too, and so is a real comment that reads like one but is not exactly
`// tests: N` on a line of its own (indented, other spacing, a trailing space, another case: `//`, spaces or tabs,
`tests` in any case, spaces or tabs, `:`; #764). A tracked test file
missing from the report reports none. Blind spots of the literal count: a top-level `function test(...)` helper
counts its own declaration as a test; `if (cond) test(...)` counts though it may not run; and a test called
through an aliased import (`import { test as check }`) is not counted. Each shows up as a difference, so such a
file states its count; a lost report hides only where two of these happen to cancel out, or behind a wrong
stated count.

`--self-test` checks the sums, the order, the refusals and the count comparison on made-up reports.
"""

from __future__ import annotations

import os
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_repo import blank_ts  # noqa: E402  (beside this file, not an installed package)

# A literal test call: the name, not after `.` or another name character (`t.test(` is a subtest).
# A stated count, for a file that makes top-level tests in a loop or a helper: a line of its own.
COUNT_LINE = re.compile(r"^// tests: (\d+)$", re.M)
# What reads like a count line: a near miss of COUNT_LINE (indented, other spacing, a trailing space) is refused.
COUNT_LOOSE = re.compile(r"^([ \t]*)//[ \t]*tests[ \t]*:", re.M | re.I)
GAP = "top-level tests, the report holds"
GAP_HINT = ("(a test's report never reached the runner, or the file makes tests in a loop or a helper: state the "
            "count on a line `// tests: N`)")
TEST_CALL = re.compile(r"(?<![\w$.])(?:test|it|describe|suite)\s*(?:\.\s*(?:only|skip|todo)\s*)?\(")


def timings(report: str) -> list[tuple[str, float, int]]:
    """Each file of `report` (JUnit XML text) with its top-level tests' seconds and count, slowest first."""
    root = ET.fromstring(report)
    if root.tag != "testsuites":
        raise ValueError(f"the report's root is <{root.tag}>, not <testsuites>")
    files: dict[str, list[float]] = {}
    for element in root:
        if element.tag not in ("testcase", "testsuite"):
            continue
        name = element.get("name", "?")
        try:
            seconds = float(element.get("time", ""))
        except ValueError:
            raise ValueError(f"the test {name!r} has no readable time") from None
        file = element.get("file") or next((e.get("file") for e in element.iter() if e.get("file")), None)
        if file is None:
            raise ValueError(f"the test {name!r} names no file")
        files.setdefault(file, []).append(seconds)
    return sorted(((f, sum(s), len(s)) for f, s in files.items()), key=lambda t: (-t[1], t[0]))


def relative(path: str) -> str:
    try:
        return str(Path(path).resolve().relative_to(REPO))
    except ValueError:
        return path


def render(rows: list[tuple[str, float, int]]) -> str:
    lines = [f"{seconds:9.2f} s {count:4d} tests  {relative(file)}" for file, seconds, count in rows]
    total = sum(seconds for _, seconds, _ in rows)
    tests = sum(count for _, _, count in rows)
    lines.append(f"{total:9.2f} s {tests:4d} tests  in {len(rows)} files (time inside the tests, files run side by side)")
    return "\n".join(lines)


def self_test() -> None:
    report = f"""<?xml version="1.0" encoding="utf-8"?>
<testsuites>
  <testcase name="one" time="0.300" classname="test" file="{REPO}/a.test.ts"/>
  <testcase name="two" time="0.200" classname="test" file="{REPO}/a.test.ts"/>
  <testsuite name="outer" time="1.000" tests="1">
    <testcase name="inner" time="0.900" classname="outer" file="{REPO}/b.test.ts"/>
  </testsuite>
  <testcase name="three" time="0.100" classname="test" file="/elsewhere/c.test.ts"/>
  <!-- tests 4 -->
</testsuites>"""
    rows = timings(report)
    # The suite's own time counts, not its subtests' again; slowest first; a path outside the repository stays whole.
    assert rows == [(f"{REPO}/b.test.ts", 1.0, 1), (f"{REPO}/a.test.ts", 0.5, 2), ("/elsewhere/c.test.ts", 0.1, 1)], rows
    text = render(rows)
    assert text.splitlines()[0].endswith(" 1 tests  b.test.ts"), text
    assert "/elsewhere/c.test.ts" in text and text.splitlines()[-1].strip().startswith("1.60 s    4 tests  in 3 files"), text
    for bad, message in [
        ('<testsuites><testcase name="x" file="a"/></testsuites>', "no readable time"),
        ('<testsuites><testcase name="x" time="1"/></testsuites>', "names no file"),
        ("<testsuite/>", "not <testsuites>"),
    ]:
        try:
            timings(bad)
        except ValueError as error:
            assert message in str(error), (bad, error)
        else:
            raise AssertionError(f"accepted {bad}")
    # Declared tests: top-level literal calls only, never in a bracket, a comment, a string or a template.
    source = ('import { test, describe } from "node:test";\n'
              'test("a", () => { t.test("inner"); test("nested"); });\n'
              "test.skip('b', () => {});\ndescribe(\"c\", () => { it(\"d\", () => {}); });\n"
              "for (const x of xs) {\n  test(`e ${x}`, () => {});\n}\n"
              "// test(\"commented\")\nconst text = `\ntest(\"in a template\")\n`;\nconst s = \"test(1)\";\n"
              "await test (\"f\", async () => {});\nlatest(1); contest(2); it.todo(\"g\"); runner.test(\"h\");\n")
    assert declared(source) == 5, declared(source)
    assert declared(source + "// tests: 9\n") == 9
    # A near miss of the count line is refused, never ignored (#764); prose that only starts with "tests" passes.
    for near in ("  // tests: 9\n", "//tests: 9\n", "// tests:9\n", "// tests: 9 \n",
                 "//  tests : 9\n", "\t// tests: nine\n"):
        try:
            declared(f"test(1);\n{near}")
        except ValueError as error:
            assert "line 2 reads like a stated count: write it as `// tests: N` on a line of its own" in str(error), error
        else:
            raise AssertionError(f"accepted the near miss {near!r}")
    assert declared("// tests cover the loop\ntest(1);\n") == 1
    # A blank line before an exact count line is not a near miss, and case does not hide one.
    assert declared("test(1);\n\n// tests: 3\n") == 3
    for near, line in (("test(1);\n// Tests: 3\n", 2), ("test(1);\n\n\n  // tests: 3\n", 4)):
        try:
            declared(near)
        except ValueError as error:
            assert f"line {line} reads like a stated count" in str(error), error
        else:
            raise AssertionError(f"accepted the near miss {near!r}")
    assert declared("const t = `\n  // tests: 9\n`;\ntest(1);\n") == 1
    try:
        declared("// tests: 1\n// tests: 2\n")
    except ValueError as error:
        assert "two `// tests: N` lines" in str(error), error
    else:
        raise AssertionError("accepted two count lines")
    # Only a real comment states a count: the same line in a template or after code is not one (#761).
    assert declared("const t = `\n// tests: 9\n`;\ntest(1);\n") == 1
    assert declared("test(1); // tests: 9\n") == 1
    assert declared("for (const x of xs) test(x);\n/* note */\n// tests: 3\n") == 3
    # A stated count the literal calls already give is refused: the line appears only when needed.
    try:
        declared("// tests: 2\ntest(1);\ntest(2);\n")
    except ValueError as error:
        assert "already give: remove it" in str(error), error
    else:
        raise AssertionError("accepted a stated count equal to the literal one")
    with_files = {"a.test.ts": 3, "b.test.ts": 2, "c.test.ts": 1, "d.test.ts": 0}
    reported = [(f"{REPO}/a.test.ts", 1.0, 3), (f"{REPO}/b.test.ts", 1.0, 1), (f"{REPO}/c.test.ts", 1.0, 4)]
    assert count_gaps(reported, with_files) == [f"b.test.ts: declares 2 {GAP} 1 {GAP_HINT}",
                                                f"c.test.ts: declares 1 {GAP} 4 {GAP_HINT}"], \
        count_gaps(reported, with_files)
    assert count_gaps(reported[:2], {"c.test.ts": 1, "a.test.ts": 3}) == [f"c.test.ts: declares 1 {GAP} 0 {GAP_HINT}"], \
        count_gaps(reported[:2], {"c.test.ts": 1})
    print("test_timings self-test: ok")


def main() -> None:
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        return
    counts = sys.argv[1:2] == ["--counts"]
    args = sys.argv[2:] if counts else sys.argv[1:]
    if len(args) != 1:
        print("usage: tools/test_timings.py [--counts] REPORT.xml | --self-test", file=sys.stderr)
        sys.exit(2)
    path = args[0]
    if not os.path.isfile(path):
        print(f"test_timings: no report at {path} (did the tests run?)", file=sys.stderr)
        sys.exit(1)
    try:
        rows = timings(Path(path).read_text(encoding="utf-8"))
    except (ValueError, ET.ParseError) as error:
        print(f"test_timings: {path}: {error}", file=sys.stderr)
        sys.exit(1)
    if counts:
        listing = subprocess.run(["git", "ls-files", "-z", "--", "*.test.ts"], cwd=REPO, capture_output=True,
                                 text=True, check=False)
        listed = [f for f in listing.stdout.split("\0") if f]
        if listing.returncode != 0 or not listed:
            print(f"test_timings: cannot list test files ({listing.stderr.strip() or 'none tracked'})", file=sys.stderr)
            sys.exit(1)
        files: dict[str, int] = {}
        for f in listed:
            try:
                files[f] = declared((REPO / f).read_text(encoding="utf-8"))
            except (OSError, ValueError) as error:
                print(f"test_timings: {f}: {error}", file=sys.stderr)
                sys.exit(1)
        gaps = count_gaps(rows, files)
        for gap in gaps:
            print(f"test_timings: {gap}", file=sys.stderr)
        if gaps:
            sys.exit(1)
        print(f"every one of the {len(listed)} test files reports exactly the tests it declares")
        return
    print(render(rows))


def declared(text: str) -> int:
    """The count `text` (a test file) states on a `// tests: N` line, else how many literal test calls it makes at
    its top level, outside every bracket."""
    comments: list[tuple[int, int]] = []
    code = blank_ts(text, comments)
    # A real comment only: the same text inside a template or a string is not one (#761).
    starts = {start for start, _ in comments}
    stated = [m.group(1) for m in COUNT_LINE.finditer(text) if m.start() in starts]
    exact = {m.start() for m in COUNT_LINE.finditer(text)}
    for m in COUNT_LOOSE.finditer(text):
        if m.end(1) in starts and m.start() not in exact:
            line = text.count("\n", 0, m.end(1)) + 1
            raise ValueError(f"line {line} reads like a stated count: write it as `// tests: N` on a line of its own")
    if len(stated) > 1:
        raise ValueError("a test file has two `// tests: N` lines")
    depth, depths = 0, []
    for ch in code:
        depths.append(depth)
        if ch in "([{":
            depth += 1
        elif ch in ")]}":
            depth -= 1
    literal = sum(1 for m in TEST_CALL.finditer(code) if depths[m.start()] == 0)
    if stated:
        if int(stated[0]) == literal:
            raise ValueError(f"a `// tests: {stated[0]}` line states the count the literal test calls already give: remove it")
        return int(stated[0])
    return literal


def count_gaps(rows: list[tuple[str, float, int]], files: dict[str, int]) -> list[str]:
    """Each file of `files` (path relative to the repository: declared tests) whose report in `rows` holds another
    count."""
    reported = {relative(f): count for f, _, count in rows}
    return [f"{f}: declares {n} {GAP} {reported.get(f, 0)} {GAP_HINT}" for f, n in sorted(files.items())
            if reported.get(f, 0) != n]


if __name__ == "__main__":
    main()
