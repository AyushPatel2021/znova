#!/usr/bin/env python3
"""Repository consistency checks: pinned configuration and documentation that never goes stale.

    tools/check_repo.py              check the staged index (pre-commit) or HEAD (CI)
    tools/check_repo.py --staged     also require docs/status.md when files are added or removed
    tools/check_repo.py --self-test  prove each rule fails when it should

Standard library only. Reads file contents from the git index, so it checks what is being committed.
"""

import json
import re
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

CODE = re.compile(r"\bZN-[A-Z]\d{3}\b")
SHA_PIN = re.compile(r"^\s*-?\s*uses:\s*[\w.-]+/[\w./-]+@[0-9a-f]{40}\b")
USES = re.compile(r"^\s*-?\s*uses:\s*(\S+)")
EXACT = re.compile(r"^\d+\.\d+\.\d+$")
# CLAUDE.md rule 13: unsafe code lives in this one file of the one crate allowed it.
UNSAFE_FILE = "crates/zn-runtime/src/quickjs/raw.rs"
UNSAFE_CRATE = "crates/zn-runtime/Cargo.toml"
UNSAFE_CODE = re.compile(r"\bunsafe\s*(\{|\(|fn\b|impl\b|trait\b|extern\b)|\b(allow|expect)\s*\([^)]*\bunsafe_code\b"
                         r"|\b(no_mangle|export_name|link_section)\b")
# Comments and string, raw-string and char literals: blanked (newlines kept) before the unsafe scan.
RUST_NOISE = re.compile(r"//[^\n]*|/\*.*?\*/|\b[bc]?r(#*)\".*?\"\1|\"(?:\\.|[^\"\\])*\"|'(?:\\.|[^'\\])'", re.S)
# zn-runtime's own lint table: the workspace lints with these overrides, nothing else.
UNSAFE_CRATE_LINTS = {"rust": {"unsafe_code": "deny"}, "clippy": {"undocumented_unsafe_blocks": "deny"}}
# CLAUDE.md rule 12: only zn-egress opens outbound connections or resolves names. Besides the four named
# in the rule (TcpStream::connect, lookup_host, hyper_util::client, reqwest) this refuses their direct
# equivalents: std's to_socket_addrs (a DNS lookup), tokio's TcpSocket and UdpSocket, and hyper's client
# module. Listening (TcpListener) is not egress. The database connection is opened inside tokio-postgres,
# behind zn-sql, not in our source: deny.toml keeps that crate to zn-sql, so no exemption is needed here.
EGRESS_DIR = "crates/zn-egress/"
# Test-only switches of zn-sql: the owner-side `admin` module and the round-trip `meter`. Only zn-testkit
# turns them on in a normal dependency, and zn-testkit itself is only ever a dev-dependency, so no build of a
# server, CLI or job runner carries either.
TEST_ONLY_FEATURES = {"zn-sql": {"admin", "meter"}}
TESTKIT = "zn-testkit"
EGRESS_CODE = re.compile(r"\bTcpStream\s*::\s*connect\w*|\blookup_host\b|\bto_socket_addrs\b|\bTcpSocket\b"
                         r"|\bUdpSocket\b|\bhyper_util\s*::\s*client\b|\bhyper\s*::\s*client\b|\breqwest\b")


def git(*args: str, cwd: Path) -> str:
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout


def read(path: str, cwd: Path) -> str | None:
    try:
        return git("show", f":{path}", cwd=cwd)
    except subprocess.CalledProcessError:
        return None


