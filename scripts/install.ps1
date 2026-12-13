# Install a prebuilt kelir for Windows x86_64 from a GitHub Release, verified
# against the release's SHA256SUMS before anything is written to the install
# directory.
#
#   irm https://raw.githubusercontent.com/adhikasp/kelir/main/scripts/install.ps1 | iex
#   ./install.ps1 [-Version vX.Y.Z] [-Dir DIR]
#
# -Version  release tag to install (default: the latest release)
# -Dir      install directory (default: $env:KELIR_INSTALL_DIR, else
#           %LOCALAPPDATA%\Programs\kelir, which is added to the user PATH)
#
# KELIR_INSTALL_BASE_URL replaces the download root (default
# https://github.com/adhikasp/kelir/releases/download); the release workflow
# uses it to test this script against a local server.
param(
  [string]$Version = '',
  [string]$Dir = ''
)
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$repo = 'adhikasp/kelir'
$base = if ($env:KELIR_INSTALL_BASE_URL) { $env:KELIR_INSTALL_BASE_URL } else { "https://github.com/$repo/releases/download" }
$defaultDir = Join-Path $env:LOCALAPPDATA 'Programs\kelir'
if (-not $Dir) { $Dir = if ($env:KELIR_INSTALL_DIR) { $env:KELIR_INSTALL_DIR } else { $defaultDir } }

function Say($msg) { [Console]::Error.WriteLine("kelir-install: $msg") }

$arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture
if ($arch -ne [System.Runtime.InteropServices.Architecture]::X64) {
  throw "kelir-install: no prebuilt binary for Windows $arch"
}
$target = 'x86_64-pc-windows-msvc'

if (-not $Version) {
  # /releases/latest redirects to /releases/tag/<tag>; reading the tag first
  # keeps the archive and the checksum file from two different releases.
  $resp = Invoke-WebRequest -UseBasicParsing -Method Head "https://github.com/$repo/releases/latest"
  $final = $resp.BaseResponse.ResponseUri
  if (-not $final) { $final = $resp.BaseResponse.RequestMessage.RequestUri }
  $Version = ($final.AbsoluteUri -split '/')[-1]
  if ($Version -notlike 'v*') { throw "kelir-install: no published release found (got '$Version')" }
}

$asset = "kelir-$Version-$target.zip"
$tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("kelir-install-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
  Say "downloading $asset"
  Invoke-WebRequest -UseBasicParsing "$base/$Version/$asset" -OutFile (Join-Path $tmp $asset)
  Invoke-WebRequest -UseBasicParsing "$base/$Version/SHA256SUMS" -OutFile (Join-Path $tmp 'SHA256SUMS')

  $want = $null
  foreach ($line in Get-Content (Join-Path $tmp 'SHA256SUMS')) {
    $parts = $line -split '\s+', 2
    if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -eq $asset) { $want = $parts[0].ToLowerInvariant(); break }
  }
  if (-not $want) { throw "kelir-install: SHA256SUMS has no entry for $asset" }
  $got = (Get-FileHash -Algorithm SHA256 (Join-Path $tmp $asset)).Hash.ToLowerInvariant()
  if ($want -ne $got) { throw "kelir-install: checksum mismatch for $asset (expected $want, got $got); nothing installed" }
  Say "sha256 ok ($got)"

  Expand-Archive -Path (Join-Path $tmp $asset) -DestinationPath (Join-Path $tmp 'x')
  $src = Join-Path $tmp "x\kelir-$Version-$target\kelir.exe"
  if (-not (Test-Path $src)) { throw "kelir-install: archive does not contain kelir.exe" }

  New-Item -ItemType Directory -Force -Path $Dir | Out-Null
  $dest = Join-Path $Dir 'kelir.exe'
  $new = Join-Path $Dir '.kelir.exe.new'
  Copy-Item $src $new -Force
  # Windows will not overwrite a running .exe but will rename it, so the old
  # binary is moved aside and a live session keeps running from it.
  if (Test-Path $dest) {
    Remove-Item "$dest.old" -Force -ErrorAction SilentlyContinue
    Move-Item $dest "$dest.old" -Force
  }
  Move-Item $new $dest -Force
} finally {
  Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
}

$ver = & $dest --version 2>$null
Say "installed $ver to $dest"

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$onPath = ($userPath -split ';' | Where-Object { $_ -and ($_.TrimEnd('\') -ieq $Dir.TrimEnd('\')) })
if (-not $onPath) {
  if ($Dir -eq $defaultDir) {
    [Environment]::SetEnvironmentVariable('Path', (($userPath.TrimEnd(';'), $Dir) -join ';').TrimStart(';'), 'User')
    Say "added $Dir to the user PATH (new terminals pick it up)"
  } else {
    Say "note: $Dir is not on the user PATH"
  }
}
