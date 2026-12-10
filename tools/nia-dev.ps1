# SPDX-License-Identifier: GPL-3.0-or-later
#
# Puts the compiler and language server built from this checkout on PATH as
# `nia` and `nia-lsp`, the Windows counterpart of linking `tools/nia-dev` and
# `tools/nia-lsp-dev` into a bin directory.
#
# Windows has no shebang, and a `nia.cmd` wrapper is not a program other
# processes can start by name, so this lays out an installed toolchain made
# of links instead:
#
#   <Prefix>\bin\nia.exe      symbolic link to target\<rustc host>\<CargoProfile>\nia.exe
#   <Prefix>\bin\nia-lsp.exe  symbolic link to target\<rustc host>\<CargoProfile>\nia-lsp.exe
#   <Prefix>\lib              junction to this checkout's lib
#
# An installed toolchain finds its resources at `<exe dir>\..\lib`, so the
# links pair the latest build with this checkout's sources and need no
# wrapper. Editor integrations start `nia-lsp` by name, so it is linked too.
# The script also adds `<Prefix>\bin` to the user PATH. Rerun it to switch
# the profile or the prefix; it replaces only links it finds there.

[CmdletBinding()]
param(
    [string]$Prefix = (Join-Path $env:LOCALAPPDATA 'Programs\nia-dev'),
    [ValidateSet('release', 'debug')]
    [string]$CargoProfile = 'release'
)

$ErrorActionPreference = 'Stop'

$repoRoot = Split-Path -Parent $PSScriptRoot
# Windows builds pass `--target` explicitly (see docs/dev/setup.md), so the
# compiler lands under the target's directory rather than `target\release`.
# The Rust toolchain's host is the target a plain build would have chosen, as
# `target\release` holds on Linux: x64 or ARM64, and x64 under emulation on
# an ARM64 machine when that is the installed toolchain.
$triple = (rustc -vV | Select-String '^host: (.+)$').Matches.Groups[1].Value
if (-not $triple) {
    throw 'could not read the host target from `rustc -vV`'
}
$buildDirectory = Join-Path $repoRoot "target\$triple\$CargoProfile"
$resources = Join-Path $repoRoot 'lib'
if (-not (Test-Path -LiteralPath (Join-Path $resources 'toolchain.meta') -PathType Leaf)) {
    throw "development resources are missing: $resources"
}

$bin = Join-Path $Prefix 'bin'
$libLink = Join-Path $Prefix 'lib'
New-Item -ItemType Directory -Force -Path $bin | Out-Null

# Removes a link left by an earlier run, never a real file or directory.
function Remove-Link([string]$Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if (-not $item) {
        return
    }
    if (-not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        throw "$Path exists and is not a link; move it away first"
    }
    # Deletes the link itself; neither call follows it to its target.
    if ($item.PSIsContainer) {
        [IO.Directory]::Delete($Path, $false)
    } else {
        [IO.File]::Delete($Path)
    }
}

Remove-Link $libLink
$executables = @('nia.exe', 'nia-lsp.exe')
foreach ($executable in $executables) {
    $link = Join-Path $bin $executable
    Remove-Link $link
    # `mklink` creates a file symbolic link without elevation when Developer
    # Mode is on; PowerShell 5's New-Item -ItemType SymbolicLink always asks
    # for it.
    cmd /c mklink "$link" (Join-Path $buildDirectory $executable) | Out-Null
    if ($LASTEXITCODE -ne 0) {
        throw "could not link $link; turn on Developer Mode or run as administrator"
    }
}
cmd /c mklink /J "$libLink" "$resources" | Out-Null
if ($LASTEXITCODE -ne 0) {
    throw "could not link $libLink"
}

$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$entries = @($userPath -split ';' | Where-Object { $_ })
if ($entries -notcontains $bin) {
    [Environment]::SetEnvironmentVariable('Path', (($entries + $bin) -join ';'), 'User')
    Write-Host "added $bin to the user PATH; restart terminals and editors to pick it up"
}

foreach ($executable in $executables) {
    Write-Host "$executable -> $(Join-Path $buildDirectory $executable)"
}
Write-Host "lib -> $resources"
$missing = @($executables | Where-Object { -not (Test-Path -LiteralPath (Join-Path $buildDirectory $_) -PathType Leaf) })
if ($missing) {
    Write-Warning "not built yet: $($missing -join ', '); build with tools\release\build.ps1"
}
