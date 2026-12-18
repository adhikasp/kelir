#!/usr/bin/env bash
# Build the binary that ships, with the stable release Cargo profile.
set -eu
cd "$(dirname "$0")/.."
# Windows keeps its MSVC ABI even when built on Linux.
build=(cargo build)
case "${1:-}" in
  --xwin) build=(cargo xwin build); shift ;;
  --zig) build=(cargo zigbuild); shift ;;
esac

# Stable rustc remapping replaces nightly Cargo's trim-paths for release builds.
# Preserve extra flags from the caller, including the argument boundaries in
# Cargo's encoded-flags form.
separator=$'\x1f'
encoded=${CARGO_ENCODED_RUSTFLAGS:-}
if [[ ! -v CARGO_ENCODED_RUSTFLAGS && -n ${RUSTFLAGS:-} ]]; then
  read -r -a extra <<< "$RUSTFLAGS"
  for flag in "${extra[@]}"; do encoded+="$flag$separator"; done
  encoded=${encoded%"$separator"}
fi
for flag in "--remap-path-prefix=$PWD=/kelir" "--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=/cargo"; do
  encoded="${encoded:+$encoded$separator}$flag"
done
export CARGO_ENCODED_RUSTFLAGS="$encoded"
"${build[@]}" --release "$@"
