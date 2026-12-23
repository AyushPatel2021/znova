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

`--self-test` checks the sums, the order and the refusals on made-up reports.
"""

from __future__ import annotations

import os
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent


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
    print("test_timings self-test: ok")


def main() -> None:
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        return
    if len(sys.argv) != 2:
        print("usage: tools/test_timings.py REPORT.xml | --self-test", file=sys.stderr)
        sys.exit(2)
    path = sys.argv[1]
    if not os.path.isfile(path):
        print(f"test_timings: no report at {path} (did the tests run?)", file=sys.stderr)
        sys.exit(1)
    try:
        rows = timings(Path(path).read_text(encoding="utf-8"))
    except (ValueError, ET.ParseError) as error:
        print(f"test_timings: {path}: {error}", file=sys.stderr)
        sys.exit(1)
    print(render(rows))


if __name__ == "__main__":
    main()
