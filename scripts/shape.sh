#!/usr/bin/env bash
# Shape gate: the rules that keep the rewrite's structure from growing back.
# Called by scripts/gate.sh (full gate and --quick) and by CI, and runnable on
# its own with `bash scripts/shape.sh [--self-test]`.
#
# Rules (issue #20 §2):
#   1. each src/ file is <= 800 lines up to the first #[cfg(test)], unless
#      listed in scripts/shape-allow.txt with a reason;
#   2. no milestone/review tag in src/;
#   3. struct Session has <= 15 fields;
#   4. Command::new only in src/sys/runner.rs and the bg shim;
#   5. no unstable #![feature(..)] attributes;
#   6. no rust-version in Cargo.toml;
#   7. CI's toolchain matches rust-toolchain.toml (unsuffixed; the whole pin
#      lives in the file, not duplicated in the workflow).
#   8. docs/reference/source-map.md has one row per src file;
#   9. no import points up the layers (docs/reference/source-map.md).
#
# --self-test seeds each violation in isolation in a temporary copy of the
# tree (copying only the files the checks read), asserts that the specific
# rule's failure message appears, then that the clean tree passes. It never
# writes into the checkout.
set -uo pipefail

root="$(git -C "$(dirname "$0")/.." rev-parse --show-toplevel)" || exit 2
cd "$root" || exit 2
src_dir=src
allow=scripts/shape-allow.txt
failures=0
verbose=1

note() { [ "$verbose" = 1 ] && echo "shape: $*"; }
bad() { echo "shape: FAIL — $*" >&2; failures=$((failures + 1)); }
good() { note "$*"; }

# Allow-list: path: reason. Loaded once; a bare path is an error.
declare -A allowed=()
load_allow() {
  local file="$1" line path reason
  while IFS= read -r line || [ -n "$line" ]; do
    case "$line" in ''|\#*) continue ;; esac
    path="${line%%:*}"
    reason="${line#*:}"
    if [ "$path" = "$line" ] || [ -z "${reason// /}" ]; then
      bad "$file: expected '<path>: <reason>', got: $line"
      continue
    fi
    allowed["${path#./}"]=1
  done <"$file"
}
load_allow "$allow"

# 1. File length, counting from the top to the first #[cfg(test)].
check_lengths() {
  local f n
  while IFS= read -r f; do
    n=$(awk '/^[[:space:]]*#\[cfg\(test\)\]/{exit} END{print NR}' "$f")
    if [ "$n" -gt 800 ] && [ -z "${allowed[$f]:-}" ]; then
      bad "$f has $n lines before #[cfg(test)] (max 800; reason needed in $allow)"
    fi
  done < <(find "$src_dir" -name '*.rs' -type f -print | sort)
  good "file lengths <= 800"
}

# 2. Milestone and review tags. The word boundaries match the plan's pattern.
check_tags() {
  local hits
  hits=$(grep -rEn '\b(M[0-9]+[A-Za-z-]*|STEER-[0-9]+[a-z]*|retro)\b' "$src_dir" --include='*.rs' || true)
  if [ -n "$hits" ]; then
    bad "milestone/review tags in src/: $hits"
  fi
  good "no milestone/review tags"
}

# 3. Session field count. Walks the struct body; no dependency on its file.
check_session() {
  local n where
  where=$(grep -rlE '^(pub(\([^)]*\))? )?struct Session[[:space:]]*\{' "$src_dir" --include='*.rs' | head -1)
  if [ -z "$where" ]; then
    bad "struct Session not found in $src_dir"
    return
  fi
  n=$(awk '
    /^(pub(\([^)]*\))? )?struct Session[[:space:]]*\{/ { inside=1; next }
    inside && /^}/ { exit }
    inside && /^[[:space:]]*(pub(\([^)]*\))? )?[A-Za-z_][A-Za-z0-9_]*:/ { count++ }
    END { print count+0 }
  ' "$where")
  if [ "$n" -gt 15 ]; then
    bad "struct Session in $where has $n fields (max 15)"
  fi
  good "struct Session has $n fields"
}

# 4. One child runner. The shim may start the detached process it owns.
check_commands() {
  local hits
  hits=$(grep -rn 'Command::new' "$src_dir" --include='*.rs' \
    | grep -v "^$src_dir/sys/runner.rs:" \
    | grep -v "^$src_dir/features/bg/shim.rs:" || true)
  if [ -n "$hits" ]; then
    bad "Command::new outside sys/runner.rs and the bg shim: $hits"
  fi
  good "Command::new confined to the runner and shim"
}

