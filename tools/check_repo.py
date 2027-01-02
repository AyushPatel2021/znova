#!/usr/bin/env python3
"""Repository consistency checks: pinned configuration and documentation that never goes stale.

    tools/check_repo.py              check the staged index (pre-commit) or HEAD (CI)
    tools/check_repo.py --staged     also require docs/status.md when files are added or removed
    tools/check_repo.py --base REV   the same for the changes from REV to HEAD (CI, on a pull request)
    tools/check_repo.py --self-test  prove each rule fails when it should

Standard library only. Reads file contents from the git index, so it checks what is being committed.
"""

import ast
import datetime
import functools
import json
import math
import os
import re
import shlex
import subprocess
import sys
import tempfile
import tomllib
from collections.abc import Callable, Iterable
from pathlib import Path
from typing import Any

# `\bZN-...`, with the boundary looked at after the plain text, which the engine then finds without trying each offset.
CODE = re.compile(r"ZN-(?<!\wZN-)[A-Z]\d{3}\b")
SHA_PIN = re.compile(r"^\s*-?\s*uses:\s*[\w.-]+/[\w./-]+@[0-9a-f]{40}\b")
USES = re.compile(r"^\s*-?\s*uses:\s*(\S+)")
EXACT = re.compile(r"^\d+\.\d+\.\d+$")
# CLAUDE.md rule 13: unsafe code lives in this one file of the one crate allowed it.
UNSAFE_FILE = "crates/zn-runtime/src/quickjs/raw.rs"
UNSAFE_CRATE = "crates/zn-runtime/Cargo.toml"
UNSAFE_CODE = re.compile(r"\bunsafe\s*(\{|\(|fn\b|impl\b|trait\b|extern\b)|\b(allow|expect)\s*\([^)]*\bunsafe_code\b"
                         r"|\b(no_mangle|export_name|link_section)\b")
# Comments (block comments nest, as in Rust) and string, raw-string and char literals: blanked (newlines
# kept) by `blank_rust` before every source scan. Each match is one whole token, its last group naming it
# (`RUST_TOKEN_KINDS`) and, for a string, holding its body; only a block comment that nests or never ends matches as
# its opening alone, and `rust_tokens` follows it. Every alternative starts with a plain character, so the engine
# skips to the next one of them; a prefix's "no word character before it" is looked at after it (`b(?<!\w.)`).
RUST_NOISE = re.compile(r"""//([^\n]*+)|/\*((?:[^*/]++|\*(?!/)|/(?!\*))*+)\*/|/(\*)"""
                        r"""|"((?:[^"\\]++|\\.)*+\\?)(?:"|\Z)"""
                        r"""|b(?<!\w.)"((?:[^"\\]++|\\.)*+\\?)(?:"|\Z)|c(?<!\w.)"((?:[^"\\]++|\\.)*+\\?)(?:"|\Z)"""
                        r"""|r(?<!\w.)(#*)"(.*?)(?:"\7|\Z)|b(?<!\w.)r(#*)"(.*?)(?:"\9|\Z)|c(?<!\w.)r(#*)"(.*?)(?:"\11|\Z)"""
                        r"""|'(\\(?:u\{[0-9a-fA-F]{1,6}\}|x[0-9a-fA-F]{2}|[^\n])|[^'\\\n])'""", re.S)
RUST_TOKEN_KINDS = {1: "comment", 2: "comment", 3: "open", 4: "string", 5: "string", 6: "string", 8: "string",
                    10: "string", 12: "string", 13: "char"}
# zn-runtime's own lint table: the workspace lints with these overrides, nothing else.
UNSAFE_CRATE_LINTS = {"rust": {"unsafe_code": "deny"}, "clippy": {"undocumented_unsafe_blocks": "deny"}}
# CLAUDE.md rule 12: only zn-egress opens outbound connections or resolves names. Besides the four named
# in the rule (TcpStream::connect, lookup_host, hyper_util::client, reqwest) this refuses their direct
# equivalents: std's to_socket_addrs (a DNS lookup), tokio's TcpSocket and UdpSocket, and hyper's client
# module. Listening (TcpListener) is not egress. The database connection is opened inside tokio-postgres,
# behind zn-sql, not in our source: deny.toml keeps that crate to zn-sql, so no exemption is needed here.
EGRESS_DIR = "crates/zn-egress/"
# Test-only switches of zn-sql: the owner-side `admin` module and the round-trip `meter`; of zn-install: the
# scripted page clock `test-clock`, which can turn the recompute page budget off (decisions 5 "Page budget";
# only zn-install's own dev-dependency on itself sets it); of zn-jobs: `test-pass`, the one-visit
# `Worker::pass` that runs a tenant's jobs without the host's admission check (decisions 2.3); of zn-server:
# `test-clock`, the hand-moved clock of the write allowances (decisions 8 "Writes per principal"). Only
# zn-testkit turns them on in a normal dependency, and zn-testkit itself is only ever a dev-dependency, so no
# build of a server, CLI or job runner carries any of them.
TEST_ONLY_FEATURES = {"zn-sql": {"admin", "meter"}, "zn-install": {"test-clock"}, "zn-jobs": {"test-pass"},
                      "zn-server": {"test-clock"}}
TESTKIT = "zn-testkit"
EGRESS_CODE = re.compile(r"\bTcpStream\s*::\s*connect\w*|\blookup_host\b|\bto_socket_addrs\b|\bTcpSocket\b"
                         r"|\bUdpSocket\b|\bhyper_util\s*::\s*client\b|\bhyper\s*::\s*client\b|\breqwest\b")
# The same client modules reached in ways the path above cannot see: a braced group of the crate naming
# `client` at any depth (`use hyper::{server, client::conn}`) or renaming the crate (`{self as h}`), a glob
# of the crate (`use hyper::*`), and the crate renamed (`use hyper as h;`, anywhere in a group as in
# `use {hyper as h};` or `use {std::io, hyper as h};`,
# `extern crate hyper_util as u;`),
# whose later paths no scan can follow. The group's braces are balanced, so nested groups count.
EGRESS_GROUP = re.compile(r"\bhyper(?:_util)?\s*::\s*\{")
EGRESS_GROUP_INNER = re.compile(r"\bclient\b|\bself\s+as\b")
EGRESS_RENAME = re.compile(r"\bhyper(?:_util)?\s*::\s*\*|\b(?:use|crate)\s+(?:::\s*)?hyper(?:_util)?\s+as\b"
                           r"|[{,]\s*(?:::\s*)?hyper(?:_util)?\s+as\b")
# docs/decisions.md section 8 "Limits per lane": outside tests every database pool and connection states its
# server-side bounds: `DbConfig::requests|jobs|install` (or a literal), `Control::connect_with`,
# `Admin::connect_with`. `DbConfig::new`, `Control::connect` and `Admin::connect` are for tests: code in
# tests/, examples/ and benches/, zn-testkit, an inline `#[cfg(test)] mod`, or a file of one.
# The path is matched, not the call, so `.map(DbConfig::new)`, `DbConfig::r#new(u)` and
# `DbConfig::new::<>(u)` are caught; so is any qualified path on the type (`<DbConfig>::new`). Aliases
# (`X as A`, `type A = X`, `type A<T = u8> = X`) are collected from every scanned file first. Qualified paths
# may carry a path prefix and a trait (`<zn_sql::DbConfig as Default>::`). Out of scope: paths built by a macro,
# and `Self::new` inside an `impl ... for DbConfig` (an extension trait on the foreign type).
UNBOUNDED_TYPES = {"Control": "connect", "Admin": "connect", "DbConfig": "new"}
CFG_TEST_MOD = re.compile(r"#\[cfg\(test\)\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*([;{])")
ALIAS_AS = re.compile(r"\b(?:r#)?(\w+)\s+as\s+(?:r#)?(\w+)")
ALIAS_TYPE = re.compile(r"type(?<!\wtype)\s+(?:r#)?(\w+)\s*(?:<[^;{}]*?>)?\s*(?:where\b[^=;{}]*)?=\s*([^;{}]*);")
LAST_SEGMENT = re.compile(r"(?:^|::)\s*(?:r#)?(\w+)\s*$")
# A connection opened without a lane's limits: `open_owned` only where the bounded paths and the test-only
# owner connection are built; tokio-postgres's own connect only in db.rs (tls.rs's TLS handshake
# `.connect(self.name, socket)` is not a database connect and stays allowed).
RAW_OPEN = re.compile(r"\bopen_owned\b")
RAW_OPEN_FILES = {"crates/zn-sql/src/db.rs", "crates/zn-sql/src/db/limits.rs", "crates/zn-sql/src/admin.rs"}
RAW_CONNECT = re.compile(r"\btokio_postgres\s*::\s*(?:connect(?:_raw)?\b|\{[^}]*\bconnect(?:_raw)?\b)"
                         r"|(?:\.|::)\s*connect(?:_raw)?\s*\(\s*(?:&?\s*[\w.]+\s*,\s*)?(?:NoTls|connector)\b")
RAW_CONNECT_FILES = {"crates/zn-sql/src/db.rs"}


def git(*args: str, cwd: Path) -> str:
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout


# The index's text of every tracked file while `run` checks one tree (keyed by its root), so each file is read once:
# INDEX_MANY as `read_many` gives it, INDEX_TEXT what `read` may answer from. The checks share these very strings, so
# what is derived from one (`blank_rust`, `rust_literals`, `test_mod_ranges`) is worked out once per run too.
INDEX_TEXT: dict[Path, dict[str, str]] = {}
INDEX_MANY: dict[Path, dict[str, str]] = {}


def read(path: str, cwd: Path) -> str | None:
    cached = INDEX_TEXT.get(cwd)
    if cached is not None and path in cached:
        return cached[path]
    try:
        return git("show", f":{path}", cwd=cwd)
    except subprocess.CalledProcessError:
        return None


# A container image in a compose file or a workflow: an `image:` key, or a step's `*_IMAGE:` variable that a
# `docker pull` reads (the rust job starts Postgres in a step, so it can retry and try a second registry), also as
# a list item (`- image:`) and quoted. Each is pinned by digest, and one image name (its tag cut after the last
# `/`, so a registry's port stays) carries one digest everywhere, so CI tests the Postgres developers run.
IMAGE_LINE = re.compile(r"^\s*(?:-\s+)?(?:image|[A-Z][A-Z0-9_]*_IMAGE):\s*[\"']?(?P<ref>[^\s\"'#]+)")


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
    errors += check_pnpm_pin(cwd)
    digests: dict[str, set[str]] = {}
    for f in files:
        text = read(f, cwd) or ""
        workflow = f.startswith(".github/workflows/")
        if workflow:
            for n, line in enumerate(text.splitlines(), 1):
                if USES.match(line) and not SHA_PIN.match(line):
                    errors.append(f"{f}:{n}: actions must be pinned to a full commit SHA")
        if workflow or re.search(r"(^|/)compose[^/]*\.ya?ml$", f):
            for n, line in enumerate(text.splitlines(), 1):
                image = IMAGE_LINE.match(line)
                if not image:
                    continue
                name, _, digest = image["ref"].partition("@sha256:")
                if not digest:
                    errors.append(f"{f}:{n}: images must be pinned by digest (@sha256:)")
                    continue
                digests.setdefault(re.sub(r":[^/]*$", "", name), set()).add(digest)
        if f.endswith("package.json"):
            scripts = json.loads(text).get("scripts", {})
            for name, cmd in scripts.items():
                if re.search(r"\b(npx|pnpm dlx)\b", cmd):
                    errors.append(f"{f}: script {name!r} uses npx or pnpm dlx")
    errors += [f"image {name} is pinned to {len(found)} digests (CI and dev/compose.yaml run one image)"
               for name, found in sorted(digests.items()) if len(found) > 1]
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


def check_docs(files: list[str], cwd: Path, staged: bool, base: str | None = None) -> list[str]:
    errors = []
    codes_doc = read("docs/error-codes.md", cwd) or ""
    documented = set(CODE.findall(codes_doc))
    for f in files:
        if f.startswith(("crates/", "packages/", "modules/")):
            for code in sorted(codes_in(read(f, cwd) or "") - documented):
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
    if staged or base:
        since = ["--cached"] if staged else [f"{base}...HEAD"]
        changed = git("diff", *since, "--name-status", "--no-renames", cwd=cwd).splitlines()
        structural = [line for line in changed if line[:1] in "AD" and
                      line.split("\t", 1)[1].startswith(("crates/", "packages/", "modules/"))]
        touched = any(line.split("\t", 1)[1] in STATUS_FILES for line in changed)
        if structural and not touched:
            errors.append("files were added or removed under crates/, packages/ or modules/: "
                          "update docs/status.md (or docs/status-history.md or docs/status-detail.md) in the same change")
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
    in_crate = under(crates)
    for f in files:
        if f.endswith(".rs") and f != UNSAFE_FILE and f.startswith(in_crate):
            # The whole file with comments and literals blanked, so attributes and blocks split over lines
            # match and nothing quoted does.
            code = blank_rust(read(f, cwd) or "")
            for m in finds(UNSAFE_CODE, code):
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


def run(cwd: Path, staged: bool, base: str | None = None) -> list[str]:
    files = git("ls-files", cwd=cwd).splitlines()
    # Every check reads the index: one `git cat-file --batch` for all of it, not one `git show` per read (G-crperf:
    # 3,800 processes were 28 of the 52 seconds a commit waited). Held for this run only. An entry read_many gives
    # as empty (a non-blob, or an empty file) or with U+FFFD (not UTF-8, which `git show` would refuse) is left out,
    # so `read` gives it exactly as before.
    INDEX_MANY[cwd] = read_many(files, cwd)
    INDEX_TEXT[cwd] = {p: t for p, t in INDEX_MANY[cwd].items() if t and "\ufffd" not in t}
    try:
        # The checks below parse the manifests: a broken one is named here instead of ending in a traceback.
        broken = check_manifests(files, cwd)
        if broken:
            return broken
        return (check_config(files, cwd) + check_docs(files, cwd, staged, base) + check_unsafe(files, cwd)
                + check_egress(files, cwd) + check_test_only(files, cwd) + check_limits(files, cwd)
                + check_vectors(files, cwd) + check_stats(files, cwd) + check_semaphores(files, cwd)
                + check_private_paths(files, cwd) + check_sql_text(files, cwd) + check_workflows(files, cwd)
                + check_debug_secrets(files, cwd) + check_guide_settings(files, cwd) + check_tool_tests(files, cwd)
                + check_status_rows(files, cwd, base) + check_key_check_store(files, cwd)
                + check_unraised_codes(files, cwd) + check_status_numbers(files, cwd)
                + check_build_scripts(files, cwd) + check_module_imports(files, cwd) + check_version_labels(files, cwd)
                + check_ts_whitespace(files, cwd) + check_upgrade_paths(files, cwd)
                + check_test_util(files, cwd) + check_lock_members(files, cwd) + check_code_rows(files, cwd)
                + check_password_literals(files, cwd, base=base) + check_unchecked_pipes(files, cwd)
                + check_backend_signals(files, cwd) + check_bench_baselines(files, cwd)
                + check_clock_bounds(files, cwd, base=base) + check_test_files(files, cwd)
                + check_decimal_context(files, cwd) + check_review_section(files, cwd)
                + check_code_settings(files, cwd) + check_bench_measure(files, cwd) + check_vue_imports(files, cwd)
                + check_dependency_exceptions(files, cwd) + check_test_stdout(files, cwd)
                + check_note_dates(files, cwd, staged, base) + check_schema_copies(files, cwd)
                + check_status_review(files, cwd, staged, base) + check_dist_versions(files, cwd, staged, base)
                + check_migration_ids(files, cwd) + check_test_output(files, cwd)
                + check_overriding(files, cwd) + check_branch_check(files, cwd)
                + check_field_rights(files, cwd))
    finally:
        del INDEX_TEXT[cwd], INDEX_MANY[cwd]


def self_test() -> None:
    good = {
        ".cargo/config.toml": '[registry]\nglobal-min-publish-age = "7 days"\n',
        "rust-toolchain.toml": '[toolchain]\nchannel = "1.100.0"\n',
        ".nvmrc": "26.15.1\n",
        "tools/bench-baselines.json": '{"environment": {"libc6": "1", "libc6-dbg": "1", "valgrind": "1"}}\n',
        "docs/error-codes.md": "| ZN-E101 | x |\n",
        "docs/structure.md": "crates/\n  zn-a/\n  zn-runtime/\n  zn-egress/\n  zn-testkit/\n  zn-sql/\n  zn-server/\n"
                             "packages/\n  sdk/\n\n### Server and build settings\n\n```\n```\n",
        "DEPENDENCIES.md": "| Name | Ecosystem | Verdict |\n|---|---|---|\n| serde | crates.io | adopt |\n",
        "Cargo.toml": '[workspace]\nmembers = ["crates/*", "tools/zn-t/"]\n\n'
                      '[workspace.dependencies]\nserde = "1"\n\n[workspace.lints.rust]\nunsafe_code = "forbid"\n'
                      '\n[workspace.lints.clippy]\npedantic = { level = "warn", priority = -1 }\n',
        "crates/zn-a/Cargo.toml": '[package]\nname = "zn-a"\n\n[lints]\nworkspace = true\n\n[dependencies]\n'
                                  'zn-sql = { path = "../zn-sql" }\n\n[dev-dependencies]\n'
                                  'zn-testkit = { path = "../zn-testkit" }\n'
                                  'zn-sql = { path = "../zn-sql", features = ["admin", "meter"] }\n'
                                  'zn-install = { path = "../zn-install", features = ["test-clock"] }\n',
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
        ".github/workflows/ci.yml": "permissions: {}\nsteps:\n  - uses: actions/checkout@" + "a" * 40 + "\n    env:\n"
                                    "      A_IMAGE: \"localhost:5000/x:1@sha256:cc\"\n"
                                    "      B_IMAGE: 'localhost:5000/y:1@sha256:dd'\n",
        "crates/zn-egress/Cargo.toml": '[package]\nname = "zn-egress"\n\n[lints]\nworkspace = true\n',
        "crates/zn-egress/src/lib.rs": "use tokio::net::lookup_host;\nfn c() { TcpStream::connect(a); }\n",
        # Uses its DEBUG_SECRET_ALLOWED entry, which reads as stale in a member without the type.
        "crates/zn-egress/src/client.rs": "#[derive(Debug)]\npub struct EgressStats {\n    pub secrets: S,\n}\n",
        "crates/zn-egress/src/secret.rs": "#[derive(Debug)]\npub struct SecretStats {\n    pub sealed: u64,\n}\n"
                                          "#[derive(Debug)]\nstruct SecretMeter {\n    sealed: u64,\n}\n",
        "crates/zn-a/src/serve.rs": "// TcpStream::connect in a comment\nfn s() { let l = TcpListener::bind(a); "
                                    "let t = \"lookup_host reqwest\"; let my_lookup_hosts = 1; }\n",
        "crates/zn-a/src/pool.rs": "// DbConfig::new(u) in a comment\nfn p() { Db::connect(&DbConfig::requests(u)); "
                                   "Control::connect_with(u, Limits::CONTROL); let s = \"Admin::connect(\"; }\n"
                                   "#[cfg(test)]\nmod probe;\n#[cfg(test)]\nmod tests {\n    fn t() { DbConfig::new(u); "
                                   "Admin::connect(u); }\n}\n",
        "crates/zn-a/src/pool/probe.rs": "fn p() { Control::connect(u); }\n",
        "crates/zn-a/src/quiet.rs": "/* outer /* inner */ DbConfig::new(u) */\ntype Buf = Vec<u8>;\n"
                                    "fn q() { Buf::new(); let c = '{'; DbConfig::new_like(u); }\n"
                                    "#[cfg(test)]\nmod tests {\n    /* } */ fn t() { DbConfig::new(u); }\n}\n",
        "crates/zn-sql/Cargo.toml": '[package]\nname = "zn-sql"\n\n[lints]\nworkspace = true\n',
        "crates/zn-sql/src/db.rs": "fn o() { cfg.connect(NoTls); tokio_postgres::connect(u, NoTls); }\n"
                                   "pub(crate) fn open_owned() {}\n",
        "crates/zn-sql/src/tls.rs": "fn h() { connector.connect(self.name, socket) }\n",
        "crates/zn-sql/src/db/lane.rs": "fn l() { Arc::new(Semaphore::new(size)) }\n",
        "crates/zn-a/src/fair.rs": "// Semaphore::new in a comment\nfn f() { Fair::new(4, 2); "
                                   "let s = \"Semaphore::new(1)\"; }\n",
        # The stats rule: the operator listener names the file of that fair share.
        "crates/zn-server/src/metrics.rs": "//! Fair::new: crates/zn-a/src/fair.rs -> pool \"a\".\n",
        # The build script and rule 5 gates fail closed on a repository without these (issue #339).
        "deny.toml": "[bans.build]\nallow-build-scripts = [{ name = \"libc\" }]\n",
        "Cargo.lock": "version = 4\n\n[[package]]\nname = \"libc\"\n"
                      + "".join(f'[[package]]\nname = "{name}"\ndependencies = {deps}\n' for name, deps in (
                          ("zn-a", '["zn-install", "zn-sql", "zn-testkit"]'), ("zn-testkit", '["zn-sql"]'),
                          ("zn-egress", "[]"), ("zn-runtime", "[]"), ("zn-sql", "[]"), ("zn-t", "[]"))),
        "modules/base/module.ts": "export default {};\n",
        "packages/sdk/package.json": "{\"name\": \"@znova/sdk\"}\n",
        "packages/sdk/src/index.ts": "export {};\n",
        # The schema copies gate fails a repository whose SDK ships no schema.
        "spec/a.schema.json": "{}\n",
        "packages/sdk/schema/a.schema.json": "{}\n",
        # The Vue import gate: its one wrapper (VUE_IMPORT_ALLOWED), or the entry fails as stale.
        "packages/sdk/src/view-parse.ts": "import type * as Vue from \"@vue/compiler-dom\";\n",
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
        ".github/workflows/ci.yml": "steps:\n  - uses: actions/checkout@v5\n    env:\n"
                                    "      PG_IMAGE: pgvector/pgvector:0.8.7-pg18\n"
                                    "      DB_IMAGE: redis@sha256:aa\n      CACHE_IMAGE: redis:8@sha256:bb\n"
                                    "      Q_IMAGE: \"alpine:3\"\n  - image: busybox:1\n",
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
                                  "use tokio::net::{TcpSocket, UdpSocket};\nuse hyper::client::conn;\n"
                                  "use hyper::{server, client::conn};\nuse hyper_util::{rt::{TokioIo},\n client};\n"
                                  "use hyper::{self as h};\nuse hyper::*;\nuse hyper as h2;\n"
                                  "extern crate hyper_util as u;\nuse hyper::{server::conn::http1, rt};\n"
                                  "use {hyper as h3, std::io};\nuse {std::io, hyper_util as u2};\n",
        "crates/zn-a/tests/helper.rs": "fn t() { std::net::TcpStream::connect(a) }\n",
        "crates/zn-c/Cargo.toml": '[package]\nname = "zn-c"\n\n[lints]\nworkspace = true\n\n[dependencies]\n'
                                  'zn-testkit = { path = "../zn-testkit" }\n'
                                  'db = { path = "../zn-sql", package = "zn-sql", features = ["meter"] }\n\n'
                                  'zn-install = { path = "../zn-install", features = ["test-clock"] }\n'
                                  'zn-jobs = { path = "../zn-jobs", features = ["test-pass"] }\n\n'
                                  "[target.'cfg(unix)'.build-dependencies]\n"
                                  'zn-sql = { path = "../zn-sql", features = ["admin"] }\n\n'
                                  '[dev-dependencies]\ntokio = { version = "1", features = ["test-util"] }\n',
        "docs/error-codes.md": "| `ZN-E101` | x |\n| `ZN-E101` | y |\n",
        "crates/zn-a/src/pools.rs": "fn a() { Db::connect(&DbConfig::new(u)) }\nfn b() { Control::connect(u) }\n"
                                    "fn c() { zn_sql::admin::Admin\n    ::connect(u) }\n#[cfg(test)]\nfn d() { DbConfig::new(u) }\n",
        "crates/zn-a/src/early.rs": "#[cfg(test)]\nmod early {\n    fn t() { DbConfig::new(u); }\n}\n"
                                    "fn after() { DbConfig::new(u) }\n",
        "crates/zn-a/src/alias.rs": "use zn_sql::control::Control as C;\nuse zn_sql::{DbConfig as Pool};\n"
                                    "fn a() { C::connect(u) }\nfn b() { Pool::new(u) }\nfn c() { open_owned(&e) }\n",
        "crates/zn-a/src/reexport.rs": "pub use zn_sql::DbConfig as Shared;\n",
        "crates/zn-a/src/dodge.rs": "fn a() { let p = urls.map(DbConfig::new); }\n"
                                    "fn b() { DbConfig::r#new(u); Control::r#connect(u); }\n"
                                    "fn c() { <DbConfig>::new(u) }\ntype P = zn_sql::DbConfig;\nfn d() { P::new(u) }\n"
                                    "fn e() { DbConfig::new::<>(u) }\nfn f() { Shared::new(u) }\n"
                                    "type Q = Shared; fn g() { Q::new(u) }\n"
                                    "fn h() { <zn_sql::DbConfig>::new(u) }\n"
                                    "fn i() { <::zn_sql::DbConfig as From<String>>::from(u) }\n"
                                    "type R<T = Vec<u8>> = DbConfig; fn j() { R::new(u) }\n",
        "crates/zn-a/src/nested.rs": "#[cfg(test)]\nmod early {\n    /* /* */ { */\n    fn t() { DbConfig::new(u); }\n}\n"
                                     "fn after() { DbConfig::new(u) }\n",
        "crates/zn-a/src/unclosed.rs": "#[cfg(test)]\nmod t {\n    fn t() { DbConfig::new(u); }\n",
        "crates/zn-a/src/sem.rs": "fn s() { Semaphore::new(4) }\nuse tokio::sync::Semaphore as Gate;\n"
                                  "fn t() { tokio::sync::Semaphore\n    ::const_new(1) }\n"
                                  "type Lock = tokio::sync::Semaphore;\nfn u() { Lock::new(2) }\n"
                                  "fn v() { <Semaphore>::new(3) }\nfn w() { <tokio::sync::Semaphore as Default>::default() }\n",
        "crates/zn-a/src/sem_use.rs": "fn x() { Gate::new(1) }\nfn y() { r#Lock::const_new(1) }\n",
        "crates/zn-sql/src/control.rs": "fn c() { tokio_postgres::connect(u, NoTls) }\nfn d() { cfg.connect(NoTls) }\n"
                                        "fn e() { cfg.connect_raw(s, connector.clone()) }\n"
                                        "use tokio_postgres::{Config, connect};\nfn f() { let o = open_owned; }\n",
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
        # The same rule over a pull request's commits (CI): files added since the base without status.md.
        commit = ("-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m")
        (root / "docs/status.md").write_text("# Status\n\n## System reviews\n")
        git("add", "docs/status.md", cwd=root)
        git(*commit, "base", cwd=root)
        assert run(root, staged=False, base="HEAD") == [], run(root, staged=False, base="HEAD")
        (root / "crates/zn-sql/src/extra.rs").write_text("")
        git("add", "crates/zn-sql/src/extra.rs", cwd=root)
        git(*commit, "add a file", cwd=root)
        assert any("docs/status.md" in e for e in run(root, staged=False, base="HEAD~1")), \
            "files added since the base without docs/status.md must fail"
        git("rm", "-q", "crates/zn-sql/src/extra.rs", cwd=root)
        git(*commit, "remove it again", cwd=root)
        # Any of the three status files counts as the update: a new crate file beside one of them passes.
        for other in ("docs/status-history.md", "docs/status-detail.md"):
            (root / "crates/zn-sql/src/extra.rs").write_text("")
            (root / other).write_text("# Status other\n")
            git("add", "crates/zn-sql/src/extra.rs", other, cwd=root)
            assert not any("in the same change" in e for e in run(root, staged=True)), (other, run(root, staged=True))
            git("rm", "-q", "-f", "--cached", "crates/zn-sql/src/extra.rs", other, cwd=root)
            (root / "crates/zn-sql/src/extra.rs").unlink()
            (root / other).unlink()
        stage(bad)
        found = "\n".join(run(root, staged=False))
        for expected in ("zn-c/Cargo.toml: tokio's test-util", "zn-c/Cargo.toml: Cargo.lock has no package",
                         "error-codes.md:2: ZN-E101 already has a row", "global-min-publish-age", "exact version", "ZN-E999", "'rand'", "full commit SHA",
                         "pinned by digest", "ci.yml:4: images must be pinned", "ci.yml:7: images must be pinned",
                         "ci.yml:8: images must be pinned", "image redis is pinned to 2 digests", "crates/zn-b",
                         "sneaky.rs:1: unsafe", "sneaky.rs:2: unsafe",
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
                         "net.rs:10: outbound network (hyper group: client)",
                         "net.rs:12: outbound network (hyper group: client)",
                         "net.rs:13: outbound network (hyper group: self as)",
                         "net.rs:14: outbound network (hyper renamed: hyper::*)",
                         "net.rs:15: outbound network (hyper renamed: use hyper as)",
                         "net.rs:16: outbound network (hyper renamed: crate hyper_util as)",
                         "net.rs:18: outbound network (hyper renamed: {hyper as)",
                         "net.rs:19: outbound network (hyper renamed: , hyper_util as)",
                         "zn-a/tests/helper.rs:1: outbound network",
                         "zn-c/Cargo.toml: zn-testkit only as a dev-dependency",
                         "zn-c/Cargo.toml: zn-sql feature 'meter' only in dev-dependencies",
                         "zn-c/Cargo.toml: zn-sql feature 'admin' only in dev-dependencies",
                         "zn-c/Cargo.toml: zn-install feature 'test-clock' only in dev-dependencies",
                         "zn-c/Cargo.toml: zn-jobs feature 'test-pass' only in dev-dependencies",
                         "Cargo.toml: [workspace.dependencies] zn-sql feature 'meter' reaches normal builds",
                         "pools.rs:1: a database pool without explicit limits (DbConfig::new)",
                         "pools.rs:2: a database pool without explicit limits (Control::connect)",
                         "pools.rs:3: a database pool without explicit limits (Admin ::connect)",
                         "pools.rs:6: a database pool without explicit limits (DbConfig::new)",
                         "early.rs:5: a database pool without explicit limits (DbConfig::new)",
                         "alias.rs:3: a database pool without explicit limits (C::connect)",
                         "alias.rs:4: a database pool without explicit limits (Pool::new)",
                         "alias.rs:5: a database pool without explicit limits (open_owned)",
                         f"dodge.rs:1: {LIMIT} (DbConfig::new)", f"dodge.rs:2: {LIMIT} (DbConfig::r#new)",
                         f"dodge.rs:2: {LIMIT} (Control::r#connect)", f"dodge.rs:3: {LIMIT} (<DbConfig>::)",
                         f"dodge.rs:5: {LIMIT} (P::new)", f"dodge.rs:6: {LIMIT} (DbConfig::new)",
                         f"dodge.rs:7: {LIMIT} (Shared::new)", f"dodge.rs:8: {LIMIT} (Q::new)",
                         f"dodge.rs:9: {LIMIT} (<zn_sql::DbConfig>::)",
                         f"dodge.rs:10: {LIMIT} (<::zn_sql::DbConfig as From<String>>::)",
                         f"dodge.rs:11: {LIMIT} (R::new)",
                         f"nested.rs:6: {LIMIT} (DbConfig::new)",
                         "unclosed.rs:1: a #[cfg(test)] mod whose braces never close",
                         f"unclosed.rs:3: {LIMIT} (DbConfig::new)",
                         f"control.rs:1: {LIMIT} (tokio_postgres::connect)", f"control.rs:2: {LIMIT}",
                         f"control.rs:3: {LIMIT}", f"control.rs:4: {LIMIT}", f"control.rs:5: {LIMIT} (open_owned)",
                         f"sem.rs:1: {SEMAPHORE}", f"sem.rs:2: {SEMAPHORE}", f"sem.rs:3: {SEMAPHORE}",
                         f"sem.rs:5: {SEMAPHORE} (type Lock", f"sem.rs:6: {SEMAPHORE} (Lock::new)",
                         f"sem.rs:7: {SEMAPHORE} (<Semaphore>::)", f"sem.rs:8: {SEMAPHORE} (<tokio::sync::Semaphore",
                         f"sem_use.rs:1: {SEMAPHORE} (Gate::new)", f"sem_use.rs:2: {SEMAPHORE} (r#Lock::const_new)"):
            assert expected in found, f"self-test: no error mentioning {expected!r} in:\n{found}"
        for unexpected in ("net.rs:11:", "net.rs:17:", "nested.rs:4:", "quiet.rs", "zn-sql/src/db.rs", "zn-sql/src/tls.rs", "lane.rs", "fair.rs"):
            assert unexpected not in found, f"self-test: an error mentioning {unexpected!r} in:\n{found}"
        # An allowlist entry whose file holds no semaphore any more, or is gone, is stale.
        files = git("ls-files", cwd=root).splitlines()
        stale = "\n".join(check_semaphores(files, root, {"crates/zn-a/src/fair.rs": "r", "crates/zn-a/src/gone.rs": "r",
                                                         "crates/zn-sql/src/db/lane.rs": "r"}))
        for expected in ("crates/zn-a/src/fair.rs: a stale", "crates/zn-a/src/gone.rs: a stale"):
            assert expected in stale, f"self-test: no error mentioning {expected!r} in:\n{stale}"
        assert "lane.rs" not in stale, stale
    for generator_path, vector_path in VECTOR_PAIRS.items():
        with tempfile.TemporaryDirectory() as tmp:
            # Each pair of vectors: the generator's output passes, one hand-edited vector fails.
            root = Path(tmp)
            git("init", "-q", cwd=root)
            generator = (Path(__file__).resolve().parent.parent / generator_path).read_text()
            vectors = subprocess.run([sys.executable, "-I", "-", "--stdout"], input=generator, capture_output=True,
                                     text=True, check=True).stdout
            (root / "tools").mkdir()
            (root / "spec" / "vectors").mkdir(parents=True)
            (root / generator_path).write_text(generator)
            (root / vector_path).write_text(vectors)
            git("add", generator_path, vector_path, cwd=root)
            assert check_vectors(git("ls-files", cwd=root).splitlines(), root) == []
            edited = vectors.replace('"description": "', '"description": "1', 1)
            assert edited != vectors
            (root / vector_path).write_text(edited)
            git("add", vector_path, cwd=root)
            found = check_vectors(git("ls-files", cwd=root).splitlines(), root)
            assert found and vector_path in found[0], found
            git("rm", "-q", "--cached", vector_path, cwd=root)
            assert check_vectors(git("ls-files", cwd=root).splitlines(), root), "a missing vector file must fail"
            (root / vector_path).write_text(vectors)
            git("add", vector_path, cwd=root)
            git("mv", generator_path, "tools/renamed.py", cwd=root)
            found = check_vectors(git("ls-files", cwd=root).splitlines(), root)
            assert found and generator_path in found[0], "vectors without their generator must fail"
    with tempfile.TemporaryDirectory() as tmp:
        # A tracked tools/*_vectors.py that is not a key of VECTOR_PAIRS fails; another tools file does not.
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "tools").mkdir()
        (root / "tools" / "other_vectors.py").write_text("print()\n")
        (root / "tools" / "vectors_helper.py").write_text("print()\n")
        git("add", "tools/other_vectors.py", "tools/vectors_helper.py", cwd=root)
        found = check_vectors(git("ls-files", cwd=root).splitlines(), root)
        assert len(found) == 1 and "tools/other_vectors.py" in found[0] and "VECTOR_PAIRS" in found[0], found
    stats_self_test()
    private_paths_self_test()
    ts_whitespace_self_test()
    sql_text_self_test()
    debug_secrets_self_test()
    guide_settings_self_test()
    tool_tests_self_test()
    status_rows_self_test()
    key_check_store_self_test()
    unraised_codes_self_test()
    status_numbers_self_test()
    build_scripts_self_test()
    module_imports_self_test()
    version_labels_self_test()
    test_util_self_test()
    lock_members_self_test()
    code_rows_self_test()
    clock_bounds_self_test()
    password_literals_self_test()
    unchecked_pipes_self_test()
    backend_signals_self_test()
    bench_baselines_self_test()
    test_files_self_test()
    decimal_context_self_test()
    review_section_self_test()
    code_settings_self_test()
    bench_measure_self_test()
    vue_imports_self_test()
    dependency_exceptions_self_test()
    ts_clock_bounds_self_test()
    fixture_versions_self_test()
    test_stdout_self_test()
    note_dates_self_test()
    test_only_forward_self_test()
    schema_copies_self_test()
    status_review_self_test()
    typecheck_gate_self_test()
    dist_versions_self_test()
    migration_ids_self_test()
    test_output_self_test()
    overriding_self_test()
    branch_check_self_test()
    needed_words_self_test()
    field_rights_self_test()
    print("check_repo self-test passed")


# ── Manual bench measurement | #688 #707 ──

# A baseline measured by .github/workflows/bench-measure.yml is only good when that workflow builds and measures
# as ci.yml's perf job does, so the parts that move a count are the same lines in both.
BENCH_SETTINGS = re.compile(r"^\s*(runs-on|CARGO_INCREMENTAL|CARGO_PROFILE_\w+|CARGO_BUILD_\w+|CARGO_ENCODED_RUSTFLAGS"
                            r"|RUSTFLAGS|RUSTC_WRAPPER|ZN_BUILD_CACHE|ZN_BENCH_JOBS):")


def bench_parts(job: str, workflow: str) -> dict[str, list[str]]:
    """The toolchain and valgrind steps, the cargo cache's paths and key, and the build settings of a job and
    its workflow, comments left out."""
    lines = [line.rstrip() for line in job.splitlines() if line.strip() and not line.lstrip().startswith("#")]
    steps: list[list[str]] = [[]]
    for line in lines:
        if line.startswith("      - "):
            steps.append([])
        steps[-1].append(line)
    parts = {}
    for part, start in (("toolchain step", "      - name: toolchain"), ("valgrind step", "      - name: valgrind"),
                        ("cargo cache step", "      - name: cargo cache (restore")):
        found = next((s for s in steps if s and s[0].startswith(start)), [])
        if part == "cargo cache step":
            found = [line for line in found[1:] if not line.lstrip().startswith("restore-keys:")]
        parts[part] = found
    top = workflow.split("\njobs:", 1)[0]
    parts["build settings"] = sorted(line.strip() for line in [*top.splitlines(), *lines]
                                     if BENCH_SETTINGS.match(line))
    return parts


def check_bench_measure(files: list[str], cwd: Path) -> list[str]:
    measure_path, ci_path = ".github/workflows/bench-measure.yml", ".github/workflows/ci.yml"
    if measure_path not in files:
        return []
    ci, measure = read(ci_path, cwd) or "", read(measure_path, cwd) or ""
    ours = bench_parts(workflow_job(measure, "measure"), measure)
    theirs = bench_parts(workflow_job(ci, "perf"), ci)
    return [f"{measure_path}: the {part} differs from the perf job's in {ci_path} (or is missing); "
            "the two are kept the same, so the measured numbers are the ones the gate compares"
            for part in ours if not ours[part] or ours[part] != theirs[part]]


def bench_measure_self_test() -> None:
    steps = ("    runs-on: ubuntu-24.04\n    steps:\n      - name: toolchain (pinned)\n        run: rustup\n"
             "      - name: cargo cache (restore only)\n        with:\n          key: k\n          restore-keys: a\n"
             "      # a comment\n      - name: valgrind (package)\n        run: apt\n"
             "      - run: bench\n        env:\n          ZN_BENCH_JOBS: 4\n")
    ci = 'env:\n  CARGO_INCREMENTAL: "0"\njobs:\n  perf:\n' + steps + "\n  # next\n  upgrade:\n    runs-on: x\n"
    good = 'env:\n  CARGO_INCREMENTAL: "0"\njobs:\n  measure:\n' + steps.replace("restore-keys: a", "restore-keys: b")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / ".github/workflows").mkdir(parents=True)

        def found(measure: str) -> list[str]:
            (root / ".github/workflows/ci.yml").write_text(ci)
            (root / ".github/workflows/bench-measure.yml").write_text(measure)
            git("add", ".github", cwd=root)
            return check_bench_measure(git("ls-files", cwd=root).splitlines(), root)

        assert found(good) == [], found(good)
        for old, new, part in (("run: rustup", "run: rustup nightly", "toolchain step"),
                               ("run: apt", "run: apt other", "valgrind step"), ("key: k", "key: j", "cargo cache step"),
                               ("ZN_BENCH_JOBS: 4", "ZN_BENCH_JOBS: 2", "build settings"),
                               ('CARGO_INCREMENTAL: "0"', 'CARGO_INCREMENTAL: "1"', "build settings"),
                               ("- name: valgrind", "- name: other", "valgrind step"),
                               *(('CARGO_INCREMENTAL: "0"', f'CARGO_INCREMENTAL: "0"\n  {name}: x', "build settings")
                                 for name in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_RUSTFLAGS",
                                              "RUSTC_WRAPPER"))):
            errors = found(good.replace(old, new))
            assert len(errors) == 1 and part in errors[0], (old, errors)


LIMIT = "a database pool without explicit limits"


def check_egress(files: list[str], cwd: Path) -> list[str]:
    crates, _ = rust_crates(files, cwd)
    errors, in_crate = [], under(crates)
    for f in files:
        if f.endswith(".rs") and not f.startswith(EGRESS_DIR) and f.startswith(in_crate):
            code = blank_rust(read(f, cwd) or "")
            for m in finds(EGRESS_CODE, code):
                n = code.count("\n", 0, m.start()) + 1
                errors.append(f"{f}:{n}: outbound network ({' '.join(m.group(0).split())}) is allowed only in "
                              f"{EGRESS_DIR} (CLAUDE.md rule 12)")
            for n, what in egress_hidden(code):
                errors.append(f"{f}:{n}: outbound network ({what}) is allowed only in {EGRESS_DIR} "
                              f"(CLAUDE.md rule 12)")
    return errors


def egress_hidden(code: str) -> list[tuple[int, str]]:
    """The hyper client modules reached through a braced group, a glob or a renamed crate (`EGRESS_GROUP`,
    `EGRESS_RENAME`): each with its line."""
    found = []
    for m in finds(EGRESS_GROUP, code):
        depth, end = 1, m.end()
        while end < len(code) and depth:
            depth += {"{": 1, "}": -1}.get(code[end], 0)
            end += 1
        inner = EGRESS_GROUP_INNER.search(code, m.end(), end)
        if inner:
            found.append((code.count("\n", 0, inner.start()) + 1, f"hyper group: {inner.group(0)}"))
    for m in finds(EGRESS_RENAME, code):
        found.append((code.count("\n", 0, m.start()) + 1, f"hyper renamed: {' '.join(m.group(0).split())}"))
    return found


def check_test_only(files: list[str], cwd: Path) -> list[str]:
    """zn-testkit only as a dev-dependency, and the test-only features (`TEST_ONLY_FEATURES`, and every feature of a
    workspace crate that forwards one, `forwarded_test_only`) only in dev-dependencies (or in zn-testkit's own
    dependencies), never in a crate's `default`."""
    crates, _ = rust_crates(files, cwd)
    test_only = forwarded_test_only(crates, cwd)
    # An entry inherited from [workspace.dependencies] (`workspace = true`) takes that entry's `package`.
    shared = tomllib.loads(read("Cargo.toml", cwd) or "").get("workspace", {}).get("dependencies", {})
    errors = []
    for d in sorted(crates):
        data = tomllib.loads(read(f"{d}/Cargo.toml", cwd) or "")
        own = data.get("package", {}).get("name", "")
        tables = [data.get("dependencies", {}), data.get("build-dependencies", {})]
        for target in data.get("target", {}).values():
            tables += [target.get("dependencies", {}), target.get("build-dependencies", {})]
        for table in tables:
            for key, spec in table.items():
                name = real_name(key, spec, shared)
                if name == TESTKIT:
                    errors.append(f"{d}/Cargo.toml: {TESTKIT} only as a dev-dependency")
                features = set(spec.get("features", [])) if isinstance(spec, dict) else set()
                for feature in sorted(features & set(test_only.get(name, {}))):
                    if own != TESTKIT:
                        errors.append(f"{d}/Cargo.toml: {name} feature {feature!r} only in dev-dependencies "
                                      f"(or through {TESTKIT}){forwards(name, feature, test_only)}")
        # `default` is on in every build that does not opt out, so it never forwards a test-only feature.
        if own != TESTKIT and "default" in test_only.get(own, {}):
            errors.append(f"{d}/Cargo.toml: [features] default turns on {test_only[own]['default']}, a test-only "
                          "feature, in every normal build; forward it from a feature only dev-dependencies turn on")
    # A feature set in [workspace.dependencies] reaches every member that inherits the entry, normal
    # dependencies included, so the test-only ones are never set there.
    for key, spec in shared.items():
        name = spec.get("package", key) if isinstance(spec, dict) else key
        features = set(spec.get("features", [])) if isinstance(spec, dict) else set()
        for feature in sorted(features & set(test_only.get(name, {}))):
            errors.append(f"Cargo.toml: [workspace.dependencies] {name} feature {feature!r} reaches normal "
                          f"builds; set it only in a crate's dev-dependencies{forwards(name, feature, test_only)}")
    return errors


@functools.lru_cache(maxsize=4096)
def without_test_mods(code: str) -> tuple[str, int | None]:
    """`code` with every inline `#[cfg(test)] mod name { ... }` blanked to its matching brace (newlines kept), so
    nothing before or after one is skipped. Comments and literals are blanked already, so braces count true.
    Fails closed: the second value is the line of a test module whose braces never close (nothing is blanked
    for it), else None."""
    ranges, open_at = test_mod_ranges(code)
    return (code if open_at is not None else blanked(code, ranges)), open_at


def unbounded_names(blank: dict[str, str]) -> dict[str, str]:
    """Every name that stands for `Control`, `Admin` or `DbConfig` in any scanned file (`X as A`,
    `type A = path::X;`, chains of them), mapped to the call that opens without limits."""
    return alias_names(blank, UNBOUNDED_TYPES)


def alias_names(blank: dict[str, str], base: dict[str, str]) -> dict[str, str]:
    """`base` and every name that stands for one of its names in any of the `blank` files (`X as A`,
    `type A = path::X;`, chains of them), each mapped to the value of the name it stands for."""
    names = dict(base)
    grew = True
    while grew:
        grew = False
        for code in blank.values():
            for name, alias in alias_pairs(code):
                if name in names and alias not in names:
                    names[alias] = names[name]
                    grew = True
    return names


def check_limits(files: list[str], cwd: Path) -> list[str]:
    """Outside tests, every database pool and connection is built with explicit limits (UNBOUNDED_TYPES and
    their aliases, RAW_OPEN, RAW_CONNECT)."""
    crates, _ = rust_crates(files, cwd)
    src = under(crates, "src")
    sources = [f for f in files if f.endswith(".rs") and not f.startswith(f"crates/{TESTKIT}/")
               and f.startswith(src)]
    blank = {f: blank_rust(read(f, cwd) or "") for f in sources}
    patterns = []
    for name, call in unbounded_names(blank).items():
        n = re.escape(name)
        patterns.append((name, re.compile(
            rf"\b(?:r#)?{n}\s*::\s*(?:r#)?{call}\b"
            rf"|<\s*(?:::\s*)?(?:(?:r#)?\w+\s*::\s*)*(?:r#)?{n}\b"
            rf"(?:\s+as\s+[\w:\s<>,]*?)?\s*>\s*::")))
    in_test_mod = test_mod_files(blank)
    errors = []
    for f, code in blank.items():
        if in_test_mod(f):
            continue
        code, open_at = without_test_mods(code)
        if open_at is not None:
            errors.append(f"{f}:{open_at}: a #[cfg(test)] mod whose braces never close, so the limits gate "
                          "cannot tell where it ends; the whole file is checked")
        # A name's pattern holds the name itself, so a file without the name has no match.
        own = [pattern for name, pattern in patterns if name in code]
        if f not in RAW_OPEN_FILES:
            own.append(RAW_OPEN)
        if f not in RAW_CONNECT_FILES:
            own.append(RAW_CONNECT)
        for pattern in own:
            for m in finds(pattern, code):
                n = code.count("\n", 0, m.start()) + 1
                name = " ".join(m.group(0).rstrip("(").split())
                errors.append(f"{f}:{n}: a database pool without explicit limits ({name}); use DbConfig::requests, "
                              "jobs or install, Control::connect_with or Admin::connect_with (docs/decisions.md "
                              "section 8)")
    return errors


# Upper wall-clock bounds in tests (#348, RO6): an assertion that a measured duration stays under a bound
# flakes on a slow runner (#61, #531, #571). Test code is a member's tests/, an inline `#[cfg(test)] mod` or a
# file of one. Refused: an `assert!`/`debug_assert!` whose condition has a measured duration on the smaller side
# of `<`, `<=`, `>`, `>=`, or inside a `(..bound).contains(&..)`. Measured: `.elapsed()`, `Instant::now() - x`,
# `duration_since` (not since UNIX_EPOCH, which is a date), or a name a `let` or `=` of the same function took
# from one. A lower bound (a wait happened) and a `while`/`if` that gives up are not assertions of speed. Read
# from rustfmt's layout: a comparison has a space on each side, a generic's angle bracket never does. Every
# `*.test.ts` is read too, with the same lists ("Clock bounds in TypeScript tests" at the end of this file).
CLOCK_BOUND = ("a test asserts a measured duration stays under a bound, which flakes on a slow runner: prove the "
               "outcome, order or a count instead (a hang guard goes in CLOCK_BOUND_ALLOWED)")
# "path::function" of matches that are not speed asserts: how many the function holds, and the reason. One more
# assert in the function is refused, one fewer makes the entry stale.
CLOCK_BOUND_ALLOWED = {
    "crates/zn-auth/src/breached/tests.rs::until":
        (1, "hang guard: the poll loop gives up at HUNG (a minute) instead of hanging"),
    "crates/zn-auth/src/service/login.rs::until":
        (1, "hang guard: the poll loop gives up at HUNG (a minute) instead of hanging"),
    "crates/zn-engine/tests/findings.rs::a_doubling_chain_of_forty_formulas_is_refused_fast_where_it_passes_the_limit":
        (1, "hang guard: 5 s for milliseconds of work; walking the doubled chain would never end"),
    "crates/zn-obs/src/queue.rs::flush_is_bounded_and_close_ends_the_thread":
        (1, "hang guard: 2 s for a 50 ms flush that would otherwise wait for a drain that never comes"),
    "crates/zn-runtime/tests/conformance/hostile.rs::times_out":
        (1, "hang guard: 5 s for a 50 ms limit on logic that never returns"),
    "crates/zn-runtime/tests/conformance/hostile.rs::hostile_getters":
        (1, "hang guard: 5 s for a short limit on a load that never returns"),
    "crates/zn-runtime/tests/conformance/hostile.rs::odd_results":
        (1, "hang guard: 5 s for results that could loop for ever"),
    "crates/zn-server/tests/actions.rs::a_record_changed_while_the_action_waits_is_refused":
        (1, "hang guard: the poll loop gives up at 20 s instead of hanging"),
    "crates/zn-server/tests/actions.rs::raced": (1, "hang guard: the poll loop gives up at 20 s instead of hanging"),
    "crates/zn-server/tests/role_runs.rs::race": (1, "hang guard: the poll loop gives up at 20 s instead of hanging"),
    "crates/zn-sql/tests/wave.rs::the_version_race_gives_znv02":
        (1, "hang guard: the poll loop gives up at 5 s instead of hanging"),
    "crates/zn-sql/tests/wave.rs::a_lost_commit_is_unknown_and_a_dead_idle_writer_is_replaced":
        (1, "hang guard: the poll loop gives up at 5 s instead of hanging"),
    "crates/zn-sql/tests/money.rs::a_recut_page_rechecks_a_row_changed_while_it_waits":
        (1, "hang guard: the poll loop gives up at 5 s instead of hanging"),
}
# Upper bounds that were there before the gate, to be replaced (#612). "timeout proof": shows a timeout fired, so
# assert the outcome and code, with at most a generous hang ceiling. "speed assert": shows something is fast, so
# count, or move it to the bench gate.
# This list only shrinks (--base compares it with the base commit's): nothing is added to it, and an entry whose assert is gone fails as stale.
CLOCK_BOUND_OPEN = {
    "crates/zn-egress/src/resolve.rs::a_lookup_holds_its_slot_past_the_callers_wait_until_its_hold":
        (1, "timeout proof: assert the timed out error and the held slot, #612"),
    "crates/zn-egress/tests/budgets.rs::a_sleeping_resolver_holds_at_most_its_slots_and_the_excess_fails_fast":
        (1, "speed assert: count the refusals, no time per refusal or for the run, #612"),
    "crates/zn-egress/tests/budgets.rs::one_tenant_at_its_resolver_share_does_not_delay_another":
        (2, "speed assert: assert both answers, in order, #612"),
    "crates/zn-egress/tests/budgets.rs::the_breaker_opens_after_five_failures_and_closes_after_a_good_trial":
        (1, "speed assert: assert no connection was tried, #612"),
    "crates/zn-jobs/tests/effects.rs::a_hard_stop_records_every_unit_that_finished":
        (1, "timeout proof: assert the units recorded and waiting, #612"),
    "crates/zn-jobs/tests/effects.rs::a_tenant_at_its_effects_share_does_not_delay_another":
        (1, "speed assert: assert the order of starts and ends, #612"),
    "crates/zn-jobs/tests/schedules.rs::at_shutdown_running_jobs_finish_within_the_grace_then_are_released":
        (1, "timeout proof: assert the released state, #612"),
    "crates/zn-jobs/tests/schedules.rs::a_held_schedule_row_fails_the_tick_fast_and_the_next_tenant_goes_on":
        (1, "timeout proof: assert the lock wait's error, #612"),
    "crates/zn-runtime/tests/conformance/faults.rs::timeout_loop":
        (1, "timeout proof: assert the timeout code, a generous ceiling, #612"),
    "crates/zn-server/tests/actions.rs::an_action_waits_for_a_held_record_only_up_to_the_lock_bound":
        (1, "timeout proof: the code proves the bound, #612"),
    "crates/zn-server/tests/idempotency.rs::a_key_held_past_the_claim_wait_answers_409_quickly":
        (1, "timeout proof: the code proves the claim wait, #612"),
    "crates/zn-server/tests/limits.rs::a_held_up_search_never_delays_a_form_read":
        (1, "speed assert: assert the read answers while searches wait, #612"),
    "crates/zn-server/tests/limits.rs::a_statement_past_its_bound_answers_503_with_retry_after":
        (1, "timeout proof: the code and timeout count prove it, #612"),
    "crates/zn-server/tests/limits.rs::a_deadline_during_commit_answers_outcome_unknown_and_the_commit_finishes":
        (1, "timeout proof: the code proves it, #612"),
    "crates/zn-server/tests/migrate.rs::an_entry_that_loses_a_deadlock_is_tried_again":
        (2, "timeout proof: assert the deadlock's outcome, not 30 s against the lock timeout, #612"),
    "crates/zn-sql/src/db/lane.rs::every_permit_leased_refuses_after_the_wait":
        (1, "timeout proof: assert the code, keep the lower bound, #612"),
    "crates/zn-sql/tests/limits.rs::a_slow_point_read_ends_at_its_bound_and_the_reader_answers_right_after":
        (2, "timeout proof: assert SQLSTATE and order, #612"),
    "crates/zn-sql/tests/limits.rs::a_held_row_lock_fails_a_write_within_the_lock_bound":
        (1, "timeout proof: assert SQLSTATE, keep the lower bound, #612"),
    "crates/zn-sql/tests/limits.rs::every_writer_leased_refuses_after_the_wait":
        (1, "timeout proof: assert the code, keep the lower bound, #612"),
    "crates/zn-sql/tests/limits.rs::a_tenant_at_its_share_waits_while_another_gets_the_last_writer":
        (1, "speed assert: assert tenant 1 still waits, #612"),
    "crates/zn-sql/tests/limits.rs::range_reads_share_the_scanners_and_leave_the_readers_free":
        (2, "speed assert: assert the reads answer while one waits, #612"),
    "crates/zn-sql/tests/limits.rs::a_dead_idle_writer_on_a_full_lane_is_replaced_at_begin":
        (1, "speed assert: assert the replacement in the lane's counts, #612"),
    "crates/zn-sql/tests/request_key.rs::a_claim_in_flight_is_waited_for_within_the_lock_bound":
        (1, "timeout proof: assert SQLSTATE, keep the lower bound, #612"),
    "crates/zn-sql/tests/request_key.rs::the_claim_waits_with_the_openings_bound_and_the_write_after_it_with_the_lanes":
        (2, "timeout proof: assert which bound by outcome, #612"),
    "crates/zn-sql/tests/tls.rs::times_out": (1, "timeout proof: assert the code, the 10 s hang ceiling stays, #612"),
    "crates/zn-sql/tests/wave.rs::a_dropped_write_leaves_no_backend_behind":
        (1, "speed assert: assert the backend ends while the lock is held, #612"),
}
MEASURED = re.compile(r"\.\s*elapsed\s*\(\s*\)|\bInstant\s*::\s*now\s*\(\s*\)\s*-"
                      r"|\b\w*duration_since\s*\((?![^()]*UNIX_EPOCH)")
RUST_FN = re.compile(r"\bfn\s+(\w+)")
ASSERT_CALL = re.compile(r"\b(?:debug_)?assert\s*!\s*[(\[{]")
BINDING = re.compile(r"\b((?:(?:if|while)\s+)?let)\b([^=;{}]*(?:\{[^={}]*\}[^=;{}]*)?)=(?![=>])"
                     r"|^[ \t]*([a-z_]\w*)\s*=(?![=>])", re.M)
BOUND_OP = re.compile(r"\s(<=|<|>=|>)\s")
CLOCK_CONDITION = re.compile(r"\b(?:while|if)\b(?!\s+let\b)[^{};]*\{")


def split_top(code: str, at: str) -> list[str]:
    """`code` split at each `at` outside every bracket."""
    parts, depth, last = [], 0, 0
    for m in brackets_or(at).finditer(code):
        k, c = m.start(), m.group(0)
        depth += c in "([{"
        depth -= c in ")]}"
        if c == at and depth == 0:
            parts.append(code[last:k])
            last = k + 1
    return parts + [code[last:]]


def top_end(code: str, start: int, stops: str) -> int:
    """The offset of the first of `stops` from `start` outside every bracket, or of the bracket that closes the
    one holding `start`, or the end of `code`."""
    depth = 0
    for m in brackets_or(stops).finditer(code, start):
        k, c = m.start(), m.group(0)
        if depth == 0 and (c in stops or c in ")]}"):
            return k
        depth += c in "([{"
        depth -= c in ")]}"
    return len(code)


def measured(expr: str, names: set[str]) -> bool:
    # A condition of a `while` or `if` inside the value reads the clock but is not what the value holds.
    expr = CLOCK_CONDITION.sub(" {", expr)
    return bool(MEASURED.search(expr)) or any(re.search(rf"(?<![\w.]){n}\b(?!\s*(?:\(|::|:[^:]))", expr)
                                              for n in names)


def measured_names(body: str) -> set[str]:
    """Every name a `let` or an assignment of this function takes from a measured duration (position by position
    for a tuple taken from a tuple), and every name taken from one of those."""
    names: set[str] = set()
    for m in BINDING.finditer(body):
        stops = "{;" if m.group(1) and m.group(1) != "let" else ";"
        expr = body[m.end():top_end(body, m.end(), stops)].strip()
        pattern = (m.group(3) or split_top(m.group(2), ":")[0]).strip()
        pairs = [(pattern, expr)]
        if pattern[:1] == "(" and expr[:1] == "(":
            left, right = split_top(pattern[1:-1], ","), split_top(expr[1:-1], ",")
            if len(left) == len(right):
                pairs = list(zip(left, right))
        for pattern, value in pairs:
            if measured(value, names):
                names |= set(re.findall(r"\b(?!mut\b|ref\b)[a-z_]\w*\b(?!\s*(?:\(|::|\{))", pattern)) - {"_"}
    return names


def upper_bound(condition: str, names: set[str], is_measured: Callable[[str, set[str]], bool] = measured) -> bool:
    """Whether `condition` holds a measured duration (`is_measured`, Rust's by default) on a bound's smaller side."""
    for part in re.split(r"&&|\|\|", condition):
        ranged = re.search(r"\.\.=?\s*[^.\s)][^)]*\)\s*\.\s*contains\s*\((.*)", part, re.S)
        if ranged and is_measured(ranged.group(1), names):
            return True
        for op in BOUND_OP.finditer(part):
            smaller = part[:op.start()] if op.group(1)[0] == "<" else part[op.end():]
            if is_measured(smaller, names):
                return True
    return False


def clock_bounds(code: str) -> list[tuple[int, str]]:
    """(offset, function) of each assertion of an upper bound in blanked `code` (see CLOCK_BOUND)."""
    found: dict[int, str] = {}
    # Without a clock word (MEASURED's) nothing is measured, so no name and no bound can be.
    if not may_hold(MEASURED, code):
        return []
    for f in RUST_FN.finditer(code):
        # past the parameter list: the body's brace, or `;` for a signature without one
        open_at = top_end(code, closing(code, top_end(code, f.end(), "(")) + 1, "{;")
        if open_at >= len(code) or code[open_at] != "{":
            continue
        body = code[open_at:closing(code, open_at) + 1]
        if not may_hold(MEASURED, body):
            continue
        names = measured_names(body[1:-1])
        for a in ASSERT_CALL.finditer(body):
            condition = body[a.end():top_end(body, a.end(), ",")]
            if upper_bound(condition, names):
                found[open_at + a.start()] = f.group(1)
    return sorted(found.items())


def check_clock_bounds(files: list[str], cwd: Path, allowed: dict[str, tuple[int, str]] | None = None,
                       base: str | None = None) -> list[str]:
    # The lists name files of this repository: another tree (the gate's own fixtures) has none of them stale.
    if allowed is None:
        allowed, listed = CLOCK_BOUND_ALLOWED | CLOCK_BOUND_OPEN, "tools/check_repo.py" in files
    else:
        listed = True
    crates, _ = rust_crates(files, cwd)
    scanned, tests = under(crates, "src", "tests"), under(crates, "tests")
    sources = [f for f in files if f.endswith(".rs") and f.startswith(scanned)]
    blank = {f: blank_rust(code) for f, code in read_many(sources, cwd).items()}
    in_test_mod = test_mod_files(blank)
    errors = clock_open_grown(files, cwd, base) if base else []
    matches: dict[str, list[str]] = {}
    kinds: dict[str, str] = {}  # how a finding names its unit: `fn` (Rust, a TypeScript function) or `test`
    for f, code in blank.items():
        if not may_hold(MEASURED, code):
            continue
        whole = f.startswith(tests) or in_test_mod(f)
        if not whole:
            # Only the test modules: everything around them is blanked away (braces that never close
            # keep the whole file).
            ranges, open_at = test_mod_ranges(code)
            if open_at is None:
                code = only(code, ranges)
        for at, function in clock_bounds(code):
            matches.setdefault(f"{f}::{function}", []).append(f"{f}:{code.count(chr(10), 0, at) + 1}")
    # TypeScript tests (#745): every `*.test.ts`, read whole.
    for f, original in read_many([f for f in files if f.endswith(TEST_FILE_SUFFIX)], cwd).items():
        if not may_hold(TS_CLOCK_READ, original):
            continue  # blank_ts only takes words away, and nothing is measured without one of these
        code = blank_ts(original)
        for at, unit, kind in ts_clock_bounds(code, original):
            matches.setdefault(f"{f}::{unit}", []).append(f"{f}:{code.count(chr(10), 0, at) + 1}")
            kinds[f"{f}::{unit}"] = kind
    for key, lines in matches.items():
        count = allowed[key][0] if key in allowed else 0
        if len(lines) > count:
            function = key.split("::")[1]
            also = f"; its entry covers {count} of the {len(lines)} in this function" if count else ""
            errors += [f"{line}: {CLOCK_BOUND}{also} ({kinds.get(key, 'fn')} {function})" for line in lines]
    for key, (count, _) in sorted(allowed.items()) if listed else []:
        if len(matches.get(key, [])) < count:
            errors.append(f"{key}: a stale CLOCK_BOUND_ALLOWED or CLOCK_BOUND_OPEN entry in tools/check_repo.py: it "
                          f"lists {count} upper bounds and the function asserts {len(matches.get(key, []))}; lower "
                          "the count or remove the entry")
    return errors


def allowlist_entries(source: str, name: str) -> dict[str, tuple[int, str]] | None:
    """The allowlist `name` as written in a version of this file, or None when that version has none."""
    for node in parsed(source).body:
        if isinstance(node, (ast.Assign, ast.AnnAssign)) and node.value is not None:
            target = node.targets[0] if isinstance(node, ast.Assign) else node.target
            if getattr(target, "id", "") == name:
                return ast.literal_eval(node.value)
    return None


def allowlist_grown(files: list[str], cwd: Path, base: str, name: str, instead: str) -> list[str]:
    """Entries of the `(count, reason)` allowlist `name` that are new, or count more, than where HEAD left `base`."""
    own = "tools/check_repo.py"
    now = allowlist_entries(read(own, cwd) or "", name) if own in files else None
    if now is None:
        return []
    commits = status_line(cwd, base)
    if commits is None:
        return [f"{own}: cannot find where HEAD left {base}, so {name} cannot be checked"]
    before: dict[str, int] = {}
    known = False
    for commit in commits:
        try:
            old = allowlist_entries(git("show", f"{commit}:{own}", cwd=cwd), name)
        except subprocess.CalledProcessError:
            old = None
        if old is not None:
            known = True
            for key, (count, _) in old.items():
                before[key] = max(count, before.get(key, 0))
    # A base from before the list has nothing to compare with.
    return [f"{own}: {name} only shrinks, and {key} is new or counts more than on {base}; {instead}"
            for key, (count, _) in now.items() if known and count > before.get(key, 0)]


def clock_open_grown(files: list[str], cwd: Path, base: str) -> list[str]:
    return allowlist_grown(files, cwd, base, "CLOCK_BOUND_OPEN", "prove the outcome, order or a count instead")


def clock_bounds_self_test() -> None:
    bad = ("fn a() { let s = Instant::now(); assert!(s.elapsed() < D); }\n"
           "fn b() { let ms = s.elapsed().as_millis();\n    assert!(ms <= 2000, \"slow\"); }\n"
           "fn c() { let (r, took) = (call(), s.elapsed());\n    assert!(took >= LOW && took < HIGH); }\n"
           "fn d() { assert!(\n    Instant::now() - start\n        < LIMIT,\n); }\n"
           "fn e() { assert!(LIMIT > s.elapsed()); }\n"
           "fn f() { let gap = b.duration_since(a); let last = gap.as_secs(); debug_assert!(last < 2); }\n"
           "fn g() { assert!((LOW..HIGH).contains(&s.elapsed())); }\n"
           "fn h() { let took;\n    took = s.elapsed();\n    assert!(took < D); }\n")
    good = ("fn a() { assert!(s.elapsed() >= D); assert!(D <= s.elapsed()); assert!(s.elapsed() > D, \"a < b\"); }\n"
            "// assert!(s.elapsed() < D);\nconst T: &str = \"assert!(s.elapsed() < D)\";\n"
            "fn b() { while s.elapsed() < D { poll(); } if s.elapsed() > D { panic!(\"hung\") } }\n"
            "fn c() { let watch = async { while s.elapsed() < D {} polls };\n"
            "    let (polls, ()) = join!(watch, serve()); assert!(polls <= 2); }\n"
            "fn d() { let took = s.elapsed(); assert!(took >= D, \"{took:?} < {D:?}\"); assert!(rows.len() < 2); }\n"
            "fn e() { assert!(took < D); assert!(ms < 2000); assert!(x.took < D); }\n"
            "fn f() { let now = t.duration_since(UNIX_EPOCH).as_secs(); assert!(now < later); }\n"
            "fn g() { let v: Vec<Duration> = Vec::<Duration>::new(); assert!(f::<u8>(s.elapsed())); }\n"
            "fn h() { let (r, took) = (call(), s.elapsed()); assert!(r.len() < 2); assert!(took >= D); }\n")
    test_mod = "fn run() { assert!(s.elapsed() < D); }\n#[cfg(test)]\nmod t {\n    fn t() { assert!(s.elapsed() < D); }\n}\n"
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
        (root / "crates/zn-a/src").mkdir(parents=True)
        (root / "crates/zn-a/tests").mkdir()
        (root / "crates/zn-a/Cargo.toml").write_text('[package]\nname = "zn-a"\n')
        (root / "crates/zn-a/tests/bad.rs").write_text(bad)
        (root / "crates/zn-a/tests/good.rs").write_text(good)
        (root / "crates/zn-a/src/lib.rs").write_text("mod run;\n#[cfg(test)]\nmod tests;\n")
        (root / "crates/zn-a/src/tests.rs").write_text("fn t() { assert!(s.elapsed() < D); }\n")
        (root / "crates/zn-a/src/run.rs").write_text(test_mod)
        git("add", "Cargo.toml", "crates", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_clock_bounds(files, root, {})
        at = sorted((e.split(":")[0], int(e.split(":")[1])) for e in found)
        assert at == [("crates/zn-a/src/run.rs", 4), ("crates/zn-a/src/tests.rs", 1)] + [
            ("crates/zn-a/tests/bad.rs", n) for n in (1, 3, 5, 6, 10, 11, 12, 15)], f"self-test: clock bounds {found}"
        # An entry silences its function alone, and one that matches nothing is stale.
        listed = check_clock_bounds(files, root, {"crates/zn-a/tests/bad.rs::a": (1, "hang guard"),
                                                  "crates/zn-a/tests/good.rs::b": (1, "r")})
        assert len(listed) == len(found) and not any("bad.rs:1:" in e for e in listed), listed
        assert any(e.startswith("crates/zn-a/tests/good.rs::b: a stale CLOCK_BOUND") for e in listed), listed
        # A second bound in a listed function is not covered, and a count above what is there is stale.
        (root / "crates/zn-a/tests/two.rs").write_text("fn w() { assert!(s.elapsed() < HUNG);\n"
                                                       "    assert!(s.elapsed() < FAST); }\n")
        git("add", "crates", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        two = "crates/zn-a/tests/two.rs::w"
        over = [e for e in check_clock_bounds(files, root, {two: (1, "r")}) if "two.rs" in e]
        assert len(over) == 2 and "covers 1 of the 2" in over[0], over
        assert not any("two.rs" in e for e in check_clock_bounds(files, root, {two: (2, "r")})), two
        assert any(e.startswith(f"{two}: a stale") for e in check_clock_bounds(files, root, {two: (3, "r")})), two
        # The open list only shrinks: against the base commit a new key or a higher count fails.
        def commit(entries: str) -> None:
            (root / "tools").mkdir(exist_ok=True)
            (root / "tools/check_repo.py").write_text(f"CLOCK_BOUND_OPEN = {{{entries}}}\n")
            git("add", "tools", cwd=root)
            git("-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "t", cwd=root)

        def grown() -> list[str]:
            return clock_open_grown(git("ls-files", cwd=root).splitlines(), root, "base")

        commit('"a::f": (2, "r"), "b::g": (1, "r")')
        git("branch", "base", cwd=root)
        commit('"a::f": (1, "r")')
        assert grown() == [], grown()
        commit('"a::f": (3, "r"), "c::h": (1, "r")')
        assert [e.split(", and ")[1].split()[0] for e in grown()] == ["a::f", "c::h"], grown()
        assert any("only shrinks" in e for e in run(root, staged=False, base="base")), "self-test: run skips it"
        assert clock_open_grown(git("ls-files", cwd=root).splitlines(), root, "nowhere"), "self-test: no base"
        # The whole run reaches the gate.
        assert any("bad.rs:1: " + CLOCK_BOUND in e for e in run(root, staged=False)), "self-test: run skips the gate"


# Git's variables that pick a repository, an index or settings; `.githooks/pre-commit` clears the same list.
GIT_REPO_VARS = ("GIT_DIR", "GIT_INDEX_FILE", "GIT_WORK_TREE", "GIT_PREFIX", "GIT_COMMON_DIR", "GIT_OBJECT_DIRECTORY",
                 "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_NAMESPACE", "GIT_CEILING_DIRECTORIES",
                 "GIT_DISCOVERY_ACROSS_FILESYSTEM", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_COUNT")


def main() -> int:
    if "--self-test" in sys.argv:
        # The self-tests build their own temporary repositories; a variable git exports to a hook (GIT_DIR in a
        # worktree, GIT_INDEX_FILE) would point their git commands at this repository instead: once they
        # committed a tree of fixtures over a branch and set `core.bare` in the shared config.
        for name in GIT_REPO_VARS:
            os.environ.pop(name, None)
        hook = Path(__file__).resolve().parent.parent / ".githooks/pre-commit"
        cleared = set(re.findall(r"-u (GIT_\w+)", hook.read_text())) if hook.exists() else set(GIT_REPO_VARS)
        assert cleared == set(GIT_REPO_VARS), f"self-test: pre-commit clears {sorted(cleared)}, not GIT_REPO_VARS"
        self_test()
        self_test_workflows()
        self_test_pnpm_pin()
        self_test_upgrade_paths()
        return 0
    root = Path(git("rev-parse", "--show-toplevel", cwd=Path.cwd()).strip())
    base = None
    if "--base" in sys.argv:
        at = sys.argv.index("--base") + 1
        if at >= len(sys.argv) or sys.argv[at].startswith("--"):
            print("usage: tools/check_repo.py [--staged | --base REV | --self-test]", file=sys.stderr)
            return 2
        base = sys.argv[at]
    errors = run(root, staged="--staged" in sys.argv, base=base)
    for e in errors:
        print(f"check_repo: {e}", file=sys.stderr)
    return 1 if errors else 0


@functools.lru_cache(maxsize=4096)
def blank_rust(code: str) -> str:
    """`code` with comments (nested block comments too) and string, raw-string, byte-string and char literals
    each replaced by one space plus the newlines they held, so line numbers stay true. An unterminated one
    runs to the end of the file (the compiler refuses that file anyway)."""
    out, i = [], 0
    for start, end, _, _ in rust_tokens(code):
        out.append(code[i:start])
        out.append(" " + "\n" * code.count("\n", start, end))
        i = end
    out.append(code[i:])
    return "".join(out)


# The shared vectors, each exactly what its generator writes: spec/vectors/formula.json (docs/decisions.md 4 "Module
# authoring") from tools/formula_vectors.py, spec/vectors/generate.json (decisions 7.26 part 5) from
# tools/generate_vectors.py. Both files of a pair are read from the index and the generator runs isolated on stdin,
# so what is committed is what is checked.
VECTOR_PAIRS = {
    "tools/formula_vectors.py": "spec/vectors/formula.json",
    "tools/generate_vectors.py": "spec/vectors/generate.json",
}


# A vector generator outside VECTOR_PAIRS would never be compared with its file: every tools/*_vectors.py is a key.
VECTOR_TOOL = re.compile(r"^tools/[^/]+_vectors\.py$")


def check_vectors(files: list[str], cwd: Path) -> list[str]:
    errors = [f"{f} is a vector generator missing from VECTOR_PAIRS in tools/check_repo.py: add it with its vector file"
              for f in files if VECTOR_TOOL.match(f) and f not in VECTOR_PAIRS]
    for generator_path, vector_path in VECTOR_PAIRS.items():
        if generator_path not in files:
            # Renaming or removing the generator must not switch the gate off while the vectors stay.
            if vector_path in files:
                errors.append(f"{vector_path} is tracked but {generator_path} is not: the vectors need their generator")
            continue
        generator = read(generator_path, cwd) or ""
        run_it = subprocess.run([sys.executable, "-I", "-", "--stdout"], input=generator, capture_output=True,
                                text=True, cwd=cwd, timeout=60)
        if run_it.returncode != 0:
            errors.append(f"{generator_path} failed: {run_it.stderr.strip().splitlines()[-1:] or ['no output']}")
            continue
        committed = read(vector_path, cwd) if vector_path in files else None
        if committed != run_it.stdout:
            errors.append(f"{vector_path} is not what {generator_path} writes: run python3 {generator_path} and "
                          "commit the result (never edit the vectors by hand)")
    return errors


# Rule 20 and audit2 K (docs/decisions.md section 8 "Observability"): every method that reports a pool, cache or
# share outside tests is read by the operator listener's file, and every file that builds a fair share
# (`Fair::new`) outside tests is named there, so nothing goes unmeasured. A reporting method is any
# `pub fn <name>(&self) -> <path::>XStats`, any `pub fn <name>(&self)` whose return type holds an `XStat` or `XStats`
# type anywhere in it (an array, a tuple, a `Vec`: `-> [(&str, KeyStat); 4]`, review 2026-12-19), and any
# `pub fn stats(&self ...)`. It counts as read when METRICS_FILE
# names, in code (comments and strings blanked first, so a comment never satisfies it), the call `.<name>(` and
# the returned `XStats` type, and names the method's own type (the impl's last path segment, without generics)
# in code or in its comments (a `Fair` is reached through its holder's method; the file says which). A file with
# a `Fair::new` is matched by its path, in code or comments.
METRICS_FILE = "crates/zn-server/src/metrics.rs"
STATS_FN = re.compile(r"pub(?<!\wpub)\s+fn\s+(\w+)\s*(?:<[^>]*>)?\s*\(\s*&\s*self\b([^)]*)\)\s*"
                      r"(?:->\s*(?:[\w]+::)*(\w+))?")
# An item `impl` starts its line (an argument's or a return's `impl Trait` does not).
IMPL_OF = re.compile(r"^[ \t]*(?:unsafe\s+)?impl\b\s*(?:<[^{]*?>)?\s*(?:[\w:]+(?:<[^{]*?>)?\s+for\s+)?"
                     r"(?:[\w]+::)*(\w+)", re.M)
FAIR_NEW = re.compile(r"\bFair\s*::\s*(?:<[^>]*>\s*::\s*)?new\b")


# A `Stat` or `Stats` type named anywhere in a return type.
HELD_STAT = re.compile(r"\b(\w*Stats?)\b")


def reporting(m: re.Match, code: str = "") -> str | None:
    """The `Stats` type a matched method returns, or every `Stat`/`Stats` type its return type holds, space
    separated ("" for a `stats` method returning something else), or None when the method reports nothing."""
    name, args, returned = m.group(1), m.group(2), m.group(3) or ""
    if not args.strip(" ,"):
        if returned.endswith("Stats"):
            return returned
        rest = code[m.end(2):]
        signature = rest[:min((i for i in (rest.find("{"), rest.find(";")) if i >= 0), default=len(rest))]
        held = HELD_STAT.findall(signature.partition("->")[2])
        if held:
            return " ".join(dict.fromkeys(held))
    return "" if name == "stats" else None


def check_stats(files: list[str], cwd: Path) -> list[str]:
    crates, _ = rust_crates(files, cwd)
    src = under(crates, "src")
    sources = [f for f in files if f.endswith(".rs") and f.startswith(src)]
    blank = {f: blank_rust(read(f, cwd) or "") for f in sources}
    in_test_mod = test_mod_files(blank)
    named = read(METRICS_FILE, cwd) or "" if METRICS_FILE in files else ""
    named_code = blank_rust(named)
    errors = []
    for f, code in blank.items():
        if in_test_mod(f):
            continue
        code, _ = without_test_mods(code)
        for m in finds(STATS_FN, code):
            returned = reporting(m, code)
            impls = list(IMPL_OF.finditer(code, 0, m.start())) if returned is not None else []
            if returned is None or not impls:
                continue
            owner, method = impls[-1].group(1), m.group(1)
            missing = [] if re.search(rf"\b{re.escape(owner)}\b", named) else [f"the type {owner}"]
            if not re.search(rf"\.\s*{re.escape(method)}\s*\(", named_code):
                missing.append(f"a call .{method}()")
            missing += [f"the type {t} in code" for t in returned.split()
                        if not re.search(rf"\b{re.escape(t)}\b", named_code)]
            if missing:
                n = code.count("\n", 0, m.start()) + 1
                errors.append(f"{f}:{n}: {owner}::{method} reports stats but the metrics listener does not read it "
                              f"(missing in {METRICS_FILE}: {', '.join(missing)}): add a Source for it there "
                              f"(CLAUDE.md rule 20)")
        if f != METRICS_FILE:
            for m in finds(FAIR_NEW, code):
                if f not in named:
                    n = code.count("\n", 0, m.start()) + 1
                    errors.append(f"{f}:{n}: a fair share (Fair::new) the metrics listener does not name: give it "
                                  f"a pool label in {METRICS_FILE} and name this file there (CLAUDE.md rule 20)")
    return errors


def stats_self_test() -> None:
    """The stats rule: read methods and named files pass; an unread method, one named only in a comment, an
    unnamed file fail; tests, comments and methods that report nothing are skipped."""
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        reader = ("//! Pool. Fair::new: crates/zn-a/src/lib.rs -> pool \"a\".\n"
                  "fn read(p: &Pool<u8>, c: &Cache, d: &Db) {\n"
                  "    let _: S = p.stats();\n    let _: CacheStats = c.stats();\n"
                  "    let _: zn_x::WaveStats = d.waves();\n"
                  "    let _: [(&str, KeyStat); 4] = m.snapshot(); // Meter\n"
                  "    let _: (AStats, BStat) = q.both(); // Pair\n}\n")
        tree = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/*"]\n',
            "crates/zn-a/Cargo.toml": '[package]\nname = "zn-a"\n',
            "crates/zn-a/src/lib.rs": "mod pool;\n#[cfg(test)]\nmod tests;\n"
                                      "impl<K: Eq> Pool<K> {\n    pub fn stats(&self) -> S { S }\n}\n"
                                      "// pub fn stats(&self) in a comment\n"
                                      "fn f() { let s = Fair::new(2, 1); }\n"
                                      "#[cfg(test)]\nmod inline {\n    impl Probe { pub fn stats(&self) {} }\n"
                                      "    fn t() { Fair::new(1, 1); }\n}\n",
            "crates/zn-a/src/pool.rs": "impl Show for Cache {\n    fn fmt(&self) {}\n}\n"
                                       "impl Cache {\n    pub fn stats(&self) -> CacheStats { CacheStats }\n}\n"
                                       "impl Db {\n    fn take(r: impl Reply) {}\n"
                                       "    pub fn waves(&self) -> crate::WaveStats { todo() }\n"
                                       "    pub fn name(&self) -> Name { Name }\n"
                                       "    pub fn at(&self, i: usize) -> AtStats { todo() }\n}\n"
                                       "impl Meter {\n    pub fn snapshot(&self) -> [(&'static str, KeyStat); 4] "
                                       "{ todo() }\n}\n"
                                       "impl Pair {\n    pub fn both(&self) -> (AStats, BStat) { todo() }\n}\n",
            "crates/zn-a/src/tests.rs": "impl Mock { pub fn stats(&self) {} }\nfn t() { Fair::new(1, 1); }\n",
            "crates/zn-server/Cargo.toml": '[package]\nname = "zn-server"\n',
            METRICS_FILE: reader,
        }
        for path, text in tree.items():
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            (root / path).write_text(text)
        git("add", *tree, cwd=root)
        found = check_stats(git("ls-files", cwd=root).splitlines(), root)
        assert found == [], f"self-test: the stats rule refused a read tree: {found}"
        # Named only in comments: the calls and Stats types no longer count.
        commented = "".join(f"// {line}\n" for line in reader.splitlines())
        (root / METRICS_FILE).write_text(commented.replace("// //! Pool.", "//! Pool, Cache, Db."))
        git("add", METRICS_FILE, cwd=root)
        found = check_stats(git("ls-files", cwd=root).splitlines(), root)
        for expected in ("lib.rs:5: Pool::stats", "pool.rs:5: Cache::stats", "the type CacheStats in code",
                         "pool.rs:9: Db::waves", "a call .waves()", "the type WaveStats in code",
                         "pool.rs:14: Meter::snapshot", "a call .snapshot()", "the type KeyStat in code",
                         "pool.rs:17: Pair::both", "the type AStats in code", "the type BStat in code"):
            assert any(expected in e for e in found), f"self-test: no error mentioning {expected!r} in:\n{found}"
        assert len(found) == 5, f"self-test: unexpected stats errors: {found}"
        (root / METRICS_FILE).write_text("//! Pool only.\nfn read(p: &Pool<u8>) {\n    let _: S = p.stats();\n}\n")
        git("add", METRICS_FILE, cwd=root)
        found = check_stats(git("ls-files", cwd=root).splitlines(), root)
        for expected in ("pool.rs:5: Cache::stats", "the type Cache,", "pool.rs:9: Db::waves", "the type Db,",
                         "pool.rs:14: Meter::snapshot", "the type Meter,", "pool.rs:17: Pair::both",
                         "lib.rs:8: a fair share"):
            assert any(expected in e for e in found), f"self-test: no error mentioning {expected!r} in:\n{found}"
        assert len(found) == 5, f"self-test: tests or comments were checked by the stats rule: {found}"
        # Every Stat type a return holds must be named, not only the last.
        (root / METRICS_FILE).write_text(reader.replace("(AStats, BStat)", "(AStats, _)"))
        git("add", METRICS_FILE, cwd=root)
        found = check_stats(git("ls-files", cwd=root).splitlines(), root)
        assert len(found) == 1 and "Pair::both" in found[0] and "the type BStat in code" in found[0] \
            and "AStats" not in found[0], f"self-test: a second Stat type in a return went unchecked: {found}"


# CLAUDE.md rule 18, "a fair share per tenant" (audit "proposed rule 4"): every semaphore in the crates' src/
# goes through zn-fair, whose `Fair` bounds the total and each tenant, or is listed here with the reason it
# may stay a plain semaphore for now. An alias of the type (`Semaphore as X`, `type X = Semaphore;`, in any
# crate file) counts as a use, and so does every constructor or qualified path through the type or an alias
# (`X::new`, `X::const_new`, `<X>::`, `<path::X as Trait>::`). An allowlist entry whose file is gone or holds
# no semaphore any more is stale and fails.
SEMAPHORE = "a plain semaphore: use zn_fair::Fair (a total and a share per tenant)"
SEMAPHORE_ALLOWED = {
    # C3's writer and scanner share per tenant, built before zn-fair (decisions 8 "Lanes"); it moves onto
    # zn-fair in #570 (filed 2026-12-24).
    "crates/zn-sql/src/db/lane.rs": "the request lanes' share per tenant, until it moves onto zn-fair (#570)",
}
FAIR_DIR = "crates/zn-fair/"


def check_semaphores(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    allowed = SEMAPHORE_ALLOWED if allowed is None else allowed
    sources = [f for f in files if f.endswith(".rs") and f.startswith("crates/") and "/src/" in f]
    blank = {f: blank_rust(read(f, cwd) or "") for f in sources}
    names = alias_names(blank, {"Semaphore": "Semaphore"})
    patterns = []
    for name in names:
        n = re.escape(name)
        patterns.append((name, re.compile(
            rf"\b(?:r#)?{n}\s*::\s*(?:r#)?\w*new\w*"
            rf"|<\s*(?:::\s*)?(?:(?:r#)?\w+\s*::\s*)*(?:r#)?{n}\b"
            rf"(?:\s+as\s+[\w:\s<>,]*?)?\s*>\s*::")))
    errors, used = [], set()
    for f, code in blank.items():
        if f.startswith(FAIR_DIR):
            continue
        # Every form below holds one of the names.
        held = any(name in code for name in names)
        found = [m for name, p in patterns if name in code for m in p.finditer(code)]
        found += [m for m in ALIAS_AS.finditer(code) if m.group(1) in names] if held else []
        for m in ALIAS_TYPE.finditer(code) if held else ():
            last = LAST_SEGMENT.search(m.group(2))
            if last and last.group(1) in names:
                found.append(m)
        if found:
            used.add(f)
        if f in allowed:
            continue
        for m in sorted(found, key=lambda m: m.start()):
            n = code.count("\n", 0, m.start()) + 1
            errors.append(f"{f}:{n}: {SEMAPHORE} ({' '.join(m.group(0).split())}), or list it in "
                          "tools/check_repo.py SEMAPHORE_ALLOWED with the reason")
    for f in sorted(set(allowed) - used):
        errors.append(f"{f}: a stale SEMAPHORE_ALLOWED entry in tools/check_repo.py: the file is gone or holds no "
                      "semaphore; remove the entry")
    return errors




# Routine RO6 (docs/status.md "Routines"; the lesson of the notes paths that reached a public file): the
# private notes folder is not part of this repository, so no tracked text file may name a path inside it.
# `notes/<anything>` is a path into it, with these exceptions: nothing after the slash (the folder named in
# .gitignore); the word in prose ("release notes/changelog"); and a JSON pointer such as `/values/notes/0`,
# which is any `.../notes/<rest>` inside a longer path whose rest has no file extension and does not start
# with `handoff`. A path that starts with `~` or `/home/` or `/Users/` is always a path. The patterns are
# written with `[/]` so this file does not match itself.
PRIVATE_NOTES = re.compile(r"(?<![\w.\-])notes[/](?P<rest>[\w.\-/]+)")
PRIVATE_HANDOFF = re.compile(r"(?<![\w.\-])notes[/]handoff\b")
PRIVATE_PROSE = re.compile(r"\brelease notes[/](?=\w+(?!\S*\.\w))", re.I)


def private_path_in(line: str) -> bool:
    if PRIVATE_HANDOFF.search(line):  # the handoff folder is a path whatever precedes it
        return True
    line = PRIVATE_PROSE.sub("prose ", line)
    for m in PRIVATE_NOTES.finditer(line):
        rest = m.group("rest")
        before = line[:m.start()]
        token = re.split(r"[\s\"'`(\[=]", before)[-1]
        if re.match(r"handoff\b", rest) or token.startswith(("~", "/home/", "/Users/")):
            return True
        if before.endswith("/"):  # inside a longer path: a pointer unless it names a file
            if re.search(r"\.\w+$", rest.rstrip("/")):
                return True
        else:
            return True
    return False


def private_paths(text: str) -> list[int]:
    """Line numbers (1-based) naming a path into the private notes folder."""
    return [n for n, line in enumerate(text.splitlines(), 1) if private_path_in(line)]


def check_private_paths(files: list[str], cwd: Path) -> list[str]:
    """One `git grep` over the index finds the lines that mention the folder at all (binary files skipped);
    only those lines go through the patterns, so this costs one process, not one per file, and none when the text
    `run` holds has no such line."""
    if not grep_needed(files, cwd, lambda text: "notes/" in text and bool(private_paths(text))):
        return []
    run_ = subprocess.run(["git", "grep", "--cached", "-I", "-n", "-F", "notes/"], cwd=cwd, capture_output=True,
                          text=True, errors="replace", check=False)
    if run_.returncode not in (0, 1):
        return [f"git grep failed: {run_.stderr.strip()}"]
    errors = []
    for hit in run_.stdout.splitlines():
        path, _, rest = hit.partition(":")
        number, _, line = rest.partition(":")
        if path in files and private_path_in(line):
            errors.append(f"{path}:{number}: a path into the private notes folder (rule RO6): name the decision "
                          "section, never a notes path")
    return errors


def private_paths_self_test() -> None:
    folder = "no" + "tes/"
    for line in (f"see {folder}handoff/audit.md", f"`{folder}handoff/`", f'"{folder}plan.md"', f"(./{folder}x.json)",
                 f"/home/u/znova/{folder}handoff/a.md", f"{folder}handoff", f"{folder}reviews/2026-12.md",
                 f"{folder}plan", f"{folder}audit.py", f"~/Projects/x/{folder}plan.md", f"~/Projects/x/{folder}plan",
                 f"/Users/u/x/{folder}a", f"see {folder}plan.md for it", f"a/b/{folder}handoff/x", f"release {folder}handoff/x.md", f"patch {folder}handoff",
                 f"meeting {folder}plan.md", f"the study {folder}handoff/a.md", f"release {folder}plan.md"):
        assert private_paths(line) == [1], line
    for line in ('"/values/notes/0"', "rule('/values/notes/2/text', '/values/notes/0')", "/notes/", "/notes/\n",
                 "a_notes/b.md", "the notes/ folder", "release notes/changelog", "Release notes/changelog",
                 '{"values": {"notes": [1]}}', "/values/notes/title", "/values/notes/2/", "notes/"):
        assert private_paths(line) == [], line
    assert private_paths("ok\n" + folder + "handoff/x\nok") == [2]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "a.md").write_text(f"x {folder}handoff/y.md\n")
        (root / "b.bin").write_bytes(b"\xff\x00" + folder.encode() + b"handoff")
        (root / "c.json").write_text('{"p": "/values/notes/0"}\n')
        git("add", "a.md", "b.bin", "c.json", cwd=root)
        found = check_private_paths(["a.md", "b.bin", "c.json"], root)
        assert len(found) == 1 and found[0].startswith("a.md:1:"), found


# CLAUDE.md rule 7: all SQL comes from zn-sql, and no other crate holds a Postgres client. Outside crates/zn-sql and
# outside test code (tests/, benches/ and examples/ of a member, an inline `#[cfg(test)] mod`, or a file of one), no
# Rust string literal (plain, raw, byte or C, and the pieces of one `concat!` joined) may read as a SQL statement: a
# leading keyword (after blanks, `(`, SQL comments or a `{placeholder}`) followed by the shape of that statement
# (SQL_SHAPES: `SELECT .. FROM`, `INSERT INTO`, `UPDATE x SET`, `CREATE TABLE`, `GRANT .. ON`, `SET x TO`, a `$1`
# placeholder, ...). Keywords match in any case, but a match not written in upper case also needs a mark of code
# (SQL_MARK: `$1`, `;`, `=`, `::`, `*`), so a message such as "select the record_id from the menu" or "grant {role}
# create on {} in its access section" passes. A piece of a statement built at run time (`push_str`, `+`) is caught by
# SQL_FRAGMENT: an upper-case clause keyword followed by more text. No `.sql` file lives in a member outside zn-sql
# and test directories, and no `include_str!` or `include_bytes!` outside test code names one (by its `.sql`
# name; SQL kept under another extension or a name passed in a constant is out of scope). No member but zn-sql
# names a Postgres driver or client crate in any of its dependency tables; an entry `x = { workspace = true }` is
# read through `[workspace.dependencies]`, so a renamed tokio-postgres is found too (deny.toml's wrappers rule
# covers tokio-postgres and the crates built on it as well, but only in CI).
SQL_DIR = "crates/zn-sql/"
SQL_TEST_DIRS = ("tests", "benches", "examples")
SQL_ID = r"(?:[\w.\"$]|\{[^{}\s]*\})+"
SQL_OBJECT = (r"(?:TABLE|INDEX|ROLE|SCHEMA|SEQUENCE|VIEW|MATERIALIZED\s+VIEW|FUNCTION|PROCEDURE|TRIGGER|TYPE|DOMAIN"
              r"|POLICY|EXTENSION|DATABASE|USER|PUBLICATION|SUBSCRIPTION|AGGREGATE|COLLATION|OPERATOR|STATISTICS"
              r"|TABLESPACE|SERVER|RULE|EVENT\s+TRIGGER|DEFAULT\s+PRIVILEGES|SYSTEM|COLUMN|CONSTRAINT)\b")
SQL_KEYWORDS = (r"SELECT|INSERT|UPDATE|DELETE|MERGE|WITH|CREATE|ALTER|DROP|TRUNCATE|GRANT|REVOKE|COPY|SET|BEGIN"
                r"|START|COMMIT|ROLLBACK|SAVEPOINT|RELEASE|LISTEN|UNLISTEN|NOTIFY|LOCK|DO|EXPLAIN")
SQL_SHAPES = (
    r"SELECT\b.*?\bFROM\b",
    r"SELECT\s+(?:\*|\d|\(|'|[\w.]+\(|(?i:true|false|null)\b)",
    r"INSERT\s+INTO\b",
    rf"UPDATE\s+(?:ONLY\s+)?{SQL_ID}(?:\s+(?:AS\s+)?{SQL_ID})?\s+SET\b",
    r"DELETE\s+FROM\b",
    r"MERGE\s+INTO\b",
    rf"WITH\s+(?:RECURSIVE\s+)?{SQL_ID}\s*(?:\([^)]*\)\s*)?AS\s+(?:NOT\s+)?(?:MATERIALIZED\s+)?\(",
    rf"(?:CREATE(?:\s+OR\s+REPLACE)?(?:\s+(?:UNIQUE|TEMP|TEMPORARY|UNLOGGED|GLOBAL|LOCAL)\b|\s*\{{[^{{}}\s]*\}})*"
    rf"|ALTER|DROP)(?:\s+|(?<=\}}))(?:IF\s+EXISTS\s+)?{SQL_OBJECT}",
    r"DROP\s+(?:DEFAULT|NOT\s+NULL|IDENTITY)\b",
    rf"TRUNCATE\s+(?:TABLE\s+)?(?:ONLY\s+)?{SQL_ID}\s*(?:[,;]|$|\b(?:CASCADE|RESTRICT|RESTART|CONTINUE)\b)",
    r"GRANT\s.+?\s(?:ON|TO)\s",
    r"REVOKE\s.+?\s(?:ON|FROM)\s",
    rf"COPY\s+(?:{SQL_ID}|\().*?\b(?:FROM|TO)\b",
    r"SET\s+(?:SESSION\s+|LOCAL\s+)?(?:ROLE\b|TRANSACTION\b|CONSTRAINTS\b|SESSION\s+AUTHORIZATION\b|[\w.]+\s*(?:=|TO\b))",
    r"(?:BEGIN|START\s+TRANSACTION)\s*(?:;|$|\b(?:TRANSACTION|WORK|ISOLATION|READ|DEFERRABLE)\b)",
    r"BEGIN\s+(?:ATOMIC|RETURN|IF|PERFORM|RAISE|FOR|EXECUTE|DECLARE)\b",
    r"(?:COMMIT|ROLLBACK)\s*(?:;|$|\b(?:TRANSACTION|WORK|PREPARED|AND|TO)\b)",
    rf"(?:RELEASE\s+)?SAVEPOINT\s+{SQL_ID}\s*(?:;|$)",
    rf"(?:UN)?LISTEN\s+{SQL_ID}\s*(?:;|$)",
    rf"NOTIFY\s+{SQL_ID}\s*(?:[,;]|$)",
    rf"LOCK\s+(?:TABLE\s+)?{SQL_ID}\s+IN\b",
    r"DO\s+(?:\$|\{)",
    r"EXPLAIN\s+(?:\(|ANALYZE\b|SELECT\b|INSERT\b|UPDATE\b|DELETE\b)",
    # A `$1` placeholder where SQL puts one (`= $1`, `($1`, `IN $1`, `$1::int8`), not a sum of money ("to $5").
    rf"(?:{SQL_KEYWORDS})\b.*?(?:(?:[=(,<>]|\b(?:IN|LIMIT|OFFSET|ANY|ALL|VALUES|THEN|ELSE|AND|OR|NOT|IS|LIKE|BY))\s*\$\d"
    r"|\$\d+::)",
)
SQL_LEAD = r"^\s*(?:--[^\n]*(?:\n|$)\s*|/\*.*?\*/\s*|\(\s*|\{[^{}]*\}\s*)*"
SQL_UPPER = re.compile(SQL_LEAD + "(?:" + "|".join(SQL_SHAPES) + ")", re.S)
SQL_ANY_CASE = re.compile(SQL_LEAD + "(?:" + "|".join(SQL_SHAPES) + ")", re.S | re.I)
SQL_MARK = re.compile(r"\$\d|;|=|::|\*")
# A piece of a statement put together at run time (`push_str`, `+`, `format!` of parts): an upper-case clause
# keyword followed by more text. A bare word ("SELECT ", "SET") and an HTTP method with a path ("DELETE /api/..")
# pass.
SQL_FRAGMENT = re.compile(r"^\s*\(?\s*(?:SELECT|INSERT|UPDATE|DELETE|WHERE|FROM|JOIN|ORDER BY|GROUP BY|HAVING|LIMIT"
                          r"|OFFSET|RETURNING|VALUES|ON CONFLICT|AND|OR|SET)\s+(?!/)\S")
SQL_INCLUDE = re.compile(r"\binclude_(?:str|bytes)\s*!\s*[(\[{]")
SQL_CONCAT = re.compile(r"\bconcat\s*!\s*[(\[{]")
POSTGRES_CLIENT = re.compile(r"postgres|^(?:sqlx|diesel|sea-orm|pq-sys|libpq)(?:[-_]|$)")
SQL = "SQL text outside zn-sql"


@functools.lru_cache(maxsize=4096)
def rust_tokens(code: str) -> list[tuple[int, int, str, str | None]]:
    """Every comment (block comments nest, as in Rust) and string, raw-string, byte-string, C-string and char
    literal of `code`, in order, as (start, end, kind, body): kind is "comment", "string" or "char", body the
    text between a string's quotes as written (escapes not decoded), else None. An unterminated one runs to the
    end of the file (the compiler refuses that file anyway). `blank_rust` and `rust_literals` both read this."""
    tokens, i = [], 0
    while (m := RUST_NOISE.search(code, i)) is not None:
        start, i, group = m.start(), m.end(), m.lastindex or 0
        kind = RUST_TOKEN_KINDS[group]
        if kind == "open":
            kind, depth = "comment", 1
            while depth and (edge := COMMENT_EDGE.search(code, i)) is not None:
                depth, i = depth + (1 if edge.group(0) == "/*" else -1), edge.end()
            i = len(code) if depth else i
        tokens.append((start, i, kind, m.group(group) if kind == "string" else None))
    return tokens


@functools.lru_cache(maxsize=4096)
def rust_literals(code: str) -> tuple[str, tuple[tuple[int, str], ...]]:
    """`code` with comments and literals turned to spaces (newlines kept, so offsets and lines stay true) and the
    first character of every string literal left as a quote, plus each string literal's offset and body (as
    written, escapes not decoded). Char literals are blanked and not returned. Cached (rule 7, rule 5 and the raised
    codes read the same files), so the literals come back as a tuple nobody can change."""
    out, found, i = [], [], 0
    for start, end, kind, body in rust_tokens(code):
        out.append(code[i:start])
        if kind == "string" and body is not None:
            out.append('"' + spaces(code[start + 1:end]))
            found.append((start, body))
        else:
            out.append(spaces(code[start:end]))
        i = end
    out.append(code[i:])
    return "".join(out), tuple(found)


def sql_statement(body: str) -> str | None:
    """The statement a literal's body reads as (one line, at most 60 characters), or None."""
    text = re.sub(r"\\\n\s*", " ", body).replace("\\n", "\n").replace("\\t", " ").replace("\\r", " ")
    text = text.replace('\\"', '"')
    if SQL_UPPER.match(text) is None and SQL_FRAGMENT.match(text) is None:
        if SQL_ANY_CASE.match(text) is None or not SQL_MARK.search(text):
            return None
    return " ".join(text.split())[:60]



def read_many(paths: list[str], cwd: Path) -> dict[str, str]:
    """The index's text of every path in one `git cat-file --batch` (one process, not one per file); a path not
    in the index reads as empty. While `run` holds the tree, its one batch answers."""
    held = INDEX_MANY.get(cwd)
    if held is not None and all(p in held for p in paths):
        return {p: held[p] for p in paths}
    feed = "".join(f":{p}\n" for p in paths).encode()
    out = subprocess.run(["git", "cat-file", "--batch"], cwd=cwd, input=feed, capture_output=True, check=True).stdout
    texts, i = {}, 0
    for p in paths:
        end = out.index(b"\n", i)
        header = out[i:end].split()
        i = end + 1
        if len(header) == 3 and header[1] == b"blob":
            size = int(header[2])
            texts[p] = out[i:i + size].decode(errors="replace")
            i += size + 1
        else:
            texts[p] = ""
    return texts


def closing(code: str, open_at: int) -> int:
    """The offset of the bracket that closes the one at `open_at` (literals and comments blanked first, so every
    bracket counts true), or the end of `code`."""
    if open_at < len(code) and code[open_at] not in "()[]{}":
        return open_at
    depth = 0
    for m in brackets_or("").finditer(code, open_at):
        depth += 1 if m.group(0) in "([{" else -1
        if depth == 0:
            return m.start()
    return len(code)


def check_sql_text(files: list[str], cwd: Path) -> list[str]:
    crates, _ = rust_crates(files, cwd)
    in_crate = under(crates)
    sources = [f for f in files if f.endswith(".rs") and not f.startswith(SQL_DIR)
               and f.startswith(in_crate)]
    scanned = {f: rust_literals(code) for f, code in read_many(sources, cwd).items()}
    test_dirs = under(crates, *SQL_TEST_DIRS)
    in_test_mod = test_mod_files({f: masked for f, (masked, _) in scanned.items()})
    errors = []
    for f, (masked, literals) in scanned.items():
        if f.startswith(test_dirs) or in_test_mod(f):
            continue
        outside, open_at = without_test_mods(masked)
        if open_at is not None:
            errors.append(f"{f}:{open_at}: a #[cfg(test)] mod whose braces never close, so the SQL text gate cannot "
                          "tell where it ends; the whole file is checked")
        literals = [(at, body) for at, body in literals if outside[at] == '"']
        # The pieces of one `concat!` are read joined; each piece is then read on its own too, once.
        groups = []
        for m in finds(SQL_CONCAT, outside):
            end = closing(outside, m.end() - 1)
            inside = [(at, body) for at, body in literals if m.end() <= at < end]
            if inside:
                groups.append((inside[0][0], "".join(body for _, body in inside)))
        for m in finds(SQL_INCLUDE, outside):
            end = closing(outside, m.end() - 1)
            if any(body.endswith(".sql") for at, body in literals if m.end() <= at < end):
                n = masked.count("\n", 0, m.start()) + 1
                errors.append(f"{f}:{n}: {SQL} (an included .sql file): build it in zn-sql (CLAUDE.md rule 7)")
        reported = set()
        for at, body in sorted(groups + literals, key=lambda piece: piece[0]):
            statement = sql_statement(body)
            if statement is None or at in reported:
                continue
            reported.add(at)
            n = masked.count("\n", 0, at) + 1
            errors.append(f"{f}:{n}: {SQL} ({statement}): build it in zn-sql (CLAUDE.md rule 7)")
    for f in files:
        if f.endswith(".sql") and not f.startswith((SQL_DIR, *test_dirs)) and f.startswith(in_crate):
            errors.append(f"{f}: {SQL} (a .sql file): SQL files live in crates/zn-sql (CLAUDE.md rule 7)")
    shared = tomllib.loads(read("Cargo.toml", cwd) or "").get("workspace", {}).get("dependencies", {})
    for d in sorted(crates):
        if f"{d}/" == SQL_DIR:
            continue
        data = tomllib.loads(read(f"{d}/Cargo.toml", cwd) or "")
        kinds = ("dependencies", "dev-dependencies", "build-dependencies")
        tables = [data.get(k, {}) for k in kinds]
        for target in data.get("target", {}).values():
            tables += [target.get(k, {}) for k in kinds]
        for table in tables:
            for key, spec in table.items():
                if isinstance(spec, dict) and spec.get("workspace") and isinstance(shared.get(key), dict):
                    spec = {**shared[key], **spec}
                name = spec.get("package", key) if isinstance(spec, dict) else key
                if POSTGRES_CLIENT.search(name):
                    errors.append(f"{d}/Cargo.toml: {name} is a Postgres client: only zn-sql holds one "
                                  "(CLAUDE.md rule 7)")
    return errors


def sql_text_self_test() -> None:
    """The SQL text rule: every literal form and statement shape outside zn-sql fails; messages, comments, zn-sql
    and test code pass; a Postgres client in any dependency table of another member fails."""
    folder = '[workspace]\nmembers = ["crates/*"]\n'
    bad_rs = r'''fn a() { db.run("SELECT id FROM t WHERE x = 1"); }
fn b() { let q = r#"
    UPDATE "t" SET "a" = $1"#; }
fn c() { let q = b"INSERT INTO t (a) VALUES (1)"; }
fn d() { let q = format!("DELETE FROM {table} WHERE id = {id}"); }
fn e() { let q = concat!("SELECT a ", "FROM t"); }
fn f() { let q = "\
    CREATE UNIQUE INDEX CONCURRENTLY x ON t (a)"; }
fn g() { let q = br"GRANT SELECT ON t TO zn_app"; let r = cr"REVOKE ALL ON t FROM PUBLIC"; }
fn h() { let q = "\n-- a comment\nWITH x AS (SELECT 1) SELECT * FROM x"; }
fn i() { let q = "select count(*) from zn_job"; }
fn j() { let q = "SET LOCAL zn.tenant_id = '1'"; let r = "BEGIN"; let s = c"COMMIT"; }
fn k() { let q = "(SELECT 1)"; let r = "DO $zn$ BEGIN NULL; END $zn$"; let s = "NOTIFY zn_jobs"; }
fn l() { let q = "TRUNCATE zn_job"; let r = "ALTER TABLE {table} ADD COLUMN x int"; let s = "DROP ROLE IF EXISTS x"; }
fn m() { let q = "LISTEN zn_jobs"; let r = "COPY t FROM STDIN"; let s = "CREATE {}INDEX x ON t (a)"; }
fn n() { let q = "update zn_job set run_at = now()"; let r = "LOCK TABLE t IN ACCESS EXCLUSIVE MODE"; }
fn o() { let q = "SAVEPOINT a"; let r = "ROLLBACK TO a"; let s = "EXPLAIN SELECT 1"; let t = "SELECT true"; }
#[cfg(test)]
fn p() { let q = "SELECT 1"; }
'''
    good_rs = r'''// SELECT id FROM t in a comment
/* UPDATE t SET a = 1 */
fn a() -> &'static str { "update the field" }
fn b() { let m = ["select one from the list", "grant {role} create on {} in its access section", "Set-Cookie",
    "set the password with it", "DELETE /api/v1/models/{model}/records/{id}", "create", "listen", "BEGIN with x",
    "insert returned no id", "drop null from the list and add [path, \"=\", null] in an or", "delete an order",
    "set pii: true if it can hold personal data", "with an offset", "show more", "release it once the run has ended",
    "grant rights to a role of this module", "select the record_id from the menu", "do not load",
    "update rows", "Lock waits ended by lock_timeout (55P03).", "select 2 items", "COMMIT the change later",
    "set the price to $5 for each order", "DELETE /models/{model}/records/{id}", "SELECT ", "SET", "AND", "OR ",
    "UPDATE /api/v1/models/{model}", "SET /flags", "POST /api/v1/records", "And then it ends", "Order by name"]; }
fn c() { let q = '"'; let s = "a \" SELECT 1 FROM t"; }
const README: &str = include_str!("readme.md");
#[cfg(test)]
mod probe;
#[cfg(test)]
#[allow(dead_code)]
pub(crate) mod probe2;
#[cfg(test)]
mod tests {
    fn t() { db.run("SELECT 1 FROM zn_job"); }
}
#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[expect(dead_code, reason = "x")]
mod more {
    const Q: &str = include_str!("q.sql");
    fn t() { db.run("SELECT 1 FROM zn_job"); }
}
'''
    # Fragments put together at run time, a raw string holding its own `"#`, and SQL reached through includes.
    frag_rs = '''fn a(q: &mut String) { q.push_str(" WHERE id = "); q.push_str("ORDER BY a"); *q += "AND b > 1"; }
fn b() { let q = r##"SELECT "#a FROM t"##; }
fn c(q: &mut String) { q.push_str("(SELECT a"); q.push_str(" RETURNING id"); q.push_str("ON CONFLICT DO NOTHING"); }
'''
    inc_rs = '''const A: &str = include_str!("q.sql");
const B: &[u8] = include_bytes! ( "../sql/b.sql" );
const C: &str = include_str!("readme.md");
const D: &str = include_str!(concat!(env!("OUT_DIR"), "/c.sql"));
'''
    tree = {
        "Cargo.toml": folder + '\n[workspace.dependencies]\npg = { package = "tokio-postgres", version = "0.7" }\n'
                               'zn-sql = { path = "crates/zn-sql" }\nserde = "1"\n',
        "crates/zn-sql/Cargo.toml": '[package]\nname = "zn-sql"\n\n[dependencies]\ntokio-postgres = "0.7"\n',
        "crates/zn-sql/src/lib.rs": 'fn q() { "SELECT 1 FROM zn_job" }\n',
        "crates/zn-a/Cargo.toml": '[package]\nname = "zn-a"\n\n[dependencies]\nzn-sql = { path = "../zn-sql" }\n'
                                  'pg-stats = "1"\n',
        "crates/zn-a/src/lib.rs": good_rs,
        "crates/zn-a/src/probe.rs": 'fn p() { "DELETE FROM zn_job" }\n',
        "crates/zn-a/tests/db.rs": 'fn t() { "TRUNCATE zn_job" }\n',
        "crates/zn-a/benches/b.rs": 'fn t() { "INSERT INTO zn_job VALUES (1)" }\n',
        "crates/zn-a/examples/e.rs": 'fn t() { "CREATE TABLE x (a int)" }\n',
        "crates/zn-b/Cargo.toml": '[package]\nname = "zn-b"\n\n[dependencies]\ntokio-postgres = "0.7"\n'
                                  'db = { package = "postgres", version = "0.19" }\n\n[dev-dependencies]\n'
                                  'deadpool-postgres = "0.14"\n\n[build-dependencies]\nsqlx = "0.8"\n\n'
                                  "[target.'cfg(unix)'.dependencies]\npostgres-types = \"0.2\"\n",
        "crates/zn-b/src/lib.rs": bad_rs,
        "crates/zn-b/src/open.rs": '#[cfg(test)]\nmod t {\n    fn t() { "SELECT 1 FROM zn_job" }\n',
        "crates/zn-sql/src/q.sql": "SELECT 1;\n",
        "crates/zn-a/src/probe2.rs": 'fn p() { "DELETE FROM zn_job" }\n',
        "crates/zn-a/src/foo/mod.rs": "#[cfg(test)]\nmod x;\n",
        "crates/zn-a/src/foo/x.rs": 'fn p() { "DELETE FROM zn_job" }\n',
        "crates/zn-a/tests/fixture.sql": "SELECT 1;\n",
        "crates/zn-b/src/frag.rs": frag_rs,
        "crates/zn-b/src/inc.rs": inc_rs,
        "crates/zn-b/src/tests.rs": 'fn t() { db.run("SELECT 1 FROM zn_job"); }\n',
        "crates/zn-b/src/q.sql": "SELECT 1;\n",
        "crates/zn-b/schema.sql": "CREATE TABLE t (a int);\n",
        "crates/zn-c/Cargo.toml": '[package]\nname = "zn-c"\n\n[dependencies]\npg = { workspace = true }\n'
                                  'zn-sql = { workspace = true }\nserde = { workspace = true }\n',
        "crates/zn-c/src/lib.rs": "",
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        for path, text in tree.items():
            (root / path).parent.mkdir(parents=True, exist_ok=True)
            (root / path).write_text(text)
        git("add", *tree, cwd=root)
        found = check_sql_text(git("ls-files", cwd=root).splitlines(), root)
        joined = "\n".join(found)
        lib = "crates/zn-b/src/lib.rs"
        lines = {1: 1, 2: 1, 4: 1, 5: 1, 6: 2, 7: 1, 9: 2, 10: 1, 11: 1, 12: 3, 13: 3, 14: 3, 15: 3, 16: 2, 17: 4, 19: 1}
        per_file = {lib: lines, "crates/zn-b/src/frag.rs": {1: 3, 2: 1, 3: 3},
                    "crates/zn-b/src/inc.rs": {1: 1, 2: 1, 4: 1}, "crates/zn-b/src/tests.rs": {1: 1}}
        for path, counts in per_file.items():
            for n, count in counts.items():
                got = sum(e.startswith(f"{path}:{n}: {SQL}") for e in found)
                assert got == count, f"self-test: {count} SQL errors expected at {path}:{n}, got {got} in:\n{joined}"
        for expected in ("open.rs:1: a #[cfg(test)] mod whose braces never close", "open.rs:3: SQL text",
                         "zn-b/Cargo.toml: tokio-postgres is a Postgres client",
                         "zn-b/Cargo.toml: postgres is a Postgres client",
                         "zn-b/Cargo.toml: deadpool-postgres is a Postgres client",
                         "zn-b/Cargo.toml: sqlx is a Postgres client",
                         "zn-b/Cargo.toml: postgres-types is a Postgres client",
                         "zn-c/Cargo.toml: tokio-postgres is a Postgres client",
                         "crates/zn-b/src/q.sql: SQL text outside zn-sql (a .sql file)",
                         "crates/zn-b/schema.sql: SQL text outside zn-sql (a .sql file)",
                         "inc.rs:1: SQL text outside zn-sql (an included .sql file)"):
            assert expected in joined, f"self-test: no error mentioning {expected!r} in:\n{joined}"
        for unexpected in ("zn-a/", "zn-sql/", "zn-sql is a", "serde"):
            assert unexpected not in joined, f"self-test: an error mentioning {unexpected!r} in:\n{joined}"
        total = sum(sum(counts.values()) for counts in per_file.values()) + 10
        assert len(found) == total, f"self-test: unexpected SQL errors:\n{joined}"



# ── Public-repository workflow safety (CI review 2026-12-17) ──

WORKFLOW_RUN = re.compile(r"^(\s*(?:- )?)run:\s*(.*)$")
# The scopes a job may grant, all read only: a write scope or `id-token` would let a compromised step push,
# release or mint a cloud token (review 2026-12-18b).
JOB_PERMISSIONS = re.compile(r"(contents|actions):\s*read")


def check_workflows(files: list[str], cwd: Path) -> list[str]:
    """Every workflow is safe for a public repository: no `pull_request_target` (it runs a fork's pull request
    with the base repository's token and secrets), only GitHub-hosted runners named literally (no
    `self-hosted`, no expression that could pick one), a top-level `permissions: {}` (each job grants its own:
    nothing, `{}`, or only `contents: read` and `actions: read`, one per line, `JOB_PERMISSIONS`), no secret but `GITHUB_TOKEN`, and no `${{ }}` expression inside a `run:` script (an event field there is
    shell injection; pass it through `env:`). Tools are installed pinned (`install_pins`, CI-7). Comment lines
    are skipped."""
    errors = []
    for f in files:
        if not (f.startswith(".github/workflows/") and f.endswith((".yml", ".yaml"))):
            continue
        lines = (read(f, cwd) or "").splitlines()
        if not any(re.fullmatch(r"permissions:\s*\{\}\s*(#.*)?", line) for line in lines):
            errors.append(f"{f}: needs a top-level `permissions: {{}}`; each job grants what it needs")
        block = None
        grants = None
        for n, line in enumerate(lines, 1):
            if line.lstrip().startswith("#"):
                continue
            if grants is not None:
                if not line.strip():
                    continue
                if len(line) - len(line.lstrip()) > grants:
                    if not JOB_PERMISSIONS.fullmatch(line.split(" #", 1)[0].strip()):
                        errors.append(f"{f}:{n}: a job may grant only contents: read and actions: read")
                    continue
                grants = None
            if block is not None:
                if not line.strip() or len(line) - len(line.lstrip()) > block:
                    if "${{" in line:
                        errors.append(f"{f}:{n}: an expression inside a run script; pass it through env: "
                                  "and use the variable")
                    errors += [f"{f}:{n}: {e}" for e in install_pins(line)]
                    continue
                block = None
            code = line.split(" #", 1)[0]
            if "pull_request_target" in code or re.search(r"\bworkflow_run\b", code):
                errors.append(f"{f}:{n}: pull_request_target and workflow_run are not allowed in a public "
                              "repository (they run with the base repository's token on a fork's changes)")
            if re.search(r"secrets:\s*inherit\b|\(\s*secrets\s*\)", code):
                errors.append(f"{f}:{n}: secrets passed whole (secrets: inherit, toJSON(secrets)); workflows here take no secrets")
            job_permissions = re.match(r"""^(\s+)["']?permissions["']?\s*:\s*(.*)$""", code)
            if job_permissions and block is None:
                if job_permissions[2].strip() not in ("", "{}"):
                    errors.append(f"{f}:{n}: job permissions are listed one scope per line; a job may grant "
                                  "only contents: read and actions: read")
                else:
                    grants = len(job_permissions[1])
            runs_on = re.match(r"^\s*runs-on:\s*(.*)$", code)
            if runs_on and not re.fullmatch(r"(ubuntu|windows|macos)-[\w.-]+", runs_on[1].strip()):
                errors.append(f"{f}:{n}: runs-on must name a GitHub-hosted runner literally")
            if re.match(r"^\s*(-\s+)?uses:\s*pnpm/action-setup\b", code):
                errors.append(f"{f}:{n}: pnpm/action-setup installs pnpm unpinned; use `npm ci --prefix tools/pnpm`")
            for secret in re.findall(r"secrets\.(\w+)", code):
                if secret != "GITHUB_TOKEN":
                    errors.append(f"{f}:{n}: secret {secret} used; workflows here take no secrets")
            run = WORKFLOW_RUN.match(code)
            if run:
                errors += [f"{f}:{n}: {e}" for e in install_pins(run[2])]
                if "${{" in run[2]:
                    errors.append(f"{f}:{n}: an expression inside a run script; pass it through env: "
                                  "and use the variable")
                if run[2].strip()[:1] in "|>":
                    block = len(run[1])
    return errors


def self_test_workflows() -> None:
    import tempfile

    good = (
        "on: [push]\npermissions: {}\njobs:\n  a:\n    runs-on: ubuntu-24.04\n    permissions:\n"
        "      contents: read\n    steps:\n      - run: |\n          echo \"$BASE\"\n        env:\n"
        "          BASE: ${{ github.base_ref }}\n      - if: github.event_name == 'push'\n        run: true\n"
        "      - run: npm ci --prefix tools/pnpm --ignore-scripts\n"
        "      - run: sudo apt-get update -q && sudo apt-get install -y \"valgrind=1:3.22.0-0ubuntu3\" jq=1.7 | tee log\n"
        "      - run: sudo apt-get -y -q install jq=1.7.1-3build1 && npm test\n"
        "      # pull_request_target in a comment is fine\n"
        "  b:\n    runs-on: ubuntu-24.04\n    permissions:\n      actions: read  # cache listing\n\n"
        "      contents: read\n    steps:\n      - run: true\n"
        "  c:\n    runs-on: ubuntu-24.04\n    permissions: {}\n  d:\n    permissions:  # read only\n"
        "      contents: read\n"
    )
    bad = (
        "on: [pull_request_target]\njobs:\n  a:\n    runs-on: self-hosted\n    steps:\n"
        "      - run: echo ${{ github.event.pull_request.title }}\n      - run: |\n          ok\n"
        "          echo ${{ github.head_ref }}\n      - env:\n          T: ${{ secrets.NPM_TOKEN }}\n"
        "  b:\n    runs-on: ${{ vars.RUNNER }}\n    secrets: inherit\n"
        "    env:\n      ALL: ${{ toJSON(secrets) }}\n"
        "on:\n  workflow_run:\n"
        "      - run: npm install -g --ignore-scripts pnpm@12.20.0\n"
        "      - run: |\n          sudo apt-get install -y -q valgrind \"jq=1.7\" && echo ok\n"
        "          sudo apt-get -y install curl=8.5 \"jq=$JQ\" lz4=1.9.*\n"
        "          npm i -g pnpm\n"
        "          corepack enable pnpm\n"
        "          sudo dpkg -i x.deb\n"
        "          sudo apt-get install -y \\\n"
        "            zstd\n"
        "          npm exec --yes \\\n"
        "      - uses: pnpm/action-setup@" + "b" * 40 + "\n"
        "  c:\n    permissions: write-all\n  d:\n    permissions:\n      contents: write\n      actions: read\n"
        "      id-token: write\n  e:\n    permissions: { contents: read }\n    steps:\n"
        "  f:\n    \"permissions\":\n      contents: write\n"
    )
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / ".github/workflows").mkdir(parents=True)
        (root / ".github/workflows/good.yml").write_text(good)
        (root / ".github/workflows/bad.yml").write_text(bad)
        git("add", ".github", cwd=root)
        found = check_workflows(git("ls-files", cwd=root).splitlines(), root)
        want = [
            "bad.yml: needs a top-level `permissions: {}`",
            "bad.yml:1: pull_request_target",
            "bad.yml:4: runs-on must name",
            "bad.yml:6: an expression inside a run script",
            "bad.yml:9: an expression inside a run script",
            "bad.yml:11: secret NPM_TOKEN",
            "bad.yml:13: runs-on must name",
            "bad.yml:14: secrets passed whole",
            "bad.yml:16: secrets passed whole",
            "bad.yml:18: pull_request_target and workflow_run",
            "bad.yml:19: pnpm installed by name",
            "bad.yml:21: apt package valgrind without an exact version",
            "bad.yml:22: apt package jq=$JQ without",
            "bad.yml:22: apt package lz4=1.9.* without",
            "bad.yml:23: pnpm installed by name",
            "bad.yml:24: tool installed outside a pinned route (corepack)",
            "bad.yml:25: tool installed outside a pinned route (dpkg -i)",
            "bad.yml:26: an npm or apt command continued",
            "bad.yml:28: an npm or apt command continued",
            "bad.yml:29: pnpm/action-setup installs pnpm unpinned",
            "bad.yml:31: job permissions are listed one scope per line",
            "bad.yml:34: a job may grant only contents: read",
            "bad.yml:36: a job may grant only contents: read",
            "bad.yml:38: job permissions are listed one scope per line",
            "bad.yml:42: a job may grant only contents: read",
        ]
        joined = "\n".join(found)
        for w in want:
            assert w in joined, f"self-test: workflow check missed {w!r}:\n{joined}"
        assert len(found) == len(want), f"self-test: unexpected workflow errors:\n{joined}"
    print("check_repo workflow self-test passed")


# ── Pinned tools in CI | CI-7 ──

PNPM_SPEC = re.compile(r"pnpm@(\d+\.\d+\.\d+)\+sha512\.([0-9a-f]{128})")
APT_INSTALL = re.compile(r"\b(?:apt|apt-get|aptitude)\b[^;&|]*?\binstall\b([^;&|]*)")
APT_PIN = re.compile(r"[a-z0-9][a-z0-9+.:-]*=[0-9][0-9A-Za-z.+:~-]*")
PNPM_ROUTE = re.compile(r"\bcorepack\b|get\.pnpm\.io|\byarn\b.*\bpnpm\b|\bdpkg\s+(-i|--install)\b")


def install_pins(code: str) -> list[str]:
    """Tools a workflow installs are pinned: pnpm only through `npm ci --prefix tools/pnpm` (its lockfile
    pins every tarball, the platform binary included), never by name, corepack, yarn or the install script;
    every apt package as `name=version` with a literal version (no variable, no wildcard); no `dpkg -i`; an
    npm or apt command on one line (a `\\` continuation could hide either). `code` is one line of a run
    script. Out of scope: a download piped to a shell, and a command built at run time."""
    errors = []
    if re.search(r"\bnpm\b.*\bpnpm\b", code) and not re.search(r"\bnpm\s+ci\s+--prefix\s+tools/pnpm\b", code):
        errors.append("pnpm installed by name; use `npm ci --prefix tools/pnpm` (lockfile pins every tarball)")
    route = PNPM_ROUTE.search(code)
    if route:
        errors.append(f"tool installed outside a pinned route ({route[0].strip()}); use `npm ci --prefix tools/pnpm` "
                      "or apt name=version")
    if re.search(r"\b(npm|apt|apt-get|aptitude)\b", code) and code.rstrip().endswith("\\"):
        errors.append("an npm or apt command continued on the next line; keep it on one line so it is checked")
    for args in APT_INSTALL.findall(code):
        for word in args.split():
            word = word.strip("\"'")
            if word and word != "\\" and not word.startswith("-") and not APT_PIN.fullmatch(word):
                errors.append(f"apt package {word} without an exact version (name=version, a literal version)")
    return errors


def check_pnpm_pin(cwd: Path) -> list[str]:
    """The pnpm CI installs is the pnpm `packageManager` pins: package.json names an exact version with its
    sha512, tools/pnpm/package.json depends on that version alone, and tools/pnpm/package-lock.json resolves
    it to the same tarball hash, every entry from the npm registry with a sha512 integrity."""
    import base64

    root = read("package.json", cwd)
    if root is None:
        return []
    spec = PNPM_SPEC.fullmatch(json.loads(root).get("packageManager", ""))
    if not spec:
        return ["package.json packageManager must be pnpm@X.Y.Z+sha512.<128 hex digits>"]
    version, digest = spec[1], spec[2]
    errors = []
    tool = json.loads(read("tools/pnpm/package.json", cwd) or "{}")
    if tool.get("dependencies") != {"pnpm": version} or any(
            tool.get(k) for k in ("devDependencies", "optionalDependencies", "peerDependencies")):
        errors.append(f"tools/pnpm/package.json must depend on pnpm {version} alone (packageManager)")
    packages = json.loads(read("tools/pnpm/package-lock.json", cwd) or "{}").get("packages", {})
    entry = packages.get("node_modules/pnpm", {})
    integrity = str(entry.get("integrity", ""))
    hashed = base64.b64decode(integrity[7:]).hex() if integrity.startswith("sha512-") else ""
    if entry.get("version") != version or hashed != digest:
        errors.append(f"tools/pnpm/package-lock.json must resolve pnpm {version} to packageManager's sha512 "
                      "(run npm install --package-lock-only in tools/pnpm)")
    for name, item in packages.items():
        if name.startswith("node_modules/@pnpm/exe.") and item.get("version") != version:
            errors.append(f"tools/pnpm/package-lock.json: {name} must be at {version} like pnpm itself")
        if name and (not str(item.get("resolved", "")).startswith("https://registry.npmjs.org/")
                     or not str(item.get("integrity", "")).startswith("sha512-")):
            errors.append(f"tools/pnpm/package-lock.json: {name} must come from registry.npmjs.org with a sha512")
    return errors


def self_test_pnpm_pin() -> None:
    import base64
    import tempfile

    digest = "ab" * 64
    integrity = "sha512-" + base64.b64encode(bytes.fromhex(digest)).decode()

    def tree(spec: str, dep: str, lock_version: str, lock_integrity: str, host: str,
             exe_version: str = "1.2.3") -> list[str]:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "tools/pnpm").mkdir(parents=True)
            (root / "package.json").write_text(json.dumps({"packageManager": spec}))
            (root / "tools/pnpm/package.json").write_text(json.dumps({"dependencies": {"pnpm": dep}}))
            entry = {"version": lock_version, "resolved": f"https://{host}/pnpm/-/pnpm-{lock_version}.tgz",
                     "integrity": lock_integrity}
            exe = {"version": exe_version, "resolved": "https://registry.npmjs.org/x.tgz", "integrity": integrity}
            (root / "tools/pnpm/package-lock.json").write_text(
                json.dumps({"packages": {"": {}, "node_modules/pnpm": entry, "node_modules/@pnpm/exe.linux-x64": exe}}))
            git("init", "-q", cwd=root)
            git("add", ".", cwd=root)
            return check_pnpm_pin(root)

    good = f"pnpm@1.2.3+sha512.{digest}"
    assert tree(good, "1.2.3", "1.2.3", integrity, "registry.npmjs.org") == []
    cases = [
        (("pnpm@1.2.3", "1.2.3", "1.2.3", integrity, "registry.npmjs.org"), ["packageManager must be"]),
        ((good, "1.2.4", "1.2.3", integrity, "registry.npmjs.org"), ["tools/pnpm/package.json must depend"]),
        ((good, "1.2.3", "1.2.4", integrity, "registry.npmjs.org"), ["must resolve pnpm 1.2.3"]),
        ((good, "1.2.3", "1.2.3", "sha512-" + base64.b64encode(bytes(64)).decode(), "registry.npmjs.org"),
         ["must resolve pnpm 1.2.3"]),
        ((good, "1.2.3", "1.2.3", "sha1-AAAA", "registry.npmjs.org"),
         ["must resolve pnpm 1.2.3", "must come from registry.npmjs.org with a sha512"]),
        ((good, "1.2.3", "1.2.3", integrity, "mirror.example"), ["must come from registry.npmjs.org"]),
        ((good, "1.2.3", "1.2.3", integrity, "registry.npmjs.org", "1.2.4"), ["exe.linux-x64 must be at 1.2.3"]),
    ]
    for args, want in cases:
        found = tree(*args)
        for w in want:
            assert any(w in e for e in found), f"self-test: pnpm pin missed {w!r} for {args[:3]}: {found}"
        assert len(found) == len(want), f"self-test: unexpected pnpm pin errors for {args[:3]}: {found}"
    print("check_repo pnpm pin self-test passed")


# CLAUDE.md rules 11 and 19, "secrets never reach logs, Debug output, errors or panics": a derived `Debug` prints
# every field, so a struct or an enum variant with a named field that holds a secret (SECRET_FIELD) must write
# `Debug` by hand and redact it (zn-auth's `Token` is the pattern). Scanned: every workspace member's src/ outside
# test code (an inline `#[cfg(test)] mod`, or a file of one), over the whole file with comments and literals blanked,
# so an attribute split over lines matches and nothing quoted does. A derive that names `Debug` (a path such as
# `std::fmt::Debug` too) over such a field fails unless `file:Type` is listed in DEBUG_SECRET_ALLOWED with the
# reason the field is not a secret. A stale entry (the file or the type is gone, or no field matches any more)
# fails, when its member is in the workspace. A tuple struct has no field names, so its own name is judged
# (`MasterKey([u8; 32])`), never its field's type: `struct Holder(String)` over a secret passes, as does an enum's
# tuple variant (`Secret(String)`; measured: every such variant today wraps an error), so name such types plainly.
SECRET_FIELD = re.compile(r"password|passwd|secret|token|hash$|payload|cookie|authorization|credential"
                          r"|api_?key|private_?key|signing_?key|session_?key|bearer"
                          # Key material and what it seals, and connection strings that carry a password (review
                          # 2026-12-18b); a bare `key` stays out: it names cache, record and primary keys everywhere.
                          r"|plain|sealed|wrapped|master|(?:^|_)url$|dsn|ciphertext|seed", re.I)
DEBUG_SECRET = "a derived Debug over a field that may hold a secret: write Debug by hand and redact it"
DEBUG_SECRET_ALLOWED = {
    "crates/zn-auth/src/config.rs:AuthConfig": "hash is the Argon2 cost settings and the hash_* fields are limits, no hash value",
    "crates/zn-auth/src/limiter.rs:Bucket": "tokens is the count of a token bucket, not a credential",
    "crates/zn-server/src/tenant/lookups.rs:Bucket": "tokens is the count of a token bucket, not a credential",
    "crates/zn-auth/src/password.rs:Verdict": "rehash is a flag that a fresh hash is due, not the hash",
    "crates/zn-auth/src/schema.rs:Names": "the identifiers of the auth tables' columns, never their values",
    "crates/zn-cli/src/tenant.rs:TokenRequest": "reset_password is the consent flag, not a password",
    "crates/zn-engine/src/manifest.rs:Field": "secret is the declared flag that a field is secret, not a value",
    "crates/zn-engine/src/registry.rs:Field": "secret is the declared flag that a field is secret, not a value",
    "crates/zn-egress/src/secret.rs:SecretStats": "sealed counts sealed values that did not open, no value",
    "crates/zn-egress/src/secret.rs:SecretMeter": "sealed is the counter behind SecretStats.sealed, no value",
    "crates/zn-secret/src/error.rs:SecretError": "wrapped is the master key version a data key is wrapped under, a number",
    "crates/zn-server/src/config.rs:ObserveConfig": "metrics_token_file is the path of the token file, never its text",
    "crates/zn-egress/src/client.rs:EgressStats": "secrets is SecretStats, counts of opens and refusals, never a value",
    "crates/zn-template/src/types.rs:FieldType": "secret is the declared flag that a field is secret, not a value",
}
DERIVE_DEBUG = re.compile(r"#\s*\[\s*derive\s*\(([^)]*)\)\s*\]")
ITEM_HEAD = re.compile(r"\s*(?:#\s*\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?(struct|enum)\s+(?:r#)?(\w+)")
NAMED_FIELD = re.compile(r"(?<![:\w])(?:r#)?(\w+)\s*:(?!:)")


def debug_secret_fields(code: str) -> list[tuple[int, str, str]]:
    """(offset, type name, field name) of every field matching SECRET_FIELD in a struct or enum whose derive list
    names `Debug`, in `code` already blanked of comments and literals. A tuple struct has no field names, so its
    own name speaks for its field: `struct MasterKey([u8; 32])` is reported as field `0`."""
    found = []
    for derive in DERIVE_DEBUG.finditer(code):
        if not re.search(r"(?:^|[,:\s])Debug\s*(?:,|$)", derive.group(1)):
            continue
        head = ITEM_HEAD.match(code, derive.end())
        if head is None:
            continue
        # The body: the first `{` or `;` or `(` at angle depth 0 after the name (generics and bounds come first).
        i, angle = head.end(), 0
        while i < len(code) and not (angle == 0 and code[i] in "{;("):
            angle += (code[i] == "<") - (code[i] == ">" and code[i - 1] != "-")
            i += 1
        if i < len(code) and code[i] == "(" and head.group(1) == "struct":
            # CamelCase to snake_case keeping acronyms whole: `DSNKey` -> `dsn_key`, `DatabaseURL` -> `database_url`.
            snake = re.sub(r"(?<=[a-z0-9])(?=[A-Z])|(?<=[A-Z])(?=[A-Z][a-z])", "_", head.group(2)).lower()
            if SECRET_FIELD.search(snake):
                found.append((head.start(2), head.group(2), "0"))
            continue
        if i >= len(code) or code[i] != "{":
            continue
        end = closing(code, i)
        for field in NAMED_FIELD.finditer(code, i + 1, end):
            if SECRET_FIELD.search(field.group(1)):
                found.append((field.start(1), head.group(2), field.group(1)))
    return found


def check_debug_secrets(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    allowed = DEBUG_SECRET_ALLOWED if allowed is None else allowed
    crates, _ = rust_crates(files, cwd)
    src = under(crates, "src")
    sources = [f for f in files if f.endswith(".rs") and f.startswith(src)]
    blank = {f: blank_rust(code) for f, code in read_many(sources, cwd).items()}
    in_test_mod = test_mod_files(blank)
    errors, used = [], set()
    for f, code in blank.items():
        if in_test_mod(f):
            continue
        outside, open_at = without_test_mods(code)
        if open_at is not None:
            errors.append(f"{f}:{open_at}: a #[cfg(test)] mod whose braces never close, so the Debug gate cannot "
                          "tell where it ends; the whole file is checked")
        for at, name, field in debug_secret_fields(outside):
            key = f"{f}:{name}"
            if key in allowed:
                used.add(key)
                continue
            n = outside.count("\n", 0, at) + 1
            errors.append(f"{f}:{n}: {DEBUG_SECRET} ({name}.{field}), or list {key} in tools/check_repo.py "
                          "DEBUG_SECRET_ALLOWED with the reason")
    for key in sorted(set(allowed) - used):
        if "/".join(key.split("/")[:2]) not in crates:  # a repository without that member (the gate's own fixtures)
            continue
        errors.append(f"{key}: a stale DEBUG_SECRET_ALLOWED entry in tools/check_repo.py: the type is gone, derives "
                      "no Debug or has no such field any more; remove the entry")
    return errors


def debug_secrets_self_test() -> None:
    import tempfile

    bad = (
        "#[derive(Debug, Clone)]\npub struct A { pub id: i64, pub password_hash: String }\n"
        "#[derive(\n    Clone,\n    std::fmt::Debug,\n)]\n#[allow(dead_code)]\npub(crate) struct B<T: Ord> {\n"
        "    ok: Vec<T>,\n    pub(crate) payload: Json,\n}\n"
        "#[derive(Debug)]\nenum C { One, Two { id: u8, session_token: String } }\n"
        "#[derive(Debug)]\nstruct D { x: std::collections::HashMap<u8, u8>, r#secret: String }\n"
        "#[derive(Debug)]\nstruct Stale { api_key: String }\n"
        "fn f() {\n    #[derive(Debug)]\n    struct N { cookie: String }\n}\n"
        "#[derive(Clone, Debug)]\n/// A doc comment.\n// a plain comment\nstruct P { bearer: String }\n"
        "#[derive(Debug)]\npub struct MasterKey([u8; 32]);\n"
        "#[derive(Debug)]\nstruct Q { database_url: String, wrapped: Vec<u8> }\n"
        "#[derive(Debug)]\npub(crate) struct DSNKey(String);\n#[derive(Clone, Debug)]\nstruct DatabaseURL<T>(pub T);\n"
        "#[derive(Debug)]\nstruct APIKey(String);\n"
    )
    good = (
        "#[derive(Clone)]\nstruct A { password_hash: String }\n"
        "#[derive(Debug)]\nstruct B { id: i64, name: String, key: String }\n"
        "// #[derive(Debug)] struct C { payload: Json }\n"
        'const S: &str = "#[derive(Debug)] struct D { payload: Json }";\n'
        "#[derive(Debug)]\nstruct Tuple(String);\n"
        "#[derive(Debug)]\nstruct Counts { url_hits: u64, key: String }\n"
        "struct Manual { payload: Json }\n"
        "impl std::fmt::Debug for Manual {\n    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {\n"
        "        f.debug_struct(\"Manual\").finish_non_exhaustive()\n    }\n}\n"
        "#[derive(Debug)]\nstruct Allowed { tokens: f64 }\n"
        "#[cfg(test)]\nmod tests {\n    #[derive(Debug)]\n    struct T { payload: Json }\n}\n"
        "#[derive(DebugLike)]\nstruct E { payload: Json }\n"
        "#[cfg_attr(test, derive(Debug))]\nstruct G { payload: Json }\n"
    )
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
        (root / "crates/zn-a/src").mkdir(parents=True)
        (root / "crates/zn-a/Cargo.toml").write_text('[package]\nname = "zn-a"\n')
        (root / "crates/zn-a/src/bad.rs").write_text(bad)
        (root / "crates/zn-a/src/good.rs").write_text(good)
        (root / "crates/zn-a/src/lib.rs").write_text("mod bad;\n#[cfg(test)]\nmod tests;\n")
        (root / "crates/zn-a/src/tests.rs").write_text(bad)
        (root / "crates/zn-a/tests").mkdir()
        (root / "crates/zn-a/tests/t.rs").write_text(bad)
        git("add", "Cargo.toml", "crates", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        allowed = {"crates/zn-a/src/good.rs:Allowed": "a token bucket count, not a credential",
                   "crates/zn-a/src/bad.rs:Stale": "x"}
        found = "\n".join(check_debug_secrets(files, root, allowed))
        for expected in ("bad.rs:2: " + DEBUG_SECRET + " (A.password_hash)", "bad.rs:10: " + DEBUG_SECRET + " (B.payload)",
                         "bad.rs:13: " + DEBUG_SECRET + " (C.session_token)", "bad.rs:15: " + DEBUG_SECRET + " (D.secret)",
                         "bad.rs:20: " + DEBUG_SECRET + " (N.cookie)", "bad.rs:25: " + DEBUG_SECRET + " (P.bearer)",
                         "bad.rs:27: " + DEBUG_SECRET + " (MasterKey.0)", "bad.rs:29: " + DEBUG_SECRET + " (Q.database_url)",
                         "bad.rs:29: " + DEBUG_SECRET + " (Q.wrapped)", "bad.rs:31: " + DEBUG_SECRET + " (DSNKey.0)",
                         "bad.rs:33: " + DEBUG_SECRET + " (DatabaseURL.0)", "bad.rs:35: " + DEBUG_SECRET + " (APIKey.0)"):
            assert expected in found, f"self-test: no error mentioning {expected!r} in:\n{found}"
        for unexpected in ("good.rs", "tests.rs", "t.rs", "Stale"):
            assert unexpected not in found, f"self-test: an error mentioning {unexpected!r} in:\n{found}"
        # An entry that matches nothing any more, or whose file is gone, is stale.
        stale = "\n".join(check_debug_secrets(files, root, {"crates/zn-a/src/good.rs:B": "r", "crates/zn-a/src/x.rs:X": "r"}))
        for expected in ("good.rs:B: a stale", "x.rs:X: a stale"):
            assert expected in stale, f"self-test: no error mentioning {expected!r} in:\n{stale}"
        # A test module whose braces never close fails closed.
        (root / "crates/zn-a/src/open.rs").write_text("#[cfg(test)]\nmod t {\n#[derive(Debug)]\nstruct X { payload: u8 }\n")
        git("add", "crates", cwd=root)
        found = "\n".join(check_debug_secrets(git("ls-files", cwd=root).splitlines(), root, allowed))
        assert "open.rs:1: a #[cfg(test)] mod whose braces never close" in found, found
        assert "open.rs:4:" in found, found


GUIDE_SETTING = re.compile(r"\bZN_[A-Z0-9_]*[A-Z0-9]\b|\bZN_[A-Z0-9_]*_(?=\*)")


def unknown_settings(guide: str, commands: str) -> list[tuple[int, str]]:
    """The `ZN_*` names a guide mentions that the settings text never names, with their line (1-based). A name written
    as a prefix (`ZN_FILTER_*`) needs some name in the settings text that starts with it."""
    known = set(re.findall(r"\bZN_[A-Z0-9_]*[A-Z0-9]\b", commands))
    out = []
    for n, line in enumerate(guide.splitlines(), 1):
        for m in GUIDE_SETTING.finditer(line):
            name = m.group(0)
            ok = any(k.startswith(name) for k in known) if name.endswith("_") else name in known
            if not ok:
                out.append((n, name))
    return out


def commands_section(text: str) -> str | None:
    """The body of CLAUDE.md's `## Commands` section (up to the next `## ` heading), or None without one."""
    m = re.search(r"^## Commands[ \t]*$(.*?)(?=^## |\Z)", text, re.M | re.S)
    return m.group(1) if m else None


def settings_section(text: str) -> str | None:
    """The body of docs/structure.md's `### Server and build settings` subsection (up to the next heading of level 1
    to 3), or None without one."""
    m = re.search(r"^### Server and build settings[ \t]*$(.*?)(?=^#{1,3} |\Z)", text, re.M | re.S)
    return m.group(1) if m else None


def check_guide_settings(files: list[str], cwd: Path) -> list[str]:
    """Every setting an operator guide (`docs/guide/`, read from the index) names is one documented in the
    `### Server and build settings` subsection of docs/structure.md or in CLAUDE.md's `## Commands` section, so the
    guide cannot send an operator to a setting that was renamed or never existed."""
    guides = [f for f in files if f.startswith("docs/guide/") and f.endswith(".md")]
    if not guides:
        return []
    texts = read_many(["CLAUDE.md", "docs/structure.md", *guides], cwd)
    settings = settings_section(texts["docs/structure.md"])
    if settings is None:
        return ["docs/structure.md: no `### Server and build settings` subsection to check the settings of "
                "docs/guide/ against"]
    known = settings + "\n" + (commands_section(texts["CLAUDE.md"]) or "")
    return [f"{g}:{n}: {name} is not a setting docs/structure.md's settings or CLAUDE.md's Commands name "
            "(a renamed or missing setting)" for g in guides for n, name in unknown_settings(texts[g], known)]


def guide_settings_self_test() -> None:
    commands = "ZN_LISTEN 127.0.0.1:8080, ZN_FILTER_NODES 200,\nZN_KEY_FILE (unset: ...)\n"
    guide = ("Set `ZN_KEY_FILE` and `ZN_LISTEN`.\n"
             "The `ZN_FILTER_*` limits, ZN_FILTER_NODES.\n"
             "Not `ZN_KEY_PATH`, nor ZN_GONE_*, nor ZN_LISTEN_ADDR.\n")
    found = unknown_settings(guide, commands)
    assert found == [(3, "ZN_KEY_PATH"), (3, "ZN_GONE_"), (3, "ZN_LISTEN_ADDR")], found
    assert unknown_settings("no settings here\n", commands) == []
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "docs/guide").mkdir(parents=True)
        (root / "CLAUDE.md").write_text("# x\n## Gates\nZN_ONLY_IN_GATES\n## Commands\n```\nZN_LISTEN 1\n```\n## Working\n")
        (root / "docs/structure.md").write_text("# s\n### Other\nZN_ONLY_IN_OTHER\n### Server and build settings\n"
                                                "```\nZN_FROM_STRUCTURE 1\n```\n## 8. Next\n")
        (root / "docs/guide/ops.md").write_text("Set `ZN_LISTEN` and ZN_FROM_STRUCTURE.\nAnd ZN_ONLY_IN_GATES, "
                                                "ZN_ONLY_IN_OTHER.\n")
        (root / "docs/other.md").write_text("ZN_NOT_A_GUIDE\n")
        git("add", "CLAUDE.md", "docs", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_guide_settings(files, root)
        tail = " is not a setting docs/structure.md's settings or CLAUDE.md's Commands name (a renamed or missing setting)"
        assert found == [f"docs/guide/ops.md:2: ZN_ONLY_IN_GATES{tail}", f"docs/guide/ops.md:2: ZN_ONLY_IN_OTHER{tail}"], found
        # The index is read, not the working tree.
        (root / "docs/guide/ops.md").write_text("Set `ZN_LISTEN`.\n")
        assert check_guide_settings(files, root) == found
        # No settings subsection fails loudly; a tree without guides has nothing to check.
        (root / "docs/structure.md").write_text("# s\n")
        git("add", "docs/structure.md", cwd=root)
        found = check_guide_settings(files, root)
        assert len(found) == 1 and "no `### Server and build settings` subsection" in found[0], found
        assert check_guide_settings(["CLAUDE.md", "docs/other.md"], root) == []


# Every repository tool proves itself (review 2026-12-19, CI): every tracked file under `tools/` that is neither
# data (TOOL_DATA) nor inside a package runs its `--self-test` in a workflow step, sits in the list of
# `.githooks/pre-commit`, which runs it when the tool is staged, and reads that flag; or TOOL_TEST_REASONS says what
# tests it instead. A reason for a tool that is gone, or that a workflow or the hook self-tests after all, is stale;
# so is a self-test step or a hook entry for a tool that is not tracked. A step is one line,
# `run: [python3|node|bash|sh [-flags]] tools/x --self-test`: any other shape (a `run: |` block) reads as missing, a
# false failure, never a false pass. A step under an `if:` or with `continue-on-error` does not count (review
# 2026-12-19b): it may never run, or never fail. Not checked: which job holds the step, and what the hook loop's
# body does with each tool.
TOOL_DATA = re.compile(r"\.(?:json|md|toml|txt|ya?ml|lock|csv|b64)$")
TOOL_TEST_STEP = re.compile(r"^\s*(?:-\s+)?run:\s+(?:(?:python3|node|bash|sh)\s+(?:-\w+\s+)*)?(tools/\S+)"
                            r"\s+--self-test\s*$", re.M)
PRE_COMMIT = ".githooks/pre-commit"
PRE_COMMIT_TOOLS = re.compile(r"^for tool in ((?:[^;\n]|\\\n)*); do$", re.M)
TOOL_TEST_REASONS = {
    "tools/base_data.py": "a generator run by hand on a downloaded, hash-pinned data set; zn-build's data check "
                          "checks every file it writes on every build of modules/",
    "tools/formula_vectors.py": "a generator: check_vectors runs it and compares spec/vectors/formula.json byte for "
                                "byte, and packages/sdk/test/formula-vectors.test.ts runs every vector",
    "tools/generate_vectors.py": "a generator: check_vectors runs it and compares spec/vectors/generate.json byte "
                                 "for byte, and packages/sdk/test/generate-vectors.test.ts runs every vector",
}


def check_tool_tests(files: list[str], cwd: Path, reasons: dict[str, str] | None = None) -> list[str]:
    reasons = TOOL_TEST_REASONS if reasons is None else reasons
    # A package under tools/ (a Cargo.toml or package.json beside it) is tested by its own runner, not here.
    packages = tuple(f.rsplit("/", 1)[0] + "/" for f in files
                     if f.startswith("tools/") and f.endswith(("/Cargo.toml", "/package.json")))
    tools = {f for f in files if f.startswith("tools/") and not TOOL_DATA.search(f) and not f.startswith(packages)}
    if not tools:
        # A tree without tools (the other gates' fixtures) has nothing to check, its reasons included.
        return []
    in_ci = set()
    errors_guarded = []
    for f in files:
        if f.startswith(".github/workflows/") and f.endswith((".yml", ".yaml")):
            for t, guard in tool_test_steps(read(f, cwd) or ""):
                if guard:
                    errors_guarded.append(f"{f}: the --self-test step of {t} has `{guard}`, so it may never run or "
                                          "never fail; drop it")
                else:
                    in_ci.add(t)
    listed = PRE_COMMIT_TOOLS.search(read(PRE_COMMIT, cwd) or "") if PRE_COMMIT in files else None
    in_hook = set(listed.group(1).replace("\\\n", " ").split()) if listed else set()
    errors = errors_guarded
    for t in sorted(tools):
        if t in reasons:
            if t in in_ci or t in in_hook:
                errors.append(f"{t}: a workflow or {PRE_COMMIT} runs its --self-test; drop its TOOL_TEST_REASONS entry")
            continue
        if t not in in_ci:
            errors.append(f"{t}: no `run: ... {t} --self-test` step in a workflow and no reason in TOOL_TEST_REASONS "
                          "(every repository tool proves itself)")
        if t not in in_hook:
            errors.append(f"{t}: missing from the self-test list of {PRE_COMMIT} (`for tool in ...; do`)")
        if "--self-test" not in (read(t, cwd) or ""):
            errors.append(f"{t}: never reads --self-test, so its self-test step proves nothing")
    errors += [f"{t}: a stale TOOL_TEST_REASONS entry (not a tracked tool)" for t in sorted(set(reasons) - tools)]
    errors += [f"{t}: self-tested by a workflow or {PRE_COMMIT} but not a tracked tool"
               for t in sorted((in_ci | in_hook) - tools)]
    return errors


def tool_tests_self_test() -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        flag = "if '--self-test' in argv: test()\n"
        fixtures = {
            "tools/a.py": flag, "tools/b.sh": flag, "tools/c.py": flag, "tools/gen.py": "", "tools/hooks/d.py": "",
            "tools/e.mjs": "test()\n", "tools/run": flag, "tools/notes.txt": "", "tools/data.json": "",
            "tools/pnpm/package.json": "", "tools/pnpm/package-lock.json": "", "tools/pnpm/x.js": "",
            "tools/zn-t/Cargo.toml": "", "tools/zn-t/src/main.rs": "",
            ".github/workflows/ci.yml": "jobs:\n  a:\n    steps:\n      - run: python3 tools/a.py --self-test\n"
                                        "      - run: tools/b.sh --self-test\n      - run: python3 tools/hooks/d.py "
                                        "--self-test\n      - run: python3 tools/c.py\n"
                                        "      - run: node tools/e.mjs --self-test\n"
                                        "      - run: python3 -I tools/run --self-test\n"
                                        "      - run: |\n          python3 tools/c.py --self-test\n",
            ".github/workflows/scan.yml": "      - run: python3 tools/old.py --self-test\n"
                                          "      - if: false\n        run: python3 tools/gen.py --self-test\n"
                                          "      - name: x\n        continue-on-error: true\n"
                                          "        run: tools/run --self-test\n"
                                          "      - run: python3 tools/a.py --self-test\n        with:\n"
                                          "          if: x\n        env:\n          continue-on-error: y\n",
            PRE_COMMIT: "#!/bin/sh\nfor tool in tools/a.py tools/e.mjs tools/run \\\n            tools/gone.sh "
                        "tools/gen.py; do\n  true\ndone\n",
        }
        for name, text in fixtures.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(text)
        git("add", *fixtures, cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        reasons = {"tools/gen.py": "r", "tools/hooks/d.py": "r", "tools/removed.py": "r"}
        found = check_tool_tests(files, root, reasons)
        assert found == [
            # A guarded step counts for nothing: tools/run passes through its plain step in ci.yml.
            ".github/workflows/scan.yml: the --self-test step of tools/gen.py has `if`, so it may never run or never "
            "fail; drop it",
            ".github/workflows/scan.yml: the --self-test step of tools/run has `continue-on-error`, so it may never "
            "run or never fail; drop it",
            f"tools/b.sh: missing from the self-test list of {PRE_COMMIT} (`for tool in ...; do`)",
            # A `run: |` block reads as no step: a false failure, never a false pass.
            "tools/c.py: no `run: ... tools/c.py --self-test` step in a workflow and no reason in TOOL_TEST_REASONS "
            "(every repository tool proves itself)",
            f"tools/c.py: missing from the self-test list of {PRE_COMMIT} (`for tool in ...; do`)",
            "tools/e.mjs: never reads --self-test, so its self-test step proves nothing",
            f"tools/gen.py: a workflow or {PRE_COMMIT} runs its --self-test; drop its TOOL_TEST_REASONS entry",
            f"tools/hooks/d.py: a workflow or {PRE_COMMIT} runs its --self-test; drop its TOOL_TEST_REASONS entry",
            "tools/removed.py: a stale TOOL_TEST_REASONS entry (not a tracked tool)",
            f"tools/gone.sh: self-tested by a workflow or {PRE_COMMIT} but not a tracked tool",
            f"tools/old.py: self-tested by a workflow or {PRE_COMMIT} but not a tracked tool",
        ], "\n".join(found)
        # Without the hook every tool that self-tests is missing from it; a tree without tools has nothing to check.
        found = check_tool_tests([f for f in files if f != PRE_COMMIT], root, {"tools/c.py": "r", "tools/gen.py": "r"})
        missing = [e for e in found if "missing from the self-test list" in e]
        assert missing == [f"tools/{t}: missing from the self-test list of {PRE_COMMIT} (`for tool in ...; do`)"
                           for t in ("a.py", "b.sh", "e.mjs", "hooks/d.py", "run")], "\n".join(found)
        assert check_tool_tests(["README.md", "tools/x.json"], root, reasons) == []
        # The index is read, not the working tree: an unstaged hook edit changes nothing.
        before = check_tool_tests(files, root, reasons)
        (root / PRE_COMMIT).write_text("")
        assert check_tool_tests(files, root, reasons) == before
        git("add", PRE_COMMIT, cwd=root)
        assert any("tools/a.py: missing" in e for e in check_tool_tests(files, root, reasons))


def tool_test_steps(workflow: str) -> list[tuple[str, str | None]]:
    """Each one-line `--self-test` step of `workflow` (TOOL_TEST_STEP): its tool, and the `if:` or
    `continue-on-error` key of the same step, if it has one. A step runs from its `- ` to the next line indented as
    far or less."""
    lines = workflow.split("\n")
    found = []
    for m in TOOL_TEST_STEP.finditer(workflow):
        at = workflow.count("\n", 0, m.start())
        start = at
        while start >= 0 and not re.match(r"\s*- ", lines[start]):
            start -= 1
        if start < 0:
            found.append((m.group(1), None))
            continue
        dash = len(lines[start]) - len(lines[start].lstrip())
        end = start + 1
        while end < len(lines) and (not lines[end].strip() or len(lines[end]) - len(lines[end].lstrip()) > dash):
            end += 1
        # The step's own keys only: the first after `- `, then those indented two past the dash (not a `with:` value).
        keys = [lines[start][dash + 2:]] + [line[dash + 2:] for line in lines[start + 1:end]
                                            if len(line) - len(line.lstrip()) == dash + 2]
        guard = next((k for line in keys for k in ("if:", "continue-on-error:") if line.startswith(k)), None)
        found.append((m.group(1), guard[:-1] if guard else None))
    return found


# Status rows stay true (review 2026-12-19b, docs): a row of docs/status.md that calls a pull request in review while
# its squash commit, `... (#N)`, is in HEAD's history is stale, so the next session would act on work already merged.
# Only the main line counts (2026-12-20; found when a commit on #118's branch ended "(#118)"): a branch's own commit
# ending "(#N)" is not a merge, so the merged numbers come from the history HEAD shares with the base (every merge
# base of HEAD and --base, else origin/main, else HEAD itself). A --base that does not resolve fails.
STATUS_FILE = "docs/status.md"
STATUS_HISTORY_FILE = "docs/status-history.md"
STATUS_DETAIL_FILE = "docs/status-detail.md"
STATUS_FILES = (STATUS_FILE, STATUS_HISTORY_FILE, STATUS_DETAIL_FILE)
STATUS_IN_REVIEW = re.compile(r"\b(?:in review|under review|awaiting review|in a pull request)\b[^.;\n]{0,40}?#(\d+)"
                              r"|#(\d+)\)?,?\s+(?:in review|under review)\b", re.I)
SQUASH_SUBJECT = re.compile(r"\(#(\d+)\)$", re.M)


def check_status_rows(files: list[str], cwd: Path, base: str | None = None) -> list[str]:
    scanned = [f for f in STATUS_FILES if f in files]
    if not scanned:
        return []
    line = status_line(cwd, base)
    if line is None:
        return [f"{STATUS_FILE}: --base {base} has no history in common with HEAD, so merged numbers cannot be read"]
    merged = set(SQUASH_SUBJECT.findall(git("log", "--format=%s", *line, cwd=cwd)))
    errors = []
    for name in scanned:
        for n, line in enumerate((read(name, cwd) or "").splitlines(), 1):
            for m in STATUS_IN_REVIEW.finditer(line):
                number = m.group(1) or m.group(2)
                if number in merged:
                    errors.append(f"{name}:{n}: calls #{number} in review, but it is merged; say merged (#{number})")
    return errors


def status_rows_self_test() -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        commit = ("-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q",
                  "--allow-empty", "-m")
        git(*commit, "feat: one (#7)", cwd=root)
        git(*commit, "feat: (#8) not at the end", cwd=root)
        (root / "docs").mkdir()
        (root / STATUS_FILE).write_text(
            "- Holds: branch `x`, in review (#7): listed once.\n"
            "- Locks: #7, in review.\n"
            "- Other: in review (#8); in a pull request (#9).\n"
            "- Done: merged (#7).\n"
            "- Under review (#7); awaiting review #7, and in a pull request (#7) beside #9 in review.\n")
        git("add", STATUS_FILE, cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_status_rows(files, root)
        assert found == [f"{STATUS_FILE}:1: calls #7 in review, but it is merged; say merged (#7)",
                         f"{STATUS_FILE}:2: calls #7 in review, but it is merged; say merged (#7)"] + [
            f"{STATUS_FILE}:5: calls #7 in review, but it is merged; say merged (#7)"] * 3, found
        # The index is read, not the working tree.
        (root / STATUS_FILE).write_text("")
        assert check_status_rows(files, root) == found
        # The history and detail files are scanned the same way, under their own names.
        for other in (STATUS_HISTORY_FILE, STATUS_DETAIL_FILE):
            (root / other).write_text("- Old: in review (#7).\n")
            git("add", other, cwd=root)
            both = check_status_rows(git("ls-files", cwd=root).splitlines(), root)
            assert both == found + [f"{other}:1: calls #7 in review, but it is merged; say merged (#7)"], both
            git("rm", "-q", "-f", "--cached", other, cwd=root)
            (root / other).unlink()
        assert check_status_rows([], root) == []
        # A branch's own "(#9)" commit is not a merge, nor is #10 merged on the main line after the branch left it;
        # #7, on the line the branch shares, still is.
        git("rm", "-q", "-f", "--cached", STATUS_FILE, cwd=root)
        git("checkout", "-q", "-b", "side", cwd=root)
        git(*commit, "wip: ends like a squash (#9)", cwd=root)
        git("checkout", "-q", "-", cwd=root)
        git(*commit, "feat: later (#10)", cwd=root)
        git("update-ref", "refs/remotes/origin/main", "HEAD", cwd=root)
        git("checkout", "-q", "side", cwd=root)
        (root / STATUS_FILE).write_text("- A: in review (#9).\n- B: in review (#10).\n- C: in review (#7).\n")
        git("add", STATUS_FILE, cwd=root)
        side = [f"{STATUS_FILE}:3: calls #7 in review, but it is merged; say merged (#7)"]
        assert check_status_rows(files, root) == side, check_status_rows(files, root)
        assert check_status_rows(files, root, "origin/main") == side
        # Without a base ref, HEAD's own history is all there is; a --base that does not resolve fails.
        git("update-ref", "-d", "refs/remotes/origin/main", cwd=root)
        assert len(check_status_rows(files, root)) == 2, check_status_rows(files, root)
        gone = check_status_rows(files, root, "origin/gone")
        assert gone == [f"{STATUS_FILE}: --base origin/gone has no history in common with HEAD, so merged numbers "
                        "cannot be read"], gone
        # A criss-cross history has two merge bases: the numbers behind both count (#21 only behind the second).
        git("rm", "-q", "-f", "--cached", STATUS_FILE, cwd=root)
        git("checkout", "-q", "-b", "x", cwd=root)
        git(*commit, "feat: x side (#20)", cwd=root)
        git("checkout", "-q", "-b", "y", "HEAD~1", cwd=root)
        git(*commit, "feat: y side (#21)", cwd=root)
        merge = ("-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com", "merge", "-q",
                 "--no-edit", "--no-ff")
        git(*merge, "x~0", cwd=root)
        git("checkout", "-q", "x", cwd=root)
        git(*merge, "y~1", cwd=root)
        git("update-ref", "refs/remotes/origin/main", "y", cwd=root)
        assert len(git("merge-base", "--all", "HEAD", "origin/main", cwd=root).split()) == 2
        (root / STATUS_FILE).write_text("- D: in review (#20).\n- E: in review (#21).\n")
        git("add", STATUS_FILE, cwd=root)
        crossed = check_status_rows(files, root)
        assert crossed == [f"{STATUS_FILE}:{n}: calls #{pr} in review, but it is merged; say merged (#{pr})"
                           for n, pr in ((1, 20), (2, 21))], crossed


def status_line(cwd: Path, base: str | None) -> list[str] | None:
    """Every commit where HEAD's history meets the base's (a criss-cross history has several): --base, which must
    resolve (None when it does not), else origin/main, else HEAD itself when origin/main does not resolve."""
    try:
        return git("merge-base", "--all", "HEAD", base or "origin/main", cwd=cwd).split()
    except subprocess.CalledProcessError:
        return None if base else ["HEAD"]


# Decisions 7.6 "As built, P1 fixes" (rights1): `zn_secret::Keys::checked` stores the master key's check value
# when none is stored, so only the server's start may call it. A `zn` command or another crate calling it would
# fix whatever key file it ran with as the deployment's, and the real server would then refuse every secret use
# (`ZN-G846`); the commands verify only (`Keys::start_verified`). In every member's src/, outside an inline
# `#[cfg(test)] mod` or a file of one, `Keys::checked` (through `Keys` or any alias of it, a qualified path or
# `<Keys as ..>::`) may appear only in a file of KEY_CHECK_ALLOWED. Tests (tests/ of a member) store it freely.
KEY_CHECK = "only the server's start stores the key check (Keys::checked); verify with Keys::start_verified"
KEY_CHECK_ALLOWED = {"crates/zn-server/src/lib.rs": "the server's start, after Keys::load"}


def check_key_check_store(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    allowed = KEY_CHECK_ALLOWED if allowed is None else allowed
    crates, _ = rust_crates(files, cwd)
    src = under(crates, "src")
    sources = [f for f in files if f.endswith(".rs") and f.startswith(src)]
    blank = {f: blank_rust(code) for f, code in read_many(sources, cwd).items()}
    names = alias_names(blank, {"Keys": "Keys"})
    patterns = []
    for name in names:
        n = re.escape(name)
        patterns.append((name, re.compile(
            rf"\b(?:r#)?{n}\s*::\s*(?:r#)?checked\b"
            rf"|<\s*(?:::\s*)?(?:(?:r#)?\w+\s*::\s*)*(?:r#)?{n}\b"
            rf"(?:\s+as\s+[\w:\s<>,]*?)?\s*>\s*::\s*(?:r#)?checked\b")))
    in_test_mod = test_mod_files(blank)
    errors, used = [], set()
    for f, code in blank.items():
        if in_test_mod(f):
            continue
        outside, open_at = without_test_mods(code)
        if open_at is not None:
            errors.append(f"{f}:{open_at}: a #[cfg(test)] mod whose braces never close, so the key check gate cannot "
                          "tell where it ends; the whole file is checked")
        found = sorted((m for name, p in patterns if name in outside for m in p.finditer(outside)),
                       key=lambda m: m.start())
        if found:
            used.add(f)
        if f in allowed:
            continue
        for m in found:
            n = outside.count("\n", 0, m.start()) + 1
            errors.append(f"{f}:{n}: {KEY_CHECK} ({' '.join(m.group(0).split())})")
    for f in sorted(set(allowed) - used):
        if "/".join(f.split("/")[:2]) not in crates:  # a repository without that member (the gate's own fixtures)
            continue
        errors.append(f"{f}: a stale KEY_CHECK_ALLOWED entry in tools/check_repo.py: the file is gone or no longer "
                      "calls Keys::checked; remove the entry")
    return errors


def key_check_store_self_test() -> None:
    import tempfile

    bad = ("use zn_secret::Keys;\nfn a() { Keys::checked(k, c); }\n"
           "fn b() { zn_secret::Keys :: checked(k, c); }\n"
           "fn c() { <zn_secret::Keys>::checked(k, c); }\n"
           "use zn_secret::Keys as K;\nfn d() { K::r#checked(k, c); }\n"
           "type S = zn_secret::Keys;\nfn e() { let f = S::checked; }\n")
    good = ("// Keys::checked in a comment\nconst T: &str = \"Keys::checked\";\n"
            "fn a() { Keys::start_verified(k, c); Keys::check(k, c); Keys::checked_twice(); OtherKeys::checked(); }\n"
            "#[cfg(test)]\nmod tests {\n    fn t() { Keys::checked(k, c); }\n}\n")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
        for member in ("zn-a", "zn-server"):
            (root / f"crates/{member}/src").mkdir(parents=True)
            (root / f"crates/{member}/Cargo.toml").write_text(f'[package]\nname = "{member}"\n')
        (root / "crates/zn-a/src/bad.rs").write_text(bad)
        (root / "crates/zn-a/src/good.rs").write_text(good)
        (root / "crates/zn-a/src/lib.rs").write_text("mod bad;\nmod good;\n#[cfg(test)]\nmod tests;\n")
        (root / "crates/zn-a/src/tests.rs").write_text(bad)
        (root / "crates/zn-a/tests").mkdir()
        (root / "crates/zn-a/tests/t.rs").write_text(bad)
        (root / "crates/zn-server/src/lib.rs").write_text("fn start() { zn_secret::Keys::checked(key, control); }\n")
        git("add", "Cargo.toml", "crates", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_key_check_store(files, root)
        lines = sorted(int(e.split(":")[1]) for e in found if e.startswith("crates/zn-a/src/bad.rs:"))
        assert lines == [2, 3, 4, 6, 8], f"self-test: the key check gate found {found}"
        assert len(found) == 5, f"self-test: the key check gate found {found}"
        # The allowed file is the only place, and an entry that no longer matches is stale.
        stale = check_key_check_store(files, root, {"crates/zn-a/src/good.rs": "r"})
        assert any("crates/zn-server/src/lib.rs:1: " + KEY_CHECK in e for e in stale), stale
        assert any(e.startswith("crates/zn-a/src/good.rs: a stale KEY_CHECK_ALLOWED") for e in stale), stale
        # A test module whose braces never close fails closed.
        (root / "crates/zn-a/src/open.rs").write_text("#[cfg(test)]\nmod t {\nfn f() { Keys::checked(k, c); }\n")
        git("add", "crates", cwd=root)
        found = "\n".join(check_key_check_store(git("ls-files", cwd=root).splitlines(), root))
        assert "open.rs:1: a #[cfg(test)] mod whose braces never close" in found, found
        assert "open.rs:3: " + KEY_CHECK in found, found



# Error codes registered but raised nowhere (review 2026-12-21, cr5-ci): a code row in docs/error-codes.md's tables
# names a condition the code can produce, so its code must appear in a source outside markdown (crates/,
# packages/, modules/, spec/, tools/, read from the index; this file aside, since its allowlist names codes).
# Only code counts (rev144 of #150): an occurrence in a comment (`//`, `///`, `/* */` in Rust, TypeScript and
# JavaScript, `#` in Python and shell, a Python docstring) or in test code (a member's tests/, benches/ and
# examples/, an inline `#[cfg(test)] mod` or a file of one, as check_sql_text scopes it; a test/ or tests/
# folder and a *.test.ts file elsewhere) is not a raise. A row that says it is reserved or not emitted yet is
# exempt, and so is a code in UNRAISED_ALLOWED with its reason; an entry there that is raised, exempt anyway or not
# a row is stale. A missing docs/error-codes.md fails, so the gate never passes on nothing.
UNRAISED_DIRS = ("crates/", "packages/", "modules/", "spec/", "tools/")
UNRAISED_ROW = re.compile(r"^\|\s*`(ZN-[A-Z]\d{3})`\s*\|(.*)$", re.M)
UNRAISED_EXEMPT = re.compile(r"\breserved\b|\bnot emitted yet\b", re.I)
UNRAISED_ALLOWED: dict[str, str] = {}


def check_unraised_codes(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    allowed = UNRAISED_ALLOWED if allowed is None else allowed
    doc_name = "docs/error-codes.md"
    doc = read(doc_name, cwd) if doc_name in files else None
    if doc is None:
        return [f"{doc_name}: not in the index, so no code row can be checked against the sources"]
    raised = raised_codes(files, cwd)
    errors, rows = [], {}
    for m in UNRAISED_ROW.finditer(doc):
        code, rest = m.group(1), m.group(2)
        line = doc.count("\n", 0, m.start()) + 1
        exempt = bool(UNRAISED_EXEMPT.search(rest))
        rows[code] = exempt or code in raised
        if code in raised or exempt or code in allowed:
            continue
        errors.append(f"{doc_name}:{line}: {code} is raised nowhere outside markdown ({', '.join(UNRAISED_DIRS)}): "
                      "raise it, say in its row that it is reserved or not emitted yet, or list it in "
                      "UNRAISED_ALLOWED in tools/check_repo.py with a reason")
    for code in sorted(allowed):
        if code not in rows or rows[code]:
            errors.append(f"{code}: a stale UNRAISED_ALLOWED entry in tools/check_repo.py: the code is raised, its "
                          "row says reserved or not emitted yet, or it has no row; remove the entry")
    return errors


def raised_codes(files: list[str], cwd: Path) -> set[str]:
    """Every code named by code outside comments and tests in UNRAISED_DIRS (see check_unraised_codes)."""
    sources = [f for f in files if f.startswith(UNRAISED_DIRS) and not f.endswith(".md")
               and f != "tools/check_repo.py"]
    crates, _ = rust_crates(files, cwd)
    texts = read_many(sources, cwd)
    rust_tests = under(crates, *SQL_TEST_DIRS)
    masked_rust = {f: rust_literals(code) for f, code in texts.items() if f.endswith(".rs")}
    in_test_mod = test_mod_files({f: masked for f, (masked, _) in masked_rust.items()})
    raised = set()
    for f, code in texts.items():
        parts = f.split("/")
        if not may_hold(CODE, code):
            continue
        if f.startswith(rust_tests) or "test" in parts[:-1] or "tests" in parts[:-1] or f.endswith(".test.ts"):
            continue
        if f.endswith(".rs"):
            if in_test_mod(f):
                continue
            masked, literals = masked_rust[f]
            outside, open_at = without_test_mods(masked)
            kept = [body for at, body in literals if open_at is not None or outside[at] == '"']
            raised |= codes_in(outside) | {c for body in kept if may_hold(CODE, body) for c in CODE.findall(body)}
        elif f.endswith((".ts", ".js", ".mjs", ".vue")):
            raised |= set(CODE.findall(without_c_comments(code)))
        elif f.endswith(".py"):
            raised |= set(CODE.findall(without_py_comments(code)))
        elif f.endswith(".sh"):
            raised |= set(CODE.findall(without_sh_comments(code)))
        else:
            raised |= set(CODE.findall(code))
    return raised


@functools.lru_cache(maxsize=4096)
def without_c_comments(code: str) -> str:
    """TypeScript or JavaScript with `//` and `/* */` comments (and HTML comments of a .vue file) removed and
    strings kept: quotes and template literals are skipped over, so a `//` inside one is text. A removed comment
    keeps its newlines, so line numbers stay true."""
    code = re.sub(r"<!--.*?-->", lambda m: "\n" * m.group(0).count("\n") or " ", code, flags=re.S)
    return C_TOKEN.sub(lambda m: m.group(0) if m.group(0)[0] != "/" else "" if m.group(0)[1] == "/"
                       else "\n" * m.group(0).count("\n") or " ", code)


def without_py_comments(code: str) -> str:
    """Python with its comments and docstrings (a string that is a statement of its own) removed."""
    import io
    import tokenize

    try:
        tokens = list(tokenize.generate_tokens(io.StringIO(code).readline))
    except (tokenize.TokenError, SyntaxError):
        return code
    kept, statement_start = [], True
    skip = {tokenize.NEWLINE, tokenize.NL, tokenize.INDENT, tokenize.DEDENT}
    for k, tok in enumerate(tokens):
        if tok.type == tokenize.COMMENT:
            continue
        if tok.type == tokenize.STRING and statement_start:
            following = next((t for t in tokens[k + 1:] if t.type not in {tokenize.NL, tokenize.COMMENT}), None)
            if following is None or following.type in {tokenize.NEWLINE, tokenize.ENDMARKER}:
                continue
        if tok.type not in skip:
            kept.append(tok.string)
        statement_start = tok.type in {tokenize.NEWLINE, tokenize.INDENT, tokenize.DEDENT} or (
            statement_start and tok.type in {tokenize.NL, tokenize.COMMENT})
    return " ".join(kept)


def without_sh_comments(code: str) -> str:
    """Shell with `#` comments removed: a `#` at a line's start or after a blank, outside quotes."""
    out = []
    for line in code.splitlines():
        quote, cut = None, len(line)
        for i, c in enumerate(line):
            if quote:
                quote = None if c == quote else quote
            elif c in "'\"":
                quote = c
            elif c == "#" and (i == 0 or line[i - 1].isspace()):
                cut = i
                break
        out.append(line[:cut])
    return "\n".join(out)


def unraised_codes_self_test() -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "docs").mkdir()
        (root / "docs/error-codes.md").write_text(
            "| Code | Meaning |\n|---|---|\n"
            "| `ZN-A101` | raised in a crate |\n"
            "| `ZN-A102` | Reserved: lands later |\n"
            "| `ZN-A103` | a condition (not emitted yet) |\n"
            "| `ZN-A104` | raised nowhere |\n"
            "| `ZN-A105` | named only in markdown |\n"
            "| `ZN-A106` | allowed with a reason |\n"
            "| `ZN-A107` | raised only on disk, not in the index |\n"
            "| `ZN-A108` | raised in a tool |\n"
            "Prose naming `ZN-A109` is not a row.\n")
        (root / "crates/zn-a/src").mkdir(parents=True)
        (root / "crates/zn-a/src/lib.rs").write_text("const A: &str = \"ZN-A101\";\n")
        (root / "crates/zn-a/README.md").write_text("ZN-A105\n")
        (root / "tools").mkdir()
        (root / "tools/x.py").write_text("CODE = 'ZN-A108'\n")
        (root / "tools/check_repo.py").write_text("ALLOWED = {'ZN-A104': 'r'}\n")
        git("add", "docs", "crates", "tools", cwd=root)
        # Comments and tests are not raises: each of these codes is named only there, and each fails.
        (root / "docs/error-codes.md").write_text((root / "docs/error-codes.md").read_text() + "".join(
            f"| `ZN-B{n}` | named only in a comment or a test, or raised (B113, B114) |\n" for n in range(101, 115)))
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
        (root / "crates/zn-a/Cargo.toml").write_text('[package]\nname = "zn-a"\n')
        (root / "crates/zn-a/src/c.rs").write_text(
            "// ZN-B101\n/// ZN-B102\n/* ZN-B103 /* nested */ */\nconst S: &str = \"ZN-A101 // not a comment\";\n"
            "#[cfg(test)]\nmod tests {\n    const T: &str = \"ZN-B104\";\n}\n")
        (root / "crates/zn-a/tests").mkdir()
        (root / "crates/zn-a/tests/t.rs").write_text("const T: &str = \"ZN-B105\";\n")
        (root / "crates/zn-a/src/lib.rs").write_text(
            "const A: &str = \"ZN-A101\";\nmod c;\n#[cfg(test)]\nmod unit;\n")
        (root / "crates/zn-a/src/unit.rs").write_text("const U: &str = \"ZN-B106\";\n")
        (root / "packages/p/src").mkdir(parents=True)
        (root / "packages/p/src/a.ts").write_text(
            "// ZN-B107\n/* ZN-B108 */\nconst url = 'https://x//y';\nconst c = `ZN-A102 ${'//'}`;\nconst d = 'ZN-B113';\n")
        (root / "packages/p/test").mkdir()
        (root / "packages/p/test/a.ts").write_text("const c = 'ZN-B109';\n")
        (root / "packages/p/src/b.test.ts").write_text("const c = 'ZN-B110';\n")
        (root / "tools/y.py").write_text('"""ZN-B111 in a docstring."""\nX = "#"  # ZN-B112\nY = "ZN-B114 # kept"\n')
        git("add", "Cargo.toml", "crates", "packages", "tools", "docs", cwd=root)
        (root / "crates/zn-a/src/disk.rs").write_text("// ZN-A107\n")
        files = git("ls-files", cwd=root).splitlines()
        found = check_unraised_codes(files, root, {"ZN-A106": "a reason"})
        lines = [e.split(":")[1] for e in found]
        assert lines == ["6", "7", "9"] + [str(n) for n in range(12, 24)], found
        assert all("is raised nowhere outside markdown" in e for e in found), found
        # A stale entry: one raised, one whose row is exempt, one with no row.
        stale = check_unraised_codes(files, root, {"ZN-A101": "r", "ZN-A102": "r", "ZN-A109": "r", "ZN-A106": "r"})
        assert [e.split(":")[0] for e in stale if "stale UNRAISED_ALLOWED" in e] == ["ZN-A101", "ZN-A102",
                                                                                     "ZN-A109"], stale
        # Only the listed files count as sources: without them the crate's code is raised nowhere either.
        assert any("ZN-A101 is raised nowhere" in e for e in check_unraised_codes(["docs/error-codes.md"], root, {}))
        # A missing docs/error-codes.md fails instead of passing on nothing.
        git("rm", "-q", "--cached", "docs/error-codes.md", cwd=root)
        gone = check_unraised_codes(git("ls-files", cwd=root).splitlines(), root, {})
        assert gone == ["docs/error-codes.md: not in the index, so no code row can be checked against the sources"], gone


# Status rows name their pull request (review 2026-12-21, cr5-ci): a numbered item of docs/status-detail.md or
# docs/status-history.md (its first line `N. ` and the indented lines under it) that says "merged", "done" or
# "landed" must name a pull request `#N` somewhere on its lines, or say "no PR". Whole words only, so "undone"
# passes. Since 2026-12-22 the work items live in GitHub Issues and their detail in those two files; the numbered
# list left in docs/status.md is the autopilot rules, so it is not scanned.
STATUS_NUMBERED = (STATUS_DETAIL_FILE, STATUS_HISTORY_FILE)
STATUS_ITEM = re.compile(r"^(\d+)\.\s")
STATUS_DONE_WORD = re.compile(r"\b(merged|done|landed)\b", re.I)
STATUS_PR = re.compile(r"#\d+")
STATUS_NO_PR = re.compile(r"\bno PR\b", re.I)


def check_status_numbers(files: list[str], cwd: Path) -> list[str]:
    errors = []
    for name in STATUS_NUMBERED:
        if name not in files:
            continue
        items: list[tuple[int, str, list[str]]] = []
        for n, line in enumerate((read(name, cwd) or "").splitlines(), 1):
            m = STATUS_ITEM.match(line)
            if m:
                items.append((n, m.group(1), [line]))
            elif items and line[:1].isspace() and line.strip() and items[-1][0] + len(items[-1][2]) == n:
                items[-1][2].append(line)
        for n, number, lines in items:
            text = "\n".join(lines)
            word = STATUS_DONE_WORD.search(text)
            if word and not STATUS_PR.search(text) and not STATUS_NO_PR.search(text):
                errors.append(f"{name}:{n}: item {number} says {word.group(1)!r} but names no pull request on its "
                              "lines; add (#N), or say no PR")
    return errors


def status_numbers_self_test() -> None:
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "docs").mkdir()
        (root / STATUS_DETAIL_FILE).write_text(
            "# Status detail\n\n"
            "1. **A**: merged. Open: more.\n"
            "2. **B**: design merged\n   on the next line (#12).\n"
            "3. **C**: the undo is undone, nothing merged yet? no: Done.\n"
            "4. **D**: done on its branch, no PR yet.\n"
            "5. **E**: open, nothing landed.\n   (detail: Next 5)\n"
            "6. **F**: open only.\n\n"
            "A line that is not an item: merged.\n"
            "7. **G**: done (#3).\n"
            "   continued.\n"
            "\n   an indented line after a blank is not the item's (#9)\n"
            "8. **H**: Landed.\n")
        git("add", STATUS_DETAIL_FILE, cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_status_numbers(files, root)
        assert [e.split(":")[1] for e in found] == ["3", "6", "8", "17"], found
        assert all(e.startswith(STATUS_DETAIL_FILE + ":") for e in found), found
        # The history file is scanned the same way, under its own name.
        (root / STATUS_HISTORY_FILE).write_text("1. **Z**: merged.\n")
        git("add", STATUS_HISTORY_FILE, cwd=root)
        both = check_status_numbers(git("ls-files", cwd=root).splitlines(), root)
        assert both == found + [f"{STATUS_HISTORY_FILE}:1: item 1 says 'merged' but names no pull request on its "
                                "lines; add (#N), or say no PR"], both
        git("rm", "-q", "-f", "--cached", STATUS_HISTORY_FILE, cwd=root)
        # docs/status.md holds only the numbered autopilot rules now, so it is not scanned.
        (root / STATUS_FILE).write_text("1. **R**: merged.\n")
        git("add", STATUS_FILE, cwd=root)
        assert check_status_numbers([STATUS_FILE], root) == []
        git("rm", "-q", "-f", "--cached", STATUS_FILE, cwd=root)
        # The undone-only item passes; whole words only.
        (root / STATUS_DETAIL_FILE).write_text("1. **A**: undone and redone, abandoned.\n")
        assert check_status_numbers(files, root) == found, "the index is read, not the working tree"
        git("add", STATUS_DETAIL_FILE, cwd=root)
        assert check_status_numbers(files, root) == []
        assert check_status_numbers([], root) == []


# ── Review gates: build scripts, rule 5 and rule 2 | issue #339 ──

# Build scripts (docs/decisions.md section 10 "No scripts, no network"; issue #339). deny.toml's [bans.build]
# allow-build-scripts lists every crate whose build script may run, and cargo-deny fails one that is not listed
# (CI only: it reads the resolved graph). This scan covers what it can read from the index: a workspace member with
# a build script (a build.rs beside its Cargo.toml that `build = false` does not turn off, or a `build` path or
# `build = true` in [package]) is in BUILD_SCRIPT_ALLOWED with its reason and in deny.toml's list; every name in
# deny.toml's list is a package of Cargo.lock, so a dropped crate leaves no stale entry; and a stale or reasonless
# BUILD_SCRIPT_ALLOWED entry fails. A deny.toml or Cargo.lock that is missing or does not parse, a deny.toml
# without the list, or a repository with no crate at all fails too: the gate never passes on nothing.
BUILD_SCRIPT_ALLOWED: dict[str, str] = {}
DENY_FILE = "deny.toml"
BUILD_SCRIPT = ("has a build script: list it in tools/check_repo.py BUILD_SCRIPT_ALLOWED with the reason and in "
                "deny.toml's [bans.build] allow-build-scripts (docs/decisions.md section 10 \"No scripts, no network\")")


def parsed_toml(path: str, cwd: Path, gate: str, errors: list[str]) -> dict | None:
    """The index's `path` as TOML, or None with an error saying the gate cannot run."""
    text = read(path, cwd)
    if text is None:
        errors.append(f"{path}: missing from the index, so the {gate} gate cannot run")
        return None
    try:
        return tomllib.loads(text)
    except tomllib.TOMLDecodeError as e:
        errors.append(f"{path}: does not parse as TOML ({e}), so the {gate} gate cannot run")
        return None


def check_build_scripts(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    allowed = BUILD_SCRIPT_ALLOWED if allowed is None else allowed
    crates, _ = rust_crates(files, cwd)  # a member without a Cargo.toml is reported by check_unsafe
    errors: list[str] = []
    if not crates:
        errors.append("no workspace crate found, so the build script gate cannot run")
    listed: set[str] | None = None
    deny = parsed_toml(DENY_FILE, cwd, "build script", errors)
    if deny is not None:
        entries = deny.get("bans", {}).get("build", {}).get("allow-build-scripts")
        if not isinstance(entries, list):
            errors.append(f"{DENY_FILE}: no [bans.build] allow-build-scripts list: without it cargo-deny lets every "
                          "crate run a build script")
        else:
            listed = set()
            for entry in entries:
                name = entry.get("name") if isinstance(entry, dict) else entry if isinstance(entry, str) else None
                if not isinstance(name, str) or not name.split("@")[0]:
                    errors.append(f"{DENY_FILE}: an allow-build-scripts entry without a crate name: {entry!r}")
                else:
                    listed.add(name.split("@")[0])
    lock = parsed_toml("Cargo.lock", cwd, "build script", errors)
    if lock is not None and listed is not None:
        packages = {p.get("name") for p in lock.get("package", []) if isinstance(p, dict)}
        for name in sorted(listed - packages):
            errors.append(f"{DENY_FILE}: allow-build-scripts names {name}, which is not in Cargo.lock: remove the "
                          "stale entry")
    with_script = set()
    for d in sorted(crates):
        manifest = parsed_toml(f"{d}/Cargo.toml", cwd, "build script", errors)
        if manifest is None:
            continue
        package = manifest.get("package", {})
        name = package.get("name") if isinstance(package.get("name"), str) else d.rsplit("/", 1)[-1]
        build = package.get("build")
        if build is False or not (isinstance(build, str) or build is True or f"{d}/build.rs" in files):
            continue
        with_script.add(name)
        if name not in allowed:
            errors.append(f"{d}/Cargo.toml: {name} {BUILD_SCRIPT}")
        elif listed is not None and name not in listed:
            errors.append(f"{d}/Cargo.toml: {name} is in BUILD_SCRIPT_ALLOWED but not in {DENY_FILE}'s "
                          "allow-build-scripts, so cargo-deny refuses it")
    for name, reason in sorted(allowed.items()):
        if name not in with_script:
            errors.append(f"{name}: a stale BUILD_SCRIPT_ALLOWED entry in tools/check_repo.py: no workspace crate of "
                          "that name has a build script; remove the entry")
        elif not reason.strip():
            errors.append(f"{name}: a BUILD_SCRIPT_ALLOWED entry in tools/check_repo.py without its reason")
    return errors


def build_scripts_self_test() -> None:
    deny = ('[bans]\nmultiple-versions = "warn"\n\n[bans.build]\n'
            'allow-build-scripts = [{ name = "libc" }, "ring@0.17.14", { name = "zn-b" }]\n')
    lock = 'version = 4\n\n[[package]]\nname = "libc"\n\n[[package]]\nname = "ring"\n\n[[package]]\nname = "zn-b"\n'
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
        (root / DENY_FILE).write_text(deny)
        (root / "Cargo.lock").write_text(lock)
        manifests = {"zn-a": "", "zn-b": "", "zn-c": 'build = "gen/main.rs"\n', "zn-d": "build = false\n",
                     "zn-e": "build = true\n"}
        for member, extra in manifests.items():
            (root / f"crates/{member}/src").mkdir(parents=True)
            (root / f"crates/{member}/Cargo.toml").write_text(f'[package]\nname = "{member}"\n{extra}')
        (root / "crates/zn-b/build.rs").write_text("fn main() {}\n")
        (root / "crates/zn-d/build.rs").write_text("fn main() {}\n")  # turned off by build = false
        git("add", ".", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_build_scripts(files, root, {"zn-b": "a reason"})
        assert sorted(found) == sorted([f"crates/zn-c/Cargo.toml: zn-c {BUILD_SCRIPT}",
                                        f"crates/zn-e/Cargo.toml: zn-e {BUILD_SCRIPT}"]), found
        # Allowed here but not in deny.toml, a stale entry, an entry without its reason.
        found = check_build_scripts(files, root, {"zn-b": " ", "zn-c": "r", "zn-e": "r", "zn-gone": "r"})
        assert any(e.startswith("crates/zn-c/Cargo.toml: zn-c is in BUILD_SCRIPT_ALLOWED but not in") for e in found)
        assert any(e.startswith("zn-gone: a stale BUILD_SCRIPT_ALLOWED entry") for e in found), found
        assert any(e.startswith("zn-b: a BUILD_SCRIPT_ALLOWED entry in tools/check_repo.py without") for e in found)
        assert len(found) == 4, found
        # A deny.toml entry no longer in Cargo.lock is stale.
        (root / "Cargo.lock").write_text(lock.replace('name = "ring"', 'name = "other"'))
        git("add", "Cargo.lock", cwd=root)
        found = check_build_scripts(files, root, {"zn-b": "r", "zn-c": "r", "zn-e": "r"})
        assert any(e.startswith(f"{DENY_FILE}: allow-build-scripts names ring, which is not") for e in found), found
        # Fails closed: no list, a broken deny.toml, a missing Cargo.lock, no crate at all.
        (root / DENY_FILE).write_text('[bans]\nmultiple-versions = "warn"\n')
        git("add", DENY_FILE, cwd=root)
        found = check_build_scripts(files, root, {"zn-b": "r", "zn-c": "r", "zn-e": "r"})
        assert found and found[0].startswith(f"{DENY_FILE}: no [bans.build] allow-build-scripts list"), found
        (root / DENY_FILE).write_text("[bans\n")
        git("add", DENY_FILE, cwd=root)
        git("rm", "-q", "--cached", "Cargo.lock", cwd=root)
        found = check_build_scripts(files, root, {"zn-b": "r", "zn-c": "r", "zn-e": "r"})
        assert any(e.startswith(f"{DENY_FILE}: does not parse as TOML") for e in found), found
        assert any(e.startswith("Cargo.lock: missing from the index") for e in found), found
        assert any("no workspace crate found" in e for e in check_build_scripts([], root, {})), "no crate must fail"


# CLAUDE.md rule 5: the framework never imports a module, not even base. No framework source reads, includes or
# depends on anything in modules/: no string literal of a member's Rust code holds a path into the modules folder
# (`modules/x`, `../../modules/x`, `{root}/modules/x`, and any `../` run before it wherever it starts, such as
# `/../../modules/x` after `env!("CARGO_MANIFEST_DIR")` or `x/../modules/y`; never `node_modules/x` or `a/modules/x`), which covers
# include_str!, include_bytes!, include!, #[path] and a path built at run time; comments are blanked, and test code
# (a member's tests/, benches/ and examples/, an inline `#[cfg(test)] mod` or a file of one) is left out, since the
# framework's tests check the shipped modules. No `path` or `build` value of a member's Cargo.toml goes into
# modules/, and no dependency is named after a module. No code of packages/sdk/src (comments removed) holds a path
# into modules/ or imports, re-exports or requires a specifier that resolves into it or names a module's package,
# and packages/sdk/package.json depends on no module. A module is a folder of modules/ with a module.ts; its
# package names are the folder name, `@znova/<folder>` and a package.json `name` in it. Finding no module fails.
MODULE_PATH = re.compile(r"(?:\.\./)+modules/[\w.\-]|(?:(?<![\w.\-@/$])|(?<=\}/))(?:\.\.?/)*modules/[\w.\-]")
MODULE_SPECIFIER = re.compile(r"(?:\bfrom\s*|\bimport\s*\(\s*|\brequire\s*\(\s*|\bimport\s+)([\"'`])([^\"'`\n]+)\1")
SDK_SRC = "packages/sdk/src/"
SDK_CODE = (".ts", ".mts", ".cts", ".js", ".mjs", ".cjs", ".vue")
MODULE_IMPORT = "the framework never imports a module (CLAUDE.md rule 5)"


def module_names(files: list[str], cwd: Path) -> tuple[set[str], set[str]]:
    """The module folders of modules/ (each with a module.ts) and every package name a module goes by."""
    folders = {f.split("/")[1] for f in files if re.fullmatch(r"modules/[^/]+/module\.ts", f)}
    packages = set(folders) | {f"@znova/{m}" for m in folders}
    for m in sorted(folders):
        text = read(f"modules/{m}/package.json", cwd)
        if text:
            try:
                name = json.loads(text).get("name")
            except (ValueError, AttributeError):
                name = None
            if isinstance(name, str):
                packages.add(name)
    return folders, packages


def into_modules(value: str) -> bool:
    return "modules" in re.split(r"[/\\]", value)


def check_module_imports(files: list[str], cwd: Path) -> list[str]:
    import posixpath

    errors: list[str] = []
    folders, packages = module_names(files, cwd)
    if not folders:
        errors.append("modules/: no module (a folder with a module.ts) found, so the rule 5 gate cannot run")
    crates, _ = rust_crates(files, cwd)
    in_crate = under(crates)
    sources = [f for f in files if f.endswith(".rs") and f.startswith(in_crate)]
    scanned = {f: rust_literals(code) for f, code in read_many(sources, cwd).items()}
    test_dirs = under(crates, *SQL_TEST_DIRS)
    in_test_mod = test_mod_files({f: masked for f, (masked, _) in scanned.items()})
    for f, (masked, literals) in sorted(scanned.items()):
        if f.startswith(test_dirs) or in_test_mod(f):
            continue
        outside, open_at = without_test_mods(masked)
        if open_at is not None:
            errors.append(f"{f}:{open_at}: a #[cfg(test)] mod whose braces never close, so the rule 5 gate cannot "
                          "tell where it ends; the whole file is checked")
        for at, body in literals:
            if may_hold(MODULE_PATH, body) and outside[at] == '"' and (m := MODULE_PATH.search(body)):
                n = masked.count("\n", 0, at) + 1
                errors.append(f"{f}:{n}: a path into modules/ ({m.group(0)}...): {MODULE_IMPORT}")
    for d in sorted(crates):
        manifest = parsed_toml(f"{d}/Cargo.toml", cwd, "rule 5", errors)
        if manifest is None:
            continue
        stack: list[tuple[str, object]] = [("", manifest)]
        while stack:
            where, node = stack.pop()
            if isinstance(node, dict):
                stack += [(f"{where}.{k}".lstrip("."), v) for k, v in node.items()]
            elif isinstance(node, list):
                stack += [(where, v) for v in node]
            elif isinstance(node, str) and where.rsplit(".", 1)[-1] in ("path", "build") and into_modules(node):
                errors.append(f"{d}/Cargo.toml: {where} = {node!r} goes into modules/: {MODULE_IMPORT}")
        kinds = ("dependencies", "dev-dependencies", "build-dependencies")
        tables = [manifest.get(k, {}) for k in kinds]
        for target in manifest.get("target", {}).values():
            tables += [target.get(k, {}) for k in kinds]
        for table in tables:
            for key, spec in table.items():
                name = spec.get("package", key) if isinstance(spec, dict) else key
                if name in folders or key in folders:
                    errors.append(f"{d}/Cargo.toml: the dependency {key} is named after a module: {MODULE_IMPORT}")
    sdk = [f for f in files if f.startswith(SDK_SRC) and f.endswith(SDK_CODE)]
    if not sdk:
        errors.append(f"{SDK_SRC}: no source found, so the rule 5 gate cannot run")
    for f, text in sorted(read_many(sdk, cwd).items()):
        code = without_c_comments(text)
        hits = []
        for m in MODULE_SPECIFIER.finditer(code):
            spec = m.group(2)
            resolved = posixpath.normpath(posixpath.join(posixpath.dirname(f), spec)) if spec.startswith(".") else ""
            bare = "/".join(spec.split("/")[:2]) if spec.startswith("@") else spec.split("/")[0]
            if resolved == "modules" or resolved.startswith("modules/") or bare in packages:
                hits.append((m.start(), f"imports {spec!r}"))
        hits += [(m.start(), f"a path into modules/ ({m.group(0)}...)") for m in MODULE_PATH.finditer(code)]
        for at, what in sorted(set(hits)):
            errors.append(f"{f}:{code.count(chr(10), 0, at) + 1}: {what}: {MODULE_IMPORT}")
    manifest_text = read("packages/sdk/package.json", cwd)
    try:
        sdk_manifest = json.loads(manifest_text) if manifest_text else None
    except ValueError:
        sdk_manifest = None
    if not isinstance(sdk_manifest, dict):
        errors.append("packages/sdk/package.json: missing or not JSON, so the rule 5 gate cannot run")
    else:
        for kind in ("dependencies", "devDependencies", "peerDependencies", "optionalDependencies"):
            for key, spec in (sdk_manifest.get(kind) or {}).items():
                if key in packages or (isinstance(spec, str) and into_modules(spec.split(":", 1)[-1])):
                    errors.append(f"packages/sdk/package.json: {kind} {key} is a module: {MODULE_IMPORT}")
    return errors


def module_imports_self_test() -> None:
    for text in ("/../../modules/x", "x/../modules/y", "../modules/x", "modules/x", "{root}/modules/x"):
        assert MODULE_PATH.search(text), text
    for text in ("a/modules/x", "node_modules/x", "spec/examples/modules/x", "the modules folder", "modules/"):
        assert not MODULE_PATH.search(text), text
    rust_bad = ('const A: &str = include_str!("../../../modules/base/dist/logic.js");\n'
                '#[path = "../../modules/base/x.rs"]\nmod x;\n'
                'fn b(root: &str) -> String { format!("{root}/modules/sales/module.ts") }\n'
                'fn c() -> &\'static str { r#"modules/base"# }\n'
                'const D: &str = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../modules/base/dist/logic.js"));\n'
                'const E: &str = "x/../modules/y";\n')
    rust_good = ('//! Checked like `modules/base/module.ts` says.\n'
                 '// include_str!("../../modules/base/dist/logic.js")\n'
                 'const S: &str = "node_modules/@znova/sdk/src/cli";\n'
                 'const T: &str = "spec/examples/modules/x";\n'
                 'const V: &str = "a/modules/x";\n'
                 'const U: &str = "the modules folder";\n'
                 '#[cfg(test)]\nmod tests {\n    const B: &str = include_str!("../../modules/base/dist/logic.js");\n}\n')
    ts_bad = ('import base from "../../../../modules/base/module.ts";\n'
              'export * from "../../../../modules/base/roles.ts";\n'
              'const m = await import(`../../../../modules/sales/module.ts`);\n'
              'import "@znova/base";\n'
              'const r = require("@znova/base/roles");\n'
              'const p = join(root, "../../modules/base");\n')
    ts_good = ('// import x from "../../../modules/base/module.ts";\n'
               '/* a helper beside the modules (modules/data.test.ts) */\n'
               'import { defineModule } from "./define.ts";\n'
               'import ts from "typescript";\n'
               'const dir = "node_modules/typescript";\n'
               'import x from "../modules-helper.ts";\n'
               'import type { M } from "@znova/sdk";\n')
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n')
        for member in ("zn-a", "zn-b"):
            (root / f"crates/{member}/src").mkdir(parents=True)
        (root / "crates/zn-a/Cargo.toml").write_text(
            '[package]\nname = "zn-a"\nbuild = "../../modules/base/build.rs"\n\n[dependencies]\n'
            'serde = "1"\nzn-b = { path = "../zn-b" }\nb = { package = "base", version = "1" }\n'
            'm = { path = "../../modules/sales" }\n\n[target.x.dev-dependencies]\nsales = "1"\n')
        (root / "crates/zn-b/Cargo.toml").write_text('[package]\nname = "zn-b"\n\n[dependencies]\nserde = "1"\n')
        (root / "crates/zn-a/src/bad.rs").write_text(rust_bad)
        (root / "crates/zn-a/src/good.rs").write_text(rust_good)
        (root / "crates/zn-a/src/lib.rs").write_text("mod bad;\nmod good;\n#[cfg(test)]\nmod tests;\n")
        (root / "crates/zn-a/src/tests.rs").write_text(rust_bad)
        (root / "crates/zn-a/tests").mkdir()
        (root / "crates/zn-a/tests/t.rs").write_text(rust_bad)
        (root / "packages/sdk/src/sub").mkdir(parents=True)
        (root / "packages/sdk/src/sub/bad.ts").write_text(ts_bad)
        (root / "packages/sdk/src/good.ts").write_text(ts_good)
        (root / "packages/sdk/package.json").write_text(
            '{"name": "@znova/sdk", "dependencies": {"typescript": "7.0.2", "@znova/base": "workspace:*"},'
            ' "devDependencies": {"x": "file:../../modules/sales"}}')
        for module in ("base", "sales"):
            (root / f"modules/{module}").mkdir(parents=True)
            (root / f"modules/{module}/module.ts").write_text("export default {};\n")
        (root / "modules/data.test.ts").write_text("\n")
        git("add", ".", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_module_imports(files, root)
        rust = sorted(int(e.split(":")[1]) for e in found if e.startswith("crates/zn-a/src/bad.rs:"))
        assert rust == [1, 2, 4, 5, 6, 7], found
        ts = sorted(int(e.split(":")[1]) for e in found if e.startswith(f"{SDK_SRC}sub/bad.ts:"))
        assert ts == [1, 1, 2, 2, 3, 3, 4, 5, 6], found
        toml_hits = [e for e in found if e.startswith("crates/zn-a/Cargo.toml:")]
        assert sum("goes into modules/" in e for e in toml_hits) == 2, toml_hits
        assert sum("is named after a module" in e for e in toml_hits) == 2, toml_hits
        assert sum(e.startswith("packages/sdk/package.json:") for e in found) == 2, found
        assert len(found) == 6 + 9 + 4 + 2, found
        assert not any("good" in e or "zn-b" in e for e in found), found
        # Fails closed: an unclosed test module, no module, no SDK source, no SDK manifest.
        (root / "crates/zn-b/src/open.rs").write_text('#[cfg(test)]\nmod t {\nconst A: &str = "modules/base/x";\n')
        git("add", "crates", cwd=root)
        found = "\n".join(check_module_imports(git("ls-files", cwd=root).splitlines(), root))
        assert "open.rs:1: a #[cfg(test)] mod whose braces never close" in found, found
        assert "open.rs:3: a path into modules/" in found, found
        bare = [f for f in files if not f.startswith(("modules/", "packages/"))]
        found = "\n".join(check_module_imports(bare, root))
        assert "no module (a folder with a module.ts) found" in found, found
        assert f"{SDK_SRC}: no source found" in found, found
        git("rm", "-q", "--cached", "packages/sdk/package.json", cwd=root)
        found = "\n".join(check_module_imports(files, root))
        assert "packages/sdk/package.json: missing or not JSON" in found, found


# CLAUDE.md rule 2: no version label for znova itself in prose; releases are semver in manifests only. No line of a
# tracked text file (docs, comments and code alike) names it with a version: the name, in any case, followed by a
# `v` and a digit (after a blank or a hyphen, or none) or by a blank and a dotted number. Kept narrow so a
# manifest's semver, a package name followed by its version (the SDK's scoped name), a count or a factor (a number
# followed by `x`, `times`, `%` or `percent`), a date and a path never match; the self-test lists both sides. One `git grep` over the index finds the candidate lines (binary files
# skipped); a grep that cannot run fails the gate.
VERSION_LABEL = re.compile(r"(?<![\w@/.\-])znova(?:[ \t]*-?[ \t]*v\d|[ \t]+\d+\.\d+(?:\.\d+)*"
                           r"(?![\d.]*[ \t]*(?:x\b|times\b|%|percent\b)))", re.I)
VERSION_PREFILTER = "zno" + "va[[:space:]-]*v?[[:space:]]*[0-9]"

# What every match of VERSION_LABEL starts like, written so that the engine finds it fast.
VERSION_START = re.compile(r"[zZ][nN](?i:ova)[ \t-]*[vV]?\d")


def version_labels(text: str) -> list[int]:
    """Line numbers (1-based) naming znova with a version label."""
    return [n for n, line in enumerate(text.splitlines(), 1) if VERSION_LABEL.search(line)]


def check_version_labels(files: list[str], cwd: Path) -> list[str]:
    if not grep_needed(files, cwd, lambda text: VERSION_START.search(text) is not None):
        return []
    run_ = subprocess.run(["git", "grep", "--cached", "-I", "-n", "-i", "-E", VERSION_PREFILTER], cwd=cwd,
                          capture_output=True, text=True, errors="replace", check=False)
    if run_.returncode not in (0, 1):
        return [f"git grep failed, so the rule 2 gate cannot run: {run_.stderr.strip()}"]
    errors = []
    for hit in run_.stdout.splitlines():
        path, _, rest = hit.partition(":")
        number, _, line = rest.partition(":")
        if path in files and (m := VERSION_LABEL.search(line)):
            errors.append(f"{path}:{number}: a version label for znova ({m.group(0)}): it is znova; releases are "
                          "semver in manifests only (CLAUDE.md rule 2)")
    return errors


def version_labels_self_test() -> None:
    name = "zno" + "va"
    for line in (f"{name} v2", f"the {name} V1.0 plan", f"{name}-v3", f"{name} - v3", f"{name.title()} 0.1",
                 f"{name} 1.2.3 release", f"({name} v2)", f"`{name} 2.0`", f"# {name}\tv1"):
        assert version_labels(line) == [1] and VERSION_START.search(line), line
    for line in ('"version": "0.1.0"', f"@{name}/sdk 0.1.0", f"{name} 2 times", f"{name} 1.5 times", f"{name} 1.5x",
                 f"{name} 2.5 % faster", f"{name}/v2", f"{name}.v1",
                 f"{name}-sdk 0.1", f"x{name} v2", f"{name}'s v2 plan", f"{name} values", f"{name} 2026-12-22",
                 f'"name": "{name}", "version": "1.0.0"'):
        assert version_labels(line) == [], line
    assert version_labels(f"ok\n{name} v1\nok") == [2]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "a.md").write_text(f"plain\nThe {name} v2 notes.\n")
        (root / "b.bin").write_bytes(b"\xff\x00" + name.encode() + b" v2")
        (root / "c.json").write_text('{"name": "' + name + '", "version": "0.1.0"}\n')
        (root / "d.rs").write_text(f"// {name} 1.0 keeps this\nfn f() {{}}\n")
        git("add", "a.md", "b.bin", "c.json", "d.rs", cwd=root)
        found = check_version_labels(["a.md", "b.bin", "c.json", "d.rs"], root)
        assert [e.split(": ")[0] for e in found] == ["a.md:2", "d.rs:1"], found
    with tempfile.TemporaryDirectory() as plain:  # not a repository: the grep cannot run
        bad = check_version_labels(["a.md"], Path(plain))
        assert len(bad) == 1 and bad[0].startswith("git grep failed"), bad


# CLAUDE.md rule 16, the format half for TypeScript (decisions 9 "TypeScript lint and format"): no code formatter is
# adopted yet, so this holds what every file already keeps: LF line ends, no trailing blank, no tab indent, a final
# newline. Built files (`dist/`) are the build's own output and are not read.
TS_FORMAT_SUFFIXES = (".ts", ".vue", ".css")
TS_FORMAT_FAULTS = ((re.compile(r"[ \t]+\r?$"), "a trailing blank"), (re.compile(r"^ *\t"), "a tab indent"))
# A line with either fault holds one of these: a tab, or a space at its end.
TS_FORMAT_BLANK = re.compile(r"\t| (?=\r?$)", re.M)


def check_ts_whitespace(files: list[str], cwd: Path) -> list[str]:
    errors = []
    # Line ends as the index holds them: reading text would translate CRLF away.
    for row in git("ls-files", "--eol", "-z", "--", *(f"*{s}" for s in TS_FORMAT_SUFFIXES), cwd=cwd).split("\0"):
        info, _, f = row.partition("\t")
        if f.endswith(TS_FORMAT_SUFFIXES) and "/dist/" not in "/" + f and info.split()[0] in ("i/crlf", "i/mixed"):
            errors.append(f"{f}: CRLF line ends")
    for f in files:
        if not f.endswith(TS_FORMAT_SUFFIXES) or "/dist/" in "/" + f:
            continue
        text = read(f, cwd) or ""
        for n, line in lines_with(TS_FORMAT_BLANK, text):
            errors += [f"{f}:{n}: {what}" for pattern, what in TS_FORMAT_FAULTS if pattern.search(line)]
        if text and not text.endswith("\n"):
            errors.append(f"{f}: no newline at the end of the file")
    return errors


def ts_whitespace_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        files = {"good.ts": b"const a = 1;\n\n  // b\n", "empty.ts": b"", "trail.ts": b"const a = 1; \n",
                 "tab.vue": b"<template>\n\t<p />\n</template>\n", "crlf.css": b"a {}\r\n", "end.ts": b"const a = 1;",
                 "note.md": b"two spaces  \n",
                 "mixed.ts": b"a;\r\nb;\n", "trail.css": b"a {} \n",
                 "dist/built.ts": b"a \r\n", "pkg/dist/built.ts": b"a \r\n"}
        for name, body in files.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_bytes(body)
            git("add", name, cwd=root)
        found = check_ts_whitespace(sorted(files), root)
        assert [e.split(":")[0] for e in found] == [
            "crlf.css", "mixed.ts", "end.ts", "tab.vue", "trail.css", "trail.ts"], found


# The upgrade gate runs only when a change touches its paths (tools/upgrade_gate.py PATHS), so a new home for
# framework migration steps outside them would never be proven against an upgrade (docs/decisions.md 5 "RO2 gate").
MIGRATION_STEP = re.compile(r"\bDdlOp::|\bFrameworkMigration\s*\{")


def check_upgrade_paths(files: list[str], cwd: Path) -> list[str]:
    import upgrade_gate

    errors = []
    for f in files:
        if not (f.startswith("crates/") and "/src/" in f and f.endswith(".rs")) or "/tests/" in f or f.endswith("/tests.rs"):
            continue
        if any(upgrade_gate.matches(f, p) for p in upgrade_gate.PATHS):
            continue
        code, _ = without_test_mods(blank_rust(read(f, cwd) or ""))
        m = MIGRATION_STEP.search(code)
        if m:
            n = code.count("\n", 0, m.start()) + 1
            errors.append(f"{f}:{n}: builds framework migration steps outside the upgrade gate's paths; add the "
                          "file to FIXED_PATHS in tools/upgrade_gate.py (docs/decisions.md 5 \"RO2 gate\")")
    return errors


def self_test_upgrade_paths() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        step = "fn f() -> u8 { let _ = DdlOp::CreateTable(t); 0 }\n"
        files = {"crates/zn-a/src/new_home.rs": step,
                 "crates/zn-a/src/list.rs": "fn f() { FrameworkMigration { id, ops } }\n",
                 "crates/zn-auth/src/schema.rs": step,
                 "crates/zn-a/src/quoted.rs": "// DdlOp::X\nconst S: &str = \"DdlOp::X\";\n",
                 "crates/zn-a/src/in_test.rs": "#[cfg(test)]\nmod tests {\n    fn f() { DdlOp::X; }\n}\n",
                 "crates/zn-a/src/tests.rs": step,
                 "crates/zn-a/src/tests_util.rs": step,
                 "crates/zn-a/tests/x.rs": step}
        for name, body in files.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(body)
            git("add", name, cwd=root)
        found = check_upgrade_paths(sorted(files), root)
        assert [e.split(":")[0] for e in found] == ["crates/zn-a/src/list.rs", "crates/zn-a/src/new_home.rs",
                                                   "crates/zn-a/src/tests_util.rs"], found
        assert all("add the file to FIXED_PATHS in tools/upgrade_gate.py" in e for e in found), found


# Routine RO6, lessons that became gates.

# A dev-dependency's features unify into every bench binary of a workspace build, and tokio's `test-util` brings a
# pausable clock that changes the timers the benches measure (it once turned the perf gate red). No manifest turns
# it on: not a dependency entry of any table, not [workspace.dependencies], not a `[features]` list.
TEST_UTIL = ("tokio's test-util is on: features unify into every bench binary, so time timer tests for real "
             "(docs/structure.md section 8)")


def dependency_tables(manifest: dict) -> list[dict]:
    """Every dependency table of a manifest: plain, dev and build, per target too."""
    scopes = [manifest, *manifest.get("target", {}).values()]
    return [s.get(k, {}) for s in scopes for k in ("dependencies", "dev-dependencies", "build-dependencies")]


def real_name(key: str, spec: object, shared: dict) -> str:
    """The crate a dependency entry names: its `package`, else the inherited workspace entry's, else its key."""
    spec = spec if isinstance(spec, dict) else {}
    base = shared.get(key) if spec.get("workspace") else None
    return spec.get("package") or (base.get("package") if isinstance(base, dict) else None) or key


def check_manifests(files: list[str], cwd: Path) -> list[str]:
    errors: list[str] = []
    for f in ["Cargo.toml", *(f for f in files if f.endswith("/Cargo.toml"))]:
        parsed_toml(f, cwd, "manifest", errors)
    return errors


def check_test_util(files: list[str], cwd: Path) -> list[str]:
    errors: list[str] = []
    root = parsed_toml("Cargo.toml", cwd, "test-util", errors)
    if root is None:
        return errors
    shared = root.get("workspace", {}).get("dependencies", {})
    crates, _ = rust_crates(files, cwd)
    for path in ["Cargo.toml", *(f"{d}/Cargo.toml" for d in sorted(crates))]:
        manifest = root if path == "Cargo.toml" else parsed_toml(path, cwd, "test-util", errors)
        if manifest is None:
            continue
        names = {"tokio"}
        on = False
        for table in [*dependency_tables(manifest), manifest.get("workspace", {}).get("dependencies", {})]:
            for key, spec in table.items():
                if real_name(key, spec, shared) == "tokio":
                    names.add(key)
                    on = on or (isinstance(spec, dict) and "test-util" in spec.get("features", []))
        wanted = {f"{name}{mark}/test-util" for name in names for mark in ("", "?")}
        on = on or any(wanted & set(values) for values in manifest.get("features", {}).values())
        if on:
            errors.append(f"{path}: {TEST_UTIL}")
    return errors


def test_util_self_test() -> None:
    bad = {"a": '[dev-dependencies]\ntokio = { version = "1", features = ["test-util"] }\n',
           "b": '[target.x.dependencies]\nrt = { package = "tokio", version = "1", features = ["test-util"] }\n',
           "c": '[features]\nfast = ["tokio?/test-util"]\n',
           "d": '[build-dependencies.tokio]\nworkspace = true\nfeatures = ["test-util"]\n',
           "da": '[dev-dependencies]\nrt = { workspace = true, features = ["test-util"] }\n'}
    good = {"e": '[dev-dependencies]\ntokio = { workspace = true, features = ["macros"] }\n'
                 '# never test-util\nother = { version = "1", features = ["test-util"] }\n'}
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n[workspace.dependencies]\n'
                                         'rt = { package = "tokio", version = "1" }\n')
        for name, body in {**bad, **good}.items():
            (root / f"crates/{name}").mkdir(parents=True)
            (root / f"crates/{name}/Cargo.toml").write_text(body)
        git("add", ".", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_test_util(files, root)
        assert found == [f"crates/{name}/Cargo.toml: {TEST_UTIL}" for name in bad], found
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/e"]\n\n[workspace.dependencies]\n'
                                         'tokio = { version = "1", features = ["test-util"] }\n')
        git("add", "Cargo.toml", cwd=root)
        assert f"Cargo.toml: {TEST_UTIL}" in check_test_util(files, root)
        # A broken or missing manifest is a named error, never clean and never a traceback.
        for path in ("crates/e/Cargo.toml", "Cargo.toml"):
            (root / path).write_text("[broken\n")
            git("add", path, cwd=root)
            found = check_test_util(files, root)
            assert any(e.startswith(f"{path}: does not parse as TOML") for e in found), found
            found = run(root, staged=False)
            assert any(e.startswith(f"{path}: does not parse as TOML") for e in found), found
        git("rm", "-q", "-f", "--cached", "Cargo.toml", cwd=root)
        found = check_test_util(files, root)
        assert found and found[0].startswith("Cargo.toml: missing from the index"), found


# A manifest's dependency change staged without its Cargo.lock change leaves the pull request with a lock that no
# longer matches (CI builds with the committed one). So each workspace member's `dependencies` in the index's
# Cargo.lock names exactly the crates its manifest declares (an optional one may be absent). A change of version or
# features alone is not seen here.
def workspace_members(files: list[str], cwd: Path, workspace: dict) -> list[str]:
    """The directories `[workspace]` members names, less the excluded ones (a literal member beats an exclude, as
    in Cargo)."""
    manifests = [f.rsplit("/", 1)[0] for f in files if f.endswith("/Cargo.toml")]
    members = [m.rstrip("/") for m in workspace.get("members", [])]
    patterns = [re.escape(m).replace(r"\*", "[^/]*").replace(r"\?", "[^/]") for m in members]

    def under(path: str, entries: list[str]) -> bool:
        return any(path == e or path.startswith(f"{e}/") for e in entries)

    excluded = [e.rstrip("/") for e in workspace.get("exclude", [])]
    return sorted(d for d in manifests if any(re.fullmatch(p, d) for p in patterns)
                  and (under(d, members) or not under(d, excluded)))


def check_lock_members(files: list[str], cwd: Path) -> list[str]:
    errors: list[str] = []
    root = parsed_toml("Cargo.toml", cwd, "lock", errors)
    lock = parsed_toml("Cargo.lock", cwd, "lock", errors)
    if root is None or lock is None:
        return errors
    locked = {p.get("name"): {d.split()[0] for d in p.get("dependencies", [])}
              for p in lock.get("package", []) if "source" not in p}
    workspace = root.get("workspace", {})
    shared = workspace.get("dependencies", {})
    for d in workspace_members(files, cwd, workspace):
        path = f"{d}/Cargo.toml"
        manifest = parsed_toml(path, cwd, "lock", errors)
        if manifest is None:
            continue
        name = manifest.get("package", {}).get("name")
        if name not in locked:
            errors.append(f"{path}: Cargo.lock has no package {name!r}: stage Cargo.lock with the manifest")
            continue
        required, optional = set(), set()
        for table in dependency_tables(manifest):
            for key, spec in table.items():
                is_optional = isinstance(spec, dict) and spec.get("optional")
                (optional if is_optional else required).add(real_name(key, spec, shared))
        for dep in sorted(required - locked[name]):
            errors.append(f"{path}: {dep} is not in {name}'s Cargo.lock dependencies: stage Cargo.lock with "
                          "the manifest")
        for dep in sorted(locked[name] - required - optional):
            errors.append(f"{path}: Cargo.lock still lists {dep} for {name}: stage Cargo.lock with the manifest")
    return errors


def lock_members_self_test() -> None:
    lock = ('version = 4\n[[package]]\nname = "a"\ndependencies = ["gone", "serde 1.0.0", "zn-sql"]\n'
            '[[package]]\nname = "serde"\nversion = "1.0.0"\nsource = "registry+x"\n')
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n[workspace.dependencies]\n'
                                         'sql = { path = "x", package = "zn-sql" }\n')
        for name in ("a", "b"):
            (root / f"crates/{name}").mkdir(parents=True)
        (root / "crates/a/Cargo.toml").write_text(
            '[package]\nname = "a"\n[dependencies]\nserde = "1"\nextra = { version = "1", optional = true }\n'
            '[target.x.dev-dependencies]\nsql = { workspace = true }\nadded = "1"\n')
        (root / "crates/b/Cargo.toml").write_text('[package]\nname = "b"\n')
        (root / "Cargo.lock").write_text(lock)
        git("add", ".", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_lock_members(files, root)
        assert [e.split(": stage")[0] for e in found] == [
            "crates/a/Cargo.toml: added is not in a's Cargo.lock dependencies",
            "crates/a/Cargo.toml: Cargo.lock still lists gone for a",
            "crates/b/Cargo.toml: Cargo.lock has no package 'b'"], found
        # The index is read: a lock fixed on disk but not staged still fails.
        fixed = lock.replace('"gone", ', '"added", ') + '[[package]]\nname = "b"\n'
        (root / "Cargo.lock").write_text(fixed)
        assert check_lock_members(files, root) == found
        git("add", "Cargo.lock", cwd=root)
        assert check_lock_members(files, root) == []
        # Only workspace members: an excluded crate the lock does not know is ignored, unless named literally.
        (root / "crates/x").mkdir()
        (root / "crates/x/Cargo.toml").write_text('[package]\nname = "x"\n')
        manifest = (root / "Cargo.toml").read_text()
        (root / "Cargo.toml").write_text(manifest.replace('["crates/*"]', '["crates/*"]\nexclude = ["crates/x"]'))
        git("add", ".", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        assert check_lock_members(files, root) == [], check_lock_members(files, root)
        (root / "Cargo.toml").write_text(manifest.replace('["crates/*"]',
                                                          '["crates/*", "crates/x"]\nexclude = ["crates/x"]'))
        git("add", "Cargo.toml", cwd=root)
        assert any("no package 'x'" in e for e in check_lock_members(files, root))
        (root / "Cargo.toml").write_text(manifest)
        git("rm", "-q", "-r", "-f", "crates/x", cwd=root)
        git("add", "Cargo.toml", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        # Fails closed: a broken member or root manifest, a missing Cargo.lock.
        for path in ("crates/b/Cargo.toml", "Cargo.toml"):
            (root / path).write_text("[broken\n")
            git("add", path, cwd=root)
            found = check_lock_members(files, root)
            assert any(e.startswith(f"{path}: does not parse as TOML") for e in found), found
        git("rm", "-q", "-f", "--cached", "Cargo.lock", cwd=root)
        found = check_lock_members(files, root)
        assert any(e.startswith("Cargo.lock: missing from the index") for e in found), found


# Parallel branches each take "the next free" error code from the same main, so two can register one code; when the
# rows merge without a text conflict the code means two things. One code, one row of docs/error-codes.md.
def check_code_rows(files: list[str], cwd: Path) -> list[str]:
    text = read("docs/error-codes.md", cwd)
    if text is None:
        return ["docs/error-codes.md: missing from the index, so the error code gate cannot run"]
    first: dict[str, int] = {}
    errors = []
    for m in UNRAISED_ROW.finditer(text):
        n = text.count("\n", 0, m.start(1)) + 1
        if m.group(1) in first:
            errors.append(f"docs/error-codes.md:{n}: {m.group(1)} already has a row on line {first[m.group(1)]}: "
                          "take a free code")
        first.setdefault(m.group(1), n)
    return errors


def code_rows_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "docs").mkdir()
        (root / "docs/error-codes.md").write_text(
            "| `ZN-E101` | a, see `ZN-E102` |\n\n| `ZN-E102` | b |\n\n| `ZN-E101` | c |\n")
        git("add", ".", cwd=root)
        found = check_code_rows([], root)
        assert found == ["docs/error-codes.md:5: ZN-E101 already has a row on line 1: take a free code"], found
        git("rm", "-q", "-f", "--cached", "docs/error-codes.md", cwd=root)
        found = check_code_rows([], root)
        assert found == ["docs/error-codes.md: missing from the index, so the error code gate cannot run"], found


# A secret scanner that reads every commit of a pull request flags a password-like name next to a string literal,
# and the system's account files, whatever the value means. A later commit does not clear it: the fix is a new
# branch and a new pull request, three times so far. Name a constant for what it means, or build the value
# (`["fixture", who].join("-")`, `"x".repeat(9)`). PASSWORD_ALLOWED holds the lines older than the rule, as a
# count per file, which only shrinks: a count above or below what the file holds fails.
PASSWORD_LITERAL = re.compile(
    r"""(?i)\w*pass(?:word|wd)\w*\\?["']?\s*(?::\s*(?:&\s*(?:'static\s+)?str|String|string)\s*=|[:=])\s*"""
    r"""\\?(["'`])(?!\$|\{)(?:(?!\1)[^\n]){3,}\1""")
# Configuration and shell files write a value without quotes.
UNQUOTED_PASSWORD = re.compile(r"""(?i)\w*pass(?:word|wd)\w*(?:=|:[ \t]+)(?![$"'`\[{<|>&*#])[^\s"'`;|&)]{3,}""")
ACCOUNT_FILE = re.compile(r"/etc/(?:passwd|shadow)\b")
# Every match of the three above holds one of these, so only the lines that hold one are read with them. The group keeps
# this line from holding such a path itself.
PASSWORD_WORD = re.compile(r"[pP][aA](?i:ss(?:word|wd))|/etc/(?:shadow)")
PASSWORD_ALLOWED: dict[str, tuple[int, str]] = {
    "crates/zn-auth/tests/common/mod.rs": (1, "the fixture passphrase, older than the rule (#617)"),
    "crates/zn-auth/tests/http.rs": (1, "a wrong-passphrase request body, older than the rule (#617)"),
    "crates/zn-auth/tests/sessions.rs": (1, "a second fixture passphrase, older than the rule (#617)"),
    "crates/zn-server/src/error.rs": (2, "error code constants named for what they refuse (#617)"),
    "crates/zn-server/src/logging.rs": (2, "canary values the redaction tests look for (#617)"),
    "crates/zn-server/tests/roundtrips.rs": (3, "a route name and two fixture request bodies (#617)"),
    "crates/zn-sql/src/db/redact.rs": (2, "the redaction's own examples (#617)"),
}


def check_password_literals(files: list[str], cwd: Path, allowed: dict[str, tuple[int, str]] | None = None,
                            base: str | None = None) -> list[str]:
    # The list names files of this repository: another tree (the gate's own fixtures) has none of them stale.
    if allowed is None:
        allowed, listed = PASSWORD_ALLOWED, "tools/check_repo.py" in files
    else:
        listed = True
    errors = allowlist_grown(files, cwd, base, "PASSWORD_ALLOWED", "rename it or build the value") if base else []
    found = set()
    for f, text in read_many(files, cwd).items():
        name = f.rsplit("/", 1)[-1]
        unquoted = f.endswith((".yml", ".yaml", ".sh", ".env")) or name.startswith(".env") or f.startswith(".githooks/")
        hits = [n for n, line in lines_with(PASSWORD_WORD, text)
                if PASSWORD_LITERAL.search(line) or ACCOUNT_FILE.search(line)
                or (unquoted and UNQUOTED_PASSWORD.search(line))]
        count, reason = allowed.get(f, (0, ""))
        if f in allowed:
            found.add(f)
            if not reason:
                errors.append(f"{f}: its PASSWORD_ALLOWED entry needs a reason")
            if len(hits) < count:
                errors.append(f"{f}: PASSWORD_ALLOWED says {count} lines and it holds {len(hits)}: lower the entry")
        if len(hits) > count:
            errors.append(f"{f}:{','.join(map(str, hits))}: a password-like name next to a string literal, or a system "
                          f"account file path ({len(hits)} lines, {count} allowed): a secret scanner fails the pull "
                          "request for good, so rename it or build the value")
    errors += [f"{f}: stale PASSWORD_ALLOWED entry, no such file" for f in sorted(set(allowed) - found) if listed]
    return errors


def password_literals_self_test() -> None:
    word, etc = "pass" + "word", "/et" + "c/"
    bad = [f'const NO_{word.upper()}: &str = "ZN-H425";', f"let new_{word} = 'quiet owls';",
           f'{{ "{word}": "fixture-value" }}', f'"{{\\"{word}\\": \\"fixture\\"}}"', f"{word}: `abc`,",
           f'PG{"PASS" + "WD"}="hunter"', f'open("file://{etc}{"pass" + "wd"}")', f"{etc}shadow"]
    good = [f"let {word} = make();", f'if {word} == "abc" {{', f'{word}: "${{VALUE}}"', f'{word}: "",',
            f"host=h {word}=***", f'fn check_{word}(value: &str) {{}}', 'let secret_word = "abc";']
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)

        def found(text: str, allowed: dict[str, tuple[int, str]]) -> list[str]:
            (root / "a.rs").write_text(text)
            git("add", "a.rs", cwd=root)
            return check_password_literals(["a.rs"], root, allowed)

        for line in bad:
            assert found(f"{line}\n", {}), line
        for line in good:
            assert not found(f"{line}\n", {}), line
        plain = [f'PG{word.upper()}=hunter2 psql', f'  POSTGRES_{word.upper()}: zn-dev-value']
        fine = [f'PG{word.upper()}="$PW" psql', f'{word.upper()}=$(cat f)', f'  {word}: ${{{{ secrets.X }}}}',
                f"--{word}-file=x", f"{word}:"]
        for name in ("a.yml", "a.yaml", "a.sh", "a.env", ".env.local", ".githooks/pre-push"):
            (root / name).parent.mkdir(exist_ok=True)
            for lines, wanted in ((plain, True), (fine, False)):
                for line in lines:
                    (root / name).write_text(f"{line}\n")
                    git("add", "-f", name, cwd=root)
                    assert bool(check_password_literals([name], root, {})) == wanted, (name, line)
        for line in plain:
            assert not found(f"{line}\n", {}), line
        two = f"{bad[0]}\n{bad[1]}\n"
        assert found(two, {"a.rs": (2, "old")}) == []
        assert "a.rs:1,2: a password-like name" in found(two, {"a.rs": (1, "old")})[0]
        assert "lower the entry" in found(two, {"a.rs": (3, "old")})[0]
        assert "needs a reason" in found(two, {"a.rs": (2, "")})[0]
        assert "stale" in found("x\n", {"gone.rs": (1, "old")})[0]
        # The list only shrinks: against the base commit a new key or a higher count fails.
        (root / "tools").mkdir(exist_ok=True)

        def commit(entries: str) -> None:
            (root / "tools/check_repo.py").write_text(f"PASSWORD_ALLOWED: dict = {{{entries}}}\n")
            git("add", "tools/check_repo.py", cwd=root)

        def grown(base: str) -> list[str]:
            listed = git("ls-files", cwd=root).splitlines()
            return [e for e in check_password_literals(listed, root, {}, base) if "PASSWORD_ALLOWED" in e]

        commit('"a.rs": (2, "old")')
        git("-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-q", "-m",
            "base", cwd=root)
        git("branch", "base", cwd=root)
        for entries in ('"a.rs": (2, "old")', '"a.rs": (1, "old")', ""):
            commit(entries)
            assert grown("base") == [], (entries, grown("base"))
        for entries, key in (('"a.rs": (3, "old")', "a.rs"), ('"a.rs": (2, "old"), "b.rs": (1, "new")', "b.rs")):
            commit(entries)
            assert len(grown("base")) == 1 and f"and {key} is new or counts more" in grown("base")[0], grown("base")
        assert "cannot find where HEAD left" in grown("nowhere")[0], grown("nowhere")


# A pipeline exits with its last command's status, so `cargo test | tee log` reads green when the tests fail.
# Agents and scripts have been fooled four times. In a workflow's `run:` script and in a tracked shell script or
# hook, a check command (cargo, pnpm, node, python, zn, a repository tool) or git, whose output a gate tests, is
# piped only after `set -o pipefail` in the same script.
CHECK_COMMAND = re.compile(r"""^\s*(?:\w+=\S*\s+)*(?:(?:env|time|nice|timeout\s+\S+|flock\s+\S+)\s+)*"""
                           r"""(?:(?:ba)?sh\s+(?:-\w+\s+)*)?"""
                           r"""(?:(?:cargo|git|pnpm|node|python3?|zn)(?=\s|$)|["']?[\w$.{}/-]*tools/[\w./-]+)""")
PIPEFAIL = re.compile(r"(?:^|;|&&)\s*set\s[^;&|\n]*?([-+])\w*o\s+pipefail\b")


def shell_scripts(files: list[str], cwd: Path) -> list[tuple[str, list[tuple[int, str]]]]:
    """Each shell script as (file, numbered lines): a tracked `.sh` or hook whole, and every `run:` of a workflow."""
    scripts = []
    for f in files:
        workflow = f.startswith(".github/workflows/") and f.endswith((".yml", ".yaml"))
        if not (workflow or f.endswith(".sh") or f.startswith(".githooks/")):
            continue
        lines = list(enumerate((read(f, cwd) or "").split("\n"), 1))
        if not workflow:
            scripts.append((f, lines))
            continue
        at = 0
        while at < len(lines):
            m = re.match(r"^(\s*(?:-\s+)?)run:\s*(.*)$", lines[at][1])
            at += 1
            if not m:
                continue
            if not re.fullmatch(r"[|>][+-]?\d*\s*", m.group(2)):
                scripts.append((f, [(at, m.group(2))]))
                continue
            block = []
            while at < len(lines) and (not lines[at][1].strip()
                                       or len(lines[at][1]) - len(lines[at][1].lstrip()) > len(m.group(1))):
                block.append(lines[at])
                at += 1
            scripts.append((f, block))
    return scripts


def check_unchecked_pipes(files: list[str], cwd: Path) -> list[str]:
    errors = []
    for f, lines in shell_scripts(files, cwd):
        safe = False
        pending, start = "", 0
        for n, raw in lines:
            if raw.lstrip().startswith("#"):
                continue
            start = start if pending else n
            line = pending + raw
            if line.rstrip().endswith("\\"):
                pending = line.rstrip().removesuffix("\\") + " "
                continue
            pending = ""
            # Quoted text holds no pipe of this script, except a quoted command substitution or tool path.
            code = re.sub(r"""'[^']*'|"(?:\\.|[^"\\])*\"""",
                          lambda q: q.group(0) if "$(" in q.group(0) or "tools/" in q.group(0) else "Q", line)
            code = re.sub(r"(^|\s)#.*$", "", code)
            for m in PIPEFAIL.finditer(code):
                safe = m.group(1) == "-"
            if safe:
                continue
            for left in re.split(r"(?<![|>])\|(?!\|)&?", code)[:-1]:
                command = re.split(r"&&|\|\||;|\$\(|\(|\{\s|\b(?:if|then|do|else|while)\s|!\s", left)[-1]
                if CHECK_COMMAND.match(command):
                    errors.append(f"{f}:{start}: a check command is piped without `set -o pipefail`, so its failure "
                                  "reads as success")
                    break
    return errors


def unchecked_pipes_self_test() -> None:
    flow = ".github/workflows/ci.yml"
    bad = {
        flow: "steps:\n  - run: cargo test | tee log\n  - run: |\n      set -eu\n      pnpm test 2>&1 |\n"
              "        tail -5\n  - name: x\n    run: |\n      set -o pipefail\n      set +o pipefail\n"
              "      X=1 timeout 5 node a.mjs | grep y\n",
        "a.sh": 'python3 gen.py \\\n  | sort\nif ! "$root/tools/guard.sh" 2>&1 | grep -q x; then :; fi\n'
                'out="$(cargo metadata | wc -l)"\n',
        ".githooks/pre-push": "tools/push_crates.py |& head -1\nbash tools/guard.sh | tail\nsh -e tools/x | cat\n"
                              "if git diff --cached --name-only | grep -q x; then :; fi\n",
    }
    good = {
        flow: "steps:\n  - run: df / | tail -1\n  - run: |\n      set -euo pipefail\n      cargo test | tee log\n"
              "  - run: cargo test || echo no\n",
        "a.sh": "# cargo test | head\nset -o pipefail\ncargo test | grep x\n",
        ".githooks/pre-push": 'echo git | tail -1\necho "cargo test | head"\necho "a; cargo test | head"\ncase x in a|b) cargo test ;; esac\n'
                              "cargo build >| log\n",
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / ".github/workflows").mkdir(parents=True)
        (root / ".githooks").mkdir()

        def found(tree: dict[str, str]) -> list[str]:
            for path, text in tree.items():
                (root / path).write_text(text)
            git("add", ".", cwd=root)
            return check_unchecked_pipes(sorted(tree), root)

        at = [e.split(": ")[0] for e in found(bad)]
        assert at == [".githooks/pre-push:1", ".githooks/pre-push:2", ".githooks/pre-push:3", ".githooks/pre-push:4", f"{flow}:2", f"{flow}:5", f"{flow}:11", "a.sh:1", "a.sh:3", "a.sh:4"], at
        assert found(good) == [], found(good)


# SQL fixes no order inside one condition, so a function that ends or cancels a session beside a filter may run
# before the filter does, on every session of the server: one test wait ended its own database's sessions. Pick
# the pids in a MATERIALIZED CTE first and call the function over that.
BACKEND_SIGNAL = re.compile(r"(?i)\b(?:where|and|or)(?=[\s\\(])[\s\\(]*(?:not(?=[\s\\(])[\s\\(]*)?(?:pg_catalog\.)?"
                            r"pg_(?:terminate|cancel)_backend\s*\(")


def check_backend_signals(files: list[str], cwd: Path) -> list[str]:
    scanned = [f for f in files if f.endswith((".rs", ".sql", ".py", ".sh", ".ts", ".yml", ".yaml"))]
    errors = []
    for f, text in read_many(scanned, cwd).items():
        for m in finds(BACKEND_SIGNAL, text):
            errors.append(f"{f}:{text.count(chr(10), 0, m.start()) + 1}: a session is ended or cancelled inside a "
                          "condition, so it may run before the filters; pick the pids in a MATERIALIZED CTE first")
    return errors


def backend_signals_self_test() -> None:
    end, cancel = "pg_term" + "inate_backend", "pg_can" + "cel_backend"
    bad = [f"SELECT 1 FROM pg_stat_activity WHERE {end}(pid)", f"WHERE a = 'x' AND NOT {end}(pid, 5000)",
           f"where x or \\\n             pg_catalog.{cancel} (pid)", f"WHERE\n  {cancel}(pid)", f"WHERE ({end}(pid))",
           f"AND(NOT ({end}(pid)))"]
    good = [f"SELECT {end}(pid, 5000) FROM pg_stat_activity WHERE application_name = $1",
            f"PERFORM {end}(pid) FROM picked;", f"never a filter beside `{end}` in one WHERE"]
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)

        def found(text: str) -> list[str]:
            (root / "a.rs").write_text(text)
            git("add", "a.rs", cwd=root)
            return check_backend_signals(["a.rs"], root)

        for sql in bad:
            assert found(sql), sql
        for sql in good:
            assert not found(sql), sql


# A baseline pushed as null "for CI to fill" is a red perf run by design: tools/bench.py refuses it only there,
# after a build and a measurement. Get the numbers before the push that adds the bench. The numbers come with the
# versions they were measured under (#800, #827): a count that moves then names which of them moved.
BENCH_PACKAGES = ("libc6", "libc6-dbg", "valgrind")


def check_bench_baselines(files: list[str], cwd: Path) -> list[str]:
    path = "tools/bench-baselines.json"
    text = read(path, cwd)
    if text is None:
        return [f"{path}: missing from the index, so the baseline gate cannot run"]
    try:
        baselines = json.loads(text)
        entries = dict(baselines.items())
    except (ValueError, AttributeError):
        return [f"{path}: does not parse as a JSON object"]
    errors = []
    # The package versions the numbers were measured under (#800, #827): not a bench, and required, so a count
    # failure can say which of them moved.
    environment = entries.pop("environment", None)
    if not (isinstance(environment, dict) and sorted(environment) == sorted(BENCH_PACKAGES) and all(
            isinstance(v, str) and v.strip() and v.strip().lower() != "unknown" for v in environment.values())):
        errors.append(f"{path}: `environment` must be an object of the versions of {', '.join(BENCH_PACKAGES)}, "
                      "written by the measurement with all the numbers (re-measure with bench-measure; an "
                      "\"unknown\" version was measured where dpkg was missing)")
    for name, entry in entries.items():
        for key in ("ir", "blocks"):
            value = entry.get(key) if isinstance(entry, dict) else None
            # json.loads also reads NaN and Infinity; a bench runs some instructions, and may allocate nothing.
            if type(value) not in (int, float) or not math.isfinite(value) or (key == "ir" and value <= 0):
                errors.append(f"{path}: {name} has no number for `{key}`: measure it before the push")
    return errors


def bench_baselines_self_test() -> None:
    path = "tools/bench-baselines.json"
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "tools").mkdir()

        def found(text: str) -> list[str]:
            (root / path).write_text(text)
            git("add", path, cwd=root)
            return check_bench_baselines([path], root)

        env = '"environment": {"libc6": "1", "libc6-dbg": "1", "valgrind": "1"}'
        assert found(f'{{{env}, "a": {{"ir": 1.5, "blocks": 0}}}}') == []
        for entry, keys in (('{"ir": null, "blocks": 1}', ["ir"]), ('{"ir": 1, "blocks": null}', ["blocks"]),
                            ('{"ir": "1", "blocks": true}', ["ir", "blocks"]), ("{}", ["ir", "blocks"]),
                            ('{"ir": NaN, "blocks": Infinity}', ["ir", "blocks"]), ('{"ir": 0, "blocks": 0}', ["ir"]),
                            ("null", ["ir", "blocks"])):
            errors = found(f'{{{env}, "a": {entry}}}')
            assert [e.split("`")[1] for e in errors] == keys, (entry, errors)
        # Baselines without their environment fail (#827), and so does one missing, adding or blanking a package.
        good_env = {"libc6": "2.39-0ubuntu8.6", "libc6-dbg": "2.39-0ubuntu8.6", "valgrind": "1:3.22.0-0ubuntu3"}
        assert found(json.dumps({"environment": good_env})) == []
        assert found(json.dumps({"environment": {**good_env, "libc6": "2.39-0ubuntu8.6,2.39-0ubuntu8.7"}})) == []
        absent = found('{"a": {"ir": 1, "blocks": 0}}')
        assert len(absent) == 1 and "`environment` must be" in absent[0], absent
        bads = ["null", "{}", '"1"', '{"libc6": "1"}', json.dumps({**good_env, "extra": "1"})]
        for package in BENCH_PACKAGES:
            bads += [json.dumps({**good_env, package: v}) for v in (None, "", " \t", "unknown", "Unknown", " UNKNOWN ", 1)]
            bads.append(json.dumps({k: v for k, v in good_env.items() if k != package}))
        for bad in bads:
            errors = found(f'{{"environment": {bad}}}')
            assert len(errors) == 1 and "`environment` must be" in errors[0], (bad, errors)
        # The packages are the ones tools/bench.py records: the two lists cannot drift apart.
        recorded = re.search(r"^PACKAGES = (\(.*\))$", (Path(__file__).resolve().parent.parent / "tools/bench.py").read_text(), re.M)
        assert recorded is not None and ast.literal_eval(recorded.group(1)) == BENCH_PACKAGES, recorded
        for broken in ("[", "[]"):
            assert "does not parse" in found(broken)[0], broken
        git("rm", "-q", "-f", path, cwd=root)
        assert "missing from the index" in check_bench_baselines([], root)[0]


# A test file that no runner reads passes by never running (#630). `pnpm test` runs the globs written in
# package.json's "test" script, read from there so the two cannot drift; `zn test` reads the direct files of a
# module's lib/, models/ and logic/ (packages/sdk/src/tests.ts), all within those globs, so they are the one list.
# Structure 6.6: a module's lib file, logic file and model file with functions have their test beside them.
TEST_FILE_SUFFIX = ".test.ts"
MODULE_LIB = re.compile(r"modules/[^/]+/(lib|logic)/[^/]+\.ts$")
MODULE_MODEL = re.compile(r"modules/[^/]+/models/[^/]+\.ts$")
# lib/ and logic/ are flat: no runner reads a test in a folder under them, so a nested file is refused.
NESTED_LIB = re.compile(r"modules/[^/]+/(lib|logic)/[^/]+/.+\.ts$")
# A `get`, `test`, `run`, `batch` or `compute` member (method, property, shorthand or quoted key) on a line that is not
# a comment: the functions of `computes`, `defaults`, `checks` and `actions`. A field of one of those names
# (`run: f.string(...)`) is none. It errs towards asking for a test.
FUNCTION_KEY = r"(?:get|test|run|batch|compute)"
MODEL_FUNCTION = re.compile(r"^(?![ \t]*(?://|/?\*)).*?(?:^|[{,])[ \t]*(?:async[ \t]+)?"
                            rf"(?:{FUNCTION_KEY}[ \t]*(?:\(|:(?![ \t]*f\.)|[,}}]|$)"
                            rf"""|(["']){FUNCTION_KEY}\1[ \t]*:(?![ \t]*f\.))""", re.M)


def test_globs(package_json: str) -> list[re.Pattern]:
    """The file arguments of the "test" script, each as a pattern: `*` and `?` stay within one path segment and
    skip a leading dot, as in Node's globs. Empty when there is none, or one uses syntax this does not read: among
    them an unquoted `**`, which sh expands as `*` before Node sees it."""
    try:
        script = json.loads(package_json)["scripts"]["test"]
        # posix=False keeps a word's quotes, which say whether sh leaves it to Node. It also cuts a partly quoted word
        # in pieces (`"y"*.test.ts`), and a piece read alone is a wider glob than sh runs: each `.ts` word must read the
        # same once quotes are gone. (Whole word counts differ already on the script's `$(node -p "...")`.)
        raw = [(w, w[:1] in "\"'" and w[-1:] == w[:1]) for w in shlex.split(script, posix=False)]
        words = [(w[1:-1] if quoted else w, quoted) for w, quoted in raw]
        if [w for w, _ in words if ".ts" in w] != [w for w in shlex.split(script) if ".ts" in w]:
            return []
        words = [(w, quoted) for w, quoted in words if w.endswith(".ts")]
    except (ValueError, KeyError, TypeError, AttributeError):
        return []
    if any(any(c in w for c in "{[(") or ("**" in w and not quoted) for w, quoted in words):
        return []
    wild = {"*": "[^/]*", "?": "[^/]"}
    patterns = []
    for word, _ in words:
        parts = []
        for segment in word.removeprefix("./").split("/"):
            if segment == "**":
                parts.append(r"(?:(?!\.)[^/]+/)*")
                continue
            hidden = r"(?!\.)" if segment[:1] in wild else ""
            parts.append(hidden + "".join(wild.get(c, re.escape(c)) for c in segment) + "/")
        patterns.append(re.compile("".join(parts).removesuffix("/")))
    return patterns


def check_test_files(files: list[str], cwd: Path) -> list[str]:
    errors = []
    tests = [f for f in files if f.endswith(TEST_FILE_SUFFIX)]
    if tests:
        globs = test_globs(read("package.json", cwd) or "")
        if not globs:
            errors.append('package.json: cannot read the test globs from scripts.test (plain paths with `*`, a quoted '
                          '`**` or `?`), so the test file gate cannot run')
        else:
            errors += [f"{f}: `pnpm test` never runs it: no glob in package.json's test script matches; move it or add "
                       "the glob" for f in tests if not any(g.fullmatch(f) for g in globs)]
    tracked = set(files)
    for f in files:
        if f.endswith((TEST_FILE_SUFFIX, ".d.ts")):
            continue
        beside = f.removesuffix(".ts") + TEST_FILE_SUFFIX
        if nested := NESTED_LIB.match(f):
            errors.append(f"{f}: a module's {nested[1]}/ holds its files directly; move this one up")
        elif flat := MODULE_LIB.match(f):
            if beside not in tracked:
                errors.append(f"{f}: a module's {flat[1]} file needs its test beside it, {beside}")
        elif MODULE_MODEL.match(f) and beside not in tracked and MODEL_FUNCTION.search(read(f, cwd) or ""):
            errors.append(f"{f}: a model file with functions needs its test beside it, {beside}")
    return errors


def test_files_self_test() -> None:
    script = ('node --test --x=$(node -p "Math.max(2, 1)") $TEST_FLAGS "packages/sdk/test/*.test.ts" '
              '"modules/*.test.ts" "modules/*/lib/*.test.ts"')
    good = {
        "package.json": json.dumps({"scripts": {"test": script}}),
        "packages/sdk/test/a.test.ts": "",
        "modules/data.test.ts": "",
        "modules/m/lib/a.ts": "",
        "modules/m/lib/a.test.ts": "",
        "modules/m/lib/b.server.ts": "",
        "modules/m/lib/b.server.test.ts": "",
        "modules/m/lib/types.d.ts": "",
        "modules/m/models/order.ts": "",
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)

        def found(extra: dict[str, str]) -> list[str]:
            for path, text in {**good, **extra}.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text)
            git("add", "-A", cwd=root)
            errors = check_test_files(git("ls-files", cwd=root).splitlines(), root)
            for path in extra:
                git("rm", "-qf", path, cwd=root) if path not in good else (root / path).write_text(good[path])
            git("add", "-A", cwd=root)
            return errors

        assert found({}) == [], found({})
        # Outside the globs: another folder, a deeper one, a hidden file.
        for path in ("spec/x.test.ts", "packages/sdk/test/deep/a.test.ts", "modules/m/models/a.test.ts",
                     "modules/m/lib/.a.test.ts"):
            errors = found({path: ""})
            assert len(errors) == 1 and errors[0].startswith(f"{path}: `pnpm test` never runs it"), errors
        for path in ("modules/m/lib/c.ts", "modules/m/lib/c.server.ts"):
            errors = found({path: ""})
            assert len(errors) == 1 and errors[0].startswith(f"{path}: a module's lib file needs"), errors
        for folder in ("lib", "logic"):
            path = f"modules/m/{folder}/deep/d.ts"
            errors = found({path: ""})
            assert len(errors) == 1 and errors[0].startswith(f"{path}: a module's {folder}/ holds"), errors
        # With the globs of logic and model tests, so only the beside-test gate speaks.
        globs = ' "modules/*/logic/*.test.ts" "modules/*/models/*.test.ts"'
        wide = {"package.json": json.dumps({"scripts": {"test": script + globs}})}
        path = "modules/m/logic/e.ts"
        errors = found({path: ""})
        assert len(errors) == 1 and errors[0].startswith(f"{path}: a module's logic file needs"), errors
        assert found({**wide, path: "", "modules/m/logic/e.test.ts": ""}) == []
        # A model file needs a test only when it defines functions.
        path = "modules/m/models/line.ts"
        for text in ("  get: (o) => o.a,\n", "      test(order) {\n", "  run: confirm,\n",
                     "  total: { uses: (o) => [o.a], compute: sum },\n", "    async run(order, ctx) {\n",
                     "    batch(orders, ctx) {\n", "  batch: confirmAll,\n", "  total: { uses, get },\n",
                     "  named: { test, message },\n", "    get\n", '  "run": confirm,\n', "  'batch': all,\n"):
            errors = found({path: text})
            assert len(errors) == 1 and errors[0].startswith(f"{path}: a model file with functions"), (text, errors)
            assert found({**wide, path: text, "modules/m/models/line.test.ts": ""}) == [], text
        for text in ('  run: f.string("Run"),\n', "  // test: none\n", "   * get: the value\n",
                     "  ok: HEX.test(value),\n", '  label: "Run the test",\n',
                     "  // a, test: x\n", "   * of { get } and more\n", '  writes: ["run", "test"],\n',
                     "  uses: (o) => [o.a, o.run],\n"):
            assert found({path: text}) == [], text
        # A quoted `**` reaches Node; an unquoted one is sh's to expand, as `*`.
        deep = {"package.json": json.dumps({"scripts": {"test": script + ' "spec/**/*.test.ts"'}}), "spec/a/b.test.ts": ""}
        assert found(deep) == [], "self-test: a quoted ** is not read"
        # A script that cannot be read fails closed.
        for text in ("", "{}", json.dumps({"scripts": {"test": "node --test"}}),
                     json.dumps({"scripts": {"test": 'node --test "packages/{sdk}/test/*.test.ts"'}}),
                     json.dumps({"scripts": {"test": script + " spec/**/*.test.ts"}}),
                     # Partly quoted words: cut in two, a quote inside one word, and a quote closing before the end.
                     json.dumps({"scripts": {"test": script + ' "y".test.ts"z"'}}),
                     json.dumps({"scripts": {"test": script + ' "y"*.test.ts'}}),
                     json.dumps({"scripts": {"test": script + ' x"y"*.test.ts'}})):
            errors = found({"package.json": text})
            assert len(errors) == 1 and errors[0].startswith("package.json: cannot read"), (text, errors)
        # The whole run reaches the gate.
        (root / "modules/m/lib/c.ts").write_text("")
        (root / "Cargo.toml").write_text("[workspace]\n")
        git("add", "-A", cwd=root)
        assert any("modules/m/lib/c.ts: a module's lib" in e for e in run(root, staged=False)), "self-test: run skips it"


# Routine RO6: Python's `decimal` keeps 28 digits by default and rounds without a word, which once rounded every wide
# quotient of a vector generator. A tracked Python file that imports it must install a context that traps both Inexact
# and Rounded: `setcontext(X)`, `with localcontext(X)` or `with localcontext(ctx=X)` where X is such a `Context(...)`
# (inline or assigned to a plain name), `with localcontext(traps=[...])`, or `getcontext().traps[...] = True` for
# both. Nothing may drop them again: a `traps[...] = False`, a `clear_traps()`, or any other `setcontext` or
# `localcontext` whose context does not trap both (a bare `localcontext()` too: what it copies is not known here) is
# refused at its own line. An install inside a function counts only when something in the file calls that name.
# Reachability by name is an approximation, and nothing here proves every computation runs under the context: a
# generator's `Fraction` check stays the backstop.
DECIMAL_CONTEXT = ("imports `decimal` but installs no context that traps Inexact and Rounded, so it rounds to 28 "
                   "digits silently: setcontext(Context(prec=..., traps=[InvalidOperation, Inexact, Rounded])) "
                   "before computing, or list the file in tools/check_repo.py DECIMAL_CONTEXT_ALLOWED with the reason")
DECIMAL_CONTEXT_ALLOWED = {
    "tools/upgrade_gate.py": "only builds Decimals from text and compares them, both exact in any context",
}
DECIMAL_TRAPS = {"Inexact", "Rounded"}
DECIMAL_UNTRAPPED = ("turns off or leaves out the Inexact or Rounded trap, so `decimal` can round without a word: "
                     "use a context that traps both")


def last_name(node: ast.AST) -> str:
    return node.id if isinstance(node, ast.Name) else node.attr if isinstance(node, ast.Attribute) else ""


def trapping_call(node: ast.AST, name: str) -> bool:
    """Whether `node` calls `name` with a literal `traps=` holding both."""
    return isinstance(node, ast.Call) and last_name(node.func) == name and any(
        k.arg == "traps" and isinstance(k.value, (ast.List, ast.Tuple, ast.Set))
        and DECIMAL_TRAPS <= {last_name(e) for e in k.value.elts} for k in node.keywords)


def trapping_names(nodes: list[ast.AST]) -> set[str]:
    """The plain names assigned a `Context` that traps both."""
    return {t.id for n in nodes if isinstance(n, (ast.Assign, ast.AnnAssign)) and n.value is not None
            and trapping_call(n.value, "Context")
            for t in (n.targets if isinstance(n, ast.Assign) else [n.target]) if isinstance(t, ast.Name)}


def trapping_context(args: list[ast.expr], named: set[str]) -> bool:
    return bool(args) and (trapping_call(args[0], "Context")
                           or (isinstance(args[0], ast.Name) and args[0].id in named))


def local_args(call: ast.Call) -> list[ast.expr]:
    return call.args or [k.value for k in call.keywords if k.arg == "ctx"]


def sets_decimal_traps(tree: ast.Module) -> bool:
    nodes = list(ast.walk(tree))
    named = trapping_names(nodes)
    called = {last_name(n.func) for n in nodes if isinstance(n, ast.Call)}

    def reached(node: ast.AST):
        """Every node under `node` outside the functions nothing calls by name."""
        for child in ast.iter_child_nodes(node):
            if isinstance(child, (ast.FunctionDef, ast.AsyncFunctionDef)) and child.name not in called:
                continue
            yield child
            yield from reached(child)

    flags = set()
    for n in reached(tree):
        if isinstance(n, ast.Call) and last_name(n.func) == "setcontext" and trapping_context(n.args, named):
            return True
        if isinstance(n, (ast.With, ast.AsyncWith)):
            for item in n.items:
                e = item.context_expr
                if isinstance(e, ast.Call) and last_name(e.func) == "localcontext" and (
                        trapping_context(local_args(e), named) or trapping_call(e, "localcontext")):
                    return True
        if isinstance(n, ast.Assign) and isinstance(n.value, ast.Constant) and n.value.value is True:
            for t in n.targets:
                if (isinstance(t, ast.Subscript) and isinstance(t.value, ast.Attribute) and t.value.attr == "traps"
                        and isinstance(t.value.value, ast.Call) and last_name(t.value.value.func) == "getcontext"):
                    flags.add(last_name(t.slice))
    return DECIMAL_TRAPS <= flags


def untraps_decimal(tree: ast.Module) -> list[int]:
    """The lines that drop or leave out one of the two traps, whether or not anything calls them."""
    nodes = list(ast.walk(tree))
    named = trapping_names(nodes)

    def drops(n: ast.AST) -> bool:
        if isinstance(n, ast.Assign):
            return isinstance(n.value, ast.Constant) and not n.value.value and any(
                isinstance(t, ast.Subscript) and last_name(t.value) == "traps" and last_name(t.slice) in DECIMAL_TRAPS
                for t in n.targets)
        if not isinstance(n, ast.Call):
            return False
        called = last_name(n.func)
        if called == "setcontext":
            return not trapping_context(n.args, named)
        if called == "localcontext":
            # A `traps=` here replaces the context's own.
            if any(k.arg == "traps" for k in n.keywords):
                return not trapping_call(n, "localcontext")
            return not trapping_context(local_args(n), named)
        return called == "clear_traps"

    return sorted(n.lineno for n in nodes if drops(n))


def check_decimal_context(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    # The repository's own list is stale only in a tree that holds this file (not in the self-tests' fixtures).
    if allowed is None:
        allowed = DECIMAL_CONTEXT_ALLOWED if "tools/check_repo.py" in files else {}
    errors, used = [], set()
    for f in files:
        if not f.endswith(".py"):
            continue
        source = read(f, cwd)
        if source is None:
            errors.append(f"{f}: cannot read it from the index, so the decimal context gate cannot check it")
            continue
        try:
            tree = parsed(source)
        except SyntaxError as e:
            errors.append(f"{f}:{e.lineno}: does not parse, so the decimal context gate cannot check it")
            continue
        if "decimal" not in source and source.isascii():
            continue  # an import names it in plain text (Python folds other letters into ASCII ones)
        lines = [n.lineno for n in statements(tree)
                 if (isinstance(n, ast.Import) and any(a.name == "decimal" for a in n.names))
                 or (isinstance(n, ast.ImportFrom) and n.module == "decimal" and n.level == 0)]
        if not lines:
            continue
        off = untraps_decimal(tree)
        if sets_decimal_traps(tree) and not off:
            continue
        if f in allowed:
            used.add(f)
            continue
        errors += [f"{f}:{n}: {DECIMAL_UNTRAPPED}" for n in off] or [f"{f}:{min(lines)}: {DECIMAL_CONTEXT}"]
    for f in sorted(set(allowed) - used):
        errors.append(f"{f}: a stale DECIMAL_CONTEXT_ALLOWED entry in tools/check_repo.py: the file is gone, imports "
                      "no decimal or traps already; remove the entry")
    return errors


def decimal_context_self_test() -> None:
    head = "from decimal import Context, Decimal, Inexact, Rounded, localcontext, setcontext\n"
    good = {
        "named.py": head + "EXACT = Context(prec=99, traps=[Inexact, Rounded])\ndef f():\n    setcontext(EXACT)\n"
                    "f()\n",
        "keyword.py": head + "EXACT = Context(traps=[Inexact, Rounded])\nwith localcontext(ctx=EXACT):\n    pass\n",
        "inline.py": "import decimal\ndecimal.setcontext(decimal.Context(traps=[decimal.Inexact, decimal.Rounded]))\n",
        "local.py": head + "with localcontext(traps=[Inexact, Rounded]):\n    pass\n",
        "current.py": "from decimal import Inexact, Rounded, getcontext\ngetcontext().traps[Inexact] = True\n"
                      "getcontext().traps[Rounded] = True\n",
        "none.py": "from fractions import Fraction\nimport json\n",
    }
    bad = {
        "bare.py": "from decimal import Decimal\nDecimal(1) / 3\n",
        "nested.py": "def f():\n    import decimal as d\n    return d.Decimal(1)\n",
        "unused.py": head + "EXACT = Context(prec=99, traps=[Inexact, Rounded])\n",
        "partial.py": head + "setcontext(Context(prec=99, traps=[Inexact]))\n",
        "other.py": head + "EXACT = Context(traps=[Inexact, Rounded])\nsetcontext(Context(prec=4000))\n",
        "unentered.py": head + "localcontext(traps=[Inexact, Rounded])\n",
        "half.py": "from decimal import Inexact, getcontext\ngetcontext().traps[Inexact] = True\n",
        "broken.py": "def (\n",
        "uncalled.py": head + "def f():\n    setcontext(Context(traps=[Inexact, Rounded]))\n",
        "outer.py": head + "def f():\n    def g():\n        setcontext(Context(traps=[Inexact, Rounded]))\n    g()\n",
        "attribute.py": head + "class A:\n    def f(self):\n        ctx = Context(traps=[Inexact, Rounded])\n"
                        "        setcontext(self.ctx)\nA().f()\n",
        "stored.py": head + "class A:\n    def f(self):\n        self.ctx = Context(traps=[Inexact, Rounded])\n"
                     "        setcontext(ctx)\nA().f()\n",
        "off.py": head + "EXACT = Context(traps=[Inexact, Rounded])\nsetcontext(EXACT)\nEXACT.traps[Inexact] = False\n",
        "offcurrent.py": head + "from decimal import getcontext\nsetcontext(Context(traps=[Inexact, Rounded]))\n"
                         "getcontext().traps[Rounded] = False\n",
        # Each installs a trapping context on line 3, then drops it on line 4.
        **{f"drop_{name}.py": head + "EXACT = Context(traps=[Inexact, Rounded])\nsetcontext(EXACT)\n" + last
           for name, last in (("set", "setcontext(Context(prec=9))\n"),
                              ("local", "with localcontext() as c:\n    pass\n"),
                              ("override", "with localcontext(EXACT, traps=[Inexact]):\n    pass\n"),
                              ("clear", "EXACT.clear_traps()\n"),
                              ("uncalled", "def f(): setcontext(Context())\n"))},
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        for name, body in (good | bad).items():
            (root / name).write_text(body)
        git("add", *good, *bad, cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_decimal_context(files, root, {})
        assert {e.partition(":")[0] for e in found} == set(bad), found
        for name in ("drop_set.py", "drop_local.py", "drop_override.py", "drop_clear.py", "drop_uncalled.py"):
            assert [e for e in found if e.startswith(name)] == [f"{name}:4: {DECIMAL_UNTRAPPED}"], (name, found)
        assert any(e.startswith("nested.py:2: ") for e in found), found
        assert f"off.py:4: {DECIMAL_UNTRAPPED}" in found and f"offcurrent.py:4: {DECIMAL_UNTRAPPED}" in found, found
        ghost = check_decimal_context([*files, "ghost.py"], root, {})
        assert any(e.startswith("ghost.py: cannot read") for e in ghost), ghost
        assert not [e for e in check_decimal_context(files, root, {"bare.py": "r"}) if e.startswith("bare.py")]
        for entry in ("named.py", "none.py", "gone.py"):
            stale = check_decimal_context(files, root, {entry: "r"})
            assert any(e.startswith(f"{entry}: a stale DECIMAL_CONTEXT_ALLOWED") for e in stale), stale


# "System reviews" in docs/status.md is the review log: its intro, the table and the "Next review" paragraph. Notes of
# finished work drifted into it twice (the 2026-12-24b and 2026-12-25g reviews); they belong in docs/status-history.md.
REVIEW_SECTION = "a paragraph under \"System reviews\" that is neither its intro, a table row nor the \"Next review\" " \
                 "paragraph: move notes of finished work to docs/status-history.md"


def review_section_errors(text: str, name: str = "docs/status.md") -> list[str]:
    """Known limit: a note glued to the end of the "Next review" paragraph reads as its continuation."""
    lines = [line.rstrip() for line in text.splitlines()]
    try:
        start = lines.index("## System reviews")
    except ValueError:
        # A renamed or missing heading would turn the gate off without a word.
        return [f"{name}: no \"## System reviews\" heading, so the review log gate cannot find its section"]
    errors, table_seen, previous_blank = [], False, True
    for n, line in enumerate(lines[start + 1:], start + 2):
        if line.startswith("## "):
            break
        if not line.strip():
            previous_blank = True
            continue
        if line.startswith("|"):
            table_seen, previous_blank = True, False
            continue
        if previous_blank or (table_seen and lines[n - 2].startswith("|")):
            # A new paragraph: before the table it is the intro, after it only "Next review" may stand.
            if table_seen and not line.startswith("Next review:"):
                errors.append(f"{name}:{n}: {REVIEW_SECTION}")
        previous_blank = False
    return errors


def check_review_section(files: list[str], cwd: Path) -> list[str]:
    if "docs/status.md" not in files:
        return []
    text = read("docs/status.md", cwd)
    if text is None:
        return ["docs/status.md: cannot read it from the index, so the review section gate cannot check it"]
    return review_section_errors(text)


def review_section_self_test() -> None:
    head = "# Status\n\n## System reviews\n\nIntro line.\nMore intro.\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n"
    tail = "\n## Routines\n\nAnything here.\n\nMore.\n"
    good = head + "Next review: due soon,\nsecond line.\n" + tail
    assert review_section_errors(good) == [], review_section_errors(good)
    bad = head + "Next review: due soon.\n\nHardening, a pass: notes.\nmore notes.\n" + tail
    assert review_section_errors(bad) == [f"docs/status.md:14: {REVIEW_SECTION}"], review_section_errors(bad)
    glued = head + "Next review: due soon.\n\nA note.\nB note.\n\nC note.\n" + tail
    assert len(review_section_errors(glued)) == 2, review_section_errors(glued)
    assert review_section_errors("# Status\n") == ["docs/status.md: no \"## System reviews\" heading, so the review "
                                                     "log gate cannot find its section"]
    assert review_section_errors(good.replace("## System reviews", "## System reviews  ")) == []
    glued_row = head.replace("| 1 | 2 |\n\n", "| 1 | 2 |\nHardening note.\n\n") + "Next review: x.\n" + tail
    assert review_section_errors(glued_row) == [f"docs/status.md:11: {REVIEW_SECTION}"], review_section_errors(glued_row)
    # Through the gate itself, as run() calls it: a stray paragraph and an unreadable file both fail.
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "docs").mkdir()
        (root / "docs/status.md").write_text(bad)
        git("add", "docs/status.md", cwd=root)
        assert check_review_section(["docs/status.md"], root) == [f"docs/status.md:14: {REVIEW_SECTION}"]
        # run() needs a whole repository; that it calls this gate is read from its source.
        import inspect

        assert "check_review_section(files, cwd)" in inspect.getsource(run), "run() must call check_review_section"
        git("rm", "-q", "--cached", "docs/status.md", cwd=root)
        assert check_review_section(["docs/status.md"], root) == [
            "docs/status.md: cannot read it from the index, so the review section gate cannot check it"]
    # A paragraph between table rows is refused too, and the next section's paragraphs are not this gate's.
    split = head.replace("| 1 | 2 |\n", "| 1 | 2 |\n\nStray.\n\n| 3 | 4 |\n") + "Next review: x.\n" + tail
    assert len(review_section_errors(split)) == 1, review_section_errors(split)


# Every setting the code reads is documented (#690): a `ZN_*` name in a string literal of a source file under
# `crates/`, `packages/` or `tools/zn-t/` must be named in docs/structure.md's settings subsection or CLAUDE.md's
# Commands, the other direction of check_guide_settings. Comments and markdown are not read: only quoted literals.
# Known limit: a name built at run time (concat!("ZN_", ...), a JS template literal) is not seen; none exists.
CODE_SETTING = re.compile(r"[\"'](ZN_[A-Z0-9_]*[A-Z0-9])[\"']")
CODE_SETTING_ROOTS = ("crates/", "packages/", "tools/zn-t/")
CODE_SETTING_SUFFIXES = (".rs", ".ts")


def code_settings_errors(sources: dict[str, str], known: str) -> list[str]:
    names = set(re.findall(r"\bZN_[A-Z0-9_]*[A-Z0-9]\b", known))
    errors = []
    for path, text in sorted(sources.items()):
        for m in finds(CODE_SETTING, text):
            if m.group(1) not in names:
                n = len(f"{text[:m.start()]}.".splitlines())
                errors.append(f"{path}:{n}: {m.group(1)} is read by the code but named in neither docs/structure.md's "
                              "settings nor CLAUDE.md's Commands; document it (a test or bench setting goes in the "
                              "\"Test and bench settings\" block)")
    return errors


def check_code_settings(files: list[str], cwd: Path) -> list[str]:
    sources = [f for f in files if f.startswith(CODE_SETTING_ROOTS) and f.endswith(CODE_SETTING_SUFFIXES)]
    if not sources:
        return []
    settings = settings_section(read("docs/structure.md", cwd) or "")
    if settings is None:
        return ["docs/structure.md: no `### Server and build settings` subsection to check the code's settings against"]
    known = settings + "\n" + (commands_section(read("CLAUDE.md", cwd) or "") or "")
    texts = {f: read(f, cwd) for f in sources}
    return [f"{f}: cannot read it from the index, so the code settings gate cannot check it"
            for f, text in texts.items() if text is None] \
        + code_settings_errors({f: text for f, text in texts.items() if text is not None}, known)


def code_settings_self_test() -> None:
    known = "ZN_LISTEN 1, ZN_FILTER_NODES 200\n"
    sources = {"a.rs": 'let x = var("ZN_LISTEN");\n// a comment naming `ZN_GONE` is not read\n',
               "b.ts": "const y = env['ZN_FILTER_NODES'];\nconst z = env[\"ZN_UNDOCUMENTED\"];\n",
               "c.rs": 'msg.starts_with("ZN-M152: ZN_NOT_A_LITERAL must be")\n'}
    found = code_settings_errors(sources, known)
    assert [e.split(" is ")[0] for e in found] == ["b.ts:2: ZN_UNDOCUMENTED"], found
    assert code_settings_errors({"d.rs": 'var("ZN_FILTER_NODE")\n'}, known), "a prefix of a known name is not known"
    import tempfile

    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "crates/zn-a/src").mkdir(parents=True)
        (root / "docs").mkdir()
        (root / "CLAUDE.md").write_text("# x\n## Commands\n```\nZN_FROM_COMMANDS 1\n```\n## Working\n")
        (root / "docs/structure.md").write_text("# s\n### Server and build settings\n```\nZN_FROM_STRUCTURE 1\n```\n"
                                                "## 8. Next\nZN_AFTER_SECTION\n")
        (root / "crates/zn-a/src/lib.rs").write_text('a("ZN_FROM_COMMANDS"); b("ZN_FROM_STRUCTURE");\n'
                                                     'c("ZN_AFTER_SECTION");\n')
        (root / "docs/note.rs").write_text('d("ZN_OUTSIDE_ROOTS");\n')
        git("add", "CLAUDE.md", "docs", "crates", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        found = check_code_settings(files, root)
        assert [e.split(" is ")[0] for e in found] == ["crates/zn-a/src/lib.rs:2: ZN_AFTER_SECTION"], found
        assert check_code_settings([*files, "crates/zn-a/src/ghost.rs"], root)[0].startswith(
            "crates/zn-a/src/ghost.rs: cannot read"), "an unreadable source fails"
        (root / "docs/structure.md").write_text("# s\n")
        git("add", "docs/structure.md", cwd=root)
        assert check_code_settings(files, root)[0].startswith("docs/structure.md: no `### Server and build"), \
            "a missing settings subsection fails"
    # run() needs a whole repository; that it calls this gate is read from its source.
    import inspect

    assert "check_code_settings(files, cwd)" in inspect.getsource(run), "run() must call check_code_settings"


# Vue's compiler is read through one wrapper (decisions 4.2 part 11.1; decisions 10's wrapper rule, for TypeScript): no
# tracked source file but those of VUE_IMPORT_ALLOWED imports, re-exports or requires `vue`, `vue/...` or `@vue/...`
# (the `vue` package re-exports the compilers). Comments are removed first; the import forms are `from`, `import`,
# a dynamic `import()`, `require()`, the call of a call's result (`createRequire(url)("vue")`) and any call whose one
# argument is the name (`const load = createRequire(url); load("vue")`). A package name as other data (the tool hash's
# `packageFolder(root, "@vue/compiler-dom")`, a test's fixture) is not an import. A name built at run time
# (`"v" + "ue"`) is not seen: the gate reads text, and review catches the rest.
# Each allowlist entry needs its reason, and an entry whose file no longer imports Vue fails as stale. The client and
# the Vite plugin add their entries when they land.
VUE_IMPORT_ALLOWED = {
    "packages/sdk/src/view-parse.ts": "the view parser's wrapper: zn-build reads views/ with Vue's template parser, and "
                                      "the file exports our own types only",
}
VUE_SOURCE = (".ts", ".mts", ".cts", ".js", ".mjs", ".cjs", ".vue")
VUE_CALL = re.compile(r"\)\s*\(\s*([\"'`])(@vue/[\w./-]*|vue(?:/[\w./-]*)?)\1"
                      r"|[\w$\]]\s*\(\s*([\"'`])(@vue/[\w./-]*|vue(?:/[\w./-]*)?)\3\s*\)")
VUE_IMPORT = "Vue is read only through its wrapper, packages/sdk/src/view-parse.ts (decisions 4.2 part 11.1)"


def vue_import_errors(sources: dict[str, str], allowed: dict[str, str]) -> list[str]:
    errors, importers = [], set()
    for path, text in sorted(sources.items()):
        # Both patterns name the package, and taking comments out joins no two words.
        code = without_c_comments(text) if "vue" in text else ""
        # Keyed by the specifier's opening quote, so an import form and its literal are one hit.
        hits = {m.start(1): m.group(2) for m in MODULE_SPECIFIER.finditer(code)
                if m.group(2) == "vue" or m.group(2).startswith(("vue/", "@vue/"))}
        hits.update({m.start(1) if m.group(1) else m.start(3): m.group(2) or m.group(4) for m in VUE_CALL.finditer(code)})
        if hits:
            importers.add(path)
        if path in allowed:
            continue
        for at, spec in sorted(hits.items()):
            errors.append(f"{path}:{code.count(chr(10), 0, at) + 1}: names {spec!r}: {VUE_IMPORT}; a new reader of Vue "
                          "goes in tools/check_repo.py VUE_IMPORT_ALLOWED with its reason")
    for path, reason in sorted(allowed.items()):
        if not reason.strip():
            errors.append(f"VUE_IMPORT_ALLOWED: {path} has no reason")
        if path not in importers:
            errors.append(f"VUE_IMPORT_ALLOWED: {path} is stale (not a tracked source that imports Vue); drop the entry")
    return errors


def check_vue_imports(files: list[str], cwd: Path) -> list[str]:
    sources = [f for f in files if f.endswith(VUE_SOURCE)]
    return vue_import_errors({f: t for f, t in read_many(sources, cwd).items() if t is not None}, VUE_IMPORT_ALLOWED)


def vue_imports_self_test() -> None:
    allowed = {"w.ts": "the wrapper"}
    sources = {
        "w.ts": 'import type * as Vue from "@vue/compiler-dom";\nconst v = createRequire(u)("@vue/compiler-dom");\n',
        "a.ts": 'import { parse } from "@vue/compiler-dom";\n',
        "b.ts": 'export { ref } from "vue";\n',
        "c.js": 'const x = require("vue/compiler-sfc");\n',
        "d.ts": 'const y = await import(\n  "@vue/compiler-core");\n',
        "e.ts": "const z = createRequire(import.meta.url)('@vue/shared');\n",
        "f.vue": '<script setup lang="ts">\nimport { computed } from "vue";\n</script>\n',
        "h.ts": 'const load = createRequire(u);\nconst k = load("vue");\nconst m = load( `@vue/compiler-sfc` );\n',
        "g.ts": '// import { parse } from "@vue/compiler-dom";\n/* require("vue") */\nconst ext = ".vue";\n'
                'const lib = "vuex"; const p = "my-vue/x"; const q = "@vuepress/x";\n'
                'const at = packageFolder(root, "@vue/compiler-dom"); pkg("dom", "vue", "1.0.0");\n'
                'ok(list.includes("@vue/compiler-core missing")); pkg("vue", "3.6.0");\n',
    }
    found = vue_import_errors(sources, allowed)
    assert [e.split(": names")[0] for e in found] == ["a.ts:1", "b.ts:1", "c.js:1", "d.ts:2", "e.ts:1", "f.vue:2", "h.ts:2", "h.ts:3"], found
    assert vue_import_errors({"w.ts": "const a = 1;\n"}, allowed) == [
        "VUE_IMPORT_ALLOWED: w.ts is stale (not a tracked source that imports Vue); drop the entry"]
    assert "VUE_IMPORT_ALLOWED: w.ts has no reason" in vue_import_errors(sources, {"w.ts": " "})
    assert vue_import_errors({}, {}) == []
    import inspect

    assert "check_vue_imports(files, cwd)" in inspect.getsource(run), "run() must call check_vue_imports"



# ── Dated dependency exceptions | #731 ──

# An exception in DEPENDENCIES.md is dated (its header: "exception (dated, with expiry)"; decisions 10): a row of a
# table with a Verdict column whose verdict starts with `exception` (EXCEPTION_VERDICT: in any case, after any
# punctuation, so `Exception (...)` and `**exception**` count too, #745) names its last day as "at most YYYY-MM-DD"
# in that cell, and fails from the next day (UTC), so every commit and CI run is red until the pin moves or the row is
# re-decided with a new date. An exception with no such date, or with a date that is not a day, fails at once: an
# exception without an end would never be looked at again. Dates elsewhere in a row (its purpose) are not read.
# Under EXCEPTION_WARN_DAYS before its last day, an exception prints a warning (never a failure), so a person renews
# or drops it before main turns red.
EXCEPTION_DATE = re.compile(r"\bat most (\d{4}-\d{2}-\d{2})\b")
EXCEPTION_VERDICT = re.compile(r"[\W_]*exception", re.I)
EXCEPTION_WARN_DAYS = 14


def table_cells(line: str) -> list[str]:
    """The cells of a markdown table row, split at each `|` not escaped as `\\|`."""
    return [c.strip() for c in re.split(r"(?<!\\)\|", line.strip())[1:-1]]


def dependency_exceptions(text: str, today: datetime.date, name: str = "DEPENDENCIES.md") -> tuple[list[str], list[str]]:
    """The errors and the warnings of the register `text` on `today`."""
    errors, warnings, verdict, tables = [], [], None, 0
    for n, line in enumerate(text.splitlines(), 1):
        if not line.startswith("|"):
            verdict = None
            continue
        cells = table_cells(line)
        if verdict is None:
            # A table's first row is its header; one without a Verdict column is not this gate's.
            verdict = cells.index("Verdict") if "Verdict" in cells else -1
            tables += verdict >= 0
            continue
        if verdict < 0 or set(line) <= set("|-: ") or verdict >= len(cells) \
                or not EXCEPTION_VERDICT.match(cells[verdict]):
            continue
        row = f"{name}:{n}: the exception for {cells[0]!r}"
        dates = EXCEPTION_DATE.findall(cells[verdict])
        if len(dates) != 1:
            errors.append(f"{row} names {len(dates)} last days in its verdict; write exactly one, \"at most YYYY-MM-DD\"")
            continue
        try:
            last = datetime.date.fromisoformat(dates[0])
        except ValueError:
            errors.append(f"{row} ends on {dates[0]}, which is not a day")
            continue
        left = (last - today).days
        if left < 0:
            errors.append(f"{row} ended on {last.isoformat()}: move the pin as its row says, or re-decide it with a new "
                          "date in decisions 10 and this row")
        elif left < EXCEPTION_WARN_DAYS:
            warnings.append(f"{row} ends on {last.isoformat()}, in {left} days: move the pin or re-decide it before "
                            "then, or every commit and CI run fails from the next day")
    if tables == 0:
        errors.append(f"{name}: no table with a Verdict column, so the dated exception gate cannot check it")
    return errors, warnings


def dependency_exception_errors(text: str, today: datetime.date) -> list[str]:
    return dependency_exceptions(text, today)[0]


def check_dependency_exceptions(files: list[str], cwd: Path, today: datetime.date | None = None) -> list[str]:
    if "DEPENDENCIES.md" not in files:
        return []
    text = read("DEPENDENCIES.md", cwd)
    if text is None:
        return ["DEPENDENCIES.md: cannot read it from the index, so the dated exception gate cannot check it"]
    errors, warnings = dependency_exceptions(text, today or datetime.datetime.now(datetime.UTC).date())
    for w in warnings:
        print(f"check_repo: warning: {w}", file=sys.stderr)
    return errors


def dependency_exceptions_self_test() -> None:
    head = "# D\n\n| Name | Ecosystem | Purpose | Verdict | Wrapper |\n|---|---|---|---|---|\n"
    rows = ("| a | npm 1 | used until at most 2020-01-01 \\| still | exception (until 2.0, at most 2027-03-31) | none |\n"
            "| b | npm 2 | at most 2000-01-01 here is purpose | adopt | none |\n")
    good = head + rows + "\n## Tools\n\n| Name | Verdict |\n|---|---|\n| c | exception (at most 2027-06-30) |\n"
    day = datetime.date.fromisoformat
    assert dependency_exception_errors(good, day("2027-03-31")) == [], "the last day itself passes"
    late = dependency_exception_errors(good, day("2027-04-01"))
    assert late == ["DEPENDENCIES.md:5: the exception for 'a' ended on 2027-03-31: move the pin as its row says, or "
                    "re-decide it with a new date in decisions 10 and this row"], late
    assert len(dependency_exception_errors(good, day("2027-07-01"))) == 2, "the second table is read too"
    undated = dependency_exception_errors(head + "| a | npm | p | exception (until 2.0) | none |\n", day("2026-01-01"))
    assert undated == ["DEPENDENCIES.md:5: the exception for 'a' names 0 last days in its verdict; write exactly one, "
                       "\"at most YYYY-MM-DD\""], undated
    twice = head + "| a | npm | p | exception (at most 2027-01-01, at most 2028-01-01) | none |\n"
    assert "names 2 last days" in dependency_exception_errors(twice, day("2026-01-01"))[0]
    bad = dependency_exception_errors(head + "| a | npm | p | exception (at most 2027-02-30) | none |\n", day("2026-01-01"))
    # The verdict is matched in any case after any punctuation: none of these escapes the gate, undated or late.
    for verdict in ("Exception (until 2.0)", "**exception** (until 2.0)", "_EXCEPTION_", "`exception`", "(exception)",
                    "> Exception"):
        undated = head + f"| a | npm | p | {verdict} | none |\n"
        assert "names 0 last days" in "".join(dependency_exception_errors(undated, day("2026-01-01"))), verdict
        late = head + f"| a | npm | p | {verdict} at most 2026-01-01 | none |\n"
        assert "ended on 2026-01-01" in "".join(dependency_exception_errors(late, day("2026-01-02"))), verdict
    assert dependency_exception_errors(head + "| a | npm | p | adopt, no exception | none |\n", day("2026-01-01")) == []
    assert bad == ["DEPENDENCIES.md:5: the exception for 'a' ends on 2027-02-30, which is not a day"], bad
    # Under 14 days before the last day a warning, never an error; 14 days before or more, nothing.
    assert dependency_exceptions(good, day("2027-03-17")) == ([], []), "14 days before: quiet"
    soon = dependency_exceptions(good, day("2027-03-18"))
    assert soon == ([], ["DEPENDENCIES.md:5: the exception for 'a' ends on 2027-03-31, in 13 days: move the pin or "
                         "re-decide it before then, or every commit and CI run fails from the next day"]), soon
    assert dependency_exceptions(good, day("2027-03-31"))[1][0].endswith("in 0 days: move the pin or re-decide it "
                                                                         "before then, or every commit and CI run "
                                                                         "fails from the next day")
    assert len(dependency_exceptions(good, day("2027-04-01"))[1]) == 0, "past its day: an error, no warning"
    assert len(dependency_exceptions(good, day("2027-06-20"))[1]) == 1, "the second table warns too"
    other = "| Name | Kind |\n|---|---|\n| a | exception (at most 2000-01-01) |\n"
    assert dependency_exception_errors(other, day("2026-01-01")) == [
        "DEPENDENCIES.md: no table with a Verdict column, so the dated exception gate cannot check it"]
    # Through the gate itself, as run() calls it: past the date it fails, and an unreadable file fails.
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "DEPENDENCIES.md").write_text(good)
        git("add", "DEPENDENCIES.md", cwd=root)
        import contextlib
        import io

        printed = io.StringIO()
        with contextlib.redirect_stderr(printed):
            assert check_dependency_exceptions(["DEPENDENCIES.md"], root, day("2027-03-31")) == []
        assert printed.getvalue().startswith("check_repo: warning: DEPENDENCIES.md:5: the exception for 'a' ends on "
                                             "2027-03-31, in 0 days"), printed.getvalue()
        assert len(check_dependency_exceptions(["DEPENDENCIES.md"], root, day("2027-04-01"))) == 1
        assert check_dependency_exceptions([], root, day("2099-01-01")) == []
        git("rm", "-q", "--cached", "DEPENDENCIES.md", cwd=root)
        assert check_dependency_exceptions(["DEPENDENCIES.md"], root) == [
            "DEPENDENCIES.md: cannot read it from the index, so the dated exception gate cannot check it"]
    import inspect

    assert "check_dependency_exceptions(files, cwd)" in inspect.getsource(run), \
        "run() must call check_dependency_exceptions"



# ── Clock bounds in TypeScript tests | #745 ──

# The clock-bound gate (CLOCK_BOUND) reads every tracked `*.test.ts` too, with the same two allowlists (keys
# "path::unit"). A unit is a `test(` or `it(` call, named by its title, or a `function` declaration, by its name; an
# assertion is `assert(`, `assert.ok(`, or an `assert.equal`, `strictEqual`, `deepEqual` or `deepStrictEqual(` whose
# first argument holds the comparison, with a measured duration on the smaller side of `<`, `<=`, `>`, `>=`.
# Measured: `performance.now() -` or `hrtime.bigint() -` (a monotonic clock, never a date), `process.hrtime(x)`, a
# subtraction of a start (a name a `const`, `let`, `var` or `=` of the unit took from a clock read), or a name taken
# from a measured value. `Date.now() - KEEP_MS` is a date, not a duration, and a clock read compared with a deadline
# (`Date.now() < deadline`) is a hang guard, as in Rust. Comments, strings, template literals and regular expression
# literals are blanked first; read from the formatter's layout: a comparison has a space on each side.
TS_CLOCK_READ = re.compile(r"\b(?:performance\s*\.\s*now|Date\s*\.\s*now|hrtime\s*\.\s*bigint)\s*\(\s*\)"
                           r"|\bprocess\s*\.\s*hrtime\s*\(\s*\)")
TS_MEASURED = re.compile(r"\b(?:performance\s*\.\s*now|hrtime\s*\.\s*bigint)\s*\(\s*\)\s*-(?![-=])"
                         r"|\bprocess\s*\.\s*hrtime\s*\(\s*[^)\s]")
TS_ASSERT = re.compile(r"(?<![\w$.])assert(?:\s*\.\s*(?:ok|equal|strictEqual|deepEqual|deepStrictEqual))?\s*\(")
TS_UNIT = re.compile(r"(?<![\w$.])(?:(?:test|it)\s*(?:\.\s*(?:only|skip|todo)\s*)?\("
                     r"|function\b\s*\*?\s*([A-Za-z_$][\w$]*)\s*(?:<[^>(]*>)?\s*\()")
TS_BINDING = re.compile(r"(?<![\w$.])(?:const|let|var)\s+([\w$\s,\[\]{}:<>|?.]+?)\s*(?<![=!<>])=(?![=>])"
                        r"|^[ \t]*([A-Za-z_$][\w$]*)\s*=(?![=>])", re.M)
TS_NAME = re.compile(r"(?<![\w$.])[A-Za-z_$][\w$]*")
# After one of these (or at the start), a `/` opens a regular expression literal; after an operand it divides.
TS_REGEX_AFTER = set("(,=:[!&|?{};+-*%<>~^")
TS_REGEX_WORDS = {"return", "typeof", "case", "do", "else", "in", "of", "new", "delete", "void", "throw", "instanceof",
                  "yield", "await"}


def blank_ts(code: str, comments: list[tuple[int, int]] | None = None, keep_substitutions: bool = False) -> str:
    """TypeScript with comments and string, template (their `${}` code too) and regular expression literals each
    turned into spaces, newlines kept, so offsets and line numbers stay true. An unterminated one runs to the end.
    `comments`, when given, gets each comment's (start, end): a reader that needs real comments only (not text
    inside a string or a template that looks like one) takes them from there (#761). With `keep_substitutions`, the
    code of a template's `${...}` stays (its own literals blanked) and only the template's text goes (#348)."""
    n = len(code)
    gone: list[tuple[int, int]] = []

    def template(i: int) -> int:
        """From just after an opening backtick to just after its closing one; with `keep_substitutions`, it blanks
        the template's text itself and leaves each `${...}` body as `scan` left it."""
        text_from = i
        while True:
            i = TS_TEMPLATE_TEXT.match(code, i).end()
            if code.startswith("${", i):
                if keep_substitutions:
                    gone.append((text_from, i + 2))
                i = scan(i + 2, True)
                if keep_substitutions:
                    gone.append((i - 1, i))
                text_from = i
                continue
            # The closing backtick, or the end (after a lone backslash).
            i = min(i + 1, n)
            if keep_substitutions:
                gone.append((text_from, i))
            return i

    def scan(i: int, to_brace: bool) -> int:
        """Code from `i` to the end, or to just after the `}` that closes a template's `${` when `to_brace`."""
        # `last` is what the code before `plain` ended with (ts_last); the code from `plain` to `i` is still to be read.
        depth, last, plain = 0, "", i
        stop = TS_STOP_IN_TEMPLATE if to_brace else TS_STOP
        while (m := stop.search(code, i)) is not None:
            at, c = m.start(), m.group(0)
            if c in "{}":
                if c == "}" and depth == 0:
                    return at + 1
                depth += 1 if c == "{" else -1
                i = at + 1
                continue
            if c == "/":
                comment = TS_COMMENT.match(code, at)
                if comment is not None:
                    last, plain = ts_last(code[plain:at], last), comment.end()
                    gone.append((at, plain))
                    if comments is not None:
                        comments.append((at, plain))
                    i = plain
                    continue
                before = ts_last(code[plain:at], last)
                literal = TS_REGEX.match(code, at) \
                    if before == "" or before in TS_REGEX_AFTER or before in TS_REGEX_WORDS else None
                if literal is None:
                    i = at + 1
                    continue
                end = literal.end()
                gone.append((at, end))
            elif c == "`":
                end = template(at + 1)
                gone.append((at, at + 1 if keep_substitutions else end))
            else:
                end = TS_STRING[c].match(code, at).end()
                gone.append((at, end))
            last, plain, i = '"', end, end
        return n

    scan(0, False)
    gone.sort()
    ranges: list[tuple[int, int]] = []
    for start, end in gone:
        if ranges and start < ranges[-1][1]:
            start = ranges[-1][1]  # inside one that is gone whole: a literal of a template's code
        if start < end:
            ranges.append((start, end))
    return blanked(code, tuple(ranges))


def ts_measured(expr: str, names: set[str], starts: set[str]) -> bool:
    expr = CLOCK_CONDITION.sub(" {", expr)
    if TS_MEASURED.search(expr):
        return True
    near = r"(?<![\w$.])"
    return any(re.search(rf"(?<![-+])-(?![-=])\s*{re.escape(s)}(?![\w$]|\s*\()", expr) for s in starts) \
        or any(re.search(rf"{near}{re.escape(m)}(?![\w$]|\s*\()", expr) for m in names)


def ts_measured_names(body: str) -> tuple[set[str], set[str]]:
    """The names of a unit taken from a measured duration, and its starts: names taken from a clock read."""
    names: set[str] = set()
    starts: set[str] = set()
    for m in TS_BINDING.finditer(body):
        expr = body[m.end():top_end(body, m.end(), ";")].strip()
        pattern = m.group(2) or split_top(m.group(1), ":")[0].strip()
        pairs = [(pattern, expr)]
        if pattern[:1] == "[" and expr[:1] == "[":
            left, right = split_top(pattern[1:-1], ","), split_top(expr[1:-1], ",")
            if len(left) == len(right):
                pairs = list(zip(left, right))
        for pattern, value in pairs:
            bound = set(TS_NAME.findall(split_top(pattern, ":")[0] if pattern[:1] not in "[{" else pattern))
            if ts_measured(value, names, starts):
                names |= bound
            elif TS_CLOCK_READ.search(value):
                starts |= bound
    return names, starts


def ts_clock_bounds(code: str, original: str) -> list[tuple[int, str, str]]:
    """(offset, unit, kind) of each assertion of an upper bound in blanked `code` of a test file whose text is
    `original`: kind `test` for a `test(` or `it(` unit (its title), `fn` for a function or the top level."""
    units: list[tuple[int, int, str, str]] = []
    for u in TS_UNIT.finditer(code):
        open_at = u.end() - 1
        if u.group(1):
            body_at = top_end(code, closing(code, open_at) + 1, "{;")
            if body_at >= len(code) or code[body_at] != "{":
                continue
            units.append((body_at, closing(code, body_at), u.group(1), "fn"))
        else:
            title = re.match(r"\s*([\"'`])((?:\\.|(?!\1).)*)\1", original[open_at + 1:])
            name = title.group(2) if title else f"test at line {code.count(chr(10), 0, open_at) + 1}"
            units.append((open_at, closing(code, open_at), name, "test"))
    found: dict[int, tuple[str, str]] = {}
    seen: dict[tuple[int, int], tuple[set[str], set[str]]] = {}
    for a in TS_ASSERT.finditer(code):
        inside = [u for u in units if u[0] < a.start() <= u[1]]
        start, end, unit, kind = max(inside) if inside else (0, len(code), "(top level)", "fn")
        if (start, end) not in seen:
            seen[(start, end)] = ts_measured_names(code[start:end + 1])
        names, starts = seen[(start, end)]
        condition = code[a.end():top_end(code, a.end(), ",")]
        if upper_bound(condition, names, lambda e, m: ts_measured(e, m, starts)):
            found[a.start()] = (unit, kind)
    return [(at, unit, kind) for at, (unit, kind) in sorted(found.items())]


def ts_clock_bounds_self_test() -> None:
    bad = ('test("a", () => { const t0 = performance.now(); run(); assert.ok(performance.now() - t0 < 100); });\n'
           'test("b", () => {\n  const start = Date.now();\n  const took = Date.now() - start;\n'
           '  assert.ok(took <= 2000, "slow");\n});\n'
           "test('c', () => { const [r, took] = [call(), performance.now() - s];\n"
           "  assert(took >= LOW && took < HIGH); });\n"
           'test("d", () => { assert.equal(LIMIT > process.hrtime.bigint() - begin, true); });\n'
           "function e(): void { const gap = process.hrtime(t); assert.ok(gap[0] < 2); }\n"
           'test("f", async () => {\n  let took;\n  took = performance.now() - s;\n'
           '  assert.strictEqual(took < D, true);\n});\n'
           'it("g", () => { const deadline = Date.now() + 5000; assert.ok(Date.now() - deadline < 0); });\n'
           'test(`h`, () => { const t0 = Date.now(); work(); const end = Date.now(); assert.ok(end - t0 < D); });\n')
    good = ('test("a", () => { assert.ok(performance.now() - t0 >= D); assert.ok(D <= performance.now() - t0); '
            'assert.ok(took > D, "a < b"); });\n'
            "// assert.ok(performance.now() - t0 < D);\n"
            'const T = "assert.ok(performance.now() - t0 < D)";\n'
            "const R = /assert.ok(performance.now() - t0 < D)[/'\\]]/u;\n"
            'const M = `${"`"} assert.ok(performance.now() - t0 < D) ${`${1}`}`;\n'
            'test("b", () => { while (performance.now() - t0 < D) { poll(); }\n'
            '  if (performance.now() - t0 > D) { fail(); } });\n'
            'test("c", () => { assert.ok(lstatSync(f).mtimeMs > Date.now() - KEEP_MS); '
            "const past = Date.now() - KEEP_MS; assert.ok(m > past); });\n"
            'test("d", () => { const took = performance.now() - t0; assert.ok(took >= D, `${took} < ${D}`); '
            "assert.ok(rows.length < 2); });\n"
            'test("e", () => { assert.ok(took < D); assert.ok(ms < 2000); assert.ok(x.took < D); '
            "const v: Array<number> = []; assert.ok(f<number>(performance.now() - t0)); });\n"
            'test("f", () => { const deadline = Date.now() + GONE_MS; assert.ok(Date.now() < deadline); '
            "const n = 10 / 2; const k = n / 5; assert.ok(n < 6); });\n")
    blank = blank_ts(good)
    assert len(blank) == len(good) and blank.count("\n") == good.count("\n"), "self-test: blank_ts keeps offsets"
    # Each real comment's span, line and block, never a string or template that looks like one (#761).
    spans: list[tuple[int, int]] = []
    sample = 'a(); // one\nconst s = "// no"; /* two */ const t = `/* no */`;\n'
    blank_ts(sample, spans)
    assert [sample[a:b] for a, b in spans] == ["// one", "/* two */"], spans
    assert "10 / 2" in blank and "n / 5" in blank and "assert.ok(performance" not in blank.split("\n", 2)[1], blank
    found = [(code_line(bad, at), unit, kind) for at, unit, kind in ts_clock_bounds(blank_ts(bad), bad)]
    assert found == [(1, "a", "test"), (5, "b", "test"), (8, "c", "test"), (9, "d", "test"), (10, "e", "fn"),
                     (14, "f", "test"), (16, "g", "test"), (17, "h", "test")], found
    assert ts_clock_bounds(blank, good) == [], ts_clock_bounds(blank, good)
    # Through the gate, as run() calls it: a test file's bound is refused, keyed by its title, and an entry covers it.
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "packages/a/test").mkdir(parents=True)
        (root / "packages/a/test/bad.test.ts").write_text(bad)
        (root / "packages/a/test/good.test.ts").write_text(good)
        (root / "packages/a/test/helper.ts").write_text(bad)
        (root / "Cargo.toml").write_text("[workspace]\nmembers = []\n")
        git("add", "Cargo.toml", "packages", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        errors = check_clock_bounds(files, root, {})
        assert len(errors) == 8 and all(e.startswith("packages/a/test/bad.test.ts:") for e in errors), errors
        assert errors[0] == f"packages/a/test/bad.test.ts:1: {CLOCK_BOUND} (test a)", errors[0]
        assert f"packages/a/test/bad.test.ts:10: {CLOCK_BOUND} (fn e)" in errors, errors
        listed = check_clock_bounds(files, root, {"packages/a/test/bad.test.ts::b": (1, "hang guard"),
                                                  "packages/a/test/good.test.ts::a": (1, "r")})
        assert not any(":5:" in e for e in listed) and len(listed) == 8, listed
        assert any(e.startswith("packages/a/test/good.test.ts::a: a stale") for e in listed), listed
        assert any("bad.test.ts:17: " + CLOCK_BOUND in e for e in run(root, staged=False)), "self-test: run skips it"


def code_line(code: str, at: int) -> int:
    return code.count("\n", 0, at) + 1



# ── The upgrade fixture's versions | #745 ──

# `.githooks/pre-commit` and `pnpm build:upgrade` (CI's frozen build) build the upgrade fixture one version folder
# at a time: a folder that is gone, cannot be listed or holds no version must fail them, never build nothing and pass.
# Both are run here as written: the hook's `fixture_versions` function, and the script with a stand-in `node` that
# records what it was asked to build.
def fixture_versions_self_test() -> None:
    repo = Path(__file__).resolve().parent.parent
    hook = (repo / ".githooks/pre-commit").read_text()
    function = re.search(r"^fixture_versions\(\) \{\n.*?^\}\n", hook, re.S | re.M)
    assert function, "self-test: .githooks/pre-commit has no fixture_versions function"
    assert re.search(r'^\s*versions="\$\(fixture_versions "\$root/spec/upgrade/fixture"\)" \|\| exit 1$', hook, re.M) \
        and re.search(r"for v in \$versions; do", hook) and "$(ls" not in hook.replace(function.group(0), ""), \
        "self-test: the hook builds the fixture's versions from fixture_versions, and lists nothing else with ls"
    script = shlex.split(json.loads((repo / "package.json").read_text())["scripts"]["build:upgrade"])
    assert script[:2] == ["sh", "-c"] and len(script) == 4, script
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        folder = root / "spec/upgrade/fixture"
        (root / "bin").mkdir()
        (root / "bin/node").write_text('#!/bin/sh\necho "$@" >> "$NODE_LOG"\n')
        (root / "bin/node").chmod(0o755)
        env = {**os.environ, "PATH": f"{root / 'bin'}:{os.environ.get('PATH', '')}", "NODE_LOG": str(root / "log")}

        def versions() -> subprocess.CompletedProcess[str]:
            return subprocess.run(["bash", "-c", f'set -euo pipefail\n{function.group(0)}fixture_versions "$1"', "t",
                                  str(folder)], capture_output=True, text=True, check=False)

        def build() -> subprocess.CompletedProcess[str]:
            (root / "log").write_text("")
            return subprocess.run([*script, "--frozen"], cwd=root, env=env, capture_output=True, text=True, check=False)

        gone, gone_build = versions(), build()
        assert gone.returncode != 0 and "cannot list" in gone.stderr, gone
        assert gone_build.returncode != 0 and "holds no version folder" in gone_build.stderr, gone_build
        folder.mkdir(parents=True)
        empty, empty_build = versions(), build()
        assert empty.returncode != 0 and "holds no version folder" in empty.stderr, empty
        assert empty_build.returncode != 0 and (root / "log").read_text() == "", empty_build
        for v in ("10", "2", "1"):
            (folder / v / "m").mkdir(parents=True)
        listed, built = versions(), build()
        assert listed.returncode == 0 and listed.stdout == "1\n2\n10\n", listed
        assert built.returncode == 0, built
        assert (root / "log").read_text().splitlines() == [
            f"packages/sdk/src/cli/zn-build.ts --frozen spec/upgrade/fixture/{v}/m/" for v in ("1", "2", "10")], \
            (root / "log").read_text()


# ── Test files keep their stdout | #756 ──

# Under `node --test` each test file runs in its own process and reports every test to the runner over that
# process's stdout. A test that replaces `process.stdout.write` (or `process.stderr.write`) to capture a command's
# output swallows any report still buffered, so the runner never counts that test, pass or fail: stamp.test.ts
# declared 14 tests and reported 13. Since a stream reaches a test under many names (an alias, a destructured
# binding, a cast, `process["stdout"]`), a `*.test.ts` may not assign to any member named `write`, `_write` or
# `_writev`: through `.name` (also `||=`, `&&=`, `??=`), a quoted computed key, or inside a destructuring or
# parenthesized target (`[s.write] = [f]`, `(s.write) = f`). Nor may it call `Reflect.set`, `Reflect.defineProperty`, `Object.defineProperty`,
# `defineProperties`, `mock.method` or `spyOn` with arguments that name `stdout` or `stderr` or a quoted writer name,
# or hand `stdout` or `stderr` to `Object.assign`, nor pass `Object.assign`, `Object.defineProperties`,
# `Object.defineProperty`, `Object.setPrototypeOf` or `Reflect.setPrototypeOf` (or a bare `assign`, taken from Object
# by destructuring; never another object's `.assign`) an object literal holding a writer key at its own top level or in
# a `...{ }` spread there: unquoted (`write:`, the shorthand `{ write }`, a method, accessor, async or generator
# method), quoted or computed (`["write"]`), so an alias handed over with the key is caught too (#761). A call whose
# target (first argument) is fresh (`{`, `[`, `new ...`) replaces nothing and passes, and so does a writer key nested
# in a value or a writer name as a value (#764); `Object.assign(config, { write: false })` is refused, since the
# gate cannot tell a config from a stream. Read on blanked code (comments, strings and templates are spaces), so a
# child script's text that writes to its own stdout passes. Blind spots: an object built first and handed over
# (`const o = { write }; Object.assign(s, o)`), `Object["assign"]`, an aliased `Object.assign`, a key held in a
# variable (`{ [k]: f }`), a target reached through a literal (`[process.stdout][0]`, `{ s: process.stdout }.s`),
# `new Proxy(...)`, `Object?.assign`, a parenthesised or conditional argument (`(c ? s : t)`, `({ write })`); the
# exact-count CI step ("every declared test reported") backs them up. No allowlist:
# capture through a writer the command takes, or run it in a child process.
TEST_STDOUT = ("a test replaces a stream's writer (process.stdout.write, stderr.write, a write, _write or _writev "
               "member), which swallows the test runner's own reports over the file's stdout: pass the command a "
               "writer or run it in a child process (#756)")
TEST_WRITER = r"(?:write|_write|_writev)(?![\w$])"
TEST_STDOUT_ASSIGN = re.compile(rf"\.\s*{TEST_WRITER}\s*(?:\?\?|\|\||&&)?=(?![=>])")
TEST_STDOUT_MEMBER = re.compile(rf"\.\s*{TEST_WRITER}(?!\s*\()")
TEST_STDOUT_KEY = re.compile(r"\[(\s*)\]\s*(?:\?\?|\|\||&&)?=(?![=>])")
TEST_STDOUT_QUOTED = re.compile(rf"^\s*([\"'`]){TEST_WRITER}\1\s*$")
TEST_STDOUT_DEFINE = re.compile(r"(?<![\w$])(?:Reflect\s*\.\s*(?:set|defineProperty)|defineProperty|defineProperties"
                                r"|method|spyOn)\s*\(")
TEST_STDOUT_NAMED = re.compile(rf"(?<![\w$])(?:stdout|stderr)(?![\w$])|([\"'`]){TEST_WRITER}\1")
# `Object.assign`, `Object.defineProperties`, `Object.defineProperty`, `Object.setPrototypeOf` or
# `Reflect.setPrototypeOf`, or a bare `assign` (taken from Object by destructuring); never another object's `.assign`.
TEST_STDOUT_OBJECT = re.compile(r"(?<![\w$])(?:(?:Object|Reflect)\s*\.\s*(?:assign|defineProperties|defineProperty"
                                r"|setPrototypeOf)|assign)\s*\(")
# A writer key at the start of an object literal's entry, read on the original text: a method (generic ones too),
# accessor, async or generator method, plain, shorthand, quoted or computed (`["write"]`) key. TEST_WRITER's own
# `(?![\w$])` keeps a longer name (`writer`) out, so nothing after the key is read.
TEST_STDOUT_ENTRY = re.compile(r"\s*(?:(?:get|set|async)\b\s*)?(?:\*\s*)?(\[\s*)?([\"'`]?)"
                               rf"{TEST_WRITER}\2(?(1)\s*\])")
TEST_STDOUT_HAND = re.compile(r"(?<![\w$])assign\s*\(\s*(?:(?<![\w$])process\s*\.\s*)?(?:stdout|stderr)(?![\w$])"
                              r"(?!\s*[.\[(])")

# Every form above names a writer or a stream, and blank_ts only takes words away, so a file without one has no match.
TEST_STDOUT_WORD = re.compile(r"write|stdout|stderr")


def top_level_parts(code: str, open_at: int, close_at: int) -> list[tuple[int, int]]:
    """The (start, end) of each comma-separated part between the bracket at `open_at` and its closing one at
    `close_at`, split only at the commas outside every inner bracket (`code` blanked, so every bracket counts)."""
    parts, depth, start = [], 0, open_at + 1
    for m in brackets_or(",").finditer(code, open_at + 1, close_at):
        k, c = m.start(), m.group(0)
        if c in "([{":
            depth += 1
        elif c in ")]}":
            depth -= 1
        elif c == "," and depth == 0:
            parts.append((start, k))
            start = k + 1
    parts.append((start, close_at))
    return parts


def literal_writer_key(text: str, code: str, open_at: int) -> bool:
    """Whether the object literal opening at `open_at` holds a writer key at its own top level, or in a `...{ }`
    spread there (one spread deep each): never a key of an object nested in a value. `code` is blanked; `text` is
    the original with only its comments blanked, so a quoted key reads as written and a comment hides nothing."""
    for a, b in top_level_parts(code, open_at, closing(code, open_at)):
        lead = len(code[a:b]) - len(code[a:b].lstrip())
        spread = re.match(r"\.\.\.\s*\{", code[a + lead:b])
        if spread and literal_writer_key(text, code, a + lead + spread.end() - 1):
            return True
        # A part starts after a `{` or `,` of code, so its first token is code or a string in key position.
        if TEST_STDOUT_ENTRY.match(text[a:b]):
            return True
    return False


def test_stdout_hits(original: str) -> list[int]:
    """The offsets in a test file's text where it replaces a stream's writer (see TEST_STDOUT)."""
    if not may_hold(TEST_STDOUT_WORD, original):
        return []
    comments: list[tuple[int, int]] = []
    code = blank_ts(original, comments)
    text = list(original)
    for a, b in comments:
        for k in range(a, b):
            if text[k] != "\n":
                text[k] = " "
    uncommented = "".join(text)
    hits = {m.start() for p in (TEST_STDOUT_ASSIGN, TEST_STDOUT_HAND) for m in p.finditer(code)}
    hits |= {m.start() for m in TEST_STDOUT_KEY.finditer(code)
             if TEST_STDOUT_QUOTED.match(original[m.start(1):m.end(1)])}
    hits |= {m.start() for m in TEST_STDOUT_DEFINE.finditer(code)
             if TEST_STDOUT_NAMED.search(original[m.end():closing(code, m.end() - 1)])}
    for m in TEST_STDOUT_OBJECT.finditer(code):
        before = code[:m.start()].rstrip()
        if not m.group(0).startswith(("Object", "Reflect")) and before.endswith("."):
            continue  # another object's own `.assign(`
        args = top_level_parts(code, m.end() - 1, closing(code, m.end() - 1))
        target = code[args[0][0]:args[0][1]].strip()
        # A fresh target (`{`, `[` or `new ...`) cannot be a stream that exists: nothing is replaced.
        if not target or target[0] in "{[" or re.match(r"new(?![\w$])", target):
            continue
        for a, b in args[1:]:
            lead = len(code[a:b]) - len(code[a:b].lstrip())
            if code[a + lead:a + lead + 1] == "{" and literal_writer_key(uncommented, code, a + lead):
                hits.add(m.start())
    # A destructuring or parenthesized target: an enclosing bracket that an `=` follows (`[s.write] = [f]`).
    members = list(TEST_STDOUT_MEMBER.finditer(code))
    groups, stack = [], []
    for m in brackets_or("").finditer(code) if members else ():
        k, c = m.start(), m.group(0)
        if c in "([{":
            stack.append(k)
        elif c in ")]}" and stack:
            groups.append((stack.pop(), k))
    for m in members:
        if any(a < m.start() < b and re.match(r"\s*=(?![=>])", code[b + 1:b + 8])
               for a, b in groups):
            hits.add(m.start())
    return sorted(hits)


def check_test_stdout(files: list[str], cwd: Path) -> list[str]:
    errors = []
    for f, original in read_many([f for f in files if f.endswith(TEST_FILE_SUFFIX)], cwd).items():
        # One finding per line, however many forms on it match.
        lines = sorted({code_line(original, at) for at in test_stdout_hits(original)})
        errors += [f"{f}:{line}: {TEST_STDOUT}" for line in lines]
    return errors


def test_stdout_self_test() -> None:
    import inspect
    bad = ("process.stdout.write = ((c: string) => true) as typeof process.stdout.write;\n"
           "  process.stderr.write = fake;\n"
           "globalThis.process.stdout.write=fake;\n"
           "const { stdout } = process; stdout.write = fake;\n"
           'process.stderr["write"] = fake;\n'
           "process . stdout . write ||= fake;\n"
           't.mock.method(process.stdout, "write", () => true);\n'
           "Object.defineProperty(process.stderr, 'write', { value: fake });\n"
           "Object.assign(stdout, { write: fake });\n"
           "spyOn( process.stdout , 'write');\n"
           "(process.stdout as any).write = fake;\n"
           "process.stdout!.write = fake;\n"
           "const s = process.stdout; s.write = fake;\n"
           "const { stdout: o } = process; o.write = fake;\n"
           'process["stdout"].write = fake;\n'
           'Reflect.set(process.stdout, "write", fake);\n'
           'Object.defineProperty(process, "stdout", { value: fakeStream });\n'
           "process.stdout._write = fake;\n"
           "[process.stdout.write] = [fake];\n"
           "child.stdout.write = fake;\n"
           "s._writev &&= fake;\n"
           "s[`_write`] = fake;\n"
           "({ a: o.write } = parts);\n"
           "Reflect.defineProperty(s, '_writev', { value: fake });\n"
           'mock.method(s, "write");\n'
           "(s.write) = fake;\n"
           "const t = process.stdout; Object.assign(t, { write: fake });\n"
           "Object.defineProperties(s, { write: { value: fake } });\n"
           "Object.assign(s, { write });\n"
           "Object.assign(s, { a: 1, _writev(c) { return true; } });\n"
           "Object.assign(s, { get _write() { return fake; } });\n"
           'Object.assign(s, { "write": fake });\n'
           # A generator method, setPrototypeOf, a bare assign taken from Object, a spread, a computed key, a
           # commented key, an async method, a later source, and an ambiguous `write: false` (#764).
           "Object.assign(s, { *write(c) {} });\n"
           "Object.setPrototypeOf(s, { write: fake });\n"
           "Reflect.setPrototypeOf(s, { _writev: fake });\n"
           "const { assign } = Object; assign(s, { write: fake });\n"
           "Object.assign(s, { a: 1, ...{ write: fake } });\n"
           'Object.assign(s, { ["write"]: fake });\n'
           "Object.assign(s, { /* c */ write: fake });\n"
           "Object.assign(s, { async _write(c) {} });\n"
           "Object.assign(s, {}, { write: fake });\n"
           "Object.assign(config, { write: false });\n"
           "Object.assign(s, { write<T>(c: T) { return true; } });\n")
    good = ("process.stdout.write(text);\n"
            "if (process.stdout.write === real) {}\n"
            "const write = process.stdout.write.bind(process.stdout);\n"
            "const out = { write: (t: string) => lines.push(t) };\n"
            "await main(argv, { out: (t) => o.push(t), err: (t) => e.push(t) });\n"
            "// process.stdout.write = fake;\n"
            'const script = "process.stdout.write = fake;";\n'
            "const code = `process.stderr.write = ${x};`;\n"
            "Object.assign(stdoutLines, { a: 1 });\n"
            "const stdout = spawnSync(cmd).stdout;\n"
            'rows["name"] = 1; rows["writer"] = 2;\n'
            "const [w] = [s.write];\n"
            "const writer = (t: string) => { lines.push(t); };\n"
            'Object.defineProperty(target, "name", { value: 1 });\n'
            "mock.method(clock, 'now');\n"
            "if (x.write == y) {}\n"
            "rewrite = 1; obj.writes = 2;\n"
            "Object.assign(opts, { writer: 1, rewrite: 2, writes });\n"
            "Object.defineProperties(o, { name: { value: 1 } });\n"
            "Object.assign(target, { out: (t) => write(t), err: write });\n"
            "Object.defineProperty(o, 'name', { value: 'overwrite' });\n"
            # Ordinary code the widened gate refused (#764): a quoted writer name as a value, a writer key deeper
            # than the literal's own top level, a fresh target, another object's `.assign`, a commented key.
            "Object.assign(target, { mode: 'write' });\n"
            "Object.assign(target, { run: () => { write(t); } });\n"
            "Object.assign(target, f(a, write(t)));\n"
            "Object.defineProperty(o, 'x', { value: () => { lines.push(1), write(2); } });\n"
            "Object.assign(out, { stream: new Writable({ write(chunk, enc, cb) { cb(); } }) });\n"
            "Object.defineProperty(s, 'x', { value: { write: fake } });\n"
            "Object.assign({}, base, { write: true });\n"
            "Object.assign([], { write: 1 });\n"
            "Object.assign(new Writable(), { write: fake });\n"
            "form.assign({ write: true });\n"
            "form . assign(s, { write: true });\n"
            'Object.assign(t, { label: "write", n: `_write` });\n'
            "Object.assign(t, { /* write: */ a: 1 });\n"
            "Object.assign(t, { writer, rewrite: 1, [key]: 2 });\n")
    every = list(range(1, len(bad.splitlines()) + 1))
    found = sorted({code_line(bad, at) for at in test_stdout_hits(bad)})
    assert found == every, found
    assert test_stdout_hits(good) == [], [code_line(good, at) for at in test_stdout_hits(good)]
    for line in bad.splitlines():
        assert test_stdout_hits(line + "\n"), f"self-test: missed alone: {line}"
    # Through the gate, as run() calls it: only `*.test.ts` files are read, each finding names its line.
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "packages/a/test").mkdir(parents=True)
        (root / "packages/a/test/bad.test.ts").write_text(bad)
        (root / "packages/a/test/good.test.ts").write_text(good)
        (root / "packages/a/test/child.ts").write_text(bad)
        (root / "Cargo.toml").write_text("[workspace]\nmembers = []\n")
        git("add", "Cargo.toml", "packages", cwd=root)
        errors = check_test_stdout(git("ls-files", cwd=root).splitlines(), root)
        assert errors == [f"packages/a/test/bad.test.ts:{n}: {TEST_STDOUT}" for n in every], errors
        assert any(e == f"packages/a/test/bad.test.ts:4: {TEST_STDOUT}" for e in run(root, staged=False)), \
            "self-test: run skips the gate"
    assert "check_test_stdout(files, cwd)" in inspect.getsource(run), "run() must call check_test_stdout"


# A note dated tomorrow: an agent wrote "As built (lead under autopilot, 2026-12-27" on 2026-12-26, in two pull
# requests in a row (#774, #781). An added line of a tracked document (a `.md` file at the top or under docs/,
# not docs/generated/) dates a note at most on the day it is committed. A note's date is the first thing in its
# parentheses, or follows `owner` or `lead` and a comma there: "(owner, 2026-12-15)", "(2026-12-24, #561", also
# when the line wraps right after the opening ("(lead under autopilot," and the date first on the next line).
# --staged reads today's local day. --base reads each added line of the branch's net diff (base...HEAD) against the
# committer day of the commit that added it (an amend or a rebase keeps the author day but not this one), in the
# commit's own time zone. Merge commits never date a line: CI's HEAD is GitHub's merge commit, dated the run day, and
# a branch's own merge of main is dated the day it is made, so the latest day of base..HEAD let every note through
# (#782 follow-up). A line no single commit added as it stands (a merge's conflict resolution) takes the latest day
# of the branch's own commits. A due date ("by 2027-01-09", "(until 2027-01-01)", "at most 2027-03-31") is no note's date and is not read.
NOTE_DATE = re.compile(r"\((?:(?:owner|lead)\b[^(),\n]{0,40}, )?(\d{4}-\d{2}-\d{2})\b")
# The opening of a note at the end of a line, so the next line's first date is its date.
NOTE_OPEN = re.compile(r"\((?:(?:owner|lead)\b[^(),\n]{0,40},)?\s*$")


def note_doc(path: str) -> bool:
    return path.endswith(".md") and ("/" not in path or path.startswith("docs/")) and not path.startswith(
        "docs/generated/")


def future_note_dates(added: list[tuple[str, str]], day: datetime.date) -> list[str]:
    """Every note date in `added` (file, line) later than `day`."""
    errors = []
    for f, line in added:
        for m in NOTE_DATE.finditer(line):
            try:
                dated = datetime.date.fromisoformat(m.group(1))
            except ValueError:
                continue
            if dated > day:
                errors.append(f"{f}: an added line dates a note {dated}, after {day}, the day it is committed: "
                              "date a note by `date +%F` on the day it is written")
    return errors


def added_doc_lines(diff: str) -> list[tuple[str, str]]:
    """The added lines of the tracked documents in a `git diff -U1` output, as (file, line). A line that follows a
    note's opening at the end of the line before it (context or added) comes with that opening in front."""
    added, at, before = [], None, None
    for line in diff.split("\n"):
        if line.startswith("+++ "):
            path = line[4:]
            at, before = (path[2:] if path.startswith("b/") and note_doc(path[2:]) else None), None
        elif line.startswith(("@@", "diff ", "--- ")):
            before = None
        elif at and line.startswith(("+", " ")):
            opening = NOTE_OPEN.search(before) if before is not None else None
            if line.startswith("+"):
                if opening:
                    head = opening.group(0).rstrip()
                    added.append((at, f"{head}{'' if head == '(' else ' '}{line[1:].lstrip()}"))
                else:
                    added.append((at, line[1:]))
            before = line[1:]
    return added


def check_note_dates(files: list[str], cwd: Path, staged: bool, base: str | None = None,
                     today: datetime.date | None = None) -> list[str]:
    del files  # the added lines come from the diff, not from the tree
    if not (staged or base):
        return []
    today = today or datetime.date.today()
    # Fixed prefixes and no external differ: `diff.noprefix` or `diff.mnemonicPrefix` would hide every file. A fixed
    # inter-hunk context too: a user's `diff.interHunkContext` would merge hunks and add their context lines.
    plain = ["-U1", "--inter-hunk-context=0", "--no-renames", "--no-color", "--no-ext-diff", "--no-textconv",
             "--src-prefix=a/", "--dst-prefix=b/"]
    # Only markdown files can hold a note (`note_doc`), so the diff and the log read nothing else: a branch commit's
    # other files (generated, binary or not UTF-8) are never decoded, and a long branch stays a small read.
    docs = ["--", "*.md"]
    try:
        diff = git("diff", "--cached" if staged else f"{base}...HEAD", *plain, *docs, cwd=cwd)
        log = "" if staged else git("log", "--no-merges", "-p", *plain, "--format=%x00%cd",
                                    "--date=format:%Y-%m-%d", f"{base}..HEAD", *docs, cwd=cwd)
    except (subprocess.CalledProcessError, UnicodeDecodeError):
        what = "the index" if staged else f"--base {base}"
        return [f"{what}: cannot diff it, so the note dates cannot be checked"]
    if staged:
        return future_note_dates(added_doc_lines(diff), today)
    # Each line a commit of the branch added, with the latest committer day of the commits that added it.
    added_on: dict[tuple[str, str], datetime.date] = {}
    days = []
    for part in log.split("\0")[1:]:
        stamp, _, patch = part.partition("\n")
        days.append(day := datetime.date.fromisoformat(stamp.strip()))
        for line in added_doc_lines(patch):
            added_on[line] = max(day, added_on.get(line, day))
    latest = max(days, default=today)
    errors = []
    for line in added_doc_lines(diff):
        errors += future_note_dates([line], added_on.get(line, latest))
    return errors


def note_dates_self_test() -> None:
    day = datetime.date(2026, 12, 26)
    flagged = ["As built (lead under autopilot, 2026-12-27, each choice", "(owner, 2026-12-27)", "(2026-12-27, #561",
               "(lead decision, 2027-01-02)", "(owner, 2026-12-15) and (lead, 2026-12-27)"]
    passed = ["(lead under autopilot, 2026-12-26, a choice", "(owner, 2026-12-15)", "due by 2027-01-09",
              "(until 2027-01-01)", "(until Vue 3.6.0 is released, at most 2027-03-31)",
              '(decisions 10, "Vue 3.6": ends 2027-03-31)', "| 2026-12-27 | a table cell |", "(2026-13-45)",
              "(owner, 2026-12-26, Q4)", "(lead under autopilot, 2026-12-26 and 2027-01-09 due)"]
    for line in flagged:
        assert len(future_note_dates([("docs/a.md", line)], day)) == 1, line
    for line in passed:
        assert future_note_dates([("docs/a.md", line)], day) == [], line
    diff = ("+++ b/docs/decisions.md\n@@ -1 +1 @@\n-(owner, 2026-12-28)\n+(owner, 2026-12-27)\n"
            "+++ b/docs/generated/code-map.md\n+(2026-12-27)\n+++ b/crates/a/x.rs\n+(2026-12-27)\n"
            "+++ /dev/null\n+(2026-12-27)\n+++ b/CLAUDE.md\n+(lead, 2026-12-27)\n+++ b/a/README.md\n+(2026-12-27)\n")
    assert added_doc_lines(diff) == [("docs/decisions.md", "(owner, 2026-12-27)"), ("CLAUDE.md", "(lead, 2026-12-27)")]
    # A wrapped note: the opening on the line before (context or added), the date first on the added line.
    wrapped = ("+++ b/docs/a.md\n@@ -1,2 +1,3 @@\n As built (lead under autopilot,\n+  2026-12-27, a choice\n"
               "+text (\n+2026-12-27, #561\n-(lead,\n+  2026-12-27 is not after a removed line\n"
               "@@ -9 +9 @@\n+2026-12-27 after a new hunk\n")
    lines = added_doc_lines(wrapped)
    assert lines[:2] == [("docs/a.md", "(lead under autopilot, 2026-12-27, a choice"), ("docs/a.md", "text (")], lines
    assert [len(future_note_dates([line], day)) for line in lines] == [1, 0, 1, 0, 0], lines
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "docs").mkdir()

        def commit(text: str, when: str, authored: str | None = None) -> None:
            (root / "docs/a.md").write_text(text)
            git("add", "docs/a.md", cwd=root)
            dates = {"GIT_COMMITTER_DATE": when, "GIT_AUTHOR_DATE": authored or when}
            subprocess.run(["git", "-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com",
                            "commit", "-q", "-m", "c"], cwd=root, check=True, capture_output=True,
                           env={**os.environ, **dates})

        commit("start\n", "2026-12-20T10:00:00+05:30")
        git("branch", "base", cwd=root)
        # Staged: today's day decides.
        (root / "docs/a.md").write_text("start\n(lead, 2026-12-27)\n")
        git("add", "docs/a.md", cwd=root)
        assert len(check_note_dates([], root, True, today=day)) == 1
        assert check_note_dates([], root, True, today=datetime.date(2026, 12, 27)) == []
        assert check_note_dates([], root, False, today=day) == [], "no diff to read without --staged or --base"
        # Base: each added line against the committer day of the commit that added it, in the commit's own zone.
        # 23:30 on the 26th at +05:30 adds a note dated the 27th: flagged, whatever today is.
        commit("start\n(lead, 2026-12-27)\n", "2026-12-26T23:30:00+05:30")
        assert len(check_note_dates([], root, False, "base", today=datetime.date(2027, 1, 5))) == 1
        # A later commit does not excuse the line an earlier one added.
        commit("start\n(lead, 2026-12-27)\nmore\n", "2026-12-27T00:30:00+05:30")
        assert len(check_note_dates([], root, False, "base", today=day)) == 1
        # Rewriting the line clears it, so a fix needs no rebase. 00:30 on the 27th at +05:30 is the 26th in UTC,
        # and it is read as the 27th, the day the writer saw: a note dated D in a commit dated D passes.
        commit("start\n(lead, 2026-12-27) again\nmore\n", "2026-12-27T00:30:00+05:30")
        assert check_note_dates([], root, False, "base", today=day) == []
        assert "cannot diff it" in check_note_dates([], root, False, "nowhere", today=day)[0]
        # An amend keeps the author day: the committer day decides.
        commit("start\n(lead, 2026-12-28)\n", "2026-12-28T09:00:00+05:30", authored="2026-12-20T10:00:00+05:30")
        assert check_note_dates([], root, False, "base", today=day) == []
        # A user's diff settings change nothing.
        git("config", "diff.noprefix", "true", cwd=root)
        commit("start\n(lead, 2026-12-29)\n", "2026-12-28T09:00:00+05:30")
        assert len(check_note_dates([], root, False, "base", today=day)) == 1
        git("config", "diff.noprefix", "false", cwd=root)
        git("config", "diff.mnemonicPrefix", "true", cwd=root)
        assert len(check_note_dates([], root, False, "base", today=day)) == 1
        git("config", "diff.mnemonicPrefix", "false", cwd=root)
        # A merge commit dated the next day (CI's merge of main, or the branch's own) dates no line: the note
        # dated the 29th, added on the 28th, stays flagged behind it.
        branch = git("rev-parse", "--abbrev-ref", "HEAD", cwd=root).strip()
        git("checkout", "-q", "-b", "side", "base", cwd=root)
        (root / "b.txt").write_text("side\n")
        git("add", "b.txt", cwd=root)
        when = {"GIT_COMMITTER_DATE": "2026-12-28T10:00:00+05:30", "GIT_AUTHOR_DATE": "2026-12-28T10:00:00+05:30"}
        ident = ["git", "-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com"]
        subprocess.run([*ident, "commit", "-q", "-m", "side"], cwd=root, check=True, capture_output=True,
                       env={**os.environ, **when})
        git("checkout", "-q", branch, cwd=root)
        merged = {"GIT_COMMITTER_DATE": "2026-12-29T09:00:00+05:30", "GIT_AUTHOR_DATE": "2026-12-29T09:00:00+05:30"}
        subprocess.run([*ident, "merge", "-q", "--no-ff", "-m", "merge", "side"], cwd=root, check=True,
                       capture_output=True, env={**os.environ, **merged})
        assert len(check_note_dates([], root, False, "base", today=datetime.date(2026, 12, 29))) == 1
        # A line only a merge wrote (its conflict resolution) takes the latest day of the branch's own commits, the
        # 28th, never the merge's: rewritten in a commit of its own day, it passes.
        commit("start\n", "2026-12-28T11:00:00+05:30")
        git("checkout", "-q", "side", cwd=root)
        (root / "b.txt").write_text("side 2\n")
        git("add", "b.txt", cwd=root)
        subprocess.run([*ident, "commit", "-q", "-m", "side 2"], cwd=root, check=True, capture_output=True,
                       env={**os.environ, **when})
        git("checkout", "-q", branch, cwd=root)
        subprocess.run([*ident, "merge", "-q", "--no-ff", "--no-commit", "side"], cwd=root, check=True,
                       capture_output=True, env={**os.environ, **merged})
        (root / "docs/a.md").write_text("start\n(lead, 2026-12-29) resolved\n")
        git("add", "docs/a.md", cwd=root)
        subprocess.run([*ident, "commit", "-q", "-m", "merge 2"], cwd=root, check=True, capture_output=True,
                       env={**os.environ, **merged})
        assert len(check_note_dates([], root, False, "base", today=datetime.date(2026, 12, 29))) == 1
        commit("start\n(lead, 2026-12-29) rewritten\n", "2026-12-29T10:00:00+05:30")
        assert check_note_dates([], root, False, "base", today=datetime.date(2026, 12, 29)) == []
        # A line added again by a later commit takes that commit's day: added on the 29th, dropped, added again on
        # the 30th, its note dated the 30th passes.
        commit("start\n(lead, 2026-12-30) twice\n", "2026-12-29T11:00:00+05:30")
        commit("start\n", "2026-12-29T12:00:00+05:30")
        commit("start\n(lead, 2026-12-30) twice\n", "2026-12-30T09:00:00+05:30")
        assert check_note_dates([], root, False, "base", today=datetime.date(2026, 12, 30)) == []
        # A wrapped note: the date line added under an opening already there is dated by its own commit.
        commit("start\nAs built (lead under autopilot,\n", "2026-12-30T10:00:00+05:30")
        commit("start\nAs built (lead under autopilot,\n  2026-12-31, a choice\n", "2026-12-30T11:00:00+05:30")
        assert len(check_note_dates([], root, False, "base", today=datetime.date(2026, 12, 31))) == 1
        commit("start\nAs built (lead under autopilot,\n  2026-12-30, a choice\n", "2026-12-30T12:00:00+05:30")
        assert check_note_dates([], root, False, "base", today=datetime.date(2026, 12, 31)) == []
        # A branch commit's file that is not markdown and not UTF-8, added and then removed, is never read.
        (root / "latin.txt").write_bytes(b"caf\xe9 (lead, 2027-01-09)\n")
        git("add", "latin.txt", cwd=root)
        subprocess.run([*ident, "commit", "-q", "-m", "latin"], cwd=root, check=True, capture_output=True,
                       env={**os.environ, **merged})
        git("rm", "-q", "latin.txt", cwd=root)
        subprocess.run([*ident, "commit", "-q", "-m", "drop latin"], cwd=root, check=True, capture_output=True,
                       env={**os.environ, **merged})
        assert check_note_dates([], root, False, "base", today=datetime.date(2026, 12, 31)) == []
    import inspect

    assert "check_note_dates(files, cwd, staged, base)" in inspect.getsource(run), "run() must call check_note_dates"



# ── Test-only features forwarded through [features] | #675 ──

def forwarded_test_only(crates: set[str], cwd: Path) -> dict[str, dict[str, str]]:
    """`TEST_ONLY_FEATURES` grown by every feature of a workspace crate whose `[features]` list turns one on: another
    crate's through a dependency key (`zn-jobs/test-pass`, `jobs?/test-pass`, a renamed or inherited entry), or one
    of its own (`deep = ["pass"]`), to a fixed point. Each crate's features map to the test-only feature they reach,
    as `<crate>/<feature>`, so a normal build that turns the forwarding feature on is refused like the feature."""
    shared = tomllib.loads(read("Cargo.toml", cwd) or "").get("workspace", {}).get("dependencies", {})
    found = {name: {f: f"{name}/{f}" for f in sorted(features)} for name, features in TEST_ONLY_FEATURES.items()}
    manifests = []
    for d in sorted(crates):
        data = tomllib.loads(read(f"{d}/Cargo.toml", cwd) or "")
        names = {key: real_name(key, spec, shared) for table in dependency_tables(data) for key, spec in table.items()}
        own = data.get("package", {}).get("name", "")
        features = {k: v for k, v in data.get("features", {}).items() if isinstance(v, list)}
        manifests.append((own, names, features))
    grown = True
    while grown:
        grown = False
        for own, names, features in manifests:
            mine = found.setdefault(own, {})
            for feature, values in features.items():
                if feature in mine:
                    continue
                for value in values:
                    if not isinstance(value, str):
                        continue
                    dep, slash, wanted = value.partition("/")
                    reached = found.get(names.get(dep.rstrip("?"), ""), {}).get(wanted) if slash else mine.get(dep)
                    if reached is not None:
                        mine[feature] = reached
                        grown = True
                        break
    return found


def forwards(name: str, feature: str, test_only: dict[str, dict[str, str]]) -> str:
    """`, which turns on <crate>/<feature>` when `feature` of `name` is test-only by forwarding one, else nothing."""
    reached = test_only.get(name, {}).get(feature, f"{name}/{feature}")
    return "" if reached == f"{name}/{feature}" else f", which turns on {reached}"


def test_only_forward_self_test() -> None:
    manifests = {
        # Forwards through an optional, a renamed and an inherited renamed key, and through its own feature.
        "zn-f": '[package]\nname = "zn-f"\n\n[dependencies]\nzn-jobs = { path = "../zn-jobs", optional = true }\n'
                'db = { path = "../zn-sql", package = "zn-sql" }\nsrv = { workspace = true }\n\n'
                '[features]\npass = ["zn-jobs?/test-pass"]\ndeep = ["pass"]\nmeter = ["db/meter"]\n'
                'clock = ["srv/test-clock"]\nplain = ["dep:zn-jobs", "zn-jobs/other"]\n',
        # Turns zn-f's forwards on in a normal dependency (refused), and in dev-dependencies (allowed).
        "zn-g": '[package]\nname = "zn-g"\n\n[dependencies]\nzn-f = { path = "../zn-f", features = ["deep", "plain"] }\n'
                "[target.'cfg(unix)'.dependencies]\nzn-f = { path = \"../zn-f\", features = [\"meter\"] }\n\n"
                '[dev-dependencies]\nzn-f = { path = "../zn-f", features = ["pass", "clock"] }\n\n'
                '[features]\ntwo = ["zn-f/clock"]\n',
        # Read before zn-g, whose feature it forwards: found on a later pass.
        "zn-e": '[package]\nname = "zn-e"\n\n[dependencies]\nzn-g = { path = "../zn-g" }\n\n'
                '[features]\nfar = ["zn-g/two"]\n',
        # A default that forwards a test-only feature is on in every normal build.
        "zn-h": '[package]\nname = "zn-h"\n\n[dependencies]\nzn-e = { path = "../zn-e" }\n\n'
                '[features]\ndefault = ["zn-e/far"]\n',
        # Inherited renamed entries: a forward, the switch itself and zn-testkit, each refused in a normal build.
        "zn-i": '[package]\nname = "zn-i"\n\n[dependencies]\nff = { workspace = true, features = ["pass"] }\n'
                'srv = { workspace = true, features = ["test-clock"] }\nkit = { workspace = true }\n',
        # zn-testkit is only ever a dev-dependency: what it turns on reaches no normal build.
        TESTKIT: f'[package]\nname = "{TESTKIT}"\n\n[dependencies]\nzn-f = {{ path = "../zn-f", features = ["deep"] }}\n\n'
                 '[features]\ndefault = ["zn-f/pass"]\n',
    }
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "Cargo.toml").write_text('[workspace]\nmembers = ["crates/*"]\n\n[workspace.dependencies]\n'
                                         'srv = { path = "crates/zn-server", package = "zn-server" }\n'
                                         'zn-f = { path = "crates/zn-f", features = ["meter"] }\n'
                                         'ff = { path = "crates/zn-f", package = "zn-f" }\n'
                                         'kit = { path = "crates/zn-testkit", package = "zn-testkit" }\n')
        for name, body in manifests.items():
            (root / f"crates/{name}").mkdir(parents=True)
            (root / f"crates/{name}/Cargo.toml").write_text(body)
        git("add", ".", cwd=root)
        files = git("ls-files", cwd=root).splitlines()
        crates, _ = rust_crates(files, root)
        test_only = forwarded_test_only(crates, root)
        assert test_only["zn-f"] == {"pass": "zn-jobs/test-pass", "deep": "zn-jobs/test-pass", "meter": "zn-sql/meter",
                                     "clock": "zn-server/test-clock"}, test_only["zn-f"]
        assert test_only["zn-g"] == {"two": "zn-server/test-clock"}, test_only["zn-g"]
        assert test_only["zn-e"] == {"far": "zn-server/test-clock"}, test_only["zn-e"]
        assert test_only["zn-h"] == {"default": "zn-server/test-clock"}, test_only["zn-h"]
        found = check_test_only(files, root)
        assert found == [
            "crates/zn-g/Cargo.toml: zn-f feature 'deep' only in dev-dependencies (or through zn-testkit), which turns "
            "on zn-jobs/test-pass",
            "crates/zn-g/Cargo.toml: zn-f feature 'meter' only in dev-dependencies (or through zn-testkit), which turns "
            "on zn-sql/meter",
            "crates/zn-h/Cargo.toml: [features] default turns on zn-server/test-clock, a test-only feature, in every "
            "normal build; forward it from a feature only dev-dependencies turn on",
            "crates/zn-i/Cargo.toml: zn-f feature 'pass' only in dev-dependencies (or through zn-testkit), which turns "
            "on zn-jobs/test-pass",
            "crates/zn-i/Cargo.toml: zn-server feature 'test-clock' only in dev-dependencies (or through zn-testkit)",
            "crates/zn-i/Cargo.toml: zn-testkit only as a dev-dependency",
            "Cargo.toml: [workspace.dependencies] zn-f feature 'meter' reaches normal builds; set it only in a crate's "
            "dev-dependencies, which turns on zn-sql/meter",
        ], found



# ── the SDK's schema copies | #340 ──

# The SDK ships the JSON schemas it checks every manifest against in its own folder (docs/decisions.md 4 "Modules"):
# each spec/*.schema.json has a byte-identical copy there and the folder holds nothing else, both read from the
# index, so a schema changed in a commit without its copy (a Rust contract change, say) fails before it is pushed.
# packages/sdk/test/schema-copies.test.ts holds the same rule.
SCHEMA_SOURCE = "spec/"
SCHEMA_COPIES = "packages/sdk/schema/"


def check_schema_copies(files: list[str], cwd: Path) -> list[str]:
    sources = {f[len(SCHEMA_SOURCE):] for f in files
               if f.startswith(SCHEMA_SOURCE) and f.endswith(".schema.json") and "/" not in f[len(SCHEMA_SOURCE):]}
    copies = {f[len(SCHEMA_COPIES):] for f in files if f.startswith(SCHEMA_COPIES)}
    # Both sides empty (a moved folder, a renamed constant) would read as equal: the SDK always ships some schema.
    errors = [] if copies else [f"{SCHEMA_COPIES} holds no schema: the SDK ships copies of {SCHEMA_SOURCE}*.schema.json"]
    for name in sorted(sources | copies):
        if name not in copies:
            errors.append(f"{SCHEMA_SOURCE}{name} has no copy in {SCHEMA_COPIES}: cp {SCHEMA_SOURCE}{name} {SCHEMA_COPIES}")
        elif name not in sources:
            errors.append(f"{SCHEMA_COPIES}{name} is not a copy of a {SCHEMA_SOURCE}*.schema.json: remove it, or add its "
                          "source")
        elif read(f"{SCHEMA_SOURCE}{name}", cwd) != read(f"{SCHEMA_COPIES}{name}", cwd):
            errors.append(f"{SCHEMA_COPIES}{name} differs from {SCHEMA_SOURCE}{name}: cp {SCHEMA_SOURCE}{name} "
                          f"{SCHEMA_COPIES}")
    return errors


def schema_copies_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "spec" / "vectors").mkdir(parents=True)
        (root / "packages" / "sdk" / "schema").mkdir(parents=True)
        for name, body in (("a.schema.json", "{}\n"), ("b.schema.json", "{\"x\": 1}\n")):
            (root / "spec" / name).write_text(body)
            (root / "packages" / "sdk" / "schema" / name).write_text(body)
        (root / "spec" / "vectors" / "c.schema.json").write_text("{}\n")
        (root / "spec" / "tsconfig.json").write_text("{}\n")
        git("add", ".", cwd=root)
        assert check_schema_copies(git("ls-files", cwd=root).splitlines(), root) == [], "equal copies pass"
        (root / "packages" / "sdk" / "schema" / "b.schema.json").write_text("{\"x\": 2}\n")
        git("add", ".", cwd=root)
        found = check_schema_copies(git("ls-files", cwd=root).splitlines(), root)
        assert found == ["packages/sdk/schema/b.schema.json differs from spec/b.schema.json: cp spec/b.schema.json "
                         "packages/sdk/schema/"], found
        (root / "packages" / "sdk" / "schema" / "b.schema.json").write_text("{\"x\": 1}\n")
        (root / "spec" / "d.schema.json").write_text("{}\n")
        (root / "packages" / "sdk" / "schema" / "e.json").write_text("{}\n")
        git("add", ".", cwd=root)
        found = check_schema_copies(git("ls-files", cwd=root).splitlines(), root)
        assert found == ["spec/d.schema.json has no copy in packages/sdk/schema/: cp spec/d.schema.json "
                         "packages/sdk/schema/",
                         "packages/sdk/schema/e.json is not a copy of a spec/*.schema.json: remove it, or add its "
                         "source"], found
        assert check_schema_copies([], root) == ["packages/sdk/schema/ holds no schema: the SDK ships copies of "
                                                 "spec/*.schema.json"], "both sides empty fails"


# ── status lines read as merged | #348 RO6 ──

# A status line written "in review" goes stale the moment its pull request merges: main went red after #788 merged
# with docs/status-detail.md saying "In review as PR #788", and #794 then added "is in review" to docs/status.md,
# which STATUS_IN_REVIEW (`check_status_rows`) misses for want of a PR number. So an ADDED line of the status files
# never says "in review" (word-bounded, any case, any white space between the words, also wrapped from one added
# line to the next, and through markdown emphasis: `*` and `_` are dropped first): it reads as it will once merged.
# "found in review", "fixed in review", "caught in review" and "raised in review" stay true after the merge and
# pass. Like `check_note_dates`, only the diff is read (--staged: the index; --base: base...HEAD), so a line already
# on main is never refused; a full run checks nothing. Also like it, --staged on a merge with conflicts reads the
# index as git shows it (the resolution's added lines), and nothing more.
STATUS_REVIEW_FILES = ("docs/status.md", "docs/status-detail.md")
STATUS_REVIEW = re.compile(r"\b(?:(?P<true>found|fixed|caught|raised)\s+)?(?P<hit>in\s+review)\b", re.IGNORECASE)
STATUS_REVIEW_FIX = "status lines read as they will after the merge: say 'in #N' or 'merged in #N'"
HUNK_NEW_START = re.compile(r"^@@ -\d+(?:,\d+)? \+(\d+)(?:,\d+)? @@")


def added_status_lines(diff: str) -> list[tuple[str, int, str]]:
    """The added lines of the status files in a `git diff -U0` output, as (file, line number, text). A `+++ ` line is
    a file's header only before its first hunk: inside one it is an added line that starts with `++ `."""
    added, at, number, header = [], None, 0, True
    for line in diff.split("\n"):
        if line.startswith("diff "):
            at, header = None, True
        elif header and line.startswith("+++ "):
            path = line[4:]
            at = path[2:] if path.startswith("b/") and path[2:] in STATUS_REVIEW_FILES else None
        elif (hunk := HUNK_NEW_START.match(line)) is not None:
            number, header = int(hunk.group(1)), False
        elif at is not None and not header and line.startswith("+"):
            added.append((at, number, line[1:]))
            number += 1
    return added


def status_review_hits(added: list[tuple[str, int, str]]) -> list[tuple[str, int]]:
    """(file, line) of every "in review" in `added`: each run of consecutive added lines is joined with a space, so a
    phrase wrapped from one line to the next is found, at the line where it starts."""
    hits: list[tuple[str, int]] = []
    runs: list[list[tuple[str, int, str]]] = []
    for f, n, text in added:
        last = runs[-1][-1] if runs else None
        if last is not None and last[0] == f and last[1] + 1 == n:
            runs[-1].append((f, n, text))
        else:
            runs.append([(f, n, text)])
    for run in runs:
        joined, starts = "", []
        for _, n, text in run:
            starts.append((len(joined), n))
            joined += re.sub(r"[*_]", "", text) + " "
        for m in STATUS_REVIEW.finditer(joined):
            if m.group("true") is None:
                hits.append((run[0][0], max(n for at, n in starts if at <= m.start("hit"))))
    return hits


def check_status_review(files: list[str], cwd: Path, staged: bool, base: str | None = None) -> list[str]:
    del files  # the added lines come from the diff, not from the tree
    if not (staged or base):
        return []
    # A fixed inter-hunk context: a user's `diff.interHunkContext` would merge hunks and shift the line numbers.
    plain = ["-U0", "--inter-hunk-context=0", "--no-renames", "--no-color", "--no-ext-diff", "--no-textconv",
             "--src-prefix=a/", "--dst-prefix=b/"]
    try:
        diff = git("diff", "--cached" if staged else f"{base}...HEAD", *plain, "--", *STATUS_REVIEW_FILES, cwd=cwd)
    except (subprocess.CalledProcessError, UnicodeDecodeError):
        what = "the index" if staged else f"--base {base}"
        return [f"{what}: cannot diff it, so the status lines cannot be checked"]
    return [f"{f}:{n}: {STATUS_REVIEW_FIX}" for f, n in status_review_hits(added_status_lines(diff))]


def status_review_self_test() -> None:
    import inspect
    def hits(*lines: str) -> list[tuple[str, int]]:
        return status_review_hits([("docs/status.md", 10 + i, line) for i, line in enumerate(lines)])

    for text in ("PR 2 is in review", "In review as PR #788:", "IN REVIEW", "in  review", "(in review)", "in\treview.",
                 "in **review**", "**in** review", "_in review_", "is in review, found in review earlier"):
        assert hits(text) == [("docs/status.md", 10)], text
    for text in ("the reviewer found nothing", "a review in the morning", "in reviews", "within review",
                 "in-review", "inreview", "reviewed in #788", "merged in #788", "found in review", "fixed in review",
                 "Caught in review", "raised  in **review**", "the bug was found in\treview"):
        assert hits(text) == [], text
    # Wrapped: "in" ends one added line and "review" starts the next; the match is reported at the line it starts.
    assert hits("pull request #119, in", "review)") == [("docs/status.md", 10)]
    assert hits("a", "it is in", "review", "b") == [("docs/status.md", 11)]
    assert hits("a bug found", "in review") == [], "an exempt word on the line before still counts"
    assert hits("is in review", "and in review") == [("docs/status.md", 10), ("docs/status.md", 11)]
    gap = status_review_hits([("docs/status.md", 3, "it is in"), ("docs/status.md", 5, "review")])
    assert gap == [], "lines that are not consecutive are not joined"
    other = status_review_hits([("docs/status.md", 3, "it is in"), ("docs/status-detail.md", 4, "review")])
    assert other == [], "lines of two files are not joined"
    # A content line starting "++ " inside a hunk is an added line, not a header that drops the rest of the hunk.
    plus = ("diff --git a/docs/status.md b/docs/status.md\n--- a/docs/status.md\n+++ b/docs/status.md\n"
            "@@ -0,0 +1,2 @@\n+++ b/docs/x.md\n+in review\n")
    assert added_status_lines(plus) == [("docs/status.md", 1, "++ b/docs/x.md"), ("docs/status.md", 2, "in review")]
    diff = ("diff --git a/docs/notes.md b/docs/notes.md\n+++ b/docs/notes.md\n@@ -0,0 +1 @@\n+in review\n"
            "diff --git a/docs/status.md b/docs/status.md\n+++ b/docs/status.md\n@@ -3 +3,2 @@\n-old\n+one\n+two\n"
            "@@ -9,0 +11 @@\n+three\n")
    assert added_status_lines(diff) == [("docs/status.md", 3, "one"), ("docs/status.md", 4, "two"),
                                        ("docs/status.md", 11, "three")], added_status_lines(diff)
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / "docs").mkdir()
        ident = ["git", "-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com"]

        def commit(files: dict[str, str]) -> None:
            for name, text in files.items():
                (root / name).write_text(text)
            git("add", *files, cwd=root)
            subprocess.run([*ident, "commit", "-q", "-m", "c"], cwd=root, check=True, capture_output=True)

        # An old line on main says "in review": never refused, also when lines around it change.
        commit({"docs/status.md": "a\nPR 1 is in review\nb\n", "docs/status-detail.md": "x\n", "docs/notes.md": "y\n"})
        git("branch", "base", cwd=root)
        commit({"docs/status.md": "a\nPR 1 is in review\nb\nthe reviewer is rv1\n"})
        assert check_status_review([], root, False, "base") == [], "an unchanged old line and 'reviewer' pass"
        # An added line is refused, with its file and line, in both status files; another document is not read.
        commit({"docs/status.md": "a\nPR 1 is in review\nb\nthe reviewer is rv1\nPR 3 is In Review\n",
                "docs/status-detail.md": "x\nAs built: in review as PR #9\n", "docs/notes.md": "y\nin review\n"})
        found = check_status_review([], root, False, "base")
        assert found == [f"docs/status-detail.md:2: {STATUS_REVIEW_FIX}", f"docs/status.md:5: {STATUS_REVIEW_FIX}"], \
            found
        git("config", "diff.interHunkContext", "10", cwd=root)
        assert check_status_review([], root, False, "base") == found, "a user's inter-hunk context changes nothing"
        git("config", "--unset", "diff.interHunkContext", cwd=root)
        assert check_status_review([], root, False, None) == [], "a full run has no diff to read"
        assert "cannot diff it" in check_status_review([], root, False, "nowhere")[0]
        # Rewritten as merged, the branch passes; the same line staged is refused, unstaged it is not read.
        commit({"docs/status.md": "a\nPR 1 is in review\nb\nthe reviewer is rv1\nPR 3 merged in #3\n",
                "docs/status-detail.md": "x\nAs built: in #9\n"})
        assert check_status_review([], root, False, "base") == []
        (root / "docs/status.md").write_text("a\nPR 1 is in review\nb\nthe reviewer is rv1\nPR 3 merged in #3\nin review\n")
        assert check_status_review([], root, True) == []
        git("add", "docs/status.md", cwd=root)
        assert check_status_review([], root, True) == [f"docs/status.md:6: {STATUS_REVIEW_FIX}"]
        # Two hunks with unchanged lines between: a user's `diff.interHunkContext` would merge them, and the context
        # lines inside would shift the reported line.
        subprocess.run([*ident, "commit", "-q", "-m", "c"], cwd=root, check=True, capture_output=True)
        git("branch", "-f", "base", cwd=root)
        commit({"docs/status.md": "A\nPR 1 is in review\nb\nthe reviewer is rv1\nPR 3 merged in #3\nin review\n"
                                  "PR 4 in review\n"})
        git("config", "diff.interHunkContext", "10", cwd=root)
        assert check_status_review([], root, False, "base") == [f"docs/status.md:7: {STATUS_REVIEW_FIX}"]
    assert "check_status_review(files, cwd, staged, base)" in inspect.getsource(run), \
        "run() must call check_status_review"



# ── The pre-commit type check | RO6 ──

# `.githooks/pre-commit` runs CI's `pnpm typecheck` when a staged `.ts`, `.vue` or `tsconfig*.json` lies under
# packages/, modules/ or spec/ (or a tsconfig at the root), or an input of the type check is staged (manifests, the
# lockfile, `.nvmrc`, built module manifests), on the .nvmrc Node only. Run here as written: the hook's
# `typecheck_paths` over paths that must and must not trigger it, and with a `grep` that cannot run (it must fail,
# never read as nothing staged); the hook's `names=` line in a repository with a rename out of the folders, a deletion
# and a non-ASCII name (all three must trigger); `use_pinned_node` with a stand-in `node` of another version (refused)
# and of the pinned one; and the block that calls them, which must run the very command CI's TypeScript job runs.
# Every trigger of the hook matches through its `matched` helper, which fails when grep cannot run (#846): no other
# grep is in the hook's code, `matched` and `lint_paths` fail on a broken grep, and lint runs on every type check
# trigger as well as on its own paths.
def typecheck_gate_self_test() -> None:
    repo = Path(__file__).resolve().parent.parent
    hook = (repo / ".githooks/pre-commit").read_text()
    helper = re.search(r"^matched\(\) \{\n.*?^\}\n", hook, re.S | re.M)
    found_paths = re.search(r"^typecheck_paths\(\) \{\n.*?^\}\n", hook, re.S | re.M)
    found_lint = re.search(r"^lint_paths\(\) \{\n.*?^\}\n", hook, re.S | re.M)
    pinned = re.search(r"^use_pinned_node\(\) \{\n.*?^\}\n", hook, re.S | re.M)
    assert helper and found_paths and found_lint and pinned, \
        "self-test: .githooks/pre-commit has no matched, typecheck_paths, lint_paths or use_pinned_node function"
    # Each matcher runs with the helper it calls.
    paths = helper.group(0) + found_paths.group(0)
    lint = helper.group(0) + found_lint.group(0)
    # The hook's code, comments left out and the helper cut: no grep of any name is left (`egrep`, `fgrep`, `zgrep`,
    # a `$GREP`), so no trigger reads a broken grep as "no match" (an `if grep -q` or a `grep ... || true`).
    def stray_grep(text: str) -> bool:
        code = "\n".join(line for line in text.replace(helper.group(0), "").splitlines() if not line.lstrip().startswith("#"))
        return re.search(r"(?<![\w$-])\w*grep\b|\$\{?GREP", code) is not None

    assert not stray_grep(hook), "self-test: a trigger of .githooks/pre-commit runs grep outside `matched`"
    # Mutation check: each planted form is found, and a comment or the helper itself is not.
    for planted in ("if egrep -q x <<<\"$names\"; then :; fi", "if fgrep -q x <<<\"$names\"; then :; fi",
                    "zgrep -q x f || true", "if grep -q x <<<\"$names\"; then :; fi", "$GREP -q x f || true",
                    "${GREP} -q x f || true", "if /usr/bin/grep -q x f; then :; fi"):
        assert stray_grep(f"{hook}{planted}\n"), f"self-test: the grep scan misses a planted {planted!r}"
    assert not stray_grep(f"{hook}# if egrep -q x\n"), "self-test: the grep scan reads a comment as code"
    lint_block = ('linted="$(lint_paths <<<"$names")" || exit 1\nif [ -n "$typed" ] || [ -n "$linted" ]; then\n'
                  '  use_pinned_node\n  (cd "$root" && pnpm --silent lint) ||')
    assert re.search(f"^{re.escape(lint_block)}", hook, re.M), \
        "self-test: the hook runs `pnpm lint` on the pinned Node when typecheck_paths or lint_paths matches"
    names_line = 'names="$(git -c core.quotePath=false diff --cached --name-only --no-renames)"\n'
    assert re.search(f"^{re.escape(names_line)}", hook, re.M), \
        "self-test: the hook lists every staged path, deletions and both sides of a rename, unquoted"
    block = ('typed="$(typecheck_paths <<<"$names")" || exit 1\nif [ -n "$typed" ]; then\n  use_pinned_node\n'
             '  (cd "$root" && pnpm --silent typecheck) || { echo "pre-commit: \'pnpm typecheck\' failed: fix the types and'
             ' stage the result" >&2; exit 1; }\nfi\n')
    assert re.search(f"^{re.escape(block)}", hook, re.M), \
        "self-test: the hook runs `pnpm typecheck` on the pinned Node when typecheck_paths matches, and fails when it fails"
    assert re.search(r"^\s*pnpm typecheck$", (repo / ".github/workflows/ci.yml").read_text(), re.M), \
        "self-test: CI's TypeScript job runs `pnpm typecheck`, the command the hook runs"
    # No tsconfig sits at the root today; one that would (the folders' tsconfigs would extend it) triggers.
    must = ["packages/sdk/src/seal.ts", "packages/sdk/types/node.d.ts", "packages/sdk/test/fixtures/a.ts",
            "modules/base/models/contact.ts", "spec/examples/crm/views/lead.vue", "spec/upgrade/fixture/2/m/module.ts",
            "packages/sdk/src/na\u00efve.ts", "packages/sdk/tsconfig.json", "spec/tsconfig.json",
            "spec/tsconfig.fixture.json", "tsconfig.json", "package.json", "packages/sdk/package.json", "pnpm-lock.yaml",
            ".nvmrc", "modules/base/dist/manifest.json", "spec/examples/crm/dist/manifest.json",
            "spec/upgrade/fixture/2/m/dist/manifest.json"]
    never = ["docs/a.ts", "tools/a.ts", "crates/zn-server/a.ts", "packages/sdk/src/a.tsx", "packages/sdk/README.md",
             "modules/base/dist/logic.js", "packages/sdk/src/a.ts.orig", "docs/tsconfig.json", "docs/spec/a.ts",
             "packages/sdk/tsconfig.json.bak", "spec/tsconfig/base.json", "tools/pnpm/package.json",
             "packages/sdk/src/package.json", "docs/packages/sdk/package.json", "pnpm-lock.yaml.orig", "docs/.nvmrc",
             "modules/dist/manifest.json", "modules/base/dist/schema.lock.json", "modules/base/test/dist/manifest.json",
             "docs/modules/base/dist/manifest.json", "spec/dist/manifest.json"]

    def match(text: str, env: dict[str, str] | None = None, function: str = "typecheck_paths") -> subprocess.CompletedProcess[str]:
        source = paths if function == "typecheck_paths" else lint if function == "lint_paths" else helper.group(0)
        return subprocess.run(["bash", "-c", f"set -euo pipefail\n{source}{function}"], input=text,
                              capture_output=True, text=True, check=False, env=env)

    found = match("\n".join(must + never) + "\n")
    assert found.returncode == 0 and found.stdout.splitlines() == must, found
    nothing = match("\n".join(never) + "\n")
    assert nothing.returncode == 0 and nothing.stdout == "", nothing
    # Lint's own paths: any `.ts` or `.vue`, the lint config, the root manifest and the lockfile.
    lint_must = ["tools/a.ts", "docs/a.vue", "packages/sdk/src/seal.ts", ".oxlintrc.json", "package.json", "pnpm-lock.yaml"]
    lint_never = ["packages/sdk/package.json", "tsconfig.json", ".nvmrc", "docs/a.md", "packages/sdk/src/a.tsx",
                  "docs/.oxlintrc.json", "modules/base/dist/manifest.json"]
    linted = match("\n".join(lint_must + lint_never) + "\n", function="lint_paths")
    assert linted.returncode == 0 and linted.stdout.splitlines() == lint_must, linted
    # The hook's own `names=` line, in a repository set to detect renames and quote paths: a `.ts` renamed out of the
    # folders, one deleted and a non-ASCII one added must each reach `typecheck_paths`.
    clean = {k: v for k, v in os.environ.items() if k not in GIT_REPO_VARS}
    line = re.search(r"^names=.*\n", hook, re.M)
    assert line, "self-test: .githooks/pre-commit has no names= line"
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        src = root / "packages/sdk/src"
        src.mkdir(parents=True)
        (root / "docs").mkdir()
        for name in ("moved.ts", "gone.ts"):
            (src / name).write_text(f"export const {name[:-3]} = 1;\n")
        ident = ["git", "-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com"]
        for args in (["init", "-q"], ["config", "diff.renames", "true"], ["config", "core.quotePath", "true"],
                     ["add", "."], ["commit", "-q", "-m", "c"], ["mv", "packages/sdk/src/moved.ts", "docs/moved.ts"],
                     ["rm", "-q", "packages/sdk/src/gone.ts"]):
            subprocess.run([*ident, *args], cwd=root, check=True, capture_output=True, env=clean)
        # Git removed the folder it emptied.
        src.mkdir(parents=True, exist_ok=True)
        (src / "na\u00efve.ts").write_text("export const n = 1;\n")
        subprocess.run(["git", "add", "."], cwd=root, check=True, capture_output=True, env=clean)
        listed = subprocess.run(["bash", "-c", f'set -euo pipefail\n{line.group(0)}{paths}'
                                 'typecheck_paths <<<"$names"'], cwd=root, capture_output=True, text=True, check=False,
                                env=clean)
        want_listed = ["packages/sdk/src/gone.ts", "packages/sdk/src/moved.ts", "packages/sdk/src/na\u00efve.ts"]
        assert listed.returncode == 0 and sorted(listed.stdout.splitlines()) == want_listed, listed
    with tempfile.TemporaryDirectory() as tmp:
        bin_dir = Path(tmp) / "bin"
        bin_dir.mkdir()
        (bin_dir / "grep").write_text("#!/bin/sh\nexit 2\n")
        (bin_dir / "grep").chmod(0o755)
        broken_env = {**os.environ, "PATH": f"{bin_dir}:{os.environ.get('PATH', '')}"}
        broken = match("packages/sdk/src/seal.ts\n", broken_env)
        assert broken.returncode != 0 and "cannot match the staged paths for the type check" in broken.stderr, broken
        broken = match("packages/sdk/src/seal.ts\n", broken_env, "lint_paths")
        assert broken.returncode != 0 and "cannot match the staged paths for lint" in broken.stderr, broken
        broken = match("a.rs\n", broken_env, "matched the-rust-files '\\.rs$'")
        assert broken.returncode != 0 and "cannot match the-rust-files (grep exit status 2)" in broken.stderr, broken
        # Status 1 (no match) is no failure, and prints nothing.
        none = match("a.md\n", None, "matched the-rust-files '\\.rs$'")
        assert none.returncode == 0 and none.stdout == "", none
        want = "v" + (repo / ".nvmrc").read_text().strip()
        for version, ok in (("v1.0.0", False), (want, True)):
            (bin_dir / "node").write_text(f"#!/bin/sh\necho {version}\n")
            (bin_dir / "node").chmod(0o755)
            env = {"PATH": f"{bin_dir}:/usr/bin:/bin", "HOME": tmp, "NVM_DIR": str(Path(tmp) / "no-nvm")}
            run = subprocess.run(["bash", "-c", f'set -euo pipefail\nroot="$1"\n{pinned.group(0)}use_pinned_node', "t",
                                  str(repo)], capture_output=True, text=True, check=False, env=env)
            if ok:
                assert run.returncode == 0, run
            else:
                assert run.returncode != 0 and f"need Node {want}" in run.stderr, run



# ── Lessons as gates (RO6) | #348 ──

# A module's dist that changed under the same version (RO6, #348): the upgrade test (RO2, check 3) refuses it in CI,
# as ZN-H495, after the slowest job; editing the glue (`records.ts`) or any module source moves the bundle's sha. Both
# --staged and --base compare the index with the merge base with main (`--base`'s ref, else origin/main), so a branch
# that already raised the version may change its dist again, and a merge of main that took main's raise back fails.
# A module folder is what the upgrade test installs: a module of modules/ or a version of the upgrade fixture
# (spec/examples are not installed there, so they need no raise, #784); a new or removed one, and a manifest rewritten
# only in spacing or key order with the same bundle, pass. It fails closed: when the base ref exists, no merge base
# with it is an error; only a staged commit in a clone without origin/main compares with HEAD, and only an unborn HEAD
# (the first commit) has nothing to compare with.
DIST_FILE = re.compile(r"^(modules/[^/]+|spec/upgrade/fixture/[^/]+/[^/]+)/dist/(?:logic\.js|manifest\.json)$")


def check_dist_versions(files: list[str], cwd: Path, staged: bool, base: str | None = None) -> list[str]:
    del files  # the changed dists come from the diff with the merge base
    if not (staged or base):
        return []
    ref = base or "origin/main"

    def commit_of(rev: str) -> str | None:
        try:
            return git("rev-parse", "--verify", "-q", f"{rev}^{{commit}}", cwd=cwd).strip()
        except subprocess.CalledProcessError:
            return None

    if commit_of(ref) is not None:
        try:
            point = git("merge-base", "HEAD", ref, cwd=cwd).strip()
        except subprocess.CalledProcessError:
            return [f"{ref}: no merge base with HEAD, so the module versions of changed dists cannot be checked"]
    elif base:
        return [f"--base {base}: not a commit, so the module versions of changed dists cannot be checked"]
    else:
        head = commit_of("HEAD")
        if head is None:
            return []  # an unborn HEAD (the first commit): nothing to compare with
        point = head  # a clone without origin/main: the commit before this one
    try:
        changed = git("diff", "--cached", "--name-only", "--no-renames", point, "--", "*/dist/logic.js",
                      "*/dist/manifest.json", cwd=cwd).splitlines()
    except subprocess.CalledProcessError:
        return [f"cannot diff the index with {point[:12]}, so the module versions of changed dists cannot be checked"]
    errors = []
    for root in sorted({m.group(1) for f in changed if (m := DIST_FILE.match(f))}):
        now = read(f"{root}/dist/manifest.json", cwd)
        try:
            old = git("show", f"{point}:{root}/dist/manifest.json", cwd=cwd)
        except subprocess.CalledProcessError:
            continue  # a module this branch adds
        if now is None:
            continue  # a module this branch removes
        try:
            new_doc, old_doc = json.loads(now), json.loads(old)
            version, before = new_doc["module"]["version"], old_doc["module"]["version"]
        except (ValueError, KeyError, TypeError):
            errors.append(f"{root}/dist/manifest.json: no module.version to compare with {point[:12]}")
            continue
        if version != before:
            continue
        try:
            old_logic: str | None = git("show", f"{point}:{root}/dist/logic.js", cwd=cwd)
        except subprocess.CalledProcessError:
            old_logic = None
        if new_doc == old_doc and read(f"{root}/dist/logic.js", cwd) == old_logic:
            continue  # spacing or key order only: no upgrade
        errors.append(f"{root}: its dist changed since the merge base with {ref} ({point[:12]}) but module.version is "
                      f"still {version}: raise `version` in its module.ts and rebuild (the upgrade test refuses a "
                      "changed module under the same version, ZN-H495)")
    return errors


def dist_versions_self_test() -> None:
    clean = {k: v for k, v in os.environ.items() if k not in GIT_REPO_VARS}
    ident = ["-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com"]

    def g(root: Path, *args: str) -> str:
        return subprocess.run(["git", *ident, *args], cwd=root, check=True, capture_output=True, text=True,
                              env=clean).stdout

    def write(root: Path, folder: str, version: str, logic: str, extra: str = "") -> None:
        dist = root / folder / "dist"
        dist.mkdir(parents=True, exist_ok=True)
        (dist / "manifest.json").write_text(f'{{"module": {{"name": "m", "version": "{version}"}}{extra}}}\n')
        (dist / "logic.js").write_text(logic)
        g(root, "add", folder)

    def found(root: Path, staged: bool, base: str | None = None) -> list[str]:
        INDEX_TEXT.pop(root, None)
        return check_dist_versions([], root, staged, base)

    folders = ("modules/base", "spec/upgrade/fixture/2/upgrade_fixture")
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        g(root, "init", "-q", "-b", "main")
        assert found(root, True) == [], "the first commit has nothing to compare with"
        for folder in (*folders, "spec/examples/sales", "spec/upgrade/fixture/3/upgrade_fixture"):
            write(root, folder, "1.0.0", "a\n")
        g(root, "commit", "-q", "-m", "start")
        g(root, "branch", "base")
        g(root, "checkout", "-q", "-b", "work")
        assert found(root, True) == [] and found(root, False, "base") == []
        assert found(root, False) == [], "nothing to diff without --staged or --base"
        # Staged, no origin/main: compared with HEAD. A changed bundle or manifest under the same version fails.
        for folder in folders:
            write(root, folder, "1.0.0", "b\n")
            errors = found(root, True)
            assert len(errors) == 1 and errors[0].startswith(f"{folder}: its dist changed") \
                and "still 1.0.0" in errors[0], (folder, errors)
            write(root, folder, "1.0.0", "a\n", ', "x": 1')
            assert len(found(root, True)) == 1, folder
            write(root, folder, "1.0.0", "a\n")
        # An example is not installed by the upgrade test: its dist may change under the same version.
        write(root, "spec/examples/sales", "1.0.0", "b\n")
        assert found(root, True) == [], found(root, True)
        write(root, "spec/examples/sales", "1.0.0", "a\n")
        # Spacing or key order alone is no upgrade.
        (root / "modules/base/dist/manifest.json").write_text('{"module":{"version":"1.0.0","name":"m"}}')
        g(root, "add", "modules/base")
        assert found(root, True) == [], found(root, True)
        # A raise passes, and a second change on the branch after it still passes: the merge base decides.
        write(root, "modules/base", "1.0.1", "b\n")
        assert found(root, True) == []
        g(root, "commit", "-q", "-m", "raise")
        write(root, "modules/base", "1.0.1", "c\n")
        assert found(root, False, "base") == [], "the merge base has 1.0.0"
        g(root, "commit", "-q", "-m", "again")
        g(root, "update-ref", "refs/remotes/origin/main", "base")
        assert found(root, True) == [] and found(root, False, "base") == []
        # Main raises the same module to the branch's version: after the merge the branch must raise again.
        g(root, "checkout", "-q", "base")
        write(root, "modules/base", "1.0.1", "main\n")
        g(root, "commit", "-q", "-m", "main raises")
        g(root, "update-ref", "refs/remotes/origin/main", "HEAD")
        g(root, "checkout", "-q", "work")
        g(root, "merge", "-q", "-s", "ours", "-m", "merge main", "origin/main")
        errors = found(root, True)
        assert len(errors) == 1 and "merge base with origin/main" in errors[0] and "still 1.0.1" in errors[0], errors
        assert len(found(root, False, "origin/main")) == 1
        # A module the branch adds or removes passes; a manifest without a version fails, named.
        write(root, "modules/new", "0.1.0", "n\n")
        g(root, "rm", "-q", "-r", "spec/upgrade/fixture/3/upgrade_fixture")
        write(root, "modules/base", "1.0.2", "c\n")
        assert found(root, True) == [], found(root, True)
        (root / "modules/base/dist/manifest.json").write_text('{"module": {}}')
        g(root, "add", "modules/base")
        assert found(root, True) == ["modules/base/dist/manifest.json: no module.version to compare with "
                                     f"{g(root, 'merge-base', 'HEAD', 'origin/main').strip()[:12]}"], found(root, True)
        # A file elsewhere named like a dist is not a module's.
        write(root, "modules/base", "1.0.2", "c\n")
        write(root, "packages/sdk/x", "1.0.0", "z\n")
        assert found(root, True) == []
        assert "not a commit" in found(root, False, "0000000000000000000000000000000000000000")[0]
        # The base ref exists but shares no history with HEAD: an error, never a fallback to HEAD.
        g(root, "checkout", "-q", "--orphan", "lone")
        g(root, "commit", "-q", "-m", "lone")
        g(root, "checkout", "-q", "work")
        g(root, "update-ref", "refs/remotes/origin/main", "lone")
        for staged, base in ((True, None), (False, "origin/main")):
            errors = found(root, staged, base)
            assert len(errors) == 1 and errors[0].startswith("origin/main: no merge base with HEAD"), (staged, errors)


# Two framework migrations that take one number (RO6, #348): two branches each added `jobs-0005-...` and met at a
# merge (#704). Every migration id (`<prefix>-<4 digits>-<name>`) defined in non-test code under crates/ is collected,
# a definition being the string literal of an `id:` field or of a `const ..._MIGRATION: &str` (so a literal such as
# "ord-2612-0001" never reads as one); one number with two names fails, wherever each is written, so the branch that
# merges main fails before CI. Test code (tests/, an inline `#[cfg(test)] mod` or a file of one) repeats and invents
# ids on purpose and is not read.
MIGRATION_ID = re.compile(r"([a-z][a-z0-9_]*-[0-9]{4})-[a-z0-9][a-z0-9-]*")
MIGRATION_DEFINITION = re.compile(r"(?:\bid\s*:|\bconst\s+\w*MIGRATION\w*\s*:\s*&\s*(?:'static\s+)?str\s*=)\s*$")


def rust_non_test(files: list[str], cwd: Path, folder: str = "src") -> dict[str, tuple[str, frozenset[int]]]:
    """Each `.rs` file under a crate's `folder` that is not a file of a `#[cfg(test)] mod name;`, with its text and
    the lines of its inline test modules. A test module whose braces never close leaves the file whole."""
    crates, _ = rust_crates(files, cwd)
    src = under(crates, folder)
    sources = [f for f in files if f.endswith(".rs") and f.startswith(src)]
    texts = {f: t for f, t in read_many(sources, cwd).items() if t is not None}
    blank = {f: blank_rust(t) for f, t in texts.items()}
    in_test_mod = test_mod_files(blank)
    out = {}
    for f, code in blank.items():
        if in_test_mod(f):
            continue
        out[f] = (texts[f], test_mod_lines(code))
    return out


def check_migration_ids(files: list[str], cwd: Path) -> list[str]:
    names: dict[str, dict[str, str]] = {}
    for f, (text, test_lines) in sorted(rust_non_test(files, cwd).items()):
        if not may_hold(MIGRATION_DEFINITION, text):
            continue
        for start, _, kind, body in rust_tokens(text):
            if kind != "string" or body is None or not (m := MIGRATION_ID.fullmatch(body)) \
                    or not MIGRATION_DEFINITION.search(text[max(0, start - 200):start]):
                continue
            line = text.count("\n", 0, start) + 1
            if line not in test_lines:
                names.setdefault(m.group(1), {}).setdefault(body, f"{f}:{line}")
    return [f"{places[ids[1]]}: migration number {number} is taken twice ({', '.join(f'{i} at {places[i]}' for i in ids)}):"
            " give the newer step the next free number"
            for number, places in sorted(names.items()) if len(ids := sorted(places)) > 1]


def migration_ids_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        tree = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/*"]\n',
            "crates/zn-a/Cargo.toml": '[package]\nname = "zn-a"\n',
            "crates/zn-b/Cargo.toml": '[package]\nname = "zn-b"\n',
            "crates/zn-a/src/lib.rs": 'const STEPS: [M; 2] = [M { id: "jobs-0001-queue" }, M { id: "jobs-0002-lease" }];\n'
                                      'pub const LATER_MIGRATION: &str = "jobs-0001-queue";\n#[cfg(test)]\nmod probe;\n'
                                      '#[cfg(test)]\nmod tests {\n    const X: M = M { id: "jobs-0002-other" };\n}\n',
            "crates/zn-a/src/probe.rs": 'const Y: M = M { id: "jobs-0001-fake" };\n',
            "crates/zn-a/tests/t.rs": 'const Z: M = M { id: "jobs-0002-fake" };\n',
            "crates/zn-b/src/lib.rs": '// id: "jobs-0002-in-a-comment"\nconst A: M = M { id: "sql-0001-across" };\n'
                                      'const B_MIGRATION: &str = "server-0006";\nconst C: &str = "a jobs-0002-word in prose";\n'
                                      'const REF: &str = "ord-2612-0001"; const OTHER: &str = "ord-2612-0002";\n'
                                      'fn f() { let x = "jobs-0002-named-elsewhere"; }\n',
        }

        def found(changes: dict[str, str]) -> list[str]:
            for path, text in {**tree, **changes}.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text)
            git("add", "-A", cwd=root)
            INDEX_TEXT.pop(root, None)
            return check_migration_ids(git("ls-files", cwd=root).splitlines(), root)

        assert found({}) == [], found({})
        clash = found({"crates/zn-b/src/lib.rs": 'pub const LEASE_MIGRATION: &str = "jobs-0002-lease-kinds";\n'})
        assert clash == ["crates/zn-b/src/lib.rs:1: migration number jobs-0002 is taken twice (jobs-0002-lease at "
                         "crates/zn-a/src/lib.rs:1, jobs-0002-lease-kinds at crates/zn-b/src/lib.rs:1): give the newer "
                         "step the next free number"], clash
        assert len(found({"crates/zn-b/src/lib.rs": 'const A: M = M { id: r#"sql-0001-a"# };\n'
                                                    'pub const B_MIGRATION: &\'static str = "sql-0001-b";\n'})) == 1
        # Test code, comments and other strings are not read.
        assert found({"crates/zn-b/src/x.rs": '#[cfg(test)]\nmod t {\n    const A: &str = "jobs-0001-again";\n}\n'}) == []


# Debug output left in a test (RO6, #348): a loop printing to stderr reached a pushed commit. Clippy's `print_stdout`
# covers stdout and `dbg!` in every target, and guard rule 5 a tagged comment; this refuses `eprint!`/`eprintln!` in
# Rust test code (tests/, an inline `#[cfg(test)] mod`, a file of one) and a console or stream write in a `*.test.ts`.
# String, template text and comments are blanked first, so module code a test builds as a fixture is not read, while
# the code of a template's `${...}` is read. Examples and benches (measurement tools that print on purpose) are not
# test code here; a crate's non-test code (zn-testkit's diagnostics too) is not either. A file that prints on purpose
# goes in TEST_OUTPUT_ALLOWED with its reason; an entry whose file prints nothing is stale. Known limit: blank_ts
# reads `/` after `a++` as a regular expression, so `a++ / 2` may hide the rest of its line.
TEST_OUTPUT_RS = re.compile(r"(?<![\w$])eprint(?:ln)?\s*!")
TEST_OUTPUT_TS = re.compile(r"(?<![\w$.])(?:globalThis\s*\??\.\s*)?(?:console\s*(?:\??\.\s*(?:log|error|warn|info|debug|trace)"
                            r"(?![\w$])|(?:\?\.)?\s*\[)|process\s*\??\.\s*(?:stdout|stderr)\s*\??\.\s*write(?![\w$]))")
# What follows a match: a call, maybe optional; for the bracket form, a quoted method name read from the original text.
TEST_OUTPUT_TS_CALL = re.compile(r"\s*(?:\?\.\s*)?\(")
TEST_OUTPUT_TS_KEY = re.compile(r"\s*([\"'`])(?:log|error|warn|info|debug|trace)\1\s*\]\s*(?:\?\.\s*)?\(")
TEST_OUTPUT_ALLOWED = {
    "crates/zn-engine/tests/modules.rs": "prints the warnings `zn check` finds in the shipped modules, which pass the "
                                         "test, so a run shows them",
}
TEST_OUTPUT = "a test prints (left-over debug output?): assert instead, or list the file in TEST_OUTPUT_ALLOWED with its reason"


def check_test_output(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    if allowed is None:
        allowed, listed = TEST_OUTPUT_ALLOWED, "tools/check_repo.py" in files
    else:
        listed = True
    hits: dict[str, list[int]] = {}
    for f, (text, test_lines) in rust_non_test(files, cwd, "src").items():
        code = blank_rust(text)
        hits[f] = [n for m in finds(TEST_OUTPUT_RS, code) if (n := code_line(code, m.start())) in test_lines]
    crates, _ = rust_crates(files, cwd)
    src, tests = under(crates, "src"), under(crates, "tests")
    test_files = [f for f in files if f.endswith(".rs")
                  and (f.startswith(tests)
                       or (f.startswith(src) and f not in hits))]
    for f, text in read_many(test_files, cwd).items():
        code = blank_rust(text or "")
        hits[f] = [code_line(code, m.start()) for m in finds(TEST_OUTPUT_RS, code)]
    for f, text in read_many([f for f in files if f.endswith(TEST_FILE_SUFFIX)], cwd).items():
        hits[f] = ts_output_lines(text or "")
    errors = []
    for f, lines in sorted(hits.items()):
        if f in allowed:
            if not allowed[f].strip():
                errors.append(f"TEST_OUTPUT_ALLOWED: {f} has no reason")
            continue
        errors += [f"{f}:{n}: {TEST_OUTPUT}" for n in lines]
    for f in sorted(allowed) if listed else []:
        if not hits.get(f):
            errors.append(f"TEST_OUTPUT_ALLOWED: {f} is stale (gone, or prints nothing in test code); drop the entry")
    return errors


def ts_output_lines(original: str) -> list[int]:
    """The lines of a test file's text that write to the console or a standard stream (TEST_OUTPUT_TS)."""
    if not may_hold(TEST_OUTPUT_TS, original):
        return []  # blank_ts only takes words away
    code = blank_ts(original, keep_substitutions=True)
    lines = set()
    for m in TEST_OUTPUT_TS.finditer(code):
        bracket = code[m.end() - 1] == "["
        if (TEST_OUTPUT_TS_KEY if bracket else TEST_OUTPUT_TS_CALL).match(original if bracket else code, m.end()):
            lines.add(code_line(code, m.start()))
    return sorted(lines)


def test_output_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        tree = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/*"]\n',
            "crates/zn-a/Cargo.toml": '[package]\nname = "zn-a"\n',
            f"crates/{TESTKIT}/Cargo.toml": f'[package]\nname = "{TESTKIT}"\n',
            "crates/zn-a/src/lib.rs": 'fn main_path() { eprintln!("a real diagnostic"); }\n#[cfg(test)]\nmod t;\n'
                                      '#[cfg(test)]\nmod tests {\n    fn ok() { let s = "eprintln!(x)"; }\n}\n',
            "crates/zn-a/src/t.rs": "fn quiet() {}\n",
            "crates/zn-a/tests/a.rs": '// eprintln!("in a comment")\nfn t() { assert!(true); }\n',
            "crates/zn-a/benches/b.rs": 'fn main() { eprintln!("a measurement"); }\n',
            "crates/zn-a/examples/e.rs": 'fn main() { eprintln!("a tool"); }\n',
            f"crates/{TESTKIT}/src/lib.rs": 'fn drop_db() { eprintln!("could not drop"); }\n',
            "packages/sdk/test/a.test.ts": 'const m = `console.log("fixture ${name} ${`process.stderr.write(1)`}")`;\n'
                                           '// console.log("comment")\nconst s = "process.stdout.write(1)";\n'
                                           "logger.console.log(1); my_console.log(2); console.table(3);\n"
                                           'const k = console["group"]; const t = `${{ a: "console.log(x)" }.a}`;\n'
                                           "const f = console.log; const w = process.stderr.write;\n",
            "packages/sdk/src/a.ts": 'console.error("not a test");\n',
        }

        def found(changes: dict[str, str], allowed: dict[str, str] | None = None) -> list[str]:
            for path, text in {**tree, **changes}.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text)
            git("add", "-A", cwd=root)
            INDEX_TEXT.pop(root, None)
            return check_test_output(git("ls-files", cwd=root).splitlines(), root, {} if allowed is None else allowed)

        assert found({}) == [], found({})
        cases = {
            "crates/zn-a/tests/a.rs": ("fn t() {\n    eprintln!(\"{x:?}\");\n}\n", [2]),
            "crates/zn-a/src/t.rs": ("fn t() { eprint! (\"x\"); }\n", [1]),
            "crates/zn-a/src/lib.rs": ("fn p() {}\n#[cfg(test)]\nmod tests {\n    fn t() { eprintln!(\"x\"); }\n}\n", [4]),
            "packages/sdk/test/a.test.ts": ("console.log(x);\nconsole . error(y);\nglobalThis.console.warn(z);\n"
                                            "process.stderr.write(`${a}`);\nprocess.stdout.write('');\n"
                                            "globalThis.process.stderr.write(w);\nglobalThis?.console?.[\"info\"](v);\n",
                                            [1, 2, 3, 4, 5, 6, 7]),
            # The code of a template's `${...}` is read, at any depth, and every way of reaching a console method.
            "packages/sdk/test/b.test.ts": ('const m = `fixture ${process.stderr.write("x")}`;\nconsole?.log(x);\n'
                                            'console["log"](x);\nconsole?.["error"](x);\nprocess?.stdout?.write(y);\n'
                                            "const n = `a ${`b ${console.warn(1)}`}`;\nconsole.info?.(z);\n",
                                            [1, 2, 3, 4, 5, 6, 7]),
            f"crates/{TESTKIT}/tests/t.rs": ('fn t() { eprintln!("left over"); }\n', [1]),
        }
        for path, (text, lines) in cases.items():
            assert found({path: text}) == [f"{path}:{n}: {TEST_OUTPUT}" for n in lines], (path, found({path: text}))
            if path not in tree:
                (root / path).unlink()
        # An allowed file passes with its reason, needs one, and is stale once it prints nothing.
        loud = {"crates/zn-a/tests/a.rs": 'fn t() { eprintln!("warning"); }\n'}
        assert found(loud, {"crates/zn-a/tests/a.rs": "prints its warnings"}) == []
        assert found(loud, {"crates/zn-a/tests/a.rs": " "}) == ["TEST_OUTPUT_ALLOWED: crates/zn-a/tests/a.rs has no reason"]
        assert found({}, {"crates/zn-a/tests/a.rs": "r", "crates/zn-a/tests/gone.rs": "r"}) == [
            "TEST_OUTPUT_ALLOWED: crates/zn-a/tests/a.rs is stale (gone, or prints nothing in test code); drop the entry",
            "TEST_OUTPUT_ALLOWED: crates/zn-a/tests/gone.rs is stale (gone, or prints nothing in test code); drop the entry"]
        # The default list names this repository's files: another tree (these fixtures) has none of them stale.
        INDEX_TEXT.pop(root, None)
        assert check_test_output(git("ls-files", cwd=root).splitlines(), root) == []

# ── ids generated always | docs/decisions.md 7.1 "Record ids are the framework's" (#754) ──

# Every id column is generated always, so outside test code (a member's tests/, benches/ and examples/, an inline
# `#[cfg(test)] mod`, or a file of one) no Rust string literal of a member's src/ (plain, raw, byte or C, a line
# continuation read as a space, any case) writes an id past it: `OVERRIDING SYSTEM VALUE` only in the files of
# OVERRIDING_ALLOWED, each with its reason, and `OVERRIDING USER VALUE` (which silently drops the id given) and
# `COPY ... FROM` (which ignores ALWAYS) nowhere. An entry whose file is gone or holds no such literal is stale.
OVERRIDING_SYSTEM = re.compile(r"\bOVERRIDING\s+SYSTEM\s+VALUE\b", re.I)
OVERRIDING_NEVER = re.compile(r"\bOVERRIDING\s+USER\s+VALUE\b|\bCOPY\b[^;]*?\bFROM\s+(?:STDIN\b|PROGRAM\b|')", re.I | re.S)
OVERRIDING_ALLOWED = {
    "crates/zn-sql/src/cascade/start.rs": "a delete job's start draws the job's and its queue row's ids from their "
                                          "tables' own counters first (each row points at the other), then inserts them",
    "crates/zn-sql/src/cascade/job.rs": "a lost delete job is queued again with a queue id drawn from zn_job's own "
                                        "counter",
}
OVERRIDING = "writes an id past a column generated always (docs/decisions.md 7.1 \"Record ids are the framework's\")"


def check_overriding(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    if allowed is None:
        allowed, listed = OVERRIDING_ALLOWED, "tools/check_repo.py" in files
    else:
        listed = True
    errors, used = [], set()
    for f, (text, test_lines) in sorted(rust_non_test(files, cwd, "src").items()):
        if not may_hold(OVERRIDING_SYSTEM, text) and not may_hold(OVERRIDING_NEVER, text):
            continue
        for start, _, kind, body in rust_tokens(text):
            if kind != "string" or body is None \
                    or not (may_hold(OVERRIDING_SYSTEM, body) or may_hold(OVERRIDING_NEVER, body)):
                continue
            line = text.count("\n", 0, start) + 1
            if line in test_lines:
                continue
            sql = " ".join(re.sub(r"\\\n\s*", " ", body).replace("\\n", " ").split())
            for m in OVERRIDING_NEVER.finditer(sql):
                errors.append(f"{f}:{line}: {' '.join(m.group(0).split()[:3])} {OVERRIDING}: never outside tests")
            if OVERRIDING_SYSTEM.search(sql):
                used.add(f)
                if f not in allowed:
                    errors.append(f"{f}:{line}: OVERRIDING SYSTEM VALUE {OVERRIDING}: only a file of "
                                  "tools/check_repo.py OVERRIDING_ALLOWED, with its reason")
    for f in sorted(allowed):
        if not allowed[f].strip():
            errors.append(f"OVERRIDING_ALLOWED: {f} has no reason")
        elif listed and f not in used:
            errors.append(f"OVERRIDING_ALLOWED: {f} is stale (gone, or no OVERRIDING SYSTEM VALUE outside tests); "
                          "drop the entry")
    return errors


def overriding_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        tree = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/*"]\n',
            "crates/zn-a/Cargo.toml": '[package]\nname = "zn-a"\n',
            "crates/zn-a/src/lib.rs": 'const OK: &str = "INSERT INTO t (a) VALUES ($1)";\n'
                                      '// INSERT INTO t OVERRIDING SYSTEM VALUE in a comment\n'
                                      'const COPY_TEXT: &str = "copy from the left pane";\n'
                                      '#[cfg(test)]\nmod t;\n#[cfg(test)]\nmod tests {\n'
                                      '    const F: &str = "INSERT INTO t OVERRIDING SYSTEM VALUE VALUES (1)";\n}\n',
            "crates/zn-a/src/t.rs": 'const F: &str = "COPY t FROM STDIN";\n',
            "crates/zn-a/src/start.rs": 'const S: &str = "INSERT INTO t (id) OVERRIDING SYSTEM VALUE VALUES ($1)";\n',
            "crates/zn-a/tests/a.rs": 'const F: &str = "INSERT INTO t OVERRIDING SYSTEM VALUE VALUES (1)";\n',
            "crates/zn-a/benches/b.rs": 'const F: &str = "COPY t FROM STDIN";\n',
        }
        allowed = {"crates/zn-a/src/start.rs": "draws its ids from the table's counter"}

        def found(changes: dict[str, str], allow: dict[str, str] | None = None) -> list[str]:
            for path, text in {**tree, **changes}.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text)
            git("add", "-A", cwd=root)
            INDEX_TEXT.pop(root, None)
            return check_overriding(git("ls-files", cwd=root).splitlines(), root, allowed if allow is None else allow)

        assert found({}) == [], found({})
        cases = {
            # Any case, split over a line continuation, in a raw string.
            'const S: &str = "insert into t overriding \\\n    system value values (1)";\n': "OVERRIDING SYSTEM VALUE",
            'const S: &str = r#"MERGE INTO t USING s ON true WHEN NOT MATCHED THEN INSERT (id) '
            'OVERRIDING SYSTEM VALUE VALUES (1)"#;\n': "OVERRIDING SYSTEM VALUE",
            'const S: &str = "INSERT INTO t (id) OVERRIDING USER VALUE VALUES (1)";\n': "OVERRIDING USER VALUE",
            'const S: &str = "COPY t (id) FROM STDIN";\n': "COPY t (id)",
            "const S: &str = \"copy t from '/x.csv'\";\n": "copy t from",
            'const S: &str = "COPY t FROM PROGRAM \'cat\'";\n': "COPY t FROM",
        }
        for text, said in cases.items():
            got = found({"crates/zn-a/src/w.rs": text})
            assert len(got) == 1 and got[0].startswith("crates/zn-a/src/w.rs:1: ") and said in got[0], (text, got)
        (root / "crates/zn-a/src/w.rs").unlink()
        # An allowed file may say OVERRIDING SYSTEM VALUE, never the others.
        never = 'const S: &str = "INSERT INTO t OVERRIDING USER VALUE VALUES (1)";\n'
        got = found({"crates/zn-a/src/start.rs": tree["crates/zn-a/src/start.rs"] + never})
        assert len(got) == 1 and "start.rs:2: " in got[0] and "OVERRIDING USER VALUE" in got[0], got
        # An entry needs its reason, and is stale once its file says it no more (or is gone).
        assert found({}, {**allowed, "crates/zn-a/src/start.rs": " "}) == [
            "OVERRIDING_ALLOWED: crates/zn-a/src/start.rs has no reason"], found({}, {"crates/zn-a/src/start.rs": " "})
        got = found({"crates/zn-a/src/start.rs": "fn x() {}\n"}, {**allowed, "crates/zn-a/src/gone.rs": "r"})
        assert got == ["OVERRIDING_ALLOWED: crates/zn-a/src/gone.rs is stale (gone, or no OVERRIDING SYSTEM VALUE "
                       "outside tests); drop the entry",
                       "OVERRIDING_ALLOWED: crates/zn-a/src/start.rs is stale (gone, or no OVERRIDING SYSTEM VALUE "
                       "outside tests); drop the entry"], got
        # The default list names this repository's files: another tree (these fixtures) has none of them stale.
        INDEX_TEXT.pop(root, None)
        got = check_overriding(git("ls-files", cwd=root).splitlines(), root)
        assert got == [], got


# ── Branch checks | #1090 ──

def workflow_job(workflow: str, name: str) -> str:
    """The text of one job of a workflow, without its `name:` key line; empty when there is none."""
    found = re.search(rf"^  {name}:\n((?:(?:    .*|  #.*)?\n)*)", workflow + "\n", re.M)
    return found[1] if found else ""


def workflow_steps(job: str) -> list[list[str]]:
    """A job's steps as their lines, without comments, blank lines and `timeout-minutes` (a limit changes nothing
    a step does)."""
    steps: list[list[str]] = []
    for line in job.partition("    steps:\n")[2].splitlines():
        if not line.strip() or line.lstrip().startswith("#") or re.match(r"\s+timeout-minutes:", line):
            continue
        if line.startswith("      - "):
            steps.append([])
        if steps:
            steps[-1].append(line.rstrip())
    return steps


# tools/branch_check.py's workflow answers for the rust job only when it builds as that job does, and it must never
# pass for it: a required check of main is matched by its job's name alone, and a run started by hand on a pull
# request's commit reports there too. So: the same steps up to the fetch (`cargo fmt` aside, which pre-commit runs),
# the same build settings, no trigger but `workflow_dispatch`, one job, `check`, under its one exact name, which ci.yml
# never uses, nothing saved to a cache. And
# ci.yml's `repo` job refuses a pull request from a `try/` branch, which the push hook let through without clippy.
BRANCH_FETCH = ["      - run: cargo fetch --locked"]
BRANCH_JOB = "branch check (not a gate)"
BRANCH_REFUSAL = ["      - if: github.event_name == 'pull_request'", "        env:", "          HEAD_REF: ${{ github.head_ref }}",
                  "        run: python3 tools/branch_check.py --pull-request"]


def check_branch_check(files: list[str], cwd: Path) -> list[str]:
    path, ci_path = ".github/workflows/branch-check.yml", ".github/workflows/ci.yml"
    if path not in files:
        return []
    ci, ours = read(ci_path, cwd) or "", read(path, cwd) or ""
    errors = []
    job, rust = workflow_job(ours, "check"), workflow_job(ci, "rust")

    def setup(text: str) -> list[list[str]]:
        steps = workflow_steps(text)
        return steps[:steps.index(BRANCH_FETCH) + 1] if BRANCH_FETCH in steps else []

    theirs = [s for s in setup(rust) if s != ["      - run: cargo fmt --all --check"]]
    mine = setup(job)
    if not mine or mine != theirs:
        at = next((i for i, (a, b) in enumerate(zip(mine, theirs)) if a != b), min(len(mine), len(theirs)))
        named = (mine[at:at + 1] or theirs[at:at + 1] or [["the whole job"]])[0][0].strip()
        errors.append(f"{path}: the steps up to `cargo fetch` differ from the rust job's in {ci_path} (first at: {named}); "
                      "the two are kept the same, so a branch check builds and tests as CI does")
    if bench_parts(job, ours)["build settings"] != bench_parts(rust, ci)["build settings"]:
        errors.append(f"{path}: the runner or the build settings differ from the rust job's in {ci_path}")
    on = re.search(r"^on:[^\n]*\n((?:(?:[ #].*)?\n)*)", ours + "\n", re.M)
    if not on or re.findall(r"^  ([\w-]+):", on[1], re.M) != ["workflow_dispatch"]:
        errors.append(f"{path}: starts by `workflow_dispatch` alone; a pull request and main are ci.yml's")

    def names(workflow: str) -> set[str]:
        """What GitHub calls the jobs' checks: each job's `name:`, or its key."""
        jobs = workflow.partition("\njobs:\n")[2]
        found = {}
        for key in re.findall(r"^  ([\w-]+):\s*(?:#.*)?$", jobs, re.M):
            named = re.search(r"^    name:\s*(.+?)\s*$", workflow_job(workflow, key), re.M)
            found[key] = named[1].strip("\"'") if named else key
        return set(found.values())

    # Read as lines, so a second job or a name written any other way (quoted, an expression) is refused, never missed.
    section = re.split(r"^jobs:[^\n]*\n", ours, maxsplit=1, flags=re.M)[-1]
    keys = [line for line in section.splitlines() if re.match(r" {0,3}[^\s#]", line)]
    named = [line for line in job.splitlines() if re.match(r"    [\"']?name\b", line)]
    if keys != ["  check:"] or named != [f"    name: {BRANCH_JOB}"] or BRANCH_JOB in names(ci):
        errors.append(f"{path}: holds one job, `check`, with the line `name: {BRANCH_JOB}`, and {ci_path} none of that "
                      "name: a run by hand would count as any other check it names on a pull request of the same commit")
    for step in workflow_steps("    steps:\n" + "\n".join(line for line in ours.splitlines() if line.startswith("      "))):
        if any(re.search(r"uses:\s*actions/cache(?:/save)?@", line) for line in step):
            errors.append(f"{path}: a branch check saves no cache; use actions/cache/restore")
    if BRANCH_REFUSAL not in workflow_steps(workflow_job(ci, "repo")):
        errors.append(f"{ci_path}: the repo job does not refuse a pull request from a try/ branch "
                      "(`python3 tools/branch_check.py --pull-request` with HEAD_REF, as its own step)")
    return errors


def branch_check_self_test() -> None:
    setup = ("    steps:\n      - uses: actions/checkout@x\n        timeout-minutes: 3\n      # a comment\n"
             "      - name: Postgres\n        env:\n          PG_IMAGE: p\n        run: |\n          start\n\n          wait\n"
             "      - uses: actions/cache/restore@x\n        with:\n          key: k\n")
    top = 'permissions: {}\nenv:\n  CARGO_INCREMENTAL: "0"\n\njobs:\n'
    ci = ("on:\n  push:\n" + top + "  repo:\n    name: guard\n    steps:\n" + "\n".join(BRANCH_REFUSAL) + "\n"
          "      - run: tools/guard.sh\n\n  rust:\n    name: fmt, clippy, test\n    runs-on: ubuntu-24.04\n" + setup +
          "      - run: cargo fmt --all --check\n      - run: cargo fetch --locked\n      - run: cargo test\n"
          "      - uses: actions/cache/save@x\n\n  deny:\n    runs-on: ubuntu-24.04\n")
    good = ("on:\n  workflow_dispatch:\n    inputs:\n      crates:\n        type: string\n" + top +
            "  check:\n    name: branch check (not a gate)\n    runs-on: ubuntu-24.04\n    timeout-minutes: 65\n" +
            setup.replace("      # a comment\n", "").replace("        env:", "        timeout-minutes: 20\n        env:") +
            "      - run: cargo fetch --locked\n        timeout-minutes: 5\n      - name: run\n        run: x\n")
    path = ".github/workflows/branch-check.yml"
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        (root / ".github/workflows").mkdir(parents=True)

        def found(ours: str, theirs: str = ci) -> list[str]:
            (root / ".github/workflows/ci.yml").write_text(theirs)
            (root / path).write_text(ours)
            git("add", ".github", cwd=root)
            return check_branch_check(git("ls-files", cwd=root).splitlines(), root)

        assert found(good) == [], found(good)
        drift, settings, trigger = "the steps up to", "the build settings differ", "`workflow_dispatch` alone"
        name, cache, refusal = "holds one job", "saves no cache", "does not refuse"
        for old, new, said in (
                ("PG_IMAGE: p", "PG_IMAGE: q", drift), ("          wait\n", "", drift), ("key: k", "key: j", drift),
                ("      - uses: actions/checkout@x\n", "      - uses: actions/checkout@y\n", drift),
                ("cargo fetch --locked", "cargo fetch", drift), ("  check:\n", "  other:\n", drift),
                ("      - run: cargo fetch", "      - run: extra\n      - run: cargo fetch", drift),
                ('CARGO_INCREMENTAL: "0"', 'CARGO_INCREMENTAL: "1"', settings),
                ('CARGO_INCREMENTAL: "0"', 'CARGO_INCREMENTAL: "0"\n  RUSTFLAGS: x', settings),
                ("runs-on: ubuntu-24.04", "runs-on: ubuntu-26.04", settings),
                ("  workflow_dispatch:\n", "  workflow_dispatch:\n  pull_request:\n", trigger),
                ("  workflow_dispatch:\n", "  push:\n", trigger),
                ("branch check (not a gate)", "fmt, clippy, test", name), ("branch check (not a gate)", "\"guard\"", name),
                ("    name: branch check (not a gate)\n", "    name: deny\n", name),
                ("    name: branch check (not a gate)\n", "", name),
                ("    name: branch check (not a gate)\n", "    name: branch check\n", name),
                ("    name: branch check (not a gate)\n", "    name: ${{ inputs.crates }}\n", name),
                ("    name: branch check (not a gate)\n", "    \"name\": branch check (not a gate)\n", name),
                ("        run: x\n", "        run: x\n  second:\n    name: another\n    runs-on: ubuntu-24.04\n", name),
                ("        run: x\n", "        run: x\n  \"rust\":\n    runs-on: ubuntu-24.04\n", name),
                ("        run: x\n", "        run: x\n      - uses: actions/cache/save@x\n", cache),
                ("        run: x\n", "        run: x\n      - uses: actions/cache@x\n", cache)):
            assert good.count(old) == 1, old
            errors = found(good.replace(old, new))
            assert any(said in e for e in errors) and (said == drift or len(errors) == 1), (old, new, errors)
        # ci.yml taking the branch check's own name.
        errors = found(good, ci.replace("name: guard", f"name: {BRANCH_JOB}"))
        assert len(errors) == 1 and name in errors[0], errors
        # The rust job moving on its own, and the refusal gone, weakened or behind another condition.
        assert len(found(good, ci.replace("          start", "          start it"))) == 1
        for old, new in ((BRANCH_REFUSAL[-1], "        run: true"), (BRANCH_REFUSAL[0], "      - if: false"),
                         (BRANCH_REFUSAL[-1], BRANCH_REFUSAL[-1] + "\n        continue-on-error: true"),
                         ("github.head_ref", "github.base_ref")):
            errors = found(good, ci.replace(old, new, 1))
            assert len(errors) == 1 and refusal in errors[0], (old, errors)
    push_hook_self_test()


def push_hook_self_test() -> None:
    """`.githooks/pre-push` as it is, in a made-up repository with stand-ins for cargo, flock and the two tools: clippy
    is skipped only when every pushed ref goes to refs/heads/try/, and the repository checks run each time."""
    hook = Path(__file__).resolve().parent.parent / ".githooks/pre-push"
    clean = {k: v for k, v in os.environ.items() if k not in GIT_REPO_VARS}
    with tempfile.TemporaryDirectory() as tmp:
        root, fakes, said = Path(tmp) / "work", Path(tmp) / "bin", Path(tmp) / "said"
        (root / "tools").mkdir(parents=True)
        fakes.mkdir()
        (root / "tools/check_repo.py").write_text(f"open({str(said)!r}, 'a').write('checks ')\n")
        (root / "tools/push_crates.py").write_text("print('zn-a')\n")
        # flock's own options go first: `-w SECONDS -E 75 LOCK`. The real lock is never touched.
        for name, text in (("cargo", f"printf 'clippy ' >> '{said}'"), ("flock", 'shift 5; exec "$@"')):
            (fakes / name).write_text(f"#!/bin/sh\n{text}\n")
            (fakes / name).chmod(0o755)

        def sh(*args: str) -> str:
            return subprocess.run(["git", "-c", "core.hooksPath=", "-c", "user.name=t", "-c", "user.email=t@example.com",
                                   *args], cwd=root, check=True, capture_output=True, text=True, env=clean).stdout.strip()

        sh("init", "-q")
        sh("add", ".")
        sh("commit", "-q", "-m", "base")
        sh("update-ref", "refs/remotes/origin/main", "HEAD")
        (root / "a.rs").write_text("fn x() {}\n")
        sh("add", ".")
        sh("commit", "-q", "-m", "c")
        head, zero = sh("rev-parse", "HEAD"), "0" * 40

        def push(*refs: str, sha: str = head) -> str:
            said.unlink(missing_ok=True)
            lines = "".join(f"refs/heads/x {sha if not r.startswith(':') else zero} {r.lstrip(':')} {zero}\n" for r in refs)
            done = subprocess.run(["bash", str(hook), "origin", "url"], cwd=root, input=lines, capture_output=True,
                                  text=True, check=False, env={**clean, "PATH": f"{fakes}:{clean['PATH']}"})
            assert done.returncode == 0, done
            return said.read_text() if said.exists() else ""

        assert push("refs/heads/try/x") == "checks ", "a try/ push runs the repository checks and no clippy"
        assert push("refs/heads/try/a/b", "refs/heads/try/c") == "checks "
        for refs in (("refs/heads/fix/x",), ("refs/heads/main",), ("refs/heads/trying/x",), ("refs/heads/try",),
                     ("refs/heads/try/",), ("refs/tags/try/x",), ("refs/heads/fix/try/x",),
                     ("refs/heads/try/x", "refs/heads/fix/x"), ("refs/heads/fix/x", "refs/heads/try/x"),
                     ("refs/heads/try/x", ":refs/heads/fix/x"), (":refs/heads/fix/x", "refs/heads/try/x")):
            assert push(*refs) == "checks clippy ", refs
        # The checks failing stop a try/ push too.
        (root / "tools/check_repo.py").write_text("raise SystemExit(1)\n")
        stopped = subprocess.run(["bash", str(hook), "origin", "url"], cwd=root, capture_output=True, text=True,
                                 input=f"refs/heads/x {head} refs/heads/try/x {zero}\n", check=False,
                                 env={**clean, "PATH": f"{fakes}:{clean['PATH']}"})
        assert stopped.returncode == 1 and "check_repo.py" in stopped.stderr, stopped


# ── One read, one blanked form per file, words before patterns | #1100 ──

# Every agent's commit, every push and CI wait for this tool, so a check never walks text in Python: the pattern
# engine finds the next character that matters, and a file without the word a pattern needs is not searched at all.
# A block comment's edges (they nest); and one TypeScript or JavaScript string, template or comment.
COMMENT_EDGE = re.compile(r"/\*|\*/")
C_TOKEN = re.compile(r"""'(?:[^'\\]++|\\.)*+(?:'|\\?\Z)|"(?:[^"\\]++|\\.)*+(?:"|\\?\Z)|`(?:[^`\\]++|\\.)*+(?:`|\\?\Z)"""
                     r"""|//[^\n]*+|/\*.*?(?:\*/|\Z)""", re.S)
# For blank_ts: what ends a stretch of plain code; a string (which a line end closes too), a comment, a regular
# expression literal (none when its line ends first) and the text of a template up to its `${`, backtick or end.
TS_STOP = re.compile(r"['\"`/]")
TS_STOP_IN_TEMPLATE = re.compile(r"['\"`/{}]")
TS_STRING = {"'": re.compile(r"'(?:[^'\\\n]++|\\.)*+.?", re.S), '"': re.compile(r'"(?:[^"\\\n]++|\\.)*+.?', re.S)}
TS_COMMENT = re.compile(r"//[^\n]*+|/\*.*?(?:\*/|\Z)", re.S)
TS_REGEX = re.compile(r"/(?:[^\\\n\[/]++|\\.|\[(?:[^\\\n\]]++|\\.)*+\])*+/\w*+", re.S)
TS_TEMPLATE_TEXT = re.compile(r"(?:[^\\`$]++|\\.|\$(?!\{))*+", re.S)
TS_LAST_WORD = re.compile(r"[\w$]+\Z")
# The words of a pattern: each of its matches holds at least one, as plain text (lower case for a pattern that reads
# any case). `needed_words_self_test` proves it from the pattern itself, so a new alternative without its word fails.
NEEDED_WORDS: dict[re.Pattern[str], tuple[str, ...]] = {
    CODE: ("ZN-",),
    UNSAFE_CODE: ("unsafe", "no_mangle", "export_name", "link_section"),
    EGRESS_CODE: ("TcpStream", "lookup_host", "to_socket_addrs", "TcpSocket", "UdpSocket", "hyper", "reqwest"),
    EGRESS_GROUP: ("hyper",),
    EGRESS_RENAME: ("hyper",),
    CFG_TEST_MOD: ("#[cfg(test)]",),
    RAW_OPEN: ("open_owned",),
    RAW_CONNECT: ("connect",),
    MEASURED: ("elapsed", "Instant", "duration_since"),
    STATS_FN: ("self",),
    FAIR_NEW: ("Fair",),
    SQL_INCLUDE: ("include_",),
    SQL_CONCAT: ("concat",),
    DERIVE_DEBUG: ("derive",),
    BACKEND_SIGNAL: ("_backend",),
    PASSWORD_WORD: ("ssw", "/etc/"),
    MODULE_PATH: ("modules/",),
    CODE_SETTING: ("ZN_",),
    TS_CLOCK_READ: ("performance", "Date", "hrtime"),
    TS_MEASURED: ("performance", "hrtime"),
    TEST_STDOUT_WORD: ("write", "stdout", "stderr"),
    MIGRATION_DEFINITION: ("id", "MIGRATION"),
    TEST_OUTPUT_RS: ("eprint",),
    TEST_OUTPUT_TS: ("console", "process"),
    OVERRIDING_SYSTEM: ("overriding",),
    OVERRIDING_NEVER: ("overriding", "copy"),
}

ANY_CASE = {pattern for pattern in NEEDED_WORDS if pattern.flags & re.IGNORECASE or "(?i:" in pattern.pattern}
# The letters outside ASCII that a pattern reading any case takes for an ASCII one (a long s for an s, the Kelvin sign
# for a k): a text with one is always searched.
ODD_CASES = "\u017f\u0131\u0130\u212a"


def may_hold(pattern: re.Pattern[str], text: str) -> bool:
    """False only when `text` holds none of `pattern`'s words, so nothing in it can match; True without a word list."""
    words = NEEDED_WORDS.get(pattern)
    if words is None:
        return True
    if pattern in ANY_CASE:
        if any(c in text for c in ODD_CASES):
            return True
        folded = text.encode().lower()
        return any(word.encode() in folded for word in words)
    return any(word in text for word in words)


def finds(pattern: re.Pattern[str], text: str) -> Iterable[re.Match[str]]:
    """`pattern.finditer(text)`, without the search when the text holds none of the pattern's words."""
    return pattern.finditer(text) if may_hold(pattern, text) else ()


def lines_with(pattern: re.Pattern[str], text: str) -> list[tuple[int, str]]:
    """The numbered lines (from 1, as `text.split("\\n")` gives them) that hold a match of `pattern`, which never
    spans a line end."""
    if not may_hold(pattern, text):
        return []
    lines, number, counted, at = [], 1, 0, 0
    while (m := pattern.search(text, at)) is not None:
        start, end = text.rfind("\n", 0, m.start()) + 1, text.find("\n", m.end())
        end = len(text) if end < 0 else end
        number += text.count("\n", counted, start)
        lines.append((number, text[start:end]))
        counted, at = start, end
    return lines


@functools.lru_cache(maxsize=4096)
def codes_in(text: str) -> frozenset[str]:
    """Every error code named in `text`."""
    return frozenset(CODE.findall(text)) if may_hold(CODE, text) else frozenset()


@functools.lru_cache(maxsize=64)
def parsed(source: str) -> ast.Module:
    """A Python source's tree, which nobody changes: several checks read the same file."""
    return ast.parse(source)


def under(folders: Iterable[str], *parts: str) -> tuple[str, ...]:
    """The path prefixes of `folders`, or of these `parts` of each, for one `str.startswith`."""
    return tuple(f"{d}/{p}/" for d in folders for p in parts) if parts else tuple(f"{d}/" for d in folders)


@functools.lru_cache(maxsize=64)
def brackets_or(stops: str) -> re.Pattern[str]:
    """Any bracket, or one of the characters `stops`."""
    return re.compile(f"[()\\[\\]{{}}{re.escape(stops)}]")


def spaces(text: str) -> str:
    """`text` with everything but its newlines turned into spaces."""
    return "\n".join(" " * len(line) for line in text.split("\n")) if "\n" in text else " " * len(text)


def blanked(code: str, ranges: tuple[tuple[int, int], ...]) -> str:
    """`code` with these ranges turned into spaces, newlines kept."""
    out, at = [], 0
    for start, end in ranges:
        out += [code[at:start], spaces(code[start:end])]
        at = end
    return "".join([*out, code[at:]])


def only(code: str, ranges: tuple[tuple[int, int], ...]) -> str:
    """`code` with everything outside these ranges turned into spaces, newlines kept."""
    out, at = [], 0
    for start, end in ranges:
        out += [spaces(code[at:start]), code[start:end]]
        at = end
    return "".join([*out, spaces(code[at:])])


@functools.lru_cache(maxsize=4096)
def test_mod_ranges(code: str) -> tuple[tuple[tuple[int, int], ...], int | None]:
    """The (start, end) of every outermost inline `#[cfg(test)] mod name { ... }` of blanked `code`, in order, and
    None; or no range and the line of a test module whose braces never close."""
    ranges: list[tuple[int, int]] = []
    for m in finds(CFG_TEST_MOD, code):
        if m.group(2) != "{" or (ranges and m.start() < ranges[-1][1]):
            continue  # one inside another closes before it does
        end = closing_brace(code, m.end() - 1)
        if end is None:
            return (), code.count("\n", 0, m.start()) + 1
        ranges.append((m.start(), end + 1))
    return tuple(ranges), None


def closing_brace(code: str, open_at: int) -> int | None:
    """The offset of the brace that closes the one at `open_at`, counting braces only, or None."""
    depth = 0
    for m in BRACE.finditer(code, open_at):
        depth += 1 if m.group(0) == "{" else -1
        if depth == 0:
            return m.start()
    return None


BRACE = re.compile(r"[{}]")


@functools.lru_cache(maxsize=4096)
def test_mod_lines(code: str) -> frozenset[int]:
    """The lines of blanked `code` inside its inline test modules (without_test_mods), blank ones aside."""
    kept, _ = without_test_mods(code)
    if kept is code:
        return frozenset()
    return frozenset(n for n, (a, b) in enumerate(zip(code.split("\n"), kept.split("\n")), 1) if a != b)


@functools.lru_cache(maxsize=4096)
def declared_test_mods(code: str) -> tuple[str, ...]:
    """The name of every `#[cfg(test)] mod name;` of blanked `code`."""
    return tuple(m.group(1) for m in finds(CFG_TEST_MOD, code) if m.group(2) == ";")


def test_mod_files(blank: dict[str, str]) -> Callable[[str], bool]:
    """Whether a path is a file of a `#[cfg(test)] mod name;` of these blanked files: name.rs, and everything under
    name/, beside the declaring file."""
    mods = []
    for f, code in blank.items():
        stem = f.rsplit("/", 1)[0] if f.endswith(("/lib.rs", "/main.rs", "/mod.rs")) else f[:-3]
        mods += [f"{stem}/{name}" for name in declared_test_mods(code)]
    files, folders = {f"{mod}.rs" for mod in mods}, under(mods)
    return lambda f: f in files or f.startswith(folders)


# The word of ALIAS_AS between two blanks: no alias without it.
AS_WORD = re.compile(r"as(?<=\sas)\s")


@functools.lru_cache(maxsize=4096)
def alias_pairs(code: str) -> tuple[tuple[str, str], ...]:
    """Every (name, alias) of blanked `code`: `X as A`, then `type A = path::X;`, each in order."""
    pairs = ALIAS_AS.findall(code) if AS_WORD.search(code) else []
    for alias, target in ALIAS_TYPE.findall(code):
        last = LAST_SEGMENT.search(target)
        if last:
            pairs.append((last.group(1), alias))
    return tuple(pairs)


def ts_last(plain: str, before: str) -> str:
    """What decides whether a `/` after `plain` code opens a regular expression: its last character that is not blank,
    or its last word (`a` for one not in TS_REGEX_WORDS); `before`, what came before it, when it is all blank."""
    plain = plain.rstrip()
    if not plain:
        return before
    word = TS_LAST_WORD.search(plain[-64:])
    if word is None:
        return plain[-1]
    return word.group(0) if word.group(0) in TS_REGEX_WORDS else "a"


def grep_needed(files: list[str], cwd: Path, holds: Callable[[str], bool]) -> bool:
    """Whether a `git grep` over the index can find what `holds` looks for: no when `run` holds every file's text and
    `holds` finds it in none. A path git quotes (it starts with a quote) cannot be read by name, so it always greps."""
    held = INDEX_MANY.get(cwd)
    return held is None or any(f.startswith('"') or f not in held or holds(held[f]) for f in files)


def statements(tree: ast.Module) -> Iterable[ast.AST]:
    """Every statement of a tree: an expression holds none, so only the bodies are walked."""
    waiting: list[ast.AST] = [tree]
    while waiting:
        node = waiting.pop()
        yield node
        for name in ("body", "orelse", "finalbody", "handlers", "cases"):
            held = getattr(node, name, None)
            if isinstance(held, list):
                waiting += held


def always_holds(part: Iterable[tuple[object, Any]], words: tuple[str, ...], any_case: bool) -> bool:
    """Whether every match of a parsed pattern (or part of one) holds one of `words` in full: in a run of plain
    characters, in a group or a repeat that is always there, or in each of its alternatives. Says no when in doubt."""
    run_ = ""
    for op, value in [*part, (None, None)]:
        name = str(op)
        if name == "LITERAL":
            run_ += chr(value).lower() if any_case else chr(value)
            continue
        if any(word in run_ for word in words):
            return True
        run_ = run_ if name in ("AT", "ASSERT", "ASSERT_NOT") else ""  # these take no character
        if name == "BRANCH" and all(always_holds(one, words, any_case) for one in value[1]):
            return True
        if name == "SUBPATTERN" and always_holds(value[3], words, any_case):
            return True
        if name in ("MAX_REPEAT", "MIN_REPEAT", "POSSESSIVE_REPEAT") and value[0] \
                and always_holds(value[2], words, any_case):
            return True
    return False


def needed_words_self_test() -> None:
    from re import _parser  # the pattern as the engine reads it; only this proof needs it

    for pattern, words in NEEDED_WORDS.items():
        assert always_holds(_parser.parse(pattern.pattern, pattern.flags), words, pattern in ANY_CASE), \
            f"self-test: a match of {pattern.pattern!r} may hold none of {words}: add the new alternative's word"
        if pattern in ANY_CASE:
            assert all(w == w.lower() for w in words), f"self-test: {words} must be lower case"
    for source, words, holds in (
            (r"\bab\s+c", ("ab",), True), (r"a(?:b|c)", ("ab",), False), (r"(?:ab|cab)x", ("ab",), True),
            (r"(?:ab)?x", ("ab",), False), (r"(?:ab)+x", ("ab",), True), (r"(ab|cd)", ("ab",), False),
            (r"(ab|cd)", ("ab", "cd"), True), (r"[a]b", ("ab",), True), (r"(?!ab)x", ("ab",), False),
            (r"a\bb", ("ab",), True), (r"a.b", ("ab",), False), (r"AB", ("ab",), False)):
        assert always_holds(_parser.parse(source), words, False) is holds, (source, words)
    # Read in any case, a few letters outside ASCII match an ASCII one: ODD_CASES is all of them.
    every = "".join(map(chr, range(128, 0xD800))) + "".join(map(chr, range(0xE000, 0x110000)))
    assert set(re.findall(r"(?i)[a-z]", every)) == set(ODD_CASES), "self-test: ODD_CASES is not every such letter"
    assert always_holds(_parser.parse("AB"), ("ab",), True)
    for text in ("PASSWORD", "pa\u017f\u017fword", "/etc/" + "shadow"):
        assert may_hold(PASSWORD_WORD, text), text
    assert not may_hold(PASSWORD_WORD, "pass word") and may_hold(re.compile("no list"), "")
    # The same lines as a walk over every line: at the edges of a text, and one line with two matches.
    for text in ("", "a", "x\na", "a\n", "\n\na a\nb\na", "a\r\nb\x0ca\n"):
        every = list(enumerate(text.split("\n"), 1))
        assert lines_with(re.compile("a"), text) == [(n, line) for n, line in every if "a" in line], text
    # check_clock_bounds asks only for the words of a clock read, so those of a measured one are among them.
    assert set(NEEDED_WORDS[TS_MEASURED]) <= set(NEEDED_WORDS[TS_CLOCK_READ])


# Rule 9, one answer for a field (#1080, docs/decisions.md section 7 "One answer for a field"): which fields a caller reads
# is `zn_engine::rights`' answer alone. In non-test Rust code of the channels (the compiler, the server, the logic
# loader) nothing else reads a field's `secret` flag (`.secret`, or a pattern `Field { secret, .. }`), but the files of FIELD_RIGHTS_ALLOWED, each with its reason:
# a channel that tests the flag misses every other reason a field is unreadable. An entry whose file is gone or
# reads no flag is stale.
FIELD_RIGHTS_DIRS = ("crates/zn-engine/src/compile/", "crates/zn-server/src/", "crates/zn-logic/src/")
FIELD_RIGHTS_FILES = ("crates/zn-engine/src/compile.rs",)
FIELD_SECRET = re.compile(r"\.\s*(?P<flag>secret)\b(?!\s*(?:\(|::))"
                          r"|\bField\s*\{(?=(?:[^{}]|\{[^{}]*\})*?(?<![.\w])(?P<bound>secret)\s*[:,}])")
# `-> Field {` opens a function's body, not a pattern.
FIELD_RETURNED = re.compile(r"->[^{};]*$")
FIELD_RIGHTS_ALLOWED = {
    "crates/zn-server/src/records/ops.rs": "what an action's write set may set is the same for every caller: module "
                                           "code never writes a secret field",
}


def check_field_rights(files: list[str], cwd: Path, allowed: dict[str, str] | None = None) -> list[str]:
    if allowed is None:
        allowed, listed = FIELD_RIGHTS_ALLOWED, "tools/check_repo.py" in files
    else:
        listed = True
    errors, used = [], set()
    channels = [f for f in files if f in FIELD_RIGHTS_FILES or f.startswith(FIELD_RIGHTS_DIRS) or f.endswith("Cargo.toml")]
    for f, (text, test_lines) in sorted(rust_non_test(channels, cwd, "src").items()):
        code = blank_rust(text)
        for m in FIELD_SECRET.finditer(code):
            line = code.count("\n", 0, m.start(m.lastgroup)) + 1
            returned = m["bound"] and FIELD_RETURNED.search(code, max(0, m.start() - 200), m.start())
            if line in test_lines or returned:
                continue
            used.add(f)
            if f not in allowed:
                errors.append(f"{f}:{line}: reads a field's `secret` flag: ask zn_engine::rights (Registry::rights) "
                              "which fields the caller reads, or add the file to tools/check_repo.py "
                              "FIELD_RIGHTS_ALLOWED with its reason")
    for f in sorted(allowed):
        if not allowed[f].strip():
            errors.append(f"FIELD_RIGHTS_ALLOWED: {f} has no reason")
        elif listed and f not in used:
            errors.append(f"FIELD_RIGHTS_ALLOWED: {f} is stale (gone, or reads no `secret` flag outside tests); "
                          "drop the entry")
    return errors


def field_rights_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        git("init", "-q", cwd=root)
        tree = {
            "Cargo.toml": '[workspace]\nmembers = ["crates/*"]\n',
            **{f"crates/{c}/Cargo.toml": f'[package]\nname = "{c}"\n' for c in ("zn-engine", "zn-server", "zn-logic")},
            "crates/zn-engine/src/rights.rs": "fn read(f: &Field) -> bool { !f.secret }\n",
            "crates/zn-engine/src/check/fields.rs": "fn x(f: &Field) -> bool { f.secret }\n",
            # A comment, a string, a call, a path, another name or struct, a body after `-> Field` and test code are
            # no read of the flag.
            "crates/zn-server/src/a.rs": '// f.secret\nconst S: &str = "f.secret";\nfn x() { a.secret(); b.secrets; '
                                         'zn_sql::secret::set(); let Held { secret, .. } = h; '
                                         'let Field { name, .. } = f; g(secret); }\n'
                                         'fn z<\'a>() -> &\'a Field { g(secret, 1) }\n'
                                         '#[cfg(test)]\nmod t;\n#[cfg(test)]\nmod tests {\n'
                                         '    fn y(f: &Field) -> bool { f.secret }\n}\n',
            "crates/zn-server/src/a/t.rs": "fn y(f: &Field) -> bool { f.secret }\n",
            "crates/zn-server/src/ops.rs": "fn x(f: &Field) -> bool { f.secret }\n",
            "crates/zn-server/tests/b.rs": "fn x(f: &Field) -> bool { f.secret }\n",
        }
        allowed = {"crates/zn-server/src/ops.rs": "the same for every caller"}

        def found(changes: dict[str, str], allow: dict[str, str] | None = None) -> list[str]:
            for path, text in {**tree, **changes}.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text)
            git("add", "-A", cwd=root)
            INDEX_TEXT.pop(root, None)
            return check_field_rights(git("ls-files", cwd=root).splitlines(), root, allowed if allow is None else allow)

        assert found({}) == [], found({})
        for path in ("crates/zn-engine/src/compile.rs", "crates/zn-engine/src/compile/filter.rs",
                     "crates/zn-server/src/records/fields.rs", "crates/zn-logic/src/load.rs"):
            for text in ("fn x(f: &Field) -> bool {\n    !f.secret\n}\n", "fn x(f: &Field) -> bool {\n    f\n.secret }\n",
                         "fn x(f: &Field) -> bool {\n    matches!(f, Field { secret: true, .. }) }\n",
                         "fn x(Field { kind: Kind::Ref { target }, name,\n  secret, .. }: &Field) {}\n",
                         "fn x(f: &Field) -> &Field { h(f.secret); g(secret, 1) }\n"):
                line = text[:text.index("secret")].count("\n") + 1
                got = found({path: text})
                assert len(got) == 1 and got[0].startswith(f"{path}:{line}:") and "zn_engine::rights" in got[0], (path, got)
            (root / path).unlink()
        # An entry needs its reason, and is stale once its file reads the flag no more (or is gone).
        assert found({}, {"crates/zn-server/src/ops.rs": " "}) == [
            "FIELD_RIGHTS_ALLOWED: crates/zn-server/src/ops.rs has no reason"]
        got = found({"crates/zn-server/src/ops.rs": "fn x() {}\n"}, {**allowed, "crates/zn-server/src/gone.rs": "r"})
        assert got == [f"FIELD_RIGHTS_ALLOWED: crates/zn-server/src/{f}.rs is stale (gone, or reads no `secret` flag "
                       "outside tests); drop the entry" for f in ("gone", "ops")], got
        # The default list names this repository's files: another tree (these fixtures) has none of them stale.
        INDEX_TEXT.pop(root, None)
        got = check_field_rights(git("ls-files", cwd=root).splitlines(), root)
        assert got == [], got


if __name__ == "__main__":
    sys.exit(main())
