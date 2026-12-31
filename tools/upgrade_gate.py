#!/usr/bin/env python3
"""The upgrade gate (routine RO2; docs/decisions.md 5 "RO2 gate"): the release before to this one, with
data, in CI.

    tools/upgrade_gate.py paths --base REV --head REV   prints upgrade=true|false for the changed files
    tools/upgrade_gate.py inputs REV                     the hash of what the zn binary is built from
    tools/upgrade_gate.py seed-check                     the seed against the head's manifests
    tools/upgrade_gate.py gate --old-zn P --new-zn P --old-tree D --work D [--pg-container NAME]
    tools/upgrade_gate.py --self-test

`gate` runs the whole upgrade over the release before's binary and checkout (`--old-zn`, `--old-tree`)
and this one's (`--new-zn`, the repository the tool runs from): the seed through the old record API,
the framework part of the seed and the held tenant, the snapshot, the new migrate, then the six checks
(nothing lost, values kept, both releases serve, a second run changes nothing, the same schema as a
fresh install, new framework tables seeded). Before them, in a database of its own, an upgrade the release before
could not finish is finished by this one (`stopped_run`). Each failure names its check. It talks to Postgres through `psql` and `pg_dump` (the
catalogue and row reads, with a statement timeout) and to `zn serve` over HTTP on 127.0.0.1 only.
Passwords, tokens, secret values and file contents are made here at run time, kept in the work folder
(mode 0700), and never printed. Standard library only.
"""

from __future__ import annotations

import argparse
import fnmatch
import hashlib
import http.client
import json
import os
import random
import re
import secrets
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
from decimal import Decimal
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SEED = Path("spec/upgrade/seed.json")
FIXTURE = Path("spec/upgrade/fixture")

# ── the trigger (decisions 5 "RO2 gate", "The trigger") ──

# The crates whose code an upgrade runs: these and everything they depend on, read from the manifests, since the
# planner and the install compile in names, parsers and indexes from other crates (#676).
TRIGGER_ROOTS = ("zn-install", "zn-schema", "zn-sql")

# A change to any of these runs the gate, and so does one to `src/` or `Cargo.toml` of a crate `dependency_closure`
# finds (a change of features alone does not show in `Cargo.lock`).
# `check_repo.py` fails a Rust file outside them that builds framework migration steps, so a new home for
# migrations cannot slip past the trigger.
FIXED_PATHS = (
    "crates/zn-install/**",
    "crates/zn-schema/**",
    "crates/zn-server/src/migrate.rs",
    # `migrate.rs` takes the control, app and across roles from here.
    "crates/zn-server/src/config.rs",
    "crates/zn-auth/src/schema.rs",
    "crates/zn-cli/src/database.rs",
    # A crate update or a new toolchain changes what zn is built from without touching any path above.
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".cargo/config.toml",
    "modules/*/dist/**",
    "modules/*/schema.lock.json",
    "modules/*/migrations/**",
    "modules/*/data/**",
    "spec/upgrade/**",
    "tools/upgrade_gate.py",
    ".github/workflows/ci.yml",
)


def dependency_closure(roots: tuple[str, ...], root: Path) -> list[str]:
    """The folders (relative to `root`) of `roots` (folders of `crates/`) and of every crate they depend on by path,
    directly or not. Normal and build dependencies, the per-target ones too, and the paths a `workspace = true`
    entry takes from the root manifest; not dev-dependencies, which no upgrade runs. A manifest that cannot be
    read, or a path outside the repository, is an error, so the gate runs (CI) rather than being skipped."""
    root = root.resolve()
    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    shared = workspace.get("workspace", {}).get("dependencies", {})
    found: set[str] = set()
    todo = [f"crates/{name}" for name in roots]
    while todo:
        folder = todo.pop()
        if folder in found:
            continue
        found.add(folder)
        manifest = tomllib.loads((root / folder / "Cargo.toml").read_text(encoding="utf-8"))
        for table in [manifest, *manifest.get("target", {}).values()]:
            for kind in ("dependencies", "build-dependencies"):
                for key, spec in table.get(kind, {}).items():
                    base = root / folder
                    if isinstance(spec, dict) and spec.get("workspace"):
                        base, spec = root, shared.get(key)
                    if isinstance(spec, dict) and "path" in spec:
                        todo.append((base / spec["path"]).resolve().relative_to(root).as_posix())
    return sorted(found)


def trigger_paths(root: Path = ROOT) -> tuple[str, ...]:
    return FIXED_PATHS + tuple(path for folder in dependency_closure(TRIGGER_ROOTS, root)
                               for path in (f"{folder}/src/**", f"{folder}/Cargo.toml"))


PATHS = trigger_paths()


def matches(path: str, pattern: str) -> bool:
    """Whether `path` falls under `pattern` (`**` any depth, `*` one segment)."""
    parts, pat = path.split("/"), pattern.split("/")
    if pat[-1] == "**":
        return len(parts) > len(pat) - 1 and matches_segments(parts[: len(pat) - 1], pat[:-1])
    return matches_segments(parts, pat)


def matches_segments(parts: list[str], pattern: list[str]) -> bool:
    return len(parts) == len(pattern) and all(fnmatch.fnmatchcase(p, q) for p, q in zip(parts, pattern))


def triggered(files: list[str]) -> bool:
    """An empty list runs the gate (fails safe), as the `changes` job's other outputs do."""
    return not files or any(matches(f, p) for f in files for p in PATHS)


def git(*args: str, cwd: Path = ROOT) -> str:
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True, timeout=120).stdout


# ── the old binary's cache key (decisions 5 "RO2 gate", "Two binaries without twice the build") ──

# What `zn` is built from: the crates, the workspace files and every path outside `crates/` a crate's
# source compiles in. Not `modules/`: zn reads modules at run time from the module path.
INPUTS = (
    "crates",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    ".cargo/config.toml",
    "packages/sdk/src",
    "spec",
    "docs/error-codes.md",
)

INCLUDE = re.compile(r'include_(?:str|bytes)!\(\s*"([^"]+)"')


def inputs_hash(rev: str, cwd: Path = ROOT) -> str:
    """The SHA-256 of the git object ids of `INPUTS` at `rev`; a missing input counts as missing."""
    h = hashlib.sha256()
    for path in INPUTS:
        try:
            oid = git("rev-parse", f"{rev}:{path}", cwd=cwd).strip()
        except subprocess.CalledProcessError:
            oid = "missing"
        h.update(f"{path} {oid}\n".encode())
    return h.hexdigest()


def compiled_in(root: Path) -> list[str]:
    """Every file a crate's source names in `include_str!` or `include_bytes!`, relative to `root`."""
    found = set()
    for rs in sorted((root / "crates").glob("*/src/**/*.rs")):
        for m in INCLUDE.finditer(rs.read_text(encoding="utf-8")):
            target = (rs.parent / m.group(1)).resolve()
            try:
                found.add(target.relative_to(root.resolve()).as_posix())
            except ValueError:
                found.add(str(target))
    return sorted(found)


def outside_inputs(files: list[str]) -> list[str]:
    return [f for f in files if not any(f == i or f.startswith(i + "/") for i in INPUTS)]


# ── the allowlists (decisions 5 "RO2 gate", "What is compared") ──

# Tables a migration empties or thins on purpose: {table: {"migration": id, "reason": text}}.
ROW_DROPS: dict[str, dict[str, str]] = {}

# Columns a migration changes on purpose: {"table.column": {"migration": id, "reason": text}}. They are
# left out of both digests of check 2.
VALUE_CHANGES: dict[str, dict[str, str]] = {}

# What every install run rewrites by design: {"table" or "table.column": reason}. Left out of checks 2
# and 4; the `--all-tenants` run of check 4 must change exactly these tables.
RUN_BOOKKEEPING: dict[str, str] = {
    "zn_tenant_sync.synced_at": "every run that moves a tenant stamps when it finished the tenant's target",
}

# What the upgrade run may move on any release and a second run does not: {"table.column": reason}. Left out of
# check 2 only, with no migration to name; check 4 still compares them, so a second run must leave them alone.
UPGRADE_RUN: dict[str, str] = {
    "zn_tenant_sync.sync_sha256": "the data half's sync key moves by design whenever a release changes a module's "
    "manifest or zn-install's SOURCES or SYNC_VERSION, so every tenant runs the data half once more (decisions 5 "
    "\"Tenants already up to date\")",
}

# What a run that upgrades a module rewrites by design: {"table.column": reason}. Left out of check 2 only when
# a module's manifest differs between the release before and this one: zn_module's columns only on the rows of
# such a module, whose version must then be the head manifest's; the audit head's only for a tenant that
# moved a module, whose new zn_audit rows must then be exactly the head's step, all module.install. Not in
# RUN_BOOKKEEPING: a second run upgrades nothing, so check 4 holds these columns still.
MODULE_UPGRADE: dict[str, str] = {
    "zn_module.version": "the module's new version",
    "zn_module.manifest_sha256": "the new manifest's digest",
    "zn_module.installed": "the new manifest itself",
    "zn_module.logic_sha256": "the new logic bundle's digest",
    "zn_module.installed_at": "when the new manifest was installed",
    "zn_relaxed_mark.release_id": "a run that changes a module marks the newest release",
    "zn_relaxed_mark.marked_at": "when that run marked it",
    "zn_audit_head.seq": "each upgrade appends one module.install record per tenant (checked on its own)",
    "zn_audit_head.hash": "the chain's head moves with that record",
    "zn_audit_head.last_at": "the time of that record",
}

# What a run that records a new schema release rewrites by design, a release whose plan changed with no module
# upgrade included (the first run of a framework that plans more, such as the installed numbered fields'
# unique indexes, #573): {"table.column": reason}. Left out of check 2 only when the upgrade recorded a
# zn_schema_release row, and the mark must then name the newest one; check 4 still compares them.
RELEASE_RECORD: dict[str, str] = {
    "zn_schema_release.phase": "a run that records a release first runs the contract of the one before "
    "(`release_phase_problem`: expanded to contracted only)",
    "zn_schema_release.steps": "a contracted release's steps are cleared, nothing runs them again",
    "zn_relaxed_mark.release_id": "a run that records a release marks it as the newest",
    "zn_relaxed_mark.marked_at": "when that run marked it",
}

# Framework tables no path of the release before can write: {table: reason}.
UNSEEDED: dict[str, str] = {
    "zn_blob_trash": "a blob reaches the trash only when its last file is deleted, which the release "
    "before's routes do not do yet",
    "zn_file_derived": "only image uploads get previews; the fixture's file field takes text",
    "zn_module_step": "a data step's progress row lives only while the step runs for a tenant; a finished "
    "step leaves none",
    "zn_cascade": "only a delete too big for one request starts a delete job, and no route of the release "
    "before starts one yet",
    "zn_cascade_work": "a delete job's records, written only by the job no route of the release before starts "
    "yet",
    "zn_cascade_value": "a delete job's check pass scratch values, written only while a job no route of the "
    "release before starts checks its records",
}

# Framework tables the release before writes only for the held tenant, so they must hold rows there
# instead of in the framework tenants: {table: reason}.
HOLD_TABLES = {
    "zn_tenant_hold": "a hold: a moved tenant's hold row is deleted by the run that moves it",
    "zn_tenant_hold_release": "a hold's release record",
    "zn_audit": "the audited operator actions the release before has: a hold's release",
    "zn_audit_head": "the head of the audit chain those records start",
}

MIGRATION_ID = re.compile(r"^[a-z]+-\d{4}-[a-z0-9-]+$")


def allowlist_problems(framework_ids: set[str] | None = None,
                       tables: dict[str, list[str]] | None = None) -> list[str]:
    """Every entry has its reason, names a table and column that exist (when `tables`, {table: columns}, is
    given) and, for the two
    migration lists, a migration of the head's lists (when `framework_ids` is given)."""
    out = []
    for name, entries in (("ROW_DROPS", ROW_DROPS), ("VALUE_CHANGES", VALUE_CHANGES)):
        for key, e in entries.items():
            if not str(e.get("reason", "")).strip():
                out.append(f"{name} {key}: no reason")
            mig = str(e.get("migration", ""))
            if not MIGRATION_ID.match(mig) and not mig.startswith("module:"):
                out.append(f"{name} {key}: migration {mig!r} is neither a framework id nor module:<name>@<version>")
            elif framework_ids is not None and MIGRATION_ID.match(mig) and mig not in framework_ids:
                out.append(f"{name} {key}: migration {mig} is in no framework list")
    for name, entries in (("RUN_BOOKKEEPING", RUN_BOOKKEEPING), ("UPGRADE_RUN", UPGRADE_RUN), ("UNSEEDED", UNSEEDED),
                          ("MODULE_UPGRADE", MODULE_UPGRADE), ("RELEASE_RECORD", RELEASE_RECORD)):
        for key, reason in entries.items():
            if not str(reason).strip():
                out.append(f"{name} {key}: no reason")
    if tables is not None:
        for name, keys in (
            ("ROW_DROPS", ROW_DROPS),
            ("VALUE_CHANGES", VALUE_CHANGES),
            ("RUN_BOOKKEEPING", RUN_BOOKKEEPING),
            ("UPGRADE_RUN", UPGRADE_RUN),
            ("UNSEEDED", UNSEEDED),
            ("MODULE_UPGRADE", MODULE_UPGRADE),
            ("RELEASE_RECORD", RELEASE_RECORD),
        ):
            for key in keys:
                table, _, column = key.partition(".")
                if table not in tables:
                    out.append(f"{name} {key}: no such table (a stale entry)")
                elif column and column not in tables[table]:
                    out.append(f"{name} {key}: no such column (a stale entry)")
    return out


# ── the seed ──


def load_seed(root: Path) -> dict:
    return json.loads((root / SEED).read_text(encoding="utf-8"))


def expand(records: list[dict]) -> list[dict]:
    """The records with each `repeat` written out."""
    out = []
    for r in records:
        n = r.get("repeat")
        if n is None:
            out.append(r)
            continue
        for i in range(1, int(n) + 1):
            out.append({"key": r["key"].replace("{n}", str(i)), "values": fill(r["values"], str(i))})
    return out


def fill(v, n: str):
    if isinstance(v, str):
        return v.replace("{n}", n)
    if isinstance(v, list):
        return [fill(x, n) for x in v]
    if isinstance(v, dict):
        return {k: fill(x, n) for k, x in v.items()}
    return v


def manifests(module_dirs: list[Path]) -> dict[str, dict]:
    """Model id to its manifest entry, over the modules in `module_dirs`."""
    models = {}
    for d in module_dirs:
        for m in sorted(d.glob("*/dist/manifest.json")):
            for model in json.loads(m.read_text(encoding="utf-8")).get("models", []):
                models[model["id"]] = model
    return models


