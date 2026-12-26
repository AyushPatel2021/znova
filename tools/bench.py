#!/usr/bin/env python3
"""Instruction and allocation gates for the hot paths (CLAUDE.md rule 20, docs/decisions.md section 8
"Observability", CI gates).

    tools/bench.py check     build every bench, measure it, compare with tools/bench-baselines.json
    tools/bench.py update    measure and rewrite tools/bench-baselines.json (say why in the PR)
    tools/bench.py measure   measure and print the numbers, compare nothing
    tools/bench.py --self-test

Every bench is a `[[bench]] harness = false` binary of a workspace crate that runs its workload as many
times as its first argument says. Each runs under `valgrind --tool=cachegrind --cache-sim=no` and
`valgrind --tool=dhat` with 0 iterations and with the bench's `iterations`; the difference divided by the
iterations is the cost of one, start-up cancelled out. A bench's iterations are the count its crate declares
under `[package.metadata.zn-bench.iterations]` (`views_merge = 2`, for a bench whose one iteration is heavy), else
its baseline's, else 10,000. A declared count and a baseline that disagree fail `check` before anything is
measured (the declared entry is stale, or the baseline must be measured again). Instructions (Ir) above the
baseline by more than
2 % fail; below it by more than 5 % fail too ("lower the baseline": committed numbers stay true, as
statement budgets do). Heap blocks per iteration must match to 0.01. A bench without a baseline fails, so
does a baseline without a bench.

Instruction counts are deterministic for one binary; the toolchain and the dependencies are pinned, the
runner image is pinned in CI, and the band covers CPU feature detection. Valgrind is a CI tool (the pinned
Ubuntu image's package), never linked or shipped. Standard library only.
"""

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

BASELINES = Path("tools/bench-baselines.json")
ABOVE = 0.02
BELOW = 0.05
BLOCKS_EXACT = 0.01
DEFAULT_ITERATIONS = 10_000


def benches(root: Path, jobs: str | None) -> dict[str, str]:
    """`crate/bench` to its built executable, building every bench target of the workspace."""
    cmd = ["cargo", "bench", "--workspace", "--benches", "--no-run", "--locked", "--message-format=json"]
    if jobs:
        cmd += ["-j", jobs]
    run = subprocess.run(cmd, cwd=root, capture_output=True, text=True, check=False)
    if run.returncode != 0:
        sys.exit(f"bench: cargo bench --no-run failed:\n{run.stderr[-4000:]}")
    return executables(run.stdout)


def declared_iterations(root: Path) -> dict[str, int]:
    """`crate/bench` to the iterations its crate declares, for a bench measured before its baseline exists."""
    run = subprocess.run(["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"], cwd=root,
                         capture_output=True, text=True, check=False)
    if run.returncode != 0:
        sys.exit(f"bench: cargo metadata failed:\n{run.stderr[-4000:]}")
    return declared(run.stdout)


def declared(metadata_json: str) -> dict[str, int]:
    found = {}
    for package in json.loads(metadata_json).get("packages", []):
        table = ((package.get("metadata") or {}).get("zn-bench") or {}).get("iterations") or {}
        for bench, count in table.items():
            # A count that is no positive integer is a typo, never a silent default.
            if type(count) is not int or count <= 0:
                sys.exit(f"bench: {package['name']}/{bench}: declared iterations {count!r} is not a positive integer")
            found[f"{package['name']}/{bench}"] = count
    return found


def executables(cargo_json: str) -> dict[str, str]:
    found = {}
    for line in cargo_json.splitlines():
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        target = message.get("target", {})
        if message.get("reason") == "compiler-artifact" and "bench" in target.get("kind", []) \
                and message.get("executable"):
            # `path+file:///.../zn-obs#0.1.0` or `path+file:///.../dir#zn-obs@0.1.0`.
            source, _, version = message["package_id"].partition("#")
            crate = version.split("@")[0] if "@" in version else source.rsplit("/", 1)[-1]
            found[f"{crate}/{target['name']}"] = message["executable"]
    return found


def cachegrind_ir(out: str) -> int:
    """The total Ir of a cachegrind output file (its `summary:` line)."""
    for line in out.splitlines():
        if line.startswith("summary:"):
            return int(line.split()[1])
    raise ValueError("no summary line in the cachegrind output")


def dhat_blocks(out: str) -> int:
    """Heap blocks allocated in a DHAT output file, summed over its program points (`tbk`: total
    blocks; `tb` is total bytes)."""
    return sum(pp["tbk"] for pp in json.loads(out)["pps"])