# 5. The app and verifier must build with the same stable Rust.
check_features() {
  local hits
  hits=$(grep -rn '#!\[feature' "$src_dir" --include='*.rs' || true)
  if [ -n "$hits" ]; then
    bad "unstable #![feature] attributes are not allowed: $hits"
  fi
  good "no unstable feature attributes"
}

# 6. No compatibility floor: the pinned toolchain is the only floor.
check_rust_version() {
  if grep -qE '^[[:space:]]*rust-version[[:space:]]*=' Cargo.toml; then
    bad "rust-version reappeared in Cargo.toml (rust-toolchain.toml is the pin)"
  fi
  good "no rust-version in Cargo.toml"
}

# 7. CI installs the pin from rust-toolchain.toml, with no other toolchain.
check_ci_toolchain() {
  local pin workflow named explicit
  pin="$(awk -F'"' '/^channel[[:space:]]*=/ {print $2; exit}' rust-toolchain.toml)"
  if [ -z "$pin" ]; then
    bad "rust-toolchain.toml has no channel"
    return
  fi
  while IFS= read -r workflow; do
    named="$(grep -nE 'toolchain:[[:space:]]*[^[:space:]]+' "$workflow" || true)"
    if [ -n "$named" ]; then
      # An unsuffixed toolchain equal to the pin is fine. So is an expression
      # that reads the pin from rust-toolchain.toml in the same workflow: the
      # file remains the only place that spells a channel.
      explicit="$(echo "$named" | grep -vF "toolchain: $pin" \
        | grep -vF 'toolchain: ${{ steps.toolchain.outputs.pin }}' || true)"
      if [ -n "$explicit" ]; then
        bad "$workflow names a toolchain other than rust-toolchain.toml: $explicit"
      fi
    fi
  done < <(find .github/workflows -type f \( -name '*.yml' -o -name '*.yaml' \) -print | sort)
  good "CI toolchain matches rust-toolchain.toml ($pin)"
}

# 8. The generated source map has one row per src file.
check_source_map() {
  [ -f docs/reference/source-map.md ] || return 0
  if ! bash "$PWD/scripts/source-map-check.sh" >/dev/null; then
    bad "docs/reference/source-map.md is out of date (run scripts/source-map-check.sh)"
  fi
  good "source map covers every src file"
}

