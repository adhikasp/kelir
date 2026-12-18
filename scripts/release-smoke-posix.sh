#!/usr/bin/env bash
# Exercise the real installer against a freshly packaged artifact. No downloads
# from production and no writes outside the CI workspace/temporary directory.
set -euo pipefail
tag=$1
serve=$2
export KELIR_INSTALL_BASE_URL=http://127.0.0.1:8765
work=$(mktemp -d)
server=""
cleanup() {
  if [[ -n $server ]]; then kill "$server" 2>/dev/null || true; fi
  rm -rf "$work"
}
trap cleanup EXIT
(
  cd "$serve/$tag"
  if command -v sha256sum >/dev/null; then
    sha256sum kelir-* > SHA256SUMS
  else
    shasum -a 256 kelir-* > SHA256SUMS
  fi
)
python3 -m http.server 8765 --bind 127.0.0.1 --directory "$serve" > "$work/server.log" 2>&1 &
server=$!
for _ in $(seq 1 50); do
  if curl -fsS -o /dev/null "$KELIR_INSTALL_BASE_URL/" 2>/dev/null; then break; fi
  kill -0 "$server" || { cat "$work/server.log" >&2; exit 1; }
  sleep 0.2
done
kill -0 "$server"
sh scripts/install.sh --version "$tag" --dir "$work/bin"
test "$("$work/bin/kelir" --version)" = "kelir ${tag#v}"
sh scripts/install.sh --version "$tag" --dir "$work/bin"
test "$("$work/bin/kelir" --version)" = "kelir ${tag#v}"
sums="$serve/$tag/SHA256SUMS"
cp "$sums" "$work/actual"
awk '{ c = substr($1, 1, 1); r = (c == "0") ? "1" : "0"; print r substr($0, 2) }' "$work/actual" > "$sums"
if sh scripts/install.sh --version "$tag" --dir "$work/bad"; then
  echo "::error::install.sh accepted a bad checksum"; exit 1
fi
test ! -e "$work/bad/kelir"
cp "$work/actual" "$sums"