def valgrind(tool: str, exe: str, iterations: int) -> str:
    with tempfile.TemporaryDirectory() as tmp:
        out = Path(tmp) / "out"
        flags = ["--tool=cachegrind", "--cache-sim=no", f"--cachegrind-out-file={out}"] if tool == "cachegrind" \
            else ["--tool=dhat", f"--dhat-out-file={out}"]
        run = subprocess.run(["valgrind", "--quiet", *flags, exe, str(iterations)], capture_output=True, text=True,
                             check=False, timeout=1800)
        if run.returncode != 0:
            sys.exit(f"bench: {exe} {iterations} under {tool} failed ({run.returncode}):\n{run.stderr[-4000:]}")
        return out.read_text()


def measure_one(exe: str, iterations: int) -> dict[str, float]:
    ir = [cachegrind_ir(valgrind("cachegrind", exe, n)) for n in (0, iterations)]
    blocks = [dhat_blocks(valgrind("dhat", exe, n)) for n in (0, iterations)]
    return {
        "iterations": iterations,
        "ir": round((ir[1] - ir[0]) / iterations, 1),
        "blocks": round((blocks[1] - blocks[0]) / iterations, 2),
    }


def compare(name: str, base: dict, got: dict) -> list[str]:
    errors = []
    if not isinstance(base.get("ir"), (int, float)) or not isinstance(base.get("blocks"), (int, float)):
        return [f"{name}: the baseline has no numbers; measured {json.dumps(got)} (run tools/bench.py update)"]
    if got["ir"] > base["ir"] * (1 + ABOVE):
        errors.append(f"{name}: {got['ir']} instructions per iteration, above the baseline {base['ir']} by more "
                      f"than {ABOVE:.0%}: make it cheaper, or raise the baseline with the reason in the PR")
    elif got["ir"] < base["ir"] * (1 - BELOW):
        errors.append(f"{name}: {got['ir']} instructions per iteration, below the baseline {base['ir']} by more "
                      f"than {BELOW:.0%}: lower the baseline (tools/bench.py update)")
    if abs(got["blocks"] - base["blocks"]) > BLOCKS_EXACT:
        errors.append(f"{name}: {got['blocks']} heap blocks per iteration, the baseline says {base['blocks']}: "
                      "remove the allocation, or update the baseline with the reason in the PR")
    return errors


def iterations(name: str, baselines: dict, declared_counts: dict[str, int]) -> int:
    """The iterations `name` runs: its crate's declared count, else its baseline's, else the default."""
    return int(declared_counts.get(name, baselines.get(name, {}).get("iterations", DEFAULT_ITERATIONS)))


def disagreements(baselines: dict, declared_counts: dict[str, int]) -> list[str]:
    """Each bench whose declared count and baseline count differ: one source of truth for the iterations."""
    errors = []
    for name, count in sorted(declared_counts.items()):
        base = baselines.get(name, {}).get("iterations")
        if base is not None and base != count:
            errors.append(f"{name}: its crate declares {count} iterations, the baseline was measured with {base}: "
                          "fix the stale declared entry, or measure the baseline again (bench-measure.yml)")
    return errors


def check(baselines: dict, measured: dict) -> list[str]:
    errors = []
    for name in sorted(set(baselines) - set(measured)):
        errors.append(f"{name}: a baseline without a bench; remove it (tools/bench.py update)")
    for name, got in sorted(measured.items()):
        if name not in baselines:
            errors.append(f"{name}: a bench without a baseline; measured {json.dumps(got)} (tools/bench.py update)")
        else:
            errors += compare(name, baselines[name], got)
    return errors


def main() -> int:
    if "--self-test" in sys.argv:
        self_test()
        return 0
    command = next((a for a in sys.argv[1:] if not a.startswith("-")), "check")
    if command not in ("check", "update", "measure"):
        sys.exit(__doc__)
    root = Path(subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True,
                               check=True).stdout.strip())
    path = root / BASELINES
    baselines = json.loads(path.read_text()) if path.exists() else {}
    found = benches(root, os.environ.get("ZN_BENCH_JOBS", "2"))
    declared_counts = declared_iterations(root)
    if command == "check" and (stale := disagreements(baselines, declared_counts)):
        for e in stale:
            print(f"bench: {e}", file=sys.stderr)
        return 1
    measured = {}
    for name, exe in sorted(found.items()):
        measured[name] = measure_one(exe, iterations(name, baselines, declared_counts))
        print(f"bench: {name}: {json.dumps(measured[name])}", flush=True)
    if command == "update":
        path.write_text(json.dumps(measured, indent=2, sort_keys=True) + "\n")
        print(f"bench: wrote {BASELINES}")
        return 0
    if command == "measure":
        print(json.dumps(measured, indent=2, sort_keys=True))
        return 0
    errors = check(baselines, measured)
    for e in errors:
        print(f"bench: {e}", file=sys.stderr)
    return 1 if errors else 0


