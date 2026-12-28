#!/usr/bin/env bash
# Repository guard: runs in the pre-commit hook, the commit-msg hook and CI.
#
#   tools/guard.sh              check every file in the index (what the next commit holds)
#   tools/guard.sh --msg FILE   check one commit message
#   tools/guard.sh --history [REV]  check every commit message after REV (default HISTORY_FROM) up to HEAD
#   tools/guard.sh --text FILE  check one text meant for outside the repository (an issue, PR or comment body)
#   tools/guard.sh --self-test  prove each rule fails when it should
#
# Rules:
#   1. No legacy vocabulary in file contents, file paths or commit messages.
#      The pattern lives encoded in config/banned-terms.b64 so the repo never contains the words.
#   2. No .tsx, .jsx or .svelte files. Views and components are Vue single files (.vue,
#      owner 2026-11-25); large scripts and styles move to sibling .ts/.css files. In .vue files no v-html,
#      innerHTML or outerHTML binding, style="" or on* attribute, no plain innerHTML or outerHTML attribute, no
#      binding of an on* key (`:onclick`, `v-bind:onClick`, `.onclick`), and in module views (modules/ and spec/) no v-bind with no argument or a dynamic one
#      (decisions 4.2 part 11.1).
#   3. No embedded repositories or submodules (an accidental `git add` of a nested checkout).
#   4. No secret-shaped text in any file in the index or in a commit message (CLAUDE.md rule 11): a PEM private
#      key block, a GitHub, AWS access key, Slack, Anthropic or OpenAI key or token, a URL with an inline
#      password. A credential URL passes only with a placeholder password (p, pw, pass, secret, x..., *...,
#      {...}, $VAR, %s) or a reserved host (example, example.com/.net/.org, *.example, *.test, *.invalid, the
#      documentation ranges 192.0.2.0/24, 198.51.100.0/24, 203.0.113.0/24). Hits are reported as file:line
#      only, never the text.
#   5. No leftover debug mark: a comment opener (two slashes, a hash, slash-star, an HTML comment opener or two
#      dashes) followed by the whole word of the builders' temporary debug tag, in any file in the index (RO6).
#      Identifiers holding the letters and prose without an opener pass. Hits are reported as file:line.
#   6. --text FILE (a body posted on the public repository's issues, pull requests and comments): rule 1, rule 4,
#      and no private path (a path into the private notes folder or its handoff folder, a home directory:
#      /home/, /Users/, ~/) and no email address. Hits are reported as line numbers only, never the text.
#   7. No co-author trailer line in a commit message (CLAUDE.md "Working style"; the tool is the facilitator, not an
#      author): --msg and --history refuse it, at the start of a line in any case.
#   8. No pull request number at the end of a branch commit's subject (`(#N)`, RO6 #348): only the squash merge adds
#      it, and check_repo.py's status rows read such a commit as merged. --msg only (the commit-msg hook): every
#      squash commit on main ends this way, so --history never checks it. The subject is the first line that is
#      neither empty nor a `#` comment.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
BANNED_B64="$(cat "$ROOT/config/banned-terms.b64")"
BANNED="$(printf '%s' "$BANNED_B64" | base64 -d)"
SFC_EXT='\.(tsx|jsx|svelte)$'
# Rule 4. Written so that no pattern matches its own text (this file is scanned too).
SECRET_HOST='(?:(?:[\w-]+\.)*(?:example(?:\.(?:com|net|org))?|test|invalid)|(?:192\.0\.2|198\.51\.100|203\.0\.113)\.\d{1,3})(?![\w.-])'
SECRET_FAKE='(?:p|pw|pass|secret|x+|\*+|\{\w*\}|\$\{?\w+\}?|%s)@'
SECRETS='-----BEGIN[A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----'
SECRETS+='|\b(?:gh[pousr]_[A-Za-z0-9]{36,255}|github_pat_[A-Za-z0-9_]{22,255})\b'
SECRETS+='|\b(?:AKIA|ASIA)[0-9A-Z]{16}\b'
SECRETS+='|\bxox[baprs]-[0-9A-Za-z-]{10,}'
SECRETS+='|\bsk-ant-[A-Za-z0-9_-]{20,}|\bsk-(?:proj-)?[A-Za-z0-9_-]{32,}'
SECRETS+='|\bAIza[0-9A-Za-z_-]{35}(?![0-9A-Za-z_-])|\bglpat-[0-9A-Za-z_-]{20,}|\bnpm_[A-Za-z0-9]{36}\b|\b[rs]k_live_[0-9A-Za-z]{24,}'
# User info stops at the first `/`: RFC 3986 allows no raw `/` there (a password holding one is written %2F,
# which the password class matches), so `scheme://host/a:b@c` is a path, not a password.
SECRETS+="|\\b[a-z][a-z0-9+.-]*://[^\\s/:@\"'\`<>]*:(?!$SECRET_FAKE)[^\\s/@\"'\`<>]+@(?!$SECRET_HOST)"