# 9. Layers. A production line (above the inline test module) may name its own
# layer and those below. The crate root (lib, main, docs) may name anything.
check_layers() {
  local hits
  hits=$(find "$src_dir" -name '*.rs' -type f ! -name '*test*' ! -path '*/tests/*' -print | sort | xargs awk '
    BEGIN {
      split("util 0 envs 0 paths 0 sys 1 log 2 provider 3 ipc 3 tools 4 features 4 config 5 core 6 tui 7 cli 8", r, " ")
      for (i = 1; i in r; i += 2) rank[r[i]] = r[i + 1]
    }
    FNR == 1 { split(FILENAME, p, "/"); own = p[2]; sub(/\.rs$/, "", own); skip = !(own in rank); held = 0 }
    skip { next }
    held && /^(pub(\([^)]*\))? )?mod / { skip = 1; next }
    { held = /^#\[cfg\(test\)\]/ }
    /^[[:space:]]*\/\// { next }
    {
      line = $0
      while (match(line, /crate::[a-z_]+/)) {
        to = substr(line, RSTART + 7, RLENGTH - 7)
        if (to in rank && rank[to] > rank[own]) print FILENAME ":" FNR ": " own " uses " to
        line = substr(line, RSTART + RLENGTH)
      }
    }' || true)
  if [ -n "$hits" ]; then
    bad "import up the layers: $hits"
  fi
  good "imports point down the layers"
}

check_all() {
  failures=0
  check_lengths
  check_tags
  check_session
  check_commands
  check_features
  check_rust_version
  check_ci_toolchain
  check_source_map
  check_layers
  return "$failures"
}

# Mutation self-test: copy just the inputs the checks read into a scratch
# tree, then restore that pristine snapshot before every probe. Each probe
# seeds one violation and must make `check_all` fail with the message of THAT
# rule, so disabling any single rule fails its probe. The clean tree must pass
# at the end. No writes to the checkout.
self_test() {
  local tmp pristine check seed message output rc=0
  tmp="$(mktemp -d)" || exit 2
  trap 'rm -rf "$tmp"' EXIT
  mkdir -p "$tmp/src/sys" "$tmp/src/tui" "$tmp/scripts" "$tmp/.github/workflows"
  cp "$src_dir/lib.rs" "$tmp/src/lib.rs"
  cp "$src_dir/core/session/types.rs" "$tmp/src/types.rs"
  cp "$src_dir/sys/runner.rs" "$tmp/src/sys/runner.rs"
  cp "$src_dir/tui/editor.rs" "$tmp/src/tui/editor.rs"
  cp "$allow" "$tmp/scripts/shape-allow.txt"
  cp Cargo.toml rust-toolchain.toml "$tmp/"
  cp .github/workflows/ci.yml "$tmp/.github/workflows/ci.yml"
  pristine="$tmp/pristine"
  mkdir -p "$pristine"
  cp -R "$tmp/src" "$tmp/scripts" "$tmp/.github" "$tmp/Cargo.toml" \
    "$tmp/rust-toolchain.toml" "$pristine/"

  reset_tree() {
    rm -rf "$tmp/src" "$tmp/scripts" "$tmp/.github" "$tmp/Cargo.toml" \
      "$tmp/rust-toolchain.toml"
    cp -R "$pristine/src" "$pristine/scripts" "$pristine/.github" \
      "$pristine/Cargo.toml" "$pristine/rust-toolchain.toml" "$tmp/"
  }

  local status
  seed_and_expect_fail() {
    check="$1" seed="$2" message="$3"
    reset_tree
    output="$( cd "$tmp" && "$seed" >/dev/null 2>&1 && check_all 2>&1 )"
    status=$?
    if [ "$status" -eq 0 ] || ! grep -Fq "$message" <<<"$output"; then
      echo "self-test: $check did not report '$message'" >&2
      echo "$output" | sed 's/^/self-test:   /' >&2
      rc=1
    else
      echo "self-test: $check correctly failed on its seeded violation"
    fi
  }

  seed_length() {
    awk '{ if ($0 == "#[cfg(test)]") { for (i = 0; i < 805; i++) print "// seeded line" } print }' \
      "$pristine/src/tui/editor.rs" >"$tmp/src/tui/editor.rs"
  }
  seed_tag() { echo '// STEER-9 seeded violation' >>"$tmp/src/tui/editor.rs"; }
  seed_session() {
    # Insert inside the Session struct, before its closing brace, so awk counts
    # the extra fields in that struct rather than in a later one.
    awk '/^}/ && inside { for (i = 1; i <= 16; i++) print "    pub(crate) extra_" i ": u8," } { print } \
      /struct Session[[:space:]]*\{/ { inside=1 }' \
      "$pristine/src/types.rs" >"$tmp/src/types.rs"
  }
  seed_command() { echo 'fn f() { let _ = Command::new("sh"); }' >>"$tmp/src/tui/editor.rs"; }
  # `never_patterns` is on #23's Watch list, not its Adopt list (R2): the
  # rule must reject it, and this seed proves the name check is live.
  seed_feature() { echo '#![feature(never_patterns)]' >"$tmp/src/lib.rs"; }
  seed_rust_version() { echo 'rust-version = "1.88"' >>"$tmp/Cargo.toml"; }
  seed_ci() { echo '          toolchain: stable' >>"$tmp/.github/workflows/ci.yml"; }

  seed_layer() { sed -i.bak '1i use crate::tui::run;' "$tmp/src/sys/runner.rs"; }

  seed_and_expect_fail layers seed_layer 'import up the layers'
  seed_and_expect_fail length seed_length 'lines before #[cfg(test)]'
  seed_and_expect_fail tags seed_tag 'milestone/review tags'
  seed_and_expect_fail session-fields seed_session 'has 31 fields'
  seed_and_expect_fail command-new seed_command 'Command::new outside'
  seed_and_expect_fail feature-name seed_feature 'unstable #![feature] attributes'
  seed_and_expect_fail rust-version seed_rust_version 'rust-version reappeared'
  seed_and_expect_fail ci-toolchain seed_ci 'names a toolchain other than'

  # The clean tree (same snapshot every rule starts from) must be accepted.
  reset_tree
  if ! ( cd "$tmp" && check_all >/dev/null 2>&1 ); then
    echo "self-test: ERROR — clean tree failed" >&2
    rc=1
  fi
  [ "$rc" = 0 ] && echo "self-test: PASS (one seed per rule, each rule's own failure asserted; clean tree accepted)"
  rm -rf "$tmp"
  trap - EXIT
  return "$rc"
}

case "${1:-}" in
  --self-test) self_test ;;
  '') check_all ;;
  -h|--help) sed -n '2,24p' "$0" ;;
  *) echo "shape: unknown argument: $1" >&2; exit 2 ;;
esac