def check_config(files: list[str], cwd: Path) -> list[str]:
    errors = []
    cargo = read(".cargo/config.toml", cwd) or ""
    if tomllib.loads(cargo).get("registry", {}).get("global-min-publish-age") != "7 days":
        errors.append('.cargo/config.toml must set [registry] global-min-publish-age = "7 days"')
    channel = tomllib.loads(read("rust-toolchain.toml", cwd) or "").get("toolchain", {}).get("channel", "")
    if not EXACT.match(channel):
        errors.append(f"rust-toolchain.toml channel must be an exact version, got {channel!r}")
    nvmrc = (read(".nvmrc", cwd) or "").strip()
    if not EXACT.match(nvmrc):
        errors.append(f".nvmrc must be an exact Node version, got {nvmrc!r}")
    workspace = read("pnpm-workspace.yaml", cwd)
    if workspace is not None:
        for line in ("minimumReleaseAge: 10080", "minimumReleaseAgeStrict: true", "strictDepBuilds: true",
                     "blockExoticSubdeps: true", "trustPolicy: no-downgrade"):
            if not re.search(rf"^{re.escape(line)}\b", workspace, re.M):
                errors.append(f"pnpm-workspace.yaml must contain `{line}`")
    npmrc = read(".npmrc", cwd)
    if npmrc is not None and not re.search(r"^ignore-scripts=true$", npmrc, re.M):
        errors.append(".npmrc must contain ignore-scripts=true")
    for f in files:
        text = read(f, cwd) or ""
        if f.startswith(".github/workflows/"):
            for n, line in enumerate(text.splitlines(), 1):
                if USES.match(line) and not SHA_PIN.match(line):
                    errors.append(f"{f}:{n}: actions must be pinned to a full commit SHA")
        if re.search(r"(^|/)compose[^/]*\.ya?ml$", f):
            for n, line in enumerate(text.splitlines(), 1):
                if re.match(r"^\s*image:", line) and "@sha256:" not in line:
                    errors.append(f"{f}:{n}: images must be pinned by digest (@sha256:)")
        if f.endswith("package.json"):
            scripts = json.loads(text).get("scripts", {})
            for name, cmd in scripts.items():
                if re.search(r"\b(npx|pnpm dlx)\b", cmd):
                    errors.append(f"{f}: script {name!r} uses npx or pnpm dlx")
    return errors


def declared_deps(files: list[str], cwd: Path) -> set[str]:
    deps: set[str] = set()
    for f in files:
        if f.endswith("Cargo.toml"):
            data = tomllib.loads(read(f, cwd) or "")
            tables = [data.get("workspace", {}).get("dependencies", {})]
            tables += [data.get(k, {}) for k in ("dependencies", "dev-dependencies", "build-dependencies")]
            for table in tables:
                for name, spec in table.items():
                    local = isinstance(spec, dict) and ("path" in spec or spec.get("workspace"))
                    if not local:
                        deps.add(name)
        elif f.endswith("package.json"):
            data = json.loads(read(f, cwd) or "{}")
            for key in ("dependencies", "devDependencies", "peerDependencies", "optionalDependencies"):
                for name, spec in data.get(key, {}).items():
                    if not str(spec).startswith("workspace:"):
                        deps.add(name)
    return deps


def check_docs(files: list[str], cwd: Path, staged: bool) -> list[str]:
    errors = []
    codes_doc = read("docs/error-codes.md", cwd) or ""
    documented = set(CODE.findall(codes_doc))
    for f in files:
        if f.startswith(("crates/", "packages/", "modules/")):
            for code in sorted(set(CODE.findall(read(f, cwd) or "")) - documented):
                errors.append(f"{f}: {code} is not listed in docs/error-codes.md")
    register = read("DEPENDENCIES.md", cwd) or ""
    listed = set(re.findall(r"^\|\s*([@\w./-]+)\s*\|", register, re.M))
    for dep in sorted(declared_deps(files, cwd) - listed):
        errors.append(f"dependency {dep!r} has no row in DEPENDENCIES.md")
    structure = read("docs/structure.md", cwd) or ""
    for top in ("crates", "packages"):
        names = {f.split("/")[1] for f in files if f.startswith(f"{top}/") and f.count("/") >= 2}
        for name in sorted(names):
            if f"{name}/" not in structure:
                errors.append(f"{top}/{name} is not described in docs/structure.md")
    if staged:
        changed = git("diff", "--cached", "--name-status", "--no-renames", cwd=cwd).splitlines()
        structural = [line for line in changed if line[:1] in "AD" and
                      line.split("\t", 1)[1].startswith(("crates/", "packages/", "modules/"))]
        touched = any(line.split("\t", 1)[1] == "docs/status.md" for line in changed)
        if structural and not touched:
            errors.append("files were added or removed under crates/, packages/ or modules/: "
                          "update docs/status.md in the same commit")
    return errors


def rust_crates(files: list[str], cwd: Path) -> tuple[set[str], list[str]]:
    """Directories of every workspace member (`*` and `?` globs within one path segment) and every crate
    under crates/, plus an error for each member that matches no Cargo.toml."""
    manifests = {f.rsplit("/", 1)[0] for f in files if f.endswith("/Cargo.toml")}
    crates = {d for d in manifests if re.fullmatch(r"crates/[^/]+", d)}
    errors = []
    for member in tomllib.loads(read("Cargo.toml", cwd) or "").get("workspace", {}).get("members", []):
        pattern = re.escape(member.rstrip("/")).replace(r"\*", "[^/]*").replace(r"\?", "[^/]")
        found = {d for d in manifests if re.fullmatch(pattern, d)}
        if not found:
            errors.append(f"Cargo.toml: workspace member {member!r} has no Cargo.toml")
        crates |= found
    return crates, errors