# Rule 2, the bindings of decisions 4.2 part 11.1 that could set an on key or innerHTML at run time: inside a tag on
# one line anywhere in a .vue file (TAG_*), or at the start of a line between <template> and </template>, Vue's
# one-attribute-per-line layout (LINE_*, `template_hits`), so script lines such as `  .once(handler)` or
# `  .onerror = f` never count. A line form ends at its `=` or at the end of the line (its `=` on the next line, or
# a bare binding); a text line inside the template that starts like one is refused too. The `on` forms (with the
# runtime's `^` and `.` prefixes too) apply to every .vue file; the spread, the dynamic argument, a `^` attribute and
# v-pre (under which a binding's form is a plain attribute) to modules/ and spec/ only, where module views live
# (core components forward props with v-bind="forwarded"). A plain innerHTML or outerHTML attribute (MARKUP, any
# case, `inner-html` too) applies to every .vue file, in a tag or on its own line like the `on` forms.
TAG_ON='(?i)<[a-z][^>]*\s(:|v-bind:|\.|\^)on[a-z]'
LINE_ON='(?i)^\s*(:|v-bind:|\.|\^)on[a-z][\w-]*\s*(=|$)'
TAG_SPREAD='(?i)<[a-z][^>]*\sv-bind\s*='
LINE_SPREAD='(?i)^\s*v-bind\s*(=|$)'
TAG_DYNAMIC='(?i)<[a-z][^>]*\s(:|v-bind:)\['
LINE_DYNAMIC='(?i)^\s*(:|v-bind:)\['
TAG_PLAIN='(?i)<[a-z][^>]*\s(\^[\w-]|v-pre\b)'
LINE_PLAIN='(?i)^\s*(\^[\w-]|v-pre\b)'
TAG_MARKUP='(?i)<[a-z][^>]*\s(inner|outer)-?html(?![\w-])'
LINE_MARKUP='(?i)^\s*(inner|outer)-?html\s*(=|$)'
VIEW_PATHS=('modules/*.vue' 'spec/*.vue')
# The line numbers of a .vue file (on stdin) inside its top-level <template> block, the opening and closing lines
# included, the block's tag indented or not; nested <template> elements are counted so the block ends at its own
# </template>.
TEMPLATE_LINES='
!inside && /^[ \t]*<template([ \t>]|$)/ { inside = 1; depth = 0 }
inside {
  print NR
  line = $0; depth += gsub(/<template([ \t>\/]|$)/, "", line)
  line = $0; depth -= gsub(/<\/template[ \t]*>/, "", line)
  if (depth <= 0) inside = 0
}'

# Rule 5. The tag is split in the source so that this file does not match its own pattern.
DBG_MARK='(//|#|/\*|<!--|--)[ \t]*DB''G\b'

# Rule 6, the same rule as check_repo.py's RO6 check (`private_path_in`): `notes` then a slash then a name is a
# path, with two exceptions: after the word "release" in prose (unless the rest names a file or the handoff
# folder), and inside a longer path such as a JSON pointer (unless the rest has a file extension or starts with
# handoff). Also any handoff folder path, a home directory and an email address. The slash is written as a class
# so this file does not match check_repo.py's notes path pattern.
PRIVATE_PATH='(?<![\w.\-/])(?<![Rr]elease )notes[/][\w.\-]'
PRIVATE_PATH+='|(?<=[Rr]elease )notes[/](?:handoff\b|\S*\.\w)'
PRIVATE_PATH+='|(?<=[/])notes[/](?:handoff\b|[\w.\-/]*?\.\w+[/]?(?![\w.\-/]))'
PRIVATE_PATH+='|notes[/]handoff\b|\bhandoff[/]|(?<![\w.\-])(?:[/]home[/]|[/]Users[/]|~[/])'
EMAIL='(?<![\w.+-])[\w.+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}\b'

# --history checks the messages after this commit. Squash-merged history cannot be rewritten, and three older
# messages hold words banned on 2026-12-24 (decisions 4, vocabulary), when the history check was found never to fail.
HISTORY_FROM=394d367cba55cb072ce76a5d09e24795eaea8623

fail=0
# A refused word must not reach a public log: every line after the first that holds one (a hit, or a path holding
# the word) is withheld, and so is one that cannot be checked.
report() {
  local line first=1
  while IFS= read -r line; do
    if [ "$first" = 1 ]; then
      printf 'guard: %s\n' "$line" >&2; first=0; continue
    fi
    local rc=0; grep -P -i -q -- "$BANNED" <<<"$line" || rc=$?
    if [ "$rc" = 1 ]; then printf '%s\n' "$line" >&2; else printf '(a hit withheld: its path holds a refused word)\n' >&2; fi
  done <<<"$1"
  fail=1
}

check_text() { # $1 = label, stdin = text
  local text; text="$(cat)"
  local rc=0; grep -P -i -q -- "$BANNED" <<<"$text" || rc=$?
  case "$rc" in
    0) report "$1 contains banned legacy vocabulary" ;;
    1) ;;
    *) report "the vocabulary check of $1 could not run (grep exit $rc)" ;;
  esac
  rc=0; grep -P -q -- "$SECRETS" <<<"$text" || rc=$?
  case "$rc" in
    0) report "$1 contains a secret-shaped string (CLAUDE.md rule 11)" ;;
    1) ;;
    *) report "the secret check of $1 could not run (grep exit $rc)" ;;
  esac
}

text_lines() { # $1 = file, $2 = what is found, $3 = grep flags, $4 = pattern; line numbers only
  local rc=0 lines
  lines="$(grep -a -n $3 -- "$4" "$1" | cut -d: -f1 | paste -sd, -)" || rc=$?
  case "$rc" in
    0) report "$1: $2 on line(s) $lines" ;;
    1) ;;
    *) report "the $2 check of $1 could not run (grep exit $rc)" ;;
  esac
}

check_text_file() { # $1 = file
  [ -f "$1" ] && [ -r "$1" ] || { report "$1 is not a readable file"; return; }
  text_lines "$1" "banned legacy vocabulary" "-P -i" "$BANNED"
  text_lines "$1" "a secret-shaped string (CLAUDE.md rule 11)" "-P" "$SECRETS"
  text_lines "$1" "a private path" "-P" "$PRIVATE_PATH"
  text_lines "$1" "an email address" "-P" "$EMAIL"
}

