#!/usr/bin/env python3
"""The crates the pre-push hook lints (routine RO6).

Reads changed paths (one per line) on stdin and prints the workspace members to lint, space separated:
every member a path falls in, every member that compiles the path in (an `include_str!` or
`include_bytes!` of a literal path anywhere in its tree, such as docs/error-codes.md or a spec
example's dist), plus the members that depend on one of those directly (normal, dev or build
dependency, per target included), since a changed signature or a bigger future fails clippy in the
caller. A change to a file every member compiles under (the root Cargo files, the toolchain, the
cargo or clippy config) prints `--workspace`. Prints nothing when no member is touched.

Limits: `workspace.members` must list plain paths and an include must name a literal path; a glob or
an include built by a macro (`concat!`, `env!`) is refused with a message, so the push stops and the
tool is extended instead of linting too little.

`--self-test` checks the mapping on a made-up workspace and on this repository.
"""

from __future__ import annotations

import os
import re
import sys
import tomllib
from pathlib import Path

WHOLE = {
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "rust-toolchain",
    "clippy.toml",
    ".clippy.toml",
    ".cargo/config.toml",
    ".cargo/config",
}
TABLES = ("dependencies", "dev-dependencies", "build-dependencies")
INCLUDE = re.compile(r'include_(?:str|bytes)!\(\s*"([^"\\]+)"\s*,?\s*\)')
# Any include whose argument is not a plain string literal (`concat!`, `env!`): the scan cannot follow it.
OPAQUE = re.compile(r'include_(?:str|bytes)!\((?!\s*")')


class Workspace:
    def __init__(self, root: Path) -> None:
        ws = tomllib.loads((root / "Cargo.toml").read_text())
        table = ws["workspace"]
        shared = table.get("dependencies", {})
        self.members: dict[str, tuple[str, set[str]]] = {}
        self.includes: dict[str, set[str]] = {}
        for d in table["members"]:
            if any(c in d for c in "*?["):
                sys.exit(f"push_crates: workspace member {d!r} is a glob; list plain paths or extend tools/push_crates.py")
            d = d.rstrip("/")
            manifest = tomllib.loads((root / d / "Cargo.toml").read_text())
            name = manifest["package"]["name"]
            deps: set[str] = set()
            for t in [manifest] + list(manifest.get("target", {}).values()):
                for key in TABLES:
                    for dep, spec in t.get(key, {}).items():
                        deps.add(package(dep, spec, shared))
            self.members[d] = (name, deps)
            for rs in sorted((root / d).rglob("*.rs")):
                if "target" in rs.relative_to(root / d).parts:
                    continue
                text = rs.read_text(errors="replace")
                if OPAQUE.search(text):
                    sys.exit(f"push_crates: {rs.relative_to(root)} includes a path built by a macro; use a literal path or extend tools/push_crates.py")
                for lit in INCLUDE.findall(text):
                    path = os.path.normpath(os.path.join(rs.parent, lit))
                    rel = os.path.relpath(path, root)
                    self.includes.setdefault(rel, set()).add(name)

    def select(self, paths: list[str]) -> str:
        if any(p in WHOLE for p in paths):
            return "--workspace"
        touched = {name for d, (name, _) in self.members.items() for p in paths if p.startswith(d + "/")}
        for p in paths:
            touched |= self.includes.get(p, set())
        if not touched:
            return ""
        callers = {name for name, deps in self.members.values() if deps & touched}
        return " ".join(sorted(touched | callers))


def package(dep: str, spec: object, shared: dict) -> str:
    """The package a dependency entry names, a `{ workspace = true }` entry read through the root table."""
    if not isinstance(spec, dict):
        return dep
    if spec.get("workspace") is True:
        root = shared.get(dep, {})
        if isinstance(root, dict) and "package" in root:
            return root["package"]
    return spec.get("package", dep)


def self_test() -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/a", "crates/b", "crates/c", "crates/d", "crates/e"]\n'
            '[workspace.dependencies]\nalias = { package = "d", path = "crates/d" }\n'
        )
        specs = {
            "a": "",
            "b": '[dependencies]\na = { workspace = true }\n',
            "c": '[dev-dependencies]\nrenamed = { package = "b", path = "../b" }\n',
            "d": '[target."cfg(unix)".build-dependencies]\nc = { path = "../c" }\n',
            "e": '[dependencies]\nalias = { workspace = true }\n',
        }
        for name, deps in specs.items():
            (root / "crates" / name / "src").mkdir(parents=True)
            (root / "crates" / name / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n{deps}')
        (root / "crates/a/src/lib.rs").write_text('const T: &str = include_str!(\n    "../../../docs/codes.md"\n);\n')
        (root / "crates/c/src/lib.rs").write_text('const B: &[u8] = include_bytes!("../../a/fixture.json");\n')
        ws = Workspace(root)
        (root / "crates/e/src/lib.rs").write_text('const X: &str = include_str!(concat!(env!("OUT_DIR"), "/x"));\n')
        try:
            Workspace(root)
        except SystemExit as e:
            assert "built by a macro" in str(e.code), e.code
        else:
            raise AssertionError("an include built by a macro was not refused")
        cases = [
            (["crates/a/src/lib.rs"], "a b"),
            (["crates/b/tests/x.rs"], "b c"),
            (["crates/c/build.rs"], "c d"),
            (["crates/d/src/main.rs"], "d e"),
            (["crates/e/src/main.rs"], "e"),
            (["docs/status.md", "packages/sdk/src/x.ts"], ""),
            (["docs/codes.md"], "a b"),
            (["crates/a/fixture.json"], "a b c d"),
            (["crates/ab/src/lib.rs"], ""),
            (["crates/a/src/lib.rs", "Cargo.lock"], "--workspace"),
            ([".cargo/config.toml"], "--workspace"),
        ]
        for paths, want in cases:
            got = ws.select(paths)
            assert got == want, f"{paths}: got {got!r}, want {want!r}"

    # This repository: every crate directory is a member, and the files compiled in from outside
    # crates/ select the crates that include them.
    here = Path(__file__).resolve().parent.parent
    real = Workspace(here)
    dirs = {f"crates/{p.name}" for p in (here / "crates").iterdir() if (p / "Cargo.toml").is_file()}
    assert dirs == set(real.members), f"crate folders and workspace members differ: {sorted(dirs ^ set(real.members))}"
    for path, crate in [
        ("docs/error-codes.md", "zn-server"),
        ("spec/vectors/formula.json", "zn-logic"),
        ("packages/sdk/src/model.ts", "zn-engine"),
        ("spec/examples/sales/dist/logic.js", "zn-runtime"),
    ]:
        got = real.select([path]).split()
        assert crate in got, f"{path}: {crate} not selected ({got})"
    assert "zn-server" in real.select(["crates/zn-sql/src/lib.rs"]).split()
    print("push_crates self-test: ok")


def main() -> None:
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        return
    root = Path(__file__).resolve().parent.parent
    paths = [line.strip() for line in sys.stdin if line.strip()]
    print(Workspace(root).select(paths))


if __name__ == "__main__":
    main()