def check_unsafe(files: list[str], cwd: Path) -> list[str]:
    crates, errors = rust_crates(files, cwd)
    for f in files:
        if f.endswith(".rs") and f != UNSAFE_FILE and any(f.startswith(f"{d}/") for d in crates):
            # The whole file with comments and literals blanked, so attributes and blocks split over lines
            # match and nothing quoted does.
            code = RUST_NOISE.sub(lambda m: " " + "\n" * m.group(0).count("\n"), read(f, cwd) or "")
            for m in UNSAFE_CODE.finditer(code):
                n = code.count("\n", 0, m.start()) + 1
                errors.append(f"{f}:{n}: unsafe code is allowed only in {UNSAFE_FILE}")
    workspace = tomllib.loads(read("Cargo.toml", cwd) or "").get("workspace", {}).get("lints", {})
    expected = {table: dict(lints) for table, lints in workspace.items()}
    for table, overrides in UNSAFE_CRATE_LINTS.items():
        expected[table] = {**expected.get(table, {}), **overrides}
    for f in sorted(f"{d}/Cargo.toml" for d in crates):
        lints = tomllib.loads(read(f, cwd) or "").get("lints", {})
        if f == UNSAFE_CRATE:
            if lints != expected:
                errors.append(f"{f}: [lints] must equal the workspace lints except unsafe_code = \"deny\" "
                              "and clippy undocumented_unsafe_blocks = \"deny\"")
        elif lints != {"workspace": True}:
            errors.append(f"{f}: needs [lints] workspace = true")
    return errors


def run(cwd: Path, staged: bool) -> list[str]:
    files = git("ls-files", cwd=cwd).splitlines()
    return (check_config(files, cwd) + check_docs(files, cwd, staged) + check_unsafe(files, cwd)
            + check_egress(files, cwd) + check_test_only(files, cwd))