def head_module_dirs(root: Path) -> list[Path]:
    return [root / "modules", *sorted((root / FIXTURE).glob("*"))]


def seed_problems(seed: dict, models: dict[str, dict]) -> list[str]:
    """Every model and field the seed names exists (in the head's manifests); keys are unique per
    tenant; references point at an earlier record or a shipped key; the held tenant is marked."""
    out = []
    if seed.get("format") != 1:
        out.append("seed: format must be 1")
    tenants = seed.get("tenants", [])
    if sum(1 for t in tenants if t.get("framework")) < 2:
        out.append("seed: two framework tenants are needed")
    if sum(1 for t in tenants if t.get("held")) != 1:
        out.append("seed: exactly one held tenant is needed")
    for t in tenants:
        keys = {"main", "admin"}
        for model, records in t.get("records", {}).items():
            fields = {f["name"]: f for f in models.get(model, {}).get("fields", [])}
            if model not in models:
                out.append(f"seed {t['key']}: unknown model {model}")
                continue
            for r in expand(records):
                if r["key"] in keys:
                    out.append(f"seed {t['key']}: key {r['key']} twice")
                keys.add(r["key"])
                for name, value in r["values"].items():
                    if name not in fields:
                        out.append(f"seed {t['key']} {model} {r['key']}: unknown field {name}")
                        continue
                    for ref in refs(value):
                        if "." not in ref and ref not in keys:
                            out.append(f"seed {t['key']} {model} {r['key']}: {name} names {ref} before it exists")
    return out


def refs(value) -> list[str]:
    if isinstance(value, dict) and set(value) == {"$key"}:
        return [value["$key"]]
    if isinstance(value, list):
        return [r for v in value for r in refs(v)]
    return []


# ── the gate ──


class Fail(Exception):
    """A check failed: the message names the check."""


def log(msg: str) -> None:
    print(msg, flush=True)


class Pg:
    """`psql` and `pg_dump` against one database of the job's Postgres (the owner, which reads every
    tenant's rows), each with a statement timeout."""

    def __init__(self, host: str, port: str, user: str, dbname: str, container: str | None):
        self.host, self.port, self.user, self.dbname, self.container = host, port, user, dbname, container

    def url(self, user: str | None = None) -> str:
        return f"host={self.host} port={self.port} user={user or self.user} dbname={self.dbname}"

    def query(self, sql: str, timeout: int = 90) -> list[list[str]]:
        env = {**os.environ, "PGOPTIONS": "-c statement_timeout=60s -c lock_timeout=10s"}
        r = subprocess.run(
            ["psql", "-X", "-q", "-v", "ON_ERROR_STOP=1", "-At", "-F", "\t", "-d", self.url(), "-c", sql],
            capture_output=True, text=True, timeout=timeout, env=env,
        )
        if r.returncode != 0:
            raise Fail(f"psql on {self.dbname}: {r.stderr.strip()}")
        return [line.split("\t") for line in r.stdout.splitlines() if line != ""]

    def script(self, path: Path) -> None:
        r = subprocess.run(
            ["psql", "-X", "-q", "-v", "ON_ERROR_STOP=1", "-d", self.url(), "-f", str(path)],
            capture_output=True, text=True, timeout=90,
        )
        if r.returncode != 0:
            raise Fail(f"psql -f {path}: {r.stderr.strip()}")

    def dump_schema(self) -> str:
        args = ["pg_dump", "--schema-only", "--no-owner", "--lock-wait-timeout=10s", "-d", self.dbname, "-U", self.user]
        cmd = ["docker", "exec", self.container, *args] if self.container else [*args[:-2], "-d", self.url()]
        r = subprocess.run(cmd, capture_output=True, text=True, timeout=180)
        if r.returncode != 0:
            raise Fail(f"pg_dump of {self.dbname}: {r.stderr.strip()}")
        return r.stdout


def admin_pg(pg: Pg, dbname: str) -> Pg:
    return Pg(pg.host, pg.port, pg.user, dbname, pg.container)


class Zn:
    """One `zn` binary over one database and module path; every call bounded by a timeout."""

    def __init__(self, binary: Path, pg: Pg, module_path: list[Path], work: Path, port: int):
        self.binary, self.pg, self.module_path, self.work, self.port = binary, pg, module_path, work, port

    def env(self, server: bool, jobs: bool = False) -> dict[str, str]:
        e = {
            "PATH": os.environ.get("PATH", ""),
            "HOME": os.environ.get("HOME", ""),
            # Who set a stored secret or released a hold (audited): the gate itself.
            "USER": "upgrade-gate",
            "ZN_DATABASE_URL": self.pg.url("zn_app"),
            "ZN_CONTROL_DATABASE_URL": self.pg.url("zn_control"),
            "ZN_MODULE_PATH": ":".join(str(p) for p in self.module_path),
            "ZN_BREACHED_FILE": "off",
            "ZN_KEY_FILE": str(self.work / "master.key"),
            "ZN_FILES_STORE": "local",
            "ZN_FILES_DIR": str(self.work / "files"),
            "ZN_FILES_SPOOL_DIR": str(self.work / "spool"),
            "ZN_LISTEN": f"127.0.0.1:{self.port}",
            "ZN_JOBS": "on" if jobs else "off",
            "ZN_LOG": "warn",
        }
        if not server:
            e["ZN_ADMIN_DATABASE_URL"] = self.pg.url()
        return e

    def run(self, *args: str, stdin: str | None = None, timeout: int = 600, check: bool = True) -> subprocess.CompletedProcess:
        r = subprocess.run(
            [str(self.binary), *args], input=stdin, capture_output=True, text=True, timeout=timeout,
            env=self.env(server=False),
        )
        if check and r.returncode != 0:
            raise Fail(f"zn {args[0]} {args[1] if len(args) > 1 else ''} failed ({r.returncode}): {r.stderr.strip()[:2000]}")
        return r

    def migrate(self, *flags: str, text: bool = False) -> dict:
        """`zn migrate --json`; `text`: the release before, whose `zn migrate` may print text only (the
        tenants moved and held are read from its lines, the counts are unknown)."""
        start = time.monotonic()
        if text:
            r = self.run("migrate", "--page-rows", "1", "--lock-wait-ms", "60000", *flags)
            out = {
                "tenants": [int(m) for m in re.findall(r"^tenant (\d+): ", r.stdout, re.M)],
                "held": [int(m) for m in re.findall(r"^tenant (\d+) held", r.stdout, re.M)],
                "statements": "?",
                "round_trips": "?",
            }
        else:
            r = self.run("migrate", "--json", "--page-rows", "1", "--lock-wait-ms", "60000", *flags)
            out = json.loads(r.stdout)
        log(f"  zn migrate {' '.join(flags)}: {len(out['tenants'])} tenant(s) moved, held {out['held']}, "
            f"{out['statements']} statements, {out['round_trips']} round trips, {time.monotonic() - start:.1f} s")
        return out

    def serve(self, jobs: bool = False) -> Server:
        return Server(self, jobs)


class Server:
    """`zn serve` in the background; stopped by its pid, also when a check fails."""

    def __init__(self, zn: Zn, jobs: bool):
        self.zn = zn
        # A server left on the port would answer for this one.
        with socket.socket() as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            try:
                probe.bind(("127.0.0.1", zn.port))
            except OSError as e:
                raise Fail(f"port {zn.port} is in use: {e}") from e
        log_path = zn.work / f"serve-{int(time.time() * 1000)}.log"
        self.log = log_path.open("w")
        self.proc = subprocess.Popen([str(zn.binary), "serve"], stdout=self.log, stderr=subprocess.STDOUT,
                                     env=zn.env(server=True, jobs=jobs), start_new_session=True)
        self.log_path = log_path
        deadline = time.monotonic() + 60
        while time.monotonic() < deadline:
            if self.proc.poll() is not None:
                raise Fail(f"zn serve exited with {self.proc.returncode}: {log_path.read_text()[-2000:]}")
            try:
                if http_call(zn.port, "GET", "/health/ready", "localhost", None, None, timeout=2)[0] == 200:
                    return
            except OSError:
                pass
            time.sleep(0.5)
        self.stop()
        raise Fail(f"zn serve was not ready within 60 s: {log_path.read_text()[-2000:]}")

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=30)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=10)
        self.log.close()

    def __enter__(self) -> Server:
        return self

    def __exit__(self, *_exc) -> None:
        self.stop()


def http_call(port: int, method: str, path: str, host: str, body: bytes | None, headers: dict[str, str] | None,
              timeout: float = 10) -> tuple[int, dict[str, str], bytes]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        h = {"Host": host, "sec-fetch-site": "same-origin", **(headers or {})}
        conn.request(method, path, body=body, headers=h)
        r = conn.getresponse()
        return r.status, {k.lower(): v for k, v in r.getheaders()}, r.read()
    finally:
        conn.close()


COOKIE = "__Host-zn_session"


class Client:
    """The record API of one tenant as one session. A record write sends an `Idempotency-Key` and is
    retried with it (a lost answer replays, nothing is created twice); a request without a key is
    retried only when the connection was refused, so nothing was sent."""

    def __init__(self, port: int, host: str, token: str | None = None):
        self.port, self.host, self.token = port, host, token

    def call(self, method: str, path: str, body=None, key: str | None = None, raw: bytes | None = None,
             content_type: str = "application/json") -> tuple[int, dict, dict]:
        data = raw if raw is not None else (None if body is None else json.dumps(body).encode())
        headers = {"Content-Type": content_type}
        if self.token:
            headers["Cookie"] = f"{COOKIE}={self.token}"
        if key:
            headers["Idempotency-Key"] = key
        for attempt in range(3):
            try:
                status, h, out = http_call(self.port, method, path, self.host, data, headers)
            except ConnectionRefusedError:
                status = None
            except OSError:
                if not key:
                    raise
                status = None
            if status is not None and not (status == 503 and key):
                return status, h, (json.loads(out) if out else {})
            if attempt < 2:
                time.sleep(random.uniform(0, 0.5 * 2**attempt))
        raise Fail(f"{method} {path} on {self.host}: no answer after 3 tries")

    def ok(self, method: str, path: str, body=None, key: str | None = None, expect: tuple[int, ...] = (200, 201, 204)) -> dict:
        status, _, out = self.call(method, path, body, key)
        if status not in expect:
            raise Fail(f"{method} {path} on {self.host}: {status} {json.dumps(out)[:500]}")
        return out


def session(port: int, host: str, login: str, password: str) -> tuple[int, str | None]:
    status, h, _ = http_call(port, "POST", "/api/v1/auth/login", host,
                             json.dumps({"login": login, "password": password}).encode(),
                             {"Content-Type": "application/json"})
    cookie = h.get("set-cookie", "")
    m = re.search(rf"{re.escape(COOKIE)}=([^;]+)", cookie)
    return status, (m.group(1) if m else None)


def token_from(out: str) -> str:
    lines = out.splitlines()
    for i, line in enumerate(lines):
        if line.startswith("sign-in token, shown once") and i + 1 < len(lines):
            return lines[i + 1].strip()
    raise Fail("zn tenant create printed no sign-in token")


def ids_from(out: str) -> tuple[int, int, int]:
    tenant = int(re.search(r"^tenant (\d+) ", out, re.M).group(1))
    m = re.search(r"^company (\d+), user (\d+) ", out, re.M)
    return tenant, int(m.group(1)), int(m.group(2))


class Shipped:
    """Shipped records by key (`base.eur`), found again by their unique fields."""

    def __init__(self, module_dirs: list[Path]):
        self.records: dict[tuple[str, str], dict] = {}
        self.unique: dict[str, list[str]] = {}
        for d in module_dirs:
            for man in sorted(d.glob("*/dist/manifest.json")):
                mod = man.parent.parent
                manifest = json.loads(man.read_text(encoding="utf-8"))
                name = manifest["module"]["name"]
                for model in manifest.get("models", []):
                    uniq = [c["fields"] for c in model.get("constraints", []) if c.get("kind") == "unique"]
                    self.unique[model["id"]] = uniq[0] if uniq else []
                for f in sorted((mod / "data").glob("*.json")):
                    data = json.loads(f.read_text(encoding="utf-8"))
                    for r in data.get("records", []):
                        self.records[(data["model"], f"{name}.{r['key']}")] = r["values"]

    def find(self, client: Client, model: str, key: str) -> int:
        values = self.records.get((model, key))
        fields = self.unique.get(model) or []
        if values is None or not fields:
            raise Fail(f"seed: {key} is no shipped {model} record with a unique field")
        flt = ["and", *[[f, "=", values[f]] for f in fields]] if len(fields) > 1 else [fields[0], "=", values[fields[0]]]
        out = client.ok("POST", f"/api/v1/models/{model}/search", {"filter": flt, "fields": ["id"], "limit": 2})
        if len(out.get("records", [])) != 1:
            raise Fail(f"seed: shipped {key} not found once in {model}")
        return int(out["records"][0]["id"])


def ref_targets(models: dict[str, dict]) -> dict[tuple[str, str], str]:
    out = {}
    for mid, m in models.items():
        for f in m["fields"]:
            target = f["type"].get("model") or f["type"].get("target") or f["type"].get("to")
            if target:
                out[(mid, f["name"])] = target
    return out


class State:
    """What the run made and must remember: tenant ids, hosts, record ids, and the secrets it made
    (in the work folder, 0600, never printed)."""

    def __init__(self, work: Path):
        self.path = work / "state.json"
        self.data = json.loads(self.path.read_text()) if self.path.exists() else {"tenants": {}}

    def save(self) -> None:
        self.path.write_text(json.dumps(self.data))
        self.path.chmod(0o600)

    def tenant(self, key: str) -> dict:
        return self.data["tenants"].setdefault(key, {})


def password() -> str:
    return "Gate-" + secrets.token_urlsafe(24)


def seed_tenants(zn: Zn, seed: dict, state: State, models: dict, shipped: Shipped) -> None:
    """Creates every tenant through the release before's `zn tenant create`."""
    for t in seed["tenants"]:
        admin = f"admin@{t['host']}"
        out = zn.run("tenant", "create", t["name"], "--host", t["host"], "--admin", admin, "--admin-name",
                     f"{t['name']} Admin", "--company-values", json.dumps(t["company_values"])).stdout
        tenant, company, user = ids_from(out)
        s = state.tenant(t["key"])
        s.update({"id": tenant, "host": t["host"], "admin": admin, "admin_id": user, "company": company,
                  "setup_token": token_from(out), "records": {}, "passwords": {}})
    state.save()


