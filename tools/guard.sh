#!/usr/bin/env bash
# Repository guard: runs in the pre-commit hook, the commit-msg hook and CI.
#
#   tools/guard.sh              check everything staged in the index
#   tools/guard.sh --msg FILE   check one commit message
#   tools/guard.sh --history    check every commit message on HEAD
#   tools/guard.sh --self-test  prove each rule fails when it should
#
# Rules:
#   1. No legacy vocabulary in file contents, file paths or commit messages.
#      The pattern lives encoded in config/banned-terms.b64 so the repo never contains the words.
#   2. No .tsx, .jsx or .svelte files. Views and components are Vue single files (.vue,
#      owner 2026-11-25); large scripts and styles move to sibling .ts/.css files.
#   3. No embedded repositories or submodules (an accidental `git add` of a nested checkout).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BANNED_B64="$(cat "$ROOT/config/banned-terms.b64")"
BANNED="$(printf '%s' "$BANNED_B64" | base64 -d)"
SFC_EXT='\.(tsx|jsx|svelte)$'

fail=0
report() { printf 'guard: %s\n' "$1" >&2; fail=1; }

check_text() { # $1 = label, stdin = text
  if grep -P -i -n -- "$BANNED" >/dev/null; then report "$1 contains banned legacy vocabulary"; fi
}

check_index() {
  local hits
  hits="$(git grep --cached -P -i -I -n -- "$BANNED" || true)"
  [ -z "$hits" ] || report "banned legacy vocabulary in files:"$'\n'"$hits"

  hits="$(git ls-files | grep -P -i -- "$BANNED" || true)"
  [ -z "$hits" ] || report "banned legacy vocabulary in paths:"$'\n'"$hits"

  hits="$(git ls-files | grep -E -- "$SFC_EXT" || true)"
  [ -z "$hits" ] || report ".tsx, .jsx and .svelte files are not allowed (views and components are .vue files):"$'\n'"$hits"

  # Attribute forms only (a quote after `=`), so script code such as `const style = 1` passes.
  local rc=0
  hits="$(git grep --cached -P -n -I -e '\bv-html\b' -e '(?i)(:|v-bind:)inner-?html\b' \
    -e '(?i)\sstyle\s*=\s*["'"'"']' -e '(?i)\son[a-z]+\s*=\s*["'"'"']' -- '*.vue')" || rc=$?
  [ "$rc" -le 1 ] || report "the .vue attribute check could not run (git grep exit $rc)"
  [ -z "$hits" ] || report ".vue files may not use v-html, innerHTML bindings, style=\"\" or on* attributes (CLAUDE.md rule 3):"$'\n'"$hits"

  hits="$(git ls-files -s | awk '$1 == "160000" {print $4}')"
  [ -z "$hits" ] || report "embedded repositories are not allowed (git rm --cached them):"$'\n'"$hits"

}

self_test() {
  # A copy of the guard lives beside, not inside, the scratch repo it scans.
  local base tmp guard; base="$(mktemp -d)"; tmp="$base/repo"
  trap 'rm -rf "$base"' RETURN
  mkdir -p "$tmp" "$base/tools" "$base/config"
  cp "$0" "$base/tools/guard.sh"; cp "$ROOT/config/banned-terms.b64" "$base/config/"
  guard="$base/tools/guard.sh"
  git -C "$tmp" init -q
  expect() { # $1 = want exit (0|1), $2 = description
    local got=0; (cd "$tmp" && "$guard" >/dev/null 2>&1) || got=1
    [ "$got" = "$1" ] || { echo "self-test FAILED: $2 (exit $got, want $1)" >&2; exit 1; }
    git -C "$tmp" rm -q -r --cached . >/dev/null 2>&1 || true; rm -rf "${tmp:?}"/*
  }
  bad_word="$(printf 'b2Rvbw==' | base64 -d)"
  echo 'fn main() {}' > "$tmp/ok.rs";              git -C "$tmp" add .; expect 0 "clean file passes"
  echo "// $bad_word" > "$tmp/a.rs";               git -C "$tmp" add .; expect 1 "banned word in content"
  ident_word="$(printf 'Y29udGFjdHNfcGFydG5lcg==' | base64 -d)"
  echo "x = $ident_word" > "$tmp/b.rs";            git -C "$tmp" add .; expect 1 "banned word inside an identifier"
  mkdir "$tmp/$bad_word"; touch "$tmp/$bad_word/x"; git -C "$tmp" add .; expect 1 "banned word in path"
  touch "$tmp/Card.vue";                            git -C "$tmp" add .; expect 0 "a .vue single file (owner, 2026-11-25)"
  printf '<template><p v-html="x"/></template>\n' > "$tmp/A.vue"; git -C "$tmp" add .; expect 1 "v-html in a .vue file"
  printf '<template><p style="color: red"/></template>\n' > "$tmp/B.vue"; git -C "$tmp" add .; expect 1 "a style attribute in a .vue file"
  printf '<template><b onclick="x()"/></template>\n' > "$tmp/C.vue"; git -C "$tmp" add .; expect 1 "an on* attribute in a .vue file"
  printf '<template><b onClick="x()"/></template>\n' > "$tmp/E.vue"; git -C "$tmp" add .; expect 1 "an on* attribute in another case"
  printf '<template><b oncontextmenu="x()"/></template>\n' > "$tmp/F.vue"; git -C "$tmp" add .; expect 1 "any on* event attribute"
  printf '<template><b :innerHTML="x"/></template>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "an innerHTML binding"
  printf '<template><b @click="go" :style="s"/></template>\n<script setup lang="ts">\nconst style = 1; const onSave = () => style;\n</script>\n<style scoped>b{}</style>\n' > "$tmp/D.vue"; git -C "$tmp" add .; expect 0 "Vue events, style bindings, script code and scoped styles"
  touch "$tmp/Card.tsx";                            git -C "$tmp" add .; expect 1 "a .tsx file"
  seq 5000 > "$tmp/long.ts";                        git -C "$tmp" add .; expect 0 "no line limit (owner, 2026-11-22)"
  git -C "$tmp" update-index --add --cacheinfo 160000,"$(printf "%040d" 1)",nested
  expect 1 "embedded repository"
  printf 'x\n' | grep -P -i -- "$BANNED" >/dev/null && { echo "self-test FAILED: pattern matches clean text" >&2; exit 1; }
  printf '%s\n' "$bad_word" | grep -P -i -- "$BANNED" >/dev/null || { echo "self-test FAILED: message check" >&2; exit 1; }
  echo "guard self-test passed"
}

case "${1:-}" in
  --msg)       check_text "commit message" < "$2" ;;
  --history)   git log --format=%B | check_text "commit history" ;;
  --self-test) self_test; exit 0 ;;
  "")          check_index ;;
  *)           echo "usage: $0 [--msg FILE | --history | --self-test]" >&2; exit 2 ;;
esac
exit "$fail"
