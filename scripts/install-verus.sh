#!/usr/bin/env bash
# Install Verus in a new directory, without changing the default Rust toolchain.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd)
source "$here/verus.lock"
rust_pin=$(awk -F'"' '/^channel[[:space:]]*=/ {print $2; exit}' "$here/../rust-toolchain.toml")
test -n "$rust_pin"
destination=${1:?pass a new destination directory}
if [[ "$(uname -s):$(uname -m)" != Linux:x86_64 ]]; then
    echo 'Use the Linux x86-64 CI job or a Linux x86-64 development environment.' >&2
    exit 1
fi
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
archive="verus-${VERUS_VERSION}-x86-linux.zip"
rustup toolchain install "$rust_pin" --profile minimal --no-self-update >&2
curl --fail --location --retry 3 --silent --show-error \
    "https://github.com/verus-lang/verus/releases/download/release/${VERUS_VERSION}/${archive}" \
    -o "$scratch/$archive"
printf '%s  %s\n' "$VERUS_SHA256" "$scratch/$archive" | sha256sum --check >&2
unzip -q "$scratch/$archive" -d "$scratch"
mkdir "$destination"
mv "$scratch/verus-x86-linux" "$destination/verus-x86-linux"
printf '%s\n' "$(realpath "$destination/verus-x86-linux/verus")"