def seed_records(zn: Zn, seed: dict, state: State, models: dict, shipped: Shipped) -> None:
    """The records of every tenant through the release before's record API, then the framework part
    in the framework tenants. The server runs with jobs on, so the fixture's schedule fires."""
    targets = ref_targets(models)
    for t in seed["tenants"]:
        s = state.tenant(t["key"])
        host = t["host"]
        setup = Client(zn.port, host, s["setup_token"])
        s["passwords"]["admin"] = password()
        setup.ok("POST", f"/api/v1/models/base:user/records/{s['admin_id']}/password", {"password": s["passwords"]["admin"]})
        status, token = session(zn.port, host, s["admin"], s["passwords"]["admin"])
        if status != 200 or not token:
            raise Fail(f"seed {t['key']}: the administrator does not sign in ({status})")
        c = Client(zn.port, host, token)
        # The administrator also gets every role of the fixture module, which the seed writes.
        roles = c.ok("POST", "/api/v1/models/base:role/search", {"fields": ["key"], "limit": 100})["records"]
        me = c.ok("GET", f"/api/v1/models/base:user/records/{s['admin_id']}")["record"]
        wanted = sorted({*me["roles"], *[r["id"] for r in roles if r["key"].startswith("upgrade_fixture:")]})
        c.ok("PATCH", f"/api/v1/models/base:user/records/{s['admin_id']}", {"values": {"roles": wanted}, "version": me["version"]})
        ids = {"main": s["company"], "admin": s["admin_id"]}
        for model, records in t.get("records", {}).items():
            for r in expand(records):
                values = resolve(r["values"], model, ids, targets, c, shipped)
                if model == "base:user":
                    values.setdefault("company", s["company"])
                    values.setdefault("companies", [values["company"]])
                out = c.ok("POST", f"/api/v1/models/{model}/records", {"values": values},
                           key=f"gate-{t['key']}-{model}-{r['key']}")
                ids[r["key"]] = int(out["record"]["id"])
                s["records"][f"{model}/{r['key']}"] = ids[r["key"]]
                if model == "base:user":
                    pw = password()
                    c.ok("POST", f"/api/v1/models/base:user/records/{ids[r['key']]}/password", {"password": pw})
                    s["passwords"][r["key"]] = pw
        if t.get("framework"):
            framework_part(zn, t, s, c)
        state.save()


def resolve(values: dict, model: str, ids: dict, targets: dict, c: Client, shipped: Shipped) -> dict:
    out = {}
    for name, v in values.items():
        target = targets.get((model, name))
        out[name] = resolve_one(v, target, ids, c, shipped)
    return out


def resolve_one(v, target, ids, c, shipped):
    if isinstance(v, dict) and set(v) == {"$key"}:
        k = v["$key"]
        if k in ids:
            return ids[k]
        if target is None:
            raise Fail(f"seed: {k} is a reference on a field that names no model")
        return shipped.find(c, target, k)
    if isinstance(v, list) and target is not None:
        return [resolve_one(x, target, ids, c, shipped) for x in v]
    return v


def framework_part(zn: Zn, t: dict, s: dict, c: Client) -> None:
    """A stored secret, sessions and a refused sign-in, an uploaded file for a fixture item; the
    request keys came with every record write above."""
    zn.run("secret", "set", t["host"], "gate-secret", "--origins", "https://gate.example.org", "--uses", "zn.call",
           stdin=secrets.token_urlsafe(32))
    body = f"upgrade gate file of {t['key']}\n".encode()
    status, _, out = c.call("POST", "/api/v1/files?model=upgrade_fixture:item&field=attachment&name=gate.txt",
                            raw=body, content_type="text/plain")
    if status != 201:
        raise Fail(f"seed {t['key']}: upload {status} {out}")
    # Attaching a file to a record is not open on the record API yet (`ZN-H408`): the upload alone
    # writes the file and blob rows.
    for user_key in active_users(t, s):
        login = user_login(t, user_key)
        status, _ = session(zn.port, t["host"], login, s["passwords"][user_key])
        if status != 200:
            raise Fail(f"seed {t['key']}: {login} does not sign in ({status})")
    status, _ = session(zn.port, t["host"], s["admin"], "not the password " + secrets.token_hex(4))
    if status != 401:
        raise Fail(f"seed {t['key']}: a wrong password answered {status}")


def active_users(t: dict, s: dict) -> list[str]:
    """The seeded users who may sign in (an inactive one is refused by design)."""
    inactive = {r["key"] for r in t.get("records", {}).get("base:user", []) if r["values"].get("active") is False}
    return [k for k in s["passwords"] if k != "admin" and k not in inactive]


def user_login(t: dict, key: str) -> str:
    for r in t.get("records", {}).get("base:user", []):
        if r["key"] == key:
            return r["values"]["login"]
    raise Fail(f"seed {t['key']}: no user {key}")


# ── the catalogue and the rows ──

TABLES_SQL = """
SELECT c.relname,
  (SELECT string_agg(a.attname, ',' ORDER BY a.attnum) FROM pg_attribute a
    WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped),
  coalesce((SELECT string_agg(a.attname, ',' ORDER BY array_position(i.indkey::int2[], a.attnum))
    FROM pg_index i JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY (i.indkey)
    WHERE i.indrelid = c.oid AND i.indisprimary), '')
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p') AND NOT c.relispartition
ORDER BY 1
"""


def tables(pg: Pg) -> dict[str, dict]:
    """Every table of the database (a partitioned table once, as its parent): its columns and key."""
    out = {}
    for name, cols, pk in pg.query(TABLES_SQL):
        out[name] = {"columns": cols.split(","), "pk": [c for c in pk.split(",") if c]}
    return out


