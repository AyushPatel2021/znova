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
#   2. No single-file components (.vue .tsx .jsx .svelte): templates, logic and
#      styles live in separate sibling files.
#   3. No source file over 500 lines.
#   4. No embedded repositories or submodules (an accidental `git add` of a nested checkout).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BANNED_B64="$(cat "$ROOT/config/banned-terms.b64")"
BANNED="$(printf '%s' "$BANNED_B64" | base64 -d)"
MAX_LINES=500
SOURCE_EXT='\.(rs|ts|html|css|sql|sh|js|mjs|py|json)$'
# Generated files are exempt from the line limit: built manifests and lockfiles.
GENERATED='(^|/)dist/|(^|/)schema\.lock\.json$'
SFC_EXT='\.(vue|tsx|jsx|svelte)$'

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
  [ -z "$hits" ] || report "single-file components are not allowed (use name.html + name.ts + name.css):"$'\n'"$hits"

  hits="$(git ls-files -s | awk '$1 == "160000" {print $4}')"
  [ -z "$hits" ] || report "embedded repositories are not allowed (git rm --cached them):"$'\n'"$hits"

  local f n
  while IFS= read -r f; do
    n="$(git show ":$f" | wc -l)"
    [ "$n" -le "$MAX_LINES" ] || report "$f has $n lines (max $MAX_LINES): split it"
  done < <(git ls-files | grep -E -- "$SOURCE_EXT" | grep -v -E -- "$GENERATED" || true)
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
  touch "$tmp/Card.vue";                            git -C "$tmp" add .; expect 1 "single-file component"
  seq 501 > "$tmp/long.ts";                         git -C "$tmp" add .; expect 1 "file over $MAX_LINES lines"
  seq 501 > "$tmp/long.json";                       git -C "$tmp" add .; expect 1 "json over $MAX_LINES lines"
  mkdir -p "$tmp/m/dist"; seq 501 > "$tmp/m/dist/manifest.json"; git -C "$tmp" add .; expect 0 "generated file exempt"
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