template_hits() { # $1 = hits (file:line per line); prints those inside their file's <template> block (from the index)
  local hit file n last="" lines="" out=""
  while IFS= read -r hit; do
    [ -n "$hit" ] || continue
    file="${hit%:*}"; n="${hit##*:}"
    if [ "$file" != "$last" ]; then
      lines="$(git show ":$file" | awk "$TEMPLATE_LINES")" || return 2
      last="$file"
    fi
    if grep -qxF -- "$n" <<<"$lines"; then out+="$hit"$'\n'; fi
  done <<<"$1"
  printf '%s' "$out"
}

check_index() {
  local hits rc=0
  hits="$(git grep --cached -P -i -I -n -- "$BANNED" | cut -d: -f1,2)" || rc=$?
  [ "$rc" -le 1 ] || report "the vocabulary check of the files could not run (git grep exit $rc)"
  [ -z "$hits" ] || report "banned legacy vocabulary in files:"$'\n'"$hits"

  # Listed first and on its own: in a pipe, a `git ls-files` that fails under grep's "no match" reads as clean.
  local paths
  paths="$(git ls-files)" || { report "the paths could not be listed (git ls-files exit $?)"; paths=""; }
  rc=0
  # The path is the hit, so it is named by its place in the list: `git ls-files | sed -n <N>p` shows it.
  hits="$(grep -P -i -n -- "$BANNED" <<<"$paths" | cut -d: -f1 | sed 's/^/entry /; s/$/ of git ls-files/')" || rc=$?
  [ "$rc" -le 1 ] || report "the vocabulary check of the paths could not run (grep exit $rc)"
  [ -z "$hits" ] || report "banned legacy vocabulary in paths:"$'\n'"$hits"

  rc=0
  hits="$(grep -E -- "$SFC_EXT" <<<"$paths")" || rc=$?
  [ "$rc" -le 1 ] || report "the file type check could not run (grep exit $rc)"
  [ -z "$hits" ] || report ".tsx, .jsx and .svelte files are not allowed (views and components are .vue files):"$'\n'"$hits"

  # Attribute forms only: a quoted value after whitespace or at the start of a line, or an unquoted value
  # inside a tag that opens on the same line (`<b onclick = go()>`); script code such as `const style = 1`
  # or `let online=true` passes. An unquoted value on a continuation line of a tag is not seen.
  local rc=0
  hits="$(git grep --cached -P -n -I -e '\bv-html\b' -e '(?i)(:|v-bind:|\.|\^)(inner|outer)-?html\b' \
    -e '(?i)(^|\s)\^?(style|on[a-z]+)\s*=\s*["'"'"']' \
    -e '(?i)<[a-z][^>]*\s\^?(style|on[a-z]+)\s*=\s*[^\s"'"'"'=>]' -- '*.vue' | cut -d: -f1,2)" || rc=$?
  [ "$rc" -le 1 ] || report "the .vue attribute check could not run (git grep exit $rc)"
  [ -z "$hits" ] || report ".vue files may not use v-html, innerHTML or outerHTML bindings, style=\"\" or on* attributes, also behind a ^ (CLAUDE.md rule 3):"$'\n'"$hits"

  # Each grep on its own, so one that cannot run is named and never reads as clean.
  local tagged lined inside
  rc=0
  tagged="$(git grep --cached -P -n -I -e "$TAG_ON" -e "$TAG_MARKUP" -- '*.vue' | cut -d: -f1,2)" || rc=$?
  [ "$rc" -le 1 ] || report "the .vue binding check could not run (git grep exit $rc)"
  rc=0
  tagged+=$'\n'"$(git grep --cached -P -n -I -e "$TAG_SPREAD" -e "$TAG_DYNAMIC" -e "$TAG_PLAIN" -- "${VIEW_PATHS[@]}" | cut -d: -f1,2)" || rc=$?
  [ "$rc" -le 1 ] || report "the .vue binding check could not run (git grep exit $rc)"
  rc=0
  lined="$(git grep --cached -P -n -I -e "$LINE_ON" -e "$LINE_MARKUP" -- '*.vue' | cut -d: -f1,2)" || rc=$?
  [ "$rc" -le 1 ] || report "the .vue binding check could not run (git grep exit $rc)"
  rc=0
  lined+=$'\n'"$(git grep --cached -P -n -I -e "$LINE_SPREAD" -e "$LINE_DYNAMIC" -e "$LINE_PLAIN" -- "${VIEW_PATHS[@]}" | cut -d: -f1,2)" || rc=$?
  [ "$rc" -le 1 ] || report "the .vue binding check could not run (git grep exit $rc)"
  rc=0
  inside="$(template_hits "$(sort -t: -k1,1 -k2,2n <<<"$lined")")" || rc=$?
  [ "$rc" = 0 ] || report "the .vue binding check could not read a file's template (exit $rc)"
  hits="$(printf '%s\n%s\n' "$tagged" "$inside" | grep -v '^$' | sort -u -t: -k1,1 -k2,2n)" || true
  [ -z "$hits" ] || report ".vue files may not bind an on* key or hold a plain innerHTML or outerHTML attribute, and module views (modules/, spec/) may not use v-bind with no argument or with a dynamic argument, a ^ attribute or v-pre (decisions 4.2 part 11.1):"$'\n'"$hits"

  hits="$(git ls-files -s | awk '$1 == "160000" {print $4}')"
  [ -z "$hits" ] || report "embedded repositories are not allowed (git rm --cached them):"$'\n'"$hits"

  # Rule 4: file and line only, so the guard never prints a secret into a log.
  rc=0
  hits="$(git grep --cached -P -n -I -e "$SECRETS" | cut -d: -f1,2)" || rc=$?
  [ "$rc" -le 1 ] || report "the secret check could not run (git grep exit $rc)"
  [ -z "$hits" ] || report "secret-shaped strings (a private key, a token, a URL with a password; CLAUDE.md rule 11): remove them and rotate the secret if it was real:"$'\n'"$hits"

  # Rule 5: a leftover temporary debug mark; file and line only.
  rc=0
  hits="$(git grep --cached -P -n -I -e "$DBG_MARK" | cut -d: -f1,2)" || rc=$?
  [ "$rc" -le 1 ] || report "the debug mark check could not run (git grep exit $rc)"
  [ -z "$hits" ] || report "a leftover debug mark (remove the temporary edit; RO6):"$'\n'"$hits"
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
  # A refused word is never printed: a hit is file and line, a path is its place in the list.
  local printed
  echo "// $bad_word" > "$tmp/a.rs"; mkdir "$tmp/$bad_word"; echo "// $bad_word" > "$tmp/$bad_word/in.rs"
  printf '<template><p v-html="%s"/></template>\n' "$bad_word" > "$tmp/A.vue"
  git -C "$tmp" add .
  printed="$(cd "$tmp" && "$guard" 2>&1)" && { echo "self-test FAILED: banned words passed" >&2; exit 1; }
  if grep -qiF -- "$bad_word" <<<"$printed"; then echo "self-test FAILED: the guard printed a refused word" >&2; exit 1; fi
  for want in "a.rs:1" "A.vue:1" "of git ls-files" "a hit withheld"; do
    grep -qF -- "$want" <<<"$printed" || { echo "self-test FAILED: the report lacks: $want" >&2; exit 1; }
  done
  git -C "$tmp" rm -q -r --cached . >/dev/null 2>&1 || true; rm -rf "${tmp:?}"/*
  touch "$tmp/Card.vue";                            git -C "$tmp" add .; expect 0 "a .vue single file (owner, 2026-11-25)"
  printf '<template><p v-html="x"/></template>\n' > "$tmp/A.vue"; git -C "$tmp" add .; expect 1 "v-html in a .vue file"
  printf '<template><p style="color: red"/></template>\n' > "$tmp/B.vue"; git -C "$tmp" add .; expect 1 "a style attribute in a .vue file"
  printf '<template><b onclick="x()"/></template>\n' > "$tmp/C.vue"; git -C "$tmp" add .; expect 1 "an on* attribute in a .vue file"
  printf '<template><b onClick="x()"/></template>\n' > "$tmp/E.vue"; git -C "$tmp" add .; expect 1 "an on* attribute in another case"
  printf '<template><b oncontextmenu="x()"/></template>\n' > "$tmp/F.vue"; git -C "$tmp" add .; expect 1 "any on* event attribute"
  printf '<template><b :innerHTML="x"/></template>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "an innerHTML binding"
  printf '<template><b .innerHTML="x"/></template>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "an innerHTML binding with ."
  printf '<template><b ^inner-html="x"/></template>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "an innerHTML attribute with ^"
  printf '<template><b :outerHTML="x"/></template>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "an outerHTML binding"
  # The hardening of the refused attribute forms: a plain innerHTML or outerHTML attribute, in a tag or on its own line.
  for form in 'innerHTML="x"' 'outerHTML="x"' 'inner-html="x"' 'INNERHTML="x"' 'Outer-Html' 'innerHTML = "x"'; do
    printf '<template><b class="a" %s/></template>\n' "$form" > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "a plain attribute in a tag: $form"
    printf '<template>\n  <b\n    %s\n  />\n</template>\n' "$form" > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "a plain attribute on its own line: $form"
  done
  printf '<template>\n  <b\n    innerHTML\n    ="x"\n  />\n</template>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "a plain innerHTML attribute with its = on the next line"
  printf '<template>\n  <p class="inner">innerHTML-like text</p>\n  <b data-innerhtml="x" inner="y" innerhtmlx="z" outer-html-z="1"/>\n  <b\n    innerhtmlx="z"\n    outer-html-z\n  />\n</template>\n<script setup lang="ts">\nlet innerHTML = "";\nconst outerHTML = 1;\ninnerHTML = "a";\n</script>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 0 "text, a data- attribute and script names like innerHTML pass"
  printf '<template><b ^style="color: red"/></template>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "a style attribute with ^"
  printf '<template><b\n^onclick="x()"\n/></template>\n' > "$tmp/G.vue"; git -C "$tmp" add .; expect 1 "an on* attribute with ^ at the start of a line"
  printf '<template><p style=color:red /></template>\n' > "$tmp/H.vue"; git -C "$tmp" add .; expect 1 "an unquoted style attribute"
  printf '<template><b onclick=go() /></template>\n' > "$tmp/I.vue"; git -C "$tmp" add .; expect 1 "an unquoted on* attribute"
  printf '<template><b onclick = go() /></template>\n' > "$tmp/L.vue"; git -C "$tmp" add .; expect 1 "an unquoted on* attribute with spaces"
  printf '<script setup lang="ts">\nlet online=true; let styles=1;\n</script>\n' > "$tmp/M.vue"; git -C "$tmp" add .; expect 0 "script code like online=true"
  printf '<template><b\nonclick="go()"\n/></template>\n' > "$tmp/J.vue"; git -C "$tmp" add .; expect 1 "an on* attribute at the start of a line"
  printf '<template><p\nstyle="color: red"\n/></template>\n' > "$tmp/K.vue"; git -C "$tmp" add .; expect 1 "a style attribute at the start of a line"
  printf '<template><b @click="go" :style="s"/></template>\n<script setup lang="ts">\nconst style = 1; const onSave = () => style;\n</script>\n<style scoped>b{}</style>\n' > "$tmp/D.vue"; git -C "$tmp" add .; expect 0 "Vue events, style bindings, script code and scoped styles"
  # Decisions 4.2 part 11.1: a binding of an on key anywhere, in a tag or one attribute per line.
  local form
  for form in ':onclick="h"' 'v-bind:onClick="h"' '.onclick="h"' ':ONCLICK="h"' '^onclick="h"'; do
    printf '<template><b %s/></template>\n' "$form" > "$tmp/N.vue"; git -C "$tmp" add .; expect 1 "a binding of an on key in a tag: $form"
    printf '<template>\n  <b\n    %s\n  />\n</template>\n' "$form" > "$tmp/N.vue"; git -C "$tmp" add .; expect 1 "a binding of an on key on its own line: $form"
  done
  printf '<template>\n  <b\n    .onclick = "h"\n  />\n</template>\n' > "$tmp/N.vue"; git -C "$tmp" add .; expect 1 "a binding of an on key with spaces around ="
  printf '<template>\n  <b @click="go"\n    :label="x"\n    v-on:keydown="k"\n  />\n</template>\n<script setup lang="ts">\nconst p = load()\n  .once(handler)\n  .onerror = f\nconst q = a ? b\n  :[c]\n</script>\n' > "$tmp/O.vue"; git -C "$tmp" add .; expect 0 "script lines .once(handler), .onerror = f and :[c] are not attributes"
  printf '<template>\n  <b\n    .onclick\n    ="h"\n  />\n</template>\n' > "$tmp/O.vue"; git -C "$tmp" add .; expect 1 "a binding of an on key with its = on the next line"
  printf '<template>\n  <b\n    :one\n  />\n</template>\n' > "$tmp/O.vue"; git -C "$tmp" add .; expect 1 "a bare binding of an on key on its own line"
  printf '<template>\n  <b\n    ^onclick\n    ="h"\n  />\n</template>\n' > "$tmp/O.vue"; git -C "$tmp" add .; expect 1 "a ^ on attribute with its = on the next line"
  printf '<template><b ^onclick\n="h" /></template>\n' > "$tmp/O.vue"; git -C "$tmp" add .; expect 1 "a ^ on attribute in a tag, its = on the next line"
  printf '<template>\n  <b\n    :one-x="h" :label="one"\n  />\n</template>\n' > "$tmp/O.vue"; git -C "$tmp" add .; expect 1 "an on key binding that is not the whole line"
  printf '<template>\n  <b\n    :label="once"\n    .ondo-not-care\n  >ok</b>\n</template>\n' > "$tmp/O.vue"; git -C "$tmp" add .; expect 1 "a dashed bare on key"
  printf '  <template>\n    <b\n      :onclick="h"\n    />\n  </template>\n' > "$tmp/O.vue"; git -C "$tmp" add .; expect 1 "an indented <template> block"
  # The spread and the dynamic argument: in module views only.
  for form in 'v-bind="obj"' 'v-bind = "obj"' ':[name]="v"' 'v-bind:[name]="v"' '^title="t"' 'v-pre' 'v-pre class="raw"'; do
    mkdir -p "$tmp/modules/m/views"; printf '<template><b %s/></template>\n' "$form" > "$tmp/modules/m/views/a.vue"; git -C "$tmp" add .; expect 1 "a module view with $form in a tag"
    mkdir -p "$tmp/spec/x/views"; printf '<template>\n  <b\n    %s\n  />\n</template>\n' "$form" > "$tmp/spec/x/views/a.vue"; git -C "$tmp" add .; expect 1 "a spec view with $form on its own line"
    mkdir -p "$tmp/packages/client"; printf '<template>\n  <b %s\n    %s\n  />\n</template>\n' "$form" "$form" > "$tmp/packages/client/C.vue"; git -C "$tmp" add .; expect 0 "a core component may use $form"
  done
  mkdir -p "$tmp/modules/m/views"; printf '<template>\n  <b\n    v-bind\n    ="obj"\n  />\n</template>\n' > "$tmp/modules/m/views/a.vue"; git -C "$tmp" add .; expect 1 "a module view with v-bind, its = on the next line"
  mkdir -p "$tmp/modules/m/views"
  printf '<template>\n  <b :label="x" />\n</template>\n<script setup lang="ts">\nconst v = ok\n  :[c]\nconst w = { v-bind = 1 }\n</script>\n' > "$tmp/modules/m/views/a.vue"; git -C "$tmp" add .; expect 0 "script lines in a module view are not attributes"
  touch "$tmp/Card.tsx";                            git -C "$tmp" add .; expect 1 "a .tsx file"
  seq 5000 > "$tmp/long.ts";                        git -C "$tmp" add .; expect 0 "no line limit (owner, 2026-11-22)"
  git -C "$tmp" update-index --add --cacheinfo 160000,"$(printf "%040d" 1)",nested
  expect 1 "embedded repository"
  # Rule 4: every trigger is put together at run time, so no secret-shaped text is ever committed.
  local pk="PRIV""ATE KEY" sep=":/""/" n36 n16 n12
  n36="$(printf 'a%.0s' $(seq 36))"; n16="$(printf 'Q%.0s' $(seq 16))"; n12="$(printf '7%.0s' $(seq 12))"
  for trigger in "-----BEGIN $pk-----" "-----BEGIN RSA $pk-----" "-----BEGIN OPENSSH $pk-----" \
      "-----BEGIN ENCRYPTED $pk-----" "-----BEGIN PGP $pk BLOCK-----" "gh""p_$n36" "gh""o_$n36" "gh""s_$n36" \
      "gh""u_$n36" "github""_pat_${n36}_$n16" "AK""IA$n16" "AS""IA$n16" "xo""xb-$n12" "xo""xp-$n12-$n12" \
      "postgres${sep}zn:hunt""er2@db.internal/zn" "https${sep}deploy:s3cr""etvalue@ci.internal/x" \
      "redis${sep}:hunt""er2@cache:6379" "amqp${sep}zn:hunt""er2@example.com.internal/" "x=https${sep}u:hunt""er2@db.internal:5432" \
      "postgres${sep}zn:a%2Fb@db.internal/zn" "s""k-ant-api03-$n36" "s""k-ant-${n16}_-ab" "s""k-proj-$n36" "s""k-$n36" \
      "key=s""k-proj-${n16}-${n16}" "AI""za${n16}${n16}abc" "gl""pat-${n16}abcd" "np""m_$n36" "s""k_live_${n16}${n16}" \
      "r""k_live_${n16}${n16}"; do
    printf 'let v = "%s";\n' "$trigger" > "$tmp/s.rs"; git -C "$tmp" add .; expect 1 "a secret: ${trigger:0:14}..."
  done
  for fake in "-----BEGIN CERTIFICATE-----" "-----BEGIN PUBLIC KEY-----" "gh""p_short" "AK""IA1234" "xo""xb-1" \
      "https${sep}u:p@b.test/" "postgresql${sep}zn_app:pw@db.example:5432/zn" "postgres${sep}u:secret@h/zn" \
      "postgres${sep}u:***@h:5/db" "https${sep}{}:{}@example.com/" 'postgres'"$sep"'u:${PG_PASS}@db/zn' \
      'postgres'"$sep"'u:$PG_PASS@db/zn' "https${sep}u:hunt""er2@example.org/x" "https${sep}u:hunt""er2@192.0.2.10/" \
      "https${sep}u:hunt""er2@api.example/" "https${sep}u:hunt""er2@svc.invalid/" "https${sep}user@host:8080/a@b" \
      "https${sep}host:8080/path" "ssh${sep}git@host:22/repo" "203.0.113.7 and 198.51.100.1" \
      "https${sep}host/a:hunt""er2@b" "s""k-ant-short" "s""k-$n16" "s""k-proj-$n16" "task-$n36" "dis""k-ant-$n36" "np""m_install" "s""k_live_short" \
      "gl""pat-short"; do
    printf 'let v = "%s";\n' "$fake" > "$tmp/s.rs"; git -C "$tmp" add .; expect 0 "not a secret: $fake"
  done
  printf 'let v = "gh''p_%s";\n' "$n36" > "$tmp/s.rs"; git -C "$tmp" add .
  if (cd "$tmp" && "$guard" 2>&1) | grep -F -- "$n36" >/dev/null; then
    echo "self-test FAILED: the guard printed a secret it found" >&2; exit 1
  fi
  git -C "$tmp" rm -q -r --cached . >/dev/null 2>&1 || true; rm -rf "${tmp:?}"/*
  printf 'fix: rotate AK''IA%s\n' "$n16" > "$base/msg"
  "$guard" --msg "$base/msg" 2>/dev/null && { echo "self-test FAILED: a secret in a commit message" >&2; exit 1; }
  printf 'fix: the https%su:p@b.test example\n' "$sep" > "$base/msg"
  "$guard" --msg "$base/msg" 2>/dev/null || { echo "self-test FAILED: a placeholder in a commit message" >&2; exit 1; }
  # Rule 5: the tag is put together at run time, so no leftover mark is ever committed.
  local tag="DB""G" opener
  for opener in "//" "#" "/*" "<!--" "--"; do
    printf 'let a = 1; %s %s\n' "$opener" "$tag" > "$tmp/d.rs"; git -C "$tmp" add .; expect 1 "a debug mark after $opener"
    printf 'let a = 1; %s%s tmp\n' "$opener" "$tag" > "$tmp/d.rs"; git -C "$tmp" add .; expect 1 "a debug mark after $opener, no space"
  done
  for fine in "let X${tag}Y = 1;" "// the ${tag}G flag" "let ${tag} = 1;" "// uses ${tag} here" "# X${tag}" "#${tag}S" "// ${tag}S tmp"; do
    printf '%s\n' "$fine" > "$tmp/d.rs"; git -C "$tmp" add .; expect 0 "not a debug mark: $fine"
  done
  # A grep that cannot run (exit 2) must fail the guard, never read as clean (rule 16).
  mkdir -p "$base/broken"; printf '#!/bin/sh\nexit 2\n' > "$base/broken/grep"; chmod +x "$base/broken/grep"
  echo 'fn main() {}' > "$tmp/ok.rs"; git -C "$tmp" add .
  if (cd "$tmp" && PATH="$base/broken:$PATH" "$guard" >/dev/null 2>&1); then
    echo "self-test FAILED: a grep that could not run passed the index check" >&2; exit 1
  fi
  # The same for every `git grep` check (R-guard1): a `git` whose grep cannot run must fail each one by name,
  # not pass through another check's failure.
  local real_git out
  real_git="$(command -v git)"
  mkdir -p "$base/broken-git"
  printf '#!/bin/sh\n[ "$1" = grep ] && exit 2\nexec "%s" "$@"\n' "$real_git" > "$base/broken-git/git"
  chmod +x "$base/broken-git/git"
  out="$(cd "$tmp" && PATH="$base/broken-git:$PATH" "$guard" 2>&1 >/dev/null)" && {
    echo "self-test FAILED: a git grep that could not run passed the index check" >&2; exit 1; }
  for check in "the vocabulary check of the files" "the .vue attribute check" "the .vue binding check" "the secret check" "the debug mark check"; do
    grep -qF "$check could not run (git grep exit 2)" <<<"$out" \
      || { echo "self-test FAILED: $check passed with a git grep that could not run" >&2; exit 1; }
  done
  # A `git ls-files` that fails is named, never read as "no refused path".
  mkdir -p "$base/broken-ls"
  printf '#!/bin/sh\n[ "$1" = ls-files ] && [ $# = 1 ] && exit 128\nexec "%s" "$@"\n' "$real_git" > "$base/broken-ls/git"
  chmod +x "$base/broken-ls/git"
  out="$(cd "$tmp" && PATH="$base/broken-ls:$PATH" "$guard" 2>&1 >/dev/null)" && {
    echo "self-test FAILED: a git ls-files that could not run passed the index check" >&2; exit 1; }
  grep -qF "the paths could not be listed (git ls-files exit 128)" <<<"$out" \
    || { echo "self-test FAILED: the failed git ls-files is not named" >&2; exit 1; }
  printf 'fix: x\n' > "$base/msg"
  if PATH="$base/broken:$PATH" "$guard" --msg "$base/msg" >/dev/null 2>&1; then
    echo "self-test FAILED: a grep that could not run passed the message check" >&2; exit 1
  fi
  git -C "$tmp" rm -q -r --cached . >/dev/null 2>&1 || true; rm -rf "${tmp:?}"/*
  # Rule 6 (--text): every trigger is put together at run time, like the ones above.
  local body="$base/body.md" folder="no""tes/" hand="hand""off/" at="@"
  text_expect() { # $1 = want exit (0|1), $2 = description, $3 = text
    local got=0; printf 'A plain first line.\n%s\n' "$3" > "$body"
    "$guard" --text "$body" >/dev/null 2>&1 || got=1
    [ "$got" = "$1" ] || { echo "self-test FAILED: --text $2 (exit $got, want $1)" >&2; exit 1; }
  }
  text_expect 0 "a clean body" "What: a pager. Why: long lines. Acceptance: a test at 41 lines."
  text_expect 1 "a banned word" "the $bad_word way"
  text_expect 1 "a banned word in an identifier" "x = $ident_word"
  text_expect 1 "a secret" "rotate gh""p_$n36"
  text_expect 1 "a credential URL" "postgres${sep}zn:hunt""er2@db.internal/zn"
  for trigger in "see ${folder}plan.md" "\`${folder}${hand}main.md\`" "(${folder}x)" "a/b/${hand}y.md" \
      "(./${folder}x.json)" "../${folder}main.md" "znova/${folder}plan.md" "a/b/${folder}${hand%/}" \
      "release ${folder}plan.md" "release ${folder}${hand}x.md" "/ho""me/u/x" "/Us""ers/u/x" "~""/Projects/x" "mail someone${at}example.com" "a.b+c${at}mail.co.uk"; do
    text_expect 1 "a private path or email: $trigger" "$trigger"
  done
  for fine in "release ${folder}changelog" "Release ${folder}changelog" "the ${folder%/} folder" "/values/${folder}0" \
      "the handoff of an agent" "home/office" "/values/${folder}title" "/values/${folder}2/" "a_${folder}b.md" "a@b" "@reviewer" "x${at}y" "notes/"; do
    text_expect 0 "not private: $fine" "$fine"
  done
  printf 'ok\nrotate gh''p_%s\nok\nsee %splan.md\n' "$n36" "$folder" > "$body"
  out="$("$guard" --text "$body" 2>&1)" && { echo "self-test FAILED: --text passed a bad body" >&2; exit 1; }
  grep -qF "on line(s) 2" <<<"$out" && grep -qF "on line(s) 4" <<<"$out" \
    || { echo "self-test FAILED: --text did not report the line numbers" >&2; exit 1; }
  if grep -qF -e "$n36" -e "plan.md" <<<"$out"; then
    echo "self-test FAILED: --text printed the text it found" >&2; exit 1
  fi
  "$guard" --text "$base/missing.md" >/dev/null 2>&1 && { echo "self-test FAILED: --text passed a missing file" >&2; exit 1; }
  printf 'fine\n' > "$body"
  out="$(PATH="$base/broken:$PATH" "$guard" --text "$body" 2>&1)" && {
    echo "self-test FAILED: a grep that could not run passed the --text check" >&2; exit 1; }
  for check in "banned legacy vocabulary" "a secret-shaped string" "a private path" "an email address"; do
    grep -qF "the $check" <<<"$out" || { echo "self-test FAILED: --text $check passed with a broken grep" >&2; exit 1; }
  done
  printf 'x\n' | grep -P -i -- "$BANNED" >/dev/null && { echo "self-test FAILED: pattern matches clean text" >&2; exit 1; }
  printf '%s\n' "$bad_word" | grep -P -i -- "$BANNED" >/dev/null || { echo "self-test FAILED: message check" >&2; exit 1; }
  # --history: a message after REV is checked and fails the run (it once ran in a pipe subshell and never
  # failed); REV's own message is not checked; a REV that is not a commit fails.
  local hist="$base/hist" from
  mkdir -p "$hist"; git -C "$hist" init -q
  hc() { git -C "$hist" -c user.name=t -c user.email=t -c commit.gpgsign=false commit -q --allow-empty -m "$1"; }
  hc "$bad_word before REV"; from="$(git -C "$hist" rev-parse HEAD)"; hc "clean"
  (cd "$hist" && "$guard" --history "$from" >/dev/null 2>&1) \
    || { echo "self-test FAILED: --history refused a clean range" >&2; exit 1; }
  hc "a $bad_word message"
  (cd "$hist" && "$guard" --history "$from" >/dev/null 2>&1) \
    && { echo "self-test FAILED: --history passed a banned word" >&2; exit 1; }
  (cd "$hist" && "$guard" --history 0000000000000000000000000000000000000000 >/dev/null 2>&1) \
    && { echo "self-test FAILED: --history passed a REV that is not a commit" >&2; exit 1; }
  # Rule 7: a trailer line fails --msg and --history; the words inside a sentence do not.
  printf 'feat: x\n\nCo-Authored-By: someone <x>\n' > "$body"
  "$guard" --msg "$body" >/dev/null 2>&1 && { echo "self-test FAILED: --msg passed a co-author trailer" >&2; exit 1; }
  printf 'docs: the guard refuses a co-authored-by trailer\n' > "$body"
  "$guard" --msg "$body" >/dev/null 2>&1 || { echo "self-test FAILED: --msg refused the words in a sentence" >&2; exit 1; }
  from="$(git -C "$hist" rev-parse HEAD)"; hc $'fix: y\n\n  co-authored-by: someone'
  (cd "$hist" && "$guard" --history "$from" >/dev/null 2>&1) \
    && { echo "self-test FAILED: --history passed a co-author trailer" >&2; exit 1; }
  # Rule 8: a subject ending in a pull request number fails --msg; the number elsewhere, or a revert's quote, passes,
  # and --history never checks it (every squash commit on main ends this way).
  local msg
  for msg in 'fix: x (#12)' $'fix: x (#12)  \n\nbody' $'\n# a comment\nfeat: y (#7)' $'  \nfeat: y (#7)'; do
    printf '%s\n' "$msg" > "$body"
    "$guard" --msg "$body" >/dev/null 2>&1 \
      && { echo "self-test FAILED: --msg passed a subject ending in a pull request number: $msg" >&2; exit 1; }
  done
  for msg in 'fix: x (#12) and more' $'fix: x\n\nas in (#12)' 'Revert "fix: x (#12)"' 'fix: x (12)' 'fix: x #12' \
             $'# fix: x (#12)\nfix: y'; do
    printf '%s\n' "$msg" > "$body"
    "$guard" --msg "$body" >/dev/null 2>&1 \
      || { echo "self-test FAILED: --msg refused a subject without a trailing pull request number: $msg" >&2; exit 1; }
  done
  from="$(git -C "$hist" rev-parse HEAD)"; hc 'fix: z (#99)'
  (cd "$hist" && "$guard" --history "$from" >/dev/null 2>&1) \
    || { echo "self-test FAILED: --history refused a squash commit's subject" >&2; exit 1; }
  # The subject check fails closed too: a grep that cannot run is named, never read as a clean subject.
  printf 'fix: x\n' > "$body"
  out="$(PATH="$base/broken:$PATH" "$guard" --msg "$body" 2>&1 >/dev/null)" && {
    echo "self-test FAILED: a grep that could not run passed the subject check" >&2; exit 1; }
  grep -qF "the subject check of the commit message could not run (grep exit 2)" <<<"$out" \
    || { echo "self-test FAILED: the subject check passed with a grep that could not run" >&2; exit 1; }
  echo "guard self-test passed"
}

# ── History check, fed by a redirect so its report sets this shell's fail ──
check_history() { # $1 = the last commit not checked (default HISTORY_FROM)
  local from="${1:-$HISTORY_FROM}" log rc=0
  git cat-file -e "$from^{commit}" 2>/dev/null || { report "the history check could not run (no commit $from)"; return; }
  log="$(git log --format=%B "$from..HEAD")" || rc=$?
  [ "$rc" = 0 ] || { report "the history check could not run (git log exit $rc)"; return; }
  check_text "commit history" <<<"$log"
  check_trailer "commit history" <<<"$log"
}

# ── Co-author trailer (rule 7) | #564 ──
check_trailer() { # $1 = label, stdin = commit message text
  local rc=0; grep -P -i -q -- '^[ \t]*co-authored-by[ \t]*:' || rc=$?
  case "$rc" in
    0) report "$1 has a co-author trailer line (rule 7: commits carry no co-author)" ;;
    1) ;;
    *) report "the co-author check of $1 could not run (grep exit $rc)" ;;
  esac
}

# ── A merge's number at the end of a branch commit's subject (rule 8) | #348 ──
check_subject() { # stdin = commit message text
  local subject rc=0
  subject="$(grep -v -m1 -E '^([[:space:]]*$|#)')" || rc=$?
  case "$rc" in
    0|1) ;;
    *) report "the subject check of the commit message could not run (grep exit $rc)"; return ;;
  esac
  if [[ "$subject" =~ \(\#[0-9]+\)[[:space:]]*$ ]]; then
    report "the commit message's subject ends in a pull request number, which only the squash merge adds (rule 8: the status rows would read the commit as merged): drop it"
  fi
}

case "${1:-}" in
  --msg)       check_text "commit message" < "$2"; check_trailer "commit message" < "$2"; check_subject < "$2" ;;
  --history)   check_history "${2:-}" ;;
  --text)      [ $# -eq 2 ] || { echo "usage: $0 --text FILE" >&2; exit 2; }; check_text_file "$2" ;;
  --self-test) self_test; exit 0 ;;
  "")          check_index ;;
  *)           echo "usage: $0 [--msg FILE | --history [REV] | --text FILE | --self-test]" >&2; exit 2 ;;
esac
exit "$fail"