def self_test() -> None:
    cargo = "\n".join([
        json.dumps({"reason": "compiler-artifact", "package_id": "path+file:///r/crates/zn-obs#0.1.0",
                    "target": {"kind": ["bench"], "name": "request"}, "executable": "/t/request-1"}),
        json.dumps({"reason": "compiler-artifact", "package_id": "path+file:///r/crates/zn-obs#zn-obs@0.1.0",
                    "target": {"kind": ["bench"], "name": "render"}, "executable": "/t/render-2"}),
        json.dumps({"reason": "compiler-artifact", "package_id": "registry+x#tokio@1",
                    "target": {"kind": ["lib"], "name": "tokio"}, "executable": None}),
        "not json",
    ])
    assert executables(cargo) == {"zn-obs/request": "/t/request-1", "zn-obs/render": "/t/render-2"}, \
        executables(cargo)
    assert cachegrind_ir("desc: x\ncmd: y\nevents: Ir\nsummary: 123456\n") == 123456
    assert dhat_blocks(json.dumps({"pps": [{"tb": 300, "tbk": 3}, {"tb": 400, "tbk": 4}]})) == 7
    base = {"a": {"iterations": 10, "ir": 1000.0, "blocks": 1.0}}
    ok = {"a": {"iterations": 10, "ir": 1020.0, "blocks": 1.0}}
    assert check(base, ok) == [], check(base, ok)
    assert check(base, {"a": {"iterations": 10, "ir": 950.0, "blocks": 1.0}}) == []
    above = check(base, {"a": {"iterations": 10, "ir": 1020.5, "blocks": 1.0}})
    assert len(above) == 1 and "above the baseline" in above[0], above
    below = check(base, {"a": {"iterations": 10, "ir": 949.0, "blocks": 1.0}})
    assert len(below) == 1 and "lower the baseline" in below[0], below
    blocks = check(base, {"a": {"iterations": 10, "ir": 1000.0, "blocks": 1.02}})
    assert len(blocks) == 1 and "heap blocks" in blocks[0], blocks
    assert any("without a baseline" in e for e in check({}, ok))
    assert any("without a bench" in e for e in check(base, {}))
    unset = check({"a": {"iterations": 10, "ir": None, "blocks": None}}, ok)
    assert len(unset) == 1 and "no numbers" in unset[0], unset
    metadata = json.dumps({"packages": [
        {"name": "zn-engine", "metadata": {"zn-bench": {"iterations": {"views_merge": 10}}}},
        {"name": "zn-obs", "metadata": None},
        {"name": "zn-sql", "metadata": {"other": {}}},
    ]})
    assert declared(metadata) == {"zn-engine/views_merge": 10}, declared(metadata)
    # One source of truth: no baseline takes the declared count, an agreeing baseline passes, a disagreeing one
    # fails; a bench declaring nothing takes its baseline's count, else the default.
    counts = {"e/heavy": 2}
    assert iterations("e/heavy", {}, counts) == 2
    assert iterations("e/heavy", {"e/heavy": {"iterations": 2}}, counts) == 2
    assert iterations("e/light", {"e/light": {"iterations": 50}}, counts) == 50
    assert iterations("e/light", {}, counts) == DEFAULT_ITERATIONS
    assert disagreements({}, counts) == []
    assert disagreements({"e/heavy": {"iterations": 2, "ir": 1.0, "blocks": 1.0}}, counts) == []
    stale = disagreements({"e/heavy": {"iterations": 20, "ir": 1.0, "blocks": 1.0}}, counts)
    assert len(stale) == 1 and "declares 2 iterations" in stale[0] and "measured with 20" in stale[0], stale
    for bad in (0, -1, "10", 2.5, True):
        try:
            declared(json.dumps({"packages": [{"name": "x", "metadata": {"zn-bench": {"iterations": {"b": bad}}}}]}))
        except SystemExit as stop:
            assert "not a positive integer" in str(stop), stop
        else:
            raise AssertionError(f"declared iterations {bad!r} was accepted")
    print("bench self-test passed")


if __name__ == "__main__":
    sys.exit(main())