def self_test() -> None:
    good = {
        ".cargo/config.toml": '[registry]\nglobal-min-publish-age = "7 days"\n',
        "rust-toolchain.toml": '[toolchain]\nchannel = "1.100.0"\n',
        ".nvmrc": "26.13.1\n",
        "docs/error-codes.md": "| ZN-E101 | x |\n",
        "docs/structure.md": "crates/\n  zn-a/\n  zn-runtime/\n  zn-egress/\n  zn-testkit/\n",
        "DEPENDENCIES.md": "| serde | crates.io |\n",
        "Cargo.toml": '[workspace]\nmembers = ["crates/*", "tools/zn-t/"]\n\n'
                      '[workspace.dependencies]\nserde = "1"\n\n[workspace.lints.rust]\nunsafe_code = "forbid"\n'
                      '\n[workspace.lints.clippy]\npedantic = { level = "warn", priority = -1 }\n',
        "crates/zn-a/Cargo.toml": '[package]\nname = "zn-a"\n\n[lints]\nworkspace = true\n\n[dependencies]\n'
                                  'zn-sql = { path = "../zn-sql" }\n\n[dev-dependencies]\n'
                                  'zn-testkit = { path = "../zn-testkit" }\n'
                                  'zn-sql = { path = "../zn-sql", features = ["admin", "meter"] }\n',
        "crates/zn-testkit/Cargo.toml": '[package]\nname = "zn-testkit"\n\n[lints]\nworkspace = true\n\n'
                                        '[dependencies]\nzn-sql = { path = "../zn-sql", features = ["admin", "meter"] }\n',
        "crates/zn-a/src/lib.rs": "// ZN-E101\n// an `unsafe { }` block in a comment is fine\n#![deny(unsafe_code)]\n"
                                  "#[allow(\n    dead_code,\n)]\nfn x() {}\n/* unsafe { } and\n no_mangle */\n"
                                  "fn y<'a>(a: &'a str) { let q = '\"'; let s = \"unsafe { } \\\" no_mangle\"; "
                                  "let r = r#\"unsafe fn \"#; }\n",
        "tools/zn-t/Cargo.toml": '[package]\nname = "zn-t"\n\n[lints]\nworkspace = true\n',
        "tools/zn-t/src/main.rs": "fn main() {}\n",
        "crates/zn-runtime/Cargo.toml": '[package]\nname = "zn-runtime"\n\n[lints.rust]\nunsafe_code = "deny"\n'
                                        '\n[lints.clippy]\npedantic = { level = "warn", priority = -1 }\n'
                                        'undocumented_unsafe_blocks = "deny"\n',
        UNSAFE_FILE: "#![allow(unsafe_code)]\nfn f() { unsafe { g() } }\n",
        ".github/workflows/ci.yml": "steps:\n  - uses: actions/checkout@" + "a" * 40 + "\n",
        "crates/zn-egress/Cargo.toml": '[package]\nname = "zn-egress"\n\n[lints]\nworkspace = true\n',
        "crates/zn-egress/src/lib.rs": "use tokio::net::lookup_host;\nfn c() { TcpStream::connect(a); }\n",
        "crates/zn-a/src/serve.rs": "// TcpStream::connect in a comment\nfn s() { let l = TcpListener::bind(a); "
                                    "let t = \"lookup_host reqwest\"; let my_lookup_hosts = 1; }\n",
    }
    bad = {
        ".cargo/config.toml": "",
        "rust-toolchain.toml": '[toolchain]\nchannel = "stable"\n',
        "crates/zn-a/src/lib.rs": "// ZN-E999\n",
        "Cargo.toml": '[workspace]\nmembers = ["crates/*", "tools/zn-t", "tools/gone"]\n\n'
                      '[workspace.dependencies]\nrand = "1"\n'
                      'sql = { path = "crates/zn-sql", package = "zn-sql", features = ["meter"] }\n',
        "tools/zn-t/Cargo.toml": '[package]\nname = "zn-t"\n',
        "tools/zn-t/src/main.rs": "#![allow(\n    clippy::all,\n    unsafe_code,\n)]\nfn main() {}\n",
        ".github/workflows/ci.yml": "steps:\n  - uses: actions/checkout@v5\n",
        "dev/compose.yaml": "services:\n  db:\n    image: postgres:18\n",
        "crates/zn-b/src/lib.rs": "",
        "crates/zn-b/Cargo.toml": '[package]\nname = "zn-b"\n',
        "crates/zn-a/src/sneaky.rs": "fn f() { unsafe { g() } }\n#[allow(unsafe_code)]\nfn h() {}\nfn k() {\n    unsafe\n"
                                     "    {\n        g()\n    }\n}\n#[expect(\n    unsafe_code\n)]\nfn m() {}\n"
                                     "fn n() { let u = \"http://x\"; unsafe { g() } }\n#[unsafe(no_mangle)]\n"
                                     "fn p() { unsafe /* c */ { g() } }\n#[export_name = \"q\"]\n"
                                     "fn t() { let c = cr\"\\\"; unsafe { g() } }\n",
        "crates/zn-runtime/src/lib.rs": "unsafe impl Send for X {}\n",
        "crates/zn-runtime/Cargo.toml": '[package]\nname = "zn-runtime"\n\n[lints.rust]\nunsafe_code = "allow"\n',
        "crates/zn-a/src/net.rs": "use tokio::net::lookup_host;\nfn f() { TcpStream::connect(a) }\n"
                                  "use hyper_util::client::legacy;\nuse reqwest::Client;\n"
                                  "fn g() { (h, 1).to_socket_addrs() }\nfn h() { TcpStream\n    ::connect_timeout(a, t) }\n"
                                  "use tokio::net::{TcpSocket, UdpSocket};\nuse hyper::client::conn;\n",
        "crates/zn-a/tests/helper.rs": "fn t() { std::net::TcpStream::connect(a) }\n",
        "crates/zn-c/Cargo.toml": '[package]\nname = "zn-c"\n\n[lints]\nworkspace = true\n\n[dependencies]\n'
                                  'zn-testkit = { path = "../zn-testkit" }\n'
                                  'db = { path = "../zn-sql", package = "zn-sql", features = ["meter"] }\n\n'
                                  "[target.'cfg(unix)'.build-dependencies]\n"
                                  'zn-sql = { path = "../zn-sql", features = ["admin"] }\n',
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)

        def stage(contents: dict[str, str]) -> None:
            for path, text in contents.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text)
            git("add", "-A", cwd=root)

        stage(good)
        assert run(root, staged=False) == [], run(root, staged=False)
        assert run(root, staged=True), "new crate files without docs/status.md must fail when staged"
        stage(bad)
        found = "\n".join(run(root, staged=False))
        for expected in ("global-min-publish-age", "exact version", "ZN-E999", "'rand'", "full commit SHA",
                         "pinned by digest", "crates/zn-b", "sneaky.rs:1: unsafe", "sneaky.rs:2: unsafe",
                         "sneaky.rs:5: unsafe", "sneaky.rs:10: unsafe", "sneaky.rs:14: unsafe",
                         "sneaky.rs:15: unsafe", "sneaky.rs:16: unsafe", "sneaky.rs:17: unsafe",
                         "sneaky.rs:18: unsafe",
                         "zn-t/src/main.rs:1: unsafe",
                         "zn-t/Cargo.toml: needs [lints]", "member 'tools/gone'",
                         "zn-runtime/src/lib.rs:1: unsafe", "zn-b/Cargo.toml: needs [lints]",
                         "zn-runtime/Cargo.toml: [lints] must equal",
                         "net.rs:1: outbound network (lookup_host)", "net.rs:2: outbound network (TcpStream::connect)",
                         "net.rs:3: outbound network (hyper_util::client)", "net.rs:4: outbound network (reqwest)",
                         "net.rs:5: outbound network (to_socket_addrs)",
                         "net.rs:6: outbound network (TcpStream ::connect_timeout)",
                         "net.rs:8: outbound network (TcpSocket)", "net.rs:8: outbound network (UdpSocket)",
                         "net.rs:9: outbound network (hyper::client)",
                         "zn-a/tests/helper.rs:1: outbound network",
                         "zn-c/Cargo.toml: zn-testkit only as a dev-dependency",
                         "zn-c/Cargo.toml: zn-sql feature 'meter' only in dev-dependencies",
                         "zn-c/Cargo.toml: zn-sql feature 'admin' only in dev-dependencies",
                         "Cargo.toml: [workspace.dependencies] zn-sql feature 'meter' reaches normal builds"):
            assert expected in found, f"self-test: no error mentioning {expected!r} in:\n{found}"
    print("check_repo self-test passed")


