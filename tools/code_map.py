#!/usr/bin/env python3
"""Code map: one generated overview of every tracked source file, for people and agents.

    tools/code_map.py              write docs/generated/code-map.md (git-ignored, never stale)
    tools/code_map.py --stdout     print the map instead of writing it
    tools/code_map.py --self-test  prove the extractors read what they should

For each file: its line count, its one-line purpose (the leading `//!` doc of a Rust file, the first
comment of a TypeScript, Python or shell file, the first heading of a document) and its public surface
(`pub` items in Rust, `export`s in TypeScript). Crates also list the workspace crates they depend on.
The Claude Code session-start hook regenerates it, so an agent reads one small file for the overview and
then opens exactly the files it needs. Standard library only; reads the files git tracks.
"""

import os
import re
import subprocess
import sys
import tomllib
from pathlib import Path

OUT = Path("docs/generated/code-map.md")
MAX_NAMES = 14
MAX_PURPOSE = 180

# Generated or vendored files carry no purpose of their own.
SKIP = re.compile(r"(^|/)(dist|node_modules|target)/|(\.lock|lock\.json|-lock\.yaml)$|\.(png|jpe?g|woff2?|svg|ico)$")

RUST_PUB = re.compile(r"^pub\s+(?:async\s+|unsafe\s+|const\s+(?=fn))*(fn|struct|enum|trait|type|const|static|mod)\s+([A-Za-z_]\w*)", re.M)
RUST_USE = re.compile(r"^pub\s+use\s+([^;]+);", re.M | re.S)
TS_EXPORT = re.compile(r"^export\s+(?:default\s+)?(?:declare\s+)?(?:async\s+)?(function\*?|const|let|class|type|interface|enum)\s+([A-Za-z_$][\w$]*)", re.M)
TS_EXPORT_LIST = re.compile(r"^export\s+(?:type\s+)?\{([^}]*)\}", re.M)


def git(*args: str, cwd: Path | None = None) -> str:
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout


def clip(text: str) -> str:
    text = " ".join(text.split())
    return text if len(text) <= MAX_PURPOSE else text[: MAX_PURPOSE - 1].rstrip() + "…"


def first_sentence(text: str) -> str:
    text = " ".join(text.split())
    match = re.match(r"(.+?\.)(\s|$)", text)
    return clip(match.group(1) if match else text)


def rust_purpose(src: str) -> str:
    lines = []
    for line in src.splitlines():
        stripped = line.strip()
        if stripped.startswith("//!"):
            lines.append(stripped[3:].strip())
        elif lines or (stripped and not stripped.startswith("#![")):
            break
    return first_sentence(" ".join(l for l in lines if l)) if lines else ""


def rust_surface(src: str) -> list[str]:
    """Public items and re-exports in source order; a `pub use` may span lines."""
    found = [(m.start(), f"{m.group(1)} {m.group(2)}") for m in RUST_PUB.finditer(src)]
    found += [(m.start(), "re-export " + " ".join(m.group(1).split()).replace("{ ", "{").replace(", }", "}").replace(",}", "}")) for m in RUST_USE.finditer(src)]
    return [name for _, name in sorted(found)]


def comment_purpose(src: str) -> str:
    """First comment block of a TypeScript, JavaScript, Python or shell file."""
    body = src.split("\n", 1)[1] if src.startswith("#!") else src
    doc = re.match(r'\s*(?:"""|\'\'\')(.*?)(?:"""|\'\'\')', body, re.S)
    if doc:
        return first_sentence(doc.group(1).strip().split("\n\n")[0])
    block = re.match(r"\s*/\*\*?(.*?)\*/", body, re.S)
    if block:
        return first_sentence(" ".join(l.strip(" *") for l in block.group(1).splitlines()))
    lines = []
    for line in body.splitlines():
        stripped = line.strip()
        if stripped.startswith(("//", "#")) and not stripped.startswith("#!"):
            lines.append(stripped.lstrip("/#").strip())
        elif stripped or lines:
            break
    return first_sentence(" ".join(l for l in lines if l)) if lines else ""


def ts_surface(src: str) -> list[str]:
    names = [f"{kind} {name}" for kind, name in TS_EXPORT.findall(src)]
    for group in TS_EXPORT_LIST.findall(src):
        names += [part.split(" as ")[-1].strip() for part in group.split(",") if part.strip()]
    return names


def doc_purpose(src: str) -> str:
    """The frontmatter `description:` of an agent or skill file, else the first level-1 heading."""
    front = re.match(r"---\n(.*?)\n---\n", src, re.S)
    if front:
        desc = re.search(r"^description:\s*(.+)$", front.group(1), re.M)
        if desc:
            return first_sentence(desc.group(1).strip().strip("\"'"))
    heading = re.search(r"^# (.+)$", src, re.M)
    return clip(heading.group(1)) if heading else ""


def describe(path: str, src: str) -> tuple[str, list[str]]:
    if path.endswith(".rs"):
        return rust_purpose(src), rust_surface(src)
    if path.endswith((".ts", ".mjs", ".js")):
        return comment_purpose(src), ts_surface(src)
    if path.endswith((".py", ".sh")) or "/hooks/" in path or path.startswith(".githooks/"):
        return comment_purpose(src), []
    if path.endswith(".md"):
        return doc_purpose(src), []
    if path.endswith((".css", ".html")):
        return comment_purpose(re.sub(r"^\s*<!doctype[^>]*>\s*", "", src, flags=re.I).replace("<!--", "/*").replace("-->", "*/")), []
    return "", []