def quote(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def rows(pg: Pg, table: str, info: dict) -> dict[str, dict]:
    """Every row of `table` by its key (the primary key's values, or the row itself with a count
    when it has none)."""
    key = "json_build_array(" + ", ".join(f"t.{quote(c)}" for c in info["pk"]) + ")::text" if info["pk"] else "''"
    out: dict[str, dict] = {}
    for k, row in pg.query(f"SELECT {key}, row_to_json(t)::text FROM {quote(table)} t", timeout=120):
        value = stored_row(row)
        if not info["pk"]:
            base = hashlib.sha256(row.encode()).hexdigest()[:16]
            n = 0
            while f"{base}:{n}" in out:
                n += 1
            k = f"{base}:{n}"
        out[k] = value
    return out


def snapshot(pg: Pg) -> dict:
    """Every table's columns and rows."""
    info = tables(pg)
    return {t: {**i, "rows": rows(pg, t, i)} for t, i in info.items()}


def tenant_of(row: dict) -> str:
    return str(row.get("tenant_id", "-"))


def module_tables(models: dict[str, dict]) -> set[str]:
    return {m.replace(":", "_") for m in models}


def is_module_table(table: str, mods: set[str]) -> bool:
    return table in mods or any(table.startswith(m + "__") for m in mods)


def framework_tables(info: dict[str, dict], models: dict[str, dict]) -> list[str]:
    """Tables keyed by tenant that no installed model owns."""
    mods = module_tables(models)
    return sorted(t for t, i in info.items() if "tenant_id" in i["columns"] and not is_module_table(t, mods))


def rows_problems(snap: dict, framework: list[str], tenant_ids: list[str], held_id: str) -> list[str]:
    """Every framework table holds rows in both framework tenants (the hold tables in the held tenant), and an
    `UNSEEDED` table that does is a stale entry: the seed fills it now, so the gate must check it."""
    out = []
    for t in framework:
        where = [held_id] if t in HOLD_TABLES else tenant_ids
        have = {tenant_of(r) for r in snap[t]["rows"].values()}
        missing = [w for w in where if w not in have]
        if t in UNSEEDED:
            if not missing:
                out.append(f"rows: UNSEEDED {t} is stale: the release before's seed fills it in tenant(s) "
                           f"{', '.join(where)}, so drop the entry and let the gate check its rows")
            continue
        if missing:
            out.append(f"rows: framework table {t} has no row in tenant(s) {', '.join(missing)} before the upgrade "
                       "(seed it, or list it in UNSEEDED with the reason no path of the release before writes it)")
    return out


def excluded(table: str) -> set[str]:
    """Columns left out of the value digests of `table` ("*": the whole table)."""
    out = set()
    for key in [*VALUE_CHANGES, *RUN_BOOKKEEPING, *UPGRADE_RUN]:
        t, _, c = key.partition(".")
        if t == table:
            out.add(c or "*")
    return out


def count_problems(before: dict, after: dict) -> list[str]:
    """Check 1: no table has fewer rows for a tenant after the upgrade, unless `ROW_DROPS` says why."""
    out = []
    for t, b in before.items():
        if t in ROW_DROPS:
            continue
        counts_before: dict[str, int] = {}
        for r in b["rows"].values():
            counts_before[tenant_of(r)] = counts_before.get(tenant_of(r), 0) + 1
        counts_after: dict[str, int] = {}
        for r in after.get(t, {"rows": {}})["rows"].values():
            counts_after[tenant_of(r)] = counts_after.get(tenant_of(r), 0) + 1
        for tenant, n in sorted(counts_before.items()):
            if counts_after.get(tenant, 0) < n:
                out.append(f"check 1 (nothing lost): {t} tenant {tenant}: {n} row(s) before, {counts_after.get(tenant, 0)} after")
    return out


def value_problems(before: dict, after: dict, held: dict | None = None,
                   upgraded: dict[str, str] | None = None) -> list[str]:
    """Check 2: every row present before has, after, the same value in every column it had, outside the
    lists; the held tenant's hold row keeps its id and code with a newer `held_at`. `upgraded` (module name
    to its head version) lets `MODULE_UPGRADE`'s columns move: zn_module's only on those modules' rows, the
    others only on the rows of a tenant that moved one of them (`module_record_problems` checks those rows)."""
    out = []
    movers = moved_modules(before, after) if upgraded else {}
    releases = recorded_releases(before, after)
    for t, b in before.items():
        skip = excluded(t)
        if "*" in skip or t in ROW_DROPS:
            continue
        a_rows = after.get(t, {"rows": {}})["rows"]
        moved = upgrade_columns(t) if upgraded else set()
        cols = [c for c in b["columns"] if c not in skip]
        for k, row in b["rows"].items():
            if held is not None and t == "zn_tenant_hold" and tenant_of(row) == held["id"]:
                out.extend(hold_problems(row, a_rows.get(k)))
                continue
            new = a_rows.get(k)
            if new is None:
                out.append(f"check 2 (values kept): {t} row {k} is gone")
                continue
            scope = tenant_of(row)  # "-" on a table of no tenant (the relax mark): it moves when any tenant did
            row_moved = moved if scope in movers or (scope == "-" and movers) else set()
            if scope == "-" and releases:
                row_moved = row_moved | release_columns(t)
                if "release_id" in release_columns(t) and new.get("release_id") != row.get("release_id") \
                        and new.get("release_id") != releases[-1]:
                    out.append(f"check 2 (values kept): {t} row {k} marks release {new.get('release_id')}, not "
                               f"the newest the upgrade recorded ({releases[-1]})")
            if t == "zn_schema_release" and releases:
                out.extend(release_phase_problem(k, row, new))
            if t == "zn_module":
                module = str(row.get("module"))
                row_moved = moved if upgraded and module in upgraded else set()
                if row_moved and new.get("manifest_sha256") != row.get("manifest_sha256") \
                        and new.get("version") != upgraded[module]:
                    out.append(f"check 2 (values kept): zn_module row {k} has version {new.get('version')!r}, "
                               f"not the head manifest's {upgraded[module]!r}")
            for c in [c for c in cols if c not in row_moved]:
                if row.get(c) != new.get(c):
                    out.append(f"check 2 (values kept): {t} row {k} column {c} changed "
                               "(list it in VALUE_CHANGES with its migration and reason if that is the purpose)")
    return out


def hold_problems(before: dict, after: dict | None) -> list[str]:
    if after is None:
        return ["check 2 (values kept): the held tenant's hold row is gone, but the tenant must still be held"]
    out = []
    for c in ("id", "tenant_id", "code"):
        if before.get(c) != after.get(c):
            out.append(f"check 2 (values kept): the held tenant's hold changed its {c}")
    if not str(after.get("held_at") or "") > str(before.get("held_at") or ""):
        out.append("check 2 (values kept): the held tenant's hold was not held again by the new run")
    if after.get("released_at") is not None:
        out.append("check 2 (values kept): the held tenant's hold is still released after a new cause")
    return out


def second_run_problems(plan: dict, second: dict, idle: dict) -> list[str]:
    """Check 4: nothing is pending, the second run does no work and sends what a run with nothing to
    do on a fresh install sends."""
    out = []
    label = "check 4 (a second run changes nothing):"
    if plan["framework_pending"] or plan["steps"]:
        out.append(f"{label} zn plan still lists {plan['framework_pending']} and "
                   f"{len(plan['steps'] or [])} step(s)")
    if second["framework_applied"] or second["steps_ran"] or second["tenants"] or second["holds"]:
        out.append(f"{label} the second run did work: {json.dumps(second)[:500]}")
    if (second["statements"], second["round_trips"]) != (idle["statements"], idle["round_trips"]):
        out.append(f"{label} the second run sent {second['statements']} statements in {second['round_trips']} round "
                   f"trips, a run with nothing to do on a fresh install {idle['statements']} in {idle['round_trips']}")
    return out


def changed(before: dict, after: dict) -> set[str]:
    """`table.column` for every column a row present before changed, `table` for a row gone."""
    out = set()
    for t, b in before.items():
        a_rows = after.get(t, {"rows": {}})["rows"]
        for k, row in b["rows"].items():
            new = a_rows.get(k)
            if new is None:
                out.add(t)
                continue
            for c in b["columns"]:
                if row.get(c) != new.get(c):
                    out.add(f"{t}.{c}")
    return out


def bookkeeping_problems(changes: set[str]) -> list[str]:
    """Check 4: the `--all-tenants` run changed exactly what `RUN_BOOKKEEPING` lists."""
    out = []
    for ch in sorted(changes):
        t = ch.split(".")[0]
        if ch not in RUN_BOOKKEEPING and t not in RUN_BOOKKEEPING:
            out.append(f"check 4 (a second run changes nothing): the --all-tenants run changed {ch}")
    for entry in sorted(RUN_BOOKKEEPING):
        hit = entry in changes if "." in entry else any(c == entry or c.startswith(entry + ".") for c in changes)
        if not hit:
            out.append(f"check 4: RUN_BOOKKEEPING {entry} was not changed by the --all-tenants run (a stale entry)")
    return out


# ── the schema comparison (check 5) ──

DUMP_SKIP = re.compile(r"^(--|SET |SELECT pg_catalog\.set_config|\\restrict|\\unrestrict)")
MONTH = re.compile(r"_p(\d{6})\b")


def statements(dump: str) -> list[str]:
    lines = [ln for ln in dump.splitlines() if ln.strip() and not DUMP_SKIP.match(ln)]
    out, cur = [], []
    for ln in lines:
        cur.append(ln)
        if ln.rstrip().endswith(";"):
            out.append("\n".join(cur))
            cur = []
    if cur:
        out.append("\n".join(cur))
    return out


def normalise(stmt: str) -> str:
    """A table's columns as a sorted set (an upgrade adds a column last where a fresh install puts it
    in declared order); everything else as it is."""
    m = re.match(r"(?s)^(CREATE TABLE [^(]+\()\n(.*)\n(\).*)$", stmt)
    if not m:
        return stmt
    cols = sorted(c.strip().rstrip(",") for c in m.group(2).split("\n"))
    return m.group(1) + "\n" + ",\n".join(cols) + "\n" + m.group(3)


def months(stmts: list[str]) -> set[str]:
    return {mo for s in stmts for mo in MONTH.findall(s)}


def drop_retired(stmts: list[str], retired: set[tuple[str, str]]) -> list[str]:
    """The upgraded side without what the head's lockfiles retire: a retired table's statements, a
    retired column's line in its table and the statements naming that table and column together."""
    out = []
    for s in stmts:
        keep = True
        for table, column in retired:
            named = re.search(rf"\b{re.escape(table)}\b", s)
            if not named:
                continue
            if column == "":
                keep = False
            elif s.startswith("CREATE TABLE"):
                lines = [ln for ln in s.split("\n") if not re.match(rf"\s*{re.escape(column)}\s", ln)]
                # The line before the closing parenthesis loses its comma, as pg_dump writes it.
                if len(lines) >= 2 and lines[-1].startswith(")"):
                    lines[-2] = lines[-2].rstrip(",")
                s = "\n".join(lines)
            elif re.search(rf"\b{re.escape(column)}\b", s):
                keep = False
        if keep:
            out.append(s)
    return out


def schema_problems(upgraded: list[str], fresh: list[str], retired: set[tuple[str, str]]) -> list[str]:
    common = months(upgraded) & months(fresh)

    def keep(s: str) -> bool:
        return all(mo in common for mo in MONTH.findall(s))

    a = sorted(normalise(s) for s in drop_retired(upgraded, retired) if keep(s))
    b = sorted(normalise(s) for s in fresh if keep(s))
    if a == b:
        return []
    import difflib

    diff = list(difflib.unified_diff(b, a, "fresh install", "upgraded", lineterm="", n=0))
    return ["check 5 (the same schema as a fresh install): the schemas differ:\n" + "\n".join(diff[:120])]


CATALOGUE_SQL = {
    "table grants": """SELECT c.relname, coalesce(pg_get_userbyid(nullif(a.grantee, 0)), 'PUBLIC'), a.privilege_type
        FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace, aclexplode(c.relacl) a
        WHERE n.nspname = 'public' ORDER BY 1, 2, 3""",
    "function grants": """SELECT p.oid::regprocedure::text, coalesce(pg_get_userbyid(nullif(a.grantee, 0)), 'PUBLIC'),
        a.privilege_type FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace, aclexplode(p.proacl) a
        WHERE n.nspname = 'public' ORDER BY 1, 2, 3""",
    "default privileges": """SELECT pg_get_userbyid(d.defaclrole), d.defaclobjtype::text, coalesce(d.defaclacl::text, '')
        FROM pg_default_acl d ORDER BY 1, 2, 3""",
    "row-level security": """SELECT c.relname, c.relrowsecurity::text, c.relforcerowsecurity::text FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p')
        ORDER BY 1""",
    "policies": """SELECT tablename, policyname, cmd, roles::text, coalesce(qual, ''), coalesce(with_check, '')
        FROM pg_policies WHERE schemaname = 'public' ORDER BY 1, 2""",
}


def catalogue(pg: Pg) -> dict[str, set[tuple[str, ...]]]:
    return {name: {tuple(r) for r in pg.query(sql)} for name, sql in CATALOGUE_SQL.items()}


def catalogue_problems(upgraded: dict, fresh: dict, retired: set[tuple[str, str]]) -> list[str]:
    def months_of(cat: dict) -> set[str]:
        return {mo for rows_ in cat.values() for r in rows_ for mo in MONTH.findall(" ".join(r))}

    common = months_of(upgraded) & months_of(fresh)
    gone = {t for t, c in retired if c == ""}

    def keep(r: tuple[str, ...]) -> bool:
        return all(mo in common for mo in MONTH.findall(" ".join(r))) and r[0] not in gone

    out = []
    for name in CATALOGUE_SQL:
        a = {r for r in upgraded[name] if keep(r)}
        b = {r for r in fresh[name] if keep(r)}
        if a != b:
            out.append(f"check 5 (the same schema as a fresh install): {name} differ: only upgraded "
                       f"{sorted(a - b)[:20]}, only fresh {sorted(b - a)[:20]}")
    return out


def retired_names(head: Path, old_tree: Path) -> set[tuple[str, str]]:
    """What the head's lockfiles retire, named as the release before's manifests name it: (table, "")
    for a model, (table, column) for a field."""
    out: set[tuple[str, str]] = set()
    old = manifests([old_tree / "modules"])
    by_stable = {(m.split(":")[0], mm["stable_id"]): m for m, mm in old.items()}
    for lock in sorted((head / "modules").glob("*/schema.lock.json")):
        data = json.loads(lock.read_text(encoding="utf-8"))
        module = json.loads((lock.parent / "dist/manifest.json").read_text(encoding="utf-8"))["module"]["name"]
        # A retired model or field is `{"name", "id"}` in the lockfile: the id counts, a name can be taken again.
        for sid in (r["id"] for r in data.get("retired_models", [])):
            if (module, sid) in by_stable:
                out.add((by_stable[(module, sid)].replace(":", "_"), ""))
        for model_id, entry in data.get("models", {}).items():
            fields = {f["stable_id"]: f["name"] for f in old.get(model_id, {}).get("fields", [])}
            for sid in (r["id"] for r in entry.get("retired_fields", [])):
                if sid in fields:
                    out.add((model_id.replace(":", "_"), fields[sid]))
    return out


# ── reading the seed back (checks 2 and 3) ──


def read_back(port: int, seed: dict, state: State, tenants: list[str], label: str) -> list[str]:
    """Every seeded user of `tenants` signs in, and every seeded record reads as the seed wrote it."""
    out = []
    for t in seed["tenants"]:
        if t["key"] not in tenants:
            continue
        s = state.tenant(t["key"])
        status, token = session(port, t["host"], s["admin"], s["passwords"]["admin"])
        if status != 200:
            out.append(f"{label}: the administrator of {t['key']} does not sign in ({status})")
            continue
        for user_key in active_users(t, s):
            st, _ = session(port, t["host"], user_login(t, user_key), s["passwords"][user_key])
            if st != 200:
                out.append(f"{label}: seeded user {user_key} of {t['key']} does not sign in ({st})")
        c = Client(port, t["host"], token)
        for ref, wanted in s["values"].items():
            model, _, key = ref.partition("/")
            rid = s["records"][ref]
            status, _, body = c.call("GET", f"/api/v1/models/{model}/records/{rid}")
            if status != 200:
                out.append(f"{label}: {t['key']} {ref} reads {status}")
                continue
            out.extend(f"{label}: {t['key']} {ref} {p}" for p in record_problems(body["record"], wanted))
    return out


def same(got, wanted) -> bool:
    if isinstance(wanted, list) and isinstance(got, list):
        return sorted(map(json.dumps, got)) == sorted(map(json.dumps, wanted))
    if isinstance(wanted, str) and isinstance(got, str) and re.fullmatch(r"-?\d+(\.\d+)?", wanted):
        try:
            return Decimal(got) == Decimal(wanted)
        except ArithmeticError:
            return False
    return got == wanted


def refused_as_held(port: int, host: str, login: str, pw: str) -> list[str]:
    out = []
    status, _, body = http_call(port, "POST", "/api/v1/auth/login", host,
                                json.dumps({"login": login, "password": pw}).encode(), {"Content-Type": "application/json"})
    code = json.loads(body).get("code") if body else None
    if (status, code) != (503, "ZN-H426"):
        out.append(f"check 3 (both releases serve): sign-in on the held tenant answered {status} {code}, not 503 ZN-H426")
    status, _, body = http_call(port, "POST", "/api/v1/models/base:user/search", host, b"{}", {"Content-Type": "application/json"})
    code = json.loads(body).get("code") if body else None
    if (status, code) != (503, "ZN-H426"):
        out.append(f"check 3 (both releases serve): a read on the held tenant answered {status} {code}, not 503 ZN-H426")
    return out


# ── the gate itself ──


def fixture(tree: Path, head: Path, version: int) -> Path:
    """The fixture folder of `version`: the release before's when it has one, else the head's."""
    own = tree / FIXTURE / str(version)
    return own if own.is_dir() else head / FIXTURE / str(version)


def wait_for_jobs(pg: Pg, tenant_ids: list[str], seconds: int = 90) -> None:
    """The fixture's schedule fires once a minute: wait until each framework tenant ran a job."""
    deadline = time.monotonic() + seconds
    ids = ",".join(tenant_ids)
    while time.monotonic() < deadline:
        n = pg.query(f"SELECT count(DISTINCT tenant_id) FROM zn_job WHERE tenant_id IN ({ids})")[0][0]
        if int(n) == len(tenant_ids):
            return
        time.sleep(2)
    raise Fail(f"seed: the fixture's schedule ran no job in every framework tenant within {seconds} s")


# ── the stopped run (decisions 5 "RO2 gate", #985) ──

def new_index(before: list[Path], after: list[Path]) -> str | None:
    """The name of an index the modules in `after` declare and those in `before` do not: a field's own index
    (`index: true`) on a model both have; None when there is none. A wrong name shows: the run the gate stops with
    it would not fail."""
    old = manifests(before)
    for model_id, model in sorted(manifests(after).items()):
        had = {f["name"] for f in old.get(model_id, {}).get("fields", []) if f.get("index")}
        for f in model["fields"]:
            if model_id in old and f.get("index") and f["name"] not in had:
                return f"{model_id.replace(':', '_')}__{f['name']}__ix"
    return None


def stopped_run(old_zn: Path, new_zn: Path, stop: Pg, old_tree: Path, head: Path, seed: dict, work: Path,
                port: int) -> list[str]:
    """The release before's upgrade stops part way, and this release finishes it with the same modules: it runs the
    steps the stopped run recorded, whatever its own planner would plan now. Then this release's own modules
    contract it and move on. A table that holds the name of an index of the upgrade stops the run."""
    label = "the stopped upgrade:"
    dirs = [fixture(old_tree, head, v) for v in (1, 2)]
    name = new_index(dirs[:1], dirs[1:])
    if name is None:  # the release before's own fixture builds no index in version 2
        dirs = [head / FIXTURE / str(v) for v in (1, 2)]
        name = new_index(dirs[:1], dirs[1:])
    if name is None:
        return [f"{label} fixture version 2 declares no index that version 1 has not, so nothing can stop its run"]

    def zn(binary: Path, modules: Path, version: Path) -> Zn:
        return Zn(binary, stop, [modules, version], work, port)

    def newest() -> str:
        return stop.query("SELECT phase FROM zn_schema_release ORDER BY id DESC LIMIT 1")[0][0]

    stop.script(old_tree / "dev/initdb/01-roles.sql")
    old1 = zn(old_zn, old_tree / "modules", dirs[0])
    old1.migrate("--contract", text=True)
    t = next(t for t in seed["tenants"] if not t.get("held"))
    old1.run("tenant", "create", t["name"], "--host", t["host"], "--admin", f"admin@{t['host']}", "--admin-name",
             f"{t['name']} Admin", "--company-values", json.dumps(t["company_values"]))
    stop.query(f"CREATE TABLE {quote(name)} (x int)")
    r = zn(old_zn, old_tree / "modules", dirs[1]).run("migrate", check=False)
    if r.returncode == 0 or newest() != "expanding":
        return [f"{label} the release before was not stopped by a table named {name}: exit {r.returncode}, its newest "
                f"release is {newest()}, not expanding"]
    log(f"  stopped at {name}: {(r.stderr.strip().splitlines() or ['no message'])[-1][:300]}")
    stop.query(f"DROP TABLE {quote(name)}")
    stop.script(head / "dev/initdb/01-roles.sql")
    out = []
    try:
        zn(new_zn, old_tree / "modules", dirs[1]).migrate()
        if newest() != "expanded":
            out.append(f"{label} this release left it {newest()}, not expanded")
        if name not in indexes(stop):
            out.append(f"{label} this release did not build {name}")
        zn(new_zn, head / "modules", head / FIXTURE / "2").migrate("--contract")
        if newest() != "contracted":
            out.append(f"{label} the newest release is {newest()} after a run with --contract")
    except Fail as e:
        out.append(f"{label} this release does not finish it: {e}")
    return out


def gate(args: argparse.Namespace) -> int:
    head = ROOT
    old_tree = Path(args.old_tree).resolve()
    work = Path(args.work).resolve()
    work.mkdir(parents=True, exist_ok=True)
    work.chmod(0o700)
    for d in ("files", "spool"):
        (work / d).mkdir(exist_ok=True)
        (work / d).chmod(0o700)
    started = time.monotonic()
    phase_start = [started]

    def phase(name: str) -> None:
        now = time.monotonic()
        log(f"== {name} (previous phase {now - phase_start[0]:.1f} s, total {now - started:.1f} s)")
        phase_start[0] = now

    server_pg = Pg(args.pg_host, args.pg_port, args.pg_user, "postgres", args.pg_container)
    up = admin_pg(server_pg, args.db_prefix + "_up")
    fresh = admin_pg(server_pg, args.db_prefix + "_fresh")
    stop = admin_pg(server_pg, args.db_prefix + "_stop")
    for db in (up, fresh, stop):
        server_pg.query(f"DROP DATABASE IF EXISTS {db.dbname} WITH (FORCE)")
        server_pg.query(f"CREATE DATABASE {db.dbname}")

    seed = load_seed(head)
    problems = seed_problems(seed, manifests(head_module_dirs(head)))
    if problems:
        raise Fail("seed: " + "; ".join(problems))
    old_dirs = [old_tree / "modules", fixture(old_tree, head, 1)]
    old_models = manifests(old_dirs)
    # A head entry the release before cannot write (its model or a field is new) waits for the next run.
    deferred = []
    for t in seed["tenants"]:
        for model in list(t.get("records", {})):
            known = {f["name"] for f in old_models.get(model, {}).get("fields", [])}
            if model not in old_models:
                deferred.append(f"{t['key']} {model}")
                del t["records"][model]
                continue
            for r in t["records"][model]:
                for name in [n for n in r["values"] if n not in known]:
                    deferred.append(f"{t['key']} {model} {r['key']}.{name}")
                    del r["values"][name]
    if deferred:
        log("seed entries the release before cannot write, left for the next run: " + ", ".join(deferred))

    old_zn = Path(args.old_zn).resolve()
    new_zn = Path(args.new_zn).resolve()
    port = args.port
    old1 = Zn(old_zn, up, old_dirs, work, port)
    old2 = Zn(old_zn, up, [old_tree / "modules", fixture(old_tree, head, 2)], work, port)
    new2 = Zn(new_zn, up, [head / "modules", head / FIXTURE / "2"], work, port)
    new3 = Zn(new_zn, up, [head / "modules", head / FIXTURE / "3"], work, port)
    fresh3 = Zn(new_zn, fresh, [head / "modules", head / FIXTURE / "3"], work, port)
    state = State(work)
    failures: list[str] = []

    phase("the release before: roles and the key")
    up.script(old_tree / "dev/initdb/01-roles.sql")
    key = work / "master.key"
    if not key.exists():
        old1.run("secret", "keygen", str(key))

    phase("the release before's upgrade stopped part way, finished by this release")
    failures += stopped_run(old_zn, new_zn, stop, old_tree, head, seed, work, port)
    for f in failures:
        log("FAIL " + f)  # now too: a later step may stop the gate before its list

    phase("the release before: migrate, tenants")
    old1.migrate("--contract", text=True)
    seed_tenants(old1, seed, state, old_models, Shipped(old_dirs))
    held_key = next(t["key"] for t in seed["tenants"] if t.get("held"))
    framework_keys = [t["key"] for t in seed["tenants"] if t.get("framework")]
    tid = {k: str(v["id"]) for k, v in state.data["tenants"].items()}

    phase("the release before: the seed through its record API")
    with old1.serve(jobs=True):
        seed_records(old1, seed, state, old_models, Shipped(old_dirs))
        for t in seed["tenants"]:
            s = state.tenant(t["key"])
            targets = ref_targets(old_models)
            s["values"] = {}
            ids = {"main": s["company"], "admin": s["admin_id"], **{k.partition("/")[2]: v for k, v in s["records"].items()}}
            for model, records in t.get("records", {}).items():
                for r in expand(records):
                    s["values"][f"{model}/{r['key']}"] = resolve_known(r["values"], model, ids, targets)
        state.save()
        wait_for_jobs(up, [tid[k] for k in framework_keys])

    phase("the release before: fixture version 2 holds the held tenant, then its release")
    # No `--contract`: its contract waits for this release's binary, which must run the steps as recorded (#985).
    out = old2.migrate(text=True)
    if [int(tid[held_key])] != out["held"]:
        raise Fail(f"seed: fixture version 2 held {out['held']}, not only the held tenant {tid[held_key]}")
    old2.run("tenant", "release", seed_host(seed, held_key), "--reason", "upgrade gate: released before the upgrade")

    phase("rows and the snapshot before the upgrade")
    before = snapshot(up)
    framework = framework_tables({t: {"columns": v["columns"]} for t, v in before.items()}, manifests([head / "modules", head / FIXTURE / "2"]))
    problems = rows_problems(before, framework, [tid[k] for k in framework_keys], tid[held_key])
    if problems:
        raise Fail("\n".join(problems))

    phase("the upgrade: the head's roles and migrate (expand only)")
    up.script(head / "dev/initdb/01-roles.sql")
    old_indexes = indexes(up)
    out = new2.migrate()
    for line in path_index_lines(old_indexes, indexes(up), before):
        log(line)
    if out["held"] != [int(tid[held_key])]:
        failures.append(f"upgrade: the new run held {out['held']}, not only the held tenant {tid[held_key]}")
    after = snapshot(up)
    failures += allowlist_problems(tables={t: v["columns"] for t, v in after.items()})
    failures += count_problems(before, after)
    upgraded = upgraded_modules([old_tree / "modules", fixture(old_tree, head, 2)], [head / "modules", head / FIXTURE / "2"])
    if upgraded:
        log("modules this release upgrades: " + ", ".join(f"{n} {v}" for n, v in sorted(upgraded.items())))
    failures += value_problems(before, after, held={"id": tid[held_key]}, upgraded=upgraded)
    lines, problems = release_rows(before, after)
    for line in lines:
        log(line)
    failures += problems
    failures += module_record_problems(before, after, upgraded, tid[held_key])

    phase("check 3: both releases serve the upgraded database")
    live = [t["key"] for t in seed["tenants"] if not t.get("held")]
    for label, zn in (("check 3 (both releases serve), the release before", old2), ("check 2 (values kept), this release", new2)):
        with zn.serve():
            failures += read_back(port, seed, state, live, label)
            hs = state.tenant(held_key)
            failures += refused_as_held(port, hs["host"], hs["admin"], hs["passwords"]["admin"])

    phase("check 6, part 1: this release writes the seed entries the release before could not")
    head_dirs = [head / "modules", head / FIXTURE / "2"]
    head_models = manifests(head_dirs)
    part = deferred_part(load_seed(head), old_models, head_models, live)
    if part:
        with new2.serve():
            seed_deferred(new2, seed, state, part, head_models, Shipped(head_dirs))

    phase("the held tenant's fix: release, fixture version 3, read back")
    new3.run("tenant", "release", seed_host(seed, held_key), "--reason", "upgrade gate: the fix is deployed")
    out = new3.migrate()
    if out["holds"]:
        failures.append(f"fix: tenants still held after fixture version 3: {out['holds']}")
    with new3.serve():
        failures += read_back(port, seed, state, [held_key], "check 2 (values kept), the held tenant after its fix")

    phase("check 6, part 2: new framework tables hold rows (after the held tenant's release, reads only)")
    framework_now = framework_tables(tables(up), manifests([head / "modules", head / FIXTURE / "3"]))
    have = {t: tenants_with_rows(up, t) for t in framework_now if t not in before or t in UNSEEDED}
    six_ids = [tid[k] for k in framework_keys]
    failures += new_table_problems(set(before), framework_now, have, six_ids, tid[held_key])
    for t in unseeded_filled(framework_now, have, six_ids, tid[held_key]):
        log(f"UNSEEDED {t} is filled by this release's seed: drop it from UNSEEDED in the next change")

    phase("a fresh install of this release, then its run with nothing to do")
    fresh.script(head / "dev/initdb/01-roles.sql")
    first = fresh3.migrate()
    failures += allowlist_problems(framework_ids=set(first["framework_applied"]))
    for t in seed["tenants"]:
        admin = f"admin@{t['host']}"
        fresh3.run("tenant", "create", t["name"], "--host", t["host"], "--admin", admin, "--admin-name",
                   f"{t['name']} Admin", "--company-values", json.dumps(t["company_values"]))
    fresh3.migrate()
    idle = fresh3.migrate()

    phase("check 4: a second run changes nothing")
    plan = json.loads(new3.run("plan", "--json").stdout)
    second = new3.migrate()
    failures += second_run_problems(plan, second, idle)
    d1 = snapshot(up)
    new3.migrate("--all-tenants")
    d2 = snapshot(up)
    failures += bookkeeping_problems(changed(d1, d2))

    phase("check 5: the same schema as a fresh install")
    new3.migrate("--contract")
    fresh3.migrate("--contract")
    new3.run("maintain")
    fresh3.run("maintain")
    retired = retired_names(head, old_tree)
    failures += schema_problems(statements(up.dump_schema()), statements(fresh.dump_schema()), retired)
    failures += catalogue_problems(catalogue(up), catalogue(fresh), retired)

    phase("done")
    if failures:
        for f in failures:
            log("FAIL " + f)
        return 1
    log(f"upgrade gate: every check passed in {time.monotonic() - started:.1f} s")
    return 0


def seed_host(seed: dict, key: str) -> str:
    return next(t["host"] for t in seed["tenants"] if t["key"] == key)


def resolve_known(values: dict, model: str, ids: dict, targets: dict) -> dict:
    """The seed's values as the record API reads them back: references to seed records as their ids; a null the
    seed writes stays null; references to shipped records are left out (their ids are the release's own)."""
    out = {}
    for name, v in values.items():
        target = targets.get((model, name))
        r = resolve_ids(v, ids) if target else v
        if r is not None or v is None:
            out[name] = r
    return out


def resolve_ids(v, ids):
    if isinstance(v, dict) and set(v) == {"$key"}:
        return ids.get(v["$key"])
    if isinstance(v, list):
        got = [resolve_ids(x, ids) for x in v]
        return None if any(g is None for g in got) else got
    return v


# ── the indexes the upgrade built (decisions 5 "Indexes for declared paths") ──

# Every index that is not unique, a partitioned table's once, as its parent's: (index, table).
INDEXES_SQL = """
SELECT i.relname, t.relname
FROM pg_index x JOIN pg_class i ON i.oid = x.indexrelid JOIN pg_class t ON t.oid = x.indrelid
  JOIN pg_namespace n ON n.oid = t.relnamespace
WHERE n.nspname = 'public' AND NOT x.indisunique AND NOT t.relispartition
ORDER BY 1
"""
# A name too long for Postgres is cut and ends in a hash, so it loses its kind's suffix (zn-engine `physical`).
CUT_NAME = re.compile(r"(?=.{63}$).*_[0-9a-f]{8}")


def indexes(pg: Pg) -> dict[str, str]:
    return {name: table for name, table in pg.query(INDEXES_SQL)}


def path_index_lines(old: dict[str, str], new: dict[str, str], before: dict) -> list[str]:
    """The log of the path indexes the upgrade's expand built: each with the rows its table held
    before the upgrade, so a concurrent build over seeded rows shows. A cut name cannot be told from
    another kind's, so it is listed and marked."""
    lines = []
    for name, table in sorted(new.items()):
        cut = CUT_NAME.fullmatch(name) is not None
        if name in old or not (name.endswith("__px") or cut):
            continue
        rows_before = len(before.get(table, {"rows": {}})["rows"])
        lines.append(f"  path index built: {name} on {table}, {rows_before} row(s)"
                     + (" (cut name: may be another kind of index)" if cut else ""))
    return lines or ["  path index built: none"]


# ── the self-test ──


# ── module upgrades in check 2 (decisions 5 "RO2 gate") ──

def upgrade_columns(table: str) -> set[str]:
    """`MODULE_UPGRADE`'s columns of `table`."""
    return {c for t, _, c in (k.partition(".") for k in MODULE_UPGRADE) if t == table}


def module_manifests(module_dirs: list[Path]) -> dict[str, tuple[str, str]]:
    """Module name to (its version, the SHA-256 of its parsed dist/manifest.json with sorted keys, so a
    rewrite that changes only spacing or key order is no upgrade), over `module_dirs`."""
    out = {}
    for d in module_dirs:
        for m in sorted(d.glob("*/dist/manifest.json")):
            # zn hashes its parsed Manifest; a key it ignores would read here as an upgrade zn does not make, which
            # then fails loudly ("was not upgraded to"), never silently.
            data = json.loads(m.read_bytes())
            module = data.get("module", {})
            canon = json.dumps(data, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()
            out[str(module.get("name"))] = (str(module.get("version")), hashlib.sha256(canon).hexdigest())
    return out


def upgraded_modules(old_dirs: list[Path], new_dirs: list[Path]) -> dict[str, str]:
    """Module name to its head version, for every module whose manifest differs from the release before's or
    that is new. A module the head no longer ships is not here: removing one drops its zn_module rows, which
    check 1 refuses unless `ROW_DROPS` names the removal."""
    old, new = module_manifests(old_dirs), module_manifests(new_dirs)
    return {name: version for name, (version, digest) in new.items() if old.get(name, (None, None))[1] != digest}


def module_record_problems(before: dict, after: dict, upgraded: dict[str, str], held_id: str) -> list[str]:
    """Check 2: each tenant gained exactly one module.install record per module whose installed manifest moved,
    every such module is one whose manifest changed, and the held tenant, not moved, gained none."""
    label = "check 2 (values kept):"
    out = []
    mods_before = {(tenant_of(r), str(r.get("module"))) for r in before.get("zn_module", {"rows": {}})["rows"].values()}
    moved = moved_modules(before, after)
    for tenant, names in sorted(moved.items()):
        for name in sorted(names - set(upgraded)):
            out.append(f"{label} tenant {tenant}'s module {name} changed its installed manifest, but its manifest "
                       "is the same in both releases")
    for tenant, name in sorted(mods_before):
        if name in upgraded and tenant != held_id and name not in moved.get(tenant, set()):
            out.append(f"{label} tenant {tenant}'s module {name} was not upgraded to {upgraded[name]}")
    old_keys = set(before.get("zn_audit", {"rows": {}})["rows"])
    gained: dict[str, list[str]] = {}
    for k, r in after.get("zn_audit", {"rows": {}})["rows"].items():
        if k not in old_keys and r.get("kind") == "module.install":
            gained.setdefault(tenant_of(r), []).append(str(r.get("subject")))
    for tenant in sorted(set(moved) | set(gained)):
        want, got = sorted(moved.get(tenant, set())), sorted(gained.get(tenant, []))
        if tenant == held_id and (want or got):
            out.append(f"{label} the held tenant {tenant} was upgraded ({want}) or recorded {got}, but it is held")
        elif want != got:
            out.append(f"{label} tenant {tenant} gained module.install records for {got}, not one each for {want}")
    out.extend(audit_head_problems(before, after, set(moved) - {held_id}))
    return out


def release_columns(table: str) -> set[str]:
    """`RELEASE_RECORD`'s columns of `table`."""
    return {c for t, _, c in (k.partition(".") for k in RELEASE_RECORD) if t == table}


def recorded_releases(before: dict, after: dict) -> list:
    """The ids of the zn_schema_release rows the upgrade recorded, in order."""
    old = set(before.get("zn_schema_release", {"rows": {}})["rows"])
    return sorted(r.get("id") for k, r in after.get("zn_schema_release", {"rows": {}})["rows"].items() if k not in old)


def release_phase_problem(key: str, before: dict, after: dict) -> list[str]:
    """Check 2 on a release the upgrade found: it stays as it was, or goes from expanded to contracted with its
    steps cleared."""
    was, now = before.get("phase"), after.get("phase")
    kept = was == now and before.get("steps") == after.get("steps")
    if kept or (was == "expanded" and now == "contracted" and after.get("steps") is None):
        return []
    steps = "cleared" if after.get("steps") is None else "set"
    return [f"check 2 (values kept): zn_schema_release row {key} went from {was} to {now} with its steps {steps}; "
            "only expanded to contracted with the steps cleared is allowed"]


def moved_modules(before: dict, after: dict) -> dict[str, set[str]]:
    """Tenant to the modules whose installed manifest (zn_module.manifest_sha256) differs after the run, a new
    module included."""
    mods_before = {(tenant_of(r), str(r.get("module"))): r.get("manifest_sha256")
                   for r in before.get("zn_module", {"rows": {}})["rows"].values()}
    moved: dict[str, set[str]] = {}
    for r in after.get("zn_module", {"rows": {}})["rows"].values():
        key = (tenant_of(r), str(r.get("module")))
        if mods_before.get(key) != r.get("manifest_sha256"):
            moved.setdefault(key[0], set()).add(key[1])
    return moved


def audit_head_problems(before: dict, after: dict, movers: set[str]) -> list[str]:
    """Check 2: a tenant that moved a module advanced its audit head by exactly its new zn_audit rows, every one
    of them a module.install record, chained on the old head (seqs in a row, the first prev_hash the old head's
    hash) and ending in the new head (its hash and last_at the last row's hash and at)."""
    label = "check 2 (values kept):"
    out = []
    heads_b = {tenant_of(r): r for r in before.get("zn_audit_head", {"rows": {}})["rows"].values()}
    heads_a = {tenant_of(r): r for r in after.get("zn_audit_head", {"rows": {}})["rows"].values()}
    old_keys = set(before.get("zn_audit", {"rows": {}})["rows"])
    new_rows: dict[str, list[dict]] = {}
    for k, r in after.get("zn_audit", {"rows": {}})["rows"].items():
        if k not in old_keys:
            new_rows.setdefault(tenant_of(r), []).append(r)
    for tenant in sorted(movers):
        rows = new_rows.get(tenant, [])
        kinds = sorted({str(r.get("kind")) for r in rows} - {"module.install"})
        if kinds:
            out.append(f"{label} tenant {tenant} gained audit records of kind {kinds} in the upgrade run")
        seq_b = int(heads_b.get(tenant, {}).get("seq") or 0)
        seq_a = int(heads_a.get(tenant, {}).get("seq") or 0)
        if seq_a - seq_b != len(rows):
            out.append(f"{label} tenant {tenant}'s audit head moved from seq {seq_b} to {seq_a}, but it gained "
                       f"{len(rows)} audit record(s)")
            continue
        if not rows:
            continue
        rows = sorted(rows, key=lambda r: int(r.get("seq") or 0))
        head_b, head_a = heads_b.get(tenant, {}), heads_a.get(tenant, {})
        if [int(r.get("seq") or 0) for r in rows] != list(range(seq_b + 1, seq_a + 1)):
            out.append(f"{label} tenant {tenant}'s new audit records are not seqs {seq_b + 1} to {seq_a}")
        elif rows[0].get("prev_hash") != head_b.get("hash"):
            out.append(f"{label} tenant {tenant}'s first new audit record does not chain on the old head")
        elif (head_a.get("hash"), head_a.get("last_at")) != (rows[-1].get("hash"), rows[-1].get("at")):
            out.append(f"{label} tenant {tenant}'s audit head does not end on its last new record")
    return out


# ── new framework tables in check 6 (decisions 5 "RO2 gate") ──


def deferred_part(seed: dict, old: dict[str, dict], new: dict[str, dict], tenants: list[str]) -> dict[str, dict]:
    """Per tenant of `tenants`, the seed entries a release before with models `old` could not write and this
    release, with models `new`, can: the records of a model the release before lacked ("create", {model:
    [records]}), and the fields it lacked on a record it wrote ("patch", {model: {key: values}})."""
    out: dict[str, dict] = {}
    for t in seed["tenants"]:
        if t["key"] not in tenants:
            continue
        create: dict[str, list[dict]] = {}
        patch: dict[str, dict[str, dict]] = {}
        for model, records in t.get("records", {}).items():
            if model not in new:
                continue
            if model not in old:
                create[model] = records
                continue
            known = {f["name"] for f in old[model].get("fields", [])}
            have = {f["name"] for f in new[model].get("fields", [])}
            for r in expand(records):
                later = {n: v for n, v in r["values"].items() if n not in known and n in have}
                if later:
                    patch.setdefault(model, {})[r["key"]] = later
        if create or patch:
            out[t["key"]] = {"create": create, "patch": patch}
    return out


def seed_deferred(zn: Zn, seed: dict, state: State, part: dict[str, dict], models: dict, shipped: Shipped) -> None:
    """Writes `part` (`deferred_part`) through this release's record API, as the next run's seed will through
    this release, so a framework table this release adds and that seed fills holds rows now (check 6)."""
    targets = ref_targets(models)
    for t in seed["tenants"]:
        todo = part.get(t["key"])
        if todo is None:
            continue
        s = state.tenant(t["key"])
        status, token = session(zn.port, t["host"], s["admin"], s["passwords"]["admin"])
        if status != 200 or not token:
            raise Fail(f"check 6 (new tables seeded): the administrator of {t['key']} does not sign in ({status})")
        c = Client(zn.port, t["host"], token)
        ids = {"main": s["company"], "admin": s["admin_id"], **{k.partition("/")[2]: v for k, v in s["records"].items()}}
        for model, records in todo["create"].items():
            for r in expand(records):
                values = resolve(r["values"], model, ids, targets, c, shipped)
                out = c.ok("POST", f"/api/v1/models/{model}/records", {"values": values},
                           key=f"gate-head-{t['key']}-{model}-{r['key']}")
                ids[r["key"]] = int(out["record"]["id"])
                s["records"][f"{model}/{r['key']}"] = ids[r["key"]]
        for model, records in todo["patch"].items():
            for key, later in records.items():
                rid = s["records"][f"{model}/{key}"]
                rec = c.ok("GET", f"/api/v1/models/{model}/records/{rid}")["record"]
                c.ok("PATCH", f"/api/v1/models/{model}/records/{rid}",
                     {"values": resolve(later, model, ids, targets, c, shipped), "version": rec["version"]})
        state.save()


def tenants_with_rows(pg: Pg, table: str) -> set[str]:
    """The tenants that hold a row of `table`."""
    return {r[0] for r in pg.query(f"SELECT tenant_id::text FROM {quote(table)} GROUP BY 1", timeout=120)}


def unseeded_filled(framework: list[str], have: dict[str, set[str]], tenant_ids: list[str], held_id: str) -> list[str]:
    """The `UNSEEDED` tables that hold rows (`have`) in every tenant the rows check would ask of them: the seed
    fills them now, so their entries can go."""
    return [t for t in framework if t in UNSEEDED
            and all(w in have.get(t, set()) for w in ([held_id] if t in HOLD_TABLES else tenant_ids))]


def new_table_problems(before: set[str], framework: list[str], have: dict[str, set[str]], tenant_ids: list[str],
                       held_id: str) -> list[str]:
    """Check 6: every framework table the release before lacked holds rows (`have`: table to its tenants) in both
    framework tenants, a hold table in the held tenant, once this release wrote the seed entries the release
    before could not; or it is listed in `UNSEEDED`. So the pull request that adds a table proves that the next
    run's seed fills it, where the rows check before the upgrade would fail only on the next pull request."""
    out = []
    for t in framework:
        if t in before or t in UNSEEDED:
            continue
        where = [held_id] if t in HOLD_TABLES else tenant_ids
        missing = [w for w in where if w not in have.get(t, set())]
        if missing:
            out.append(f"check 6 (new tables seeded): framework table {t} is new in this release and has no row in "
                       f"tenant(s) {', '.join(missing)} after this release wrote the seed entries the release before "
                       "could not (seed it through the seed or the fixture module, or list it in UNSEEDED with the "
                       "reason no path writes it)")
    return out


# ── the schema releases in check 2 (decisions 5 "RO2 gate", 7.17 #573) ──

def release_rows(before: dict, after: dict) -> tuple[list[str], list[str]]:
    """Check 2's log of the zn_schema_release rows the upgrade recorded, oldest first, and its problems: the
    newest release after the upgrade (recorded by it, or kept from the release before) holds the installed
    numbered fields' unique indexes (`numbered_indexes` true), which proves the #573 path in the gate's log."""
    rows = after.get("zn_schema_release", {"rows": {}})["rows"]
    old = set(before.get("zn_schema_release", {"rows": {}})["rows"])
    # Never `state`: it holds the release's whole plan target (tens of kilobytes).
    shown = ("phase", "numbered_indexes")
    lines = [f"check 2: the upgrade recorded release {r.get('id')}: "
             + ", ".join(f"{c} {r.get(c)!r}" for c in shown)
             for r in sorted((r for k, r in rows.items() if k not in old), key=lambda r: r.get("id"))]
    if not lines:
        lines.append("check 2: the upgrade recorded no release")
    if not rows:
        return lines, ["check 2 (values kept): zn_schema_release holds no release after the upgrade"]
    newest = max(rows.values(), key=lambda r: r.get("id"))
    if newest.get("numbered_indexes") is not True:
        return lines, [f"check 2 (values kept): the newest release {newest.get('id')} has numbered_indexes "
                       f"{newest.get('numbered_indexes')!r}, not true: the numbered fields' unique indexes are "
                       "not recorded as installed (#573)"]
    return lines, []


# ── exact values (decisions 5 "RO2 gate", #982) ──


def stored_row(text: str) -> dict:
    """A row as `row_to_json` wrote it, its numbers with a fraction as exact decimals: read as floats, two decimals
    that differ after about 16 digits would compare equal and check 2 would call a changed value kept."""
    return json.loads(text, parse_float=Decimal)


def record_problems(record: dict, wanted: dict) -> list[str]:
    """The fields of a record the API answered that do not hold what the seed wrote. A field that is left out is a
    problem even where the seed wrote null."""
    out = []
    for field, value in wanted.items():
        if field not in record:
            out.append(f"field {field} is not in the answer, the seed wrote {value!r}")
        elif not same(record[field], value):
            out.append(f"field {field} reads {record[field]!r}, the seed wrote {value!r}")
    return out


def closure_self_test() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        (root / "Cargo.toml").write_text('[workspace.dependencies]\ne = { path = "crates/e" }\nserde = "1"\n')

        def crate(folder: str, text: str) -> None:
            (root / folder).mkdir(parents=True, exist_ok=True)
            (root / folder / "Cargo.toml").write_text(f'[package]\nname = "{Path(folder).name}"\n{text}')

        crate("crates/a", '[dependencies]\nb = { path = "../b" }\nserde.workspace = true\n'
                          '[dev-dependencies]\nd = { path = "../d" }\n')
        crate("crates/b", '[build-dependencies]\nrenamed = { package = "c", path = "../c" }\n'
                          '[dependencies]\nout = { path = "../../vendor/out" }\n')
        crate("crates/c", "[target.'cfg(unix)'.dependencies]\ne.workspace = true\n")
        crate("crates/d", "")
        crate("crates/e", '[dependencies]\nb = { path = "../b" }\n')
        crate("vendor/out", "")
        got = dependency_closure(("a",), root)
        assert got == ["crates/a", "crates/b", "crates/c", "crates/e", "vendor/out"], got

        def fails(name: str) -> None:
            try:
                dependency_closure((name,), root)
            except (OSError, ValueError):
                return
            raise AssertionError(f"{name}: a manifest that cannot be followed must be an error")

        fails("gone")
        crate("crates/f", '[dependencies]\nlost = { path = "../lost" }\n')
        fails("f")
        crate("crates/g", '[dependencies]\nfar = { path = "../../.." }\n')
        fails("g")


def self_test() -> None:
    cut = "a" * 54 + "_0123abcd"
    built = path_index_lines({"old__x__px": "old"},
                             {"old__x__px": "old", "m_a__state__px": "m_a", "m_a__ref__ix": "m_a",
                              "m_b__n__px": "m_b", cut: "m_a"},
                             {"m_a": {"rows": {"[1]": {}, "[2]": {}}}})
    assert built == [f"  path index built: {cut} on m_a, 2 row(s) (cut name: may be another kind of index)",
                     "  path index built: m_a__state__px on m_a, 2 row(s)",
                     "  path index built: m_b__n__px on m_b, 0 row(s)"], built
    assert path_index_lines({"a__px": "a"}, {"a__px": "a"}, {}) == ["  path index built: none"]
    closure_self_test()
    assert triggered([]), "an empty list runs the gate"
    assert triggered(["crates/zn-sql/src/ddl.rs"])
    assert triggered(["crates/zn-install/tests/skip.rs"])
    assert triggered(["modules/base/dist/manifest.json", "docs/status.md"])
    assert triggered(["modules/base/data/unit.json"])
    assert triggered(["spec/upgrade/fixture/2/upgrade_fixture/data/item.json"])
    assert not triggered(["docs/status.md", "README.md"])
    for built_with in ("Cargo.lock", "Cargo.toml", "rust-toolchain.toml", ".cargo/config.toml"):
        assert triggered([built_with]), f"{built_with} alone runs the gate"
    assert not triggered(["crates/zn-server/Cargo.toml"]), "a member's manifest shows in Cargo.lock"
    assert not triggered(["crates/zn-server/src/records/write.rs"])
    assert not triggered(["modules/base/models/unit.ts"]), "a source change shows in dist/"
    assert not triggered(["crates/zn-sql/tests/x.rs"]), "zn-sql's own tests are not its source"
    for compiled in ("zn-engine", "zn-logic", "zn-runtime", "zn-jobs"):
        assert triggered([f"crates/{compiled}/src/x.rs"]), f"{compiled} is compiled into the upgrade"
    assert triggered(["crates/zn-jobs/src/queue.rs"])
    assert triggered(["crates/zn-engine/Cargo.toml"]), "features alone do not show in Cargo.lock"
    assert triggered(["crates/zn-server/src/config.rs"]), "migrate.rs takes its roles from it"
    assert outside_inputs(["packages/sdk/src/model.ts", "docs/error-codes.md", "spec/vectors/x.json"]) == []
    assert outside_inputs(["docs/status.md"]) == ["docs/status.md"]
    assert expand([{"key": "u{n}", "repeat": 2, "values": {"name": "U {n}", "x": 1}}]) == [
        {"key": "u1", "values": {"name": "U 1", "x": 1}}, {"key": "u2", "values": {"name": "U 2", "x": 1}}]
    models = {"m:a": {"fields": [{"name": "name", "type": {"kind": "string"}}, {"name": "p", "type": {"kind": "ref", "model": "m:a"}}]}}
    good = {"format": 1, "tenants": [
        {"key": "a", "framework": True, "records": {"m:a": [{"key": "x", "values": {"name": "X"}},
                                                             {"key": "y", "values": {"p": {"$key": "x"}}}]}},
        {"key": "b", "framework": True, "records": {}}, {"key": "h", "held": True, "records": {}}]}
    assert seed_problems(good, models) == []
    bad = json.loads(json.dumps(good))
    bad["tenants"][0]["records"]["m:a"][1]["values"] = {"p": {"$key": "z"}, "nope": 1}
    bad["tenants"][0]["records"]["m:b"] = []
    got = seed_problems(bad, models)
    assert any("unknown field nope" in p for p in got) and any("names z before" in p for p in got) and any("unknown model m:b" in p for p in got), got
    # Checks 1 and 2 over made-up snapshots.
    before = {"t": {"columns": ["tenant_id", "id", "v", "stamp"], "pk": ["tenant_id", "id"],
                    "rows": {"[1,1]": {"tenant_id": 1, "id": 1, "v": "a", "stamp": 1}, "[1,2]": {"tenant_id": 1, "id": 2, "v": "b", "stamp": 1}}}}
    after = json.loads(json.dumps(before))
    assert count_problems(before, after) == [] and value_problems(before, after) == []
    del after["t"]["rows"]["[1,2]"]
    assert any("check 1" in p for p in count_problems(before, after))
    after = json.loads(json.dumps(before))
    after["t"]["rows"]["[1,1]"]["v"] = "changed"
    assert any("column v changed" in p for p in value_problems(before, after))
    saved = dict(VALUE_CHANGES)
    VALUE_CHANGES["t.v"] = {"migration": "sql-0001-x", "reason": "a test"}
    assert value_problems(before, after) == []
    VALUE_CHANGES.clear()
    VALUE_CHANGES.update(saved)
    # Values are compared exactly: a decimal that differs past a float's digits is a change, another scale is not,
    # and a null the seed wrote is read back as null.
    exact = {n: {"t": {"columns": ["tenant_id", "id", "v"], "rows": {"[1,1]": stored_row(f'{{"tenant_id":1,"id":1,"v":{v}}}')}}}
             for n, v in (("long", "12345678901234567890.123456"), ("other", "12345678901234567890.123457"),
                          ("short", "1.5"), ("scaled", "1.50"), ("null", "null"))}
    assert float("12345678901234567890.123456") == float("12345678901234567890.123457"), "floats cannot tell them apart"
    assert any("column v changed" in p for p in value_problems(exact["long"], exact["other"]))
    assert changed(exact["long"], exact["other"]) == {"t.v"}
    assert value_problems(exact["short"], exact["scaled"]) == []
    assert any("column v changed" in p for p in value_problems(exact["short"], exact["null"]))
    known = resolve_known({"amount": None, "to": {"$key": "base.eur"}, "by": {"$key": "x"}}, "m:a", {"x": 7},
                          {("m:a", "to"): "m:a", ("m:a", "by"): "m:a"})
    assert known == {"amount": None, "by": 7}, known
    assert record_problems({"amount": None, "by": 7}, known) == []
    assert record_problems({"by": 7}, known) == ["field amount is not in the answer, the seed wrote None"]
    assert record_problems({"amount": "0.000000", "by": 7}, known) == ["field amount reads '0.000000', the seed wrote None"]
    assert record_problems({"amount": "-2.500000"}, {"amount": "-2.5"}) == []
    assert len(record_problems({"amount": "12345678901234567890.123457"}, {"amount": "12345678901234567890.123456"})) == 1
    # A module upgrade: its zn_module row, the sync key, the relax mark and the audit head move, with one
    # module.install record per moved tenant; nothing else, and only for a module whose manifest changed.
    mb = {
        "zn_module": {"columns": ["tenant_id", "module", "version", "manifest_sha256", "installed", "logic_sha256", "installed_at"],
                      "pk": ["tenant_id", "module"], "rows": {
                          '[1,"base"]': {"tenant_id": 1, "module": "base", "version": "0.2.0", "manifest_sha256": "a",
                                         "installed": "{}", "logic_sha256": "l", "installed_at": "t0"},
                          '[1,"shop"]': {"tenant_id": 1, "module": "shop", "version": "1.0.0", "manifest_sha256": "s",
                                         "installed": "{}", "logic_sha256": "l", "installed_at": "t0"},
                          '[4,"base"]': {"tenant_id": 4, "module": "base", "version": "0.2.0", "manifest_sha256": "a",
                                         "installed": "{}", "logic_sha256": "l", "installed_at": "t0"}}},
        "zn_tenant_sync": {"columns": ["tenant_id", "sync_sha256"], "pk": ["tenant_id"],
                           "rows": {"[1]": {"tenant_id": 1, "sync_sha256": "k0"}}},
        "zn_audit_head": {"columns": ["tenant_id", "seq", "hash", "last_at"], "pk": ["tenant_id"],
                          "rows": {"[1]": {"tenant_id": 1, "seq": 1, "hash": "h1", "last_at": "t0"}}},
        "zn_audit": {"columns": ["tenant_id", "seq", "at", "kind", "subject", "prev_hash", "hash"], "pk": ["tenant_id", "seq"],
                     "rows": {"[1,1]": {"tenant_id": 1, "seq": 1, "at": "t0", "kind": "tenant.create", "subject": None,
                                        "prev_hash": None, "hash": "h1"}}},
    }
    ma = json.loads(json.dumps(mb))
    ma["zn_module"]["rows"]['[1,"base"]'].update(version="0.3.0", manifest_sha256="b", installed='{"x":1}', logic_sha256="m", installed_at="t1")
    ma["zn_tenant_sync"]["rows"]["[1]"]["sync_sha256"] = "k1"
    ma["zn_audit_head"]["rows"]["[1]"].update(seq=2, hash="h2", last_at="t1")
    ma["zn_audit"]["rows"]["[1,2]"] = {"tenant_id": 1, "seq": 2, "at": "t1", "kind": "module.install", "subject": "base",
                                       "prev_hash": "h1", "hash": "h2"}
    up = {"base": "0.3.0"}
    assert value_problems(mb, ma, upgraded=up) == [] and module_record_problems(mb, ma, up, "4") == []
    assert any("column version changed" in p for p in value_problems(mb, ma)), "without an upgrade nothing moves"
    assert any("not the head manifest's" in p for p in value_problems(mb, ma, upgraded={"base": "0.4.0"}))
    shop = json.loads(json.dumps(ma))
    shop["zn_module"]["rows"]['[1,"shop"]']["installed_at"] = "t1"
    assert any('[1,"shop"] column installed_at' in p for p in value_problems(mb, shop, upgraded=up)), "only upgraded modules' rows"
    twice = json.loads(json.dumps(ma))
    twice["zn_audit"]["rows"]["[1,3]"] = {"tenant_id": 1, "seq": 3, "kind": "module.install", "subject": "base"}
    assert any("not one each" in p for p in module_record_problems(mb, twice, up, "4"))
    none = json.loads(json.dumps(ma))
    del none["zn_audit"]["rows"]["[1,2]"]
    assert any("not one each" in p for p in module_record_problems(mb, none, up, "4"))
    assert any("is the same in both releases" in p for p in module_record_problems(mb, ma, {}, "4"))
    assert any("was not upgraded to 0.3.0" in p for p in module_record_problems(mb, mb, up, "4"))
    held = json.loads(json.dumps(ma))
    held["zn_module"]["rows"]['[4,"base"]'].update(version="0.3.0", manifest_sha256="b")
    assert any("but it is held" in p for p in module_record_problems(mb, held, up, "4"))
    # The audit head moves only for a tenant that moved a module, by exactly its new module.install records.
    mb4 = json.loads(json.dumps(mb))
    mb4["zn_audit_head"]["rows"]["[4]"] = {"tenant_id": 4, "seq": 3, "hash": "g3", "last_at": "t0"}
    ma4 = json.loads(json.dumps(ma))
    ma4["zn_audit_head"]["rows"]["[4]"] = {"tenant_id": 4, "seq": 4, "hash": "g4", "last_at": "t1"}
    assert any("zn_audit_head row [4] column seq" in p for p in value_problems(mb4, ma4, upgraded=up)), "not a mover"
    skip = json.loads(json.dumps(ma))
    skip["zn_audit_head"]["rows"]["[1]"]["seq"] = 3
    assert any("from seq 1 to 3" in p for p in module_record_problems(mb, skip, up, "4"))
    other = json.loads(json.dumps(ma))
    other["zn_audit"]["rows"]["[1,3]"] = {"tenant_id": 1, "seq": 3, "kind": "user.create", "subject": None}
    other["zn_audit_head"]["rows"]["[1]"]["seq"] = 3
    assert any("of kind ['user.create']" in p for p in module_record_problems(mb, other, up, "4"))
    stale = json.loads(json.dumps(ma))
    stale["zn_audit_head"]["rows"]["[1]"].update(hash="h1", last_at="t0")
    assert any("does not end on its last new record" in p for p in module_record_problems(mb, stale, up, "4"))
    unchained = json.loads(json.dumps(ma))
    unchained["zn_audit"]["rows"]["[1,2]"]["prev_hash"] = "hx"
    assert any("does not chain on the old head" in p for p in module_record_problems(mb, unchained, up, "4"))
    # The sync key moves on any release (UPGRADE_RUN); the relax mark, of no tenant, only when a tenant moved.
    sync = json.loads(json.dumps(mb))
    sync["zn_tenant_sync"]["rows"]["[1]"]["sync_sha256"] = "k9"
    assert value_problems(mb, sync) == [], "the sync key is no value of check 2"
    mark_b = {**mb, "zn_relaxed_mark": {"columns": ["name", "release_id", "marked_at"], "pk": ["name"],
                                        "rows": {'["r"]': {"name": "r", "release_id": 1, "marked_at": "t0"}}}}
    mark_a = {**ma, "zn_relaxed_mark": {**mark_b["zn_relaxed_mark"],
                                        "rows": {'["r"]': {"name": "r", "release_id": 2, "marked_at": "t1"}}}}
    assert value_problems(mark_b, mark_a, upgraded=up) == []
    assert any("zn_relaxed_mark" in p for p in value_problems({**mark_b, "zn_module": mb["zn_module"]},
                                                              {**mark_a, "zn_module": mb["zn_module"]}, upgraded=up))
    # A release recorded with no module upgrade (RELEASE_RECORD): the mark may move, to the newest release only.
    rel_b = {**mark_b, "zn_module": mb["zn_module"], "zn_schema_release": {"columns": ["id"], "pk": ["id"],
                                                                          "rows": {"[1]": {"id": 1}}}}
    rel_a = {**rel_b, "zn_relaxed_mark": mark_a["zn_relaxed_mark"],
             "zn_schema_release": {"columns": ["id"], "pk": ["id"], "rows": {"[1]": {"id": 1}, "[2]": {"id": 2}}}}
    assert value_problems(rel_b, rel_a) == [], "a recorded release moves the mark"
    wrong = json.loads(json.dumps(rel_a))
    wrong["zn_relaxed_mark"]["rows"]['["r"]']["release_id"] = 1
    wrong["zn_relaxed_mark"]["rows"]['["r"]']["marked_at"] = "t1"
    assert value_problems(rel_b, wrong) == [], "a mark kept, its time moved, with a release recorded"
    elsewhere = json.loads(json.dumps(rel_a))
    elsewhere["zn_relaxed_mark"]["rows"]['["r"]']["release_id"] = 7
    assert any("not the newest the upgrade recorded (2)" in p for p in value_problems(rel_b, elsewhere))
    none = {**rel_a, "zn_schema_release": rel_b["zn_schema_release"]}
    assert any("zn_relaxed_mark" in p for p in value_problems(rel_b, none)), "no release recorded, no move"
    # Two releases recorded (listed newest first): the mark names the newest, 3; at 2 it fails.
    two = json.loads(json.dumps(rel_a))
    two["zn_schema_release"]["rows"] = {"[1]": {"id": 1}, "[3]": {"id": 3}, "[2]": {"id": 2}}
    two["zn_relaxed_mark"]["rows"]['["r"]']["release_id"] = 3
    assert value_problems(rel_b, two) == [], "the mark at the newest of two recorded releases"
    two["zn_relaxed_mark"]["rows"]['["r"]']["release_id"] = 2
    assert any("not the newest the upgrade recorded (3)" in p for p in value_problems(rel_b, two)), "the older one"
    # The releases check 2 logs, and the newest's numbered indexes (#573).
    sr = {"columns": ["id", "phase", "state", "numbered_indexes"], "pk": ["id"]}
    r1 = {"id": 1, "phase": "contract", "state": "done", "numbered_indexes": False}
    r2 = {**r1, "id": 2, "numbered_indexes": True}
    before_r = {"zn_schema_release": {**sr, "rows": {"[1]": r1}}}
    lines, got = release_rows(before_r, {"zn_schema_release": {**sr, "rows": {"[2]": r2, "[1]": r1}}})
    assert got == [] and lines == ["check 2: the upgrade recorded release 2: phase 'contract', "
                                   "numbered_indexes True"], (lines, got)
    lines, got = release_rows(before_r, {"zn_schema_release": {**sr, "rows": {"[1]": r1, "[2]": {**r2, "numbered_indexes": False}}}})
    assert any("newest release 2 has numbered_indexes False" in p for p in got), got
    lines, got = release_rows(before_r, {"zn_schema_release": {**sr, "rows": {"[1]": r1, "[2]": {"id": 2}}}})
    assert any("numbered_indexes None" in p for p in got), "a release without the column"
    kept = {"zn_schema_release": {**sr, "rows": {"[2]": r2}}}
    assert release_rows(kept, kept) == (["check 2: the upgrade recorded no release"], []), "kept from the release before"
    assert release_rows(before_r, before_r)[1], "the newest, release 1, has no numbered indexes"
    assert release_rows({}, {})[1], "no release at all"
    # The release before's row: contracted with its steps cleared once a newer release is recorded, else kept.
    pr = {"columns": ["id", "phase", "steps"], "pk": ["id"]}
    waits, done = {"id": 1, "phase": "expanded", "steps": {"v": 1}}, {"id": 1, "phase": "contracted", "steps": None}
    pb = {"zn_schema_release": {**pr, "rows": {"[1]": waits}}}

    def moved_to(row: dict, *more: int) -> list[str]:
        return value_problems(pb, {"zn_schema_release": {**pr, "rows": {"[1]": row, **{f"[{n}]": {"id": n} for n in more}}}})

    assert moved_to(done, 2) == [] and moved_to(waits, 2) == [] and moved_to(waits) == []
    assert any("column phase changed" in p for p in moved_to(done)), "no release recorded, no contract"
    for wrong_row in ({**done, "steps": {"v": 1}}, {**waits, "steps": {"v": 2}}, {**waits, "steps": None},
                      {**waits, "phase": "expanding"}):
        assert any("only expanded to contracted" in p for p in moved_to(wrong_row, 2)), wrong_row
    # The table that stops the release before's run: a new index of a model both versions have.
    with tempfile.TemporaryDirectory() as tmp:
        for side, models_of in (("1", {"m:a": {"x": True, "y": False}}),
                                ("2", {"m:a": {"x": True, "y": True}, "m:0": {"z": True}})):
            (Path(tmp) / side / "m" / "dist").mkdir(parents=True)
            (Path(tmp) / side / "m" / "dist" / "manifest.json").write_text(json.dumps({"models": [
                {"id": m, "stable_id": 1, "fields": [{"name": n, "stable_id": 1, "index": i} for n, i in fields.items()]}
                for m, fields in models_of.items()]}), encoding="utf-8")
        one, two = [Path(tmp) / "1"], [Path(tmp) / "2"]
        assert new_index(one, two) == "m_a__y__ix" and new_index(two, two) is None and new_index(two, one) is None
    own = [ROOT / FIXTURE / str(v) for v in (1, 2)]
    assert new_index(own[:1], own[1:]) and new_index(own[1:], own[:1]), "version 2 builds an index and drops one"
    # Retired models and fields are `{name, id}` in the lockfile and come out as the release before names them.
    with tempfile.TemporaryDirectory() as tmp:
        head_m, old_m_dir = Path(tmp) / "head/modules/m", Path(tmp) / "old/modules/m"
        for d in (head_m, old_m_dir):
            (d / "dist").mkdir(parents=True)
        (head_m / "dist/manifest.json").write_text('{"module": {"name": "m"}, "models": []}', encoding="utf-8")
        (head_m / "schema.lock.json").write_text(json.dumps({
            "models": {"m:a": {"id": 1, "fields": {"x": 1}, "retired_fields": [{"name": "late", "id": 2}, {"name": "never", "id": 9}]}},
            "retired_models": [{"name": "m:gone", "id": 3}, {"name": "m:unknown", "id": 8}]}), encoding="utf-8")
        (old_m_dir / "dist/manifest.json").write_text(json.dumps({"module": {"name": "m"}, "models": [
            {"id": "m:a", "stable_id": 1, "fields": [{"name": "x", "stable_id": 1}, {"name": "old", "stable_id": 2}]},
            {"id": "m:gone", "stable_id": 3, "fields": []}]}), encoding="utf-8")
        assert retired_names(Path(tmp) / "head", Path(tmp) / "old") == {("m_a", "old"), ("m_gone", "")}
    # A manifest rewritten with other spacing or key order is no upgrade.
    with tempfile.TemporaryDirectory() as tmp:
        for side, text in (("a", '{"module": {"name": "m", "version": "1.0.0"}, "x": 1}'),
                           ("b", '{"x":1,"module":{"version":"1.0.0","name":"m"}}')):
            (Path(tmp) / side / "m" / "dist").mkdir(parents=True)
            (Path(tmp) / side / "m" / "dist" / "manifest.json").write_text(text, encoding="utf-8")
        assert upgraded_modules([Path(tmp) / "a"], [Path(tmp) / "b"]) == {}
        (Path(tmp) / "b" / "m" / "dist" / "manifest.json").write_text('{"x":2,"module":{"version":"1.1.0","name":"m"}}', encoding="utf-8")
        assert upgraded_modules([Path(tmp) / "a"], [Path(tmp) / "b"]) == {"m": "1.1.0"}
    # The held tenant's hold: kept, held again, not released.
    hb = {"id": 1, "tenant_id": 4, "code": "ZN-M090", "held_at": "2026-01-01T00:00:00", "released_at": "2026-01-01T00:01:00"}
    ha = {**hb, "held_at": "2026-01-01T00:02:00", "released_at": None}
    assert hold_problems(hb, ha) == []
    assert hold_problems(hb, None) and hold_problems(hb, {**ha, "code": "x"}) and hold_problems(hb, {**ha, "held_at": hb["held_at"]})
    # The held tenant touched outside its hold: its rows count like any other tenant's.
    held_before = {"t": {"columns": ["tenant_id", "id", "v"], "pk": ["tenant_id", "id"],
                         "rows": {"[4,1]": {"tenant_id": 4, "id": 1, "v": "kept"}}}}
    held_after = {"t": {**held_before["t"], "rows": {"[4,1]": {"tenant_id": 4, "id": 1, "v": "rewritten"}}}}
    assert any("column v changed" in p for p in value_problems(held_before, held_after, held={"id": "4"}))
    # A second run that is not a no-op.
    plan = {"framework_pending": [], "steps": []}
    idle = {"framework_applied": [], "steps_ran": 0, "tenants": [], "holds": [], "statements": 7, "round_trips": 7}
    assert second_run_problems(plan, idle, idle) == []
    assert any("did work" in p for p in second_run_problems(plan, {**idle, "tenants": [{"tenant": 1}]}, idle))
    assert any("sent 9" in p for p in second_run_problems(plan, {**idle, "statements": 9}, idle))
    assert any("still lists" in p for p in second_run_problems({"framework_pending": ["x-0001-y"], "steps": []}, idle, idle))
    # With an install migration pending `zn plan --json` knows no steps: the finding still comes (#986).
    unknown = {"framework_pending": ["install-0001-y"], "steps": None}
    assert any("0 step(s)" in p for p in second_run_problems(unknown, idle, idle))
    # Check 4's exact bookkeeping list.
    saved_b = dict(RUN_BOOKKEEPING)
    RUN_BOOKKEEPING.clear()
    RUN_BOOKKEEPING.update({"t.stamp": "a test", "h": "a test"})
    assert bookkeeping_problems({"t.stamp", "h.x"}) == []
    assert any("changed t.v" in p for p in bookkeeping_problems({"t.stamp", "h.x", "t.v"}))
    assert any("stale" in p for p in bookkeeping_problems({"t.stamp"}))
    RUN_BOOKKEEPING.clear()
    RUN_BOOKKEEPING.update(saved_b)
    # The allowlists' own rules.
    assert allowlist_problems() == [], allowlist_problems()
    ROW_DROPS["t"] = {"migration": "nonsense", "reason": ""}
    got = allowlist_problems(framework_ids=set(), tables={"u": []})
    assert any("no reason" in p for p in got) and any("neither" in p for p in got) and any("stale" in p for p in got), got
    del ROW_DROPS["t"]
    VALUE_CHANGES["u.gone"] = {"migration": "sql-0001-x", "reason": "a test"}
    assert any("u.gone: no such column" in p for p in allowlist_problems(tables={"u": ["id"]}))
    del VALUE_CHANGES["u.gone"]
    # The dump normaliser: column order, partitions both hold, a restrict key.
    up = "\\restrict abc\nCREATE TABLE public.t (\n    a integer,\n    b text\n);\nCREATE TABLE public.zn_audit_p202612 (\n    x int\n);\n"
    fr = "\\restrict xyz\nCREATE TABLE public.t (\n    b text,\n    a integer\n);\nCREATE TABLE public.zn_audit_p202612 (\n    x int\n);\nCREATE TABLE public.zn_audit_p202701 (\n    x int\n);\n"
    assert schema_problems(statements(up), statements(fr), set()) == []
    assert schema_problems(statements(up), statements(fr.replace("b text", "b varchar")), set())
    retired_up = up.replace("    b text\n", "    b text,\n    old_col integer\n")
    assert schema_problems(statements(retired_up), statements(fr), set())
    assert schema_problems(statements(retired_up), statements(fr), {("t", "old_col")}) == []
    # Check 6: the seed entries this release writes, and a framework table new in this release.
    old_m = {"m:a": {"fields": [{"name": "name"}]}}
    new_m = {"m:a": {"fields": [{"name": "name"}, {"name": "extra"}]}, "m:b": {"fields": [{"name": "kind"}]}}
    later_seed = {"tenants": [
        {"key": "a", "records": {"m:a": [{"key": "x", "values": {"name": "X", "extra": 1, "gone": 2}}],
                                 "m:b": [{"key": "b{n}", "repeat": 2, "values": {"kind": "k"}}],
                                 "m:c": [{"key": "c", "values": {}}]}},
        {"key": "h", "records": {"m:b": [{"key": "hb", "values": {"kind": "k"}}]}},
        {"key": "z", "records": {"m:a": [{"key": "y", "values": {"name": "Y"}}]}}]}
    got = deferred_part(later_seed, old_m, new_m, ["a", "z"])
    assert got == {"a": {"create": {"m:b": later_seed["tenants"][0]["records"]["m:b"]}, "patch": {"m:a": {"x": {"extra": 1}}}}}, got
    assert deferred_part(later_seed, new_m, new_m, ["a", "h", "z"]) == {}, "nothing is deferred when the release before has it all"
    saved_u, saved_h = dict(UNSEEDED), dict(HOLD_TABLES)
    UNSEEDED["t_listed"] = "a test"
    HOLD_TABLES["t_hold"] = "a test"
    fw = ["t_old", "t_both", "t_one", "t_listed", "t_hold"]
    have = {"t_both": {"1", "2"}, "t_one": {"1"}, "t_hold": {"4"}}
    got = new_table_problems({"t_old"}, fw, have, ["1", "2"], "4")
    assert len(got) == 1 and "t_one" in got[0] and "tenant(s) 2" in got[0], got
    assert any("t_hold" in p for p in new_table_problems(set(), ["t_hold"], {"t_hold": {"1", "2"}}, ["1", "2"], "4"))
    assert new_table_problems({"t_old"}, ["t_old"], {}, ["1", "2"], "4") == [], "a table the release before had is the rows check's"
    assert unseeded_filled(fw, {**have, "t_listed": {"1", "2"}}, ["1", "2"], "4") == ["t_listed"]
    assert unseeded_filled(fw, {**have, "t_listed": {"1"}}, ["1", "2"], "4") == [], "one tenant is not filled"
    del UNSEEDED["t_listed"]
    assert any("t_listed" in p for p in new_table_problems(set(), ["t_listed"], {}, ["1", "2"], "4"))
    # The rows check before the upgrade: a table without rows fails, an UNSEEDED one is skipped, and an UNSEEDED one
    # the seed fills is a stale entry.
    snap = {"t_ok": {"rows": {"a": {"tenant_id": 1}, "b": {"tenant_id": 2}}}, "t_one": {"rows": {"a": {"tenant_id": 1}}},
            "t_hold": {"rows": {"a": {"tenant_id": 4}}}, "t_listed": {"rows": {"a": {"tenant_id": 1}}},
            "t_filled": {"rows": {"a": {"tenant_id": 1}, "b": {"tenant_id": 2}}}}
    UNSEEDED.update({"t_listed": "a test", "t_filled": "a test"})
    # A table in both HOLD_TABLES and UNSEEDED is filled when the held tenant holds rows, whatever the others do.
    HOLD_TABLES["t_hold"] = "a test"
    UNSEEDED["t_hold"] = "a test"
    assert any("UNSEEDED t_hold is stale" in p for p in rows_problems(snap, ["t_hold"], ["1", "2"], "4"))
    assert unseeded_filled(["t_hold"], {"t_hold": {"4"}}, ["1", "2"], "4") == ["t_hold"]
    assert unseeded_filled(["t_hold"], {"t_hold": {"1", "2"}}, ["1", "2"], "4") == []
    del UNSEEDED["t_hold"]
    got = rows_problems(snap, ["t_ok", "t_one", "t_hold", "t_listed", "t_filled"], ["1", "2"], "4")
    assert len(got) == 2 and any("t_one has no row in tenant(s) 2" in p for p in got) \
        and any("UNSEEDED t_filled is stale" in p for p in got), got
    UNSEEDED.clear()
    UNSEEDED.update(saved_u)
    HOLD_TABLES.clear()
    HOLD_TABLES.update(saved_h)
    print("upgrade_gate self-test: ok")


def main() -> int:
    if sys.argv[1:] == ["--self-test"]:
        self_test()
        return 0
    p = argparse.ArgumentParser(prog="tools/upgrade_gate.py")
    sub = p.add_subparsers(dest="cmd", required=True)
    s = sub.add_parser("paths")
    s.add_argument("--base", required=True)
    s.add_argument("--head", required=True)
    s = sub.add_parser("inputs")
    s.add_argument("rev")
    s.add_argument("--repo", default=str(ROOT))
    sub.add_parser("seed-check")
    s = sub.add_parser("gate")
    s.add_argument("--old-zn", required=True)
    s.add_argument("--new-zn", required=True)
    s.add_argument("--old-tree", required=True)
    s.add_argument("--work", required=True)
    s.add_argument("--pg-host", default="127.0.0.1")
    s.add_argument("--pg-port", default="54318")
    s.add_argument("--pg-user", default="znova")
    s.add_argument("--pg-container", default=None)
    s.add_argument("--db-prefix", default="gate")
    s.add_argument("--port", type=int, default=18431)
    a = p.parse_args()
    if a.cmd == "paths":
        files = [f for f in git("diff", "--no-renames", "--name-only", f"{a.base}...{a.head}").splitlines() if f]
        print("upgrade=" + ("true" if triggered(files) else "false"))
        return 0
    if a.cmd == "inputs":
        print(inputs_hash(a.rev, Path(a.repo)))
        return 0
    if a.cmd == "seed-check":
        problems = seed_problems(load_seed(ROOT), manifests(head_module_dirs(ROOT)))
        problems += [f"inputs: {f} is compiled in but not in INPUTS" for f in outside_inputs(compiled_in(ROOT))]
        problems += allowlist_problems()
        for pr in problems:
            print(pr, file=sys.stderr)
        return 1 if problems else 0
    try:
        return gate(a)
    except Fail as e:
        log(f"FAIL {e}")
        return 1


if __name__ == "__main__":
    sys.exit(main())
