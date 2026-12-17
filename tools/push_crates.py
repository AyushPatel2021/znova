#!/usr/bin/env python3
"""The crates the pre-push hook lints (routine RO6).

Reads changed paths (one per line) on stdin and prints the workspace members to lint, space separated:
every member a path falls in, plus the members that depend on one of those directly (normal, dev or
build dependency, per target included), since a changed signature or a bigger future fails clippy in
the caller. A change to a file every member compiles under (the root Cargo files, the toolchain, the
cargo or clippy config) prints `--workspace`. Prints nothing when no member is touched.

`--self-test` checks the mapping on a made-up workspace.
"""

from __future__ import annotations

import sys
import tomllib
from pathlib import Path

WHOLE = {"Cargo.toml", "Cargo.lock", "rust-toolchain.toml", "clippy.toml", ".clippy.toml", ".cargo/config.toml"}
TABLES = ("dependencies", "dev-dependencies", "build-dependencies")


def members(root: Path) -> dict[str, tuple[str, set[str]]]:
    """Member directory -> (package name, names of the packages it depends on)."""
    ws = tomllib.loads((root / "Cargo.toml").read_text())
    out: dict[str, tuple[str, set[str]]] = {}
    for d in ws["workspace"]["members"]:
        manifest = tomllib.loads((root / d / "Cargo.toml").read_text())
        deps: set[str] = set()
        tables = [manifest] + list(manifest.get("target", {}).values())
        for t in tables:
            for key in TABLES:
                for name, spec in t.get(key, {}).items():
                    deps.add(spec.get("package", name) if isinstance(spec, dict) else name)
        out[d.rstrip("/")] = (manifest["package"]["name"], deps)
    return out


def select(paths: list[str], ws: dict[str, tuple[str, set[str]]]) -> str:
    if any(p in WHOLE for p in paths):
        return "--workspace"
    touched = {name for d, (name, _) in ws.items() for p in paths if p.startswith(d + "/")}
    if not touched:
        return ""
    callers = {name for name, deps in ws.values() if deps & touched}
    return " ".join(sorted(touched | callers))


def self_test() -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/a", "crates/b", "crates/c", "crates/d"]\n')
        specs = {
            "a": "",
            "b": '[dependencies]\na = { workspace = true }\n',
            "c": '[dev-dependencies]\nrenamed = { package = "b", path = "../b" }\n',
            "d": '[target."cfg(unix)".build-dependencies]\nc = { path = "../c" }\n',
        }
        for name, deps in specs.items():
            (root / "crates" / name).mkdir(parents=True)
            (root / "crates" / name / "Cargo.toml").write_text(f'[package]\nname = "{name}"\n{deps}')
        ws = members(root)
        cases = [
            (["crates/a/src/lib.rs"], "a b"),
            (["crates/b/tests/x.rs"], "b c"),
            (["crates/c/build.rs"], "c d"),
            (["crates/d/src/main.rs"], "d"),
            (["docs/status.md", "packages/sdk/src/x.ts"], ""),
            (["crates/ab/src/lib.rs"], ""),
            (["crates/a/src/lib.rs", "Cargo.lock"], "--workspace"),
            ([".cargo/config.toml"], "--workspace"),
        ]
        for paths, want in cases:
            got = select(paths, ws)
            assert got == want, f"{paths}: got {got!r}, want {want!r}"
    print("push_crates self-test: ok")


def main() -> None:
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        return
    root = Path(__file__).resolve().parent.parent
    paths = [line.strip() for line in sys.stdin if line.strip()]
    print(select(paths, members(root)))


if __name__ == "__main__":
    main()