def crate_deps(root: Path) -> dict[str, list[str]]:
    deps = {}
    for manifest in sorted(root.glob("crates/*/Cargo.toml")):
        data = tomllib.loads(manifest.read_text())
        names = set(data.get("dependencies", {})) | set(data.get("dev-dependencies", {}))
        deps[manifest.parent.name] = sorted(n for n in names if n.startswith("zn-"))
    return deps


def line_count(src: str) -> int:
    """Lines as an editor shows them: a last line without a newline still counts."""
    return len(src.splitlines())


def group_of(path: str) -> str:
    parts = path.split("/")
    if parts[0] in ("crates", "packages", "modules", "spec") and len(parts) > 2:
        return "/".join(parts[:2])
    return parts[0] if len(parts) > 1 else "(repository root)"


def build(root: Path) -> str:
    files = [p for p in git("ls-files", cwd=root).splitlines() if not SKIP.search(p) and (root / p).is_file()]
    commit = git("rev-parse", "--short", "HEAD", cwd=root).strip()
    deps = crate_deps(root)
    groups: dict[str, list[str]] = {}
    for path in files:
        groups.setdefault(group_of(path), []).append(path)

    out = [
        "# Code map",
        "",
        f"Generated by `tools/code_map.py` at commit `{commit}`; do not edit. Regenerated at session start;",
        "rerun `python3 tools/code_map.py` after adding or renaming files.",
        "Read order and the reasons behind the layout: `docs/structure.md`. Per file: lines, purpose, public surface.",
        "",
        "## Crates and what they depend on",
        "",
        "| Crate | Workspace dependencies |",
        "|---|---|",
    ]
    out += [f"| {name} | {', '.join(d) or 'none'} |" for name, d in deps.items()]
    for group in sorted(groups, key=lambda g: (not g.startswith(("crates", "packages", "modules")), g)):
        out += ["", f"## {group}", ""]
        for path in sorted(groups[group]):
            src = (root / path).read_text(errors="replace")
            purpose, names = describe(path, src)
            line = f"- `{path}` ({line_count(src)} lines)"
            if purpose:
                line += f": {purpose}"
            out.append(line)
            if names:
                shown = ", ".join(names[:MAX_NAMES])
                more = f", +{len(names) - MAX_NAMES} more" if len(names) > MAX_NAMES else ""
                out.append(f"  - {shown}{more}")
    return "\n".join(out) + "\n"


def self_test() -> int:
    cases = [
        (rust_purpose("#![forbid(unsafe_code)]\n//! Tenant-scoped reads. More detail.\n//! Second line.\nuse x;"), "Tenant-scoped reads."),
        (rust_purpose("use x;\n//! not leading"), ""),
        (rust_surface("pub fn read() {}\npub(crate) fn hidden() {}\npub struct Db<'a> {}\npub use crate::a::{B, C};"),
         ["fn read", "struct Db", "re-export crate::a::{B, C}"]),
        (comment_purpose("// Build the manifest: one module. More.\n// more\nexport const x = 1;"), "Build the manifest: one module."),
        (rust_surface("pub const MAX_HOPS: usize = 4;"), ["const MAX_HOPS"]),
        (comment_purpose('#!/usr/bin/env python3\n"""Repository checks that\n    wrap. Detail.\n\nMore."""\n'), "Repository checks that wrap."),
        (rust_surface("pub use a::{\n    B,\n    C,\n};\npub fn f() {}"), ["re-export a::{B, C}", "fn f"]),
        (doc_purpose("---\nname: reviewer\ndescription: Read-only review of a branch. More.\n---\n\n## Always\n"), "Read-only review of a branch."),
        (doc_purpose("intro\n## Sub\n# Title\n"), "Title"),
        (line_count("one\ntwo"), 2),
        (line_count("one\ntwo\n"), 2),
        (group_of("crates/zn-sql/src/db.rs"), "crates/zn-sql"),
        (group_of("CLAUDE.md"), "(repository root)"),
        (comment_purpose("/* Shell styles. */\n.a{}"), "Shell styles."),
        (ts_surface("export function f() {}\nexport default defineModule({})\nexport { a, b as c };\nexport type T = 1;"),
         ["function f", "type T", "a", "c"]),
        (bool(SKIP.search("spec/examples/sales/dist/manifest.json")), True),
        (bool(SKIP.search("crates/zn-sql/src/lib.rs")), False),
    ]
    failed = [(i, got, want) for i, (got, want) in enumerate(cases) if got != want]
    for i, got, want in failed:
        print(f"case {i}: got {got!r}, want {want!r}")
    print("code_map self-test:", "FAILED" if failed else f"ok ({len(cases)} cases)")
    return 1 if failed else 0


def main() -> int:
    if "--self-test" in sys.argv:
        return self_test()
    root = Path(git("rev-parse", "--show-toplevel").strip())
    try:
        text = build(root)
    except Exception as error:  # a broken generator must never leave an old map looking current
        if "--stdout" in sys.argv:
            raise
        text = f"# Code map\n\nGeneration failed: {error}. Run `python3 tools/code_map.py --stdout` to see why.\n"
    if "--stdout" in sys.argv:
        sys.stdout.write(text)
        return 0
    target = root / OUT
    target.parent.mkdir(parents=True, exist_ok=True)
    temp = target.with_name(f".{target.name}.{os.getpid()}.tmp")
    temp.write_text(text)
    os.replace(temp, target)  # readers never see a half-written map
    return 0


if __name__ == "__main__":
    sys.exit(main())
