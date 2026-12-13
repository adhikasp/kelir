#!/bin/sh
# Install a prebuilt kelir from a GitHub Release, verified against the
# release's SHA256SUMS before anything is written to the install directory.
#
#   curl -fsSL https://raw.githubusercontent.com/adhikasp/kelir/main/scripts/install.sh | sh
#   sh install.sh [--version vX.Y.Z] [--dir DIR]
#
# --version  release tag to install (default: the latest release)
# --dir      install directory (default: $KELIR_INSTALL_DIR, else ~/.local/bin)
#
# Targets: Linux x86_64 and aarch64 (glibc), macOS arm64, and Windows x86_64
# under Git Bash/MSYS (kelir.exe). Needs curl or wget, tar (unzip on Windows),
# and sha256sum or shasum. KELIR_INSTALL_BASE_URL replaces the download root
# (default https://github.com/adhikasp/kelir/releases/download); the release
# workflow uses it to test this script against a local server.
set -eu

repo="adhikasp/kelir"
version=""
dir="${KELIR_INSTALL_DIR:-}"
base="${KELIR_INSTALL_BASE_URL:-https://github.com/$repo/releases/download}"

say() { printf 'kelir-install: %s\n' "$*" >&2; }
die() { say "error: $*"; exit 1; }

while [ $# -gt 0 ]; do
  case "$1" in
    --version) [ $# -ge 2 ] || die "--version needs a value"; version="$2"; shift 2 ;;
    --version=*) version="${1#*=}"; shift ;;
    --dir) [ $# -ge 2 ] || die "--dir needs a value"; dir="$2"; shift 2 ;;
    --dir=*) dir="${1#*=}"; shift ;;
    -h|--help) echo "usage: install.sh [--version vX.Y.Z] [--dir DIR]"; exit 0 ;;
    *) die "unknown argument: $1" ;;
  esac
done
[ -n "$dir" ] || dir="$HOME/.local/bin"

if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL --proto '=https,http' --retry 3 -o "$2" "$1"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -q -O "$2" "$1"; }
else
  die "need curl or wget"
fi

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | awk '{print $1}'; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | awk '{print $1}'; }
else
  die "need sha256sum or shasum to verify the download"
fi

os="$(uname -s)"
arch="$(uname -m)"
bin=kelir
case "$os" in
  Linux)
    case "$arch" in
      x86_64|amd64) target=x86_64-unknown-linux-gnu ;;
      aarch64|arm64) target=aarch64-unknown-linux-gnu ;;
      *) die "no prebuilt binary for Linux $arch" ;;
    esac ;;
  Darwin)
    case "$arch" in
      arm64|aarch64) target=aarch64-apple-darwin ;;
      *) die "no prebuilt binary for macOS $arch (only Apple silicon)" ;;
    esac ;;
  MINGW*|MSYS*|CYGWIN*)
    case "$arch" in
      x86_64|amd64) target=x86_64-pc-windows-msvc; bin=kelir.exe ;;
      *) die "no prebuilt binary for Windows $arch" ;;
    esac ;;
  *) die "no prebuilt binary for $os" ;;
esac

if [ -z "$version" ]; then
  # /releases/latest redirects to /releases/tag/<tag>; reading the tag first
  # keeps the archive and the checksum file from two different releases.
  command -v curl >/dev/null 2>&1 || die "finding the latest release needs curl; pass --version"
  url="$(curl -fsSLI -o /dev/null -w '%{url_effective}' "https://github.com/$repo/releases/latest")" \
    || die "could not reach GitHub to find the latest release"
  version="${url##*/}"
  case "$version" in
    v*) ;;
    *) die "no published release found (got '$version')" ;;
  esac
fi

case "$target" in
  *windows*) asset="kelir-$version-$target.zip" ;;
  *) asset="kelir-$version-$target.tar.gz" ;;
esac

tmp="$(mktemp -d 2>/dev/null || mktemp -d -t kelir-install)"
trap 'rm -rf "$tmp"' EXIT INT TERM

say "downloading $asset"
fetch "$base/$version/$asset" "$tmp/$asset" || die "download failed: $base/$version/$asset"
fetch "$base/$version/SHA256SUMS" "$tmp/SHA256SUMS" || die "download failed: $base/$version/SHA256SUMS"

want="$(awk -v a="$asset" '{ f = $2; sub(/^\*/, "", f) } f == a { print $1; exit }' "$tmp/SHA256SUMS")"
[ -n "$want" ] || die "SHA256SUMS has no entry for $asset"
got="$(sha256 "$tmp/$asset")"
[ "$want" = "$got" ] || die "checksum mismatch for $asset (expected $want, got $got); nothing installed"
say "sha256 ok ($got)"

case "$asset" in
  *.zip) command -v unzip >/dev/null 2>&1 || die "need unzip"; unzip -q "$tmp/$asset" -d "$tmp/x" ;;
  *) mkdir -p "$tmp/x"; tar -xzf "$tmp/$asset" -C "$tmp/x" ;;
esac
src="$tmp/x/kelir-$version-$target/$bin"
[ -f "$src" ] || die "archive does not contain $bin"

mkdir -p "$dir"
# Copy next to the destination, then rename over it: a running kelir keeps
# its old inode, and a half-written file is never on PATH. Windows will not
# replace a running .exe, so the old one is moved aside first.
cp "$src" "$dir/.$bin.new"
chmod 755 "$dir/.$bin.new"
if [ "$bin" = kelir.exe ] && [ -e "$dir/$bin" ]; then
  rm -f "$dir/$bin.old" 2>/dev/null || true
  mv -f "$dir/$bin" "$dir/$bin.old"
fi
mv -f "$dir/.$bin.new" "$dir/$bin"

say "installed $("$dir/$bin" --version 2>/dev/null || echo "kelir $version") to $dir/$bin"
case ":$PATH:" in
  *":$dir:"*) ;;
  *) say "note: $dir is not on PATH" ;;
esac
