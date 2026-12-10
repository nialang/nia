# SPDX-License-Identifier: GPL-3.0-or-later
#
# Builds the release compiler and language server on Windows against the
# pinned static LLVM prefix, the counterpart of build.sh, and rejects an
# executable that imports an LLVM or LLD DLL. It sets up MSVC itself, so it
# runs from a plain PowerShell.
#
# The executables land in target\<Target>\release; the target defaults to the
# Rust toolchain's host, the build that tools\nia-dev.ps1 links.

[CmdletBinding()]
param(
    [string] $Target
)

$ErrorActionPreference = 'Stop'
$repoRoot = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
. (Join-Path $repoRoot 'tools\windows\msvc-env.ps1')

if (-not $Target) {
    $Target = (rustc -vV | Select-String '^host: (.+)$').Matches.Groups[1].Value
    if (-not $Target) { throw 'could not read the host target from `rustc -vV`' }
}
$architecture = Get-MsvcArchitecture $Target

$llvmPrefix = if ($env:LLVM_SYS_231_PREFIX) { $env:LLVM_SYS_231_PREFIX } else { Join-Path $repoRoot 'target\llvm-static\install' }
$llvmConfig = Join-Path $llvmPrefix 'bin\llvm-config.exe'
$lld = Join-Path $llvmPrefix 'bin\ld.lld.exe'
if (-not (Test-Path -LiteralPath $llvmConfig -PathType Leaf)) {
    throw "static LLVM prefix is missing: $llvmPrefix; run tools\llvm\build-static.ps1 first or set LLVM_SYS_231_PREFIX"
}
if (-not (Test-Path -LiteralPath $lld -PathType Leaf)) { throw "static LLVM prefix is missing ld.lld.exe: $lld" }
$version = (& $llvmConfig --version | Out-String).Trim()
if ($version -ne '23.1.2') { throw "expected LLVM 23.1.2, found $version" }
if ((& $llvmConfig --link-static --shared-mode | Out-String).Trim() -ne 'static') {
    throw "release LLVM prefix is not static: $llvmPrefix"
}

$outputDirectory = Join-Path $repoRoot "target\$Target\release"
$executables = @((Join-Path $outputDirectory 'nia.exe'), (Join-Path $outputDirectory 'nia-lsp.exe'))
# Windows keeps a running executable open, so linking over it fails late
# with an access error; name the cause before building.
foreach ($executable in $executables) {
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) { continue }
    try {
        [IO.File]::Open($executable, 'Open', 'ReadWrite', 'None').Dispose()
    } catch [IO.IOException] {
        throw "$executable is running; stop it, including an editor's language server, and rerun"
    }
}

$msvc = Initialize-MsvcEnvironment -Architecture $architecture
$env:LLVM_SYS_231_PREFIX = $llvmPrefix
# The explicit target keeps the repository's static CRT flags off host build
# scripts (see docs/dev/setup.md).
$cargoArgs = @(
    'build', '--locked', '--release', '-p', 'nia-cli', '-p', 'nia-lsp',
    '--no-default-features', '--features', 'nia-cli/llvm-static,nia-lsp/llvm-static',
    '--target', $Target
)
Push-Location $repoRoot
# Cargo reports progress on stderr, which must not become a terminating error.
$ErrorActionPreference = 'Continue'
try {
    & cargo @cargoArgs
    $cargoStatus = $LASTEXITCODE
} finally {
    $ErrorActionPreference = 'Stop'
    Pop-Location
}
if ($cargoStatus -ne 0) { throw 'release build failed' }

$dumpbin = Join-Path $msvc.CompilerBin 'dumpbin.exe'
foreach ($executable in $executables) {
    if (-not (Test-Path -LiteralPath $executable -PathType Leaf)) { throw "release executable was not produced: $executable" }
    $dependencies = & $dumpbin /nologo /dependents $executable | Out-String
    if ($LASTEXITCODE -ne 0) { throw "could not read the imports of $executable" }
    if ($dependencies -match '(?im)^\s*\S*(LLVM|LLD|LTO)\S*\.dll\s*$') {
        throw "release executable has a shared LLVM/LLD dependency: $executable"
    }
}

Write-Host "release compiler: $($executables[0])"
Write-Host "release language server: $($executables[1])"
Write-Host "LLVM linkage: static ($llvmPrefix)"
Write-Host "bundled linker candidate: $lld"