def check_egress(files: list[str], cwd: Path) -> list[str]:
    crates, _ = rust_crates(files, cwd)
    errors = []
    for f in files:
        if f.endswith(".rs") and not f.startswith(EGRESS_DIR) and any(f.startswith(f"{d}/") for d in crates):
            code = RUST_NOISE.sub(lambda m: " " + "\n" * m.group(0).count("\n"), read(f, cwd) or "")
            for m in EGRESS_CODE.finditer(code):
                n = code.count("\n", 0, m.start()) + 1
                errors.append(f"{f}:{n}: outbound network ({' '.join(m.group(0).split())}) is allowed only in "
                              f"{EGRESS_DIR} (CLAUDE.md rule 12)")
    return errors


def check_test_only(files: list[str], cwd: Path) -> list[str]:
    """zn-testkit only as a dev-dependency, and zn-sql's test-only features only in dev-dependencies (or in
    zn-testkit's own dependencies)."""
    crates, _ = rust_crates(files, cwd)
    errors = []
    for d in sorted(crates):
        data = tomllib.loads(read(f"{d}/Cargo.toml", cwd) or "")
        own = data.get("package", {}).get("name", "")
        tables = [data.get("dependencies", {}), data.get("build-dependencies", {})]
        for target in data.get("target", {}).values():
            tables += [target.get("dependencies", {}), target.get("build-dependencies", {})]
        for table in tables:
            for key, spec in table.items():
                name = spec.get("package", key) if isinstance(spec, dict) else key
                if name == TESTKIT:
                    errors.append(f"{d}/Cargo.toml: {TESTKIT} only as a dev-dependency")
                features = set(spec.get("features", [])) if isinstance(spec, dict) else set()
                for feature in sorted(features & TEST_ONLY_FEATURES.get(name, set())):
                    if own != TESTKIT:
                        errors.append(f"{d}/Cargo.toml: {name} feature {feature!r} only in dev-dependencies "
                                      f"(or through {TESTKIT})")
    # A feature set in [workspace.dependencies] reaches every member that inherits the entry, normal
    # dependencies included, so the test-only ones are never set there.
    shared = tomllib.loads(read("Cargo.toml", cwd) or "").get("workspace", {}).get("dependencies", {})
    for key, spec in shared.items():
        name = spec.get("package", key) if isinstance(spec, dict) else key
        features = set(spec.get("features", [])) if isinstance(spec, dict) else set()
        for feature in sorted(features & TEST_ONLY_FEATURES.get(name, set())):
            errors.append(f"Cargo.toml: [workspace.dependencies] {name} feature {feature!r} reaches normal "
                          "builds; set it only in a crate's dev-dependencies")
    return errors


def main() -> int:
    if "--self-test" in sys.argv:
        self_test()
        return 0
    root = Path(git("rev-parse", "--show-toplevel", cwd=Path.cwd()).strip())
    errors = run(root, staged="--staged" in sys.argv)
    for e in errors:
        print(f"check_repo: {e}", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
